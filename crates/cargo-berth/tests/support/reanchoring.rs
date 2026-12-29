//! Real-hook fixtures for checkpoint interval rewrites and durable marker recovery.

use std::fs;
use std::io::Error as IoError;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

use serde_json::Value;
use tempfile::TempDir;
use tempfile::tempdir;

use super::BERTH_EXECUTABLE;
use super::GIT;
use super::JOURNAL_PATH;
use super::RETENTION_REF_PREFIX;
use super::THIRD_RUN;
use super::age_claims;
use super::gate_mode;
use super::git_command;
use super::json_output;
use super::loose_refs;
use super::reanchoring_templates;
use super::reanchoring_templates::ABORTABLE_CHECKPOINT;
use super::reanchoring_templates::ACCEPTED_FILE_CHANGED_AFTER_CHECKPOINT;
use super::reanchoring_templates::ACCEPTED_FILE_COMMIT_SKIPPED;
use super::reanchoring_templates::ACCEPTED_FILE_RESOLVED_AFTER_SKIP;
use super::reanchoring_templates::ACTIVE_BEFORE_OTHER_REBASE;
use super::reanchoring_templates::APPLY_CONFLICTED_CHECKPOINT;
use super::reanchoring_templates::APPLY_SIDE_BRANCH_CHECKPOINT;
use super::reanchoring_templates::APPLY_UNINTERRUPTED_CHECKPOINT;
use super::reanchoring_templates::CHECKPOINT_ABOVE_LATER_COMMIT;
use super::reanchoring_templates::CHECKPOINT_AMENDED_WITH_UNHOLDABLE_FILE;
use super::reanchoring_templates::CHECKPOINT_AMENDED_WITH_UNRESERVED_FILE;
use super::reanchoring_templates::CHECKPOINT_BEFORE_OTHER_REBASE;
use super::reanchoring_templates::CONFLICTING_TWO_HUNK_CHECKPOINT;
use super::reanchoring_templates::CONTINUED_SPLIT_RETENTION;
use super::reanchoring_templates::CONTINUED_SPLIT_SIBLING;
use super::reanchoring_templates::CONTINUED_SPLIT_SWITCHED;
use super::reanchoring_templates::CheckpointPlacement;
use super::reanchoring_templates::DRAINED_SPLIT_RETENTION_CHECKPOINT;
use super::reanchoring_templates::DRAINED_SPLIT_SIBLING_CHECKPOINT;
use super::reanchoring_templates::DRAINED_SPLIT_SWITCHED_CHECKPOINT;
use super::reanchoring_templates::DrainedSplitCheckpointState;
use super::reanchoring_templates::LOWER_FIRST_SPLIT;
use super::reanchoring_templates::ONE_HUNK_CHECKPOINT;
use super::reanchoring_templates::RECONCILED_INTERACTIVE_CHECKPOINT_SPLIT;
use super::reanchoring_templates::RECONCILED_SOFT_ACTIVE_SPLIT;
use super::reanchoring_templates::RECONCILED_SOFT_CHECKPOINT_SPLIT;
use super::reanchoring_templates::RewriteRepository;
use super::reanchoring_templates::SPLIT_LOWER_CHECKPOINT_ACTIVE_RETENTION;
use super::reanchoring_templates::SPLIT_LOWER_CHECKPOINT_SWITCHED_CHECKOUT;
use super::reanchoring_templates::SPLIT_LOWER_CHECKPOINT_UPDATED_SIBLING;
use super::reanchoring_templates::SPLIT_OUTSTANDING_PHASE;
use super::reanchoring_templates::SplitLowerCheckpointState;
use super::reanchoring_templates::SplitRefChange;
use super::reanchoring_templates::SplitReservationStage;
use super::reanchoring_templates::SplitWorkflow;
use super::reanchoring_templates::StackedBranchWriteOrder;
use super::reanchoring_templates::TWO_CHECKPOINTS_WITH_PENDING_AMENDS;
use super::reanchoring_templates::TWO_REBASE_HISTORY;
use super::reanchoring_templates::TwoRebaseHistoryState;
use super::reanchoring_templates::UNHOLDABLE_REWRITE_BESIDE_OTHER_CHECKPOINT;
use super::reanchoring_templates::UNRESERVED_REBASE_PREFIX;
use super::reanchoring_templates::UPPER_FIRST_SPLIT;
use super::run_berth;
use super::split_rebase;
use crate::fixtures;
use crate::fixtures::AmbientHarnessSession;
use crate::fixtures::DirectorySnapshot;
use crate::fixtures::FixtureCommand as Command;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::PENDING_PREFIX;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::berth_command;
use crate::git::CommandDeadlineExt as _;

/// A linked holder whose managed hooks consult a different policy checkout.
struct RewriteFixture {
    repository: TempDir,
    worktrees:  TempDir,
    checkout:   RewriteRepository,
}

impl std::ops::Deref for RewriteFixture {
    type Target = RewriteRepository;

    fn deref(&self) -> &Self::Target { &self.checkout }
}

impl RewriteFixture {
    fn from_repository(repository: TempDir) -> Self {
        let checkout = RewriteRepository::at_root(repository.path());
        Self {
            repository,
            worktrees: fixtures::fixture_tempdir("rewrite-worktrees-"),
            checkout,
        }
    }

    /// The recorded `ONE_HUNK_CHECKPOINT` and the id of its outstanding reservation.
    fn one_hunk_checkpoint() -> (Self, String) {
        let (fixture, state) = Self::released_phase(ONE_HUNK_CHECKPOINT);
        (fixture, state.id)
    }

    /// Copy `template`. Return its outstanding reservation and the tip of the release.
    fn released_phase(template: LedgerTemplate) -> (Self, reanchoring_templates::SplitPhaseState) {
        let fixture = Self::from_repository(template.instantiate());
        let state = reanchoring_templates::read_state(fixture.root());
        (fixture, state)
    }

    fn root(&self) -> &Path { self.repository.path() }

    /// Keep the real committed hook's marker by making journal writes fail during amend.
    fn deferred_amend(&self, first: &str, later: &str) -> PathBuf {
        let old_tip = self.head();
        self.amend_without_journal(first, later);
        let markers = fixtures::pending_markers(self.root());
        assert_eq!(
            markers.len(),
            1,
            "the committed hook must durably capture the rewrite: {markers:?}"
        );
        let marker: Value =
            serde_json::from_slice(&fs::read(&markers[0]).expect("captured marker should read"))
                .expect("captured marker should decode");
        assert_eq!(marker["kind"], "branch_rewrite");
        assert_eq!(
            marker["worktree_administrative_directory"],
            GIT.stdout(&self.holder, ["rev-parse", "--absolute-git-dir"])
        );
        assert_eq!(
            marker["pairs"],
            serde_json::json!([{"old": old_tip, "new": self.head()}])
        );
        markers[0].clone()
    }

    /// Add a worktree of `main` that has no reservation.
    fn add_third_worktree(&self) -> PathBuf {
        let third = self.worktrees.path().join("third");
        GIT.add_worktree_without_hooks(self.root(), &third, "third", "main");
        third
    }

    /// Amend the checkpoint while the hooks cannot write to the journal.
    fn amend_without_journal(&self, first: &str, later: &str) {
        fs::write(
            self.holder.join("phase.txt"),
            reanchoring_templates::contents(first, later),
        )
        .expect("amend source should write");
        self.rewrite_without_journal(
            &self.holder,
            &[
                "commit",
                "--amend",
                "--quiet",
                "-m",
                "deferred rewritten checkpoint",
                "--only",
                "--",
                "phase.txt",
            ],
        );
    }

    /// Run the rewrite in `worktree` while the hooks cannot write to the journal.
    fn rewrite_without_journal(&self, worktree: &Path, arguments: &[&str]) {
        let journal = self.root().join(JOURNAL_PATH);
        let permissions = reanchoring_templates::make_read_only(&journal);
        let rewritten = GIT.output(worktree, arguments);
        fs::set_permissions(&journal, permissions).expect("journal permissions should restore");
        assert!(
            rewritten.status.success(),
            "committed hook must not undo the rewrite: {}",
            String::from_utf8_lossy(&rewritten.stderr)
        );
    }
}

/// Ordinary reconciliation can finish before integration or be overtaken by its hooks.
#[derive(Clone, Copy)]
enum ReconciliationTiming {
    BeforeFastForward,
    DuringIntegration,
}

pub(super) fn checkpoint_ranges_survive_two_rebases_reconciled_before_fast_forward() {
    checkpoint_ranges_with_reconciliation(ReconciliationTiming::BeforeFastForward);
}

pub(super) fn checkpoint_ranges_survive_two_rebases_reconciled_during_integration() {
    checkpoint_ranges_with_reconciliation(ReconciliationTiming::DuringIntegration);
}

fn checkpoint_ranges_with_reconciliation(timing: ReconciliationTiming) {
    let fixture = RewriteFixture::from_repository(TWO_REBASE_HISTORY.instantiate());
    let history: TwoRebaseHistoryState = reanchoring_templates::read_state(fixture.root());
    let fixture = &fixture;
    let (first, second) = (history.first.as_str(), history.second.as_str());
    let (earlier_tip, final_tip) = (history.earlier_tip.as_str(), history.final_tip.as_str());
    if matches!(timing, ReconciliationTiming::BeforeFastForward) {
        reanchoring_templates::drain_markers(
            fixture,
            &[first, second],
            CheckpointPlacement::BesideTrunk,
        );
        reanchoring_templates::assert_latest_anchors(fixture, first, earlier_tip);
        reanchoring_templates::assert_latest_anchors(fixture, second, final_tip);
    }
    // The prepared gate and drift hooks may already consume some markers or settle
    // subjects. Every board pass must settle each accepted subject already on trunk.
    GIT.run(fixture.root(), ["merge", "--quiet", "--ff-only", "holder"]);
    reanchoring_templates::drain_markers(fixture, &[first, second], CheckpointPlacement::OnTrunk);
    assert_final_checkpoint(fixture, first, earlier_tip, final_tip);
    assert_final_checkpoint(fixture, second, final_tip, final_tip);
    // Detaching moves only HEAD, which the hooks never pass to cargo-berth.
    GIT.run(
        &fixture.holder,
        [
            "-c",
            "core.hooksPath=/dev/null",
            "switch",
            "--quiet",
            "--detach",
        ],
    );
    GIT.run(fixture.root(), ["branch", "-D", "holder"]);
    let settled = reanchoring_templates::board(fixture.root());
    for id in [first, second] {
        assert_eq!(
            reanchoring_templates::snapshot(&settled, id)["lifecycle"]["stage"],
            "released",
            "{settled}"
        );
        assert_eq!(
            fixtures::read_journal(fixture.root())
                .iter()
                .filter(|event| event["op"] == "release" && event["reservation_id"] == id)
                .count(),
            1
        );
    }
    assert_eq!(
        settled["payload"]["data"]["alerts"]["entries"],
        serde_json::json!([])
    );
    let journal = fs::read(fixture.root().join(JOURNAL_PATH)).expect("settled journal should read");
    reanchoring_templates::board(fixture.root());
    assert_eq!(
        fs::read(fixture.root().join(JOURNAL_PATH)).expect("repeated journal should read"),
        journal
    );
}

/// Missing apply onto still captures and reanchors exactly the outstanding phase.
pub(super) fn uninterrupted_apply_rebase_reanchors_only_the_checkpoint_commit() {
    apply_rebase_reanchors_checkpoint(ApplyRebaseProgress::Uninterrupted);
}

/// A conflict writes apply onto and preserves the same outstanding phase interval.
pub(super) fn conflicted_apply_rebase_reanchors_only_the_checkpoint_commit() {
    apply_rebase_reanchors_checkpoint(ApplyRebaseProgress::Conflicted);
}

/// The amend has no conflict, so the user removed the change of the accepted file.
pub(super) fn an_amend_that_drops_an_accepted_file_keeps_the_protected_checkpoint() {
    let fixture = RewriteFixture::from_repository(APPLY_CONFLICTED_CHECKPOINT.instantiate());
    let reanchoring_templates::ApplyCheckpointState { id, old_tip, .. } =
        reanchoring_templates::read_state(fixture.root());
    GIT.run(&fixture.holder, ["rm", "--quiet", "unreserved.txt"]);
    GIT.run(
        &fixture.holder,
        ["commit", "--amend", "--quiet", "-m", "holder phase"],
    );
    assert_ne!(fixture.head(), old_tip);

    reanchoring_templates::board(fixture.root());
    assert_eq!(retained_tip(&fixture, &id), old_tip);
    assert_release_names_the_accepted_file(&fixture, &id);
}

/// The amend adds a file that the reservation does not hold. A landing without this file does not
/// end the reservation, and the saved commit keeps the file after the user deletes the branch.
pub(super) fn an_amend_that_adds_an_unreserved_file_protects_it_until_it_lands() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(CHECKPOINT_AMENDED_WITH_UNRESERVED_FILE);
    assert_ne!(fixture.head(), old_tip);
    reanchoring_templates::board(fixture.root());
    assert_eq!(retained_tip(&fixture, &id), fixture.head());
    let release = run_berth(&fixture.holder, &["release", &id, "--json"]);
    fixtures::assert_reservation_open(&release);

    land_files(fixture.root(), &[("holder", "phase.txt")]);
    GIT.run_without_hooks(&fixture.holder, ["switch", "--quiet", "--detach", "main"]);
    let settled = reanchoring_templates::board(fixture.root());
    assert_eq!(
        reanchoring_templates::snapshot(&settled, &id)["lifecycle"]["stage"],
        "outstanding",
        "{settled}"
    );
    GIT.run_without_hooks(fixture.root(), ["branch", "--quiet", "-D", "holder"]);
    let saved_file = format!("{RETENTION_REF_PREFIX}{id}:new.txt");
    assert_eq!(
        GIT.stdout(fixture.root(), ["show", &saved_file]).trim(),
        "work without a reservation"
    );
    let release = run_berth(&fixture.holder, &["release", &id, "--json"]);
    fixtures::assert_reservation_open(&release);
    let response = json_output(&release);
    assert!(
        response["message"]
            .as_str()
            .is_some_and(|message| message.contains("new.txt")),
        "{response}"
    );
}

/// The rebase puts a later commit below the released commit. A landing of only the reserved file
/// does not end the reservation. A later landing of the other file ends it.
pub(super) fn a_rebase_that_puts_a_later_commit_first_protects_its_unreserved_file() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, .. }) =
        RewriteFixture::released_phase(CHECKPOINT_ABOVE_LATER_COMMIT);
    reanchoring_templates::board(fixture.root());
    assert_eq!(retained_tip(&fixture, &id), fixture.head());

    for (file, ends) in [("phase.txt", false), ("new.txt", true)] {
        GIT.run_without_hooks(
            fixture.root(),
            ["checkout", "--quiet", "holder", "--", file],
        );
        GIT.run_without_hooks(fixture.root(), ["commit", "--quiet", "-m", file]);
        GIT.run_without_hooks(&fixture.holder, ["switch", "--quiet", "--detach", "main"]);
        let release = run_berth(&fixture.holder, &["release", &id, "--json"]);
        if ends {
            assert!(
                release.status.success(),
                "{file}: {}",
                json_output(&release)
            );
        } else {
            fixtures::assert_reservation_open(&release);
        }
        let ended = fixtures::read_journal(fixture.root())
            .iter()
            .any(|event| event["op"] == "release" && event["reservation_id"] == id);
        assert_eq!(ended, ends, "{file}");
    }
}

