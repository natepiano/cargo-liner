#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Release tests for claims that share a checkpoint start.

#[path = "support/checkpoint_group_templates.rs"]
mod checkpoint_group_templates;
#[path = "support/loose_refs.rs"]
mod loose_refs;

use std::fs;
use std::path::Path;

use cargo_berth_test_support::CLAUDE_CODE_SESSION_ENVIRONMENT;
use cargo_berth_test_support::LedgerTemplate;
use cargo_berth_test_support::USAGE_ERROR_EXIT_CODE;
use cargo_berth_test_support::assert_success;
use cargo_berth_test_support::claim_id;
use cargo_berth_test_support::journal_events;
use cargo_berth_test_support::json;
use checkpoint_group_templates::ACTIVE_SIBLING_COMMIT_BELOW_CLAIM;
use checkpoint_group_templates::BUILDER_SESSION;
use checkpoint_group_templates::CLAIM_SESSION;
use checkpoint_group_templates::CLAIMS_REBASED_TWICE;
use checkpoint_group_templates::FIRST_FILE;
use checkpoint_group_templates::FOURTH_FILE;
use checkpoint_group_templates::GIT;
use checkpoint_group_templates::PAINTER_SESSION;
use checkpoint_group_templates::PARTLY_HELD_COMMIT_BELOW_CLAIM;
use checkpoint_group_templates::REBASED_CLAIM_ABOVE_EARLIER_COMMIT;
use checkpoint_group_templates::REBASED_CLAIMS_WITH_ADDED_FILE;
use checkpoint_group_templates::REBASED_CLAIMS_WITH_ONE_START;
use checkpoint_group_templates::SECOND_FILE;
use checkpoint_group_templates::SEPARATE_CLAIMS;
use checkpoint_group_templates::SIBLING_COMMIT_BELOW_CLAIM;
use checkpoint_group_templates::THIRD_FILE;
use checkpoint_group_templates::UNHELD_COMMIT_BELOW_CLAIM;
use checkpoint_group_templates::assert_protected_tip;
use checkpoint_group_templates::berth;
use checkpoint_group_templates::build_phase_repository;
use checkpoint_group_templates::claim;
use checkpoint_group_templates::claim_command;
use checkpoint_group_templates::claimed_ids;
use checkpoint_group_templates::claimed_reservation;
use checkpoint_group_templates::commit_file;
use checkpoint_group_templates::commit_files;
use checkpoint_group_templates::file_scope;
use checkpoint_group_templates::head_commit;
use checkpoint_group_templates::land_file;
use checkpoint_group_templates::open_release_data;
use checkpoint_group_templates::open_release_response;
use serde_json::Value;
use tempfile::TempDir;
use tempfile::tempdir;

/// A later work name of the unit of `CLAIM_SESSION`.
const LATER_CLAIM_SESSION: &str = "widget.2026-12-14.12:13:09";
const PLAIN_SESSION: &str = "9ee6e5e4-3643-40d6-a006-ad72b92068ab";
const OTHER_PLAIN_SESSION: &str = "f08da3d7-5a71-4344-823a-2a748df480be";
/// The later claim holds the file of the earlier claim and one more file.
const OVERLAPPING_CLAIMS: [(&str, &[&str]); 2] = [
    SEPARATE_CLAIMS[0],
    (BUILDER_SESSION, &[FIRST_FILE, SECOND_FILE]),
];
/// The earlier claim holds the file of the later claim and one more file.
const LAST_CLAIM_INSIDE_FIRST: [(&str, &[&str]); 2] = [
    (CLAIM_SESSION, &[FIRST_FILE, SECOND_FILE]),
    (BUILDER_SESSION, &[SECOND_FILE]),
];
/// The commit of `FIRST_FILE` and `SECOND_FILE` fits the second claim and changes a file of each
/// one.
const THREE_CLAIMS: [(&str, &[&str]); 3] = [
    OVERLAPPING_CLAIMS[0],
    OVERLAPPING_CLAIMS[1],
    (PAINTER_SESSION, &[SECOND_FILE]),
];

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
    /// The merged branch is not on the target, and the merge keeps none of its files.
    OtherBranchWithoutFiles,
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
        &[
            "check",
            "--reservation",
            &first,
            &file_scope(FIRST_FILE),
            "--json",
        ],
        selector,
    );
    assert_success(&selected);
    assert!(events(root).iter().any(|event| {
        event["op"] == "select_session_reservation"
            && event["reservation_id"] == first
            && event["session_id"] == selector
    }));

    for id in [&first, &second] {
        let data = open_release_data(root, id, selector);
        assert_eq!(data["status"], "checkpointed");
    }

    GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);
    assert_integrated(root, &[&first, &second], selector);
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
    let (repository, [first, second]) = shared_checkpoint_start(BUILDER_SESSION);
    let root = repository.path();

    let commit = head_commit(root);
    for (id, owner, path) in [
        (&first, &second, SECOND_FILE),
        (&second, &first, FIRST_FILE),
    ] {
        assert_split_refusal(root, id, path, &commit, &[owner]);
    }
    assert!(
        events(root)
            .iter()
            .all(|event| { !matches!(event["op"].as_str(), Some("checkpoint" | "release")) })
    );
}

