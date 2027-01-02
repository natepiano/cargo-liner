#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Behavior tests for drift.

mod support;

use support::fixtures;
use support::git;

#[path = "support/drift_fixtures.rs"]
mod drift_fixtures;
#[path = "support/gate_mode.rs"]
mod gate_mode;
use drift_fixtures::BERTH_EXECUTABLE;
use drift_fixtures::BYPASS_ENVIRONMENT;
use drift_fixtures::COMMITTED_INCURSION;
use drift_fixtures::CommittedIncursionHistory;
use drift_fixtures::DRIFT_ADDED_FILE_BESIDE_ANOTHER_WORKTREE;
use drift_fixtures::DriftAddedFileBesideAnotherWorktree;
use drift_fixtures::GIT;
use drift_fixtures::HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_CHECKPOINT;
use drift_fixtures::HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_ENGINE;
use drift_fixtures::HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_FOREIGN;
use drift_fixtures::INTEGRATED_MERGE;
use drift_fixtures::IntegratedMerge;
use drift_fixtures::Output;
use drift_fixtures::OverlappedHolderStanding;
use drift_fixtures::PHASE_BEFORE_REBASE;
use drift_fixtures::POST_COMMIT_ENVIRONMENT;
use drift_fixtures::Path;
use drift_fixtures::PathBuf;
use drift_fixtures::PhaseBeforeRebase;
use drift_fixtures::RUN_ENVIRONMENT;
use drift_fixtures::THIRD_RUN;
use drift_fixtures::TempDir;
use drift_fixtures::WideningOverAnOverlappedHolderHistory;
use drift_fixtures::add_files_by_drift;
use drift_fixtures::build_scratch_repository;
use drift_fixtures::cheap_post_commit_drift;
use drift_fixtures::claim;
use drift_fixtures::claim_with_overlap_answer;
use drift_fixtures::commit_entering_path;
use drift_fixtures::commit_path_without_hooks;
use drift_fixtures::dirty_source;
use drift_fixtures::foreign_worktree;
use drift_fixtures::fs;
use drift_fixtures::git;
use drift_fixtures::git_output_with_environment;
use drift_fixtures::git_stdout;
use drift_fixtures::initialized_repository;
use drift_fixtures::json_output;
use drift_fixtures::post_commit_drift;
use drift_fixtures::run_berth;
use drift_fixtures::tempdir;
use gate_mode::set_gate_mode;

use crate::fixtures::CONFIGURATION_PATH;
use crate::fixtures::DirectorySnapshot;
use crate::fixtures::FIRST_RUN;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::SESSION_ENVIRONMENT;
use crate::fixtures::USAGE_ERROR_EXIT_CODE;
use crate::fixtures::assert_reservation_open;
use crate::fixtures::berth_command;
use crate::fixtures::fixture_tempdir;
use crate::fixtures::journal_events;
use crate::fixtures::observes_merge_extent_of;
use crate::fixtures::read_journal;
use crate::fixtures::use_git_read_subprocess;

#[path = "support/recorded_history.rs"]
mod recorded_history;

#[path = "support/stale_session_index.rs"]
mod stale_session_index;

use std::error::Error;
use std::fmt::Write as _;

// Shared fixture operations and recorded histories for drift.

#[path = "support/lock_contention.rs"]
mod lock_contention;

#[path = "support/timing.rs"]
mod timing;

#[path = "support/drift_templates.rs"]
mod drift_templates;

pub use std::collections::BTreeMap;
pub use std::collections::BTreeSet;
pub use std::fs::File;
pub use std::process::Stdio;
pub use std::thread;
pub use std::time::Instant;

use lock_contention::LOCK_CONTENTION_TOLERANCE;
use timing::LOCK_CONTENTION_TOLERANCE_ENVIRONMENT;
use timing::POLL_INTERVAL;
use timing::SCHEDULING_ALLOWANCE;

use crate::fixtures::AmbientHarnessSession;
pub use crate::fixtures::CLAUDE_CODE_SESSION_ENVIRONMENT;
pub use crate::fixtures::IntegrationRepository;
pub use crate::fixtures::assert_success;
pub use crate::fixtures::git_command;
pub use crate::fixtures::json;
use crate::fixtures::spawn_hook_verb;

/// The branch of the unit whose active reservation holds `ACTIVE_PATH`.
const ACTIVE_BRANCH: &str = "active-holder";

const ACTIVE_PATH: &str = "active.txt";

/// The coordination run of the unit on `ACTIVE_BRANCH`.
const ACTIVE_RUN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e";

const BERTH_BINARY_ENVIRONMENT: &str = "CARGO_BERTH_TEST_BINARY";

/// The path that the lane of `ConflictedMerge` claims, and that both merge sides change.
const CLAIMED_PATH: &str = "claimed.txt";

/// The branch that the lane of `FinishedPeerWork` merges before the merge under test.
const EARLIER_BRANCH: &str = "earlier-branch";

const FOREIGN_ROOT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_FOREIGN_ROOT";

/// A path that no reservation holds.
const FREE_PATH: &str = "free.txt";

const GIT_BINARY: &str = "git";

/// The paths that both sides of the merge in `ConflictedMerge` change without a conflict.
const GIT_MERGED_PATHS: [&str; 2] = [HELD_PATH, FREE_PATH];

/// The path that the main checkout holds and still edits when a lane receives other work.
const HELD_PATH: &str = "held.txt";

const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";

const LOCK_PATH: &str = ".git/cargo-berth/mutation.lock";

const MARKER_RELEASE_OUTPUT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_MARKER_RELEASE_OUTPUT";

const MARKER_RELEASE_RESERVATION_ENVIRONMENT: &str = "CARGO_BERTH_TEST_MARKER_RELEASE_RESERVATION";

const MARKER_RELEASE_ROOT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_MARKER_RELEASE_ROOT";

const MARKER_RELEASE_TRIGGER_ENVIRONMENT: &str = "CARGO_BERTH_TEST_MARKER_RELEASE_TRIGGER";

/// Test-only path a process waiting on the mutation lock writes, making the wait observable.
const MUTATION_LOCK_READY_ENVIRONMENT: &str = "CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH";

const MUTATION_LOCK_WAIT_ATTEMPTS: usize = 500;

const POST_COMMIT_HOOK_PATH: &str = ".git/hooks/post-commit";

/// The branch that carries the work of other units into a lane.
const PRODUCTION_BRANCH: &str = "production";

const PROJECTION_PATH: &str = ".git/cargo-berth/reservations.json";

const REAL_GIT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_REAL_GIT";

const REAL_PATH_ENVIRONMENT: &str = "CARGO_BERTH_TEST_REAL_PATH";

/// The branch of the lane in `FinishedPeerWork`.
const RECEIVING_BRANCH: &str = "receiving-lane";

const SESSION_MAPPING_PATH: &str = ".git/cargo-berth/session-identities.json";

const TRACE_ENVIRONMENT: &str = "CARGO_BERTH_TEST_GIT_TRACE";

const TRACING_GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "$1" = "--no-optional-locks" ]; then
    printf '%s\n' "$2" >> "$CARGO_BERTH_TEST_GIT_TRACE"
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;

// Fail only the attribution log. The phase comparison also reads Git history.
const FAILED_ATTRIBUTION: &str = r#"#!/bin/sh
case " $* " in
    *" log "*"%ct%x00%s"*) echo log >> "$CARGO_BERTH_TEST_GIT_TRACE"; echo "history unavailable" >&2; exit 128 ;;
esac
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;

const FAILED_LOG_GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "$1" = "--no-optional-locks" ] && [ "$2" = "log" ]; then
    : >> "$CARGO_BERTH_TEST_GIT_TRACE"
    exit 128
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;

const COLLISION_GIT_WRAPPER: &str = r#"#!/bin/sh
set -eu
if [ "$1" = "--no-optional-locks" ] && [ "$2" = "status" ]; then
    mkdir -p "$CARGO_BERTH_TEST_FOREIGN_ROOT/shared"
    printf 'new foreign work\n' > "$CARGO_BERTH_TEST_FOREIGN_ROOT/shared/colliding.txt"
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;

const MARKER_RELEASE_GIT_WRAPPER: &str = r#"#!/bin/sh

set -eu
if [ "$1" = "--no-optional-locks" ] && [ "$2" = "diff-tree" ] \
    && [ ! -e "$CARGO_BERTH_TEST_MARKER_RELEASE_TRIGGER" ]; then
    : > "$CARGO_BERTH_TEST_MARKER_RELEASE_TRIGGER"
    (
        cd "$CARGO_BERTH_TEST_MARKER_RELEASE_ROOT"
        PATH="$CARGO_BERTH_TEST_REAL_PATH" \
            "$CARGO_BERTH_TEST_BINARY" release \
            "$CARGO_BERTH_TEST_MARKER_RELEASE_RESERVATION" --json
    ) > "$CARGO_BERTH_TEST_MARKER_RELEASE_OUTPUT"
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;

/// Include file contents and names so a deferred check cannot publish disposable state either.
fn drift_state_files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(root).expect("drift state directory should read") {
        let entry = entry.expect("drift state entry should read");
        let kind = entry.file_type().expect("drift state kind should read");
        if kind.is_symlink() {
            let target = fs::read_link(entry.path()).expect("read the entry link");
            files.insert(entry.path(), target.as_os_str().as_encoded_bytes().to_vec());
        } else if kind.is_dir() {
            files.extend(drift_state_files(&entry.path()));
        } else {
            files.insert(
                entry.path(),
                fs::read(entry.path()).expect("drift state should read"),
            );
        }
    }
    files
}

fn assert_drift_revalidates_marker_after_observation(marker_repository: &TempDir) {
    let marker_reservation_id = claim(marker_repository.path(), "file:marker", FIRST_RUN);
    commit_path_without_hooks(marker_repository.path(), "marker-change.txt", "changed\n");
    let wrapper_directory = fixture_tempdir("marker-release-");
    let wrapper_path = wrapper_directory.path().join(GIT_BINARY);
    let release_output_path = wrapper_directory.path().join("release.json");
    let release_trigger_path = wrapper_directory.path().join("release-triggered");
    DirectorySnapshot::write_shared_shell_script(&wrapper_path, MARKER_RELEASE_GIT_WRAPPER);
    let real_path = std::env::var_os("PATH").expect("test PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(wrapper_directory.path().to_path_buf())
            .chain(std::env::split_paths(&real_path)),
    )
    .expect("marker wrapper PATH should join");
    let marker_rejection = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args([
            "drift",
            "--full",
            "--reservation",
            &marker_reservation_id,
            "--json",
        ])
        .current_dir(marker_repository.path())
        .env("PATH", wrapped_path)
        .env(BERTH_BINARY_ENVIRONMENT, env!("CARGO_BIN_EXE_cargo-berth"))
        .env(MARKER_RELEASE_OUTPUT_ENVIRONMENT, &release_output_path)
        .env(
            MARKER_RELEASE_RESERVATION_ENVIRONMENT,
            &marker_reservation_id,
        )
        .env(MARKER_RELEASE_ROOT_ENVIRONMENT, marker_repository.path())
        .env(MARKER_RELEASE_TRIGGER_ENVIRONMENT, &release_trigger_path)
        .env(REAL_GIT_ENVIRONMENT, git_binary())
        .env(REAL_PATH_ENVIRONMENT, real_path)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(POST_COMMIT_ENVIRONMENT)
        .output()
        .expect("marker revalidation drift should run");
    let release: serde_json::Value =
        serde_json::from_slice(&fs::read(release_output_path).expect("read the marker release"))
            .expect("read the release JSON");
    assert_eq!(release["exit_code"], 0);
    assert_eq!(release["status"], "integrated");
    assert_eq!(marker_rejection.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_coordination_identity_rejection(
        &json_output(&marker_rejection),
        "stale_marker_run",
        &["reconcile_and_sweep_marker"],
    );
}

fn assert_successful_incursion_resolution(
    output: &Output,
    reservation_id: &str,
    incident_id: &str,
    expected_payload_status: &str,
) {
    assert!(
        output.status.success(),
        "resolve failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let envelope = json_output(output);
    assert_eq!(envelope["exit_code"], 0);
    assert_eq!(envelope["status"], "incursion_resolved");
    assert_eq!(envelope["payload"]["kind"], "resolve");
    assert_eq!(
        envelope["payload"]["data"]["status"],
        expected_payload_status
    );
    assert_eq!(
        envelope["payload"]["data"]["reservation_id"],
        reservation_id
    );
    assert_eq!(envelope["payload"]["data"]["incident_id"], incident_id);
}

fn assert_foreign_incursion_resolution_rejection(
    output: &Output,
    reservation_id: &str,
    incident_id: &str,
    resolution_event: &serde_json::Value,
) {
    assert_eq!(output.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let envelope = json_output(output);
    assert_eq!(envelope["exit_code"], 5);
    assert_eq!(envelope["status"], "invalid_input");
    assert_eq!(envelope["payload"]["kind"], "resolve");
    let rejection = &envelope["payload"]["data"];
    assert_eq!(
        rejection["status"],
        "already_recorded_by_different_coordination_actor"
    );
    assert_eq!(rejection["reservation_id"], reservation_id);
    assert_eq!(rejection["incident_id"], incident_id);
    assert_eq!(
        rejection["resolving_worktree_id"],
        resolution_event["actor"]["worktree"]
    );
    assert_eq!(
        rejection["resolving_coordination_run_id"],
        resolution_event["actor"]["run"]
    );
    assert_eq!(
        rejection["resolution_event_id"],
        resolution_event["event_id"]
    );
    assert_eq!(rejection["resolved_at"], resolution_event["at"]);
    assert_eq!(envelope["blocked_by"], serde_json::json!([]));
}

/// The straying edit stays on disk, so a disposition has to settle the overlap for good.
fn assert_resolution_silences_the_same_overlap(
    incursion_repository: &TempDir,
    subject_id: &str,
    original_incident_id: &str,
) {
    let observed_after_resolution = drift(
        incursion_repository.path(),
        &["--full", "--reservation", subject_id],
    );
    assert_eq!(observed_after_resolution.status.code(), Some(0));
    let incident_ids = journal_events(incursion_repository.path(), "incursion")
        .into_iter()
        .map(|event| {
            event["incident_id"]
                .as_str()
                .expect("incursion should carry an incident id")
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        incident_ids,
        vec![original_incident_id.to_owned()],
        "an answered incursion must not be raised again for the same overlap"
    );
}

/// A real foreign-path commit made after the subject and holder reservations were claimed.
struct CommittedIncursionFixture {
    repository:         TempDir,
    _subject_directory: TempDir,
    subject_root:       PathBuf,
    subject_id:         String,
    holder_id:          String,
    entering_commit:    String,
}

impl CommittedIncursionFixture {
    fn new() -> Self {
        let subject_directory = tempdir().expect("subject worktree parent should exist");
        let repository =
            COMMITTED_INCURSION.instantiate_with_external_worktrees(subject_directory.path());
        let CommittedIncursionHistory {
            subject_root,
            subject_id,
            holder_id,
            entering_commit,
        } = recorded_history::read(repository.path());
        Self {
            repository,
            _subject_directory: subject_directory,
            subject_root,
            subject_id,
            holder_id,
            entering_commit,
        }
    }

    fn observe(&self) -> Output {
        run_berth_with_run(
            &self.subject_root,
            &[
                "drift",
                "--full",
                "--reservation",
                &self.subject_id,
                "--json",
            ],
            SECOND_RUN,
        )
    }

    fn observe_and_resolve(&self) {
        let observed = self.observe();
        let envelope = json_output(&observed);
        assert_eq!(envelope["status"], "incursion", "{envelope}");
        let effects = incursion_effects(&envelope);
        // Committed evidence must remain visible even if the path is also dirty.
        assert_entering_commit(
            &incursion_for(&effects, "shared/entered.txt"),
            &self.entering_commit,
        );
        assert_success(&run_berth_with_run(
            &self.subject_root,
            &["resolve", &self.subject_id, "--every-incursion", "--json"],
            SECOND_RUN,
        ));
    }

    fn add_holder(&self, root: &Path) {
        // Resolving the entry acquires its path for the subject as well. Answer both holders.
        claim_with_overlap_answer(
            root,
            "tree:shared",
            THIRD_RUN,
            &[
                "--after",
                &self.holder_id,
                "--after",
                &self.subject_id,
                "--overlap-why",
                "join the reviewed shared edit",
            ],
        );
    }

    fn incident_count(&self) -> usize { journal_events(self.repository.path(), "incursion").len() }
}

/// The two journal layouts predating commit-keyed coverage.
#[derive(Clone, Copy)]
enum LegacyIncursionLayout {
    PairedPaths,
    IndependentPathsAndHolders,
}

fn assert_legacy_incursion_coverage(layout: LegacyIncursionLayout) {
    let fixture = CommittedIncursionFixture::new();
    fixture.observe_and_resolve();
    let mut events = read_journal(fixture.repository.path());
    for event in events.iter_mut().filter(|event| event["op"] == "incursion") {
        let fields = event.as_object_mut().expect("journal record");
        match layout {
            LegacyIncursionLayout::PairedPaths => {
                for path in fields
                    .get_mut("blocked_paths")
                    .expect("paired paths")
                    .as_array_mut()
                    .expect("paths")
                {
                    path.as_object_mut()
                        .expect("path record")
                        .remove("coverage");
                }
            },
            LegacyIncursionLayout::IndependentPathsAndHolders => {
                fields.remove("blocked_paths");
                fields.insert(
                    "paths".to_owned(),
                    serde_json::json!(["shared/entered.txt"]),
                );
                fields.insert(
                    "foreign_reservation_ids".to_owned(),
                    serde_json::json!([fixture.holder_id]),
                );
            },
        }
    }
    let journal = events.iter().fold(String::new(), |mut journal, event| {
        writeln!(journal, "{event}").expect("journal event formats");
        journal
    });
    fs::write(fixture.repository.path().join(JOURNAL_PATH), journal)
        .expect("legacy journal writes");
    fs::remove_file(fixture.repository.path().join(PROJECTION_PATH))
        .expect("replay projection removes");
    // Old answers cover new commits too, as long as the holders remain a subset.
    commit_entering_path(
        &fixture.subject_root,
        "shared/entered.txt",
        "later legacy entry\n",
    );
    assert_success(&fixture.observe());
    assert_eq!(fixture.incident_count(), 1);

    let (_directory, added_holder) = foreign_worktree(&fixture.repository, "legacy-new-holder");
    dirty_source(&added_holder, "shared/entered.txt");
    fixture.add_holder(&added_holder);
    let observed = fixture.observe();
    assert_eq!(
        json_output(&observed)["status"],
        "incursion",
        "legacy coverage must still depend on holders"
    );
    assert_eq!(fixture.incident_count(), 2);
}

fn integrated_merge_fixture() -> (IntegrationRepository, PathBuf, String) {
    let repo = IntegrationRepository::from_recorded_template(INTEGRATED_MERGE);
    let IntegratedMerge {
        lane,
        reservation_id,
    } = recorded_history::read(repo.root());
    (repo, lane, reservation_id)
}

fn configure_local_target_upstream(root: &Path, tip: &str) {
    git(
        root,
        &[
            "config",
            "remote.origin.url",
            "/no-network-for-incursion-tests",
        ],
    );
    git(
        root,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    git(root, &["config", "branch.main.remote", "origin"]);
    git(root, &["config", "branch.main.merge", "refs/heads/main"]);
    git(root, &["update-ref", "refs/remotes/origin/main", tip]);
    assert_eq!(
        git_stdout(root, &["rev-parse", "main@{upstream}"]).trim(),
        tip,
        "the fixture must configure a locally readable upstream"
    );
}

fn assert_local_target_fallback(fixture: &CommittedIncursionFixture) {
    commit_entering_path(
        fixture.repository.path(),
        "shared/local.txt",
        "local target work\n",
    );
    merge_without_hooks(&fixture.subject_root, "main");
    let observed = fixture.observe();
    let envelope = json_output(&observed);
    assert_eq!(envelope["status"], "incursion", "{envelope}");
    let effects = incursion_effects(&envelope);
    assert_eq!(
        effects.len(),
        1,
        "only the lane's own entry remains: {envelope}"
    );
    let entering = incursion_for(&effects, "shared/entered.txt");
    assert_eq!(entering["paths"], serde_json::json!(["shared/entered.txt"]));
    assert_eq!(entering["commits"][0]["commit"], fixture.entering_commit);
    assert_eq!(entering["commits"][0]["origin"], "phase_authored");
}

/// Assert the refused run's entry into the incumbent's scopes is reported, and only reported.
///
/// The git hook renders text, so the same observation is read again as JSON. Nothing was
/// published for it -- a blocking report withholds the fingerprint -- so the second read
/// observes the same entry and, holding no reservation to be a subject of, journals nothing
/// for it either time.
fn assert_the_refused_entry_is_reported_but_not_journalled(
    repository_root: &Path,
    holder_id: &str,
) {
    let reported = post_commit_drift_under_run(repository_root, SECOND_RUN);
    let reported_envelope = json_output(&reported);
    let entry = &reported_envelope["payload"]["data"]["widening"];

    assert_eq!(
        reported_envelope["status"], "incursion",
        "the refused run's entry into the holder's scopes is the report's headline: \
         {reported_envelope}"
    );
    assert_eq!(entry["status"], "post_write_incursion");
    assert_eq!(entry["paths"], serde_json::json!(["held.txt"]));
    assert_eq!(entry["conflicts"][0]["reservation_id"], holder_id);
    assert_eq!(
        reported_envelope["blocked_by"],
        serde_json::json!([holder_id]),
        "the reported incursion names the holder as the blocking reservation: \
         {reported_envelope}"
    );
    assert_eq!(
        reported_envelope["payload"]["data"]["scope_acquisition"]["status"],
        "refused_to_second_run",
        "one report states both the entry it observed and the berth it was refused: \
         {reported_envelope}"
    );
    assert!(
        read_journal(repository_root)
            .into_iter()
            .all(|event| event["op"] != "incursion"),
        "reporting the entry a second time still journals no incident for a run that holds \
         no reservation to record one against"
    );
}

/// Assert another worktree is refused nothing and its entry is recorded against its holder.
fn assert_a_foreign_worktree_entry_is_recorded_against_its_own_reservation(
    repository_root: &Path,
    foreign_root: &Path,
    holder_id: &str,
) {
    let foreign_id = claim(foreign_root, "file:foreign.txt", THIRD_RUN);
    fs::write(foreign_root.join("held.txt"), "entered holder scope\n")
        .expect("foreign path should write");
    git(foreign_root, &["add", "held.txt"]);

    let foreign = git_output(foreign_root, &["commit", "-m", "enter the holder scope"]);
    let warning = String::from_utf8_lossy(&foreign.stderr);

    assert!(foreign.status.success());
    assert!(warning.contains("Incursion"));
    assert!(warning.contains(holder_id));
    assert!(warning.contains(&foreign_id));
    let incursion = read_journal(repository_root)
        .into_iter()
        .find(|event| event["op"] == "incursion" && event["reservation_id"] == foreign_id)
        .expect("the foreign worktree should record an incursion");
    let incident_id = incursion["incident_id"]
        .as_str()
        .expect("incursion should carry an incident id");
    assert!(warning.contains(&format!("resolve {foreign_id} --incursion {incident_id}")));
    assert_eq!(
        incursion["blocked_paths"][0]["holders"],
        serde_json::json!([holder_id])
    );
}

/// An incumbent holding `held.txt` here, which committed that path itself before a second run
/// ever arrived.
///
/// The incumbent's own commit sits inside its `phase_start..HEAD` range. That range is a commit
/// range and not an authorship record, so once a second run commits onto the same branch in the
/// same worktree, anything reading the range as what the second run wrote is handed `held.txt`
/// too. Both directions of that mistake are pinned against this one standing: the run that
/// entered nothing must not be told it entered `held.txt`, and the run that entered `held.txt`
/// must still be told so.
struct IncumbentCommitHistory {
    /// The worktree both runs stand in; owns the repository for the fixture's lifetime.
    repository: TempDir,
    /// The reservation the incumbent holds over `held.txt`.
    holder_id:  String,
}

impl IncumbentCommitHistory {
    /// Claim `held.txt` before either run commits.
    fn stand_up() -> Self {
        let repository = initialized_repository();
        let holder_id = claim(repository.path(), "file:held.txt", FIRST_RUN);
        Self {
            repository,
            holder_id,
        }
    }

    fn commit_own_scope(&self) {
        let repository = &self.repository;
        fs::write(
            repository.path().join("held.txt"),
            "the incumbent's own work\n",
        )
        .expect("holder path should write");
        git(repository.path(), &["add", "held.txt"]);
        let committed = git_output_with_environment(
            repository.path(),
            &["commit", "-m", "the incumbent commits its own scope"],
            RUN_ENVIRONMENT,
            FIRST_RUN,
        );
        assert!(
            committed.status.success(),
            "the incumbent's own commit should stand: {}",
            String::from_utf8_lossy(&committed.stderr)
        );
    }

    /// Commit one path here under a second presented run, which the occupancy rule refuses.
    fn the_second_run_commits(&self, path: &str, contents: &str) -> Output {
        fs::write(self.repository.path().join(path), contents)
            .expect("the second run's path should write");
        git(self.repository.path(), &["add", path]);
        let committed = git_output_with_environment(
            self.repository.path(),
            &["commit", "-m", "the second run commits"],
            RUN_ENVIRONMENT,
            SECOND_RUN,
        );
        assert!(
            committed.status.success(),
            "a refused post-commit check leaves the commit in place: {}",
            String::from_utf8_lossy(&committed.stderr)
        );
        committed
    }

    /// Read the same post-commit observation again as JSON, under the refused run.
    fn reported_under_the_second_run(&self) -> serde_json::Value {
        json_output(&post_commit_drift_under_run(
            self.repository.path(),
            SECOND_RUN,
        ))
    }
}

/// A refused run is told what it wrote, not what the worktree's history happens to contain.
///
/// The incumbent committed `held.txt` — its own scope — before the second run existed. The
/// second run then commits `other.txt` and nothing else. Reading the incumbent's whole
/// `phase_start..HEAD` range as the second run's writes offers `held.txt` back as a path the
/// second run entered, which it never touched.
enum RefusedCommitScope {
    BeforeIncumbentCommit,
    Unclaimed,
    Incumbent,
}

fn assert_unclaimed_commit_refusal(worktree: &IncumbentCommitHistory) {
    let repository = &worktree.repository;
    let holder_id = &worktree.holder_id;
    fs::write(repository.path().join("free.txt"), "unclaimed work\n")
        .expect("the second run's path should write");
    git(repository.path(), &["add", "free.txt"]);

    let committed = git_output_with_environment(
        repository.path(),
        &["commit", "-m", "write an unclaimed path"],
        RUN_ENVIRONMENT,
        SECOND_RUN,
    );
    let warning = String::from_utf8_lossy(&committed.stderr);

    assert!(
        committed.status.success(),
        "a refused post-commit check leaves the commit in place: {warning}"
    );
    assert!(
        warning.contains("already holds active reservation"),
        "a second run in the incumbent's worktree is refused by name even when it entered \
         nothing: {warning}"
    );
    assert!(warning.contains(holder_id.as_str()));
    assert!(warning.contains(SECOND_RUN));
    assert!(
        !warning.contains("could not complete the post-commit drift check"),
        "the check completed and the refusal withheld acquisition alone, so the committer is \
         not told the check failed: {warning}"
    );
    assert!(
        !warning.contains("cargo-berth drift --full"),
        "rerunning the check by hand under the same run earns the same refusal, so it is not \
         offered as the remedy: {warning}"
    );
}

/// Assert a refused invocation reports `HEAD` entering the incumbent's held path.
fn assert_refused_head_entry(reported: &Output, holder_id: &str) {
    assert_eq!(
        reported.status.code(),
        Some(1),
        "a real entry is a blocking drift result, not a plain usage rejection: {}",
        String::from_utf8_lossy(&reported.stdout)
    );
    let envelope = json_output(reported);
    let entry = &envelope["payload"]["data"]["widening"];
    assert_eq!(envelope["status"], "incursion", "{envelope}");
    assert_eq!(entry["status"], "post_write_incursion", "{envelope}");
    assert_eq!(
        entry["paths"],
        serde_json::json!(["held.txt"]),
        "{envelope}"
    );
    assert_eq!(
        entry["conflicts"][0]["reservation_id"], holder_id,
        "{envelope}"
    );
    assert_eq!(
        envelope["payload"]["data"]["scope_acquisition"]["rejection"]["incumbent_reservation_id"],
        holder_id,
        "{envelope}"
    );
    assert_eq!(
        envelope["blocked_by"],
        serde_json::json!([holder_id]),
        "the reported incursion names the incumbent as its blocker: {envelope}"
    );
    assert_eq!(
        envelope["payload"]["data"]["scope_acquisition"]["status"], "refused_to_second_run",
        "{envelope}"
    );
}

fn assert_ambiguous_candidate_refusal(repository: &TempDir, holder_id: &str) {
    let first_id = holder_id.to_owned();
    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);

    let refused = post_commit_drift_under_run(repository.path(), SECOND_RUN);
    let envelope = json_output(&refused);

    assert_eq!(
        envelope["status"], "scope_acquisition_refused",
        "the refusal outranks the attribution question: {envelope}"
    );
    assert_ne!(
        envelope["status"], "drift_attribution_required",
        "a refused run cannot run the command an attribution answer names: {envelope}"
    );
    assert_eq!(
        refused.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{envelope}"
    );
    assert_eq!(
        envelope["payload"]["data"]["scope_acquisition"]["status"], "refused_to_second_run",
        "{envelope}"
    );
    let incumbent =
        envelope["payload"]["data"]["scope_acquisition"]["rejection"]["incumbent_reservation_id"]
            .as_str()
            .expect("a refusal names the incumbent it was refused for");
    assert!(
        incumbent == first_id || incumbent == second_id,
        "the incumbent is one of this worktree's holders: {envelope}"
    );
}

enum RefusedConfigurationCase {
    Direct,
    InstalledHook,
    MultipleCandidates,
}

/// What a drift widening recorded about the holder its subject's scopes overlap.
#[derive(Debug, Eq, PartialEq)]
enum RecordedWidenAuthorization {
    /// The widening bound no foreign overlap, so no answer was required of it.
    NoOverlapAnswerRequired,
    /// Earlier answers cover the overlap, and the widen names every holder they cover.
    ExistingAnswersCover {
        overlaps: Vec<(String, Vec<String>)>,
    },
    /// The overlap is foreign and unanswered, so no widen was recorded at all.
    RefusedPendingAnOverlapAnswer,
}

/// Whether the holder still blocked a foreign edit when the widening was decided.
///
/// A holder the projection has stopped treating as blocking is skipped before foreignness is
/// ever asked, so a permissive arm of this test would record nothing for a reason that has
/// nothing to do with the rule under test.
#[derive(Debug, Eq, PartialEq)]
enum HolderEditBlocking {
    BlocksAForeignEdit,
    DoesNotBlockAForeignEdit,
}

struct WideningOverAHolder {
    holder_id:       String,
    holder_blocking: HolderEditBlocking,
    authorization:   RecordedWidenAuthorization,
}

/// Widen one subject whose scopes overlap a holder standing as `standing` describes.
///
/// Every arm uses the same shapes: the holder covers `shared/held.txt`, the subject covers
/// `tree:shared` around it, and the subject widens onto an unclaimed `outside.txt`. Only the
/// holder's worktree and state differ, so the recorded authorization differs for one reason.
fn widening_over_an_overlapped_holder(standing: OverlappedHolderStanding) -> WideningOverAHolder {
    let template = match standing {
        OverlappedHolderStanding::HereAwaitingIntegration => {
            HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_CHECKPOINT
        },
        OverlappedHolderStanding::HereUnderAnEngineIssuedIdentity => {
            HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_ENGINE
        },
        OverlappedHolderStanding::InAnotherWorktreeUnderAPresentedRun => {
            HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_FOREIGN
        },
    };
    let repository = template.instantiate();
    let WideningOverAnOverlappedHolderHistory {
        holder_id,
        subject_id,
        probe_root,
    } = recorded_history::read(repository.path());
    let holder_blocking = holder_edit_blocking(&probe_root, "file:shared/held.txt", &holder_id);
    fs::write(repository.path().join("outside.txt"), "new scope\n")
        .expect("new scope path should write");

    let widened = run_berth_with_run(
        repository.path(),
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        SECOND_RUN,
    );

    assert!(
        widened.status.success(),
        "drift failed for {standing:?}: {}{}",
        String::from_utf8_lossy(&widened.stdout),
        String::from_utf8_lossy(&widened.stderr)
    );
    let authorization = read_journal(repository.path())
        .into_iter()
        .find(|event| event["op"] == "widen" && event["reservation_id"] == subject_id)
        .map_or(
            RecordedWidenAuthorization::RefusedPendingAnOverlapAnswer,
            |widen| recorded_widen_authorization(&widen["authorization"]),
        );
    WideningOverAHolder {
        holder_id,
        holder_blocking,
        authorization,
    }
}

/// Read one widen event's recorded authorization as the answer question it settles.
fn recorded_widen_authorization(authorization: &serde_json::Value) -> RecordedWidenAuthorization {
    let kind = authorization["kind"]
        .as_str()
        .expect("a widen should record an authorization kind");
    if kind == "no_conflict" {
        return RecordedWidenAuthorization::NoOverlapAnswerRequired;
    }
    assert_eq!(
        kind, "existing_answers_cover_every_overlap",
        "this fixture answers overlaps only by existing coverage: {authorization}"
    );
    RecordedWidenAuthorization::ExistingAnswersCover {
        overlaps: authorization["overlaps"]
            .as_array()
            .expect("covered overlaps should be an array")
            .iter()
            .map(|overlap| {
                (
                    overlap["reservation_id"]
                        .as_str()
                        .expect("an authorized overlap should name its holder")
                        .to_owned(),
                    overlap["scopes"]
                        .as_array()
                        .expect("an authorized overlap should name its scopes")
                        .iter()
                        .map(|scope| {
                            scope["path"]
                                .as_str()
                                .expect("scope path should be text")
                                .to_owned()
                        })
                        .collect(),
                )
            })
            .collect(),
    }
}

/// Ask a third worktree whether the named holder still refuses it the holder's own path.
fn holder_edit_blocking(probe_root: &Path, scope: &str, holder_id: &str) -> HolderEditBlocking {
    let probed = run_berth_with_run(probe_root, &["check", scope, "--json"], THIRD_RUN);
    let blocked_by_the_holder = json_output(&probed)["blocked_by"]
        .as_array()
        .is_some_and(|holders| holders.iter().any(|holder| holder == holder_id));
    if probed.status.code() == Some(1) && blocked_by_the_holder {
        HolderEditBlocking::BlocksAForeignEdit
    } else {
        HolderEditBlocking::DoesNotBlockAForeignEdit
    }
}

struct TracedDrift {
    output:     Output,
    trace_path: PathBuf,
    _directory: TempDir,
}

struct DifferentialAttributionRepository {
    _repository_lifetime:       TempDir,
    _side_worktree_lifetime:    TempDir,
    _subject_worktree_lifetime: TempDir,
    trunk_root:                 PathBuf,
    subject_root:               PathBuf,
    phase_start:                String,
    subject_reservation_id:     String,
}

fn prepare_differential_attribution_repository() -> DifferentialAttributionRepository {
    let repository = initialized_repository();
    let trunk_root = repository.path().to_path_buf();
    fs::create_dir_all(trunk_root.join("held")).expect("held directory should exist");
    for (path, contents) in [
        ("conflict-driver.txt", "base\n"),
        ("held/deleted.txt", "delete me\n"),
        ("held/rename-old.txt", "rename me\n"),
    ] {
        fs::write(trunk_root.join(path), contents).expect("differential base path should write");
    }
    git(&trunk_root, &["add", "-A"]);
    GIT.run_without_hooks(
        &trunk_root,
        ["commit", "--quiet", "-m", "differential base"],
    );
    let side_worktree_lifetime = tempdir().expect("side worktree parent should exist");
    let side_root = add_worktree(
        &trunk_root,
        side_worktree_lifetime.path(),
        "differential-side",
    );
    let (subject_worktree_lifetime, subject_root) =
        foreign_worktree(&repository, "differential-subject");
    for path in differential_attribution_paths() {
        dirty_source(&trunk_root, &path);
    }
    claim(&trunk_root, "tree:held", FIRST_RUN);
    fs::write(subject_root.join("anchor-advance.txt"), "anchor advance\n")
        .expect("anchor advance should write");
    git(&subject_root, &["add", "anchor-advance.txt"]);
    GIT.run_without_hooks(
        &subject_root,
        ["commit", "--quiet", "-m", "advance past side branch point"],
    );
    let phase_start = git_stdout(&subject_root, &["rev-parse", "HEAD"]);
    let subject_reservation_id = claim(&subject_root, "file:own.txt", SECOND_RUN);
    fs::write(side_root.join("held/merged.txt"), "merged side work\n")
        .expect("merged path should write");
    git(&side_root, &["add", "held/merged.txt"]);
    GIT.run_without_hooks(
        &side_root,
        ["commit", "--quiet", "-m", "side branch held path"],
    );
    merge_without_hooks(&subject_root, "differential-side");
    DifferentialAttributionRepository {
        _repository_lifetime: repository,
        _side_worktree_lifetime: side_worktree_lifetime,
        _subject_worktree_lifetime: subject_worktree_lifetime,
        trunk_root,
        subject_root,
        phase_start,
        subject_reservation_id,
    }
}

fn commit_path_encoding_history(subject_root: &Path) {
    for (path, contents) in [
        ("held/tab\tname.txt", "tab path\n"),
        ("held/line\nname.txt", "newline path\n"),
        ("held/café.txt", "non-ASCII path\n"),
    ] {
        fs::write(subject_root.join(path), contents).expect("encoded path should write");
    }
    git(
        subject_root,
        &["mv", "held/rename-old.txt", "held/rename-new.txt"],
    );
    fs::remove_file(subject_root.join("held/deleted.txt")).expect("deleted path should remove");
    git(subject_root, &["add", "-A"]);
    GIT.run_without_hooks(
        subject_root,
        [
            "commit",
            "--quiet",
            "-m",
            "path encoding rename and deletion",
        ],
    );
}

fn commit_conflict_resolution_only_history(trunk_root: &Path, subject_root: &Path) {
    fs::write(trunk_root.join("conflict-driver.txt"), "main side\n")
        .expect("main conflict side should write");
    git(trunk_root, &["add", "conflict-driver.txt"]);
    GIT.run_without_hooks(
        trunk_root,
        ["commit", "--quiet", "-m", "main conflict side"],
    );
    fs::write(subject_root.join("conflict-driver.txt"), "subject side\n")
        .expect("subject conflict side should write");
    git(subject_root, &["add", "conflict-driver.txt"]);
    GIT.run_without_hooks(
        subject_root,
        ["commit", "--quiet", "-m", "subject conflict side"],
    );
    merge_into_conflict(subject_root, "main");
    fs::write(subject_root.join("conflict-driver.txt"), "resolved\n")
        .expect("conflict resolution should write");
    fs::write(
        subject_root.join("held/conflict-only.txt"),
        "merge result\n",
    )
    .expect("merge-only held path should write");
    git(subject_root, &["add", "-A"]);
    GIT.run_without_hooks(
        subject_root,
        ["commit", "--quiet", "-m", "resolve with held path"],
    );
}

fn differential_attribution_paths() -> Vec<String> {
    [
        "held/café.txt",
        "held/conflict-only.txt",
        "held/deleted.txt",
        "held/line\nname.txt",
        "held/merged.txt",
        "held/rename-new.txt",
        "held/rename-old.txt",
        "held/tab\tname.txt",
    ]
    .map(str::to_owned)
    .to_vec()
}

struct UnreadablePhaseStartReservation {
    reservation_id: String,
    phase_start:    String,
}

fn create_valid_anchor_reservations(
    repository_root: &Path,
    reservation_count: usize,
) -> Vec<String> {
    (0..reservation_count)
        .map(|index| {
            let path = format!("valid-{index}.txt");
            let reservation_id = claim(repository_root, &format!("file:{path}"), SECOND_RUN);
            fs::write(repository_root.join(&path), format!("valid {index}\n"))
                .expect("valid phase path should write");
            git(repository_root, &["add", &path]);
            GIT.run_without_hooks(
                repository_root,
                ["commit", "--quiet", "-m", &format!("valid phase {index}")],
            );
            reservation_id
        })
        .collect()
}

fn claim_independent_history_reservation(
    repository_root: &Path,
    configuration_source_root: &Path,
    return_branch: &str,
) -> String {
    GIT.run_without_hooks(
        repository_root,
        ["switch", "--quiet", "--orphan", "independent-history"],
    );
    GIT.run_without_hooks(repository_root, ["clean", "-d", "-f", "-x"]);
    fs::create_dir_all(repository_root.join(".claude/config"))
        .expect("independent configuration directory should exist");
    fs::copy(
        configuration_source_root.join(CONFIGURATION_PATH),
        repository_root.join(CONFIGURATION_PATH),
    )
    .expect("independent history should copy berth configuration");
    fs::write(
        repository_root.join("independent.txt"),
        "independent root\n",
    )
    .expect("independent root should write");
    git(repository_root, &["add", "-A"]);
    GIT.run_without_hooks(
        repository_root,
        ["commit", "--quiet", "-m", "independent root"],
    );
    let reservation_id = claim(repository_root, "file:independent-owned.txt", SECOND_RUN);
    GIT.run_without_hooks(repository_root, ["switch", "--quiet", return_branch]);
    GIT.run_without_hooks(
        repository_root,
        [
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            "--allow-unrelated-histories",
            "independent-history",
        ],
    );
    reservation_id
}

fn claim_stale_anchor_reservation(repository_root: &Path) -> String {
    let stale_parent = git_stdout(repository_root, &["rev-parse", "HEAD"]);
    fs::write(repository_root.join("stale-anchor.txt"), "stale\n")
        .expect("stale anchor path should write");
    git(repository_root, &["add", "stale-anchor.txt"]);
    GIT.run_without_hooks(repository_root, ["commit", "--quiet", "-m", "stale anchor"]);
    let stale_phase_start = git_stdout(repository_root, &["rev-parse", "HEAD"]);
    GIT.run_without_hooks(
        repository_root,
        [
            "update-ref",
            "refs/test/cargo-berth-stale-anchor",
            &stale_phase_start,
        ],
    );
    let reservation_id = claim(repository_root, "file:stale-owned.txt", SECOND_RUN);
    GIT.run_without_hooks(
        repository_root,
        ["reset", "--hard", "--quiet", &stale_parent],
    );
    reservation_id
}

fn claim_unreadable_phase_start_reservation(
    repository_root: &Path,
) -> UnreadablePhaseStartReservation {
    let phase_start_parent = git_stdout(repository_root, &["rev-parse", "HEAD"]);
    fs::write(repository_root.join("missing-anchor.txt"), "missing\n")
        .expect("missing anchor path should write");
    git(repository_root, &["add", "missing-anchor.txt"]);
    GIT.run_without_hooks(
        repository_root,
        ["commit", "--quiet", "-m", "missing anchor"],
    );
    let phase_start = git_stdout(repository_root, &["rev-parse", "HEAD"]);
    let reservation_id = claim(repository_root, "file:missing-owned.txt", SECOND_RUN);
    GIT.run_without_hooks(
        repository_root,
        ["reset", "--hard", "--quiet", &phase_start_parent],
    );
    // The claim also records this checkout's HEAD for the other reservations.
    let recorded_heads = git_stdout(
        repository_root,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "--points-at",
            &phase_start,
            "refs/cargo-berth/heads/",
        ],
    );
    for reference in recorded_heads.lines() {
        git(repository_root, &["update-ref", "-d", reference]);
    }
    delete_reservation_retention_and_prune(repository_root, &reservation_id);
    let object_status = git_output(
        repository_root,
        &["cat-file", "-e", &format!("{phase_start}^{{commit}}")],
    );
    assert!(!object_status.status.success());
    UnreadablePhaseStartReservation {
        reservation_id,
        phase_start,
    }
}

#[derive(Debug, Eq, PartialEq)]
struct ReferenceIncursionCommit {
    subject: String,
    paths:   BTreeSet<String>,
}

fn per_path_incursion_attribution(
    repository_root: &Path,
    phase_start: &str,
    paths: &[String],
) -> BTreeMap<String, ReferenceIncursionCommit> {
    let range = format!("{phase_start}..HEAD");
    let unit_line = git_stdout(repository_root, &["rev-list", "--first-parent", &range]);
    let unit_commits = unit_line.lines().collect::<BTreeSet<_>>();
    let mut commits = BTreeMap::new();
    for path in paths {
        let literal_path = format!(":(top,literal){path}");
        let output = git_output(
            repository_root,
            &["log", "--format=%H%x1f%s", &range, "--", &literal_path],
        );
        assert!(
            output.status.success(),
            "per-path reference failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).expect("per-path log should be UTF-8");
        for line in text.lines() {
            let (commit, subject) = line
                .split_once('\u{1f}')
                .expect("per-path log should delimit commit and subject");
            if !unit_commits.contains(commit) {
                continue;
            }
            let entry =
                commits
                    .entry(commit.to_owned())
                    .or_insert_with(|| ReferenceIncursionCommit {
                        subject: subject.to_owned(),
                        paths:   BTreeSet::new(),
                    });
            assert_eq!(entry.subject, subject);
            entry.paths.insert(path.clone());
        }
    }
    commits
}

fn reported_incursion_attribution(
    envelope: &serde_json::Value,
    reservation_id: &str,
) -> BTreeMap<String, ReferenceIncursionCommit> {
    let results = envelope["payload"]["data"]["results"]
        .as_array()
        .expect("drift should report reservation results");
    result_incursion_commits(results, reservation_id)
        .iter()
        .map(|commit| {
            let object_id = commit["commit"]
                .as_str()
                .expect("reported commit should name an object")
                .to_owned();
            let subject = commit["subject"]
                .as_str()
                .expect("reported commit should name a subject")
                .to_owned();
            let paths = commit["paths"]
                .as_array()
                .expect("reported commit should name paths")
                .iter()
                .map(|path| {
                    path.as_str()
                        .expect("reported commit path should be text")
                        .to_owned()
                })
                .collect();
            (object_id, ReferenceIncursionCommit { subject, paths })
        })
        .collect()
}

fn result_incursion_commits<'results>(
    results: &'results [serde_json::Value],
    reservation_id: &str,
) -> &'results [serde_json::Value] {
    results
        .iter()
        .find(|result| result["reservation_id"] == reservation_id)
        .and_then(|result| result["effects"].as_array())
        .and_then(|effects| effects.iter().find(|effect| effect["kind"] == "incursion"))
        .and_then(|effect| effect["commits"].as_array())
        .map(Vec::as_slice)
        .expect("reservation should report incursion commits")
}

fn delete_reservation_retention_and_prune(repository_root: &Path, reservation_id: &str) {
    let retention_ref = format!("refs/cargo-berth/reservations/{reservation_id}");
    GIT.run_without_hooks(repository_root, ["update-ref", "-d", &retention_ref]);
    git(
        repository_root,
        &["reflog", "expire", "--expire=now", "--all"],
    );
    // These fixtures create loose objects. Prune the unreachable commit directly;
    // `gc` also repacks reachable history and starts about 30 more Git processes.
    git(repository_root, &["prune", "--expire=now"]);
}

impl TracedDrift {
    fn commands(&self) -> Vec<String> {
        fs::read_to_string(&self.trace_path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn fingerprint_commands(&self) -> Vec<String> {
        let mut commands = self
            .commands()
            .into_iter()
            .filter(|command| {
                matches!(
                    command.as_str(),
                    "diff" | "diff-tree" | "status" | "ls-files"
                )
            })
            .collect::<Vec<_>>();
        commands.sort();
        commands
    }
}

fn traced_drift(repository_root: &Path, arguments: &[&str]) -> TracedDrift {
    drift_with_git_wrapper(repository_root, arguments, TRACING_GIT_WRAPPER)
}

fn drift_with_git_wrapper(
    repository_root: &Path,
    arguments: &[&str],
    wrapper: &str,
) -> TracedDrift {
    drift_with_git_environment(repository_root, arguments, wrapper, &[])
}

fn drift_with_git_environment(
    repository_root: &Path,
    arguments: &[&str],
    wrapper: &str,
    environment: &[(&str, &str)],
) -> TracedDrift {
    let directory = fixture_tempdir("drift-wrapper-");
    let wrapper_path = directory.path().join(GIT_BINARY);
    let trace_path = directory.path().join("trace");
    DirectorySnapshot::write_shared_shell_script(&wrapper_path, wrapper);
    let original_path = std::env::var_os("PATH").expect("test PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(directory.path().to_path_buf())
            .chain(std::env::split_paths(&original_path)),
    )
    .expect("wrapped PATH should join");
    let mut command_arguments = vec!["drift"];
    command_arguments.extend_from_slice(arguments);
    command_arguments.push("--json");
    let mut command = berth_command(env!("CARGO_BIN_EXE_cargo-berth"));
    for &(name, value) in environment {
        command.env(name, value);
    }
    let output = command
        .args(command_arguments)
        .current_dir(repository_root)
        .env("PATH", wrapped_path)
        .env(REAL_GIT_ENVIRONMENT, git_binary())
        .env(TRACE_ENVIRONMENT, &trace_path)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .output()
        .expect("traced drift should run");
    TracedDrift {
        output,
        trace_path,
        _directory: directory,
    }
}

fn assert_batched_full_attribution_commands(commands: &[String]) {
    assert_eq!(
        commands
            .iter()
            .filter(|command| command.as_str() == "rev-list")
            .count(),
        0,
        "ordinary phase-range ancestry is read in process",
    );
    assert!(!commands.iter().any(|command| command == "metadata"));
}

fn assert_no_phase_ancestry_or_metadata_command(commands: &[String]) {
    assert!(!commands.iter().any(|command| command == "rev-list"));
    assert!(!commands.iter().any(|command| command == "metadata"));
}

/// Initialize berth while leaving its repository configuration as an untracked path.
fn repository_with_uncommitted_berth_configuration() -> TempDir {
    let repository = scratch_repository();
    assert!(
        run_berth(repository.path(), &["init", "--json"])
            .status
            .success()
    );
    // Reproduce repositories initialized before init excluded its configuration.
    fs::remove_file(repository.path().join(".git/info/exclude"))
        .expect("configuration exclude should remove for the legacy fixture");
    let untracked = git_stdout(
        repository.path(),
        &["status", "--short", "--untracked-files=all"],
    );
    assert!(
        untracked
            .lines()
            .any(|line| line == format!("?? {CONFIGURATION_PATH}")),
        "init's configuration should remain the fixture's untracked change: {untracked}"
    );
    repository
}

fn scratch_repository() -> TempDir {
    let repository = tempdir().expect("temporary repository should exist");
    build_scratch_repository(repository.path());
    repository
}

fn add_worktree(repository_root: &Path, parent: &Path, branch: &str) -> PathBuf {
    let root = parent.join(branch);
    GIT.add_worktree_without_hooks(repository_root, &root, branch, "HEAD");
    root
}

fn claim_with_session(repository_root: &Path, scope: &str, run: &str, session_id: &str) -> String {
    let claimed = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args([
            "claim",
            scope,
            "--run",
            run,
            "--why",
            "test mapped work",
            "--json",
        ])
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(POST_COMMIT_ENVIRONMENT)
        .env(SESSION_ENVIRONMENT, session_id)
        .output()
        .expect("mapped claim should run");
    assert!(claimed.status.success(), "{claimed:?}");
    json_output(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("claim should return a reservation id")
        .to_owned()
}

/// Claim under only `CLAUDE_CODE_SESSION_ID`, as a Claude Code session's own command does.
fn claim_with_claude_code_session(
    repository_root: &Path,
    scope: &str,
    run: &str,
    session_id: &str,
) -> String {
    let claimed = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args([
            "claim",
            scope,
            "--run",
            run,
            "--why",
            "test Claude Code session work",
            "--json",
        ])
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(POST_COMMIT_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, session_id)
        .output()
        .expect("Claude Code session claim should run");
    assert!(
        claimed.status.success(),
        "claim failed: {}",
        String::from_utf8_lossy(&claimed.stdout)
    );
    json_output(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("claim should return a reservation id")
        .to_owned()
}

fn drift(repository_root: &Path, arguments: &[&str]) -> Output {
    let mut command_arguments = vec!["drift"];
    command_arguments.extend_from_slice(arguments);
    command_arguments.push("--json");
    run_berth(repository_root, &command_arguments)
}

fn resolve_incursion(repository_root: &Path, reservation_id: &str, incident_id: &str) -> Output {
    run_berth(
        repository_root,
        &[
            "resolve",
            reservation_id,
            "--incursion",
            incident_id,
            "--json",
        ],
    )
}

fn text_post_commit_drift(repository_root: &Path, arguments: &[&str]) -> Output {
    let mut command_arguments = vec!["drift", "--full"];
    command_arguments.extend_from_slice(arguments);
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(command_arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(POST_COMMIT_ENVIRONMENT, "1")
        .output()
        .expect("text post-commit drift should run")
}

fn post_commit_drift_with_session(repository_root: &Path, session_id: &str) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["drift", "--full", "--json"])
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env(POST_COMMIT_ENVIRONMENT, "1")
        .env(SESSION_ENVIRONMENT, session_id)
        .output()
        .expect("mapped post-commit drift should run")
}

fn fingerprint_cache(repository_root: &Path) -> PathBuf {
    fs::read_dir(repository_root.join(".git/cargo-berth"))
        .expect("ledger directory should read")
        .filter_map(Result::ok)
        .find(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("drift-fingerprint-"))
        })
        .expect("fingerprint cache should exist")
        .path()
}

/// Which coordination run makes the commit that enters another worktree's scopes.
#[derive(Clone, Copy)]
enum CommittingRun {
    /// A second presented run, which the occupancy rule refuses a berth of its own.
    ASecondPresentedRun,
    /// No run of its own, so the worktree's incumbent is the party that committed.
    TheIncumbent,
}

/// What a commit entering another worktree's scopes left in the journal.
struct CrossWorktreeEntry {
    /// The reservation the other worktree holds over the entered path.
    foreign_id: String,
    /// Every incursion the commit recorded.
    incursions: Vec<serde_json::Value>,
}

impl CrossWorktreeEntry {
    /// Whether some incursion names the other worktree's holder as a party entered.
    fn names_the_foreign_holder(&self) -> bool {
        self.incursions.iter().any(|incursion| {
            incursion["blocked_paths"]
                .as_array()
                .is_some_and(|blocked| {
                    blocked.iter().any(|entry| {
                        entry["holders"].as_array().is_some_and(|holders| {
                            holders.iter().any(|held| held == &self.foreign_id)
                        })
                    })
                })
        })
    }
}

/// Commit into a second worktree's scopes under the named run and report what it recorded.
struct ForeignEntryFixture {
    repository:     TempDir,
    _worktrees:     TempDir,
    foreign_id:     String,
    initial_ledger: LedgerSnapshot,
    base:           String,
}

impl ForeignEntryFixture {
    fn new() -> Self {
        let repository = initialized_repository();
        git(
            repository.path(),
            &["checkout", "--quiet", "-b", "entry-subject"],
        );
        let worktrees = tempdir().expect("worktree parent should exist");
        let foreign_root = add_worktree(repository.path(), worktrees.path(), "foreign");
        dirty_source(&foreign_root, "shared/s.txt");
        let foreign_id = claim(&foreign_root, "tree:shared", THIRD_RUN);
        claim(repository.path(), "file:held.txt", FIRST_RUN);
        let initial_ledger = LedgerSnapshot::capture(repository.path());
        let base = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
        Self {
            repository,
            _worktrees: worktrees,
            foreign_id,
            initial_ledger,
            base,
        }
    }

    fn commit_entry(&self, committing_run: CommittingRun) -> CrossWorktreeEntry {
        let repository = &self.repository;
        GIT.run_without_hooks(repository.path(), ["reset", "--hard", &self.base]);
        self.initial_ledger.restore(repository.path());
        fs::create_dir_all(repository.path().join("shared"))
            .expect("shared directory should exist");
        fs::write(
            repository.path().join("shared/s.txt"),
            "entered the other worktree\n",
        )
        .expect("entered path should write");
        git(repository.path(), &["add", "shared/s.txt"]);

        let committed = match committing_run {
            CommittingRun::ASecondPresentedRun => git_output_with_environment(
                repository.path(),
                &["commit", "-m", "enter the other worktree"],
                RUN_ENVIRONMENT,
                SECOND_RUN,
            ),
            CommittingRun::TheIncumbent => git_output(
                repository.path(),
                &["commit", "-m", "enter the other worktree"],
            ),
        };
        assert!(
            committed.status.success(),
            "a reported entry never removes the commit: {}",
            String::from_utf8_lossy(&committed.stderr)
        );
        let incursions = journal_events(repository.path(), "incursion");
        CrossWorktreeEntry {
            foreign_id: self.foreign_id.clone(),
            incursions,
        }
    }
}

/// The journal and its projection at one moment, so an interleaving can be staged.
struct LedgerSnapshot {
    journal:    Vec<u8>,
    projection: Vec<u8>,
}

impl LedgerSnapshot {
    fn capture(repository_root: &Path) -> Self {
        Self {
            journal:    fs::read(repository_root.join(JOURNAL_PATH)).expect("journal should read"),
            projection: fs::read(repository_root.join(PROJECTION_PATH))
                .expect("projection should read"),
        }
    }

    fn restore(&self, repository_root: &Path) {
        fs::write(repository_root.join(JOURNAL_PATH), &self.journal)
            .expect("journal should restore");
        fs::write(repository_root.join(PROJECTION_PATH), &self.projection)
            .expect("projection should restore");
    }
}

/// Roll the ledger back to the state a worktree no run has claimed in would present.
fn stage_an_unoccupied_ledger(repository_root: &Path) {
    fs::write(repository_root.join(JOURNAL_PATH), b"").expect("journal should stage empty");
    let projection_path = repository_root.join(PROJECTION_PATH);
    if projection_path.exists() {
        fs::remove_file(projection_path).expect("projection should stage empty");
    }
}

/// Block until the spawned run reports that it is waiting on the mutation lock.
fn wait_until_held_at_the_mutation_lock(waiting_path: &Path) {
    let reached_the_lock = (0..MUTATION_LOCK_WAIT_ATTEMPTS).any(|_| {
        if waiting_path.is_file() {
            return true;
        }
        thread::sleep(POLL_INTERVAL);
        false
    });
    assert!(
        reached_the_lock,
        "the second run should reach the mutation lock and report waiting on it"
    );
}

/// Count the claims the journal records, the acquisition a refused run must not make.
fn claim_event_count(repository_root: &Path) -> usize {
    journal_events(repository_root, "claim").len()
}

fn post_commit_drift_under_run(repository_root: &Path, run: &str) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["drift", "--full", "--json"])
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(POST_COMMIT_ENVIRONMENT, "1")
        .env(RUN_ENVIRONMENT, run)
        .output()
        .expect("post-commit drift under a presented run should run")
}

fn journal_text(repository_root: &Path) -> String {
    fs::read_to_string(repository_root.join(JOURNAL_PATH)).expect("journal should read")
}

/// Collect every incursion effect the drift report carries, across all results.
///
/// Entered paths are reported against the holders that actually block them, so one
/// drift run reports one incursion per distinct set of holders.
fn incursion_effects(envelope: &serde_json::Value) -> Vec<serde_json::Value> {
    envelope["payload"]["data"]["results"]
        .as_array()
        .expect("drift should report results")
        .iter()
        .filter_map(|result| result["effects"].as_array())
        .flatten()
        .filter(|effect| effect["kind"] == "incursion")
        .cloned()
        .collect()
}

/// Select the one incursion reporting the named path.
fn incursion_for(effects: &[serde_json::Value], path: &str) -> serde_json::Value {
    effects
        .iter()
        .find(|effect| {
            effect["paths"]
                .as_array()
                .is_some_and(|paths| paths.iter().any(|entered| entered == path))
        })
        .ok_or(effects)
        .expect("no incursion names the requested path in these effects")
        .clone()
}

/// Assert that `commit` is one of the commits that the incursion effect `entered` names.
#[track_caller]
fn assert_entering_commit(entered: &serde_json::Value, commit: &str) {
    assert!(
        entered["commits"]
            .as_array()
            .expect("entering commits")
            .iter()
            .any(|entering| entering["commit"] == commit),
        "commit {commit} should be an entering commit: {entered}"
    );
}

#[track_caller]
fn assert_only_entering_commit(entered: &serde_json::Value, commit: &str) {
    assert_eq!(
        entered["commits"].as_array().map(Vec::len),
        Some(1),
        "{entered}"
    );
    assert_eq!(entered["commits"][0]["commit"], commit);
}

fn run_berth_with_session(repository_root: &Path, arguments: &[&str], session_id: &str) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(POST_COMMIT_ENVIRONMENT)
        .env(SESSION_ENVIRONMENT, session_id)
        .output()
        .expect("cargo-berth should run")
}