/// The start of the latest checkpoint in the journal.
fn latest_phase_start(fixture: &RewriteFixture, id: &str) -> Value {
    fixtures::read_journal(fixture.root())
        .iter()
        .rev()
        .find(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
        .expect("the checkpoint should move")["snapshot"]["phase_start_head"]
        .clone()
}

/// A reservation cannot hold a name with a backslash, so the checkpoint cannot accept the file.
pub(super) fn a_release_names_the_file_that_stops_the_move_to_an_amended_commit() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(CHECKPOINT_AMENDED_WITH_UNHOLDABLE_FILE);
    assert_ne!(fixture.head(), old_tip);

    reanchoring_templates::board(fixture.root());
    assert_eq!(retained_tip(&fixture, &id), old_tip);
    let release = run_berth(&fixture.holder, &["release", &id, "--json"]);
    fixtures::assert_reservation_open(&release);
    assert_eq!(retained_tip(&fixture, &id), old_tip);
    let response = json_output(&release);
    let message = response["message"].as_str().expect("release message");
    let cause = format!("did not move reservation {id} to its rewritten commits");
    let way_out = format!("cargo-berth release {id} --keep-work --why <why>");
    let kept = format!("refs/cargo-berth/heads/{id}/{}.", fixture.head());
    let rename = format!(
        "First run `git branch <name> HEAD`, because a rewrite can remove the last ref of a commit. Then put your commits directly on {old_tip} with a different name for the file."
    );
    for fact in [
        cause.as_str(),
        r#""bad\\name.txt""#,
        &rename,
        &way_out,
        &kept,
    ] {
        assert!(message.contains(fact), "{fact} is not in: {message}");
    }
}

/// The target lacks both the reserved file and the accepted file.
pub(super) fn a_waiting_rewrite_names_the_accepted_file_without_other_commands() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, .. }) =
        RewriteFixture::released_phase(CHECKPOINT_AMENDED_WITH_UNRESERVED_FILE);
    defer_two_amends(&fixture);
    let response = assert_only_rewrite_step(&fixture, &id);
    let data = &response["payload"]["data"];
    assert_eq!(data["status"], "outstanding", "{response}");
    assert_eq!(
        data["pending_paths"],
        serde_json::json!(["new.txt", "phase.txt"]),
        "{response}"
    );
    let message = response["message"].as_str().expect("release message");
    assert!(
        message.contains("Pending paths: new.txt, phase.txt."),
        "{message}"
    );
    assert!(
        message.contains(&format!(
            "does not have these files of reservation {id}: new.txt."
        )),
        "{message}"
    );
}

/// Both amends keep the protected hunk. The first release applies only the first amend.
/// The target has the second amend, which changes the later hunk again.
pub(super) fn a_waiting_rewrite_after_a_merge_names_only_the_repeated_release() {
    let (fixture, id) = RewriteFixture::one_hunk_checkpoint();
    fixture.amend_without_journal("one", "later");
    fixture.amend_without_journal("one", "last");
    GIT.run_without_hooks(fixture.root(), ["merge", "--quiet", "--ff-only", "holder"]);
    let response = assert_only_rewrite_step(&fixture, &id);
    let data = &response["payload"]["data"];
    assert_eq!(data["status"], "evidence_revalidated", "{response}");
    assert_eq!(data["evidence"]["status"], "not_integrated", "{response}");
    assert_eq!(
        data["pending_paths"],
        serde_json::json!(["phase.txt"]),
        "{response}"
    );
    let message = response["message"].as_str().expect("release message");
    assert!(
        message.contains(&format!("Unproved files of reservation {id}: phase.txt.")),
        "{message}"
    );
    assert!(message.contains("remains outstanding"), "{message}");
    assert!(
        message.contains("is absent from refs/heads/main"),
        "{message}"
    );
}

#[track_caller]
fn assert_only_rewrite_step(fixture: &RewriteFixture, id: &str) -> Value {
    let release = run_berth(&fixture.holder, &["release", id, "--json"]);
    fixtures::assert_reservation_open(&release);
    let response = json_output(&release);
    let message = response["message"].as_str().expect("release message");
    let step = format!("To move it, run `cargo-berth release {id}` again.");
    assert!(message.contains(&step), "{message}");
    assert!(message.contains("phase.txt"), "{message}");
    for extra in [
        "cargo-berth integrate",
        "--integrated-as",
        "--abandon",
        "When the files are there",
        "Merge the work into",
    ] {
        assert!(!message.contains(extra), "{message}");
    }
    response
}

fn defer_two_amends(fixture: &RewriteFixture) {
    let journal = fixture.root().join(JOURNAL_PATH);
    let permissions = reanchoring_templates::make_read_only(&journal);
    for message in ["first amend", "second amend"] {
        GIT.run(
            &fixture.holder,
            ["commit", "--amend", "--quiet", "-m", message],
        );
    }
    fs::set_permissions(&journal, permissions).expect("journal permissions should restore");
}

/// The first release handles one of two amends. It asks only for another release.
/// The second release moves the checkpoint to HEAD and then names the merge.
pub(super) fn a_release_between_two_rewrites_asks_for_the_same_command_again() {
    let (fixture, id) = RewriteFixture::one_hunk_checkpoint();
    defer_two_amends(&fixture);

    let next_step = format!(
        "did not move reservation {id} to its rewritten commits. To move it, run `cargo-berth release {id}` again."
    );
    let way_out = format!("cargo-berth release {id} --keep-work --why <why>");
    for waits in [true, false] {
        let release = run_berth(&fixture.holder, &["release", &id, "--json"]);
        fixtures::assert_reservation_open(&release);
        let response = json_output(&release);
        let message = response["message"].as_str().expect("release message");
        assert_eq!(message.contains(&next_step), waits, "{message}");
        assert_eq!(message.contains(&way_out), waits, "{message}");
        assert_eq!(message.contains("Merge the work into"), !waits, "{message}");
        assert!(!message.contains("put them directly on"), "{message}");
        let protected_tip = retained_tip(&fixture, &id);
        let repeated = format!("with the same protected tip {protected_tip}, Git cannot compare");
        assert_eq!(message.contains(&repeated), waits, "{message}");
        assert_ne!(protected_tip == fixture.head(), waits);
    }
}

/// The amend added a file with a name that no reservation can hold. The target has only the
/// reserved file, and no branch has the new commit. The release ends the reservation, and a ref and
/// a message name the new commit. The result is the same without an earlier command after the
/// amend.
pub(super) fn a_release_keeps_an_amended_commit_that_it_cannot_judge() {
    let run_no_command: fn(&Path) = |_| {};
    let run_board: fn(&Path) = |root| {
        reanchoring_templates::board(root);
    };
    for earlier_command in [run_no_command, run_board] {
        let (fixture, reanchoring_templates::SplitPhaseState { id, .. }) =
            RewriteFixture::released_phase(CHECKPOINT_AMENDED_WITH_UNHOLDABLE_FILE);
        let amended = fixture.head();
        earlier_command(fixture.root());
        land_files(fixture.root(), &[("holder", "phase.txt")]);
        GIT.run_without_hooks(&fixture.holder, ["switch", "--quiet", "--detach", "main"]);
        GIT.run_without_hooks(fixture.root(), ["branch", "--quiet", "-D", "holder"]);

        let release = run_berth(&fixture.holder, &["release", &id, "--json"]);
        let response = json_output(&release);
        assert!(release.status.success(), "{response}");
        assert_kept_commit(fixture.root(), &id, &amended);
        let message = response["message"].as_str().expect("release message");
        for fact in [
            r#""bad\\name.txt""#,
            &format!("no proof of commit {amended}"),
            &format!("refs/cargo-berth/kept-work/{id}/{amended}"),
        ] {
            assert!(message.contains(fact), "{fact} is not in: {message}");
        }
    }
}

#[track_caller]
fn assert_kept_commit(root: &Path, id: &str, commit: &str) {
    let kept = GIT.stdout(
        root,
        [
            "for-each-ref",
            "--format=%(objectname)",
            &format!("refs/cargo-berth/kept-work/{id}/{commit}"),
        ],
    );
    assert_eq!(kept, commit);
}

/// The reservation can be open or ended, so the ref can be a recorded HEAD or a kept commit.
#[track_caller]
fn assert_ref_holds_commit(root: &Path, id: &str, commit: &str) {
    let references = GIT.stdout(
        root,
        [
            "for-each-ref",
            "--format=%(objectname)",
            &format!("refs/cargo-berth/*/{id}/{commit}"),
        ],
    );
    assert_eq!(references, commit);
}

fn has_ended(root: &Path, id: &str) -> bool {
    fixtures::read_journal(root)
        .iter()
        .any(|event| event["op"] == "release" && event["reservation_id"] == id)
}

fn commit_reference(id: &str, commit: &str) -> String {
    format!("refs/cargo-berth/heads/{id}/{commit}")
}

/// Remove the ref of this commit. An earlier hook or command can already give it.
fn remove_commit_ref(root: &Path, id: &str, commit: &str) {
    GIT.run_without_hooks(root, ["update-ref", "-d", &commit_reference(id, commit)]);
}

/// Claim `third.txt` in this worktree, and return the reservation.
#[track_caller]
fn claim_third_file(worktree: &Path) -> String { claim(worktree, "file:third.txt", THIRD_RUN) }

/// Make this claim, and return the reservation.
#[track_caller]
fn claim(worktree: &Path, scope: &str, run: &str) -> String {
    let claimed = reanchoring_templates::claim(worktree, scope, run);
    assert!(claimed.status.success(), "{}", json_output(&claimed));
    reanchoring_templates::reservation_id(&claimed)
}

/// An amend that cannot move. No `cargo-berth` ref holds the new commit.
struct UnprotectedAmend {
    fixture: RewriteFixture,
    id:      String,
    amended: String,
}

impl UnprotectedAmend {
    fn with_landed_old_commits() -> Self {
        let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
            RewriteFixture::released_phase(CHECKPOINT_AMENDED_WITH_UNHOLDABLE_FILE);
        Self::land(fixture, id, &old_tip)
    }

    fn new(fixture: RewriteFixture, id: String) -> Self {
        let amended = fixture.head();
        let amend = Self {
            fixture,
            id,
            amended,
        };
        remove_commit_ref(amend.fixture.root(), &amend.id, &amend.amended);
        amend
    }

    fn land(fixture: RewriteFixture, id: String, old_tip: &str) -> Self {
        let amend = Self::new(fixture, id);
        let root = amend.fixture.root();
        let holder = &amend.fixture.holder;
        GIT.run_without_hooks(root, ["merge", "--quiet", "--ff-only", old_tip]);
        GIT.run_without_hooks(holder, ["switch", "--quiet", "--detach", "main"]);
        GIT.run_without_hooks(root, ["branch", "--quiet", "-D", "holder"]);
        amend
    }

    fn reference(&self) -> String { commit_reference(&self.id, &self.amended) }

    /// Make Git refuse the ref of the new commit until the test removes the returned lock.
    fn lock_reference(&self) -> PathBuf {
        fixtures::lock_reference(self.fixture.root(), &self.reference())
    }

    /// Add a commit to `main` with the hooks. The commit also has the parents `merged`.
    fn propose(&self, merged: &[&str]) -> (String, Output) {
        let root = self.fixture.root();
        let previous = GIT.stdout(root, ["rev-parse", "main"]);
        let mut arguments = vec!["commit-tree", "main^{tree}", "-m", "later", "-p", "main"];
        arguments.extend(merged.iter().flat_map(|parent| ["-p", *parent]));
        let later = GIT.stdout(root, arguments);
        // Without the previous commit, the committed hook sees no move, and the audit does not run.
        let updated = GIT.output(root, ["update-ref", "refs/heads/main", &later, &previous]);
        (later, updated)
    }

    /// Make the update of [`Self::propose`], and return what the hooks print.
    #[track_caller]
    fn update_main(&self, merged: &[&str]) -> String {
        let (later, updated) = self.propose(merged);
        let printed = String::from_utf8_lossy(&updated.stderr).into_owned();
        assert!(updated.status.success(), "{printed}");
        assert_eq!(
            GIT.stdout(self.fixture.root(), ["rev-parse", "main"]),
            later
        );
        printed
    }

    fn has_ended(&self) -> bool { has_ended(self.fixture.root(), &self.id) }

    #[track_caller]
    fn assert_names_the_lock(&self, response: &Value) {
        let message = response["message"].as_str().expect("response message");
        self.assert_text_names_the_lock(message);
    }

    /// The text has the reservation, the lock of its ref and the steps that remove the lock.
    #[track_caller]
    fn assert_text_names_the_lock(&self, text: &str) {
        for fact in [
            "Make sure that no Git process runs in this repository. Then remove ",
            &format!("Reservation {} stays open", self.id),
            &format!("{}.lock", self.reference()),
        ] {
            assert!(text.contains(fact), "{fact} is not in: {text}");
        }
    }

    #[track_caller]
    fn assert_ended_with_a_kept_commit(&self) {
        assert!(self.has_ended());
        assert_kept_commit(self.fixture.root(), &self.id, &self.amended);
    }
}

/// A lock stops the ref of the new commit. A board names the lock and succeeds, and no command ends
/// the reservation. After the lock goes, the next board ends it and keeps the commit.
pub(super) fn a_reservation_stays_open_until_a_ref_holds_its_amended_commit() {
    let amend = UnprotectedAmend::with_landed_old_commits();
    let root = amend.fixture.root();
    let holder = &amend.fixture.holder;
    let lock = amend.lock_reference();
    amend.assert_names_the_lock(&json_output(&run_berth(root, &["board", "--json"])));
    assert!(!amend.has_ended());
    let landed = GIT.stdout(root, ["rev-parse", "main"]);
    for arguments in [
        ["release", &amend.id, "--json"].as_slice(),
        &[
            "release",
            &amend.id,
            "--abandon",
            "--why",
            "the work is not necessary",
            "--json",
        ],
        &[
            "resolve",
            &amend.id,
            "--abandon",
            "--why",
            "the work is not necessary",
            "--json",
        ],
        &["resolve", &amend.id, "--integrated-as", &landed, "--json"],
    ] {
        let stopped = run_berth(holder, arguments);
        let response = json_output(&stopped);
        assert!(!stopped.status.success(), "{response}");
        amend.assert_names_the_lock(&response);
        assert!(!amend.has_ended());
    }

    fs::remove_file(lock).expect("fixture removes its own lock");
    reanchoring_templates::board(root);
    amend.assert_ended_with_a_kept_commit();
}

/// A checkpoint of another reservation that stays open beside a refused ref, and a third worktree.
struct CheckpointBesideRefusedRef {
    amend:     UnprotectedAmend,
    other_id:  String,
    other_tip: String,
    third:     PathBuf,
}

/// Land the old commits of the amend, lock the ref of its new commit, and add a third worktree. The
/// other checkpoint stays open.
fn checkpoint_beside_a_refused_ref() -> CheckpointBesideRefusedRef {
    let fixture =
        RewriteFixture::from_repository(UNHOLDABLE_REWRITE_BESIDE_OTHER_CHECKPOINT.instantiate());
    let reanchoring_templates::OtherReservationState {
        id,
        other_id,
        other_tip,
        old_tip,
        ..
    } = reanchoring_templates::read_state(fixture.root());
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    let third = amend.fixture.add_third_worktree();
    amend.lock_reference();
    CheckpointBesideRefusedRef {
        amend,
        other_id,
        other_tip,
        third,
    }
}

/// The other run can release its reservation and claim again. A third run can claim and check a
/// file.
pub(super) fn a_refused_ref_permits_release_claim_and_check_in_other_worktrees() {
    let CheckpointBesideRefusedRef {
        amend,
        other_id,
        other_tip,
        third,
    } = checkpoint_beside_a_refused_ref();
    let root = amend.fixture.root();
    GIT.run_without_hooks(root, ["merge", "--quiet", "--no-edit", &other_tip]);
    let other = reanchoring_templates::other_reservation_worktree(root);
    let released = run_berth(&other, &["release", &other_id, "--json"]);
    assert!(released.status.success(), "{}", json_output(&released));
    assert!(has_ended(root, &other_id));
    claim(&other, "file:later.txt", SECOND_RUN);
    claim_third_file(&third);
    let checked =
        super::run_berth_with_run(&third, &["check", "file:third.txt", "--json"], THIRD_RUN);
    assert!(checked.status.success(), "{}", json_output(&checked));
    amend.assert_names_the_lock(&reanchoring_templates::board(root));
    assert!(!amend.has_ended());
}