/// Two later claims hold the file that stops the release, so the refusal names both.
#[test]
fn a_refused_release_names_each_sibling_that_holds_the_file() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, second, third] = claim_and_commit(
        root,
        [SEPARATE_CLAIMS[0], SEPARATE_CLAIMS[1], THREE_CLAIMS[2]],
    );

    assert_split_refusal(
        root,
        &first,
        SECOND_FILE,
        &head_commit(root),
        &[&second, &third],
    );
    assert!(!has_ended(root, &first));
}

/// One split into two commits cannot separate the work of three claims.
#[test]
fn a_commit_with_a_file_of_each_of_three_claims_has_no_split_steps() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, second, third] = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    commit_files(
        root,
        &[
            (FIRST_FILE, "// First file.\n"),
            (SECOND_FILE, "// Second file.\n"),
            (THIRD_FILE, "// Third file.\n"),
        ],
        "Commit the work of all the claims",
    );

    let message = refused_release_message(root, &first, CLAIM_SESSION);
    for owner in [&second, &third] {
        let named = format!("Reservation {owner} protects this path.");
        assert!(message.contains(&named), "{message}");
    }
    assert!(
        message.contains("cargo-berth cannot isolate your work in this range."),
        "{message}"
    );
    assert!(!message.contains("git restore"), "{message}");
    assert!(!has_ended(root, &first));
}

#[test]
fn an_older_plain_session_of_one_run_does_not_stop_the_release() {
    let (repository, [first, second]) = shared_start([PLAIN_SESSION, OTHER_PLAIN_SESSION]);
    let root = repository.path();

    for id in [&second, &first] {
        let data = open_release_data(root, id, OTHER_PLAIN_SESSION);
        assert_eq!(data["status"], "checkpointed");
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
    let first = claim((CLAIM_SESSION, &[FIRST_FILE]));
    commit_file(root, FIRST_FILE);
    let [second, third, fourth] = [
        (LATER_CLAIM_SESSION, &[SECOND_FILE][..]),
        (PLAIN_SESSION, &[THIRD_FILE]),
        (PLAIN_SESSION, &[FIRST_FILE]),
    ]
    .map(claim);
    let commit = commit_files(
        root,
        &[
            (FIRST_FILE, "// First file.\n"),
            (SECOND_FILE, "// Second file.\n"),
            (THIRD_FILE, "// Later edit.\n"),
        ],
        "Commit the work of all the claims",
    );

    assert_claims_end_when_the_commit_lands(root, &[&second, &third, &fourth, &first], &commit);
}

/// Another Claude Code session claims in the same run and worktree as a named phase. One commit
/// changes a file of each claim.
#[test]
fn a_plain_claim_of_another_session_stops_the_release_of_a_named_phase() {
    let repository = phase_repository();
    let root = repository.path();
    let phase = claim_from_claude_code(root, PLAIN_SESSION, (CLAIM_SESSION, &[FIRST_FILE]));
    let other = claim_from_claude_code(
        root,
        OTHER_PLAIN_SESSION,
        (OTHER_PLAIN_SESSION, &[SECOND_FILE]),
    );
    commit_both_files(root);

    for (id, session, holder, path) in [
        (&phase, CLAIM_SESSION, &other, SECOND_FILE),
        (&other, OTHER_PLAIN_SESSION, &phase, FIRST_FILE),
    ] {
        let message = refused_release_message(root, id, session);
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
    let (repository, [first, second]) = shared_start_with_files(OVERLAPPING_CLAIMS);
    let root = repository.path();

    assert_claims_end_when_the_commit_lands(root, &[&first, &second], &head_commit(root));
}

/// The released commit also changes a file that only the sibling holds. The first claim waits for
/// this file too, and the sibling keeps it.
#[test]
fn a_release_waits_for_the_file_of_a_sibling_in_its_commit() {
    let (repository, [first, second]) = shared_start_with_files(OVERLAPPING_CLAIMS);
    let root = repository.path();
    let response = open_release_response(root, &first, CLAIM_SESSION);
    let message = response["message"].as_str().expect("release message");
    let named = format!(
        "reservation {first} does not hold: {SECOND_FILE} (held by reservation {second} in worktree "
    );
    assert!(message.contains(&named), "{message}");
    assert!(events(root).iter().all(|event| event["op"] != "widen"));

    GIT.run_without_hooks(root, ["switch", "--quiet", "main"]);
    GIT.run_without_hooks(root, ["checkout", "--quiet", "phase", "--", FIRST_FILE]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "Land the first file"]);
    GIT.run_without_hooks(root, ["switch", "--quiet", "phase"]);
    let response = open_release_response(root, &first, CLAIM_SESSION);
    let data = &response["payload"]["data"];
    assert_eq!(data["status"], "evidence_revalidated");
    assert_eq!(data["evidence"]["status"], "not_integrated");
    assert_eq!(data["pending_paths"], serde_json::json!([SECOND_FILE]));
    let message = response["message"].as_str().expect("release message");
    let missing = format!(
        "The integration target does not have these files of reservation {first}: {SECOND_FILE}. "
    );
    assert!(message.contains(&missing), "{message}");
}

/// A second claim of the same unit does not change the owner of the commit.
#[test]
fn a_release_of_a_group_protects_a_commit_that_fits_a_sibling() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, _, _] = claim_and_commit(
        root,
        [
            (CLAIM_SESSION, &[FIRST_FILE]),
            (LATER_CLAIM_SESSION, &[THIRD_FILE]),
            OVERLAPPING_CLAIMS[1],
        ],
    );

    assert_protected_tip(root, &first, CLAIM_SESSION, &head_commit(root));
}

