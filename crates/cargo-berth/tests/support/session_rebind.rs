//! Tests for the journalled phase rebind.

use std::fs;
use std::fs::File;
use std::io::Write;
use std::net::UdpSocket;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::process::Stdio;
use std::time::Duration;

use cargo_berth_test_support::TestProcessGroup;
use cargo_berth_test_support::berth_command;
use serde_json::Value;
use tempfile::TempDir;

use super::BERTH_EXECUTABLE;
use super::FIRST_RUN;
use super::JOURNAL_PATH;
use super::RUN_ENVIRONMENT;
use super::SECOND_RUN;
use super::SESSION_ENVIRONMENT;
use super::SESSION_MAPPING_PATH;
use super::foreign_worktree;
use super::initialized_repository;
use super::json_output;
use super::reservation_id;
use super::run_berth_with_session;

const DIRECTOR: &str = "rebind-director";
const PHASE_SESSION: &str = "rebind-director.phase-p1";
const PEER: &str = "rebind-peer";
const OPERATION: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d";
const UNRELATED: &str = "rebind-unrelated";
const MUTATION_LOCK: &str = ".git/cargo-berth/mutation.lock";
const MUTATION_READY_SOCKET: &str = "CARGO_BERTH_TEST_MUTATION_LOCK_READY_SOCKET";
const LOCK_WAIT: Duration = Duration::from_millis(350);
const PHASE_STATE: &str = "delegated_phase_reservation_state.json";

struct Fixture {
    repository:  TempDir,
    phase:       TempDir,
    source:      String,
    target:      String,
    baseline:    String,
    destination: Option<(TempDir, PathBuf)>,
}

impl Fixture {
    fn new(source_session: &str) -> Self {
        Self::claim_pair(source_session, Destination::SameCheckout)
    }

