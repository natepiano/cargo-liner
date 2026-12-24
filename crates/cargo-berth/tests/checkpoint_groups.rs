#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Release tests for claims that share a checkpoint start.

use std::fs;
use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::CLAUDE_CODE_SESSION_ENVIRONMENT;
use cargo_berth_test_support::CommandDeadlineExt as _;
use cargo_berth_test_support::FIRST_RUN;
use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::GitDriver;
use cargo_berth_test_support::IntegrationRepository;
use cargo_berth_test_support::OptionalLocks;
use cargo_berth_test_support::assert_reservation_open;
use cargo_berth_test_support::assert_success;
use cargo_berth_test_support::berth_command;
use cargo_berth_test_support::json;
use serde_json::Value;
use tempfile::TempDir;
use tempfile::tempdir;

const BERTH: &str = env!("CARGO_BIN_EXE_cargo-berth");
const CLAIM_SESSION: &str = "widget.2026-12-14.12:13:07";
const PLAIN_SESSION: &str = "9ee6e5e4-3643-40d6-a006-ad72b92068ab";
const OTHER_PLAIN_SESSION: &str = "f08da3d7-5a71-4344-823a-2a748df480be";
/// The later claim holds the file of the earlier claim and one more file.
const OVERLAPPING_CLAIMS: [(&str, &[&str]); 2] = [
    (CLAIM_SESSION, &["file:a.rs"]),
    ("builder.2026-12-14.12:13:08", &["file:a.rs", "file:b.rs"]),
];
/// The commit of `a.rs` and `b.rs` fits the second claim and changes a file of each one.
const THREE_CLAIMS: [(&str, &[&str]); 3] = [
    OVERLAPPING_CLAIMS[0],
    OVERLAPPING_CLAIMS[1],
    ("painter.2026-12-14.12:13:09", &["file:b.rs"]),
];
/// Three claims that share no file.
const SEPARATE_CLAIMS: [(&str, &[&str]); 3] = [
    OVERLAPPING_CLAIMS[0],
    ("builder.2026-12-14.12:13:08", &["file:b.rs"]),
    ("painter.2026-12-14.12:13:09", &["file:c.rs"]),
];
const GIT: GitDriver = GitDriver {
    executable:          BERTH,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &["CARGO_BERTH_RUN", "CARGO_BERTH_SESSION_ID"],
};

/// A merge into the phase branch, after the commit of the claims.
#[derive(Clone, Copy)]
enum PhaseMerge {
    /// Git merges the target with no conflict.
    TargetWithoutConflict,
    /// The target changed the claimed file too.
    TargetWithConflict,
    /// The unit changes a file of the target that no claim holds.
    TargetWithHandEdit,
    /// The merged branch is not on the target.
    OtherBranch,
}

/// The work of the first claim when the second claim starts.
#[derive(Clone, Copy)]
enum FirstWork {
    Pending,
    OnTarget,
    OnTargetWithNewEdit,
}

#[test]
fn later_selection_preserves_checkpoint_group_from_claims() {
    let (repository, [first, second]) = shared_checkpoint_start(CLAIM_SESSION);
    let root = repository.path();
    let selector = "handoff.2026-12-14.12:13:08";
    let selected = berth(
        root,
        &["check", "--reservation", &first, "file:a.rs", "--json"],
        selector,
    );
    assert_success(&selected);
    assert!(events(root).iter().any(|event| {
        event["op"] == "select_session_reservation"
            && event["reservation_id"] == first
            && event["session_id"] == selector
    }));

    for id in [&first, &second] {
        let checkpoint = berth(root, &["release", id, "--json"], selector);
        assert_reservation_open(&checkpoint);
        assert_eq!(
            json(&checkpoint)["payload"]["data"]["status"],
            "checkpointed"
        );
    }

    GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);
    for id in [&first, &second] {
        let release = berth(root, &["release", id, "--json"], selector);
        assert_success(&release);
        assert_eq!(json(&release)["status"], "integrated");
    }
    let journal = events(root);
    for id in [&first, &second] {
        assert!(
            journal
                .iter()
                .any(|event| { event["op"] == "release" && event["reservation_id"] == *id })
        );
    }
}