fn assert_coordination_identity_rejection(
    envelope: &serde_json::Value,
    expected_kind: &str,
    expected_action_kinds: &[&str],
) {
    assert_eq!(envelope["payload"]["kind"], "coordination_identity");
    assert_eq!(envelope["payload"]["data"]["kind"], expected_kind);
    let actions = envelope["payload"]["data"]["recovery_actions"]
        .as_array()
        .expect("identity rejection should carry recovery actions");
    assert_ne!(actions.as_slice(), [] as [serde_json::Value; 0]);
    assert_eq!(
        actions
            .iter()
            .map(|action| action["kind"].as_str().expect("action kind should be text"))
            .collect::<Vec<_>>(),
        expected_action_kinds
    );
    for action in actions {
        assert!(
            action["argv"]
                .as_array()
                .is_some_and(|argv| !argv.is_empty())
        );
        assert!(
            action["cwd"]
                .as_str()
                .is_some_and(|cwd| Path::new(cwd).is_absolute())
        );
    }
}

fn run_berth_with_run(repository_root: &Path, arguments: &[&str], run: &str) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env(RUN_ENVIRONMENT, run)
        .env_remove(SESSION_ENVIRONMENT)
        .output()
        .expect("cargo-berth should run")
}

fn git_binary() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("test PATH should exist"))
        .map(|directory| directory.join(GIT_BINARY))
        .find(|candidate| candidate.is_file())
        .expect("git should exist on PATH")
}

fn git_output(repository_root: &Path, arguments: &[&str]) -> Output {
    GIT.output(repository_root, arguments)
}

fn commit_with_date(root: &Path, message: &str, date: &str) -> Output {
    git_output_with_environment(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            message,
        ],
        "GIT_COMMITTER_DATE",
        date,
    )
}

/// Merge `branch` into the checkout at `root` with a merge commit, and run no hook.
fn merge_without_hooks(root: &Path, branch: &str) {
    GIT.run_without_hooks(root, ["merge", "--quiet", "--no-ff", "--no-edit", branch]);
}

fn start_merge_without_hooks(root: &Path, branch: &str) {
    GIT.run_without_hooks(root, ["merge", "--no-ff", "--no-commit", branch]);
}

/// Start the merge of `branch` without hooks, and assert that Git stops at a conflict.
#[track_caller]
fn merge_into_conflict(root: &Path, branch: &str) {
    let merge = GIT.output_without_hooks(root, ["merge", "--no-ff", "--no-edit", branch]);
    assert!(
        !merge.status.success(),
        "the merge of {branch} should conflict: {merge:?}"
    );
}

/// Run git under only `CLAUDE_CODE_SESSION_ID`, as a Claude Code session's own git command.
///
/// Every other session and run variable is cleared first, so the hooks git runs see only
/// the variable Claude Code sets.
fn git_output_with_claude_code_session(
    repository_root: &Path,
    arguments: &[&str],
    session_id: &str,
) -> Output {
    git_command(BERTH_EXECUTABLE)
        .arg("--no-optional-locks")
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, session_id)
        .output()
        .expect("git should run")
}

#[test]
fn drift_reports_an_index_lock_without_comparing_or_writing() {
    let repository = initialized_repository();
    let (_directory, holder) = foreign_worktree(&repository, "index-writer");
    claim(&holder, "file:claimed.txt", FIRST_RUN);
    fs::write(holder.join("claimed.txt"), "write still in progress\n")
        .expect("tracked file should write");
    let git_directory = git_output(&holder, &["rev-parse", "--absolute-git-dir"]);
    assert!(git_directory.status.success());
    let git_directory = PathBuf::from(
        String::from_utf8(git_directory.stdout)
            .expect("git directory should be UTF-8")
            .trim(),
    );
    fs::write(git_directory.join("index.lock"), "").expect("index lock should write");
    let ledger_before = drift_state_files(&repository.path().join(".git/cargo-berth"));
    let worktree_before = drift_state_files(&git_directory);

    for arguments in [&["--full"][..], &[][..]] {
        let output = drift(&holder, arguments);
        let envelope = json_output(&output);
        assert_eq!(
            envelope["status"], "git_operation_in_progress",
            "{envelope}"
        );
        assert_eq!(envelope["payload"]["kind"], "drift");
        assert_eq!(
            envelope["payload"]["data"],
            serde_json::json!({"not_checked": "git_operation_in_progress"})
        );
        assert!(envelope["message"].as_str().is_some_and(|message| {
            message.contains("git operation in progress") && message.contains("drift not checked")
        }));
        assert_eq!(
            drift_state_files(&repository.path().join(".git/cargo-berth")),
            ledger_before
        );
        assert_eq!(drift_state_files(&git_directory), worktree_before);
    }
    fs::remove_file(git_directory.join("index.lock")).expect("index lock should remove");
    let settled = json_output(&drift(&holder, &["--full"]));
    assert_eq!(settled["status"], "clear", "{settled}");
    assert!(settled["payload"]["data"]["results"].is_array());
}

#[test]
fn unconfigured_drift_does_not_create_a_worktree_identity() {
    let repository = scratch_repository();
    let files =
        fixtures::checkout_files(&repository.path().join(".git")).expect("find the checkout files");
    assert!(!files.legacy_identity.exists());
    assert!(!files.identity.exists());

    let output = drift(repository.path(), &["--full"]);
    let envelope = json_output(&output);

    assert_eq!(envelope["status"], "unconfigured");
    assert!(!files.legacy_identity.exists());
    assert!(!files.identity.exists());
}

#[test]
fn first_post_commit_drift_after_a_registration_rename_checks_the_commit() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let lane = add_worktree(root, parent.path(), "lane");
    dirty_source(root, "held.txt");
    let holder = claim(root, "file:held.txt", FIRST_RUN);
    claim(&lane, "file:own.txt", SECOND_RUN);
    commit_path_without_hooks(&lane, "held.txt", "entered");
    let commit = git_stdout(&lane, &["rev-parse", "HEAD"]);
    let admin = root.join(".git/worktrees/lane");
    let renamed = admin.with_file_name("renamed");
    fs::rename(admin, &renamed).expect("rename the registration");
    fs::write(
        lane.join(".git"),
        format!("gitdir: {}\n", renamed.display()),
    )
    .expect("update the locator");

    let answer = json_output(&post_commit_drift(&lane, &[]));
    assert_eq!(answer["status"], "incursion", "{answer}");
    assert_eq!(answer["blocked_by"], serde_json::json!([holder]));
    assert_entering_commit(
        &incursion_for(&incursion_effects(&answer), "held.txt"),
        commit.trim(),
    );
}

#[test]
fn post_commit_drift_rejects_a_malformed_recorded_worktree_identity() {
    let repository = initialized_repository();
    claim(repository.path(), "file:claimed.txt", FIRST_RUN);
    let worktree_id_path = fixtures::checkout_files(&repository.path().join(".git"))
        .expect("find the checkout files")
        .legacy_identity;
    fs::write(&worktree_id_path, "not-a-worktree-identity\n")
        .expect("malformed worktree identity should write");

    let rejected = post_commit_drift(repository.path(), &[]);
    let envelope = json_output(&rejected);

    assert_eq!(rejected.status.code(), Some(4));
    assert_eq!(envelope["status"], "ledger_unreadable");
    assert_eq!(envelope["payload"]["kind"], "no_facts");
    assert!(
        envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains("invalid stored worktree identity")),
        "malformed identity failure lost its diagnostic: {envelope}"
    );
}

#[test]
fn full_classification_covers_silent_and_widen_rows() {
    let covered_repository = initialized_repository();
    let covered_id = claim(covered_repository.path(), "file:claimed.txt", FIRST_RUN);
    fs::write(covered_repository.path().join("claimed.txt"), "claimed\n")
        .expect("claimed path should write");
    let covered = drift(
        covered_repository.path(),
        &["--full", "--reservation", &covered_id],
    );
    assert!(covered.status.success());
    assert_eq!(json_output(&covered)["status"], "clear");
    assert!(!journal_text(covered_repository.path()).contains("\"op\":\"widen\""));

    let widened_repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&widened_repository, "second");
    let widened_id = claim(widened_repository.path(), "file:claimed.txt", FIRST_RUN);
    fs::write(widened_repository.path().join("untracked.txt"), "new\n")
        .expect("untracked path should write");
    let widened = drift(
        widened_repository.path(),
        &["--full", "--reservation", &widened_id],
    );
    let widened_envelope = json_output(&widened);
    assert!(widened.status.success());
    assert_eq!(widened_envelope["status"], "widened");
    assert_eq!(
        widened_envelope["payload"]["data"]["results"][0]["effects"][0]["kind"],
        "widened"
    );
    let widen_event = read_journal(widened_repository.path())
        .into_iter()
        .find(|event| event["op"] == "widen")
        .expect("drift should append a widen");
    assert_eq!(widen_event["added_scopes"][0]["path"], "untracked.txt");
    assert_eq!(widen_event["added_scopes"][0]["kind"], "file");
    assert_eq!(widen_event["cause"]["kind"], "drift");
    assert!(widen_event["cause"].get("observed_paths").is_none());
    assert_eq!(widen_event["edit_blocking_status"], "blocking");
    fs::remove_file(widened_repository.path().join(PROJECTION_PATH))
        .expect("projection should delete");
    fs::remove_file(fixtures::main_marker(widened_repository.path()).expect("find the run marker"))
        .expect("coordination marker should remove");
    let replayed_block = run_berth_with_run(
        &second_root,
        &["check", "file:untracked.txt", "--json"],
        SECOND_RUN,
    );
    assert_eq!(replayed_block.status.code(), Some(1));
}

#[test]
fn drift_rejects_every_invalid_coordination_identity_with_executable_recovery() {
    let session_repository = initialized_repository();
    assert_drift_revalidates_marker_after_observation(&session_repository);
    assert!(
        !fixtures::main_marker(session_repository.path())
            .expect("find the run marker")
            .exists()
    );
    let stale_session = "stale-drift-session";
    let session_reservation_id = claim_with_session(
        session_repository.path(),
        "file:session",
        SECOND_RUN,
        stale_session,
    );
    let mapping_path = session_repository.path().join(SESSION_MAPPING_PATH);
    let stale_mapping = fs::read(&mapping_path).expect("session mapping should read");
    fixtures::assert_integrated(&run_berth(
        session_repository.path(),
        &["release", &session_reservation_id, "--json"],
    ));
    let stale_mapping = stale_session_index::without_journal_position(&stale_mapping)
        .expect("index with a journal position");
    fs::write(&mapping_path, stale_mapping).expect("stale mapping should write");
    let session_rejection = run_berth_with_session(
        session_repository.path(),
        &[
            "drift",
            "--full",
            "--reservation",
            &session_reservation_id,
            "--json",
        ],
        stale_session,
    );
    assert_eq!(session_rejection.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_coordination_identity_rejection(
        &json_output(&session_rejection),
        "stale_session_mapping",
        &["clear_session_mapping"],
    );

    let mismatch_repository = &session_repository;
    assert!(
        !fixtures::main_marker(mismatch_repository.path())
            .expect("find the run marker")
            .exists()
    );
    let (_second_directory, second_root) = foreign_worktree(mismatch_repository, "drift-second");
    let mismatch_session = "foreign-drift-session";
    claim_with_session(
        mismatch_repository.path(),
        "file:live-session",
        THIRD_RUN,
        mismatch_session,
    );
    let mismatch_rejection = run_berth_with_session(
        &second_root,
        &["drift", "--full", "--json"],
        mismatch_session,
    );
    assert_eq!(
        mismatch_rejection.status.code(),
        Some(USAGE_ERROR_EXIT_CODE)
    );
    assert_coordination_identity_rejection(
        &json_output(&mismatch_rejection),
        "session_worktree_mismatch",
        &["rerun_from_holding_worktree"],
    );
}

const TWO_WORKTREE_OWNER: &str = "two-worktree-owner";

/// One session holds a reservation in the fixture root and one in a second worktree.
struct TwoWorktreeOwner {
    _second_directory: TempDir,
    second_root:       PathBuf,
    repository:        TempDir,
    first:             String,
    second:            String,
}

fn two_worktree_owner() -> TwoWorktreeOwner {
    let repository = initialized_repository();
    let (second_directory, second_root) = foreign_worktree(&repository, "owned-second");
    let first = claim_with_session(
        repository.path(),
        "file:first",
        FIRST_RUN,
        TWO_WORKTREE_OWNER,
    );
    let cleared = run_berth_with_session(
        repository.path(),
        &["identity", "clear-session", "--json"],
        TWO_WORKTREE_OWNER,
    );
    assert!(cleared.status.success(), "{cleared:?}");
    let second = claim_with_session(&second_root, "file:second", SECOND_RUN, TWO_WORKTREE_OWNER);
    TwoWorktreeOwner {
        _second_directory: second_directory,
        second_root,
        repository,
        first,
        second,
    }
}

#[test]
fn explicit_reservations_route_each_owned_holder_and_refuse_other_owners() {
    let owned = two_worktree_owner();
    let (_foreign_directory, foreign_root) = foreign_worktree(&owned.repository, "other-owner");
    let foreign = claim_with_session(&foreign_root, "file:foreign", THIRD_RUN, "other-owner");
    for issuing in [owned.repository.path(), owned.second_root.as_path()] {
        for id in [&owned.first, &owned.second] {
            let output = run_berth_with_session(
                issuing,
                &["drift", "--full", "--reservation", id, "--json"],
                TWO_WORKTREE_OWNER,
            );
            assert!(output.status.success(), "{issuing:?}: {id}: {output:?}");
        }
        let refused = run_berth_with_session(
            issuing,
            &[
                "check",
                "file:foreign-new",
                "--reservation",
                &foreign,
                "--json",
            ],
            TWO_WORKTREE_OWNER,
        );
        assert!(!refused.status.success(), "{refused:?}");
    }
}

#[test]
fn explicit_reservation_widens_its_holder_until_release() {
    let owned = two_worktree_owner();
    let second = owned.second.as_str();
    for (verb, path) in [
        ("check", "file:checked-in-holder"),
        ("claim", "file:claimed-in-holder"),
    ] {
        let output = run_berth_with_session(
            owned.repository.path(),
            &[verb, path, "--reservation", second, "--json"],
            TWO_WORKTREE_OWNER,
        );
        assert!(output.status.success(), "{verb}: {output:?}");
    }
    let events = read_journal(owned.repository.path());
    let second_claim = events
        .iter()
        .find(|event| event["op"] == "claim" && event["reservation_id"] == second)
        .expect("the second claim must be recorded");
    let holder = second_claim["actor"]["worktree"].clone();
    for path in ["checked-in-holder", "claimed-in-holder"] {
        let event = events
            .iter()
            .find(|event| {
                event["op"] == "widen"
                    && event["reservation_id"] == second
                    && event.to_string().contains(path)
            })
            .expect("the holder must receive the widening");
        assert_eq!(event["actor"]["worktree"], holder);
        assert_eq!(event["resolved_session"]["session_id"], TWO_WORKTREE_OWNER);
        assert_eq!(
            event["identity_inputs"]["invocation_directory"]["path"],
            owned
                .repository
                .path()
                .to_str()
                .expect("the root must be UTF-8")
        );
    }
    let board = run_berth_with_session(
        owned.repository.path(),
        &["board", "--reservation", second, "--json"],
        TWO_WORKTREE_OWNER,
    );
    assert!(board.status.success(), "{board:?}");
    let released = run_berth(&owned.second_root, &["release", second, "--json"]);
    fixtures::assert_integrated(&released);
    let refused = run_berth_with_session(
        owned.repository.path(),
        &["drift", "--full", "--reservation", second, "--json"],
        TWO_WORKTREE_OWNER,
    );
    assert!(!refused.status.success(), "{refused:?}");
}

#[test]
fn first_linked_commit_claims_the_remaining_untracked_file() -> Result<(), Box<dyn Error>> {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir()?;
    let lane = add_worktree(root, parent.path(), "lane");
    let files = fixtures::checkout_files(&root.join(".git/worktrees/lane"))?;
    assert!(!files.identity.try_exists()?);
    assert!(!files.legacy_identity.try_exists()?);
    assert_eq!(journal_events(root, "claim"), [] as [serde_json::Value; 0]);

    fs::write(lane.join("first.txt"), "commit this file\n")?;
    fs::write(lane.join("second.txt"), "keep this file\n")?;
    git(&lane, &["add", "first.txt"]);
    git(&lane, &["commit", "--quiet", "-m", "add the first file"]);

    let claims = journal_events(root, "claim");
    assert_eq!(claims.len(), 1);
    let claim = &claims[0];
    assert_eq!(claim["actor"]["worktree"], files.entry_id()?);
    assert_eq!(claim["source"]["kind"], "first_touch");
    assert!(claim["scopes"].as_array().is_some_and(|scopes| {
        scopes
            .iter()
            .any(|scope| scope["kind"] == "file" && scope["path"] == "second.txt")
    }));
    Ok(())
}

#[test]
fn post_write_drift_creates_a_first_touch_reservation_when_none_exists() {
    let repository = initialized_repository();
    fs::write(repository.path().join("written-by-bash.rs"), "new\n")
        .expect("post-write path should write");

    let observed = post_commit_drift(repository.path(), &[]);
    let envelope = json_output(&observed);

    assert!(observed.status.success());
    assert_eq!(envelope["status"], "widened");
    let events = read_journal(repository.path());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["op"], "claim");
    assert_eq!(events[0]["source"]["kind"], "first_touch");
    assert_eq!(events[0]["scopes"][0]["kind"], "file");
    assert_eq!(events[0]["scopes"][0]["path"], "written-by-bash.rs");
}