    fn claim_pair(source_session: &str, destination: Destination) -> Self {
        let repository = initialized_repository();
        let source = claim(repository.path(), source_session, "file:source");
        claim(repository.path(), UNRELATED, "file:unrelated");
        let destination = match destination {
            Destination::SameCheckout => None,
            Destination::LinkedCheckout => Some(foreign_worktree(&repository, "rebind-target")),
        };
        let target = claim(
            destination
                .as_ref()
                .map_or_else(|| repository.path(), |(_, path)| path.as_path()),
            PEER,
            "file:target",
        );
        let journal =
            fs::read_to_string(repository.path().join(JOURNAL_PATH)).expect("journal should read");
        let source_event = journal
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("event JSON"))
            .find(|event| event["reservation_id"] == source && event["op"] == "claim")
            .expect("source claim");
        let baseline = source_event["phase_start_head"]
            .as_str()
            .expect("claim baseline")
            .to_owned();
        let phase = tempfile::tempdir().expect("phase directory");
        let fixture = Self {
            repository,
            phase,
            source,
            target,
            baseline,
            destination,
        };
        fixture.write_phase("p1", &fixture.source);
        fs::write(fixture.phase.path().join("p1").join("files"), "target\n").expect("phase files");
        fs::write(
            fixture.phase.path().join("p1").join("phase_baseline"),
            &fixture.baseline,
        )
        .expect("phase baseline");
        fixture
    }

    fn checkout(&self) -> &Path {
        self.destination
            .as_ref()
            .map_or_else(|| self.repository.path(), |(_, path)| path.as_path())
    }

    fn write_phase(&self, phase: &str, reservation: &str) {
        let directory = self.phase.path().join(phase);
        fs::create_dir_all(&directory).expect("phase directory");
        let state = serde_json::json!({
            "kind": "active",
            "active_phase_reservation": {
                "phase": phase,
                "reservation_id": reservation,
                "coordination_run_id": FIRST_RUN,
                "phase_start_head": self.baseline
            }
        });
        fs::write(directory.join(PHASE_STATE), state.to_string()).expect("phase record");
    }

    fn phase_record(&self) -> PathBuf { self.phase.path().join("p1").join(PHASE_STATE) }

    fn rebind_args<'fixture>(
        &'fixture self,
        target: &'fixture str,
        state: &'fixture Path,
    ) -> [&'fixture str; 11] {
        [
            "identity",
            "rebind",
            "--operation-id",
            OPERATION,
            "--source",
            &self.source,
            "--target",
            target,
            "--phase-record",
            state.to_str().expect("phase path"),
            "--json",
        ]
    }

    fn rebind(&self, caller: &str, target: &str) -> Output {
        run_berth_with_session(
            self.checkout(),
            &self.rebind_args(target, &self.phase_record()),
            caller,
        )
    }

    fn delegate(&self) -> Output {
        run_berth_with_session(
            self.repository.path(),
            &[
                "identity",
                "delegate-phase",
                "--source",
                &self.source,
                "--phase-record",
                self.phase_record().to_str().expect("phase path"),
                "--json",
            ],
            DIRECTOR,
        )
    }

    fn queued_rebind(&self, while_queued: impl FnOnce()) -> Output {
        let lock = File::options()
            .read(true)
            .write(true)
            .open(self.repository.path().join(MUTATION_LOCK))
            .expect("open mutation lock");
        let ready = UdpSocket::bind("127.0.0.1:0").expect("readiness socket");
        ready
            .set_read_timeout(Some(LOCK_WAIT))
            .expect("readiness deadline");
        lock.lock().expect("hold mutation lock");
        let child = TestProcessGroup::spawn(
            berth_command(BERTH_EXECUTABLE)
                .current_dir(self.checkout())
                .args(self.rebind_args(&self.target, &self.phase_record()))
                .env_remove(RUN_ENVIRONMENT)
                .env(SESSION_ENVIRONMENT, DIRECTOR)
                .env(
                    MUTATION_READY_SOCKET,
                    ready.local_addr().expect("readiness address").to_string(),
                )
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
        .expect("start rebind");
        let mut signal = [0; 16];
        let (length, _) = ready
            .recv_from(&mut signal)
            .expect("rebind reached the mutation lock");
        assert_eq!(&signal[..length], b"queued");
        while_queued();
        lock.unlock().expect("release mutation lock");
        child.wait_with_output().expect("rebind result")
    }

    fn target_release_under_lock(&self) {
        let journal = self.journal();
        let mut records = journal
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("journal record"));
        let mut target = records
            .by_ref()
            .find(|record| record["op"] == "claim" && record["reservation_id"] == self.target)
            .expect("target claim");
        let last = records.next_back().unwrap_or_else(|| target.clone());
        let generation = last["projection_generation"].as_u64().expect("generation") + 1;
        let actor = target["actor"].take();
        let release = serde_json::json!({
            "schema_version": target["schema_version"], "event_id": uuid::Uuid::now_v7(),
            "actor": actor, "at": last["at"], "projection_generation": generation,
            "op": "release", "reservation_id": self.target,
            "disposition": {"kind": "abandoned", "evidence": "competing release"}
        });
        let mut file = File::options()
            .append(true)
            .open(self.repository.path().join(JOURNAL_PATH))
            .expect("open journal append");
        writeln!(file, "{release}").expect("append competing release");
        file.sync_all().expect("sync competing release");
    }

    fn receipt(&self) -> Output {
        run_berth_with_session(
            self.repository.path(),
            &[
                "identity",
                "rebind-receipt",
                "--operation-id",
                OPERATION,
                "--json",
            ],
            DIRECTOR,
        )
    }

    fn journal(&self) -> String {
        fs::read_to_string(self.repository.path().join(JOURNAL_PATH)).expect("journal should read")
    }

    fn index_path(&self) -> PathBuf { self.repository.path().join(SESSION_MAPPING_PATH) }

    fn index(&self) -> Value {
        serde_json::from_slice(&fs::read(self.index_path()).expect("index should read"))
            .expect("index JSON")
    }
}

#[derive(Clone, Copy)]
enum Destination {
    SameCheckout,
    LinkedCheckout,
}

fn claim(root: &Path, session: &str, path: &str) -> String {
    let output = run_berth_with_session(
        root,
        &["claim", path, "--run", FIRST_RUN, "--json"],
        session,
    );
    assert!(output.status.success(), "{output:?}");
    reservation_id(&output)
}

#[test]
fn direct_phase_authority_rebinds_without_transferring_ownership() {
    let fixture = Fixture::new(PHASE_SESSION);
    assert_rebound(&fixture);
}

#[test]
fn director_acquisition_authorizes_the_recorded_phase() {
    let fixture = Fixture::new(DIRECTOR);
    assert!(fixture.delegate().status.success());
    assert_rebound(&fixture);
    assert_eq!(
        fixture.index()["identities"][DIRECTOR]["reservation_id"],
        fixture.source
    );
}

#[test]
fn peer_target_can_be_in_a_linked_checkout() {
    let fixture = Fixture::claim_pair(DIRECTOR, Destination::LinkedCheckout);
    assert!(fixture.delegate().status.success());
    assert_rebound(&fixture);
}