#[test]
fn checkpoint_groups_keep_unrelated_units_separate() {
    let (repository, [first, second]) = shared_checkpoint_start("builder.2026-12-14.12:13:08");
    let root = repository.path();

    let commit = GIT.stdout(root, ["rev-parse", "HEAD"]);
    for (id, owner, path) in [(&first, &second, "b.rs"), (&second, &first, "a.rs")] {
        let release = berth(root, &["release", id, "--json"], CLAIM_SESSION);
        let response = json(&release);
        assert_eq!(release.status.code(), Some(5), "{response:#}");
        assert_eq!(
            response["message"],
            format!(
                "Cannot prove a separate checkpoint for reservation {id}. The reservation remains active. Cannot prove ownership of path {path:?} in commit {commit}. Reservation {owner} protects this path. The target is `main`. Separate the changes in {commit} in claim order. Run the commands in this worktree. It must have no uncommitted changes. Replace <new-branch> with an unused branch name. Stop if any command fails. Exit code 8 from the last command is the correct result: the checkpoint is saved, and the reservation stays open. Check for changes with `git status --short`. The `git restore` steps overwrite uncommitted changes, even in files that this commit does not change.\n1. `git switch -c <new-branch> {base}`\n2. `git restore --source={commit} --staged --worktree -- ':(top,literal)a.rs'`\n3. `git commit -C {commit}`\n4. `git restore --source={commit} --staged --worktree -- :/`\n5. `git commit -C {commit}`\n6. `cargo-berth release {id}`",
                base = GIT.stdout(root, ["rev-parse", "HEAD^"]),
            )
        );
    }
    assert!(
        events(root)
            .iter()
            .all(|event| { !matches!(event["op"].as_str(), Some("checkpoint" | "release")) })
    );
}

#[test]
fn an_older_plain_session_of_one_run_does_not_stop_the_release() {
    let (repository, [first, second]) = shared_start([PLAIN_SESSION, OTHER_PLAIN_SESSION]);
    let root = repository.path();

    for id in [&second, &first] {
        let release = berth(root, &["release", id, "--json"], OTHER_PLAIN_SESSION);
        assert_reservation_open(&release);
        assert_eq!(json(&release)["payload"]["data"]["status"], "checkpointed");
    }
}

/// A phase claims under its work name, and later edits claim under the plain session ID of the same
/// agent. One commit holds the work of all the claims, and the last claim holds a file of the
/// first.
#[test]
fn later_plain_session_claims_do_not_stop_the_release_of_a_named_phase() {
    let repository = phase_repository();
    let root = repository.path();
    let claim = |selected| claim_from_claude_code(root, PLAIN_SESSION, selected);
    let first = claim((CLAIM_SESSION, &["file:a.rs"]));
    commit_file(root, "a.rs");
    let later = [
        ("widget.2026-12-14.12:13:09", &["file:b.rs"][..]),
        (PLAIN_SESSION, &["file:c.rs"]),
        (PLAIN_SESSION, &["file:a.rs"]),
    ]
    .map(claim);
    fs::write(root.join("c.rs"), "// Later edit.\n").expect("write c.rs");
    GIT.run(root, ["add", "c.rs"]);
    commit_both_files(root);
    let commit = GIT.stdout(root, ["rev-parse", "HEAD"]);

    for id in later.iter().chain([&first]) {
        let release = berth(root, &["release", id, "--json"], CLAIM_SESSION);
        assert_reservation_open(&release);
        let data = &json(&release)["payload"]["data"];
        assert_eq!(data["status"], "checkpointed");
        assert_eq!(data["protected_tip"], commit);
    }

    GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);
    for id in later.iter().chain([&first]) {
        let release = berth(root, &["release", id, "--json"], CLAIM_SESSION);
        assert_success(&release);
        assert_eq!(json(&release)["status"], "integrated");
    }
}

/// Another Claude Code session claims in the same run and worktree as a named phase. One commit
/// changes a file of each claim.
#[test]
fn a_plain_claim_of_another_session_stops_the_release_of_a_named_phase() {
    let repository = phase_repository();
    let root = repository.path();
    let phase = claim_from_claude_code(root, PLAIN_SESSION, (CLAIM_SESSION, &["file:a.rs"]));
    let other = claim_from_claude_code(
        root,
        OTHER_PLAIN_SESSION,
        (OTHER_PLAIN_SESSION, &["file:b.rs"]),
    );
    commit_both_files(root);

    for (id, session, holder, path) in [
        (&phase, CLAIM_SESSION, &other, "b.rs"),
        (&other, OTHER_PLAIN_SESSION, &phase, "a.rs"),
    ] {
        let release = berth(root, &["release", id, "--json"], session);
        let response = json(&release);
        assert_eq!(release.status.code(), Some(5), "{response:#}");
        let message = response["message"].as_str().expect("read the refusal");
        assert!(
            message.contains(&format!("Cannot prove ownership of path {path:?}")),
            "{message}"
        );
        assert!(
            message.contains(&format!("Reservation {holder} protects this path.")),
            "{message}"
        );
        assert!(!has_ended(root, id));
    }
}