#[test]
fn post_write_drift_does_not_claim_a_path_the_edit_restored() {
    let repository = initialized_repository();
    fs::write(repository.path().join("design.md"), "original\n").expect("design path should write");
    git(repository.path(), &["add", "design.md"]);
    git(repository.path(), &["commit", "--quiet", "-m", "design"]);
    fs::write(repository.path().join("design.md"), "edited\n").expect("design path should edit");
    let claimed = cheap_post_commit_drift(repository.path());
    let claimed_envelope = json_output(&claimed);
    assert_eq!(claimed_envelope["status"], "widened");
    let reservation_id =
        claimed_envelope["payload"]["data"]["widening"]["acquisition"]["reservation_id"]
            .as_str()
            .expect("the post-write claim should return a reservation id")
            .to_owned();
    let abandoned = run_berth(
        repository.path(),
        &[
            "resolve",
            &reservation_id,
            "--abandon",
            "--why",
            "the first-touch edit is deliberately discarded",
            "--json",
        ],
    );
    assert!(
        abandoned.status.success(),
        "abandon failed: {}",
        String::from_utf8_lossy(&abandoned.stdout)
    );
    fs::remove_file(fixtures::main_marker(repository.path()).expect("find the run marker"))
        .expect("released first-touch marker should remove");
    fs::write(repository.path().join("design.md"), "original\n")
        .expect("design path should restore");
    assert_eq!(
        git_stdout(repository.path(), &["status", "--porcelain"]),
        ""
    );
    let journal_before = read_journal(repository.path());

    let restored = cheap_post_commit_drift(repository.path());
    let envelope = json_output(&restored);

    assert!(restored.status.success());
    assert_eq!(envelope["payload"]["data"]["comparison"], "cheap_delta");
    assert_eq!(envelope["status"], "clear");
    assert_eq!(
        envelope["payload"]["data"]["widening"]["status"],
        "not_needed"
    );
    let full = post_commit_drift(repository.path(), &[]);
    let full_envelope = json_output(&full);
    assert_eq!(full_envelope["status"], envelope["status"]);
    assert_eq!(
        full_envelope["payload"]["data"]["widening"]["status"],
        envelope["payload"]["data"]["widening"]["status"]
    );
    assert_eq!(read_journal(repository.path()), journal_before);
}

#[test]
fn drift_does_not_widen_onto_a_path_the_worktree_restored() {
    let repository = initialized_repository();
    fs::write(repository.path().join("design.md"), "original\n").expect("design path should write");
    git(repository.path(), &["add", "design.md"]);
    git(repository.path(), &["commit", "--quiet", "-m", "design"]);
    let holder_id = claim(repository.path(), "file:design.md", FIRST_RUN);
    fs::write(repository.path().join("design.md"), "edited\n").expect("design path should edit");
    // Fingerprint the edit from inside a reservation that already covers it, so the
    // cheap comparison has a previous observation naming design.md and nothing has
    // widened onto it.
    assert_eq!(
        json_output(&cheap_post_commit_drift(repository.path()))["status"],
        "clear"
    );
    let abandoned = run_berth(
        repository.path(),
        &[
            "resolve",
            &holder_id,
            "--abandon",
            "--why",
            "the design edit is deliberately discarded",
            "--json",
        ],
    );
    assert!(
        abandoned.status.success(),
        "abandon failed: {}",
        String::from_utf8_lossy(&abandoned.stdout)
    );
    fs::write(repository.path().join("design.md"), "original\n")
        .expect("design path should restore");
    assert_eq!(
        git_stdout(repository.path(), &["status", "--porcelain"]),
        ""
    );
    let widening_id = claim(repository.path(), "file:claimed.txt", FIRST_RUN);

    let restored = cheap_post_commit_drift(repository.path());
    let envelope = json_output(&restored);

    assert!(restored.status.success());
    assert_eq!(envelope["payload"]["data"]["comparison"], "cheap_delta");
    assert_eq!(
        envelope["status"], "clear",
        "a path back at its committed content carries no work to acquire"
    );
    assert_eq!(
        envelope["payload"]["data"]["widening"]["status"],
        "not_needed"
    );
    assert!(!journal_text(repository.path()).contains("\"op\":\"widen\""));

    // The filter must not reach a path that does carry work.
    fs::write(repository.path().join("other.md"), "new work\n").expect("other path should write");
    let widened = cheap_post_commit_drift(repository.path());

    assert!(widened.status.success());
    assert_eq!(json_output(&widened)["status"], "widened");
    let widen_event = read_journal(repository.path())
        .into_iter()
        .find(|event| event["op"] == "widen")
        .expect("drift should widen onto the path that carries work");
    assert_eq!(widen_event["reservation_id"], widening_id);
    assert_eq!(widen_event["added_scopes"][0]["path"], "other.md");
}

/// An active reservation of `file:claimed.txt` that drift widened onto edited tracked files.
struct DriftAddedFiles {
    repository:     TempDir,
    reservation_id: String,
}

impl DriftAddedFiles {
    /// Commit `files`, edit them after the claim, and let a cheap comparison add them.
    fn new(files: &[&str]) -> Self {
        let repository = initialized_repository();
        let reservation_id = add_files_by_drift(repository.path(), files);
        Self {
            repository,
            reservation_id,
        }
    }

    fn root(&self) -> &Path { self.repository.path() }

    fn restore(&self, file: &str) {
        fs::write(self.root().join(file), "original\n").expect("tracked file should restore");
    }

    fn full_drift(&self) -> serde_json::Value {
        json_output(&drift(
            self.root(),
            &["--full", "--reservation", &self.reservation_id],
        ))
    }

    /// Claim `scope` in another worktree with one answer that names this reservation.
    fn answer_from(&self, foreign_root: &Path, scope: &str, answer: &str) {
        let answered = run_berth_with_run(
            foreign_root,
            &[
                "claim",
                scope,
                answer,
                &self.reservation_id,
                "--overlap-why",
                "the two changes are known",
                "--json",
            ],
            SECOND_RUN,
        );
        assert!(
            answered.status.success(),
            "the claim with {answer} failed: {}",
            String::from_utf8_lossy(&answered.stdout)
        );
    }

    /// The board entry of this reservation.
    fn board(&self) -> serde_json::Value {
        let board = run_berth(
            self.root(),
            &["board", "--reservation", &self.reservation_id, "--json"],
        );
        json_output(&board)["payload"]["data"].clone()
    }

    fn holds(&self, file: &str) -> bool {
        self.board()["race_extent"]["scopes"]
            .as_array()
            .expect("the board should list the scopes")
            .contains(&serde_json::json!({ "path": file, "kind": "file" }))
    }

    /// The files of each removal record in the journal.
    fn removals(&self) -> Vec<Vec<String>> {
        journal_events(self.root(), "narrow")
            .iter()
            .map(|event| {
                assert_eq!(event["reservation_id"], self.reservation_id);
                event["removed_scopes"]
                    .as_array()
                    .expect("a removal record should list its scopes")
                    .iter()
                    .map(|scope| {
                        assert_eq!(scope["kind"], "file");
                        scope["path"]
                            .as_str()
                            .expect("a removed scope should have a path")
                            .to_owned()
                    })
                    .collect()
            })
            .collect()
    }
}

#[test]
fn a_restored_drift_file_leaves_at_the_next_cheap_check_and_returns_with_new_work() {
    let work = DriftAddedFiles::new(&["design.md", "other.md"]);
    work.restore("design.md");

    let narrowed = json_output(&cheap_post_commit_drift(work.root()));

    assert_eq!(narrowed["payload"]["data"]["comparison"], "cheap_delta");
    assert_eq!(narrowed["status"], "clear");
    let effects = &narrowed["payload"]["data"]["results"][0]["effects"];
    assert_eq!(effects.as_array().map(Vec::len), Some(1));
    assert_eq!(effects[0]["kind"], "narrowed");
    assert_eq!(effects[0]["removed_scopes"][0]["path"], "design.md");
    assert!(
        narrowed["message"]
            .as_str()
            .is_some_and(|message| message.contains("no longer holds file:design.md"))
    );
    assert_eq!(work.removals(), [["design.md"]]);

    fs::write(work.root().join("design.md"), "new work\n").expect("tracked file should edit");
    let widened = json_output(&cheap_post_commit_drift(work.root()));

    assert_eq!(widened["status"], "widened");
    assert_eq!(
        widened["payload"]["data"]["results"][0]["effects"][0]["added_scopes"],
        serde_json::json!([{ "path": "design.md", "kind": "file" }]),
    );
    assert_eq!(work.removals(), [["design.md"]]);
}

#[test]
fn a_full_check_removes_every_restored_file_with_one_record_and_one_log() {
    let work = DriftAddedFiles::new(&["design.md", "other.md", "third.md"]);
    let arguments = ["--full", "--reservation", work.reservation_id.as_str()];
    let before = traced_drift(work.root(), &arguments).commands();
    work.restore("design.md");
    work.restore("third.md");

    let narrowed = traced_drift(work.root(), &arguments);

    assert_eq!(json_output(&narrowed.output)["status"], "clear");
    assert_eq!(work.removals(), [["design.md", "third.md"]]);
    let logs = |commands: &[String]| {
        commands
            .iter()
            .filter(|command| command.as_str() == "log")
            .count()
    };
    assert_eq!(logs(&narrowed.commands()), logs(&before) + 1);
    let unchanged = traced_drift(work.root(), &arguments);
    assert_eq!(
        json_output(&unchanged.output)["payload"]["data"]["results"][0]["status"],
        "unchanged"
    );
    assert_eq!(logs(&unchanged.commands()), logs(&before));
    assert_eq!(work.removals().len(), 1);
}

#[test]
fn a_declared_file_stays_without_a_change() {
    let work = DriftAddedFiles::new(&["design.md"]);
    fs::write(work.root().join("claimed.txt"), "work\n").expect("declared file should write");
    assert_eq!(work.full_drift()["status"], "clear");
    fs::remove_file(work.root().join("claimed.txt")).expect("declared file should remove");

    assert_eq!(work.full_drift()["status"], "clear");

    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
}

#[test]
fn a_file_with_staged_or_committed_work_stays() {
    let work = DriftAddedFiles::new(&["design.md"]);
    git(work.root(), &["add", "design.md"]);
    work.restore("design.md");
    assert_eq!(work.full_drift()["status"], "clear");
    assert_eq!(work.removals(), Vec::<Vec<String>>::new());

    git(work.root(), &["commit", "--quiet", "-m", "change"]);
    git(work.root(), &["checkout", "--quiet", "--", "design.md"]);
    assert_eq!(work.full_drift()["status"], "clear");
    assert_eq!(work.removals(), Vec::<Vec<String>>::new());

    // The file is the same as at the start again, but two commits of the holder touch it.
    work.restore("design.md");
    git(
        work.root(),
        &["commit", "--quiet", "-m", "change back", "design.md"],
    );
    assert_eq!(work.full_drift()["status"], "clear");
    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
}

#[test]
fn a_file_that_a_status_does_not_show_stays() {
    let work = DriftAddedFiles::new(&["design.md"]);
    fs::write(work.root().join("ignored.txt"), "work\n").expect("untracked file should write");
    assert_eq!(work.full_drift()["status"], "widened");
    fs::write(work.root().join(".git/info/exclude"), "ignored.txt\n")
        .expect("ignore rule should write");
    git(
        work.root(),
        &["update-index", "--assume-unchanged", "design.md"],
    );
    assert_eq!(
        git_stdout(work.root(), &["status", "--porcelain"]),
        "",
        "Git should show none of the two changed files"
    );

    assert_eq!(work.full_drift()["status"], "clear");
    assert_eq!(work.removals(), Vec::<Vec<String>>::new());

    fs::remove_file(work.root().join("ignored.txt")).expect("untracked file should remove");
    assert_eq!(work.full_drift()["status"], "clear");
    assert_eq!(work.removals(), [["ignored.txt"]]);
}

#[test]
fn a_file_with_an_answer_of_another_holder_stays() {
    for answer in ["--after", "--defer", "--override"] {
        let work = DriftAddedFiles::new(&["design.md"]);
        let (_worktree, foreign_root) = foreign_worktree(&work.repository, "answered");
        work.answer_from(&foreign_root, "file:design.md", answer);
        work.restore("design.md");

        work.full_drift();

        assert_eq!(work.removals(), Vec::<Vec<String>>::new(), "{answer}");
    }
}

#[test]
fn a_removal_asks_no_answered_overlap_again_after_an_order() {
    assert_removal_keeps_the_answer("--after");
}

#[test]
fn a_removal_asks_no_answered_overlap_again_after_a_deferral() {
    assert_removal_keeps_the_answer("--defer");
}

#[test]
fn a_removal_asks_no_answered_overlap_again_after_an_override() {
    assert_removal_keeps_the_answer("--override");
}

/// A removal makes no new overlap, so the `answer` of the other holder still covers the claimed
/// file.
fn assert_removal_keeps_the_answer(answer: &str) {
    let repository = DRIFT_ADDED_FILE_BESIDE_ANOTHER_WORKTREE.instantiate();
    let DriftAddedFileBesideAnotherWorktree {
        reservation_id,
        foreign_root,
    } = recorded_history::read(repository.path());
    let work = DriftAddedFiles {
        repository,
        reservation_id,
    };
    work.answer_from(&foreign_root, "file:claimed.txt", answer);
    let check = || {
        let checked = run_berth_with_run(
            &foreign_root,
            &["check", "file:claimed.txt", "--json"],
            SECOND_RUN,
        );
        assert!(checked.status.success(), "{answer}: {checked:?}");
        json_output(&checked)["status"].clone()
    };
    let before = check();
    work.restore("design.md");
    work.full_drift();
    assert_eq!(work.removals(), [["design.md"]], "{answer}");
    let recorded = read_journal(work.root()).len();

    assert_eq!(check(), before, "{answer}");

    assert_eq!(read_journal(work.root()).len(), recorded, "{answer}");
}

/// The other holder answers for changed work before a drift check adds the file.
#[test]
fn a_file_with_an_order_from_before_its_drift_check_stays() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let late = work.root().join("late.md");
    fs::write(&late, "new\n").expect("untracked file should write");
    let (_worktree, foreign_root) = foreign_worktree(&work.repository, "ordered");
    work.answer_from(&foreign_root, "file:late.md", "--after");
    assert_eq!(
        json_output(&cheap_post_commit_drift(work.root()))["status"],
        "widened"
    );
    fs::remove_file(late).expect("untracked file should remove");

    work.full_drift();

    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
}

#[test]
fn a_file_that_the_unit_declares_after_drift_added_it_stays() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let declare = || {
        json_output(&run_berth_with_run(
            work.root(),
            &[
                "claim",
                "file:design.md",
                "--reservation",
                &work.reservation_id,
                "--json",
            ],
            FIRST_RUN,
        ))["status"]
            .clone()
    };
    assert_eq!(declare(), "widened");
    let recorded = read_journal(work.root()).len();
    declare();
    assert_eq!(read_journal(work.root()).len(), recorded);
    work.restore("design.md");

    work.full_drift();

    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
}

#[test]
fn a_failed_history_read_removes_no_file() {
    let work = DriftAddedFiles::new(&["design.md"]);
    work.restore("design.md");
    let arguments = ["--full", "--reservation", work.reservation_id.as_str()];

    let kept = drift_with_git_wrapper(work.root(), &arguments, FAILED_LOG_GIT_WRAPPER);

    assert!(kept.trace_path.exists(), "the history read should have run");
    assert_eq!(json_output(&kept.output)["status"], "clear");
    assert_eq!(work.removals(), Vec::<Vec<String>>::new());

    assert_eq!(work.full_drift()["status"], "clear");
    assert_eq!(work.removals(), [["design.md"]]);
}

#[test]
fn a_refused_run_removes_no_file_of_the_holder() {
    let work = DriftAddedFiles::new(&["design.md"]);
    work.restore("design.md");

    post_commit_drift_under_run(work.root(), SECOND_RUN);

    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
    post_commit_drift_under_run(work.root(), FIRST_RUN);
    assert_eq!(work.removals(), [["design.md"]]);
}

/// The branch of the claim holds the work of the reservation. Another branch shows the file without
/// that work, so the file stays.
#[test]
fn a_file_with_a_commit_on_the_branch_of_the_claim_stays_on_another_branch() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let root = work.root();
    commit_path_without_hooks(root, "design.md", "committed work\n");
    git(root, &["switch", "--quiet", "--create", "other", "HEAD~1"]);
    commit_path_without_hooks(root, "unrelated.txt", "unrelated\n");

    work.full_drift();
    assert_eq!(work.removals(), Vec::<Vec<String>>::new());

    // The branch of the claim has the commit of `design.md`. It never had `unrelated.txt`.
    git(root, &["switch", "--quiet", "main"]);
    work.full_drift();
    assert_eq!(work.removals(), [["unrelated.txt"]]);
}

/// One Bash call restores the file and changes the branch.
#[test]
fn a_file_restored_together_with_a_branch_switch_stays() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let root = work.root();
    git(root, &["branch", "other"]);
    commit_path_without_hooks(root, "design.md", "committed work\n");
    fs::write(root.join("design.md"), "more work\n").expect("tracked file should edit");
    cheap_post_commit_drift(root);
    git(root, &["checkout", "--quiet", "--", "design.md"]);
    git(root, &["switch", "--quiet", "other"]);

    cheap_post_commit_drift(root);

    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
}

#[test]
fn a_detached_head_removes_no_file() {
    let work = DriftAddedFiles::new(&["design.md"]);
    work.restore("design.md");
    git(work.root(), &["checkout", "--quiet", "--detach"]);

    work.full_drift();
    assert_eq!(work.removals(), Vec::<Vec<String>>::new());

    git(work.root(), &["switch", "--quiet", "main"]);
    work.full_drift();
    assert_eq!(work.removals(), [["design.md"]]);
}

#[test]
fn a_file_that_a_check_names_by_hand_stays() {
    let named = ["check", "file:design.md", "--json"];
    for selected in [false, true] {
        let work = DriftAddedFiles::new(&["design.md"]);
        let mut arguments = named.to_vec();
        if selected {
            arguments.extend(["--reservation", &work.reservation_id]);
        }
        let checked = run_berth_with_run(work.root(), &arguments, FIRST_RUN);
        assert!(checked.status.success(), "{checked:?}");
        let recorded = read_journal(work.root()).len();
        run_berth_with_run(work.root(), &arguments, FIRST_RUN);
        assert_eq!(read_journal(work.root()).len(), recorded);
        work.restore("design.md");

        work.full_drift();

        assert_eq!(work.removals(), Vec::<Vec<String>>::new(), "{arguments:?}");
    }
}

/// Name `design.md` with a check in `session`, restore the file, and run a full check.
///
/// The file must get one record in the reservation that holds it, and the session must keep its
/// selection. Return the answer of the check.
fn assert_a_check_declares_the_held_file(
    work: &DriftAddedFiles,
    session: &str,
) -> serde_json::Value {
    let root = work.root();
    let selection = || {
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(root.join(SESSION_MAPPING_PATH)).expect("the session index should read"),
        )
        .expect("the session index should decode")["identities"][session]["reservation_id"]
            .clone()
    };
    let check = || {
        let checked = berth_command(BERTH_EXECUTABLE)
            .args(["check", "file:design.md", "--json"])
            .current_dir(root)
            .env_remove(RUN_ENVIRONMENT)
            .env(SESSION_ENVIRONMENT, session)
            .output()
            .expect("the check should run");
        assert!(checked.status.success(), "{checked:?}");
        json_output(&checked)["payload"]["data"]["acquisition"].clone()
    };
    let declarations = || {
        read_journal(root)
            .iter()
            .filter(|event| event["op"] == "widen" && event["cause"]["kind"] == "explicit")
            .map(|event| {
                (
                    event["reservation_id"].clone(),
                    event["added_scopes"][0]["path"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let selected = selection();

    let acquisition = check();

    let recorded = [(
        serde_json::json!(work.reservation_id),
        serde_json::json!("design.md"),
    )];
    assert_eq!(declarations(), recorded);
    assert_eq!(selection(), selected);
    assert_eq!(acquisition["kind"], "already_held");
    assert_eq!(check(), acquisition);
    assert_eq!(declarations(), recorded);
    work.restore("design.md");
    work.full_drift();
    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
    acquisition
}

#[test]
fn a_check_declares_a_file_that_another_reservation_of_the_run_holds() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let selected = claim_with_session(work.root(), "file:second.txt", FIRST_RUN, "second");

    let acquisition = assert_a_check_declares_the_held_file(&work, "second");

    assert_eq!(acquisition["reservation_id"], selected);
    assert_eq!(
        acquisition["session_mapping_publication"]["status"],
        "published"
    );
}

#[test]
fn a_check_of_an_unmapped_session_declares_the_held_file() {
    let work = DriftAddedFiles::new(&["design.md"]);
    claim_with_session(work.root(), "file:second.txt", FIRST_RUN, "other");

    let acquisition = assert_a_check_declares_the_held_file(&work, "fresh");

    assert_eq!(acquisition["reservation_id"], work.reservation_id);
    assert_eq!(
        acquisition["session_mapping_publication"]["status"],
        "left_unmapped"
    );
}

/// The edit hook adds a file before the edit. When no edit follows, a full check removes the file.
#[test]
fn a_file_that_the_edit_hook_added_without_an_edit_leaves() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let payload = serde_json::json!({
        "cwd": work.root(),
        "session_id": "editor",
        "tool_name": "Edit",
        "tool_input": { "file_path": work.root().join("README.md") },
    });
    let edit = spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        work.root(),
        "pre-tool-use",
        &serde_json::to_vec(&payload).expect("payload should render"),
        &AmbientHarnessSession::Absent,
    )
    .expect("the edit hook should run");
    assert!(edit.status.success(), "{edit:?}");
    assert!(work.holds("README.md"));

    work.full_drift();

    assert_eq!(work.removals(), [["README.md"]]);
    assert!(work.holds("design.md"));
}

#[test]
fn a_claim_with_other_letter_case_declares_the_held_file() {
    let work = DriftAddedFiles::new(&["design.md"]);
    git(work.root(), &["config", "core.ignoreCase", "true"]);
    let claimed = run_berth_with_run(
        work.root(),
        &[
            "claim",
            "file:Design.md",
            "--reservation",
            &work.reservation_id,
            "--json",
        ],
        FIRST_RUN,
    );
    assert_eq!(json_output(&claimed)["status"], "widened", "{claimed:?}");
    let widen = read_journal(work.root())
        .into_iter()
        .rfind(|event| event["op"] == "widen")
        .expect("the claim should record the file");
    assert_eq!(
        widen["added_scopes"],
        serde_json::json!([{ "path": "design.md", "kind": "file" }])
    );
    work.restore("design.md");

    work.full_drift();

    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
}

#[test]
fn a_reservation_releases_after_a_removal() {
    let work = DriftAddedFiles::new(&["design.md"]);
    work.restore("design.md");
    work.full_drift();
    assert_eq!(work.removals(), [["design.md"]]);
    commit_path_without_hooks(work.root(), "claimed.txt", "work\n");

    let released = run_berth_with_run(
        work.root(),
        &["release", &work.reservation_id, "--json"],
        FIRST_RUN,
    );

    assert!(released.status.success(), "{released:?}");
    assert_eq!(
        work.board()["lifecycle"]["status"],
        "released_after_checkpoint"
    );
}

/// One check reads the state of the worktree, so it removes the files of each active reservation.
#[test]
fn one_check_removes_the_files_of_two_reservations_in_the_worktree() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let root = work.root();
    let second = claim(root, "file:second.txt", FIRST_RUN);
    assert_ne!(second, work.reservation_id);
    fs::write(root.join("loose.txt"), "work\n").expect("untracked file should write");
    let widened = json_output(&drift(root, &["--full", "--reservation", &second]));
    assert_eq!(widened["status"], "widened", "{widened}");
    cheap_post_commit_drift(root);
    work.restore("design.md");
    fs::remove_file(root.join("loose.txt")).expect("untracked file should remove");

    cheap_post_commit_drift(root);

    let removed = journal_events(root, "narrow")
        .iter()
        .map(|event| {
            (
                event["reservation_id"].clone(),
                event["removed_scopes"][0]["path"].clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(removed.len(), 2, "{removed:?}");
    assert!(removed.contains(&(
        serde_json::json!(work.reservation_id),
        serde_json::json!("design.md")
    )));
    assert!(removed.contains(&(serde_json::json!(second), serde_json::json!("loose.txt"))));
}

/// Assert that a rewrite of the branch moved the start of the work.
fn assert_start_moved(work: &DriftAddedFiles) {
    assert!(
        read_journal(work.root())
            .iter()
            .any(|event| event["op"] == "resnapshot"
                && event["reservation_id"] == work.reservation_id),
    );
}

#[test]
fn a_file_with_work_in_an_amended_start_commit_stays() {
    let work = DriftAddedFiles::new(&["design.md"]);
    git(
        work.root(),
        &["commit", "--quiet", "--all", "--amend", "--no-edit"],
    );
    assert_start_moved(&work);

    work.full_drift();

    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
}

#[test]
fn a_file_with_a_commit_that_a_reset_keeps_stays() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let root = work.root();
    git(root, &["commit", "--quiet", "--all", "-m", "first"]);
    fs::write(root.join("claimed.txt"), "work\n").expect("claimed file should write");
    git(root, &["add", "claimed.txt"]);
    git(root, &["commit", "--quiet", "-m", "second"]);
    git(root, &["reset", "--quiet", "--hard", "HEAD~1"]);

    work.full_drift();

    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
}

/// A rebase moves the start. Only the file with a commit of the reservation stays.
#[test]
fn a_rebase_keeps_only_the_files_with_commits() {
    let work = DriftAddedFiles::new(&["design.md", "other.md"]);
    let root = work.root();
    work.restore("other.md");
    git(root, &["commit", "--quiet", "--all", "-m", "work"]);
    git(root, &["switch", "--quiet", "--create", "base", "HEAD~1"]);
    commit_path_without_hooks(root, "base.txt", "base\n");
    git(root, &["switch", "--quiet", "main"]);
    git(root, &["rebase", "--quiet", "base"]);
    assert_start_moved(&work);

    work.full_drift();

    assert_eq!(work.removals(), [["other.md"]]);
}

/// One merge commit changes the file and the next one changes it back. No other commit touches it,
/// and the user settings hide the changes of a merge.
#[test]
fn a_file_that_only_merge_commits_change_stays_with_hidden_merge_changes() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let root = work.root();
    git(root, &["config", "log.diffMerges", "off"]);
    git(root, &["config", "log.follow", "true"]);
    work.restore("design.md");
    let merge_without_commit = |side: &str| {
        git(root, &["switch", "--quiet", "--create", side]);
        commit_path_without_hooks(root, &format!("{side}.txt"), "side\n");
        git(root, &["switch", "--quiet", "main"]);
        GIT.run_without_hooks(root, ["merge", "--quiet", "--no-ff", "--no-commit", side]);
    };
    merge_without_commit("first-side");
    commit_path_without_hooks(root, "design.md", "merge work\n");
    merge_without_commit("second-side");
    git(root, &["checkout", "--quiet", "HEAD~1", "--", "design.md"]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "second merge"]);

    work.full_drift();

    assert_eq!(work.removals(), Vec::<Vec<String>>::new());
}

/// A merged commit that changes the file is a commit on the branch of the claim. The file stays.
#[test]
fn a_merge_keeps_only_the_files_that_it_changes() {
    let work = DriftAddedFiles::new(&["design.md", "other.md"]);
    let root = work.root();
    work.restore("design.md");
    work.restore("other.md");
    git(root, &["switch", "--quiet", "--create", "side"]);
    commit_path_without_hooks(root, "design.md", "merged work\n");
    git(root, &["switch", "--quiet", "main"]);
    GIT.run_without_hooks(root, ["merge", "--quiet", "--no-ff", "--no-edit", "side"]);

    work.full_drift();

    assert_eq!(work.removals(), [["other.md"]]);
}

#[test]
fn a_compaction_keeps_the_removal() {
    let work = DriftAddedFiles::new(&["design.md"]);
    let root = work.root();
    work.restore("design.md");
    work.full_drift();
    for file in ["first.txt", "second.txt", "claimed.txt"] {
        fs::write(root.join(file), "work\n").expect("the new file should write");
        assert!(run_berth(root, &["board", "--json"]).status.success());
    }

    let compacted = run_berth(root, &["init", "--compact-journal", "--json"]);

    assert_eq!(
        json_output(&compacted)["payload"]["data"]["status"],
        "compacted",
        "{compacted:?}"
    );
    assert_eq!(work.removals(), [["design.md"]]);
    assert!(work.holds("claimed.txt"));
    assert!(!work.holds("design.md"));
}

#[test]
fn post_write_drift_detects_but_cannot_prevent_a_foreign_incursion() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "post-write-holder");
    dirty_source(&foreign_root, "foreign-owned.rs");
    let foreign_id = claim(&foreign_root, "file:foreign-owned.rs", FIRST_RUN);
    fs::write(
        repository.path().join("foreign-owned.rs"),
        "already written\n",
    )
    .expect("foreign path should be written before the post-write hook");
    assert!(
        run_berth(repository.path(), &["board", "--json"])
            .status
            .success()
    );
    let journal_before = read_journal(repository.path());

    let observed = post_commit_drift(repository.path(), &[]);
    let envelope = json_output(&observed);

    assert_eq!(observed.status.code(), Some(1));
    assert_eq!(envelope["status"], "incursion");
    assert_eq!(envelope["blocked_by"], serde_json::json!([foreign_id]));
    assert!(
        envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains("already happened"))
    );
    assert_eq!(read_journal(repository.path()), journal_before);
}

/// A cheap comparison that fell back to a phase-start one attributes nothing, and the paths a
/// later call does write are still caught.
///
/// The standing path here stands in for uncommitted work another session left behind. Before the
/// fallback stopped claiming, the first comparison attributed it to whatever command ran the hook
/// and the resulting incursion invalidated the fingerprint, so every following comparison fell
/// back again and repeated the same attribution with no terminal condition.
#[test]
fn a_cheap_comparison_without_a_baseline_claims_nothing_and_still_catches_the_next_write() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "standing-dirt-holder");
    // Both paths are dirtied in the holder's own worktree before it claims the tree, which is what
    // puts each of them inside the reservation. The acting worktree then writes them on its own
    // side: one before any comparison, one after a baseline exists.
    dirty_source(&foreign_root, "shared/standing.rs");
    dirty_source(&foreign_root, "shared/written.rs");
    let foreign_id = claim(&foreign_root, "tree:shared", FIRST_RUN);
    dirty_source(repository.path(), "shared/standing.rs");

    let without_baseline = cheap_post_commit_drift(repository.path());
    let fallback = json_output(&without_baseline);
    assert_eq!(
        fallback["payload"]["data"]["comparison"], "full_phase_start_fallback",
        "no fingerprint is cached yet, so the cheap request falls back: {without_baseline:?}"
    );
    assert_eq!(
        fallback["status"],
        "clear",
        "a phase-start comparison cannot say which call wrote the standing path, so it must \
         attribute nothing: {}",
        String::from_utf8_lossy(&without_baseline.stdout)
    );

    // Nothing touches the working tree here. This is the read-only command the reporter ran, and
    // the fallback above published a fingerprint, so this one compares cheaply against it.
    let unchanged = cheap_post_commit_drift(repository.path());
    let repeated = json_output(&unchanged);
    assert_eq!(
        repeated["payload"]["data"]["comparison"], "cheap_delta",
        "the fallback must leave a baseline behind rather than invalidate it: {unchanged:?}"
    );
    assert_eq!(
        repeated["status"],
        "clear",
        "an unchanged working tree carries no new write to report: {}",
        String::from_utf8_lossy(&unchanged.stdout)
    );

    dirty_source(repository.path(), "shared/written.rs");
    let after_write = cheap_post_commit_drift(repository.path());
    let detected = json_output(&after_write);

    assert_eq!(
        detected["status"],
        "incursion",
        "suppressing the baseless claim must not suppress a claim the delta can make: {}",
        String::from_utf8_lossy(&after_write.stdout)
    );
    assert_eq!(detected["blocked_by"], serde_json::json!([foreign_id]));
    assert_eq!(
        detected["payload"]["data"]["widening"]["paths"],
        serde_json::json!(["shared/written.rs"]),
        "only the path this call wrote is attributable to it; the standing path predates the \
         baseline and stays out: {}",
        String::from_utf8_lossy(&after_write.stdout)
    );
}

/// Another worktree changed a file, and no hook of that worktree recorded it. A cheap comparison
/// that judges the same file still names the holder.
#[test]
fn a_cheap_comparison_reports_an_unrecorded_foreign_change_to_its_own_file() {
    let fixture = recorded_foreign_change();
    dirty_source(&fixture.foreign_root, "shared/loose.rs");
    dirty_source(fixture.repository.path(), "shared/loose.rs");

    let observed = cheap_post_commit_drift(fixture.repository.path());
    let envelope = json_output(&observed);

    assert_eq!(envelope["payload"]["data"]["comparison"], "cheap_delta");
    assert_eq!(envelope["status"], "incursion", "{observed:?}");
    assert_eq!(
        envelope["blocked_by"],
        serde_json::json!([fixture.foreign_id])
    );
}

/// Another worktree restored a file that its recorded extent still names. A cheap comparison that
/// judges this file reserves it for the acting worktree.
#[test]
fn a_cheap_comparison_frees_a_file_that_the_other_worktree_restored() {
    let fixture = recorded_foreign_change();
    fs::remove_file(fixture.foreign_root.join("shared/recorded.rs"))
        .expect("the foreign file should be removed");
    dirty_source(fixture.repository.path(), "shared/recorded.rs");

    let observed = cheap_post_commit_drift(fixture.repository.path());
    let envelope = json_output(&observed);

    assert_eq!(envelope["payload"]["data"]["comparison"], "cheap_delta");
    assert_eq!(envelope["status"], "widened", "{observed:?}");
    assert_eq!(envelope["blocked_by"], serde_json::json!([]));
}

/// A change in another worktree that the comparison does not judge waits for a complete read.
/// A file system that ignores letter case always gets the complete read.
#[test]
fn a_cheap_comparison_leaves_other_foreign_changes_to_a_complete_read() {
    let fixture = recorded_foreign_change();
    let root = fixture.repository.path();
    let ignores_case = root.join(".GIT").exists();
    dirty_source(&fixture.foreign_root, "shared/other.rs");
    dirty_source(root, "own.rs");

    let observed = cheap_post_commit_drift(root);
    let envelope = json_output(&observed);
    assert_eq!(envelope["payload"]["data"]["comparison"], "cheap_delta");
    assert_eq!(envelope["status"], "widened", "{observed:?}");
    assert_eq!(
        observed_merge_extent_names(root, "shared/other.rs"),
        ignores_case
    );

    let board = run_berth(root, &["board", "--json"]);
    assert!(board.status.success(), "{board:?}");
    assert!(observed_merge_extent_names(root, "shared/other.rs"));

    dirty_source(&fixture.foreign_root, "shared/later.rs");
    drift(root, &["--full"]);
    assert!(observed_merge_extent_names(root, "shared/later.rs"));
}

/// A recorded extent for an earlier commit of the other worktree gets the complete read.
#[test]
fn a_cheap_comparison_reads_the_complete_status_after_a_foreign_commit() {
    let fixture = recorded_foreign_change();
    let root = fixture.repository.path();
    commit_path_without_hooks(
        &fixture.foreign_root,
        "shared/committed.rs",
        "committed work\n",
    );
    dirty_source(&fixture.foreign_root, "shared/other.rs");
    dirty_source(root, "own.rs");

    let observed = cheap_post_commit_drift(root);
    let envelope = json_output(&observed);
    assert_eq!(envelope["payload"]["data"]["comparison"], "cheap_delta");
    assert_eq!(envelope["status"], "widened", "{observed:?}");
    assert!(observed_merge_extent_names(root, "shared/other.rs"));
}

/// Two reservations share another worktree, and a claim moves the only recorded file of the first
/// one to the second one. A cheap comparison then reads the complete status, so the unrecorded file
/// of the first reservation stays protected.
#[test]
fn a_cheap_comparison_reads_the_complete_status_when_a_recorded_file_changes_its_reservation() {
    let repository = initialized_repository();
    let root = repository.path();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(root, worktrees.path(), "shared-holder");
    dirty_source(&foreign_root, "shared/loose.rs");
    let first_id = claim(&foreign_root, "file:shared/first.rs", FIRST_RUN);
    let second_id = claim(&foreign_root, "file:shared/second.rs", FIRST_RUN);
    assert_ne!(first_id, second_id);
    // A standing file of the acting worktree makes the first comparison publish a baseline.
    dirty_source(root, "standing.rs");
    cheap_post_commit_drift(root);
    let widened = run_berth_with_run(
        &foreign_root,
        &[
            "claim",
            "--reservation",
            &second_id,
            "file:shared/loose.rs",
            "--json",
        ],
        FIRST_RUN,
    );
    assert!(widened.status.success(), "{widened:?}");
    dirty_source(&foreign_root, "shared/first.rs");
    dirty_source(root, "own.rs");

    let observed = cheap_post_commit_drift(root);
    let envelope = json_output(&observed);

    assert_eq!(envelope["payload"]["data"]["comparison"], "cheap_delta");
    assert_eq!(envelope["status"], "widened", "{observed:?}");
    assert!(observed_merge_extent_names(root, "shared/first.rs"));
}

/// A holder in another worktree with one recorded uncommitted file outside its claim, and a
/// baseline for the cheap comparison of the acting worktree.
struct RecordedForeignChange {
    repository:   TempDir,
    _worktrees:   TempDir,
    foreign_root: PathBuf,
    foreign_id:   String,
}

fn recorded_foreign_change() -> RecordedForeignChange {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "recorded-holder");
    dirty_source(&foreign_root, "shared/held.rs");
    dirty_source(&foreign_root, "shared/recorded.rs");
    let foreign_id = claim(&foreign_root, "file:shared/held.rs", FIRST_RUN);
    // A standing file of the acting worktree makes the first comparison publish a baseline.
    dirty_source(repository.path(), "shared/held.rs");
    let baseline = cheap_post_commit_drift(repository.path());
    assert_eq!(json_output(&baseline)["status"], "clear", "{baseline:?}");
    assert!(observed_merge_extent_names(
        repository.path(),
        "shared/recorded.rs"
    ));
    RecordedForeignChange {
        repository,
        _worktrees: worktrees,
        foreign_root,
        foreign_id,
    }
}

/// Whether a recorded merge extent of a holder names `path`.
fn observed_merge_extent_names(root: &Path, path: &str) -> bool {
    let path = serde_json::json!(path);
    read_journal(root).iter().any(|event| {
        event["extent"]["scopes"]
            .as_array()
            .is_some_and(|scopes| scopes.iter().any(|scope| scope["path"] == path))
    })
}