/// The new reservation can follow the other checkpoint in the order, renew and change its target.
pub(super) fn a_refused_ref_permits_order_renew_and_retarget_for_other_reservations() {
    let CheckpointBesideRefusedRef {
        amend,
        other_id,
        third,
        ..
    } = checkpoint_beside_a_refused_ref();
    let root = amend.fixture.root();
    let third_id = claim_third_file(&third);
    order(root, &other_id, &third_id);
    GIT.run_without_hooks(root, ["branch", "integration", "main"]);
    for arguments in [
        ["renew", &third_id, "--json"].as_slice(),
        &["retarget", &third_id, "--target", "integration", "--json"],
    ] {
        let answered = run_berth(&third, arguments);
        assert!(answered.status.success(), "{}", json_output(&answered));
    }
    amend.assert_names_the_lock(&reanchoring_templates::board(root));
    assert!(!amend.has_ended());
}

/// A lock stops the ref of one reservation. The hook lets the edit of a free file continue, and its
/// answer names the lock.
pub(super) fn an_edit_of_a_free_file_continues_beside_a_refused_ref() {
    let amend = UnprotectedAmend::with_landed_old_commits();
    let third = amend.fixture.add_third_worktree();
    amend.lock_reference();
    let payload = serde_json::json!({
        "tool_name": "Edit",
        "cwd": third,
        "session_id": "third-session",
        "tool_input": { "file_path": third.join("third.txt") },
    });

    let edit = fixtures::spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        &third,
        "pre-tool-use",
        &serde_json::to_vec(&payload).expect("payload should serialize"),
        &AmbientHarnessSession::Absent,
    )
    .expect("the edit hook should run");

    assert!(edit.status.success(), "{edit:?}");
    let response = json_output(&edit);
    let answer = &response["hookSpecificOutput"];
    assert_eq!(answer["permissionDecision"], "allow", "{response}");
    let reason = answer["permissionDecisionReason"]
        .as_str()
        .expect("the answer should have a notice");
    amend.assert_text_names_the_lock(reason);
    assert!(!amend.has_ended());
}

/// The reservation is old, and its files are the same as on the target. A pass can also end such a
/// reservation without a proof of its commits. A refused ref stops this end too.
pub(super) fn an_old_unchanged_reservation_stays_open_beside_a_refused_ref() {
    let amend = UnprotectedAmend::with_landed_old_commits();
    let root = amend.fixture.root();
    let lock = amend.lock_reference();
    age_claims(root);
    amend.assert_names_the_lock(&reanchoring_templates::board(root));
    assert!(!amend.has_ended());

    fs::remove_file(lock).expect("fixture removes its own lock");
    reanchoring_templates::board(root);
    amend.assert_ended_with_a_kept_commit();
}

/// The journal has no end and no move of the reservation that a refused ref keeps open. A second
/// board adds nothing to the journal.
pub(super) fn a_refused_ref_puts_no_end_of_its_reservation_in_the_journal() {
    let amend = UnprotectedAmend::with_landed_old_commits();
    let root = amend.fixture.root();
    amend.lock_reference();
    let earlier = fixtures::read_journal(root).len();
    reanchoring_templates::board(root);
    let added = fixtures::read_journal(root).split_off(earlier);
    assert!(
        !added.iter().any(|event| {
            event["reservation_id"] == amend.id
                && (event["op"] == "release" || event["op"] == "resnapshot")
        }),
        "{added:?}"
    );

    let journal = fs::read(root.join(JOURNAL_PATH)).expect("journal should read");
    reanchoring_templates::board(root);
    assert_eq!(
        fs::read(root.join(JOURNAL_PATH)).expect("repeated journal should read"),
        journal
    );
}

/// The amend drops the released change, so the rewrite needs no later read. A refused ref keeps its
/// marker, because the marker names the new commit for the next board.
pub(super) fn a_refused_ref_keeps_the_marker_of_a_refused_rewrite() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(ONE_HUNK_CHECKPOINT);
    let marker = fixture.deferred_amend("base", "later");
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    let lock = amend.lock_reference();
    reanchoring_templates::board(amend.fixture.root());
    assert!(marker.exists());
    assert!(!amend.has_ended());

    fs::remove_file(lock).expect("fixture removes its own lock");
    reanchoring_templates::board(amend.fixture.root());
    assert!(!marker.exists());
    amend.assert_ended_with_a_kept_commit();
}

/// The first amend drops protected work. Its lock must leave the second pass free to compare the
/// other amend.
pub(super) fn a_refused_ref_leaves_the_next_comparison_for_another_rewrite() {
    let fixture = RewriteFixture::from_repository(CHECKPOINT_BEFORE_OTHER_REBASE.instantiate());
    let root = fixture.root();
    let reanchoring_templates::OtherReservationState {
        id,
        old_tip,
        other_id,
        other_tip,
        ..
    } = reanchoring_templates::read_state(root);
    let other = reanchoring_templates::other_reservation_worktree(root);
    fixtures::assert_reservation_open(&run_berth(&other, &["release", &other_id, "--json"]));
    let marker = fixture.deferred_amend("base", "later");
    fixture.rewrite_without_journal(
        &other,
        &["commit", "--amend", "--quiet", "-m", "other amend"],
    );
    let other_commit = GIT.stdout(&other, ["rev-parse", "HEAD"]);
    // The pass reads markers in path order. Put the refused amend first.
    let mut markers = fixtures::pending_markers(root);
    markers.sort();
    let [first, second] = <[PathBuf; 2]>::try_from(markers).expect("two pending amends");
    if marker == second {
        let earlier = fs::read(&first).expect("read the other marker");
        fs::rename(second, &first).expect("move the refused marker first");
        fs::write(marker, earlier).expect("move the other marker second");
    }
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    let root = amend.fixture.root();
    let lock = amend.lock_reference();
    amend.assert_names_the_lock(&reanchoring_templates::board(root));
    assert_eq!(retained_tip(&amend.fixture, &other_id), other_tip);
    amend.assert_names_the_lock(&reanchoring_templates::board(root));
    assert_eq!(retained_tip(&amend.fixture, &other_id), other_commit);
    assert!(!amend.has_ended());
    assert!(first.exists());

    fs::remove_file(lock).expect("remove the ref lock");
    reanchoring_templates::board(root);
    amend.assert_ended_with_a_kept_commit();
    assert!(!first.exists());
}

/// Both pairs name the same old commit. The last pair names the lower half of the split.
pub(super) fn a_refused_ref_keeps_the_split_tip_above_the_last_pair() {
    let fixture = RewriteFixture::from_repository(
        reanchoring_templates::first_split(
            SplitWorkflow::SoftReset,
            SplitReservationStage::Outstanding,
        )
        .instantiate(),
    );
    let reanchoring_templates::CompletedSplitState {
        id,
        old_tip,
        first_split_tip,
        split_tip,
        ..
    } = reanchoring_templates::read_state(fixture.root());
    // Replace the second hunk so the target has no proof for the split tip.
    let holder = &fixture.holder;
    fs::write(
        holder.join("phase.txt"),
        reanchoring_templates::contents("one", "later"),
    )
    .expect("write the replacement hunk");
    GIT.run_without_hooks(
        holder,
        [
            "commit",
            "--amend",
            "--quiet",
            "--no-edit",
            "--only",
            "--",
            "phase.txt",
        ],
    );
    let [path] = <[PathBuf; 1]>::try_from(fixtures::pending_markers(fixture.root()))
        .expect("one split marker");
    let contents = fs::read_to_string(&path)
        .expect("read the split marker")
        .replace(&split_tip, &fixture.head());
    let mut marker: Value = serde_json::from_str(&contents).expect("decode the split marker");
    // The test adds the second pair. No Git hook writes it.
    marker["pairs"]
        .as_array_mut()
        .expect("split pairs")
        .push(serde_json::json!({"old": old_tip, "new": first_split_tip}));
    fs::write(&path, marker.to_string()).expect("save the split pairs");
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    let lock = amend.lock_reference();
    amend.assert_names_the_lock(&reanchoring_templates::board(amend.fixture.root()));
    assert!(!amend.has_ended());
    fs::remove_file(lock).expect("remove the ref lock");
    reanchoring_templates::board(amend.fixture.root());
    amend.assert_ended_with_a_kept_commit();
    assert!(!path.exists());
}

/// One pass compares the commits of one reservation only. The target has the old commits of both
/// reservations, so the pass ends the reservation that waits. Its new commit has a ref first.
pub(super) fn a_rewrite_that_waits_for_its_comparison_keeps_its_new_commit() {
    let fixture =
        RewriteFixture::from_repository(TWO_CHECKPOINTS_WITH_PENDING_AMENDS.instantiate());
    let root = fixture.root();
    let reanchoring_templates::OtherReservationState {
        id,
        other_id,
        other_tip,
        old_tip,
        ..
    } = reanchoring_templates::read_state(root);
    let other = reanchoring_templates::other_reservation_worktree(root);
    let rewrites = [(id, &fixture.holder), (other_id, &other)].map(|(id, worktree)| {
        let amended = GIT.stdout(worktree, ["rev-parse", "HEAD"]);
        remove_commit_ref(root, &id, &amended);
        (id, amended)
    });
    GIT.run_without_hooks(root, ["merge", "--quiet", "--ff-only", &old_tip]);
    GIT.run_without_hooks(root, ["merge", "--quiet", "--no-edit", &other_tip]);
    for worktree in [&fixture.holder, &other] {
        GIT.run_without_hooks(worktree, ["switch", "--quiet", "--detach", "main"]);
    }
    GIT.run_without_hooks(
        root,
        ["branch", "--quiet", "-D", "holder", "other-reservation"],
    );

    reanchoring_templates::board(root);
    let (ended, open): (Vec<_>, Vec<_>) = rewrites.iter().partition(|(id, _)| has_ended(root, id));
    let [(ended_id, ended_commit)] =
        <[&(String, String); 1]>::try_from(ended).expect("one reservation should end");
    let [(open_id, open_commit)] =
        <[&(String, String); 1]>::try_from(open).expect("one reservation should stay open");
    assert_kept_commit(root, ended_id, ended_commit);
    assert_eq!(&retained_tip(&fixture, open_id), open_commit);
}

#[derive(Clone, Copy)]
enum OtherReservation {
    Active,
    Outstanding,
}

/// One outstanding reservation with a pending rewrite, and one other reservation in the second
/// worktree.
fn pending_rewrite_fixture(
    other_reservation: OtherReservation,
) -> (
    RewriteFixture,
    reanchoring_templates::OtherReservationState,
    PathBuf,
) {
    let fixture = RewriteFixture::from_repository(CHECKPOINT_BEFORE_OTHER_REBASE.instantiate());
    let root = fixture.root();
    let state: reanchoring_templates::OtherReservationState =
        reanchoring_templates::read_state(root);
    if matches!(other_reservation, OtherReservation::Outstanding) {
        let other = reanchoring_templates::other_reservation_worktree(root);
        fixtures::assert_reservation_open(&run_berth(
            &other,
            &["release", &state.other_id, "--json"],
        ));
        // The judgment reads through the checkpoint. The ref for the later HEAD adds an unread tip.
        fs::write(other.join("other.txt"), "later work\n").expect("the file should change");
        GIT.run(
            &other,
            [
                "commit",
                "--quiet",
                "-m",
                "later work",
                "--only",
                "--",
                "other.txt",
            ],
        );
        reanchoring_templates::board(root);
        let head = GIT.stdout(&other, ["rev-parse", "HEAD"]);
        assert_ref_holds_commit(root, &state.other_id, &head);
    }
    let marker = fixture.deferred_amend("base", "later");
    (fixture, state, marker)
}

fn board_rev_list_count(root: &Path) -> usize {
    let (output, trace) = reanchoring_templates::traced_board(root);
    assert!(output.status.success(), "{}", json_output(&output));
    trace
        .lines()
        .filter(|line| line.contains("built-in: git rev-list "))
        .count()
}

pub(super) fn a_rebase_skips_rev_list_with_another_active_reservation() {
    pending_rewrite_history_cost_during_rebase(OtherReservation::Active);
}

pub(super) fn a_rebase_skips_rev_list_with_another_outstanding_reservation() {
    pending_rewrite_history_cost_during_rebase(OtherReservation::Outstanding);
}

fn pending_rewrite_history_cost_during_rebase(other: OtherReservation) {
    let (fixture, state, marker) = pending_rewrite_fixture(other);
    GIT.run_without_hooks(
        &fixture.holder,
        [
            "-c",
            "sequence.editor=echo break >",
            "rebase",
            "--quiet",
            "-i",
            "--force-rebase",
            "main",
        ],
    );
    reanchoring_templates::board(fixture.root());
    let count = board_rev_list_count(fixture.root());
    assert!(marker.exists());
    assert!(!has_ended(fixture.root(), &state.id));
    assert_eq!(count, 0);
}

pub(super) fn a_refused_ref_costs_one_rev_list_per_board_with_another_active_reservation() {
    pending_rewrite_history_cost_after_a_refused_ref(OtherReservation::Active);
}

pub(super) fn a_refused_ref_costs_one_rev_list_per_board_with_another_outstanding_reservation() {
    pending_rewrite_history_cost_after_a_refused_ref(OtherReservation::Outstanding);
}

fn pending_rewrite_history_cost_after_a_refused_ref(other: OtherReservation) {
    let (fixture, state, marker) = pending_rewrite_fixture(other);
    let amend = UnprotectedAmend::land(fixture, state.id, &state.old_tip);
    amend.lock_reference();
    let root = amend.fixture.root();
    reanchoring_templates::board(root);
    // Each pass compares one reservation's commits. The second board compares the other one.
    reanchoring_templates::board(root);
    let counts = [board_rev_list_count(root), board_rev_list_count(root)];
    assert!(marker.exists());
    assert!(!amend.has_ended());
    assert!(!has_ended(root, &state.other_id));
    assert_eq!(counts, [1, 1]);
}

/// The holder has a rebase in progress, so the pass does not read the rewrite. The target has the
/// old commits, so the pass ends the reservation. Its new commit has a ref first.
pub(super) fn a_rebase_in_progress_does_not_lose_an_amended_commit() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(ONE_HUNK_CHECKPOINT);
    fixture.deferred_amend("one", "later");
    let amend = UnprotectedAmend::new(fixture, id);
    let root = amend.fixture.root();
    let holder = &amend.fixture.holder;
    GIT.run_without_hooks(root, ["merge", "--quiet", "--ff-only", &old_tip]);
    GIT.run_without_hooks(
        holder,
        [
            "-c",
            "sequence.editor=echo break >",
            "rebase",
            "--quiet",
            "-i",
            "main",
        ],
    );
    let rebase = GIT.stdout(
        holder,
        [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "rebase-merge",
        ],
    );
    assert!(Path::new(&rebase).is_dir());
    GIT.run_without_hooks(root, ["update-ref", "-d", "refs/heads/holder"]);

    reanchoring_templates::board(root);
    amend.assert_ended_with_a_kept_commit();
}

/// Git cannot read the old commits, so the pass cannot compare the rewrite. The target has the old
/// commits, so the pass ends the reservation. Its new commit has a ref first.
pub(super) fn an_unreadable_history_does_not_lose_an_amended_commit() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(ONE_HUNK_CHECKPOINT);
    fixture.deferred_amend("one", "later");
    let phase_start = first_parent(&fixture, &old_tip);
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    board_with_failed_rewrite_read(
        &amend.fixture,
        &phase_start,
        &old_tip,
        RewriteReadFailure::OldPhaseRange,
    );
    amend.assert_ended_with_a_kept_commit();
}