/// The commit fits the scopes of the later claim, but it also changes the file of the first claim.
#[test]
fn a_release_protects_its_file_in_a_commit_that_fits_a_sibling() {
    let (repository, ids) = shared_start_with_scopes(OVERLAPPING_CLAIMS);
    let root = repository.path();
    let commit = GIT.stdout(root, ["rev-parse", "HEAD"]);

    for id in &ids {
        let release = berth(root, &["release", id, "--json"], CLAIM_SESSION);
        assert_reservation_open(&release);
        let data = &json(&release)["payload"]["data"];
        assert_eq!(data["status"], "checkpointed");
        assert_eq!(data["protected_tip"], commit);
    }

    GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);
    for id in &ids {
        let release = berth(root, &["release", id, "--json"], CLAIM_SESSION);
        assert_success(&release);
        assert_eq!(json(&release)["status"], "integrated");
    }
}

/// A second claim of the same unit does not change the owner of the commit.
#[test]
fn a_release_of_a_group_protects_a_commit_that_fits_a_sibling() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, _, _] = claim_and_commit(
        root,
        [
            (CLAIM_SESSION, &["file:a.rs"]),
            ("widget.2026-12-14.12:13:09", &["file:c.rs"]),
            OVERLAPPING_CLAIMS[1],
        ],
    );

    let release = berth(root, &["release", &first, "--json"], CLAIM_SESSION);

    assert_reservation_open(&release);
    assert_eq!(
        json(&release)["payload"]["data"]["protected_tip"],
        GIT.stdout(root, ["rev-parse", "HEAD"])
    );
}

/// The tip of the first claim is its last commit, not the later commit of the sibling.
#[test]
fn a_release_stops_before_a_later_commit_of_only_the_sibling() {
    let (repository, [first, _]) = shared_start_with_scopes(OVERLAPPING_CLAIMS);
    let root = repository.path();
    let shared_commit = GIT.stdout(root, ["rev-parse", "HEAD"]);
    fs::write(root.join("b.rs"), "// Later work of the sibling.\n").expect("write b.rs");
    GIT.run_without_hooks(root, ["commit", "--quiet", "--all", "-m", "Sibling work"]);

    let release = berth(root, &["release", &first, "--json"], CLAIM_SESSION);

    assert_reservation_open(&release);
    assert_eq!(
        json(&release)["payload"]["data"]["protected_tip"],
        shared_commit
    );
}

/// Each of three claims with one start holds a file of the commit.
#[test]
fn a_commit_stays_reserved_for_each_of_three_claims_until_it_lands() {
    let repository = phase_repository();
    let root = repository.path();
    let ids = claim_and_commit(root, THREE_CLAIMS);
    let commit = GIT.stdout(root, ["rev-parse", "HEAD"]);

    for id in &ids {
        let release = berth(root, &["release", id, "--json"], CLAIM_SESSION);
        assert_reservation_open(&release);
        let data = &json(&release)["payload"]["data"];
        assert_eq!(data["status"], "checkpointed");
        assert_eq!(data["protected_tip"], commit);
    }
}

#[test]
fn three_claims_end_when_all_their_work_is_on_the_target() {
    let repository = phase_repository();
    let root = repository.path();
    let ids = claim_and_commit(root, THREE_CLAIMS);
    GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);

    for id in &ids {
        let release = berth(root, &["release", id, "--json"], CLAIM_SESSION);
        assert_success(&release);
        assert_eq!(json(&release)["status"], "integrated");
    }
}