#[test]
fn incursion_incident_round_trip_deduplicates_and_resolves() {
    let incursion_repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(incursion_repository.path(), worktrees.path(), "foreign");
    let subject_id = claim(incursion_repository.path(), "file:owned.txt", FIRST_RUN);
    dirty_source(&foreign_root, "shared/entered.txt");
    let foreign_id = claim(&foreign_root, "tree:shared", SECOND_RUN);
    fs::create_dir_all(incursion_repository.path().join("shared"))
        .expect("shared directory should exist");
    fs::write(
        incursion_repository.path().join("shared/entered.txt"),
        "incursion\n",
    )
    .expect("incursion path should write");
    let incursion = drift(
        incursion_repository.path(),
        &["--full", "--reservation", &subject_id],
    );
    let incursion_envelope = json_output(&incursion);
    assert_eq!(incursion.status.code(), Some(1));
    assert_eq!(incursion_envelope["exit_code"], 1);
    assert_eq!(incursion_envelope["status"], "incursion");
    assert_eq!(
        incursion_envelope["blocked_by"],
        serde_json::json!([foreign_id])
    );
    assert!(
        incursion_envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains("Stop"))
    );
    let incursion_event = read_journal(incursion_repository.path())
        .into_iter()
        .find(|event| event["op"] == "incursion")
        .expect("drift should append an incursion");
    let incident_id = incursion_event["incident_id"]
        .as_str()
        .expect("incursion should carry an incident id")
        .to_owned();
    assert_eq!(incursion_event["reservation_id"], subject_id);
    assert_eq!(
        incursion_event["blocked_paths"]
            .as_array()
            .expect("blocked paths")
            .len(),
        1
    );
    assert_eq!(
        incursion_event["blocked_paths"][0]["path"],
        "shared/entered.txt"
    );
    assert_eq!(
        incursion_event["blocked_paths"][0]["holders"],
        serde_json::json!([foreign_id])
    );
    assert_eq!(
        incursion_envelope["payload"]["data"]["results"][0]["effects"][0]["incident_id"],
        incident_id
    );

    let repeated = drift(
        incursion_repository.path(),
        &["--full", "--reservation", &subject_id],
    );
    assert_eq!(repeated.status.code(), Some(1));
    let repeated_events = read_journal(incursion_repository.path());
    assert_eq!(
        repeated_events
            .iter()
            .filter(|event| event["op"] == "incursion")
            .count(),
        1
    );
    assert_eq!(
        json_output(&repeated)["payload"]["data"]["results"][0]["effects"][0]["incident_id"],
        incident_id
    );

    let resolved = resolve_incursion(incursion_repository.path(), &subject_id, &incident_id);
    assert!(resolved.status.success());
    let resolved_envelope = json_output(&resolved);
    assert_eq!(resolved_envelope["status"], "incursion_resolved");
    assert_eq!(
        resolved_envelope["payload"]["data"]["status"],
        "recorded_now"
    );
    let resolved_events = read_journal(incursion_repository.path());
    assert_eq!(
        resolved_events
            .iter()
            .filter(|event| event["op"] == "incursion")
            .count(),
        1
    );
    assert_eq!(
        resolved_events
            .iter()
            .filter(|event| event["op"] == "resolve_incursion")
            .count(),
        1
    );

    assert_resolution_silences_the_same_overlap(&incursion_repository, &subject_id, &incident_id);
}

#[test]
fn incursion_resolution_requires_current_enrollment() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "unenrolled-foreign");
    let subject_id = claim(repository.path(), "file:owned.txt", FIRST_RUN);
    dirty_source(&foreign_root, "shared/entered.txt");
    let _foreign_id = claim(&foreign_root, "tree:shared", SECOND_RUN);
    fs::create_dir_all(repository.path().join("shared")).expect("shared directory should exist");
    fs::write(repository.path().join("shared/entered.txt"), "incursion\n")
        .expect("incursion path should write");
    let observed = drift(repository.path(), &["--full", "--reservation", &subject_id]);
    assert_eq!(json_output(&observed)["status"], "incursion");
    let incident_id = read_journal(repository.path())
        .into_iter()
        .find(|event| event["op"] == "incursion")
        .and_then(|event| event["incident_id"].as_str().map(str::to_owned))
        .expect("drift should append an incident");
    fs::remove_file(repository.path().join(CONFIGURATION_PATH))
        .expect("configuration should remove");

    let rejected = resolve_incursion(repository.path(), &subject_id, &incident_id);

    assert_eq!(rejected.status.code(), Some(4));
    assert_eq!(json_output(&rejected)["status"], "unconfigured");
    assert_eq!(
        journal_events(repository.path(), "resolve_incursion").len(),
        0
    );
}

#[test]
fn linked_worktree_resolve_reports_recorded_same_actor_and_foreign_actor_outcomes() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let subject_root = add_worktree(repository.path(), worktrees.path(), "resolve-subject");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "resolve-foreign");
    let subject_id = claim(&subject_root, "file:owned.txt", FIRST_RUN);
    let sibling_id = claim(&subject_root, "file:sibling.txt", FIRST_RUN);
    dirty_source(&foreign_root, "shared/entered.txt");
    let _foreign_id = claim(&foreign_root, "tree:shared", SECOND_RUN);
    // Another run in another worktree is a different party, so the incident is not its own.
    let wrong_subject_id = claim(&foreign_root, "file:not-the-incident-owner.txt", SECOND_RUN);
    fs::create_dir_all(subject_root.join("shared")).expect("shared directory should exist");
    fs::write(subject_root.join("shared/entered.txt"), "incursion\n")
        .expect("incursion path should write");

    let incursion = drift(&subject_root, &["--full", "--reservation", &subject_id]);
    assert_eq!(json_output(&incursion)["status"], "incursion");
    let incident_id = read_journal(repository.path())
        .into_iter()
        .find(|event| event["op"] == "incursion")
        .and_then(|event| event["incident_id"].as_str().map(str::to_owned))
        .expect("drift should append an incident");

    let first = resolve_incursion(&subject_root, &subject_id, &incident_id);
    assert_successful_incursion_resolution(&first, &subject_id, &incident_id, "recorded_now");

    let resolution_event = read_journal(repository.path())
        .into_iter()
        .find(|event| event["op"] == "resolve_incursion")
        .expect("the first resolve should append its decision");
    assert_eq!(resolution_event["actor"]["run"], FIRST_RUN);

    let same_actor_repeat = resolve_incursion(&subject_root, &subject_id, &incident_id);
    assert_successful_incursion_resolution(
        &same_actor_repeat,
        &subject_id,
        &incident_id,
        "already_recorded_by_same_coordination_actor",
    );

    // A sibling of the same run and worktree shares the incident, so it answers it too.
    let sibling_repeat = resolve_incursion(&subject_root, &sibling_id, &incident_id);
    assert_successful_incursion_resolution(
        &sibling_repeat,
        &sibling_id,
        &incident_id,
        "already_recorded_by_same_coordination_actor",
    );

    let same_actor_wrong_reservation =
        resolve_incursion(&subject_root, &wrong_subject_id, &incident_id);
    assert_eq!(
        same_actor_wrong_reservation.status.code(),
        Some(USAGE_ERROR_EXIT_CODE)
    );
    let mismatch_envelope = json_output(&same_actor_wrong_reservation);
    assert_eq!(mismatch_envelope["status"], "invalid_input");
    assert_eq!(mismatch_envelope["payload"]["kind"], "no_facts");
    assert_eq!(
        mismatch_envelope["message"],
        format!(
            "incursion incident {incident_id} does not belong to reservation {wrong_subject_id}. Run `cargo-berth board --json` to check the incident owner."
        )
    );

    let foreign_actor_repeat = resolve_incursion(&foreign_root, &subject_id, &incident_id);
    assert_foreign_incursion_resolution_rejection(
        &foreign_actor_repeat,
        &subject_id,
        &incident_id,
        &resolution_event,
    );
    assert_eq!(
        journal_events(repository.path(), "resolve_incursion").len(),
        1,
        "replayed repeat resolves must not append another disposition"
    );
}

#[test]
fn a_backlog_of_incursions_reports_its_size_and_clears_in_one_disposition() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "backlog-holder");
    // Two holders means two runs, and one run holds one worktree, so the second holder
    // needs a checkout of its own.
    let second_foreign_root = add_worktree(repository.path(), worktrees.path(), "backlog-second");
    let subject_id = claim(repository.path(), "file:owned.txt", FIRST_RUN);
    dirty_source(&foreign_root, "first-held.txt");
    dirty_source(&second_foreign_root, "second-held.txt");
    let first_holder = claim(&foreign_root, "file:first-held.txt", SECOND_RUN);
    let second_holder = claim(&second_foreign_root, "file:second-held.txt", THIRD_RUN);
    fs::write(repository.path().join("first-held.txt"), "entered\n")
        .expect("first held path should write");
    let first = drift(repository.path(), &["--full", "--reservation", &subject_id]);
    assert_eq!(json_output(&first)["status"], "incursion");
    fs::write(repository.path().join("second-held.txt"), "entered\n")
        .expect("second held path should write");
    let second = drift(repository.path(), &["--full", "--reservation", &subject_id]);
    assert_eq!(json_output(&second)["status"], "incursion");

    let board = run_berth(repository.path(), &["board", "--json"]);
    let entries = json_output(&board)["payload"]["data"]["outstanding_incursions"]["entries"]
        .as_array()
        .expect("the board should list outstanding incursions")
        .clone();

    let straying = entries
        .iter()
        .filter(|entry| entry["straying_reservation_id"] == subject_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        straying.len(),
        2,
        "two incidents stand outstanding: {board:?}"
    );
    for entry in &straying {
        assert_eq!(
            entry["outstanding_count"], 2,
            "a notice must say how many it stands for"
        );
        assert_eq!(
            entry["resolution"]["every_flag"],
            format!("resolve {subject_id} --every-incursion")
        );
    }
    assert!(
        entries
            .iter()
            .filter(|entry| entry["straying_reservation_id"] != subject_id.as_str())
            .all(|entry| entry["outstanding_count"] == 1),
        "the count is per reservation, not a total"
    );

    let cleared = run_berth(
        repository.path(),
        &["resolve", &subject_id, "--every-incursion", "--json"],
    );

    assert!(
        cleared.status.success(),
        "every-incursion failed: {}",
        String::from_utf8_lossy(&cleared.stdout)
    );
    let cleared_envelope = json_output(&cleared);
    assert_eq!(cleared_envelope["status"], "incursion_resolved");
    assert_eq!(
        cleared_envelope["payload"]["data"]["incident_ids"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    let after = run_berth(repository.path(), &["board", "--json"]);
    assert!(
        json_output(&after)["payload"]["data"]["outstanding_incursions"]["entries"]
            .as_array()
            .expect("the board should list outstanding incursions")
            .iter()
            .all(|entry| entry["straying_reservation_id"] != subject_id.as_str()),
        "one disposition clears the whole set"
    );
    let named_holders = straying
        .iter()
        .filter_map(|entry| entry["foreign_reservation_ids"].as_array())
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>();
    assert!(
        named_holders.contains(&first_holder.as_str())
            && named_holders.contains(&second_holder.as_str()),
        "the backlog stands against both holders: {named_holders:?}"
    );
}

#[test]
fn resolve_rejects_an_unknown_incursion_incident() {
    let repository = initialized_repository();
    let reservation_id = claim(repository.path(), "file:owned.txt", FIRST_RUN);

    let rejected = resolve_incursion(
        repository.path(),
        &reservation_id,
        "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d",
    );

    assert_eq!(rejected.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_eq!(json_output(&rejected)["status"], "invalid_input");
    assert!(!journal_text(repository.path()).contains("\"op\":\"resolve_incursion\""));
}

fn drift_with_new_blocker(root: &Path, subject_id: &str, foreign_root: &Path) -> Output {
    let directory = fixture_tempdir("drift-wrapper-");
    let wrapper_path = directory.path().join(GIT_BINARY);
    DirectorySnapshot::write_shared_shell_script(&wrapper_path, COLLISION_GIT_WRAPPER);
    let real_path = std::env::var_os("PATH").expect("test PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(directory.path().to_path_buf()).chain(std::env::split_paths(&real_path)),
    )
    .expect("wrapped PATH should join");

    use_git_read_subprocess(&mut berth_command(env!("CARGO_BIN_EXE_cargo-berth")))
        .args(["drift", "--full", "--reservation", subject_id, "--json"])
        .current_dir(root)
        .env("PATH", wrapped_path)
        .env(FOREIGN_ROOT_ENVIRONMENT, foreign_root)
        .env(REAL_GIT_ENVIRONMENT, git_binary())
        .env(REAL_PATH_ENVIRONMENT, real_path)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(POST_COMMIT_ENVIRONMENT)
        .output()
        .expect("collision drift should run")
}

#[test]
fn collision_with_a_new_blocker_beside_a_known_holder() {
    let repository = initialized_repository();
    let (directory, known) = foreign_worktree(&repository, ACTIVE_BRANCH);
    let (other_directory, newcomer) = foreign_worktree(&repository, RECEIVING_BRANCH);
    let subject = claim(repository.path(), "file:owned.txt", FIRST_RUN);
    let scope = "file:shared/colliding.txt";
    let known_id = claim(&known, scope, SECOND_RUN);
    fs::create_dir_all(known.join("shared")).expect("holder directory");
    dirty_source(&known, "shared/colliding.txt");
    let new_id = claim_with_overlap_answer(
        &newcomer,
        scope,
        THIRD_RUN,
        &[
            "--after",
            &known_id,
            "--overlap-why",
            "the holder lands first",
        ],
    );
    assert_success(&run_berth(repository.path(), &["board", "--json"]));
    fs::create_dir_all(repository.path().join("shared")).expect("subject directory");
    dirty_source(repository.path(), "shared/colliding.txt");

    let output = drift_with_new_blocker(repository.path(), &subject, &newcomer);
    let response = json_output(&output);
    assert_eq!(output.status.code(), Some(1), "{response}");
    let effects = response["payload"]["data"]["results"][0]["effects"]
        .as_array()
        .expect("drift effects");
    assert!(
        effects.iter().any(|effect| effect["kind"] == "collision"
            && effect["foreign_reservation_ids"] == serde_json::json!([new_id])),
        "{response}"
    );
    drop((directory, other_directory));
}

#[test]
fn full_classification_reports_a_locked_widen_collision_without_journaling_it() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "collision-holder");
    let subject_id = claim(repository.path(), "file:owned.txt", FIRST_RUN);
    let colliding_path = "shared/colliding.txt";
    let foreign_id = claim(&foreign_root, &format!("file:{colliding_path}"), SECOND_RUN);
    assert!(
        run_berth(repository.path(), &["board", "--json"])
            .status
            .success()
    );
    fs::create_dir_all(repository.path().join("shared")).expect("shared directory should exist");
    fs::write(
        repository.path().join(colliding_path),
        "unheld before drift\n",
    )
    .expect("colliding path should write");

    let collision = drift_with_new_blocker(repository.path(), &subject_id, &foreign_root);
    let collision_envelope = json_output(&collision);
    let collision_effect = &collision_envelope["payload"]["data"]["results"][0]["effects"][0];

    assert_eq!(collision.status.code(), Some(1));
    assert_eq!(collision_effect["kind"], "collision");
    assert_eq!(
        collision_effect["foreign_reservation_ids"],
        serde_json::json!([foreign_id])
    );
    assert_eq!(
        collision_effect["paths"],
        serde_json::json!([colliding_path])
    );
    let events = read_journal(repository.path());
    assert!(!events.iter().any(|event| {
        event["op"] == "widen"
            && event["added_scopes"]
                .as_array()
                .is_some_and(|scopes| scopes.iter().any(|scope| scope["path"] == colliding_path))
    }));
    assert!(!events.iter().any(|event| event["op"] == "collision"));
}

#[test]
fn post_commit_uses_same_run_and_worktree_reservations_as_coverage() {
    let repository = initialized_repository();
    let first_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    fs::write(repository.path().join("first.txt"), "first reservation\n")
        .expect("first reservation path should write");
    git(repository.path(), &["add", "first.txt"]);

    let committed = git_output(
        repository.path(),
        &["commit", "-m", "first reservation work"],
    );

    assert!(committed.status.success(), "{committed:?}");
    assert_eq!(committed.stderr, [] as [u8; 0]);
    let journal = journal_text(repository.path());
    assert!(!journal.contains(&format!(
        "\"op\":\"widen\",\"reservation_id\":\"{second_id}\""
    )));
    assert!(!journal.contains(&format!(
        "\"op\":\"incursion\",\"reservation_id\":\"{second_id}\""
    )));
    assert!(journal.contains(&first_id));
}

/// An answer recorded for one reservation answers its same-run, same-worktree siblings.
///
/// A lane answered an incursion on its first reservation, then claimed more reservations
/// under the same run in the same worktree while the entered file was still dirty. The next
/// commit's drift charged the same entered file to every new sibling as a fresh incursion,
/// though none of them had edited it and the overlap was already answered.
#[test]
fn an_answered_incursion_covers_a_sibling_claimed_after_the_answer() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "answered-foreign");
    dirty_source(&foreign_root, "shared/entered.txt");
    let foreign_id = claim(&foreign_root, "tree:shared", SECOND_RUN);
    let first_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    dirty_source(repository.path(), "shared/entered.txt");

    let entered = drift(repository.path(), &["--full", "--reservation", &first_id]);
    assert_eq!(
        json_output(&entered)["status"],
        "incursion",
        "the entered file should raise an incursion: {}",
        String::from_utf8_lossy(&entered.stdout)
    );
    let incursion_event = read_journal(repository.path())
        .into_iter()
        .find(|event| event["op"] == "incursion")
        .expect("drift should append an incursion");
    assert_eq!(incursion_event["reservation_id"], first_id);
    assert_eq!(
        incursion_event["blocked_paths"][0]["holders"],
        serde_json::json!([foreign_id])
    );
    let incident_id = incursion_event["incident_id"]
        .as_str()
        .expect("incursion should carry an incident id")
        .to_owned();
    let resolved = resolve_incursion(repository.path(), &first_id, &incident_id);
    assert_successful_incursion_resolution(&resolved, &first_id, &incident_id, "recorded_now");

    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    fs::write(repository.path().join("first.txt"), "first reservation\n")
        .expect("first reservation path should write");
    fs::write(repository.path().join("second.txt"), "second reservation\n")
        .expect("second reservation path should write");
    git(repository.path(), &["add", "first.txt", "second.txt"]);
    let committed = git_output(repository.path(), &["commit", "-m", "both reservations"]);

    assert!(committed.status.success(), "{committed:?}");
    let warning = String::from_utf8_lossy(&committed.stderr);
    assert!(
        !warning.to_lowercase().contains("incursion"),
        "the answered overlap must not warn again: {warning}"
    );
    // The entered file is still outside the reservation, so the text must not deny it.
    let answered = drift(repository.path(), &["--full", "--reservation", &first_id]);
    assert_eq!(
        json_output(&answered)["message"],
        "The drift check found no new problem and changed no reservation."
    );
    let incursions = journal_events(repository.path(), "incursion");
    assert!(
        !incursions
            .iter()
            .any(|event| event["reservation_id"] == second_id),
        "the sibling shares the first reservation's answer: {incursions:?}"
    );
    assert_eq!(incursions.len(), 1, "only the answered incident stands");
}

/// Committed evidence survives a later holder joining the same overlap.
#[test]
fn a_resolved_committed_incursion_stays_resolved_when_holders_grow() {
    let fixture = CommittedIncursionFixture::new();
    fixture.observe_and_resolve();
    let (_directory, added_holder) = foreign_worktree(&fixture.repository, "additional-holder");
    dirty_source(&added_holder, "shared/entered.txt");
    fixture.add_holder(&added_holder);

    let observed = fixture.observe();

    assert_success(&observed);
    assert_eq!(
        incursion_effects(&json_output(&observed)),
        [] as [serde_json::Value; 0]
    );
    assert_eq!(
        fixture.incident_count(),
        1,
        "holder growth is the same answered entry"
    );
}

#[test]
fn a_new_commit_reopens_a_resolved_incursion_on_the_same_path() {
    let fixture = CommittedIncursionFixture::new();
    fixture.observe_and_resolve();
    let next_commit =
        commit_entering_path(&fixture.subject_root, "shared/entered.txt", "new entry\n");

    let observed = fixture.observe();
    let effects = incursion_effects(&json_output(&observed));

    assert_eq!(json_output(&observed)["status"], "incursion");
    assert_eq!(fixture.incident_count(), 2);
    assert_entering_commit(&incursion_for(&effects, "shared/entered.txt"), &next_commit);
}

#[test]
fn a_committed_and_dirty_path_keeps_its_entering_commit_evidence() {
    let fixture = CommittedIncursionFixture::new();
    fs::write(
        fixture.subject_root.join("shared/entered.txt"),
        "later uncommitted work\n",
    )
    .expect("dirty entered path writes");
    fixture.observe_and_resolve();
    let (_directory, added_holder) =
        foreign_worktree(&fixture.repository, "mixed-additional-holder");
    dirty_source(&added_holder, "shared/entered.txt");
    fixture.add_holder(&added_holder);

    let observed = fixture.observe();

    assert_success(&observed);
    assert_eq!(
        fixture.incident_count(),
        1,
        "a dirty path must retain its answered commit evidence"
    );
}

#[test]
fn legacy_paired_incursion_answers_keep_holder_subset_coverage() {
    assert_legacy_incursion_coverage(LegacyIncursionLayout::PairedPaths);
}

#[test]
fn legacy_independent_incursion_answers_keep_holder_subset_coverage() {
    assert_legacy_incursion_coverage(LegacyIncursionLayout::IndependentPathsAndHolders);
}

#[test]
fn a_committed_incursion_names_the_commits_that_introduced_its_paths() {
    let repository = initialized_repository();
    let (_foreign_directory, foreign_root) = foreign_worktree(&repository, "provenance");
    let (_other_holder_directory, other_holder_root) =
        foreign_worktree(&repository, "uncommitted-holder");
    dirty_source(repository.path(), "held.txt");
    dirty_source(&other_holder_root, "also-held.txt");
    let holder_id = claim(repository.path(), "file:held.txt", FIRST_RUN);
    claim(&other_holder_root, "file:also-held.txt", THIRD_RUN);
    let subject_id = claim(&foreign_root, "file:own.txt", SECOND_RUN);
    fs::write(foreign_root.join("held.txt"), "entered holder scope\n")
        .expect("held path should write");
    git(&foreign_root, &["add", "held.txt"]);
    git(
        &foreign_root,
        &["commit", "--quiet", "-m", "enter the holder scope"],
    );
    let entering_commit = git_stdout(&foreign_root, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    // A second held path entered but never committed, so the commit list must not claim it.
    fs::write(foreign_root.join("also-held.txt"), "entered uncommitted\n")
        .expect("second held path should write");

    let reported = run_berth_with_run(
        &foreign_root,
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        SECOND_RUN,
    );
    let envelope = json_output(&reported);

    assert_eq!(envelope["status"], "incursion");
    // Each held path has its own holder, so each is reported against that holder alone.
    let effects = incursion_effects(&envelope);
    assert_eq!(
        effects.len(),
        2,
        "each held path has its own holder: {envelope}"
    );
    let committed = incursion_for(&effects, "held.txt");
    let uncommitted = incursion_for(&effects, "also-held.txt");

    let commits = committed["commits"]
        .as_array()
        .expect("an incursion should carry a commit list");
    assert_eq!(
        commits.len(),
        1,
        "only the committed path came from a commit: {committed}"
    );
    assert_eq!(commits[0]["commit"], entering_commit);
    assert_eq!(commits[0]["subject"], "enter the holder scope");
    assert_eq!(
        commits[0]["origin"], "phase_authored",
        "trunk does not carry the entering commit"
    );
    assert_eq!(commits[0]["paths"][0], "held.txt");
    assert_eq!(
        commits[0]["paths"].as_array().map(Vec::len),
        Some(1),
        "the uncommitted path has no commit behind it"
    );
    assert_eq!(
        uncommitted["commits"].as_array().map(Vec::len),
        Some(0),
        "the uncommitted path has no commit behind it: {uncommitted}"
    );
    let message = envelope["payload"]["message"]
        .as_str()
        .or_else(|| envelope["message"].as_str())
        .unwrap_or_default()
        .to_owned();
    let rendered = format!("{message}{}", String::from_utf8_lossy(&reported.stderr));
    assert!(
        rendered.contains(&entering_commit[..8])
            && rendered.contains(
                "on this phase's own line, not on the first-parent line of a named holder",
            ),
        "the incursion message should name the commit: {rendered}"
    );
    assert!(rendered.contains(&holder_id));
}

/// A holder that claimed after a commit was not entered by that commit.
///
/// A phase range keeps a commit until the phase advances, so a claim taken days later over
/// a long-lived shared path once turned every earlier commit to it into an incursion the
/// operator was told to stop and resolve. The holders asked about a committed path are the
/// ones in force when it was committed.
#[test]
fn a_claim_taken_after_a_commit_is_not_entered_by_it() {
    let repository = initialized_repository();
    git(
        repository.path(),
        &["checkout", "--quiet", "-b", "authorship-subject"],
    );
    let (_foreign_directory, foreign_root) = foreign_worktree(&repository, "late-holder");
    let subject_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    dirty_source(&foreign_root, "shared.txt");
    let late_holder_id = claim(&foreign_root, "file:shared.txt", SECOND_RUN);
    fs::write(
        repository.path().join("shared.txt"),
        "written before the holder's claim time\n",
    )
    .expect("shared path writes");
    git(repository.path(), &["add", "shared.txt"]);
    // Backdate the commit instead of sleeping. Claiming first also prevents reconciliation
    // from acquiring the unclaimed path while constructing the later holder.
    let committed = commit_with_date(
        repository.path(),
        "earlier shared work",
        "2020-01-01T00:00:00Z",
    );
    assert_success(&committed);

    let reported = run_berth_with_run(
        repository.path(),
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        FIRST_RUN,
    );
    let envelope = json_output(&reported);

    assert_success(&reported);
    assert!(
        incursion_effects(&envelope).is_empty(),
        "a holder claimed after the commit was not entered by it: {envelope}"
    );
    assert!(
        !read_journal(repository.path())
            .iter()
            .any(|event| event["op"] == "incursion"),
        "no incident may be recorded against {late_holder_id}"
    );
}

/// A holder that claimed before a commit is entered by it, and the commit is named.
#[test]
fn a_claim_taken_before_a_commit_is_entered_by_it() {
    let repository = initialized_repository();
    // Keep lane-authored commits off the local integration target.
    git(
        repository.path(),
        &["checkout", "--quiet", "-b", "authorship-subject"],
    );
    let (_foreign_directory, foreign_root) = foreign_worktree(&repository, "early-holder");
    let subject_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    claim(repository.path(), "file:second.txt", FIRST_RUN);
    dirty_source(&foreign_root, "shared.txt");
    let holder_id = claim(&foreign_root, "file:shared.txt", SECOND_RUN);
    assert!(
        run_berth(repository.path(), &["board", "--json"])
            .status
            .success()
    );
    fs::write(repository.path().join("shared.txt"), "written while held\n")
        .expect("shared path should write");
    git(repository.path(), &["add", "shared.txt"]);
    let committed = commit_with_date(
        repository.path(),
        "enter the held path",
        "2030-01-01T00:00:00Z",
    );
    assert!(
        committed.status.success(),
        "{}",
        String::from_utf8_lossy(&committed.stderr)
    );
    let entering_commit = git_stdout(repository.path(), &["rev-parse", "HEAD"]);

    let reported = run_berth_with_run(
        repository.path(),
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        FIRST_RUN,
    );
    let envelope = json_output(&reported);

    assert_eq!(envelope["status"], "incursion", "{envelope}");
    let effects = incursion_effects(&envelope);
    let incursion = incursion_for(&effects, "shared.txt");
    assert_eq!(
        incursion["foreign_reservation_ids"],
        serde_json::json!([holder_id])
    );
    assert_eq!(
        incursion["commits"][0]["commit"], entering_commit,
        "the commit made while the holder stood is named: {incursion}"
    );
}

#[test]
fn incursion_attribution_treats_pathspec_magic_as_literal_path_text() {
    let repository = initialized_repository();
    let (_foreign_directory, foreign_root) = foreign_worktree(&repository, "literal-pathspecs");
    let colon_path = ":held.txt";
    let glob_path = "held*[name].txt";
    dirty_source(repository.path(), colon_path);
    dirty_source(repository.path(), glob_path);
    claim(repository.path(), &format!("file:{colon_path}"), FIRST_RUN);
    claim(repository.path(), &format!("file:{glob_path}"), FIRST_RUN);
    let subject_id = claim(&foreign_root, "file:own.txt", SECOND_RUN);
    fs::write(foreign_root.join(colon_path), "colon path\n").expect("colon path should write");
    fs::write(foreign_root.join(glob_path), "glob path\n").expect("glob path should write");
    git(&foreign_root, &["add", "-A"]);
    git(
        &foreign_root,
        &["commit", "--quiet", "-m", "enter literal holder paths"],
    );

    let reported = run_berth_with_run(
        &foreign_root,
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        SECOND_RUN,
    );
    let envelope = json_output(&reported);
    // The branch protects both literal paths; gather every attributed commit path.
    let effects = incursion_effects(&envelope);
    assert!(
        !effects.is_empty(),
        "drift should report an incursion: {envelope}"
    );
    let commit_paths: Vec<String> = effects
        .iter()
        .filter_map(|effect| effect["commits"].as_array())
        .flatten()
        .filter_map(|commit| commit["paths"].as_array())
        .flatten()
        .filter_map(|path| path.as_str().map(ToOwned::to_owned))
        .collect();

    assert!(commit_paths.iter().any(|path| path == colon_path));
    assert!(commit_paths.iter().any(|path| path == glob_path));
}

#[test]
fn batched_attribution_matches_per_path_history_across_git_path_cases() {
    let fixture = prepare_differential_attribution_repository();
    commit_path_encoding_history(&fixture.subject_root);
    commit_conflict_resolution_only_history(&fixture.trunk_root, &fixture.subject_root);
    let selected_paths = differential_attribution_paths();
    let reference = per_path_incursion_attribution(
        &fixture.subject_root,
        &fixture.phase_start,
        &selected_paths,
    );
    let reported = run_berth_with_run(
        &fixture.subject_root,
        &[
            "drift",
            "--full",
            "--reservation",
            &fixture.subject_reservation_id,
            "--json",
        ],
        SECOND_RUN,
    );
    let envelope = json_output(&reported);
    assert_eq!(
        envelope["payload"]["kind"], "drift",
        "differential drift failed before reporting: {envelope:#}"
    );
    let batched = reported_incursion_attribution(&envelope, &fixture.subject_reservation_id);

    assert_eq!(batched, reference);
    assert!(
        batched
            .values()
            .all(|commit| !commit.paths.contains("held/merged.txt")),
        "side-branch imports are not unit-authored incursion evidence"
    );
    assert!(batched.values().any(|commit| {
        commit.paths.contains("held/conflict-only.txt")
            && commit.subject == "resolve with held path"
    }));
    let merge_only_commits = batched
        .values()
        .filter(|commit| commit.paths.contains("held/conflict-only.txt"))
        .collect::<Vec<_>>();
    assert_eq!(merge_only_commits.len(), 1);
    assert_eq!(merge_only_commits[0].subject, "resolve with held path");
}

#[test]
fn mixed_anchor_batch_preserves_two_valid_and_one_independent_history() {
    const VALID_ANCHOR_COUNT: usize = 2;

    let repository = initialized_repository();
    let (_foreign_directory, foreign_root) = foreign_worktree(&repository, "anchor-matrix");
    dirty_source(repository.path(), "held/entered.txt");
    claim(repository.path(), "tree:held", FIRST_RUN);
    let valid_ids = create_valid_anchor_reservations(&foreign_root, VALID_ANCHOR_COUNT);
    let independent_id =
        claim_independent_history_reservation(&foreign_root, repository.path(), "anchor-matrix");
    let stale_id = claim_stale_anchor_reservation(&foreign_root);
    let unreadable = claim_unreadable_phase_start_reservation(&foreign_root);

    fs::create_dir_all(foreign_root.join("held")).expect("held directory should exist");
    fs::write(
        foreign_root.join("held/entered.txt"),
        "entered holder scope\n",
    )
    .expect("held path should write");
    git(&foreign_root, &["add", "held/entered.txt"]);
    GIT.run_without_hooks(
        &foreign_root,
        ["commit", "--quiet", "-m", "anchor matrix incursion"],
    );
    let entering_commit = git_stdout(&foreign_root, &["rev-parse", "HEAD"]);

    let reported = post_commit_drift(&foreign_root, &[]);
    let envelope = json_output(&reported);
    let results = envelope["payload"]["data"]["results"]
        .as_array()
        .expect("anchor matrix should report every reservation");
    for reservation_id in valid_ids.iter().chain(std::iter::once(&independent_id)) {
        let result = results
            .iter()
            .find(|result| result["reservation_id"] == reservation_id.as_str())
            .expect("valid reservation should remain in the report");
        assert_eq!(
            result["status"], "changed",
            "reservation {reservation_id} did not report a changed result: {result:#}"
        );
        assert!(
            result["effects"]
                .as_array()
                .is_some_and(|effects| effects.iter().any(|effect| effect["kind"] == "incursion")),
            "reservation {reservation_id} did not report an incursion: {result:#}"
        );
        let commits = result_incursion_commits(results, reservation_id);
        assert!(
            commits
                .iter()
                .any(|commit| commit["commit"] == entering_commit),
            "reservation {reservation_id} lost valid attribution: {commits:?}"
        );
    }
    assert_eq!(
        result_incursion_commits(results, &valid_ids[0])[0]["commit"],
        entering_commit
    );
    let stale_result = results
        .iter()
        .find(|result| result["reservation_id"] == stale_id)
        .expect("stale reservation should remain in the report");
    assert!(
        stale_result["effects"]
            .as_array()
            .is_some_and(|effects| effects.iter().any(|effect| effect["kind"] == "incursion")),
        "stale reservation did not report an incursion: {stale_result:#}"
    );
    assert_eq!(
        result_incursion_commits(results, &stale_id),
        [] as [serde_json::Value; 0]
    );
    let missing_result = results
        .iter()
        .find(|result| result["reservation_id"] == unreadable.reservation_id)
        .expect("missing-anchor reservation should remain in the report");
    assert_eq!(missing_result["status"], "phase_start_object_unknown");
    assert_eq!(missing_result["phase_start"], unreadable.phase_start);
}

/// The hook must not hide a lost phase start behind the incursion of a sibling reservation.
#[test]
fn the_bash_hook_states_an_unreadable_phase_start_beside_an_incursion() {
    let repository = initialized_repository();
    let (_foreign_directory, foreign_root) = foreign_worktree(&repository, "lost-phase-start");
    dirty_source(repository.path(), HELD_PATH);
    claim(repository.path(), &format!("file:{HELD_PATH}"), FIRST_RUN);
    let entering_id = claim(&foreign_root, "file:own.txt", SECOND_RUN);
    let unreadable = claim_unreadable_phase_start_reservation(&foreign_root);
    fs::write(foreign_root.join(HELD_PATH), "entered holder scope\n")
        .expect("held path should write");

    let payload = serde_json::json!({
        "cwd": foreign_root,
        "session_id": "lost-phase-start",
        "tool_name": "Bash",
        "tool_input": { "command": "true" },
    });
    let hook = spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        &foreign_root,
        "post-tool-use",
        &serde_json::to_vec(&payload).expect("payload should render"),
        &AmbientHarnessSession::Absent,
    )
    .expect("the Bash hook should run");
    assert!(hook.status.success(), "{hook:?}");

    let answer = json_output(&hook);
    let detail = answer["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("the hook should state the drift");
    for expected in [
        format!("INCURSION: reservation {entering_id} entered {HELD_PATH}"),
        format!(
            "Reservation {} could not be compared because git could not read phase-start object {}.",
            unreadable.reservation_id, unreadable.phase_start
        ),
    ] {
        assert!(detail.contains(&expected), "missing {expected}: {detail}");
    }
}

#[test]
fn merged_trunk_commits_do_not_raise_an_incursion() {
    let repository = initialized_repository();
    let (_foreign_directory, foreign_root) = foreign_worktree(&repository, "receives-trunk");
    let subject_id = claim(&foreign_root, "file:own.txt", SECOND_RUN);
    let holder_id = claim(repository.path(), "file:held.txt", FIRST_RUN);
    fs::write(repository.path().join("held.txt"), "trunk work\n").expect("held path should write");
    git(repository.path(), &["add", "held.txt"]);
    let committed = commit_with_date(repository.path(), "trunk work", "2030-01-01T00:00:00Z");
    assert!(
        committed.status.success(),
        "{}",
        String::from_utf8_lossy(&committed.stderr)
    );
    // The holder still edits this path after its earlier version reached trunk.
    dirty_source(repository.path(), "held.txt");
    // Taking trunk's work into the phase puts a commit the phase never wrote inside
    // <phase_start>..HEAD, which is how a false incursion arrives.
    assert!(
        run_berth(repository.path(), &["board", "--json"])
            .status
            .success()
    );
    GIT.run_without_hooks(&foreign_root, ["merge", "--quiet", "main"]);

    let reported = run_berth_with_run(
        &foreign_root,
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        SECOND_RUN,
    );
    let envelope = json_output(&reported);

    assert_success(&reported);
    assert!(incursion_effects(&envelope).is_empty(), "{envelope}");
    assert!(
        !read_journal(repository.path())
            .iter()
            .any(|event| { event["op"] == "incursion" && event["reservation_id"] == subject_id }),
        "receiving the holder's trunk commit must not create an incident for {holder_id}"
    );
}

#[test]
fn an_integrated_fast_forward_is_not_a_post_write() {
    let (repo, lane, _) = integrated_merge_fixture();
    let claims_before = repo
        .journal()
        .iter()
        .filter(|event| event["op"] == "claim")
        .count();
    repo.git_without_hooks(&lane, &["merge", "--ff-only", "integration"]);
    let observed = post_commit_drift(&lane, &[]);
    assert_success(&observed);
    assert_eq!(json(&observed)["status"], "clear", "{}", json(&observed));
    assert_eq!(
        repo.journal()
            .iter()
            .filter(|event| event["op"] == "claim")
            .count(),
        claims_before
    );
    assert!(
        !repo
            .journal()
            .iter()
            .any(|event| { event["op"] == "widen" || event["op"] == "incursion" })
    );
}

#[test]
fn an_integrated_merge_fast_forward_without_a_reservation_is_not_a_write() {
    let repo = IntegrationRepository::new(BERTH_EXECUTABLE);
    let lane = repo.lane("unreserved-receiver", "integration");
    assert_success(&repo.run(&lane, &["board", "--json"]));
    let contributor = repo.lane("integrated-contributor", "integration");
    commit_entering_path(&contributor, "integration.txt", "contributor change\n");
    commit_entering_path(&contributor, "added.txt", "contributor addition\n");
    commit_entering_path(&repo.integration, "target.txt", "target change\n");
    repo.git_without_hooks(
        &repo.integration,
        &["merge", "--no-ff", "--no-commit", "integrated-contributor"],
    );
    fs::write(repo.integration.join("integration.txt"), "merged content\n")
        .expect("merge resolution should write");
    repo.git_without_hooks(&repo.integration, &["add", "integration.txt"]);
    repo.git_without_hooks(
        &repo.integration,
        &["commit", "--quiet", "-m", "integration merge"],
    );
    assert!(!repo.journal().iter().any(|event| event["op"] == "claim"));
    repo.git_without_hooks(&lane, &["merge", "--ff-only", "integration"]);
    assert_eq!(git_stdout(&lane, &["status", "--porcelain"]), "");

    let observed = post_commit_drift(&lane, &[]);
    assert_success(&observed);
    assert_eq!(json(&observed)["status"], "clear", "{}", json(&observed));
    assert!(!repo.journal().iter().any(|event| event["op"] == "claim"));
}

#[test]
fn merging_an_unrecorded_merge_branch_does_not_enter_or_widen_its_paths() {
    let repository = initialized_repository();
    let (_directory, lane) = foreign_worktree(&repository, "merge-receiver");
    GIT.run_without_hooks(
        repository.path(),
        ["switch", "--quiet", "-c", PRODUCTION_BRANCH],
    );
    claim(&lane, "file:plan.md", SECOND_RUN);
    // Only main is recorded as a target; production carries landed work from other units.
    claim(repository.path(), &format!("file:{HELD_PATH}"), FIRST_RUN);
    fs::write(
        repository.path().join("received.txt"),
        "unheld landed work\n",
    )
    .expect("unheld path writes");
    git(repository.path(), &["add", "received.txt"]);
    commit_path_without_hooks(repository.path(), HELD_PATH, "landed work\n");
    fs::write(repository.path().join(HELD_PATH), "holder still working\n").expect("holder edit");
    merge_without_hooks(&lane, PRODUCTION_BRANCH);
    commit_path_without_hooks(&lane, "plan.md", "unit plan after merge\n");

    let observed = post_commit_drift(&lane, &[]);
    let response = json(&observed);
    assert_success(&observed);
    assert_eq!(response["status"], "clear", "{response}");
    assert!(
        !read_journal(repository.path())
            .iter()
            .any(|event| { event["op"] == "incursion" || event["op"] == "widen" }),
        "the merge's imported held and unheld paths are not unit writes: {response}"
    );
}

#[test]
fn a_resolution_in_an_unrecorded_merge_branch_merge_still_enters_the_held_path() {
    let repository = initialized_repository();
    let (_directory, lane) = foreign_worktree(&repository, "merge-resolver");
    GIT.run_without_hooks(
        repository.path(),
        ["switch", "--quiet", "-c", PRODUCTION_BRANCH],
    );
    claim(&lane, "file:plan.md", SECOND_RUN);
    claim(repository.path(), &format!("file:{HELD_PATH}"), FIRST_RUN);
    commit_path_without_hooks(&lane, HELD_PATH, "unit side\n");
    commit_path_without_hooks(repository.path(), HELD_PATH, "merge branch side\n");
    fs::write(repository.path().join(HELD_PATH), "holder still working\n").expect("holder edit");
    // Both sides add `HELD_PATH` with different contents.
    merge_into_conflict(&lane, PRODUCTION_BRANCH);
    let resolution = commit_entering_path(&lane, HELD_PATH, "unit resolution\n");

    let observed = post_commit_drift(&lane, &[]);
    let response = json(&observed);
    assert_eq!(response["status"], "incursion", "{response}");
    let effects = incursion_effects(&response);
    let entered = incursion_for(&effects, HELD_PATH);
    // The resolution itself remains unit-authored evidence.
    assert_entering_commit(&entered, &resolution);
}

fn checkpoint_reservation(worktree: &Path, reservation_id: &str) {
    let checkpointed = run_berth(worktree, &["release", reservation_id, "--json"]);
    assert_reservation_open(&checkpointed);
    assert_eq!(
        json(&checkpointed)["payload"]["data"]["status"],
        "checkpointed"
    );
}

fn assert_reports_reservation(response: &serde_json::Value, reservation_id: &str) {
    assert!(
        response["payload"]["data"]["results"]
            .as_array()
            .expect("drift results")
            .iter()
            .any(|result| result["reservation_id"] == reservation_id),
        "{response}"
    );
}

fn assert_received_work(repository_root: &Path, response: &serde_json::Value) {
    assert!(incursion_effects(response).is_empty(), "{response}");
    assert!(
        journal_events(repository_root, "incursion").is_empty(),
        "{response}"
    );
}

fn assert_drift_reports_received_work(repository_root: &Path, lane: &Path, reservation_id: &str) {
    let report = post_commit_drift(lane, &[]);
    assert_success(&report);
    let response = json(&report);
    assert_reports_reservation(&response, reservation_id);
    assert_received_work(repository_root, &response);
}

/// Peer work that enters a lane below the other parent of a merge.
///
/// The main checkout holds `HELD_PATH` and still edits it. The peer changes that file after an
/// order that puts the holder first, and checkpoints its work.
struct FinishedPeerWork {
    repository:   TempDir,
    _directories: [TempDir; 2],
    holder_id:    String,
    peer:         PathBuf,
    peer_id:      String,
    lane:         PathBuf,
}

/// Whether the lane merged another branch before the merge under test.
#[derive(Clone, Copy)]
enum EarlierLaneMerge {
    None,
    Present,
}

impl FinishedPeerWork {
    fn new(earlier_merge: EarlierLaneMerge) -> Self {
        let repository = initialized_repository();
        let main = repository.path();
        let (peer_directory, peer) = foreign_worktree(&repository, "finished-peer");
        let (lane_directory, lane) = foreign_worktree(&repository, RECEIVING_BRANCH);
        let holder_id = claim(main, &format!("file:{HELD_PATH}"), FIRST_RUN);
        dirty_source(main, HELD_PATH);
        let peer_id = claim_with_overlap_answer(
            &peer,
            &format!("file:{HELD_PATH}"),
            SECOND_RUN,
            &[
                "--after",
                &holder_id,
                "--overlap-why",
                "the holder lands first",
            ],
        );
        claim(&lane, "file:own.txt", THIRD_RUN);
        if matches!(earlier_merge, EarlierLaneMerge::Present) {
            git(&lane, &["switch", "--quiet", "-c", EARLIER_BRANCH]);
            commit_path_without_hooks(&lane, "earlier.txt", "earlier branch\n");
            git(&lane, &["switch", "--quiet", RECEIVING_BRANCH]);
            merge_without_hooks(&lane, EARLIER_BRANCH);
        }
        commit_path_without_hooks(&lane, "own.txt", "lane work\n");
        Self {
            repository,
            _directories: [peer_directory, lane_directory],
            holder_id,
            peer,
            peer_id,
            lane,
        }
    }

    fn checkpoint_peer(&self) { checkpoint_reservation(&self.peer, &self.peer_id); }

    /// Put one more commit on `peer_commit`, merge that branch into the lane and check the merge.
    fn merge_below_a_later_commit(&self, peer_commit: &str) -> serde_json::Value {
        git(
            &self.peer,
            &["switch", "--quiet", "-c", PRODUCTION_BRANCH, peer_commit],
        );
        commit_path_without_hooks(&self.peer, "later.txt", "later work\n");
        merge_without_hooks(&self.lane, PRODUCTION_BRANCH);
        json(&post_commit_drift(&self.lane, &[]))
    }

    fn assert_received(&self, response: &serde_json::Value) {
        assert_received_work(self.repository.path(), response);
    }

    fn assert_entered_by(&self, response: &serde_json::Value, commit: &str) {
        let entered = incursion_for(&incursion_effects(response), HELD_PATH);
        assert!(
            entered["foreign_reservation_ids"]
                .as_array()
                .expect("entered holders")
                .iter()
                .any(|holder| *holder == self.holder_id),
            "{response}"
        );
        assert_entering_commit(&entered, commit);
    }
}

/// The holder and the lane each have work outside the target.
struct HolderMerge {
    repository:   TempDir,
    _directories: [TempDir; 2],
    holder:       PathBuf,
    holder_id:    String,
    lane:         PathBuf,
    lane_id:      String,
}

impl HolderMerge {
    fn new() -> Self {
        let fixture = Self::at_phase_start();
        commit_path_without_hooks(&fixture.lane, "own.txt", "lane work\n");
        fixture
    }

    fn at_phase_start() -> Self { Self::in_repository(initialized_repository()) }

    fn in_repository(repository: TempDir) -> Self {
        Self::before_lane_claim(repository, "own.txt", |_| {})
    }

    fn before_lane_claim(
        repository: TempDir,
        lane_path: &str,
        prepare: impl FnOnce(&Path),
    ) -> Self {
        let (holder_directory, holder) = foreign_worktree(&repository, ACTIVE_BRANCH);
        let (lane_directory, lane) = foreign_worktree(&repository, RECEIVING_BRANCH);
        prepare(&lane);
        let holder_id = claim(&holder, &format!("file:{HELD_PATH}"), FIRST_RUN);
        let lane_id = claim(&lane, &format!("file:{lane_path}"), SECOND_RUN);
        Self {
            repository,
            _directories: [holder_directory, lane_directory],
            holder,
            holder_id,
            lane,
            lane_id,
        }
    }

    fn checkpoint(&self) {
        commit_path_without_hooks(&self.holder, HELD_PATH, "old work\n");
        checkpoint_reservation(&self.holder, &self.holder_id);
    }

    /// `ActingHeadContainment::remaining_protection` excludes clean work that the lane already has.
    /// Record a later change to the held file before drift or worktree removal.
    fn record_later_work(&self) {
        commit_path_without_hooks(&self.holder, HELD_PATH, "later holder work\n");
        assert_success(&run_berth(&self.holder, &["board", "--json"]));
    }

    fn drift_with_holder_edit(&self) -> Output {
        self.record_later_work();
        dirty_source(&self.holder, HELD_PATH);
        post_commit_drift(&self.lane, &[])
    }

    fn restore_earlier_received_version(&self) -> String {
        restore_earlier_received_version(&self.holder, &self.lane, HELD_PATH)
    }

    fn reject_third_party_change(&self) -> String {
        let (_directory, third) = foreign_worktree(&self.repository, PRODUCTION_BRANCH);
        commit_path_without_hooks(&self.holder, HELD_PATH, "holder work\n");
        merge_without_hooks(&self.lane, ACTIVE_BRANCH);
        commit_path_without_hooks(&third, HELD_PATH, "third party work\n");
        merge_into_conflict(&self.lane, PRODUCTION_BRANCH);
        commit_entering_path(&self.lane, HELD_PATH, "holder work\n")
    }

    fn drift_while_holder_edits(&self) -> Output {
        dirty_source(&self.holder, HELD_PATH);
        assert_success(&run_berth(&self.holder, &["board", "--json"]));
        post_commit_drift(&self.lane, &[])
    }

    fn assert_keeps_holder_version(&self) {
        self.reject_third_party_change();
        let report = self.drift_while_holder_edits();
        assert_success(&report);
        assert_received_work(self.repository.path(), &json(&report));
    }

    fn remove_holder(&self) {
        self.record_later_work();
        git(
            self.repository.path(),
            &[
                "worktree",
                "remove",
                self.holder.to_str().expect("holder path"),
            ],
        );
    }

    fn assert_received(&self) {
        let response = json(&self.drift_with_holder_edit());
        assert_received_work(self.repository.path(), &response);
    }
}

fn first_drift_after_holder_merge(fixture: &HolderMerge) -> Output {
    let output = run_berth(&fixture.lane, &["drift", "--full", "--json"]);
    let response = json_output(&output);
    for result in response["payload"]["data"]["results"]
        .as_array()
        .expect("results")
    {
        if result["status"] == "unchanged" {
            assert!(result["effects"].is_null(), "{response}");
            continue;
        }
        assert_eq!(result["status"], "changed", "{response}");
        for effect in result["effects"].as_array().expect("effects") {
            assert_ne!(effect["kind"], "collision", "{response}");
        }
    }
    output
}

fn assert_unreserved_files_after_holder_merge(fixture: &HolderMerge, expected: &str) {
    commit_path_without_hooks(&fixture.holder, FREE_PATH, "unreserved work\n");
    // Record the holder's commits before the merge, as its commit hook does.
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    assert_holder_merge_message_and_scopes(
        fixture,
        &format!("Committed changes are in files that no reservation holds: {expected}."),
    );
}

fn assert_unrecorded_holder_merge(fixture: &HolderMerge) {
    commit_path_without_hooks(&fixture.holder, FREE_PATH, "unreserved work\n");
    assert_holder_merge_message_and_scopes(
        fixture,
        "The drift check found no new problem and changed no reservation.",
    );
}

fn assert_holder_merge_message_and_scopes(fixture: &HolderMerge, expected: &str) {
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);

    let output = first_drift_after_holder_merge(fixture);
    assert_success(&output);
    let response = json_output(&output);
    assert_received_work(fixture.repository.path(), &response);
    assert_eq!(response["message"], expected);
    assert_lane_scopes(fixture, &["own.txt"]);
}