/// The holder amends the protected commit, goes back to it, and amends it again. Git cannot read
/// the old commits. The newest commit still has a ref before the reservation ends.
pub(super) fn a_second_amend_of_the_protected_commit_does_not_lose_its_commit() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(ONE_HUNK_CHECKPOINT);
    fixture.deferred_amend("one", "later");
    GIT.run_without_hooks(&fixture.holder, ["reset", "--quiet", "--hard", &old_tip]);
    fixture.amend_without_journal("one", "last");
    assert_eq!(fixtures::pending_markers(fixture.root()).len(), 2);
    let phase_start = first_parent(&fixture, &old_tip);
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    board_with_failed_rewrite_read(
        &amend.fixture,
        &phase_start,
        &old_tip,
        RewriteReadFailure::OldPhaseRange,
    );
    amend.assert_ended_with_a_kept_commit();
}

/// The holder amends the protected commit, goes back to it, and amends it again. The first amend
/// moves the checkpoint, in the same pass or in an earlier one. The commit of the second amend
/// still has a ref when its marker goes.
pub(super) fn a_moved_checkpoint_does_not_lose_the_commit_of_a_second_amend() {
    let run_no_command: fn(&Path) = |_| {};
    let run_board: fn(&Path) = |root| {
        reanchoring_templates::board(root);
    };
    for earlier_command in [run_no_command, run_board] {
        let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
            RewriteFixture::released_phase(ONE_HUNK_CHECKPOINT);
        fixture.deferred_amend("one", "later");
        let first_amend = fixture.head();
        earlier_command(fixture.root());
        GIT.run_without_hooks(&fixture.holder, ["reset", "--quiet", "--hard", &old_tip]);
        fixture.amend_without_journal("one", "last");
        let amend = UnprotectedAmend::land(fixture, id, &old_tip);
        let root = amend.fixture.root();

        reanchoring_templates::board(root);
        assert_eq!(retained_tip(&amend.fixture, &amend.id), first_amend);
        assert_eq!(fixtures::pending_markers(root), Vec::<PathBuf>::new());
        assert_ref_holds_commit(root, &amend.id, &amend.amended);
    }
}

/// The holder drops the last protected commit and amends the one before it. Git cannot read the old
/// commits for the comparison. The new commit still has a ref before the reservation ends.
pub(super) fn a_rewrite_that_drops_the_last_commit_does_not_lose_its_new_commit() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(ONE_HUNK_CHECKPOINT);
    let phase_start = first_parent(&fixture, &old_tip);
    fixture.commit("one", "two");
    let last_tip = fixture.head();
    fixtures::assert_reservation_open(&run_berth(&fixture.holder, &["release", &id, "--json"]));
    assert_eq!(retained_tip(&fixture, &id), last_tip);
    GIT.run_without_hooks(&fixture.holder, ["reset", "--quiet", "--hard", &old_tip]);
    fixture.deferred_amend("one", "last");
    let amend = UnprotectedAmend::land(fixture, id, &last_tip);

    board_with_failed_rewrite_read(
        &amend.fixture,
        &phase_start,
        &last_tip,
        RewriteReadFailure::OldPhaseRange,
    );
    amend.assert_ended_with_a_kept_commit();
}

/// A rebase makes new commits, and one commit in each step has no old commit. The holder goes back
/// to `amended_commit` in the middle and amends it. Git cannot read the old commits for the
/// comparison. The new commit still has a ref before the reservation ends.
fn assert_amend_in_a_pending_rebase_keeps_its_commit(amended_commit: &str) {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(ONE_HUNK_CHECKPOINT);
    let phase_start = first_parent(&fixture, &old_tip);
    fixture.commit("one", "two");
    let last_tip = fixture.head();
    fixtures::assert_reservation_open(&run_berth(&fixture.holder, &["release", &id, "--json"]));
    fixture.rewrite_without_journal(
        &fixture.holder,
        &[
            "rebase",
            "--quiet",
            "--signoff",
            "--exec",
            "git commit --quiet --allow-empty -m added",
            &phase_start,
        ],
    );
    GIT.run_without_hooks(
        &fixture.holder,
        ["reset", "--quiet", "--hard", amended_commit],
    );
    fixture.amend_without_journal("one", "last");
    assert_eq!(fixtures::pending_markers(fixture.root()).len(), 2);
    let amend = UnprotectedAmend::land(fixture, id, &last_tip);

    board_with_failed_rewrite_read(
        &amend.fixture,
        &phase_start,
        &last_tip,
        RewriteReadFailure::OldPhaseRange,
    );
    amend.assert_ended_with_a_kept_commit();
}

/// The amended commit is the new commit of the first phase commit.
pub(super) fn an_amend_of_a_rebased_commit_does_not_lose_its_commit() {
    assert_amend_in_a_pending_rebase_keeps_its_commit("HEAD~3");
}

/// The rebase added the amended commit, so no pair of the rebase names it.
pub(super) fn an_amend_of_a_commit_that_a_rebase_added_does_not_lose_its_commit() {
    assert_amend_in_a_pending_rebase_keeps_its_commit("HEAD~2");
}

/// An amend drops protected work, so a pass refuses it and deletes its marker. The holder amends
/// the refused commit, also after a later commit on it. The second new commit still has a ref
/// before the reservation ends.
pub(super) fn an_amend_of_a_refused_commit_does_not_lose_its_commit() {
    let amend_at_once: fn(&RewriteFixture) = |_| {};
    let commit_and_go_back: fn(&RewriteFixture) = |fixture| {
        let refused = fixture.head();
        fixture.commit("base", "above");
        reanchoring_templates::board(fixture.root());
        GIT.run_without_hooks(&fixture.holder, ["reset", "--quiet", "--hard", &refused]);
    };
    for earlier_work in [amend_at_once, commit_and_go_back] {
        let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
            RewriteFixture::released_phase(ONE_HUNK_CHECKPOINT);
        fixture.deferred_amend("base", "later");
        reanchoring_templates::board(fixture.root());
        assert_eq!(retained_tip(&fixture, &id), old_tip);
        earlier_work(&fixture);
        fixture.deferred_amend("base", "last");
        let amend = UnprotectedAmend::land(fixture, id, &old_tip);

        reanchoring_templates::board(amend.fixture.root());
        assert_eq!(
            fixtures::pending_markers(amend.fixture.root()),
            Vec::<PathBuf>::new()
        );
        amend.assert_ended_with_a_kept_commit();
    }
}

/// The gate of a later trunk update ends the reservation, before a command gives the new commit its
/// ref.
pub(super) fn a_gate_that_ends_a_reservation_keeps_its_amended_commit() {
    let amend = UnprotectedAmend::with_landed_old_commits();
    amend.update_main(&[]);
    amend.assert_ended_with_a_kept_commit();
}

/// A lock stops the ref of the new commit. The gate permits the trunk update and names the
/// reservation that stays open. After the lock goes, the next board ends it and keeps the commit.
pub(super) fn a_gate_with_a_refused_ref_permits_the_update_and_ends_the_reservation_later() {
    let amend = UnprotectedAmend::with_landed_old_commits();
    let lock = amend.lock_reference();
    let printed = amend.update_main(&[]);
    assert!(!amend.has_ended());
    assert!(
        printed.contains(&format!("Reservation {} stays open", amend.id)),
        "{printed}"
    );

    fs::remove_file(lock).expect("fixture removes its own lock");
    reanchoring_templates::board(amend.fixture.root());
    amend.assert_ended_with_a_kept_commit();
}

/// The target has the commits of two reservations. A lock stops the ref of one of them, and the
/// same gate pass ends the other one.
pub(super) fn a_refused_ref_in_the_gate_does_not_keep_another_reservation_open() {
    let fixture =
        RewriteFixture::from_repository(UNHOLDABLE_REWRITE_BESIDE_OTHER_CHECKPOINT.instantiate());
    let reanchoring_templates::OtherReservationState {
        id,
        other_id,
        other_tip,
        old_tip,
        ..
    } = reanchoring_templates::read_state(fixture.root());
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    let root = amend.fixture.root();
    GIT.run_without_hooks(root, ["merge", "--quiet", "--no-edit", &other_tip]);
    amend.lock_reference();

    amend.update_main(&[]);
    assert!(!amend.has_ended());
    assert!(has_ended(root, &other_id));
}

/// Put the reservation of the amend after the other reservation, and make the gate enforce this
/// order.
fn amend_after_other_checkpoint() -> (RewriteFixture, reanchoring_templates::OtherReservationState)
{
    let fixture =
        RewriteFixture::from_repository(UNHOLDABLE_REWRITE_BESIDE_OTHER_CHECKPOINT.instantiate());
    let root = fixture.root();
    let state: reanchoring_templates::OtherReservationState =
        reanchoring_templates::read_state(root);
    order(root, &state.other_id, &state.id);
    gate_mode::set_gate_mode(root, "enforce");
    (fixture, state)
}

#[track_caller]
fn order(root: &Path, first: &str, then: &str) {
    let sequenced = run_berth(
        root,
        &[
            "sequence",
            first,
            then,
            "--why",
            "the first work lands first",
            "--json",
        ],
    );
    assert!(sequenced.status.success(), "{}", json_output(&sequenced));
}

/// The target has the old commits, so only the refused ref keeps the reservation open. Its order
/// then does not refuse the update that brings the new commit.
pub(super) fn an_order_does_not_refuse_a_reservation_that_only_a_refused_ref_keeps_open() {
    let (fixture, reanchoring_templates::OtherReservationState { id, old_tip, .. }) =
        amend_after_other_checkpoint();
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    amend.lock_reference();

    amend.update_main(&[&amend.amended]);
    assert!(!amend.has_ended());
}

/// The new commit is not in the update of `integrate`, and only the refused ref keeps the
/// reservation open. The command does not name the order as the cause.
pub(super) fn an_order_does_not_refuse_the_integration_of_a_reservation_with_a_refused_ref() {
    let (fixture, reanchoring_templates::OtherReservationState { id, old_tip, .. }) =
        amend_after_other_checkpoint();
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    let holder = &amend.fixture.holder;
    GIT.run_without_hooks(
        holder,
        ["commit", "--quiet", "--allow-empty", "-m", "later work"],
    );
    amend.lock_reference();

    let integrated = run_berth(holder, &["integrate", &amend.id, "--json"]);
    let response = json_output(&integrated);
    assert!(!integrated.status.success(), "{response}");
    let message = response["message"].as_str().expect("integrate message");
    assert!(
        message.contains("is not newly reachable in the proposed target update"),
        "{message}"
    );
    assert!(!message.contains("Ordering edge"), "{message}");
    amend.assert_names_the_lock(&response);
    assert_eq!(
        message
            .matches(&format!("Reservation {} stays open", amend.id))
            .count(),
        1,
        "{message}"
    );
    assert!(!amend.has_ended());
}

/// A later answer for the same file has no order yet, so the gate refuses the amended work. When
/// the target has the old commits, only the refused ref keeps the reservation open. The overlap
/// then does not refuse the update that brings the new commit.
pub(super) fn an_overlap_does_not_refuse_a_reservation_that_only_a_refused_ref_keeps_open() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(CHECKPOINT_AMENDED_WITH_UNHOLDABLE_FILE);
    gate_mode::set_gate_mode(fixture.root(), "enforce");
    let third = fixture.add_third_worktree();
    // An answer makes a hold only when its run has an active reservation.
    claim_third_file(&third);
    let claimed = run_berth(
        &third,
        &[
            "claim",
            "file:phase.txt",
            "--run",
            THIRD_RUN,
            "--defer",
            &id,
            "--overlap-why",
            "the order is not known yet",
            "--why",
            "change the same file",
            "--json",
        ],
    );
    assert!(claimed.status.success(), "{}", json_output(&claimed));
    let unlanded = UnprotectedAmend::new(fixture, id);
    let lock = unlanded.lock_reference();
    let (_, refused) = unlanded.propose(&[&unlanded.amended]);
    let denial = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{denial}");
    assert!(denial.contains("Unresolved deferral"), "{denial}");
    fs::remove_file(lock).expect("fixture removes its own lock");

    let UnprotectedAmend { fixture, id, .. } = unlanded;
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    amend.lock_reference();
    amend.update_main(&[&amend.amended]);
    assert!(!amend.has_ended());
}

/// The gate and the audit of the completed update each name the refused ref.
pub(super) fn the_audit_of_a_committed_update_names_a_refused_ref() {
    let amend = UnprotectedAmend::with_landed_old_commits();
    amend.lock_reference();
    let printed = amend.update_main(&[]);
    let notices: Vec<_> = printed
        .lines()
        .filter(|line| line.contains(&format!("Reservation {} stays open", amend.id)))
        .collect();
    assert_eq!(notices.len(), 2, "{printed}");
    for notice in notices {
        amend.assert_text_names_the_lock(notice);
    }
    assert!(!amend.has_ended());
}

/// A third reservation is before both others. One update brings the other work with a force permit,
/// and the new commit of the amend. The journal records that the update used the permit.
pub(super) fn a_used_force_permit_is_recorded_beside_a_refused_ref() {
    let (
        fixture,
        reanchoring_templates::OtherReservationState {
            id,
            other_id,
            old_tip,
            ..
        },
    ) = amend_after_other_checkpoint();
    let third_id = claim_third_file(&fixture.add_third_worktree());
    order(fixture.root(), &third_id, &id);
    order(fixture.root(), &third_id, &other_id);
    let amend = UnprotectedAmend::land(fixture, id, &old_tip);
    let root = amend.fixture.root();
    let other = reanchoring_templates::other_reservation_worktree(root);
    for merged in ["main", &amend.amended] {
        GIT.run_without_hooks(&other, ["merge", "--quiet", "--no-edit", merged]);
    }
    amend.lock_reference();

    let forced = run_berth(
        &other,
        &[
            "integrate",
            &other_id,
            "--force",
            "--why",
            "the other work is urgent",
            "--json",
        ],
    );
    assert!(forced.status.success(), "{}", json_output(&forced));
    assert_eq!(
        GIT.stdout(root, ["rev-parse", "main"]),
        GIT.stdout(&other, ["rev-parse", "HEAD"])
    );
    let used_permits = fixtures::read_journal(root)
        .iter()
        .filter(|event| event["op"] == "consume_forced_integration_permit")
        .count();
    assert_eq!(used_permits, 1);
    assert!(!amend.has_ended());
}

/// The target does not have the old commits, so the reservation stays open for its work. A refused
/// ref does not remove its order.
pub(super) fn an_order_still_refuses_unlanded_work_when_git_refuses_its_ref() {
    let (fixture, reanchoring_templates::OtherReservationState { id, other_id, .. }) =
        amend_after_other_checkpoint();
    let amend = UnprotectedAmend::new(fixture, id);
    amend.lock_reference();
    let root = amend.fixture.root();
    let main = GIT.stdout(root, ["rev-parse", "main"]);

    let (_, refused) = amend.propose(&[&amend.amended]);
    let denial = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{denial}");
    assert!(denial.contains("Ordering edge"), "{denial}");
    assert!(denial.contains(&other_id), "{denial}");
    assert_eq!(GIT.stdout(root, ["rev-parse", "main"]), main);
    assert!(!amend.has_ended());
}