/// The commits follow the order of the claims, so each claim protects its own last commit.
#[test]
fn three_claims_with_separate_files_each_protect_their_own_commit() {
    let repository = phase_repository();
    let root = repository.path();
    let ids = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    let commits = ["a.rs", "b.rs", "c.rs"].map(|file| commit_file(root, file));

    for (id, commit) in ids.iter().zip(&commits) {
        let release = berth(root, &["release", id, "--json"], CLAIM_SESSION);
        assert_reservation_open(&release);
        assert_eq!(&json(&release)["payload"]["data"]["protected_tip"], commit);
    }
}

/// Only the last commit is not on the target, so only its claim stays reserved.
#[test]
fn three_claims_keep_only_the_claim_of_the_commit_that_has_not_landed() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, second, third] = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    let [_, landed, pending] = ["a.rs", "b.rs", "c.rs"].map(|file| commit_file(root, file));
    GIT.run_without_hooks(root, ["branch", "--force", "main", &landed]);

    for id in [first, second] {
        let release = berth(root, &["release", &id, "--json"], CLAIM_SESSION);
        assert_success(&release);
        assert_eq!(json(&release)["status"], "integrated");
    }
    let release = berth(root, &["release", &third, "--json"], CLAIM_SESSION);
    assert_reservation_open(&release);
    assert_eq!(json(&release)["payload"]["data"]["protected_tip"], pending);
}

/// Later work of the first claim after a commit of only the last one has no single range.
#[test]
fn three_claims_refuse_work_in_the_opposite_order() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, _, _] = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    let last_claim_commit = commit_file(root, "c.rs");
    commit_file(root, "a.rs");

    let release = berth(root, &["release", &first, "--json"], CLAIM_SESSION);

    let response = json(&release);
    assert_eq!(release.status.code(), Some(5), "{response:#}");
    let message = response["message"].as_str().expect("read the refusal");
    assert!(message.contains(&last_claim_commit), "{message}");
}

/// The end of the first claim does not end the claim of the sibling.
#[test]
fn a_landed_commit_ends_the_first_claim_and_keeps_its_sibling_active() {
    let (repository, [first, second]) = shared_start_with_scopes(OVERLAPPING_CLAIMS);
    let root = repository.path();
    GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);

    let release = berth(root, &["release", &first, "--json"], CLAIM_SESSION);
    assert_success(&release);
    assert_eq!(json(&release)["status"], "integrated");
    assert!(
        events(root)
            .iter()
            .all(|event| event["op"] != "release" || event["reservation_id"] == first)
    );

    fs::write(root.join("b.rs"), "// Later work of the sibling.\n").expect("write b.rs");
    GIT.run_without_hooks(root, ["commit", "--quiet", "--all", "-m", "Sibling work"]);
    let release = berth(root, &["release", &second, "--json"], CLAIM_SESSION);
    assert_reservation_open(&release);
    assert_eq!(
        json(&release)["payload"]["data"]["protected_tip"],
        GIT.stdout(root, ["rev-parse", "HEAD"])
    );
}

/// The second claim starts at the first claim's commit, and a later commit changes the file of
/// both.
#[test]
fn a_later_start_does_not_take_a_commit_from_the_first_claim() {
    for first_work in [FirstWork::Pending, FirstWork::OnTargetWithNewEdit] {
        let (repository, [first, _]) = different_starts(first_work);
        let root = repository.path();
        commit_both_files(root);
        let shared_commit = GIT.stdout(root, ["rev-parse", "HEAD"]);

        let release = berth(root, &["release", &first, "--json"], CLAIM_SESSION);

        let response = json(&release);
        assert_eq!(release.status.code(), Some(5), "{response:#}");
        let message = response["message"].as_str().expect("read the refusal");
        assert!(message.contains(&shared_commit), "{message}");
        assert!(!has_ended(root, &first));
    }
}

/// The first claim ends when the second one starts, so the later commit is work of only the second.
#[test]
fn a_finished_first_claim_leaves_a_later_commit_to_the_second() {
    let (repository, [first, second]) = different_starts(FirstWork::OnTarget);
    let root = repository.path();
    assert!(has_ended(root, &first), "the claim ends before the commit");
    commit_both_files(root);

    let release = berth(
        root,
        &["release", &second, "--json"],
        OVERLAPPING_CLAIMS[1].0,
    );

    assert_reservation_open(&release);
    assert_eq!(
        json(&release)["payload"]["data"]["protected_tip"],
        GIT.stdout(root, ["rev-parse", "HEAD"])
    );
}