/// The tip of the first claim is its last commit, not the later commit of the sibling.
#[test]
fn a_release_stops_before_a_later_commit_of_only_the_sibling() {
    let (repository, [first, _]) = shared_start_with_files(OVERLAPPING_CLAIMS);
    let root = repository.path();
    let shared_commit = head_commit(root);
    commit_sibling_work(root);

    assert_protected_tip(root, &first, CLAIM_SESSION, &shared_commit);
}

/// The target has the protected tip, but the reservation stays open for a later change of its file.
/// The next commit also changes a file that no claim holds.
#[test]
fn a_second_release_after_the_landing_names_the_later_work_that_it_does_not_protect() {
    const UNPROTECTED: &str = "does not protect the later changes";

    let repository = phase_repository();
    let root = repository.path();
    let [_, second] =
        [SEPARATE_CLAIMS[0], SEPARATE_CLAIMS[1]].map(|selected| claim(root, selected));
    let landed = commit_file(root, SECOND_FILE);
    assert_protected_tip(root, &second, BUILDER_SESSION, &landed);
    GIT.run_without_hooks(root, ["branch", "--force", "main", &landed]);
    let release_message = || {
        open_release_response(root, &second, BUILDER_SESSION)["message"]
            .as_str()
            .expect("read the release message")
            .to_owned()
    };

    fs::write(root.join(SECOND_FILE), "// Later work.\n").expect("write the file");
    let message = release_message();
    assert!(!message.contains(UNPROTECTED), "{message}");

    let later = commit_files(
        root,
        &[
            (SECOND_FILE, "// Later work.\n"),
            (THIRD_FILE, "// Work of no claim.\n"),
        ],
        "Later work",
    );
    let message = release_message();
    let notice = format!(
        "Reservation {second} {UNPROTECTED} of these files: {SECOND_FILE}, {THIRD_FILE}. The integration target already has the work of protected tip {landed}, so this tip does not move to later commits. No other open reservation protects all these changes. To protect them, run `cargo-berth claim --head {landed} --path {SECOND_FILE} --path {THIRD_FILE}`."
    );
    assert!(message.contains(&notice), "{message}");

    let claimed = berth(
        root,
        &[
            "claim",
            "--head",
            &landed,
            "--path",
            SECOND_FILE,
            "--path",
            THIRD_FILE,
            "--json",
        ],
        PAINTER_SESSION,
    );
    assert_success(&claimed);
    assert_protected_tip(root, &claim_id(&claimed), PAINTER_SESSION, &later);
    let message = release_message();
    assert!(!message.contains(UNPROTECTED), "{message}");
}

/// Each of three claims with one start holds a file of the commit.
#[test]
fn a_commit_stays_reserved_for_each_of_three_claims_until_it_lands() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, second, third] = claim_and_commit(root, THREE_CLAIMS);

    assert_checkpointed(root, &[&first, &second, &third], &head_commit(root));
}

#[test]
fn three_claims_end_when_all_their_work_is_on_the_target() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, second, third] = claim_and_commit(root, THREE_CLAIMS);
    GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);

    assert_integrated(root, &[&first, &second, &third], CLAIM_SESSION);
}

/// The commits follow the order of the claims, so each claim protects its own last commit.
#[test]
fn three_claims_with_separate_files_each_protect_their_own_commit() {
    let repository = phase_repository();
    let root = repository.path();
    let ids = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    let commits = [FIRST_FILE, SECOND_FILE, THIRD_FILE].map(|file| commit_file(root, file));

    for (id, commit) in ids.iter().zip(&commits) {
        assert_protected_tip(root, id, CLAIM_SESSION, commit);
    }
}

/// The last claim has no commit, so it does not wait for the commit of the first claim.
#[test]
fn the_last_claim_without_a_commit_does_not_wait_for_a_sibling() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, _, third] = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    let pending = commit_file(root, FIRST_FILE);

    assert_integrated(root, &[&third], CLAIM_SESSION);
    assert_protected_tip(root, &first, CLAIM_SESSION, &pending);
}

/// The tip of the last claim is its own last commit, not the later commit of the first claim. The
/// last claim waits for its own commit, and for no other one.
#[test]
fn the_last_claim_waits_only_for_its_own_commit() {
    let repository = phase_repository();
    let root = repository.path();
    let [_, second] = claim_and_commit(root, LAST_CLAIM_INSIDE_FIRST);
    let shared_commit = head_commit(root);
    commit_file(root, FIRST_FILE);

    assert_claims_end_when_the_commit_lands(root, &[&second], &shared_commit);
}

/// A commit of only the first claim follows the commit of both claims. Without the target branch,
/// berth cannot tell which commits are phase work, so it cannot end the range before HEAD.
#[test]
fn the_last_claim_names_the_missing_target_before_a_later_commit_of_a_sibling() {
    let repository = phase_repository();
    let root = repository.path();
    let [_, last] = claim_and_commit(root, LAST_CLAIM_INSIDE_FIRST);
    let own_commit = head_commit(root);
    commit_file(root, FIRST_FILE);
    GIT.run_without_hooks(root, ["branch", "integration", "main"]);
    retarget(root, &last, "integration");
    GIT.run_without_hooks(root, ["branch", "--quiet", "-D", "integration"]);

    assert_eq!(
        refused_release_message(root, &last, CLAIM_SESSION),
        format!(
            "Cannot verify the checkpoint against target branch refs/heads/integration for reservation {last}: the branch is missing and the checkpoint ends at {own_commit} before HEAD. The reservation remains active. Restore the branch, or set a different target with `cargo-berth retarget {last} --target <branch>`. Run `cargo-berth release {last}`."
        )
    );
    retarget(root, &last, "main");
    assert_protected_tip(root, &last, CLAIM_SESSION, &own_commit);
}