/// Each of two reservations has its own marker. The release names the reservation of the second
/// marker, and the target has only its reserved file. The release moves that checkpoint first, so
/// the reservation stays open for the file that its amend added.
pub(super) fn a_release_imports_its_rewrite_before_the_earlier_marker_of_another_reservation() {
    let fixture =
        RewriteFixture::from_repository(TWO_CHECKPOINTS_WITH_PENDING_AMENDS.instantiate());
    let root = fixture.root();
    let reanchoring_templates::OtherReservationState { id, other_id, .. } =
        reanchoring_templates::read_state(root);
    let mut markers = fixtures::pending_markers(root);
    markers.sort();
    let [_, second] =
        <[PathBuf; 2]>::try_from(markers).expect("each amend should leave one marker");
    let marker = serde_json::from_slice::<Value>(&fs::read(second).expect("marker should read"))
        .expect("marker should decode");
    let is_other = marker["worktree_administrative_directory"]
        .as_str()
        .is_some_and(|directory| directory.ends_with("other-reservation"));
    let (id, branch, file, worktree) = if is_other {
        let worktree = reanchoring_templates::other_reservation_worktree(root);
        (other_id, "other-reservation", "other.txt", worktree)
    } else {
        (id, "holder", "phase.txt", fixture.holder.clone())
    };
    let amended = GIT.stdout(&worktree, ["rev-parse", "HEAD"]);
    assert_ne!(retained_tip(&fixture, &id), amended);
    land_files(root, &[(branch, file)]);
    GIT.run_without_hooks(&worktree, ["switch", "--quiet", "--detach", "main"]);

    let release = run_berth(&worktree, &["release", &id, "--json"]);
    fixtures::assert_reservation_open(&release);
    assert_eq!(retained_tip(&fixture, &id), amended);
}

/// The marker names a commit that Git no longer has. A new release cannot move the checkpoint, so
/// the message tells how to continue from the protected tip.
pub(super) fn a_release_with_an_unreadable_rewrite_names_the_protected_tip() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, old_tip }) =
        RewriteFixture::released_phase(ONE_HUNK_CHECKPOINT);
    let marker = fixture.deferred_amend("one", "base");
    let missing = "1".repeat(old_tip.len());
    let rewrite = fs::read_to_string(&marker)
        .expect("marker should read")
        .replace(&fixture.head(), &missing);
    fs::write(&marker, rewrite).expect("marker should write");

    let release = run_berth(&fixture.holder, &["release", &id, "--json"]);
    fixtures::assert_reservation_open(&release);
    let response = json_output(&release);
    let message = response["message"].as_str().expect("release message");
    assert!(
        message.contains(&format!("put them directly on {old_tip}")),
        "{message}"
    );
    assert!(!message.contains("To move it, run"), "{message}");
}

/// One rewrite waits until a person corrects a file name. The other reservation landed by squash,
/// and one board ends it.
pub(super) fn a_rewrite_that_cannot_move_does_not_stop_the_end_of_another_reservation() {
    let fixture =
        RewriteFixture::from_repository(UNHOLDABLE_REWRITE_BESIDE_OTHER_CHECKPOINT.instantiate());
    let reanchoring_templates::OtherReservationState { id, other_id, .. } =
        reanchoring_templates::read_state(fixture.root());
    land_files(
        fixture.root(),
        &[("holder", "phase.txt"), ("other-reservation", "other.txt")],
    );
    for worktree in [
        fixture.holder.clone(),
        reanchoring_templates::other_reservation_worktree(fixture.root()),
    ] {
        GIT.run_without_hooks(&worktree, ["switch", "--quiet", "--detach", "main"]);
    }

    let board = reanchoring_templates::board(fixture.root());
    for (reservation, stage) in [(&other_id, "released"), (&id, "outstanding")] {
        assert_eq!(
            reanchoring_templates::snapshot(&board, reservation)["lifecycle"]["stage"],
            stage,
            "{board}"
        );
    }
}

/// Commit each file of its branch on `main` in one commit.
fn land_files(root: &Path, files: &[(&str, &str)]) {
    for &(branch, file) in files {
        GIT.run_without_hooks(root, ["checkout", "--quiet", branch, "--", file]);
    }
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "land the reserved files"]);
}

/// Two commits change the accepted file, and the rebase drops the last of them. The file is still a
/// changed file of the new range.
pub(super) fn a_rebase_that_drops_a_change_of_an_accepted_file_keeps_the_protected_checkpoint() {
    let fixture =
        RewriteFixture::from_repository(ACCEPTED_FILE_CHANGED_AFTER_CHECKPOINT.instantiate());
    let reanchoring_templates::ApplyCheckpointState { id, old_tip, .. } =
        reanchoring_templates::read_state(fixture.root());

    GIT.run(
        &fixture.holder,
        ["rebase", "--quiet", "--onto", "HEAD~2", "HEAD~1"],
    );
    assert_ne!(fixture.head(), old_tip);

    reanchoring_templates::board(fixture.root());
    assert_eq!(retained_tip(&fixture, &id), old_tip);
    assert_release_names_the_accepted_file(&fixture, &id);
}

/// The new range does not change the accepted file, because the user skipped its commit.
pub(super) fn a_skipped_commit_of_an_accepted_file_keeps_the_protected_checkpoint() {
    let fixture = RewriteFixture::from_repository(ACCEPTED_FILE_COMMIT_SKIPPED.instantiate());
    assert_finished_rebase_keeps_the_checkpoint(&fixture);
}

/// The user skips the first commit and resolves the second, so the new range still changes the
/// accepted file.
pub(super) fn one_skipped_commit_of_an_accepted_file_keeps_the_protected_checkpoint() {
    let fixture = RewriteFixture::from_repository(ACCEPTED_FILE_RESOLVED_AFTER_SKIP.instantiate());
    assert_finished_rebase_keeps_the_checkpoint(&fixture);
}

/// Assert that the protected tip stays after the finished rebase, and that the release names the
/// accepted file.
#[track_caller]
fn assert_finished_rebase_keeps_the_checkpoint(fixture: &RewriteFixture) {
    let reanchoring_templates::ApplyCheckpointState { id, old_tip, .. } =
        reanchoring_templates::read_state(fixture.root());
    assert_ne!(fixture.head(), old_tip);

    reanchoring_templates::board(fixture.root());
    assert_eq!(retained_tip(fixture, &id), old_tip);
    assert_release_names_the_accepted_file(fixture, &id);
}

/// Release `id`. Assert that it stays open, and that the message names the accepted file and the
/// command that ends the reservation.
#[track_caller]
fn assert_release_names_the_accepted_file(fixture: &RewriteFixture, id: &str) {
    let release = run_berth(&fixture.holder, &["release", id, "--json"]);
    fixtures::assert_reservation_open(&release);
    let response = json_output(&release);
    let message = response["message"].as_str().expect("release message");
    let abandon = format!("run `cargo-berth release {id} --abandon --why <why>`");
    assert!(
        message.contains("unreserved.txt") && message.contains(&abandon),
        "{message}"
    );
}

/// Creating another branch during stopped apply must leave the holder's map usable.
pub(super) fn side_branch_creation_during_stopped_apply_rebase_preserves_checkpoint_capture() {
    let fixture = RewriteFixture::from_repository(APPLY_SIDE_BRANCH_CHECKPOINT.instantiate());
    let reanchoring_templates::ApplyCheckpointState {
        id,
        first_tip,
        old_tip,
        trunk,
        ..
    } = reanchoring_templates::read_state(fixture.root());
    reanchoring_templates::assert_unreserved_file_is_not_declared(fixture.root(), &id);
    let observation = tempdir().expect("apply observation should exist");
    create_side_branch_during_stopped_apply(&fixture, observation.path(), &trunk, &old_tip);
    fs::write(
        fixture.holder.join("unreserved.txt"),
        "trunk addition\nholder addition\n",
    )
    .expect("resolution should keep both additions");
    GIT.run(&fixture.holder, ["add", "unreserved.txt"]);
    let continued = observed_apply_command(&fixture, observation.path())
        .args(["rebase", "--continue"])
        .env("GIT_EDITOR", "true")
        .bounded_output()
        .expect("apply rebase should continue");
    assert!(
        continued.status.success(),
        "{}",
        String::from_utf8_lossy(&continued.stderr)
    );
    let hooks = fs::read_to_string(observation.path().join("hooks"))
        .expect("continued hook observation should read");
    assert!(hooks.contains("apply-map onto=present result=0"), "{hooks}");
    assert!(
        hooks
            .lines()
            .filter_map(|line| line.split_once("result="))
            .all(|(_, result)| result == "0"),
        "{hooks}"
    );
    let rewritten_tip = fixture.head();
    let rewritten_first = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD^"]);
    assert_ne!(rewritten_tip, old_tip);
    assert_eq!(GIT.stdout(&fixture.holder, ["rev-parse", "HEAD^^"]), trunk);
    let markers = fixtures::pending_markers(fixture.root());
    assert_eq!(
        markers.len(),
        1,
        "only the rebase branch should be captured: {hooks}"
    );
    let marker: Value = serde_json::from_slice(&fs::read(&markers[0]).expect("marker should read"))
        .expect("marker should decode");
    assert_eq!(marker["kind"], "branch_rewrite");
    assert_eq!(marker["new_tips"], serde_json::json!([rewritten_tip]));
    assert_eq!(
        marker["pairs"],
        serde_json::json!([
            {"old": first_tip, "new": rewritten_first},
            {"old": old_tip, "new": rewritten_tip}
        ])
    );
    reanchoring_templates::drain_markers(&fixture, &[&id], CheckpointPlacement::BesideTrunk);
    assert_reanchored_checkpoint_is_outstanding(&fixture, &id, &trunk, &rewritten_tip);
}

/// Reconciliation must keep the complete rewritten checkpoint and its retention live.
fn assert_reanchored_checkpoint_is_outstanding(
    fixture: &RewriteFixture,
    id: &str,
    trunk: &str,
    rewritten_tip: &str,
) {
    let events = fixtures::read_journal(fixture.root());
    let accepted = events
        .iter()
        .rev()
        .find(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
        .expect("the whole checkpoint must reanchor");
    assert_eq!(accepted["snapshot"]["stage"], "outstanding");
    assert_eq!(accepted["snapshot"]["phase_start_head"], trunk);
    assert_eq!(accepted["snapshot"]["protected_tip"], rewritten_tip);
    assert_eq!(retained_tip(fixture, id), rewritten_tip);
    assert_eq!(
        reanchoring_templates::snapshot(&reanchoring_templates::board(fixture.root()), id)["lifecycle"]
            ["stage"],
        "outstanding"
    );
}

/// Observe the branch command separately: Git ignores a committed hook's failure.
fn create_side_branch_during_stopped_apply(
    fixture: &RewriteFixture,
    observation: &Path,
    trunk: &str,
    old_tip: &str,
) {
    let rebased = observed_apply_command(fixture, observation)
        .args(["rebase", "--apply", "main"])
        .bounded_output()
        .expect("apply rebase should run");
    assert!(!rebased.status.success(), "the second commit must conflict");
    assert_eq!(
        GIT.stdout(&fixture.holder, ["diff", "--name-only", "--diff-filter=U"]),
        "unreserved.txt"
    );
    let administrative_directory = GIT.stdout(&fixture.holder, ["rev-parse", "--absolute-git-dir"]);
    let apply_directory = Path::new(&administrative_directory).join("rebase-apply");
    for (name, expected) in [
        ("onto", trunk),
        ("orig-head", old_tip),
        ("head-name", "refs/heads/holder"),
    ] {
        assert_eq!(
            fs::read_to_string(apply_directory.join(name))
                .expect("stopped state should read")
                .trim(),
            expected
        );
    }
    assert_ne!(
        fs::read_to_string(apply_directory.join("rewritten"))
            .expect("the first replay must write the real apply map")
            .trim(),
        ""
    );
    assert_eq!(
        fixtures::pending_markers(fixture.root()),
        [] as [PathBuf; 0]
    );
    fs::write(observation.join("hooks"), "").expect("branch observation should start empty");
    let created = observed_apply_command(fixture, observation)
        .args(["branch", "side"])
        .bounded_output()
        .expect("side branch creation should run");
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let hooks = fs::read_to_string(observation.join("hooks")).expect("branch hooks should read");
    assert!(
        hooks.contains(&format!(
            "{} {} refs/heads/side",
            "0".repeat(40),
            fixture.head()
        )),
        "{hooks}"
    );
    assert!(
        hooks.contains("__reference-transaction committed"),
        "{hooks}"
    );
    assert!(hooks.contains("apply-map onto=present result=0"), "{hooks}");
    assert!(
        hooks
            .lines()
            .filter_map(|line| line.split_once("result="))
            .all(|(_, result)| result == "0"),
        "side creation must not error a managed hook: {hooks}"
    );
    assert!(
        fixtures::pending_markers(fixture.root()).is_empty(),
        "side creation must not capture a rewrite"
    );
}

/// Whether Git writes the apply backend's basic state by stopping for a conflict.
#[derive(Clone, Copy)]
enum ApplyRebaseProgress {
    Uninterrupted,
    Conflicted,
}

/// Exercise both apply state lifetimes with the same protected checkpoint.
fn apply_rebase_reanchors_checkpoint(progress: ApplyRebaseProgress) {
    let template = match progress {
        ApplyRebaseProgress::Uninterrupted => APPLY_UNINTERRUPTED_CHECKPOINT,
        ApplyRebaseProgress::Conflicted => APPLY_CONFLICTED_CHECKPOINT,
    };
    let fixture = RewriteFixture::from_repository(template.instantiate());
    let reanchoring_templates::ApplyCheckpointState {
        id,
        old_start,
        old_tip,
        trunk,
        ..
    } = reanchoring_templates::read_state(fixture.root());
    reanchoring_templates::assert_unreserved_file_is_not_declared(fixture.root(), &id);
    assert_ne!(trunk, old_start);
    assert_eq!(
        fixtures::pending_markers(fixture.root()),
        [] as [PathBuf; 0]
    );

    let observation = tempdir().expect("apply hook observation directory should exist");
    complete_observed_apply_rebase(&fixture, observation.path(), progress, &trunk);
    let hooks = fs::read_to_string(observation.path().join("hooks"))
        .expect("the real apply rebase must invoke the managed executable");
    let expected_state = match progress {
        ApplyRebaseProgress::Uninterrupted => "apply-map onto=absent result=0",
        ApplyRebaseProgress::Conflicted => "apply-map onto=present result=0",
    };
    assert!(hooks.contains(expected_state), "{hooks}");
    assert!(
        hooks
            .lines()
            .filter_map(|line| line.split_once("result="))
            .all(|(_, result)| result == "0"),
        "every managed hook invocation must succeed: {hooks}"
    );
    let rewritten_tip = fixture.head();
    assert_ne!(rewritten_tip, old_tip);
    assert_eq!(GIT.stdout(&fixture.holder, ["rev-parse", "HEAD^"]), trunk);
    let markers = fixtures::pending_markers(fixture.root());
    assert_eq!(
        markers.len(),
        1,
        "apply rebase must capture its rewrite map: {hooks}"
    );
    let marker: Value = serde_json::from_slice(&fs::read(&markers[0]).expect("marker should read"))
        .expect("marker should decode");
    assert_eq!(marker["kind"], "branch_rewrite");
    assert_eq!(
        marker["pairs"],
        serde_json::json!([{"old": old_tip, "new": rewritten_tip}])
    );
    assert_eq!(
        marker["created_commits"],
        serde_json::json!([rewritten_tip]),
        "the unrelated trunk commit must not widen the protected interval"
    );
    reanchoring_templates::drain_markers(&fixture, &[&id], CheckpointPlacement::BesideTrunk);
    reanchoring_templates::assert_latest_anchors(&fixture, &id, &rewritten_tip);
    assert_eq!(retained_tip(&fixture, &id), rewritten_tip);
    assert_eq!(
        GIT.stdout(
            fixture.root(),
            ["rev-list", &format!("{trunk}..{rewritten_tip}")]
        ),
        rewritten_tip
    );
    let observed = reanchoring_templates::board(fixture.root());
    assert_eq!(
        reanchoring_templates::snapshot(&observed, &id)["lifecycle"]["stage"],
        "outstanding"
    );
}

/// Resolve only an unreserved add/add conflict, leaving the protected hunk exact.
fn complete_observed_apply_rebase(
    fixture: &RewriteFixture,
    observation: &Path,
    progress: ApplyRebaseProgress,
    trunk: &str,
) {
    let rebased = observed_apply_command(fixture, observation)
        .args(["rebase", "--apply", "main"])
        .bounded_output()
        .expect("apply rebase should run");
    match progress {
        ApplyRebaseProgress::Uninterrupted => assert!(
            rebased.status.success(),
            "{}",
            String::from_utf8_lossy(&rebased.stderr)
        ),
        ApplyRebaseProgress::Conflicted => {
            assert!(!rebased.status.success(), "apply rebase must stop");
            assert_eq!(
                GIT.stdout(&fixture.holder, ["diff", "--name-only", "--diff-filter=U"]),
                "unreserved.txt"
            );
            let administrative_directory =
                GIT.stdout(&fixture.holder, ["rev-parse", "--absolute-git-dir"]);
            assert_eq!(
                fs::read_to_string(Path::new(&administrative_directory).join("rebase-apply/onto"))
                    .expect("stopped apply rebase must record onto")
                    .trim(),
                trunk
            );
            assert_eq!(
                fixtures::pending_markers(fixture.root()),
                [] as [PathBuf; 0]
            );
            fs::write(
                fixture.holder.join("unreserved.txt"),
                "trunk addition\nholder addition\n",
            )
            .expect("resolution should keep both additions");
            GIT.run(&fixture.holder, ["add", "unreserved.txt"]);
            let continued = observed_apply_command(fixture, observation)
                .args(["rebase", "--continue"])
                .env("GIT_EDITOR", "true")
                .bounded_output()
                .expect("apply rebase should continue");
            assert!(
                continued.status.success(),
                "{}",
                String::from_utf8_lossy(&continued.stderr)
            );
        },
    }
}

/// Observe the real managed executable without changing its input or return status.
fn observed_apply_command(fixture: &RewriteFixture, observation: &Path) -> Command {
    let wrapper = observation.join("cargo-berth");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
input=$(mktemp "$CARGO_BERTH_TEST_APPLY_OBSERVATION/input.XXXXXX") || exit 97
cat > "$input"
printf '%s\n' "$*" >> "$CARGO_BERTH_TEST_APPLY_OBSERVATION/hooks"
cat "$input" >> "$CARGO_BERTH_TEST_APPLY_OBSERVATION/hooks"
apply_state=no-apply-map
if [ -f "$CARGO_BERTH_TEST_APPLY_DIRECTORY/rewritten" ]; then
    apply_state='apply-map onto=absent'
    if [ -f "$CARGO_BERTH_TEST_APPLY_DIRECTORY/onto" ]; then
        apply_state='apply-map onto=present'
    fi
fi
"$CARGO_BERTH_TEST_REAL_BERTH" "$@" < "$input"
result=$?
printf '%s result=%s\n' "$apply_state" "$result" >> "$CARGO_BERTH_TEST_APPLY_OBSERVATION/hooks"
rm -f "$input"
exit "$result"
"#,
    )
    .expect("apply observer should write");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
        .expect("apply observer should execute");
    let mut command = git_command(wrapper.to_str().expect("observer path should be UTF-8"));
    command
        .current_dir(&fixture.holder)
        .env("CARGO_BERTH_TEST_REAL_BERTH", BERTH_EXECUTABLE)
        .env(
            "CARGO_BERTH_TEST_APPLY_DIRECTORY",
            Path::new(&GIT.stdout(&fixture.holder, ["rev-parse", "--absolute-git-dir"]))
                .join("rebase-apply"),
        )
        .env("CARGO_BERTH_TEST_APPLY_OBSERVATION", observation);
    command
}