/// The files that a merge of the target brings are not work of the claims.
#[test]
fn a_merge_of_the_target_needs_no_owner() {
    assert_first_claim_protects_the_merge(PhaseMerge::TargetWithoutConflict);
}

#[test]
fn a_conflict_in_a_claimed_file_needs_no_other_owner() {
    assert_first_claim_protects_the_merge(PhaseMerge::TargetWithConflict);
}

#[test]
fn a_hand_edit_in_a_merge_of_the_target_needs_an_owner() {
    assert_merge_needs_owners(PhaseMerge::TargetWithHandEdit, &["c.rs"]);
}

#[test]
fn a_merge_of_work_that_is_not_on_the_target_needs_an_owner() {
    assert_merge_needs_owners(PhaseMerge::OtherBranch, &["c.rs", "d.rs"]);
}

#[test]
fn one_claim_protects_a_commit_with_other_files() {
    let repository = phase_repository();
    let root = repository.path();
    let [id] = claim_and_commit(root, [(CLAIM_SESSION, &["file:a.rs"])]);

    let release = berth(root, &["release", &id, "--json"], CLAIM_SESSION);

    assert_reservation_open(&release);
    assert_eq!(
        json(&release)["payload"]["data"]["protected_tip"],
        GIT.stdout(root, ["rev-parse", "HEAD"])
    );
}

fn shared_checkpoint_start(second_session: &str) -> (TempDir, [String; 2]) {
    shared_start([CLAIM_SESSION, second_session])
}

fn shared_start(sessions: [&str; 2]) -> (TempDir, [String; 2]) {
    shared_start_with_scopes([(sessions[0], &["file:a.rs"]), (sessions[1], &["file:b.rs"])])
}

fn shared_start_with_scopes(claims: [(&str, &[&str]); 2]) -> (TempDir, [String; 2]) {
    let repository = phase_repository();
    let root = repository.path();
    let ids = claim_and_commit(root, claims);
    assert_ne!(ids[0], ids[1]);
    (repository, ids)
}

fn assert_first_claim_protects_the_merge(merge: PhaseMerge) {
    let (repository, [first, _]) = merged_shared_start(merge);
    let root = repository.path();

    let release = berth(root, &["release", &first, "--json"], CLAIM_SESSION);

    assert_reservation_open(&release);
    assert_eq!(
        json(&release)["payload"]["data"]["protected_tip"],
        GIT.stdout(root, ["rev-parse", "HEAD"])
    );
}

fn assert_merge_needs_owners(merge: PhaseMerge, unowned: &[&str]) {
    let (repository, [first, _]) = merged_shared_start(merge);
    let root = repository.path();

    let release = berth(root, &["release", &first, "--json"], CLAIM_SESSION);

    let response = json(&release);
    assert_eq!(release.status.code(), Some(5), "{response:#}");
    let message = response["message"].as_str().expect("read the refusal");
    for path in ["c.rs", "d.rs"] {
        assert_eq!(message.contains(path), unowned.contains(&path), "{message}");
    }
    assert!(!has_ended(root, &first));
}

/// Commit the work of two claims with one start, then merge a branch with `c.rs` and `d.rs`.
fn merged_shared_start(merge: PhaseMerge) -> (TempDir, [String; 2]) {
    let (repository, ids) = shared_start_with_scopes(OVERLAPPING_CLAIMS);
    let root = repository.path();
    let merged = match merge {
        PhaseMerge::OtherBranch => "other",
        PhaseMerge::TargetWithoutConflict
        | PhaseMerge::TargetWithConflict
        | PhaseMerge::TargetWithHandEdit => "main",
    };
    let files: &[&str] = match merge {
        PhaseMerge::TargetWithConflict => &["a.rs", "c.rs", "d.rs"],
        PhaseMerge::TargetWithoutConflict
        | PhaseMerge::TargetWithHandEdit
        | PhaseMerge::OtherBranch => &["c.rs", "d.rs"],
    };
    GIT.run_without_hooks(
        root,
        ["switch", "--quiet", "--force-create", merged, "main"],
    );
    for file in files {
        fs::write(root.join(file), "// Work of the branch.\n").expect("write the file");
    }
    GIT.run(root, ["add", "."]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "Branch work"]);
    GIT.run_without_hooks(root, ["switch", "--quiet", "phase"]);
    // The merge keeps the target side of a conflict, so the claimed file changes.
    GIT.run_without_hooks(
        root,
        ["merge", "--quiet", "--no-edit", "-X", "theirs", merged],
    );
    if matches!(merge, PhaseMerge::TargetWithHandEdit) {
        fs::write(root.join("c.rs"), "// Hand edit in the merge.\n").expect("write c.rs");
        GIT.run_without_hooks(root, ["commit", "--quiet", "--all", "--amend", "--no-edit"]);
    }
    (repository, ids)
}