/// The last claim holds a file of the first claim and one more file. A commit of only the first
/// claim comes between the two releases of the last claim.
#[test]
fn a_second_release_protects_new_work_after_a_commit_of_a_sibling() {
    let repository = phase_repository();
    let root = repository.path();
    let [_, last] = claim_and_commit(
        root,
        [
            (CLAIM_SESSION, &[FIRST_FILE, SECOND_FILE]),
            (BUILDER_SESSION, &[SECOND_FILE, THIRD_FILE]),
        ],
    );
    let shared_commit = head_commit(root);
    commit_file(root, FIRST_FILE);
    assert_protected_tip(root, &last, CLAIM_SESSION, &shared_commit);

    let new_work = commit_file(root, THIRD_FILE);
    assert_protected_tip(root, &last, CLAIM_SESSION, &new_work);

    commit_files(root, &[(FIRST_FILE, "// More work.\n")], "Sibling work");
    let data = open_release_data(root, &last, CLAIM_SESSION);
    assert_eq!(data["status"], "outstanding");
    let retention_ref = format!("refs/cargo-berth/reservations/{last}");
    assert_eq!(GIT.stdout(root, ["rev-parse", &retention_ref]), new_work);
}

/// The first release has only an uncommitted file, so its tip is the start of the claim. The start
/// is on the target.
#[test]
fn a_second_release_protects_the_first_commit_of_a_claim() {
    let repository = phase_repository();
    let root = repository.path();
    let start = head_commit(root);
    let [_, last, _] = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    commit_file(root, FIRST_FILE);

    assert_first_commit_moves_the_tip(root, &last, &start);
}

/// The start of the claim is not on the target, but the target has equal content in the claimed
/// file. The first release has only an uncommitted file, so its tip is the start of the claim.
#[test]
fn a_second_release_protects_the_first_commit_of_a_lone_claim() {
    let repository = phase_repository();
    let root = repository.path();
    let start = commit_file(root, FIRST_FILE);
    let only = claim(root, (CLAIM_SESSION, &[SECOND_FILE]));

    assert_first_commit_moves_the_tip(root, &only, &start);
}

/// The target already has the first commit of a sibling. The first release has only an uncommitted
/// file, so its tip is the start of the claim and not the commit on the target.
#[test]
fn a_second_release_protects_the_first_commit_after_landed_work_of_a_sibling() {
    let repository = phase_repository();
    let root = repository.path();
    let start = head_commit(root);
    let [_, last, _] = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    let landed = commit_file(root, FIRST_FILE);
    GIT.run_without_hooks(root, ["branch", "--force", "main", &landed]);
    commit_files(root, &[(FIRST_FILE, "// More work.\n")], "Sibling work");

    assert_first_commit_moves_the_tip(root, &last, &start);
}

/// Only the last commit is not on the target, so only its claim stays reserved. The tip of the
/// first claim is its own commit, not the later commit on the target.
#[test]
fn three_claims_keep_only_the_claim_of_the_commit_that_has_not_landed() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, second, third] = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    let [first_commit, landed, pending] =
        [FIRST_FILE, SECOND_FILE, THIRD_FILE].map(|file| commit_file(root, file));
    GIT.run_without_hooks(root, ["branch", "--force", "main", &landed]);

    assert_integrated(root, &[&first, &second], CLAIM_SESSION);
    let first_checkpoint = journal_events(root, "checkpoint")
        .into_iter()
        .find(|event| event["reservation_id"] == first)
        .expect("the first claim should have a checkpoint");
    assert_eq!(first_checkpoint["protected_tip"], first_commit);
    assert_protected_tip(root, &third, CLAIM_SESSION, &pending);
}

/// Later work of the first claim after a commit of only the last one has no single range.
#[test]
fn three_claims_refuse_work_in_the_opposite_order() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, _, _] = SEPARATE_CLAIMS.map(|selected| claim(root, selected));
    let last_claim_commit = commit_file(root, THIRD_FILE);
    commit_file(root, FIRST_FILE);

    let message = refused_release_message(root, &first, CLAIM_SESSION);
    assert!(message.contains(&last_claim_commit), "{message}");
}

/// The end of the first claim does not end the claim of the sibling.
#[test]
fn a_landed_commit_ends_the_first_claim_and_keeps_its_sibling_active() {
    let (repository, [first, second]) = shared_start_with_files(OVERLAPPING_CLAIMS);
    let root = repository.path();
    GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);

    assert_integrated(root, &[&first], CLAIM_SESSION);
    assert!(
        events(root)
            .iter()
            .all(|event| event["op"] != "release" || event["reservation_id"] == first)
    );

    let sibling_commit = commit_sibling_work(root);
    assert_protected_tip(root, &second, CLAIM_SESSION, &sibling_commit);
}