pub(super) fn aborted_rebase_does_not_leave_a_rewrite_marker() {
    let fixture = RewriteFixture::from_repository(ABORTABLE_CHECKPOINT.instantiate());
    let reanchoring_templates::SplitPhaseState {
        id,
        old_tip: old_head,
    } = reanchoring_templates::read_state(fixture.root());
    fixture.stop_rebase();
    assert_eq!(
        fixtures::pending_markers(fixture.root()),
        [] as [PathBuf; 0]
    );
    GIT.run(&fixture.holder, ["rebase", "--abort"]);
    assert_eq!(fixture.head(), old_head);
    assert_eq!(
        fixtures::pending_markers(fixture.root()),
        [] as [PathBuf; 0]
    );
    assert!(
        !fixtures::read_journal(fixture.root())
            .iter()
            .any(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
    );
}

pub(super) fn rebase_onto_another_reservation_keeps_its_work_outside_the_active_phase() {
    rebase_onto_another_reservation(SplitReservationStage::Active);
}

pub(super) fn rebase_onto_another_reservation_keeps_its_work_outside_the_checkpoint() {
    rebase_onto_another_reservation(SplitReservationStage::Outstanding);
}

fn rebase_onto_another_reservation(stage: SplitReservationStage) {
    let template = match stage {
        SplitReservationStage::Active => ACTIVE_BEFORE_OTHER_REBASE,
        SplitReservationStage::Outstanding => CHECKPOINT_BEFORE_OTHER_REBASE,
    };
    let fixture = RewriteFixture::from_repository(template.instantiate());
    let reanchoring_templates::OtherReservationState {
        id,
        other_id,
        other_tip,
        old_tip,
        trunk,
    } = reanchoring_templates::read_state(fixture.root());

    GIT.run(&fixture.holder, ["rebase", "other-reservation"]);
    let rewritten_tip = fixture.head();
    assert_ne!(rewritten_tip, old_tip);
    assert_eq!(
        GIT.stdout(&fixture.holder, ["rev-parse", "HEAD^"]),
        other_tip
    );
    assert_eq!(GIT.stdout(fixture.root(), ["rev-parse", "main"]), trunk);
    reanchoring_templates::drain_markers(&fixture, &[&id], CheckpointPlacement::BesideTrunk);
    reanchoring_templates::assert_split_anchors(
        &fixture,
        &id,
        &other_tip,
        &rewritten_tip,
        &trunk,
        stage,
    );
    let protected_commits = GIT.stdout(
        fixture.root(),
        ["rev-list", &format!("{other_tip}..{rewritten_tip}")],
    );
    assert_eq!(protected_commits, rewritten_tip);
    let protected_paths = GIT.stdout(
        fixture.root(),
        ["diff", "--name-only", &other_tip, &rewritten_tip],
    );
    assert_eq!(protected_paths, "phase.txt");
    assert!(
        !fixtures::read_journal(fixture.root()).iter().any(|event| {
            event["reservation_id"] == other_id
                && matches!(event["op"].as_str(), Some("resnapshot" | "release"))
        }),
        "rebasing the second reservation must preserve the first reservation's ownership"
    );
}

pub(super) fn pruned_unneeded_rewrite_pair_does_not_prevent_marker_retirement() {
    let fixture = RewriteFixture::from_repository(UNRESERVED_REBASE_PREFIX.instantiate());
    let old_tip: String = reanchoring_templates::read_state(fixture.root());
    GIT.run(&fixture.holder, ["rebase", "main"]);
    let markers = fixtures::pending_markers(fixture.root());
    assert_eq!(markers.len(), 1, "real rebase must capture its map");
    let marker: Value = serde_json::from_slice(&fs::read(&markers[0]).expect("marker should read"))
        .expect("marker should decode");
    assert_eq!(
        marker["pairs"],
        serde_json::json!([{"old": old_tip, "new": fixture.head()}])
    );
    GIT.run(
        fixture.root(),
        ["reflog", "expire", "--expire=now", "--all"],
    );
    GIT.run(fixture.root(), ["gc", "--prune=now"]);
    assert!(
        !GIT.output(fixture.root(), ["cat-file", "-e", &old_tip])
            .status
            .success(),
        "fixture must actually prune the old mapped commit"
    );
    let observed = reanchoring_templates::board(fixture.root());
    assert!(
        fixtures::pending_markers(fixture.root()).is_empty(),
        "{observed}"
    );
    assert_eq!(
        observed["payload"]["data"]["recovered_bypasses_this_invocation"],
        serde_json::json!([])
    );
}

pub(super) fn stopped_rebase_defers_a_pending_reanchor() {
    let fixture = RewriteFixture::from_repository(CONFLICTING_TWO_HUNK_CHECKPOINT.instantiate());
    let reanchoring_templates::SplitPhaseState { id, .. } =
        reanchoring_templates::read_state(fixture.root());
    let old_tip = retained_tip(&fixture, &id);
    let marker = fixture.deferred_amend("one", "two");
    let amended_tip = fixture.head();
    fixture.stop_rebase();
    let stopped = reanchoring_templates::board(fixture.root());
    assert!(
        marker.exists(),
        "a stopped rebase must defer its checkout's marker"
    );
    assert_eq!(
        stopped["payload"]["data"]["recovered_bypasses_this_invocation"],
        serde_json::json!([])
    );
    assert_eq!(
        stopped["payload"]["data"]["bypass_audit"]["entries"],
        serde_json::json!([])
    );
    assert!(
        !stopped["payload"]["data"]["alerts"]["entries"]
            .to_string()
            .contains("bypass"),
        "a pending rewrite must not produce an unrecorded-bypass notice: {stopped}"
    );
    assert_eq!(retained_tip(&fixture, &id), old_tip);
    assert!(
        !fixtures::read_journal(fixture.root())
            .iter()
            .any(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
    );
    GIT.run(&fixture.holder, ["rebase", "--abort"]);
    reanchoring_templates::board(fixture.root());
    assert!(!marker.exists());
    assert_eq!(retained_tip(&fixture, &id), amended_tip);
    reanchoring_templates::assert_latest_anchors(&fixture, &id, &amended_tip);
}

pub(super) fn failed_append_preserves_rewrite_marker_and_retention() {
    let (fixture, id) = RewriteFixture::one_hunk_checkpoint();
    let old_tip = retained_tip(&fixture, &id);
    let marker = fixture.deferred_amend("one", "base");
    let marker_bytes = fs::read(&marker).expect("rewrite marker should read");
    let journal_path = fixture.root().join(JOURNAL_PATH);
    let journal = fs::read(&journal_path).expect("journal should read");
    let permissions = reanchoring_templates::make_read_only(&journal_path);
    let failed = run_berth(fixture.root(), &["board", "--json"]);
    fs::set_permissions(&journal_path, permissions).expect("journal permissions should restore");
    assert_eq!(
        failed.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&failed.stdout)
    );
    assert_eq!(
        fs::read(&marker).expect("failed append must retain marker"),
        marker_bytes
    );
    assert_eq!(
        fs::read(&journal_path).expect("failed journal should read"),
        journal
    );
    assert_eq!(retained_tip(&fixture, &id), old_tip);
    reanchoring_templates::board(fixture.root());
    assert!(!marker.exists(), "successful retry must remove the marker");
    assert_eq!(retained_tip(&fixture, &id), fixture.head());
    reanchoring_templates::assert_latest_anchors(&fixture, &id, &fixture.head());
}

pub(super) fn refused_reanchor_preserves_live_and_orphaned_checkpoint_anchors() {
    let (fixture, id) = RewriteFixture::one_hunk_checkpoint();
    let before = reanchoring_templates::board(fixture.root());
    let old_tip = retained_tip(&fixture, &id);
    let prepared_repository = DirectorySnapshot::capture(fixture.root());
    let prepared_worktrees = DirectorySnapshot::capture(fixture.worktrees.path());
    for orphaned in [false, true] {
        prepared_repository.restore(fixture.root());
        prepared_worktrees.restore(fixture.worktrees.path());
        let marker = fixture.deferred_amend("discarded", "base");
        if orphaned {
            fs::rename(
                &fixture.holder,
                fixture.worktrees.path().join("missing-holder"),
            )
            .expect("holder should become unavailable");
            GIT.run(fixture.root(), ["worktree", "prune", "--expire", "now"]);
        }
        let observed = reanchoring_templates::board(fixture.root());
        assert!(
            !marker.exists(),
            "a definitive refusal must complete even when its administrative directory is missing"
        );
        let retained = reanchoring_templates::snapshot(&observed, &id);
        assert_eq!(retained["lifecycle"]["stage"], "outstanding", "{observed}");
        assert_eq!(
            retained["lifecycle"],
            reanchoring_templates::snapshot(&before, &id)["lifecycle"]
        );
        assert_eq!(retained_tip(&fixture, &id), old_tip);
        assert!(
            !fixtures::read_journal(fixture.root())
                .iter()
                .any(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
        );
        assert_eq!(retained["edit_blocking_status"], "blocking");
        let checked = run_berth(fixture.root(), &["check", "file:phase.txt", "--json"]);
        assert_eq!(
            checked.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&checked.stdout)
        );
        assert!(
            json_output(&checked)["blocked_by"]
                .as_array()
                .expect("check should name blockers")
                .contains(&serde_json::json!(id))
        );
        if orphaned {
            let alert = observed["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("alerts should be listed")
                .iter()
                .find(|alert| {
                    alert["kind"] == "orphaned_outstanding" && alert["reservation_id"] == id
                })
                .expect("refused orphan must retain its existing recovery action");
            assert_eq!(alert["resolution"]["action"], "recover_with_trunk");
            assert_eq!(
                alert["resolution"]["recovery"]["action"]["reservation_id"],
                id
            );
            assert_eq!(
                alert["resolution"]["recovery"]["trunk_oid"],
                GIT.stdout(fixture.root(), ["rev-parse", "main"])
            );
        }
    }
}

pub(super) fn mixed_rewrite_and_bypass_markers_report_only_the_bypass() {
    let (fixture, id) = RewriteFixture::one_hunk_checkpoint();
    let rewrite_marker = fixture.deferred_amend("one", "base");
    let bypass_name = format!("{PENDING_PREFIX}mixed-bypass.json");
    let bypass_marker = fixture.root().join(".git").join(&bypass_name);
    fs::write(&bypass_marker, r#"{"cause":{"kind":"environment_override","bypassed_merge":"mixed-marker-test"},"occurrence_time":{"status":"unavailable"}}"#).expect("legacy bypass marker should write");
    let observed = reanchoring_templates::board(fixture.root());
    assert!(!rewrite_marker.exists());
    assert!(!bypass_marker.exists());
    assert_eq!(
        observed["payload"]["data"]["recovered_bypasses_this_invocation"],
        serde_json::json!([bypass_name])
    );
    assert_eq!(
        observed["payload"]["data"]["bypass_audit"]["entries"]
            .as_array()
            .expect("audit should list bypasses")
            .len(),
        1
    );
    assert_eq!(
        fixtures::read_journal(fixture.root())
            .iter()
            .filter(|event| event["op"] == "bypass")
            .count(),
        1
    );
    reanchoring_templates::assert_latest_anchors(&fixture, &id, &fixture.head());
    let repeated = reanchoring_templates::board(fixture.root());
    assert_eq!(
        repeated["payload"]["data"]["recovered_bypasses_this_invocation"],
        serde_json::json!([])
    );
}

pub(super) fn drift_cleans_up_rewrite_markers_without_reporting_bypasses() {
    let (fixture, id) = RewriteFixture::one_hunk_checkpoint();
    let active_id = fixture.start_phase();
    let marker = fixture.deferred_amend("one", "base");
    let drift = run_berth(
        &fixture.holder,
        &["drift", "--full", "--reservation", &active_id, "--json"],
    );
    assert!(
        drift.status.success(),
        "{}",
        String::from_utf8_lossy(&drift.stdout)
    );
    assert!(
        !marker.exists(),
        "rewrite cleanup must not depend on bypass reporting"
    );
    reanchoring_templates::assert_latest_anchors(&fixture, &id, &fixture.head());
    assert_eq!(
        fixtures::read_journal(fixture.root())
            .iter()
            .filter(|event| event["op"] == "bypass")
            .count(),
        0
    );
}

pub(super) fn interactive_split_keeps_both_protected_hunks_in_the_checkpoint() {
    assert_split_keeps_both_hunks(
        SplitWorkflow::InteractiveRebase,
        SplitReservationStage::Outstanding,
    );
}

pub(super) fn soft_reset_split_keeps_both_protected_hunks_in_the_checkpoint() {
    assert_split_keeps_both_hunks(SplitWorkflow::SoftReset, SplitReservationStage::Outstanding);
}

pub(super) fn interactive_split_keeps_both_protected_hunks_in_the_active_phase() {
    assert_split_keeps_both_hunks(
        SplitWorkflow::InteractiveRebase,
        SplitReservationStage::Active,
    );
}

pub(super) fn soft_reset_split_keeps_both_protected_hunks_in_the_active_phase() {
    assert_split_keeps_both_hunks(SplitWorkflow::SoftReset, SplitReservationStage::Active);
}

fn assert_split_keeps_both_hunks(workflow: SplitWorkflow, stage: SplitReservationStage) {
    let fixture = RewriteFixture::from_repository(
        reanchoring_templates::first_split(workflow, stage).instantiate(),
    );
    let reanchoring_templates::CompletedSplitState {
        id,
        old_tip,
        first_split_tip,
        expected_start,
        split_tip,
    } = reanchoring_templates::read_state(fixture.root());
    let markers = fixtures::pending_markers(fixture.root());
    assert_eq!(
        markers.len(),
        1,
        "the real rewrite must leave a marker: {markers:?}"
    );
    let marker: Value = serde_json::from_slice(&fs::read(&markers[0]).expect("marker should read"))
        .expect("marker should decode");
    assert_eq!(
        marker["pairs"],
        serde_json::json!([{"old": old_tip, "new": split_tip}])
    );
    reanchoring_templates::reconcile_first_split(
        fixture.root(),
        &reanchoring_templates::CompletedSplitState {
            id:              id.clone(),
            old_tip:         old_tip.clone(),
            first_split_tip: first_split_tip.clone(),
            expected_start:  expected_start.clone(),
            split_tip:       split_tip.clone(),
        },
        stage,
    );

    if matches!(
        (stage, workflow),
        (
            SplitReservationStage::Active,
            SplitWorkflow::InteractiveRebase
        )
    ) {
        assert_lost_split_hunk_stays_outstanding(
            &fixture,
            reanchoring_templates::CompletedSplitState {
                id,
                old_tip,
                first_split_tip,
                expected_start,
                split_tip,
            },
        );
    }
}

pub(super) fn dropping_a_hunk_after_interactive_checkpoint_split_keeps_it_outstanding() {
    assert_recorded_split_survives_hunk_loss(RECONCILED_INTERACTIVE_CHECKPOINT_SPLIT);
}

pub(super) fn dropping_a_hunk_after_soft_active_split_keeps_it_outstanding() {
    assert_recorded_split_survives_hunk_loss(RECONCILED_SOFT_ACTIVE_SPLIT);
}

pub(super) fn dropping_a_hunk_after_soft_checkpoint_split_keeps_it_outstanding() {
    assert_recorded_split_survives_hunk_loss(RECONCILED_SOFT_CHECKPOINT_SPLIT);
}

fn assert_recorded_split_survives_hunk_loss(template: LedgerTemplate) {
    let fixture = RewriteFixture::from_repository(template.instantiate());
    let state = reanchoring_templates::read_state(fixture.root());
    assert_lost_split_hunk_stays_outstanding(&fixture, state);
}

fn assert_lost_split_hunk_stays_outstanding(
    fixture: &RewriteFixture,
    state: reanchoring_templates::CompletedSplitState,
) {
    let reanchoring_templates::CompletedSplitState {
        id, expected_start, ..
    } = state;
    let editor = fixture.worktrees.path().join("sequence-editor");

    drop_first_rebased_commit(fixture, &editor, &expected_start);
    assert_eq!(
        fs::read_to_string(fixture.holder.join("phase.txt")).expect("split source should read"),
        reanchoring_templates::contents("base", "two")
    );
    GIT.run(fixture.root(), ["merge", "--quiet", "--ff-only", "holder"]);
    let observed = reanchoring_templates::board(fixture.root());
    assert_eq!(
        reanchoring_templates::snapshot(&observed, &id)["lifecycle"]["stage"],
        "outstanding",
        "lost first hunk must block settlement: {observed}"
    );
    assert!(
        !fixtures::read_journal(fixture.root())
            .iter()
            .any(|event| event["op"] == "release" && event["reservation_id"] == id)
    );
}

pub(super) fn split_rebase_captures_an_active_phases_rewritten_retention_ref() {
    assert_split_captures_ref_change(SplitRefChange::ActiveRetention);
}

pub(super) fn split_rebase_captures_stacked_branches_rewritten_with_update_refs() {
    assert_split_captures_ref_change(SplitRefChange::UpdatedSibling);
}

pub(super) fn split_rebase_captures_switching_the_issuing_checkout_before_board() {
    assert_split_captures_ref_change(SplitRefChange::SwitchedCheckout);
}

pub(super) fn split_checkpoint_survives_an_active_phases_rewritten_retention_ref() {
    assert_split_survives_ref_change(SplitRefChange::ActiveRetention);
}

pub(super) fn split_checkpoint_survives_stacked_branches_rewritten_with_update_refs() {
    assert_split_survives_ref_change(SplitRefChange::UpdatedSibling);
}

pub(super) fn upper_checkpoint_keeps_the_full_split_interval_when_update_refs_writes_upper_first() {
    assert_upper_checkpoint_survives_stacked_split(StackedBranchWriteOrder::UpperFirst);
}

pub(super) fn upper_checkpoint_keeps_the_full_split_interval_when_update_refs_writes_lower_first() {
    assert_upper_checkpoint_survives_stacked_split(StackedBranchWriteOrder::LowerFirst);
}

fn assert_upper_checkpoint_survives_stacked_split(order: StackedBranchWriteOrder) {
    let template = match order {
        StackedBranchWriteOrder::UpperFirst => UPPER_FIRST_SPLIT,
        StackedBranchWriteOrder::LowerFirst => LOWER_FIRST_SPLIT,
    };
    let fixture = RewriteFixture::from_repository(template.instantiate());
    let reanchoring_templates::CompletedStackedSplitState {
        trunk,
        upper,
        old_upper,
        first_split,
        split_tip,
        new_upper,
    } = reanchoring_templates::read_state(fixture.root());
    let editor = fixture.worktrees.path().join("stacked-order-editor");
    assert_ne!(old_upper, new_upper);
    assert_eq!(
        GIT.stdout(&fixture.holder, ["rev-parse", "lower"]),
        split_tip
    );
    let mut markers = fixtures::pending_markers(fixture.root());
    markers.sort();
    assert_eq!(markers.len(), 2, "each branch must capture its own event");
    let first: Value = serde_json::from_slice(&fs::read(&markers[0]).expect("marker should read"))
        .expect("marker should decode");
    let first_tip = match order {
        StackedBranchWriteOrder::UpperFirst => &new_upper,
        StackedBranchWriteOrder::LowerFirst => &split_tip,
    };
    assert_eq!(first["new_tips"], serde_json::json!([first_tip]));
    reanchoring_templates::assert_split_capture(
        &markers,
        SplitRefChange::UpdatedSibling,
        &trunk,
        &first_split,
        &split_tip,
        &new_upper,
    );
    reanchoring_templates::drain_markers(&fixture, &[&upper], CheckpointPlacement::BesideTrunk);
    reanchoring_templates::assert_split_anchors(
        &fixture,
        &upper,
        &trunk,
        &new_upper,
        &first_split,
        SplitReservationStage::Outstanding,
    );
    assert_dropping_split_preserves_checkpoint(
        &fixture,
        &upper,
        &trunk,
        &new_upper,
        &first_split,
        &editor,
    );
}

pub(super) fn split_checkpoint_survives_switching_the_issuing_checkout_before_board() {
    assert_split_survives_ref_change(SplitRefChange::SwitchedCheckout);
}

/// The split rebase itself: its stop, its two new commits and the rewrite its hooks capture.
fn assert_split_captures_ref_change(change: SplitRefChange) {
    let (fixture, state) = split_checkpoint_before_ref_change(change);
    let editor = fixture.worktrees.path().join("split-editor");
    reanchoring_templates::continue_split(&fixture, state, &editor, change);
}

/// From the finished split: reconciliation keeps each phase's accepted anchors.
fn assert_split_survives_ref_change(change: SplitRefChange) {
    let template = match change {
        SplitRefChange::ActiveRetention => CONTINUED_SPLIT_RETENTION,
        SplitRefChange::UpdatedSibling => CONTINUED_SPLIT_SIBLING,
        SplitRefChange::SwitchedCheckout => CONTINUED_SPLIT_SWITCHED,
    };
    let fixture = RewriteFixture::from_repository(template.instantiate());
    reanchoring_templates::drain_split(
        &fixture,
        reanchoring_templates::read_state(fixture.root()),
        change,
    );
}

pub(super) fn dropping_a_split_hunk_keeps_the_switched_checkout_checkpoint_outstanding() {
    assert_drained_checkpoint_survives_drop(DRAINED_SPLIT_SWITCHED_CHECKPOINT);
}

pub(super) fn dropping_a_split_hunk_keeps_the_retention_checkpoint_outstanding() {
    assert_drained_checkpoint_survives_drop(DRAINED_SPLIT_RETENTION_CHECKPOINT);
}

pub(super) fn dropping_a_split_hunk_keeps_the_updated_sibling_checkpoint_outstanding() {
    assert_drained_checkpoint_survives_drop(DRAINED_SPLIT_SIBLING_CHECKPOINT);
}

fn assert_drained_checkpoint_survives_drop(template: LedgerTemplate) {
    let fixture = RewriteFixture::from_repository(template.instantiate());
    let state: DrainedSplitCheckpointState = reanchoring_templates::read_state(fixture.root());
    let editor = fixture.worktrees.path().join("drop-editor");
    assert_dropping_split_preserves_checkpoint(
        &fixture,
        &state.checkpoint,
        &state.trunk,
        &state.protected_tip,
        &state.first_split,
        &editor,
    );
}

/// Prepare the checkpoint state whose ref change the live split will exercise.
fn split_checkpoint_before_ref_change(
    change: SplitRefChange,
) -> (RewriteFixture, SplitLowerCheckpointState) {
    match change {
        SplitRefChange::ActiveRetention => {
            let fixture = RewriteFixture::from_repository(
                SPLIT_LOWER_CHECKPOINT_ACTIVE_RETENTION.instantiate(),
            );
            let state = reanchoring_templates::read_state(fixture.root());
            (fixture, state)
        },
        SplitRefChange::UpdatedSibling => {
            let fixture = RewriteFixture::from_repository(
                SPLIT_LOWER_CHECKPOINT_UPDATED_SIBLING.instantiate(),
            );
            let state = reanchoring_templates::read_state(fixture.root());
            (fixture, state)
        },
        SplitRefChange::SwitchedCheckout => {
            let fixture = RewriteFixture::from_repository(
                SPLIT_LOWER_CHECKPOINT_SWITCHED_CHECKOUT.instantiate(),
            );
            let state = reanchoring_templates::read_state(fixture.root());
            (fixture, state)
        },
    }
}

/// Rebase the holder onto `base` and drop the first commit above it.
#[track_caller]
fn drop_first_rebased_commit(fixture: &RewriteFixture, editor: &Path, base: &str) {
    split_rebase::write_first_rebase_action(editor, "drop");
    let dropped = git_command(BERTH_EXECUTABLE)
        .args(["rebase", "-i", base])
        .env("GIT_SEQUENCE_EDITOR", editor)
        .current_dir(&fixture.holder)
        .bounded_output()
        .expect("the rebase should run");
    assert!(
        dropped.status.success(),
        "{}",
        String::from_utf8_lossy(&dropped.stderr)
    );
}

/// Losing S1 must preserve the accepted interval and block actual-trunk settlement.
fn assert_dropping_split_preserves_checkpoint(
    fixture: &RewriteFixture,
    id: &str,
    trunk: &str,
    protected_tip: &str,
    first_split: &str,
    editor: &Path,
) {
    drop_first_rebased_commit(fixture, editor, trunk);
    assert!(
        fs::read_to_string(fixture.holder.join("phase.txt"))
            .expect("rewritten phase should read")
            .starts_with("first=base\n")
    );
    reanchoring_templates::board(fixture.root());
    reanchoring_templates::assert_split_anchors(
        fixture,
        id,
        trunk,
        protected_tip,
        first_split,
        SplitReservationStage::Outstanding,
    );
    assert_eq!(retained_tip(fixture, id), protected_tip);
    GIT.run_without_hooks(fixture.root(), ["merge", "--quiet", "--ff-only", "holder"]);
    let observed = reanchoring_templates::board(fixture.root());
    assert_eq!(
        reanchoring_templates::snapshot(&observed, id)["lifecycle"]["stage"],
        "outstanding"
    );
    assert!(
        !fixtures::read_journal(fixture.root())
            .iter()
            .any(|event| { event["op"] == "release" && event["reservation_id"] == id }),
        "dropping the first protected hunk must never release the checkpoint"
    );
}

pub(super) fn unreadable_bypass_marker_does_not_block_rewrite_reconciliation() {
    let (fixture, id) = RewriteFixture::one_hunk_checkpoint();
    let rewrite_marker = fixture.deferred_amend("one", "base");
    let bypass_marker = fixture
        .root()
        .join(".git")
        .join(format!("{PENDING_PREFIX}unreadable.json"));
    fs::write(&bypass_marker, r#"{"cause":{"kind":"environment_override","bypassed_merge":"unreadable-marker-test"},"occurrence_time":{"status":"unavailable"}}"#)
        .expect("legacy bypass marker should write");
    fs::set_permissions(&bypass_marker, fs::Permissions::from_mode(0o000))
        .expect("legacy marker should become unreadable");
    let unreadable = fs::read(&bypass_marker);
    let output = run_berth(fixture.root(), &["board", "--json"]);
    fs::set_permissions(&bypass_marker, fs::Permissions::from_mode(0o600))
        .expect("legacy marker permissions should restore");
    assert_eq!(
        unreadable.expect_err("fixture must deny reads").kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let observed = json_output(&output);
    assert!(!rewrite_marker.exists());
    assert!(bypass_marker.exists());
    let notice = observed["payload"]["data"]["alerts"]["entries"]
        .as_array()
        .expect("board should list alerts")
        .iter()
        .find(|alert| alert["kind"] == "unrecorded_bypasses")
        .expect("unreadable bypass must retain its recovery notice");
    assert_eq!(notice["count"], 1, "{observed}");
    assert_eq!(
        observed["payload"]["data"]["recovered_bypasses_this_invocation"],
        serde_json::json!([])
    );
    assert_eq!(
        observed["payload"]["data"]["bypass_audit"]["entries"],
        serde_json::json!([])
    );
    reanchoring_templates::assert_latest_anchors(&fixture, &id, &fixture.head());
}

pub(super) fn transient_mapped_comparison_failure_preserves_the_rewrite_for_retry() {
    assert_transient_rewrite_failure_is_retryable(RewriteReadFailure::MappedComparison);
}

pub(super) fn transient_old_phase_read_failure_preserves_the_rewrite_for_retry() {
    assert_transient_rewrite_failure_is_retryable(RewriteReadFailure::OldPhaseRange);
}

pub(super) fn a_failed_read_of_the_rewritten_files_preserves_the_rewrite_for_retry() {
    assert_transient_rewrite_failure_is_retryable(RewriteReadFailure::RewrittenFiles);
}

pub(super) fn a_failed_read_of_the_lower_commits_preserves_the_rewrite_for_retry() {
    let (fixture, reanchoring_templates::SplitPhaseState { id, .. }) =
        RewriteFixture::released_phase(CHECKPOINT_ABOVE_LATER_COMMIT);
    let markers = fixtures::pending_markers(fixture.root());
    assert_eq!(
        markers.len(),
        1,
        "the rebase should leave one marker: {markers:?}"
    );
    assert_failed_rewrite_read_is_retried(
        &fixture,
        &id,
        &markers[0],
        RewriteReadFailure::LowerCommits,
    );
    assert_eq!(
        latest_phase_start(&fixture, &id),
        loose_refs::read_loose_ref(fixture.root(), "refs/heads/main")
    );
}

pub(super) fn created_commit_read_failure_errors_capture_without_writing_a_marker() {
    assert_capture_read_failure_writes_no_marker(CaptureReadFailure::CreatedCommits);
}

pub(super) fn unreadable_rebase_onto_errors_capture_without_writing_a_marker() {
    assert_capture_read_failure_writes_no_marker(CaptureReadFailure::RebaseOnto);
}

/// The operation boundary read that must fail without persisting partial capture.
#[derive(Clone, Copy)]
enum CaptureReadFailure {
    CreatedCommits,
    RebaseOnto,
}

fn assert_capture_read_failure_writes_no_marker(failure: CaptureReadFailure) {
    let fixture = RewriteFixture::from_repository(SPLIT_OUTSTANDING_PHASE.instantiate());
    let reanchoring_templates::SplitPhaseState { id, old_tip } =
        reanchoring_templates::read_state(fixture.root());
    let editor = fixture.worktrees.path().join("capture-failure-editor");
    split_rebase::write_first_rebase_action(&editor, "edit");
    SplitWorkflow::InteractiveRebase.stop_before_split(&fixture, &editor);
    fixture.commit("one", "base");
    fixture.commit("one", "two");
    let mapped_tip = fixture.head();
    let wrapper_directory = tempdir().expect("Git wrapper directory should exist");
    let failure_log = wrapper_directory.path().join("failed-capture-read");
    write_capture_git_wrapper(wrapper_directory.path());
    let original_path = std::env::var_os("PATH").expect("PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(wrapper_directory.path().to_path_buf())
            .chain(std::env::split_paths(&original_path)),
    )
    .expect("wrapped PATH should join");
    let berth_wrapper = write_capture_berth_wrapper(wrapper_directory.path());
    let hook_failures = wrapper_directory.path().join("hook-failures");
    let administrative_directory = GIT.stdout(&fixture.holder, ["rev-parse", "--absolute-git-dir"]);
    let onto = Path::new(&administrative_directory).join("rebase-merge/onto");
    let failing_read = match failure {
        CaptureReadFailure::CreatedCommits => "created",
        CaptureReadFailure::RebaseOnto => "onto",
    };
    let continued = git_command(
        berth_wrapper
            .to_str()
            .expect("wrapper path should be UTF-8"),
    )
    .args(["rebase", "--continue"])
    .current_dir(&fixture.holder)
    .env("GIT_EDITOR", "true")
    .env("CARGO_BERTH_TEST_CAPTURE_PATH", wrapped_path)
    .env("CARGO_BERTH_TEST_REAL_BERTH", BERTH_EXECUTABLE)
    .env("CARGO_BERTH_TEST_HOOK_FAILURES", &hook_failures)
    .env("CARGO_BERTH_TEST_REAL_GIT", super::git_binary())
    .env("CARGO_BERTH_TEST_MAPPED_TIP", &mapped_tip)
    .env("CARGO_BERTH_TEST_REWRITE_FAILURE_LOG", &failure_log)
    .env("CARGO_BERTH_TEST_CAPTURE_FAILURE", failing_read)
    .env("CARGO_BERTH_TEST_REBASE_ONTO", &onto)
    .bounded_output()
    .expect("rebase continuation with failing capture should run");
    assert!(
        failure_log.is_file(),
        "the committed hook must attempt the failed read: {}",
        String::from_utf8_lossy(&continued.stderr)
    );
    assert!(
        fs::read_to_string(&hook_failures)
            .expect("capture must fail the hook invocation")
            .contains("committed")
    );
    assert!(
        continued.status.success(),
        "a committed hook cannot undo Git's completed rewrite"
    );
    let denied = IoError::from_raw_os_error(libc::EACCES).to_string();
    let diagnostic = match failure {
        CaptureReadFailure::CreatedCommits => "injected created-commit capture read failure",
        CaptureReadFailure::RebaseOnto => denied.as_str(),
    };
    assert!(
        String::from_utf8_lossy(&continued.stderr).contains(diagnostic),
        "capture must report the read error: {}",
        String::from_utf8_lossy(&continued.stderr)
    );
    assert!(
        fixtures::pending_markers(fixture.root()).is_empty(),
        "failed capture must not store an empty created set"
    );
    assert_eq!(retained_tip(&fixture, &id), old_tip);
    assert!(
        !fixtures::read_journal(fixture.root())
            .iter()
            .any(|event| { event["op"] == "resnapshot" && event["reservation_id"] == id })
    );
}

/// Fail only the operation-defined created range, including an explicit git directory.
fn write_capture_git_wrapper(directory: &Path) {
    let wrapper = directory.join("git");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
case "$CARGO_BERTH_TEST_CAPTURE_FAILURE $* " in
    created*" rev-list --ignore-missing $CARGO_BERTH_TEST_MAPPED_TIP --not "*)
        printf '%s\n' "$*" >> "$CARGO_BERTH_TEST_REWRITE_FAILURE_LOG"
        printf '%s\n' 'injected created-commit capture read failure' >&2
        exit 128
        ;;
esac
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#,
    )
    .expect("capture Git wrapper should write");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))
        .expect("capture Git wrapper should execute");
}

/// Make the onto unreadable only to the hook, then restore it for Git's own reads.
fn write_capture_berth_wrapper(directory: &Path) -> PathBuf {
    // Git prepends its own exec directory to PATH before invoking hooks. Restore
    // the injector at the executable boundary while retaining the managed script.
    let berth_wrapper = directory.join("cargo-berth");
    fs::write(
        &berth_wrapper,
        r#"#!/bin/sh
PATH="$CARGO_BERTH_TEST_CAPTURE_PATH"
export PATH
deny_onto=false
case "$CARGO_BERTH_TEST_CAPTURE_FAILURE $*" in
    onto*committed*)
        chmod 000 "$CARGO_BERTH_TEST_REBASE_ONTO" || exit 98
        if [ -r "$CARGO_BERTH_TEST_REBASE_ONTO" ]; then exit 99; fi
        printf '%s\n' 'onto is unreadable' >> "$CARGO_BERTH_TEST_REWRITE_FAILURE_LOG"
        deny_onto=true
        ;;
esac
"$CARGO_BERTH_TEST_REAL_BERTH" "$@"
result=$?
if "$deny_onto"; then chmod 644 "$CARGO_BERTH_TEST_REBASE_ONTO"; fi
if [ "$result" -ne 0 ]; then
    printf '%s %s\n' "$result" "$*" >> "$CARGO_BERTH_TEST_HOOK_FAILURES"
fi
exit "$result"
"#,
    )
    .expect("managed executable wrapper should write");
    fs::set_permissions(&berth_wrapper, fs::Permissions::from_mode(0o755))
        .expect("managed executable wrapper should execute");
    berth_wrapper
}