fn assert_rebound(fixture: &Fixture) {
    let before = fixture.index();
    let journal_before = fixture.journal();
    let output = fixture.rebind(DIRECTOR, &fixture.target);
    assert!(output.status.success(), "{output:?}");
    let after = fixture.index();
    assert_rebound_index(fixture, before, &after);
    let journal = fixture.journal();
    let appended = journal
        .strip_prefix(&journal_before)
        .expect("source history stays intact");
    let event: Value = serde_json::from_str(appended).expect("one rebind event");
    assert_eq!(event["op"], "rebind_session_reservation");
    assert_eq!(event["receipt"]["operation_id"], OPERATION);
    assert_eq!(event["receipt"]["baseline"], fixture.baseline);
}

fn assert_rebound_index(fixture: &Fixture, mut before: Value, after: &Value) {
    before["identities"][PHASE_SESSION] = serde_json::json!({
        "coordination_run_id": FIRST_RUN,
        "reservation_id": fixture.target,
    });
    assert_eq!(after["identities"], before["identities"]);
    assert_eq!(after["owned_reservations"], before["owned_reservations"]);
}

#[test]
fn a_bare_claim_and_active_record_do_not_prove_delegation() {
    let fixture = Fixture::new(DIRECTOR);
    let journal = fixture.journal();
    let before = fixture.index();
    let refused = fixture.rebind(DIRECTOR, &fixture.target);
    let envelope = json_output(&refused);
    assert_eq!(envelope["status"], "invalid_input");
    assert!(
        envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains("does not authorize"))
    );
    assert_eq!(fixture.journal(), journal);
    assert_eq!(fixture.index(), before);
}

#[test]
fn a_sibling_record_written_during_the_lock_wait_refuses_rebind() {
    let fixture = Fixture::new(PHASE_SESSION);
    let before = fixture.index();
    let journal = fixture.journal();
    let refused = fixture.queued_rebind(|| fixture.write_phase("p2", &fixture.target));
    let envelope = json_output(&refused);
    assert_eq!(envelope["status"], "invalid_input");
    assert!(
        envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains("sibling phase"))
    );
    assert_eq!(fixture.journal(), journal);
    assert_eq!(fixture.index(), before);
}

#[test]
fn release_during_the_lock_wait_refuses_rebind() {
    let fixture = Fixture::new(PHASE_SESSION);
    let before = fixture.index();
    let original_journal = fixture.journal();
    let refused = fixture.queued_rebind(|| fixture.target_release_under_lock());
    let envelope = json_output(&refused);
    assert_eq!(envelope["status"], "invalid_input", "{envelope}");
    assert!(
        envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains("not active"))
    );
    let journal = fixture.journal();
    let release = journal
        .strip_prefix(&original_journal)
        .expect("prior journal");
    let last: Value = serde_json::from_str(release).expect("one release event");
    assert_eq!(last["op"], "release");
    assert_eq!(last["reservation_id"], fixture.target);
    assert_eq!(fixture.index(), before);
    assert_eq!(
        json_output(&fixture.receipt())["payload"]["data"]["status"],
        "uncommitted"
    );
}

#[test]
fn an_unwritable_journal_preserves_every_selection_and_reservation() {
    let fixture = Fixture::new(PHASE_SESSION);
    let before = fixture.index();
    let journal = fixture.journal();
    let path = fixture.repository.path().join(JOURNAL_PATH);
    let original = fs::metadata(&path).expect("journal metadata").permissions();
    let refused = fixture.queued_rebind(|| {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).expect("deny journal writes");
    });
    fs::set_permissions(&path, original).expect("restore journal mode");
    assert_eq!(json_output(&refused)["status"], "ledger_unreadable");
    assert_eq!(fixture.journal(), journal);
    assert_eq!(fixture.index(), before);
    assert_eq!(
        json_output(&fixture.receipt())["payload"]["data"]["status"],
        "uncommitted"
    );
    assert_rebound(&fixture);
}

#[test]
fn foreign_caller_cannot_rebind_a_phase() {
    let fixture = Fixture::new(DIRECTOR);
    let before = fixture.index();
    let journal = fixture.journal();
    let refused = fixture.rebind("other-director", &fixture.target);
    assert_eq!(json_output(&refused)["status"], "invalid_input");
    assert_eq!(fixture.journal(), journal);
    assert_eq!(fixture.index(), before);
}