#[test]
fn holder_merge_first_drift_accepts_the_unrecorded_free_file() {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    assert_unrecorded_holder_merge(&fixture);
}

#[test]
fn holder_merge_first_drift_accepts_the_unrecorded_free_file_after_checkpoint() {
    let fixture = HolderMerge::new();
    fixture.checkpoint();
    assert_unrecorded_holder_merge(&fixture);
}

#[test]
fn holder_merge_first_drift_accepts_a_declared_file_first_committed_after_checkpoint() {
    let fixture = HolderMerge::new();
    assert_success(&run_berth_with_run(
        &fixture.holder,
        &[
            "claim",
            &format!("file:{FREE_PATH}"),
            "--reservation",
            &fixture.holder_id,
            "--json",
        ],
        FIRST_RUN,
    ));
    fixture.checkpoint();
    assert_unrecorded_holder_merge(&fixture);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_a_manual_free_file_edit() {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    commit_path_without_hooks(&fixture.holder, FREE_PATH, "unreserved work\n");
    start_merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    commit_path_without_hooks(&fixture.lane, FREE_PATH, "manual edit\n");
    assert_first_drift_collision(&fixture);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_own_work_older_than_the_claim() {
    let fixture = lane_commit_before_holder_claim(HolderWork::AfterClaim);
    dirty_source(&fixture.holder, FREE_PATH);
    assert_first_drift_collision(&fixture);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_holder_work_older_than_its_claim() {
    let fixture = lane_commit_before_holder_claim(HolderWork::BeforeClaim);
    assert_first_drift_collision(&fixture);
}

#[derive(Clone, Copy)]
enum HolderWork {
    BeforeClaim,
    AfterClaim,
}

fn lane_commit_before_holder_claim(work: HolderWork) -> HolderMerge {
    let repository = initialized_repository();
    let (holder_directory, holder) = foreign_worktree(&repository, ACTIVE_BRANCH);
    let (lane_directory, lane) = foreign_worktree(&repository, RECEIVING_BRANCH);
    let lane_id = claim(&lane, "file:own.txt", SECOND_RUN);
    if matches!(work, HolderWork::BeforeClaim) {
        commit_before_claim(&holder, "holder work", "2020-01-01T00:00:00Z");
    }
    commit_before_claim(&lane, "lane work", "2020-01-02T00:00:00Z");
    let holder_id = claim(&holder, &format!("file:{HELD_PATH}"), FIRST_RUN);
    // Inspect the journal without starting another reconciliation.
    let events = read_journal(repository.path());
    let claims = events
        .iter()
        .filter(|event| event["op"] == "claim")
        .map(|event| &event["scopes"])
        .collect::<Vec<_>>();
    assert_eq!(
        claims,
        [
            &serde_json::json!([{"kind": "file", "path": "own.txt"}]),
            &serde_json::json!([{"kind": "file", "path": HELD_PATH}]),
        ]
    );
    assert!(!events.iter().any(|event| event["op"] == "widen"));
    HolderMerge {
        repository,
        _directories: [holder_directory, lane_directory],
        holder,
        holder_id,
        lane,
        lane_id,
    }
}

fn commit_before_claim(root: &Path, contents: &str, date: &str) {
    fs::write(root.join(FREE_PATH), contents).expect("write the file before the claim");
    git(root, &["add", FREE_PATH]);
    assert_success(&commit_with_date(root, contents, date));
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_a_sibling_checkpoint() {
    let fixture = HolderMerge::at_phase_start();
    let sibling = claim(&fixture.lane, &format!("file:{FREE_PATH}"), SECOND_RUN);
    commit_path_without_hooks(&fixture.lane, FREE_PATH, "sibling work\n");
    checkpoint_reservation(&fixture.lane, &sibling);
    dirty_source(&fixture.holder, FREE_PATH);
    assert_first_drift_collision(&fixture);
}

fn three_line_merge_base() -> TempDir {
    let repository = initialized_repository();
    commit_path_without_hooks(repository.path(), FREE_PATH, "first\nmiddle\nlast\n");
    repository
}

fn merge_last_line(fixture: &HolderMerge) {
    commit_path_without_hooks(&fixture.holder, FREE_PATH, "first\nmiddle\nholder\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_work_before_the_lane_claim() {
    let fixture = HolderMerge::before_lane_claim(three_line_merge_base(), "own.txt", |lane| {
        commit_path_without_hooks(lane, FREE_PATH, "lane\nmiddle\nlast\n");
    });
    merge_last_line(&fixture);
    assert_first_drift_collision(&fixture);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_work_from_a_topic_branch() {
    let fixture = HolderMerge::in_repository(three_line_merge_base());
    GIT.run_without_hooks(&fixture.lane, ["switch", "-c", "lane-topic"]);
    commit_path_without_hooks(&fixture.lane, FREE_PATH, "lane\nmiddle\nlast\n");
    GIT.run_without_hooks(&fixture.lane, ["switch", RECEIVING_BRANCH]);
    merge_without_hooks(&fixture.lane, "lane-topic");
    merge_last_line(&fixture);
    assert_first_drift_collision(&fixture);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_lane_work_in_a_nested_merge() {
    let fixture = HolderMerge::before_lane_claim(three_line_merge_base(), "own.txt", |lane| {
        commit_path_without_hooks(lane, FREE_PATH, "lane\nmiddle\nlast\n");
    });
    GIT.run_without_hooks(&fixture.lane, ["switch", "-c", "lane-topic"]);
    merge_last_line(&fixture);
    GIT.run_without_hooks(&fixture.lane, ["switch", RECEIVING_BRANCH]);
    merge_without_hooks(&fixture.lane, "lane-topic");
    assert_eq!(
        fs::read_to_string(fixture.lane.join(FREE_PATH)).expect("read the merged file"),
        "lane\nmiddle\nholder\n"
    );
    assert_first_drift_collision(&fixture);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_lane_work_after_a_holder_rename() {
    let fixture = HolderMerge::before_lane_claim(three_line_merge_base(), FREE_PATH, |_| {});
    commit_path_without_hooks(&fixture.lane, FREE_PATH, "lane\nmiddle\nlast\n");
    let moved = "moved.txt";
    GIT.run_without_hooks(&fixture.holder, ["mv", FREE_PATH, moved]);
    commit_path_without_hooks(&fixture.holder, moved, "first\nmiddle\nholder\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    assert_eq!(
        fs::read_to_string(fixture.lane.join(moved)).expect("read the merged file"),
        "lane\nmiddle\nholder\n"
    );
    let output = run_berth(&fixture.lane, &["drift", "--full", "--json"]);
    assert_holder_collision(&fixture, &output, moved, FREE_PATH);
}

fn restore_earlier_received_version(holder: &Path, receiver: &Path, path: &str) -> String {
    commit_path_without_hooks(holder, path, "earlier work\n");
    merge_without_hooks(receiver, ACTIVE_BRANCH);
    commit_path_without_hooks(holder, path, "replacement\n");
    start_merge_without_hooks(receiver, ACTIVE_BRANCH);
    commit_entering_path(receiver, path, "earlier work\n")
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_a_rejected_change_after_a_later_commit() {
    enum HolderHistory {
        Original,
        Amended,
        AmendedWithDeclaredFile,
        MergedTarget,
    }
    for holder_history in [
        HolderHistory::Original,
        HolderHistory::Amended,
        HolderHistory::AmendedWithDeclaredFile,
        HolderHistory::MergedTarget,
    ] {
        let repository = initialized_repository();
        let target = repository.path();
        let (_directory, holder) = foreign_worktree(&repository, ACTIVE_BRANCH);
        let holder_id = claim(&holder, &format!("file:{HELD_PATH}"), FIRST_RUN);
        claim(target, "file:own.txt", SECOND_RUN);
        if matches!(holder_history, HolderHistory::AmendedWithDeclaredFile) {
            commit_path_without_hooks(&holder, HELD_PATH, "declared work\n");
        }
        restore_earlier_received_version(&holder, target, FREE_PATH);
        commit_path_without_hooks(target, "own.txt", "later target work\n");
        match holder_history {
            HolderHistory::Original => dirty_source(&holder, FREE_PATH),
            HolderHistory::Amended | HolderHistory::AmendedWithDeclaredFile => {
                dirty_source(&holder, FREE_PATH);
                GIT.run_without_hooks(&holder, ["commit", "--all", "--amend", "--no-edit"]);
            },
            HolderHistory::MergedTarget => {
                start_merge_without_hooks(&holder, "main");
                commit_path_without_hooks(&holder, FREE_PATH, "replacement\n");
                assert_eq!(
                    fs::read_to_string(target.join(FREE_PATH)).expect("read the target file"),
                    "earlier work\n"
                );
                assert_eq!(
                    fs::read_to_string(holder.join(FREE_PATH)).expect("read the holder file"),
                    "replacement\n"
                );
            },
        }
        let output = run_berth(target, &["drift", "--full", "--json"]);
        assert_collision_effect(&output, FREE_PATH, &holder_id);
    }
}

#[test]
fn holder_merge_first_drift_keeps_the_known_incursion_when_a_new_file_arrives() {
    let repository = initialized_repository();
    let target = repository.path();
    commit_path_without_hooks(target, HELD_PATH, "old version\n");
    let (_topic_directory, topic) = foreign_worktree(&repository, PRODUCTION_BRANCH);
    commit_path_without_hooks(&topic, "topic.txt", "topic work\n");
    commit_path_without_hooks(target, HELD_PATH, "target version\n");
    let (_holder_directory, holder) = foreign_worktree(&repository, ACTIVE_BRANCH);
    let holder_id = claim(&holder, &format!("file:{HELD_PATH}"), FIRST_RUN);
    claim(target, "file:own.txt", SECOND_RUN);
    commit_path_without_hooks(&holder, HELD_PATH, "holder work\n");
    assert_success(&run_berth(&holder, &["board", "--json"]));
    merge_without_hooks(target, ACTIVE_BRANCH);
    commit_path_without_hooks(&holder, FREE_PATH, "new file\n");
    merge_without_hooks(target, ACTIVE_BRANCH);
    start_merge_without_hooks(target, PRODUCTION_BRANCH);
    commit_path_without_hooks(target, HELD_PATH, "old version\n");
    dirty_source(&holder, HELD_PATH);
    dirty_source(&holder, FREE_PATH);

    let output = run_berth(target, &["drift", "--full", "--json"]);
    let response = json_output(&output);
    assert_eq!(output.status.code(), Some(1), "{response}");
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_eq!(
        entered["foreign_reservation_ids"],
        serde_json::json!([holder_id])
    );
    assert_eq!(entered["paths"], serde_json::json!([HELD_PATH]));
}

#[test]
fn holder_merge_first_drift_ignores_a_rejected_side_commit_when_a_new_file_arrives() {
    let fixture = HolderMerge::new();
    let (_directory, side) = foreign_worktree(&fixture.repository, PRODUCTION_BRANCH);
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    commit_path_without_hooks(&side, HELD_PATH, "side work\n");
    merge_into_conflict(&fixture.holder, PRODUCTION_BRANCH);
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    commit_path_without_hooks(&fixture.holder, FREE_PATH, "new file\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    dirty_source(&fixture.holder, HELD_PATH);
    dirty_source(&fixture.holder, FREE_PATH);

    let output = first_drift_after_holder_merge(&fixture);
    assert_success(&output);
    assert_received_work(fixture.repository.path(), &json_output(&output));
    assert_lane_scopes(&fixture, &["own.txt"]);
}

#[test]
fn holder_merge_first_drift_names_the_commit_for_the_new_representative() {
    let fixture = HolderMerge::in_repository(three_line_merge_base());
    // Different targets give each reservation the whole extent. Only the second declares the file.
    GIT.run_without_hooks(&fixture.holder, ["branch", "other-target", "HEAD"]);
    assert_success(&run_berth(
        &fixture.holder,
        &[
            "claim",
            &format!("file:{FREE_PATH}"),
            "--run",
            FIRST_RUN,
            "--target",
            "other-target",
            "--why",
            "second target",
            "--json",
        ],
    ));
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    commit_before_claim(
        &fixture.lane,
        "lane\nmiddle\nlast\n",
        "2020-01-01T00:00:00Z",
    );
    merge_last_line(&fixture);
    let received = git_stdout(&fixture.holder, &["rev-parse", "HEAD"]);
    let output = first_drift_after_holder_merge(&fixture);
    let response = json_output(&output);
    assert_eq!(output.status.code(), Some(1), "{response}");
    let effects = incursion_effects(&response);
    assert_eq!(effects.len(), 1, "{response}");
    let entered = incursion_for(&effects, FREE_PATH);
    assert_eq!(
        entered["foreign_reservation_ids"],
        serde_json::json!([fixture.holder_id])
    );
    assert_only_entering_commit(&entered, received.trim());
    assert_lane_scopes(&fixture, &["own.txt"]);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_partial_receipt_with_another_holder() {
    let fixture = HolderMerge::in_repository(three_line_merge_base());
    let (_directory, other) = foreign_worktree(&fixture.repository, PRODUCTION_BRANCH);
    // The lane changes the first line before either claim time.
    commit_before_claim(
        &fixture.lane,
        "lane\nmiddle\nlast\n",
        "2020-01-01T00:00:00Z",
    );
    let other_id = claim(&other, "file:other.txt", THIRD_RUN);
    dirty_source(&other, FREE_PATH);
    assert_success(&run_berth(&other, &["board", "--json"]));

    // Only the new holder supplies the last line. Git merges both changes without an edit.
    merge_last_line(&fixture);
    let received = git_stdout(&fixture.holder, &["rev-parse", "HEAD"]);
    let output = run_berth(&fixture.lane, &["drift", "--full", "--json"]);
    let response = json_output(&output);
    assert_eq!(output.status.code(), Some(1), "{response}");
    let results = response["payload"]["data"]["results"]
        .as_array()
        .expect("drift results");
    assert_eq!(results.len(), 1, "{response}");
    let incidents = journal_events(fixture.repository.path(), "incursion");
    assert_eq!(incidents.len(), 1, "{response}");
    assert_eq!(
        results[0]["effects"],
        serde_json::json!([
            {
                "kind": "incursion",
                "incident_id": incidents[0]["incident_id"],
                "foreign_reservation_ids": [other_id],
                "paths": [FREE_PATH],
                "commits": [{
                    "commit": received.trim(),
                    "subject": "enter foreign scope",
                    "origin": "not_on_target",
                    "paths": [FREE_PATH],
                }],
            },
            {
                "kind": "collision",
                "foreign_reservation_ids": [fixture.holder_id],
                "paths": [FREE_PATH],
            }
        ]),
        "{response}"
    );
    assert_lane_scopes(&fixture, &["own.txt"]);
}

fn merged_unrecorded_file() -> HolderMerge {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, FREE_PATH, "holder work\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    fixture
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_a_commit_after_the_merge() {
    let fixture = merged_unrecorded_file();
    commit_path_without_hooks(&fixture.lane, FREE_PATH, "lane work\n");
    assert_first_drift_collision(&fixture);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_for_an_uncommitted_edit_after_the_merge() {
    let fixture = merged_unrecorded_file();
    dirty_source(&fixture.lane, FREE_PATH);
    assert_first_drift_collision(&fixture);
}

#[test]
fn holder_merge_first_drift_keeps_the_collision_when_the_history_read_fails() {
    let fixture = merged_unrecorded_file();
    let failed = drift_with_git_wrapper(&fixture.lane, &["--full"], FAILED_ATTRIBUTION);
    assert_eq!(failed.commands(), ["log"]);
    assert_holder_collision(&fixture, &failed.output, FREE_PATH, "own.txt");
}

#[test]
fn holder_merge_first_drift_keeps_known_receipt_when_the_new_log_fails()
-> Result<(), Box<dyn Error>> {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "known work\n");
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    commit_path_without_hooks(&fixture.holder, FREE_PATH, "new work\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    dirty_source(&fixture.holder, HELD_PATH);
    dirty_source(&fixture.holder, FREE_PATH);
    let wrapper = r#"#!/bin/sh
case " $* " in
    *" log "*"%ct%x00%s"*" --full-history "*) echo full >> "$CARGO_BERTH_TEST_GIT_TRACE"; exit 128 ;;
esac
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;
    #[cfg(not(debug_assertions))]
    let failed = drift_with_git_wrapper(&fixture.lane, &["--full"], wrapper);
    #[cfg(debug_assertions)]
    let failed = {
        let failed =
            drift_with_git_environment(&fixture.lane, &["--full"], wrapper, &slow_logs::LIMITS);
        let line = slow_logs::last_call(&fixture.lane)?;
        let mut modes = line["git_logs"]
            .as_array()
            .ok_or("missing logs")?
            .iter()
            .filter(|log| log["kind"] == "HolderIncursions")
            .filter_map(|log| log["history"].as_str())
            .collect::<Vec<_>>();
        modes.sort_unstable();
        assert_eq!(modes, ["AllParents", "Simplified"]);
        failed
    };
    assert_eq!(failed.commands(), ["full"]);
    assert_holder_collision(&fixture, &failed.output, FREE_PATH, "own.txt");
    Ok(())
}

fn assert_first_drift_collision(fixture: &HolderMerge) {
    let output = run_berth(&fixture.lane, &["drift", "--full", "--json"]);
    assert_holder_collision(fixture, &output, FREE_PATH, "own.txt");
}

fn assert_holder_collision(fixture: &HolderMerge, output: &Output, path: &str, lane_path: &str) {
    assert_collision_effect(output, path, &fixture.holder_id);
    assert_lane_scopes(fixture, &[lane_path]);
}

fn assert_collision_effect(output: &Output, path: &str, holder_id: &str) {
    let response = json_output(output);
    assert_eq!(output.status.code(), Some(1), "{response}");
    let results = response["payload"]["data"]["results"]
        .as_array()
        .expect("drift results");
    assert_eq!(results.len(), 1, "{response}");
    assert_eq!(
        results[0]["effects"],
        serde_json::json!([{
            "kind": "collision",
            "paths": [path],
            "foreign_reservation_ids": [holder_id],
        }]),
        "{response}"
    );
}

#[test]
fn holder_merge_with_an_active_holder_names_only_the_free_file() {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    assert_unreserved_files_after_holder_merge(&fixture, FREE_PATH);
}

#[test]
fn holder_merge_with_a_checkpointed_holder_names_only_the_free_file() {
    let fixture = HolderMerge::new();
    fixture.checkpoint();
    assert_unreserved_files_after_holder_merge(&fixture, FREE_PATH);
}

#[test]
fn holder_merge_after_the_holder_abandons_the_reservation_names_both_files() {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    let abandon = [
        "release",
        &fixture.holder_id,
        "--abandon",
        "--why",
        "discard holder work",
        "--json",
    ];
    assert_success(&run_berth(&fixture.holder, &abandon));
    assert_unreserved_files_after_holder_merge(&fixture, &format!("{FREE_PATH}, {HELD_PATH}"));
}

#[test]
fn holder_merge_first_drift_accepts_unrecorded_holder_work() {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    dirty_source(&fixture.holder, HELD_PATH);
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);

    let output = first_drift_after_holder_merge(&fixture);
    assert_success(&output);
    let response = json_output(&output);
    assert!(!response.to_string().contains("STOP"), "{response}");
    assert_received_work(fixture.repository.path(), &response);
}

#[test]
fn holder_merge_first_drift_reports_the_manual_edit() {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    dirty_source(&fixture.holder, HELD_PATH);
    start_merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    let merge = commit_entering_path(&fixture.lane, HELD_PATH, "manual edit\n");
    let response = json_output(&first_drift_after_holder_merge(&fixture));
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &merge);
}

#[test]
fn holder_merge_keeps_the_second_reservation_when_the_first_is_contained() {
    let fixture = HolderMerge::new();
    fixture.checkpoint();
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    let second = claim(&fixture.holder, "file:second.txt", FIRST_RUN);
    dirty_source(&fixture.holder, "second.txt");
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    dirty_source(&fixture.lane, "second.txt");

    let response = json_output(&first_drift_after_holder_merge(&fixture));
    let entered = incursion_for(&incursion_effects(&response), "second.txt");
    assert_eq!(
        entered["foreign_reservation_ids"],
        serde_json::json!([second]),
        "{response}"
    );
}

#[test]
fn holder_merge_after_an_old_checkpoint() {
    let fixture = HolderMerge::new();
    fixture.checkpoint();
    commit_entering_path(&fixture.holder, HELD_PATH, "new work\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    fixture.assert_received();
}

#[test]
fn holder_merge_with_an_active_head() {
    let fixture = HolderMerge::new();
    commit_entering_path(&fixture.holder, HELD_PATH, "active work\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    fixture.assert_received();
}

#[test]
fn holder_merge_stays_received_after_the_lane_commits() {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    dirty_source(&fixture.holder, HELD_PATH);
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    commit_path_without_hooks(&fixture.lane, "own.txt", "later lane work\n");
    let report = run_berth_with_run(&fixture.lane, &["drift", "--full", "--json"], SECOND_RUN);
    assert_success(&report);
    let response = json_output(&report);
    assert_reports_reservation(&response, &fixture.lane_id);
    assert_received_work(fixture.repository.path(), &response);
}

#[test]
fn holder_merge_does_not_cover_a_later_lane_change_to_the_received_file() {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    dirty_source(&fixture.holder, HELD_PATH);
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));

    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    assert_drift_reports_received_work(fixture.repository.path(), &fixture.lane, &fixture.lane_id);

    let change = commit_entering_path(&fixture.lane, HELD_PATH, "later lane work\n");
    let second = json(&post_commit_drift(&fixture.lane, &[]));
    let entered = incursion_for(&incursion_effects(&second), HELD_PATH);
    assert_only_entering_commit(&entered, &change);
    assert_eq!(entered["commits"][0]["origin"], "phase_authored");
}

#[test]
fn holder_merge_of_the_lane_commit_names_the_first_parent_line() {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    let change = commit_entering_path(&fixture.lane, HELD_PATH, "lane work\n");
    let before = json(&post_commit_drift(&fixture.lane, &[]));
    assert_entering_commit(
        &incursion_for(&incursion_effects(&before), HELD_PATH),
        &change,
    );
    merge_into_conflict(&fixture.holder, RECEIVING_BRANCH);
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder and lane work\n");
    dirty_source(&fixture.holder, HELD_PATH);
    let report = run_berth_with_run(&fixture.lane, &["drift", "--full", "--json"], SECOND_RUN);
    let response = json(&report);
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &change);
    assert_eq!(entered["commits"][0]["origin"], "phase_authored");
    let rendered = format!("{response}{}", String::from_utf8_lossy(&report.stderr));
    assert!(
        rendered
            .contains("on this phase's own line, not on the first-parent line of a named holder",)
    );
}

#[test]
fn holder_merge_with_three_parents_names_the_dropped_holder_commit() {
    let fixture = HolderMerge::new();
    let holder = &fixture.holder;
    let lane = &fixture.lane;
    claim(holder, "file:active.txt", FIRST_RUN);
    commit_path_without_hooks(holder, HELD_PATH, "earlier work\n");
    merge_without_hooks(lane, ACTIVE_BRANCH);
    fs::write(holder.join(ACTIVE_PATH), "other change\n").expect("write the second held file");
    git(holder, &["add", ACTIVE_PATH]);
    let change = commit_entering_path(holder, HELD_PATH, "replacement\n");
    let (_directory, third) = foreign_worktree(&fixture.repository, PRODUCTION_BRANCH);
    commit_path_without_hooks(&third, "other.txt", "third party work\n");
    dirty_source(holder, HELD_PATH);
    dirty_source(holder, ACTIVE_PATH);
    assert_success(&run_berth(holder, &["board", "--json"]));
    GIT.run_without_hooks(
        lane,
        [
            "merge",
            "--no-ff",
            "--no-commit",
            ACTIVE_BRANCH,
            PRODUCTION_BRANCH,
        ],
    );
    git(lane, &["checkout", "HEAD", "--", HELD_PATH]);
    GIT.run_without_hooks(
        lane,
        ["commit", "--quiet", "-m", "restore the first version"],
    );
    let response = json(&post_commit_drift(lane, &[]));
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &change);
}

#[test]
fn holder_merge_with_a_manual_write_names_only_the_merge() {
    let fixture = HolderMerge::new();
    commit_entering_path(&fixture.holder, HELD_PATH, "active work\n");
    start_merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    let merge = commit_entering_path(&fixture.lane, HELD_PATH, "manual edit\n");
    let response = json(&fixture.drift_with_holder_edit());
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_only_entering_commit(&entered, &merge);
    assert_eq!(entered["commits"][0]["origin"], "phase_authored");
}

#[test]
fn holder_merge_names_both_a_manual_edit_and_a_restored_file() {
    let fixture = HolderMerge::new();
    let holder = &fixture.holder;
    let lane = &fixture.lane;
    let restored = "shared/first.txt";
    let edited = "shared/second.txt";
    claim(holder, "tree:shared", FIRST_RUN);
    commit_path_without_hooks(holder, restored, "earlier version\n");
    merge_without_hooks(lane, ACTIVE_BRANCH);
    commit_path_without_hooks(holder, restored, "replacement\n");
    commit_path_without_hooks(holder, edited, "received\n");
    start_merge_without_hooks(lane, ACTIVE_BRANCH);
    fs::write(lane.join(edited), "manual edit\n").expect("edit the second file");
    git(lane, &["add", edited]);
    let merge = commit_entering_path(lane, restored, "earlier version\n");
    dirty_source(holder, restored);
    dirty_source(holder, edited);
    assert_success(&run_berth(holder, &["board", "--json"]));
    let response = json(&post_commit_drift(lane, &[]));
    let entered = incursion_for(&incursion_effects(&response), restored);
    assert_only_entering_commit(&entered, &merge);
    assert_eq!(
        entered["commits"][0]["paths"],
        serde_json::json!([restored, edited])
    );
}

#[test]
fn holder_merge_keeps_the_holder_version_over_a_third_party_change() {
    HolderMerge::new().assert_keeps_holder_version();
}

#[test]
fn holder_merge_keeps_the_live_version_after_a_checkpoint() {
    let fixture = HolderMerge::new();
    fixture.checkpoint();
    fixture.assert_keeps_holder_version();
}

#[test]
fn holder_merge_that_restores_the_checkpoint_names_the_merge() {
    let repository = initialized_repository();
    commit_path_without_hooks(repository.path(), HELD_PATH, "original work\n");
    let fixture = HolderMerge::in_repository(repository);
    fixture.checkpoint();
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "replacement\n");
    start_merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    let merge = commit_entering_path(&fixture.lane, HELD_PATH, "old work\n");
    let response = json(&fixture.drift_while_holder_edits());
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_only_entering_commit(&entered, &merge);
}

#[test]
fn holder_merge_names_only_the_holder_with_a_different_version() {
    let fixture = HolderMerge::new();
    dirty_source(&fixture.holder, HELD_PATH);
    let (_directory, peer) = foreign_worktree(&fixture.repository, EARLIER_BRANCH);
    let peer_id = claim_with_overlap_answer(
        &peer,
        &format!("file:{HELD_PATH}"),
        THIRD_RUN,
        &[
            "--after",
            &fixture.holder_id,
            "--overlap-why",
            "the holder lands first",
        ],
    );
    commit_path_without_hooks(&peer, HELD_PATH, "peer version\n");
    dirty_source(&peer, HELD_PATH);
    let merge = fixture.reject_third_party_change();
    let response = json(&fixture.drift_while_holder_edits());
    let effects = incursion_effects(&response);
    assert_eq!(effects.len(), 1, "{response}");
    let entered = incursion_for(&effects, HELD_PATH);
    assert_eq!(
        entered["foreign_reservation_ids"],
        serde_json::json!([peer_id])
    );
    assert_entering_commit(&entered, &merge);
}

#[test]
fn holder_merge_keeps_the_stop_for_a_later_holder_version() {
    let fixture = HolderMerge::new();
    let merge = fixture.reject_third_party_change();
    let response = json(&fixture.drift_with_holder_edit());
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_only_entering_commit(&entered, &merge);
}

fn assert_dropped_holder_work_with_failed_git(command: &str) {
    let fixture = HolderMerge::new();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    dirty_source(&fixture.holder, HELD_PATH);
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    commit_path_without_hooks(&fixture.lane, HELD_PATH, "lane version\n");
    merge_into_conflict(&fixture.lane, ACTIVE_BRANCH);
    let merge = commit_entering_path(&fixture.lane, HELD_PATH, "lane version\n");
    let response = drift_with_failed_merge_command(&fixture.lane, command);
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &merge);
}

fn drift_with_failed_merge_command(lane: &Path, command: &str) -> serde_json::Value {
    // The phase comparison also uses diff-tree. Only fail the merge comparison.
    let wrapper = format!(
        r#"#!/bin/sh
case " $* " in
    *" diff-tree "*" --name-status "*) ;;
    *" {command} "*) echo {command} >> "$CARGO_BERTH_TEST_GIT_TRACE"; exit 128 ;;
esac
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#,
    );
    let failed = drift_with_git_wrapper(lane, &["--full"], &wrapper);
    assert!(failed.commands().iter().any(|name| name == command));
    let response = json(&failed.output);
    assert_eq!(failed.output.status.code(), Some(1), "{response}");
    response
}

#[test]
fn holder_merge_keeps_the_stop_when_git_cannot_repeat_the_merge() {
    assert_dropped_holder_work_with_failed_git("merge-tree");
}

#[test]
fn holder_merge_names_the_merge_when_diff_tree_fails() {
    assert_dropped_holder_work_with_failed_git("diff-tree");
}

#[test]
fn holder_merge_keeps_the_stop_without_diff_tree_or_merge_details() {
    let fixture = HolderMerge::new();
    fixture.restore_earlier_received_version();
    fixture.record_later_work();
    // A graft file prevents the in-process reader from supplying the merge details.
    fs::write(fixture.repository.path().join(".git/info/grafts"), b"").expect("write graft file");
    let response = drift_with_failed_merge_command(&fixture.lane, "diff-tree");
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_eq!(
        entered["commits"].as_array().map(Vec::len),
        Some(0),
        "{response}"
    );
}

#[test]
fn holder_merge_keeps_third_party_work() {
    let fixture = HolderMerge::new();
    let (_directory, third) = foreign_worktree(&fixture.repository, PRODUCTION_BRANCH);
    let change = commit_entering_path(&third, HELD_PATH, "third party work\n");
    merge_without_hooks(&fixture.holder, PRODUCTION_BRANCH);
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    let report = fixture.drift_with_holder_edit();
    let response = json(&report);
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &change);
    assert_eq!(entered["commits"][0]["origin"], "not_on_target");
    let rendered = format!("{response}{}", String::from_utf8_lossy(&report.stderr));
    assert!(
        rendered.contains("not on the integration target"),
        "{rendered}"
    );
}

#[derive(Clone, Copy)]
enum HolderDeparture {
    Detached,
    NextBranch,
    Rebase,
}

fn assert_foreign_head_enters(departure: HolderDeparture) {
    let fixture = HolderMerge::new();
    let holder = &fixture.holder;
    let change = match departure {
        HolderDeparture::NextBranch => {
            fixture.checkpoint();
            GIT.run_without_hooks(holder, ["switch", "-c", PRODUCTION_BRANCH, "HEAD^"]);
            commit_entering_path(holder, HELD_PATH, "next branch\n")
        },
        HolderDeparture::Detached | HolderDeparture::Rebase => {
            commit_path_without_hooks(holder, HELD_PATH, "holder work\n");
            let (_directory, third) = foreign_worktree(&fixture.repository, PRODUCTION_BRANCH);
            let change = commit_entering_path(&third, HELD_PATH, "third party work\n");
            if matches!(departure, HolderDeparture::Rebase) {
                let rebase = GIT.output_without_hooks(holder, ["rebase", PRODUCTION_BRANCH]);
                assert!(!rebase.status.success(), "{rebase:?}");
            } else {
                GIT.run_without_hooks(holder, ["switch", "--detach", PRODUCTION_BRANCH]);
            }
            change
        },
    };
    assert_eq!(git_stdout(holder, &["rev-parse", "HEAD"]).trim(), change);
    // Record the new HEAD so the recorded extent contains the foreign commit.
    assert_success(&run_berth(holder, &["board", "--json"]));
    merge_without_hooks(&fixture.lane, PRODUCTION_BRANCH);
    let response = json(&post_commit_drift(&fixture.lane, &[]));
    assert_entering_commit(
        &incursion_for(&incursion_effects(&response), HELD_PATH),
        &change,
    );
}

#[test]
fn holder_merge_with_a_detached_foreign_head() {
    assert_foreign_head_enters(HolderDeparture::Detached);
}

#[test]
fn holder_merge_with_an_empty_holder_head_keeps_the_incursion() {
    let fixture = HolderMerge::new();
    let change = commit_entering_path(&fixture.holder, HELD_PATH, "holder work\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    fixture.record_later_work();
    let directory = git_stdout(&fixture.holder, &["rev-parse", "--absolute-git-dir"]);
    fs::write(Path::new(directory.trim()).join("HEAD"), "").expect("empty the holder HEAD file");

    let response = json(&post_commit_drift(&fixture.lane, &[]));
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &change);
}

#[test]
fn holder_merge_with_a_new_branch_after_checkpoint() {
    assert_foreign_head_enters(HolderDeparture::NextBranch);
}

#[test]
fn holder_merge_during_a_rebase_onto_foreign_work() {
    assert_foreign_head_enters(HolderDeparture::Rebase);
}

#[test]
fn holder_merge_that_keeps_the_lane_version_after_an_answer() {
    let fixture = HolderMerge::new();
    claim(&fixture.holder, "file:other.txt", FIRST_RUN);
    dirty_source(&fixture.holder, HELD_PATH);
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    commit_path_without_hooks(&fixture.lane, HELD_PATH, "lane work\n");
    let before = json(&post_commit_drift(&fixture.lane, &[]));
    let entered = incursion_for(&incursion_effects(&before), HELD_PATH);
    let incident = entered["incident_id"].as_str().expect("incident ID");
    let events = journal_events(fixture.repository.path(), "incursion");
    let id = events[0]["reservation_id"]
        .as_str()
        .expect("reservation ID");
    let answer = resolve_incursion(&fixture.lane, id, incident);
    assert_successful_incursion_resolution(&answer, id, incident, "recorded_now");

    fs::write(fixture.holder.join("other.txt"), "received\n").expect("write second file");
    git(&fixture.holder, &["add", "other.txt"]);
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    merge_into_conflict(&fixture.lane, ACTIVE_BRANCH);
    let merge = commit_entering_path(&fixture.lane, HELD_PATH, "lane work\n");
    dirty_source(&fixture.holder, "other.txt");
    let after = json(&fixture.drift_with_holder_edit());
    let next = incursion_for(&incursion_effects(&after), HELD_PATH);
    assert_ne!(next["incident_id"], incident);
    assert_entering_commit(&next, &merge);
}

#[test]
fn holder_merge_that_restores_the_earlier_received_version() {
    let fixture = HolderMerge::new();
    let merge = fixture.restore_earlier_received_version();
    let response = json(&fixture.drift_with_holder_edit());
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_only_entering_commit(&entered, &merge);
    assert_eq!(entered["commits"][0]["subject"], "enter foreign scope");
}

#[test]
fn holder_merge_without_a_readable_head_keeps_the_incursion() {
    let fixture = HolderMerge::new();
    fixture.checkpoint();
    let change = commit_entering_path(&fixture.holder, HELD_PATH, "new work\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    fixture.remove_holder();
    let response = json(&post_commit_drift(&fixture.lane, &[]));
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &change);
}

#[test]
fn holder_merge_that_drops_the_lane_change_keeps_only_the_original_incident() {
    let fixture = HolderMerge::new();
    commit_entering_path(&fixture.holder, HELD_PATH, "holder work\n");
    let own = commit_entering_path(&fixture.lane, HELD_PATH, "lane work\n");
    dirty_source(&fixture.holder, HELD_PATH);
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    let before = json(&post_commit_drift(&fixture.lane, &[]));
    let entered = incursion_for(&incursion_effects(&before), HELD_PATH);
    assert_only_entering_commit(&entered, &own);
    assert_eq!(entered["commits"][0]["origin"], "phase_authored");
    let original = journal_events(fixture.repository.path(), "incursion");
    assert_eq!(original.len(), 1, "{before}");
    let incident = original[0]["incident_id"].as_str().expect("incident ID");
    assert_eq!(entered["incident_id"], incident);

    merge_into_conflict(&fixture.lane, ACTIVE_BRANCH);
    commit_entering_path(&fixture.lane, HELD_PATH, "holder work\n");
    let after = json(&fixture.drift_with_holder_edit());
    assert!(incursion_effects(&after).is_empty(), "{after}");
    assert_eq!(
        journal_events(fixture.repository.path(), "incursion"),
        original
    );

    let board = json(&run_berth(&fixture.lane, &["board", "--json"]));
    let open = &board["payload"]["data"]["outstanding_incursions"]["entries"];
    assert_eq!(open.as_array().map(Vec::len), Some(1), "{board}");
    assert_eq!(open[0]["incident_id"], incident, "{board}");
}

#[derive(Clone, Copy)]
enum LaneEffect {
    Unchanged,
    Incursion,
    Widened(&'static str),
}

fn assert_fast_forward_scopes(fixture: &HolderMerge, expected: &[&str], outcome: LaneEffect) {
    let output = first_drift_after_holder_merge(fixture);
    let report = json_output(&output);
    let effects = report["payload"]["data"]["results"]
        .as_array()
        .expect("drift results")
        .iter()
        .filter_map(|result| result["effects"].as_array())
        .flatten()
        .collect::<Vec<_>>();
    let message = report["message"].as_str().expect("drift message");
    match outcome {
        LaneEffect::Unchanged => {
            assert_success(&output);
            assert!(effects.is_empty(), "{report}");
            assert!(!message.contains(HELD_PATH), "{report}");
            assert!(!message.contains(FREE_PATH), "{report}");
        },
        LaneEffect::Incursion => {
            assert_eq!(report["status"], "incursion", "{report}");
            assert_eq!(effects.len(), 1, "{report}");
            let entered = incursion_for(&incursion_effects(&report), HELD_PATH);
            assert_eq!(
                entered["foreign_reservation_ids"],
                serde_json::json!([fixture.holder_id])
            );
            assert!(
                message.contains(&format!("entered {HELD_PATH} held by")),
                "{report}"
            );
            assert!(!message.contains("Widened reservation"), "{report}");
        },
        LaneEffect::Widened(path) => {
            assert_success(&output);
            assert_eq!(effects.len(), 1, "{report}");
            assert_eq!(effects[0]["kind"], "widened", "{report}");
            assert_eq!(
                effects[0]["added_scopes"],
                serde_json::json!([{"kind":"file","path":path}])
            );
        },
    }
    assert_lane_scopes(fixture, expected);
}

fn assert_lane_scopes(fixture: &HolderMerge, expected: &[&str]) {
    let board = run_berth(
        &fixture.lane,
        &["board", "--reservation", &fixture.lane_id, "--json"],
    );
    let response = json_output(&board);
    let scopes = response["payload"]["data"]["race_extent"]["scopes"]
        .as_array()
        .expect("the board should list the lane scopes");
    assert_eq!(scopes.len(), expected.len(), "{scopes:?}");
    for path in expected {
        assert!(
            scopes.contains(&serde_json::json!({"kind": "file", "path": path})),
            "{scopes:?}"
        );
    }
}

#[test]
fn holder_merge_fast_forward_keeps_recorded_work_with_the_holder() {
    let fixture = HolderMerge::at_phase_start();
    fixture.record_later_work();
    GIT.run_without_hooks(&fixture.lane, ["merge", "--ff-only", ACTIVE_BRANCH]);
    assert_fast_forward_scopes(&fixture, &["own.txt"], LaneEffect::Unchanged);
}

#[test]
fn holder_merge_fast_forward_keeps_unrecorded_work_with_the_holder() {
    let fixture = HolderMerge::at_phase_start();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    GIT.run_without_hooks(&fixture.lane, ["merge", "--ff-only", ACTIVE_BRANCH]);
    assert_fast_forward_scopes(&fixture, &["own.txt"], LaneEffect::Incursion);
}

#[test]
fn holder_merge_fast_forward_keeps_checkpointed_work_with_the_holder() {
    let fixture = HolderMerge::at_phase_start();
    fixture.checkpoint();
    GIT.run_without_hooks(&fixture.lane, ["merge", "--ff-only", ACTIVE_BRANCH]);
    assert_fast_forward_scopes(&fixture, &["own.txt"], LaneEffect::Unchanged);
}

#[test]
fn holder_merge_fast_forward_keeps_work_with_the_holder_after_its_branch_advances() {
    let fixture = HolderMerge::at_phase_start();
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    GIT.run_without_hooks(&fixture.lane, ["merge", "--ff-only", ACTIVE_BRANCH]);
    commit_path_without_hooks(&fixture.holder, FREE_PATH, "later work\n");
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    assert_fast_forward_scopes(&fixture, &["own.txt"], LaneEffect::Unchanged);
}

#[test]
fn holder_merge_fast_forward_widens_for_a_later_lane_commit() {
    let fixture = HolderMerge::at_phase_start();
    fixture.record_later_work();
    GIT.run_without_hooks(&fixture.lane, ["merge", "--ff-only", ACTIVE_BRANCH]);
    commit_path_without_hooks(&fixture.lane, HELD_PATH, "lane work\n");
    assert_fast_forward_scopes(
        &fixture,
        &["own.txt", HELD_PATH],
        LaneEffect::Widened(HELD_PATH),
    );
}

#[test]
fn holder_merge_fast_forward_widens_for_an_uncommitted_lane_edit() {
    let fixture = HolderMerge::at_phase_start();
    fixture.record_later_work();
    GIT.run_without_hooks(&fixture.lane, ["merge", "--ff-only", ACTIVE_BRANCH]);
    dirty_source(&fixture.lane, HELD_PATH);
    assert_fast_forward_scopes(
        &fixture,
        &["own.txt", HELD_PATH],
        LaneEffect::Widened(HELD_PATH),
    );
}

fn receive_peer_commit(lane: &Path, path: &str) {
    let directory = tempdir().expect("peer worktree parent should exist");
    let peer = add_worktree(lane, directory.path(), PRODUCTION_BRANCH);
    commit_path_without_hooks(&peer, path, "peer work\n");
    GIT.run_without_hooks(lane, ["merge", "--ff-only", PRODUCTION_BRANCH]);
}

#[test]
fn holder_merge_fast_forward_widens_for_a_received_commit_on_the_second_parent() {
    let fixture = HolderMerge::at_phase_start();
    receive_peer_commit(&fixture.lane, HELD_PATH);
    merge_without_hooks(&fixture.holder, RECEIVING_BRANCH);
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    assert_fast_forward_scopes(
        &fixture,
        &["own.txt", HELD_PATH],
        LaneEffect::Widened(HELD_PATH),
    );
}

#[test]
fn holder_merge_fast_forward_widens_for_a_received_commit_beside_a_sibling_checkpoint() {
    let fixture = HolderMerge::at_phase_start();
    let sibling = claim(&fixture.lane, &format!("file:{FREE_PATH}"), SECOND_RUN);
    commit_path_without_hooks(&fixture.lane, FREE_PATH, "sibling work\n");
    checkpoint_reservation(&fixture.lane, &sibling);
    receive_peer_commit(&fixture.lane, FREE_PATH);
    assert_fast_forward_scopes(
        &fixture,
        &["own.txt", FREE_PATH],
        LaneEffect::Widened(FREE_PATH),
    );
}

#[test]
fn holder_merge_fast_forward_widens_for_a_lane_commit_the_holder_receives() {
    let fixture = HolderMerge::at_phase_start();
    commit_path_without_hooks(&fixture.lane, HELD_PATH, "lane work\n");
    GIT.run_without_hooks(&fixture.holder, ["merge", "--ff-only", RECEIVING_BRANCH]);
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    assert_fast_forward_scopes(
        &fixture,
        &["own.txt", HELD_PATH],
        LaneEffect::Widened(HELD_PATH),
    );
}

#[test]
fn holder_merge_fast_forward_keeps_both_files_when_two_holder_branches_advance() {
    let fixture = HolderMerge::at_phase_start();
    let (_directory, peer) = foreign_worktree(&fixture.repository, PRODUCTION_BRANCH);
    claim(&peer, &format!("file:{FREE_PATH}"), THIRD_RUN);
    fs::write(fixture.holder.join(FREE_PATH), "peer work\n").expect("write peer file");
    git(&fixture.holder, &["add", FREE_PATH]);
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "holder work\n");
    GIT.run_without_hooks(&fixture.lane, ["merge", "--ff-only", ACTIVE_BRANCH]);
    GIT.run_without_hooks(&peer, ["merge", "--ff-only", ACTIVE_BRANCH]);
    commit_path_without_hooks(&fixture.holder, "later.txt", "holder work\n");
    commit_path_without_hooks(&peer, "other.txt", "peer work\n");
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));
    assert_success(&run_berth(&peer, &["board", "--json"]));
    assert_fast_forward_scopes(&fixture, &["own.txt"], LaneEffect::Unchanged);
}

#[test]
fn holder_merge_by_fast_forward_keeps_the_incursion_without_proof_of_authorship() {
    for remove_holder in [false, true] {
        let fixture = HolderMerge::at_phase_start();
        fixture.checkpoint();
        let change = commit_entering_path(&fixture.holder, HELD_PATH, "new work\n");
        GIT.run_without_hooks(&fixture.lane, ["merge", "--ff-only", ACTIVE_BRANCH]);
        let report = if remove_holder {
            fixture.remove_holder();
            post_commit_drift(&fixture.lane, &[])
        } else {
            fixture.drift_with_holder_edit()
        };
        let response = json(&report);
        let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
        let commit = entered["commits"]
            .as_array()
            .expect("entering commits")
            .iter()
            .find(|commit| commit["commit"] == change)
            .expect("the fast-forward must retain the new commit");
        assert_eq!(commit["origin"], "not_on_target", "{entered}");
    }
}

#[test]
fn holder_merge_enters_only_the_holder_without_proof() {
    let fixture = HolderMerge::new();
    fixture.checkpoint();
    let (_directory, peer) = foreign_worktree(&fixture.repository, PRODUCTION_BRANCH);
    claim_with_overlap_answer(
        &peer,
        &format!("file:{HELD_PATH}"),
        THIRD_RUN,
        &[
            "--after",
            &fixture.holder_id,
            "--overlap-why",
            "the holder lands first",
        ],
    );
    let change = commit_entering_path(&peer, HELD_PATH, "peer work\n");
    dirty_source(&peer, HELD_PATH);
    merge_without_hooks(&fixture.lane, PRODUCTION_BRANCH);
    fixture.remove_holder();

    let response = json(&post_commit_drift(&fixture.lane, &[]));
    let effects = incursion_effects(&response);
    assert_eq!(effects.len(), 1, "{response}");
    let entered = incursion_for(&effects, HELD_PATH);
    assert_eq!(
        entered["foreign_reservation_ids"],
        serde_json::json!([fixture.holder_id]),
        "{response}"
    );
    assert_entering_commit(&entered, &change);
}

fn target_checkout_incursion(
    make_change: impl FnOnce(&Path, &Path) -> String,
) -> (serde_json::Value, String) {
    let repository = initialized_repository();
    let target = repository.path();
    let (_holder_directory, holder) = foreign_worktree(&repository, ACTIVE_BRANCH);
    let (_third_directory, third) = foreign_worktree(&repository, PRODUCTION_BRANCH);
    claim(&holder, &format!("file:{HELD_PATH}"), FIRST_RUN);
    dirty_source(&holder, HELD_PATH);
    claim(target, "file:own.txt", SECOND_RUN);
    commit_path_without_hooks(target, "own.txt", "target work\n");
    let change = make_change(target, &third);
    let report = post_commit_drift(target, &[]);
    let response = json(&report);
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_eq!(entered["commits"][0]["commit"], change, "{entered}");

    let rendered = format!("{response}{}", String::from_utf8_lossy(&report.stderr));
    assert!(
        !rendered.contains("not on the integration target"),
        "{rendered}"
    );
    (entered, rendered)
}

#[test]
fn holder_merge_in_the_target_checkout_does_not_claim_third_party_work() {
    enum TargetHead {
        Merge,
        LaterCommit,
    }
    for head in [TargetHead::Merge, TargetHead::LaterCommit] {
        let (entered, rendered) = target_checkout_incursion(|target, third| {
            let change = commit_entering_path(third, HELD_PATH, "third party work\n");
            merge_without_hooks(target, PRODUCTION_BRANCH);
            if matches!(head, TargetHead::LaterCommit) {
                commit_path_without_hooks(target, "own.txt", "later target work\n");
            }
            change
        });
        assert_eq!(entered["commits"][0]["origin"], "unknown", "{entered}");
        assert!(rendered.contains("origin undetermined"), "{rendered}");
    }
}

fn assert_received_after_target_advance(advance: impl FnOnce(&Path, &Path)) {
    let repository = initialized_repository();
    let target = repository.path();
    let (_holder_directory, holder) = foreign_worktree(&repository, ACTIVE_BRANCH);
    let (_third_directory, third) = foreign_worktree(&repository, PRODUCTION_BRANCH);
    claim(&holder, &format!("file:{HELD_PATH}"), FIRST_RUN);
    claim(target, "file:own.txt", SECOND_RUN);
    commit_path_without_hooks(&holder, HELD_PATH, "holder work\n");
    dirty_source(&holder, HELD_PATH);
    assert_success(&run_berth(&holder, &["board", "--json"]));
    merge_without_hooks(target, ACTIVE_BRANCH);
    let output = post_commit_drift(target, &[]);
    assert_success(&output);
    assert_received_work(target, &json(&output));

    advance(target, &third);
    let output = post_commit_drift(target, &[]);
    assert_success(&output);
    assert_received_work(target, &json(&output));
}

#[test]
fn holder_merge_stays_received_after_the_target_commits() {
    assert_received_after_target_advance(|target, _| {
        commit_path_without_hooks(target, "own.txt", "target work\n");
    });
}

#[test]
fn holder_merge_stays_received_after_the_target_merges() {
    assert_received_after_target_advance(|target, third| {
        commit_path_without_hooks(third, "own.txt", "third party work\n");
        merge_without_hooks(target, PRODUCTION_BRANCH);
    });
}

#[test]
fn holder_merge_stays_received_when_the_phase_starts_on_a_second_parent() {
    let repository = initialized_repository();
    let (_holder_directory, holder) = foreign_worktree(&repository, ACTIVE_BRANCH);
    let (_lane_directory, lane) = foreign_worktree(&repository, RECEIVING_BRANCH);
    claim(&holder, &format!("file:{HELD_PATH}"), FIRST_RUN);
    commit_path_without_hooks(&lane, "own.txt", "phase start\n");
    let lane_id = claim(&lane, "file:own.txt", SECOND_RUN);
    commit_path_without_hooks(&lane, "own.txt", "unit work\n");
    merge_without_hooks(repository.path(), RECEIVING_BRANCH);
    GIT.run_without_hooks(&lane, ["merge", "--ff-only", "main"]);

    commit_path_without_hooks(&holder, HELD_PATH, "holder work\n");
    dirty_source(&holder, HELD_PATH);
    // Merge first: the board ends the run of a lane that has no work outside the target.
    merge_without_hooks(&lane, ACTIVE_BRANCH);
    assert_success(&run_berth(&holder, &["board", "--json"]));
    assert_drift_reports_received_work(repository.path(), &lane, &lane_id);

    commit_path_without_hooks(&lane, "own.txt", "later unit work\n");
    assert_drift_reports_received_work(repository.path(), &lane, &lane_id);
}

#[test]
fn holder_merge_reports_a_new_blocker_for_work_received_from_the_known_holder() {
    let repository = initialized_repository();
    commit_path_without_hooks(repository.path(), HELD_PATH, "first\nmiddle\nlast\n");
    let fixture = HolderMerge::in_repository(repository);
    let (_directory, newcomer) = foreign_worktree(&fixture.repository, PRODUCTION_BRANCH);

    // Date the first line change before both claims.
    fs::write(fixture.lane.join(HELD_PATH), "lane\nmiddle\nlast\n").expect("write lane work");
    git(&fixture.lane, &["add", HELD_PATH]);
    assert_success(&commit_with_date(
        &fixture.lane,
        "lane work",
        "2020-01-01T00:00:00Z",
    ));
    let new_id = claim(&newcomer, "file:other.txt", THIRD_RUN);
    dirty_source(&newcomer, HELD_PATH);

    // The holder changes the last line after both claims. The merge needs no manual edit.
    commit_path_without_hooks(&fixture.holder, HELD_PATH, "first\nmiddle\nholder\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    dirty_source(&fixture.holder, HELD_PATH);

    let output = run_berth_with_run(&fixture.lane, &["drift", "--full", "--json"], SECOND_RUN);
    let response = json_output(&output);
    assert_eq!(output.status.code(), Some(1), "{response}");
    let effects = response["payload"]["data"]["results"][0]["effects"]
        .as_array()
        .expect("drift effects");
    assert!(
        effects.iter().any(|effect| effect["kind"] == "collision"
            && effect["paths"] == serde_json::json!([HELD_PATH])
            && effect["foreign_reservation_ids"] == serde_json::json!([new_id])),
        "{response}"
    );
}

#[test]
fn holder_merge_has_no_collision_when_another_worktree_receives_the_same_older_file() {
    let fixture = HolderMerge::new();
    let (_directory, other) = foreign_worktree(&fixture.repository, PRODUCTION_BRANCH);
    // Set the commit time before the other worktree's claim.
    dirty_source(&fixture.holder, HELD_PATH);
    git(&fixture.holder, &["add", HELD_PATH]);
    assert_success(&commit_with_date(
        &fixture.holder,
        "holder work",
        "2020-01-01T00:00:00Z",
    ));
    let other_id = claim(&other, "file:other.txt", THIRD_RUN);
    fs::write(fixture.holder.join(HELD_PATH), "later work\n").expect("holder edit");
    assert_success(&run_berth(&fixture.holder, &["board", "--json"]));

    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    merge_without_hooks(&other, ACTIVE_BRANCH);
    // Keep the other extent outside containment until drift records it.
    fs::write(other.join(HELD_PATH), "other work\n").expect("other edit");
    let recorded_for_other = || {
        read_journal(fixture.repository.path()).iter().any(|event| {
            observes_merge_extent_of(event, &other_id)
                && event["extent"]["scopes"]
                    .as_array()
                    .is_some_and(|scopes| scopes.iter().any(|scope| scope["path"] == HELD_PATH))
        })
    };
    assert!(!recorded_for_other());
    let output = first_drift_after_holder_merge(&fixture);
    assert!(recorded_for_other());
    assert_success(&output);
    assert_received_work(fixture.repository.path(), &json(&output));
}

fn merged_holder_work() -> (HolderMerge, String) {
    let fixture = HolderMerge::new();
    let holder = &fixture.holder;
    let original = commit_entering_path(holder, HELD_PATH, "holder work\n");
    merge_without_hooks(&fixture.lane, ACTIVE_BRANCH);
    dirty_source(holder, HELD_PATH);
    assert_success(&run_berth(holder, &["board", "--json"]));
    let first = run_berth(&fixture.lane, &["drift", "--full", "--json"]);
    assert_success(&first);
    assert_received_work(fixture.repository.path(), &json(&first));
    (fixture, original)
}

#[test]
fn holder_merge_keeps_the_stop_after_a_soft_reset_and_new_commit() {
    let (fixture, original) = merged_holder_work();
    GIT.run_without_hooks(&fixture.holder, ["reset", "--soft", "HEAD~1"]);
    GIT.run_without_hooks(&fixture.holder, ["commit", "-m", "commit again"]);
    let output = run_berth(&fixture.lane, &["drift", "--full", "--json"]);
    let response = json_output(&output);
    assert_eq!(output.status.code(), Some(1), "{response}");
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &original);
}

fn assert_received_after_holder_rewrite(rewrite: impl FnOnce(&HolderMerge)) {
    let (fixture, original) = merged_holder_work();
    let holder = &fixture.holder;
    let drift = || run_berth(&fixture.lane, &["drift", "--full", "--json"]);
    rewrite(&fixture);
    let second = drift();
    assert_success(&second);
    assert_received_work(fixture.repository.path(), &json(&second));

    GIT.run_without_hooks(holder, ["reflog", "expire", "--expire=all", ACTIVE_BRANCH]);
    let response = json_output(&drift());
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &original);
}