/// The Git observation withheld during exactly one reconciliation invocation.
#[derive(Clone, Copy)]
enum RewriteReadFailure {
    MappedComparison,
    OldPhaseRange,
    RewrittenFiles,
    LowerCommits,
}

fn assert_transient_rewrite_failure_is_retryable(failure: RewriteReadFailure) {
    let (fixture, id) = RewriteFixture::one_hunk_checkpoint();
    let marker = fixture.deferred_amend("one", "base");
    assert_failed_rewrite_read_is_retried(&fixture, &id, &marker, failure);
    reanchoring_templates::assert_latest_anchors(&fixture, &id, &fixture.head());
}

/// Write a `git` program that fails one selected read and passes the others to Git.
fn write_git_with_failed_rewrite_read(wrapper: &Path) {
    fs::write(wrapper, r#"#!/bin/sh
if [ "$1" = "--no-optional-locks" ]; then
    fail_read=false
    case "$CARGO_BERTH_TEST_REWRITE_READ_FAILURE" in
        comparison)
            if [ "$2" = "merge-base" ] && [ "$3" != "--is-ancestor" ] && [ "$4" = "$CARGO_BERTH_TEST_MAPPED_TIP" ]; then
                fail_read=true
            fi
            ;;
        old_phase)
            if [ "$2" = "rev-list" ] && [ "$3" = "--reverse" ] && [ "$4" = "--topo-order" ] && [ "$5" = "$CARGO_BERTH_TEST_OLD_PHASE_RANGE" ]; then
                fail_read=true
            fi
            ;;
        rewritten_files)
            case "$* " in
                *cargo-berth-range-commit*"..$CARGO_BERTH_TEST_MAPPED_TIP "*) fail_read=true ;;
            esac
            ;;
        lower_commits)
            if [ "$2" = "rev-list" ] && [ "$4" = "^$CARGO_BERTH_TEST_OLD_PHASE_START" ]; then
                fail_read=true
            fi
            ;;
    esac
    if [ "$fail_read" = true ]; then
        printf '%s\n' "$*" >> "$CARGO_BERTH_TEST_REWRITE_FAILURE_LOG"
        printf '%s\n' 'injected transient rewrite read failure' >&2
        exit 128
    fi
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#).expect("Git wrapper should write");
    fs::set_permissions(wrapper, fs::Permissions::from_mode(0o755))
        .expect("Git wrapper should execute");
}