fn phase_repository() -> TempDir {
    let repository = tempdir().expect("create the repository folder");
    let root = repository.path();
    IntegrationRepository::build_main_template(root, BERTH);
    GIT.run_without_hooks(root, ["switch", "--quiet", "-c", "phase"]);
    repository
}

/// Claim each scope list, then commit `a.rs` and `b.rs` together.
fn claim_and_commit<const CLAIMS: usize>(
    root: &Path,
    claims: [(&str, &[&str]); CLAIMS],
) -> [String; CLAIMS] {
    let ids = claims.map(|selected| claim(root, selected));
    commit_both_files(root);
    ids
}

/// Start the second claim at the first claim's commit.
fn different_starts(first_work: FirstWork) -> (TempDir, [String; 2]) {
    let repository = phase_repository();
    let root = repository.path();
    let [first_claim, second_claim] = OVERLAPPING_CLAIMS;
    let first = claim(root, first_claim);
    fs::write(root.join("a.rs"), "// Work of the first claim.\n").expect("write a.rs");
    GIT.run(root, ["add", "a.rs"]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "First claim"]);
    if !matches!(first_work, FirstWork::Pending) {
        GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);
    }
    if matches!(first_work, FirstWork::OnTargetWithNewEdit) {
        fs::write(root.join("a.rs"), "// New edit.\n").expect("write a.rs");
    }
    let second = claim(root, second_claim);
    (repository, [first, second])
}

fn has_ended(root: &Path, reservation: &str) -> bool {
    events(root).iter().any(|event| {
        matches!(event["op"].as_str(), Some("checkpoint" | "release"))
            && event["reservation_id"] == reservation
    })
}

/// Claim the scopes under one session and return the reservation ID.
fn claim(root: &Path, (session, scopes): (&str, &[&str])) -> String {
    claimed_reservation(&berth(root, &claim_arguments(scopes), session))
}

/// Claim the scopes from one Claude Code session and return the reservation ID.
fn claim_from_claude_code(
    root: &Path,
    claude_code_session: &str,
    (session, scopes): (&str, &[&str]),
) -> String {
    let claim = selected_command(root, &claim_arguments(scopes), session)
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, claude_code_session)
        .bounded_output()
        .expect("run cargo-berth");
    claimed_reservation(&claim)
}

fn claim_arguments<'scope>(scopes: &[&'scope str]) -> Vec<&'scope str> {
    [&["claim"][..], scopes, &["--json"]].concat()
}

fn claimed_reservation(claim: &Output) -> String {
    assert_success(claim);
    json(claim)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("read the reservation ID")
        .to_owned()
}

/// Commit one new file and return the commit ID.
fn commit_file(root: &Path, file: &str) -> String {
    fs::write(root.join(file), "// Work of one claim.\n").expect("write the file");
    GIT.run(root, ["add", file]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", file]);
    GIT.stdout(root, ["rev-parse", "HEAD"])
}

fn commit_both_files(root: &Path) {
    fs::write(root.join("a.rs"), "// First file.\n").expect("write a.rs");
    fs::write(root.join("b.rs"), "// Second file.\n").expect("write b.rs");
    GIT.run(root, ["add", "a.rs", "b.rs"]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "Commit both paths"]);
}

fn berth(root: &Path, arguments: &[&str], session: &str) -> Output {
    selected_command(root, arguments, session)
        .bounded_output()
        .expect("run cargo-berth")
}

fn selected_command(root: &Path, arguments: &[&str], session: &str) -> FixtureCommand {
    let mut command = berth_command(BERTH);
    command
        .args(arguments)
        .current_dir(root)
        .env("CARGO_BERTH_RUN", FIRST_RUN)
        .env("CARGO_BERTH_SESSION_ID", session);
    command
}

fn events(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join(".git/cargo-berth/journal.ndjson"))
        .expect("read the journal")
        .lines()
        .map(|line| serde_json::from_str(line).expect("decode the journal event"))
        .collect()
}