#[test]
fn holder_merge_stays_received_after_the_holder_amends() {
    assert_received_after_holder_rewrite(|fixture| {
        GIT.run_without_hooks(&fixture.holder, ["commit", "--all", "--amend", "--no-edit"]);
    });
}

#[test]
fn holder_merge_stays_received_after_the_holder_rebases_without_hooks() {
    assert_received_after_holder_rewrite(|fixture| {
        let holder = &fixture.holder;
        GIT.run_without_hooks(holder, ["checkout", "--", HELD_PATH]);
        GIT.run_without_hooks(holder, ["rebase", &format!("{RECEIVING_BRANCH}^1")]);
        dirty_source(holder, HELD_PATH);
    });
}

#[test]
fn holder_merge_stays_received_after_the_holder_rebases_with_hooks() {
    assert_received_after_holder_rewrite(|fixture| {
        let holder = &fixture.holder;
        GIT.run_without_hooks(holder, ["checkout", "--", HELD_PATH]);
        let base = git_stdout(holder, &["rev-parse", &format!("{RECEIVING_BRANCH}^1")]);
        git(holder, &["rebase", &base]);
        let events = read_journal(fixture.repository.path());
        let moved = events
            .iter()
            .rev()
            .find(|event| {
                event["op"] == "resnapshot" && event["reservation_id"] == fixture.holder_id
            })
            .expect("the rebase hook must move the holder phase");
        assert_eq!(moved["snapshot"]["stage"], "active", "{moved}");
        assert_eq!(moved["snapshot"]["claim_snapshot"], base, "{moved}");
        dirty_source(holder, HELD_PATH);
    });
}

#[test]
fn target_checkout_direct_commit_keeps_phase_authored() {
    let (entered, _) = target_checkout_incursion(|target, _| {
        commit_entering_path(target, HELD_PATH, "target change\n")
    });
    assert_eq!(
        entered["commits"][0]["origin"], "phase_authored",
        "{entered}"
    );
}

fn assert_finished_peer_work_is_received(earlier_merge: EarlierLaneMerge) {
    let fixture = FinishedPeerWork::new(earlier_merge);
    let finished = commit_entering_path(&fixture.peer, HELD_PATH, "peer work\n");
    fixture.checkpoint_peer();

    let response = fixture.merge_below_a_later_commit(&finished);

    fixture.assert_received(&response);
}

#[test]
fn finished_peer_work_below_the_merged_parent_is_not_a_unit_write() {
    assert_finished_peer_work_is_received(EarlierLaneMerge::None);
}

#[test]
fn finished_peer_work_is_not_a_unit_write_after_an_earlier_merge() {
    assert_finished_peer_work_is_received(EarlierLaneMerge::Present);
}

#[test]
fn unfinished_peer_work_below_the_merged_parent_is_a_unit_write() {
    let fixture = FinishedPeerWork::new(EarlierLaneMerge::Present);
    let unfinished = commit_entering_path(&fixture.peer, HELD_PATH, "peer work\n");

    let response = fixture.merge_below_a_later_commit(&unfinished);

    fixture.assert_entered_by(&response, &unfinished);
}

#[test]
fn peer_work_after_the_checkpoint_is_a_unit_write() {
    let fixture = FinishedPeerWork::new(EarlierLaneMerge::Present);
    commit_entering_path(&fixture.peer, HELD_PATH, "peer work\n");
    fixture.checkpoint_peer();
    let changed = commit_entering_path(&fixture.peer, HELD_PATH, "work after the checkpoint\n");

    let response = fixture.merge_below_a_later_commit(&changed);

    fixture.assert_entered_by(&response, &changed);
}

/// `entering_reservations` judges an order edge by the protected tip of the reservation. It cannot
/// see a part of the finished work, so that part stays an incursion.
#[test]
fn a_part_of_finished_peer_work_is_a_unit_write() {
    let fixture = FinishedPeerWork::new(EarlierLaneMerge::Present);
    let part = commit_entering_path(&fixture.peer, HELD_PATH, "peer work\n");
    commit_entering_path(&fixture.peer, HELD_PATH, "finished peer work\n");
    fixture.checkpoint_peer();

    let response = fixture.merge_below_a_later_commit(&part);

    fixture.assert_entered_by(&response, &part);
}

/// The peer receives the active holder's own commit without an incursion.
/// The active branch must still release that commit before the peer can checkpoint.
#[test]
fn active_work_in_finished_peer_work_blocks_release_without_an_incursion() {
    let fixture = FinishedPeerWork::new(EarlierLaneMerge::None);
    let (_active_directory, active) = foreign_worktree(&fixture.repository, ACTIVE_BRANCH);
    let active_id = claim(&active, &format!("file:{ACTIVE_PATH}"), ACTIVE_RUN);
    let unfinished = commit_entering_path(&active, ACTIVE_PATH, "active work\n");
    dirty_source(&active, ACTIVE_PATH);
    merge_without_hooks(&fixture.peer, ACTIVE_BRANCH);

    let peer = json(&post_commit_drift(&fixture.peer, &[]));

    fixture.assert_received(&peer);
    let resolution = run_berth_with_run(
        &fixture.peer,
        &["resolve", &fixture.peer_id, "--every-incursion", "--json"],
        SECOND_RUN,
    );
    assert!(!resolution.status.success(), "{resolution:?}");
    assert!(
        json(&resolution)
            .to_string()
            .contains("no outstanding incursion incident"),
        "{resolution:?}"
    );
    let refused = run_berth(&fixture.peer, &["release", &fixture.peer_id, "--json"]);
    assert_eq!(
        refused.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{refused:?}"
    );
    assert_eq!(
        json(&refused)["payload"]["checkpoint_ownership"],
        serde_json::json!([{
            "check": "foreign_work",
            "commit": unfinished,
            "reservation_id": active_id,
        }]),
        "{refused:?}"
    );
    fs::write(active.join(ACTIVE_PATH), "active work, rewritten\n").expect("rewritten work");
    GIT.run_without_hooks(&active, ["add", ACTIVE_PATH]);
    GIT.run_without_hooks(&active, ["commit", "--quiet", "--amend", "--no-edit"]);
    fixture.checkpoint_peer();
    let finished = git_stdout(&fixture.peer, &["rev-parse", "HEAD"]);

    let lane = fixture.merge_below_a_later_commit(&finished);

    fixture.assert_received(&lane);
}

/// The order "holder before peer" still holds after the lane receives the peer's work. The
/// check that refuses the lane is the trunk gate: `entering_reservations` finds the peer's
/// protected tip in the proposed trunk, and the peer's order edge is not met.
#[test]
fn the_trunk_gate_refuses_received_peer_work_before_its_predecessor() {
    let fixture = FinishedPeerWork::new(EarlierLaneMerge::None);
    let main = fixture.repository.path();
    let finished = commit_entering_path(&fixture.peer, HELD_PATH, "peer work\n");
    fixture.checkpoint_peer();
    fixture.assert_received(&fixture.merge_below_a_later_commit(&finished));
    let configuration =
        fs::read_to_string(main.join(CONFIGURATION_PATH)).expect("configuration should read");
    assert!(
        configuration.contains("gate_mode = \"observe\""),
        "the fixture gate observes"
    );
    set_gate_mode(main, "enforce");
    let trunk = git_stdout(main, &["rev-parse", "main"]);
    let landing = git_stdout(&fixture.lane, &["rev-parse", "HEAD"]);

    let refused = git_output(main, &["update-ref", "refs/heads/main", &landing, &trunk]);

    assert!(!refused.status.success(), "{refused:?}");
    let diagnostic = String::from_utf8_lossy(&refused.stderr);
    assert!(diagnostic.contains(&fixture.peer_id), "{diagnostic}");
    assert!(diagnostic.contains(&fixture.holder_id), "{diagnostic}");
    assert_eq!(git_stdout(main, &["rev-parse", "main"]), trunk);
}

/// A lane that merges main. Git merges each of `GIT_MERGED_PATHS` by itself; `CLAIMED_PATH`
/// conflicts.
struct ConflictedMerge {
    repository: TempDir,
    _directory: TempDir,
    lane:       PathBuf,
    lane_id:    String,
}

impl ConflictedMerge {
    /// Commit the sides of both branches; main's checkout holds and still edits `HELD_PATH`.
    fn new() -> Self {
        let repository = initialized_repository();
        let main = repository.path();
        for path in GIT_MERGED_PATHS {
            commit_path_without_hooks(main, path, &file_with_sides("base", "base", "base"));
        }
        let (directory, lane) = foreign_worktree(&repository, "merging-lane");
        commit_path_without_hooks(&lane, FREE_PATH, &file_with_sides("lane", "base", "base"));
        let lane_id = claim(&lane, &format!("file:{CLAIMED_PATH}"), SECOND_RUN);
        claim(main, &format!("file:{HELD_PATH}"), FIRST_RUN);
        commit_path_without_hooks(&lane, HELD_PATH, &file_with_sides("lane", "base", "base"));
        commit_path_without_hooks(&lane, CLAIMED_PATH, "lane\n");
        for path in GIT_MERGED_PATHS {
            commit_path_without_hooks(main, path, &file_with_sides("base", "base", "main"));
        }
        commit_path_without_hooks(main, CLAIMED_PATH, "main\n");
        dirty_source(main, HELD_PATH);
        Self {
            repository,
            _directory: directory,
            lane,
            lane_id,
        }
    }

    /// Answer the incursion of the lane's own commit to `HELD_PATH`, which is not under test.
    fn answer_own_entry(&self) {
        let observed = json(&post_commit_drift(&self.lane, &[]));
        assert_eq!(observed["status"], "incursion", "{observed}");
        let incident_id = self.events("incursion")[0]["incident_id"]
            .as_str()
            .expect("incident id")
            .to_owned();
        let resolved = resolve_incursion(&self.lane, &self.lane_id, &incident_id);
        assert_successful_incursion_resolution(
            &resolved,
            &self.lane_id,
            &incident_id,
            "recorded_now",
        );
    }

    /// Resolve `CLAIMED_PATH`, write `by_hand`, commit the merge and return it with its drift.
    fn merge_main(&self, by_hand: &[&str]) -> (String, serde_json::Value) {
        merge_into_conflict(&self.lane, "main");
        for path in GIT_MERGED_PATHS {
            assert_eq!(
                fs::read_to_string(self.lane.join(path)).expect("merged file reads"),
                file_with_sides("lane", "base", "main"),
                "Git must merge {path} by itself"
            );
        }
        for path in by_hand {
            fs::write(
                self.lane.join(path),
                file_with_sides("lane", "hand", "main"),
            )
            .expect("hand change writes");
            git(&self.lane, &["add", path]);
        }
        let commit = commit_entering_path(&self.lane, CLAIMED_PATH, "resolved\n");
        (commit, json(&post_commit_drift(&self.lane, &[])))
    }

    fn events(&self, operation: &str) -> Vec<serde_json::Value> {
        journal_events(self.repository.path(), operation)
    }
}

/// Three lines that separate branches can change with no conflict.
fn file_with_sides(first: &str, middle: &str, last: &str) -> String {
    let gap = "same\n".repeat(4);
    format!("{first}\n{gap}{middle}\n{gap}{last}\n")
}

#[test]
fn files_that_git_merged_in_a_conflicted_merge_are_not_unit_writes() {
    let fixture = ConflictedMerge::new();
    fixture.answer_own_entry();
    let widens = fixture.events("widen").len();

    let (_, response) = fixture.merge_main(&[]);

    assert_eq!(response["status"], "clear", "{response}");
    assert_eq!(fixture.events("incursion").len(), 1, "{response}");
    assert_eq!(fixture.events("widen").len(), widens, "{response}");
}