#[test]
fn a_foreign_run_target_is_refused() {
    let fixture = Fixture::new(PHASE_SESSION);
    let (_worktree, root) = foreign_worktree(&fixture.repository, "other-run");
    let foreign = run_berth_with_session(
        &root,
        &["claim", "file:other", "--run", SECOND_RUN, "--json"],
        "foreign-owner",
    );
    assert!(foreign.status.success(), "{foreign:?}");
    let before = fixture.index();
    let journal = fixture.journal();
    let refused = fixture.rebind(DIRECTOR, &reservation_id(&foreign));
    assert_eq!(json_output(&refused)["status"], "invalid_input");
    assert_eq!(fixture.index(), before);
    assert_eq!(fixture.journal(), journal);
}

#[test]
fn a_file_reservation_does_not_cover_a_required_tree() {
    let fixture = Fixture::new(PHASE_SESSION);
    fs::write(fixture.phase.path().join("p1").join("files"), "target/\n").expect("phase files");
    let journal = fixture.journal();
    let before = fixture.index();
    let refused = fixture.rebind(DIRECTOR, &fixture.target);
    assert_eq!(json_output(&refused)["status"], "invalid_input");
    assert_eq!(fixture.index(), before);
    assert_eq!(fixture.journal(), journal);
}

#[test]
fn sibling_record_keeps_its_reservation() {
    let fixture = Fixture::new(DIRECTOR);
    assert!(fixture.delegate().status.success());
    fixture.write_phase("p2", &fixture.target);
    let journal = fixture.journal();
    let before = fixture.index();
    let refused = fixture.rebind(DIRECTOR, &fixture.target);
    assert_eq!(json_output(&refused)["status"], "invalid_input");
    assert_eq!(fixture.journal(), journal);
    assert_eq!(fixture.index(), before);
}

#[test]
fn receipt_retries_keep_one_event_and_refuse_changed_arguments() {
    let fixture = Fixture::new(PHASE_SESSION);
    let missing = fixture.receipt();
    assert_eq!(
        json_output(&missing)["payload"]["data"]["status"],
        "uncommitted"
    );
    assert_rebound(&fixture);
    let journal = fixture.journal();
    let receipt = json_output(&fixture.receipt())["payload"]["data"]["receipt"].clone();
    let repeated = fixture.rebind(DIRECTOR, &fixture.target);
    assert!(repeated.status.success(), "{repeated:?}");
    assert_eq!(
        json_output(&repeated)["payload"]["data"]["receipt"],
        receipt
    );
    let changed = fixture.rebind(DIRECTOR, &fixture.source);
    assert_eq!(json_output(&changed)["status"], "invalid_input");
    assert_eq!(fixture.journal(), journal);
}

#[test]
fn retry_repairs_the_index_after_the_replacement_fails() {
    let fixture = Fixture::new(PHASE_SESSION);
    let before = fixture.index();
    let source_journal = fixture.journal();
    fs::remove_file(fixture.index_path()).expect("remove index");
    fs::create_dir(fixture.index_path()).expect("force index replacement to fail");
    let failed = fixture.rebind(DIRECTOR, &fixture.target);
    assert!(!failed.status.success(), "{failed:?}");
    let journal = fixture.journal();
    let appended = journal
        .strip_prefix(&source_journal)
        .expect("prior journal");
    let event: Value = serde_json::from_str(appended).expect("one rebind event");
    assert_eq!(event["op"], "rebind_session_reservation");
    let receipt = json_output(&fixture.receipt());
    assert_eq!(receipt["payload"]["data"]["status"], "committed");
    fs::remove_dir(fixture.index_path()).expect("remove publication obstruction");
    let retry = fixture.rebind(DIRECTOR, &fixture.target);
    assert!(retry.status.success(), "{retry:?}");
    assert_rebound_index(&fixture, before, &fixture.index());
    assert_eq!(fixture.journal(), journal);
}

#[test]
fn target_release_before_commit_refuses_the_move() {
    let fixture = Fixture::new(PHASE_SESSION);
    release_target(&fixture);
    let journal = fixture.journal();
    let refused = fixture.rebind(DIRECTOR, &fixture.target);
    assert_eq!(json_output(&refused)["status"], "invalid_input");
    assert_eq!(
        json_output(&fixture.receipt())["payload"]["data"]["status"],
        "uncommitted"
    );
    assert_eq!(fixture.journal(), journal);
    assert_eq!(
        fixture.index()["identities"][PHASE_SESSION]["reservation_id"],
        fixture.source
    );
}