fn first_parent(fixture: &RewriteFixture, commit: &str) -> String {
    GIT.stdout(fixture.root(), ["rev-parse", &format!("{commit}^")])
}

/// Run the board with one failed read of the rewrite of the commits after `phase_start` up to
/// `old_tip`.
fn board_with_failed_rewrite_read(
    fixture: &RewriteFixture,
    phase_start: &str,
    old_tip: &str,
    failure: RewriteReadFailure,
) {
    let wrapper_directory = tempdir().expect("Git wrapper directory should exist");
    write_git_with_failed_rewrite_read(&wrapper_directory.path().join("git"));
    let failure_log = wrapper_directory.path().join("failed-rewrite-read");
    let original_path = std::env::var_os("PATH").expect("PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(wrapper_directory.path().to_path_buf())
            .chain(std::env::split_paths(&original_path)),
    )
    .expect("wrapped PATH should join");
    let failing_read = match failure {
        RewriteReadFailure::MappedComparison => "comparison",
        RewriteReadFailure::OldPhaseRange => "old_phase",
        RewriteReadFailure::RewrittenFiles => "rewritten_files",
        RewriteReadFailure::LowerCommits => "lower_commits",
    };
    let failed = berth_command(BERTH_EXECUTABLE)
        .args(["board", "--json"])
        .current_dir(fixture.root())
        .env("PATH", wrapped_path)
        .env("CARGO_BERTH_TEST_REAL_GIT", super::git_binary())
        .env("CARGO_BERTH_TEST_MAPPED_TIP", fixture.head())
        .env(
            "CARGO_BERTH_TEST_OLD_PHASE_RANGE",
            format!("{phase_start}..{old_tip}"),
        )
        .env("CARGO_BERTH_TEST_OLD_PHASE_START", phase_start)
        .env("CARGO_BERTH_TEST_REWRITE_READ_FAILURE", failing_read)
        .env("CARGO_BERTH_TEST_REWRITE_FAILURE_LOG", &failure_log)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove("CARGO_BERTH_SESSION_ID")
        .env_remove("CARGO_BERTH_BYPASS")
        .bounded_output()
        .expect("board with failed rewrite read should run");
    assert!(
        failure_log.is_file(),
        "fixture must fail the selected rewrite read: {failing_read}"
    );
    assert!(
        failed.status.success(),
        "{} {}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
}

/// Run the board with one failed read. The checkpoint and `marker` stay. The next board moves the
/// checkpoint.
fn assert_failed_rewrite_read_is_retried(
    fixture: &RewriteFixture,
    id: &str,
    marker: &Path,
    failure: RewriteReadFailure,
) {
    let old_tip = retained_tip(fixture, id);
    let phase_start = first_parent(fixture, &old_tip);
    board_with_failed_rewrite_read(fixture, &phase_start, &old_tip, failure);
    assert!(
        marker.exists(),
        "an unavailable comparison must remain retryable"
    );
    assert_eq!(retained_tip(fixture, id), old_tip);
    let pending: Value =
        serde_json::from_slice(&fs::read(marker).expect("deferred marker should read"))
            .expect("deferred marker should decode");
    assert!(
        pending.get("completed_subjects").is_none()
            || pending["completed_subjects"] == serde_json::json!([]),
        "a failed comparison must not complete its subject: {pending}"
    );
    reanchoring_templates::board(fixture.root());
    assert!(
        !marker.exists(),
        "successful retry must complete the marker"
    );
}

/// Released subjects may stop consuming maps once a full actual-trunk proof exists.
fn assert_final_checkpoint(fixture: &RewriteFixture, id: &str, tip: &str, trunk: &str) {
    let events = fixtures::read_journal(fixture.root());
    let accepted = events
        .iter()
        .rev()
        .find(|event| {
            event["op"] == "resnapshot"
                && event["reservation_id"] == id
                && event["snapshot"]["stage"] == "outstanding"
        })
        .expect("each checkpoint should have accepted anchors before integration");
    if accepted["snapshot"]["protected_tip"] == tip {
        reanchoring_templates::assert_latest_anchors(fixture, id, tip);
    } else {
        let release = events
            .iter()
            .find(|event| event["op"] == "release" && event["reservation_id"] == id)
            .expect("a checkpoint that stops mapping must already be settled");
        assert_eq!(
            release["disposition"],
            serde_json::json!({"kind": "rewritten_integration", "evidence": trunk})
        );
    }
}

fn retained_tip(fixture: &RewriteFixture, id: &str) -> String {
    loose_refs::read_loose_ref(fixture.root(), &format!("{RETENTION_REF_PREFIX}{id}"))
}

/// Both relocated copies must preserve reservation ownership and replay pending rewrites.
pub(super) fn two_rebase_history_copies_keep_owners_and_drain_their_markers() {
    let first_copy = RewriteFixture::from_repository(TWO_REBASE_HISTORY.instantiate());
    let second_copy = RewriteFixture::from_repository(TWO_REBASE_HISTORY.instantiate());
    for path in [
        ".git/cargo-berth/repo-instance-id",
        ".git/cargo-berth-worktree-id",
        ".git/worktrees/fixture-holder/cargo-berth-worktree-id",
    ] {
        let first_identity = fs::read_to_string(first_copy.root().join(path))
            .expect("first copy identity should read");
        let second_identity = fs::read_to_string(second_copy.root().join(path))
            .expect("second copy identity should read");
        assert_ne!(first_identity, second_identity, "copies must renew {path}");
    }
    for fixture in [first_copy, second_copy] {
        let history: TwoRebaseHistoryState = reanchoring_templates::read_state(fixture.root());
        assert!(
            !fixtures::pending_markers(fixture.root()).is_empty(),
            "the copied rewrite must still need reconciliation"
        );
        let checked = super::run_berth_with_run(
            &fixture.holder,
            &["check", "file:phase.txt", "--json"],
            super::FIRST_RUN,
        );
        assert!(
            checked.status.success(),
            "copied holder ownership should validate: {} {}",
            String::from_utf8_lossy(&checked.stdout),
            String::from_utf8_lossy(&checked.stderr)
        );
        reanchoring_templates::drain_markers(
            &fixture,
            &[&history.first, &history.second],
            CheckpointPlacement::BesideTrunk,
        );
        assert_eq!(
            fixtures::pending_markers(fixture.root()),
            [] as [std::path::PathBuf; 0]
        );
        reanchoring_templates::assert_latest_anchors(
            &fixture,
            &history.first,
            &history.earlier_tip,
        );
        reanchoring_templates::assert_latest_anchors(&fixture, &history.second, &history.final_tip);
    }
}