#[test]
fn a_hand_change_in_a_file_that_git_merged_is_a_unit_write() {
    let fixture = ConflictedMerge::new();
    fixture.answer_own_entry();
    let widens = fixture.events("widen").len();

    let (merge, response) = fixture.merge_main(&GIT_MERGED_PATHS);

    assert_eq!(response["status"], "incursion", "{response}");
    let entered = incursion_for(&incursion_effects(&response), HELD_PATH);
    assert_entering_commit(&entered, &merge);
    assert_eq!(fixture.events("widen").len(), widens + 1, "{response}");
}

#[test]
fn a_merge_keeps_the_units_own_committed_paths() {
    let (repo, lane, _) = integrated_merge_fixture();
    assert_success(&repo.claim(&repo.integration, "file:unit.txt", FIRST_RUN, None));
    fs::write(repo.integration.join("unit.txt"), "holder work\n").expect("holder edit");
    let own_commit = commit_entering_path(&lane, "unit.txt", "unit work\n");
    repo.git_without_hooks(&lane, &["merge", "--no-ff", "--no-edit", "integration"]);
    let observed = post_commit_drift(&lane, &[]);
    let response = json(&observed);
    assert_eq!(response["status"], "incursion", "{response}");
    let effects = incursion_effects(&response);
    let own_entry = incursion_for(&effects, "unit.txt");
    assert_eq!(own_entry["commits"][0]["commit"], own_commit, "{response}");
    assert_eq!(own_entry["paths"], serde_json::json!(["unit.txt"]));
    assert_eq!(effects.len(), 1, "{response}");
    assert!(!repo.journal().iter().any(|event| event["op"] == "widen"));
}

#[test]
fn a_working_tree_edit_after_an_integrated_fast_forward_still_counts() {
    let (repo, lane, _) = integrated_merge_fixture();
    repo.git_without_hooks(&lane, &["merge", "--ff-only", "integration"]);
    fs::write(lane.join("held.txt"), "unit entered the held path\n").expect("edit");
    let observed = post_commit_drift(&lane, &[]);
    assert_eq!(
        json(&observed)["status"],
        "incursion",
        "{}",
        json(&observed)
    );
    assert_ne!(
        incursion_effects(&json(&observed)),
        [] as [serde_json::Value; 0]
    );
}

#[test]
fn merged_integration_target_commits_are_not_attributed_to_the_lane() {
    let repo = IntegrationRepository::new(BERTH_EXECUTABLE);
    let lane = repo.lane("target-drift-lane", "integration");
    let claim = repo.claim(&lane, "file:own.txt", SECOND_RUN, None);
    assert_success(&claim);
    let id = json(&claim)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("reservation id")
        .to_owned();
    let holder = repo.claim(&repo.integration, "file:target-held.txt", FIRST_RUN, None);
    assert_success(&holder);
    commit_entering_path(&repo.integration, "target-held.txt", "integration work\n");
    std::fs::write(
        repo.integration.join("target-held.txt"),
        "integration work in progress\n",
    )
    .expect("holder edit");
    repo.git(
        &lane,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "--no-edit",
            "integration",
        ],
    );
    fs::write(lane.join("own.txt"), "lane work\n").expect("own work writes");
    let observed = repo.run(&lane, &["drift", "--full", "--reservation", &id, "--json"]);
    let response = json(&observed);
    assert_success(&observed);
    assert!(incursion_effects(&response).is_empty(), "{response}");
    assert!(
        !repo
            .journal()
            .iter()
            .any(|event| event["op"] == "incursion")
    );

    // Filtering received commits must not hide a later write by the lane itself.
    commit_entering_path(&lane, "target-held.txt", "lane entered it\n");
    let observed = repo.run(&lane, &["drift", "--full", "--reservation", &id, "--json"]);
    assert_eq!(json(&observed)["status"], "incursion");
    let effects = incursion_effects(&json(&observed));
    let entered = incursion_for(&effects, "target-held.txt");
    assert!(
        entered["commits"]
            .as_array()
            .expect("commits")
            .iter()
            .all(|commit| { commit["origin"] == "phase_authored" })
    );
}

#[test]
fn target_upstream_commits_do_not_raise_incursions_when_local_target_is_behind() {
    let fixture = CommittedIncursionFixture::new();
    let local_tip = git_stdout(fixture.repository.path(), &["rev-parse", "main"]);
    configure_local_target_upstream(fixture.repository.path(), &fixture.entering_commit);

    let observed = fixture.observe();

    assert_success(&observed);
    assert_eq!(
        incursion_effects(&json_output(&observed)),
        [] as [serde_json::Value; 0]
    );
    assert_eq!(fixture.incident_count(), 0);
    assert_eq!(
        git_stdout(fixture.repository.path(), &["rev-parse", "main"]),
        local_tip,
        "authorship observation must not advance the integration target"
    );
}

#[test]
fn a_received_commit_does_not_hide_a_dirty_write_to_its_path() {
    let fixture = CommittedIncursionFixture::new();
    configure_local_target_upstream(fixture.repository.path(), &fixture.entering_commit);
    fs::write(
        fixture.subject_root.join("shared/entered.txt"),
        "lane's uncommitted entry\n",
    )
    .expect("dirty received path writes");

    let observed = fixture.observe();
    let envelope = json_output(&observed);
    let effects = incursion_effects(&envelope);

    assert_eq!(envelope["status"], "incursion", "{envelope}");
    let entered = incursion_for(&effects, "shared/entered.txt");
    assert_eq!(
        entered["commits"],
        serde_json::json!([]),
        "the received commit must not be charged for the lane's working-tree write"
    );
}

#[test]
fn diverged_local_and_upstream_targets_both_filter_received_commits() {
    let fixture = CommittedIncursionFixture::new();
    configure_local_target_upstream(fixture.repository.path(), &fixture.entering_commit);
    let local_commit = commit_entering_path(
        fixture.repository.path(),
        "shared/local.txt",
        "local target work\n",
    );
    merge_without_hooks(&fixture.subject_root, "main");
    // A third commit belongs to this lane alone and must remain attributable.
    let authored =
        commit_entering_path(&fixture.subject_root, "shared/authored.txt", "lane work\n");

    let observed = fixture.observe();
    let envelope = json_output(&observed);
    let effects = incursion_effects(&envelope);

    assert_eq!(envelope["status"], "incursion");
    assert_eq!(
        effects.len(),
        1,
        "only the lane's own path enters a holder: {envelope}"
    );
    assert_eq!(
        effects[0]["paths"],
        serde_json::json!(["shared/authored.txt"]),
        "{envelope}"
    );
    let own = incursion_for(&effects, "shared/authored.txt");
    assert_eq!(own["paths"], serde_json::json!(["shared/authored.txt"]));
    assert_eq!(
        own["commits"].as_array().expect("authored commits").len(),
        1
    );
    assert_eq!(own["commits"][0]["commit"], authored);
    assert_eq!(own["commits"][0]["origin"], "phase_authored");
    assert_eq!(
        git_stdout(fixture.repository.path(), &["rev-parse", "main"]).trim(),
        local_commit
    );
}

#[test]
fn an_unconfigured_target_upstream_keeps_local_authorship_evidence() {
    let fixture = CommittedIncursionFixture::new();
    assert_local_target_fallback(&fixture);
}

#[test]
fn an_upstream_with_an_unavailable_object_keeps_local_authorship_evidence() {
    let fixture = CommittedIncursionFixture::new();
    configure_local_target_upstream(fixture.repository.path(), &fixture.entering_commit);
    // Model a locally recorded remote ref whose object is not available. Do not fetch.
    fs::write(
        fixture
            .repository
            .path()
            .join(".git/refs/remotes/origin/main"),
        "1111111111111111111111111111111111111111\n",
    )
    .expect("unavailable upstream ref writes");
    assert_local_target_fallback(&fixture);
}

#[test]
fn unresolved_trunk_keeps_commit_attribution_and_marks_its_origin_unknown() {
    let repository = initialized_repository();
    let (_foreign_directory, foreign_root) = foreign_worktree(&repository, "missing-trunk");
    dirty_source(repository.path(), "held.txt");
    claim(repository.path(), "file:held.txt", FIRST_RUN);
    let subject_id = claim(&foreign_root, "file:own.txt", SECOND_RUN);
    fs::write(foreign_root.join("held.txt"), "entered holder scope\n")
        .expect("held path should write");
    git(&foreign_root, &["add", "held.txt"]);
    GIT.run_without_hooks(
        &foreign_root,
        ["commit", "--quiet", "-m", "enter with unresolved trunk"],
    );
    let entering_commit = git_stdout(&foreign_root, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    let configuration_path = repository.path().join(CONFIGURATION_PATH);
    let configuration =
        fs::read_to_string(&configuration_path).expect("main worktree configuration should read");
    fs::write(
        configuration_path,
        configuration.replace("\"main\"", "\"does-not-exist\""),
    )
    .expect("main worktree configuration should select a missing trunk");
    GIT.run_without_hooks(repository.path(), ["branch", "-m", "main", "former-main"]);

    let reported = run_berth_with_run(
        &foreign_root,
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        SECOND_RUN,
    );
    let envelope = json_output(&reported);
    let commit = envelope["payload"]["data"]["results"]
        .as_array()
        .and_then(|results| {
            results.iter().find_map(|result| {
                result["effects"]
                    .as_array()?
                    .iter()
                    .find(|effect| effect["kind"] == "incursion")
                    .map(|effect| &effect["commits"][0])
            })
        })
        .expect("the incursion should retain commit attribution");

    assert_eq!(commit["commit"], entering_commit);
    assert_eq!(commit["origin"], "unknown");
}

/// The two second parties post-commit answers, and it refuses only one of them a berth.
///
/// A second run in the holder's own worktree is refused a reservation of its own and told so
/// by name. That refusal governs acquisition alone, so the commit is observed and classified
/// first, and its entry into the holder's scopes is reported as an incursion naming the
/// holder as the blocking reservation.
///
/// Reported, not journalled. A journal incursion is always recorded against a subject
/// reservation, and a run refused a berth holds none, so no incident can name it. Another
/// worktree is refused nothing, holds a reservation of its own, and its entry is both
/// reported and journalled against it.
#[test]
fn post_commit_refuses_another_run_here_and_reports_another_worktree_as_foreign() {
    let repository = initialized_repository();
    let (_foreign_directory, foreign_root) = foreign_worktree(&repository, "foreign");
    let holder_id = claim(repository.path(), "file:held.txt", FIRST_RUN);
    fs::write(repository.path().join("held.txt"), "entered holder scope\n")
        .expect("holder path should write");
    git(repository.path(), &["add", "held.txt"]);
    let claims_before_the_second_run = claim_event_count(repository.path());

    let same_worktree = git_output_with_environment(
        repository.path(),
        &["commit", "-m", "enter the other run"],
        RUN_ENVIRONMENT,
        SECOND_RUN,
    );
    let same_worktree_warning = String::from_utf8_lossy(&same_worktree.stderr);

    assert!(same_worktree.status.success());
    assert_eq!(
        git_stdout(repository.path(), &["log", "-1", "--format=%s"]),
        "enter the other run",
        "a refused post-commit check leaves the commit in place"
    );
    assert!(
        read_journal(repository.path())
            .into_iter()
            .all(|event| event["op"] != "incursion"),
        "a journal incursion is recorded against a subject reservation and the refused run \
         holds none, so its entry is reported rather than journalled"
    );
    assert_eq!(
        claim_event_count(repository.path()),
        claims_before_the_second_run,
        "the refusal governs acquisition, so the refused run takes no reservation"
    );
    assert!(
        same_worktree_warning.contains("already holds active reservation"),
        "a second run in the holder's worktree should be refused by name: {same_worktree_warning}"
    );
    assert!(same_worktree_warning.contains(holder_id.as_str()));
    assert!(same_worktree_warning.contains(FIRST_RUN));
    assert!(same_worktree_warning.contains(SECOND_RUN));
    assert!(
        same_worktree_warning.contains(&format!(
            "No reservation was taken or widened for \
             coordination run {SECOND_RUN}."
        )),
        "the refusal should name what it refused, not claim the invocation recorded nothing: \
         {same_worktree_warning}"
    );
    assert!(
        same_worktree_warning.contains("This command still reports any observations it recorded."),
        "the refusal should say the observation it did not condition still stands: \
         {same_worktree_warning}"
    );
    assert!(
        same_worktree_warning.contains(&format!(
            "Post-write detection found changed paths held.txt inside foreign reservations \
             {holder_id}."
        )),
        "the refused run's entry into the holder's scopes is reported to the committer by \
         path and by holder, not swallowed by the refusal: {same_worktree_warning}"
    );
    assert!(
        !same_worktree_warning.contains("could not complete the post-commit drift check"),
        "a refused run completes its observation and reports it, rather than aborting the \
         check the way the refusal once did: {same_worktree_warning}"
    );

    assert_the_refused_entry_is_reported_but_not_journalled(repository.path(), &holder_id);
    // Trunk already contains the commit above; fresh dirty work keeps a merge conflict.
    dirty_source(repository.path(), "held.txt");
    assert_a_foreign_worktree_entry_is_recorded_against_its_own_reservation(
        repository.path(),
        &foreign_root,
        &holder_id,
    );
}

#[test]
fn refused_run_reports_only_the_scope_entered_by_its_current_commit() {
    let worktree = IncumbentCommitHistory::stand_up();
    for scope in [
        RefusedCommitScope::BeforeIncumbentCommit,
        RefusedCommitScope::Unclaimed,
        RefusedCommitScope::Incumbent,
    ] {
        match scope {
            RefusedCommitScope::BeforeIncumbentCommit => {
                assert_unclaimed_commit_refusal(&worktree);
                let reported = worktree.reported_under_the_second_run();
                let message = reported["message"].as_str().expect("drift message");
                assert!(
                    message.starts_with("Worktree ")
                        && message.contains("already holds active reservation"),
                    "a refusal is a problem, so no text says before it that the check found none: {message}"
                );
            },
            RefusedCommitScope::Unclaimed => {
                worktree.commit_own_scope();
                let committed =
                    worktree.the_second_run_commits("other.txt", "outside every scope\n");
                let warning = String::from_utf8_lossy(&committed.stderr);
                let reported = worktree.reported_under_the_second_run();
                let holder_id = &worktree.holder_id;

                assert!(
                    !warning.contains("held.txt"),
                    "the refused run wrote other.txt alone, so no path of the incumbent's may be read back \
         to it as an entry: {warning}"
                );
                assert_ne!(
                    reported["status"], "incursion",
                    "a refused run that entered nobody's scopes has no incursion to report: {reported}"
                );
                assert!(
                    incursion_effects(&reported).is_empty(),
                    "the incumbent's own commit is not an incursion by the run that followed it: {reported}"
                );
                let entry = &reported["payload"]["data"]["widening"];
                assert_ne!(
                    entry["status"], "post_write_incursion",
                    "nothing the second run wrote entered a holder's scopes: {reported}"
                );
                assert!(
                    !entry["paths"].to_string().contains("held.txt"),
                    "the incumbent's own committed path is not one the second run entered: {reported}"
                );
                assert!(
                    !reported["payload"]["data"]["widening"]["conflicts"]
                        .to_string()
                        .contains(holder_id.as_str()),
                    "no holder blocked a path the second run wrote, so none may be named: {reported}"
                );
            },
            RefusedCommitScope::Incumbent => {
                let committed =
                    worktree.the_second_run_commits("held.txt", "the second run's own work\n");
                let warning = String::from_utf8_lossy(&committed.stderr);
                let reported = worktree.reported_under_the_second_run();
                let holder_id = &worktree.holder_id;

                assert_eq!(
                    git_stdout(worktree.repository.path(), &["log", "-1", "--format=%s"]),
                    "the second run commits",
                    "a reported entry never removes the commit"
                );
                assert!(
        warning.contains(&format!(
            "Post-write detection found changed paths held.txt inside foreign reservations \
             {holder_id}."
        )),
        "the refused run's own entry into the incumbent's scope is reported by path and by \
         holder: {warning}"
    );
                assert_eq!(
                    reported["status"], "incursion",
                    "the entry the refused run really made is the report's headline: {reported}"
                );
                let entry = &reported["payload"]["data"]["widening"];
                assert_eq!(entry["status"], "post_write_incursion");
                assert_eq!(entry["paths"], serde_json::json!(["held.txt"]));
                assert_eq!(entry["conflicts"][0]["reservation_id"], holder_id.as_str());
                assert_eq!(
                    reported["blocked_by"],
                    serde_json::json!([holder_id]),
                    "the reported incursion names the incumbent as the blocking reservation: {reported}"
                );
                assert_eq!(
                    reported["payload"]["data"]["scope_acquisition"]["status"],
                    "refused_to_second_run",
                    "one report states both the entry it observed and the berth it was refused: {reported}"
                );
            },
        }
    }
}

/// A merge at `HEAD` contributes its own resolution to refused-run attribution.
///
/// Both parents add `held.txt` differently, and the merge resolves it to a third value. That
/// makes the merge commit itself -- rather than either parent's history -- the source of the
/// entry into the incumbent's scope.
#[test]
fn a_refused_merge_head_reports_the_path_it_introduced() {
    let repository = initialized_repository();
    let holder_id = claim(repository.path(), "file:held.txt", FIRST_RUN);

    git(repository.path(), &["switch", "--quiet", "-c", "incoming"]);
    fs::write(repository.path().join("held.txt"), "incoming parent\n")
        .expect("incoming parent path should write");
    git(repository.path(), &["add", "held.txt"]);
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "incoming parent"],
    );
    git(repository.path(), &["switch", "--quiet", "main"]);
    fs::write(repository.path().join("held.txt"), "main parent\n")
        .expect("main parent path should write");
    git(repository.path(), &["add", "held.txt"]);
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "main parent"],
    );

    merge_into_conflict(repository.path(), "incoming");
    fs::write(repository.path().join("held.txt"), "merge resolution\n")
        .expect("merge resolution should write");
    git(repository.path(), &["add", "held.txt"]);
    let committed = git_output_with_environment(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "resolve held path",
        ],
        RUN_ENVIRONMENT,
        SECOND_RUN,
    );
    assert!(committed.status.success(), "merge commit should stand");
    assert_eq!(
        git_stdout(
            repository.path(),
            &["rev-list", "--parents", "-n", "1", "HEAD"]
        )
        .split_whitespace()
        .count(),
        3,
        "HEAD should be a two-parent merge commit"
    );

    assert_refused_head_entry(
        &post_commit_drift_under_run(repository.path(), SECOND_RUN),
        &holder_id,
    );
}

/// A parentless `HEAD` contributes its tree to refused-run attribution.
#[test]
fn a_refused_root_head_reports_the_path_it_introduced() {
    let repository = tempdir().expect("root-commit repository should exist");
    git(
        repository.path(),
        &["init", "--quiet", "--initial-branch", "main"],
    );
    git(
        repository.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git(repository.path(), &["config", "user.name", "Berth Test"]);
    fs::write(repository.path().join("held.txt"), "root commit entry\n")
        .expect("root path should write");
    git(repository.path(), &["add", "held.txt"]);
    let committed = git_output_with_environment(
        repository.path(),
        &["commit", "--quiet", "-m", "root entry"],
        RUN_ENVIRONMENT,
        SECOND_RUN,
    );
    assert!(committed.status.success(), "root commit should stand");
    assert_eq!(
        git_stdout(
            repository.path(),
            &["rev-list", "--parents", "-n", "1", "HEAD"]
        )
        .split_whitespace()
        .count(),
        1,
        "HEAD should be parentless"
    );
    assert!(
        run_berth(repository.path(), &["init", "--json"])
            .status
            .success()
    );
    fs::write(repository.path().join("held.txt"), "incumbent work\n")
        .expect("holder work should keep its reservation active");
    let holder_id = claim(repository.path(), "file:held.txt", FIRST_RUN);

    assert_refused_head_entry(
        &post_commit_drift_under_run(repository.path(), SECOND_RUN),
        &holder_id,
    );
}

/// A pre-upgrade untracked configuration does not change direct drift's occupancy answer.
#[test]
fn refused_run_with_untracked_configuration_reports_direct_hook_and_ambiguous_cases() {
    let repository = repository_with_uncommitted_berth_configuration();
    let holder_id = claim(repository.path(), "file:held.txt", FIRST_RUN);
    for case in [
        RefusedConfigurationCase::Direct,
        RefusedConfigurationCase::InstalledHook,
        RefusedConfigurationCase::MultipleCandidates,
    ] {
        match case {
            RefusedConfigurationCase::Direct => {
                let claims_before = claim_event_count(repository.path());

                let refused = post_commit_drift_under_run(repository.path(), SECOND_RUN);
                let envelope = json_output(&refused);

                assert_eq!(
                    refused.status.code(),
                    Some(USAGE_ERROR_EXIT_CODE),
                    "{envelope}"
                );
                assert_eq!(
                    envelope["status"], "scope_acquisition_refused",
                    "{envelope}"
                );
                assert_eq!(
                    envelope["payload"]["data"]["scope_acquisition"]["status"],
                    "refused_to_second_run",
                    "{envelope}"
                );
                assert_eq!(
                    envelope["payload"]["data"]["scope_acquisition"]["rejection"]["incumbent_reservation_id"],
                    holder_id,
                    "{envelope}"
                );
                assert_eq!(
                    envelope["blocked_by"],
                    serde_json::json!([]),
                    "a refusal with no incursion has no blocking drift holder: {envelope}"
                );
                assert_eq!(
                    claim_event_count(repository.path()),
                    claims_before,
                    "direct refusal must not first-touch the init-created path"
                );
            },
            RefusedConfigurationCase::InstalledHook => {
                let claims_before = claim_event_count(repository.path());
                fs::write(repository.path().join("free.txt"), "second run work\n")
                    .expect("unreserved commit path should write");
                git(repository.path(), &["add", "free.txt"]);

                let committed = git_output_with_environment(
                    repository.path(),
                    &[
                        "commit",
                        "--quiet",
                        "-m",
                        "second run through installed hook",
                    ],
                    RUN_ENVIRONMENT,
                    SECOND_RUN,
                );
                let warning = String::from_utf8_lossy(&committed.stderr);

                assert!(
                    committed.status.success(),
                    "the hook must leave the commit in place: {warning}"
                );
                assert!(
                    warning.contains("already holds active reservation"),
                    "{warning}"
                );
                assert!(warning.contains(holder_id.as_str()), "{warning}");
                assert!(warning.contains(FIRST_RUN), "{warning}");
                assert!(warning.contains(SECOND_RUN), "{warning}");
                assert_eq!(
                    claim_event_count(repository.path()),
                    claims_before,
                    "the installed hook must not first-touch either unreserved path for the refused run"
                );
            },
            RefusedConfigurationCase::MultipleCandidates => {
                assert_ambiguous_candidate_refusal(&repository, &holder_id);
            },
        }
    }
}

/// Refusing a berth here says nothing about a holder standing in another worktree.
///
/// The occupancy rule governs what a second run may take in the worktree it stands in.
/// Whether a commit entered another worktree's scopes is a different question, and it is
/// answered the same way whether or not the committing run was refused a berth of its own.
#[test]
fn refused_and_incumbent_runs_report_foreign_holders_without_false_widening() {
    let fixture = ForeignEntryFixture::new();
    for committing_run in [
        CommittingRun::ASecondPresentedRun,
        CommittingRun::TheIncumbent,
    ] {
        let entry = fixture.commit_entry(committing_run);
        assert!(
            entry.names_the_foreign_holder(),
            "the commit must record the foreign holder: {:?}",
            entry.incursions
        );
        if matches!(committing_run, CommittingRun::ASecondPresentedRun) {
            let repository = &fixture.repository;
            let reported = json_output(&post_commit_drift_under_run(repository.path(), SECOND_RUN));
            let blocks = reported["presentation"]["blocks"]
                .as_array()
                .expect("the refused run's report should render blocks")
                .clone();
            let refusals = blocks
                .iter()
                .filter(|block| {
                    block["detail"]
                        .as_str()
                        .is_some_and(|detail| detail.contains("already holds active reservation"))
                })
                .collect::<Vec<_>>();

            assert!(
                !refusals.is_empty(),
                "the refusal should reach the front end as rendered detail: {reported}"
            );
            for block in refusals {
                assert!(
                    !block["summary"]
                        .as_str()
                        .is_some_and(|summary| summary.contains("widened")),
                    "a refusal takes and widens nothing, so no summary carrying one may claim the \
             footprint grew: {block}"
                );
            }
        }
    }
}

/// The occupancy answer is the same asked before the mutation lock and asked under it.
///
/// A second run whose post-commit drift starts while the worktree is still unoccupied reads
/// an empty answer before the lock. Acquisition happens under the lock, so the question is
/// asked again there, and the incumbent that arrived meanwhile refuses it.
///
/// The interleaving is staged rather than raced. The ledger is rolled back to its unoccupied
/// state, the second run is held at the mutation lock — which it reports through
/// `MUTATION_LOCK_READY_ENVIRONMENT`, so its pre-lock read is known to have already
/// happened — and the incumbent's claim is restored before the lock is released.
#[test]
fn a_second_run_that_read_an_unoccupied_worktree_is_refused_under_the_lock() {
    let repository = initialized_repository();
    let incumbent_id = claim(repository.path(), "file:held.txt", FIRST_RUN);
    let occupied = LedgerSnapshot::capture(repository.path());
    stage_an_unoccupied_ledger(repository.path());
    fs::write(repository.path().join("own.txt"), "second run work\n")
        .expect("second run path should write");
    let lock_file = File::options()
        .read(true)
        .write(true)
        .open(repository.path().join(LOCK_PATH))
        .expect("mutation lock should open");
    lock_file.lock().expect("mutation lock should lock");
    let signals = tempdir().expect("lock signal directory should exist");
    let waiting_path = signals.path().join("waiting-at-the-mutation-lock");

    let second_run = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["drift", "--full", "--json"])
        .current_dir(repository.path())
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(POST_COMMIT_ENVIRONMENT, "1")
        .env(RUN_ENVIRONMENT, SECOND_RUN)
        .env(MUTATION_LOCK_READY_ENVIRONMENT, &waiting_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the second run's post-commit drift should start");
    wait_until_held_at_the_mutation_lock(&waiting_path);
    occupied.restore(repository.path());
    std::mem::drop(lock_file);
    let refused = second_run
        .wait_with_output()
        .expect("the second run's post-commit drift should finish");
    let reported = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );

    assert_eq!(
        claim_event_count(repository.path()),
        1,
        "an incumbent that arrived under the lock must still refuse the acquisition: {reported}"
    );
    assert!(
        reported.contains(&incumbent_id),
        "the refusal should name the incumbent the locked answer found: {reported}"
    );

    let unoccupied_repository = initialized_repository();
    fs::write(
        unoccupied_repository.path().join("own.txt"),
        "second run work\n",
    )
    .expect("second run path should write");
    let admitted = post_commit_drift_under_run(unoccupied_repository.path(), SECOND_RUN);
    assert_eq!(
        claim_event_count(unoccupied_repository.path()),
        1,
        "an unoccupied worktree admits the first touch the incumbent must refuse: {}",
        String::from_utf8_lossy(&admitted.stdout)
    );
}

#[test]
fn markerless_post_commit_reports_every_incursion_without_ambiguous_widens() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "foreign");
    git(
        repository.path(),
        &["switch", "--quiet", "-c", "markerless-subject"],
    );
    let first_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    dirty_source(&foreign_root, "shared/entered.txt");
    let foreign_id = claim(&foreign_root, "tree:shared", SECOND_RUN);
    fs::remove_file(fixtures::main_marker(repository.path()).expect("find the run marker"))
        .expect("coordination marker should remove");
    fs::create_dir_all(repository.path().join("shared")).expect("shared directory should exist");
    fs::write(
        repository.path().join("shared/entered.txt"),
        "foreign scope\n",
    )
    .expect("foreign path should write");
    fs::write(repository.path().join("outside.txt"), "outside both runs\n")
        .expect("outside path should write");
    git(
        repository.path(),
        &["add", "shared/entered.txt", "outside.txt"],
    );

    assert!(
        run_berth(repository.path(), &["board", "--json"])
            .status
            .success()
    );
    let markerless = text_post_commit_drift(repository.path(), &[]);
    assert_eq!(markerless.status.code(), Some(1));
    let markerless_warning = String::from_utf8_lossy(&markerless.stderr);
    assert!(markerless_warning.contains("no coordination run was identified"));
    assert!(markerless_warning.contains("CARGO_BERTH_RUN"));

    let committed = git_output_with_environment(
        repository.path(),
        &["commit", "-m", "markerless widening"],
        "GIT_COMMITTER_DATE",
        "2030-01-01T00:00:00Z",
    );
    let warning = String::from_utf8_lossy(&committed.stderr);

    assert!(committed.status.success(), "{committed:?}");
    assert!(
        warning.contains(&first_id),
        "markerless hook warning: {warning}"
    );
    assert!(warning.contains(&second_id));
    assert!(warning.contains(&foreign_id));
    assert!(warning.contains("no coordination run was identified"));
    assert!(warning.contains("CARGO_BERTH_RUN"));
    let journal_events = read_journal(repository.path());
    let incursion_events = journal_events
        .iter()
        .filter(|event| event["op"] == "incursion")
        .collect::<Vec<_>>();
    // Both reservations belong to one run in one worktree, so the earliest claim
    // carries one incident. Committing the observed write keeps that incident covered.
    // The commit's markerless first touch claims under a run of its own, and its phase
    // range holds the same entered path; the outstanding incident already answers for it.
    let first_touch = journal_events
        .iter()
        .find(|event| event["op"] == "claim" && event["source"]["kind"] == "first_touch")
        .expect("the markerless commit should claim on first touch");
    assert_ne!(first_touch["actor"]["run"], FIRST_RUN);
    assert_eq!(incursion_events.len(), 1);
    for event in &incursion_events {
        assert_eq!(event["reservation_id"], first_id);
        assert_eq!(
            event["blocked_paths"][0]["holders"],
            serde_json::json!([foreign_id])
        );
    }
    assert_eq!(
        incursion_events[0]["blocked_paths"][0]["coverage"],
        serde_json::json!({"kind": "working_tree_writes"})
    );
    assert!(!journal_events.iter().any(|event| event["op"] == "widen"));
}

#[test]
fn post_commit_drift_does_not_name_a_path_an_earlier_commit_touched() {
    let repository = initialized_repository();
    let first_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    fs::write(
        repository.path().join("outside.txt"),
        "outside both scopes\n",
    )
    .expect("outside path should write");
    git(repository.path(), &["add", "outside.txt"]);
    git(repository.path(), &["commit", "--quiet", "-m", "one"]);

    let first_check = post_commit_drift(repository.path(), &[]);
    let first_attribution = &json_output(&first_check)["payload"]["data"]["widening"];
    assert_eq!(first_check.status.code(), Some(1));
    assert_eq!(first_attribution["status"], "ambiguous");
    assert_eq!(
        first_attribution["candidates"],
        serde_json::json!([first_id, second_id])
    );
    assert_eq!(
        first_attribution["paths"],
        serde_json::json!(["outside.txt"])
    );

    fs::write(repository.path().join("later.txt"), "a later commit\n")
        .expect("later path should write");
    git(repository.path(), &["add", "later.txt"]);
    git(repository.path(), &["commit", "--quiet", "-m", "two"]);

    let second_check = post_commit_drift(repository.path(), &[]);
    let second_attribution = &json_output(&second_check)["payload"]["data"]["widening"];
    assert_eq!(second_check.status.code(), Some(1));
    assert_eq!(second_attribution["status"], "ambiguous");
    assert_eq!(
        second_attribution["paths"],
        serde_json::json!(["later.txt"]),
        "a path only an earlier commit touched must not be named again: {}",
        String::from_utf8_lossy(&second_check.stdout)
    );

    fs::write(repository.path().join("first.txt"), "own scope\n").expect("first path should write");
    git(repository.path(), &["add", "first.txt"]);
    git(repository.path(), &["commit", "--quiet", "-m", "three"]);

    let third_check = post_commit_drift(repository.path(), &[]);
    assert!(
        third_check.status.success(),
        "a commit inside a held scope must not re-raise earlier commits' paths: {}",
        String::from_utf8_lossy(&third_check.stdout)
    );
    assert_eq!(
        json_output(&third_check)["payload"]["data"]["widening"]["status"],
        "not_needed"
    );
}

#[test]
fn drift_names_an_unreserved_file_of_an_earlier_commit() {
    let repository = initialized_repository();
    claim(repository.path(), "file:first.txt", FIRST_RUN);
    for path in ["outside.txt", "first.txt"] {
        // Without the hook, no drift check sees the file in the commit that adds it.
        commit_path_without_hooks(repository.path(), path, "committed work\n");
    }

    let check = post_commit_drift(repository.path(), &[]);
    assert!(check.status.success());
    let output = json_output(&check);
    assert_eq!(
        output["message"],
        "Committed changes are in files that no reservation holds: outside.txt."
    );
    assert_eq!(
        output["payload"]["data"]["widening"]["status"],
        "not_needed"
    );
}

#[test]
fn post_commit_attribution_candidates_belong_to_the_identified_run() {
    let repository = initialized_repository();
    let (_other_run_directory, other_run_root) = foreign_worktree(&repository, "other-run");
    let first_id = claim(&other_run_root, "file:first.txt", SECOND_RUN);
    let second_id = claim(&other_run_root, "file:second.txt", SECOND_RUN);
    let selected_id = claim(repository.path(), "file:selected.txt", FIRST_RUN);
    fs::write(
        repository.path().join("outside.txt"),
        "outside every scope\n",
    )
    .expect("outside path should write");

    let widened = text_post_commit_drift(repository.path(), &[]);

    assert!(widened.status.success());
    assert!(String::from_utf8_lossy(&widened.stderr).contains(&selected_id));
    let journal = journal_text(repository.path());
    assert!(!journal.contains(&format!(
        "\"op\":\"widen\",\"reservation_id\":\"{first_id}\""
    )));
    assert!(!journal.contains(&format!(
        "\"op\":\"widen\",\"reservation_id\":\"{second_id}\""
    )));
}

#[test]
fn post_commit_widens_the_only_active_reservation() {
    let repository = initialized_repository();
    let reservation_id = claim(repository.path(), "file:owned.txt", FIRST_RUN);
    fs::write(repository.path().join("outside.txt"), "outside\n")
        .expect("outside path should write");

    let widened = post_commit_drift(repository.path(), &[]);

    assert!(widened.status.success());
    let widen_events = journal_events(repository.path(), "widen");
    assert_eq!(widen_events.len(), 1);
    assert_eq!(widen_events[0]["reservation_id"], reservation_id);
}

#[test]
fn json_post_commit_reports_every_active_reservation_without_warning_rendering() {
    let repository = initialized_repository();
    let first_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    fs::write(
        repository.path().join("outside.txt"),
        "outside both scopes\n",
    )
    .expect("outside path should write");

    // One worktree holds one run, so two live reservations are two candidates: the
    // attribution is named here so this test reports on rendering, not on ambiguity.
    let widened = post_commit_drift(repository.path(), &["--reservation", &first_id]);
    let envelope = json_output(&widened);

    assert!(widened.status.success());
    assert_eq!(envelope["status"], "widened");
    assert_eq!(envelope["exit_code"], 0);
    assert_eq!(widened.stderr, [] as [u8; 0]);
    let results = envelope["payload"]["data"]["results"]
        .as_array()
        .expect("drift results should be an array");
    assert_eq!(results.len(), 2);
    assert!(
        results
            .iter()
            .any(|result| result["reservation_id"] == first_id)
    );
    assert!(
        results
            .iter()
            .any(|result| result["reservation_id"] == second_id)
    );
    let widen_events = journal_events(repository.path(), "widen");
    assert_eq!(widen_events.len(), 1);
    assert_eq!(widen_events[0]["reservation_id"], first_id);
    assert!(!journal_text(repository.path()).contains(&format!(
        "\"op\":\"widen\",\"reservation_id\":\"{second_id}\""
    )));
}

#[test]
fn ambiguous_post_commit_keeps_changes_for_an_explicit_cheap_retry() {
    let repository = initialized_repository();
    let first_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    fs::write(
        repository.path().join("outside.txt"),
        "outside both scopes\n",
    )
    .expect("outside path should write");

    let ambiguous = text_post_commit_drift(repository.path(), &[]);
    assert_eq!(ambiguous.status.code(), Some(1));
    let warning = String::from_utf8_lossy(&ambiguous.stderr);
    assert!(warning.contains(&first_id));
    assert!(warning.contains(&second_id));
    assert!(warning.contains("drift --reservation <id>"));

    let widened = drift(repository.path(), &["--reservation", &first_id]);

    assert!(widened.status.success());
    assert_eq!(
        json_output(&widened)["payload"]["data"]["comparison"],
        "full_phase_start_fallback"
    );
    assert!(journal_text(repository.path()).contains(&format!(
        "\"op\":\"widen\",\"reservation_id\":\"{first_id}\""
    )));
    assert!(!journal_text(repository.path()).contains(&format!(
        "\"op\":\"widen\",\"reservation_id\":\"{second_id}\""
    )));
}

#[test]
fn session_mapping_attributes_post_commit_widening_with_two_active_reservations() {
    let repository = initialized_repository();
    let session_id = "drift-attribution-session";
    let first_id = claim_with_session(repository.path(), "file:first.txt", FIRST_RUN, session_id);
    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    fs::remove_file(fixtures::main_marker(repository.path()).expect("find the run marker"))
        .expect("coordination marker should remove");
    fs::write(repository.path().join("outside.txt"), "outside\n")
        .expect("outside path should write");

    let widened = post_commit_drift_with_session(repository.path(), session_id);

    assert!(widened.status.success());
    let widen_events = journal_events(repository.path(), "widen");
    assert_eq!(widen_events.len(), 1);
    assert_eq!(widen_events[0]["reservation_id"], first_id);
    assert!(!journal_text(repository.path()).contains(&format!(
        "\"op\":\"widen\",\"reservation_id\":\"{second_id}\""
    )));
}

/// Post-commit drift does not adopt the Claude Code session that ran `git commit`.
///
/// Git hands its hooks the environment of whichever process ran git, and Claude Code sets
/// `CLAUDE_CODE_SESSION_ID` in every command its session runs. The session maps the first
/// of two reservations the worktree's marked run holds, and the session mapping is
/// consulted before the marker: adopting it, drift would widen the first reservation for
/// a commit the session only ran git for. Post-commit drift reads `CARGO_BERTH_SESSION_ID`
/// alone, so the marked run leaves the commit ambiguous between the two reservations, the
/// hook warning names both, and nothing widens.
#[test]
fn post_commit_drift_under_only_the_claude_code_session_does_not_adopt_it() {
    let repository = initialized_repository();
    let session_id = "post-commit-claude-code-session";
    let first_id =
        claim_with_claude_code_session(repository.path(), "file:first.txt", FIRST_RUN, session_id);
    let mapping: serde_json::Value = serde_json::from_slice(
        &fs::read(repository.path().join(SESSION_MAPPING_PATH))
            .expect("session mapping should read"),
    )
    .expect("session mapping should decode");
    assert_eq!(
        mapping["identities"][session_id]["reservation_id"],
        first_id
    );
    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    fs::write(repository.path().join("outside.txt"), "outside\n")
        .expect("outside path should write");
    git(repository.path(), &["add", "outside.txt"]);

    let committed = git_output_with_claude_code_session(
        repository.path(),
        &["commit", "--quiet", "-m", "outside both scopes"],
        session_id,
    );

    let warning = String::from_utf8_lossy(&committed.stderr);
    assert!(committed.status.success(), "commit failed: {warning}");
    assert!(
        !read_journal(repository.path())
            .iter()
            .any(|event| event["op"] == "widen"),
        "post-commit drift adopted the Claude Code session that ran git: {warning}"
    );
    assert!(
        warning.contains(&first_id),
        "post-commit hook warning: {warning}"
    );
    assert!(
        warning.contains(&second_id),
        "post-commit hook warning: {warning}"
    );
}