/// The second claim starts at the first claim's commit, and a later commit changes the file of
/// both.
#[test]
fn a_later_start_does_not_take_a_commit_from_the_first_claim() {
    for first_work in [FirstWork::Pending, FirstWork::OnTargetWithNewEdit] {
        let (repository, [first, _]) = different_starts(first_work);
        let root = repository.path();
        let shared_commit = commit_both_files(root);

        let message = refused_release_message(root, &first, CLAIM_SESSION);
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
    let commit = commit_both_files(root);

    assert_protected_tip(root, &second, BUILDER_SESSION, &commit);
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
    assert_merge_needs_owners(PhaseMerge::TargetWithHandEdit, &[THIRD_FILE]);
}

#[test]
fn a_merge_of_work_that_is_not_on_the_target_needs_an_owner() {
    assert_merge_needs_owners(PhaseMerge::OtherBranch, &[THIRD_FILE, FOURTH_FILE]);
}

/// The rebase puts the released commit of the sibling below the commit of the first claim.
#[test]
fn a_rebase_that_puts_a_sibling_commit_first_does_not_reserve_its_file() {
    let (repository, [first, second]) = rewritten_claims(SIBLING_COMMIT_BELOW_CLAIM);
    let root = repository.path();

    assert_integrated(root, &[&first], CLAIM_SESSION);
    open_release_data(root, &second, BUILDER_SESSION);
}

/// The sibling did not release its commit before the rebase.
#[test]
fn a_rebase_that_puts_a_commit_of_an_active_sibling_first_does_not_reserve_its_file() {
    let (repository, [first, _]) = rewritten_claims(ACTIVE_SIBLING_COMMIT_BELOW_CLAIM);

    assert_integrated(repository.path(), &[&first], CLAIM_SESSION);
}

/// The claims have one start, so the recorded phase of the second one also contains the commit of
/// the first one. The move to the rewritten commits must not reserve the file of that commit.
///
/// One start of `cargo-berth` compares one rewritten phase with each target. Thus the first release
/// moves only the first claim, and the second release moves the second claim.
#[test]
fn a_rebase_does_not_reserve_the_file_of_a_sibling_with_the_same_start() {
    let (repository, [first, second]) = rewritten_claims(REBASED_CLAIMS_WITH_ONE_START);
    let root = repository.path();

    open_release_data(root, &first, CLAIM_SESSION);
    assert_integrated(root, &[&second], BUILDER_SESSION);
    assert_checkpoint_moved(root, &second);
}

/// The release names the second claim, so that claim moves before the first one. The release then
/// judges the new commit.
#[test]
fn a_release_after_a_rebase_moves_the_named_reservation_first() {
    let (repository, [_, second]) = rewritten_claims(REBASED_CLAIMS_WITH_ONE_START);
    let root = repository.path();

    assert_integrated(root, &[&second], BUILDER_SESSION);
    assert_checkpoint_moved(root, &second);
}

/// The rebase added a file to the released commit of the second claim, and the target does not have
/// that file. The first command after the rebase is the release of the second claim.
#[test]
fn a_release_after_a_rebase_waits_for_a_file_that_the_rebase_added() {
    let (repository, [_, second]) = rewritten_claims(REBASED_CLAIMS_WITH_ADDED_FILE);
    let root = repository.path();

    open_release_data(root, &second, BUILDER_SESSION);
    assert_checkpoint_moved(root, &second);
    land_file(root, FOURTH_FILE);
    assert_integrated(root, &[&second], BUILDER_SESSION);
}

/// The range of the second claim also contains the commit of the first claim. The second claim
/// reads the markers of the two rebases before the first claim reads one. Each release moves the
/// claim over one rebase.
#[test]
fn a_claim_that_moves_before_its_sibling_does_not_reserve_the_file_of_the_sibling() {
    let (repository, [_, second]) = rewritten_claims(CLAIMS_REBASED_TWICE);
    let root = repository.path();

    for _ in 0..2 {
        open_release_data(root, &second, BUILDER_SESSION);
    }
    assert_moves_without_a_new_file(root, &second);
}

/// The first claim reads the markers of the two rebases before the second claim reads one.
#[test]
fn a_claim_that_moves_after_its_sibling_does_not_reserve_the_file_of_the_sibling() {
    let (repository, [first, second]) = rewritten_claims(CLAIMS_REBASED_TWICE);
    let root = repository.path();

    for (id, session) in [(&first, CLAIM_SESSION), (&second, BUILDER_SESSION)] {
        for _ in 0..2 {
            open_release_data(root, id, session);
        }
    }
    assert_moves_without_a_new_file(root, &second);
}

/// The commit from before the claim stays below the commit of the claim. It is not work of the
/// claim, so the move to the rewritten commits must not reserve its file.
#[test]
fn a_rebase_does_not_reserve_the_file_of_a_commit_from_before_the_claim() {
    let (repository, [id]) = rewritten_claims(REBASED_CLAIM_ABOVE_EARLIER_COMMIT);
    let root = repository.path();

    assert_integrated(root, &[&id], CLAIM_SESSION);
    assert_checkpoint_moved(root, &id);
}

/// The rebase puts two commits below the commit of the first claim. A sibling protects one of
/// them, and no claim holds the file of the other.
#[test]
fn a_rebase_beside_a_sibling_reserves_a_file_that_no_claim_holds() {
    let (repository, [first, _]) = rewritten_claims(UNHELD_COMMIT_BELOW_CLAIM);
    let root = repository.path();

    open_release_data(root, &first, CLAIM_SESSION);
    land_file(root, THIRD_FILE);
    assert_integrated(root, &[&first], CLAIM_SESSION);
}

/// One commit has a file of an active sibling and a file that no claim holds. The rebase puts it
/// below the commit of the first claim.
#[test]
fn a_rebase_reserves_each_file_of_a_commit_that_a_sibling_holds_only_in_part() {
    let (repository, [first, _]) = rewritten_claims(PARTLY_HELD_COMMIT_BELOW_CLAIM);
    let root = repository.path();

    for file in [THIRD_FILE, SECOND_FILE] {
        open_release_data(root, &first, CLAIM_SESSION);
        land_file(root, file);
    }
    assert_integrated(root, &[&first], CLAIM_SESSION);
}

/// The merge brings commits that are not on the target, but it changes no file.
#[test]
fn a_merge_without_files_of_work_that_is_not_on_the_target_stops_the_release() {
    let (repository, [first, _]) = merged_shared_start(PhaseMerge::OtherBranchWithoutFiles);

    assert_merge_without_files_stops_the_release(repository.path(), &first);
}

/// The target must reach each merged commit of a merge with more than two parents.
#[test]
fn a_merge_of_two_branches_without_files_waits_for_each_branch() {
    let (repository, [first, _]) = shared_start_with_files(OVERLAPPING_CLAIMS);
    let root = repository.path();
    for branch in ["left", "right"] {
        GIT.run_without_hooks(root, ["switch", "--quiet", "-c", branch, "main"]);
        commit_without_files(root, branch);
    }
    GIT.run_without_hooks(root, ["switch", "--quiet", "phase"]);
    GIT.run_without_hooks(root, ["merge", "--quiet", "--no-edit", "left", "right"]);
    GIT.run_without_hooks(root, ["branch", "--force", "main", "left"]);
    assert_merge_without_files_stops_the_release(root, &first);

    GIT.run_without_hooks(root, ["switch", "--quiet", "main"]);
    GIT.run_without_hooks(root, ["merge", "--quiet", "--no-edit", "right"]);
    GIT.run_without_hooks(root, ["switch", "--quiet", "phase"]);
    assert_protected_tip(root, &first, CLAIM_SESSION, &head_commit(root));
}

/// The configuration hides a submodule change from `git log`, but the commit is not empty.
#[test]
fn a_hidden_submodule_change_needs_an_owner() {
    let repository = phase_repository();
    let root = repository.path();
    let [first, _] = OVERLAPPING_CLAIMS.map(|selected| claim(root, selected));
    let submodule = format!("160000,{},module", head_commit(root));
    GIT.run(root, ["update-index", "--add", "--cacheinfo", &submodule]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "Submodule"]);
    GIT.run(root, ["config", "diff.ignoreSubmodules", "all"]);

    let message = refused_release_message(root, &first, CLAIM_SESSION);
    assert!(message.contains(r#"path "module""#), "{message}");
}

/// A commit without a file is work of no claim.
#[test]
fn commits_without_files_do_not_stop_a_release() {
    let repository = phase_repository();
    let root = repository.path();
    let ids = OVERLAPPING_CLAIMS.map(|selected| claim(root, selected));
    commit_without_files(root, "First");
    commit_both_files(root);
    let last_commit = commit_without_files(root, "Last");

    assert_claims_end_when_the_commit_lands(root, &[&ids[0], &ids[1]], &last_commit);
}

#[test]
fn one_claim_protects_a_commit_with_other_files() {
    let repository = phase_repository();
    let root = repository.path();
    let [id] = claim_and_commit(root, [(CLAIM_SESSION, &[FIRST_FILE])]);

    assert_protected_tip(root, &id, CLAIM_SESSION, &head_commit(root));
}

fn shared_checkpoint_start(second_session: &str) -> (TempDir, [String; 2]) {
    shared_start([CLAIM_SESSION, second_session])
}

fn shared_start(sessions: [&str; 2]) -> (TempDir, [String; 2]) {
    shared_start_with_files([(sessions[0], &[FIRST_FILE]), (sessions[1], &[SECOND_FILE])])
}

fn shared_start_with_files(claims: [(&str, &[&str]); 2]) -> (TempDir, [String; 2]) {
    let repository = phase_repository();
    let root = repository.path();
    let ids = claim_and_commit(root, claims);
    assert_ne!(ids[0], ids[1]);
    (repository, ids)
}

fn assert_first_claim_protects_the_merge(merge: PhaseMerge) {
    let (repository, [first, _]) = merged_shared_start(merge);
    let root = repository.path();

    assert_protected_tip(root, &first, CLAIM_SESSION, &head_commit(root));
}

fn assert_merge_needs_owners(merge: PhaseMerge, unowned: &[&str]) {
    let (repository, [first, _]) = merged_shared_start(merge);
    let root = repository.path();

    let message = refused_release_message(root, &first, CLAIM_SESSION);
    for path in [THIRD_FILE, FOURTH_FILE] {
        assert_eq!(message.contains(path), unowned.contains(&path), "{message}");
    }
    assert!(!has_ended(root, &first));
}

/// Commit the work of two claims with one start, then merge a branch with `THIRD_FILE` and
/// `FOURTH_FILE`.
fn merged_shared_start(merge: PhaseMerge) -> (TempDir, [String; 2]) {
    let (repository, ids) = shared_start_with_files(OVERLAPPING_CLAIMS);
    let root = repository.path();
    let merged = match merge {
        PhaseMerge::OtherBranch | PhaseMerge::OtherBranchWithoutFiles => "other",
        PhaseMerge::TargetWithoutConflict
        | PhaseMerge::TargetWithConflict
        | PhaseMerge::TargetWithHandEdit => "main",
    };
    let files: &[&str] = match merge {
        PhaseMerge::TargetWithConflict => &[FIRST_FILE, THIRD_FILE, FOURTH_FILE],
        PhaseMerge::TargetWithoutConflict
        | PhaseMerge::TargetWithHandEdit
        | PhaseMerge::OtherBranch
        | PhaseMerge::OtherBranchWithoutFiles => &[THIRD_FILE, FOURTH_FILE],
    };
    GIT.run_without_hooks(
        root,
        ["switch", "--quiet", "--force-create", merged, "main"],
    );
    let branch_work = files
        .iter()
        .map(|file| (*file, "// Work of the branch.\n"))
        .collect::<Vec<_>>();
    commit_files(root, &branch_work, "Branch work");
    GIT.run_without_hooks(root, ["switch", "--quiet", "phase"]);
    let strategy = match merge {
        PhaseMerge::OtherBranchWithoutFiles => "--strategy=ours",
        // The merge keeps the target side of a conflict, so the claimed file changes.
        PhaseMerge::TargetWithoutConflict
        | PhaseMerge::TargetWithConflict
        | PhaseMerge::TargetWithHandEdit
        | PhaseMerge::OtherBranch => "--strategy-option=theirs",
    };
    GIT.run_without_hooks(root, ["merge", "--quiet", "--no-edit", strategy, merged]);
    if matches!(merge, PhaseMerge::TargetWithHandEdit) {
        fs::write(root.join(THIRD_FILE), "// Hand edit in the merge.\n").expect("write the file");
        GIT.run_without_hooks(root, ["commit", "--quiet", "--all", "--amend", "--no-edit"]);
    }
    (repository, ids)
}

fn phase_repository() -> TempDir {
    let repository = tempdir().expect("create the repository folder");
    build_phase_repository(repository.path());
    repository
}

/// Copy a history with a pending rewrite, and return the reservation IDs in the order of the
/// claims.
fn rewritten_claims<const CLAIMS: usize>(template: LedgerTemplate) -> (TempDir, [String; CLAIMS]) {
    let repository = template.instantiate();
    let ids = claimed_ids(repository.path())
        .try_into()
        .expect("the template has one reservation for each claim");
    (repository, ids)
}

/// Claim each list of files, then commit `FIRST_FILE` and `SECOND_FILE` together.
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
    commit_files(
        root,
        &[(FIRST_FILE, "// Work of the first claim.\n")],
        "First claim",
    );
    if !matches!(first_work, FirstWork::Pending) {
        GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);
    }
    if matches!(first_work, FirstWork::OnTargetWithNewEdit) {
        fs::write(root.join(FIRST_FILE), "// New edit.\n").expect("write the file");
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

/// Release each reservation while `commit` is not on `main`, then again after it is.
#[track_caller]
fn assert_claims_end_when_the_commit_lands(root: &Path, ids: &[&str], commit: &str) {
    assert_checkpointed(root, ids, commit);
    GIT.run_without_hooks(root, ["branch", "--force", "main", commit]);
    assert_integrated(root, ids, CLAIM_SESSION);
}

/// Release each reservation, and check that it stays open with `commit` as its `protected_tip`.
#[track_caller]
fn assert_checkpointed(root: &Path, ids: &[&str], commit: &str) {
    for id in ids {
        let data = open_release_data(root, id, CLAIM_SESSION);
        assert_eq!(data["status"], "checkpointed");
        assert_eq!(data["protected_tip"], commit);
    }
}

/// Release a claim of `SECOND_FILE` with only an uncommitted file, then with its first commit. The
/// protected tip moves from the start of the claim to that commit.
#[track_caller]
fn assert_first_commit_moves_the_tip(root: &Path, id: &str, start: &str) {
    fs::write(root.join(SECOND_FILE), "// Uncommitted work.\n").expect("write the file");
    GIT.run(root, ["add", SECOND_FILE]);
    assert_protected_tip(root, id, CLAIM_SESSION, start);

    let first_commit = commit_file(root, SECOND_FILE);
    assert_protected_tip(root, id, CLAIM_SESSION, &first_commit);
}

/// Check in the journal that the first move of the checkpoint was to the rewritten tip of `phase`.
#[track_caller]
fn assert_checkpoint_moved(root: &Path, id: &str) {
    let moves = checkpoint_moves(root, id);
    let first_move = moves.first().expect("the checkpoint should move");
    let rewritten_tip = loose_refs::read_loose_ref(root, "refs/heads/phase");
    assert_eq!(first_move["protected_tip"], rewritten_tip);
}

/// Check in the journal that the last move of the checkpoint was to the rewritten tip of `phase`,
/// and that no move accepted a file.
#[track_caller]
fn assert_moves_without_a_new_file(root: &Path, id: &str) {
    let moves = checkpoint_moves(root, id);
    let last_move = moves.last().expect("the checkpoint should move");
    let rewritten_tip = loose_refs::read_loose_ref(root, "refs/heads/phase");
    assert_eq!(last_move["protected_tip"], rewritten_tip);
    let accepted_files = moves
        .iter()
        .filter_map(|snapshot| snapshot.get("accepted_files"))
        .collect::<Vec<_>>();
    assert_eq!(accepted_files, [] as [&Value; 0]);
}

/// Read the snapshot of each move of the checkpoint from the journal, in recorded order.
fn checkpoint_moves(root: &Path, id: &str) -> Vec<Value> {
    journal_events(root, "resnapshot")
        .into_iter()
        .filter(|event| event["reservation_id"] == id)
        .map(|mut event| event["snapshot"].take())
        .collect()
}

/// Release each reservation, and check that the release ends it as integrated work.
#[track_caller]
fn assert_integrated(root: &Path, ids: &[&str], session: &str) {
    for id in ids {
        let release = berth(root, &["release", id, "--json"], session);
        assert_success(&release);
        assert_eq!(json(&release)["status"], "integrated");
    }
}

/// Release a reservation that `cargo-berth` refuses to release, and return the `message` of the
/// answer.
#[track_caller]
fn refused_release_message(root: &Path, id: &str, session: &str) -> String {
    let release = berth(root, &["release", id, "--json"], session);
    let response = json(&release);
    assert_eq!(
        release.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{response:#}"
    );
    response["message"]
        .as_str()
        .expect("read the refusal")
        .to_owned()
}

/// Release `id`, and check the refusal for the merge at HEAD, which changes no file.
#[track_caller]
fn assert_merge_without_files_stops_the_release(root: &Path, id: &str) {
    assert_eq!(
        refused_release_message(root, id, CLAIM_SESSION),
        format!(
            "Cannot select a claim boundary from {merge} for reservation {id}: the merge changes no file, so its files do not show its owner. The reservation remains active. Land the merged branch on the integration target with a merge commit or a fast-forward. If it cannot land, first run `git branch <name> <commit>` for each merged commit, because a rewrite can remove its last ref. Then remove the merge from your branch, for example with `git rebase --onto`. Run `cargo-berth release {id}`.",
            merge = head_commit(root),
        )
    );
    assert!(!has_ended(root, id));
}

/// Set the branch that judges the reservation `id`.
fn retarget(root: &Path, id: &str, branch: &str) {
    let arguments = ["retarget", id, "--target", branch, "--json"];
    assert_success(&berth(root, &arguments, CLAIM_SESSION));
}

/// Release `id`, and check the refusal for `path` of `commit`. The refusal names each of `owners`
/// and gives the steps that split the commit after `FIRST_FILE`.
#[track_caller]
fn assert_split_refusal(root: &Path, id: &str, path: &str, commit: &str, owners: &[&str]) {
    let protecting = owners
        .iter()
        .map(|owner| format!(" Reservation {owner} protects this path."))
        .collect::<Vec<_>>()
        .concat();
    assert_eq!(
        refused_release_message(root, id, CLAIM_SESSION),
        format!(
            "Cannot prove a separate checkpoint for reservation {id}. The reservation remains active. Cannot prove ownership of path {path:?} in commit {commit}.{protecting} The target is `main`. Separate the changes in {commit} in claim order. Run the commands in this worktree. It must have no uncommitted changes. Replace <new-branch> with an unused branch name. Stop if any command fails. Exit code 8 from the last command is the correct result: the checkpoint is saved, and the reservation stays open. Check for changes with `git status --short`. The `git restore` steps overwrite uncommitted changes, even in files that this commit does not change.\n1. `git switch -c <new-branch> {base}`\n2. `git restore --source={commit} --staged --worktree -- ':(top,literal){FIRST_FILE}'`\n3. `git commit -C {commit}`\n4. `git restore --source={commit} --staged --worktree -- :/`\n5. `git commit -C {commit}`\n6. `cargo-berth release {id}`",
            base = GIT.stdout(root, ["rev-parse", "HEAD^"]),
        )
    );
}

/// Claim the files from one Claude Code session and return the reservation ID.
fn claim_from_claude_code(
    root: &Path,
    claude_code_session: &str,
    (session, files): (&str, &[&str]),
) -> String {
    claimed_reservation(
        claim_command(root, files, session)
            .env(CLAUDE_CODE_SESSION_ENVIRONMENT, claude_code_session),
    )
}

/// Commit no file and return the commit ID.
fn commit_without_files(root: &Path, message: &str) -> String {
    GIT.run_without_hooks(root, ["commit", "--quiet", "--allow-empty", "-m", message]);
    head_commit(root)
}

/// Commit `FIRST_FILE` and `SECOND_FILE` together and return the commit ID.
fn commit_both_files(root: &Path) -> String {
    commit_files(
        root,
        &[
            (FIRST_FILE, "// First file.\n"),
            (SECOND_FILE, "// Second file.\n"),
        ],
        "Commit both paths",
    )
}

/// Commit more work in the file that only the second of `OVERLAPPING_CLAIMS` holds, and return the
/// commit ID.
fn commit_sibling_work(root: &Path) -> String {
    commit_files(
        root,
        &[(SECOND_FILE, "// Later work of the sibling.\n")],
        "Sibling work",
    )
}

fn events(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join(".git/cargo-berth/journal.ndjson"))
        .expect("read the journal")
        .lines()
        .map(|line| serde_json::from_str(line).expect("decode the journal event"))
        .collect()
}