#[test]
fn target_release_after_commit_keeps_a_superseded_receipt() {
    let fixture = Fixture::new(PHASE_SESSION);
    assert_rebound(&fixture);
    release_target(&fixture);
    let journal = fixture.journal();
    let receipt = json_output(&fixture.receipt());
    assert_eq!(receipt["payload"]["data"]["status"], "superseded");
    assert_eq!(
        receipt["payload"]["data"]["receipt"]["operation_id"],
        OPERATION
    );
    let retry = fixture.rebind(DIRECTOR, &fixture.target);
    assert!(!retry.status.success(), "{retry:?}");
    assert_eq!(fixture.journal(), journal);
    assert!(fixture.index()["identities"].get(PHASE_SESSION).is_none());
}

#[test]
fn selection_retry_after_index_failure_appends_once() {
    let fixture = Fixture::new(PHASE_SESSION);
    let select = || {
        run_berth_with_session(
            fixture.checkout(),
            &[
                "check",
                "--reservation",
                &fixture.target,
                "file:target",
                "--json",
            ],
            PHASE_SESSION,
        )
    };
    let before = fixture.index();
    let journal = fixture.journal();

    block_index_publication(&fixture, select);
    assert_eq!(fixture.index(), before);
    let committed = fixture.journal();
    let appended = committed.strip_prefix(&journal).expect("prior journal");
    let event: Value = serde_json::from_str(appended).expect("one committed selection");
    assert_eq!(event["op"], "select_session_reservation");
    assert_eq!(event["session_id"], PHASE_SESSION);
    assert_eq!(event["reservation_id"], fixture.target);

    let retry = select();
    assert!(retry.status.success(), "{retry:?}");
    assert_eq!(fixture.journal(), committed);
    assert_rebound_index(&fixture, before, &fixture.index());
}

#[test]
fn clear_retry_after_index_failure_appends_once() {
    let fixture = Fixture::new(PHASE_SESSION);
    let clear = || {
        run_berth_with_session(
            fixture.checkout(),
            &["identity", "clear-session", "--json"],
            PHASE_SESSION,
        )
    };
    let mut before = fixture.index();
    let journal = fixture.journal();

    block_index_publication(&fixture, clear);
    assert_eq!(fixture.index(), before);
    let committed = fixture.journal();
    let appended = committed.strip_prefix(&journal).expect("prior journal");
    let event: Value = serde_json::from_str(appended).expect("one committed clear");
    assert_eq!(event["op"], "clear_session_selection");
    assert_eq!(event["session_id"], PHASE_SESSION);

    let retry = clear();
    assert!(retry.status.success(), "{retry:?}");
    assert_eq!(fixture.journal(), committed);
    before["identities"]
        .as_object_mut()
        .expect("prior selections")
        .remove(PHASE_SESSION);
    let recovered = fixture.index();
    assert_eq!(recovered["identities"], before["identities"]);
    assert_eq!(
        recovered["owned_reservations"],
        before["owned_reservations"]
    );
}

struct ReadOnlyIndexDirectory {
    path:          PathBuf,
    original_mode: u32,
}

impl Drop for ReadOnlyIndexDirectory {
    fn drop(&mut self) {
        std::mem::drop(fs::set_permissions(
            &self.path,
            fs::Permissions::from_mode(self.original_mode),
        ));
    }
}

fn block_index_publication(fixture: &Fixture, command: impl FnOnce() -> Output) {
    let directory = fixture
        .index_path()
        .parent()
        .expect("index directory")
        .to_path_buf();
    let original = fs::metadata(&directory)
        .expect("index directory metadata")
        .permissions();
    let _restore = ReadOnlyIndexDirectory {
        path:          directory.clone(),
        original_mode: original.mode(),
    };
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o555))
        .expect("block index replacement");
    let attempt = command();
    if attempt.status.success() {
        assert_eq!(
            json_output(&attempt)["payload"]["data"]["acquisition"]["session_mapping_publication"]
                ["status"],
            "unavailable",
        );
    }
}

fn release_target(fixture: &Fixture) {
    let before = fixture.index();
    let release = run_berth_with_session(
        fixture.checkout(),
        &["release", &fixture.target, "--json"],
        PEER,
    );
    assert!(release.status.success(), "{release:?}");
    let mut expected_identities = before["identities"]
        .as_object()
        .expect("selections")
        .clone();
    expected_identities.retain(|_, identity| identity["reservation_id"] != fixture.target);
    let mut expected_owners = before["owned_reservations"]
        .as_object()
        .expect("owners")
        .clone();
    expected_owners.remove(PEER);
    let after = fixture.index();
    assert_eq!(after["identities"], Value::Object(expected_identities));
    assert_eq!(after["owned_reservations"], Value::Object(expected_owners));
}