/// A widening asks an overlap answer only of a holder that is foreign to the widening run.
///
/// Widening once tested the run and the worktree by hand, with no lifecycle and no
/// provenance term, so it demanded an answer from a same-worktree holder the pre-edit hook
/// had already decided this identity may edit. It now asks
/// `Reservation::is_foreign_to_coordination_run_in_worktree`, the same predicate every other
/// site asks, which relaxes exactly two same-worktree standings: their overlaps stop
/// forcing an answer and stop appearing among the authorized overlaps the widen records.
///
/// The contrast is drawn on the worktree because the same-worktree `Active` and `Presented`
/// standing cannot reach a widening at all. Occupancy refuses that run's acquisition first,
/// and the drift transaction then selects no widening subject, so the widening path is never
/// entered and there is no authorization to compare.
#[test]
fn widening_asks_an_overlap_answer_only_of_a_holder_foreign_to_it() {
    for standing in [
        OverlappedHolderStanding::HereAwaitingIntegration,
        OverlappedHolderStanding::HereUnderAnEngineIssuedIdentity,
    ] {
        let widening = widening_over_an_overlapped_holder(standing);

        assert_eq!(
            widening.holder_blocking,
            HolderEditBlocking::BlocksAForeignEdit,
            "{standing:?} must still block a foreign edit, or this arm records nothing for the \
             wrong reason"
        );
        assert_eq!(
            widening.authorization,
            RecordedWidenAuthorization::NoOverlapAnswerRequired,
            "{standing:?} is not foreign to the widening run, so its overlap must neither \
             require an answer nor be recorded as an authorized one"
        );
    }

    let foreign = widening_over_an_overlapped_holder(
        OverlappedHolderStanding::InAnotherWorktreeUnderAPresentedRun,
    );

    assert_eq!(
        foreign.holder_blocking,
        HolderEditBlocking::BlocksAForeignEdit
    );
    assert_eq!(
        foreign.authorization,
        RecordedWidenAuthorization::ExistingAnswersCover {
            overlaps: vec![(
                foreign.holder_id.clone(),
                vec!["shared/held.txt".to_owned()]
            )],
        },
        "a presented run's active holder in another worktree still requires an answer, and the \
         widen still records it"
    );
}

#[test]
fn unchanged_full_drift_carries_reconciliation_alerts() {
    let repository = initialized_repository();
    let subject_id = claim(repository.path(), "file:subject.txt", FIRST_RUN);
    let worktrees = tempdir().expect("worktree parent should exist");
    let orphan_root = add_worktree(repository.path(), worktrees.path(), "orphan-alert");
    fs::write(orphan_root.join("orphan.txt"), "orphan work\n").expect("orphan path should write");
    git(&orphan_root, &["add", "orphan.txt"]);
    git(&orphan_root, &["commit", "--quiet", "-m", "orphan work"]);
    let orphan_id = claim(&orphan_root, "file:orphan.txt", SECOND_RUN);
    assert_reservation_open(&run_berth(&orphan_root, &["release", &orphan_id, "--json"]));
    fs::remove_dir_all(&orphan_root).expect("orphan worktree should remove");
    git(repository.path(), &["worktree", "prune", "--expire", "now"]);

    let unchanged = drift(repository.path(), &["--full", "--reservation", &subject_id]);
    let envelope = json_output(&unchanged);

    assert!(unchanged.status.success());
    assert_eq!(envelope["status"], "clear");
    let orphan = envelope["payload"]["alerts"]
        .as_array()
        .expect("drift reports reconciliation alerts")
        .iter()
        .find(|alert| alert["kind"] == "orphaned_outstanding")
        .expect("the missing worktree retains its orphan alert");
    assert_eq!(orphan["data"]["reservation_id"], orphan_id);
}

#[derive(Clone, Copy)]
enum LocalTarget {
    Present,
    Removed,
}

fn released_tip_alert(local: LocalTarget, trunk_start: &str) -> Option<serde_json::Value> {
    let repository = initialized_repository();
    let root = repository.path();
    let id = claim(root, "file:released.txt", FIRST_RUN);
    let tip = commit_entering_path(root, "released.txt", "released work\n");
    let release = run_berth(root, &["release", &id, "--json"]);
    assert_success(&release);
    assert_eq!(json_output(&release)["status"], "integrated");

    GIT.run_without_hooks(root, ["switch", "-c", "trunk", trunk_start]);
    let path = root.join(CONFIGURATION_PATH);
    let config = fs::read_to_string(&path).expect("read the trunk configuration");
    fs::write(path, config.replace("\"main\"", "\"trunk\"")).expect("select the new trunk");
    configure_local_target_upstream(root, &tip);
    git(root, &["update-ref", "-d", "refs/remotes/origin/main"]);
    if matches!(local, LocalTarget::Removed) {
        git(root, &["update-ref", "-d", "refs/heads/main"]);
    }

    // The first board records the evidence. The second board confirms any loss.
    assert_success(&run_berth(root, &["board", "--json"]));
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    json_output(&board)["payload"]["data"]["alerts"]["entries"]
        .as_array()?
        .iter()
        .find(|alert| alert["kind"] == "lost_integration_evidence" && alert["reservation_id"] == id)
        .cloned()
}

#[test]
fn released_tip_on_trunk_survives_a_missing_upstream() {
    assert_eq!(released_tip_alert(LocalTarget::Present, "HEAD"), None);
}

#[test]
fn released_tip_on_trunk_survives_a_missing_branch_and_upstream() {
    assert_eq!(released_tip_alert(LocalTarget::Removed, "HEAD"), None);
}

#[test]
fn released_tip_outside_trunk_keeps_the_alert_without_branch_or_upstream() {
    let alert = released_tip_alert(LocalTarget::Removed, "HEAD^").expect("lost evidence");
    assert_eq!(alert["kind"], "lost_integration_evidence");
}

/// A trunk rewrite is reported by the drift reconciliation that agrees with the one before it, not
/// by the one that first meets the reset. See `ReconciliationAction::confirmed_lost_evidence`.
#[test]
fn drift_after_a_trunk_rewrite_reports_lost_released_evidence_once_confirmed() {
    let repository = initialized_repository();
    let released_id = claim(repository.path(), "file:released.txt", FIRST_RUN);
    // Each reservation protects its own uncommitted work.
    fs::write(repository.path().join("observer.txt"), "observer work\n")
        .expect("observer work should write");
    fs::write(repository.path().join("released.txt"), "released work\n")
        .expect("released work should write");
    git(repository.path(), &["add", "released.txt"]);
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "released work"],
    );
    // The observer's dirt belongs to its reservation, so the committed reservation settles.
    let observer_id = claim(repository.path(), "file:observer.txt", FIRST_RUN);
    for (expected_status, expected_fact_status) in [
        ("integrated", "released"),
        ("integrated", "already_settled"),
        ("integrated", "already_settled"),
    ] {
        let release = run_berth(repository.path(), &["release", &released_id, "--json"]);
        assert_success(&release);
        assert_eq!(json_output(&release)["status"], expected_status);
        assert_eq!(
            json_output(&release)["payload"]["data"]["status"],
            expected_fact_status
        );
    }
    GIT.run_without_hooks(repository.path(), ["reset", "--hard", "--quiet", "HEAD^"]);

    let deriving_detection = drift(
        repository.path(),
        &["--full", "--reservation", &observer_id],
    );
    assert!(deriving_detection.status.success());
    assert!(
        json_output(&deriving_detection)["payload"]["alerts"]
            .as_array()
            .is_none_or(|alerts| {
                alerts
                    .iter()
                    .all(|alert| alert["kind"] != "lost_integration_evidence")
            }),
        "one reconciliation alone must not report integration evidence lost: {:#}",
        json_output(&deriving_detection)
    );

    let confirming_detection = drift(
        repository.path(),
        &["--full", "--reservation", &observer_id],
    );
    let envelope = json_output(&confirming_detection);

    assert!(confirming_detection.status.success());
    let alert = envelope["payload"]["alerts"]
        .as_array()
        .and_then(|alerts| {
            alerts.iter().find(|alert| {
                alert["kind"] == "lost_integration_evidence"
                    && alert["data"]["reservation_id"] == released_id
            })
        })
        .expect("the confirming drift reconciliation should report the lost evidence");
    assert_eq!(
        alert["data"]["evidence_status"]["status"],
        "trunk_rewritten"
    );
    assert_eq!(
        alert["data"]["recovery"]["kind"],
        "name_carrying_trunk_commit"
    );
}

#[test]
fn cheap_delta_parses_rename_with_worktree_modification() {
    let repository = initialized_repository();
    fs::create_dir_all(repository.path().join("files")).expect("files directory should exist");
    fs::write(repository.path().join("files/original.txt"), "original\n")
        .expect("original path should write");
    git(repository.path(), &["add", "files/original.txt"]);
    git(
        repository.path(),
        &["commit", "--quiet", "-m", "original file"],
    );
    let reservation_id = claim(repository.path(), "tree:files", FIRST_RUN);
    let baseline = drift(
        repository.path(),
        &["--full", "--reservation", &reservation_id],
    );
    assert!(baseline.status.success());
    git(
        repository.path(),
        &["mv", "files/original.txt", "files/renamed.txt"],
    );
    fs::write(repository.path().join("files/renamed.txt"), "modified\n")
        .expect("renamed path should modify");

    let delta = drift(repository.path(), &["--reservation", &reservation_id]);

    assert!(
        delta.status.success(),
        "cheap drift failed: {}",
        String::from_utf8_lossy(&delta.stdout)
    );
    assert_eq!(json_output(&delta)["status"], "clear");
}

#[test]
fn cheap_and_full_fingerprints_use_their_exact_command_budgets() {
    let repository = initialized_repository();
    let reservation_id = claim(repository.path(), "file:owned.txt", FIRST_RUN);

    let full = traced_drift(
        repository.path(),
        &["--full", "--reservation", &reservation_id],
    );
    assert!(full.output.status.success());
    assert_eq!(
        full.fingerprint_commands(),
        vec!["diff-tree"],
        "status is read in process; HEAD is trunk, so no branch merge query starts"
    );
    assert_batched_full_attribution_commands(&full.commands());

    let cheap = traced_drift(repository.path(), &["--reservation", &reservation_id]);
    assert!(cheap.output.status.success());
    assert_eq!(cheap.fingerprint_commands(), Vec::<String>::new());
    assert_no_phase_ancestry_or_metadata_command(&cheap.commands());
    let mut cheap_commands = cheap.commands();
    cheap_commands.sort_unstable();
    assert_eq!(
        cheap_commands,
        Vec::<String>::new(),
        "the cheap PostToolUse engine path reads its unchanged repository facts without Git children",
    );

    fs::remove_file(fingerprint_cache(repository.path())).expect("fingerprint cache should delete");
    let missing_cache = traced_drift(repository.path(), &["--reservation", &reservation_id]);
    assert!(missing_cache.output.status.success());
    assert_eq!(missing_cache.fingerprint_commands(), vec!["diff-tree"]);
    assert_eq!(
        json_output(&missing_cache.output)["payload"]["data"]["comparison"],
        "full_phase_start_fallback"
    );
    assert_batched_full_attribution_commands(&missing_cache.commands());

    fs::write(fingerprint_cache(repository.path()), "not json")
        .expect("corrupt fingerprint should write");
    let corrupt_cache = traced_drift(repository.path(), &["--reservation", &reservation_id]);
    assert!(corrupt_cache.output.status.success());
    assert_eq!(corrupt_cache.fingerprint_commands(), vec!["diff-tree"]);
    assert_batched_full_attribution_commands(&corrupt_cache.commands());
}

#[test]
fn reservation_selection_requires_an_explicit_choice_only_when_ambiguous() {
    let repository = initialized_repository();
    let first_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    let single = drift(repository.path(), &["--full"]);
    assert!(single.status.success());
    assert_eq!(
        json_output(&single)["reservations"],
        serde_json::json!([first_id])
    );

    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    let ambiguous = drift(repository.path(), &["--full"]);
    let ambiguous_envelope = json_output(&ambiguous);
    assert_eq!(ambiguous.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_eq!(ambiguous_envelope["status"], "invalid_input");
    let message = ambiguous_envelope["message"]
        .as_str()
        .expect("usage error should contain a message");
    assert!(message.contains(&first_id));
    assert!(message.contains(&second_id));
    assert!(message.contains("--reservation"));

    let selected = drift(repository.path(), &["--full", "--reservation", &second_id]);
    assert!(selected.status.success());
    assert_eq!(
        json_output(&selected)["reservations"],
        serde_json::json!([second_id])
    );
}

#[test]
fn post_commit_is_managed_separately_and_warns_without_rejecting_commits() {
    let repository = initialized_repository();
    // Keep lane-authored commits off the local integration target.
    git(
        repository.path(),
        &["checkout", "--quiet", "-b", "authorship-subject"],
    );
    let initialized_again = run_berth(repository.path(), &["init", "--json"]);
    let hooks = json_output(&initialized_again)["payload"]["data"]["hooks"]
        .as_array()
        .expect("hook results should be an array")
        .clone();
    assert_eq!(hooks.len(), 2);
    assert_eq!(hooks[0]["name"], "reference-transaction");
    assert_eq!(hooks[1]["name"], "post-commit");
    assert_eq!(hooks[0]["activation"]["status"], "active");
    assert_eq!(hooks[1]["activation"]["status"], "active");
    let installed = fs::read_to_string(repository.path().join(POST_COMMIT_HOOK_PATH))
        .expect("post-commit hook should read");
    assert!(installed.contains("drift --full"));
    assert!(!installed.contains("cd "));
    assert!(run_berth(repository.path(), &["init"]).status.success());
    assert_eq!(
        fs::read_to_string(repository.path().join(POST_COMMIT_HOOK_PATH))
            .expect("idempotent post-commit hook should read"),
        installed
    );

    let worktrees = tempdir().expect("worktree parent should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "foreign");
    let subject_id = claim(repository.path(), "file:owned.txt", FIRST_RUN);
    let foreign_id = claim(&foreign_root, "tree:shared", SECOND_RUN);
    dirty_source(&foreign_root, "shared/committed.txt");
    fs::create_dir_all(repository.path().join("shared")).expect("shared directory should exist");
    fs::write(
        repository.path().join("shared/committed.txt"),
        "foreign path\n",
    )
    .expect("foreign path should write");
    git(repository.path(), &["add", "shared/committed.txt"]);
    let committed = git_output(repository.path(), &["commit", "-m", "incursion"]);
    assert!(
        committed.status.success(),
        "commit should stand: {}",
        String::from_utf8_lossy(&committed.stderr)
    );
    let warning = String::from_utf8_lossy(&committed.stderr);
    assert!(warning.contains("Incursion"));
    assert!(warning.contains(&subject_id));
    assert!(warning.contains(&foreign_id));
    assert!(journal_text(repository.path()).contains("\"op\":\"incursion\""));
}

#[test]
fn post_commit_reports_ambiguous_attribution_and_honors_bypass_before_corruption() {
    let repository = initialized_repository();
    let first_id = claim(repository.path(), "file:first.txt", FIRST_RUN);
    let second_id = claim(repository.path(), "file:second.txt", FIRST_RUN);
    fs::write(repository.path().join("outside.txt"), "outside\n")
        .expect("outside path should write");
    git(repository.path(), &["add", "outside.txt"]);
    let committed = git_output(repository.path(), &["commit", "-m", "outside both"]);
    assert!(committed.status.success(), "{committed:?}");
    let warning = String::from_utf8_lossy(&committed.stderr);
    assert!(warning.contains(&first_id));
    assert!(warning.contains(&second_id));
    assert!(warning.contains("drift --reservation <id>"));
    assert!(!journal_text(repository.path()).contains("\"op\":\"widen\""));

    let manual = drift(repository.path(), &["--full"]);
    let manual_message = json_output(&manual)["message"]
        .as_str()
        .expect("manual ambiguity should have a message")
        .to_owned();
    assert_eq!(manual.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert!(manual_message.contains(&first_id));
    assert!(manual_message.contains(&second_id));

    fs::write(repository.path().join("bypassed.txt"), "bypass\n")
        .expect("bypass path should write");
    git(repository.path(), &["add", "bypassed.txt"]);
    fs::write(repository.path().join(JOURNAL_PATH), "{}\n").expect("corrupt journal should write");
    let bypassed = git_output_with_environment(
        repository.path(),
        &["commit", "-m", "bypassed corrupt ledger"],
        BYPASS_ENVIRONMENT,
        "1",
    );
    assert!(bypassed.status.success());
    assert!(!String::from_utf8_lossy(&bypassed.stderr).contains("could not check"));
}

#[test]
fn unmanaged_post_commit_is_preserved_while_the_trunk_gate_stays_active() {
    let repository = scratch_repository();
    fs::create_dir_all(repository.path().join(".git/hooks")).expect("hooks directory should exist");
    let unmanaged = "#!/bin/sh\nprintf 'unmanaged\\n'\n";
    let hook_path = repository.path().join(POST_COMMIT_HOOK_PATH);
    if hook_path.exists() {
        fs::remove_file(&hook_path).expect("shared post-commit hook should detach");
    }
    fs::write(&hook_path, unmanaged).expect("unmanaged hook should write");
    let initialized = run_berth(repository.path(), &["init", "--json"]);
    assert!(initialized.status.success());
    let initialized_envelope = json_output(&initialized);
    let hooks = initialized_envelope["payload"]["data"]["hooks"]
        .as_array()
        .expect("hook results should be an array");
    assert_eq!(hooks[0]["name"], "reference-transaction");
    assert_eq!(hooks[0]["activation"]["status"], "active");
    assert_eq!(hooks[1]["name"], "post-commit");
    assert_eq!(hooks[1]["activation"]["status"], "inactive");
    assert_eq!(
        hooks[1]["activation"]["reason"]["kind"],
        "preserved_unmanaged"
    );
    assert_eq!(
        fs::read_to_string(repository.path().join(POST_COMMIT_HOOK_PATH))
            .expect("unmanaged hook should remain"),
        unmanaged
    );
}

#[test]
fn post_commit_is_silent_for_covered_work_and_uses_the_invoking_linked_worktree() {
    let repository = initialized_repository();
    fs::write(repository.path().join("covered.txt"), "base\n").expect("covered base should write");
    git(repository.path(), &["add", "covered.txt"]);
    git(
        repository.path(),
        &["commit", "--quiet", "-m", "covered base"],
    );
    let covered_id = claim(repository.path(), "file:covered.txt", FIRST_RUN);
    fs::write(repository.path().join("covered.txt"), "changed\n")
        .expect("covered work should write");
    git(repository.path(), &["add", "covered.txt"]);
    let covered_commit = git_output(repository.path(), &["commit", "-m", "covered work"]);
    assert!(covered_commit.status.success());
    assert_eq!(covered_commit.stderr, [] as [u8; 0]);
    assert!(!journal_text(repository.path()).contains(&format!(
        "\"op\":\"widen\",\"reservation_id\":\"{covered_id}\""
    )));

    let worktrees = tempdir().expect("worktree parent should exist");
    let linked_root = add_worktree(repository.path(), worktrees.path(), "linked");
    let linked_id = claim(&linked_root, "file:linked-owned.txt", SECOND_RUN);
    fs::write(linked_root.join("linked-outside.txt"), "linked drift\n")
        .expect("linked drift should write");
    git(&linked_root, &["add", "linked-outside.txt"]);
    let linked_commit = git_output(&linked_root, &["commit", "-m", "linked drift"]);
    assert!(linked_commit.status.success());
    let warning = String::from_utf8_lossy(&linked_commit.stderr);
    assert!(warning.contains(&linked_id));
    assert!(warning.contains("linked-outside.txt"));
    assert_eq!(
        git_stdout(repository.path(), &["status", "--porcelain"]),
        ""
    );
}

#[test]
fn post_commit_reports_corrupt_ledger_and_lock_deadline_without_removing_the_commit() {
    let corrupt_repository = initialized_repository();
    git(
        corrupt_repository.path(),
        &["switch", "--quiet", "-c", "feature"],
    );
    claim(corrupt_repository.path(), "file:owned.txt", FIRST_RUN);
    fs::write(
        corrupt_repository.path().join("corrupt-check.txt"),
        "commit\n",
    )
    .expect("corrupt-check path should write");
    git(corrupt_repository.path(), &["add", "corrupt-check.txt"]);
    fs::write(corrupt_repository.path().join(JOURNAL_PATH), "{}\n")
        .expect("corrupt journal should write");
    let corrupt_commit = git_output(
        corrupt_repository.path(),
        &["commit", "-m", "corrupt drift check"],
    );
    assert!(corrupt_commit.status.success());
    let corrupt_warning = String::from_utf8_lossy(&corrupt_commit.stderr);
    assert!(corrupt_warning.contains("ledger was unreadable"));
    assert!(corrupt_warning.contains("cargo-berth drift --full"));
    assert!(corrupt_warning.contains("commit remains in place"));

    let locked_repository = initialized_repository();
    git(
        locked_repository.path(),
        &["switch", "--quiet", "-c", "feature"],
    );
    claim(locked_repository.path(), "file:owned.txt", FIRST_RUN);
    fs::write(
        locked_repository.path().join("locked-check.txt"),
        "commit\n",
    )
    .expect("locked-check path should write");
    git(locked_repository.path(), &["add", "locked-check.txt"]);
    let lock =
        File::open(locked_repository.path().join(LOCK_PATH)).expect("mutation lock should open");
    lock.lock().expect("test should hold mutation lock");
    let ready_directory = tempdir().expect("lock readiness directory should exist");
    let ready_path = ready_directory.path().join("ready");
    let started_at = Instant::now();
    let locked_commit = git_command(BERTH_EXECUTABLE)
        .args([
            "--no-optional-locks",
            "commit",
            "-m",
            "contended drift check",
        ])
        .current_dir(locked_repository.path())
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env(
            LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
            LOCK_CONTENTION_TOLERANCE.as_millis().to_string(),
        )
        .env(MUTATION_LOCK_READY_ENVIRONMENT, &ready_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("contended commit should start");
    wait_until_held_at_the_mutation_lock(&ready_path);
    let locked_commit = locked_commit
        .wait_with_output()
        .expect("contended commit should finish");
    let elapsed = started_at.elapsed();
    assert!(
        elapsed >= LOCK_CONTENTION_TOLERANCE,
        "contention returned too early: {elapsed:?}"
    );
    assert!(
        elapsed < LOCK_CONTENTION_TOLERANCE + SCHEDULING_ALLOWANCE,
        "contention took too long: {elapsed:?}"
    );
    lock.unlock().expect("test should release mutation lock");
    assert!(locked_commit.status.success());
    let lock_warning = String::from_utf8_lossy(&locked_commit.stderr);
    assert!(lock_warning.contains("Timed out waiting for the ledger lock"));
    assert!(lock_warning.contains("cargo-berth drift --full"));
    assert!(lock_warning.contains("commit remains in place"));
}

#[test]
fn a_rebase_reanchors_the_phase_so_the_new_base_is_not_read_as_its_work() {
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let repository =
        PHASE_BEFORE_REBASE.instantiate_with_external_worktrees(worktree_parent.path());
    let PhaseBeforeRebase {
        feature,
        reservation_id: reservation,
    } = recorded_history::read(repository.path());

    git(&feature, &["rebase", "main"]);

    let events = read_journal(repository.path());
    let resnapshot = events
        .iter()
        .find(|event| event["op"] == "resnapshot")
        .expect("the rebase should re-anchor the phase");
    assert_eq!(resnapshot["reservation_id"], reservation.as_str());
    assert_eq!(resnapshot["snapshot"]["stage"], "active");

    let observed = drift(&feature, &["--full", "--reservation", &reservation]);
    let envelope = json_output(&observed);
    assert!(observed.status.success());
    assert_eq!(
        envelope["status"], "clear",
        "the replayed upstream commits are not this phase's work: {envelope}"
    );
    let journal = journal_text(repository.path());
    assert!(
        !journal.contains("upstream.txt"),
        "no upstream path may be widened onto or reported as an incursion: {journal}"
    );
    assert!(
        journal.contains("phase-extra.txt"),
        "this phase's own committed work still widens across the rebase: {journal}"
    );
}

#[test]
fn a_rebase_anchors_each_phase_sharing_a_branch_below_its_own_commits() {
    let repository = drift_templates::TWO_PHASE_REBASE.instantiate();
    let feature = repository.path().join(drift_templates::FEATURE_PATH);
    let drift_templates::TwoPhaseRebaseState { first, second } = serde_json::from_slice(
        &fs::read(repository.path().join(drift_templates::STATE_PATH))
            .expect("phase identifiers should read"),
    )
    .expect("phase identifiers should decode");

    git(&feature, &["rebase", "main"]);

    // The branch now reads: upstream, alpha, beta. Each phase anchors directly beneath
    // the commits it authored, so the earlier phase's work is never read as the later
    // phase's, and neither one owns the commit the rebase replayed them onto.
    let anchors = journal_events(repository.path(), "resnapshot")
        .into_iter()
        .map(|event| {
            (
                event["reservation_id"]
                    .as_str()
                    .expect("a resnapshot names its reservation")
                    .to_owned(),
                event["snapshot"]["claim_snapshot"]
                    .as_str()
                    .expect("an active resnapshot names its phase start")
                    .to_owned(),
            )
        })
        .collect::<Vec<_>>();
    let anchor_for = |reservation: &str| {
        anchors
            .iter()
            .find(|(id, _)| id == reservation)
            .map(|(_, anchor)| anchor.clone())
            .expect("every active reservation on the branch is re-anchored")
    };
    assert_eq!(
        anchor_for(&first),
        git_stdout(&feature, &["rev-parse", "HEAD~2"]).trim(),
        "the first phase anchors on the commit the rebase moved it onto"
    );
    assert_eq!(
        anchor_for(&second),
        git_stdout(&feature, &["rev-parse", "HEAD~1"]).trim(),
        "the second phase anchors above the first phase's replayed commit"
    );
}

/// A sibling's released checkpoint is not phase history of the reservation that stays.
///
/// The first reservation checkpoints a commit that touches a foreign holder's path.
/// The second reservation sets its phase start before that commit.
/// Its drift report names only incursions from its own commits.
#[test]
fn a_released_siblings_checkpoint_raises_no_incursion_against_the_reservation_that_stays() {
    let worktrees = tempdir().expect("worktree parent should exist");
    let repository = drift_fixtures::HISTORY_RELEASED_SIBLING
        .instantiate_with_external_worktrees(worktrees.path());
    let drift_fixtures::ReleasedSiblingHistory {
        released_commit,
        staying_id,
        holder_id,
    } = recorded_history::read(repository.path());
    let unentered = json_output(&drift(
        repository.path(),
        &["--full", "--reservation", &staying_id],
    ));
    assert!(
        incursion_effects(&unentered).is_empty(),
        "the released sibling's checkpoint is not the staying reservation's incursion: \
         {unentered:#}"
    );
    assert!(
        !unentered.to_string().contains(&released_commit),
        "no report names the released sibling's commit: {unentered:#}"
    );

    let entering_commit =
        commit_entering_path(repository.path(), "shared/held.txt", "staying entry\n");
    let entered = json_output(&drift(
        repository.path(),
        &["--full", "--reservation", &staying_id],
    ));
    let incursion = incursion_for(&incursion_effects(&entered), "shared/held.txt");
    assert!(
        entered.to_string().contains(&holder_id),
        "the incursion names the foreign holder: {entered:#}"
    );
    let commits = incursion["commits"]
        .as_array()
        .expect("an incursion names its entering commits")
        .iter()
        .map(|commit| commit["commit"].as_str().expect("each commit has an id"))
        .collect::<Vec<_>>();
    assert_eq!(
        commits,
        [entering_commit.as_str()],
        "the incursion names the staying reservation's own commit alone: {entered:#}"
    );
}

#[cfg(debug_assertions)]
mod slow_logs {
    use std::env;
    use std::process::Command;

    use serde_json::Value;

    use super::*;
    use crate::fixtures::SLOW_CALL_LIMIT_ENVIRONMENT;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::TestProcessGroup;

    pub(super) const LIMITS: [(&str, &str); 2] = [
        (SLOW_CALL_LIMIT_ENVIRONMENT, "0"),
        ("CARGO_BERTH_SLOW_LOG_MS", "0"),
    ];

    #[test]
    fn drift_counts_both_holders_after_the_target_moves() -> Result<(), Box<dyn Error>> {
        let fixture = HolderMerge::new();
        let drift = || {
            berth_command(BERTH_EXECUTABLE)
                .current_dir(&fixture.lane)
                .args([
                    "drift",
                    "--full",
                    "--reservation",
                    &fixture.lane_id,
                    "--json",
                ])
                .env_remove(BYPASS_ENVIRONMENT)
                .env_remove(RUN_ENVIRONMENT)
                .env(SLOW_CALL_LIMIT_ENVIRONMENT, "0")
                .output()
        };
        assert_success(&drift()?);
        commit_path_without_hooks(fixture.repository.path(), "target.txt", "target work\n");
        assert_success(&drift()?);

        let record = last_call(&fixture.lane)?;
        assert_eq!(
            record["holder_groups"],
            serde_json::json!({"target_only": 2, "unchanged": 0, "other": 0, "outside_request": 1})
        );
        // The target already contains the other holder's HEAD.
        let purposes = &record["merge_tree_by_purpose"];
        assert!(
            purposes
                .as_object()
                .is_some_and(|entries| entries.len() == 1)
        );
        let requests = &purposes["holder_files"]["merge_tree_requests"];
        assert_eq!(*requests, 1);
        assert_eq!(requests, &record["merge_tree_requests"]);
        Ok(())
    }

    #[test]
    fn an_open_incursion_keeps_its_report_without_a_second_log() -> Result<(), Box<dyn Error>> {
        // This test crate cannot import the binary's Git constants. Start the entire fixture
        // without inherited Git settings. Keep the test runner's discovery ceiling.
        const CHILD: &str = "CARGO_BERTH_REPEAT_HOOK_TEST";
        if env::var_os(CHILD).is_none() {
            let mut command = Command::new(env::current_exe()?);
            for (key, _) in env::vars_os() {
                if key.as_encoded_bytes().starts_with(b"GIT_") && key != "GIT_CEILING_DIRECTORIES" {
                    command.env_remove(key);
                }
            }
            for (name, _) in LIMITS {
                command.env_remove(name);
            }
            let output = command
                .args([
                    "an_open_incursion_keeps_its_report_without_a_second_log",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .bounded_output()?;
            assert!(output.status.success(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stdout).contains("running 1 test"));
            return Ok(());
        }
        let fixture = CommittedIncursionFixture::new();
        let root = &fixture.subject_root;
        // Each reader gets a notice once. Both readers check the same open incursion.
        // The script prevents this first observation from saving a reply.
        let observation = drift_with_git_environment(
            root,
            &["--full", "--reservation", &fixture.subject_id],
            TRACING_GIT_WRAPPER,
            &LIMITS,
        );
        assert_eq!(json_output(&observation.output)["status"], "incursion");
        // The Git installation provides its own binary in the directory of Git commands.
        #[cfg(target_os = "macos")]
        let git_path = format!(
            "{}:{}",
            git_stdout(root, &["--exec-path"]).trim(),
            std::env::var("PATH")?
        );
        let hook = |agent: &str| -> Result<Value, Box<dyn Error>> {
            let payload = serde_json::to_vec(&serde_json::json!({
                "cwd": root,
                "session_id": "repeat-incursion",
                "agent_id": agent,
                "tool_name": "Bash",
                "tool_input": { "command": "true" },
            }))?;
            let mut command = berth_command(BERTH_EXECUTABLE);
            #[cfg(target_os = "macos")]
            command.env("PATH", &git_path);
            for (name, value) in LIMITS {
                command.env(name, value);
            }
            let child = TestProcessGroup::spawn(
                command
                    .args(["hook", "post-tool-use"])
                    .current_dir(root)
                    .env_remove(RUN_ENVIRONMENT)
                    .env_remove(SESSION_ENVIRONMENT)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )?;
            let output = child.output_with_input(&payload)?;
            assert_success(&output);
            let report = json_output(&output);
            let berth = &report["hookSpecificOutput"]["berth"];
            assert_eq!(berth["stop"], true, "{report}");
            assert_eq!(
                berth["stop_causes"],
                serde_json::json!(["incursion"]),
                "{report}"
            );
            Ok(report)
        };
        let report = hook("first")?;
        let context = report["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .ok_or("missing report")?;
        assert!(context.contains(&fixture.subject_id), "{report}");
        let call = last_call(root)?;
        assert!(call["git_logs"].is_array(), "{call}");
        crate::support::assert_passes(&call, &["First", "Incursion"]);
        assert_eq!(hook("second")?, report);
        let repeated = last_call(root)?;
        assert!(repeated.get("git_logs").is_none(), "{repeated}");
        Ok(())
    }

    fn measured_log(root: &Path, reservation: &str, kind: &str) -> Result<Value, Box<dyn Error>> {
        let output = drift_with_git_environment(
            root,
            &["--full", "--reservation", reservation],
            TRACING_GIT_WRAPPER,
            &LIMITS,
        )
        .output;
        log_entry(root, kind, "Requested", &output)
    }

    pub(super) fn last_call(root: &Path) -> Result<Value, Box<dyn Error>> {
        let common = git_stdout(root, &["rev-parse", "--git-common-dir"]);
        let path = root
            .join(common.trim())
            .join("cargo-berth/slow-calls.jsonl");
        let text = fs::read_to_string(path)?;
        Ok(serde_json::from_str(
            text.lines().last().ok_or("missing call")?,
        )?)
    }

    fn log_entry(
        root: &Path,
        kind: &str,
        reason: &str,
        output: &Output,
    ) -> Result<Value, Box<dyn Error>> {
        let line = last_call(root)?;
        let logs = line["git_logs"].as_array().ok_or("missing logs")?;
        let mut matching = logs.iter().filter(|log| log["kind"] == kind);
        let entry = matching.next();
        if kind == "ReservationRemoval" {
            assert!(matching.next().is_none(), "{line}");
        }
        assert!(entry.is_some(), "{line} {output:?}");
        let entry = entry.ok_or("missing log")?;
        assert_eq!(entry["reason"], reason);
        let total = line["git_ms"].as_u64().ok_or("Git time")?;
        assert!(entry["ms"].as_u64().ok_or("log time")? <= total);
        for field in ["checkout", "question"] {
            let mark = entry[field].as_str().ok_or("missing mark")?;
            assert_eq!(mark.len(), 12);
            assert!(mark.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
        Ok(entry.clone())
    }

    #[test]
    fn a_failed_holder_log_has_no_commit_count() -> Result<(), Box<dyn Error>> {
        let fixture = CommittedIncursionFixture::new();
        let failed = drift_with_git_environment(
            &fixture.subject_root,
            &["--full", "--reservation", &fixture.subject_id],
            FAILED_ATTRIBUTION,
            &LIMITS,
        );
        let entry = log_entry(
            &fixture.subject_root,
            "HolderIncursions",
            "Requested",
            &failed.output,
        )?;
        assert_eq!(entry["history"], "Simplified");
        assert_eq!(entry.get("commits"), Some(&Value::Null));
        Ok(())
    }

    #[test]
    fn records_unit_writes_after_a_target_advance() -> Result<(), Box<dyn Error>> {
        let repo = IntegrationRepository::new(BERTH_EXECUTABLE);
        let lane = repo.lane("measured-lane", "integration");
        let claim = json(&repo.claim(&lane, "file:own.txt", SECOND_RUN, None));
        let id = claim["payload"]["data"]["reservation_id"]
            .as_str()
            .ok_or("claim")?;
        commit_entering_path(&repo.integration, "received.txt", "work\n");
        repo.git_without_hooks(&lane, &["merge", "--ff-only", "integration"]);
        let log = measured_log(&lane, id, "UnitWrites")?;
        assert_eq!(log["paths"], 1);
        assert_eq!(log["commits"], 1);
        assert_eq!(log["history"], "Simplified");
        Ok(())
    }

    #[test]
    fn records_the_log_for_a_holder_incursion() -> Result<(), Box<dyn Error>> {
        let fixture = CommittedIncursionFixture::new();
        let log = measured_log(
            &fixture.subject_root,
            &fixture.subject_id,
            "HolderIncursions",
        )?;
        assert_eq!(log["paths"], 1);
        assert_eq!(log["commits"], 1);
        assert_eq!(log["history"], "Simplified");
        Ok(())
    }

    #[test]
    fn a_cheap_removal_records_changed_files() -> Result<(), Box<dyn Error>> {
        let work = DriftAddedFiles::new(&["design.md"]);
        work.restore("design.md");
        let cheap = drift_with_git_environment(
            work.root(),
            &["--reservation", &work.reservation_id],
            TRACING_GIT_WRAPPER,
            &LIMITS,
        );
        let log = log_entry(
            work.root(),
            "ReservationRemoval",
            "ChangedFiles",
            &cheap.output,
        )?;
        assert_eq!(log["paths"], 1);
        assert_eq!(log["history"], "AllParents");
        Ok(())
    }

    #[test]
    fn recording_a_removal_log_preserves_the_drift_answer() -> Result<(), Box<dyn Error>> {
        let work = DriftAddedFiles::new(&["design.md"]);
        let root = work.root();
        // Both checks keep the file because the two commits changed it and restored it.
        commit_path_without_hooks(root, "design.md", "committed work\n");
        commit_path_without_hooks(root, "design.md", "original\n");
        let run = |limits: &[(&str, &str)]| {
            let mut command = berth_command(BERTH_EXECUTABLE);
            for (name, _) in LIMITS {
                command.env_remove(name);
            }
            for &(name, value) in limits {
                command.env(name, value);
            }
            command
                .current_dir(root)
                .args([
                    "drift",
                    "--full",
                    "--reservation",
                    &work.reservation_id,
                    "--json",
                ])
                .env_remove(BYPASS_ENVIRONMENT)
                .env_remove(RUN_ENVIRONMENT)
                .output()
        };
        let measured = run(&LIMITS)?;
        assert_success(&measured);
        log_entry(root, "ReservationRemoval", "Requested", &measured)?;
        let record = root.join(".git/cargo-berth/slow-calls.jsonl");
        let before = fs::read(&record)?;
        let plain = run(&[])?;
        assert_eq!(fs::read(record)?, before);
        assert_eq!(plain.status.code(), measured.status.code());
        assert_eq!(plain.stdout, measured.stdout);
        assert_eq!(work.removals().len(), 0);
        Ok(())
    }

    #[test]
    fn records_one_removal_log_for_two_restored_files() -> Result<(), Box<dyn Error>> {
        let work = DriftAddedFiles::new(&["design.md", "other.md"]);
        work.restore("design.md");
        work.restore("other.md");
        let log = measured_log(work.root(), &work.reservation_id, "ReservationRemoval")?;
        assert_eq!(log["paths"], 2);
        assert_eq!(log["history"], "AllParents");
        assert_eq!(log.get("commits"), Some(&Value::Null));
        Ok(())
    }
}
