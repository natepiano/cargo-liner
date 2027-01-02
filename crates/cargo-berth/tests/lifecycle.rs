#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Built-binary tests for reservation lifecycle and retained git evidence.

mod support;

use support::fixtures;
use support::git;

#[path = "support/identity_refusals.rs"]
mod identity_refusals;

#[path = "fixtures/prepared_lock_tests.rs"]
mod prepared_lock_tests;

use integration_templates::CHECKPOINT_WITH_LATER_WORK;
use integration_templates::ENDED_FIRST_COVER;
use integration_templates::MERGE_EXTENT_LANES_READY;
use integration_templates::RELEASE_LANE_READY;
use integration_templates::STATE as INTEGRATION_STATE;
pub use prepared_lock_tests::ANCESTOR_CHECKPOINT;
pub use prepared_lock_tests::AncestorProofCommits;
pub use prepared_lock_tests::CONTENT_CHECKPOINT;
pub use prepared_lock_tests::ContentProofCommits;
pub use prepared_lock_tests::HOOK_WORKTREE;
pub use prepared_lock_tests::LIVE_FOREIGN_HOLDER;
pub use prepared_lock_tests::LIVE_FOREIGN_HOLDER_CHECKOUT;
pub use prepared_lock_tests::PACKED_SUCCESSOR;
pub use prepared_lock_tests::PREPARED_LOCK_REPOSITORIES;
pub use prepared_lock_tests::ReleasedProofHistory;
pub use prepared_lock_tests::RetainedPredecessorHistory;
pub use prepared_lock_tests::read_history;
use target_rebase_templates::ADVANCED_TARGET_CHECKPOINT;
use target_rebase_templates::MISSING_TARGET_CHECKPOINT;
use target_rebase_templates::STATE as TARGET_REBASE_STATE;

use crate::fixtures::FIRST_RUN;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::SESSION_ENVIRONMENT;
use crate::fixtures::USAGE_ERROR_EXIT_CODE;
use crate::fixtures::assert_reservation_open;
use crate::fixtures::use_git_read_subprocess;
use crate::git::TestProcessGroup;

#[path = "support/loose_refs.rs"]
mod loose_refs;

#[path = "support/stale_session_index.rs"]
mod stale_session_index;

#[path = "support/overlap_refusal.rs"]
mod overlap_refusal;

#[path = "support/git_configuration.rs"]
mod git_configuration;

#[path = "support/pause_pipe.rs"]
mod pause_pipe;

#[path = "support/held_mutation_lock.rs"]
mod held_mutation_lock;

#[path = "support/timing.rs"]
mod timing;

#[path = "support/linked_checkout.rs"]
mod linked_checkout;

#[path = "support/reanchoring_templates.rs"]
mod reanchoring_templates;

#[path = "support/target_rebase_templates.rs"]
mod target_rebase_templates;

#[path = "support/integration_templates.rs"]
mod integration_templates;

#[path = "support/gate_mode.rs"]
mod gate_mode;

#[path = "support/reanchoring.rs"]
mod reanchoring;

#[path = "support/split_rebase.rs"]
mod split_rebase;

#[path = "support/edges_templates.rs"]
mod edges_templates;

#[path = "support/lifecycle_templates.rs"]
mod lifecycle_templates;
use std::ffi::OsString;
use std::fs;
use std::fs::File;
use std::io::Error as IoError;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Output;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

pub use edges_templates::COVER_LANDING;
pub use edges_templates::CROSS_TARGET_AFTER_PAIR;
pub use edges_templates::CROSS_TARGET_PAIR;
pub use edges_templates::DIFFERENT_SUCCESSOR;
pub use edges_templates::EQUIVALENT_SUCCESSOR;
pub use edges_templates::HISTORICAL_PROOF;
pub use edges_templates::INITIAL_INTEGRATION_PAIR;
pub use edges_templates::LEFT_RIGHT_TREES;
pub use edges_templates::LEGACY_NEGATIVE_PROTECTED_GAP;
pub use edges_templates::LEGACY_NEGATIVE_UNRELATED_GAP;
pub use edges_templates::MERGE_EXTENT_MAIN;
pub use edges_templates::MERGE_EXTENT_PAIR;
pub use edges_templates::ONE_PREDECESSOR;
pub use edges_templates::RECORDED_PROJECTION;
pub use edges_templates::RewrittenSuccessorState;
pub use edges_templates::SuccessorGap;
pub use edges_templates::TWO_PREDECESSORS;
pub use edges_templates::append_edge_fixture_event;
pub use edges_templates::build_rewritten_successor;
pub use edges_templates::commit_successor_fixture_file;
pub use edges_templates::legacy_negative_state;
pub use edges_templates::legacy_negative_template;
pub use edges_templates::retain_release;
pub use edges_templates::successor_history_state;
use held_mutation_lock::MUTATION_LOCK_READY_ENVIRONMENT;
use held_mutation_lock::run_contended_berth;
use lifecycle_templates::BERTH_EXECUTABLE;
use lifecycle_templates::COMMITTED_POLICY_REPOSITORY;
use lifecycle_templates::CONFIGURATION_PATH;
use lifecycle_templates::GIT;
use lifecycle_templates::GitReferenceStorage;
use lifecycle_templates::INITIAL_COMMIT_TAG;
use lifecycle_templates::INITIALIZED_REFTABLE_REPOSITORY;
use lifecycle_templates::INITIALIZED_REPOSITORY;
use lifecycle_templates::RUN_ENVIRONMENT;
use pause_pipe::PausePipe;
use serde_json::Value;
use serde_json::from_slice;
use serde_json::from_str;
use tempfile::TempDir;
use tempfile::tempdir;
use timing::LOCK_CONTENTION_TOLERANCE_ENVIRONMENT;
use timing::POLL_INTERVAL;

use crate::fixtures::IntegrationRepository;
use crate::fixtures::assert_success;
use crate::fixtures::berth_command;
use crate::fixtures::git_command;
use crate::fixtures::journal_events;
use crate::fixtures::json;
use crate::fixtures::last_journal_event;
use crate::fixtures::read_journal;

/// A run that is not one of the two that hold the first reservations of a fixture.
const THIRD_RUN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d";
/// The Git arguments that disable the hooks of a fixture repository.
const DISABLE_HOOKS: [&str; 3] = ["config", "core.hooksPath", "/dev/null"];
const EXECUTABLE_PERMISSIONS: u32 = 0o755;
const FAILED_REFERENCE_ENVIRONMENT: &str = "CARGO_BERTH_TEST_FAILED_REFERENCE";
const HELD_LOCK_TOLERANCE: Duration = Duration::from_millis(50);

const GIT_WRAPPER_TIMEOUT: Duration = Duration::from_secs(60);
const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";
const LOCK_PATH: &str = ".git/cargo-berth/mutation.lock";
const PAUSING_GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "$1" = "--no-optional-locks" ] && [ "$2" = "merge-base" ] && [ "$3" = "--is-ancestor" ] && [ ! -e "$CARGO_BERTH_TEST_GIT_READY" ]; then
    : > "$CARGO_BERTH_TEST_GIT_READY"
    IFS= read -r continuation < "$CARGO_BERTH_TEST_GIT_CONTINUE" || exit 1
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;
/// Commit the staged work of one worktree at the moment that Git reads its status.
const COMMIT_BEFORE_STATUS_GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "$2" = "status" ] && [ "$PWD" = "$CARGO_BERTH_TEST_COMMITTING_WORKTREE" ] && [ ! -e "$CARGO_BERTH_TEST_COMMITTED" ]; then
    : > "$CARGO_BERTH_TEST_COMMITTED"
    "$CARGO_BERTH_TEST_REAL_GIT" -c core.hooksPath=/dev/null commit --quiet -m "work during the read" || exit 1
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;
/// Record the scope comparisons and fetches. Fail the selected comparison on each pass.
/// The retry fixture also fails the first comparison of the other checkout.
const FAIL_SCOPE_DIFF: &str = r#"#!/bin/sh
set -e
if [ "$2" = diff ] && [ "$3" = --no-ext-diff ] && [ "$5" = --no-renames ] && [ "$6" = -z ]; then
    echo "$7" >> "$CARGO_BERTH_TEST_TRACE"
    case "$7" in "$CARGO_BERTH_TEST_START"...*) exit 1 ;; esac
    if [ "$7" = "$CARGO_BERTH_TEST_RETRY" ] && [ ! -f "$CARGO_BERTH_TEST_TRACE.fetched" ]; then
        exit 1
    fi
fi
if [ "$2" = fetch ]; then
    echo fetch >> "$CARGO_BERTH_TEST_TRACE"
    if [ -f "$CARGO_BERTH_TEST_TRACE.before" ]; then
        cmp "$CARGO_BERTH_TEST_TRACE.before" "$CARGO_BERTH_TEST_JOURNAL"
    fi
    if [ -n "$CARGO_BERTH_TEST_DIRTY_FILE" ]; then
        echo dirty > "$CARGO_BERTH_TEST_DIRTY_FILE"
    fi
    if [ -n "$CARGO_BERTH_TEST_RETRY" ]; then
        : > "$CARGO_BERTH_TEST_TRACE.fetched"
        "$CARGO_BERTH_TEST_REAL_GIT" -C "$CARGO_BERTH_TEST_HOLDER" commit --allow-empty -qm next
        PATH="$CARGO_BERTH_TEST_PATH" "$CARGO_BERTH_TEST_BERTH" claim file:later.rs \
            --run "$CARGO_BERTH_RUN" --json > "$CARGO_BERTH_TEST_TRACE.claim"
    fi
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;
const PROJECTION_PATH: &str = ".git/cargo-berth/reservations.json";
const REAL_GIT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_REAL_GIT";
const REFERENCE_FAILURE_DIAGNOSTIC: &str = "injected reference backend failure";
const REFERENCE_FAILURE_DIAGNOSTIC_ENVIRONMENT: &str =
    "CARGO_BERTH_TEST_REFERENCE_FAILURE_DIAGNOSTIC";
const REFERENCE_GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "$1" = "--no-optional-locks" ]; then
    command_name="$2"
    (
        shift 2
        command_line="$command_name"
        for argument in "$@"; do command_line="$command_line $argument"; done
        printf '%s\n' "$command_line" >> "$CARGO_BERTH_TEST_REFERENCE_TRACE"
    )
    if [ "$command_name" = "rev-parse" ]; then
        for argument in "$@"; do
            if [ "$argument" = "$CARGO_BERTH_TEST_FAILED_REFERENCE" ]; then
                reference_query_count=0
                if [ -f "$CARGO_BERTH_TEST_REFERENCE_QUERY_COUNT" ]; then
                    IFS= read -r reference_query_count < "$CARGO_BERTH_TEST_REFERENCE_QUERY_COUNT"
                fi
                reference_query_count=$((reference_query_count + 1))
                printf '%s\n' "$reference_query_count" > "$CARGO_BERTH_TEST_REFERENCE_QUERY_COUNT"
                if [ "$reference_query_count" -gt 1 ]; then
                    printf '%s\n' "$CARGO_BERTH_TEST_REFERENCE_FAILURE_DIAGNOSTIC" >&2
                    exit 128
                fi
            fi
        done
    fi
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;
const REFERENCE_QUERY_COUNT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_REFERENCE_QUERY_COUNT";
const REFERENCE_TRACE_ENVIRONMENT: &str = "CARGO_BERTH_TEST_REFERENCE_TRACE";
const RETENTION_REF_PREFIX: &str = "refs/cargo-berth/reservations/";
const CONFLICT_SESSION: &str = "conflict-session";
const SESSION_MAPPING_PATH: &str = ".git/cargo-berth/session-identities.json";

#[cfg(debug_assertions)]
fn slow_record(root: &Path) -> Value {
    let records = fs::read_to_string(root.join(".git/cargo-berth/slow-calls.jsonl"))
        .expect("read measurements");
    serde_json::from_str(records.lines().last().expect("measurement")).expect("decode measurement")
}

#[cfg(debug_assertions)]
fn assert_repeat(root: &Path, reason: &str) {
    support::assert_passes(&slow_record(root), &["First", reason]);
}

mod integration_cover {
    use std::error::Error;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::ENDED_FIRST_COVER;
    use super::FIRST_RUN;
    use super::INTEGRATION_STATE;
    use super::SECOND_RUN;
    use crate::fixtures;
    use crate::fixtures::IntegrationRepository;
    use crate::linked_checkout;

    #[test]
    fn first_lane_creates_a_cover_in_the_integration_worktree_with_its_main_diff() {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        let lane = repo.lane("cover-lane", "integration");
        let claimed = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
        fixtures::assert_success(&claimed);
        let _ = repo.measured_board();
        #[cfg(debug_assertions)]
        super::assert_repeat(repo.root(), "NewCover");
        let covers = repo.cover_claims();
        assert_eq!(covers.len(), 1, "one cover is created for integration");
        assert_eq!(
            covers[0]["source"]["covered_branch"],
            "refs/heads/integration"
        );
        assert_eq!(covers[0]["target"]["target"], "refs/heads/main");
        assert_eq!(
            covers[0]["head_snapshot"]["full_ref"],
            "refs/heads/integration"
        );
        let (integration_worktree, integration_run) =
            fixtures::worktree_identity_and_marker_run(&repo.integration);
        assert_eq!(covers[0]["actor"]["worktree"], integration_worktree);
        assert_eq!(covers[0]["actor"]["run"], integration_run);
        let lane_actor = repo
            .journal()
            .into_iter()
            .find(|event| event["op"] == "claim" && event["source"]["kind"] != "cover")
            .expect("lane claim");
        assert_ne!(
            covers[0]["actor"]["worktree"],
            lane_actor["actor"]["worktree"]
        );
        let cover_id = covers[0]["reservation_id"].as_str().expect("cover ID");
        let board = repo.board();
        let cover = fixtures::reservation_row(&board, cover_id);
        assert_eq!(cover["target"]["ref"], "refs/heads/main", "{board}");
        assert_eq!(cover["merge_extent"]["status"], "protected", "{board}");
        assert!(
            cover["merge_extent"]["scopes"]
                .as_array()
                .expect("cover scopes")
                .iter()
                .any(|scope| scope["path"] == "integration.txt"),
            "the cover includes the integration branch diff: {board}"
        );
        assert_eq!(repo.cover_claims().len(), 1);
    }

    #[test]
    fn prepared_main_hook_creates_cover_under_the_integration_checkout_actor() {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        let integration_path = repo.integration.to_str().expect("UTF-8 worktree path");
        repo.git(
            repo.root(),
            &["worktree", "remove", "--force", integration_path],
        );
        let lane = repo.lane("gate-cover-lane", "integration");
        let claimed = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
        fixtures::assert_success(&claimed);
        assert_eq!(repo.cover_claims(), [] as [serde_json::Value; 0]);

        repo.git(
            repo.root(),
            &[
                "worktree",
                "add",
                "--quiet",
                integration_path,
                "integration",
            ],
        );
        repo.commit_file(repo.root(), "main-only.txt", "main work\n", "advance main");

        let covers = repo.cover_claims();
        let cover = covers
            .first()
            .expect("the prepared main hook creates a cover");
        let (integration_worktree, integration_run) =
            fixtures::worktree_identity_and_marker_run(&repo.integration);
        let main_worktree = fixtures::checkout_files(&repo.root().join(".git"))
            .expect("find the main entry")
            .entry_id()
            .expect("main worktree identity reads");
        assert_ne!(integration_worktree, main_worktree.trim());
        assert_eq!(cover["source"]["covered_branch"], "refs/heads/integration");
        assert_eq!(cover["actor"]["worktree"], integration_worktree);
        assert_eq!(cover["actor"]["run"], integration_run);
        assert_eq!(covers.len(), 1, "the prepared main hook creates one cover");
    }

    #[test]
    fn empty_integration_footprint_waits_until_the_branch_has_work_to_cover() {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        repo.git(&repo.integration, &["reset", "--hard", "main"]);
        let lane = repo.lane("empty-cover-lane", "integration");
        let claimed = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
        fixtures::assert_success(&claimed);
        let _ = repo.board();
        assert_eq!(repo.cover_claims(), [] as [serde_json::Value; 0]);

        repo.commit_file(&repo.integration, "new.txt", "new\n", "integration work");
        let _ = repo.board();
        assert_eq!(repo.cover_claims().len(), 1);
    }

    #[test]
    fn cover_ends_after_integration_lands_by_merge_or_fast_forward() {
        std::thread::scope(|workers| {
            for merge_commit in [true, false] {
                workers.spawn(move || {
                    let repo = IntegrationRepository::from_recorded_template(crate::COVER_LANDING);
                    let state: serde_json::Value = serde_json::from_slice(
                        &fs::read(repo.root().join(".git/cover-landing.json"))
                            .expect("landing state should read"),
                    )
                    .expect("landing state should decode");
                    let lane_id = state["lane_id"].as_str().expect("lane ID").to_owned();
                    let cover_id = state["cover_id"].as_str().expect("cover ID").to_owned();
                    if merge_commit {
                        repo.git(
                            &repo.integration,
                            &["merge", "--no-ff", "--no-edit", "landing-lane"],
                        );
                    } else {
                        repo.git(&repo.integration, &["merge", "--ff-only", "landing-lane"]);
                    }
                    let lane_landed = repo.board();
                    assert_eq!(
                        fixtures::reservation_row(&lane_landed, &lane_id)["lifecycle"]["stage"],
                        "released",
                        "{lane_landed}"
                    );
                    let cover = fixtures::reservation_row(&lane_landed, &cover_id);
                    assert_eq!(cover["lifecycle"]["stage"], "active", "{lane_landed}");
                    assert!(
                        cover["merge_extent"]["scopes"]
                            .as_array()
                            .expect("cover extent")
                            .iter()
                            .any(|scope| scope["path"] == "lane.txt"),
                        "the cover grows when lane work lands: {lane_landed}"
                    );

                    if merge_commit {
                        repo.git(
                            repo.root(),
                            &["merge", "--no-ff", "--no-edit", "integration"],
                        );
                    } else {
                        repo.git(repo.root(), &["merge", "--ff-only", "integration"]);
                    }
                    let landed = repo.board();
                    assert_eq!(
                        fixtures::reservation_row(&landed, &cover_id)["lifecycle"]["stage"],
                        "released",
                        "{landed}"
                    );
                    assert_eq!(
                        fixtures::reservation_row(&landed, &lane_id)["lifecycle"]["stage"],
                        "released",
                        "{landed}"
                    );
                    repo.remove_integration_branch();
                    let deleted = repo.board();
                    assert!(
                        deleted["payload"]["data"]["alerts"]["entries"]
                            .as_array()
                            .expect("board alerts")
                            .iter()
                            .all(|alert| alert["kind"] != "target_missing"
                                && alert["kind"] != "target_uncovered"),
                        "{deleted}"
                    );
                });
            }
        });
    }

    #[test]
    fn a_later_lane_gets_a_new_cover_after_the_previous_cover_ends() {
        let repo = IntegrationRepository::from_recorded_template(ENDED_FIRST_COVER);
        let first_cover = fs::read_to_string(repo.root().join(INTEGRATION_STATE))
            .expect("first cover id should read");
        let landed = repo.board();
        assert_eq!(
            fixtures::reservation_row(&landed, &first_cover)["lifecycle"]["stage"],
            "released",
            "{landed}"
        );
        claim_later_lane(&repo);
        let _ = repo.board();
        let covers = repo.cover_claims();
        assert_eq!(covers.len(), 2);
        assert_ne!(covers[0]["reservation_id"], covers[1]["reservation_id"]);
        let board = repo.board();
        let second_cover = covers[1]["reservation_id"]
            .as_str()
            .expect("second cover ID");
        assert_eq!(
            fixtures::reservation_row(&board, second_cover)["lifecycle"]["stage"],
            "active",
            "{board}"
        );
    }

    fn claim_later_lane(repo: &IntegrationRepository) {
        repo.commit_file(
            &repo.integration,
            "later.txt",
            "later\n",
            "later integration work",
        );
        let later = repo.lane("later-cover-lane", "integration");
        let later_claim = repo.claim(&later, "file:later-lane.txt", FIRST_RUN, None);
        fixtures::assert_success(&later_claim);
    }

    #[test]
    fn a_later_cover_does_not_revive_an_ended_run() -> Result<(), Box<dyn Error>> {
        let repo = IntegrationRepository::from_recorded_template(ENDED_FIRST_COVER);
        let _ = repo.board();
        let first = repo.cover_claims();
        let [cover] = first.as_slice() else {
            return Err("expected one original cover".into());
        };
        let ended = cover["actor"]["run"].as_str().ok_or("missing run")?;
        let id = cover["reservation_id"].as_str().ok_or("missing cover ID")?;
        claim_later_lane(&repo);
        let admin = linked_checkout::administrative_directory(&repo.integration);
        let marker = fixtures::checkout_files(&admin)?.marker()?;
        fs::write(&marker, format!("{ended}\n"))?;
        let board = repo.board();
        assert_eq!(
            fixtures::reservation_row(&board, id)["lifecycle"]["stage"],
            "released",
            "{board}"
        );
        let covers = repo.cover_claims();
        let [_, later] = covers.as_slice() else {
            return Err("expected a second cover".into());
        };
        let run = later["actor"]["run"].as_str().ok_or("missing later run")?;
        assert_ne!(run, ended, "the later cover reused the ended run");
        assert_eq!(fs::read_to_string(marker)?.trim(), run);
        Ok(())
    }

    #[test]
    fn a_new_cover_gets_its_marker_when_the_entry_list_fails() -> Result<(), Box<dyn Error>> {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        fixtures::assert_success(&repo.run(&repo.integration, &["board", "--json"]));
        let lane = repo.lane("cover-lane", "integration");
        fixtures::assert_success(&repo.claim(&lane, "file:lane.txt", FIRST_RUN, None));
        let admin = linked_checkout::administrative_directory(&repo.integration);
        let marker = fixtures::checkout_files(&admin)?.marker()?;
        assert!(!marker.try_exists()?);
        let entries = repo.root().join(".git/cargo-berth/checkouts");
        let saved = entries.metadata()?.permissions();
        fs::set_permissions(&entries, fs::Permissions::from_mode(0o300))?;
        let board = repo.run(repo.root(), &["board", "--json"]);
        fs::set_permissions(&entries, saved)?;
        fixtures::assert_success(&board);
        let answer: serde_json::Value = serde_json::from_slice(&board.stdout)?;
        assert!(
            answer["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .ok_or("missing alerts")?
                .iter()
                .any(|alert| alert["kind"] == "checkout_repair_failed")
        );
        let claims = repo.cover_claims();
        let [cover] = claims.as_slice() else {
            return Err("expected one cover".into());
        };
        let run = cover["actor"]["run"].as_str().ok_or("missing run")?;
        assert_eq!(fs::read_to_string(&marker)?.trim(), run);
        let _ = repo.board();
        assert_eq!(fs::read_to_string(marker)?.trim(), run);
        Ok(())
    }

    #[test]
    fn cover_uses_existing_marker_and_unmapped_session_respects_its_held_paths() {
        for existing_marker in [false, true] {
            let repo =
                IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
            let lane = repo.lane("session-cover-lane", "integration");
            let admin = linked_checkout::administrative_directory(&repo.integration);
            let files = fixtures::checkout_files(&admin).expect("find the integration entry");
            let claimed = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
            fixtures::assert_success(&claimed);
            if existing_marker {
                // Only a Git marker can supply a run with no retained history.
                fs::write(&files.legacy_marker, format!("{SECOND_RUN}\n")).expect("marker writes");
            }
            let _ = repo.board();
            let covers = repo.cover_claims();
            assert_eq!(covers.len(), 1);
            let run = covers[0]["actor"]["run"].as_str().expect("cover run");
            let marker = files.marker().expect("find the cover marker");
            assert_eq!(
                fs::read_to_string(&marker).expect("cover marker").trim(),
                run
            );
            if existing_marker {
                assert_eq!(run, SECOND_RUN);
            }
            let cover_id = covers[0]["reservation_id"].as_str().expect("cover ID");
            let checked = super::run_berth_with_session(
                &repo.integration,
                &["check", "file:integration.txt", "--json"],
                "unmapped-cover-session",
            );
            fixtures::assert_success(&checked);
            let response = fixtures::json(&checked);
            assert_eq!(response["status"], "clear", "{response}");
            assert_eq!(
                response["payload"]["data"]["acquisition"]["kind"],
                "already_held"
            );
            assert!(
                response["reservations"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == cover_id)),
                "the cover already holds the requested path: {response}"
            );
        }
    }
}

#[derive(Clone, Copy)]
enum ReferenceQueryBehavior<'revision> {
    Observe,
    FailTrunkRevision(&'revision str),
}

struct ClaimGitTrace {
    output:   Output,
    commands: Vec<String>,
}

/// The two runs and the one worktree a `worktree_held_by_another_run` refusal names.
struct WorktreeOccupancy<'facts> {
    /// The run already holding active work in the worktree.
    incumbent_run:            &'facts str,
    /// The active reservation that run holds.
    incumbent_reservation_id: &'facts str,
    /// The run the refused command presented.
    issuing_run:              &'facts str,
    /// The checkout both runs name.
    issuing_root:             &'facts Path,
}

#[test]
fn checkpoint_retains_commit_after_branch_deletion_and_git_gc() {
    let repository = initialized_repository();
    git(repository.path(), &["switch", "--quiet", "-c", "phase"]);
    commit_file(
        repository.path(),
        "src/lib.rs",
        "phase work\n",
        "phase work",
    );
    let claim = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    let reservation_id = reservation_id(&claim);

    let release = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert_reservation_open(&release);
    assert_eq!(json_output(&release)["status"], "outstanding");
    let protected_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    assert_eq!(
        git_stdout(
            repository.path(),
            &[
                "rev-parse",
                &format!("{RETENTION_REF_PREFIX}{reservation_id}")
            ],
        ),
        protected_tip
    );

    git(repository.path(), &["switch", "--quiet", "main"]);
    git(repository.path(), &["branch", "-D", "phase"]);
    git(
        repository.path(),
        &["reflog", "expire", "--expire=now", "--all"],
    );
    git(repository.path(), &["gc", "--prune=now"]);

    assert_eq!(
        git_stdout(repository.path(), &["cat-file", "-t", &protected_tip],),
        "commit"
    );
}

#[test]
fn resolve_reports_failed_session_mapping_retirement() {
    let repository = initialized_repository();
    let session_id = "resolve-retirement-failure";
    let claim = run_berth_with_session(
        repository.path(),
        &["claim", "file:session-mapped", "--run", FIRST_RUN, "--json"],
        session_id,
    );
    assert!(claim.status.success());
    let reservation_id = reservation_id(&claim);
    let mapping_path = repository.path().join(SESSION_MAPPING_PATH);
    assert!(
        fs::read_to_string(&mapping_path)
            .expect("session mapping should read")
            .contains(session_id)
    );
    fs::remove_file(&mapping_path).expect("session mapping should remove");
    fs::create_dir(&mapping_path).expect("mapping destination directory should exist");

    let resolved = run_berth(
        repository.path(),
        &[
            "resolve",
            &reservation_id,
            "--abandon",
            "--why",
            "confirmed mapped work abandonment",
            "--json",
        ],
    );
    let resolved_json = json_output(&resolved);

    assert!(resolved.status.success());
    assert_eq!(resolved_json["payload"]["data"]["status"], "released");
    assert_eq!(
        resolved_json["payload"]["data"]["session_mapping_publication"]["status"],
        "unavailable"
    );
    assert!(
        resolved_json["message"].as_str().is_some_and(
            |message| message.contains("harness session mapping could not be published")
        )
    );
}

#[test]
fn a_release_that_changed_nothing_does_not_repeat_the_sentence_of_one_that_acted() {
    let repository = COMMITTED_POLICY_REPOSITORY.instantiate();
    git(repository.path(), &["switch", "--quiet", "-c", "phase"]);
    commit_file(
        repository.path(),
        "src/lib.rs",
        "phase work\n",
        "phase work",
    );
    let claim = claim(repository.path(), "tree:src", FIRST_RUN);
    let reservation_id = reservation_id(&claim);
    let checkpointed = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert_reservation_open(&checkpointed);
    let checkpointed = json_output(&checkpointed);
    assert_eq!(checkpointed["payload"]["data"]["status"], "checkpointed");
    let acted = checkpointed["message"]
        .as_str()
        .expect("checkpoint should describe its action");
    git(repository.path(), &["switch", "--quiet", "main"]);
    git(
        repository.path(),
        &["merge", "--quiet", "--ff-only", "phase"],
    );

    let settled = run_berth(repository.path(), &["board", "--json"]);
    assert!(settled.status.success());
    let repeated = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    let repeated = json_output(&repeated);
    assert_eq!(repeated["payload"]["data"]["status"], "already_settled");
    let unchanged = repeated["message"]
        .as_str()
        .expect("repeated release should carry a message");
    assert_ne!(
        unchanged, acted,
        "a release that did nothing must read differently from one that acted"
    );
    assert!(
        unchanged.contains("was already released"),
        "a repeated release should name the disposition it found: {unchanged}"
    );
}

#[test]
fn released_reservation_stays_clear_after_trunk_rewrite_without_git_on_check() {
    let repository = COMMITTED_POLICY_REPOSITORY.instantiate();
    // This fixture exercises a released holder only; commits must not add live first touches.
    git(repository.path(), &DISABLE_HOOKS);
    git(repository.path(), &["tag", "--force", INITIAL_COMMIT_TAG]);
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    GIT.run_without_hooks(repository.path(), ["switch", "--quiet", "-c", "phase"]);
    commit_file(
        repository.path(),
        "src/lib.rs",
        "phase work\n",
        "phase work",
    );
    let claim = claim(repository.path(), "tree:src", FIRST_RUN);
    let reservation_id = reservation_id(&claim);
    assert_reservation_open(&run_berth(repository.path(), &["release", &reservation_id]));

    git(repository.path(), &["switch", "--quiet", "main"]);
    git(
        repository.path(),
        &["merge", "--quiet", "--ff-only", "phase"],
    );
    let integrated = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert_eq!(json_output(&integrated)["status"], "integrated");
    let terminal = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert_eq!(
        json_output(&terminal)["payload"]["data"]["status"],
        "already_settled"
    );

    git(
        repository.path(),
        &["reset", "--hard", "--quiet", INITIAL_COMMIT_TAG],
    );
    let rewritten = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert_eq!(json_output(&rewritten)["status"], "trunk_rewritten");
    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should delete");
    assert!(run_berth(repository.path(), &["init"]).status.success());
    let claim_count = journal_events(repository.path(), "claim").len();
    assert_eq!(
        claim_count, 1,
        "fixture must contain only the released holder"
    );
    let empty_path = tempdir().expect("empty PATH should exist");
    let check = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["check", "file:src/lib.rs", "--json"])
        .current_dir(&second_root)
        .env("PATH", empty_path.path())
        .env(RUN_ENVIRONMENT, SECOND_RUN)
        .output()
        .expect("check should run without git");
    assert!(check.status.success());
    assert_eq!(json_output(&check)["status"], "clear");
}

#[test]
fn stored_integrated_evidence_is_revalidated_before_release() {
    let repository = initialized_repository();
    GIT.run_without_hooks(repository.path(), ["switch", "--quiet", "-c", "phase"]);
    commit_file(
        repository.path(),
        "src/lib.rs",
        "phase work\n",
        "phase work",
    );
    let claim = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    let reservation_id = reservation_id(&claim);
    assert_reservation_open(&run_berth(repository.path(), &["release", &reservation_id]));
    git(repository.path(), &["switch", "--quiet", "main"]);
    git(
        repository.path(),
        &["merge", "--quiet", "--ff-only", "phase"],
    );
    let integrated = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert_eq!(
        json_output(&integrated)["payload"]["data"]["status"],
        "released"
    );

    git(
        repository.path(),
        &["reset", "--hard", "--quiet", INITIAL_COMMIT_TAG],
    );
    let releases_before_revalidation = read_journal(repository.path())
        .iter()
        .filter(|event| event["op"] == "release" && event["reservation_id"] == reservation_id)
        .count();
    let rewritten = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    let rewritten_json = json_output(&rewritten);

    assert_eq!(rewritten_json["status"], "trunk_rewritten");
    assert_eq!(
        read_journal(repository.path())
            .iter()
            .filter(|event| event["op"] == "release" && event["reservation_id"] == reservation_id)
            .count(),
        releases_before_revalidation,
        "changed evidence must not append a second settlement"
    );
    assert_eq!(
        rewritten_json["payload"]["data"]["status"],
        "evidence_revalidated"
    );
    assert_eq!(
        rewritten_json["payload"]["data"]["evidence"]["status"],
        "trunk_rewritten"
    );
}

#[test]
fn foreign_active_reservation_cannot_checkpoint_the_invoking_head() {
    let repository = initialized_repository();
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let foreign_worktree = worktree_parent.path().join("foreign");
    GIT.add_worktree_without_hooks(repository.path(), &foreign_worktree, "phase", "HEAD");
    assert!(run_berth(&foreign_worktree, &["init"]).status.success());
    commit_file(
        &foreign_worktree,
        "src/lib.rs",
        "phase work\n",
        "phase work",
    );
    let claim = claim(&foreign_worktree, "file:src/lib.rs", FIRST_RUN);
    let reservation_id = reservation_id(&claim);

    let release = run_berth(repository.path(), &["release", &reservation_id, "--json"]);

    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_eq!(json_output(&release)["status"], "invalid_input");
    let retention_ref = git_command(BERTH_EXECUTABLE)
        .args([
            "rev-parse",
            "--verify",
            &format!("{RETENTION_REF_PREFIX}{reservation_id}"),
        ])
        .current_dir(repository.path())
        .output()
        .expect("retention ref lookup should run");
    assert!(!retention_ref.status.success());
}

#[test]
fn rebase_resnapshot_updates_protected_tip_and_retention_ref() {
    let repository = initialized_repository();
    git(repository.path(), &["switch", "--quiet", "-c", "phase"]);
    commit_file(
        repository.path(),
        "src/lib.rs",
        "first\n",
        "first phase commit",
    );
    let claim = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    let reservation_id = reservation_id(&claim);
    assert_reservation_open(&run_berth(repository.path(), &["release", &reservation_id]));
    commit_file(
        repository.path(),
        "src/lib.rs",
        "second\n",
        "rebased result",
    );
    let replacement_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);

    let resnapshot = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    fixtures::assert_reservation_open(&resnapshot);
    assert!(
        json_output(&resnapshot)["message"]
            .as_str()
            .expect("resnapshot message")
            .contains("Merge the work into main.")
    );

    assert_eq!(
        json_output(&resnapshot)["payload"]["data"]["status"],
        "resnapshotted"
    );
    assert_eq!(
        git_stdout(
            repository.path(),
            &[
                "rev-parse",
                &format!("{RETENTION_REF_PREFIX}{reservation_id}")
            ],
        ),
        replacement_tip
    );
}

#[test]
fn outstanding_rebase_uses_its_integration_target_as_the_new_anchor() {
    let repo = IntegrationRepository::from_recorded_template(ADVANCED_TARGET_CHECKPOINT);
    let lane = repo
        .root()
        .join(".git/fixture-worktrees/target-rebase-lane");
    let target_rebase_templates::TargetCheckpoint {
        id,
        anchor: target_tip,
    } = serde_json::from_slice(
        &fs::read(repo.root().join(TARGET_REBASE_STATE)).expect("target checkpoint should read"),
    )
    .expect("target checkpoint should decode");
    repo.git(&lane, &["rebase", "integration"]);
    let observed = repo.run(&lane, &["board", "--json"]);
    assert_success(&observed);
    assert_eq!(
        json(&observed)["payload"]["data"]["git_cost"]["trunk_resolution_calls"],
        3
    );
    let events = repo.journal();
    let reanchor = events
        .iter()
        .rev()
        .find(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
        .expect("rebase records a resnapshot");
    assert_eq!(reanchor["snapshot"]["stage"], "outstanding");
    assert_eq!(reanchor["snapshot"]["trunk_oid"], target_tip);
}

#[test]
fn outstanding_rebase_uses_trunk_when_its_integration_target_disappears() {
    let repo = IntegrationRepository::from_recorded_template(MISSING_TARGET_CHECKPOINT);
    let lane = repo
        .root()
        .join(".git/fixture-worktrees/missing-target-rebase-lane");
    let target_rebase_templates::TargetCheckpoint {
        id,
        anchor: trunk_tip,
    } = serde_json::from_slice(
        &fs::read(repo.root().join(TARGET_REBASE_STATE)).expect("target checkpoint should read"),
    )
    .expect("target checkpoint should decode");
    repo.remove_integration_branch();
    repo.git(&lane, &["rebase", "main"]);

    let observed = repo.run(&lane, &["board", "--json"]);
    assert_success(&observed);
    assert_eq!(
        json(&observed)["payload"]["data"]["git_cost"]["trunk_resolution_calls"],
        3
    );
    let events = repo.journal();
    let reanchor = events
        .iter()
        .rev()
        .find(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
        .expect("rebase records a resnapshot");
    assert_eq!(reanchor["snapshot"]["stage"], "outstanding");
    assert_eq!(reanchor["snapshot"]["trunk_oid"], trunk_tip);
}

#[test]
fn failed_journal_append_does_not_move_the_retention_ref() {
    std::thread::scope(|workers| {
        workers.spawn(|| {
            let repository = initialized_repository();
            git(repository.path(), &["switch", "--quiet", "-c", "phase"]);
            commit_file(
                repository.path(),
                "src/lib.rs",
                "first\n",
                "first phase commit",
            );
            let claim = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
            let reservation_id = reservation_id(&claim);
            assert_reservation_open(&run_berth(repository.path(), &["release", &reservation_id]));
            let retention_ref = format!("{RETENTION_REF_PREFIX}{reservation_id}");
            let retained_tip_before = git_stdout(repository.path(), &["rev-parse", &retention_ref]);
            commit_file(
                repository.path(),
                "src/lib.rs",
                "replacement\n",
                "replacement phase commit",
            );
            let replacement_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
            assert_ne!(retained_tip_before, replacement_tip);

            let (wrapper_directory, wrapped_path) = git_wrapper(PAUSING_GIT_WRAPPER);
            let ready_path = wrapper_directory.path().join("ready");
            let mut pause_pipe = PausePipe::create(wrapper_directory.path().join("continue"))
                .expect("continuation FIFO should be created");
            let mut release = TestProcessGroup::spawn(
                berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
                    .args(["release", &reservation_id, "--json"])
                    .current_dir(repository.path())
                    .env("PATH", wrapped_path)
                    .env("CARGO_BERTH_TEST_GIT_READY", &ready_path)
                    .env("CARGO_BERTH_TEST_GIT_CONTINUE", pause_pipe.path())
                    .env("CARGO_BERTH_TEST_REAL_GIT", git_binary())
                    .env_remove(RUN_ENVIRONMENT)
                    .stdin(Stdio::null()),
            )
            .expect("release should start");
            wait_for_path(&ready_path, release.child_mut());

            let journal_path = repository.path().join(JOURNAL_PATH);
            let original_permissions = fs::metadata(&journal_path)
                .expect("journal metadata should read")
                .permissions();
            let mut read_only_permissions = original_permissions.clone();
            read_only_permissions.set_mode(original_permissions.mode() & !0o222);
            fs::set_permissions(&journal_path, read_only_permissions)
                .expect("journal should become read-only");
            pause_pipe.resume().expect("git wrapper should continue");
            let release = release
                .wait_with_output()
                .expect("release should finish after append failure");
            fs::set_permissions(&journal_path, original_permissions)
                .expect("journal permissions should restore");

            assert_eq!(release.status.code(), Some(4));
            assert_eq!(
                git_stdout(repository.path(), &["rev-parse", &retention_ref]),
                retained_tip_before
            );
        });
        reanchoring::failed_append_preserves_rewrite_marker_and_retention();
    });
}

#[test]
fn two_rebase_history_copies_keep_owners_and_drain_their_markers() {
    reanchoring::two_rebase_history_copies_keep_owners_and_drain_their_markers();
}

#[test]
fn checkpoint_ranges_survive_two_rebases_reconciled_before_fast_forward() {
    reanchoring::checkpoint_ranges_survive_two_rebases_reconciled_before_fast_forward();
}

#[test]
fn checkpoint_ranges_survive_two_rebases_reconciled_during_integration() {
    reanchoring::checkpoint_ranges_survive_two_rebases_reconciled_during_integration();
}

#[test]
fn uninterrupted_apply_rebase_reanchors_only_the_checkpoint_commit() {
    reanchoring::uninterrupted_apply_rebase_reanchors_only_the_checkpoint_commit();
}

#[test]
fn an_amend_that_drops_an_accepted_file_keeps_the_protected_checkpoint() {
    reanchoring::an_amend_that_drops_an_accepted_file_keeps_the_protected_checkpoint();
}

#[test]
fn an_amend_that_adds_an_unreserved_file_protects_it_until_it_lands() {
    reanchoring::an_amend_that_adds_an_unreserved_file_protects_it_until_it_lands();
}

#[test]
fn a_rebase_that_puts_a_later_commit_first_protects_its_unreserved_file() {
    reanchoring::a_rebase_that_puts_a_later_commit_first_protects_its_unreserved_file();
}

#[test]
fn a_release_names_the_file_that_stops_the_move_to_an_amended_commit() {
    reanchoring::a_release_names_the_file_that_stops_the_move_to_an_amended_commit();
}

#[test]
fn a_waiting_rewrite_after_a_merge_names_only_the_repeated_release() {
    reanchoring::a_waiting_rewrite_after_a_merge_names_only_the_repeated_release();
}

#[test]
fn a_waiting_rewrite_names_the_accepted_file_without_other_commands() {
    reanchoring::a_waiting_rewrite_names_the_accepted_file_without_other_commands();
}

#[test]
fn a_release_between_two_rewrites_asks_for_the_same_command_again() {
    reanchoring::a_release_between_two_rewrites_asks_for_the_same_command_again();
}

#[test]
fn a_release_imports_its_rewrite_before_the_earlier_marker_of_another_reservation() {
    reanchoring::a_release_imports_its_rewrite_before_the_earlier_marker_of_another_reservation();
}

#[test]
fn a_release_with_an_unreadable_rewrite_names_the_protected_tip() {
    reanchoring::a_release_with_an_unreadable_rewrite_names_the_protected_tip();
}

#[test]
fn a_release_keeps_an_amended_commit_that_it_cannot_judge() {
    reanchoring::a_release_keeps_an_amended_commit_that_it_cannot_judge();
}

#[test]
fn a_reservation_stays_open_until_a_ref_holds_its_amended_commit() {
    reanchoring::a_reservation_stays_open_until_a_ref_holds_its_amended_commit();
}

#[test]
fn a_refused_ref_permits_release_claim_and_check_in_other_worktrees() {
    reanchoring::a_refused_ref_permits_release_claim_and_check_in_other_worktrees();
}

#[test]
fn a_refused_ref_permits_order_renew_and_retarget_for_other_reservations() {
    reanchoring::a_refused_ref_permits_order_renew_and_retarget_for_other_reservations();
}

#[test]
fn an_edit_of_a_free_file_continues_beside_a_refused_ref() {
    reanchoring::an_edit_of_a_free_file_continues_beside_a_refused_ref();
}

#[test]
fn an_old_unchanged_reservation_stays_open_beside_a_refused_ref() {
    reanchoring::an_old_unchanged_reservation_stays_open_beside_a_refused_ref();
}

#[test]
fn a_refused_ref_puts_no_end_of_its_reservation_in_the_journal() {
    reanchoring::a_refused_ref_puts_no_end_of_its_reservation_in_the_journal();
}

#[test]
fn a_refused_ref_keeps_the_marker_of_a_refused_rewrite() {
    reanchoring::a_refused_ref_keeps_the_marker_of_a_refused_rewrite();
}

#[test]
fn a_refused_ref_leaves_the_next_comparison_for_another_rewrite() {
    reanchoring::a_refused_ref_leaves_the_next_comparison_for_another_rewrite();
}

#[test]
fn a_refused_ref_keeps_the_split_tip_above_the_last_pair() {
    reanchoring::a_refused_ref_keeps_the_split_tip_above_the_last_pair();
}

#[test]
fn a_rewrite_that_waits_for_its_comparison_keeps_its_new_commit() {
    reanchoring::a_rewrite_that_waits_for_its_comparison_keeps_its_new_commit();
}

#[test]
fn a_rebase_skips_rev_list_with_another_active_reservation() {
    reanchoring::a_rebase_skips_rev_list_with_another_active_reservation();
}

#[test]
fn a_rebase_skips_rev_list_with_another_outstanding_reservation() {
    reanchoring::a_rebase_skips_rev_list_with_another_outstanding_reservation();
}

#[test]
fn a_refused_ref_costs_one_rev_list_per_board_with_another_active_reservation() {
    reanchoring::a_refused_ref_costs_one_rev_list_per_board_with_another_active_reservation();
}

#[test]
fn a_refused_ref_costs_one_rev_list_per_board_with_another_outstanding_reservation() {
    reanchoring::a_refused_ref_costs_one_rev_list_per_board_with_another_outstanding_reservation();
}

#[test]
fn a_rebase_in_progress_does_not_lose_an_amended_commit() {
    reanchoring::a_rebase_in_progress_does_not_lose_an_amended_commit();
}

#[test]
fn an_unreadable_history_does_not_lose_an_amended_commit() {
    reanchoring::an_unreadable_history_does_not_lose_an_amended_commit();
}

#[test]
fn a_second_amend_of_the_protected_commit_does_not_lose_its_commit() {
    reanchoring::a_second_amend_of_the_protected_commit_does_not_lose_its_commit();
}

#[test]
fn a_moved_checkpoint_does_not_lose_the_commit_of_a_second_amend() {
    reanchoring::a_moved_checkpoint_does_not_lose_the_commit_of_a_second_amend();
}

#[test]
fn a_rewrite_that_drops_the_last_commit_does_not_lose_its_new_commit() {
    reanchoring::a_rewrite_that_drops_the_last_commit_does_not_lose_its_new_commit();
}

#[test]
fn an_amend_of_a_rebased_commit_does_not_lose_its_commit() {
    reanchoring::an_amend_of_a_rebased_commit_does_not_lose_its_commit();
}

#[test]
fn an_amend_of_a_commit_that_a_rebase_added_does_not_lose_its_commit() {
    reanchoring::an_amend_of_a_commit_that_a_rebase_added_does_not_lose_its_commit();
}

#[test]
fn an_amend_of_a_refused_commit_does_not_lose_its_commit() {
    reanchoring::an_amend_of_a_refused_commit_does_not_lose_its_commit();
}

#[test]
fn an_order_does_not_refuse_the_integration_of_a_reservation_with_a_refused_ref() {
    reanchoring::an_order_does_not_refuse_the_integration_of_a_reservation_with_a_refused_ref();
}

#[test]
fn an_overlap_does_not_refuse_a_reservation_that_only_a_refused_ref_keeps_open() {
    reanchoring::an_overlap_does_not_refuse_a_reservation_that_only_a_refused_ref_keeps_open();
}

#[test]
fn the_audit_of_a_committed_update_names_a_refused_ref() {
    reanchoring::the_audit_of_a_committed_update_names_a_refused_ref();
}

#[test]
fn a_gate_that_ends_a_reservation_keeps_its_amended_commit() {
    reanchoring::a_gate_that_ends_a_reservation_keeps_its_amended_commit();
}

#[test]
fn a_gate_with_a_refused_ref_permits_the_update_and_ends_the_reservation_later() {
    reanchoring::a_gate_with_a_refused_ref_permits_the_update_and_ends_the_reservation_later();
}

#[test]
fn a_refused_ref_in_the_gate_does_not_keep_another_reservation_open() {
    reanchoring::a_refused_ref_in_the_gate_does_not_keep_another_reservation_open();
}

#[test]
fn an_order_does_not_refuse_a_reservation_that_only_a_refused_ref_keeps_open() {
    reanchoring::an_order_does_not_refuse_a_reservation_that_only_a_refused_ref_keeps_open();
}

#[test]
fn a_used_force_permit_is_recorded_beside_a_refused_ref() {
    reanchoring::a_used_force_permit_is_recorded_beside_a_refused_ref();
}

#[test]
fn an_order_still_refuses_unlanded_work_when_git_refuses_its_ref() {
    reanchoring::an_order_still_refuses_unlanded_work_when_git_refuses_its_ref();
}

#[test]
fn a_rewrite_that_cannot_move_does_not_stop_the_end_of_another_reservation() {
    reanchoring::a_rewrite_that_cannot_move_does_not_stop_the_end_of_another_reservation();
}

#[test]
fn a_rebase_that_drops_a_change_of_an_accepted_file_keeps_the_protected_checkpoint() {
    reanchoring::a_rebase_that_drops_a_change_of_an_accepted_file_keeps_the_protected_checkpoint();
}

#[test]
fn a_skipped_commit_of_an_accepted_file_keeps_the_protected_checkpoint() {
    reanchoring::a_skipped_commit_of_an_accepted_file_keeps_the_protected_checkpoint();
}

#[test]
fn one_skipped_commit_of_an_accepted_file_keeps_the_protected_checkpoint() {
    reanchoring::one_skipped_commit_of_an_accepted_file_keeps_the_protected_checkpoint();
}

#[test]
fn conflicted_apply_rebase_reanchors_only_the_checkpoint_commit() {
    reanchoring::conflicted_apply_rebase_reanchors_only_the_checkpoint_commit();
}

#[test]
fn side_branch_creation_during_stopped_apply_rebase_preserves_checkpoint_capture() {
    reanchoring::side_branch_creation_during_stopped_apply_rebase_preserves_checkpoint_capture();
}

#[test]
fn rebase_onto_another_reservation_keeps_its_work_outside_the_active_phase() {
    reanchoring::rebase_onto_another_reservation_keeps_its_work_outside_the_active_phase();
}

#[test]
fn rebase_onto_another_reservation_keeps_its_work_outside_the_checkpoint() {
    reanchoring::rebase_onto_another_reservation_keeps_its_work_outside_the_checkpoint();
}

#[test]
fn pruned_unneeded_rewrite_pair_does_not_prevent_marker_retirement() {
    reanchoring::pruned_unneeded_rewrite_pair_does_not_prevent_marker_retirement();
}

#[test]
fn interactive_split_keeps_both_protected_hunks_in_the_checkpoint() {
    reanchoring::interactive_split_keeps_both_protected_hunks_in_the_checkpoint();
}

#[test]
fn soft_reset_split_keeps_both_protected_hunks_in_the_checkpoint() {
    reanchoring::soft_reset_split_keeps_both_protected_hunks_in_the_checkpoint();
}

#[test]
fn interactive_split_keeps_both_protected_hunks_in_the_active_phase() {
    reanchoring::interactive_split_keeps_both_protected_hunks_in_the_active_phase();
}

#[test]
fn soft_reset_split_keeps_both_protected_hunks_in_the_active_phase() {
    reanchoring::soft_reset_split_keeps_both_protected_hunks_in_the_active_phase();
}

#[test]
fn unreadable_bypass_marker_does_not_block_rewrite_reconciliation() {
    reanchoring::unreadable_bypass_marker_does_not_block_rewrite_reconciliation();
}

#[test]
fn transient_mapped_comparison_failure_preserves_the_rewrite_for_retry() {
    reanchoring::transient_mapped_comparison_failure_preserves_the_rewrite_for_retry();
}

#[test]
fn transient_old_phase_read_failure_preserves_the_rewrite_for_retry() {
    reanchoring::transient_old_phase_read_failure_preserves_the_rewrite_for_retry();
}

#[test]
fn a_failed_read_of_the_rewritten_files_preserves_the_rewrite_for_retry() {
    reanchoring::a_failed_read_of_the_rewritten_files_preserves_the_rewrite_for_retry();
}

#[test]
fn a_failed_read_of_the_lower_commits_preserves_the_rewrite_for_retry() {
    reanchoring::a_failed_read_of_the_lower_commits_preserves_the_rewrite_for_retry();
}

#[test]
fn created_commit_read_failure_errors_capture_without_writing_a_marker() {
    reanchoring::created_commit_read_failure_errors_capture_without_writing_a_marker();
}

#[test]
fn split_rebase_captures_an_active_phases_rewritten_retention_ref() {
    reanchoring::split_rebase_captures_an_active_phases_rewritten_retention_ref();
}

#[test]
fn split_rebase_captures_stacked_branches_rewritten_with_update_refs() {
    reanchoring::split_rebase_captures_stacked_branches_rewritten_with_update_refs();
}

#[test]
fn split_rebase_captures_switching_the_issuing_checkout_before_board() {
    reanchoring::split_rebase_captures_switching_the_issuing_checkout_before_board();
}

#[test]
fn split_checkpoint_survives_an_active_phases_rewritten_retention_ref() {
    reanchoring::split_checkpoint_survives_an_active_phases_rewritten_retention_ref();
}

#[test]
fn split_checkpoint_survives_stacked_branches_rewritten_with_update_refs() {
    reanchoring::split_checkpoint_survives_stacked_branches_rewritten_with_update_refs();
}

#[test]
fn dropping_a_split_hunk_keeps_the_retention_checkpoint_outstanding() {
    reanchoring::dropping_a_split_hunk_keeps_the_retention_checkpoint_outstanding();
}

#[test]
fn dropping_a_split_hunk_keeps_the_updated_sibling_checkpoint_outstanding() {
    reanchoring::dropping_a_split_hunk_keeps_the_updated_sibling_checkpoint_outstanding();
}

#[test]
fn upper_checkpoint_keeps_the_full_split_interval_when_update_refs_writes_upper_first() {
    reanchoring::upper_checkpoint_keeps_the_full_split_interval_when_update_refs_writes_upper_first(
    );
}

#[test]
fn upper_checkpoint_keeps_the_full_split_interval_when_update_refs_writes_lower_first() {
    reanchoring::upper_checkpoint_keeps_the_full_split_interval_when_update_refs_writes_lower_first(
    );
}

#[test]
fn unreadable_rebase_onto_errors_capture_without_writing_a_marker() {
    reanchoring::unreadable_rebase_onto_errors_capture_without_writing_a_marker();
}

#[test]
fn split_checkpoint_survives_switching_the_issuing_checkout_before_board() {
    reanchoring::split_checkpoint_survives_switching_the_issuing_checkout_before_board();
}

#[test]
fn dropping_a_split_hunk_keeps_the_switched_checkout_checkpoint_outstanding() {
    reanchoring::dropping_a_split_hunk_keeps_the_switched_checkout_checkpoint_outstanding();
}

#[test]
fn dropping_a_hunk_after_interactive_checkpoint_split_keeps_it_outstanding() {
    reanchoring::dropping_a_hunk_after_interactive_checkpoint_split_keeps_it_outstanding();
}

#[test]
fn dropping_a_hunk_after_soft_active_split_keeps_it_outstanding() {
    reanchoring::dropping_a_hunk_after_soft_active_split_keeps_it_outstanding();
}

#[test]
fn dropping_a_hunk_after_soft_checkpoint_split_keeps_it_outstanding() {
    reanchoring::dropping_a_hunk_after_soft_checkpoint_split_keeps_it_outstanding();
}

#[test]
fn aborted_rebase_does_not_leave_a_rewrite_marker() {
    reanchoring::aborted_rebase_does_not_leave_a_rewrite_marker();
}

#[test]
fn stopped_rebase_defers_a_pending_reanchor() {
    reanchoring::stopped_rebase_defers_a_pending_reanchor();
}

#[test]
fn refused_reanchor_preserves_live_and_orphaned_checkpoint_anchors() {
    reanchoring::refused_reanchor_preserves_live_and_orphaned_checkpoint_anchors();
}

#[test]
fn mixed_rewrite_and_bypass_markers_report_only_the_bypass() {
    reanchoring::mixed_rewrite_and_bypass_markers_report_only_the_bypass();
}

#[test]
fn drift_cleans_up_rewrite_markers_without_reporting_bypasses() {
    reanchoring::drift_cleans_up_rewrite_markers_without_reporting_bypasses();
}

#[test]
fn missing_trunk_is_recorded_as_an_unresolved_reference() {
    let repository = initialized_repository();
    let missing_reference = "refs/heads/missing-trunk";
    configure_trunk(repository.path(), "missing-trunk");

    let claimed = claim(repository.path(), "file:README.md", FIRST_RUN);

    assert!(
        claimed.status.success(),
        "claim with a missing trunk failed: {}",
        String::from_utf8_lossy(&claimed.stdout)
    );
    assert_eq!(
        last_claim_event(repository.path())["trunk_at_claim"]["reference"],
        missing_reference
    );
}

#[test]
fn failed_reference_query_is_not_reported_as_a_missing_trunk() {
    let repository = initialized_repository_with_reference_storage(GitReferenceStorage::Reftable);
    let failed_reference = "refs/heads/main";

    let traced = run_claim_with_git_trace(
        repository.path(),
        ReferenceQueryBehavior::FailTrunkRevision(failed_reference),
    );
    let envelope = json_output(&traced.output);

    assert_eq!(traced.output.status.code(), Some(4));
    assert_eq!(envelope["status"], "ledger_unreadable");
    assert!(
        envelope["message"].as_str().is_some_and(|message| {
            message.contains(&format!(
                "git rev-parse at {} failed",
                repository
                    .path()
                    .canonicalize()
                    .expect("repository root")
                    .display()
            )) && message.contains(REFERENCE_FAILURE_DIAGNOSTIC)
                && !message.contains("does not exist")
        }),
        "reference query failure lost its diagnostic: {envelope}"
    );
    assert!(rev_parse_query_count(&traced.commands, failed_reference) > 0);
    assert!(
        read_journal(repository.path())
            .iter()
            .all(|event| event["op"] != "claim"),
        "the failed reference query must not take the absent-trunk claim path"
    );
}

#[test]
fn unspawnable_git_preserves_the_complete_io_diagnostic() {
    let repository = initialized_repository();
    let empty_path = tempdir().expect("empty PATH directory should exist");

    let output = use_git_read_subprocess(&mut berth_command(env!("CARGO_BIN_EXE_cargo-berth")))
        .args(["init", "--json"])
        .current_dir(repository.path())
        .env("PATH", empty_path.path())
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .output()
        .expect("cargo-berth should remain spawnable when git is unavailable");
    let envelope = json_output(&output);
    let diagnostic = envelope["message"]
        .as_str()
        .expect("Git failure should carry a diagnostic");

    assert_eq!(output.status.code(), Some(4));
    assert_eq!(envelope["status"], "ledger_unreadable");
    assert_eq!(
        diagnostic,
        format!(
            "cargo-berth init failed. Cannot run git worktree at {}: {}. Restore access to Git. Run `git worktree list`.",
            repository
                .path()
                .canonicalize()
                .expect("resolve repository")
                .display(),
            IoError::from_raw_os_error(libc::ENOENT),
        )
    );
}

#[test]
fn reftable_references_are_resolved_through_git() {
    let repository = initialized_repository_with_reference_storage(GitReferenceStorage::Reftable);
    let reference = "refs/heads/main";
    let head = git_stdout(repository.path(), &["rev-parse", reference]);

    assert_eq!(
        git_stdout(
            repository.path(),
            &["config", "--get", "extensions.refstorage"]
        ),
        "reftable"
    );
    assert!(!repository.path().join(".git/refs/heads/main").exists());
    assert!(!repository.path().join(".git/packed-refs").exists());

    let traced = run_claim_with_git_trace(repository.path(), ReferenceQueryBehavior::Observe);

    assert!(
        traced.output.status.success(),
        "reftable claim failed: {}",
        String::from_utf8_lossy(&traced.output.stdout)
    );
    assert_eq!(json_output(&traced.output)["status"], "claimed");
    assert_eq!(last_claim_event(repository.path())["trunk_at_claim"], head);
    assert!(rev_parse_query_count(&traced.commands, reference) > 0);
}

#[test]
fn loose_reference_reads_spawn_no_git_process() {
    let repository = initialized_repository();
    let loose_reference = repository.path().join(".git/refs/heads/main");
    assert!(loose_reference.is_file());

    let traced = run_claim_with_git_trace(repository.path(), ReferenceQueryBehavior::Observe);

    assert!(
        traced.output.status.success(),
        "loose-reference claim failed: {}",
        String::from_utf8_lossy(&traced.output.stdout)
    );
    assert_eq!(
        reference_lookup_command_count(&traced.commands, "refs/heads/main"),
        0,
        "loose reference read spawned a reference lookup: {:?}",
        traced.commands,
    );
}

#[test]
fn released_reservation_remains_clear_after_git_confirms_an_unresolvable_trunk() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    GIT.run_without_hooks(repository.path(), ["switch", "--quiet", "-c", "phase"]);
    commit_file(
        repository.path(),
        "src/lib.rs",
        "phase work\n",
        "phase work",
    );
    let claim = claim(repository.path(), "tree:src", FIRST_RUN);
    let reservation_id = reservation_id(&claim);
    assert_reservation_open(&run_berth(repository.path(), &["release", &reservation_id]));
    git(repository.path(), &["switch", "--quiet", "main"]);
    git(
        repository.path(),
        &["merge", "--quiet", "--ff-only", "phase"],
    );
    for _ in 0..2 {
        let settled = run_berth(repository.path(), &["release", &reservation_id]);
        assert!(settled.status.success(), "{settled:?}");
    }
    git(repository.path(), &["switch", "--quiet", "--detach"]);
    git(repository.path(), &["update-ref", "-d", "refs/heads/main"]);

    let unknown = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert!(unknown.status.success());
    assert_eq!(json_output(&unknown)["status"], "object_unknown");
    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should delete");
    assert!(run_berth(repository.path(), &["init"]).status.success());
    let check = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["check", "file:src/lib.rs", "--json"])
        .current_dir(&second_root)
        .env(RUN_ENVIRONMENT, SECOND_RUN)
        .output()
        .expect("check should run after git confirms the missing trunk");

    assert!(check.status.success());
    let check_json = json_output(&check);
    assert_eq!(check_json["status"], "clear");
    assert_eq!(
        check_json["payload"]["data"]["acquisition"]["kind"],
        "appended"
    );
    let first_touch_event = last_journal_event(repository.path());
    assert_eq!(
        first_touch_event["trunk_at_claim"]["reference"],
        "refs/heads/main"
    );

    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should delete");
    assert!(run_berth(repository.path(), &["init"]).status.success());
    let replayed_check = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["check", "file:src/lib.rs", "--json"])
        .current_dir(&second_root)
        .env(RUN_ENVIRONMENT, SECOND_RUN)
        .output()
        .expect("check should run after replay and missing-trunk confirmation");
    assert!(replayed_check.status.success());
    let replayed_check_json = json_output(&replayed_check);
    assert_eq!(replayed_check_json["status"], "clear");
    assert_eq!(
        replayed_check_json["payload"]["data"]["acquisition"]["kind"],
        "already_held"
    );
}

#[test]
fn release_removes_only_the_marker_for_a_run_without_other_active_reservations() {
    let sole_repository = initialized_repository();
    let sole_claim = claim(sole_repository.path(), "file:a", FIRST_RUN);
    let sole_reservation_id = reservation_id(&sole_claim);
    let released = run_berth(
        sole_repository.path(),
        &["release", &sole_reservation_id, "--json"],
    );
    fixtures::assert_integrated(&released);
    assert_eq!(
        json_output(&released)["payload"]["data"]["marker"]["status"],
        "removed"
    );
    assert!(
        !fixtures::main_marker(sole_repository.path())
            .expect("find the run marker")
            .exists()
    );

    let newer_run_repository = initialized_repository();
    let newer_run_claim = claim(newer_run_repository.path(), "file:a", FIRST_RUN);
    let newer_run_reservation_id = reservation_id(&newer_run_claim);
    fs::write(
        fixtures::main_marker(newer_run_repository.path()).expect("find the run marker"),
        format!("{SECOND_RUN}\n"),
    )
    .expect("newer run marker should write");
    let released = run_berth(
        newer_run_repository.path(),
        &["release", &newer_run_reservation_id, "--json"],
    );
    fixtures::assert_integrated(&released);
    assert!(
        !fixtures::main_marker(newer_run_repository.path())
            .expect("find the run marker")
            .exists(),
        "reconciliation should sweep a marker with no matching active reservation"
    );
    let checkpoint_event = journal_events(newer_run_repository.path(), "checkpoint")
        .into_iter()
        .rfind(|event| event["reservation_id"] == newer_run_reservation_id)
        .expect("release should append a checkpoint event");
    assert_ne!(
        checkpoint_event["actor"]["run"], SECOND_RUN,
        "the checkpoint must not be authored by the run whose marker reconciliation retired"
    );

    let shared_run_repository = initialized_repository();
    let first_claim = claim(shared_run_repository.path(), "file:a", FIRST_RUN);
    let first_reservation_id = reservation_id(&first_claim);
    assert!(
        claim(shared_run_repository.path(), "file:b", FIRST_RUN)
            .status
            .success()
    );
    let released = run_berth(
        shared_run_repository.path(),
        &["release", &first_reservation_id, "--json"],
    );
    fixtures::assert_integrated(&released);
    assert_eq!(
        json_output(&released)["payload"]["data"]["marker"]["status"],
        "preserved_for_active_reservation"
    );
    assert_eq!(
        fs::read_to_string(
            fixtures::main_marker(shared_run_repository.path()).expect("find the run marker"),
        )
        .expect("shared marker should remain")
        .trim(),
        FIRST_RUN
    );
}

#[test]
fn a_session_checks_its_held_path_without_waiting_for_the_mutation_lock() {
    // The template holds the foreign checkout, its live claim on `foreign.rs` and its work.
    let repository = LIVE_FOREIGN_HOLDER.instantiate();
    let root = repository.path();
    assert!(
        root.join(LIVE_FOREIGN_HOLDER_CHECKOUT)
            .join("foreign.rs")
            .is_file()
    );

    let session = "held-lock-session";
    let claimed = run_berth_with_session(root, &["check", "file:held.rs", "--json"], session);
    assert_success(&claimed);
    let claimed = json_output(&claimed);
    let acquisition = &claimed["payload"]["data"]["acquisition"];
    assert_eq!(acquisition["kind"], "appended");
    assert_accepted_without_writes(root, "held.rs", session, acquisition);
    let expected = run_berth_with_session(root, &["check", "file:held.rs", "--json"], session);
    assert_success(&expected);
    let expected_json = json_output(&expected);
    assert_eq!(expected_json["status"], "clear");
    assert_eq!(
        expected_json["message"],
        "No foreign reservation overlaps the requested paths; the acting run already holds them."
    );
    assert_eq!(
        expected_json["payload"]["data"]["acquisition"]["kind"],
        "already_held"
    );
    assert_eq!(
        expected_json["payload"]["data"]["acquisition"]["reservation_id"],
        acquisition["reservation_id"]
    );

    let held = check_at_held_mutation_lock(
        root,
        &["check", "file:held.rs", "--json"],
        session,
        HeldLockCheck::NoAttempt,
    );
    assert_success(&held);
    assert_eq!(held.status.code(), expected.status.code());
    assert_eq!(
        held.stdout, expected.stdout,
        "held check preserves its envelope"
    );
    let unheld = check_at_held_mutation_lock(
        root,
        &["check", "file:unheld.rs", "--json"],
        session,
        HeldLockCheck::Wait(Duration::from_millis(100)),
    );
    assert_check_contention(root, &unheld);
}

#[derive(Clone, Copy)]
enum HeldLockCheck {
    NoAttempt,
    Wait(Duration),
}

fn hold_ledger(root: &Path) -> File {
    let lock = File::options()
        .read(true)
        .write(true)
        .open(root.join(LOCK_PATH))
        .expect("mutation lock should open");
    lock.try_lock()
        .expect("fixture should own the mutation lock");
    lock
}

/// Run a check while the test holds the lock and verify the lock attempts.
fn check_at_held_mutation_lock(
    root: &Path,
    arguments: &[&str],
    session: &str,
    expected_lock_use: HeldLockCheck,
) -> Output {
    let _lock = hold_ledger(root);
    let mut command = berth_command(BERTH_EXECUTABLE);
    command
        .args(arguments)
        .current_dir(root)
        .env_remove(RUN_ENVIRONMENT)
        .env(SESSION_ENVIRONMENT, session);
    if let HeldLockCheck::Wait(timeout) = expected_lock_use {
        return run_contended_berth(&mut command, timeout);
    }

    let records = tempdir().expect("lock record directory should exist");
    let wait_path = records.path().join("wait");
    let output = command
        .env(
            LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
            HELD_LOCK_TOLERANCE.as_millis().to_string(),
        )
        .env(MUTATION_LOCK_READY_ENVIRONMENT, &wait_path)
        .output()
        .expect("check should finish");
    assert!(
        !wait_path
            .with_extension("acquisitions")
            .try_exists()
            .expect("lock attempt record should be readable"),
        "check should finish without a lock attempt: {output:?}"
    );
    output
}

/// A lock deadline must identify the busy ledger, without inventing an overlap holder.
fn assert_check_contention(root: &Path, output: &Output) {
    let envelope = json_output(output);
    assert_eq!(output.status.code(), Some(6), "{envelope}");
    assert_eq!(envelope["exit_code"], 6);
    assert_eq!(envelope["status"], "contention");
    assert_eq!(envelope["verb"], "check");
    assert_eq!(envelope["blocked_by"], serde_json::json!([]));
    assert_eq!(envelope["reservations"], serde_json::json!([]));
    assert_eq!(
        envelope["message"],
        format!(
            "Timed out waiting for the ledger lock at {}. Another cargo-berth operation is still running. Please wait for it to finish, then retry. After the lock clears, run `cargo-berth board --json` to check the ledger.",
            root.canonicalize()
                .expect("the worktree root should resolve")
                .join(LOCK_PATH)
                .display()
        )
    );
}

#[test]
fn fast_path_answers_sibling_coverage_as_the_locked_path_does() {
    let repository = initialized_repository();
    let root = repository.path();
    assert_success(&run_berth_with_session(
        root,
        &["claim", "file:sibling.rs", "--json"],
        "older",
    ));
    let mapped = run_berth_with_session(root, &["claim", "file:mapped.rs", "--json"], "newer");
    assert_success(&mapped);
    let mappings = fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings");
    let journal = read_journal(root);
    let fast = check_at_held_mutation_lock(
        root,
        &["check", "file:sibling.rs", "--json"],
        "newer",
        HeldLockCheck::NoAttempt,
    );
    assert_success(&fast);
    // The locked path's answer for a mapped session: its own reservation, mapping published.
    let acquisition = &json_output(&fast)["payload"]["data"]["acquisition"];
    assert_eq!(acquisition["kind"], "already_held");
    assert_eq!(acquisition["reservation_id"], reservation_id(&mapped));
    assert_eq!(acquisition["marker_publication"]["status"], "published");
    assert_eq!(
        acquisition["session_mapping_publication"]["status"],
        "published"
    );
    assert_eq!(read_journal(root), journal);
    assert_eq!(
        fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings"),
        mappings
    );
}

#[test]
fn fast_path_declines_a_partially_covered_tree() {
    let repository = initialized_repository();
    let root = repository.path();
    assert_success(&run_berth_with_session(
        root,
        &["check", "file:src/held.rs", "--json"],
        "tree-session",
    ));
    let contended = check_at_held_mutation_lock(
        root,
        &["check", "tree:src", "--json"],
        "tree-session",
        HeldLockCheck::Wait(HELD_LOCK_TOLERANCE),
    );
    assert_check_contention(root, &contended);
    let checked = run_berth_with_session(root, &["check", "tree:src", "--json"], "tree-session");
    assert_success(&checked);
    assert_eq!(
        json_output(&checked)["payload"]["data"]["acquisition"]["kind"],
        "widened"
    );
}

fn empty_bash_baseline(root: &Path) -> PathBuf {
    let baseline = support::bash_baseline(root).expect("read the checkout identity");
    fs::create_dir_all(baseline.parent().expect("find the baseline directory"))
        .expect("prepare the baseline directory");
    fs::write(&baseline, br#"{"hooked":{},"files":{}}"#).expect("write a baseline without marks");
    baseline
}

fn assert_accepted_without_writes(root: &Path, path: &str, session: &str, expected: &Value) {
    let baseline = empty_bash_baseline(root);
    let files = [
        root.join(JOURNAL_PATH),
        root.join(SESSION_MAPPING_PATH),
        fixtures::main_marker(root).expect("find the run marker"),
        baseline,
    ];
    let snapshot = || {
        files
            .each_ref()
            .map(|file| fs::read(file).expect("read check state"))
    };
    let before = snapshot();
    let lines = read_journal(root).len();
    let output = check_at_held_mutation_lock(
        root,
        &["check", "--accept-held", path, "--json"],
        session,
        HeldLockCheck::NoAttempt,
    );
    assert_success(&output);
    let answer = json_output(&output);
    assert_eq!(answer["status"], "clear");
    assert_eq!(
        answer["message"],
        "The selected reservation already declares these files. cargo-berth skipped the conflict check."
    );
    let acquisition = &answer["payload"]["data"]["acquisition"];
    assert_eq!(acquisition["kind"], "already_held");
    for key in ["reservation_id", "coordination_run_id", "phase_start_head"] {
        assert!(expected[key].is_string(), "{expected}");
        assert_eq!(acquisition[key], expected[key]);
    }
    for key in ["session_mapping_publication", "marker_publication"] {
        assert_eq!(acquisition[key]["status"], "published");
    }
    assert_eq!(read_journal(root).len(), lines);
    assert_eq!(snapshot(), before);
}

fn conflicting_check() -> (TempDir, TempDir, Output, Value) {
    let repository = initialized_repository();
    let root = repository.path();
    let local =
        run_berth_with_session(root, &["check", "file:held.rs", "--json"], CONFLICT_SESSION);
    assert_success(&local);
    let (directory, foreign) = foreign_worktree(&repository, "conflicting-holder");
    let holder = claim(&foreign, "file:foreign.rs", SECOND_RUN);
    assert_success(&holder);
    fs::write(foreign.join("held.rs"), "foreign dirty work\n").expect("dirty foreign path");
    assert_success(&run_berth(root, &["board", "--json"]));
    (
        repository,
        directory,
        holder,
        json_output(&local)["payload"]["data"]["acquisition"].clone(),
    )
}

#[test]
fn fast_path_declines_a_retained_foreign_conflict_on_its_held_path() {
    let (repository, _directory, holder, local) = conflicting_check();
    let root = repository.path();
    assert_accepted_without_writes(root, "held.rs", CONFLICT_SESSION, &local);
    let before = fs::read(root.join(JOURNAL_PATH)).expect("journal before refusal");
    let checked =
        run_berth_with_session(root, &["check", "file:held.rs", "--json"], CONFLICT_SESSION);
    assert_eq!(checked.status.code(), Some(1));
    let envelope = json_output(&checked);
    assert_eq!(envelope["status"], "blocked_by_overlap");
    assert_eq!(
        envelope["payload"]["data"]["conflicts"][0]["reservation_id"],
        reservation_id(&holder)
    );
    overlap_refusal::assert_one_refusal_appended(
        &before,
        &fs::read(root.join(JOURNAL_PATH)).expect("journal after refusal"),
        "check",
        &envelope,
    );
}

#[test]
fn accepting_held_files_skips_the_default_answer() {
    let (repository, _directory, holder, local) = conflicting_check();
    let root = repository.path();
    let path = root.join(CONFIGURATION_PATH);
    let configuration = fs::read_to_string(&path).expect("read configuration");
    fs::write(
        path,
        format!("default_answer = \"first_ready\"\n{configuration}"),
    )
    .expect("configure the default answer");
    assert_accepted_without_writes(root, "held.rs", CONFLICT_SESSION, &local);
    let ordinary = run_berth_with_session(root, &["check", "held.rs", "--json"], CONFLICT_SESSION);
    assert_success(&ordinary);
    assert_eq!(
        json_output(&ordinary)["payload"]["data"]["answered"][0],
        reservation_id(&holder)
    );
}

#[test]
fn accepting_a_drift_file_skips_the_explicit_widen() {
    let repository = initialized_repository();
    let root = repository.path();
    let session = "drift-session";
    let local = run_berth_with_session(root, &["check", "seed.rs", "--json"], session);
    assert_success(&local);
    let acquisition = &json_output(&local)["payload"]["data"]["acquisition"];
    let id = acquisition["reservation_id"].as_str().expect("reservation");
    fs::write(root.join("extra.rs"), "extra").expect("write a new file");
    let drift = run_berth_with_session(
        root,
        &["drift", "--full", "--reservation", id, "--json"],
        session,
    );
    assert_success(&drift);
    assert_eq!(json_output(&drift)["status"], "widened");
    assert_accepted_without_writes(root, "extra.rs", session, acquisition);
    let before = journal_events(root, "widen").len();
    let ordinary = run_berth_with_session(root, &["check", "extra.rs", "--json"], session);
    assert_success(&ordinary);
    assert_eq!(journal_events(root, "widen").len(), before + 1);
}

#[test]
fn an_incomplete_or_unknown_journal_record_preserves_the_ordinary_check() {
    let repository = initialized_repository();
    let root = repository.path();
    let session = "partial-record";
    let claim = run_berth_with_session(root, &["claim", "file:held", "--json"], session);
    assert_success(&claim);
    let journal = root.join(JOURNAL_PATH);
    let original = fs::read(&journal).expect("read journal");
    for record in [
        r#"{"schema_version":"#,
        "{\"schema_version\":3,\"op\":\"future_operation\"}\n",
    ] {
        let mut bytes = original.clone();
        bytes.extend_from_slice(record.as_bytes());
        let check = |arguments: &[&str]| {
            fs::write(&journal, &bytes).expect("write the journal record");
            let baseline = empty_bash_baseline(root);
            let output = run_berth_with_session(root, arguments, session);
            let saved: Value =
                from_slice(&fs::read(baseline).expect("read baseline")).expect("decode baseline");
            (output, saved)
        };
        let (ordinary, baseline) = check(&["check", "file:held", "--json"]);
        let (optional, after) = check(&["check", "--accept-held", "file:held", "--json"]);
        assert_eq!(optional.status.code(), ordinary.status.code());
        assert_eq!(json_output(&optional), json_output(&ordinary));
        assert_eq!(optional.stdout, ordinary.stdout);
        assert_eq!(optional.stderr, ordinary.stderr);
        assert_eq!(after, baseline);
        if ordinary.status.success() {
            assert!(after["hooked"]["held"].is_string());
        }
    }
}

#[derive(Clone, Copy)]
enum OrdinaryCheck {
    NewSession,
    MissingMarker,
    DamagedIndex,
    PartlyDeclared,
    Undeclared,
    TreeHolder,
    TreeRequest,
    Outstanding,
    Released,
}

// Use the journal to distinguish the selected reservation from every other reservation.
fn normalized_check_answer(root: &Path, answer: &Value) -> Value {
    let canonical = root.canonicalize().expect("resolve the worktree");
    let mut text = answer
        .to_string()
        .replace(canonical.to_str().expect("canonical path"), "<root>")
        .replace(root.to_str().expect("worktree path"), "<root>");
    for (index, event) in read_journal(root).iter().enumerate() {
        for field in [
            "/reservation_id",
            "/actor/run",
            "/actor/worktree",
            "/actor/repository",
            "/event_id",
            "/phase_start_head",
            "/trunk_at_claim",
            "/at",
        ] {
            if let Some(value) = event.pointer(field).and_then(Value::as_str) {
                text = text.replace(value, &format!("{{{index}{field}}}"));
            }
        }
    }
    from_str(&text).expect("normalized check answer")
}

fn ordinary_check_result(
    case: OrdinaryCheck,
    options: &[&str],
) -> (Option<i32>, Value, usize, bool) {
    let repository = initialized_repository();
    let root = repository.path();
    let session = "ordinary-check";
    let mut arguments = vec!["check", "--json"];
    arguments.extend_from_slice(options);
    let id;
    if !matches!(case, OrdinaryCheck::NewSession) {
        let scope = match case {
            OrdinaryCheck::Undeclared => "file:other",
            OrdinaryCheck::TreeHolder => "tree:held",
            _ => "file:held",
        };
        if matches!(case, OrdinaryCheck::Outstanding) {
            git(root, &["switch", "--quiet", "-c", "phase"]);
            commit_file(root, "held", "phase work\n", "phase work");
        }
        let local = run_berth_with_session(root, &["claim", scope, "--json"], session);
        assert_success(&local);
        if matches!(case, OrdinaryCheck::Outstanding | OrdinaryCheck::Released) {
            id = reservation_id(&local);
            if matches!(case, OrdinaryCheck::Outstanding) {
                let release = run_berth_with_session(root, &["release", &id, "--json"], session);
                assert_reservation_open(&release);
                assert_eq!(json_output(&release)["status"], "outstanding");
            } else {
                assert_success(&run_berth_with_session(
                    root,
                    &["release", &id, "--abandon", "--why", "finished", "--json"],
                    session,
                ));
            }
            arguments.extend(["--reservation", id.as_str()]);
        }
    }
    match case {
        OrdinaryCheck::MissingMarker => {
            fs::remove_file(fixtures::main_marker(root).expect("find the run marker"))
                .expect("remove the run marker");
        },
        OrdinaryCheck::DamagedIndex => {
            fs::write(root.join(SESSION_MAPPING_PATH), b"{").expect("damage the session index");
        },
        OrdinaryCheck::PartlyDeclared => arguments.push("file:other"),
        _ => {},
    }
    arguments.push(if matches!(case, OrdinaryCheck::TreeRequest) {
        "tree:held"
    } else {
        "file:held"
    });
    let baseline = empty_bash_baseline(root);
    let before = journal_events(root, "claim").len();
    let output = run_berth_with_session(root, &arguments, session);
    let answer = json_output(&output);
    let claims = journal_events(root, "claim").len() - before;
    if matches!(case, OrdinaryCheck::Released | OrdinaryCheck::Outstanding) {
        assert!(!output.status.success());
        assert_eq!(claims, 0);
    } else {
        assert_success(&output);
    }
    let saved: Value = from_slice(&fs::read(baseline).expect("read baseline")).expect("baseline");
    (
        output.status.code(),
        normalized_check_answer(root, &answer),
        claims,
        saved["hooked"]["held"].is_string(),
    )
}

macro_rules! ordinary_check_cases {
    ($($name:ident => $case:ident),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                let case = OrdinaryCheck::$case;
                assert_eq!(
                    ordinary_check_result(case, &["--accept-held"]),
                    ordinary_check_result(case, &[]),
                );
            }
        )+
    };
}

ordinary_check_cases! {
    accept_held_preserves_the_ordinary_answer_for_a_session_without_a_reservation => NewSession,
    accept_held_preserves_the_ordinary_answer_without_a_run_marker => MissingMarker,
    accept_held_preserves_the_ordinary_answer_with_a_damaged_session_index => DamagedIndex,
    accept_held_preserves_the_ordinary_answer_when_only_one_file_is_declared => PartlyDeclared,
    accept_held_preserves_the_ordinary_answer_for_an_undeclared_file => Undeclared,
    accept_held_preserves_the_ordinary_answer_when_the_reservation_declares_a_tree => TreeHolder,
    accept_held_preserves_the_ordinary_answer_for_a_tree_request => TreeRequest,
    accept_held_preserves_the_ordinary_answer_for_an_outstanding_reservation => Outstanding,
    accept_held_preserves_the_ordinary_answer_for_a_released_reservation => Released,
}

#[test]
fn fast_path_declines_an_unmapped_session_with_one_active_reservation() {
    let repository = initialized_repository();
    let root = repository.path();
    assert_success(&run_berth_with_session(
        root,
        &["check", "file:held.rs", "--json"],
        "incumbent",
    ));
    let mappings = fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings");
    let contended = check_at_held_mutation_lock(
        root,
        &["check", "file:held.rs", "--json"],
        "unmapped",
        HeldLockCheck::Wait(HELD_LOCK_TOLERANCE),
    );
    assert_check_contention(root, &contended);
    let checked = run_berth_with_session(root, &["check", "file:held.rs", "--json"], "unmapped");
    assert_success(&checked);
    let acquisition = &json_output(&checked)["payload"]["data"]["acquisition"];
    assert_eq!(acquisition["kind"], "already_held");
    assert_eq!(
        acquisition["session_mapping_publication"]["status"],
        "left_unmapped"
    );
    assert_eq!(
        fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings"),
        mappings
    );
}

#[test]
fn fast_path_explicit_selection_reuses_its_mapping_but_locks_before_remapping() {
    let repository = initialized_repository();
    let root = repository.path();
    let first = run_berth_with_session(
        root,
        &["claim", "file:first.rs", "--json"],
        "explicit-session",
    );
    assert_success(&first);
    let first_id = reservation_id(&first);
    let second = run_berth_with_session(
        root,
        &["claim", "file:second.rs", "--json"],
        "other-session",
    );
    assert_success(&second);
    let second_id = reservation_id(&second);
    let mappings = fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings");
    let events = read_journal(root);
    let held = check_at_held_mutation_lock(
        root,
        &[
            "check",
            "--reservation",
            &first_id,
            "file:first.rs",
            "--json",
        ],
        "explicit-session",
        HeldLockCheck::NoAttempt,
    );
    assert_success(&held);
    assert_eq!(
        json_output(&held)["payload"]["data"]["acquisition"]["reservation_id"],
        first_id
    );
    let contended = check_at_held_mutation_lock(
        root,
        &[
            "check",
            "--reservation",
            &second_id,
            "file:second.rs",
            "--json",
        ],
        "explicit-session",
        HeldLockCheck::Wait(HELD_LOCK_TOLERANCE),
    );
    assert_check_contention(root, &contended);
    assert_eq!(
        fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings"),
        mappings
    );
    assert_eq!(read_journal(root), events);
    let remapped = run_berth_with_session(
        root,
        &[
            "check",
            "--reservation",
            &second_id,
            "file:second.rs",
            "--json",
        ],
        "explicit-session",
    );
    assert_success(&remapped);
    let mappings: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings"))
            .expect("mapping JSON");
    assert_eq!(
        mappings["identities"]["explicit-session"]["reservation_id"],
        second_id
    );
}

#[test]
fn fast_path_declines_a_released_session_mapping() {
    let repository = initialized_repository();
    let root = repository.path();
    let claimed = run_berth_with_session(
        root,
        &["claim", "file:held.rs", "--json"],
        "released-session",
    );
    assert_success(&claimed);
    let mappings = fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings");
    let released = run_berth(root, &["release", &reservation_id(&claimed), "--json"]);
    fixtures::assert_integrated(&released);
    let mappings = stale_session_index::without_journal_position(&mappings)
        .expect("index with a journal position");
    fs::write(root.join(SESSION_MAPPING_PATH), mappings).expect("restore stale mapping");
    let checked = check_at_held_mutation_lock(
        root,
        &["check", "file:held.rs", "--json"],
        "released-session",
        HeldLockCheck::NoAttempt,
    );
    // Identity validation rejects this stale mapping before any lock is attempted.
    let envelope = json_output(&checked);
    assert_eq!(
        checked.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{envelope}"
    );
    assert_eq!(envelope["status"], "invalid_input");
    assert_eq!(envelope["payload"]["data"]["kind"], "stale_session_mapping");
}

#[test]
fn fast_path_envelope_equals_the_locked_already_held_answer() {
    let repository = initialized_repository();
    let root = repository.path();
    let claimed = run_berth_with_session(root, &["claim", "file:held.rs", "--json"], "owner");
    assert_success(&claimed);
    let id = reservation_id(&claimed);
    let arguments = ["check", "--reservation", &id, "file:held.rs", "--json"];
    // With no mapping, this explicit selection must lock to publish the comparison session.
    let contended = check_at_held_mutation_lock(
        root,
        &arguments,
        "comparison-session",
        HeldLockCheck::Wait(HELD_LOCK_TOLERANCE),
    );
    assert_check_contention(root, &contended);
    let locked = run_berth_with_session(root, &arguments, "comparison-session");
    assert_success(&locked);
    let mappings = fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings");
    let journal = read_journal(root);
    let fast = check_at_held_mutation_lock(
        root,
        &arguments,
        "comparison-session",
        HeldLockCheck::NoAttempt,
    );
    assert_success(&fast);
    let locked_json = json_output(&locked);
    let fast_json = json_output(&fast);
    assert_eq!(
        locked_json["payload"]["data"]["acquisition"]["kind"],
        "already_held"
    );
    // The same retained reservation is used, so no generated ids need normalization.
    for (field, value) in locked_json.as_object().expect("envelope") {
        assert_eq!(&fast_json[field], value, "envelope field {field}");
    }
    assert_eq!(fast_json, locked_json, "no extra fields may appear");
    assert_eq!(fast.status.code(), locked.status.code());
    assert_eq!(read_journal(root), journal);
    assert_eq!(
        fs::read(root.join(SESSION_MAPPING_PATH)).expect("mappings"),
        mappings
    );
}

#[test]
fn lock_contention_is_retryable_while_corrupt_journal_is_unreadable() {
    let repository = initialized_repository();
    let claim = claim(repository.path(), "file:a", FIRST_RUN);
    let reservation_id = reservation_id(&claim);
    let lock_file = fs::File::options()
        .read(true)
        .write(true)
        .open(repository.path().join(LOCK_PATH))
        .expect("mutation lock should open");
    lock_file.lock().expect("mutation lock should lock");

    let init_contention = run_contended_verb(repository.path(), &["init", "--json"]);
    let init_contention_json = json_output(&init_contention);
    assert_eq!(init_contention.status.code(), Some(6));
    assert_eq!(init_contention_json["exit_code"], 6);
    assert_eq!(init_contention_json["status"], "contention");

    let contention = run_contended_verb(repository.path(), &["release", &reservation_id, "--json"]);
    let contention_json = json_output(&contention);
    assert_eq!(contention.status.code(), Some(6));
    assert_eq!(contention_json["exit_code"], 6);
    assert_eq!(contention_json["status"], "contention");
    assert!(
        contention_json["message"]
            .as_str()
            .is_some_and(|message| message.contains("retry"))
    );
    std::mem::drop(lock_file);

    fs::write(repository.path().join(JOURNAL_PATH), b"not-json\n")
        .expect("journal corruption should write");
    let unreadable = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    let unreadable_json = json_output(&unreadable);
    assert_eq!(unreadable.status.code(), Some(4));
    assert_eq!(unreadable_json["exit_code"], 4);
    assert_eq!(unreadable_json["status"], "ledger_unreadable");
    assert_eq!(unreadable_json["payload"]["kind"], "no_facts");
}

#[test]
fn claim_refuses_a_second_coordination_run_in_the_incumbents_worktree() {
    let repository = initialized_repository();
    let incumbent_id = reservation_id(&claim(repository.path(), "file:held.rs", FIRST_RUN));

    let refused = claim(repository.path(), "file:separate.rs", SECOND_RUN);
    let refused_json = json_output(&refused);

    assert_eq!(refused.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_eq!(refused_json["status"], "invalid_input");
    assert_worktree_held_by_another_run(
        &refused_json,
        &WorktreeOccupancy {
            incumbent_run:            FIRST_RUN,
            incumbent_reservation_id: &incumbent_id,
            issuing_run:              SECOND_RUN,
            issuing_root:             repository.path(),
        },
    );
    assert_eq!(
        read_journal(repository.path())
            .iter()
            .filter(|event| event["op"] == "claim")
            .count(),
        1,
        "the refused claim should journal nothing"
    );
}

#[test]
fn check_refuses_a_second_coordination_run_in_the_incumbents_worktree() {
    let repository = initialized_repository();
    let incumbent_id = reservation_id(&claim(repository.path(), "file:held.rs", FIRST_RUN));

    let refused = run_berth_with_run(
        repository.path(),
        &["check", "file:separate.rs", "--json"],
        SECOND_RUN,
    );
    let refused_json = json_output(&refused);

    assert_eq!(refused.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_worktree_held_by_another_run(
        &refused_json,
        &WorktreeOccupancy {
            incumbent_run:            FIRST_RUN,
            incumbent_reservation_id: &incumbent_id,
            issuing_run:              SECOND_RUN,
            issuing_root:             repository.path(),
        },
    );
    assert_eq!(
        read_journal(repository.path())
            .iter()
            .filter(|event| event["op"] == "claim")
            .count(),
        1,
        "the refused first-touch check should journal nothing"
    );
}

/// The action the refusal publishes must clear the refusal rather than repeat it.
///
/// A marker sweep is kept deliberately away from a run that still holds an `Active`
/// reservation, so an action that only sweeps returns the caller to this same refusal.
/// Releasing the incumbent is a repair: the holder stops being `Active`, and the worktree
/// admits the run it just refused.
#[test]
fn the_occupancy_refusals_recovery_action_admits_the_run_it_refused() {
    let repository = initialized_repository();
    let incumbent_id = reservation_id(&claim(repository.path(), "file:held.rs", FIRST_RUN));
    let refused = claim(repository.path(), "file:separate.rs", SECOND_RUN);
    let actions = json_output(&refused)["payload"]["data"]["recovery_actions"]
        .as_array()
        .expect("the refusal should carry recovery actions")
        .clone();
    assert_ne!(actions, [] as [serde_json::Value; 0]);

    for action in &actions {
        let performed = run_recovery_action(action);
        fixtures::assert_integrated(&performed);
    }

    let retried = claim(repository.path(), "file:separate.rs", SECOND_RUN);
    assert!(
        retried.status.success(),
        "following the published recovery actions should admit the refused run: {}",
        String::from_utf8_lossy(&retried.stdout)
    );
    assert_ne!(
        reservation_id(&retried),
        incumbent_id,
        "the admitted run should take a reservation of its own"
    );
}

/// An incumbent that released but has not integrated must not lock its own worktree out.
///
/// Commit `1b74ad02` fixed exactly this: a worktree blocking itself with what its
/// previous session left behind. The occupancy rule is `Active`-only so that stays fixed.
#[test]
fn an_outstanding_holder_from_another_run_refuses_nothing() {
    let repository = initialized_repository();
    git(repository.path(), &["switch", "--quiet", "-c", "phase"]);
    commit_file(
        repository.path(),
        "src/lib.rs",
        "incumbent work\n",
        "incumbent work",
    );
    let incumbent_id = reservation_id(&claim(repository.path(), "tree:src", FIRST_RUN));
    let released = run_berth(repository.path(), &["release", &incumbent_id, "--json"]);
    assert_reservation_open(&released);
    assert_eq!(json_output(&released)["status"], "outstanding");

    let successor = claim(repository.path(), "tree:src", SECOND_RUN);
    assert!(
        successor.status.success(),
        "an outstanding holder should not refuse a new run: {}",
        String::from_utf8_lossy(&successor.stdout)
    );
    let checked = run_berth_with_run(
        repository.path(),
        &["check", "file:src/lib.rs", "--json"],
        SECOND_RUN,
    );
    assert!(
        checked.status.success(),
        "an outstanding holder should not refuse an edit: {}",
        String::from_utf8_lossy(&checked.stdout)
    );
    assert_eq!(json_output(&checked)["status"], "clear");

    commit_file(
        repository.path(),
        "src/lib.rs",
        "successor work\n",
        "successor work",
    );

    assert!(
        read_journal(repository.path())
            .iter()
            .all(|event| event["op"] != "incursion"),
        "an outstanding holder should raise no incursion against its own worktree"
    );
}

/// Two harness sessions sharing one checkout are one run, and this change must keep it so.
///
/// Identity resolution creates a run only when nothing else names the caller, so the
/// second session reads the worktree's own slot and continues the incumbent run.
#[test]
fn a_second_harness_session_opens_its_own_reservation_in_the_incumbent_run() {
    let repository = initialized_repository();
    let incumbent = run_berth_with_session(
        repository.path(),
        &["claim", "file:held.rs", "--run", FIRST_RUN, "--json"],
        "incumbent-session",
    );
    assert!(incumbent.status.success());
    let incumbent_id = reservation_id(&incumbent);

    let adopted = run_berth_with_session(
        repository.path(),
        &["check", "file:adopted.rs", "--json"],
        "adopting-session",
    );
    let adopted_json = json_output(&adopted);

    assert!(
        adopted.status.success(),
        "a second harness session adopts the incumbent run: {}",
        String::from_utf8_lossy(&adopted.stdout)
    );
    assert_eq!(adopted_json["status"], "clear");
    assert_eq!(
        adopted_json["payload"]["data"]["acquisition"]["kind"], "appended",
        "a fresh session opens a sibling in the same run"
    );
    assert_ne!(
        adopted_json["payload"]["data"]["acquisition"]["reservation_id"],
        incumbent_id
    );
    assert_eq!(
        adopted_json["payload"]["data"]["acquisition"]["coordination_run_id"],
        FIRST_RUN
    );
    assert_eq!(
        read_journal(repository.path())
            .iter()
            .filter(|event| event["op"] == "claim")
            .count(),
        2,
        "each session should hold its own reservation"
    );
    assert_eq!(
        last_claim_event(repository.path())["actor"]["run"],
        FIRST_RUN
    );
}

#[test]
fn a_check_without_a_session_joins_one_reservation_but_refuses_to_choose_between_two() {
    let repository = initialized_repository();
    let root = repository.path();
    let first = run_berth_with_session(root, &["check", "file:first.rs", "--json"], "phase-15");
    assert_success(&first);
    let first_id = json_output(&first)["payload"]["data"]["acquisition"]["reservation_id"]
        .as_str()
        .expect("first phase reservation")
        .to_owned();

    let joined = run_berth(root, &["check", "file:joined.rs", "--json"]);
    assert_success(&joined);
    let joined = json_output(&joined);
    assert_eq!(joined["payload"]["data"]["acquisition"]["kind"], "widened");
    assert_eq!(
        joined["payload"]["data"]["acquisition"]["reservation_id"],
        first_id
    );

    let second = run_berth_with_session(root, &["check", "file:second.rs", "--json"], "phase-16");
    assert_success(&second);
    let second_id = json_output(&second)["payload"]["data"]["acquisition"]["reservation_id"]
        .as_str()
        .expect("second phase reservation")
        .to_owned();
    assert_ne!(first_id, second_id);
    let events_before = read_journal(root);
    let mappings_before = fs::read(root.join(SESSION_MAPPING_PATH)).expect("session mappings");

    let ambiguous = run_berth(root, &["check", "file:unselected.rs", "--json"]);
    assert_eq!(ambiguous.status.code(), Some(1));
    let ambiguous = json_output(&ambiguous);
    assert_eq!(ambiguous["status"], "ambiguous_active_run_reservations");
    let candidates = ambiguous["payload"]["data"]["candidate_reservation_ids"]
        .as_array()
        .expect("ambiguity candidates");
    assert_eq!(candidates.len(), 2);
    assert!(candidates.contains(&serde_json::json!(first_id)));
    assert!(candidates.contains(&serde_json::json!(second_id)));
    let mut named_candidates = [
        (first_id.as_str(), "phase-15"),
        (second_id.as_str(), "phase-16"),
    ];
    named_candidates.sort_unstable();
    let candidates = named_candidates
        .iter()
        .map(|(id, session)| format!("`{id}` (session {session})"))
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        ambiguous["message"],
        identity_refusals::ambiguous_first_touch_message(root, &candidates)
    );
    assert_eq!(read_journal(root), events_before);
    assert_eq!(
        fs::read(root.join(SESSION_MAPPING_PATH)).expect("session mappings"),
        mappings_before
    );
}

/// Add a real worktree beside the repository, the second party berth has always refused.
///
/// A distinct `--run` inside one worktree now names a second party too, but only a real
/// worktree exercises the cross-worktree half of these tests. The returned directory owns
/// the worktree and must outlive its use.
fn foreign_worktree(repository: &TempDir, name: &str) -> (TempDir, PathBuf) {
    let directory = tempdir().expect("foreign worktree parent should exist");
    let root = directory.path().join(name);
    GIT.add_worktree_without_hooks(repository.path(), &root, name, "HEAD");
    let configuration = root.join(CONFIGURATION_PATH);
    if let Some(parent) = configuration.parent() {
        fs::create_dir_all(parent).expect("foreign worktree configuration should have a directory");
    }
    fs::copy(repository.path().join(CONFIGURATION_PATH), configuration)
        .expect("foreign worktree should share the repository configuration");
    (directory, root)
}

fn initialized_repository() -> TempDir { INITIALIZED_REPOSITORY.instantiate() }

fn initialized_repository_with_reference_storage(
    git_reference_storage: GitReferenceStorage,
) -> TempDir {
    match git_reference_storage {
        GitReferenceStorage::Loose => INITIALIZED_REPOSITORY.instantiate(),
        GitReferenceStorage::Reftable => INITIALIZED_REFTABLE_REPOSITORY.instantiate(),
    }
}

fn configure_trunk(repository_root: &Path, trunk: &str) {
    let configuration_path = repository_root.join(CONFIGURATION_PATH);
    let configuration = fs::read_to_string(&configuration_path).expect("configuration should read");
    let configured = configuration.replacen("trunk = \"main\"", &format!("trunk = \"{trunk}\""), 1);
    assert_ne!(configuration, configured, "main trunk setting should exist");
    fs::write(configuration_path, configured).expect("configured trunk should write");
}

fn claim(repository_root: &Path, scope: &str, run: &str) -> Output {
    run_berth(repository_root, &["claim", scope, "--run", run, "--json"])
}

/// Run one published recovery action exactly as the refusal published it.
fn run_recovery_action(action: &serde_json::Value) -> Output {
    let arguments = action["argv"]
        .as_array()
        .expect("a recovery action should carry an argument vector")
        .iter()
        .skip(1)
        .map(|argument| {
            argument
                .as_str()
                .expect("a recovery action argument should be text")
                .to_owned()
        })
        .collect::<Vec<_>>();
    let working_directory = action["cwd"]
        .as_str()
        .expect("a recovery action should carry a working directory");
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(&arguments)
        .current_dir(working_directory)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .output()
        .expect("a published recovery action should run")
}

fn reservation_id(claim: &Output) -> String {
    json_output(claim)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("claim should return a reservation id")
        .to_owned()
}

fn commit_file(repository_root: &Path, path: &str, contents: &str, message: &str) {
    let file_path = repository_root.join(path);
    if let Some(parent) = file_path.parent() {
        fs::create_dir_all(parent).expect("file parent should exist");
    }
    fs::write(file_path, contents).expect("committed file should write");
    git(repository_root, &["add", path]);
    git(repository_root, &["commit", "--quiet", "-m", message]);
}

fn run_contended_verb(repository_root: &Path, arguments: &[&str]) -> Output {
    run_contended_berth(
        berth_command(BERTH_EXECUTABLE)
            .args(arguments)
            .current_dir(repository_root)
            .env_remove(RUN_ENVIRONMENT)
            .env_remove(SESSION_ENVIRONMENT),
        HELD_LOCK_TOLERANCE,
    )
}

fn run_berth(repository_root: &Path, arguments: &[&str]) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .output()
        .expect("cargo-berth should run")
}

fn run_berth_with_session(repository_root: &Path, arguments: &[&str], session_id: &str) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(RUN_ENVIRONMENT)
        .env(SESSION_ENVIRONMENT, session_id)
        .output()
        .expect("cargo-berth should run")
}

fn run_berth_with_run(repository_root: &Path, arguments: &[&str], run: &str) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env(RUN_ENVIRONMENT, run)
        .env_remove(SESSION_ENVIRONMENT)
        .output()
        .expect("cargo-berth should run")
}

/// Assert the refusal a second coordination run receives in an occupied worktree.
///
/// The refusal is caller-repairable, so it names both runs, the incumbent's reservation,
/// the checkout they share, and one recovery action that runs where the caller stands and
/// actually performs the repair. A sweep would not: it keeps a marker whose run still holds
/// an `Active` reservation, so it returns the caller to this same refusal.
fn assert_worktree_held_by_another_run(
    envelope: &serde_json::Value,
    occupancy: &WorktreeOccupancy<'_>,
) {
    assert_eq!(envelope["payload"]["kind"], "coordination_identity");
    let rejection = &envelope["payload"]["data"];
    assert_eq!(rejection["kind"], "worktree_held_by_another_run");
    assert_eq!(
        rejection["incumbent_coordination_run_id"],
        occupancy.incumbent_run
    );
    assert_eq!(
        rejection["incumbent_reservation_id"],
        occupancy.incumbent_reservation_id
    );
    assert_eq!(
        rejection["issuing_coordination_run_id"],
        occupancy.issuing_run
    );
    assert!(
        rejection["issuing_worktree_id"]
            .as_str()
            .is_some_and(|worktree_id| !worktree_id.is_empty())
    );
    let issuing_root = fs::canonicalize(occupancy.issuing_root)
        .expect("issuing root should canonicalize")
        .to_str()
        .expect("issuing root should be UTF-8")
        .to_owned();
    assert_eq!(rejection["issuing_root"], issuing_root);
    let actions = rejection["recovery_actions"]
        .as_array()
        .expect("the refusal should carry recovery actions");
    assert_eq!(
        actions
            .iter()
            .map(|action| action["kind"].as_str().expect("action kind should be text"))
            .collect::<Vec<_>>(),
        ["release_incumbent_reservation"]
    );
    for action in actions {
        assert_eq!(
            action["argv"],
            serde_json::json!([
                "cargo-berth",
                "release",
                occupancy.incumbent_reservation_id,
                "--json"
            ])
        );
        assert_eq!(action["cwd"], issuing_root);
    }
    let message = envelope["message"]
        .as_str()
        .expect("the refusal should carry a message");
    assert!(
        message.contains(occupancy.incumbent_reservation_id),
        "the refusal should name the incumbent reservation in its message: {message:?}"
    );
    assert!(
        message.contains("separate checkout"),
        "the refusal should name the remedy for an incumbent that is still working: {message:?}"
    );
}

fn run_claim_with_git_trace(
    repository_root: &Path,
    reference_query_behavior: ReferenceQueryBehavior<'_>,
) -> ClaimGitTrace {
    let (wrapper_directory, wrapped_path) = git_wrapper(REFERENCE_GIT_WRAPPER);
    let query_count_path = wrapper_directory.path().join("reference-query-count");
    let trace_path = wrapper_directory.path().join("trace");
    fs::write(&query_count_path, "0\n").expect("reference query count should initialize");
    fs::write(&trace_path, "").expect("git trace should initialize");
    let failed_reference = match reference_query_behavior {
        ReferenceQueryBehavior::Observe => "",
        ReferenceQueryBehavior::FailTrunkRevision(reference) => reference,
    };
    let output = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["claim", "file:README.md", "--run", FIRST_RUN, "--json"])
        .current_dir(repository_root)
        .env("PATH", wrapped_path)
        .env(FAILED_REFERENCE_ENVIRONMENT, failed_reference)
        .env(REAL_GIT_ENVIRONMENT, git_binary())
        .env(
            REFERENCE_FAILURE_DIAGNOSTIC_ENVIRONMENT,
            REFERENCE_FAILURE_DIAGNOSTIC,
        )
        .env(REFERENCE_QUERY_COUNT_ENVIRONMENT, &query_count_path)
        .env(REFERENCE_TRACE_ENVIRONMENT, &trace_path)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .output()
        .expect("cargo-berth should run with traced git");
    let commands = fs::read_to_string(trace_path)
        .expect("git trace should read")
        .lines()
        .map(str::to_owned)
        .collect();
    ClaimGitTrace { output, commands }
}

fn reference_lookup_command_count(commands: &[String], reference: &str) -> usize {
    commands
        .iter()
        .filter(|command| {
            (command.starts_with("show-ref --exists ") || command.starts_with("rev-parse "))
                && command
                    .split_whitespace()
                    .any(|argument| argument == reference)
        })
        .count()
}

fn rev_parse_query_count(commands: &[String], reference: &str) -> usize {
    commands
        .iter()
        .filter(|command| {
            command.starts_with("rev-parse ")
                && command
                    .split_whitespace()
                    .any(|argument| argument == reference)
        })
        .count()
}

/// Model old owner activity without sleeping or changing production clocks.
fn age_claims(root: &Path) {
    let rewritten = read_journal(root)
        .into_iter()
        .map(|mut event| {
            if event["op"] == "claim" || event["op"] == "checkpoint" {
                event["at"] = serde_json::json!("2020-01-01T00:00:00.000Z");
            }
            serde_json::to_string(&event).expect("event should serialize")
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(root.join(JOURNAL_PATH), format!("{rewritten}\n")).expect("journal should rewrite");
    for name in ["reservations.json", "replay-checkpoint.json"] {
        let path = root.join(".git/cargo-berth").join(name);
        if path.exists() {
            fs::remove_file(path).expect("derived replay cache should clear");
        }
    }
}

fn last_claim_event(repository_root: &Path) -> serde_json::Value {
    read_journal(repository_root)
        .into_iter()
        .rev()
        .find(|event| event["op"] == "claim")
        .expect("journal should contain a claim event")
}

fn git(repository_root: &Path, arguments: &[&str]) { GIT.run(repository_root, arguments); }

fn git_stdout(repository_root: &Path, arguments: &[&str]) -> String {
    GIT.stdout(repository_root, arguments)
}

fn git_binary() -> String {
    let path = std::env::var_os("PATH").expect("test PATH should exist");
    std::env::split_paths(&path)
        .map(|directory| directory.join("git"))
        .find(|candidate| {
            candidate.is_file()
                && candidate
                    .metadata()
                    .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
        })
        .expect("git should exist on PATH")
        .to_string_lossy()
        .into_owned()
}

/// Write `script` as the `git` program of a new directory. Return the directory, which must stay
/// alive while the program is in use, and a `PATH` value that finds the program first.
fn git_wrapper(script: &str) -> (TempDir, OsString) {
    let directory = tempdir().expect("git wrapper directory should exist");
    let program = directory.path().join("git");
    fs::write(&program, script).expect("git wrapper should write");
    fs::set_permissions(&program, fs::Permissions::from_mode(EXECUTABLE_PERMISSIONS))
        .expect("git wrapper should be executable");
    let original_path = std::env::var_os("PATH").expect("test PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(directory.path().to_path_buf())
            .chain(std::env::split_paths(&original_path)),
    )
    .expect("wrapped PATH should join");
    (directory, wrapped_path)
}

fn wait_for_path(path: &Path, child: &mut Child) {
    let deadline = Instant::now() + GIT_WRAPPER_TIMEOUT;
    while !path.exists() && Instant::now() < deadline {
        thread::sleep(POLL_INTERVAL);
    }
    if !path.exists() {
        assert!(child.kill().is_ok(), "timed-out release should stop");
        assert!(child.wait().is_ok(), "stopped release should be reaped");
    }
    assert!(path.exists(), "git wrapper did not reach its pause point");
}

fn json_output(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).expect("command should render a JSON envelope")
}

mod merge_extent {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "integration fixtures should stop on invalid git histories or command output"
    )]

    //! A claim protects the net branch merge and the live run's editing scope independently.

    use std::collections::BTreeMap;
    use std::collections::BTreeSet;
    use std::fmt::Write as _;
    use std::fs;
    use std::io::Write as _;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Output;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::CHECKPOINT_WITH_LATER_WORK;
    use super::DISABLE_HOOKS;
    use super::FAIL_SCOPE_DIFF;
    use super::INITIAL_INTEGRATION_PAIR;
    use super::INTEGRATION_STATE;
    use super::JOURNAL_PATH;
    use super::MERGE_EXTENT_LANES_READY;
    use super::REAL_GIT_ENVIRONMENT;
    use super::RELEASE_LANE_READY;
    use super::RETENTION_REF_PREFIX;
    use super::SESSION_MAPPING_PATH;
    use super::THIRD_RUN;
    use super::age_claims;
    use super::integration_templates;
    use super::integration_templates::ACTIVE_AFTER_OUTSTANDING_PHASE;
    use super::integration_templates::ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT;
    use super::integration_templates::ACTIVE_BEFORE_LATER_KEPT_SUFFIX;
    use super::integration_templates::ACTIVE_BEFORE_LATER_PHASE;
    use super::integration_templates::ACTIVE_WITH_BACKDATED_FOREIGN_START;
    use super::integration_templates::ACTIVE_WITH_DISJOINT_FOREIGN_MERGE;
    use super::integration_templates::ACTIVE_WITH_FOREIGN_KEPT_RELEASE;
    use super::integration_templates::ACTIVE_WITH_FOREIGN_KEPT_SUFFIX;
    use super::integration_templates::ACTIVE_WITH_INTERLEAVED_OLDER_PHASE;
    use super::integration_templates::ACTIVE_WITH_LATER_PHASE_AND_MISSING_TARGET;
    use super::integration_templates::ACTIVE_WITH_PRUNED_KEPT_BRANCH;
    use super::integration_templates::ACTIVE_WITH_SHARED_KEPT_ANCESTOR;
    use super::integration_templates::ACTIVE_WITH_SHARED_PHASE_START;
    use super::integration_templates::BOTH_SYNC_PARENTS_ON_TRUNK;
    use super::integration_templates::CHECKPOINT_BEFORE_BACKDATED_CLAIM;
    use super::integration_templates::CHECKPOINT_BEFORE_DISJOINT_PHASE;
    use super::integration_templates::CHECKPOINT_LANE;
    use super::integration_templates::CHECKPOINT_WITH_EDIT_BEFORE_OVERLAP;
    use super::integration_templates::CHECKPOINT_WITH_FOREIGN_MERGE;
    use super::integration_templates::CheckpointWithLaterWork;
    use super::integration_templates::DIFFERENT_SESSION_AFTER_LANDED_CHECKPOINT;
    use super::integration_templates::DIFFERENT_TARGET_AFTER_LANDED_CHECKPOINT;
    use super::integration_templates::DIRECTOR_AND_PHASE_ON_TARGET;
    use super::integration_templates::DIRECTOR_PLAN_AND_PHASE_CHECKPOINT;
    use super::integration_templates::DIRECTOR_RESERVATION_ID;
    use super::integration_templates::FOREIGN_CHECKPOINT_ON_TRUNK_ONLY;
    use super::integration_templates::FOREIGN_KEPT_ANCESTOR;
    use super::integration_templates::FOREIGN_RESERVATION_ID;
    use super::integration_templates::GROUP_WITH_CRISS_CROSS_PHASE_EDIT_RENAME;
    use super::integration_templates::GROUP_WITH_CRISS_CROSS_TRUNK_RENAME;
    use super::integration_templates::GROUP_WITH_LANDED_TRUNK_RENAME;
    use super::integration_templates::GROUP_WITH_MULTIPLE_UNOWNED_CHECKPOINT_PATHS;
    use super::integration_templates::GROUP_WITH_PHASE_EDIT_RENAMED_BY_TRUNK;
    use super::integration_templates::GROUP_WITH_PRECLAIM_SIDE_MERGE;
    use super::integration_templates::GROUP_WITH_PRESTART_RENAME;
    use super::integration_templates::GROUP_WITH_TRUNK_ONLY_RENAME;
    use super::integration_templates::GROUP_WITH_UNOWNED_AND_FOREIGN_CHECKPOINT_WORK;
    use super::integration_templates::INSPECTORS_P17_WITH_UNLANDED_FOREIGN_WORK;
    use super::integration_templates::LANDING_LANE;
    use super::integration_templates::LANE_WITH_INHERITED_MERGE_CONFLICT;
    use super::integration_templates::LONE_PHASE_AFTER_TARGET_MERGES;
    use super::integration_templates::LONE_UNIT_AFTER_FIRST_RELEASE;
    use super::integration_templates::LONE_UNIT_AFTER_SECOND_RELEASE;
    use super::integration_templates::LONE_UNIT_WITH_FOREIGN_FILE;
    use super::integration_templates::LONE_UNIT_WITH_ONE_FILE_LANDED;
    use super::integration_templates::LONE_UNIT_WITH_PHASE_WORK;
    use super::integration_templates::MERGE_REQUESTER;
    use super::integration_templates::MERGED_TRUNK_ONLY;
    use super::integration_templates::MERGED_TRUNK_WITH_OWN_WORK;
    use super::integration_templates::MIXED_WORK_FROM_DIFFERENT_NESTED_SESSIONS;
    use super::integration_templates::NEWER_TRUNK;
    use super::integration_templates::NEXT_PHASE_AFTER_LANDED_CHECKPOINT;
    use super::integration_templates::PENDING_INTEGRATION_MERGE;
    use super::integration_templates::PENDING_REQUESTER;
    use super::integration_templates::PENDING_SIDE_MERGE;
    use super::integration_templates::PHASES_OF_ONE_BASE_MIXED_WORK;
    use super::integration_templates::SAME_SESSION_MIXED_WORK;
    use super::integration_templates::SAVED_HOLDER;
    use super::integration_templates::SAVED_ON_CLAIM_BRANCH;
    use super::integration_templates::SAVED_ON_DETACHED_HEAD;
    use super::integration_templates::SECOND_UNIT_ABANDONED;
    use super::integration_templates::SECOND_UNIT_CHECKPOINT_FOR_LANDING;
    use super::integration_templates::SECOND_UNIT_COMMIT_AFTER_CHECKPOINT;
    use super::integration_templates::SECOND_UNIT_LEFT_CLAIM_BRANCH;
    use super::integration_templates::SECOND_UNIT_RESERVATION_ID;
    use super::integration_templates::SECOND_UNIT_SESSION;
    use super::integration_templates::SIBLING_PHASE_RESERVATION_ID;
    use super::integration_templates::TRUNK_CHECKPOINT_WITH_LATER_WORK;
    use super::integration_templates::TWO_OUTSTANDING_IN_ONE_CHECKOUT;
    use super::integration_templates::UNDONE_LINE_BEFORE_CLAIM;
    use super::integration_templates::berth;
    use super::loose_refs;
    use crate::fixtures;
    use crate::fixtures::AmbientHarnessSession;
    use crate::fixtures::FIRST_RUN;
    use crate::fixtures::FixtureCommand;
    use crate::fixtures::GitDriver;
    use crate::fixtures::HOLDER_MERGE_EXTENT_OBSERVED;
    use crate::fixtures::IntegrationRepository;
    use crate::fixtures::LedgerTemplate;
    use crate::fixtures::OptionalLocks;
    use crate::fixtures::RESERVATION_OPEN_EXIT_CODE;
    use crate::fixtures::RESERVATION_UNJUDGED_EXIT_CODE;
    use crate::fixtures::SECOND_RUN;
    #[cfg(debug_assertions)]
    use crate::fixtures::SLOW_CALL_LIMIT_ENVIRONMENT;
    use crate::fixtures::UNKNOWN_RESERVATION_ID;
    use crate::fixtures::USAGE_ERROR_EXIT_CODE;
    use crate::fixtures::berth_command;
    use crate::fixtures::capture_git_trace;

    /// The built binary is also the only berth executable git hooks may invoke.
    const BERTH: &str = env!("CARGO_BIN_EXE_cargo-berth");
    /// Fixture commits avoid ambient coordination and machine maintenance settings.
    const GIT: GitDriver = GitDriver {
        executable:          BERTH,
        optional_locks:      OptionalLocks::Refused,
        cleared_environment: &[
            "CARGO_BERTH_RUN",
            "CARGO_BERTH_SESSION_ID",
            "CARGO_BERTH_BYPASS",
        ],
    };
    /// Each command and option that ends a reservation without integrated work.
    const RESERVATION_ENDINGS: [(&str, &str); 3] = [
        ("release", "--abandon"),
        ("release", "--keep-work"),
        ("resolve", "--retire-orphan"),
    ];
    const UNREAD_MAIN: &str = "Cannot read the branch main from origin.";
    /// Journal truth lives in the main checkout's common git directory.
    const JOURNAL: &str = ".git/cargo-berth/journal.ndjson";
    /// Removing only this cache forces ordinary journal replay on the next command.
    const PROJECTION: &str = ".git/cargo-berth/reservations.json";

    /// Two files of the holder. A move on main can hide a missing change of the first one.
    const FIRST_FILE: &str = "held/one.txt";
    const SECOND_FILE: &str = "held/two.txt";
    const SECOND_FILE_BASE: &str =
        "old\n1\n2\n3\n4\n5\n6\n7\nside\n8\n9\n10\n11\n12\n13\n14\nlast\n";
    const REAL_MERGE_REPLAY: &str = "*' merge-tree --write-tree -z -Xno-renames '[0-9a-f]*";

    /// Whether `main` has the commits of a phase when its first release starts.
    #[derive(Clone, Copy, Debug)]
    enum PhaseLanding {
        Pending,
        OnTarget,
    }

    /// One command in the numbered steps of a `release` refusal.
    enum PrintedStep {
        /// Rebuild the commits on a new branch.
        Rebuild,
        /// Run `cargo-berth release` again. It is the last step.
        Checkpoint,
    }

    /// How the integration target receives lane A's work.
    #[derive(Clone, Copy)]
    enum LaneMerge {
        MergeCommit,
        FastForward,
    }

    fn measured_call(checkout: &Path, arguments: &[&str], run: &str) -> Output {
        let mut command = integration_templates::berth_for_run(checkout, arguments, run);
        #[cfg(debug_assertions)]
        command.env(SLOW_CALL_LIMIT_ENVIRONMENT, "0");
        command.output().expect("run command with measurements")
    }

    #[test]
    fn lanes_release_when_their_integration_target_receives_a_merge_commit() {
        assert_lanes_release_on_merge(LaneMerge::MergeCommit);
    }

    #[test]
    fn lanes_release_when_their_integration_target_receives_a_fast_forward() {
        assert_lanes_release_on_merge(LaneMerge::FastForward);
    }

    fn assert_lanes_release_on_merge(lane_merge: LaneMerge) {
        let repo = IntegrationRepository::from_recorded_template(MERGE_EXTENT_LANES_READY);
        let b = repo.root().join(".git/fixture-worktrees/lane-b");
        let a_id = fs::read_to_string(repo.root().join(INTEGRATION_STATE))
            .expect("lane A reservation id should read");
        let before = repo.board();
        assert_eq!(
            snapshot(&before, &a_id)["merge_extent"]["status"],
            "protected"
        );

        match lane_merge {
            LaneMerge::MergeCommit => repo.git(
                &repo.integration,
                &["merge", "--no-ff", "--no-edit", "lane-a"],
            ),
            LaneMerge::FastForward => {
                repo.git(&repo.integration, &["merge", "--ff-only", "lane-a"]);
            },
        }
        let after = repo.board();
        assert_eq!(
            snapshot(&after, &a_id)["lifecycle"]["stage"],
            "released",
            "{after}"
        );
        assert_eq!(
            snapshot(&after, &a_id)["lifecycle"]["disposition"]["kind"],
            "integrated"
        );
        assert_eq!(
            merge_extent_at_release(snapshot(&after, &a_id))["status"],
            "empty"
        );

        let check = repo.run(&b, &["check", "file:shared.txt", "--json"]);
        fixtures::assert_success(&check);
        assert_eq!(json(&check)["status"], "clear");
        fs::write(b.join("shared.txt"), "lane B edits landed work\n")
            .expect("lane B can edit the released path");
        let edited = repo.board();
        assert!(
            edited["payload"]["data"]["unresolved_overlaps"]["entries"]
                .as_array()
                .is_some_and(Vec::is_empty),
            "{edited}"
        );
    }

    #[test]
    fn merge_extents_exclude_changes_already_on_the_integration_target() {
        let repo = IntegrationRepository::from_recorded_template(super::INITIAL_INTEGRATION_PAIR);
        repo.commit_file(
            &repo.integration,
            "Cargo.toml",
            "[package]\nname = \"integration\"\nversion = \"0.1.0\"\n",
            "integration manifest",
        );
        let target_tip = repo.git_stdout(repo.root(), &["rev-parse", "integration"]);
        let a = repo.lane("extent-a", "integration");
        let b = repo.lane("extent-b", "integration");
        let a_claim = repo.claim(&a, "file:a.txt", FIRST_RUN, None);
        let b_claim = repo.claim(&b, "file:b.txt", SECOND_RUN, None);
        fixtures::assert_success(&a_claim);
        fixtures::assert_success(&b_claim);
        let a_id = json(&a_claim)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("lane A reservation id")
            .to_owned();
        let b_id = json(&b_claim)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("lane B reservation id")
            .to_owned();
        repo.commit_file(&a, "a.txt", "A\n", "A work");
        repo.commit_file(&b, "b.txt", "B\n", "B work");

        let observed = repo.board();
        for (id, own_path) in [(&a_id, "a.txt"), (&b_id, "b.txt")] {
            let extent = &snapshot(&observed, id)["merge_extent"];
            assert_eq!(extent["key"]["trunk"], target_tip, "{observed}");
            assert_eq!(
                scope_paths(&extent["scopes"]),
                BTreeSet::from([own_path.to_owned()])
            );
        }
        assert!(
            observed["payload"]["data"]["unresolved_overlaps"]["entries"]
                .as_array()
                .is_some_and(Vec::is_empty),
            "{observed}"
        );
    }

    #[test]
    fn a_newer_trunk_does_not_enter_an_untouched_lanes_merge_extent() {
        let repo = IntegrationRepository::from_recorded_template(NEWER_TRUNK);
        let id = fs::read_to_string(repo.root().join(INTEGRATION_STATE))
            .expect("lane reservation id should read");

        let observed = repo.board();
        let extent = &snapshot(&observed, &id)["merge_extent"];
        assert_eq!(
            scope_paths(&extent["scopes"]),
            BTreeSet::from(["own.txt".to_owned()]),
            "{observed}"
        );
        assert_eq!(
            extent["key"]["working_tree"]["tracked_paths"],
            serde_json::json!([]),
            "{observed}"
        );
        assert!(
            repo.journal()
                .iter()
                .all(|event| event["op"] != "incursion"),
            "{observed}"
        );
    }

    #[test]
    fn merging_only_trunk_leaves_the_foreign_file_clear() {
        let repo = IntegrationRepository::from_recorded_template(MERGED_TRUNK_ONLY);
        let requester = repo.recorded_lane(MERGE_REQUESTER);
        let checked = repo.run(&requester, &["check", "file:foreign.txt", "--json"]);
        fixtures::assert_success(&checked);
        assert_eq!(json(&checked)["status"], "clear");
    }

    #[test]
    fn merging_only_trunk_leaves_the_merge_extent_empty() {
        let repo = IntegrationRepository::from_recorded_template(MERGED_TRUNK_ONLY);
        let id = fs::read_to_string(repo.root().join(INTEGRATION_STATE))
            .expect("lane reservation id should read");
        let observed = repo.board();
        assert_eq!(
            snapshot(&observed, &id)["merge_extent"]["status"],
            "empty",
            "{observed}"
        );
    }

    #[test]
    fn a_pending_integration_merge_protects_the_conflicted_file() {
        assert_pending_merge_path(
            PENDING_INTEGRATION_MERGE,
            "conflict.txt",
            MergePathProtection::Protected,
        );
    }

    #[test]
    fn a_pending_integration_merge_protects_the_manual_edit() {
        assert_pending_merge_path(
            PENDING_INTEGRATION_MERGE,
            "manual.txt",
            MergePathProtection::Protected,
        );
    }

    #[test]
    fn a_pending_integration_merge_protects_the_branch_edit() {
        assert_pending_merge_path(
            PENDING_INTEGRATION_MERGE,
            "own.txt",
            MergePathProtection::Protected,
        );
    }

    #[test]
    fn a_pending_integration_merge_protects_the_staged_edit() {
        assert_pending_merge_path(
            PENDING_INTEGRATION_MERGE,
            "staged.txt",
            MergePathProtection::Protected,
        );
    }

    #[test]
    fn a_pending_integration_merge_allows_the_imported_file() {
        assert_pending_merge_path(
            PENDING_INTEGRATION_MERGE,
            "imported.txt",
            MergePathProtection::Allowed,
        );
    }

    #[test]
    fn a_pending_integration_merge_allows_the_later_trunk_change() {
        assert_pending_merge_path(
            PENDING_INTEGRATION_MERGE,
            "later.txt",
            MergePathProtection::Allowed,
        );
    }

    #[test]
    fn a_pending_side_merge_protects_the_conflicted_file() {
        assert_pending_merge_path(
            PENDING_SIDE_MERGE,
            "conflict.txt",
            MergePathProtection::Protected,
        );
    }

    #[test]
    fn a_pending_side_merge_protects_the_manual_edit() {
        assert_pending_merge_path(
            PENDING_SIDE_MERGE,
            "manual.txt",
            MergePathProtection::Protected,
        );
    }

    #[test]
    fn a_pending_side_merge_protects_the_branch_edit() {
        assert_pending_merge_path(
            PENDING_SIDE_MERGE,
            "own.txt",
            MergePathProtection::Protected,
        );
    }

    #[test]
    fn a_pending_side_merge_protects_the_staged_edit() {
        assert_pending_merge_path(
            PENDING_SIDE_MERGE,
            "staged.txt",
            MergePathProtection::Protected,
        );
    }

    #[test]
    fn a_pending_side_merge_allows_the_imported_file() {
        assert_pending_merge_path(
            PENDING_SIDE_MERGE,
            "imported.txt",
            MergePathProtection::Allowed,
        );
    }

    #[test]
    fn a_pending_side_merge_protects_the_later_trunk_change() {
        assert_pending_merge_path(
            PENDING_SIDE_MERGE,
            "later.txt",
            MergePathProtection::Protected,
        );
    }

    #[test]
    fn a_pending_side_merge_protects_the_side_file() {
        assert_pending_merge_path(
            PENDING_SIDE_MERGE,
            "side.txt",
            MergePathProtection::Protected,
        );
    }

    #[derive(Clone, Copy)]
    enum MergePathProtection {
        Allowed,
        Protected,
    }

    fn assert_pending_merge_path(
        template: LedgerTemplate,
        path: &str,
        protection: MergePathProtection,
    ) {
        let repo = IntegrationRepository::from_recorded_template(template);
        let id = fs::read_to_string(repo.root().join(INTEGRATION_STATE))
            .expect("lane reservation id should read");
        let requester = repo.recorded_lane(PENDING_REQUESTER);
        let checked = repo.run(&requester, &["check", &format!("file:{path}"), "--json"]);
        match protection {
            MergePathProtection::Allowed => {
                fixtures::assert_success(&checked);
                assert_eq!(json(&checked)["status"], "clear", "{path}");
            },
            MergePathProtection::Protected => {
                let answer = json(&checked);
                assert!(!checked.status.success(), "{path}: {answer}");
                assert_eq!(answer["status"], "blocked_by_overlap", "{path}: {answer}");
                assert_eq!(
                    answer["blocked_by"],
                    serde_json::json!([id]),
                    "{path}: {answer}"
                );
            },
        }
    }

    #[test]
    fn an_unlanded_missing_target_alerts_and_shows_an_unresolved_commit() {
        let repo = IntegrationRepository::from_recorded_template(super::INITIAL_INTEGRATION_PAIR);
        let lane = repo.lane("missing-target-lane", "integration");
        let claimed = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
        fixtures::assert_success(&claimed);
        let id = json(&claimed)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("reservation id")
            .to_owned();
        repo.commit_file(&lane, "lane.txt", "unlanded\n", "unlanded lane");
        repo.git(&repo.integration, &["switch", "--quiet", "--detach"]);
        repo.git(repo.root(), &["update-ref", "-d", "refs/heads/integration"]);

        let observed = repo.board();
        let row = snapshot(&observed, &id);
        assert_eq!(row["target"]["ref"], "refs/heads/integration");
        assert_eq!(row["target"]["commit"], "unresolved", "{observed}");
        let command = format!("cargo-berth retarget {id} --target <branch>");
        let expected = serde_json::json!({
            "reservation_id": id,
            "target": "refs/heads/integration",
            "commands": [command],
        });
        let alerts = observed["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .expect("board alerts");
        let alert = alerts
            .iter()
            .find(|alert| alert["kind"] == "target_missing" && alert["reservation_id"] == id)
            .expect("missing target alert");
        assert_eq!(
            alert,
            &serde_json::json!({"kind": "target_missing", "reservation_id": id,
            "target": "refs/heads/integration", "commands": [command]})
        );
        let target = observed["payload"]["data"]["targets"]
            .as_array()
            .expect("board targets")
            .iter()
            .find(|target| target["ref"] == "refs/heads/integration")
            .expect("missing integration target row");
        assert_eq!(target["commit"], "unresolved");
        assert_eq!(target["reservations"], serde_json::json!([id]));

        let probe = repo.claim(repo.root(), "file:unrelated.txt", SECOND_RUN, None);
        fixtures::assert_success(&probe);
        let response = json(&probe);
        let reconcile_alert = response["payload"]["alerts"]
            .as_array()
            .expect("reconciliation alerts")
            .iter()
            .find(|alert| alert["kind"] == "target_missing")
            .expect("missing target reconciliation alert");
        assert_eq!(reconcile_alert["data"], expected);
    }

    #[test]
    fn f001_missing_target_alerts_after_checkpoint_lands_but_later_work_remains() {
        let (repo, id, checkpoint_tip) = checkpoint_fixture(CHECKPOINT_WITH_LATER_WORK);
        repo.git_without_hooks(&repo.integration, &["merge", "--ff-only", &checkpoint_tip]);
        repo.git_without_hooks(repo.root(), &["merge", "--ff-only", "integration"]);
        repo.git_without_hooks(&repo.integration, &["switch", "--quiet", "--detach"]);
        repo.git_without_hooks(repo.root(), &["update-ref", "-d", "refs/heads/integration"]);

        let observed = repo.board();
        let row = snapshot(&observed, &id);
        assert_ne!(row["lifecycle"]["stage"], "released", "{observed}");
        assert_eq!(
            row["integration_evidence"]["status"]["status"], "not_integrated",
            "{observed}"
        );
        assert_eq!(row["merge_extent"]["status"], "protected", "{observed}");
        let command = format!("cargo-berth retarget {id} --target <branch>");
        assert!(
            observed["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("board alerts")
                .iter()
                .any(|alert| alert
                    == &serde_json::json!({
                        "kind": "target_missing",
                        "reservation_id": id,
                        "target": "refs/heads/integration",
                        "commands": [command],
                    })),
            "{observed}"
        );
    }

    #[test]
    fn a_released_lane_stays_released_after_its_target_lands_on_main_and_is_deleted() {
        let repo = IntegrationRepository::from_recorded_template(RELEASE_LANE_READY);
        let id = fs::read_to_string(repo.root().join(INTEGRATION_STATE))
            .expect("lane reservation id should read");
        repo.merge_by_commit("landed-lane");
        let released = repo.board();
        assert_eq!(
            snapshot(&released, &id)["lifecycle"]["stage"],
            "released",
            "{released}"
        );
        repo.git(repo.root(), &["merge", "--ff-only", "integration"]);
        repo.git(&repo.integration, &["switch", "--quiet", "--detach"]);
        repo.git(repo.root(), &["update-ref", "-d", "refs/heads/integration"]);

        let observed = repo.board();
        assert_eq!(
            snapshot(&observed, &id)["lifecycle"]["stage"],
            "released",
            "{observed}"
        );
        assert!(
            observed["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("board alerts")
                .iter()
                .all(|alert| alert["reservation_id"] != id),
            "{observed}"
        );
    }

    #[test]
    fn a_clean_claim_on_trunk_protects_no_paths_in_another_worktree() {
        let fixture = Repository::new();
        let id = claim(fixture.trunk(), "tree:crates", FIRST_RUN);
        let observed = board(fixture.trunk());
        let reservation = snapshot(&observed, &id);
        assert_eq!(reservation["merge_extent"]["status"], "empty");
        assert_eq!(reservation["race_extent"]["status"], "editing");

        assert_allowed(
            &fixture.outsider,
            "file:crates/cargo-tile/src/lib.rs",
            THIRD_RUN,
        );
        assert_refused(
            fixture.trunk(),
            "file:crates/cargo-tile/src/lib.rs",
            SECOND_RUN,
            &id,
        );
    }

    #[test]
    fn an_unmerged_committed_path_is_covered_even_outside_the_declared_race_scope() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:declared.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "branch work\n");
        let observed = board(fixture.trunk());
        assert_eq!(
            scope_paths(&snapshot(&observed, &id)["merge_extent"]["scopes"]),
            BTreeSet::from(["branch.rs".to_owned()])
        );
        assert_eq!(
            scope_paths(&snapshot(&observed, &id)["race_extent"]["scopes"]),
            BTreeSet::from(["declared.rs".to_owned()])
        );

        assert_refused(&fixture.outsider, "file:branch.rs", THIRD_RUN, &id);
        assert_allowed(&fixture.outsider, "file:declared.rs", THIRD_RUN);

        {
            let repo = IntegrationRepository::from_recorded_template(MERGED_TRUNK_WITH_OWN_WORK);
            let id = fs::read_to_string(repo.root().join(INTEGRATION_STATE))
                .expect("lane reservation id should read");
            let requester = repo.recorded_lane(MERGE_REQUESTER);
            let checked = repo.run(&requester, &["check", "file:shared.txt", "--json"]);
            assert!(!checked.status.success(), "{}", json(&checked));
            assert!(json(&checked).to_string().contains(&id));
            let observed = repo.board();
            assert_eq!(
                scope_paths(&snapshot(&observed, &id)["merge_extent"]["scopes"]),
                BTreeSet::from(["shared.txt".to_owned()]),
                "{observed}"
            );
        }
    }

    #[test]
    fn advancing_only_trunk_releases_an_unchanged_clean_holder_on_the_next_read() {
        for locked in [false, true] {
            let fixture = Repository::new();
            let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
            commit(&fixture.holder, "branch.rs", "branch work\n");
            if locked {
                GIT.run(
                    fixture.trunk(),
                    [
                        "worktree",
                        "lock",
                        fixture
                            .holder
                            .to_str()
                            .expect("holder path should be UTF-8"),
                    ],
                );
            }
            let protected = board(fixture.trunk());
            assert_eq!(
                snapshot(&protected, &id)["merge_extent"]["status"],
                "protected"
            );
            assert_refused(&fixture.outsider, "file:branch.rs", THIRD_RUN, &id);
            let head_before = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
            let status_before = GIT.stdout(&fixture.holder, ["status", "--porcelain"]);

            GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
            assert_eq!(
                GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]),
                head_before
            );
            assert_eq!(
                GIT.stdout(&fixture.holder, ["status", "--porcelain"]),
                status_before
            );
            assert_eq!(status_before, "");
            let integrated = board(fixture.trunk());
            assert_eq!(
                merge_extent_at_release(snapshot(&integrated, &id))["status"],
                "empty"
            );
            assert!(
                integrated["payload"]["alerts"]
                    .as_array()
                    .is_some_and(Vec::is_empty),
                "an accessible holder must remain observable when locked={locked}: {integrated}"
            );

            let ended = snapshot(&integrated, &id);
            assert_eq!(ended["lifecycle"]["stage"], "released");
            assert_eq!(ended["lifecycle"]["disposition"]["kind"], "integrated");
            assert_eq!(ended["edit_blocking_status"], "clear");

            assert_allowed(&fixture.outsider, "file:branch.rs", THIRD_RUN);
            assert_allowed(&fixture.holder, "file:branch.rs", SECOND_RUN);
        }
    }

    #[test]
    fn committing_on_trunk_ends_the_run_without_a_release_command() {
        let fixture = Repository::new();
        let id = claim(fixture.trunk(), "file:tracked.rs", FIRST_RUN);
        write(fixture.trunk(), "tracked.rs", "uncommitted work\n");
        let dirty = board(fixture.trunk());
        assert_eq!(snapshot(&dirty, &id)["merge_extent"]["status"], "protected");
        assert_refused(&fixture.outsider, "file:tracked.rs", THIRD_RUN, &id);

        GIT.run(fixture.trunk(), ["commit", "--quiet", "-am", "trunk work"]);
        let committed = board(fixture.trunk());
        let ended = snapshot(&committed, &id);
        assert_eq!(ended["lifecycle"]["stage"], "released");
        assert_eq!(ended["lifecycle"]["disposition"]["kind"], "integrated");
        assert!(
            fixtures::read_journal(fixture.trunk())
                .iter()
                .any(|event| event["op"] == "release" && event["reservation_id"] == id),
            "the board read itself should append the release"
        );
        assert_allowed(&fixture.outsider, "file:tracked.rs", THIRD_RUN);
        assert_allowed(fixture.trunk(), "file:tracked.rs", SECOND_RUN);

        let settled = berth(fixture.trunk(), &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_success(&settled);
    }

    #[test]
    fn a_worktree_stacked_on_a_holder_edits_the_work_it_already_contains() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "branch work\n");
        write(&fixture.holder, "staged.rs", "uncommitted holder work\n");
        board(fixture.trunk());
        let stacked = fixture.worktrees.path().join("stacked");
        GIT.run(
            fixture.trunk(),
            [
                "worktree",
                "add",
                "--quiet",
                "-b",
                "stacked",
                stacked.to_str().expect("worktree path should be UTF-8"),
                "holder",
            ],
        );

        assert_allowed(&stacked, "file:branch.rs", SECOND_RUN);
        assert_refused(&stacked, "file:staged.rs", SECOND_RUN, &id);
        assert_refused(&fixture.outsider, "file:branch.rs", THIRD_RUN, &id);

        // Commits the holder makes after the stack was taken still protect their paths.
        commit(&fixture.holder, "later.rs", "later holder work\n");
        board(fixture.trunk());
        assert_refused(&stacked, "file:later.rs", SECOND_RUN, &id);
        assert_allowed(&stacked, "file:branch.rs", SECOND_RUN);
        claim(&stacked, "file:branch.rs", SECOND_RUN);
    }

    /// The overlap rule permits the work that the stack contains, so it does not judge a later
    /// change of the same file.
    #[test]
    fn a_stacked_worktree_waits_for_a_holder_that_nobody_can_read() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "branch work\n");
        write(&fixture.holder, "staged.rs", "uncommitted holder work\n");
        board(fixture.trunk());
        let stacked = fixture.worktrees.path().join("stacked");
        GIT.add_worktree_without_hooks(fixture.trunk(), &stacked, "stacked", "holder");
        write(&fixture.holder, "branch.rs", "later holder work\n");
        let index = GIT.stdout(&fixture.holder, ["rev-parse", "--git-path", "index"]);
        fs::write(fixture.holder.join(index), "not an index").expect("damage the holder index");

        for (command, scope, status) in [
            ("check", "file:branch.rs", "holder_unread"),
            ("claim", "file:branch.rs", "holder_unread"),
            ("check", "file:staged.rs", "blocked_by_overlap"),
            ("claim", "file:staged.rs", "blocked_by_overlap"),
        ] {
            let answer = json(&berth(&stacked, &[command, scope, "--json"], SECOND_RUN));
            assert_eq!(answer["status"], status, "{command} {scope}: {answer}");
            assert_eq!(answer["blocked_by"], serde_json::json!([id]), "{answer}");
        }
    }

    #[test]
    fn a_clean_claim_that_has_not_written_keeps_running() {
        let fixture = Repository::new();
        let id = claim(fixture.trunk(), "file:tracked.rs", FIRST_RUN);
        board(fixture.trunk());
        let observed = board(fixture.trunk());
        let running = snapshot(&observed, &id);
        assert_eq!(running["merge_extent"]["status"], "empty");
        assert_eq!(running["lifecycle"]["stage"], "active");
        assert_refused(fixture.trunk(), "file:tracked.rs", SECOND_RUN, &id);
    }

    #[test]
    fn a_merged_branch_with_work_left_uncommitted_keeps_its_run() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "branch work\n");
        board(fixture.trunk());
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        write(&fixture.holder, "tracked.rs", "follow-on work\n");
        let observed = board(fixture.trunk());
        let running = snapshot(&observed, &id);
        assert_eq!(running["lifecycle"]["stage"], "active");
        assert_eq!(
            scope_paths(&running["merge_extent"]["scopes"]),
            BTreeSet::from(["tracked.rs".to_owned()])
        );
    }

    #[test]
    fn reconciliation_reobserves_uncommitted_work_after_a_concurrent_widen() {
        let fixture = Repository::with_trunk_requester();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "branch work\n");
        board(fixture.trunk());
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        let directory = fixture.trunk().join(".git/cargo-berth");
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(directory.join("mutation.lock"))
            .expect("mutation lock should open");
        lock.lock().expect("writer should hold the ledger lock");
        let ready = fixture.worktrees.path().join("reconcile-ready");
        let mut child = berth_command(BERTH)
            .args(["board", "--json"])
            .current_dir(fixture.trunk())
            .env("CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH", &ready)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("reconciliation should start");
        while !ready.exists() {
            if child
                .try_wait()
                .expect("child status should be readable")
                .is_some()
            {
                let output = child
                    .wait_with_output()
                    .expect("child output should be readable");
                panic!("reconciliation exited before signaling preparation: {output:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // This writer owns the descriptor. Its new file and widening fact land after the
        // reconciler observed a clean, integrated holder but before it can acquire.
        write(&fixture.holder, "new-uncommitted.rs", "new work\n");
        let events = fixtures::read_journal(fixture.trunk());
        let claim = events
            .iter()
            .find(|event| event["op"] == "claim" && event["reservation_id"] == id)
            .expect("holder claim should exist");
        let generation = events
            .iter()
            .filter_map(|event| event["projection_generation"].as_u64())
            .max()
            .expect("journal generation")
            + 1;
        let event = serde_json::json!({
            "schema_version": claim["schema_version"], "event_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f",
            "actor": claim["actor"], "at": claim["at"], "projection_generation": generation,
            "op": "widen", "reservation_id": id,
            "added_scopes": [{"path": "new-uncommitted.rs", "kind": "file"}],
            "cause": {"kind": "explicit", "reason": "work arrives during reconciliation"},
            "authorization": {"kind": "no_conflict"}, "edit_blocking_status": "blocking",
        });
        let mut journal = fs::OpenOptions::new()
            .append(true)
            .open(directory.join("journal.ndjson"))
            .expect("held writer journal should open");
        serde_json::to_writer(&mut journal, &event).expect("widen should encode");
        journal.write_all(b"\n").expect("widen should append");
        journal.sync_all().expect("widen should be durable");
        lock.unlock().expect("writer should release the lock");
        let output = child
            .wait_with_output()
            .expect("reconciliation should finish");
        fixtures::assert_success(&output);
        let observed = json(&output);
        let reservation = snapshot(&observed, &id);
        assert_eq!(reservation["lifecycle"]["stage"], "active", "{observed}");
        assert_eq!(
            scope_paths(&reservation["merge_extent"]["scopes"]),
            BTreeSet::from(["new-uncommitted.rs".to_owned()])
        );
        assert!(
            !fixtures::read_journal(fixture.trunk())
                .iter()
                .any(|event| event["reservation_id"] == id
                    && matches!(event["op"].as_str(), Some("checkpoint" | "release"))),
            "new uncommitted work must not be checkpointed or released"
        );
    }

    #[test]
    fn a_merged_lane_with_an_uncommitted_configuration_edit_ends_its_run() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "branch work\n");
        assert_eq!(
            snapshot(&board(fixture.trunk()), &id)["merge_extent"]["status"],
            "protected"
        );
        let configuration = fixture.holder.join(".claude/config/berth.toml");
        let edited = fs::read_to_string(&configuration).expect("tracked configuration should read")
            + "# lane-local edit\n";
        fs::write(&configuration, edited).expect("tracked configuration should write");
        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--no-ff", "--no-edit", "holder"],
        );

        let observed = board(fixture.trunk());
        let ended = snapshot(&observed, &id);
        assert_eq!(merge_extent_at_release(ended)["status"], "empty");
        assert_eq!(ended["lifecycle"]["stage"], "released");
        assert_eq!(ended["lifecycle"]["disposition"]["kind"], "integrated");
    }

    #[test]
    fn an_integrated_holder_behind_trunk_does_not_cover_trunk_only_changes() {
        let fixture = Repository::new();
        claim(&fixture.holder, "tree:crates", FIRST_RUN);
        commit(&fixture.holder, "crates/one/lib.rs", "integrated work\n");
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        commit(fixture.trunk(), "crates/two/lib.rs", "later trunk work\n");
        board(fixture.trunk());

        assert_allowed(&fixture.outsider, "file:crates/one/lib.rs", THIRD_RUN);
        assert_allowed(&fixture.outsider, "file:crates/two/lib.rs", THIRD_RUN);
    }

    #[test]
    fn a_diverged_holder_never_covers_changes_made_only_on_trunk() {
        let fixture = Repository::with_trunk_requester();
        let id = claim(&fixture.holder, "tree:crates", FIRST_RUN);
        commit(&fixture.holder, "crates/one/lib.rs", "branch work\n");
        commit(fixture.trunk(), "crates/two/lib.rs", "trunk work\n");
        board(fixture.trunk());

        assert_refused(&fixture.outsider, "file:crates/one/lib.rs", THIRD_RUN, &id);
        assert_allowed(&fixture.outsider, "file:crates/two/lib.rs", THIRD_RUN);
    }

    #[test]
    fn a_change_reverted_on_the_branch_is_outside_the_merge_extent() {
        let fixture = Repository::new();
        claim(&fixture.holder, "file:tracked.rs", FIRST_RUN);
        commit(&fixture.holder, "tracked.rs", "temporary change\n");
        commit(&fixture.holder, "tracked.rs", "base\n");
        board(fixture.trunk());

        assert_allowed(&fixture.outsider, "file:tracked.rs", THIRD_RUN);
    }

    #[test]
    fn a_run_without_commits_covers_staged_unstaged_and_untracked_paths() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:declared.rs", FIRST_RUN);
        write(&fixture.holder, "staged.rs", "staged work\n");
        GIT.run(&fixture.holder, ["add", "staged.rs"]);
        write(&fixture.holder, "tracked.rs", "unstaged work\n");
        write(&fixture.holder, "untracked.rs", "untracked work\n");
        assert_eq!(
            GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]),
            GIT.stdout(fixture.trunk(), ["rev-parse", "HEAD"])
        );
        board(fixture.trunk());

        for path in ["staged.rs", "tracked.rs", "untracked.rs"] {
            assert_refused(&fixture.outsider, &format!("file:{path}"), THIRD_RUN, &id);
        }
    }

    #[test]
    fn ending_a_run_allows_its_checkout_but_still_refuses_another_branch() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:tracked.rs", FIRST_RUN);
        commit(&fixture.holder, "tracked.rs", "unmerged work\n");
        assert_refused(&fixture.holder, "file:tracked.rs", SECOND_RUN, &id);
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        let observed = board(fixture.trunk());
        assert_eq!(snapshot(&observed, &id)["race_extent"]["status"], "ended");
        assert_eq!(
            snapshot(&observed, &id)["merge_extent"]["status"],
            "protected"
        );

        assert_allowed(&fixture.holder, "file:tracked.rs", SECOND_RUN);
        assert_refused(&fixture.outsider, "file:tracked.rs", THIRD_RUN, &id);
    }

    #[test]
    fn repeated_drift_cannot_leave_other_crates_in_the_merge_extent() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "tree:crates/cargo-berth", FIRST_RUN);
        commit(
            &fixture.holder,
            "crates/cargo-berth/src/lib.rs",
            "branch work\n",
        );

        for index in 0..3 {
            let path = format!("crates/cargo-tile/src/transient-{index}.rs");
            write(&fixture.holder, &path, "temporary work\n");
            succeed(&berth(
                &fixture.holder,
                &["drift", "--full", "--reservation", &id, "--json"],
                FIRST_RUN,
            ));
            fs::remove_file(fixture.holder.join(&path))
                .expect("temporary dirty path should remove");
            let observed = board(fixture.trunk());
            assert!(
                scope_paths(&snapshot(&observed, &id)["race_extent"]["scopes"]).contains(&path)
            );
            assert_eq!(
                scope_paths(&snapshot(&observed, &id)["merge_extent"]["scopes"]),
                BTreeSet::from(["crates/cargo-berth/src/lib.rs".to_owned()])
            );
            assert_allowed(&fixture.outsider, &format!("file:{path}"), THIRD_RUN);
        }

        assert_refused(
            &fixture.outsider,
            "file:crates/cargo-berth/src/lib.rs",
            THIRD_RUN,
            &id,
        );
    }

    #[test]
    fn first_touch_widening_does_not_protect_an_unmodified_path_from_other_branches() {
        let fixture = Repository::new();
        let first = berth(
            &fixture.holder,
            &["check", "file:first.rs", "--json"],
            FIRST_RUN,
        );
        succeed(&first);
        let id = json(&first)["reservations"][0]
            .as_str()
            .expect("first touch should name its reservation")
            .to_owned();
        let widened = berth(
            &fixture.holder,
            &["check", "file:second.rs", "--json"],
            FIRST_RUN,
        );
        succeed(&widened);
        assert_eq!(
            json(&widened)["payload"]["data"]["acquisition"]["kind"],
            "widened"
        );
        board(fixture.trunk());

        assert_refused(&fixture.holder, "file:second.rs", SECOND_RUN, &id);
        assert_allowed(&fixture.outsider, "file:second.rs", THIRD_RUN);
    }

    #[test]
    fn a_holder_with_several_reservations_journals_one_record_per_changed_extent() {
        let fixture = Repository::new();
        let ids = ["file:first.rs", "file:second.rs", "file:third.rs"]
            .map(|scope| claim(&fixture.holder, scope, FIRST_RUN));
        board(fixture.trunk());

        for (path, contents) in [
            ("branch.rs", "unmerged work\n"),
            ("later.rs", "more unmerged work\n"),
        ] {
            let before = fixtures::read_journal(fixture.trunk()).len();
            commit(&fixture.holder, path, contents);
            board(fixture.trunk());
            let appended = fixtures::read_journal(fixture.trunk()).split_off(before);
            let observations = appended
                .iter()
                .filter(|event| fixtures::is_merge_extent_observation(event))
                .collect::<Vec<_>>();
            assert_eq!(
                observations.len(),
                1,
                "one holder observation must journal one record: {appended:?}"
            );
            assert_eq!(observations[0]["op"], HOLDER_MERGE_EXTENT_OBSERVED);
            assert_eq!(observations[0]["extent"]["status"], "protected");
            for id in &ids {
                assert!(
                    fixtures::observes_merge_extent_of(observations[0], id),
                    "the record must name {id}: {}",
                    observations[0]
                );
            }
        }
    }

    #[test]
    fn repeated_board_reads_do_not_journal_the_same_extent_again() {
        let fixture = Repository::new();
        claim(&fixture.holder, "file:declared.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "unmerged work\n");
        let first = board(fixture.trunk());
        let journal = fs::read(fixture.trunk().join(JOURNAL)).expect("journal should read");
        assert_eq!(
            fixtures::read_journal(fixture.trunk())
                .iter()
                .filter(|event| fixtures::is_merge_extent_observation(event)
                    && event["extent"]["status"] == "protected")
                .count(),
            1
        );

        for _ in 0..3 {
            let repeated = board(fixture.trunk());
            assert_eq!(
                repeated["payload"]["data"]["journal_position"],
                first["payload"]["data"]["journal_position"]
            );
            assert_eq!(
                fs::read(fixture.trunk().join(JOURNAL)).expect("journal should read"),
                journal
            );
        }
    }

    #[test]
    fn losing_the_holder_keeps_the_last_observed_unmerged_paths_protected() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:declared.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "unmerged work\n");
        board(fixture.trunk());
        fs::rename(
            &fixture.holder,
            fixture.worktrees.path().join("unavailable-holder"),
        )
        .expect("holder checkout should move without updating git metadata");

        let observed = board(fixture.trunk());
        let unavailable = &snapshot(&observed, &id)["merge_extent"];
        assert_eq!(unavailable["status"], "unavailable");
        assert_eq!(unavailable["retained_evidence"]["status"], "protected");
        assert_eq!(
            scope_paths(&unavailable["retained_evidence"]["scopes"]),
            BTreeSet::from(["branch.rs".to_owned()])
        );
        assert_ne!(
            unavailable["failure"]
                .as_str()
                .expect("unavailable extent should explain its failure"),
            ""
        );
        assert_refused(&fixture.outsider, "file:branch.rs", THIRD_RUN, &id);
    }

    #[test]
    fn journal_replay_restores_first_touch_race_protection() {
        let fixture = Repository::new();
        let first = berth(
            &fixture.holder,
            &["check", "file:first.rs", "--json"],
            FIRST_RUN,
        );
        succeed(&first);
        let id = json(&first)["reservations"][0]
            .as_str()
            .expect("first touch should name its reservation")
            .to_owned();
        succeed(&berth(
            &fixture.holder,
            &["check", "file:second.rs", "--json"],
            FIRST_RUN,
        ));
        fs::remove_file(fixture.trunk().join(PROJECTION)).expect("projection should remove");

        assert_refused(&fixture.holder, "file:second.rs", SECOND_RUN, &id);
        assert_allowed(&fixture.outsider, "file:second.rs", THIRD_RUN);
    }

    #[test]
    fn settled_extents_stay_empty_while_a_new_reservation_protects_later_work() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:checkpoint.rs", FIRST_RUN);
        commit(&fixture.holder, "checkpoint.rs", "checkpoint work\n");
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);

        let empty = board(fixture.trunk());
        let reservation = snapshot(&empty, &id);
        assert_eq!(merge_extent_at_release(reservation)["status"], "empty");
        assert_eq!(reservation["edit_blocking_status"], "clear");
        assert_evidence_matches_snapshot(fixture.trunk(), &id, reservation);

        assert_eq!(reservation["lifecycle"]["stage"], "released");
        let settled_id = id;
        let id = claim(&fixture.holder, "file:later.rs", SECOND_RUN);
        // The clean tip is already on main. Start the later edit before the checkpoint.
        write(&fixture.holder, "later.rs", "pending edit\n");
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            SECOND_RUN,
        ));
        commit(&fixture.holder, "later.rs", "later branch work\n");

        // A later phase owns new work; the settled checkpoint remains terminal.
        commit(fixture.trunk(), "trunk.rs", "independent trunk work\n");
        let protected = board(fixture.trunk());
        assert_eq!(
            snapshot(&protected, &settled_id)["lifecycle"]["stage"],
            "released"
        );
        assert_eq!(
            merge_extent_at_release(snapshot(&protected, &settled_id))["status"],
            "empty"
        );
        let reservation = snapshot(&protected, &id);
        assert_eq!(reservation["merge_extent"]["status"], "protected");
        assert_eq!(reservation["edit_blocking_status"], "blocking");
        assert_evidence_matches_snapshot(fixture.trunk(), &id, reservation);
        assert_refused(&fixture.outsider, "file:later.rs", THIRD_RUN, &id);

        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--no-edit", "--no-ff", "holder"],
        );
        let integrated = board(fixture.trunk());
        let reservation = snapshot(&integrated, &id);
        assert_eq!(merge_extent_at_release(reservation)["status"], "empty");
        assert_eq!(reservation["edit_blocking_status"], "clear");
        assert_evidence_matches_snapshot(fixture.trunk(), &id, reservation);
        assert_allowed(&fixture.outsider, "file:later.rs", THIRD_RUN);
    }

    #[test]
    fn historical_checkpoint_only_evidence_stays_unchanged_when_replayed() {
        let (repo, id, checkpoint) = checkpoint_fixture(TRUNK_CHECKPOINT_WITH_LATER_WORK);
        let root = repo.root();
        repo.git_without_hooks(root, &["merge", "--quiet", "--ff-only", &checkpoint]);
        super::edges_templates::append_edge_fixture_event(
            root,
            serde_json::json!({
                "op": "evidence_revalidated",
                "reservation_id": id,
                "status": {
                    "status": "integrated", "trunk_oid": checkpoint,
                    "proof": "protected_tip_ancestor", "witness": {"kind": "evaluated_trunk"},
                },
                "edit_blocking_status": "clear",
            }),
        );
        let historical_journal =
            fs::read_to_string(root.join(JOURNAL)).expect("historical journal should read");

        let replayed = board(root);
        let reservation = snapshot(&replayed, &id);
        assert_eq!(reservation["edit_blocking_status"], "clear");
        assert_eq!(reservation["lifecycle"]["stage"], "released");
        assert_evidence_matches_snapshot(root, &id, reservation);
        let journal = fs::read_to_string(root.join(JOURNAL))
            .expect("historical journal should remain readable");
        assert!(journal.starts_with(&historical_journal));
    }

    #[test]
    fn release_evidence_uses_empty_extent_when_the_checkpoint_is_not_integrated() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:checkpoint.rs", FIRST_RUN);
        commit(&fixture.holder, "checkpoint.rs", "checkpoint work\n");
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        GIT.run(&fixture.holder, ["reset", "--hard", "--quiet", "main"]);
        let empty = board(fixture.trunk());
        let reservation = snapshot(&empty, &id);
        assert_eq!(reservation["merge_extent"]["status"], "empty");
        assert_eq!(
            reservation["integration_evidence"]["status"]["status"],
            "not_integrated"
        );
        assert_eq!(reservation["edit_blocking_status"], "clear");

        let released = berth(&fixture.outsider, &["release", &id, "--json"], THIRD_RUN);
        fixtures::assert_reservation_open(&released);
        assert_eq!(
            json(&released)["payload"]["data"]["status"],
            "evidence_revalidated"
        );
        assert_evidence_matches_snapshot(fixture.trunk(), &id, reservation);
        assert_allowed(&fixture.outsider, "file:checkpoint.rs", THIRD_RUN);
    }

    #[test]
    fn outstanding_release_stays_clear_with_retained_empty_extent_and_unreadable_trunk() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:checkpoint.rs", FIRST_RUN);
        commit(&fixture.holder, "checkpoint.rs", "checkpoint work\n");
        let checkpointed = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&checkpointed);
        assert_eq!(json(&checkpointed)["status"], "outstanding");
        GIT.run(&fixture.holder, ["reset", "--hard", "--quiet", "main"]);
        let observed = board(fixture.trunk());
        let reservation = snapshot(&observed, &id);
        assert_eq!(reservation["merge_extent"]["status"], "empty");
        assert_eq!(
            reservation["integration_evidence"]["status"]["status"],
            "not_integrated"
        );

        let evidence = release_outstanding_with_unreadable_trunk(&fixture, &id, reservation);
        assert_eq!(evidence["edit_blocking_status"], "clear");
        let checked = berth(
            &fixture.outsider,
            &["check", "file:checkpoint.rs", "--json"],
            THIRD_RUN,
        );
        succeed(&checked);
        let checked = json(&checked);
        assert_eq!(checked["status"], evidence["edit_blocking_status"]);
        assert_eq!(checked["blocked_by"], serde_json::json!([]));
    }

    #[test]
    fn outstanding_release_stays_blocking_with_retained_protection_and_unreadable_trunk() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:declared.rs", FIRST_RUN);
        commit(&fixture.holder, "checkpoint.rs", "checkpoint work\n");
        let checkpointed = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&checkpointed);
        assert_eq!(json(&checkpointed)["status"], "outstanding");
        let observed = board(fixture.trunk());
        let reservation = snapshot(&observed, &id);
        assert_eq!(reservation["merge_extent"]["status"], "protected");
        assert_eq!(
            scope_paths(&reservation["merge_extent"]["scopes"]),
            BTreeSet::from(["checkpoint.rs".to_owned()])
        );

        let evidence = release_outstanding_with_unreadable_trunk(&fixture, &id, reservation);
        assert_eq!(evidence["edit_blocking_status"], "blocking");
        let checked = berth(
            &fixture.outsider,
            &["check", "file:checkpoint.rs", "--json"],
            THIRD_RUN,
        );
        assert_eq!(checked.status.code(), Some(1), "{}", json(&checked));
        assert_eq!(
            evidence["edit_blocking_status"] == "blocking",
            !checked.status.success()
        );
        let checked = json(&checked);
        assert_eq!(checked["status"], "blocked_by_overlap");
        assert_eq!(checked["blocked_by"], serde_json::json!([id]));
        assert_allowed(&fixture.outsider, "file:declared.rs", THIRD_RUN);
    }

    #[test]
    fn a_clean_live_claim_keeps_its_session_mapping_until_the_run_ends() {
        let fixture = Repository::with_trunk_requester();
        let session = "live-empty-merge-extent";
        let claimed = berth_command(BERTH)
            .args(["claim", "file:tracked.rs", "--run", FIRST_RUN, "--json"])
            .current_dir(&fixture.holder)
            .env("CARGO_BERTH_SESSION_ID", session)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove("CARGO_BERTH_BYPASS")
            .output()
            .expect("session claim should run");
        succeed(&claimed);
        let id = json(&claimed)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("session claim should name its reservation")
            .to_owned();
        assert_refused(&fixture.holder, "file:tracked.rs", SECOND_RUN, &id);
        // The outsider's admitted edit check reconciles the clean holder before
        // the mapping is read; a holder occupancy refusal alone never reaches it.
        assert_allowed(&fixture.outsider, "file:tracked.rs", THIRD_RUN);
        let mapping_path = fixture
            .trunk()
            .join(".git/cargo-berth/session-identities.json");
        let mappings: Value =
            serde_json::from_slice(&fs::read(&mapping_path).expect("session mappings should read"))
                .expect("session mappings should be JSON");
        assert_eq!(mappings["identities"][session]["reservation_id"], id);

        let release = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        let answer = assert_release_answer(&release, 0, "ended_now");
        assert_eq!(answer["status"], "integrated");
        let retired: Value =
            serde_json::from_slice(&fs::read(mapping_path).expect("retired mappings should read"))
                .expect("retired mappings should be JSON");
        assert!(
            retired["identities"].get(session).is_none(),
            "ended empty claim should retire its mapping: {retired}"
        );
    }

    #[test]
    fn a_refused_drift_widen_remains_visible_to_the_next_cheap_comparison() {
        let fixture = Repository::new();
        let subject = claim(&fixture.holder, "file:own.rs", FIRST_RUN);
        let clean = berth(
            &fixture.holder,
            &["drift", "--full", "--reservation", &subject, "--json"],
            FIRST_RUN,
        );
        succeed(&clean);
        let fingerprint = fs::read_dir(fixture.trunk().join(".git/cargo-berth"))
            .expect("ledger directory should read")
            .map(|entry| entry.expect("ledger entry should read").path())
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("drift-fingerprint-"))
            })
            .expect("full clean drift should publish a fingerprint");
        let published: Value = serde_json::from_slice(
            &fs::read(&fingerprint).expect("published fingerprint should read"),
        )
        .expect("published fingerprint should be JSON");
        assert_eq!(
            published,
            serde_json::json!({"tracked_paths": [], "untracked_paths": []})
        );
        let cached = berth(
            &fixture.holder,
            &["drift", "--reservation", &subject, "--json"],
            FIRST_RUN,
        );
        succeed(&cached);
        assert_eq!(
            json(&cached)["payload"]["data"]["comparison"],
            "cheap_delta"
        );
        assert_eq!(
            json(&cached)["payload"]["data"]["results"][0]["status"],
            "unchanged"
        );
        let foreign = claim(&fixture.outsider, "file:contested.rs", THIRD_RUN);
        write(
            &fixture.outsider,
            "contested.rs",
            "foreign uncommitted work\n",
        );
        board(fixture.trunk());
        commit(&fixture.holder, "contested.rs", "incursion\n");
        assert_eq!(GIT.stdout(&fixture.holder, ["status", "--porcelain"]), "");

        for arguments in [
            vec!["drift", "--full", "--reservation", &subject, "--json"],
            vec!["drift", "--reservation", &subject, "--json"],
        ] {
            let refused = berth(&fixture.holder, &arguments, FIRST_RUN);
            let envelope = json(&refused);
            assert_eq!(
                refused.status.code(),
                Some(1),
                "a refused widen must remain visible: {envelope}"
            );
            assert_eq!(envelope["status"], "incursion");
            assert_eq!(envelope["blocked_by"], serde_json::json!([foreign]));
            assert!(envelope.to_string().contains("contested.rs"));
            assert!(
                !fingerprint.exists(),
                "a refused widening must invalidate the cache"
            );
        }
        let widened_contested_path = fixtures::read_journal(fixture.trunk()).iter().any(|event| {
            event["op"] == "widen"
                && event["reservation_id"] == subject
                && event["added_scopes"].to_string().contains("contested.rs")
        });
        assert!(
            !widened_contested_path,
            "a refused drift must not widen the race extent"
        );
    }

    #[test]
    fn a_failed_first_derivation_keeps_the_initial_declaration_protected() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:declared.rs", FIRST_RUN);
        assert!(
            !fixtures::read_journal(fixture.trunk())
                .iter()
                .any(|event| fixtures::observes_merge_extent_of(event, &id)),
            "the fixture must fail before its first derived answer"
        );
        fs::rename(
            &fixture.holder,
            fixture.worktrees.path().join("unavailable-holder"),
        )
        .expect("holder should become unavailable");

        let observed = board(fixture.trunk());
        let extent = &snapshot(&observed, &id)["merge_extent"];
        assert_eq!(extent["status"], "unavailable");
        assert_eq!(extent["retained_evidence"]["status"], "not_derived");
        assert_eq!(
            scope_paths(&extent["retained_evidence"]["protection"]),
            BTreeSet::from(["declared.rs".to_owned()])
        );
        assert_refused(&fixture.outsider, "file:declared.rs", THIRD_RUN, &id);
    }

    #[test]
    fn a_legacy_journal_without_derived_evidence_replays_to_initial_protection() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:declared.rs", FIRST_RUN);
        let mut legacy_claim = fixtures::read_journal(fixture.trunk())
            .into_iter()
            .find(|event| event["op"] == "claim")
            .expect("fixture should record a claim");
        legacy_claim["projection_generation"] = serde_json::json!(1);
        fs::write(fixture.trunk().join(JOURNAL), format!("{legacy_claim}\n"))
            .expect("legacy journal should write");
        fs::remove_file(fixture.trunk().join(PROJECTION)).expect("legacy projection should remove");
        fs::rename(
            &fixture.holder,
            fixture.worktrees.path().join("unavailable-holder"),
        )
        .expect("legacy holder should become unavailable");

        let observed = board(fixture.trunk());
        let extent = &snapshot(&observed, &id)["merge_extent"];
        assert_eq!(extent["status"], "unavailable");
        assert_eq!(extent["retained_evidence"]["status"], "not_derived");
        assert_refused(&fixture.outsider, "file:declared.rs", THIRD_RUN, &id);
    }

    #[test]
    fn drift_widening_changes_only_the_race_extent_when_the_dirty_surface_is_unchanged() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:declared.rs", FIRST_RUN);
        write(&fixture.holder, "first-touched.rs", "dirty work\n");
        let before = board(fixture.trunk());
        let before_extent = snapshot(&before, &id)["merge_extent"].clone();
        let widened = berth(
            &fixture.holder,
            &["drift", "--full", "--reservation", &id, "--json"],
            FIRST_RUN,
        );
        succeed(&widened);
        assert_eq!(json(&widened)["status"], "widened");
        let after = board(fixture.trunk());

        assert_eq!(snapshot(&after, &id)["merge_extent"], before_extent);
        assert!(
            scope_paths(&snapshot(&after, &id)["race_extent"]["scopes"])
                .contains("first-touched.rs")
        );
        assert_eq!(
            fixtures::read_journal(fixture.trunk())
                .iter()
                .filter(|event| fixtures::observes_merge_extent_of(event, &id))
                .count(),
            1
        );
    }

    #[test]
    fn repairing_projection_replays_race_widening_without_observing_git_state() {
        let fixture = Repository::new();
        succeed(&berth(
            &fixture.holder,
            &["check", "file:first.rs", "--json"],
            FIRST_RUN,
        ));
        succeed(&berth(
            &fixture.holder,
            &["check", "file:second.rs", "--json"],
            FIRST_RUN,
        ));
        let original = fs::read(fixture.trunk().join(PROJECTION)).expect("projection should read");
        let journal = fs::read(fixture.trunk().join(JOURNAL)).expect("journal should read");
        fs::remove_file(fixture.trunk().join(PROJECTION)).expect("projection should remove");
        // The `PATH` of this test has only the wrapper, so no other program is available.
        let (wrapper, _) = super::git_wrapper(
            "#!/bin/sh\ncase \"$*\" in *rev-parse*) exec \"$CARGO_BERTH_TEST_REAL_GIT\" \"$@\" ;; esac\nprintf '%s\\n' \"$*\" >> \"$CARGO_BERTH_TEST_UNEXPECTED_GIT\"\nexit 97\n",
        );
        let trace = wrapper.path().join("unexpected-git");
        let repaired = berth_command(BERTH)
            .args(["init", "--repair-projection", "--json"])
            .current_dir(fixture.trunk())
            .env("PATH", wrapper.path())
            .env("CARGO_BERTH_TEST_UNEXPECTED_GIT", &trace)
            .env("CARGO_BERTH_TEST_REAL_GIT", real_git())
            .env_remove("CARGO_BERTH_RUN")
            .env_remove("CARGO_BERTH_SESSION_ID")
            .env_remove("CARGO_BERTH_BYPASS")
            .output()
            .expect("projection repair should run");

        succeed(&repaired);
        assert!(
            !trace.exists(),
            "journal-only repair must not rederive git state"
        );
        assert_eq!(
            fs::read(fixture.trunk().join(PROJECTION)).expect("rebuilt projection should read"),
            original
        );
        assert_eq!(
            fs::read(fixture.trunk().join(JOURNAL)).expect("replayed journal should read"),
            journal
        );
        let observed = board(fixture.trunk());
        let id = fixtures::read_journal(fixture.trunk())
            .into_iter()
            .find(|event| event["op"] == "claim")
            .expect("replayed claim should exist")["reservation_id"]
            .as_str()
            .expect("claim should name id")
            .to_owned();
        assert_eq!(
            scope_paths(&snapshot(&observed, &id)["race_extent"]["scopes"]),
            BTreeSet::from(["first.rs".to_owned(), "second.rs".to_owned()])
        );
    }

    #[test]
    fn an_empty_merge_extent_preserves_the_ref_an_unfinished_successor_depends_on() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:tracked.rs", FIRST_RUN);
        commit(&fixture.holder, "tracked.rs", "predecessor work\n");
        let tip = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        claim_after(
            &fixture.outsider,
            "file:tracked.rs",
            THIRD_RUN,
            &id,
            "successor edits the same source",
        );
        assert_allowed(&fixture.outsider, "file:tracked.rs", THIRD_RUN);
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        let observed = board(fixture.trunk());

        assert_eq!(
            merge_extent_at_release(snapshot(&observed, &id))["status"],
            "empty"
        );
        assert_eq!(
            GIT.stdout(
                fixture.trunk(),
                ["rev-parse", &format!("refs/cargo-berth/reservations/{id}")]
            ),
            tip
        );
    }

    #[test]
    fn an_incursion_gets_a_durable_disposition_when_its_subject_merge_extent_empties() {
        let fixture = Repository::new();
        let subject = claim(&fixture.holder, "file:own.rs", FIRST_RUN);
        claim(&fixture.outsider, "file:contested.rs", THIRD_RUN);
        write(&fixture.outsider, "contested.rs", "foreign work\n");
        write(&fixture.holder, "contested.rs", "incursion\n");
        let refused = berth(
            &fixture.holder,
            &["drift", "--full", "--reservation", &subject, "--json"],
            FIRST_RUN,
        );
        assert_eq!(json(&refused)["status"], "incursion");
        let incident = fixtures::read_journal(fixture.trunk())
            .into_iter()
            .find(|event| event["op"] == "incursion")
            .expect("incursion should be durable")["incident_id"]
            .as_str()
            .expect("incursion should name incident")
            .to_owned();
        commit(&fixture.holder, "contested.rs", "incursion\n");
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        let observed = board(fixture.trunk());

        assert_eq!(
            merge_extent_at_release(snapshot(&observed, &subject))["status"],
            "empty"
        );
        assert!(
        fixtures::read_journal(fixture.trunk())
            .iter()
            .any(|event| event["op"] == "resolve_incursion" && event["incident_id"] == incident),
        "the original incident must receive a separate durable disposition"
    );
        assert!(
            !observed["payload"]["data"]["outstanding_incursions"]
                .to_string()
                .contains(&incident)
        );
    }

    #[test]
    fn an_edit_check_refreshes_an_empty_foreign_extent_before_allowing_the_path() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:declared.rs", FIRST_RUN);
        let empty = board(fixture.trunk());
        assert_eq!(snapshot(&empty, &id)["merge_extent"]["status"], "empty");
        write(
            &fixture.holder,
            "fresh.rs",
            "uncommitted work after the board read\n",
        );

        assert_refused(&fixture.outsider, "file:fresh.rs", THIRD_RUN, &id);
        fs::remove_file(fixture.holder.join("fresh.rs")).expect("restored path should remove");
        assert_allowed(&fixture.outsider, "file:fresh.rs", THIRD_RUN);
    }

    #[test]
    fn reservations_sharing_a_checkout_share_derivation_and_reuse_its_unchanged_key() {
        let fixture = Repository::new();
        for path in ["first.rs", "second.rs", "third.rs"] {
            claim(&fixture.holder, &format!("file:{path}"), FIRST_RUN);
        }
        // A commit moves the holder's HEAD off trunk, so its derivation needs the merge query.
        commit(&fixture.holder, "first.rs", "committed branch work\n");
        write(&fixture.holder, "tracked.rs", "dirty branch work\n");
        let (wrapper, path) = super::git_wrapper(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$CARGO_BERTH_TEST_GIT_TRACE\"\nexec \"$CARGO_BERTH_TEST_REAL_GIT\" \"$@\"\n",
        );
        let trace = wrapper.path().join("git-trace");

        for expected_merge_queries in [1, 0] {
            fs::write(&trace, "").expect("trace should reset");
            let output = berth_command(BERTH)
                .args(["board", "--json"])
                .current_dir(fixture.trunk())
                .env("PATH", &path)
                .env("CARGO_BERTH_TEST_GIT_TRACE", &trace)
                .env("CARGO_BERTH_TEST_REAL_GIT", real_git())
                .env_remove("CARGO_BERTH_RUN")
                .env_remove("CARGO_BERTH_SESSION_ID")
                .env_remove("CARGO_BERTH_BYPASS")
                .output()
                .expect("traced board should run");
            succeed(&output);
            let queries = fs::read_to_string(&trace).expect("git trace should read");
            assert_eq!(
                queries
                    .lines()
                    .filter(|line| line.split_whitespace().any(|arg| arg == "status"))
                    .count(),
                0,
                "dirty observations need no status subprocess: {queries}"
            );
            assert_eq!(
                queries
                    .lines()
                    .filter(|line| line.contains("merge-tree") && line.contains("--name-only"))
                    .count(),
                expected_merge_queries,
                "only changed keys repeat the merge query: {queries}; {}",
                json(&output)
            );
        }
    }

    #[test]
    fn a_retired_session_can_edit_its_predecessors_checkout_before_first_touch() {
        let fixture = Repository::new();
        let session = "retired-predecessor-session";
        let claimed = berth_command(BERTH)
            .args(["claim", "file:branch.rs", "--run", FIRST_RUN, "--json"])
            .current_dir(&fixture.holder)
            .env("CARGO_BERTH_SESSION_ID", session)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove("CARGO_BERTH_BYPASS")
            .output()
            .expect("mapped predecessor claim should run");
        succeed(&claimed);
        let id = json(&claimed)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("predecessor claim should name its reservation")
            .to_owned();
        let mapping_path = fixture.trunk().join(SESSION_MAPPING_PATH);
        let live_mapping: Value =
            serde_json::from_slice(&fs::read(&mapping_path).expect("live mapping should read"))
                .expect("live mapping should be JSON");
        assert_eq!(live_mapping["identities"][session]["reservation_id"], id);
        commit(&fixture.holder, "branch.rs", "predecessor work\n");
        let released = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&released);
        assert_eq!(json(&released)["status"], "outstanding");
        let retired_mapping: Value =
            serde_json::from_slice(&fs::read(&mapping_path).expect("retired mappings should read"))
                .expect("retired mappings should be JSON");
        assert!(retired_mapping["identities"].get(session).is_none());

        let checked = berth_command(BERTH)
            .args(["check", "file:branch.rs", "--json"])
            .current_dir(&fixture.holder)
            .env("CARGO_BERTH_SESSION_ID", session)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove("CARGO_BERTH_BYPASS")
            .output()
            .expect("unidentified edit check should run");
        succeed(&checked);
        assert_eq!(json(&checked)["status"], "clear");
        assert_refused(&fixture.outsider, "file:branch.rs", THIRD_RUN, &id);
    }

    #[test]
    fn hook_git_environment_cannot_change_another_checkouts_merge_extent() {
        let fixture = Repository::new();
        let holder = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        let outsider = claim(&fixture.outsider, "file:outsider.rs", THIRD_RUN);
        commit(&fixture.holder, "branch.rs", "holder branch work\n");
        write(&fixture.holder, "staged.rs", "holder index work\n");
        GIT.run(&fixture.holder, ["add", "staged.rs"]);
        let clean = board(&fixture.outsider);
        assert_eq!(
            snapshot(&clean, &outsider)["merge_extent"]["status"],
            "empty"
        );
        assert_eq!(
            scope_paths(&snapshot(&clean, &holder)["merge_extent"]["scopes"]),
            BTreeSet::from(["branch.rs".to_owned(), "staged.rs".to_owned()])
        );
        let git_directory = GIT.stdout(&fixture.holder, ["rev-parse", "--absolute-git-dir"]);
        let contaminated = berth_command(BERTH)
            .args(["board", "--json"])
            .current_dir(&fixture.outsider)
            .env("GIT_DIR", &git_directory)
            .env("GIT_WORK_TREE", &fixture.holder)
            .env("GIT_INDEX_FILE", Path::new(&git_directory).join("index"))
            .env("GIT_COMMON_DIR", fixture.trunk().join(".git"))
            .env("GIT_PREFIX", "hook-prefix/")
            .env_remove("CARGO_BERTH_RUN")
            .env_remove("CARGO_BERTH_SESSION_ID")
            .env_remove("CARGO_BERTH_BYPASS")
            .output()
            .expect("board should run with inherited hook variables");
        succeed(&contaminated);
        let contaminated = json(&contaminated);
        for id in [&holder, &outsider] {
            assert_eq!(
                snapshot(&contaminated, id)["merge_extent"],
                snapshot(&clean, id)["merge_extent"],
                "hook repository variables must not change checkout observations"
            );
        }
        assert_eq!(
            contaminated["payload"]["data"]["alerts"]["entries"],
            serde_json::json!([])
        );
    }

    #[test]
    fn two_outstanding_reservations_have_one_answerable_foreign_merge_conflict() {
        let (repo, oldest, _) = checkpoint_fixture(TWO_OUTSTANDING_IN_ONE_CHECKOUT);
        let outsider = repo.recorded_lane("conflict-requester");
        let refused = berth(
            &outsider,
            &["claim", "file:second.rs", "--run", THIRD_RUN, "--json"],
            THIRD_RUN,
        );
        assert_eq!(refused.status.code(), Some(1));
        let refused = json(&refused);
        let conflicts = refused["payload"]["data"]["conflicts"]
            .as_array()
            .expect("refused claim should list its conflicts");
        assert_eq!(
            conflicts.len(),
            1,
            "one checkout has one merge conflict: {refused}"
        );
        assert_eq!(conflicts[0]["reservation_id"], oldest);

        let arguments = [
            "claim",
            "file:second.rs",
            "--run",
            THIRD_RUN,
            "--override",
            &oldest,
            "--overlap-why",
            "reviewed shared branch work",
            "--json",
        ];
        let applied = berth(&outsider, &arguments, THIRD_RUN);
        succeed(&applied);
        assert_allowed(&outsider, "file:second.rs", THIRD_RUN);
        write(&outsider, "second.rs", "answered edit\n");
        let drift = berth(&outsider, &["drift", "--full", "--json"], THIRD_RUN);
        succeed(&drift);
        assert_eq!(json(&drift)["blocked_by"], serde_json::json!([]));
    }

    #[test]
    fn divergent_unavailable_holders_have_one_answerable_foreign_merge_conflict() {
        let fixture = Repository::new();
        let [oldest, _newer] = fixture.retain_divergent_protection();
        let arguments = ["claim", "file:b.rs", "--run", THIRD_RUN, "--json"];
        let refused = berth(&fixture.outsider, &arguments, THIRD_RUN);
        assert_eq!(refused.status.code(), Some(1), "{}", json(&refused));
        let refused = json(&refused);
        let conflicts = refused["payload"]["data"]["conflicts"]
            .as_array()
            .expect("refused claim should list its conflicts");
        assert_eq!(conflicts.len(), 1, "{refused}");
        assert_eq!(conflicts[0]["reservation_id"], oldest);
        // The digest of `file:a.rs` and `file:b.rs`: the revision spans both holders.
        assert_eq!(
            conflicts[0]["overlap_scope_revision"],
            "a3e94d2809d7a7b4f44929e3300a880dd6340ad628edec2087503ab4903bd718"
        );
        assert_eq!(
            scope_paths(&conflicts[0]["overlapping_scopes"]),
            BTreeSet::from(["b.rs".to_owned()])
        );

        let arguments = [
            "claim",
            "file:b.rs",
            "--run",
            THIRD_RUN,
            "--override",
            &oldest,
            "--overlap-why",
            "reviewed retained branch protection",
            "--json",
        ];
        fs::remove_file(fixture.trunk().join(PROJECTION))
            .expect("journal replay should reconstruct the same union and representative");
        succeed(&berth(&fixture.outsider, &arguments, THIRD_RUN));
        assert_allowed(&fixture.outsider, "file:b.rs", THIRD_RUN);
        write(&fixture.outsider, "b.rs", "answered edit\n");
        let drift = berth(&fixture.outsider, &["drift", "--full", "--json"], THIRD_RUN);
        succeed(&drift);
        assert_eq!(json(&drift)["blocked_by"], serde_json::json!([]));
    }

    #[test]
    fn younger_unavailable_holders_answer_authorizes_only_its_scope_after_replay() {
        let fixture = Repository::new();
        let outsider = claim(&fixture.outsider, "file:b.rs", THIRD_RUN);
        commit(&fixture.outsider, "b.rs", "outsider branch work\n");
        let oldest = claim(&fixture.holder, "file:a.rs", FIRST_RUN);
        commit(&fixture.holder, "a.rs", "holder branch work\n");
        let observed = board(fixture.trunk());
        for (id, path) in [(&outsider, "b.rs"), (&oldest, "a.rs")] {
            let extent = &snapshot(&observed, id)["merge_extent"];
            assert_eq!(extent["status"], "protected");
            assert_eq!(
                scope_paths(&extent["scopes"]),
                BTreeSet::from([path.to_owned()])
            );
        }

        let refused = berth(
            &fixture.holder,
            &["claim", "file:b.rs", "--run", FIRST_RUN, "--json"],
            FIRST_RUN,
        );
        assert_eq!(refused.status.code(), Some(1), "{}", json(&refused));
        let refused = json(&refused);
        let conflicts = refused["payload"]["data"]["conflicts"]
            .as_array()
            .expect("refused claim should list its conflicts");
        assert_eq!(conflicts.len(), 1, "{refused}");
        assert_eq!(conflicts[0]["reservation_id"], outsider);

        let arguments = [
            "claim",
            "file:b.rs",
            "--run",
            FIRST_RUN,
            "--override",
            &outsider,
            "--overlap-why",
            "reviewed shared b.rs work",
            "--json",
        ];
        let applied = berth(&fixture.holder, &arguments, FIRST_RUN);
        succeed(&applied);
        let applied = json(&applied);
        let newer = applied["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("accepted override should return the younger holder id");
        assert!(
            !fixtures::read_journal(fixture.trunk())
                .iter()
                .any(|event| fixtures::observes_merge_extent_of(event, newer)),
            "the second holder must become unavailable before its first derivation"
        );
        fs::rename(
            &fixture.holder,
            fixture.worktrees.path().join("unavailable-holder"),
        )
        .expect("holder checkout should move without updating git metadata");

        let observed = board(fixture.trunk());
        let retained = &snapshot(&observed, &oldest)["merge_extent"];
        assert_eq!(retained["status"], "unavailable");
        assert_eq!(retained["retained_evidence"]["status"], "protected");
        assert_eq!(
            scope_paths(&retained["retained_evidence"]["scopes"]),
            BTreeSet::from(["a.rs".to_owned()])
        );
        let declared = &snapshot(&observed, newer)["merge_extent"];
        assert_eq!(declared["status"], "unavailable");
        assert_eq!(declared["retained_evidence"]["status"], "not_derived");
        assert_eq!(
            scope_paths(&declared["retained_evidence"]["protection"]),
            BTreeSet::from(["b.rs".to_owned()])
        );

        assert_allowed(&fixture.outsider, "file:b.rs", THIRD_RUN);
        let drift = berth(&fixture.outsider, &["drift", "--full", "--json"], THIRD_RUN);
        succeed(&drift);
        assert_eq!(json(&drift)["blocked_by"], serde_json::json!([]));
        let refused = berth(
            &fixture.outsider,
            &["check", "file:a.rs", "--json"],
            THIRD_RUN,
        );
        assert_eq!(refused.status.code(), Some(1), "{}", json(&refused));
        assert_eq!(json(&refused)["blocked_by"], serde_json::json!([oldest]));
        fs::remove_file(fixture.trunk().join(PROJECTION))
            .expect("journal replay should reconstruct contributor answer coverage");
        assert_allowed(&fixture.outsider, "file:b.rs", THIRD_RUN);
    }

    #[test]
    fn recovering_divergent_holders_clears_paths_outside_the_derived_merge_extent() {
        let fixture = Repository::new();
        let [oldest, newer] = fixture.retain_divergent_protection();
        assert_refused(&fixture.outsider, "file:b.rs", THIRD_RUN, &oldest);
        fs::rename(
            fixture.worktrees.path().join("unavailable-holder"),
            &fixture.holder,
        )
        .expect("holder checkout should return to its recorded path");

        let observed = board(fixture.trunk());
        let extent = &snapshot(&observed, &oldest)["merge_extent"];
        assert_eq!(extent["status"], "protected");
        assert_eq!(
            scope_paths(&extent["scopes"]),
            BTreeSet::from(["a.rs".to_owned()])
        );
        assert_eq!(
            snapshot(&observed, &newer)["merge_extent"]["status"],
            "empty"
        );
        assert_refused(&fixture.outsider, "file:a.rs", THIRD_RUN, &oldest);
        claim(&fixture.outsider, "file:b.rs", THIRD_RUN);
        assert_allowed(&fixture.outsider, "file:b.rs", THIRD_RUN);
    }

    #[test]
    fn a_local_merge_waits_for_the_pushed_integration_target() {
        let fixture = Repository::with_trunk_requester();
        let _origin = push_to_new_origin(fixture.trunk());
        let id = claim(&fixture.holder, "file:pushed.rs", FIRST_RUN);
        commit(&fixture.holder, "pushed.rs", "work waiting for push\n");
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--no-ff", "-m", "local merge", "holder"],
        );

        let local = board(fixture.trunk());
        assert_eq!(
            snapshot(&local, &id)["lifecycle"]["stage"],
            "outstanding",
            "{local}"
        );
        GIT.run(fixture.trunk(), ["push", "--quiet", "origin", "main"]);
        let pushed = board(fixture.trunk());
        assert_eq!(
            snapshot(&pushed, &id)["lifecycle"]["stage"],
            "released",
            "{pushed}"
        );
        assert_eq!(
            snapshot(&pushed, &id)["lifecycle"]["disposition"]["kind"],
            "integrated"
        );
    }

    #[test]
    fn rolling_back_an_unpushed_merge_loses_no_integration_evidence() {
        let fixture = Repository::with_trunk_requester();
        let _origin = push_to_new_origin(fixture.trunk());
        let before = GIT.stdout(fixture.trunk(), ["rev-parse", "HEAD"]);
        let id = claim(&fixture.holder, "file:rollback.rs", FIRST_RUN);
        commit(&fixture.holder, "rollback.rs", "work waiting for push\n");
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--no-ff", "-m", "local merge", "holder"],
        );
        board(fixture.trunk());
        GIT.run(fixture.trunk(), ["reset", "--quiet", "--hard", &before]);
        let rolled_back = board(fixture.trunk());
        assert_eq!(
            snapshot(&rolled_back, &id)["lifecycle"]["stage"],
            "outstanding",
            "{rolled_back}"
        );
        assert_eq!(
            snapshot(&rolled_back, &id)["integration_evidence"]["status"]["status"],
            "not_integrated"
        );
        assert!(
            !fixtures::read_journal(fixture.trunk())
                .iter()
                .any(|event| event["op"] == "release" && event["reservation_id"] == id)
        );
        assert!(
            !rolled_back
                .to_string()
                .contains("lost_integration_evidence"),
            "{rolled_back}"
        );
    }

    #[test]
    fn checkpoint_after_an_unpushed_merge_uses_the_pushed_tip() {
        let fixture = Repository::with_trunk_requester();
        let _origin = push_to_new_origin(fixture.trunk());
        let pushed_tip = GIT.stdout(fixture.trunk(), ["rev-parse", "origin/main"]);
        let id = claim(&fixture.holder, "file:checkpoint.rs", FIRST_RUN);
        commit(&fixture.holder, "checkpoint.rs", "not pushed\n");
        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--no-ff", "-m", "local merge", "holder"],
        );
        let local = board(fixture.trunk());
        assert_eq!(
            snapshot(&local, &id)["lifecycle"]["stage"],
            "active",
            "{local}"
        );
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        let checkpoint = fixtures::read_journal(fixture.trunk())
            .into_iter()
            .find(|event| event["op"] == "checkpoint" && event["reservation_id"] == id)
            .expect("checkpoint event");
        assert_eq!(checkpoint["trunk_snapshot"], pushed_tip);
        GIT.run(fixture.trunk(), ["reset", "--quiet", "--hard", &pushed_tip]);
        let rolled_back = board(fixture.trunk());
        assert_eq!(
            snapshot(&rolled_back, &id)["integration_evidence"]["status"]["status"],
            "not_integrated",
            "{rolled_back}"
        );
    }

    /// Push `main` to a new bare `origin` and set it as the upstream.
    fn push_to_new_origin(trunk: &Path) -> TempDir {
        let origin = new_origin(trunk);
        GIT.run(
            trunk,
            ["push", "--quiet", "--set-upstream", "origin", "main"],
        );
        origin
    }

    fn new_origin(trunk: &Path) -> TempDir {
        let origin = tempdir().expect("origin directory");
        GIT.run(origin.path(), ["init", "--quiet", "--bare"]);
        let path = origin.path().to_str().expect("origin path");
        GIT.run(trunk, ["remote", "add", "origin", path]);
        origin
    }

    /// A checkpoint that `origin/main` contains on this machine.
    struct PushedMerge {
        fixture: Repository,
        origin:  TempDir,
        id:      String,
        before:  String,
    }

    impl PushedMerge {
        fn new() -> Self {
            let fixture = Repository::with_trunk_requester();
            let origin = push_to_new_origin(fixture.trunk());
            let before = GIT.stdout(fixture.trunk(), ["rev-parse", "HEAD"]);
            let id = claim(&fixture.holder, "file:pushed.rs", FIRST_RUN);
            commit(&fixture.holder, "pushed.rs", "pushed work\n");
            fixtures::assert_reservation_open(&berth(
                &fixture.holder,
                &["release", &id, "--json"],
                FIRST_RUN,
            ));
            GIT.run(
                fixture.trunk(),
                ["merge", "--quiet", "--no-ff", "-m", "merge", "holder"],
            );
            GIT.run(fixture.trunk(), ["push", "--quiet", "origin", "main"]);
            Self {
                fixture,
                origin,
                id,
                before,
            }
        }

        /// Move the remote branch without an update of the local tracking ref.
        fn move_remote(&self, commit: &str) {
            GIT.run(
                self.origin.path(),
                ["update-ref", "refs/heads/main", commit],
            );
        }

        fn set_remote_url(&self, url: &str) {
            GIT.run(self.fixture.trunk(), ["remote", "set-url", "origin", url]);
        }

        fn measured_board(&self, result: &str, target: &str) -> Value {
            let root = self.fixture.trunk();
            let output = measured_call(root, &["board", "--json"], THIRD_RUN);
            succeed(&output);
            #[cfg(debug_assertions)]
            {
                let record = super::slow_record(root);
                assert_eq!(
                    record["remote_reads"],
                    serde_json::json!([{"result": result, "target": target}])
                );
                let expected: &[&str] = if result == "Updated" {
                    &["First", "RemoteRead"]
                } else {
                    &["First"]
                };
                crate::support::assert_passes(&record, expected);
            }
            #[cfg(not(debug_assertions))]
            let _ = (result, target);
            json(&output)
        }

        fn tracked_commit(&self) -> String {
            GIT.stdout(self.fixture.trunk(), ["rev-parse", "origin/main"])
        }

        #[track_caller]
        fn assert_stage(&self, observed: &Value, stage: &str) {
            assert_eq!(
                snapshot(observed, &self.id)["lifecycle"]["stage"],
                stage,
                "{observed}"
            );
        }

        fn is_released(&self) -> bool {
            fixtures::read_journal(self.fixture.trunk())
                .iter()
                .any(|event| event["op"] == "release" && event["reservation_id"] == self.id)
        }
    }

    #[track_caller]
    fn assert_message_line(envelope: &Value, line: &str) {
        let message = envelope["message"].as_str().expect("a message");
        assert!(message.contains(line), "{message}");
        assert!(envelope["presentation"].to_string().contains(line));
    }

    #[test]
    fn a_merge_that_the_remote_lost_keeps_its_reservation_open() {
        let merged = PushedMerge::new();
        let merge = merged.tracked_commit();
        merged.move_remote(&merged.before);

        merged.assert_stage(&merged.measured_board("Updated", "Moved"), "outstanding");
        assert_eq!(merged.tracked_commit(), merged.before);

        GIT.run(
            merged.fixture.trunk(),
            ["push", "--quiet", "origin", "main"],
        );
        assert_eq!(merged.tracked_commit(), merge);
        merged.assert_stage(&merged.measured_board("Updated", "Unchanged"), "released");
    }

    #[test]
    fn an_unread_remote_keeps_the_merged_reservation_open() {
        let merged = PushedMerge::new();
        let trunk = merged.fixture.trunk();
        let origin = merged.origin.path().to_str().expect("origin path");
        merged.set_remote_url(&format!("{origin}/missing"));

        let observed = merged.measured_board("Failed", "Unknown");
        merged.assert_stage(&observed, "outstanding");
        let open = format!(
            "{UNREAD_MAIN} Merged reservations on it stay open for now. When Git can read the remote, run `cargo-berth board`. Cause: git fetch at"
        );
        assert_message_line(&observed, &open);

        let claimed = berth(
            trunk,
            &["claim", "file:other.rs", "--run", THIRD_RUN, "--json"],
            THIRD_RUN,
        );
        succeed(&claimed);
        assert_message_line(&json(&claimed), &open);
        assert_allowed(trunk, "file:checked.rs", THIRD_RUN);
        let abandoned = berth(
            trunk,
            &[
                "release",
                json(&claimed)["reservations"][0]
                    .as_str()
                    .expect("claimed reservation"),
                "--abandon",
                "--why",
                "no work",
                "--json",
            ],
            THIRD_RUN,
        );
        succeed(&abandoned);
        assert!(
            !json(&abandoned)["message"]
                .to_string()
                .contains(UNREAD_MAIN),
            "an explicit disposition needs no remote read"
        );

        let refused = berth(
            &merged.fixture.holder,
            &["release", &merged.id, "--json"],
            FIRST_RUN,
        );
        let open = assert_release_answer(&refused, RESERVATION_OPEN_EXIT_CODE, "open");
        assert_eq!(open["status"], "outstanding");
        let unread = &open["payload"]["data"];
        assert_eq!(unread["status"], "target_unread");
        assert_eq!(unread["target"], "refs/heads/main");
        assert_eq!(unread["reason"]["kind"], "remote_failed");
        assert!(unread["reason"]["detail"].to_string().contains("git fetch"));
        let message = open["message"]
            .as_str()
            .expect("a refusal message")
            .to_owned();
        assert!(
            message.starts_with(&format!(
                "{UNREAD_MAIN} Reservation {id} stays open. When Git can read the remote, run `cargo-berth release {id}` again. Cause: ",
                id = merged.id
            )),
            "{message}"
        );
        assert!(!merged.is_released());

        merged.set_remote_url(origin);
        let released = berth(
            &merged.fixture.holder,
            &["release", &merged.id, "--json"],
            FIRST_RUN,
        );
        succeed(&released);
        assert_eq!(json(&released)["status"], "integrated");
        assert!(merged.is_released());
    }

    #[test]
    fn a_release_reads_the_remote_and_keeps_a_lost_merge_open() {
        let merged = PushedMerge::new();
        merged.move_remote(&merged.before);

        fixtures::assert_reservation_open(&berth(
            &merged.fixture.holder,
            &["release", &merged.id, "--json"],
            FIRST_RUN,
        ));
        assert_eq!(merged.tracked_commit(), merged.before);
        assert!(!merged.is_released());
    }

    #[test]
    fn a_release_of_an_absent_holder_reads_the_remote() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let origin = push_to_new_origin(trunk);
        let origin_path = origin.path().to_str().expect("origin path");
        let before = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
        let id = claim(&fixture.holder, "file:absent.rs", FIRST_RUN);
        commit(&fixture.holder, "absent.rs", "work of an absent holder\n");
        board(trunk);
        // No berth command sees the merge before the holder disappears.
        GIT.run(trunk, DISABLE_HOOKS);
        GIT.run(
            trunk,
            ["merge", "--quiet", "--no-ff", "-m", "merge", "holder"],
        );
        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        GIT.run(
            trunk,
            [
                "worktree",
                "remove",
                "--force",
                fixture.holder.to_str().expect("holder path"),
            ],
        );
        let release = || measured_call(trunk, &["release", &id, "--json"], THIRD_RUN);

        let missing = format!("{origin_path}/missing");
        GIT.run(trunk, ["remote", "set-url", "origin", &missing]);
        let unread = release();
        let unread = assert_release_answer(&unread, RESERVATION_OPEN_EXIT_CODE, "open");
        assert!(unread["message"].to_string().contains(UNREAD_MAIN));

        GIT.run(trunk, ["remote", "set-url", "origin", origin_path]);
        GIT.run(origin.path(), ["update-ref", "refs/heads/main", &before]);
        let lost = release();
        #[cfg(debug_assertions)]
        {
            let record = super::slow_record(trunk);
            crate::support::assert_passes(&record, &["First"]);
            assert_eq!(
                record["remote_reads"],
                serde_json::json!([{"result": "Updated", "target": "Moved"}])
            );
        }
        assert_eq!(
            lost.status.code(),
            Some(USAGE_ERROR_EXIT_CODE),
            "{}",
            json(&lost)
        );
        assert_eq!(snapshot(&board(trunk), &id)["lifecycle"]["stage"], "active");
    }

    #[test]
    fn stale_work_that_the_remote_lost_stays_active() {
        let fixture = Repository::with_trunk_requester();
        let origin = push_to_new_origin(fixture.trunk());
        let before = GIT.stdout(fixture.trunk(), ["rev-parse", "HEAD"]);
        // Two claims in one worktree have no merged run ending of their own.
        let ids = ["first.rs", "second.rs"].map(|path| {
            let id = claim(&fixture.holder, &format!("file:{path}"), FIRST_RUN);
            commit(&fixture.holder, path, "shared worktree\n");
            id
        });
        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--no-ff", "-m", "merge", "holder"],
        );
        GIT.run(fixture.trunk(), ["push", "--quiet", "origin", "main"]);
        GIT.run(origin.path(), ["update-ref", "refs/heads/main", &before]);
        age_claims(fixture.trunk());

        let observed = board(fixture.trunk());
        for id in &ids {
            assert_eq!(
                snapshot(&observed, id)["lifecycle"]["stage"],
                "active",
                "{observed}"
            );
        }
    }

    /// Why `cargo-berth` can end the claim: its age, or the lost worktree of its holder.
    #[derive(Clone, Copy, Debug)]
    enum ClaimEnding {
        Stale,
        Orphan,
    }

    #[test]
    fn work_from_before_a_stale_claim_waits_for_the_remote() {
        assert_work_from_before_the_claim_waits_for_the_remote(ClaimEnding::Stale);
    }

    #[test]
    fn work_from_before_the_claim_of_an_orphan_waits_for_the_remote() {
        assert_work_from_before_the_claim_waits_for_the_remote(ClaimEnding::Orphan);
    }

    /// A claim after the commit has a phase start at the work, so the head shows no new commit.
    #[track_caller]
    fn assert_work_from_before_the_claim_waits_for_the_remote(claim_ending: ClaimEnding) {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let origin = push_to_new_origin(trunk);
        let before = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
        commit(&fixture.holder, "early.rs", "work before the claim\n");
        let id = claim(&fixture.holder, "file:early.rs", FIRST_RUN);
        let merge_option = match claim_ending {
            ClaimEnding::Stale => "--no-ff",
            // An orphan retires only when its head was the target commit, so its merge is a
            // fast-forward.
            ClaimEnding::Orphan => "--ff-only",
        };
        GIT.run(
            trunk,
            ["merge", "--quiet", merge_option, "-m", "merge", "holder"],
        );
        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        let merge = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
        succeed(&berth(&fixture.holder, &["drift", "--json"], FIRST_RUN));
        GIT.run(origin.path(), ["update-ref", "refs/heads/main", &before]);
        match claim_ending {
            ClaimEnding::Stale => age_claims(trunk),
            ClaimEnding::Orphan => orphan_holder(&fixture),
        }

        let lost = board(trunk);
        assert_eq!(
            snapshot(&lost, &id)["lifecycle"]["stage"],
            "active",
            "{claim_ending:?}: {lost}"
        );

        GIT.run(
            trunk,
            ["push", "--quiet", "origin", &format!("{merge}:main")],
        );
        match claim_ending {
            ClaimEnding::Stale => {},
            // The lost remote made the file protected again, so the end needs a command.
            ClaimEnding::Orphan => {
                succeed(&berth(trunk, &["release", &id, "--json"], THIRD_RUN));
            },
        }
        let landed = board(trunk);
        assert_eq!(
            snapshot(&landed, &id)["lifecycle"]["stage"],
            "released",
            "{claim_ending:?}: {landed}"
        );
    }

    /// A claim of `started.rs` whose holder starts at a local `main` that nobody pushed.
    fn claim_at_an_unpushed_target() -> (Repository, TempDir, String) {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let origin = push_to_new_origin(trunk);
        commit(trunk, "landed.rs", "work of a different run\n");
        GIT.run(&fixture.holder, ["merge", "--quiet", "--ff-only", "main"]);
        let id = claim(&fixture.holder, "file:started.rs", FIRST_RUN);
        (fixture, origin, id)
    }

    /// The holder has no commit of its own, so a push of the target cannot free its new file.
    #[test]
    fn a_holder_that_starts_at_an_unpushed_target_gets_no_push_advice() {
        let (fixture, _origin, id) = claim_at_an_unpushed_target();
        write(&fixture.holder, "started.rs", "new work\n");

        assert_refused_without_push_advice(&fixture.outsider, "started.rs", &id);
    }

    /// A checkpoint at the start of the claim is not a commit of the holder.
    #[test]
    fn a_checkpoint_at_an_unpushed_start_gets_no_push_advice() {
        let (fixture, _origin, id) = claim_at_an_unpushed_target();
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        let waiting = board(fixture.trunk());
        assert_eq!(
            snapshot(&waiting, &id)["lifecycle"]["stage"],
            "outstanding",
            "{waiting}"
        );

        assert_refused_without_push_advice(&fixture.outsider, "landed.rs", &id);
    }

    /// The commit of the holder is merged, but a push cannot free a file that has new edits.
    #[test]
    fn a_holder_with_new_edits_after_an_unpushed_merge_gets_no_push_advice() {
        let (fixture, _origin, id) = unpushed_merge();
        write(&fixture.holder, "merged.rs", "more work\n");
        board(fixture.trunk());

        assert_refused_without_push_advice(&fixture.outsider, "merged.rs", &id);

        GIT.run(fixture.trunk(), ["config", "core.ignoreCase", "true"]);
        assert_refused_without_push_advice(&fixture.outsider, "Merged.rs", &id);
    }

    /// The claim branch is merged, but the holder edits the same file on a different branch.
    #[test]
    fn a_holder_with_new_edits_after_it_left_its_claim_branch_gets_no_push_advice() {
        let (fixture, _origin, id) = unpushed_merge();
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        write(&fixture.holder, "merged.rs", "more work\n");
        board(fixture.trunk());

        assert_refused_without_push_advice(&fixture.outsider, "merged.rs", &id);
    }

    /// What a holder does to its merged file after the checkpoint.
    #[derive(Clone, Copy, Debug)]
    enum WorkAfterCheckpoint {
        UncommittedEdit,
        UnmergedCommit,
    }

    /// The checkpoint is merged, but the holder has more work in the same file.
    #[track_caller]
    fn assert_no_push_advice_after_checkpoint(work: WorkAfterCheckpoint) {
        let (fixture, _origin, id) = unpushed_merge();
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        match work {
            WorkAfterCheckpoint::UncommittedEdit => {
                write(&fixture.holder, "merged.rs", "more work\n");
            },
            WorkAfterCheckpoint::UnmergedCommit => {
                commit(&fixture.holder, "merged.rs", "more work\n");
            },
        }
        let waiting = board(fixture.trunk());
        assert_eq!(
            snapshot(&waiting, &id)["lifecycle"]["stage"],
            "outstanding",
            "{work:?}: {waiting}"
        );

        assert_refused_without_push_advice(&fixture.outsider, "merged.rs", &id);
    }

    #[test]
    fn a_checkpointed_holder_with_a_new_edit_gets_no_push_advice() {
        assert_no_push_advice_after_checkpoint(WorkAfterCheckpoint::UncommittedEdit);
    }

    #[test]
    fn a_checkpointed_holder_with_a_later_unmerged_commit_gets_no_push_advice() {
        assert_no_push_advice_after_checkpoint(WorkAfterCheckpoint::UnmergedCommit);
    }

    /// Each requested file has its own answer: a push frees the merged file, but not the new one.
    #[test]
    fn an_edit_in_a_different_file_keeps_the_push_advice() {
        let (fixture, _origin, id) = unpushed_merge();
        write(&fixture.holder, "next.rs", "next work\n");
        board(fixture.trunk());

        assert_every_edit_refused(
            &fixture.outsider,
            "merged.rs",
            &id,
            &format!("Reservation {id}: the local branch main contains this work"),
        );
        assert_refused_without_push_advice(&fixture.outsider, "next.rs", &id);

        GIT.run(fixture.trunk(), ["push", "--quiet", "origin", "main"]);
        assert_allowed(&fixture.outsider, "file:merged.rs", SECOND_RUN);
    }

    /// The refusal names the holder, and it does not say that a push of the target is sufficient.
    #[track_caller]
    fn assert_refused_without_push_advice(root: &Path, path: &str, holder: &str) {
        let scope = format!("file:{path}");
        for arguments in [
            vec!["check", scope.as_str(), "--json"],
            vec!["claim", scope.as_str(), "--run", SECOND_RUN, "--json"],
        ] {
            let refused = berth(root, &arguments, SECOND_RUN);
            assert_eq!(refused.status.code(), Some(1), "{}", json(&refused));
            let refused = json(&refused);
            assert_eq!(refused["blocked_by"], serde_json::json!([holder]));
            let message = refused["message"].as_str().expect("a message");
            assert!(
                message.contains(&format!("Reservation {holder} (coordination run")),
                "{message}"
            );
            assert!(
                message.contains("holds paths that overlap the requested paths"),
                "{message}"
            );
            assert!(!refused.to_string().contains("Push main"), "{refused}");
            assert!(
                !refused.to_string().contains("contains this work"),
                "{refused}"
            );
        }
    }

    #[test]
    fn an_orphan_with_work_from_before_the_claim_retires_after_a_read() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let _origin = push_to_new_origin(trunk);
        commit(&fixture.holder, "early.rs", "work before the claim\n");
        let id = claim(&fixture.holder, "file:early.rs", FIRST_RUN);
        GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder"]);
        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        succeed(&berth(&fixture.holder, &["drift", "--json"], FIRST_RUN));
        orphan_holder(&fixture);

        let observed = board(trunk);
        assert_eq!(
            snapshot(&observed, &id)["lifecycle"]["stage"],
            "released",
            "{observed}"
        );
    }

    /// Ask for a file through each command and hook that can grant an edit.
    #[track_caller]
    fn assert_every_edit_refused(root: &Path, path: &str, holder: &str, reason: &str) {
        let scope = format!("file:{path}");
        for arguments in [
            vec!["check", scope.as_str(), "--json"],
            vec!["claim", scope.as_str(), "--run", SECOND_RUN, "--json"],
        ] {
            let refused = berth(root, &arguments, SECOND_RUN);
            assert_eq!(refused.status.code(), Some(1), "{}", json(&refused));
            let refused = json(&refused);
            assert_eq!(refused["blocked_by"], serde_json::json!([holder]));
            assert_message_line(&refused, reason);
        }
        let edit = hook(
            root,
            "pre-tool-use",
            &serde_json::json!({
                "cwd": root,
                "session_id": "second-session",
                "tool_name": "Edit",
                "tool_input": { "file_path": root.join(path) },
            }),
        );
        assert_eq!(edit.status.code(), Some(2), "{edit:?}");
        assert!(
            String::from_utf8_lossy(&edit.stderr).contains(reason),
            "{edit:?}"
        );
    }

    fn hook(root: &Path, event: &str, payload: &Value) -> Output {
        fixtures::spawn_hook_verb(
            Path::new(BERTH),
            root,
            event,
            &serde_json::to_vec(payload).expect("hook payload should serialize"),
            &AmbientHarnessSession::Absent,
        )
        .expect("hook should run")
    }

    /// Work that the local `main` contains and `origin/main` does not.
    fn unpushed_merge() -> (Repository, TempDir, String) {
        let fixture = Repository::new();
        let origin = push_to_new_origin(fixture.trunk());
        let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
        commit(&fixture.holder, "merged.rs", "merged work\n");
        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--no-ff", "-m", "merge", "holder"],
        );
        (fixture, origin, id)
    }

    #[test]
    fn an_unpushed_merge_keeps_its_file_until_the_push() {
        let (fixture, _origin, id) = unpushed_merge();

        assert_every_edit_refused(
            &fixture.outsider,
            "merged.rs",
            &id,
            &format!(
                "Reservation {id}: the local branch main contains this work, but origin/main is not confirmed to contain it. Push main. If origin already has the merge, run `git fetch origin`. Then try again."
            ),
        );

        GIT.run(fixture.trunk(), ["push", "--quiet", "origin", "main"]);
        assert_allowed(&fixture.outsider, "file:merged.rs", SECOND_RUN);
    }

    /// The state of a claim whose holder left the claim branch.
    #[derive(Clone, Copy, Debug)]
    enum LeftClaim {
        Merged,
        Stale,
    }

    #[test]
    fn work_of_a_merged_claim_on_a_branch_that_the_holder_left_waits_for_the_push() {
        assert_work_on_a_left_claim_branch_waits_for_the_push(LeftClaim::Merged);
    }

    #[test]
    fn work_of_a_stale_claim_on_a_branch_that_the_holder_left_waits_for_the_push() {
        assert_work_on_a_left_claim_branch_waits_for_the_push(LeftClaim::Stale);
    }

    /// The holder can leave its claim branch before anyone pushes the merge of that branch.
    #[track_caller]
    fn assert_work_on_a_left_claim_branch_waits_for_the_push(left_claim: LeftClaim) {
        let (fixture, _origin, id) = unpushed_merge();
        let trunk = fixture.trunk();
        match left_claim {
            LeftClaim::Merged => {
                // The new branch of the holder starts at a commit after its claim.
                commit(&fixture.outsider, "other.rs", "other work\n");
                GIT.run(
                    &fixture.outsider,
                    ["push", "--quiet", "origin", "HEAD:main"],
                );
                GIT.run(trunk, ["merge", "--quiet", "--no-edit", "origin/main"]);
            },
            LeftClaim::Stale => {},
        }
        board(trunk);
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        match left_claim {
            LeftClaim::Merged => {},
            LeftClaim::Stale => age_claims(trunk),
        }

        let waiting = board(trunk);
        assert_eq!(
            snapshot(&waiting, &id)["lifecycle"]["stage"],
            "active",
            "{left_claim:?}: {waiting}"
        );
        assert_every_edit_refused(
            &fixture.outsider,
            "merged.rs",
            &id,
            &format!("Reservation {id}: the local branch main contains this work"),
        );

        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        let landed = board(trunk);
        assert_eq!(
            snapshot(&landed, &id)["lifecycle"]["stage"],
            "released",
            "{left_claim:?}: {landed}"
        );
    }

    /// The commit of the holder is on the remote, but the released work is on its claim branch.
    #[test]
    fn a_release_after_the_holder_left_its_claim_branch_waits_for_the_push() {
        let (fixture, _origin, id) = unpushed_merge();
        let trunk = fixture.trunk();
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );

        for _ in 0..2 {
            fixtures::assert_reservation_open(&berth(
                &fixture.holder,
                &["release", &id, "--json"],
                FIRST_RUN,
            ));
            let waiting = board(trunk);
            assert_ne!(
                snapshot(&waiting, &id)["lifecycle"]["stage"],
                "released",
                "{waiting}"
            );
            assert_every_edit_refused(
                &fixture.outsider,
                "merged.rs",
                &id,
                &format!("Reservation {id}: the local branch main contains this work"),
            );
        }

        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        let landed = board(trunk);
        assert_eq!(
            snapshot(&landed, &id)["lifecycle"]["stage"],
            "released",
            "{landed}"
        );
    }

    /// The first eight characters of the commit that `revision` names.
    fn short_commit(root: &Path, revision: &str) -> String {
        GIT.stdout(root, ["rev-parse", "--short=8", revision])
    }

    /// A saved checkpoint with the recorded target `integration`, and its merge into `main`.
    ///
    /// The setting of the claim branch names the target. The holder worktree also has a file of
    /// other work that `main` has and `integration` does not have.
    fn merge_into_trunk_beside_the_target(fixture: &Repository) -> String {
        let trunk = fixture.trunk();
        GIT.run(trunk, ["branch", "integration"]);
        GIT.run(
            trunk,
            ["config", "branch.holder.cargoBerthTarget", "integration"],
        );
        commit(trunk, "foreign.rs", "work of another person\n");
        GIT.run(&fixture.holder, ["merge", "--quiet", "--ff-only", "main"]);
        let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
        commit(&fixture.holder, "merged.rs", "merged work\n");
        let saved = open_release(&fixture.holder, &id);
        assert_eq!(saved["payload"]["data"]["status"], "checkpointed");
        GIT.run(
            trunk,
            ["merge", "--quiet", "--no-ff", "-m", "merge", "holder"],
        );
        id
    }

    #[test]
    fn a_release_with_its_work_on_the_trunk_names_the_retarget() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let id = merge_into_trunk_beside_the_target(&fixture);

        let open = open_release(&fixture.holder, &id);
        assert_eq!(
            open["message"],
            format!(
                "Reservation {id} remains outstanding: its recorded target is integration, judged at integration ({}). Pending paths: merged.rs. 1 other file differs between integration and the holder worktree. The trunk main contains this work, but the recorded target integration does not. Choose one. (1) If units that merge into integration still need protection, merge the work into integration. Then run `cargo-berth release {id}`. (2) Run `cargo-berth retarget {id} --target main`. Then run `cargo-berth release {id}`. Choice 2 ends protection of these files for units that merge into integration. The setting `branch.holder.cargoBerthTarget` is integration, so new claims on this branch also use integration.",
                short_commit(trunk, "integration")
            )
        );
        assert_eq!(
            open["payload"]["data"]["pending_paths"],
            serde_json::json!(["foreign.rs", "merged.rs"])
        );
        // A unit that merges into the trunk does not wait for the target of this reservation.
        assert_allowed(&fixture.outsider, "file:foreign.rs", SECOND_RUN);

        retarget_and_release(&fixture, &id);
        assert_eq!(
            snapshot(&board(trunk), &id)["lifecycle"]["stage"],
            "released"
        );
    }

    fn retarget_and_release(fixture: &Repository, id: &str) {
        succeed(&berth(
            &fixture.holder,
            &["retarget", id, "--target", "main", "--json"],
            FIRST_RUN,
        ));
        succeed(&berth(
            &fixture.holder,
            &["release", id, "--json"],
            FIRST_RUN,
        ));
    }

    #[test]
    fn a_retarget_and_release_ends_protection_for_units_on_the_old_target() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let id = merge_into_trunk_beside_the_target(&fixture);
        GIT.run(
            trunk,
            ["config", "branch.outsider.cargoBerthTarget", "integration"],
        );
        assert!(!GIT.succeeds(
            &fixture.outsider,
            &["merge-base", "--is-ancestor", "holder", "HEAD"]
        ));
        assert_refused(&fixture.outsider, "file:merged.rs", SECOND_RUN, &id);

        retarget_and_release(&fixture, &id);
        assert_allowed(&fixture.outsider, "file:merged.rs", SECOND_RUN);
    }

    #[test]
    fn a_release_with_its_work_on_the_local_trunk_names_the_push() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let _origin = push_to_new_origin(trunk);
        let id = merge_into_trunk_beside_the_target(&fixture);

        let open = open_release(&fixture.holder, &id);
        assert_eq!(
            open["message"],
            format!(
                "Reservation {id} remains outstanding: its recorded target is integration, judged at integration ({}). Pending paths: merged.rs. 1 other file differs between integration and the holder worktree. The local trunk main contains this work, but origin/main is not confirmed to contain it. The recorded target integration does not contain it. Choose one. (1) If units that merge into integration still need protection, merge the work into integration. Then run `cargo-berth release {id}`. (2) Push main. Then run `cargo-berth retarget {id} --target main`. Then run `cargo-berth release {id}`. Choice 2 ends protection of these files for units that merge into integration. The setting `branch.holder.cargoBerthTarget` is integration, so new claims on this branch also use integration.",
                short_commit(trunk, "integration")
            )
        );
    }

    /// The trunk judges a reservation whose recorded target does not exist.
    #[test]
    fn a_release_ends_on_the_trunk_when_its_target_is_deleted() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let id = merge_into_trunk_beside_the_target(&fixture);
        GIT.run(trunk, ["branch", "--quiet", "-D", "integration"]);

        succeed(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        assert_eq!(
            snapshot(&board(trunk), &id)["lifecycle"]["stage"],
            "released"
        );
    }

    #[test]
    fn a_release_with_later_work_names_the_saved_commit() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
        commit(&fixture.holder, "merged.rs", "merged work\n");
        open_release(&fixture.holder, &id);
        write(&fixture.holder, "merged.rs", "later work\n");
        GIT.run(
            trunk,
            ["merge", "--quiet", "--no-ff", "-m", "merge", "holder"],
        );

        let open = open_release(&fixture.holder, &id);
        assert_eq!(
            open["message"],
            format!(
                "Reservation {id} remains outstanding: its recorded target is main, judged at main ({}). Pending paths: merged.rs. main has the work of the saved commit {}, but not the later work. Commit and merge the later work into main. Then run `cargo-berth release {id}`.",
                short_commit(trunk, "main"),
                short_commit(&fixture.holder, "HEAD")
            )
        );
    }

    #[test]
    fn a_release_without_a_merge_names_the_target_and_its_commit() {
        let fixture = Repository::new();
        let judged = short_commit(fixture.trunk(), "main");
        let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
        commit(&fixture.holder, "merged.rs", "work without a merge\n");
        let tip = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);

        let comparison = format!(
            "Reservation {id} remains outstanding: its recorded target is main, judged at main ({judged}). Pending paths: merged.rs. Merge the work into main. Then run `cargo-berth release {id}`."
        );
        assert_eq!(
            open_release(&fixture.holder, &id)["message"],
            format!(
                "Reservation {id} is outstanding at protected tip {tip}. Files that differ from main ({judged}): merged.rs. The checkpoint is saved.\n{comparison}"
            )
        );
        assert_eq!(open_release(&fixture.holder, &id)["message"], comparison);
    }

    /// A saved checkpoint that the local `main` contains and `origin/main` does not.
    ///
    /// The local `main` also has a commit of other work that `origin/main` does not have.
    struct OldRemoteCopy {
        fixture:  Repository,
        origin:   TempDir,
        id:       String,
        /// The commit of `origin/main` before the merge.
        old_copy: String,
    }

    impl OldRemoteCopy {
        fn new() -> Self {
            let fixture = Repository::new();
            let trunk = fixture.trunk();
            let origin = push_to_new_origin(trunk);
            let old_copy = commit_of(trunk, "refs/remotes/origin/main");
            commit(trunk, "unrelated.rs", "work of another person\n");
            GIT.run(&fixture.holder, ["merge", "--quiet", "--ff-only", "main"]);
            let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
            commit(&fixture.holder, "merged.rs", "merged work\n");
            let saved = open_release(&fixture.holder, &id);
            let data = &saved["payload"]["data"];
            assert_eq!(data["status"], "checkpointed", "{saved}");
            assert_eq!(
                data["protected_tip"],
                commit_of(&fixture.holder, "HEAD"),
                "{saved}"
            );
            GIT.run(
                trunk,
                ["merge", "--quiet", "--no-ff", "-m", "merge", "holder"],
            );
            Self {
                fixture,
                origin,
                id,
                old_copy,
            }
        }

        fn release(&self) -> Output {
            berth(
                &self.fixture.holder,
                &["release", &self.id, "--json"],
                FIRST_RUN,
            )
        }

        /// Push the merge, then set `origin/main` back, as if another clone had pushed.
        fn push_from_another_clone(&self) {
            let trunk = self.fixture.trunk();
            GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
            GIT.run(
                trunk,
                ["update-ref", "refs/remotes/origin/main", &self.old_copy],
            );
            assert_eq!(self.commit_on_the_remote(), commit_of(trunk, "main"));
        }

        /// Point `origin` at a path that has no repository.
        fn lose_the_remote(&self) {
            let missing = self.origin.path().join("missing");
            GIT.run(
                self.fixture.trunk(),
                [
                    "remote",
                    "set-url",
                    "origin",
                    missing.to_str().expect("a UTF-8 path"),
                ],
            );
        }

        /// The answer for a merge that only the local `main` has.
        #[track_caller]
        fn assert_names_the_push(&self, open: &Value) {
            let id = &self.id;
            assert_eq!(
                open["message"],
                format!(
                    "Reservation {id} remains outstanding: its recorded target is main, judged at origin/main ({}). Pending paths: merged.rs. 1 other file differs between origin/main and the holder worktree. {}",
                    short_commit(self.fixture.trunk(), "refs/remotes/origin/main"),
                    unpushed_main_line(id)
                )
            );
            let data = &open["payload"]["data"];
            assert_eq!(data["status"], "outstanding", "{open}");
            assert_eq!(
                data["pending_paths"],
                serde_json::json!(["merged.rs", "unrelated.rs"])
            );
        }

        fn commit_on_the_remote(&self) -> String {
            commit_of(self.origin.path(), "refs/heads/main")
        }

        /// Prove that only the local `main` has the work, and that the reservation is open.
        #[track_caller]
        fn assert_only_the_local_target_has_the_work(&self) {
            let trunk = self.fixture.trunk();
            let contains_the_work = |target: &str| {
                GIT.succeeds(
                    trunk,
                    &["merge-base", "--is-ancestor", "refs/heads/holder", target],
                )
            };
            assert_eq!(
                GIT.stdout(
                    trunk,
                    ["rev-parse", "--symbolic-full-name", "main@{upstream}"]
                ),
                "refs/remotes/origin/main"
            );
            assert_eq!(commit_of(trunk, "refs/remotes/origin/main"), self.old_copy);
            assert!(contains_the_work("refs/heads/main"));
            assert!(!contains_the_work("refs/remotes/origin/main"));
            self.assert_ready_for_release();
        }

        /// Prove that no local change and no earlier release can decide the answer.
        #[track_caller]
        fn assert_ready_for_release(&self) {
            assert_eq!(
                GIT.stdout(
                    &self.fixture.holder,
                    ["status", "--porcelain", "--untracked-files=no"]
                ),
                ""
            );
            assert!(
                !fixtures::read_journal(self.fixture.trunk())
                    .iter()
                    .any(|event| event["op"] == "release" && event["reservation_id"] == self.id)
            );
        }
    }

    /// The step for work that only the local `main` has.
    fn unpushed_main_line(id: &str) -> String {
        format!(
            "Reservation {id}: the local branch main contains this work, but origin/main is not confirmed to contain it. Push main. If origin already has the merge, run `git fetch origin`. Then try again."
        )
    }

    fn commit_of(root: &Path, revision: &str) -> String {
        GIT.stdout(root, ["rev-parse", revision])
    }

    /// The remote has the merge and only the local copy of the remote is old.
    #[test]
    fn a_release_reads_the_remote_when_only_the_local_target_has_the_work() {
        let merged = OldRemoteCopy::new();
        merged.push_from_another_clone();
        merged.assert_only_the_local_target_has_the_work();

        let released = measured_call(
            &merged.fixture.holder,
            &["release", &merged.id, "--json"],
            FIRST_RUN,
        );
        succeed(&released);
        assert_eq!(json(&released)["status"], "integrated");
        let trunk = merged.fixture.trunk();
        #[cfg(debug_assertions)]
        {
            let record = super::slow_record(trunk);
            crate::support::assert_passes(&record, &["First", "RemoteRead"]);
            assert_eq!(
                record["remote_reads"],
                json!([{"result": "Updated", "target": "Moved"}])
            );
        }
        assert_eq!(
            commit_of(trunk, "refs/remotes/origin/main"),
            commit_of(trunk, "main")
        );
    }

    /// The control for the test above: the same state after a fetch by hand.
    #[test]
    fn a_release_after_a_fetch_ends_the_reservation() {
        let merged = OldRemoteCopy::new();
        merged.push_from_another_clone();
        merged.assert_only_the_local_target_has_the_work();
        let trunk = merged.fixture.trunk();
        GIT.run(trunk, ["fetch", "--quiet", "origin"]);
        assert_eq!(
            commit_of(trunk, "refs/remotes/origin/main"),
            commit_of(trunk, "main")
        );
        merged.assert_ready_for_release();

        let released = merged.release();
        succeed(&released);
        assert_eq!(json(&released)["status"], "integrated");
    }

    /// The remote has the merge, but the caller permits no read of it.
    #[test]
    fn a_release_without_remote_reads_answers_as_for_an_unpushed_merge() {
        let merged = OldRemoteCopy::new();
        merged.push_from_another_clone();
        merged.assert_only_the_local_target_has_the_work();

        let release = berth_command(BERTH)
            .args(["release", &merged.id, "--json"])
            .current_dir(&merged.fixture.holder)
            .env("CARGO_BERTH_RUN", FIRST_RUN)
            .env("CARGO_BERTH_NO_REMOTE_READ", "1")
            .env_remove("CARGO_BERTH_SESSION_ID")
            .output()
            .expect("cargo-berth should run");
        let open = assert_release_answer(&release, RESERVATION_OPEN_EXIT_CODE, "open");
        merged.assert_names_the_push(&open);
        assert_eq!(
            commit_of(merged.fixture.trunk(), "refs/remotes/origin/main"),
            merged.old_copy,
            "the release read the remote"
        );
    }

    fn assert_commit_before_merge(open: &Value, id: &str, target: &str) {
        let message = open["message"].as_str().expect("release message");
        assert!(
            message.contains(&format!(
                "Commit the change. Merge the work into {target}. Then run `cargo-berth release {id}`."
            )),
            "{message}"
        );
        for wrong in ["contains this work", "Push ", "cargo-berth retarget"] {
            assert!(!message.contains(wrong), "{message}");
        }
    }

    #[test]
    fn a_local_merge_with_an_uncommitted_edit_needs_a_commit() {
        let merged = OldRemoteCopy::new();
        write(&merged.fixture.holder, "merged.rs", "later work\n");
        let open = assert_release_answer(&merged.release(), RESERVATION_OPEN_EXIT_CODE, "open");
        assert_commit_before_merge(&open, &merged.id, "main");
    }

    #[test]
    fn a_trunk_merge_with_an_uncommitted_edit_needs_a_commit() {
        let fixture = Repository::new();
        let id = merge_into_trunk_beside_the_target(&fixture);
        write(&fixture.holder, "merged.rs", "later work\n");
        let open = open_release(&fixture.holder, &id);
        assert_commit_before_merge(&open, &id, "integration");
    }

    #[test]
    fn a_successful_read_of_main_keeps_the_failed_read_of_integration() {
        // The template checks that the first release of the work for main stays open.
        let (fixture, other, _) = Repository::with_saved_checkpoint(SAVED_ON_CLAIM_BRANCH);
        let trunk = fixture.trunk();
        let holder = fixture.worktrees.path().join("unit");
        GIT.add_worktree_without_hooks(trunk, &holder, "unit", "main");
        GIT.run(trunk, ["branch", "integration"]);
        GIT.run(
            trunk,
            ["config", "branch.unit.cargoBerthTarget", "integration"],
        );
        let id = claim(&holder, "file:merged.rs", SECOND_RUN);
        commit(&holder, "merged.rs", "work for integration\n");
        fixtures::assert_reservation_open(&berth(&holder, &["release", &id, "--json"], SECOND_RUN));

        GIT.run(trunk, ["merge", "--quiet", "--ff-only", SAVED_HOLDER]);
        let origin = new_origin(trunk);
        GIT.run(
            trunk,
            [
                "push",
                "--quiet",
                "--set-upstream",
                "origin",
                "main",
                "integration",
            ],
        );
        GIT.run(trunk, ["branch", "--force", "integration", "unit"]);
        GIT.run(
            origin.path(),
            ["update-ref", "-d", "refs/heads/integration"],
        );

        let release = berth(&holder, &["release", &id, "--json"], SECOND_RUN);
        let open = assert_release_answer(&release, RESERVATION_OPEN_EXIT_CODE, "open");
        assert_eq!(open["payload"]["data"]["status"], "target_unread", "{open}");
        assert_eq!(open["payload"]["data"]["target"], "refs/heads/integration");
        assert_message_line(
            &open,
            &format!(
                "Reservation {id}: the local branch integration contains this work, but origin/integration is not confirmed to contain it. Push integration. If origin already has the merge, run `git fetch origin`. Then try again."
            ),
        );
        let message = open["message"].as_str().expect("release message");
        assert_eq!(
            message
                .matches("No branch integration exists on origin.")
                .count(),
            1,
            "{message}"
        );
        assert!(
            fixtures::read_journal(trunk)
                .iter()
                .any(|event| { event["op"] == "release" && event["reservation_id"] == other }),
            "{open}"
        );
    }

    #[test]
    fn a_release_with_a_failed_read_names_the_cause() {
        let merged = OldRemoteCopy::new();
        merged.lose_the_remote();
        let id = &merged.id;

        let open = assert_release_answer(&merged.release(), RESERVATION_OPEN_EXIT_CODE, "open");
        let data = &open["payload"]["data"];
        assert_eq!(data["status"], "target_unread", "{open}");
        assert_eq!(data["reason"]["kind"], "remote_failed", "{open}");
        let message = open["message"].as_str().expect("a message");
        assert!(
            message.starts_with(&format!(
                "{UNREAD_MAIN} Reservation {id} stays open. When Git can read the remote, run `cargo-berth release {id}` again. Cause: "
            )),
            "{message}"
        );
        assert_message_line(&open, &unpushed_main_line(id));
    }

    /// A new checkpoint does not depend on the remote.
    #[test]
    fn a_release_without_a_network_moves_the_checkpoint_to_later_work() {
        let merged = OldRemoteCopy::new();
        commit(&merged.fixture.holder, "merged.rs", "later work\n");
        merged.lose_the_remote();

        let open = assert_release_answer(&merged.release(), RESERVATION_OPEN_EXIT_CODE, "open");
        let data = &open["payload"]["data"];
        assert_eq!(data["status"], "resnapshotted", "{open}");
        assert_eq!(
            data["protected_tip"],
            commit_of(&merged.fixture.holder, "HEAD"),
            "{open}"
        );
    }

    #[test]
    fn a_release_from_the_trunk_names_the_push_after_the_holder_is_removed() {
        let merged = OldRemoteCopy::new();
        remove_holder(&merged.fixture);

        let open = release_orphan(
            &merged.fixture,
            &merged.id,
            RESERVATION_OPEN_EXIT_CODE,
            "open",
        );
        assert_message_line(&open, &unpushed_main_line(&merged.id));
    }

    /// Only the local target has the checkpoint. Record a later edit before the holder becomes
    /// unavailable.
    fn local_merge_with_recorded_edit() -> (Repository, String, TempDir) {
        let (fixture, id, _) = Repository::with_saved_checkpoint(SAVED_ON_CLAIM_BRANCH);
        let trunk = fixture.trunk();
        let origin = push_to_new_origin(trunk);
        GIT.run(trunk, ["merge", "--quiet", "--ff-only", SAVED_HOLDER]);
        write(&fixture.holder, "branch.rs", "uncommitted work\n");
        board(trunk);
        (fixture, id, origin)
    }

    #[test]
    fn a_removed_holder_with_a_recorded_edit_needs_only_the_push() {
        let (fixture, id, _origin) = local_merge_with_recorded_edit();
        remove_holder(&fixture);
        let open = release_orphan(&fixture, &id, RESERVATION_OPEN_EXIT_CODE, "open");
        assert_message_names(&open, &["had uncommitted changes in: branch.rs"]);
        assert_message_line(&open, &unpushed_main_line(&id));
        let data = &open["payload"]["data"];
        assert_eq!(data["status"], "evidence_revalidated", "{open}");
        assert_eq!(data["evidence"]["status"], "not_integrated", "{open}");
        assert_eq!(
            data["pending_paths"],
            serde_json::json!(["branch.rs"]),
            "{open}"
        );
        let message = open["message"].as_str().expect("release message");
        assert!(!message.contains("Commit the change"), "{message}");
        assert!(
            message.contains("is absent from refs/heads/main"),
            "{message}"
        );
        assert!(
            message.contains(&format!(
                "does not have these files of reservation {id}: branch.rs."
            )),
            "{message}"
        );
        for extra in [
            "cargo-berth integrate",
            "--integrated-as",
            "--abandon",
            "When the files are there",
        ] {
            assert!(!message.contains(extra), "{message}");
        }
    }

    #[test]
    fn an_unreadable_holder_with_a_recorded_edit_needs_a_commit() {
        let (fixture, id, _origin) = local_merge_with_recorded_edit();
        let index = GIT.stdout(&fixture.holder, ["rev-parse", "--git-path", "index"]);
        fs::write(fixture.holder.join(index), "not an index").expect("damage the holder index");
        let release = berth(fixture.trunk(), &["release", &id, "--json"], THIRD_RUN);
        let open = assert_release_answer(&release, RESERVATION_OPEN_EXIT_CODE, "open");
        let data = &open["payload"]["data"];
        assert_eq!(data["status"], "evidence_revalidated", "{open}");
        assert_eq!(data["evidence"]["status"], "not_integrated", "{open}");
        assert_commit_before_merge(&open, &id, "main");
    }

    #[test]
    fn a_release_without_a_copy_of_the_remote_branch_names_the_fetch() {
        let merged = OldRemoteCopy::new();
        let id = &merged.id;
        GIT.run(
            merged.fixture.trunk(),
            ["update-ref", "-d", "refs/remotes/origin/main"],
        );

        let open = assert_release_answer(&merged.release(), RESERVATION_UNJUDGED_EXIT_CODE, "open");
        assert_message_line(
            &open,
            &format!(
                "Reservation {id}: a merge into main is not confirmed, because this repository has no copy of origin/main. Run `git fetch origin`, then try again."
            ),
        );
    }

    /// A squash gives the local target the work, but not the saved commit.
    #[test]
    fn a_release_of_an_unpushed_squash_names_the_push() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let _origin = push_to_new_origin(trunk);
        let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
        commit(&fixture.holder, "merged.rs", "merged work\n");
        open_release(&fixture.holder, &id);
        squash_into_trunk(&fixture, "holder");

        assert_eq!(
            open_release(&fixture.holder, &id)["message"],
            format!(
                "Reservation {id} remains outstanding: its recorded target is main, judged at origin/main ({}). Pending paths: merged.rs. {}",
                short_commit(trunk, "refs/remotes/origin/main"),
                unpushed_main_line(&id)
            )
        );
    }

    /// The trunk is the claim branch here, so it cannot become the target.
    #[test]
    fn a_release_of_a_claim_on_the_trunk_names_the_merge_into_its_target() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        GIT.run(trunk, ["branch", "integration"]);
        GIT.run(
            trunk,
            ["config", "branch.main.cargoBerthTarget", "integration"],
        );
        let id = claim(trunk, "file:trunk.rs", FIRST_RUN);
        commit(trunk, "trunk.rs", "work on the trunk\n");
        open_release(trunk, &id);

        assert_eq!(
            open_release(trunk, &id)["message"],
            format!(
                "Reservation {id} remains outstanding: its recorded target is integration, judged at integration ({}). Pending paths: trunk.rs. The trunk main contains this work, but the recorded target integration does not. Merge the work into integration. Then run `cargo-berth release {id}`.",
                short_commit(trunk, "integration")
            )
        );
    }

    /// The remote does not have the merge, so the reservation stays open and the answer names the
    /// push.
    #[test]
    fn a_release_of_an_unpushed_merge_names_the_push() {
        let merged = OldRemoteCopy::new();
        assert_eq!(merged.commit_on_the_remote(), merged.old_copy);
        merged.assert_only_the_local_target_has_the_work();

        merged.assert_names_the_push(&assert_release_answer(
            &merged.release(),
            RESERVATION_OPEN_EXIT_CODE,
            "open",
        ));
    }

    /// New work at the current commit must not hide the work on the claim branch, or the reverse.
    #[test]
    fn a_holder_with_work_on_two_branches_protects_both() {
        let (fixture, _origin, id) = unpushed_merge();
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        commit(&fixture.holder, "next.rs", "next work\n");

        for path in ["merged.rs", "next.rs"] {
            let refused = berth(
                &fixture.outsider,
                &["check", &format!("file:{path}"), "--json"],
                SECOND_RUN,
            );
            assert_eq!(refused.status.code(), Some(1), "{}", json(&refused));
            assert_eq!(json(&refused)["blocked_by"], serde_json::json!([id]));
        }
    }

    /// The checkpoint names the current commit of the holder. The work on the claim branch must not
    /// lose its protection when only that commit is on the remote.
    #[test]
    fn a_release_with_work_on_two_branches_waits_for_both() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let _origin = push_to_new_origin(trunk);
        let id = claim(&fixture.holder, "tree:src", FIRST_RUN);
        commit(&fixture.holder, "src/merged.rs", "merged work\n");
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        commit(&fixture.holder, "src/next.rs", "next work\n");
        let release = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&release);
        assert_eq!(
            json(&release)["payload"]["data"]["pending_paths"],
            serde_json::json!(["src/merged.rs", "src/next.rs"])
        );

        GIT.run(&fixture.holder, ["push", "--quiet", "origin", "next:main"]);
        GIT.run(trunk, ["pull", "--quiet", "--ff-only", "origin", "main"]);
        for _ in 0..2 {
            let waiting = board(trunk);
            assert_ne!(
                snapshot(&waiting, &id)["lifecycle"]["stage"],
                "released",
                "{waiting}"
            );
            assert_refused(&fixture.outsider, "file:src/merged.rs", SECOND_RUN, &id);
        }

        GIT.run(
            trunk,
            ["merge", "--quiet", "--no-ff", "-m", "merge", "holder"],
        );
        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        let landed = board(trunk);
        assert_eq!(
            snapshot(&landed, &id)["lifecycle"]["stage"],
            "released",
            "{landed}"
        );
    }

    /// The extent of a claim branch that the holder left has only the paths of the claim. It must
    /// not answer for the complete branch after the holder returns.
    #[test]
    fn a_holder_that_returns_to_its_claim_branch_protects_all_its_work() {
        let fixture = Repository::new();
        let _origin = push_to_new_origin(fixture.trunk());
        commit(&fixture.holder, "before.rs", "work before the claim\n");
        let id = claim(&fixture.holder, "file:claimed.rs", FIRST_RUN);
        commit(&fixture.holder, "claimed.rs", "claimed work\n");
        board(fixture.trunk());
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        board(fixture.trunk());
        GIT.run(&fixture.holder, ["switch", "--quiet", "holder"]);

        for path in ["file:before.rs", "file:claimed.rs"] {
            assert_refused(&fixture.outsider, path, SECOND_RUN, &id);
        }
    }

    /// No pass saw the claimed work. Only the claim branch shows it after the holder leaves.
    #[test]
    fn the_first_edit_hook_reads_a_claim_branch_that_the_holder_left() {
        let fixture = Repository::new();
        let _origin = push_to_new_origin(fixture.trunk());
        let id = claim(&fixture.holder, "file:pulled.rs", FIRST_RUN);
        board(fixture.trunk());
        GIT.run(&fixture.outsider, ["switch", "--quiet", "--create", "work"]);
        commit(&fixture.outsider, "pulled.rs", "pulled work\n");
        let work = GIT.stdout(&fixture.outsider, ["rev-parse", "HEAD"]);
        GIT.run(&fixture.outsider, ["switch", "--quiet", "outsider"]);
        GIT.run(&fixture.holder, ["merge", "--quiet", "--ff-only", "work"]);
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        let journal =
            fs::read_to_string(fixture.trunk().join(JOURNAL)).expect("journal should read");
        assert!(
            !journal.contains(&work),
            "no Git hook recorded the claimed work before the edit"
        );

        let edit = hook(
            &fixture.outsider,
            "pre-tool-use",
            &serde_json::json!({
                "cwd": fixture.outsider,
                "session_id": "second-session",
                "tool_name": "Edit",
                "tool_input": { "file_path": fixture.outsider.join("pulled.rs") },
            }),
        );
        assert_eq!(edit.status.code(), Some(2), "{edit:?}");
        assert!(
            String::from_utf8_lossy(&edit.stderr).contains(&id),
            "{edit:?}"
        );
    }

    /// A stacked checkout already contains the claim branch, but not the new branch of the holder.
    #[test]
    fn a_checkout_stacked_on_a_left_claim_branch_waits_only_for_the_other_branch() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let _origin = push_to_new_origin(trunk);
        let id = claim(&fixture.holder, "tree:src", FIRST_RUN);
        commit(&fixture.holder, "src/left.rs", "left work\n");
        let stacked = fixture.worktrees.path().join("stacked");
        GIT.run(
            trunk,
            [
                "worktree",
                "add",
                "--quiet",
                "-b",
                "stacked",
                stacked.to_str().expect("worktree path should be UTF-8"),
                "holder",
            ],
        );
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        commit(&fixture.holder, "src/next.rs", "next work\n");
        board(trunk);

        assert_allowed(&stacked, "file:src/left.rs", SECOND_RUN);
        assert_refused(&stacked, "file:src/next.rs", SECOND_RUN, &id);
        for path in ["file:src/left.rs", "file:src/next.rs"] {
            assert_refused(&fixture.outsider, path, THIRD_RUN, &id);
        }
    }

    #[test]
    fn a_detached_holder_keeps_the_work_on_its_claim_branch() {
        let (fixture, _origin, id) = unpushed_merge();
        GIT.run(
            &fixture.holder,
            ["checkout", "--quiet", "--detach", "origin/main"],
        );

        let waiting = board(fixture.trunk());
        assert_eq!(
            snapshot(&waiting, &id)["lifecycle"]["stage"],
            "active",
            "{waiting}"
        );
        assert_refused(&fixture.outsider, "file:merged.rs", SECOND_RUN, &id);
    }

    /// Leave the claim branch with one commit there and one commit of `next_path` on a new branch.
    /// Return the reservation and the two commits.
    fn work_on_two_branches(
        fixture: &Repository,
        scope: &str,
        left_path: &str,
        next_path: &str,
    ) -> (String, String, String) {
        let id = claim(&fixture.holder, scope, FIRST_RUN);
        commit(&fixture.holder, left_path, "work on the claim branch\n");
        let left = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        commit(&fixture.holder, next_path, "work on the new branch\n");
        let next = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        (id, left, next)
    }

    fn remove_holder(fixture: &Repository) {
        let holder = fixture.holder.to_str().expect("holder path");
        GIT.run(fixture.trunk(), ["worktree", "remove", "--force", holder]);
    }

    fn merge_and_push(trunk: &Path, work: &str) -> String {
        GIT.run(
            trunk,
            [
                "merge", "--quiet", "--no-ff", "-X", "ours", "-m", "merge", work,
            ],
        );
        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        GIT.stdout(trunk, ["rev-parse", "HEAD"])
    }

    fn integrate_as(trunk: &Path, id: &str, merge: &str) -> Output {
        berth(
            trunk,
            &["resolve", id, "--integrated-as", merge, "--json"],
            THIRD_RUN,
        )
    }

    const HELD_CONTENT: &str = "first\n1\n2\n3\n4\n5\n6\n7\nold\n8\n9\n10\n11\n12\n13\n14\nside\n15\n16\n17\n18\n19\n20\n21\nlater\n22\n23\n24\n25\n26\n27\n28\nlast\n";

    fn change_line(root: &Path, file: &str, before: &str, after: &str) {
        let contents = fs::read_to_string(root.join(file)).expect("held file should read");
        commit(root, file, &contents.replace(before, after));
    }

    #[derive(Clone, Copy, Debug)]
    enum KeptLine {
        Manual,
        Ours,
    }

    #[derive(Clone, Copy, Debug)]
    enum SecondFileHistory {
        KeptInMerge,
        RestoredAfterMerge,
        EditedAndRestored,
        ThirdParentRemovesLine,
        RemovedByTargetMerge,
        RemovedByTargetSquash,
    }

    #[derive(Clone, Copy, Debug)]
    enum SharedHistory {
        RemovesSecondFileEdit,
        SideCopiesFirstPart,
        MainMergesRevert(usize),
        MainCopiesRevertedChangeAgain,
        AmendsCopiedChange,
        RevertsCopiedChange(usize),
        SecondFile(SecondFileHistory, usize),
        KeepsLine(KeptLine, usize),
        MovesEditOutsideScope(usize),
        DropsFirstPart,
        Main,
        MainAndSide,
        SplitCopy,
        MergedFirstPart,
        SharedMergeDoesNotSeparate,
        MainMergesFirstPart,
        SharedCopySurvivesTwoLaterChanges,
        SameFirstPart,
        RemovedFirstPart,
    }

    const BOTH_FILES: [&str; 2] = [FIRST_FILE, SECOND_FILE];

    fn claim_shared_files(trunk: &Path, holder: &Path, files: &[&str]) -> String {
        for file in files {
            commit(trunk, file, HELD_CONTENT);
        }
        GIT.run(holder, ["merge", "--ff-only", "main"]);
        claim(holder, "tree:held", FIRST_RUN)
    }

    fn merge_older_main(trunk: &Path, holder: &Path, files: &[&str]) {
        for file in files {
            change_line(trunk, file, "old", "older main");
        }
        GIT.run(holder, ["merge", "--no-edit", "main"]);
    }

    fn commit_later_main_changes(trunk: &Path, files: &[&str]) {
        for file in files {
            change_line(trunk, file, "later", "later main");
        }
    }

    fn commit_last_part(trunk: &Path, holder: &Path, files: &[&str]) {
        commit_later_main_changes(trunk, files);
        change_line(
            holder,
            files.last().expect("held file"),
            "last",
            "last part",
        );
    }

    fn integrate_shared_history(trunk: &Path, history: SharedHistory) {
        match history {
            SharedHistory::RemovesSecondFileEdit => {
                GIT.run(trunk, ["merge", "--ff-only", "copied-work"]);
                return;
            },
            SharedHistory::SideCopiesFirstPart => {
                GIT.run(trunk, ["switch", "side"]);
                GIT.run(trunk, ["cherry-pick", "holder^"]);
                change_line(trunk, FIRST_FILE, "last", "last part");
                GIT.run(trunk, ["switch", "main"]);
                GIT.run(trunk, ["merge", "--no-ff", "--no-edit", "side"]);
                return;
            },
            SharedHistory::SecondFile(_, later)
            | SharedHistory::RevertsCopiedChange(later)
            | SharedHistory::MainMergesRevert(later) => {
                for line in ["later", "side"].into_iter().take(later) {
                    change_line(trunk, FIRST_FILE, line, "main work");
                }
                if matches!(history, SharedHistory::MainMergesRevert(_)) {
                    let ancestry =
                        GIT.output(trunk, ["merge-base", "--is-ancestor", "first-part", "main"]);
                    assert!(ancestry.status.success(), "{history:?}");
                }
                GIT.run(trunk, ["cherry-pick", "part-to-copy"]);
                return;
            },
            SharedHistory::KeepsLine(_, later) => {
                for line in ["later", "old"].into_iter().take(later) {
                    change_line(trunk, FIRST_FILE, line, "main work");
                }
                GIT.run(trunk, ["cherry-pick", "holder^1"]);
                return;
            },
            SharedHistory::MovesEditOutsideScope(later) => {
                if later > 0 {
                    commit_later_main_changes(trunk, &[SECOND_FILE]);
                }
                GIT.run(trunk, ["mv", FIRST_FILE, "outside.txt"]);
                GIT.run(trunk, ["mv", "held/x.txt", "held/y.txt"]);
                GIT.run(trunk, ["commit", "-m", "move both files"]);
                return;
            },
            SharedHistory::DropsFirstPart => {
                GIT.run(
                    trunk,
                    ["merge", "-s", "ours", "-m", "drop first part", "first-part"],
                );
            },
            SharedHistory::AmendsCopiedChange
            | SharedHistory::MainCopiesRevertedChangeAgain
            | SharedHistory::Main
            | SharedHistory::MainAndSide
            | SharedHistory::MainMergesFirstPart
            | SharedHistory::SameFirstPart => {},
            SharedHistory::MergedFirstPart => {
                GIT.run(trunk, ["merge", "--no-edit", "first-part"]);
            },
            SharedHistory::SharedMergeDoesNotSeparate => {
                GIT.run(trunk, ["merge", "--no-edit", "first-part"]);
                change_line(trunk, FIRST_FILE, "side", "other work");
            },
            SharedHistory::RemovedFirstPart => {
                change_line(trunk, FIRST_FILE, "first part", "first");
            },
            SharedHistory::SplitCopy => {
                GIT.run(trunk, ["cherry-pick", "--no-commit", "holder"]);
                for file in BOTH_FILES {
                    GIT.run(trunk, ["commit", "-m", "one file", "--", file]);
                }
                return;
            },
            SharedHistory::SharedCopySurvivesTwoLaterChanges => {
                GIT.run(trunk, ["merge", "--ff-only", "holder^2"]);
                change_line(trunk, FIRST_FILE, "side", "other work");
                commit_later_main_changes(trunk, &[FIRST_FILE]);
                return;
            },
        }
        GIT.run(trunk, ["cherry-pick", "holder"]);
    }

    fn remove_side_on_main(trunk: &Path, holder: &Path, history: SecondFileHistory) {
        if matches!(history, SecondFileHistory::ThirdParentRemovesLine) {
            // The first two parents have the same reserved files. Only main removes the line.
            GIT.run(trunk, ["switch", "-c", "side"]);
            GIT.run(trunk, ["commit", "--allow-empty", "-m", "second parent"]);
            GIT.run(trunk, ["switch", "main"]);
            GIT.run(holder, ["commit", "--allow-empty", "-m", "first parent"]);
        }
        write(
            trunk,
            FIRST_FILE,
            &HELD_CONTENT.replace("last", "shared change"),
        );
        write(trunk, SECOND_FILE, &HELD_CONTENT.replace("\nside\n", "\n"));
        GIT.run(
            trunk,
            ["commit", "-am", "remove side and change the first file"],
        );
    }

    #[derive(Clone, Copy, Debug)]
    enum TargetIntegration {
        Merge,
        Squash,
    }

    fn keep_second_file_in_merge(holder: &Path) {
        GIT.run(holder, ["merge", "--no-commit", "--no-ff", "main"]);
        commit(holder, SECOND_FILE, HELD_CONTENT);
    }

    fn remove_line_on_target(
        trunk: &Path,
        holder: &Path,
        history: SecondFileHistory,
        integration: TargetIntegration,
    ) {
        keep_second_file_in_merge(holder);
        match integration {
            TargetIntegration::Merge => {
                GIT.run(trunk, ["merge", "--no-commit", "--no-ff", "holder"]);
            },
            TargetIntegration::Squash => {
                GIT.run(trunk, ["merge", "--squash", "holder"]);
            },
        }
        commit(trunk, SECOND_FILE, &HELD_CONTENT.replace("\nside\n", "\n"));
        let ancestry = GIT.output(trunk, ["merge-base", "--is-ancestor", "holder", "main"]);
        match integration {
            TargetIntegration::Merge => {
                assert!(ancestry.status.success(), "{history:?}");
            },
            TargetIntegration::Squash => {
                assert_eq!(ancestry.status.code(), Some(1), "{history:?}");
            },
        }
        write(
            holder,
            SECOND_FILE,
            &HELD_CONTENT.replace("first", "second file edit"),
        );
        write(
            holder,
            FIRST_FILE,
            &HELD_CONTENT
                .replace("first", "first part")
                .replace("old", "another edit")
                .replace("last", "shared change"),
        );
        GIT.run(holder, ["commit", "-am", "remaining holder work"]);
    }

    fn prepare_second_file(trunk: &Path, holder: &Path, history: SecondFileHistory) -> String {
        let id = claim_shared_files(trunk, holder, &BOTH_FILES);
        remove_side_on_main(trunk, holder, history);
        if matches!(history, SecondFileHistory::ThirdParentRemovesLine) {
            GIT.run(holder, ["merge", "-s", "ours", "--no-edit", "side", "main"]);
        }
        if matches!(
            history,
            SecondFileHistory::EditedAndRestored | SecondFileHistory::ThirdParentRemovesLine
        ) {
            write(
                holder,
                SECOND_FILE,
                &HELD_CONTENT.replace("first", "second file edit"),
            );
        }
        write(
            holder,
            FIRST_FILE,
            &HELD_CONTENT.replace("first", "first part"),
        );
        GIT.run(holder, ["commit", "-am", "holder work"]);
        match history {
            SecondFileHistory::KeptInMerge => keep_second_file_in_merge(holder),
            SecondFileHistory::RemovedByTargetMerge => {
                remove_line_on_target(trunk, holder, history, TargetIntegration::Merge);
            },
            SecondFileHistory::RemovedByTargetSquash => {
                remove_line_on_target(trunk, holder, history, TargetIntegration::Squash);
            },
            SecondFileHistory::RestoredAfterMerge | SecondFileHistory::EditedAndRestored => {
                GIT.run(holder, ["merge", "--no-edit", "main"]);
                change_line(holder, SECOND_FILE, "\n14\n15\n", "\n14\nside\n15\n");
            },
            SecondFileHistory::ThirdParentRemovesLine => {},
        }
        let part = match history {
            SecondFileHistory::KeptInMerge => "HEAD^1",
            SecondFileHistory::RestoredAfterMerge | SecondFileHistory::EditedAndRestored => {
                "HEAD~2"
            },
            SecondFileHistory::ThirdParentRemovesLine
            | SecondFileHistory::RemovedByTargetMerge
            | SecondFileHistory::RemovedByTargetSquash => "HEAD",
        };
        GIT.run(holder, ["branch", "part-to-copy", part]);
        id
    }

    fn keep_line_in_merge(trunk: &Path, holder: &Path, method: KeptLine) -> String {
        let id = claim_shared_files(trunk, holder, &[FIRST_FILE]);
        change_line(holder, FIRST_FILE, "first", "first part");
        change_line(trunk, FIRST_FILE, "\nside\n", "\n");
        match method {
            KeptLine::Manual => {
                GIT.run(holder, ["merge", "--no-commit", "--no-ff", "main"]);
                change_line(holder, FIRST_FILE, "\n14\n15\n", "\n14\nside\n15\n");
            },
            KeptLine::Ours => {
                GIT.run(holder, ["merge", "-s", "ours", "-m", "keep side", "main"]);
            },
        }
        id
    }

    fn revert_copied_change(trunk: &Path, holder: &Path) -> String {
        let id = claim_shared_files(trunk, holder, &BOTH_FILES);
        change_line(trunk, FIRST_FILE, "last", "shared change");
        change_line(holder, SECOND_FILE, "side", "temporary change");
        change_line(holder, FIRST_FILE, "first", "first part");
        GIT.run(holder, ["branch", "part-to-copy"]);
        GIT.run(holder, ["merge", "--no-ff", "--no-edit", "main"]);
        GIT.run(trunk, ["cherry-pick", "-x", "part-to-copy^"]);
        GIT.run(holder, ["revert", "--no-edit", "part-to-copy^"]);
        id
    }

    fn merge_reverted_copy(trunk: &Path, holder: &Path) -> String {
        let id = claim_shared_files(trunk, holder, &BOTH_FILES);
        change_line(holder, SECOND_FILE, "side", "temporary change");
        GIT.run(holder, ["branch", "first-part"]);
        GIT.run(trunk, ["cherry-pick", "-x", "first-part"]);
        GIT.run(holder, ["revert", "--no-edit", "first-part"]);
        change_line(holder, FIRST_FILE, "first", "first part");
        GIT.run(trunk, ["merge", "--no-ff", "--no-edit", "holder"]);
        change_line(holder, FIRST_FILE, "last", "last part");
        GIT.run(holder, ["branch", "part-to-copy"]);
        id
    }

    fn copy_reverted_change_again(trunk: &Path, holder: &Path) -> String {
        let id = claim_shared_files(trunk, holder, &BOTH_FILES);
        change_line(holder, FIRST_FILE, "side", "temporary change");
        GIT.run(holder, ["revert", "--no-edit", "HEAD"]);
        GIT.run(trunk, ["merge", "--ff-only", "holder"]);
        assert_eq!(
            GIT.stdout(trunk, ["rev-parse", "HEAD"]),
            GIT.stdout(holder, ["rev-parse", "HEAD"])
        );
        GIT.run(trunk, ["cherry-pick", "holder^"]);
        change_line(holder, FIRST_FILE, "first", "first part");
        id
    }

    fn amend_copied_change(trunk: &Path, holder: &Path) -> String {
        let id = claim_shared_files(trunk, holder, &BOTH_FILES);
        change_line(trunk, FIRST_FILE, "last", "shared change");
        copy_both_file_edits(trunk, holder);
        write(holder, SECOND_FILE, HELD_CONTENT);
        GIT.run(holder, ["commit", "-a", "--amend", "--no-edit"]);
        GIT.run(holder, ["merge", "--no-edit", "main^"]);
        change_line(holder, FIRST_FILE, "old", "next part");
        id
    }

    fn copy_both_file_edits(trunk: &Path, holder: &Path) {
        write(
            holder,
            FIRST_FILE,
            &HELD_CONTENT.replace("first", "first part"),
        );
        write(
            holder,
            SECOND_FILE,
            &HELD_CONTENT.replace("side", "temporary change"),
        );
        GIT.run(holder, ["commit", "-am", "both files"]);
        GIT.run(trunk, ["cherry-pick", "-x", "holder"]);
    }

    fn remove_second_file_edit(trunk: &Path, holder: &Path) -> String {
        let id = claim_shared_files(trunk, holder, &BOTH_FILES);
        copy_both_file_edits(trunk, holder);
        commit(holder, SECOND_FILE, HELD_CONTENT);
        // Keep the copy on `copied-work` and remove it from main before the checkpoint.
        // `integrate_shared_history` merges `copied-work` after the checkpoint.
        GIT.run(trunk, ["branch", "copied-work"]);
        GIT.run(trunk, ["reset", "--keep", "HEAD^"]);
        id
    }

    fn prepare_side_copy(trunk: &Path, holder: &Path) -> String {
        commit(trunk, FIRST_FILE, HELD_CONTENT);
        GIT.run(trunk, ["branch", "side"]);
        change_line(trunk, FIRST_FILE, "old", "main work");
        GIT.run(holder, ["merge", "--ff-only", "main"]);
        let id = claim(holder, "tree:held", FIRST_RUN);
        let contents = fs::read_to_string(holder.join(FIRST_FILE)).expect("held file should read");
        let first = contents
            .replace("first", "first part")
            .replace("side", "temp");
        commit(holder, FIRST_FILE, &first);
        commit(
            holder,
            FIRST_FILE,
            &first.replace("temp", "side").replace("last", "last part"),
        );
        id
    }

    fn shared_checkpoint(history: SharedHistory) -> (Repository, String) {
        let (fixture, id) = checkpoint_before_integration(history);
        integrate_shared_history(fixture.trunk(), history);
        (fixture, id)
    }

    fn checkpoint_before_integration(history: SharedHistory) -> (Repository, String) {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let holder = &fixture.holder;
        let files = &[FIRST_FILE];
        let id = match history {
            SharedHistory::RemovesSecondFileEdit => remove_second_file_edit(trunk, holder),
            SharedHistory::SideCopiesFirstPart => prepare_side_copy(trunk, holder),
            SharedHistory::MainMergesRevert(_) => merge_reverted_copy(trunk, holder),
            SharedHistory::MainCopiesRevertedChangeAgain => {
                copy_reverted_change_again(trunk, holder)
            },
            SharedHistory::AmendsCopiedChange => amend_copied_change(trunk, holder),
            SharedHistory::RevertsCopiedChange(_) => revert_copied_change(trunk, holder),
            SharedHistory::SecondFile(history, _) => prepare_second_file(trunk, holder, history),
            SharedHistory::KeepsLine(method, _) => keep_line_in_merge(trunk, holder, method),
            SharedHistory::MovesEditOutsideScope(_) => {
                commit(trunk, "held/x.txt", "separate file\n");
                let id = claim_shared_files(trunk, holder, &BOTH_FILES);
                merge_older_main(trunk, holder, &[SECOND_FILE]);
                GIT.run(holder, ["mv", "held/x.txt", "held/y.txt"]);
                GIT.run(holder, ["commit", "-m", "rename x"]);
                change_line(holder, FIRST_FILE, "first", "new text of the holder");
                id
            },
            SharedHistory::Main => {
                let id = claim_shared_files(trunk, holder, files);
                merge_older_main(trunk, holder, files);
                commit_last_part(trunk, holder, files);
                id
            },
            SharedHistory::MainAndSide => {
                let id = claim_shared_files(trunk, holder, files);
                GIT.run(trunk, ["switch", "-c", "side"]);
                change_line(trunk, FIRST_FILE, "side", "side work");
                GIT.run(trunk, ["switch", "main"]);
                merge_older_main(trunk, holder, files);
                GIT.run(holder, ["merge", "-m", "holder takes side", "side"]);
                GIT.run(trunk, ["merge", "-m", "main takes side", "side"]);
                commit_last_part(trunk, holder, files);
                id
            },
            SharedHistory::SplitCopy => {
                let id = claim_shared_files(trunk, holder, &BOTH_FILES);
                merge_older_main(trunk, holder, &BOTH_FILES);
                commit_later_main_changes(trunk, &BOTH_FILES);
                for file in BOTH_FILES {
                    write(
                        holder,
                        file,
                        &HELD_CONTENT
                            .replace("old", "older main")
                            .replace("last", "last part"),
                    );
                }
                GIT.run(holder, ["commit", "-am", "both files"]);
                id
            },
            SharedHistory::MergedFirstPart
            | SharedHistory::SharedMergeDoesNotSeparate
            | SharedHistory::DropsFirstPart => {
                let id = claim_shared_files(trunk, holder, &BOTH_FILES);
                change_line(holder, FIRST_FILE, "first", "first part");
                GIT.run(holder, ["branch", "first-part"]);
                merge_older_main(trunk, holder, &BOTH_FILES);
                commit_last_part(trunk, holder, &BOTH_FILES);
                id
            },
            SharedHistory::MainMergesFirstPart => {
                let id = claim_shared_files(trunk, holder, files);
                change_line(holder, FIRST_FILE, "first", "first part");
                change_line(trunk, FIRST_FILE, "old", "older main");
                GIT.run(trunk, ["merge", "--no-edit", "holder"]);
                commit_last_part(trunk, holder, files);
                id
            },
            SharedHistory::SameFirstPart | SharedHistory::RemovedFirstPart => {
                let id = claim_shared_files(trunk, holder, files);
                change_line(holder, FIRST_FILE, "first", "first part");
                GIT.run(trunk, ["merge", "--ff-only", "holder"]);
                commit_last_part(trunk, holder, files);
                id
            },
            SharedHistory::SharedCopySurvivesTwoLaterChanges => {
                let id = claim_shared_files(trunk, holder, files);
                change_line(holder, FIRST_FILE, "first", "branch work");
                change_line(trunk, FIRST_FILE, "old", "older main");
                GIT.run(trunk, ["cherry-pick", "-x", "holder"]);
                GIT.run(holder, ["merge", "--no-edit", "main"]);
                // Keep the copy off main until the holder saves the checkpoint.
                GIT.run(trunk, ["reset", "--keep", "HEAD^"]);
                id
            },
        };
        fixtures::assert_reservation_open(&berth(holder, &["release", &id, "--json"], FIRST_RUN));
        (fixture, id)
    }

    #[track_caller]
    fn assert_named_commit_accepts(history: SharedHistory) {
        let (fixture, id) = shared_checkpoint(history);
        assert_named_tip_accepts(fixture.trunk(), &id);
    }

    #[track_caller]
    fn assert_named_tip_accepts(trunk: &Path, id: &str) {
        let named = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
        succeed(&integrate_as(trunk, id, named.trim()));
    }

    #[track_caller]
    fn assert_shared_history_releases_work(history: SharedHistory) {
        assert_named_commit_accepts(history);
        let (fixture, id) = shared_checkpoint(history);
        assert_board_stage(&fixture, &id, "released");
    }

    #[track_caller]
    fn assert_only_named_commit_accepts(history: SharedHistory) {
        assert_named_commit_accepts(history);
        let (fixture, id) = shared_checkpoint(history);
        for _ in 0..2 {
            let observed = assert_board_stage(&fixture, &id, "outstanding");
            assert_eq!(
                snapshot(&observed, &id)["merge_extent"]["status"],
                "protected",
                "{observed}"
            );
        }
    }

    #[test]
    fn shared_history_does_not_separate_equivalent_work() {
        assert_shared_history_releases_work(SharedHistory::Main);
    }

    #[test]
    fn shared_history_accepts_work_when_both_branches_merge_the_side_branch() {
        assert_shared_history_releases_work(SharedHistory::MainAndSide);
    }

    #[test]
    fn shared_history_accepts_a_copy_split_into_two_commits() {
        assert_shared_history_releases_work(SharedHistory::SplitCopy);
    }

    #[test]
    fn shared_history_accepts_a_merge_of_the_first_part_after_the_checkpoint() {
        assert_shared_history_releases_work(SharedHistory::MergedFirstPart);
    }

    #[test]
    fn shared_history_accepts_a_change_after_the_merge_of_the_first_part() {
        assert_shared_history_releases_work(SharedHistory::SharedMergeDoesNotSeparate);
    }

    #[test]
    fn shared_history_accepts_a_merge_of_the_first_part_before_the_checkpoint() {
        assert_shared_history_releases_work(SharedHistory::MainMergesFirstPart);
    }

    #[test]
    fn shared_history_accepts_a_copy_that_survives_two_later_changes() {
        assert_shared_history_releases_work(SharedHistory::SharedCopySurvivesTwoLaterChanges);
    }

    #[test]
    fn shared_history_accepts_a_fast_forward_to_the_first_part() {
        assert_shared_history_releases_work(SharedHistory::SameFirstPart);
    }

    #[test]
    fn a_pending_edit_after_a_proved_squash_needs_no_part_notice() {
        let fixture = Repository::with_trunk_requester();
        let holder = &fixture.holder;
        let trunk = fixture.trunk();
        let id = claim_shared_files(trunk, holder, &[FIRST_FILE]);
        change_line(holder, FIRST_FILE, "first", "earlier work");
        merge_older_main(trunk, holder, &[FIRST_FILE]);
        change_line(holder, FIRST_FILE, "earlier work", "final work");
        open_release(holder, &id);

        GIT.run(trunk, ["merge", "--squash", "holder"]);
        GIT.run(trunk, ["commit", "-m", "squash the phase"]);
        let contents = fs::read_to_string(holder.join(FIRST_FILE)).expect("read the held file");
        write(
            holder,
            FIRST_FILE,
            &contents.replace("last", "pending edit"),
        );
        let answer = open_release(holder, &id);
        let message = answer["message"].as_str().expect("release message");
        assert!(!message.contains("of commits"), "{message}");
        assert!(!message.contains("cannot repeat merge commit"), "{message}");
    }

    /// Commit the first part before the holder merges an earlier change from main.
    fn first_part_and_merge_of_main() -> (Repository, String) {
        let fixture = Repository::with_trunk_requester();
        let holder = &fixture.holder;
        let trunk = fixture.trunk();
        let id = claim_shared_files(trunk, holder, &[FIRST_FILE]);
        change_line(holder, FIRST_FILE, "first", "first part");
        merge_older_main(trunk, holder, &[FIRST_FILE]);
        (fixture, id)
    }

    #[test]
    fn release_names_the_missing_commits_after_a_merge_of_main() {
        let (fixture, id) = first_part_and_merge_of_main();
        let holder = &fixture.holder;
        let start = commit_of(holder, "HEAD");
        change_line(holder, FIRST_FILE, "last", "last part");
        let last = commit_of(holder, "HEAD");
        let saved = open_release(holder, &id);
        assert_eq!(saved["payload"]["data"]["status"], "checkpointed");
        assert_message_names(
            &saved,
            &[
                "The checkpoint is saved.",
                &format!("commits {start}..{last}"),
            ],
        );
        let answer = open_release(holder, &id);
        assert_message_names(
            &answer,
            &[&format!(
                "cargo-berth cannot prove that the integration target has the work of commits {}..{} of reservation {id}.",
                start.trim(),
                last.trim(),
            )],
        );
    }

    #[track_caller]
    fn assert_release_names_merge(merge_main: impl FnOnce(&Path, &Path)) {
        let fixture = Repository::with_trunk_requester();
        let holder = &fixture.holder;
        let trunk = fixture.trunk();
        let id = claim_shared_files(trunk, holder, &[FIRST_FILE]);
        merge_main(holder, trunk);
        let merge = GIT.stdout(holder, ["rev-parse", "HEAD"]);
        open_release(holder, &id);
        let answer = open_release(holder, &id);
        assert_message_names(
            &answer,
            &[&format!(
                "Git cannot repeat merge commit {} of reservation {id} with the same result in the reserved files, \
                 and cargo-berth cannot prove that the integration target has its work.",
                merge.trim(),
            )],
        );
    }

    #[test]
    fn release_names_the_merge_with_a_manual_change() {
        assert_release_names_merge(|holder, trunk| {
            change_line(holder, FIRST_FILE, "first", "first part");
            change_line(trunk, FIRST_FILE, "old", "older main");
            GIT.run(holder, ["merge", "--no-ff", "--no-commit", "main"]);
            change_line(holder, FIRST_FILE, "last", "manual merge edit");
        });
    }

    #[test]
    fn release_names_the_merge_that_kept_the_holder_line_after_a_conflict() {
        assert_release_names_merge(|holder, trunk| {
            change_line(holder, FIRST_FILE, "old", "holder line");
            change_line(trunk, FIRST_FILE, "old", "main line");
            GIT.run(holder, ["merge", "-X", "ours", "--no-edit", "main"]);
        });
    }

    #[test]
    fn a_phase_without_a_cut_still_needs_the_removed_first_part() {
        assert_shared_history_refused(SharedHistory::RemovedFirstPart);
    }

    // Main reaches the first part even when its merge keeps the tree of main.
    #[test]
    fn ancestry_proves_the_first_part_after_an_ours_merge_on_main() {
        assert_shared_history_releases_work(SharedHistory::DropsFirstPart);
    }

    #[track_caller]
    fn assert_shared_history_refused(history: SharedHistory) {
        let (fixture, id) = shared_checkpoint(history);
        let trunk = fixture.trunk();
        let named = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
        let refused = integrate_as(trunk, &id, named.trim());
        assert_eq!(refused.status.code(), Some(5), "{}", json(&refused));
        let observed = board(trunk);
        assert_eq!(
            snapshot(&observed, &id)["lifecycle"]["stage"],
            "outstanding",
            "{observed}"
        );
    }

    macro_rules! refused_histories {
        ($($name:ident => $history:expr),+ $(,)?) => {
            $(
                #[test]
                fn $name() {
                    assert_shared_history_refused($history);
                }
            )+
        };
    }

    refused_histories! {
        shared_history_kept_second_file_immediate => SharedHistory::SecondFile(SecondFileHistory::KeptInMerge, 0),
        shared_history_kept_second_file_two_later => SharedHistory::SecondFile(SecondFileHistory::KeptInMerge, 2),
        shared_history_restored_second_file_immediate => SharedHistory::SecondFile(SecondFileHistory::RestoredAfterMerge, 0),
        shared_history_restored_second_file_two_later => SharedHistory::SecondFile(SecondFileHistory::RestoredAfterMerge, 2),
        shared_history_restored_edited_file_immediate => SharedHistory::SecondFile(SecondFileHistory::EditedAndRestored, 0),
        shared_history_restored_edited_file_two_later => SharedHistory::SecondFile(SecondFileHistory::EditedAndRestored, 2),
        shared_history_third_parent_two_later => SharedHistory::SecondFile(SecondFileHistory::ThirdParentRemovesLine, 2),
        shared_history_target_squash_removes_line_immediate => SharedHistory::SecondFile(SecondFileHistory::RemovedByTargetSquash, 0),
        shared_history_reverts_copied_change_immediate => SharedHistory::RevertsCopiedChange(0),
        shared_history_reverts_copied_change_two_later => SharedHistory::RevertsCopiedChange(2),
        shared_history_main_merges_revert_one_later => SharedHistory::MainMergesRevert(1),
        shared_history_main_merges_revert_two_later => SharedHistory::MainMergesRevert(2),
        shared_history_manual_one_later => SharedHistory::KeepsLine(KeptLine::Manual, 1),
        shared_history_manual_two_later => SharedHistory::KeepsLine(KeptLine::Manual, 2),
        shared_history_ours_one_later => SharedHistory::KeepsLine(KeptLine::Ours, 1),
        shared_history_ours_two_later => SharedHistory::KeepsLine(KeptLine::Ours, 2),
        shared_history_rename_one_later => SharedHistory::MovesEditOutsideScope(1),
    }

    #[track_caller]
    fn removed_text_checkpoint(
        history: SharedHistory,
        file: &str,
        removed: &str,
    ) -> (Repository, String) {
        let (fixture, id) = shared_checkpoint(history);
        let trunk = fixture.trunk();
        let main = GIT.stdout(trunk, ["show", &format!("main:{file}")]);
        let holder = GIT.stdout(trunk, ["show", &format!("holder:{file}")]);
        assert!(main.lines().any(|line| line == removed), "{main}");
        assert!(!holder.lines().any(|line| line == removed), "{holder}");
        assert!(holder.lines().any(|line| line == "side"), "{holder}");
        (fixture, id)
    }

    // Main keeps the copy after one intervening commit.
    #[test]
    fn shared_history_resolve_revert_one_later_limit() {
        let (fixture, id) = removed_text_checkpoint(
            SharedHistory::RevertsCopiedChange(1),
            SECOND_FILE,
            "temporary change",
        );
        assert_named_tip_accepts(fixture.trunk(), &id);
    }

    // Main keeps the copy after one intervening commit.
    #[test]
    fn shared_history_board_revert_one_later_limit() {
        let (fixture, id) = removed_text_checkpoint(
            SharedHistory::RevertsCopiedChange(1),
            SECOND_FILE,
            "temporary change",
        );
        assert_board_stage(&fixture, &id, "released");
    }

    // Main keeps the copy when it merges the revert.
    #[test]
    fn shared_history_resolve_merged_revert_limit() {
        let (fixture, id) = removed_text_checkpoint(
            SharedHistory::MainMergesRevert(0),
            SECOND_FILE,
            "temporary change",
        );
        assert_named_tip_accepts(fixture.trunk(), &id);
    }

    // Main keeps the copy when it merges the revert.
    #[test]
    fn shared_history_board_merged_revert_limit() {
        let (fixture, id) = removed_text_checkpoint(
            SharedHistory::MainMergesRevert(0),
            SECOND_FILE,
            "temporary change",
        );
        assert_board_stage(&fixture, &id, "released");
    }

    // Main keeps the second edit after the holder removes it.
    #[test]
    fn shared_history_resolve_partial_revert_limit() {
        let (fixture, id) = removed_text_checkpoint(
            SharedHistory::RemovesSecondFileEdit,
            SECOND_FILE,
            "temporary change",
        );
        assert_named_tip_accepts(fixture.trunk(), &id);
    }

    // Main keeps the second edit after the holder removes it.
    #[test]
    fn shared_history_board_partial_revert_limit() {
        let (fixture, id) = removed_text_checkpoint(
            SharedHistory::RemovesSecondFileEdit,
            SECOND_FILE,
            "temporary change",
        );
        assert_board_stage(&fixture, &id, "released");
    }

    // Main keeps the removed line from the side branch.
    #[test]
    fn shared_history_resolve_side_copy_limit() {
        let (fixture, id) =
            removed_text_checkpoint(SharedHistory::SideCopiesFirstPart, FIRST_FILE, "temp");
        assert_named_tip_accepts(fixture.trunk(), &id);
    }

    // Main keeps the removed line from the side branch.
    #[test]
    fn shared_history_board_side_copy_limit() {
        let (fixture, id) =
            removed_text_checkpoint(SharedHistory::SideCopiesFirstPart, FIRST_FILE, "temp");
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn shared_history_merge_before_removal_protects_the_removal() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let holder = &fixture.holder;
        let id = claim_shared_files(trunk, holder, &BOTH_FILES);
        copy_both_file_edits(trunk, holder);
        GIT.run(holder, ["merge", "--no-edit", "main"]);
        commit(holder, SECOND_FILE, HELD_CONTENT);
        fixtures::assert_reservation_open(&berth(holder, &["release", &id, "--json"], FIRST_RUN));
        let observed = assert_board_stage(&fixture, &id, "outstanding");
        assert_eq!(
            snapshot(&observed, &id)["merge_extent"]["status"],
            "protected",
            "{observed}"
        );
        GIT.run(trunk, ["merge", "--no-ff", "--no-edit", "holder"]);
        let main = GIT.stdout(trunk, ["show", &format!("main:{SECOND_FILE}")]);
        assert!(
            !main.lines().any(|line| line == "temporary change"),
            "{main}"
        );
        assert_board_stage(&fixture, &id, "released");
    }

    // After the amendment, the copied text looks like another author's work on main.
    #[test]
    fn shared_history_amended_copy_no_gap_limit() {
        assert_shared_history_releases_work(SharedHistory::AmendsCopiedChange);
    }

    // Main made the last decision when it copied the change after the revert.
    #[test]
    fn shared_history_main_copies_a_reverted_change_again() {
        assert_shared_history_releases_work(SharedHistory::MainCopiesRevertedChangeAgain);
    }

    // This limit applies only when main has the holder commit that kept the line in its history.
    // Main removed the line during the merge. A later merge cannot restore it.
    #[test]
    fn shared_history_target_merge_removes_line_limit() {
        assert_shared_history_releases_work(SharedHistory::SecondFile(
            SecondFileHistory::RemovedByTargetMerge,
            1,
        ));
    }

    // `resolve --integrated-as` misses the line that the holder restored.
    // `board` keeps the reservation because the holder's merge extent still names a file.
    #[test]
    fn shared_history_manual_no_gap_limit() {
        assert_only_named_commit_accepts(SharedHistory::KeepsLine(KeptLine::Manual, 0));
    }

    // `resolve --integrated-as` misses the line that the holder kept with `merge -s ours`.
    // `board` keeps the reservation because the holder's merge extent still names a file.
    #[test]
    fn shared_history_ours_no_gap_limit() {
        assert_only_named_commit_accepts(SharedHistory::KeepsLine(KeptLine::Ours, 0));
    }

    // `resolve --integrated-as` misses the edit that replay moves outside the reservation.
    // `board` keeps the reservation because the holder's merge extent still names a file.
    #[test]
    fn shared_history_rename_no_gap_limit() {
        assert_only_named_commit_accepts(SharedHistory::MovesEditOutsideScope(0));
    }

    #[track_caller]
    fn assert_resolution_keeps_saved_commit(
        history: SharedHistory,
        main_file: &str,
        missing_line: &str,
    ) {
        let (fixture, id) = shared_checkpoint(history);
        let trunk = fixture.trunk();
        let saved = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        assert_named_tip_accepts(trunk, &id);
        assert_saved_commit_has_missing_line(trunk, &id, saved.trim(), main_file, missing_line);
        assert_board_stage(&fixture, &id, "released");
        assert_saved_commit_has_missing_line(trunk, &id, saved.trim(), main_file, missing_line);
    }

    #[test]
    fn shared_history_manual_resolution_keeps_the_saved_commit() {
        assert_resolution_keeps_saved_commit(
            SharedHistory::KeepsLine(KeptLine::Manual, 0),
            FIRST_FILE,
            "side",
        );
    }

    #[test]
    fn shared_history_rename_resolution_keeps_the_saved_commit() {
        assert_resolution_keeps_saved_commit(
            SharedHistory::MovesEditOutsideScope(0),
            "outside.txt",
            "new text of the holder",
        );
    }

    // After the holder resets to main, a saved ref keeps the commit with the restored line.
    #[test]
    fn shared_history_reset_holder_keeps_the_saved_commit() {
        let (fixture, id) = shared_checkpoint(SharedHistory::KeepsLine(KeptLine::Manual, 0));
        let saved = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        GIT.run(&fixture.holder, ["reset", "--hard", "main"]);
        for _ in 0..2 {
            assert_board_stage(&fixture, &id, "released");
        }
        assert_saved_commit_has_missing_line(
            fixture.trunk(),
            &id,
            saved.trim(),
            FIRST_FILE,
            "side",
        );
    }

    // A second reservation covers the moved file. A saved ref keeps the commit with the edit.
    #[test]
    fn shared_history_second_reservation_keeps_the_saved_commit() {
        let history = SharedHistory::MovesEditOutsideScope(0);
        let (fixture, id) = checkpoint_before_integration(history);
        let saved = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        let second = claim(&fixture.holder, "file:outside.txt", SECOND_RUN);
        integrate_shared_history(fixture.trunk(), history);
        for _ in 0..2 {
            let observed = assert_board_stage(&fixture, &id, "released");
            assert_eq!(
                snapshot(&observed, &second)["lifecycle"]["stage"],
                "active",
                "{observed}"
            );
        }
        assert_saved_commit_has_missing_line(
            fixture.trunk(),
            &id,
            saved.trim(),
            "outside.txt",
            "new text of the holder",
        );
    }

    #[track_caller]
    fn assert_saved_commit_has_missing_line(
        trunk: &Path,
        id: &str,
        saved: &str,
        main_file: &str,
        missing_line: &str,
    ) {
        let reference = format!("{}/{saved}", kept_work_ref(id));
        let target = GIT.stdout(trunk, ["show-ref", "--verify", "--hash", &reference]);
        assert_eq!(target.trim(), saved, "{reference}");
        let kept = GIT.stdout(trunk, ["show", &format!("{reference}:{FIRST_FILE}")]);
        let main = GIT.stdout(trunk, ["show", &format!("main:{main_file}")]);
        assert!(kept.lines().any(|line| line == missing_line), "{kept}");
        assert!(!main.lines().any(|line| line == missing_line), "{main}");
    }

    #[test]
    fn shared_history_parent_read_failure_keeps_the_reservation() {
        let (fixture, id) =
            assert_history_read_failure_keeps_reservation("*' rev-list --parents '*'^'*' ^'*");
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn shared_history_commit_list_failure_keeps_the_reservation() {
        let (fixture, id) =
            assert_history_read_failure_keeps_reservation("*' rev-list --full-history '*");
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn failed_replay_with_a_pending_file_names_the_command_and_keeps_the_reservation() {
        let (fixture, id) = shared_checkpoint(SharedHistory::MainAndSide);
        write(&fixture.holder, FIRST_FILE, "pending edit\n");
        let release = berth_with_git_fixture(
            fixture.trunk(),
            &["release", &id, "--json"],
            REAL_MERGE_REPLAY,
            "exit 128",
        );
        let answer = assert_release_answer(&release, RESERVATION_OPEN_EXIT_CODE, "open");
        let data = &answer["payload"]["data"];
        assert_eq!(data["status"], "outstanding");
        assert_eq!(data["pending_paths"], serde_json::json!([FIRST_FILE]));
        let message = answer["message"].as_str().expect("release message");
        for command in [
            "`git merge-tree`".to_owned(),
            format!("`cargo-berth release {id} --keep-work --why 'Keep the saved work'`"),
            format!("`cargo-berth release {id}`"),
        ] {
            assert_eq!(message.matches(command.as_str()).count(), 1, "{message}");
        }
        assert!(message.contains("`git merge-tree` failed"), "{message}");
    }

    #[test]
    fn shared_history_real_merge_failure_keeps_the_reservation() {
        let pattern = REAL_MERGE_REPLAY;
        let (fixture, id) = assert_history_read_failure_keeps_reservation(pattern);
        let trunk = fixture.trunk();
        let release =
            berth_with_git_fixture(trunk, &["release", &id, "--json"], pattern, "exit 128");
        let answer = assert_release_answer(&release, RESERVATION_UNJUDGED_EXIT_CODE, "open");
        let tip = GIT.stdout(trunk, ["rev-parse", "holder"]);
        let current = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
        assert_eq!(
            answer["message"],
            format!(
                "Reservation {id} remains outstanding. Git could not compare the scoped patches for {} and {}. `git merge-tree` failed. If it fails again after a retry, run `cargo-berth release {id} --keep-work --why 'Keep the saved work'`. This ends the reservation and keeps the work. No Git object is known to be missing. Run `cargo-berth release {id}` again.",
                tip.trim(),
                current.trim()
            )
        );
        assert_board_stage(&fixture, &id, "released");
    }

    #[track_caller]
    fn assert_history_read_failure_keeps_reservation(pattern: &str) -> (Repository, String) {
        let (fixture, id) = shared_checkpoint(SharedHistory::MainAndSide);
        let trunk = fixture.trunk();
        let named = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
        let refused = berth_with_git_fixture(
            trunk,
            &["resolve", &id, "--integrated-as", named.trim(), "--json"],
            pattern,
            "exit 128",
        );
        assert!(!refused.status.success(), "{}", json(&refused));
        let observed = berth_with_git_fixture(trunk, &["board", "--json"], pattern, "exit 128");
        succeed(&observed);
        assert_eq!(
            snapshot(&json(&observed), &id)["lifecycle"]["stage"],
            "outstanding"
        );
        (fixture, id)
    }

    #[test]
    fn integrated_as_with_partial_work_offers_retirement_only_for_an_absent_holder() {
        for absent in [false, true] {
            let fixture = Repository::with_trunk_requester();
            let trunk = fixture.trunk();
            let id = save_checkpoint_of(&fixture, "tree:held", &[FIRST_FILE, SECOND_FILE]);
            GIT.run(trunk, ["merge", "--ff-only", "holder~1"]);
            if absent {
                remove_holder(&fixture);
            }
            let named = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
            let refused = integrate_as(trunk, &id, named.trim());
            let answer = json(&refused);
            assert_eq!(refused.status.code(), Some(5), "{answer}");
            assert_message_names(
                &answer,
                &[
                    named.trim(),
                    "integration target commit that carries this work",
                ],
            );
            let message = answer["message"].as_str().expect("refusal message");
            assert_eq!(message.contains("--retire-orphan"), absent, "{answer}");
        }
    }

    #[track_caller]
    fn assert_absent_work_stays_open(trunk: &Path, id: &str, merge: &str) {
        let release = berth(trunk, &["release", id, "--json"], THIRD_RUN);
        assert_eq!(
            release.status.code(),
            Some(USAGE_ERROR_EXIT_CODE),
            "{}",
            json(&release)
        );
        let resolve = integrate_as(trunk, id, merge);
        assert!(!resolve.status.success(), "{}", json(&resolve));
        let observed = board(trunk);
        assert_eq!(
            snapshot(&observed, id)["lifecycle"]["stage"],
            "active",
            "{observed}"
        );
    }

    /// One path stands for two commits here, so the paths cannot show which commit is on the
    /// target. The record names the commit of the holder, which each program version expects.
    #[test]
    fn an_absent_holder_with_one_file_on_two_branches_needs_both_commits() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let _origin = push_to_new_origin(trunk);
        let (id, _, next) =
            work_on_two_branches(&fixture, "file:shared.rs", "shared.rs", "shared.rs");
        board(trunk);
        remove_holder(&fixture);

        let merge = merge_and_push(trunk, "holder");
        assert_absent_work_stays_open(trunk, &id, &merge);

        let merge = merge_and_push(trunk, "next");
        let resolved = integrate_as(trunk, &id, &merge);
        assert!(resolved.status.success(), "{}", json(&resolved));
        let record = fixtures::read_journal(trunk)
            .into_iter()
            .find(|event| event["op"] == "integrate_absent_holder")
            .expect("the integration record");
        assert_eq!(record["evidence"]["work_head"], next);
    }

    /// The recorded tip takes the place of the claim branch after a delete.
    #[test]
    fn an_absent_holder_needs_the_work_of_its_deleted_claim_branch() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let _origin = push_to_new_origin(trunk);
        let (id, left, _) =
            work_on_two_branches(&fixture, "tree:src", "src/left.rs", "src/next.rs");
        board(trunk);
        remove_holder(&fixture);
        GIT.run(trunk, ["branch", "-D", "holder"]);

        let merge = merge_and_push(trunk, "next");
        assert_absent_work_stays_open(trunk, &id, &merge);

        merge_and_push(trunk, &left);
        let released = berth(trunk, &["release", &id, "--json"], THIRD_RUN);
        assert!(released.status.success(), "{}", json(&released));
        assert_eq!(json(&released)["status"], "integrated");
    }

    /// The checkpoint names only one of the two commits.
    #[test]
    fn a_checkpoint_of_one_file_on_two_branches_waits_for_both_commits() {
        for merged_first in ["holder", "next"] {
            let fixture = Repository::with_trunk_requester();
            let trunk = fixture.trunk();
            let _origin = push_to_new_origin(trunk);
            let (id, ..) =
                work_on_two_branches(&fixture, "file:shared.rs", "shared.rs", "shared.rs");
            fixtures::assert_reservation_open(&berth(
                &fixture.holder,
                &["release", &id, "--json"],
                FIRST_RUN,
            ));
            remove_holder(&fixture);

            merge_and_push(trunk, merged_first);
            let open = berth(trunk, &["release", &id, "--json"], THIRD_RUN);
            fixtures::assert_reservation_open(&open);
            if merged_first == "holder" {
                assert_message_names(&json(&open), &["the later work of commit", "shared.rs"]);
            }
            let observed = board(trunk);
            assert_eq!(
                snapshot(&observed, &id)["lifecycle"]["stage"],
                "outstanding",
                "{merged_first}: {observed}"
            );
        }
    }

    /// Why the claim branch does not name the work of its holder.
    #[derive(Clone, Copy)]
    enum UnnamedWork {
        BranchMoved,
        BranchDeleted,
        BranchRenamed,
        OnSecondBranch,
        ClaimedDetached,
    }

    #[test]
    fn work_of_a_moved_claim_branch_is_not_found() {
        assert_unnamed_work_is_not_found(UnnamedWork::BranchMoved);
    }

    #[test]
    fn work_of_a_deleted_claim_branch_is_not_found() {
        assert_unnamed_work_is_not_found(UnnamedWork::BranchDeleted);
    }

    #[test]
    fn work_of_a_renamed_claim_branch_is_not_found() {
        assert_unnamed_work_is_not_found(UnnamedWork::BranchRenamed);
    }

    #[test]
    fn work_on_a_second_branch_is_not_found() {
        assert_unnamed_work_is_not_found(UnnamedWork::OnSecondBranch);
    }

    #[test]
    fn work_of_a_detached_claim_is_not_found() {
        assert_unnamed_work_is_not_found(UnnamedWork::ClaimedDetached);
    }

    /// The operations page names these limits. No cheap read finds the work of such a holder.
    #[track_caller]
    fn assert_unnamed_work_is_not_found(unnamed_work: UnnamedWork) {
        let fixture = Repository::new();
        let holder = &fixture.holder;
        let _origin = push_to_new_origin(fixture.trunk());
        match unnamed_work {
            UnnamedWork::BranchMoved
            | UnnamedWork::BranchDeleted
            | UnnamedWork::BranchRenamed
            | UnnamedWork::OnSecondBranch => {},
            UnnamedWork::ClaimedDetached => {
                GIT.run(holder, ["checkout", "--quiet", "--detach"]);
            },
        }
        claim(holder, "file:lost.rs", FIRST_RUN);
        match unnamed_work {
            UnnamedWork::OnSecondBranch => {
                GIT.run(holder, ["switch", "--quiet", "--create", "second"]);
            },
            UnnamedWork::BranchMoved
            | UnnamedWork::BranchDeleted
            | UnnamedWork::BranchRenamed
            | UnnamedWork::ClaimedDetached => {},
        }
        commit(holder, "lost.rs", "lost work\n");
        GIT.run(
            holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        match unnamed_work {
            UnnamedWork::BranchMoved => {
                GIT.run(holder, ["branch", "--force", "holder", "origin/main"]);
            },
            UnnamedWork::BranchDeleted => GIT.run(holder, ["branch", "-D", "holder"]),
            UnnamedWork::BranchRenamed => {
                GIT.run(holder, ["branch", "-m", "holder", "other"]);
            },
            UnnamedWork::OnSecondBranch | UnnamedWork::ClaimedDetached => {},
        }

        assert_allowed(&fixture.outsider, "file:lost.rs", SECOND_RUN);
    }

    /// Git finds a conflict between the claim branch and a later change of the squashed lines.
    #[test]
    fn a_removed_claim_branch_ends_a_squashed_claim() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let _origin = push_to_new_origin(trunk);
        let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
        commit(&fixture.holder, "merged.rs", "merged work\n");
        GIT.run(trunk, ["merge", "--quiet", "--squash", "holder"]);
        GIT.run(trunk, ["commit", "--quiet", "-m", "squash"]);
        commit(trunk, "merged.rs", "later work\n");
        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "origin/main"],
        );
        let waiting = board(trunk);
        assert_eq!(
            snapshot(&waiting, &id)["lifecycle"]["stage"],
            "active",
            "{waiting}"
        );

        GIT.run(trunk, ["branch", "-D", "holder"]);
        let landed = board(trunk);
        assert_eq!(
            snapshot(&landed, &id)["lifecycle"]["stage"],
            "released",
            "{landed}"
        );
    }

    fn checkpoint_gap_plan_hold() -> (Repository, String, String) {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        commit(trunk, "plan.md", "# Plan\n");
        GIT.run(&fixture.holder, ["merge", "--quiet", "--ff-only", "main"]);
        let phase = claim(&fixture.holder, "file:finished.rs", FIRST_RUN);
        commit(&fixture.holder, "finished.rs", "finished work\n");
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &phase, "--json"],
            FIRST_RUN,
        ));
        let edit = hook(
            &fixture.holder,
            "pre-tool-use",
            &serde_json::json!({
                "cwd": fixture.holder,
                "session_id": "first-session",
                "tool_name": "Edit",
                "tool_input": { "file_path": fixture.holder.join("plan.md") },
            }),
        );
        succeed(&edit);
        let id = fixtures::read_journal(trunk)
            .iter()
            .find(|event| event["source"]["kind"] == "plan_shrink")
            .and_then(|event| event["reservation_id"].as_str())
            .expect("the edit should create a plan hold")
            .to_owned();
        (fixture, phase, id)
    }

    #[test]
    fn an_empty_orphan_plan_hold_names_the_board_that_can_retire_it() {
        let (fixture, phase, id) = checkpoint_gap_plan_hold();
        let root = fixture.trunk();
        GIT.run_without_hooks(root, ["branch", "integration", "holder"]);
        succeed(&berth(
            &fixture.holder,
            &["retarget", &id, "--target", "integration", "--json"],
            FIRST_RUN,
        ));
        let clean = assert_board_stage(&fixture, &id, "active");
        assert_eq!(snapshot(&clean, &id)["merge_extent"]["status"], "empty");
        remove_holder(&fixture);
        assert_every_edit_refused(
            &fixture.outsider,
            "plan.md",
            &phase,
            &format!(
                "Reservation {id} has no worktree. Run `cargo-berth board` to check whether it can retire."
            ),
        );
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn accepting_held_files_transfers_a_plan_hold_to_the_next_phase() {
        let (fixture, _, hold) = checkpoint_gap_plan_hold();
        claim(&fixture.outsider, "file:other.rs", THIRD_RUN);
        commit(&fixture.holder, "plan.md", "# Revised plan\n");
        GIT.run(&fixture.holder, ["branch", "integration"]);
        succeed(&berth(
            &fixture.holder,
            &["retarget", &hold, "--target", "integration", "--json"],
            FIRST_RUN,
        ));
        let session = "director.phase-2";
        let run = |args: &[&str]| super::run_berth_with_session(&fixture.holder, args, session);
        let phase = run(&["claim", "file:plan.md", "--json"]);
        succeed(&phase);
        let lists_hold = |answer: &Value| {
            answer["payload"]["alerts"]
                .as_array()
                .expect("alerts")
                .iter()
                .any(|alert| {
                    alert["kind"] == "target_uncovered"
                        && alert["data"]["waiting_reservations"]
                            .as_array()
                            .expect("waiting reservations")
                            .iter()
                            .any(|id| id == hold.as_str())
                })
        };
        let phase = json(&phase);
        assert!(lists_hold(&phase), "{phase}");
        let claim = &phase["payload"]["data"];
        for key in ["session_mapping_publication", "marker_publication"] {
            assert_eq!(claim[key]["status"], "published");
        }
        let before = fixtures::read_journal(fixture.trunk());
        let releases_hold =
            |event: &Value| event["op"] == "release" && event["reservation_id"] == hold;
        assert!(!before.iter().any(releases_hold));
        let checked = run(&["check", "--accept-held", "file:plan.md", "--json"]);
        succeed(&checked);
        let checked = json(&checked);
        assert_eq!(
            checked["payload"]["data"]["acquisition"]["reservation_id"],
            claim["reservation_id"]
        );
        assert!(!lists_hold(&checked), "{checked}");
        let after = fixtures::read_journal(fixture.trunk());
        let release = after[before.len()..]
            .iter()
            .find(|event| releases_hold(event))
            .expect("the check must release the plan hold");
        assert_eq!(release["disposition"]["kind"], "kept_on_branch");
        assert_eq!(
            release["kept_work"],
            serde_json::json!({"kind": "hold_transfer"})
        );
    }

    /// A plan hold ends when its holder has a committed change of the plan. The change of another
    /// person must not count for the work that the holder left on its claim branch.
    #[test]
    fn a_plan_hold_waits_for_the_work_on_a_claim_branch_that_the_holder_left() {
        let (fixture, _, id) = checkpoint_gap_plan_hold();
        let trunk = fixture.trunk();
        commit(&fixture.holder, "plan.md", "# Plan as built\n");
        commit(trunk, "plan.md", "# Plan of another person\n");
        GIT.run(
            &fixture.holder,
            ["switch", "--quiet", "--create", "next", "main"],
        );

        let waiting = board(trunk);
        assert_eq!(
            snapshot(&waiting, &id)["lifecycle"]["stage"],
            "active",
            "{waiting}"
        );

        GIT.run(
            trunk,
            [
                "merge",
                "--quiet",
                "--no-edit",
                "--strategy-option=theirs",
                "holder",
            ],
        );
        let landed = board(trunk);
        assert_eq!(
            snapshot(&landed, &id)["lifecycle"]["stage"],
            "released",
            "{landed}"
        );
    }

    /// Without its claim branch, only the recorded head can show what an orphan did.
    #[test]
    fn an_orphan_without_its_branch_waits_for_a_remote_with_its_recorded_head() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let origin = push_to_new_origin(trunk);
        let before = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
        let id = claim(&fixture.holder, "file:recorded.rs", FIRST_RUN);
        commit(&fixture.holder, "recorded.rs", "recorded work\n");
        GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder"]);
        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        succeed(&berth(&fixture.holder, &["drift", "--json"], FIRST_RUN));
        orphan_holder(&fixture);
        GIT.run(trunk, ["branch", "-D", "holder"]);
        GIT.run(origin.path(), ["update-ref", "refs/heads/main", &before]);

        let lost = board(trunk);
        assert_eq!(
            snapshot(&lost, &id)["lifecycle"]["stage"],
            "active",
            "{lost}"
        );

        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        // The lost remote made the file protected again, so the end needs a command.
        succeed(&berth(trunk, &["release", &id, "--json"], THIRD_RUN));
        let landed = board(trunk);
        assert_eq!(
            snapshot(&landed, &id)["lifecycle"]["stage"],
            "released",
            "{landed}"
        );
    }

    #[test]
    fn a_remote_without_a_fetch_refspec_waits_for_an_explicit_fetch() {
        let (fixture, _origin, id) = unpushed_merge();
        let trunk = fixture.trunk();
        GIT.run(trunk, ["config", "--unset-all", "remote.origin.fetch"]);
        let fetch = "git fetch origin +main:refs/remotes/origin/main";

        assert_every_edit_refused(
            &fixture.outsider,
            "merged.rs",
            &id,
            &format!(
                "Reservation {id}: the local branch main contains this work, but origin/main is not confirmed to contain it. Push main. If origin already has the merge, run `{fetch}`. Then try again."
            ),
        );

        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        GIT.run(trunk, fetch.split(' ').skip(1));
        let landed = board(trunk);
        assert_eq!(
            snapshot(&landed, &id)["lifecycle"]["stage"],
            "released",
            "{landed}"
        );
    }

    #[test]
    fn a_missing_copy_of_the_remote_branch_keeps_the_file() {
        let (fixture, _origin, id) = unpushed_merge();
        GIT.run(
            fixture.trunk(),
            ["update-ref", "-d", "refs/remotes/origin/main"],
        );

        assert_every_edit_refused(
            &fixture.outsider,
            "merged.rs",
            &id,
            &format!(
                "Reservation {id}: a merge into main is not confirmed, because this repository has no copy of origin/main. Run `git fetch origin`, then try again."
            ),
        );
    }

    #[test]
    fn a_merge_on_the_remote_frees_the_file_after_a_fetch() {
        let fixture = Repository::new();
        let origin = push_to_new_origin(fixture.trunk());
        let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
        commit(&fixture.holder, "merged.rs", "merged work\n");
        GIT.run(
            &fixture.holder,
            ["push", "--quiet", "origin", "holder:main"],
        );
        GIT.run(
            fixture.trunk(),
            ["update-ref", "refs/remotes/origin/main", "main"],
        );
        assert_refused(&fixture.outsider, "file:merged.rs", SECOND_RUN, &id);

        GIT.run(fixture.trunk(), ["fetch", "--quiet", "origin"]);
        assert_allowed(&fixture.outsider, "file:merged.rs", SECOND_RUN);
        drop(origin);
    }

    #[test]
    fn a_deleted_remote_branch_names_the_commands_that_end_the_wait() {
        let merged = PushedMerge::new();
        GIT.run(
            merged.origin.path(),
            ["update-ref", "-d", "refs/heads/main"],
        );
        let id = &merged.id;
        let step = format!(
            "If the work goes to a different branch, run `cargo-berth retarget {id} --target <branch>`. If the work landed, run `cargo-berth resolve {id} --integrated-as <commit>`."
        );

        assert_message_line(
            &board(merged.fixture.trunk()),
            &format!(
                "No branch main exists on origin. Merged reservations on it stay open for now. {step}"
            ),
        );
        let open = assert_release_answer(
            &berth(
                &merged.fixture.holder,
                &["release", id, "--json"],
                FIRST_RUN,
            ),
            RESERVATION_OPEN_EXIT_CODE,
            "open",
        );
        assert_eq!(
            open["payload"]["data"]["reason"],
            serde_json::json!({"kind": "branch_missing"})
        );
        assert_message_line(
            &open,
            &format!("No branch main exists on origin. Reservation {id} stays open. {step}"),
        );
    }

    #[test]
    fn a_command_without_remote_reads_uses_the_local_copy() {
        let merged = PushedMerge::new();
        let trunk = merged.fixture.trunk();
        let merge = merged.tracked_commit();
        merged.move_remote(&merged.before);
        let command = |root: &Path, arguments: &[&str], run: &str| {
            berth_command(BERTH)
                .args(arguments)
                .current_dir(root)
                .env("CARGO_BERTH_RUN", run)
                .env("CARGO_BERTH_NO_REMOTE_READ", "1")
                .env_remove("CARGO_BERTH_SESSION_ID")
                .output()
                .expect("cargo-berth should run")
        };
        let unconfirmed = "The merge into the branch main is not confirmed, because CARGO_BERTH_NO_REMOTE_READ=1 permits no remote read.";
        let notice = format!(
            "{unconfirmed} Merged reservations on it stay open for now. To confirm the merge, run `cargo-berth board` without that variable."
        );

        let observed = command(trunk, &["board", "--json"], THIRD_RUN);
        succeed(&observed);
        assert_message_line(&json(&observed), &notice);
        let claimed = command(
            trunk,
            &["claim", "file:other.rs", "--run", THIRD_RUN, "--json"],
            THIRD_RUN,
        );
        succeed(&claimed);
        assert_message_line(&json(&claimed), &notice);
        let open = assert_release_answer(
            &command(
                &merged.fixture.holder,
                &["release", &merged.id, "--json"],
                FIRST_RUN,
            ),
            RESERVATION_OPEN_EXIT_CODE,
            "open",
        );
        assert_eq!(
            open["payload"]["data"]["reason"],
            serde_json::json!({"kind": "reads_disabled"})
        );
        assert_message_line(
            &open,
            &format!(
                "{unconfirmed} Reservation {id} stays open. To confirm the merge, run `cargo-berth release {id}` without that variable.",
                id = merged.id
            ),
        );

        assert_eq!(merged.tracked_commit(), merge, "a command read the remote");
        assert!(!merged.is_released());
    }

    #[test]
    fn no_hook_reads_the_remote() {
        let merged = PushedMerge::new();
        let trunk = merged.fixture.trunk();
        let merge = merged.tracked_commit();
        merged.move_remote(&merged.before);

        for (event, payload) in [
            (
                "session-start",
                serde_json::json!({"cwd": trunk, "source": "startup", "session_id": "reader"}),
            ),
            (
                "pre-tool-use",
                serde_json::json!({
                    "cwd": trunk,
                    "session_id": "reader",
                    "tool_name": "Edit",
                    "tool_input": { "file_path": trunk.join("edited.rs") },
                }),
            ),
            (
                "post-tool-use",
                serde_json::json!({
                    "cwd": trunk,
                    "session_id": "reader",
                    "tool_name": "Bash",
                    "tool_input": { "command": "true" },
                }),
            ),
        ] {
            let answer = hook(trunk, event, &payload);
            assert!(answer.status.success(), "{event}: {answer:?}");
            assert_eq!(merged.tracked_commit(), merge, "{event} read the remote");
        }
        assert!(!merged.is_released());
    }

    #[test]
    fn a_target_without_upstream_names_the_local_comparison() {
        let fixture = Repository::with_trunk_requester();
        let id = claim(&fixture.holder, "file:local.rs", FIRST_RUN);
        commit(&fixture.holder, "local.rs", "local work\n");
        let checkpoint = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&checkpoint);
        assert!(
            !json(&checkpoint)["message"]
                .to_string()
                .contains("no upstream")
        );
        GIT.run_without_hooks(
            fixture.trunk(),
            ["merge", "--quiet", "--no-ff", "-m", "local merge", "holder"],
        );

        let observed = board(fixture.trunk());
        assert_eq!(snapshot(&observed, &id)["lifecycle"]["stage"], "released");
        assert_message_line(
            &observed,
            "Branch main has no upstream. cargo-berth compared with the local branch only.",
        );
    }

    #[test]
    fn only_a_typed_command_with_a_merged_reservation_reads_the_remote() {
        let merged = PushedMerge::new();
        let trunk = merged.fixture.trunk();
        let merge = merged.tracked_commit();
        merged.move_remote(&merged.before);

        succeed(&berth(
            trunk,
            &["check", "file:other.rs", "--json"],
            THIRD_RUN,
        ));
        let drift = berth(trunk, &["drift", "--json"], THIRD_RUN);
        assert_ne!(drift.status.code(), Some(4), "{}", json(&drift));
        commit(trunk, "gate.rs", "a commit through the hooks\n");
        assert_eq!(
            merged.tracked_commit(),
            merge,
            "a hook or a check read the remote"
        );
        assert!(!merged.is_released());

        merged.move_remote(&merge);
        merged.assert_stage(&board(trunk), "released");
        merged.move_remote(&merged.before);
        board(trunk);
        assert_eq!(
            merged.tracked_commit(),
            merge,
            "no merged reservation needed the read"
        );
    }

    #[test]
    fn integrated_checkpoint_settles_while_a_live_reservation_protects_later_work() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:checkpoint.rs", FIRST_RUN);
        commit(&fixture.holder, "checkpoint.rs", "checkpoint C\n");
        let checkpoint = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        let live = claim(&fixture.holder, "file:later.rs", SECOND_RUN);
        commit(&fixture.holder, "later.rs", "commit D\n");
        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--ff-only", &checkpoint],
        );

        let settled = board(fixture.trunk());
        let reservation = snapshot(&settled, &id);
        assert_eq!(reservation["lifecycle"]["stage"], "released");
        assert_eq!(
            reservation["lifecycle"]["disposition"]["kind"],
            "integrated"
        );
        let release = fixtures::read_journal(fixture.trunk())
            .into_iter()
            .find(|event| event["reservation_id"] == id && event["op"] == "release")
            .expect("reconciliation should release the integrated checkpoint");
        assert_eq!(release["source"], "reconciliation");
        assert_eq!(snapshot(&settled, &live)["lifecycle"]["stage"], "active");
        assert_refused(&fixture.outsider, "file:later.rs", THIRD_RUN, &live);
    }

    #[test]
    fn kept_branch_work_releases_an_outstanding_hold_and_its_capacity() {
        let fixture = Repository::new();
        limit_to_one_reservation(&fixture);
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "work for a later phase\n");
        let tip = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        let checkpoint = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&checkpoint);
        assert_eq!(json(&checkpoint)["status"], "outstanding");
        assert_refused(&fixture.outsider, "file:branch.rs", SECOND_RUN, &id);
        let release = berth(
            &fixture.holder,
            &[
                "release",
                &id,
                "--keep-work",
                "--why",
                "continue in phase 40",
                "--json",
            ],
            FIRST_RUN,
        );
        succeed(&release);
        let released = json(&release);
        assert_eq!(released["status"], "released");
        assert_eq!(
            released["payload"]["data"]["disposition"],
            serde_json::json!({
                "kind": "kept_on_branch", "evidence": "continue in phase 40"
            })
        );
        assert_eq!(GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]), tip);
        assert_eq!(
            fs::read_to_string(fixture.holder.join("branch.rs")).expect("kept work"),
            "work for a later phase\n"
        );
        let observed = board(fixture.trunk());
        assert_eq!(
            snapshot(&observed, &id)["lifecycle"]["disposition"],
            released["payload"]["data"]["disposition"]
        );
        assert_allowed(&fixture.outsider, "file:branch.rs", SECOND_RUN);
        fs::remove_file(fixture.trunk().join(PROJECTION)).expect("discard derived projection");
        let replayed = board(fixture.trunk());
        assert_eq!(
            snapshot(&replayed, &id)["lifecycle"],
            snapshot(&observed, &id)["lifecycle"]
        );
    }

    #[test]
    fn active_kept_work_requires_a_nonempty_bounded_reason_without_a_checkpoint() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        let oversized = "x".repeat(16_384);
        for reason in [oversized.as_str(), "   "] {
            let before = fixtures::read_journal(fixture.trunk());
            let refused = berth(
                &fixture.holder,
                &["release", &id, "--keep-work", "--why", reason, "--json"],
                FIRST_RUN,
            );
            assert!(!refused.status.success());
            assert_eq!(json(&refused)["status"], "invalid_input");
            assert!(
                fixtures::read_journal(fixture.trunk())
                    .iter()
                    .all(|event| event["op"] != "release" || event["reservation_id"] != id)
            );
            assert!(fixtures::read_journal(fixture.trunk()).starts_with(&before));
            assert!(
                !GIT.output(
                    fixture.trunk(),
                    ["show-ref", "--verify", "--quiet", &kept_work_ref(&id)]
                )
                .status
                .success(),
                "rejected release must leave no kept-tip ref"
            );
        }
        let release = berth(
            &fixture.holder,
            &[
                "release",
                &id,
                "--keep-work",
                "--why",
                "  next phase  ",
                "--json",
            ],
            FIRST_RUN,
        );
        succeed(&release);
        let observed = board(fixture.trunk());
        assert_eq!(
            snapshot(&observed, &id)["lifecycle"]["disposition"],
            serde_json::json!({"kind":"kept_on_branch", "evidence":"next phase"})
        );
        assert!(
            fixtures::read_journal(fixture.trunk())
                .iter()
                .all(|event| event["op"] != "checkpoint" || event["reservation_id"] != id)
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    fn release_counts_work_on_the_claim_branch_after_the_target_moves() {
        let fixture = Repository::with_trunk_requester();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "holder work\n");
        GIT.run(&fixture.holder, ["switch", "--detach", "main"]);
        board(fixture.trunk());
        // The initial key omits the previous claim branch, so the board compares the group again.
        succeed(&measured_call(
            fixture.trunk(),
            &["board", "--json"],
            THIRD_RUN,
        ));
        assert_eq!(
            super::slow_record(fixture.trunk())["holder_groups"],
            json!({"target_only": 0, "unchanged": 1, "other": 0})
        );
        commit(fixture.trunk(), "target.rs", "target work\n");
        // The holder leaves its work on the claim branch. Its new HEAD equals the target.
        GIT.run(&fixture.holder, ["switch", "--detach", "main"]);
        succeed(&measured_call(
            &fixture.holder,
            &[
                "release",
                &id,
                "--abandon",
                "--why",
                "discard draft",
                "--json",
            ],
            FIRST_RUN,
        ));

        let record = super::slow_record(fixture.trunk());
        assert_eq!(
            record["holder_groups"],
            serde_json::json!({"target_only": 0, "unchanged": 0, "other": 1, "outside_request": 0})
        );
        let purposes = &record["merge_tree_by_purpose"];
        assert!(
            purposes
                .as_object()
                .is_some_and(|entries| entries.len() == 1)
        );
        let requests = &purposes["previous_claim"]["merge_tree_requests"];
        assert_eq!(*requests, 1);
        assert_eq!(requests, &record["merge_tree_requests"]);
    }

    #[test]
    fn release_abandon_records_discarded_work() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        let release = berth(
            &fixture.holder,
            &[
                "release",
                &id,
                "--abandon",
                "--why",
                "discarded draft",
                "--json",
            ],
            FIRST_RUN,
        );
        succeed(&release);
        assert_eq!(
            json(&release)["payload"]["data"]["disposition"],
            serde_json::json!({"kind":"abandoned", "evidence":"discarded draft"})
        );
    }

    #[test]
    fn release_of_merged_checkpoint_frees_its_slot_without_taking_later_work() {
        std::thread::scope(|scope| {
            let rows = [
                (
                    "01a1e826",
                    TRUNK_CHECKPOINT_WITH_LATER_WORK,
                    "main",
                    "release",
                ),
                (
                    "01a1e968",
                    CHECKPOINT_WITH_LATER_WORK,
                    "integration",
                    "release",
                ),
                (
                    "self-release",
                    TRUNK_CHECKPOINT_WITH_LATER_WORK,
                    "main",
                    "board",
                ),
            ];
            let workers = rows.map(|(case, template, target, command)| {
                scope.spawn(move || {
                    assert_merged_checkpoint_frees_slot(case, template, target, command);
                })
            });
            for worker in workers {
                worker.join().expect("checkpoint case should pass");
            }
        });
    }

    fn assert_merged_checkpoint_frees_slot(
        case: &str,
        template: LedgerTemplate,
        target: &str,
        command: &str,
    ) {
        let (repo, id, checkpoint) = checkpoint_fixture(template);
        let root = repo.root();
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let target_checkout = if target == "main" {
            root
        } else {
            &repo.integration
        };
        repo.git_without_hooks(
            target_checkout,
            &["merge", "--quiet", "--ff-only", &checkpoint],
        );

        if case == "01a1e826" {
            write(
                root,
                super::CONFIGURATION_PATH,
                "trunk = \"main\"\nmaximum_reservations = 1\n",
            );
        }
        if command == "release" {
            let released = repo.run(&holder, &["release", &id, "--json"]);
            succeed(&released);
            assert_eq!(
                json(&released)["payload"]["data"]["status"],
                "released",
                "{case}"
            );
        } else {
            let observed = repo.board();
            assert_eq!(
                snapshot(&observed, &id)["lifecycle"]["stage"],
                "released",
                "{case}"
            );
        }

        let journal = fixtures::read_journal(root);
        let operations = journal.iter().filter(|event| event["reservation_id"] == id);
        let checkpoint_event = operations
            .clone()
            .find(|event| event["op"] == "checkpoint")
            .expect("release should record the checkpoint");
        assert_eq!(checkpoint_event["protected_tip"], checkpoint, "{case}");
        assert!(
            operations.clone().all(|event| event["op"] != "resnapshot"),
            "{case}"
        );
        let releases = operations
            .filter(|event| event["op"] == "release")
            .collect::<Vec<_>>();
        assert_eq!(releases.len(), 1, "{case}");
        assert_eq!(releases[0]["source"], "reconciliation", "{case}");
        assert_eq!(releases[0]["disposition"]["kind"], "integrated", "{case}");
        if case == "01a1e826" {
            claim(root, "file:new.rs", THIRD_RUN);
        }
    }

    #[test]
    fn first_release_uses_merged_work_before_the_next_phase() {
        let (repo, id, checkpoint) = checkpoint_fixture(ACTIVE_BEFORE_LATER_PHASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        repo.git(repo.root(), &["merge", "--quiet", "--ff-only", &checkpoint]);
        let released = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        succeed(&released);
        assert_eq!(json(&released)["payload"]["data"]["status"], "released");
        let journal = fixtures::read_journal(repo.root());
        let kept = journal
            .iter()
            .find(|event| event["op"] == "checkpoint" && event["reservation_id"] == id)
            .expect("release should record a checkpoint");
        assert_eq!(kept["protected_tip"], checkpoint);
        write(
            repo.root(),
            super::CONFIGURATION_PATH,
            "trunk = \"main\"\nmaximum_reservations = 2\n",
        );
        claim(repo.root(), "file:new.rs", THIRD_RUN);
    }

    /// Check that the exit code of `release` and the `exit_code` field of its JSON are `exit_code`,
    /// and that `payload.reservation_state` is `state`.
    #[track_caller]
    fn assert_release_answer(release: &Output, exit_code: i32, state: &str) -> Value {
        let response = json(release);
        assert_eq!(release.status.code(), Some(exit_code), "{response}");
        assert_eq!(response["exit_code"], exit_code, "{response}");
        assert_eq!(
            response["payload"]["reservation_state"], state,
            "{response}"
        );
        response
    }

    #[test]
    fn one_release_proves_a_squash_after_a_merge_of_main() {
        let (fixture, id) = first_part_and_merge_of_main();
        let holder = &fixture.holder;
        let trunk = fixture.trunk();
        change_line(holder, FIRST_FILE, "last", "last part");
        commit(holder, "additional.rs", "accepted work\n");
        GIT.run(trunk, ["merge", "--squash", "holder"]);
        GIT.run(trunk, ["commit", "-m", "squash the phase"]);

        let release = berth(holder, &["release", &id, "--json"], FIRST_RUN);
        let answer = assert_release_answer(&release, 0, "ended_now");
        assert_eq!(answer["payload"]["data"]["status"], "released");
        assert_message_names(&answer, &["ended while this release ran.", "additional.rs"]);
    }

    fn merge_work(fixture: &Repository, branch: &str) {
        GIT.run_without_hooks(fixture.trunk(), ["merge", "--no-ff", "-m", "merge", branch]);
    }

    fn assert_one_notice(answer: &Value, notice: &str) {
        assert_message_line(answer, notice);
        let message = answer["message"].as_str().expect("message");
        assert_eq!(message.matches(notice).count(), 1, "{answer}");
    }

    #[test]
    fn a_release_that_ends_keeps_the_message_for_another_reservation() {
        let fixture = Repository::new();
        let (earlier, later) = land_checkpoint_before_later_work(&fixture);
        assert_board_stage(&fixture, &earlier, "released");
        let id = claim(&fixture.outsider, "file:new.rs", FIRST_RUN);
        commit(&fixture.outsider, "new.rs", "new work\n");
        merge_work(&fixture, "outsider");
        delete_claim_branch(&fixture.holder);

        let release = berth(&fixture.outsider, &["release", &id, "--json"], FIRST_RUN);
        let answer = assert_release_answer(&release, 0, "ended_now");
        let notice = format!("no proof of commit {later}");
        assert_one_notice(&answer, &notice);
        assert!(
            !board(fixture.trunk())["message"]
                .as_str()
                .expect("message")
                .contains(&notice)
        );
    }

    #[test]
    fn two_passes_give_one_notice_for_another_unread_target() {
        let (fixture, origin, earlier) = unpushed_merge();
        open_release(&fixture.holder, &earlier);
        let id = claim(&fixture.outsider, "file:new.rs", SECOND_RUN);
        commit(&fixture.outsider, "new.rs", "new work\n");
        GIT.run(fixture.trunk(), ["push", "--quiet", "origin", "main"]);
        drop(origin);

        let release = berth(&fixture.outsider, &["release", &id, "--json"], SECOND_RUN);
        let answer = assert_release_answer(&release, RESERVATION_OPEN_EXIT_CODE, "open");
        assert_eq!(answer["payload"]["data"]["status"], "checkpointed");
        assert_one_notice(&answer, UNREAD_MAIN);
    }

    #[test]
    fn a_failed_remote_read_keeps_the_saved_checkpoint() {
        let (fixture, origin, id) = unpushed_merge();
        drop(origin);
        let saved = open_release(&fixture.holder, &id);
        assert_eq!(saved["payload"]["data"]["status"], "checkpointed");
        assert_message_names(
            &saved,
            &[
                "The checkpoint is saved.",
                "could not find out if the integration target has the work of the checkpoint",
                UNREAD_MAIN,
                &format!("cargo-berth release {id}"),
            ],
        );
    }

    #[test]
    fn a_missing_target_keeps_the_saved_checkpoint() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        GIT.run(trunk, ["branch", "integration"]);
        GIT.run(
            trunk,
            ["config", "branch.holder.cargoBerthTarget", "integration"],
        );
        let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
        commit(&fixture.holder, "merged.rs", "work\n");
        GIT.run(trunk, ["branch", "-D", "integration"]);

        let saved = open_release(&fixture.holder, &id);
        assert_eq!(saved["payload"]["data"]["status"], "checkpointed");
        assert_message_names(
            &saved,
            &[
                "The checkpoint is saved.",
                &format!(
                    "integration does not exist, so main at {} judges it.",
                    short_commit(trunk, "main")
                ),
                "Pending paths: merged.rs.",
            ],
        );
        assert!(
            saved["payload"]["alerts"]
                .as_array()
                .expect("alerts")
                .iter()
                .any(|alert| {
                    alert["kind"] == "target_missing"
                        && alert["data"]["reservation_id"] == id
                        && alert["data"]["commands"][0]
                            == format!("cargo-berth retarget {id} --target <branch>")
                }),
            "{saved}"
        );
    }

    #[cfg(debug_assertions)]
    mod release_passes {
        use std::fs;
        use std::io::Read as _;
        use std::path::Path;
        use std::process::Output;
        use std::process::Stdio;

        use serde_json::json;
        use tempfile::tempdir;

        use super::BERTH;
        use super::Repository;
        use super::assert_message_names;
        use super::assert_release_answer;
        use super::berth;
        use super::claim;
        use super::commit;
        use super::commit_of;
        use super::hook;
        use super::merge_work;
        use super::recorded_checkpoint_tip;
        use super::succeed;
        use crate::JOURNAL_PATH;
        use crate::LOCK_CONTENTION_TOLERANCE_ENVIRONMENT;
        use crate::MUTATION_LOCK_READY_ENVIRONMENT;
        use crate::fixtures;
        use crate::fixtures::FIRST_RUN;
        use crate::fixtures::FixtureCommand;
        use crate::fixtures::RESERVATION_OPEN_EXIT_CODE;
        use crate::git::TestProcessGroup;
        use crate::hold_ledger;
        use crate::integration_templates;

        const RELEASE_PASSES_ENVIRONMENT: &str = "CARGO_BERTH_TEST_RELEASE_PASSES";

        fn traced_release(holder: &Path, id: &str) -> FixtureCommand {
            let mut command =
                integration_templates::berth_for_run(holder, &["release", id, "--json"], FIRST_RUN);
            command.env(RELEASE_PASSES_ENVIRONMENT, "1");
            command
        }

        fn pending_work() -> (Repository, String) {
            let fixture = Repository::new();
            let id = claim(&fixture.holder, "file:merged.rs", FIRST_RUN);
            commit(&fixture.holder, "merged.rs", "first commit\n");
            (fixture, id)
        }

        /// Start a release. Wait for the first byte from `signal_completed_pass`.
        /// The test controls the next pass through stdin.
        fn start_release_until_first_pass(
            fixture: &Repository,
            id: &str,
            command: &mut FixtureCommand,
        ) -> TestProcessGroup {
            let mut release = TestProcessGroup::spawn(
                command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )
            .expect("start release");
            let mut signal = [0];
            release
                .child_mut()
                .stderr
                .as_mut()
                .expect("release trace")
                .read_exact(&mut signal)
                .expect("first pass");
            assert_eq!(&signal, b"P");
            assert_eq!(
                recorded_checkpoint_tip(fixture.trunk(), id),
                commit_of(&fixture.holder, "HEAD")
            );
            release
        }

        fn paused_release() -> (Repository, String, TestProcessGroup) {
            let (fixture, id) = pending_work();
            let release = start_release_until_first_pass(
                &fixture,
                &id,
                &mut traced_release(&fixture.holder, &id),
            );
            (fixture, id, release)
        }

        fn finish(release: TestProcessGroup) -> Output {
            let output = release.wait_with_output().expect("finish release");
            assert_eq!(output.stderr.as_slice(), b"P", "{output:?}");
            output
        }

        #[test]
        fn a_commit_between_passes_moves_the_tip_once_without_a_third_pass() {
            let (fixture, id, release) = paused_release();
            commit(&fixture.holder, "merged.rs", "second commit\n");
            let answer =
                assert_release_answer(&finish(release), RESERVATION_OPEN_EXIT_CODE, "open");
            assert_eq!(answer["payload"]["data"]["status"], "resnapshotted");
            assert_eq!(
                answer["payload"]["data"]["protected_tip"],
                commit_of(&fixture.holder, "HEAD")
            );
            assert_message_names(
                &answer,
                &[
                    "New commits",
                    "did not compare",
                    &format!("cargo-berth release {id}"),
                ],
            );
        }

        #[test]
        fn a_later_release_uses_the_checkpoint_after_a_stop() {
            let (fixture, id, mut release) = paused_release();
            release.child_mut().kill().expect("stop release");
            assert!(
                !release
                    .wait_with_output()
                    .expect("collect release")
                    .status
                    .success()
            );
            let trunk = fixture.trunk();
            assert_eq!(
                recorded_checkpoint_tip(trunk, &id),
                commit_of(trunk, &format!("refs/cargo-berth/reservations/{id}"))
            );
            assert_release_after_merge(&fixture, &id);
        }

        fn assert_release_after_merge(fixture: &Repository, id: &str) {
            merge_work(fixture, "holder");
            let later = berth(&fixture.holder, &["release", id, "--json"], FIRST_RUN);
            assert_release_answer(&later, 0, "ended_now");
        }

        fn end_with_hook(fixture: &Repository, id: &str) {
            merge_work(fixture, "holder");
            let trunk = fixture.trunk();
            succeed(&hook(
                trunk,
                "session-start",
                &json!({"cwd": trunk, "source": "startup", "session_id": "reader"}),
            ));
            assert!(
                fixtures::read_journal(trunk)
                    .iter()
                    .any(|event| event["op"] == "release" && event["reservation_id"] == id)
            );
        }

        fn assert_ended_during_release(release: TestProcessGroup, id: &str) {
            let answer = assert_release_answer(&finish(release), 0, "ended_now");
            assert_message_names(
                &answer,
                &[&format!(
                    "Reservation {id} ended while this release ran. The work reached its integration target."
                )],
            );
        }

        #[test]
        fn a_release_reports_the_end_that_a_hook_recorded_between_passes() {
            let (fixture, id, release) = paused_release();
            end_with_hook(&fixture, &id);
            assert_ended_during_release(release, &id);
        }

        #[test]
        fn a_failed_journal_read_after_the_checkpoint_leaves_the_state_unknown() {
            let (fixture, _, release) = paused_release();
            fs::write(fixture.trunk().join(JOURNAL_PATH), b"not-json\n")
                .expect("break the fixture journal");
            let answer = assert_release_answer(&finish(release), 4, "unknown");
            assert_message_names(&answer, &["The checkpoint is saved.", "state is unknown"]);
        }

        #[test]
        fn a_busy_second_pass_reads_the_release_that_a_hook_recorded() {
            let (fixture, id, release) = paused_release();
            end_with_hook(&fixture, &id);
            let _lock = hold_ledger(fixture.trunk());
            assert_ended_during_release(release, &id);
        }

        #[test]
        fn a_held_lock_blocks_two_releases_and_a_retry_compares_the_only_checkpoint() {
            let (fixture, id) = pending_work();
            let mut command = traced_release(&fixture.holder, &id);
            command.env(LOCK_CONTENTION_TOLERANCE_ENVIRONMENT, "25");
            let release = start_release_until_first_pass(&fixture, &id, &mut command);
            let lock = hold_ledger(fixture.trunk());
            let other = TestProcessGroup::spawn(
                fixtures::berth_command(BERTH)
                    .current_dir(&fixture.holder)
                    .args(["release", &id, "--json"])
                    .env(LOCK_CONTENTION_TOLERANCE_ENVIRONMENT, "0")
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )
            .expect("second release");
            let saved = assert_release_answer(&finish(release), RESERVATION_OPEN_EXIT_CODE, "open");
            assert_message_names(&saved, &["ledger lock"]);
            let failed = other.wait_with_output().expect("other release");
            assert_eq!(failed.status.code(), Some(6), "{failed:?}");
            drop(lock);
            let retry = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
            let answer = assert_release_answer(&retry, RESERVATION_OPEN_EXIT_CODE, "open");
            assert_eq!(answer["payload"]["data"]["status"], "outstanding");
            assert_eq!(
                fixtures::read_journal(fixture.trunk())
                    .iter()
                    .filter(|event| event["op"] == "checkpoint" && event["reservation_id"] == id)
                    .count(),
                1
            );
        }

        #[test]
        fn a_busy_second_pass_tries_once_and_gives_one_command() {
            let (fixture, id) = pending_work();
            let log = tempdir().expect("lock log");
            let waits = log.path().join("waits");
            let attempts = waits.with_extension("acquisitions");
            let mut command = traced_release(&fixture.holder, &id);
            command
                .env(MUTATION_LOCK_READY_ENVIRONMENT, &waits)
                .env(LOCK_CONTENTION_TOLERANCE_ENVIRONMENT, "25");
            let release = start_release_until_first_pass(&fixture, &id, &mut command);
            fs::write(&attempts, "").expect("clear first pass attempts");
            let lock = hold_ledger(fixture.trunk());
            let saved = assert_release_answer(&finish(release), RESERVATION_OPEN_EXIT_CODE, "open");
            assert_eq!(saved["payload"]["data"]["status"], "checkpointed");
            assert_message_names(
                &saved,
                &[
                    "could not find out if the integration target has the work of the checkpoint",
                    "ledger lock",
                    &format!("cargo-berth release {id}"),
                ],
            );
            let message = saved["message"].as_str().expect("message");
            assert!(!message.contains("Timed out waiting"), "{message}");
            assert_eq!(message.matches("`cargo-berth ").count(), 1, "{message}");
            assert!(!waits.exists());
            assert_eq!(
                fs::read_to_string(attempts).expect("lock attempts"),
                "acquire\n"
            );
            drop(lock);
            assert_release_after_merge(&fixture, &id);
        }

        #[test]
        fn an_unchanged_open_checkpoint_needs_only_one_pass() {
            let (fixture, id) = pending_work();
            let mut command = traced_release(&fixture.holder, &id);
            let saved = command.output().expect("save checkpoint");
            assert_release_answer(&saved, RESERVATION_OPEN_EXIT_CODE, "open");
            assert_eq!(saved.stderr.as_slice(), b"PP");
            let again = command.output().expect("compare checkpoint");
            let answer = assert_release_answer(&again, RESERVATION_OPEN_EXIT_CODE, "open");
            assert_eq!(answer["payload"]["data"]["status"], "outstanding");
            assert_eq!(again.stderr.as_slice(), b"P");
        }

        #[test]
        fn keeping_work_and_repeating_an_ended_release_each_take_one_pass() {
            let (fixture, id) = pending_work();
            let keep = traced_release(&fixture.holder, &id)
                .args(["--keep-work", "--why", "later"])
                .output()
                .expect("keep work");
            let kept = assert_release_answer(&keep, 0, "ended_now");
            assert_eq!(
                kept["payload"]["data"]["disposition"]["kind"],
                "kept_on_branch"
            );
            assert_eq!(keep.stderr.as_slice(), b"P");
            let again = traced_release(&fixture.holder, &id)
                .output()
                .expect("repeat release");
            assert_release_answer(&again, 0, "already_ended");
            assert_eq!(again.stderr.as_slice(), b"P");
        }
    }

    #[test]
    fn release_that_saves_a_checkpoint_exits_with_the_open_code() {
        let (repo, id, _) = checkpoint_fixture(ACTIVE_BEFORE_LATER_PHASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);

        let saved = measured_call(&holder, &["release", &id, "--json"], FIRST_RUN);
        #[cfg(debug_assertions)]
        super::assert_repeat(repo.root(), "ReleaseCheckpoint");
        let saved = assert_release_answer(&saved, RESERVATION_OPEN_EXIT_CODE, "open");
        assert_eq!(saved["payload"]["data"]["status"], "checkpointed");
        assert!(saved["payload"].get("cause").is_none(), "{saved}");
    }

    #[test]
    fn release_exits_zero_when_the_reservation_ends_and_after_it_ended() {
        let (repo, id, checkpoint) = checkpoint_fixture(ACTIVE_BEFORE_LATER_PHASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        repo.git(repo.root(), &["merge", "--quiet", "--ff-only", &checkpoint]);

        let ended = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        assert_release_answer(&ended, 0, "ended_now");
        let again = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        assert_release_answer(&again, 0, "already_ended");
    }

    /// Release a reservation that ended without Git evidence, and check that its journal records do
    /// not change. The same command can record an observation of another reservation.
    #[track_caller]
    fn assert_ended_without_evidence(trunk: &Path, checkout: &Path, id: &str, disposition: &str) {
        let records = || {
            fixtures::read_journal(trunk)
                .into_iter()
                .filter(|event| event.to_string().contains(id))
                .collect::<Vec<_>>()
        };
        let before = records();
        let again = berth(checkout, &["release", id, "--json"], FIRST_RUN);
        let again = assert_release_answer(&again, 0, "already_ended");
        assert_eq!(again["status"], "released", "{again}");
        let data = &again["payload"]["data"];
        assert_eq!(data["status"], "already_settled", "{again}");
        assert_eq!(data["disposition"]["kind"], disposition, "{again}");
        assert!(data.get("evidence").is_none(), "{again}");
        assert_eq!(records(), before, "{again}");
    }

    #[test]
    fn release_exits_zero_after_a_disposition_and_refuses_a_second_one() {
        let fixture = Repository::new();
        let holder = &fixture.holder;
        for (path, option, disposition) in [
            ("kept.rs", "--keep-work", "kept_on_branch"),
            ("abandoned.rs", "--abandon", "abandoned"),
        ] {
            let id = claim(holder, &format!("file:{path}"), FIRST_RUN);
            let decide = ["release", &id, option, "--why", "later", "--json"];
            assert_release_answer(&berth(holder, &decide, FIRST_RUN), 0, "ended_now");
            assert_ended_without_evidence(fixture.trunk(), holder, &id, disposition);
            assert_release_answer(
                &berth(holder, &decide, FIRST_RUN),
                USAGE_ERROR_EXIT_CODE,
                "already_ended",
            );
        }
    }

    #[test]
    fn release_exits_zero_after_a_checkpoint_was_kept_on_its_branch() {
        let fixture = Repository::new();
        let holder = &fixture.holder;
        let id = claim(holder, "file:branch.rs", FIRST_RUN);
        commit(holder, "branch.rs", "work for a later phase\n");
        let saved = berth(holder, &["release", &id, "--json"], FIRST_RUN);
        assert_release_answer(&saved, RESERVATION_OPEN_EXIT_CODE, "open");
        let keep = ["release", &id, "--keep-work", "--why", "later", "--json"];
        assert_release_answer(&berth(holder, &keep, FIRST_RUN), 0, "ended_now");
        assert_ended_without_evidence(fixture.trunk(), holder, &id, "kept_on_branch");
    }

    #[test]
    fn release_refusals_state_what_is_known_about_the_reservation() {
        let (repo, id, _) = checkpoint_fixture(ACTIVE_BEFORE_LATER_PHASE);

        let missing = berth(
            repo.root(),
            &["release", UNKNOWN_RESERVATION_ID, "--json"],
            FIRST_RUN,
        );
        assert_release_answer(&missing, USAGE_ERROR_EXIT_CODE, "not_found");
        let malformed = berth(
            repo.root(),
            &["release", &id, "--keep-work", "--why", " ", "--json"],
            FIRST_RUN,
        );
        assert_release_answer(&malformed, USAGE_ERROR_EXIT_CODE, "unknown");
    }

    #[test]
    fn first_release_keeps_the_reservation_active_if_its_work_follows_foreign_work() {
        let (repo, id, _) = checkpoint_fixture(ACTIVE_BEFORE_LATER_PHASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        commit(&holder, "phase.rs", "pending first phase\n");

        let release = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        assert!(!release.status.success(), "{}", json(&release));
        let observed = repo.board();
        assert_eq!(snapshot(&observed, &id)["lifecycle"]["stage"], "active");
        assert!(
            fixtures::read_journal(repo.root())
                .iter()
                .all(|event| event["op"] != "checkpoint" || event["reservation_id"] != id)
        );
    }

    #[test]
    fn first_release_splits_two_claims_with_one_start_by_scope() {
        for phase_landing in [PhaseLanding::Pending, PhaseLanding::OnTarget] {
            let (repo, id, checkpoint) = checkpoint_fixture(ACTIVE_WITH_SHARED_PHASE_START);
            let holder = repo.recorded_lane(CHECKPOINT_LANE);
            let release = || berth(&holder, &["release", &id, "--json"], FIRST_RUN);

            let (released, status) = match phase_landing {
                PhaseLanding::Pending => {
                    let released = release();
                    fixtures::assert_reservation_open(&released);
                    (released, "checkpointed")
                },
                PhaseLanding::OnTarget => {
                    repo.git(repo.root(), &["merge", "--quiet", "--ff-only", &checkpoint]);
                    let released = release();
                    succeed(&released);
                    (released, "released")
                },
            };
            assert_eq!(json(&released)["payload"]["data"]["status"], status);
            assert_eq!(
                recorded_checkpoint_tip(repo.root(), &id),
                checkpoint,
                "{phase_landing:?}"
            );
        }
    }

    #[test]
    fn first_release_checkpoints_a_lone_phase_after_target_merges() {
        let (repo, id, checkpoint) = checkpoint_fixture(LONE_PHASE_AFTER_TARGET_MERGES);
        assert_first_release_tip(&repo, &id, "checkpointed", &checkpoint);
    }

    /// Read the reservation ID that the fixture wrote to `path`.
    fn recorded_id(repo: &IntegrationRepository, path: &str) -> String {
        fs::read_to_string(repo.root().join(path))
            .expect("the fixture should record the reservation ID")
            .trim()
            .to_owned()
    }

    fn later_phase_id(repo: &IntegrationRepository) -> String {
        let journal = fixtures::read_journal(repo.root());
        let claim = journal
            .iter()
            .rev()
            .find(|event| event["op"] == "claim")
            .expect("the later phase should have a claim");
        claim["reservation_id"]
            .as_str()
            .expect("the claim should have an id")
            .to_owned()
    }

    #[test]
    fn first_release_excludes_trunk_history_from_earlier_claim_conflicts() {
        let (repo, earlier, _) = checkpoint_fixture(ACTIVE_BEFORE_LATER_PHASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let id = later_phase_id(&repo);
        commit(repo.root(), "phase.rs", "trunk work\n");
        repo.git(repo.root(), &["revert", "--no-edit", "HEAD"]);
        repo.git(&holder, &["merge", "--quiet", "--no-edit", "main"]);
        let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        let release = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        assert_release_tip(&release, repo.root(), &id, "checkpointed", &tip);
        assert_eq!(
            snapshot(&repo.board(), &earlier)["lifecycle"]["stage"],
            "active"
        );
    }

    #[test]
    fn first_release_checkpoints_after_a_trunk_sync_before_phase_work() {
        let (repo, id, _) = checkpoint_fixture(BOTH_SYNC_PARENTS_ON_TRUNK);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        repo.git(
            &holder,
            &["merge", "--quiet", "--no-ff", "--no-edit", "main"],
        );
        commit(&holder, "phase.rs", "phase checkpoint\n");
        let checkpoint = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        assert_first_release_tip(&repo, &id, "checkpointed", &checkpoint);
    }

    #[test]
    fn first_release_settles_a_director_and_phase_commit_on_target() {
        let (repo, id, checkpoint) = checkpoint_fixture(DIRECTOR_AND_PHASE_ON_TARGET);
        assert_first_release_tip(&repo, &id, "released", &checkpoint);
    }

    #[test]
    fn first_release_checkpoints_a_phase_commit_that_updates_the_director_plan() {
        std::thread::scope(|scope| {
            let outcomes = [false, true].map(|add_later_claim| {
                scope.spawn(move || {
                    let (repo, id, checkpoint) =
                        checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
                    if add_later_claim {
                        let holder = repo.recorded_lane(CHECKPOINT_LANE);
                        session_claim(&holder, "file:later.rs", "independent-session");
                        commit(&holder, "later.rs", "later session work\n");
                    }
                    assert_first_release_tip(&repo, &id, "checkpointed", &checkpoint);
                })
            });
            for outcome in outcomes {
                outcome.join().expect("the director plan case should pass");
            }
        });
    }

    #[test]
    fn first_release_checkpoints_when_a_foreign_lane_holds_trunk_work() {
        std::thread::scope(|scope| {
            let [unlocked, locked] = [false, true].map(|lock_foreign| {
                scope.spawn(move || {
                    let (repo, id, checkpoint) = checkpoint_fixture(PHASES_OF_ONE_BASE_MIXED_WORK);
                    let foreign = repo.lane("foreign-trunk-sync", "integration");
                    session_claim(&foreign, "file:foreign.rs", "foreign-session");
                    repo.git(
                        &foreign,
                        &["merge", "--quiet", "--no-ff", "--no-edit", "main"],
                    );
                    if lock_foreign {
                        repo.git(
                            repo.root(),
                            &[
                                "worktree",
                                "lock",
                                foreign.to_str().expect("the lane path should be UTF-8"),
                            ],
                        );
                    }

                    assert_first_release_tip(&repo, &id, "checkpointed", &checkpoint);
                })
            });
            unlocked
                .join()
                .expect("the unlocked worktree case should pass");
            locked.join().expect("the locked worktree case should pass");
        });
    }

    #[test]
    fn first_release_checkpoints_phases_of_one_base_without_a_director_claim() {
        let rows: [fn(); 6] = [
            || assert_phase_group_checkpoints_after_sync(false),
            || assert_phase_group_checkpoints_after_sync(true),
            || assert_first_release_checkpoints_fixture(GROUP_WITH_PRECLAIM_SIDE_MERGE),
            || assert_first_release_checkpoints_fixture(GROUP_WITH_TRUNK_ONLY_RENAME),
            || assert_first_release_checkpoints_fixture(GROUP_WITH_LANDED_TRUNK_RENAME),
            || assert_first_release_checkpoints_fixture(GROUP_WITH_PRESTART_RENAME),
        ];
        std::thread::scope(|scope| {
            let outcomes = rows.map(|row| scope.spawn(row));
            for outcome in outcomes {
                outcome.join().expect("the shared phase case should pass");
            }
        });
    }

    fn assert_phase_group_checkpoints_after_sync(trunk_has_older_upstream: bool) {
        let (repo, phase_id, checkpoint) = checkpoint_fixture(PHASES_OF_ONE_BASE_MIXED_WORK);
        let sibling_id = recorded_id(&repo, SIBLING_PHASE_RESERVATION_ID);
        let root = repo.root();
        if trunk_has_older_upstream {
            repo.git(
                root,
                &["update-ref", "refs/remotes/origin/main", "integration"],
            );
            repo.git(root, &["config", "remote.origin.url", "."]);
            repo.git(
                root,
                &[
                    "config",
                    "remote.origin.fetch",
                    "+refs/heads/*:refs/remotes/origin/*",
                ],
            );
            repo.git(root, &["branch", "--set-upstream-to=origin/main", "main"]);
        }

        assert_first_release_tip(&repo, &phase_id, "checkpointed", &checkpoint);
        assert_first_release_tip(&repo, &sibling_id, "checkpointed", &checkpoint);
    }

    #[test]
    fn first_release_allows_sibling_work_under_the_same_old_name_base() {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let first = session_claim(&holder, "file:first.rs", "harness-id.phase-one");
        let sibling = session_claim(&holder, "file:sibling.rs", "harness-id.phase-two");
        commit(&holder, "sibling.rs", "sibling phase work\n");
        commit(&holder, "first.rs", "first phase work\n");
        let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        for id in [&first, &sibling] {
            let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
            assert_release_tip(&release, repo.root(), id, "checkpointed", &tip);
        }

        repo.git(repo.root(), &["merge", "--quiet", "--ff-only", &tip]);
        let settled = repo.board();
        for id in [&first, &sibling] {
            let lifecycle = &snapshot(&settled, id)["lifecycle"];
            assert_eq!(lifecycle["stage"], "released", "{lifecycle}");
            assert_eq!(
                lifecycle["disposition"]["kind"], "integrated",
                "{lifecycle}"
            );
        }
    }

    #[test]
    fn first_release_checkpoints_both_new_names_at_the_shared_commit() {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let first = session_claim(&holder, "file:first.rs", "director.2026-12-14.12:13:07");
        let sibling = session_claim(&holder, "file:sibling.rs", "director.2026-12-14.12:13:08");
        write(&holder, "first.rs", "first phase work\n");
        write(&holder, "sibling.rs", "sibling phase work\n");
        repo.git(&holder, &["add", "--", "first.rs", "sibling.rs"]);
        repo.git(&holder, &["commit", "--quiet", "-m", "Commit both phases"]);
        let shared_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        for id in [&first, &sibling] {
            let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
            assert_release_tip(&release, repo.root(), id, "checkpointed", &shared_tip);
        }

        repo.git(
            repo.root(),
            &["merge", "--quiet", "--ff-only", CHECKPOINT_LANE],
        );
        let settled = repo.board();
        for id in [&first, &sibling] {
            let lifecycle = &snapshot(&settled, id)["lifecycle"];
            assert_eq!(lifecycle["stage"], "released", "{lifecycle}");
            assert_eq!(
                lifecycle["disposition"]["kind"], "integrated",
                "{lifecycle}"
            );
        }
    }

    #[test]
    fn first_release_checkpoints_old_and_new_names_with_different_unit_parts() {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let old = session_claim(&holder, "file:old.rs", "harness-id.phase-one");
        let new = session_claim(&holder, "file:new.rs", "director.2026-12-14.12:13:07");
        commit(&holder, "old.rs", "old work\n");
        let old_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        commit(&holder, "new.rs", "new work\n");
        let new_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        for (id, tip) in [(&old, &old_tip), (&new, &new_tip)] {
            let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
            assert_release_tip(&release, repo.root(), id, "checkpointed", tip);
        }
    }

    #[test]
    fn first_release_checkpoints_mixed_work_from_one_unsuffixed_session() {
        let (repo, id, checkpoint) = checkpoint_fixture(SAME_SESSION_MIXED_WORK);
        assert_first_release_tip(&repo, &id, "checkpointed", &checkpoint);
    }

    #[test]
    fn first_release_refuses_a_path_outside_all_group_scopes() {
        let rows: [fn(); 6] = [
            assert_first_release_refuses_a_merge_of_an_unlanded_branch,
            assert_first_release_refuses_a_merge_that_keeps_an_old_trunk_file,
            assert_first_release_refuses_a_trunk_sync_that_keeps_an_old_file,
            assert_first_release_refuses_an_indirect_trunk_import,
            assert_first_release_refuses_a_merge_that_discards_inherited_work,
            assert_first_release_refuses_a_merge_that_renames_phase_work,
        ];
        std::thread::scope(|scope| {
            let outcomes = rows.map(|row| scope.spawn(row));
            for outcome in outcomes {
                outcome.join().expect("the unclaimed path case should pass");
            }
        });
    }

    #[test]
    fn first_release_checks_criss_cross_rename_ownership() {
        std::thread::scope(|scope| {
            let trunk_only = scope.spawn(|| {
                assert_first_release_checkpoints_fixture(GROUP_WITH_CRISS_CROSS_TRUNK_RENAME);
            });
            let own_phase_edit = scope.spawn(|| {
                assert_first_release_checkpoints_fixture(GROUP_WITH_CRISS_CROSS_PHASE_EDIT_RENAME);
            });
            let phase_edit = scope.spawn(|| {
                assert_first_release_refuses_merge_path(
                    GROUP_WITH_CRISS_CROSS_PHASE_EDIT_RENAME,
                    "other/a.rs",
                );
            });
            trunk_only
                .join()
                .expect("the trunk-only rename should pass");
            own_phase_edit
                .join()
                .expect("the phase edit rename should pass without another open claim");
            phase_edit
                .join()
                .expect("the phase edit rename should refuse");
        });
    }

    #[test]
    fn first_release_accepts_an_own_commit_of_a_file_that_the_unit_did_not_reserve() {
        let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let other = repo.main_lane("other-holder");
        let claimed = berth(&other, &["claim", "file:held.rs", "--json"], SECOND_RUN);
        succeed(&claimed);
        let other_id = fixtures::claim_id(&claimed);

        // The reservation of the other worktree ended, so it holds the file no more.
        let ended = berth(&other, &["claim", "file:other.rs", "--json"], SECOND_RUN);
        succeed(&ended);
        let ended_id = fixtures::claim_id(&ended);
        let abandon = [
            "release",
            &ended_id,
            "--abandon",
            "--why",
            "ended",
            "--json",
        ];
        succeed(&berth(&other, &abandon, SECOND_RUN));
        commit(&holder, "other.rs", "work without a reservation\n");
        commit(&holder, "held.rs", "work on a file of another worktree\n");
        let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        let release = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        assert_release_tip(&release, repo.root(), &id, "checkpointed", &tip);
        let response = json(&release);
        let message = response["message"].as_str().expect("release message");
        let director = recorded_id(&repo, DIRECTOR_RESERVATION_ID);
        for holder_text in [
            format!(
                "reservation {id} does not hold: plan.md (held by reservation {director} in worktree "
            ),
            format!("), other.rs, held.rs (held by reservation {other_id} in worktree "),
        ] {
            assert!(message.contains(&holder_text), "{message}");
        }
        let board = repo.board();
        let holding = snapshot(&board, &other_id);
        assert_eq!(holding["lifecycle"]["stage"], "active");
        assert_eq!(holding["scopes"][0]["path"], "held.rs");
    }

    #[test]
    fn first_release_refuses_an_unreserved_file_beside_an_open_claim_of_another_unit() {
        std::thread::scope(|scope| {
            for claim_is_first in [true, false] {
                scope.spawn(move || {
                    let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
                    let holder = repo.recorded_lane(CHECKPOINT_LANE);
                    let claim = || claim_for_second_unit(&holder);
                    let commit = || commit(&holder, "other.rs", "work of the second unit\n");
                    let open = if claim_is_first {
                        let open = claim();
                        commit();
                        open
                    } else {
                        commit();
                        claim()
                    };
                    let commit = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
                    let expected = ambiguous_release_message(&id, &[("other.rs", &commit, None)])
                        + &open_claim_text(&open);
                    assert_ambiguous_first_release(&repo, &id, &expected);
                });
            }
        });
    }

    #[test]
    fn first_release_refuses_a_file_of_a_reservation_of_another_unit_that_just_ended() {
        std::thread::scope(|scope| {
            for (command, ending) in RESERVATION_ENDINGS {
                scope.spawn(move || {
                    let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
                    let holder = repo.recorded_lane(CHECKPOINT_LANE);
                    let (ended, commit) = second_unit_work(&repo, &holder);
                    let end = [command, &ended, ending, "--why", "ended", "--json"];
                    succeed(&berth(&holder, &end, FIRST_RUN));
                    assert_first_release_refuses_ended_work(&repo, &id, &ended, &commit);
                });
            }
        });
    }

    /// The last recorded HEAD of the ended claim is on `main`, but the claim branch is not.
    #[test]
    fn first_release_refuses_the_left_claim_branch_of_an_ended_reservation() {
        std::thread::scope(|scope| {
            for (command, ending) in RESERVATION_ENDINGS {
                scope.spawn(move || {
                    let (repo, holder, id) = phase_fixture(SECOND_UNIT_LEFT_CLAIM_BRANCH);
                    let ended = recorded_id(&repo, SECOND_UNIT_RESERVATION_ID);
                    let commit_id = repo.git_stdout(&holder, &["rev-parse", CHECKPOINT_LANE]);
                    let end = [command, &ended, ending, "--why", "ended", "--json"];
                    succeed(&berth(&holder, &end, FIRST_RUN));
                    repo.git(&holder, &["switch", "--quiet", CHECKPOINT_LANE]);
                    assert_first_release_refuses_ended_work(&repo, &id, &ended, &commit_id);

                    let land = ["merge", "--quiet", "--ff-only", CHECKPOINT_LANE];
                    repo.git(repo.root(), &land);
                    commit(&holder, "late.rs", "work without a reservation\n");
                    assert_first_release_names_unreserved_files(&holder, &id, &["late.rs"]);
                });
            }
        });
    }

    #[test]
    fn keep_work_records_the_tip_of_the_left_claim_branch() {
        let (repo, _, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let (kept, tip) = second_unit_work(&repo, &holder);
        repo.git(&holder, &["switch", "--quiet", "--detach", "main"]);
        let keep = ["release", &kept, "--keep-work", "--why", "later", "--json"];
        succeed(&berth(&holder, &keep, FIRST_RUN));

        let journal = fixtures::read_journal(repo.root());
        let release = journal
            .iter()
            .find(|event| event["op"] == "release" && event["reservation_id"] == kept.as_str())
            .expect("the release should be journaled");
        assert_eq!(
            release["kept_work"],
            serde_json::json!({"kind": "known", "tip": tip})
        );
    }

    /// The checkpoint of the ended claim is on `main`, but a later commit is not.
    #[test]
    fn first_release_refuses_a_later_commit_of_an_ended_reservation() {
        let (repo, holder, id) = phase_fixture(SECOND_UNIT_COMMIT_AFTER_CHECKPOINT);
        let ended = recorded_id(&repo, SECOND_UNIT_RESERVATION_ID);
        let checkpoint = format!("{CHECKPOINT_LANE}~1");
        let later = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        let abandon = ["release", &ended, "--abandon", "--why", "ended", "--json"];
        succeed(&berth(&holder, &abandon, FIRST_RUN));
        repo.git(repo.root(), &["merge", "--quiet", "--ff-only", &checkpoint]);
        assert_first_release_refuses_ended_work(&repo, &id, &ended, &later);

        // A squash puts the content of the later commit on `main`, but not the commit itself.
        squash_into_main(&repo, None);
        commit(&holder, "late.rs", "work without a reservation\n");
        assert_first_release_names_unreserved_files(&holder, &id, &["other.rs", "late.rs"]);
    }

    /// The last recorded HEAD of the finished claim holds a commit of the other unit, so it is not
    /// on `main`. This commit changes no file of the finished claim.
    #[test]
    fn first_release_accepts_its_own_commit_in_the_last_head_of_a_finished_reservation() {
        let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let (finished, _) = second_unit_work(&repo, &holder);
        fixtures::assert_reservation_open(&berth(
            &holder,
            &["release", &finished, "--json"],
            FIRST_RUN,
        ));
        commit(&holder, "late.rs", "work without a reservation\n");
        let _ = repo.board();
        repo.git(
            repo.root(),
            &[
                "merge",
                "--quiet",
                "--ff-only",
                &format!("{CHECKPOINT_LANE}~1"),
            ],
        );
        assert_stage(&repo, &finished, "released");
        assert_first_release_names_unreserved_files(&holder, &id, &["late.rs"]);
    }

    /// The graph does not show who made a commit. Thus a fast-forward or a reset to another branch
    /// makes the commits of that branch commits of the unit.
    #[test]
    fn first_release_names_a_file_of_a_branch_that_the_unit_moved_to() {
        std::thread::scope(|scope| {
            for update in [
                ["merge", "--ff-only", "other-branch"],
                ["reset", "--hard", "other-branch"],
            ] {
                scope.spawn(move || {
                    let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
                    let holder = repo.recorded_lane(CHECKPOINT_LANE);
                    repo.git(&holder, &["switch", "--quiet", "--create", "other-branch"]);
                    commit(&holder, "other.rs", "work of another branch\n");
                    repo.git(&holder, &["switch", "--quiet", CHECKPOINT_LANE]);
                    repo.git(&holder, &update);
                    assert_first_release_names_unreserved_files(&holder, &id, &["other.rs"]);
                });
            }
        });
    }

    /// Make a phase whose unit commits `dormant.rs`, the file of a dormant reservation. Return the
    /// dormant reservation and the reservation of the phase.
    fn phase_beside_a_dormant_reservation() -> (IntegrationRepository, PathBuf, String, String) {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let dormant = session_claim(&holder, "file:dormant.rs", SECOND_UNIT_SESSION);
        let id = session_claim(&holder, "file:phase.rs", "unit.phase-1");
        session_claim(&holder, "file:plan.rs", "unit.phase-2");
        // The session of the dormant reservation now selects the phase.
        let widen = ["file:added.rs", "--reservation", &id];
        succeed(&session_claim_output(&holder, &widen, SECOND_UNIT_SESSION));
        commit(&holder, "phase.rs", "phase work\n");
        commit(
            &holder,
            "dormant.rs",
            "work on the file of the dormant reservation\n",
        );
        (repo, holder, dormant, id)
    }

    #[test]
    fn first_release_names_a_dormant_reservation_that_holds_a_file() {
        let (repo, holder, dormant, id) = phase_beside_a_dormant_reservation();
        assert_first_release_names_unreserved_files(
            &holder,
            &id,
            &[&format!(
                "dormant.rs (held by reservation {dormant} in worktree "
            )],
        );
        assert_stage(&repo, &dormant, "active");
    }

    /// A squash that leaves out an accepted file does not end the reservation. A squash with all
    /// the files ends it.
    #[test]
    fn a_unit_alone_in_its_worktree_protects_each_accepted_file_until_it_lands() {
        let add: fn(&IntegrationRepository, &Path) =
            |_, holder| commit(holder, "other.rs", "work without a reservation\n");
        let delete: fn(&IntegrationRepository, &Path) = |repo, holder| {
            repo.git(holder, &["rm", "--quiet", "old.rs"]);
            repo.git(holder, &["commit", "--quiet", "-m", "delete"]);
        };
        let rename: fn(&IntegrationRepository, &Path) = |repo, holder| {
            repo.git(holder, &["mv", "old.rs", "renamed.rs"]);
            repo.git(holder, &["commit", "--quiet", "-m", "rename"]);
        };
        std::thread::scope(|scope| {
            for (work, accepted) in [
                (add, &["other.rs"][..]),
                (delete, &["old.rs"]),
                (rename, &["old.rs", "renamed.rs"]),
            ] {
                for left_out in accepted.iter().copied().map(Some).chain([None]) {
                    scope.spawn(move || {
                        let (repo, holder, id) = lone_unit_with_phase_work();
                        work(&repo, &holder);
                        assert_first_release_names_unreserved_files(&holder, &id, accepted);
                        assert_complete_landing_ends(&repo, &holder, &id, left_out);
                    });
                }
            }
        });
    }

    #[test]
    fn a_cherry_pick_without_an_accepted_file_does_not_end_the_reservation() {
        std::thread::scope(|scope| {
            for (picked, stage) in [
                (vec![format!("{CHECKPOINT_LANE}~1")], "outstanding"),
                (
                    vec![format!("{CHECKPOINT_LANE}~1"), CHECKPOINT_LANE.to_owned()],
                    "released",
                ),
            ] {
                scope.spawn(move || {
                    let (repo, holder, id) = lone_unit_with_phase_work();
                    commit(&holder, "other.rs", "work without a reservation\n");
                    assert_first_release_names_unreserved_files(&holder, &id, &["other.rs"]);
                    commit(repo.root(), "trunk.rs", "work of the trunk\n");
                    for picked_commit in &picked {
                        repo.git(repo.root(), &["cherry-pick", picked_commit]);
                    }
                    repo.git(&holder, &["switch", "--quiet", "--detach", "main"]);
                    assert_stage(&repo, &id, stage);
                });
            }
        });
    }

    /// One commit has both files, and each file lands in its own commit of the target. The release
    /// ends the reservation only after the second landing.
    #[test]
    fn a_release_ends_after_each_file_of_one_commit_landed_in_its_own_commit() {
        let (repo, holder, id) = phase_fixture(LONE_UNIT_WITH_ONE_FILE_LANDED);
        let has_ended = || {
            fixtures::read_journal(repo.root())
                .iter()
                .any(|event| event["op"] == "release" && event["reservation_id"] == id)
        };
        open_release(&holder, &id);
        assert!(!has_ended());

        let take = ["checkout", "--quiet", CHECKPOINT_LANE, "--", "other.rs"];
        repo.git(repo.root(), &take);
        repo.git(repo.root(), &["commit", "--quiet", "-m", "other.rs"]);
        repo.git(&holder, &["switch", "--quiet", "--detach", "main"]);
        succeed(&berth(&holder, &["release", &id, "--json"], FIRST_RUN));
        assert!(has_ended());
    }

    /// The first unit committed the file, so its reservation waits for the file, although a
    /// different unit holds it.
    #[test]
    fn an_accepted_file_of_another_worktree_protects_the_reservation_until_it_lands() {
        std::thread::scope(|scope| {
            for left_out in [Some("held.rs"), None] {
                scope.spawn(move || {
                    let (repo, holder, id) = unit_with_a_file_of_another_worktree();
                    // The holder in the other worktree keeps the file.
                    assert_not_widened(&repo, &id);
                    assert_complete_landing_ends(&repo, &holder, &id, left_out);
                });
            }
        });
    }

    /// The other member holds the file, but the released commits of the first member change it.
    #[test]
    fn an_accepted_file_of_another_member_protects_the_reservation_until_it_lands() {
        std::thread::scope(|scope| {
            for left_out in [Some("plan.rs"), None] {
                scope.spawn(move || {
                    let (repo, holder, id) = lone_unit_with_phase_work();
                    let member = session_claim(&holder, "file:plan.rs", "unit.phase-2");
                    commit(&holder, "plan.rs", "work of the other member\n");
                    let named = format!("plan.rs (held by reservation {member} in worktree ");
                    assert_first_release_names_unreserved_files(&holder, &id, &[&named]);
                    assert_not_widened(&repo, &id);
                    assert_complete_landing_ends(&repo, &holder, &id, left_out);
                });
            }
        });
    }

    #[test]
    fn a_file_of_a_dormant_reservation_protects_the_reservation_until_it_lands() {
        std::thread::scope(|scope| {
            for left_out in [Some("dormant.rs"), None] {
                scope.spawn(move || {
                    let (repo, holder, dormant, id) = phase_beside_a_dormant_reservation();
                    let named = format!("dormant.rs (held by reservation {dormant} in worktree ");
                    assert_first_release_names_unreserved_files(&holder, &id, &[&named]);
                    assert_complete_landing_ends(&repo, &holder, &id, left_out);
                });
            }
        });
    }

    #[test]
    fn a_second_release_protects_a_new_accepted_file_until_it_lands() {
        std::thread::scope(|scope| {
            for left_out in [Some("late.rs"), None] {
                scope.spawn(move || {
                    let (repo, holder, id) = phase_fixture(LONE_UNIT_AFTER_FIRST_RELEASE);
                    commit(&holder, "late.rs", "later work without a reservation\n");
                    assert_second_release_protects(&repo, &holder, &id, "late.rs");
                    assert_complete_landing_ends(&repo, &holder, &id, left_out);
                });
            }
        });
    }

    #[test]
    fn a_second_release_protects_a_later_change_of_an_accepted_file() {
        let (repo, holder, id) = unit_with_a_file_of_another_worktree();
        commit(&holder, "held.rs", "a later change of the accepted file\n");
        assert_second_release_protects(&repo, &holder, &id, "held.rs");
        assert_not_widened(&repo, &id);
    }

    /// The target changed the landed file again, so its content proves the landing no more.
    #[test]
    fn a_release_names_the_way_out_after_the_target_changed_an_accepted_file() {
        let (repo, holder, id) = lone_unit_with_phase_work();
        commit(&holder, "other.rs", "work without a reservation\n");
        open_release(&holder, &id);
        squash_into_main(&repo, None);
        let landing = repo.git_stdout(repo.root(), &["rev-parse", "HEAD"]);
        commit(repo.root(), "other.rs", "later work of the target\n");

        assert_message_names(
            &open_release(&holder, &id),
            &[
                &format!("Check these files of reservation {id}: other.rs."),
                &format!("run `cargo-berth resolve {id} --integrated-as <commit>`"),
                &format!("run `cargo-berth release {id} --abandon --why <why>`"),
            ],
        );
        succeed(&integrate_as(repo.root(), &id, &landing));
        assert_stage(&repo, &id, "released");
    }

    /// Git rebased the kept commit, and the target then changed the same line. The commit that
    /// landed is still a proof.
    #[test]
    fn first_release_accepts_a_file_after_rebased_kept_work_landed() {
        let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        repo.git(
            &holder,
            &["switch", "--quiet", "--create", "kept-branch", "main"],
        );
        let (kept, _) = second_unit_work(&repo, &holder);
        let keep = ["release", &kept, "--keep-work", "--why", "later", "--json"];
        succeed(&berth(&holder, &keep, FIRST_RUN));
        repo.git(&holder, &["switch", "--quiet", CHECKPOINT_LANE]);
        commit(repo.root(), "trunk.rs", "work of the trunk\n");
        repo.git(repo.root(), &["cherry-pick", "kept-branch"]);
        commit(repo.root(), "other.rs", "later work of the target\n");

        commit(&holder, "late.rs", "work without a reservation\n");
        assert_first_release_names_unreserved_files(&holder, &id, &["late.rs"]);
    }

    /// Each command that the release prints brings the user to the next step, until a different
    /// reservation protects each file.
    #[test]
    fn a_second_release_names_the_holder_of_each_file_that_it_does_not_protect() {
        let (repo, holder, id) = phase_fixture(LONE_UNIT_AFTER_FIRST_RELEASE);
        let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        let sibling = session_claim(&holder, "file:next.rs", "unit.phase-2");
        fs::write(holder.join("phase.rs"), "later phase work\n").expect("write phase.rs");
        fs::write(holder.join("next.rs"), "work of the next phase\n").expect("write next.rs");
        repo.git(&holder, &["add", "phase.rs", "next.rs"]);
        repo.git(&holder, &["commit", "--quiet", "-m", "two phases"]);

        let claim_phase = format!("run `cargo-berth claim --head {tip} --path phase.rs`");
        let claim_next = format!("run `cargo-berth claim --head {tip} --path next.rs`");
        let release_sibling = format!("run `cargo-berth release {sibling}`");
        assert_message_names(
            &open_release(&holder, &id),
            &[
                "these files: phase.rs.",
                &claim_phase,
                "these files: next.rs.",
                &release_sibling,
            ],
        );
        assert_eq!(retention_ref_tip(&repo, &id), tip);

        let claim = ["--head", &tip, "--path", "phase.rs"];
        let later = session_claim_with(&holder, &claim, "unit.phase-3");
        let release_later = format!("run `cargo-berth release {later}`");
        assert_message_names(
            &open_release(&holder, &id),
            &[&release_later, &release_sibling],
        );

        let abandon = ["release", &sibling, "--abandon", "--why", "ended", "--json"];
        succeed(&berth(&holder, &abandon, FIRST_RUN));
        assert_message_names(&open_release(&holder, &id), &[&release_later, &claim_next]);
    }

    /// The release protects only the kept tip. A message names HEAD only while HEAD has commits
    /// that did not land and that the tip does not contain.
    #[test]
    fn a_second_release_names_a_head_that_does_not_contain_the_protected_tip() {
        let (repo, id, tip) = checkpoint_fixture(LONE_UNIT_AFTER_SECOND_RELEASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let retention_ref = format!("{RETENTION_REF_PREFIX}{id}");
        let protected_tip = || loose_refs::read_loose_ref(repo.root(), &retention_ref);
        for protected_head in ["HEAD~1", "main"] {
            repo.git(&holder, &["switch", "--quiet", "--detach", protected_head]);
            let response = open_release(&holder, &id);
            assert_eq!(protected_tip(), tip);
            assert!(
                !response
                    .to_string()
                    .contains("does not contain protected tip"),
                "{protected_head}: {response}"
            );
        }

        commit(&holder, "later.rs", "work beside the protected tip\n");
        let head = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        let response = open_release(&holder, &id);
        assert_eq!(protected_tip(), tip);
        assert_message_names(
            &response,
            &[
                &format!("HEAD {head} does not contain protected tip {tip}"),
                &format!(
                    "First run `git branch <name> HEAD`, because a rewrite can remove the last ref of a commit. Then put them directly on {tip}. Run `cargo-berth release {id}`"
                ),
            ],
        );
    }

    /// The other branch is the first parent of the merge, and it left `main` before the claim.
    #[test]
    fn first_release_refuses_a_file_of_commits_that_do_not_continue_from_the_claim() {
        let (repo, holder, id) = lone_unit_with_phase_work();
        repo.git(
            &holder,
            &["switch", "--quiet", "--create", "other-branch", "main~1"],
        );
        commit(&holder, "early.rs", "work of another branch\n");
        let foreign = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        merge_the_unit_into(&repo, &holder, "other-branch");

        let release = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
        assert_stage(&repo, &id, "active");
        assert_message_names(
            &json(&release),
            &[
                &format!("commit {foreign} does not continue from the start commit"),
                "early.rs",
                "First run `git branch <name> HEAD`, because a rewrite can remove the last ref of a commit. Then put your own commits directly on the start commit",
                &format!("run `cargo-berth release {id} --keep-work --why <why>`"),
                &format!("run `cargo-berth release {id} --abandon --why <why>`"),
            ],
        );
    }

    /// A root commit has no first parent, so each file in it is a changed file.
    #[test]
    fn first_release_names_a_file_of_a_root_commit() {
        let (repo, holder, id) = lone_unit_with_phase_work();
        repo.git(&holder, &["switch", "--quiet", "--orphan", "unrelated"]);
        commit(&holder, "rooted.rs", "work in a root commit\n");
        merge_the_unit_into(&repo, &holder, "unrelated");
        assert_first_release_names_unreserved_files(&holder, &id, &["rooted.rs"]);
    }

    /// Merge the checkpoint lane into `branch`, the checked-out branch. Then move the lane to the
    /// merge and check it out.
    fn merge_the_unit_into(repo: &IntegrationRepository, holder: &Path, branch: &str) {
        let merge = [
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            "--allow-unrelated-histories",
            CHECKPOINT_LANE,
        ];
        repo.git(holder, &merge);
        repo.git(holder, &["switch", "--quiet", CHECKPOINT_LANE]);
        repo.git(holder, &["merge", "--quiet", "--ff-only", branch]);
    }

    #[test]
    fn a_second_release_names_a_later_file_that_it_cannot_read() {
        let (repo, holder, id) = phase_fixture(LONE_UNIT_AFTER_FIRST_RELEASE);
        let parent = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        commit(&holder, "phase.rs", "later phase work\n");
        let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        let release = checkpoint_release_with_git_fixture(
            &repo,
            &id,
            "*'cargo-berth-range-commit'*' --first-parent '*",
            &format!(
                "printf '\\000cargo-berth-range-commit\\000{tip}\\000{parent}\\000\\nbad\\377.rs\\000'; exit 0"
            ),
        );
        fixtures::assert_reservation_open(&release);
        let kept = format!("cargo-berth kept protected tip {parent} for reservation {id}.");
        assert_message_names(&json(&release), &[&kept, r"bad\xff.rs"]);
    }

    /// Make a unit that is alone in its worktree and reserves only `phase.rs`.
    ///
    /// `old.rs` is on `main`. The unit has one commit, which changes `phase.rs`.
    fn lone_unit_with_phase_work() -> (IntegrationRepository, PathBuf, String) {
        phase_fixture(LONE_UNIT_WITH_PHASE_WORK)
    }

    /// Copy `template`. Return the worktree of the phase and the reservation of the phase.
    fn phase_fixture(template: LedgerTemplate) -> (IntegrationRepository, PathBuf, String) {
        let (repo, id, _) = checkpoint_fixture(template);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        (repo, holder, id)
    }

    /// Make a lone unit whose first release accepts `held.rs`, the file of another worktree.
    fn unit_with_a_file_of_another_worktree() -> (IntegrationRepository, PathBuf, String) {
        let (repo, holder, id) = phase_fixture(LONE_UNIT_WITH_FOREIGN_FILE);
        let other_id = recorded_id(&repo, FOREIGN_RESERVATION_ID);
        let named = format!("held.rs (held by reservation {other_id} in worktree ");
        assert_first_release_names_unreserved_files(&holder, &id, &[&named]);
        (repo, holder, id)
    }

    /// Squash the checkpoint lane into `main`, but keep `left_out` as it is on `main`.
    fn squash_into_main(repo: &IntegrationRepository, left_out: Option<&str>) {
        repo.git(
            repo.root(),
            &["merge", "--quiet", "--squash", CHECKPOINT_LANE],
        );
        if let Some(file) = left_out {
            let restore = [
                "restore",
                "--quiet",
                "--source=HEAD",
                "--staged",
                "--worktree",
                "--",
                file,
            ];
            repo.git(repo.root(), &restore);
        }
        repo.git(repo.root(), &["commit", "--quiet", "-m", "squash"]);
    }

    #[track_caller]
    fn assert_stage(repo: &IntegrationRepository, id: &str, stage: &str) {
        assert_eq!(snapshot(&repo.board(), id)["lifecycle"]["stage"], stage);
    }

    #[track_caller]
    fn assert_not_widened(repo: &IntegrationRepository, id: &str) {
        let widened = fixtures::read_journal(repo.root())
            .iter()
            .any(|event| event["op"] == "widen" && event["reservation_id"] == id);
        assert!(!widened);
    }

    /// Land the checkpoint lane without `left_out`, and assert that `id` ends only when all files
    /// landed. If not, its release names the file and the next command.
    ///
    /// The holder moves to `main`, so that its worktree shows no pending work.
    #[track_caller]
    fn assert_complete_landing_ends(
        repo: &IntegrationRepository,
        holder: &Path,
        id: &str,
        left_out: Option<&str>,
    ) {
        squash_into_main(repo, left_out);
        repo.git(holder, &["switch", "--quiet", "--detach", "main"]);
        let Some(file) = left_out else {
            assert_stage(repo, id, "released");
            return;
        };
        assert_stage(repo, id, "outstanding");
        let command = format!("run `cargo-berth release {id}`");
        assert_message_names(&open_release(holder, id), &[file, &command]);
    }

    /// The commit that the retention ref of `id` protects.
    fn retention_ref_tip(repo: &IntegrationRepository, id: &str) -> String {
        repo.git_stdout(
            repo.root(),
            &["rev-parse", &format!("{RETENTION_REF_PREFIX}{id}")],
        )
    }

    /// Assert that a second release of `id` protects the last commit of the holder and names
    /// `file`.
    #[track_caller]
    fn assert_second_release_protects(
        repo: &IntegrationRepository,
        holder: &Path,
        id: &str,
        file: &str,
    ) {
        let response = open_release(holder, id);
        assert_eq!(
            response["payload"]["data"]["status"], "resnapshotted",
            "{response}"
        );
        assert_eq!(
            retention_ref_tip(repo, id),
            repo.git_stdout(holder, &["rev-parse", "HEAD"])
        );
        assert_message_names(&response, &[file]);
    }

    #[test]
    fn first_release_accepts_a_file_after_the_work_of_an_ended_reservation_landed() {
        std::thread::scope(|scope| {
            for (command, ending) in RESERVATION_ENDINGS {
                scope.spawn(move || {
                    let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
                    let holder = repo.recorded_lane(CHECKPOINT_LANE);
                    let (ended, _) = second_unit_work(&repo, &holder);
                    repo.git(
                        repo.root(),
                        &["merge", "--quiet", "--ff-only", CHECKPOINT_LANE],
                    );
                    let _ = repo.board();
                    let end = [command, &ended, ending, "--why", "ended", "--json"];
                    succeed(&berth(&holder, &end, FIRST_RUN));
                    commit(&holder, "late.rs", "work without a reservation\n");
                    assert_first_release_names_unreserved_files(&holder, &id, &["late.rs"]);
                });
            }
        });
    }

    #[test]
    fn first_release_refuses_a_file_of_work_that_landed_on_another_target() {
        let (repo, holder, id) = phase_fixture(SECOND_UNIT_CHECKPOINT_FOR_LANDING);
        let ended = recorded_id(&repo, SECOND_UNIT_RESERVATION_ID);
        let landing = repo.recorded_lane(LANDING_LANE);
        let work = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        repo.git(&landing, &["merge", "--quiet", "--ff-only", &work]);
        let landed = berth(&holder, &["release", &ended, "--json"], FIRST_RUN);
        succeed(&landed);
        assert_eq!(
            json(&landed)["status"],
            "integrated",
            "{}",
            json(&landed)["message"]
        );

        let expected = ambiguous_release_message(&id, &[("other.rs", &work, None)])
            + &ended_claim_text(&id, &ended);
        assert_ambiguous_first_release(&repo, &id, &expected);
        repo.git(repo.root(), &["merge", "--quiet", "--ff-only", &work]);
        commit(&holder, "late.rs", "work without a reservation\n");
        assert_first_release_names_unreserved_files(&holder, &id, &["late.rs"]);
    }

    /// The journal of this claim has no commit, so no landing can prove its work.
    #[test]
    fn first_release_names_an_ended_claim_without_a_recorded_commit() {
        let (repo, holder, id) = phase_fixture(SECOND_UNIT_ABANDONED);
        let ended = recorded_id(&repo, SECOND_UNIT_RESERVATION_ID);
        let work = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        drop_merge_extent_observations(&repo, &ended);

        let expected = ambiguous_release_message(&id, &[("other.rs", &work, None)])
            + &ended_claim_refusal(
                &id,
                &ended,
                "berth recorded no commit of it. It can own this work.",
            );
        let response = first_release_ownership_response(&repo, &id, &expected);
        let command = response["payload"]["checkpoint_ownership"][0]["command"]
            .as_str()
            .expect("the command of the path");
        let arguments = command.split_whitespace().skip(1).collect::<Vec<_>>();
        succeed(&berth(&holder, &arguments, FIRST_RUN));
        let _ = open_release(&holder, &id);
    }

    #[test]
    fn first_release_names_the_missing_commit_of_an_ended_claim() {
        let (repo, holder, id) = phase_fixture(SECOND_UNIT_ABANDONED);
        let ended = recorded_id(&repo, SECOND_UNIT_RESERVATION_ID);
        let missing = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        GIT.run_without_hooks(&holder, ["reset", "--quiet", "--hard", "HEAD~1"]);
        commit(&holder, "other.rs", "second version of the work\n");
        let work = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        let _ = repo.board();
        prune_commit(repo.root(), &missing);

        let expected = ambiguous_release_message(&id, &[("other.rs", &work, None)])
            + &ended_claim_refusal(
                &id,
                &ended,
                &format!(
                    "Git does not have its commit {missing}. It can own this work. To get the commit from a remote, run `git fetch --all`. Then run `cargo-berth release {id}`."
                ),
            );
        let _ = first_release_ownership_response(&repo, &id, &expected);
    }

    /// Commit `other.rs` under a claim of a second unit. Return the claim and the commit.
    fn second_unit_work(repo: &IntegrationRepository, holder: &Path) -> (String, String) {
        let id = session_claim(holder, "file:other.rs", SECOND_UNIT_SESSION);
        commit(holder, "other.rs", "work of the second unit\n");
        (id, repo.git_stdout(holder, &["rev-parse", "HEAD"]))
    }

    /// Delete each ref and reflog entry of `commit`, then remove its object.
    fn prune_commit(root: &Path, commit: &str) {
        let refs = GIT.stdout(
            root,
            ["for-each-ref", "--format=%(refname)", "--points-at", commit],
        );
        for name in refs.lines() {
            GIT.run_without_hooks(root, ["update-ref", "-d", name]);
        }
        GIT.run(root, ["reflog", "expire", "--expire=now", "--all"]);
        GIT.run(root, ["prune", "--expire=now"]);
        assert!(!GIT.succeeds(root, &["cat-file", "-e", commit]));
    }

    /// The other branch is the first parent of the merge, so its commits are on the first-parent
    /// line, and the claim start is not.
    #[test]
    fn first_release_refuses_the_line_of_another_branch_that_merged_the_unit() {
        let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        repo.git(
            &holder,
            &["switch", "--quiet", "--create", "other-branch", "main"],
        );
        commit(&holder, "other.rs", "work of another branch\n");
        let foreign = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        merge_the_unit_into(&repo, &holder, "other-branch");
        let merge = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        let expected = ambiguous_release_message(
            &id,
            &[("other.rs", &foreign, None), ("other.rs", &merge, None)],
        );
        assert_ambiguous_first_release(&repo, &id, &expected);
    }

    fn open_claim_text(open: &str) -> String {
        format!(
            " Reservation {open} of another unit is open in this worktree and can own this work."
        )
    }

    /// The refusal of `id` for a claim whose work is not on `main`.
    fn ended_claim_text(id: &str, ended: &str) -> String {
        ended_claim_refusal(
            id,
            ended,
            &format!(
                "its work is not on `main`. It can own this work. When that work is on `main`, run `cargo-berth release {id}`."
            ),
        )
    }

    /// The refusal of `id` for an ended claim. `cause` tells why the claim blocks.
    fn ended_claim_refusal(id: &str, ended: &str, cause: &str) -> String {
        format!(
            " Reservation {ended} of another unit ended, but {cause} If your unit made this work, run the `cargo-berth check` command of each path. Then run `cargo-berth release {id}`."
        )
    }

    /// Assert that the first release of `id` refuses `commit`, which the `ended` claim can own.
    #[track_caller]
    fn assert_first_release_refuses_ended_work(
        repo: &IntegrationRepository,
        id: &str,
        ended: &str,
        commit: &str,
    ) {
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
        let response = json(&release);
        assert_eq!(
            release.status.code(),
            Some(USAGE_ERROR_EXIT_CODE),
            "{response}"
        );
        let findings = response["payload"]["checkpoint_ownership"]
            .as_array()
            .expect("ownership evidence");
        assert!(
            findings
                .iter()
                .any(|entry| entry["path"] == "other.rs" && entry["commit"] == commit),
            "{response}"
        );
        let message = response["message"].as_str().expect("release message");
        assert!(message.contains(&ended_claim_text(id, ended)), "{message}");
        assert_stage(repo, id, "active");
    }

    /// Release `id`, assert that it stays open, and return the answer.
    #[track_caller]
    fn open_release(holder: &Path, id: &str) -> Value {
        let release = berth(holder, &["release", id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&release);
        json(&release)
    }

    #[track_caller]
    fn assert_first_release_names_unreserved_files(holder: &Path, id: &str, files: &[&str]) {
        let response = open_release(holder, id);
        let introduction = format!("reservation {id} does not hold: ");
        assert_message_names(&response, &[&introduction]);
        assert_message_names(&response, files);
    }

    fn assert_first_release_refuses_a_merge_of_an_unlanded_branch() {
        let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let unlanded = repo.main_lane("unlanded-branch");
        commit(&unlanded, "other.rs", "work of another branch\n");
        let foreign = repo.git_stdout(&unlanded, &["rev-parse", "HEAD"]);
        repo.git(
            &holder,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "--no-edit",
                "unlanded-branch",
            ],
        );
        assert_ambiguous_first_release(
            &repo,
            &id,
            &ambiguous_release_message(&id, &[("other.rs", &foreign, None)]),
        );
    }

    fn assert_first_release_refuses_a_merge_that_keeps_an_old_trunk_file() {
        let (repo, id, _) = checkpoint_fixture(PHASES_OF_ONE_BASE_MIXED_WORK);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        commit(repo.root(), "trunk.rs", "updated trunk work\n");
        repo.git(
            &holder,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "--no-edit",
                "-s",
                "ours",
                "main",
            ],
        );
        let head = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        assert_ambiguous_first_release(
            &repo,
            &id,
            &ambiguous_release_message(&id, &[("trunk.rs", &head, None)]),
        );
    }

    fn assert_first_release_refuses_a_trunk_sync_that_keeps_an_old_file() {
        let (repo, id, _) = checkpoint_fixture(BOTH_SYNC_PARENTS_ON_TRUNK);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        repo.git(
            &holder,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "--no-edit",
                "-s",
                "ours",
                "main",
            ],
        );
        let merge = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        commit(&holder, "phase.rs", "phase checkpoint\n");
        assert_ambiguous_first_release(
            &repo,
            &id,
            &ambiguous_release_message(&id, &[("integration.txt", &merge, None)]),
        );
    }

    fn assert_first_release_refuses_an_indirect_trunk_import() {
        let (repo, holder, id) =
            next_phase_after_trunk_advances(DIFFERENT_SESSION_AFTER_LANDED_CHECKPOINT);
        assert_earlier_checkpoint_still_outstanding(&repo);
        let indirect = repo.main_lane("indirect-trunk-import");
        commit(&indirect, "src/phase.rs", "unlanded phase work\n");
        repo.git(
            &holder,
            &[
                "merge",
                "--quiet",
                "--no-ff",
                "--no-edit",
                "-s",
                "ours",
                "indirect-trunk-import",
            ],
        );
        let merge = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        commit(&holder, "src/phase.rs", "later phase work\n");

        let event_count = fixtures::read_journal(repo.root()).len();
        let release = berth(&holder, &["release", &id, "--json"], SECOND_RUN);
        let expected = ambiguous_release_message(&id, &[("README.md", &merge, None)])
            + &open_claim_text(&recorded_id(&repo, SIBLING_PHASE_RESERVATION_ID));
        let _ = assert_release_preserves_claim(&release, repo.root(), &id, &expected);
        assert_no_checkpoint_or_release_after(repo.root(), event_count);
    }

    fn assert_first_release_refuses_a_merge_that_discards_inherited_work() {
        let (repo, id, checkpoint) = checkpoint_fixture(LANE_WITH_INHERITED_MERGE_CONFLICT);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let merge = repo.git_stdout(&holder, &["rev-parse", &format!("{checkpoint}^1")]);
        let expected = ambiguous_release_message(
            &id,
            &[("README.md", &merge, None), ("README.md", &merge, None)],
        ) + &open_claim_text(&later_phase_id(&repo));
        let _ = first_release_ownership_response(&repo, &id, &expected);
    }

    fn assert_first_release_refuses_a_merge_that_renames_phase_work() {
        assert_first_release_refuses_merge_path(
            GROUP_WITH_PHASE_EDIT_RENAMED_BY_TRUNK,
            "other/a.rs",
        );
    }

    #[test]
    fn first_release_reports_only_foreign_work_for_inspectors_p17_claims() {
        let (repo, landing, _) = checkpoint_fixture(INSPECTORS_P17_WITH_UNLANDED_FOREIGN_WORK);
        let director = recorded_id(&repo, SIBLING_PHASE_RESERVATION_ID);
        let foreign = fs::read_to_string(repo.root().join(FOREIGN_RESERVATION_ID))
            .expect("the fixture should record the foreign reservation ID");
        let foreign = foreign.trim();
        let foreign_tip = repo.git_stdout(repo.root(), &["rev-parse", "unlanded-cables"]);
        let event_count = fixtures::read_journal(repo.root()).len();

        let claims = [landing.as_str(), director.as_str()];
        for id in claims {
            let expected = format!(
                "{} {}",
                ambiguous_release_message(id, &[]),
                open_reservation_checkpoint_message(id, &foreign_tip, foreign, None),
            );
            let response = first_release_ownership_response(&repo, id, &expected);
            assert_eq!(
                response["payload"]["checkpoint_ownership"],
                serde_json::json!([{
                    "check": "foreign_work",
                    "commit": foreign_tip,
                    "reservation_id": foreign,
                }])
            );
        }
        assert_no_checkpoint_or_release_after(repo.root(), event_count);
        let board = repo.board();
        for id in claims {
            assert_eq!(snapshot(&board, id)["lifecycle"]["stage"], "active");
        }
    }

    #[test]
    fn first_release_renders_a_widen_command_for_a_path_that_starts_with_a_dash() {
        let (repo, id, _) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let path = "-extra.rs";
        write(&holder, path, "extra work\n");
        repo.git(&holder, &["add", "--", path]);
        repo.git(&holder, &["commit", "--quiet", "-m", "record extra work"]);
        let open = claim_for_second_unit(&holder);
        let commit = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        let expected =
            ambiguous_release_message(&id, &[(path, &commit, None)]) + &open_claim_text(&open);
        let response = first_release_ownership_response(&repo, &id, &expected);
        let ownership = response["payload"]["checkpoint_ownership"]
            .as_array()
            .expect("unowned path evidence");
        assert_eq!(ownership.len(), 1);
        assert_eq!(ownership[0]["path"], path);
        assert_eq!(
            ownership[0]["command"],
            format!("cargo-berth check --reservation {id} --path={path}")
        );
    }

    #[test]
    fn assert_first_release_reports_each_unowned_checkpoint_path() {
        std::thread::scope(|scope| {
            let paths = scope.spawn(assert_first_release_reports_paths_and_widens);
            let foreign = scope.spawn(assert_first_release_reports_paths_and_foreign_work);
            paths
                .join()
                .expect("the path evidence and widening should pass");
            foreign
                .join()
                .expect("the foreign work evidence should pass");
        });
    }

    fn assert_first_release_reports_paths_and_widens() {
        let (repo, id, checkpoint) =
            checkpoint_fixture(GROUP_WITH_MULTIPLE_UNOWNED_CHECKPOINT_PATHS);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let open = claim_for_second_unit(&holder);
        let ordinary_commit = repo.git_stdout(&holder, &["rev-parse", "HEAD^1"]);
        let expected = ambiguous_release_message(
            &id,
            &[
                ("unclaimed.rs", &ordinary_commit, None),
                ("conflict.rs", &checkpoint, None),
                ("unclaimed.rs", &checkpoint, None),
            ],
        ) + &open_claim_text(&open);
        let ownership = first_release_ownership_evidence(&repo, &id, &expected);
        assert!(ownership.iter().all(|entry| entry["path"].is_string()));
        assert_reported_checkpoint_paths(
            &ownership,
            &id,
            &[
                ("unclaimed.rs", &ordinary_commit, "ordinary_commit"),
                ("conflict.rs", &checkpoint, "merge_conflict"),
            ],
        );

        for path in ["conflict.rs", "unclaimed.rs"] {
            succeed(&berth(
                &holder,
                &["check", "--reservation", &id, "--path", path, "--json"],
                FIRST_RUN,
            ));
        }
        assert_first_release_tip(&repo, &id, "checkpointed", &checkpoint);
    }

    fn assert_first_release_reports_paths_and_foreign_work() {
        let (repo, id, checkpoint) =
            checkpoint_fixture(GROUP_WITH_UNOWNED_AND_FOREIGN_CHECKPOINT_WORK);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let open = claim_for_second_unit(&holder);
        let conflict_commit = repo.git_stdout(
            &holder,
            &["rev-parse", "refs/heads/checkpoint-unowned-conflict"],
        );
        let ordinary_commit =
            repo.git_stdout(&holder, &["rev-parse", &format!("{conflict_commit}^1")]);
        let foreign_commit = repo.git_stdout(
            &holder,
            &["rev-parse", "refs/heads/checkpoint-foreign-work"],
        );
        let foreign_id = recorded_id(&repo, SIBLING_PHASE_RESERVATION_ID);
        let paths = [
            ("unclaimed.rs", ordinary_commit.as_str(), None),
            ("foreign.rs", foreign_commit.as_str(), None),
            ("conflict.rs", conflict_commit.as_str(), None),
            ("unclaimed.rs", conflict_commit.as_str(), None),
            ("foreign.rs", checkpoint.as_str(), None),
            ("unclaimed.rs", checkpoint.as_str(), None),
        ];
        let expected = format!(
            "{}{} {}",
            ambiguous_release_message(&id, &paths),
            open_claim_text(&open),
            open_reservation_checkpoint_message(&id, &foreign_commit, &foreign_id, None),
        );
        let mut response = first_release_ownership_response(&repo, &id, &expected);
        let Value::Array(ownership) = response["payload"]["checkpoint_ownership"].take() else {
            panic!("the refusal should report ownership evidence: {response}");
        };
        assert_reported_checkpoint_paths(
            &ownership,
            &id,
            &[
                ("unclaimed.rs", &ordinary_commit, "ordinary_commit"),
                ("foreign.rs", &foreign_commit, "ordinary_commit"),
                ("conflict.rs", &conflict_commit, "merge_conflict"),
            ],
        );
        let foreign_entries: Vec<_> = ownership
            .iter()
            .filter(|entry| entry["path"].is_null())
            .collect();
        assert_eq!(
            foreign_entries,
            [&serde_json::json!({
                "check": "foreign_work",
                "commit": foreign_commit,
                "reservation_id": foreign_id,
            })]
        );
    }

    #[track_caller]
    fn first_release_ownership_evidence(
        repo: &IntegrationRepository,
        id: &str,
        expected: &str,
    ) -> Vec<Value> {
        let mut response = first_release_ownership_response(repo, id, expected);
        let Value::Array(ownership) = response["payload"]["checkpoint_ownership"].take() else {
            panic!("the refusal should report ownership evidence: {response}");
        };
        ownership
    }

    #[track_caller]
    fn first_release_ownership_response(
        repo: &IntegrationRepository,
        id: &str,
        expected: &str,
    ) -> Value {
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let event_count = fixtures::read_journal(repo.root()).len();

        let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
        let response = assert_release_preserves_claim(&release, repo.root(), id, expected);
        assert_no_checkpoint_or_release_after(repo.root(), event_count);
        assert_eq!(snapshot(&repo.board(), id)["lifecycle"]["stage"], "active");
        response
    }

    #[track_caller]
    fn assert_reported_checkpoint_paths(
        ownership: &[Value],
        id: &str,
        expected: &[(&str, &str, &str)],
    ) {
        let paths_and_entries = ownership
            .iter()
            .filter_map(|entry| entry["path"].as_str().map(|path| (path, entry)));
        let paths: BTreeSet<_> = paths_and_entries.clone().map(|(path, _)| path).collect();
        assert_eq!(paths, expected.iter().map(|&(path, _, _)| path).collect());
        for &(path, commit, check) in expected {
            assert!(
                ownership.iter().any(|entry| {
                    entry["path"] == path && entry["commit"] == commit && entry["check"] == check
                }),
                "the refusal should report {check} for {path} at {commit}: {ownership:?}"
            );
        }
        for (path, entry) in paths_and_entries {
            assert_eq!(
                entry["command"],
                format!("cargo-berth check --reservation {id} --path {path}")
            );
        }
    }

    #[track_caller]
    fn assert_first_release_refuses_merge_path(template: LedgerTemplate, path: &str) {
        let (repo, id, checkpoint) = checkpoint_fixture(template);
        let open = claim_for_second_unit(&repo.recorded_lane(CHECKPOINT_LANE));
        let expected =
            ambiguous_release_message(&id, &[(path, &checkpoint, None)]) + &open_claim_text(&open);
        let _ = first_release_ownership_response(&repo, &id, &expected);
    }

    #[track_caller]
    fn assert_ambiguous_first_release(repo: &IntegrationRepository, id: &str, expected: &str) {
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
        let _ = assert_release_preserves_claim(&release, repo.root(), id, expected);
    }

    #[track_caller]
    fn assert_release_preserves_claim(
        release: &Output,
        root: &Path,
        id: &str,
        expected: &str,
    ) -> Value {
        let response = json(release);
        assert_eq!(
            release.status.code(),
            Some(USAGE_ERROR_EXIT_CODE),
            "{response}"
        );
        assert_eq!(response["payload"]["kind"], "no_facts");
        let findings = response["payload"]["checkpoint_ownership"]
            .as_array()
            .expect("the refusal should carry ownership evidence");
        let mut message = expected.to_owned();
        for finding in findings {
            if finding["check"] != "later_claim_suffix"
                && let Some(command) = finding["command"].as_str()
                && !command.starts_with("git show --stat ")
            {
                let path = finding["path"].as_str().expect("ownership path");
                write!(
                    message,
                    " For {path:?}, review ownership before you run `{command}`."
                )
                .expect("append recovery command");
            }
        }
        assert_eq!(response["message"], message);
        assert!(!findings.is_empty(), "{response}");
        assert!(fixtures::read_journal(root).iter().all(|event| {
            event["reservation_id"] != id
                || !matches!(event["op"].as_str(), Some("checkpoint" | "release"))
        }));
        response
    }

    fn ambiguous_release_message(id: &str, paths: &[(&str, &str, Option<&str>)]) -> String {
        let mut expected = format!(
            "Cannot prove a separate checkpoint for reservation {id}. The reservation remains active."
        );
        for &(path, commit, owner) in paths {
            write!(
                expected,
                " Cannot prove ownership of path {path:?} in commit {commit}."
            )
            .expect("append path to expected refusal");
            if let Some(owner) = owner {
                write!(expected, " Reservation {owner} protects this path.")
                    .expect("append owner to expected refusal");
            }
        }
        expected
    }

    fn open_reservation_checkpoint_message(
        id: &str,
        commit: &str,
        owner: &str,
        owner_unit: Option<&str>,
    ) -> String {
        let unit = owner_unit.map_or_else(String::new, |unit| format!("unit {unit}, "));
        format!(
            "The checkpoint range shares unlanded commit {commit} with open reservation {owner} \
             ({unit}tip {commit}). Create a new branch from `main` with only your own commits. \
             Abandon the old claims. For this claim, run \
             `cargo-berth release {id} --abandon --why 'Rebuilt on a new branch'`."
        )
    }

    fn closed_reservation_checkpoint_message(id: &str, commit: &str, owner: &str) -> String {
        format!(
            "{} The checkpoint range shares unlanded commit {commit} with reservation {owner}. cargo-berth cannot isolate your work in this range.\n1. Compare the commits with `main`.\n2. On a new branch, rebuild only your changes with the other owner.\n3. Check the claim boundaries before you retry `cargo-berth release {id}`.",
            ambiguous_release_message(id, &[])
        )
    }

    #[track_caller]
    fn assert_no_checkpoint_or_release_after(root: &Path, event_count: usize) {
        assert!(
            fixtures::read_journal(root)
                .iter()
                .skip(event_count)
                .all(|event| { !matches!(event["op"].as_str(), Some("checkpoint" | "release")) }),
            "the refusal must record no checkpoint or release"
        );
    }

    #[test]
    fn first_release_checkpoints_a_phase_at_its_directors_protected_tip() {
        let (repo, phase_id, checkpoint) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
        assert_first_release_tip(
            &repo,
            &recorded_id(&repo, DIRECTOR_RESERVATION_ID),
            "checkpointed",
            &checkpoint,
        );
        assert_first_release_tip(&repo, &phase_id, "checkpointed", &checkpoint);
    }

    #[track_caller]
    fn assert_first_release_checkpoints_fixture(template: LedgerTemplate) {
        let (repo, id, checkpoint) = checkpoint_fixture(template);
        assert_first_release_tip(&repo, &id, "checkpointed", &checkpoint);
    }

    #[track_caller]
    fn assert_first_release_tip(repo: &IntegrationRepository, id: &str, status: &str, tip: &str) {
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
        assert_release_tip(&release, repo.root(), id, status, tip);
    }

    #[track_caller]
    fn assert_release_tip(release: &Output, root: &Path, id: &str, status: &str, tip: &str) {
        let response = json(release);
        let exit_code = if status == "released" {
            0
        } else {
            RESERVATION_OPEN_EXIT_CODE
        };

        assert_eq!(
            release.status.code(),
            Some(exit_code),
            "{response}\n{}",
            String::from_utf8_lossy(&release.stderr)
        );
        assert_eq!(response["payload"]["data"]["status"], status, "{response}");
        assert_eq!(recorded_checkpoint_tip(root, id), tip);
    }

    #[test]
    fn first_release_refuses_one_start_when_the_claims_interleave() {
        let (repo, id, _) = checkpoint_fixture(ACTIVE_WITH_SHARED_PHASE_START);
        commit(
            &repo.recorded_lane(CHECKPOINT_LANE),
            "phase.rs",
            "phase again\n",
        );
        assert_first_release_stays_active(&repo, &id);
    }

    #[test]
    fn first_release_refuses_one_start_when_a_commit_fits_no_claim() {
        let rows: [fn(); 2] = [
            || {
                let (repo, id, _) = checkpoint_fixture(ACTIVE_WITH_SHARED_PHASE_START);
                let holder = repo.recorded_lane(CHECKPOINT_LANE);
                commit(&holder, "other.rs", "unclaimed\n");
                let first = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
                commit(&holder, "another.rs", "also unclaimed\n");
                let second = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
                let expected = ambiguous_release_message(
                    &id,
                    &[("other.rs", &first, None), ("another.rs", &second, None)],
                ) + &open_claim_text(&later_phase_id(&repo));
                let ownership = first_release_ownership_evidence(&repo, &id, &expected);
                assert_reported_checkpoint_paths(
                    &ownership,
                    &id,
                    &[
                        ("other.rs", &first, "ordinary_commit"),
                        ("another.rs", &second, "ordinary_commit"),
                    ],
                );
            },
            || {
                let (repo, id, checkpoint) =
                    checkpoint_fixture(MIXED_WORK_FROM_DIFFERENT_NESTED_SESSIONS);
                let owner = recorded_id(&repo, SIBLING_PHASE_RESERVATION_ID);
                let base = repo.git_stdout(
                    &repo.recorded_lane(CHECKPOINT_LANE),
                    &["rev-parse", "HEAD^"],
                );
                let expected = format!(
                    "{} The target is `main`. Separate the changes in {checkpoint} in claim order. Run the commands in this worktree. It must have no uncommitted changes. Replace <new-branch> with an unused branch name. Stop if any command fails. Exit code 8 from the last command is the correct result: the checkpoint is saved, and the reservation stays open. Check for changes with `git status --short`. The `git restore` steps overwrite uncommitted changes, even in files that this commit does not change.\n1. `git switch -c <new-branch> {base}`\n2. `git restore --source={checkpoint} --staged --worktree -- ':(top,literal)phase.rs'`\n3. `git commit -C {checkpoint}`\n4. `git restore --source={checkpoint} --staged --worktree -- :/`\n5. `git commit -C {checkpoint}`\n6. `cargo-berth release {id}`",
                    ambiguous_release_message(&id, &[("plan.md", &checkpoint, Some(&owner))])
                );
                assert_ambiguous_first_release(&repo, &id, &expected);
                assert_eq!(snapshot(&repo.board(), &id)["lifecycle"]["stage"], "active");
            },
        ];
        std::thread::scope(|scope| {
            let outcomes = rows.map(|row| scope.spawn(row));
            for outcome in outcomes {
                outcome.join().expect("the shared start case should pass");
            }
        });
    }

    #[test]
    fn later_claim_ignores_work_already_on_trunk() {
        let (repo, first, tip) = checkpoint_fixture(ACTIVE_BEFORE_LATER_PHASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        commit(repo.root(), "trunk.rs", "work on main\n");
        repo.git(&holder, &["merge", "--quiet", "--no-edit", "main"]);

        let release = berth(&holder, &["release", &first, "--json"], FIRST_RUN);
        assert_release_tip(&release, repo.root(), &first, "checkpointed", &tip);
    }

    #[test]
    fn first_release_proves_two_later_claim_boundaries() {
        let (repo, first, tip) = checkpoint_fixture(ACTIVE_BEFORE_LATER_PHASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let second = later_phase_id(&repo);
        let third = session_claim(&holder, "file:last.rs", "third-owner");
        commit(&holder, "last.rs", "third phase\n");

        let release = berth(&holder, &["release", &first, "--json"], FIRST_RUN);
        assert_release_tip(&release, repo.root(), &first, "checkpointed", &tip);
        let board = repo.board();
        for id in [&second, &third] {
            assert_eq!(snapshot(&board, id)["lifecycle"]["stage"], "active");
        }
    }

    #[test]
    fn first_release_refuses_interleaved_later_claims() {
        let (repo, first, _) = checkpoint_fixture(ACTIVE_BEFORE_LATER_PHASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let _third = session_claim(&holder, "file:last.rs", "third-owner");
        commit(&holder, "later.rs", "second phase resumed\n");

        let release = berth(&holder, &["release", &first, "--json"], FIRST_RUN);
        assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
        assert!(
            json(&release)["message"]
                .as_str()
                .expect("the refusal should have a message")
                .contains("later.rs")
        );
        assert_eq!(
            snapshot(&repo.board(), &first)["lifecycle"]["stage"],
            "active"
        );
    }

    #[test]
    fn first_release_takes_work_on_an_earlier_claim_its_owner_left() {
        let (repo, holder, earlier, id) = claim_after_earlier_session_claim("phase-owner");
        commit(&holder, "earlier.rs", "work of the later claim\n");
        let head = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        fixtures::assert_reservation_open(&berth(&holder, &["release", &id, "--json"], FIRST_RUN));
        assert_eq!(recorded_checkpoint_tip(repo.root(), &id), head);
        assert_eq!(
            snapshot(&repo.board(), &earlier)["lifecycle"]["stage"],
            "active"
        );
    }

    #[test]
    fn first_release_keeps_work_on_an_earlier_claim_another_session_selects() {
        std::thread::scope(|scope| {
            let active = scope.spawn(|| {
                let (repo, holder, _, id) = claim_after_earlier_session_claim("other-session");
                commit(&holder, "earlier.rs", "work of the later claim\n");
                assert_first_release_stays_active(&repo, &id);
            });
            let landed = scope.spawn(|| {
                let (repo, id, checkpoint) =
                    checkpoint_fixture(DIFFERENT_SESSION_AFTER_LANDED_CHECKPOINT);
                assert_earlier_checkpoint_still_outstanding(&repo);
                let holder = repo.recorded_lane(CHECKPOINT_LANE);
                repo.git(&holder, &["reset", "--hard", "HEAD^"]);
                commit(
                    &holder,
                    "src/extra.rs",
                    "work only the earlier claim covers\n",
                );
                let extra = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
                repo.git(&holder, &["cherry-pick", &checkpoint]);

                let event_count = fixtures::read_journal(repo.root()).len();
                let release = berth(&holder, &["release", &id, "--json"], SECOND_RUN);
                let expected = ambiguous_release_message(&id, &[("src/extra.rs", &extra, None)])
                    + &open_claim_text(&recorded_id(&repo, SIBLING_PHASE_RESERVATION_ID));
                let _ = assert_release_preserves_claim(&release, repo.root(), &id, &expected);
                assert_no_checkpoint_or_release_after(repo.root(), event_count);
            });
            active
                .join()
                .expect("the earlier active claim case should pass");
            landed
                .join()
                .expect("the earlier landed claim case should pass");
        });
    }

    #[test]
    fn first_release_checkpoints_work_covered_by_the_directors_selected_claim() {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let director = session_claim(&holder, "file:plan.md", "previous-director");
        succeed(&super::run_berth_with_session(
            &holder,
            &[
                "check",
                "--reservation",
                &director,
                "--path",
                "plan.md",
                "--json",
            ],
            "director",
        ));
        assert!(fixtures::read_journal(repo.root()).iter().any(|event| {
            event["op"] == "select_session_reservation"
                && event["reservation_id"] == director
                && event["session_id"] == "director"
        }));
        commit(&holder, "plan.md", "plan before the phase\n");
        let phase = session_claim(&holder, "file:phase.rs", "director.phase-4");
        write(&holder, "plan.md", "plan during the phase\n");
        write(&holder, "phase.rs", "phase work\n");
        repo.git(&holder, &["add", "plan.md", "phase.rs"]);
        repo.git(&holder, &["commit", "--quiet", "-m", "phase work"]);
        let head = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        assert_first_release_tip(&repo, &phase, "checkpointed", &head);
        assert_eq!(
            snapshot(&repo.board(), &director)["lifecycle"]["stage"],
            "active"
        );
    }

    #[derive(Clone, Copy)]
    enum SharedCommitOwner {
        Active,
        Kept,
    }

    #[test]
    fn first_release_steps_separate_an_active_claim() {
        check_shared_commit_steps(SharedCommitOwner::Active);
    }

    #[test]
    fn first_release_steps_preserve_the_pushed_branch_after_keep_work() {
        check_shared_commit_steps(SharedCommitOwner::Kept);
    }

    #[derive(Clone, Copy)]
    enum ClaimStarts {
        Same,
        Different,
        ThirdPhase,
        DeletedPath,
    }

    fn check_shared_commit_steps(owner: SharedCommitOwner) {
        std::thread::scope(|scope| {
            for starts in [
                ClaimStarts::Same,
                ClaimStarts::Different,
                ClaimStarts::ThirdPhase,
                ClaimStarts::DeletedPath,
            ] {
                scope.spawn(move || check_shared_commit_row(owner, starts));
            }
        });
    }

    fn check_shared_commit_row(owner: SharedCommitOwner, starts: ClaimStarts) {
        let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let path = if matches!(starts, ClaimStarts::DeletedPath) {
            commit(&holder, "prior file.rs", "original\n");
            "prior file.rs"
        } else {
            "earlier.rs"
        };
        let earlier = session_claim(&holder, &format!("file:{path}"), "alpha");
        if matches!(starts, ClaimStarts::Different) {
            commit(&holder, path, "previous phase\n");
        }
        let id = session_claim(&holder, "file:later.rs", "beta.phase-1");
        if matches!(starts, ClaimStarts::ThirdPhase) {
            session_claim(&holder, "file:third.rs", "beta.phase-2");
        }
        let base = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        if matches!(starts, ClaimStarts::DeletedPath) {
            repo.git(&holder, &["rm", "--", path]);
        } else {
            write(&holder, path, "shared work\n");
            repo.git(&holder, &["add", path]);
        }
        commit(&holder, "later.rs", "new work\n");
        let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        let origin = tempdir().expect("create the origin");
        if matches!(owner, SharedCommitOwner::Kept) {
            push_and_keep(&repo, &holder, origin.path(), &earlier);
        }
        let refusal = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        let response = json(&refusal);
        assert_eq!(
            refusal.status.code(),
            Some(USAGE_ERROR_EXIT_CODE),
            "{response}"
        );
        let message = response["message"].as_str().expect("read the refusal");
        let findings = response["payload"]["checkpoint_ownership"]
            .as_array()
            .expect("ownership findings");
        let finding = findings
            .iter()
            .find(|entry| entry["reservation_id"] == earlier)
            .expect("protecting claim");
        assert_eq!(finding["reservation_id"], earlier, "{response}");
        assert_eq!(finding["commit"], tip);
        if matches!(owner, SharedCommitOwner::Active) {
            assert_eq!(finding["check"], "protected_by_other_work");
            assert_eq!(finding["path"], path);
            assert_eq!(finding["command"], format!("git show --stat {tip}"));
        } else {
            assert_eq!(finding["check"], "foreign_work");
            if matches!(starts, ClaimStarts::ThirdPhase) {
                assert!(
                    message.contains("cargo-berth cannot isolate your work in this range."),
                    "{message}"
                );
                assert!(!message.contains("git cherry-pick"), "{message}");
                return;
            }
        }
        if matches!(starts, ClaimStarts::Different) || matches!(owner, SharedCommitOwner::Kept) {
            assert_replay_message(owner, &earlier, &id, &tip, &base, message);
        }
        run_checkpoint_steps(&repo, &holder, &id, message);
        let new_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        assert_ne!(new_tip, tip);
        let ancestor = if matches!(owner, SharedCommitOwner::Active)
            && !matches!(starts, ClaimStarts::Different)
        {
            assert_eq!(
                snapshot(&repo.board(), &earlier)["lifecycle"]["stage"],
                "active"
            );
            "HEAD^^"
        } else {
            "HEAD^"
        };
        assert_eq!(repo.git_stdout(&holder, &["rev-parse", ancestor]), base);
        assert_eq!(
            repo.git_stdout(&holder, &["rev-parse", "HEAD^{tree}"]),
            repo.git_stdout(&holder, &["rev-parse", &format!("{tip}^{{tree}}")])
        );
        if matches!(owner, SharedCommitOwner::Kept) {
            repo.git(&holder, &["push", "origin", "rebuilt"]);
            assert_eq!(
                repo.git_stdout(origin.path(), &["rev-parse", CHECKPOINT_LANE]),
                tip
            );
            assert_eq!(
                repo.git_stdout(origin.path(), &["rev-parse", "rebuilt"]),
                new_tip
            );
        }
    }

    fn push_and_keep(repo: &IntegrationRepository, holder: &Path, origin: &Path, earlier: &str) {
        repo.git(origin, &["init", "--bare", "--quiet"]);
        repo.git(
            holder,
            &[
                "remote",
                "add",
                "origin",
                origin.to_str().expect("origin path"),
            ],
        );
        repo.git(holder, &["push", "origin", CHECKPOINT_LANE]);
        succeed(&berth(
            holder,
            &[
                "release",
                earlier,
                "--keep-work",
                "--why",
                "Keep the original work",
            ],
            FIRST_RUN,
        ));
    }

    fn assert_replay_message(
        owner: SharedCommitOwner,
        earlier: &str,
        id: &str,
        tip: &str,
        base: &str,
        message: &str,
    ) {
        let guidance = format!(
            "The target is `main`. Confirm that all changes in {tip} belong in this checkpoint. Run the commands in this worktree. It must have no uncommitted changes. Replace <new-branch> with an unused branch name. Stop if any command fails. Exit code 8 from the last command is the correct result: the checkpoint is saved, and the reservation stays open."
        );
        let expected = match owner {
            SharedCommitOwner::Active => format!(
                "{} {guidance} Only the holder of reservation {earlier} can approve and run step 1. Do not run it for another holder. Wait until step 1 succeeds before you start step 2.\n1. Only if the holder of {earlier} agrees, that holder runs `cargo-berth release {earlier} --keep-work --why 'Keep the saved work'`.\n2. `git switch -c <new-branch> {base}`\n3. `git cherry-pick -x {tip}`\n4. `cargo-berth release {id}`",
                ambiguous_release_message(id, &[("earlier.rs", tip, Some(earlier))])
            ),
            SharedCommitOwner::Kept => format!(
                "{} The checkpoint range shares unlanded commit {tip} with reservation {earlier}. {guidance}\n1. `git switch -c <new-branch> {base}`\n2. `git cherry-pick -x {tip}`\n3. `cargo-berth release {id}`",
                ambiguous_release_message(id, &[])
            ),
        };
        assert_eq!(message, expected);
    }

    fn run_checkpoint_steps(repo: &IntegrationRepository, holder: &Path, id: &str, message: &str) {
        let bin = Path::new(BERTH).parent().expect("cargo-berth directory");
        let path = std::env::var_os("PATH").expect("fixture PATH");
        let search = std::env::join_paths(
            std::iter::once(bin.to_owned()).chain(std::env::split_paths(&path)),
        )
        .expect("include cargo-berth in PATH");
        let mut steps = message.lines().skip(1).enumerate().peekable();
        while let Some((index, line)) = steps.next() {
            let step = line
                .strip_prefix(&format!("{}. ", index + 1))
                .expect("numbered step");
            let command = step
                .split('`')
                .nth(1)
                .expect("printed command")
                .replace("<new-branch>", "rebuilt");
            let mut shell = berth_command("sh");
            shell
                .current_dir(holder)
                .env("PATH", &search)
                .env("CARGO_BERTH_RUN", FIRST_RUN);
            if command.contains("--keep-work") {
                assert_eq!(index, 0);
                shell.env("CARGO_BERTH_SESSION_ID", "alpha");
            } else {
                shell.env("CARGO_BERTH_SESSION_ID", "beta.phase-1");
            }
            let mut run = |command: &str| {
                shell
                    .args(["-c", command])
                    .output()
                    .expect("run the printed command")
            };
            let printed_step = if steps.peek().is_some() {
                PrintedStep::Rebuild
            } else {
                PrintedStep::Checkpoint
            };
            match printed_step {
                PrintedStep::Rebuild => succeed(&run(&command)),
                PrintedStep::Checkpoint => {
                    assert_eq!(command, format!("cargo-berth release {id}"));
                    if message.contains("git restore") {
                        fixtures::assert_reservation_open(&run(&command));
                    } else {
                        let output = run(&format!("{command} --json"));
                        fixtures::assert_reservation_open(&output);
                        assert_eq!(
                            json(&output)["payload"]["data"]["status"],
                            "checkpointed",
                            "{message}"
                        );
                    }
                },
            }
        }
        assert_eq!(
            recorded_checkpoint_tip(repo.root(), id),
            repo.git_stdout(holder, &["rev-parse", "HEAD"])
        );
    }

    /// The older claims protect paths that a later phase group changed. A scope request does not
    /// make the release pass. The arrival of the commits on the target does.
    #[test]
    fn first_release_names_older_claims_until_their_commits_land() {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let first = session_claim_with(
            &holder,
            &[
                "file:docs/a.md",
                "file:docs/b.md",
                "--plan",
                "docs/plan.md",
                "--phase",
                "editor-2",
            ],
            "alpha",
        );
        commit(&holder, "docs/a.md", "first claim\n");
        let second = session_claim(&holder, "file:docs/c.md", "gamma");
        commit(&holder, "docs/c.md", "second claim\n");
        session_claim(&holder, "file:group.rs", "beta.phase-1");
        commit(&holder, "group.rs", "group work\n");
        let id = session_claim(&holder, "file:later.rs", "beta.phase-2");
        let commits = [
            ("docs/a.md", "later edit\n"),
            ("docs/b.md", "later edit\n"),
            ("docs/a.md", "last edit\n"),
            ("docs/c.md", "later edit\n"),
        ]
        .map(|(path, text)| {
            commit(&holder, path, text);
            repo.git_stdout(&holder, &["rev-parse", "HEAD"])
        });
        let release = || {
            berth_command(BERTH)
                .args(["release", &id, "--json"])
                .current_dir(&holder)
                .env("CARGO_BERTH_RUN", FIRST_RUN)
                .env("CARGO_BERTH_SESSION_ID", "beta.phase-2")
                .output()
                .expect("release should run")
        };

        let response = json(&release());
        let findings = response["payload"]["checkpoint_ownership"]
            .as_array()
            .expect("ownership findings");
        assert_eq!(findings.len(), commits.len(), "{response}");
        for (finding, commit) in findings.iter().zip(&commits) {
            assert_eq!(finding["commit"], *commit);
            assert_eq!(finding["check"], "ordinary_commit");
            assert_eq!(finding["command"], format!("cargo-berth release {id}"));
        }
        let message = format!(
            "Cannot prove a separate checkpoint for reservation {id}. The reservation remains active. \
             Older claim {first} (phase editor-2) protects \"docs/a.md\", \"docs/b.md\". \
             Older claim {second} protects \"docs/c.md\". \
             Commits {} changed them. When these commits are on `main`, run `cargo-berth release {id}`.",
            commits.join(", "),
        );
        assert_eq!(response["message"], message);

        for path in ["docs/a.md", "docs/b.md", "docs/c.md"] {
            succeed(&berth(
                &holder,
                &["check", "--reservation", &id, "--path", path, "--json"],
                FIRST_RUN,
            ));
        }
        let response = json(&release());
        assert_eq!(
            response["payload"]["checkpoint_ownership"][0]["check"],
            "protected_by_other_work"
        );
        assert_eq!(response["message"], message);

        repo.git(
            repo.root(),
            &["merge", "--quiet", "--ff-only", CHECKPOINT_LANE],
        );
        succeed(&release());
    }

    #[test]
    fn first_release_reports_work_protected_by_a_renewed_claim() {
        let (repo, holder, earlier, id) = claim_after_earlier_session_claim("phase-owner");
        succeed(&berth(&holder, &["renew", &earlier, "--json"], FIRST_RUN));
        commit(&holder, "earlier.rs", "work of the later claim\n");
        let head = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
        let expected = ambiguous_release_message(&id, &[("earlier.rs", &head, Some(&earlier))]);
        assert_eq!(
            first_release_ownership_evidence(&repo, &id, &expected),
            [serde_json::json!({
                "path": "earlier.rs",
                "check": "protected_by_other_work",
                "commit": head,
                "reservation_id": earlier,
                "command": format!(
                    "cargo-berth release {earlier} --keep-work --why 'Keep the saved work'"
                ),
            })]
        );
        succeed(&berth(
            &holder,
            &[
                "release",
                &earlier,
                "--keep-work",
                "--why",
                "Keep the saved work",
            ],
            FIRST_RUN,
        ));
        assert_first_release_tip(&repo, &id, "checkpointed", &head);
    }

    /// Claim `earlier.rs` as session `phase-owner`, commit to it, then claim `later.rs` as
    /// `later_session`. Return the repository, the lane, and the two reservation ids.
    fn claim_after_earlier_session_claim(
        later_session: &str,
    ) -> (IntegrationRepository, PathBuf, String, String) {
        let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let earlier = session_claim(&holder, "file:earlier.rs", "phase-owner");
        commit(&holder, "earlier.rs", "work of the earlier claim\n");
        let id = session_claim(&holder, "file:later.rs", later_session);
        (repo, holder, earlier, id)
    }

    fn session_claim(root: &Path, scope: &str, session: &str) -> String {
        session_claim_with(root, &[scope], session)
    }

    /// Open a claim of another unit in the worktree. That unit can own each unreserved file, so a
    /// first release refuses the file.
    fn claim_for_second_unit(root: &Path) -> String {
        session_claim(root, "file:second-unit.rs", SECOND_UNIT_SESSION)
    }

    fn session_claim_with(root: &Path, arguments: &[&str], session: &str) -> String {
        let claimed = session_claim_output(root, arguments, session);
        succeed(&claimed);
        fixtures::claim_id(&claimed)
    }

    fn session_claim_output(root: &Path, arguments: &[&str], session: &str) -> Output {
        berth_command(BERTH)
            .arg("claim")
            .args(arguments)
            .args(["--run", FIRST_RUN, "--json"])
            .current_dir(root)
            .env("CARGO_BERTH_SESSION_ID", session)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove("CARGO_BERTH_BYPASS")
            .output()
            .expect("session claim should run")
    }

    fn recorded_checkpoint_tip(root: &Path, id: &str) -> Value {
        fixtures::read_journal(root)
            .into_iter()
            .find(|event| event["op"] == "checkpoint" && event["reservation_id"] == id)
            .map(|mut event| event["protected_tip"].take())
            .expect("release should record a checkpoint")
    }

    #[test]
    fn first_release_excludes_an_older_same_checkout_phases_later_commit() {
        assert_interleaved_first_release_stays_active(ACTIVE_WITH_INTERLEAVED_OLDER_PHASE);
    }

    #[test]
    fn first_release_checks_foreign_commits_before_the_supplied_start() {
        assert_interleaved_first_release_stays_active(ACTIVE_WITH_BACKDATED_FOREIGN_START);
    }

    #[test]
    fn first_release_excludes_an_older_outstanding_phases_recorded_tip() {
        let (repo, id, tip) = checkpoint_fixture(ACTIVE_AFTER_OUTSTANDING_PHASE);
        let response = assert_first_release_stays_active(&repo, &id);
        let findings = response["payload"]["checkpoint_ownership"]
            .as_array()
            .expect("ownership findings");
        let path = findings
            .iter()
            .find(|entry| entry["check"] == "protected_by_other_work")
            .expect("protected path");
        assert_eq!(path["command"], format!("git show --stat {tip}"));
        let protected = path["path"].as_str().expect("protected path");
        assert!(
            response["message"]
                .as_str()
                .expect("refusal")
                .contains(&format!(
                    " For {protected:?}, review ownership with `git show --stat {tip}`."
                )),
            "{response}"
        );
        assert!(findings.iter().any(|entry| entry["check"] == "foreign_work"
            && entry["reservation_id"] == path["reservation_id"]));
    }

    #[test]
    fn first_release_checkpoints_the_next_phase_after_the_previous_tip_lands() {
        let rows: [(&str, fn()); 4] = [
            ("same session base", || {
                assert_next_phase_checkpoints(NEXT_PHASE_AFTER_LANDED_CHECKPOINT);
            }),
            ("different session base", || {
                assert_next_phase_checkpoints(DIFFERENT_SESSION_AFTER_LANDED_CHECKPOINT);
            }),
            ("clean trunk merge", || {
                assert_next_phase_checkpoints_after_trunk_merge(
                    DIFFERENT_SESSION_AFTER_LANDED_CHECKPOINT,
                    "refs/heads/main",
                );
            }),
            ("earlier checkpoint on a different target", || {
                assert_next_phase_checkpoints_after_trunk_merge(
                    DIFFERENT_TARGET_AFTER_LANDED_CHECKPOINT,
                    "refs/heads/integration",
                );
            }),
        ];
        std::thread::scope(|scope| {
            let outcomes = rows.map(|(name, row)| (name, scope.spawn(row)));
            let failures: Vec<_> = outcomes
                .into_iter()
                .filter_map(|(name, outcome)| outcome.join().err().map(|_| name))
                .collect();
            assert!(failures.is_empty(), "failed cases: {failures:?}");
        });
    }

    fn assert_next_phase_checkpoints(template: LedgerTemplate) {
        let (repo, id, checkpoint) = checkpoint_fixture(template);
        assert_earlier_checkpoint_still_outstanding(&repo);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let release = berth(&holder, &["release", &id, "--json"], SECOND_RUN);
        assert_release_tip(&release, repo.root(), &id, "checkpointed", &checkpoint);
    }

    fn assert_next_phase_checkpoints_after_trunk_merge(
        template: LedgerTemplate,
        earlier_target: &str,
    ) {
        let (repo, holder, id) = next_phase_after_trunk_advances(template);
        let earlier_tip = earlier_outstanding_checkpoint(&repo);
        assert_eq!(
            repo.git_stdout(
                repo.root(),
                &[
                    "for-each-ref",
                    "--contains",
                    &earlier_tip,
                    "--format=%(refname)",
                    "refs/heads/main",
                    "refs/heads/integration",
                    "refs/remotes",
                ],
            ),
            earlier_target
        );
        repo.git(
            &holder,
            &["merge", "--quiet", "--no-ff", "--no-edit", "main"],
        );
        commit(&holder, "src/phase.rs", "later phase work\n");
        let checkpoint = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);

        let release = berth(&holder, &["release", &id, "--json"], SECOND_RUN);
        assert_release_tip(&release, repo.root(), &id, "checkpointed", &checkpoint);
    }

    fn next_phase_after_trunk_advances(
        template: LedgerTemplate,
    ) -> (IntegrationRepository, PathBuf, String) {
        let (repo, id, _) = checkpoint_fixture(template);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        repo.git(&holder, &["reset", "--hard", "HEAD^"]);
        commit(repo.root(), "README.md", "trunk work\n");
        (repo, holder, id)
    }

    fn assert_earlier_checkpoint_still_outstanding(repo: &IntegrationRepository) {
        let earlier_tip = earlier_outstanding_checkpoint(repo);
        repo.git(
            repo.root(),
            &[
                "merge-base",
                "--is-ancestor",
                &earlier_tip,
                "refs/heads/main",
            ],
        );
    }

    fn earlier_outstanding_checkpoint(repo: &IntegrationRepository) -> String {
        let earlier_id = recorded_id(repo, SIBLING_PHASE_RESERVATION_ID);
        let earlier_tip = recorded_checkpoint_tip(repo.root(), &earlier_id);
        assert!(
            fixtures::read_journal(repo.root())
                .iter()
                .all(|event| event["reservation_id"] != earlier_id || event["op"] != "release"),
            "the earlier checkpoint should still be outstanding"
        );
        earlier_tip
            .as_str()
            .expect("the protected tip should be a commit")
            .to_owned()
    }

    #[test]
    fn first_release_excludes_an_older_phases_kept_checkpoint() {
        let (repo, id, earlier_tip) = checkpoint_fixture(ACTIVE_AFTER_OUTSTANDING_PHASE);
        let journal = fixtures::read_journal(repo.root());
        let earlier = journal
            .iter()
            .find(|event| event["op"] == "resnapshot")
            .and_then(|event| event["reservation_id"].as_str())
            .expect("the earlier phase should record its new tip");
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        succeed(&berth(
            &holder,
            &[
                "release",
                earlier,
                "--keep-work",
                "--why",
                "later phase",
                "--json",
            ],
            FIRST_RUN,
        ));
        assert_eq!(
            repo.git_stdout(&holder, &["rev-parse", "HEAD^"]),
            earlier_tip
        );
        assert_first_release_stays_active(&repo, &id);
    }

    #[test]
    fn first_release_reports_a_shared_unlanded_kept_checkpoint() {
        let (repo, id, kept_tip) = checkpoint_fixture(ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT);
        let journal = fixtures::read_journal(repo.root());
        let later = journal[kept_release_index(&journal)]["reservation_id"]
            .as_str()
            .expect("kept release should name its reservation");
        let expected = closed_reservation_checkpoint_message(&id, &kept_tip, later);
        assert_eq!(
            first_release_ownership_evidence(&repo, &id, &expected),
            [serde_json::json!({
                "check": "foreign_work",
                "commit": kept_tip,
                "reservation_id": later,
            })]
        );
    }

    #[test]
    fn first_release_reports_a_failed_shared_commit_read() {
        let (repo, id, kept_tip) = checkpoint_fixture(ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT);
        let root = repo.root();
        let trunk = repo.git_stdout(root, &["rev-parse", "main"]);
        let later_start = repo.git_stdout(root, &["rev-parse", &format!("{kept_tip}^")]);
        assert_failed_shared_commit_read_refuses(
            &repo,
            &id,
            &format!("{kept_tip} ^{trunk} ^{later_start} ^{trunk}"),
        );
    }

    /// Assert that the first release of `id` refuses when Git cannot read `revisions`, the
    /// arguments of the search for a shared unlanded commit.
    #[track_caller]
    fn assert_failed_shared_commit_read_refuses(
        repo: &IntegrationRepository,
        id: &str,
        revisions: &str,
    ) {
        let events_before = fixtures::read_journal(repo.root()).len();
        let release = checkpoint_release_with_git_fixture(
            repo,
            id,
            &format!("*' rev-list --max-count=1 {revisions} '*"),
            "printf '%s\\n' 'fatal: fixture revision walk failed' >&2; exit 128",
        );
        assert_unavailable_checkpoint_evidence(
            &release,
            &format!(
                "Cannot read a shared unlanded commit in {revisions} for reservation {id}: git rev-list at {} exited 128: fatal: fixture revision walk failed. The reservation remains active. Restore the checkpoint evidence. Run `cargo-berth release {id}`.",
                repo.recorded_lane(CHECKPOINT_LANE)
                    .canonicalize()
                    .expect("checkout root")
                    .display()
            ),
        );
        assert_no_checkpoint_or_release_after(repo.root(), events_before);
    }

    #[test]
    fn first_release_reports_a_failed_merge_history_read_without_stderr() {
        let (repo, id, tip) = checkpoint_fixture(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
        let root = repo.root();
        let start = repo.git_stdout(root, &["rev-parse", &format!("{tip}^")]);
        let trunk = repo.git_stdout(root, &["rev-parse", "main"]);
        let events_before = fixtures::read_journal(root).len();
        let release = checkpoint_release_with_git_fixture(
            &repo,
            &id,
            "*' rev-list --topo-order --reverse --no-commit-header '*",
            "exit 128",
        );
        assert_unavailable_checkpoint_evidence(
            &release,
            &format!(
                "Cannot read the merge history of {tip} ^{start} ^{trunk} for reservation {id}: git rev-list at {} exited 128. The reservation remains active. Restore the checkpoint evidence. Run `cargo-berth release {id}`.",
                repo.recorded_lane(CHECKPOINT_LANE)
                    .canonicalize()
                    .expect("checkout root")
                    .display()
            ),
        );
        assert_no_checkpoint_or_release_after(root, events_before);
    }

    fn berth_refs(root: &Path) -> String { GIT.stdout(root, ["for-each-ref", "refs/cargo-berth/"]) }

    fn remove_saved_commit(fixture: &Repository) -> (String, String) {
        let id = save_checkpoint(fixture);
        let missing = head_of(&fixture.holder);
        reset_claim_branch(&fixture.holder);
        GIT.run(&fixture.holder, ["update-ref", "-d", "ORIG_HEAD"]);
        prune_commit(fixture.trunk(), &missing);
        (id, missing)
    }

    #[test]
    fn an_unreadable_trunk_keeps_a_missing_checkpoint_open_without_a_ref() {
        let fixture = Repository::new();
        let root = fixture.trunk();
        let (id, missing) = remove_saved_commit(&fixture);
        remove_trunk(&fixture);
        let observed = assert_board_stage(&fixture, &id, "outstanding");
        assert_eq!(
            snapshot(&observed, &id)["integration_evidence"]["status"]["status"],
            "object_unknown"
        );
        let before = berth_refs(root);
        let release = berth(&fixture.outsider, &["release", &id, "--json"], THIRD_RUN);
        let answer = assert_release_answer(&release, RESERVATION_UNJUDGED_EXIT_CODE, "open");
        assert_eq!(answer["status"], "object_unknown");
        assert_eq!(answer["payload"]["cause"]["kind"], "object_missing");
        assert_eq!(answer["payload"]["cause"]["object_id"], missing);
        assert_eq!(berth_refs(root), before);
        assert_board_stage(&fixture, &id, "outstanding");
    }

    #[test]
    fn a_live_holder_with_pending_files_keeps_its_missing_checkpoint_open() {
        let fixture = Repository::new();
        let root = fixture.trunk();
        let (id, missing) = remove_saved_commit(&fixture);
        write(&fixture.holder, "branch.rs", "pending work\n");

        assert_board_stage(&fixture, &id, "outstanding");
        let before = berth_refs(root);
        assert!(!before.contains(&missing));
        let release = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        let answer = assert_release_answer(&release, RESERVATION_OPEN_EXIT_CODE, "open");
        assert_message_names(&answer, &[&missing]);
        assert_eq!(berth_refs(root), before);
        assert_board_stage(&fixture, &id, "outstanding");
    }

    #[test]
    fn first_release_reports_a_missing_holder_checkpoint_commit() {
        let fixture = Repository::new();
        let root = fixture.trunk();
        let holder = claim(&fixture.holder, "file:a.rs", FIRST_RUN);
        commit(&fixture.holder, "a.rs", "holder work\n");
        let missing = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        let checkpoint = berth(&fixture.holder, &["release", &holder, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&checkpoint);
        assert_eq!(json(&checkpoint)["status"], "outstanding");

        let requester = claim(&fixture.outsider, "file:b.rs", SECOND_RUN);
        commit(&fixture.outsider, "b.rs", "requester work\n");
        let tip = GIT.stdout(&fixture.outsider, ["rev-parse", "HEAD"]);

        // Remove the holder's commit from Git but keep its checkpoint in the journal.
        GIT.run(
            root,
            [
                "worktree",
                "remove",
                "--force",
                fixture.holder.to_str().expect("holder path"),
            ],
        );
        GIT.run(root, ["branch", "-D", "holder"]);
        prune_commit(root, &missing);
        // Advance the target so the board evaluates the missing checkpoint again.
        commit(root, "trunk.rs", "independent trunk work\n");
        assert_eq!(
            snapshot(&board(root), &holder)["integration_evidence"]["status"]["status"],
            "object_unknown"
        );

        let events_before = fixtures::read_journal(root).len();
        let release = berth(
            &fixture.outsider,
            &["release", &requester, "--json"],
            SECOND_RUN,
        );
        let response = json(&release);
        assert_eq!(response["status"], "invalid_input", "{response}");
        assert_eq!(response["payload"]["kind"], "no_facts");
        assert!(
            !response["message"]
                .as_str()
                .expect("release refusal")
                .contains("Cannot read the evidence")
        );
        assert_unavailable_checkpoint_evidence(
            &release,
            &format!(
                "Cannot read the merge bases of {tip} and {missing} (holder reservation {holder}) for requesting reservation {requester}: git merge-base at {} exited 128: fatal: Not a valid commit name {missing}. The reservation remains active. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve {holder} --retire-orphan --why <why>`.",
                fixture
                    .outsider
                    .canonicalize()
                    .expect("checkout root")
                    .display()
            ),
        );
        assert_no_checkpoint_or_release_after(root, events_before);
    }

    /// Each path has its own advice, because one name has a wrong encoding and the other does not.
    #[test]
    fn first_release_reports_an_unreadable_path_from_git_log() {
        let (repo, id, tip) = checkpoint_fixture(ACTIVE_WITH_SHARED_PHASE_START);
        let root = repo.root();
        let parent = repo.git_stdout(root, &["rev-parse", &format!("{tip}^")]);
        let events_before = fixtures::read_journal(root).len();
        let encoding = String::from_utf8(b"bad\xff.rs".to_vec())
            .expect_err("the Git path contains an invalid byte")
            .to_string();
        for (printed, named, cause, advice) in [
            (
                r"bad\377.rs",
                r"bad\xff.rs",
                encoding.as_str(),
                "Then give the file a valid UTF-8 name in each of your commits that has it, for example with `git rebase`.",
            ),
            (
                r"bad\\name.rs",
                r"bad\\name.rs",
                r"invalid repository-relative reservation scope path: bad\name.rs",
                "Then rename the file in each of your commits that has it, for example with `git rebase`. The name must not contain a backslash or start with a drive prefix such as `C:`.",
            ),
        ] {
            let release = checkpoint_release_with_git_fixture(
                &repo,
                &id,
                "*' log '*' --first-parent '*",
                &format!(
                    "printf '\\000cargo-berth-range-commit\\000{tip}\\000{parent}\\000\\n{printed}\\000'; exit 0"
                ),
            );
            assert_unavailable_checkpoint_evidence(
                &release,
                &format!(
                    "Cannot read the reservation scope for path \"{named}\" for reservation {id}: {cause}. The reservation remains active. First run `git branch <name> HEAD`, because a rewrite can remove the last ref of a commit. {advice} Run `cargo-berth release {id}`."
                ),
            );
        }
        assert_no_checkpoint_or_release_after(root, events_before);
    }

    fn checkpoint_release_with_git_fixture(
        repo: &IntegrationRepository,
        id: &str,
        pattern: &str,
        script: &str,
    ) -> Output {
        berth_with_git_fixture(
            &repo.recorded_lane(CHECKPOINT_LANE),
            &["release", id, "--json"],
            pattern,
            script,
        )
    }

    /// Run `cargo-berth` in `root`. A Git command that fits `pattern` runs `script` instead.
    fn berth_with_git_fixture(
        root: &Path,
        arguments: &[&str],
        pattern: &str,
        script: &str,
    ) -> Output {
        let (_wrapper, path) = super::git_wrapper(&format!(
            "#!/bin/sh\ncase \" $* \" in {pattern}) {script} ;; esac\nexec \"$CARGO_BERTH_TEST_REAL_GIT\" \"$@\"\n"
        ));
        berth_command(BERTH)
            .args(arguments)
            .current_dir(root)
            .env("PATH", path)
            .env("CARGO_BERTH_TEST_REAL_GIT", real_git())
            .env("CARGO_BERTH_RUN", FIRST_RUN)
            .env_remove("CARGO_BERTH_SESSION_ID")
            .env_remove("CARGO_BERTH_BYPASS")
            .output()
            .expect("cargo-berth should run")
    }

    #[track_caller]
    fn assert_unavailable_checkpoint_evidence(release: &Output, message: &str) {
        let response = json(release);
        assert_eq!(
            release.status.code(),
            Some(USAGE_ERROR_EXIT_CODE),
            "{response}"
        );
        assert_eq!(response["message"], message);
        assert!(
            response["payload"]["checkpoint_ownership"].is_null(),
            "{response}"
        );
    }

    #[test]
    fn first_release_excludes_later_kept_work_after_the_checkpoint_lands() {
        let (repo, id, kept_tip) = checkpoint_fixture(ACTIVE_BEFORE_LATER_KEPT_SUFFIX);
        assert_first_release_stays_active(&repo, &id);
        let journal = fixtures::read_journal(repo.root());
        let release = journal
            .iter()
            .find(|event| {
                event["op"] == "release" && event["disposition"]["kind"] == "kept_on_branch"
            })
            .expect("later release should be journaled");
        assert_eq!(
            release["kept_work"],
            serde_json::json!({"kind":"known","tip":kept_tip})
        );
    }

    #[test]
    fn first_release_keeps_the_holder_active_without_a_recorded_kept_tip() {
        let (repo, id, _) = checkpoint_fixture(ACTIVE_BEFORE_LATER_KEPT_SUFFIX);
        drop_kept_work_records(&repo);
        assert_first_release_stays_active(&repo, &id);
    }

    /// Rewrite the journal as a release written before kept releases recorded their tip.
    fn drop_kept_work_records(repo: &IntegrationRepository) {
        rewrite_journal(repo, |mut event| {
            event
                .as_object_mut()
                .expect("journal event should be an object")
                .remove("kept_work");
            Some(event)
        });
    }

    /// Remove each merge extent observation of `id`, which records the commits of its holder.
    fn drop_merge_extent_observations(repo: &IntegrationRepository, id: &str) {
        rewrite_journal(repo, |mut event| {
            if !fixtures::observes_merge_extent_of(&event, id) {
                return Some(event);
            }
            let observed = event["reservations"].as_array_mut()?;
            observed.retain(|reservation| reservation["reservation_id"] != id);
            (!observed.is_empty()).then_some(event)
        });
    }

    /// Replace each journal event with the result of `rewrite`, and remove the derived projection.
    fn rewrite_journal(repo: &IntegrationRepository, rewrite: impl FnMut(Value) -> Option<Value>) {
        let journal = fixtures::read_journal(repo.root())
            .into_iter()
            .filter_map(rewrite)
            .map(|event| serde_json::to_string(&event).expect("event should serialize"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(repo.root().join(JOURNAL), format!("{journal}\n"))
            .expect("the journal should write");
        let projection = repo.root().join(PROJECTION);
        if projection.exists() {
            fs::remove_file(projection).expect("discard derived projection");
        }
    }

    #[test]
    fn first_release_checkpoints_after_git_prunes_an_abandoned_branch() {
        let (repo, id, kept_tip) = checkpoint_fixture(ACTIVE_WITH_PRUNED_KEPT_BRANCH);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let release = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&release);
        assert_eq!(json(&release)["payload"]["data"]["status"], "checkpointed");
        assert_eq!(
            repo.git_stdout(repo.root(), &["cat-file", "-t", &kept_tip]),
            "commit"
        );
    }

    #[test]
    fn first_release_refuses_a_shared_foreign_ancestor_when_the_kept_tip_is_missing() {
        let (repo, id, kept_tip) = checkpoint_fixture(ACTIVE_WITH_SHARED_KEPT_ANCESTOR);
        let foreign = fs::read_to_string(repo.root().join(FOREIGN_KEPT_ANCESTOR))
            .expect("foreign ancestor should read");
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        assert_eq!(repo.git_stdout(&holder, &["rev-parse", "HEAD^"]), foreign);
        assert!(
            !GIT.output(repo.root(), ["cat-file", "-e", &kept_tip])
                .status
                .success()
        );
        let events_before = fixtures::read_journal(repo.root()).len();
        let release = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        assert_unavailable_checkpoint_evidence(
            &release,
            &format!(
                "Cannot read the kept commit {kept_tip} for reservation {id}: Commit lookup at {}: expression \"{kept_tip}\" does not resolve. The reservation remains active. Restore the checkpoint evidence. Run `cargo-berth release {id}`.",
                holder.canonicalize().expect("checkout root").display()
            ),
        );
        assert_no_checkpoint_or_release_after(repo.root(), events_before);
    }

    #[test]
    fn first_release_waits_for_a_disjoint_foreign_commit_to_land() {
        let (repo, id, foreign_tip) = checkpoint_fixture(ACTIVE_WITH_DISJOINT_FOREIGN_MERGE);
        assert_first_release_stays_active(&repo, &id);
        repo.git(
            repo.root(),
            &["merge", "--quiet", "--ff-only", &foreign_tip],
        );
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let release = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&release);
        assert_eq!(json(&release)["payload"]["data"]["status"], "checkpointed");
    }

    #[test]
    fn first_release_excludes_foreign_kept_work_without_a_checkpoint() {
        assert_interleaved_first_release_stays_active(ACTIVE_WITH_FOREIGN_KEPT_RELEASE);
    }

    #[test]
    fn first_release_excludes_foreign_kept_work_after_its_checkpoint_lands() {
        assert_interleaved_first_release_stays_active(ACTIVE_WITH_FOREIGN_KEPT_SUFFIX);
    }

    #[test]
    fn first_release_excludes_a_foreign_checkpoint_after_its_holder_moves_to_the_base() {
        let repo = IntegrationRepository::from_recorded_template(super::INITIAL_INTEGRATION_PAIR);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let foreign = repo.main_lane("foreign-phase");
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let base = repo.git_stdout(&foreign, &["rev-parse", "HEAD"]);
        let foreign_claim = repo.claim(&foreign, "file:b.rs", SECOND_RUN, None);
        fixtures::assert_success(&foreign_claim);
        let foreign_id = fixtures::claim_id(&foreign_claim);
        let holder_claim = repo.claim(&holder, "file:a.rs", FIRST_RUN, None);
        fixtures::assert_success(&holder_claim);

        repo.commit_file(&foreign, "b.rs", "foreign work\n", "foreign checkpoint");
        let foreign_tip = repo.git_stdout(&foreign, &["rev-parse", "HEAD"]);
        let checkpoint = repo.run(&foreign, &["release", &foreign_id, "--json"]);
        fixtures::assert_reservation_open(&checkpoint);
        assert_eq!(
            json(&checkpoint)["payload"]["data"]["status"],
            "checkpointed"
        );
        repo.git(&holder, &["merge", "--quiet", "--ff-only", "foreign-phase"]);
        repo.commit_file(&holder, "a.rs", "holder work\n", "holder work");
        repo.git(&foreign, &["switch", "--quiet", "--detach", &base]);
        let kept = repo.run(
            &foreign,
            &[
                "release",
                &foreign_id,
                "--keep-work",
                "--why",
                "keep the branch",
                "--json",
            ],
        );
        fixtures::assert_success(&kept);
        assert_eq!(
            repo.git_stdout(repo.root(), &["rev-parse", &kept_work_ref(&foreign_id)]),
            foreign_tip,
            "the kept ref must name the work on the branch that the holder left"
        );
        assert_first_release_stays_active(&repo, &fixtures::claim_id(&holder_claim));
    }

    #[test]
    fn kept_work_names_the_detached_head_with_a_different_version_of_the_file() {
        let (repo, lane, id) = holder_with_work_on_a_branch_and_a_detached_head("a.rs", "a.rs");
        assert_kept_ref_names_the_detached_head(&repo, &lane, &id);
    }

    #[test]
    fn kept_work_names_the_detached_head_when_its_file_is_also_dirty() {
        let (repo, lane, id) = holder_with_work_on_a_branch_and_a_detached_head("b.rs", "a.rs");
        fs::write(lane.join("a.rs"), "uncommitted edit\n").expect("edit should write");
        assert_kept_ref_names_the_detached_head(&repo, &lane, &id);
    }

    #[test]
    fn kept_work_names_the_detached_head_with_a_file_outside_the_reservation() {
        let (repo, lane, id) = holder_with_work_on_a_branch_and_a_detached_head("a.rs", "c.rs");
        fs::write(lane.join("c.rs"), "uncommitted edit\n").expect("edit should write");
        assert_kept_ref_names_the_detached_head(&repo, &lane, &id);
    }

    /// Claim `a.rs` and `b.rs`. Commit `branch_file` on the claim branch, then commit `head_file`
    /// at a detached `HEAD` from the base.
    fn holder_with_work_on_a_branch_and_a_detached_head(
        branch_file: &str,
        head_file: &str,
    ) -> (IntegrationRepository, PathBuf, String) {
        let repo = IntegrationRepository::from_recorded_template(super::INITIAL_INTEGRATION_PAIR);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let lane = repo.main_lane(CHECKPOINT_LANE);
        let base = repo.git_stdout(&lane, &["rev-parse", "HEAD"]);
        let claim = repo.run(
            &lane,
            &[
                "claim",
                "file:a.rs",
                "file:b.rs",
                "--run",
                FIRST_RUN,
                "--json",
            ],
        );
        fixtures::assert_success(&claim);
        repo.commit_file(&lane, branch_file, "branch work\n", "branch work");
        repo.git(&lane, &["switch", "--quiet", "--detach", &base]);
        repo.commit_file(&lane, head_file, "detached work\n", "detached work");
        (repo, lane, fixtures::claim_id(&claim))
    }

    #[track_caller]
    fn assert_kept_ref_names_the_detached_head(
        repo: &IntegrationRepository,
        lane: &Path,
        id: &str,
    ) {
        let head = repo.git_stdout(lane, &["rev-parse", "HEAD"]);
        let keep = ["release", id, "--keep-work", "--why", "later", "--json"];
        let kept = repo.run(lane, &keep);
        fixtures::assert_success(&kept);
        assert_eq!(
            repo.git_stdout(repo.root(), &["rev-parse", &kept_work_ref(id)]),
            head,
            "the kept ref must protect the commit that no branch names"
        );
        let notice = format!(
            "cargo-berth keeps commit {head} for reservation {id}. The branch refs/heads/{CHECKPOINT_LANE} can have other work of this reservation. Do not delete the branch until the integration target has that work."
        );
        assert!(
            json(&kept)["message"]
                .as_str()
                .is_some_and(|message| message.contains(&notice)),
            "{}",
            json(&kept)
        );
    }

    #[test]
    fn first_release_checkpoints_beside_a_foreign_checkpoint_that_is_on_its_target() {
        let (repo, id, checkpoint) = checkpoint_fixture(FOREIGN_CHECKPOINT_ON_TRUNK_ONLY);
        assert_first_release_tip(&repo, &id, "checkpointed", &checkpoint);
        assert_foreign_checkpoint_stays_protected(&repo);
    }

    #[test]
    fn first_release_refuses_a_foreign_checkpoint_that_is_not_on_its_target() {
        let (repo, id, _) = checkpoint_fixture(FOREIGN_CHECKPOINT_ON_TRUNK_ONLY);
        assert_release_refuses_foreign_work_that_left_main(&repo, &id);
    }

    #[test]
    fn first_release_checkpoints_beside_a_foreign_checkpoint_with_an_unknown_target() {
        let (repo, id, checkpoint) = foreign_checkpoint_with_an_unknown_target();
        assert_first_release_tip(&repo, &id, "checkpointed", &checkpoint);
        assert_foreign_checkpoint_stays_protected(&repo);
    }

    #[test]
    fn first_release_refuses_a_foreign_checkpoint_when_neither_target_proves_it() {
        let (repo, id, _) = foreign_checkpoint_with_an_unknown_target();
        assert_release_refuses_foreign_work_that_left_main(&repo, &id);
        assert_foreign_checkpoint_stays_protected(&repo);
    }

    /// Make `integration` follow a branch that does not exist, so Git cannot judge the foreign
    /// claim.
    ///
    /// If `integration` itself is missing, `main` judges the foreign claim and ends it.
    fn foreign_checkpoint_with_an_unknown_target() -> (IntegrationRepository, String, String) {
        let (repo, id, checkpoint) = checkpoint_fixture(FOREIGN_CHECKPOINT_ON_TRUNK_ONLY);
        let root = repo.root();
        repo.git(root, &["config", "branch.integration.remote", "."]);
        repo.git(
            root,
            &["config", "branch.integration.merge", "refs/heads/deleted"],
        );
        let foreign = recorded_id(&repo, SIBLING_PHASE_RESERVATION_ID);
        let observed = repo.board();
        assert_eq!(
            snapshot(&observed, &foreign)["integration_evidence"]["status"]["status"],
            "object_unknown",
            "{observed}"
        );
        (repo, id, checkpoint)
    }

    /// Remove the merge of the foreign commit from `main`, and assert that the release of `id`
    /// refuses that commit.
    #[track_caller]
    fn assert_release_refuses_foreign_work_that_left_main(repo: &IntegrationRepository, id: &str) {
        repo.git(repo.root(), &["reset", "--quiet", "--hard", "HEAD^"]);
        let foreign = recorded_id(repo, SIBLING_PHASE_RESERVATION_ID);
        let tip = earlier_outstanding_checkpoint(repo);
        let expected = format!(
            "{} {}",
            ambiguous_release_message(id, &[]),
            open_reservation_checkpoint_message(id, &tip, &foreign, Some("foreign")),
        );
        assert_ambiguous_first_release(repo, id, &expected);
    }

    /// Both claims start at the tip of `integration`. The last revision is the target of the
    /// release.
    #[test]
    fn first_release_refuses_when_git_cannot_compare_a_foreign_checkpoint_with_its_target() {
        let (repo, id, _) = checkpoint_fixture(FOREIGN_CHECKPOINT_ON_TRUNK_ONLY);
        let tip = earlier_outstanding_checkpoint(&repo);
        let start = repo.git_stdout(repo.root(), &["rev-parse", "integration"]);
        let target = repo.git_stdout(repo.root(), &["rev-parse", "main"]);
        assert_failed_shared_commit_read_refuses(
            &repo,
            &id,
            &format!("{tip} ^{start} ^{start} ^{start} ^{target}"),
        );
        assert_stage(&repo, &id, "active");
        assert_foreign_checkpoint_stays_protected(&repo);
    }

    /// The unreserved file makes the second release compare its commits with each foreign claim.
    #[test]
    fn second_release_moves_past_a_foreign_checkpoint_that_is_on_its_target() {
        let (repo, holder, id) = phase_fixture(FOREIGN_CHECKPOINT_ON_TRUNK_ONLY);
        repo.git(&holder, &["reset", "--quiet", "--hard", "HEAD^"]);
        let _ = open_release(&holder, &id);
        repo.git(
            &holder,
            &["merge", "--quiet", "--no-ff", "--no-edit", "main"],
        );
        commit(&holder, "late.rs", "work without a reservation\n");
        assert_second_release_protects(&repo, &holder, &id, "late.rs");
        assert_foreign_checkpoint_stays_protected(&repo);
    }

    /// The commit before the claim gives the two claims of the worktree different starts.
    #[test]
    fn first_release_checkpoints_after_a_checkpoint_of_its_worktree_that_is_on_its_target() {
        let (repo, _, _) = checkpoint_fixture(FOREIGN_CHECKPOINT_ON_TRUNK_ONLY);
        let lane = repo.recorded_lane("foreign-checkpoint");
        repo.git(
            &lane,
            &["switch", "--quiet", "--create", "next-unit", "main~1"],
        );
        repo.git(
            &lane,
            &["config", "branch.next-unit.cargoBerthTarget", "main"],
        );
        commit(&lane, "start.rs", "work before the claim\n");
        let id = claim_for_second_unit(&lane);
        commit(&lane, "second-unit.rs", "work of the second unit\n");
        repo.git(&lane, &["merge", "--quiet", "--no-ff", "--no-edit", "main"]);
        let checkpoint = repo.git_stdout(&lane, &["rev-parse", "HEAD"]);

        let release = berth(&lane, &["release", &id, "--json"], FIRST_RUN);
        assert_release_tip(&release, repo.root(), &id, "checkpointed", &checkpoint);
        assert_foreign_checkpoint_stays_protected(&repo);
    }

    /// Assert that the claim with the target `integration` still protects its commit.
    #[track_caller]
    fn assert_foreign_checkpoint_stays_protected(repo: &IntegrationRepository) {
        let foreign = recorded_id(repo, SIBLING_PHASE_RESERVATION_ID);
        assert_stage(repo, &foreign, "outstanding");
        assert_eq!(
            retention_ref_tip(repo, &foreign),
            earlier_outstanding_checkpoint(repo)
        );
    }

    #[test]
    fn first_release_checkpoints_beside_a_prunable_claim_with_no_work() {
        let (repo, id) = holder_beside_an_ended_claim(ForeignWork::None, ForeignEnd::Prunable);
        assert_first_release_checkpoints(&repo, &id);
    }

    #[test]
    fn first_release_checkpoints_beside_a_pruned_claim_with_separate_work() {
        let (repo, id) = holder_beside_an_ended_claim(ForeignWork::Separate, ForeignEnd::Pruned);
        assert_first_release_checkpoints(&repo, &id);
    }

    #[test]
    fn first_release_refuses_a_prunable_claims_recorded_work_in_its_range() {
        let (repo, id) =
            holder_beside_an_ended_claim(ForeignWork::InHolderRange, ForeignEnd::Prunable);
        assert_first_release_refused(&repo, &id);
    }

    #[test]
    fn first_release_refuses_a_pruned_claims_recorded_work_in_its_range() {
        let (repo, id) =
            holder_beside_an_ended_claim(ForeignWork::InHolderRange, ForeignEnd::Pruned);
        assert_first_release_refused(&repo, &id);
    }

    #[test]
    fn first_release_checkpoints_beside_a_tipless_kept_release_with_separate_work() {
        let (repo, id) =
            holder_beside_an_ended_claim(ForeignWork::Separate, ForeignEnd::KeptWithoutTip);
        assert_first_release_checkpoints(&repo, &id);
    }

    #[test]
    fn first_release_refuses_a_tipless_kept_releases_recorded_work_in_its_range() {
        let (repo, id) =
            holder_beside_an_ended_claim(ForeignWork::InHolderRange, ForeignEnd::KeptWithoutTip);
        assert_first_release_refused(&repo, &id);
    }

    /// A foreign claim merges a batch that holds the holder's checkpoint, and the holder's range
    /// holds a merge of the target. The foreign checkout imported the checkpoint, so the
    /// release checkpoints. Source: hana research P182 and widget P42, 2026-12-01.
    #[test]
    fn first_release_checkpoints_a_synced_phase_that_a_foreign_claim_merged() {
        let repo = IntegrationRepository::from_recorded_template(super::INITIAL_INTEGRATION_PAIR);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let foreign = repo.main_lane("foreign-phase");
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let holder_claim = repo.claim(&holder, "file:a.rs", FIRST_RUN, None);
        fixtures::assert_success(&holder_claim);
        repo.commit_file(&holder, "a.rs", "holder work\n", "holder work");
        repo.commit_file(repo.root(), "landed.rs", "landed work\n", "landed work");
        repo.git(
            &holder,
            &["merge", "--quiet", "--no-ff", "--no-edit", "main"],
        );
        repo.commit_file(&holder, "a.rs", "holder checkpoint\n", "holder checkpoint");
        let foreign_claim = repo.claim(&foreign, "file:b.rs", SECOND_RUN, None);
        fixtures::assert_success(&foreign_claim);
        repo.commit_file(&foreign, "b.rs", "foreign work\n", "foreign work");
        repo.git(
            &foreign,
            &["merge", "--quiet", "--no-ff", "--no-edit", CHECKPOINT_LANE],
        );
        assert_first_release_checkpoints(&repo, &fixtures::claim_id(&holder_claim));
    }

    /// The foreign claim's recorded work, as the holder's checkpoint range sees it.
    #[derive(Clone, Copy)]
    enum ForeignWork {
        /// The foreign claim records no commit after its start.
        None,
        /// The foreign claim records a commit that the holder never merges.
        Separate,
        /// The holder merges the foreign claim's recorded commit before its own work.
        InHolderRange,
    }

    /// How the foreign claim ends before the holder releases.
    #[derive(Clone, Copy)]
    enum ForeignEnd {
        /// The checkout moves away and its registration stays prunable: `OrphanCandidate`.
        Prunable,
        /// The checkout moves away and Git prunes its registration: `Orphaned`.
        Pruned,
        /// The claim releases with kept work, journaled as a release that recorded no tip.
        KeptWithoutTip,
    }

    /// Commit the foreign claim's work before the holder claims, so the holder's claim records
    /// it, then end the foreign claim. The returned id is the holder's first-phase claim.
    fn holder_beside_an_ended_claim(
        foreign_work: ForeignWork,
        foreign_end: ForeignEnd,
    ) -> (IntegrationRepository, String) {
        let repo = IntegrationRepository::from_recorded_template(super::INITIAL_INTEGRATION_PAIR);
        repo.git(repo.root(), &DISABLE_HOOKS);
        let foreign = repo.main_lane("foreign-phase");
        let holder = repo.main_lane(CHECKPOINT_LANE);
        let foreign_claim = repo.claim(&foreign, "file:b.rs", SECOND_RUN, None);
        fixtures::assert_success(&foreign_claim);
        match foreign_work {
            ForeignWork::None => {},
            ForeignWork::Separate | ForeignWork::InHolderRange => {
                repo.commit_file(&foreign, "b.rs", "foreign work\n", "foreign work");
            },
        }
        let holder_claim = repo.claim(&holder, "file:a.rs", FIRST_RUN, None);
        fixtures::assert_success(&holder_claim);
        match foreign_work {
            ForeignWork::None | ForeignWork::Separate => {},
            ForeignWork::InHolderRange => {
                repo.git(&holder, &["merge", "--quiet", "--ff-only", "foreign-phase"]);
            },
        }
        repo.commit_file(&holder, "a.rs", "holder work\n", "holder work");
        match foreign_end {
            ForeignEnd::Prunable | ForeignEnd::Pruned => {
                fs::rename(&foreign, foreign.with_file_name("removed-foreign-phase"))
                    .expect("the foreign checkout should move away");
                if matches!(foreign_end, ForeignEnd::Pruned) {
                    repo.git(repo.root(), &["worktree", "prune"]);
                }
            },
            ForeignEnd::KeptWithoutTip => {
                let kept = repo.run(
                    &foreign,
                    &[
                        "release",
                        &fixtures::claim_id(&foreign_claim),
                        "--keep-work",
                        "--why",
                        "keep the branch",
                        "--json",
                    ],
                );
                fixtures::assert_success(&kept);
                drop_kept_work_records(&repo);
            },
        }
        (repo, fixtures::claim_id(&holder_claim))
    }

    /// Read the outcome from the release and the journal alone; a board run adds a second
    /// process for the same fact.
    fn assert_first_release_refused(repo: &IntegrationRepository, id: &str) {
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
        assert_eq!(
            json(&release)["status"],
            "invalid_input",
            "{}",
            json(&release)
        );
        assert!(
            fixtures::read_journal(repo.root())
                .iter()
                .filter(|event| event["reservation_id"] == id)
                .all(|event| event["op"] != "checkpoint" && event["op"] != "release")
        );
    }

    fn assert_first_release_checkpoints(repo: &IntegrationRepository, id: &str) {
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&release);
        assert_eq!(json(&release)["payload"]["data"]["status"], "checkpointed");
    }

    #[test]
    fn compaction_retains_an_expired_kept_release_until_its_tip_lands() {
        let (repo, _, kept_tip) = checkpoint_fixture(ACTIVE_WITH_FOREIGN_KEPT_RELEASE);
        let root = repo.root();
        let kept_release = age_kept_release(root);
        let id = kept_release["reservation_id"]
            .as_str()
            .expect("release should name its reservation");
        let reference = kept_work_ref(id);
        assert_eq!(repo.git_stdout(root, &["rev-parse", &reference]), kept_tip);
        fixtures::assert_success(&repo.run(root, &["init", "--compact-journal", "--json"]));
        assert!(
            fixtures::read_journal(root).contains(&kept_release),
            "compaction dropped the unlanded release"
        );
        assert_eq!(repo.git_stdout(root, &["rev-parse", &reference]), kept_tip);

        repo.git(root, &["merge", "--quiet", "--ff-only", &kept_tip]);
        let _ = repo.board();
        assert!(
            !GIT.output(root, ["show-ref", "--verify", "--quiet", &reference])
                .status
                .success()
        );
        fixtures::assert_success(&repo.run(root, &["init", "--compact-journal", "--json"]));
        assert!(
            !fixtures::read_journal(root).contains(&kept_release),
            "landed release should expire"
        );
    }

    #[test]
    fn compaction_retains_kept_work_for_a_live_holder_on_another_target() {
        let (repo, holder_id, kept_tip) = checkpoint_fixture(ACTIVE_WITH_FOREIGN_KEPT_RELEASE);
        let root = repo.root();
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        fixtures::assert_success(&repo.run(
            &holder,
            &["retarget", &holder_id, "--target", "integration", "--json"],
        ));
        let journal = fixtures::read_journal(root);
        let foreign_id = journal[kept_release_index(&journal)]["reservation_id"]
            .as_str()
            .expect("release should name its reservation");
        repo.git(root, &["merge", "--quiet", "--ff-only", &kept_tip]);
        let _ = repo.board();
        assert!(
            !GIT.output(
                root,
                [
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &kept_work_ref(foreign_id)
                ]
            )
            .status
            .success()
        );
        assert_first_release_stays_active(&repo, &holder_id);
        let kept_release = age_kept_release(root);
        fixtures::assert_success(&repo.run(root, &["init", "--compact-journal", "--json"]));
        assert!(
            fixtures::read_journal(root).contains(&kept_release),
            "compaction dropped kept work that integration still lacks"
        );
        assert_first_release_stays_active(&repo, &holder_id);
    }

    fn age_kept_release(root: &Path) -> Value {
        let mut journal = fixtures::read_journal(root);
        let index = kept_release_index(&journal);
        let release = &mut journal[index];
        release["at"] = serde_json::json!("2020-01-01T00:00:00.000Z");
        let kept_release = release.clone();
        let journal = journal
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(root.join(JOURNAL), format!("{journal}\n")).expect("aged journal should write");

        kept_release
    }

    fn kept_release_index(journal: &[Value]) -> usize {
        journal
            .iter()
            .position(|event| {
                event["op"] == "release" && event["disposition"]["kind"] == "kept_on_branch"
            })
            .expect("kept release should record")
    }

    fn kept_work_ref(id: &str) -> String { format!("refs/cargo-berth/kept-work/{id}") }

    fn assert_interleaved_first_release_stays_active(template: LedgerTemplate) {
        let (repo, id, _) = checkpoint_fixture(template);
        assert_first_release_stays_active(&repo, &id);
    }

    fn assert_first_release_stays_active(repo: &IntegrationRepository, id: &str) -> Value {
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let release = berth(&holder, &["release", id, "--json"], FIRST_RUN);
        assert!(!release.status.success(), "{}", json(&release));
        assert_eq!(snapshot(&repo.board(), id)["lifecycle"]["stage"], "active");
        assert!(
            fixtures::read_journal(repo.root())
                .iter()
                .all(|event| event["op"] != "checkpoint" || event["reservation_id"] != id)
        );
        json(&release)
    }

    #[test]
    fn release_settles_a_checkpoint_before_a_landed_claim_boundary_on_the_same_path() {
        let fixture = Repository::new();
        let holder = &fixture.holder;
        let id = claim(holder, "file:plan.md", FIRST_RUN);
        commit(holder, "plan.md", "checkpoint\n");
        fixtures::assert_reservation_open(&berth(holder, &["release", &id, "--json"], FIRST_RUN));
        commit(holder, "plan.md", "later boundary\n");
        let boundary = GIT.stdout(holder, ["rev-parse", "HEAD"]);
        let owner = claim(holder, "file:plan.md", SECOND_RUN);
        commit(holder, "plan.md", "pending work\n");
        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--ff-only", &boundary],
        );

        let release = berth(holder, &["release", &id, "--json"], FIRST_RUN);
        succeed(&release);
        assert_eq!(json(&release)["payload"]["data"]["status"], "released");
        let observed = board(fixture.trunk());
        assert_eq!(snapshot(&observed, &owner)["lifecycle"]["stage"], "active");
        assert_refused(&fixture.outsider, "file:plan.md", THIRD_RUN, &owner);
    }

    #[test]
    fn overlapping_claim_does_not_settle_an_edit_that_predates_it() {
        std::thread::scope(|scope| {
            let outcomes = [FirstObservation::Release, FirstObservation::Board]
                .map(|command| scope.spawn(move || assert_pending_edit_keeps_checkpoint(command)));
            for outcome in outcomes {
                outcome.join().expect("pending edit case should pass");
            }
        });
    }

    fn claim_at_checkpoint<'journal>(
        journal: &'journal [Value],
        checkpoint: &str,
    ) -> &'journal str {
        let later_claim = journal
            .iter()
            .rev()
            .find(|event| event["op"] == "claim")
            .expect("find the later claim");
        assert_eq!(later_claim["head_snapshot"]["head"], checkpoint);
        later_claim["reservation_id"]
            .as_str()
            .expect("read the later reservation ID")
    }

    fn assert_pending_edit_keeps_checkpoint(command: FirstObservation) {
        let (repo, id, checkpoint) = checkpoint_fixture(CHECKPOINT_WITH_EDIT_BEFORE_OVERLAP);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let journal = fixtures::read_journal(repo.root());
        let later = claim_at_checkpoint(&journal, &checkpoint);
        if matches!(command, FirstObservation::Release) {
            let release = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
            fixtures::assert_reservation_open(&release);
            assert_eq!(json(&release)["payload"]["data"]["status"], "outstanding");
        }
        let observed = repo.board();
        let earlier = snapshot(&observed, &id);
        let owner = snapshot(&observed, later);
        assert_eq!(earlier["lifecycle"]["stage"], "outstanding", "{observed}");
        assert_eq!(owner["lifecycle"]["stage"], "active");
        let extent = &earlier["merge_extent"];
        assert_eq!(extent, &owner["merge_extent"]);
        assert_eq!(extent["key"]["trunk"], checkpoint);
        assert_ne!(extent["key"]["head"], checkpoint);
        assert_eq!(
            extent["key"]["working_tree"],
            serde_json::json!({"tracked_paths": [], "untracked_paths": []})
        );
        assert_eq!(
            scope_paths(&extent["scopes"]),
            BTreeSet::from(["phase.rs".to_owned()])
        );
        assert_eq!(retention_ref_tip(&repo, &id), checkpoint);
    }

    #[test]
    fn a_backdated_claim_does_not_settle_a_checkpoint_with_unmerged_work() {
        let (repo, id, checkpoint) = checkpoint_fixture(CHECKPOINT_BEFORE_BACKDATED_CLAIM);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let journal = fixtures::read_journal(repo.root());
        let later_claim = journal
            .iter()
            .rev()
            .find(|event| event["op"] == "claim")
            .expect("later claim");
        assert_eq!(later_claim["phase_start_head"], checkpoint);
        assert_eq!(
            later_claim["head_snapshot"]["head"],
            repo.git_stdout(&holder, &["rev-parse", "HEAD"])
        );

        let observed = repo.board();
        assert_eq!(
            snapshot(&observed, &id)["lifecycle"]["stage"],
            "outstanding",
            "{observed}"
        );
    }

    #[test]
    fn first_release_does_not_settle_against_main_when_the_target_is_missing() {
        let (repo, id, checkpoint) = checkpoint_fixture(ACTIVE_WITH_LATER_PHASE_AND_MISSING_TARGET);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        repo.git_without_hooks(repo.root(), &["merge", "--quiet", "--ff-only", &checkpoint]);
        repo.git_without_hooks(&repo.integration, &["switch", "--quiet", "--detach"]);
        repo.git_without_hooks(repo.root(), &["update-ref", "-d", "refs/heads/integration"]);

        let release = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        let response = json(&release);
        assert_ne!(
            response["payload"]["data"]["status"], "released",
            "{response}"
        );
        let observed = repo.board();
        let row = snapshot(&observed, &id);
        assert_ne!(row["lifecycle"]["stage"], "released", "{observed}");
        assert_eq!(row["target"]["commit"], "unresolved", "{observed}");
        assert!(
            observed["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("board alerts")
                .iter()
                .any(|alert| alert["kind"] == "target_missing"
                    && alert["reservation_id"] == id
                    && alert["target"] == "refs/heads/integration"),
            "{observed}"
        );
    }

    #[test]
    fn a_later_same_worktree_holder_does_not_keep_the_checkpoint_outstanding() {
        std::thread::scope(|scope| {
            let outcomes = [FirstObservation::Release, FirstObservation::Board].map(|command| {
                scope.spawn(move || assert_later_disjoint_work_stays_with_its_holder(command))
            });
            for outcome in outcomes {
                outcome.join().expect("disjoint case should pass");
            }
        });
    }

    #[derive(Clone, Copy, Debug)]
    enum FirstObservation {
        Release,
        Board,
    }

    fn assert_later_disjoint_work_stays_with_its_holder(command: FirstObservation) {
        let (repo, id, checkpoint) = checkpoint_fixture(CHECKPOINT_BEFORE_DISJOINT_PHASE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let journal = fixtures::read_journal(repo.root());
        let later = claim_at_checkpoint(&journal, &checkpoint);
        if matches!(command, FirstObservation::Release) {
            let released = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
            succeed(&released);
            assert_eq!(json(&released)["payload"]["data"]["status"], "released");
            let journal_after_release = fixtures::read_journal(repo.root());
            let appended = &journal_after_release[journal.len()..];
            assert!(
                appended
                    .iter()
                    .any(|event| { event["reservation_id"] == id && event["op"] == "release" })
            );
            assert!(appended.iter().all(|event| {
                event["reservation_id"] != later
                    || !matches!(event["op"].as_str(), Some("checkpoint" | "release"))
            }));
        }
        let observed = repo.board();
        assert_eq!(
            snapshot(&observed, &id)["lifecycle"]["stage"],
            "released",
            "first observation: {command:?}"
        );
        assert_eq!(
            snapshot(&observed, later)["lifecycle"]["stage"],
            "active",
            "first observation: {command:?}"
        );
        let journal_after_observation = fixtures::read_journal(repo.root());
        assert!(
            journal_after_observation.iter().any(|event| {
                event["op"] == "holder_merge_extent_observed"
                    && event["extent"]["status"] == "protected"
                    && event["extent"]["scopes"].as_array().is_some_and(|scopes| {
                        scopes.iter().any(|scope| scope["path"] == "later.rs")
                    })
                    && event["reservations"].as_array().is_some_and(|subjects| {
                        subjects
                            .iter()
                            .any(|subject| subject["reservation_id"] == id)
                    })
            }),
            "the earlier reservation must observe the later path before settlement"
        );
        assert_refused(repo.root(), "file:later.rs", THIRD_RUN, later);
    }

    #[test]
    fn repeat_release_keeps_its_tip_after_merging_foreign_same_path_work() {
        let (repo, id, checkpoint) = checkpoint_fixture(CHECKPOINT_WITH_FOREIGN_MERGE);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        let released = berth(&holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&released);
        assert_eq!(json(&released)["payload"]["data"]["status"], "outstanding");
        assert_eq!(retention_ref_tip(&repo, &id), checkpoint);
    }

    #[test]
    fn a_second_release_protects_a_later_file_outside_the_scopes() {
        let (repo, id, _) = checkpoint_fixture(TRUNK_CHECKPOINT_WITH_LATER_WORK);
        let holder = repo.recorded_lane(CHECKPOINT_LANE);
        assert_second_release_protects(&repo, &holder, &id, "later.txt");
        assert_refused(repo.root(), "file:later.txt", THIRD_RUN, &id);
    }

    fn checkpoint_fixture(template: LedgerTemplate) -> (IntegrationRepository, String, String) {
        let repo = IntegrationRepository::from_recorded_template(template);
        let (id, tip) = recorded_checkpoint(repo.root());
        (repo, id, tip)
    }

    /// Read the reservation and the commit of its checkpoint from a copied template.
    fn recorded_checkpoint(root: &Path) -> (String, String) {
        let CheckpointWithLaterWork {
            reservation_id,
            checkpoint_tip,
        } = serde_json::from_slice(
            &fs::read(root.join(INTEGRATION_STATE)).expect("checkpoint state should read"),
        )
        .expect("checkpoint state should decode");
        (reservation_id, checkpoint_tip)
    }

    #[test]
    fn rebased_integrated_checkpoint_retains_unclaimed_dirt() {
        for dirty_path in ["untracked.txt", "tracked.rs"] {
            let fixture = Repository::new();
            let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
            commit(&fixture.holder, "branch.rs", "phase work\n");
            let checkpoint = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
            fixtures::assert_reservation_open(&berth(
                &fixture.holder,
                &["release", &id, "--json"],
                FIRST_RUN,
            ));
            commit(fixture.trunk(), "trunk.txt", "independent trunk work\n");
            GIT.run(&fixture.holder, ["rebase", "main"]);
            let rebased = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
            assert_ne!(checkpoint, rebased);
            GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
            write(&fixture.holder, dirty_path, "unrelated local work\n");

            let observed = board(fixture.trunk());
            let reservation = snapshot(&observed, &id);
            assert_eq!(
                reservation["lifecycle"]["stage"], "outstanding",
                "{observed}"
            );
            assert_eq!(
                reservation["integration_evidence"]["status"]["status"],
                "not_integrated"
            );
            assert_eq!(
                fs::read_to_string(fixture.holder.join(dirty_path)).expect("dirt remains"),
                "unrelated local work\n"
            );
        }
    }

    #[test]
    fn dirty_out_of_scope_path_keeps_its_unmerged_committed_work_protected() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:a.rs", FIRST_RUN);
        write(&fixture.holder, "a.rs", "proven work\n");
        write(&fixture.holder, "b.rs", "unmerged committed work\n");
        GIT.run(&fixture.holder, ["add", "a.rs", "b.rs"]);
        GIT.run(
            &fixture.holder,
            ["commit", "--quiet", "-m", "checkpoint both paths"],
        );
        let checkpoint = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        commit(fixture.trunk(), "a.rs", "proven work\n");
        write(&fixture.holder, "b.rs", "dirty work on the unmerged path\n");

        let observed = board(fixture.trunk());
        let reservation = snapshot(&observed, &id);
        assert_eq!(
            reservation["integration_evidence"]["status"]["status"],
            "not_integrated"
        );
        assert!(reservation["integration_evidence"]["status"]["proof"].is_null());
        assert_eq!(
            reservation["lifecycle"]["stage"], "outstanding",
            "{observed}"
        );
        assert_eq!(
            GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]),
            checkpoint
        );
        assert!(scope_paths(&reservation["merge_extent"]["scopes"]).contains("b.rs"));
        assert!(
            !fixtures::read_journal(fixture.trunk())
                .iter()
                .any(|event| event["op"] == "release" && event["reservation_id"] == id)
        );
        assert_refused(&fixture.outsider, "file:b.rs", THIRD_RUN, &id);
    }

    #[test]
    fn repeated_release_with_a_collected_rewritten_witness_reports_already_settled() {
        let fixture = Repository::new();
        let base = GIT.stdout(fixture.trunk(), ["rev-parse", "HEAD"]);
        let id = claim(&fixture.holder, "file:a.rs", FIRST_RUN);
        commit(&fixture.holder, "a.rs", "phase work\n");
        fixtures::assert_reservation_open(&berth(
            &fixture.holder,
            &["release", &id, "--json"],
            FIRST_RUN,
        ));
        commit(fixture.trunk(), "a.rs", "phase work\n");
        // A different message guarantees a distinct witness even within one clock tick.
        GIT.run(
            fixture.trunk(),
            ["commit", "--amend", "--quiet", "-m", "rewritten witness"],
        );
        let witness = GIT.stdout(fixture.trunk(), ["rev-parse", "HEAD"]);
        let settled = board(fixture.trunk());
        assert_eq!(
            snapshot(&settled, &id)["lifecycle"]["disposition"]["kind"],
            "rewritten_integration"
        );
        GIT.run(fixture.trunk(), ["reset", "--hard", &base]);
        GIT.run(
            fixture.trunk(),
            ["update-ref", "-d", &format!("{RETENTION_REF_PREFIX}{id}")],
        );
        GIT.run(
            fixture.trunk(),
            ["reflog", "expire", "--expire=now", "--all"],
        );
        GIT.run(fixture.trunk(), ["gc", "--prune=now"]);
        assert!(
            !GIT.output(fixture.trunk(), ["cat-file", "-e", &witness])
                .status
                .success()
        );
        let unknown = board(fixture.trunk());
        assert_eq!(
            snapshot(&unknown, &id)["integration_evidence"]["status"]["status"],
            "object_unknown"
        );

        let released = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        succeed(&released);
        let released = json(&released);
        assert_eq!(released["status"], "object_unknown");
        assert_eq!(released["payload"]["data"]["status"], "already_settled");
        assert_eq!(
            released["payload"]["data"]["evidence"]["status"],
            "object_unknown"
        );
        assert_eq!(
            latest_evidence(&fixtures::read_journal(fixture.trunk()), &id)["status"]["status"],
            "object_unknown"
        );
    }

    #[test]
    fn release_reports_the_settlement_performed_by_its_leading_reconciliation() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:a.rs", FIRST_RUN);
        commit(&fixture.holder, "a.rs", "phase work\n");
        let checkpointed = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        fixtures::assert_reservation_open(&checkpointed);
        assert_eq!(
            json(&checkpointed)["payload"]["data"]["status"],
            "checkpointed"
        );
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);

        let released = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        succeed(&released);
        let released = json(&released);
        assert_eq!(released["payload"]["data"]["status"], "released");
        assert_eq!(
            released["payload"]["data"]["disposition"]["kind"],
            "integrated"
        );
        assert!(
            released["payload"]["alerts"]
                .as_array()
                .is_some_and(Vec::is_empty)
        );
        let repeated = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        succeed(&repeated);
        assert_eq!(
            json(&repeated)["payload"]["data"]["status"],
            "already_settled"
        );
        let journal = fixtures::read_journal(fixture.trunk());
        assert_eq!(
            journal
                .iter()
                .filter(|event| event["op"] == "release" && event["reservation_id"] == id)
                .count(),
            1
        );
        let settlement = journal
            .iter()
            .position(|event| event["op"] == "release" && event["reservation_id"] == id)
            .expect("settlement should be journaled");
        assert_eq!(journal[settlement - 1]["op"], "evidence_revalidated");
        assert_eq!(journal[settlement - 1]["reservation_id"], id);
    }

    #[test]
    fn releasing_an_unavailable_extent_stops_its_derivation_alerts() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "unmerged work\n");
        board(fixture.trunk());
        fs::rename(
            &fixture.holder,
            fixture.worktrees.path().join("unavailable-holder"),
        )
        .expect("holder should become unavailable");
        let unavailable = board(fixture.trunk());
        assert_eq!(
            snapshot(&unavailable, &id)["merge_extent"]["status"],
            "unavailable"
        );
        assert!(
            unavailable["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("board should list alerts")
                .iter()
                .any(|alert| alert["kind"] == "merge_extent_unavailable"
                    && alert["reservation_id"] == id),
            "the unavailable holder should have a board alert: {unavailable}"
        );
        succeed(&berth(
            fixture.trunk(),
            &[
                "resolve",
                &id,
                "--abandon",
                "--why",
                "branch work deliberately discarded",
                "--json",
            ],
            THIRD_RUN,
        ));
        let released = board(fixture.trunk());
        assert_eq!(snapshot(&released, &id)["lifecycle"]["stage"], "released");
        assert_eq!(
            merge_extent_at_release(snapshot(&released, &id))["status"],
            "unavailable"
        );
        assert_eq!(
            released["payload"]["data"]["alerts"]["entries"],
            serde_json::json!([])
        );
    }

    #[test]
    fn a_commit_during_the_read_does_not_end_a_run() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        write(&fixture.holder, "branch.rs", "unmerged work\n");
        GIT.run(&fixture.holder, ["add", "branch.rs"]);
        let recorded = board(fixture.trunk());
        let recorded = &snapshot(&recorded, &id)["merge_extent"];
        assert_eq!(recorded["status"], "protected");

        let raced = board_during_a_commit(&fixture);
        let row = snapshot(&raced, &id);
        assert_eq!(row["lifecycle"]["stage"], "active", "{raced}");
        assert_eq!(row["merge_extent"]["status"], "unavailable");
        assert_eq!(&row["merge_extent"]["retained_evidence"], recorded);

        assert_next_read_protects_the_commit(&fixture, &id);
    }

    #[test]
    fn a_commit_during_the_read_does_not_end_a_stale_reservation() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        write(&fixture.holder, "branch.rs", "unmerged work\n");
        GIT.run(&fixture.holder, ["add", "branch.rs"]);
        age_claims(fixture.trunk());

        let raced = board_during_a_commit(&fixture);
        let row = snapshot(&raced, &id);
        assert_eq!(row["lifecycle"]["stage"], "active", "{raced}");

        assert_next_read_protects_the_commit(&fixture, &id);
    }

    /// Commit in the holder after the board read its HEAD and before it reads its status.
    fn board_during_a_commit(fixture: &Repository) -> Value {
        // A split index makes cargo-berth read the status through the Git program.
        GIT.run(&fixture.holder, ["config", "core.splitIndex", "true"]);
        let before = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        let (wrapper, path) = super::git_wrapper(super::COMMIT_BEFORE_STATUS_GIT_WRAPPER);
        let holder = fs::canonicalize(&fixture.holder).expect("holder path should resolve");
        let output = berth_command(BERTH)
            .args(["board", "--json"])
            .current_dir(fixture.trunk())
            .env("CARGO_BERTH_RUN", THIRD_RUN)
            .env_remove("CARGO_BERTH_SESSION_ID")
            .env_remove("CARGO_BERTH_BYPASS")
            .env("PATH", path)
            .env("CARGO_BERTH_TEST_COMMITTING_WORKTREE", holder)
            .env(
                "CARGO_BERTH_TEST_COMMITTED",
                wrapper.path().join("committed"),
            )
            .env(REAL_GIT_ENVIRONMENT, super::git_binary())
            .output()
            .expect("cargo-berth should run");
        succeed(&output);
        assert_ne!(
            GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]),
            before,
            "the holder must commit during the board"
        );
        json(&output)
    }

    #[track_caller]
    fn assert_next_read_protects_the_commit(fixture: &Repository, id: &str) {
        let next = board(fixture.trunk());
        let extent = &snapshot(&next, id)["merge_extent"];
        assert_eq!(extent["status"], "protected", "{next}");
        assert_eq!(
            extent["key"]["head"],
            GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]).trim()
        );
        assert_eq!(
            scope_paths(&extent["scopes"]),
            BTreeSet::from(["branch.rs".to_owned()])
        );
    }

    #[test]
    fn stale_unchanged_scopes_release_without_an_owner_step() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        age_claims(fixture.trunk());
        let released = board(fixture.trunk());
        let row = snapshot(&released, &id);
        assert_eq!(merge_extent_at_release(row)["status"], "empty");
        assert_eq!(row["lifecycle"]["stage"], "released", "{released}");
        assert_eq!(row["lifecycle"]["disposition"]["kind"], "unchanged_scopes");
        assert_eq!(
            row["lifecycle"]["disposition"]["evidence"]["target_commit"],
            GIT.stdout(fixture.trunk(), ["rev-parse", "main"]).trim()
        );
        let ending_count = || {
            fixtures::read_journal(fixture.trunk())
                .into_iter()
                .filter(|event| event["op"] == "release" && event["reservation_id"] == id)
                .count()
        };
        assert_eq!(ending_count(), 1);
        assert!(
            released["message"]
                .as_str()
                .is_some_and(|message| message.contains(&id))
        );
        let again = board(fixture.trunk());
        assert_eq!(
            snapshot(&again, &id)["lifecycle"]["disposition"],
            row["lifecycle"]["disposition"]
        );
        assert_eq!(ending_count(), 1);
        assert!(
            !again["message"]
                .as_str()
                .is_some_and(|message| message.contains(&id))
        );
    }

    #[test]
    fn first_touch_at_the_limit_releases_stale_unchanged_scopes_before_claiming() {
        let fixture = Repository::new();
        limit_to_one_reservation(&fixture);
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        age_claims(fixture.trunk());
        let acquired = berth(
            &fixture.outsider,
            &["check", "file:new.rs", "--json"],
            SECOND_RUN,
        );
        succeed(&acquired);
        let envelope = json(&acquired);
        assert_eq!(envelope["status"], "clear", "{envelope}");
        let message = envelope["message"]
            .as_str()
            .expect("check should name its maintenance");
        assert_eq!(
            message
                .matches(&format!("Automatically released reservation {id}:"))
                .count(),
            1
        );
        let release = fixtures::read_journal(fixture.trunk())
            .into_iter()
            .find(|event| event["op"] == "release" && event["reservation_id"] == id)
            .expect("capacity recovery should append a release before the claim");
        assert_eq!(release["disposition"]["kind"], "unchanged_scopes");
        let again = berth(
            &fixture.outsider,
            &["check", "file:new.rs", "--json"],
            SECOND_RUN,
        );
        succeed(&again);
        assert!(
            !json(&again)["message"]
                .as_str()
                .is_some_and(|message| message.contains(&id))
        );
        assert_eq!(
            snapshot(&board(fixture.trunk()), &id)["lifecycle"]["disposition"]["kind"],
            "unchanged_scopes"
        );
    }

    #[test]
    fn explicit_claim_at_the_limit_releases_stale_unchanged_scopes_before_claiming() {
        let fixture = Repository::new();
        limit_to_one_reservation(&fixture);
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        age_claims(fixture.trunk());
        let acquired = measured_call(
            &fixture.outsider,
            &["claim", "file:new.rs", "--run", SECOND_RUN, "--json"],
            SECOND_RUN,
        );
        succeed(&acquired);
        #[cfg(debug_assertions)]
        super::assert_repeat(fixture.trunk(), "ClaimCapacity");
        assert!(json(&acquired)["message"].as_str().is_some_and(|message| {
            message.contains(&format!("Automatically released reservation {id}:"))
        }));
        assert_eq!(
            snapshot(&board(fixture.trunk()), &id)["lifecycle"]["disposition"]["kind"],
            "unchanged_scopes"
        );
        assert_eq!(
            fixtures::read_journal(fixture.trunk())
                .iter()
                .filter(|event| event["op"] == "release" && event["reservation_id"] == id)
                .count(),
            1
        );
    }

    #[test]
    fn claims_at_the_limit_keep_fresh_unchanged_reservations() {
        let fixture = Repository::new();
        limit_to_one_reservation(&fixture);
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        for arguments in [
            vec!["check", "file:new.rs", "--json"],
            vec!["claim", "file:new.rs", "--run", SECOND_RUN, "--json"],
        ] {
            let refused = berth(&fixture.outsider, &arguments, SECOND_RUN);
            assert!(!refused.status.success());
            assert_eq!(json(&refused)["status"], "reservation_limit_reached");
        }
        assert!(
            !fixtures::read_journal(fixture.trunk())
                .iter()
                .any(|event| event["op"] == "release" && event["reservation_id"] == id)
        );
    }

    #[test]
    fn fresh_unchanged_scopes_keep_the_reservation_live() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        assert_eq!(
            snapshot(&board(fixture.trunk()), &id)["lifecycle"]["stage"],
            "active"
        );
    }

    #[test]
    fn stale_committed_scope_change_keeps_the_reservation_live() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "committed work\n");
        age_claims(fixture.trunk());
        assert_eq!(
            snapshot(&board(fixture.trunk()), &id)["lifecycle"]["stage"],
            "active"
        );
    }

    #[test]
    fn stale_uncommitted_scope_change_keeps_the_reservation_live() {
        let fixture = Repository::new();
        commit(&fixture.holder, "branch.rs", "tracked base\n");
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        write(&fixture.holder, "branch.rs", "dirty work\n");
        age_claims(fixture.trunk());
        assert_eq!(
            snapshot(&board(fixture.trunk()), &id)["lifecycle"]["stage"],
            "active"
        );
    }

    #[test]
    fn stale_staged_scope_change_keeps_the_reservation_live() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        write(&fixture.holder, "branch.rs", "staged work\n");
        GIT.run(&fixture.holder, ["add", "branch.rs"]);
        age_claims(fixture.trunk());
        assert_eq!(
            snapshot(&board(fixture.trunk()), &id)["lifecycle"]["stage"],
            "active"
        );
    }

    #[test]
    fn stale_untracked_scope_change_keeps_the_reservation_live() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        write(&fixture.holder, "branch.rs", "untracked work\n");
        age_claims(fixture.trunk());
        assert_eq!(
            snapshot(&board(fixture.trunk()), &id)["lifecycle"]["stage"],
            "active"
        );
    }

    #[test]
    fn the_last_stale_cover_stays_until_main_has_the_work_of_the_released_lane() {
        let fixture = Repository::new();
        commit(fixture.trunk(), "c.rs", "same on both branches\n");
        for root in [&fixture.holder, &fixture.outsider] {
            GIT.run_without_hooks(root, ["merge", "--ff-only", "main"]);
        }
        let cover = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        let lane = claim_target_scope(&fixture.outsider, SECOND_RUN, "file:b.rs", "holder");
        save_cover_files(&fixture.outsider, &["b.rs"]);
        GIT.run_without_hooks(&fixture.holder, ["merge", "--ff-only", "outsider"]);
        assert_board_stage(&fixture, &lane, "released");

        age_claims(fixture.trunk());
        let held = assert_board_stage(&fixture, &cover, "active");
        assert_eq!(
            scope_paths(&snapshot(&held, &cover)["merge_extent"]["scopes"]),
            BTreeSet::from(["b.rs".to_owned()])
        );
        GIT.run_without_hooks(fixture.trunk(), ["merge", "--ff-only", "holder"]);
        assert_board_stage(&fixture, &cover, "released");
    }

    #[test]
    fn a_stale_checkpoint_reports_accepted_work_on_the_branch_the_holder_left() {
        let fixture = Repository::new();
        claim(&fixture.outsider, "file:b.rs", SECOND_RUN);
        let id = save_checkpoint_of(&fixture, "file:c.rs", &["c.rs", "b.rs"]);
        let saved = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        save_cover_files(fixture.trunk(), &["c.rs"]);
        GIT.run_without_hooks(&fixture.holder, ["switch", "--detach", "main"]);
        age_claims(fixture.trunk());
        let kept = assert_board_stage(&fixture, &id, "outstanding");
        assert_unlanded_work_is_kept(&fixture, &kept, &id, &saved);
    }

    #[test]
    fn a_stale_checkpoint_protects_a_later_commit_on_the_branch_the_holder_left() {
        let fixture = Repository::new();
        claim(&fixture.outsider, "file:b.rs", SECOND_RUN);
        let id = save_checkpoint_of(&fixture, "file:c.rs", &["c.rs", "b.rs"]);
        GIT.run_without_hooks(fixture.trunk(), ["merge", "--ff-only", "holder"]);
        write(&fixture.holder, "b.rs", "later work\n");
        GIT.run_without_hooks(&fixture.holder, ["commit", "-qam", "later work"]);
        GIT.run_without_hooks(&fixture.holder, ["switch", "--detach", "main"]);
        age_claims(fixture.trunk());
        let held = assert_board_stage(&fixture, &id, "outstanding");
        assert_eq!(
            scope_paths(&snapshot(&held, &id)["merge_extent"]["scopes"]),
            BTreeSet::from(["b.rs".to_owned()])
        );
    }

    fn plan_hold_after_integration() -> (Repository, String) {
        let (fixture, phase, hold) = checkpoint_gap_plan_hold();
        GIT.run_without_hooks(fixture.trunk(), ["merge", "--ff-only", "holder"]);
        let observed = assert_board_stage(&fixture, &phase, "released");
        assert_eq!(snapshot(&observed, &hold)["lifecycle"]["stage"], "active");
        (fixture, hold)
    }

    #[test]
    fn a_changed_plan_hold_cannot_protect_an_unrelated_commit() {
        let (fixture, hold) = plan_hold_after_integration();
        let cover = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        save_cover_files(&fixture.holder, &["b.rs"]);
        write(&fixture.holder, "plan.md", "# Revised plan\n");
        age_claims(fixture.trunk());
        let observed = assert_board_stage(&fixture, &cover, "active");
        assert_eq!(snapshot(&observed, &hold)["lifecycle"]["stage"], "active");
    }

    #[test]
    fn a_lone_unchanged_plan_hold_ends_despite_an_unrelated_commit() {
        let (fixture, hold) = plan_hold_after_integration();
        save_cover_files(&fixture.holder, &["b.rs"]);
        age_claims(fixture.trunk());
        assert_board_stage(&fixture, &hold, "released");
    }

    #[test]
    fn two_stale_reservations_leave_one_cover_for_committed_work() {
        let fixture = Repository::new();
        let ids = ["file:c.rs", "file:d.rs"].map(|scope| claim(&fixture.holder, scope, FIRST_RUN));
        save_cover_files(&fixture.holder, &["b.rs"]);
        age_claims(fixture.trunk());
        let observed = board(fixture.trunk());
        let stages = ids.each_ref().map(|id| {
            snapshot(&observed, id)["lifecycle"]["stage"]
                .as_str()
                .expect("reservation stage")
        });
        assert_eq!(
            BTreeSet::from(stages),
            BTreeSet::from(["active", "released"])
        );
        let kept = if stages[0] == "active" {
            &ids[0]
        } else {
            &ids[1]
        };
        let again = assert_board_stage(&fixture, kept, "active");
        let tip = GIT.stdout(fixture.trunk(), ["rev-parse", "refs/heads/holder"]);
        release_from_notice(&fixture, &again, kept);
        assert_board_stage(&fixture, kept, "released");
        assert_eq!(
            GIT.stdout(fixture.trunk(), ["rev-parse", "refs/heads/holder"]),
            tip
        );
    }

    fn release_from_notice(fixture: &Repository, board: &Value, id: &str) {
        let message = board["message"].as_str().expect("board message");
        let prefix = format!("cargo-berth release {id} ");
        let commands = message
            .split('`')
            .filter(|part| part.starts_with(&prefix))
            .collect::<Vec<_>>();
        assert_eq!(commands.len(), 1, "{message}");
        let arguments = commands[0].split_whitespace().skip(1).collect::<Vec<_>>();
        succeed(&berth(&fixture.holder, &arguments, FIRST_RUN));
    }

    fn stale_cover_with_committed_work(fixture: &Repository) -> String {
        let id = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        save_cover_files(&fixture.holder, &["b.rs"]);
        age_claims(fixture.trunk());
        assert_board_stage(fixture, &id, "active");
        id
    }

    #[test]
    fn the_owner_can_retire_a_stale_cover_after_checkout_removal() {
        let fixture = Repository::new();
        let id = stale_cover_with_committed_work(&fixture);
        remove_holder(&fixture);
        assert_board_stage(&fixture, &id, "active");
        succeed(&berth(
            fixture.trunk(),
            &[
                "resolve",
                &id,
                "--retire-orphan",
                "--why",
                "work no longer needed",
                "--json",
            ],
            FIRST_RUN,
        ));
        let ended = assert_board_stage(&fixture, &id, "released");
        assert_eq!(
            snapshot(&ended, &id)["lifecycle"]["disposition"]["kind"],
            "retired_orphan"
        );
    }

    #[test]
    fn the_owner_can_release_a_stale_cover_after_branch_deletion() {
        let fixture = Repository::new();
        let id = stale_cover_with_committed_work(&fixture);
        GIT.run_without_hooks(&fixture.holder, ["switch", "--detach"]);
        GIT.run_without_hooks(&fixture.holder, ["branch", "-D", "holder"]);
        let tip = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        let held = assert_board_stage(&fixture, &id, "active");
        release_from_notice(&fixture, &held, &id);
        assert_eq!(
            GIT.stdout(fixture.trunk(), ["rev-parse", &kept_work_ref(&id)]),
            tip
        );
        let ended = assert_board_stage(&fixture, &id, "released");
        assert_eq!(
            snapshot(&ended, &id)["lifecycle"]["disposition"]["kind"],
            "kept_on_branch"
        );
    }

    #[test]
    fn a_stale_cover_ends_when_main_advanced_and_only_uncommitted_edits_remain() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        commit(fixture.trunk(), "main.rs", "later work on main\n");
        write(&fixture.holder, "tracked.rs", "local edit\n");
        age_claims(fixture.trunk());
        let ended = assert_board_stage(&fixture, &id, "released");
        assert_eq!(
            snapshot(&ended, &id)["lifecycle"]["disposition"]["kind"],
            "unchanged_scopes"
        );
    }

    #[test]
    fn a_stale_cover_ends_when_only_main_committed_a_change_to_the_dirty_file() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        GIT.run_without_hooks(&fixture.holder, ["commit", "--allow-empty", "-qm", "empty"]);
        commit(fixture.trunk(), "tracked.rs", "later work on main\n");
        write(&fixture.holder, "tracked.rs", "local edit\n");
        age_claims(fixture.trunk());
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn a_local_edit_after_a_squash_does_not_keep_the_last_stale_cover() {
        let fixture = Repository::with_trunk_requester();
        let id = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        save_cover_files(&fixture.holder, &["a.rs"]);
        GIT.run_without_hooks(fixture.trunk(), ["merge", "--squash", "holder"]);
        GIT.run_without_hooks(fixture.trunk(), ["commit", "-qm", "squash"]);
        commit(fixture.trunk(), "tracked.rs", "later work on main\n");
        write(&fixture.holder, "tracked.rs", "local edit\n");
        age_claims(fixture.trunk());
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn shallow_history_keeps_the_last_stale_cover_for_a_dirty_file() {
        let fixture = Repository::with_trunk_requester();
        let id = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        let base = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        commit(fixture.trunk(), "main.rs", "later work on main\n");
        write(&fixture.holder, "tracked.rs", "local edit\n");
        age_claims(fixture.trunk());
        let shallow = fixture.trunk().join(".git/shallow");
        fs::write(&shallow, format!("{}\n", base.trim())).expect("mark the shallow boundary");
        assert_board_stage(&fixture, &id, "active");
        fs::remove_file(shallow).expect("restore full history");
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn an_untracked_file_outside_the_scope_does_not_keep_a_stale_cover() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        // The empty commit preserves the tree of the merge base.
        GIT.run_without_hooks(&fixture.holder, ["commit", "--allow-empty", "-qm", "empty"]);
        write(&fixture.holder, "b.rs", "untracked\n");
        age_claims(fixture.trunk());
        let ended = assert_board_stage(&fixture, &id, "released");
        assert_eq!(
            snapshot(&ended, &id)["lifecycle"]["disposition"]["kind"],
            "unchanged_scopes"
        );
    }

    const SCOPE_DIFF: &str = "scope diff";

    fn board_command_counts(fixture: &Repository, name: &str) -> (Value, BTreeMap<String, usize>) {
        let mut command = berth_command(BERTH);
        #[cfg(debug_assertions)]
        command.env(SLOW_CALL_LIMIT_ENVIRONMENT, "0");
        traced_board(fixture, name, &mut command)
    }

    fn traced_board(
        fixture: &Repository,
        name: &str,
        command: &mut FixtureCommand,
    ) -> (Value, BTreeMap<String, usize>) {
        command
            .args(["board", "--json"])
            .env("CARGO_BERTH_RUN", THIRD_RUN)
            .current_dir(fixture.trunk());
        let (output, events) =
            fixtures::capture_git_events(command, &fixture.worktrees.path().join(name))
                .expect("trace board");
        succeed(&output);
        let mut counts = BTreeMap::new();
        for line in events.lines() {
            let event = serde_json::from_str::<Value>(line).expect("Git event");
            if event["event"] == "start" {
                let arguments = event["argv"]
                    .as_array()
                    .expect("Git arguments")
                    .iter()
                    .skip(1)
                    .filter_map(Value::as_str)
                    .skip_while(|argument| argument.starts_with('-'))
                    .collect::<Vec<_>>();
                let command = match arguments.as_slice() {
                    [
                        "diff",
                        "--no-ext-diff",
                        "--name-only",
                        "--no-renames",
                        "-z",
                        range,
                        "--",
                    ] if range
                        .split_once("...")
                        .is_some_and(|(left, right)| !left.is_empty() && !right.is_empty()) =>
                    {
                        SCOPE_DIFF
                    },
                    [command, ..] => *command,
                    [] => panic!("missing Git command in {event}"),
                };
                *counts.entry(command.to_owned()).or_default() += 1;
            }
        }
        (json(&output), counts)
    }

    #[cfg(debug_assertions)]
    fn scope_counts(fixture: &Repository) -> (u64, u64) {
        let record = super::slow_record(fixture.trunk());
        let comparisons = record["scope_comparisons"]
            .as_u64()
            .expect("scope comparisons");
        let fallbacks = record["scope_git_fallbacks"]
            .as_u64()
            .expect("scope Git fallbacks");
        if comparisons == 0 {
            assert_eq!(record["scope_comparison_ms"], 0);
        }
        if fallbacks == 0 {
            assert!(record.get("scope_fallbacks").is_none());
        }
        (comparisons, fallbacks)
    }

    #[cfg(debug_assertions)]
    #[test]
    fn board_records_several_merge_bases_without_changing_the_answer() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let holder = &fixture.holder;
        // Each branch merges the original tip of the other branch.
        commit(trunk, "main.rs", "main work\n");
        commit(holder, "side.rs", "side work\n");
        let main = head_of(trunk);
        let side = head_of(holder);
        GIT.run(trunk, ["merge", "--no-edit", &side]);
        GIT.run(holder, ["merge", "--no-edit", &main]);
        commit(holder, "protected.rs", "holder work\n");
        claim(holder, "file:protected.rs", FIRST_RUN);
        age_claims(trunk);

        // The first board call records the merge extent. Both later calls reuse it.
        board(trunk);
        let mut command = berth_command(BERTH);
        command.env_remove(SLOW_CALL_LIMIT_ENVIRONMENT);
        let (without, _) = traced_board(&fixture, "without-record", &mut command);
        let (with, counts) = board_command_counts(&fixture, "several-bases");
        assert_eq!(with, without);
        assert_eq!(counts.get(SCOPE_DIFF), Some(&1));
        let record = super::slow_record(fixture.trunk());
        let entries = &record["scope_fallbacks"];
        assert_eq!(entries.as_array().map(Vec::len), Some(1));
        assert_eq!(entries[0]["reason"], "SeveralMergeBases");
        assert_eq!(entries[0]["count"], 1);
        assert_eq!(entries[0]["count"], record["scope_git_fallbacks"]);
        for field in ["search_ms", "git_ms", "longest_ms"] {
            assert!(entries[0][field].is_u64());
        }
    }

    #[test]
    fn two_stale_scans_add_only_the_target_and_phase_diffs() {
        let fixture = Repository::new();
        let cover = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        save_cover_files(&fixture.holder, &["tracked.rs"]);
        write(&fixture.holder, "tracked.rs", "later edit\n");
        assert_board_stage(&fixture, &cover, "active");
        let (fresh, baseline) = board_command_counts(&fixture, "baseline");
        assert_eq!(snapshot(&fresh, &cover)["lifecycle"]["stage"], "active");
        assert_ne!(baseline.len(), 0);
        #[cfg(debug_assertions)]
        assert_eq!(scope_counts(&fixture), (0, 0));
        assert_eq!(baseline.get("diff"), None);
        assert_eq!(baseline.get(SCOPE_DIFF), None);
        age_claims(fixture.trunk());
        for name in ["first", "second"] {
            let (board, counts) = board_command_counts(&fixture, name);
            assert_eq!(snapshot(&board, &cover)["lifecycle"]["stage"], "active");
            assert!(!counts.contains_key("merge-tree"), "{name}: {counts:?}");
            assert_eq!(counts.get(SCOPE_DIFF), None, "{name}: {counts:?}");
            #[cfg(debug_assertions)]
            assert_eq!(scope_counts(&fixture), (2, 0));
            for (command, count) in &counts {
                assert!(
                    baseline.get(command).is_some_and(|limit| count <= limit),
                    "{name}: {counts:?} against {baseline:?}"
                );
            }
        }
    }

    #[test]
    fn stale_siblings_share_one_target_comparison_on_both_routes() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let holder = &fixture.holder;
        commit(holder, "protected.rs", "work before the claims\n");
        let tip = head_of(holder);
        let protected = claim(holder, "file:protected.rs", FIRST_RUN);
        let tracked = claim(holder, "file:tracked.rs", FIRST_RUN);
        let other = claim(holder, "file:other.rs", FIRST_RUN);
        let clean = claim(holder, "file:clean.rs", FIRST_RUN);
        write(holder, "tracked.rs", "staged\n");
        GIT.run(holder, ["add", "tracked.rs"]);
        write(holder, "tracked.rs", "base\n");
        write(holder, "other.rs", "untracked\n");
        age_claims(trunk);
        for (name, diffs, released) in [("shared", None, &clean), ("fallback", Some(1), &other)] {
            if diffs.is_some() {
                fs::remove_file(holder.join("other.rs")).expect("remove untracked work");
                GIT.run(trunk, ["config", "diff.orderFile", "/dev/null"]);
            }
            let (observed, counts) = board_command_counts(&fixture, name);
            assert_eq!(counts.get(SCOPE_DIFF).copied(), diffs);
            #[cfg(debug_assertions)]
            assert_eq!(
                scope_counts(&fixture),
                if diffs.is_some() { (0, 1) } else { (1, 0) }
            );
            for id in [&tracked, &protected] {
                assert_eq!(snapshot(&observed, id)["lifecycle"]["stage"], "active");
            }
            assert_eq!(
                snapshot(&observed, &protected)["merge_extent"]["status"],
                "protected"
            );
            if diffs.is_none() {
                assert_eq!(snapshot(&observed, &other)["lifecycle"]["stage"], "active");
            }
            assert_scope_release(&fixture, &observed, released);
            assert_eq!(head_of(holder), tip);
        }
        GIT.run_without_hooks(holder, ["commit", "-qm", "save staged work"]);
        let changed = assert_board_stage(&fixture, &tracked, "active");
        assert_eq!(
            snapshot(&changed, &tracked)["merge_extent"]["key"]["head"],
            head_of(holder)
        );
        assert_eq!(snapshot(&changed, &other)["lifecycle"]["stage"], "released");
    }

    #[track_caller]
    fn assert_scope_release(fixture: &Repository, observed: &Value, id: &str) {
        let lifecycle = &snapshot(observed, id)["lifecycle"];
        assert_eq!(lifecycle["stage"], "released", "{observed}");
        assert_eq!(lifecycle["disposition"]["kind"], "unchanged_scopes");
        assert_message_names(observed, &[id]);
        let journal = fixtures::read_journal(fixture.trunk());
        let releases = journal
            .iter()
            .filter(|event| event["op"] == "release" && event["reservation_id"] == id)
            .collect::<Vec<_>>();
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0]["disposition"], lifecycle["disposition"]);
    }

    #[derive(Clone, Copy)]
    enum ScopeRetry<'a> {
        NoChange,
        FileOnly,
        ChangeDuringFetch { target: &'a str },
    }

    fn board_with_failed_comparison(
        fixture: &Repository,
        start: &str,
        retry: ScopeRetry<'_>,
    ) -> (Value, Vec<String>) {
        let (wrapper, path) = super::git_wrapper(FAIL_SCOPE_DIFF);
        let trace = wrapper.path().join("trace");
        let mut command = berth_command(BERTH);
        command
            .args(["board", "--json"])
            .current_dir(fixture.trunk())
            .env("CARGO_BERTH_RUN", THIRD_RUN)
            .env("PATH", path)
            .env(REAL_GIT_ENVIRONMENT, super::git_binary())
            .env("CARGO_BERTH_TEST_START", start)
            .env("CARGO_BERTH_TEST_TRACE", &trace)
            .env_remove("CARGO_BERTH_TEST_RETRY")
            .env_remove("CARGO_BERTH_TEST_DIRTY_FILE");
        #[cfg(debug_assertions)]
        command.env(SLOW_CALL_LIMIT_ENVIRONMENT, "0");
        if matches!(retry, ScopeRetry::FileOnly) {
            let journal = fixture.trunk().join(JOURNAL_PATH);
            fs::copy(&journal, trace.with_extension("before"))
                .expect("save the journal before the first pass");
            command.env("CARGO_BERTH_TEST_JOURNAL", journal).env(
                "CARGO_BERTH_TEST_DIRTY_FILE",
                fixture.holder.join("empty.rs"),
            );
        }
        if let ScopeRetry::ChangeDuringFetch { target } = retry {
            command
                .env("CARGO_BERTH_TEST_RETRY", format!("{target}...{start}"))
                .env(
                    "CARGO_BERTH_TEST_DIRTY_FILE",
                    fixture.outsider.join("dirty.rs"),
                )
                .env("CARGO_BERTH_TEST_HOLDER", &fixture.holder)
                .env(
                    "CARGO_BERTH_TEST_PATH",
                    std::env::var_os("PATH").expect("test PATH"),
                )
                .env("CARGO_BERTH_TEST_BERTH", BERTH);
        }
        let output = command.output().expect("run board");
        succeed(&output);
        let observed = json(&output);
        if matches!(retry, ScopeRetry::ChangeDuringFetch { .. }) {
            let claim: Value = serde_json::from_slice(
                &fs::read(trace.with_extension("claim")).expect("claim during fetch"),
            )
            .expect("claim response");
            let id = claim["payload"]["data"]["reservation_id"]
                .as_str()
                .expect("new claim");
            assert_eq!(snapshot(&observed, id)["lifecycle"]["stage"], "active");
        }
        let events = fs::read_to_string(trace).expect("scope trace");
        (observed, events.lines().map(str::to_owned).collect())
    }

    #[test]
    fn a_failed_target_comparison_keeps_the_claim_until_a_new_pass() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let id = claim(&fixture.holder, "file:tracked.rs", FIRST_RUN);
        age_claims(trunk);
        GIT.run(trunk, ["config", "diff.orderFile", "/dev/null"]);
        let target = head_of(trunk);
        let (failed, events) =
            board_with_failed_comparison(&fixture, &target, ScopeRetry::NoChange);
        assert_eq!(events, [format!("{target}...{}", head_of(&fixture.holder))]);
        #[cfg(debug_assertions)]
        assert_eq!(scope_counts(&fixture), (0, 1));
        assert_eq!(snapshot(&failed, &id)["lifecycle"]["stage"], "active");
        GIT.run(trunk, ["config", "--unset", "diff.orderFile"]);
        assert_board_stage(&fixture, &id, "released");
    }

    struct PhaseRetry {
        origin: TempDir,
        id:     String,
        start:  String,
        before: String,
        target: String,
    }

    /// Give the phase and target different starting commits without changing either tree.
    fn phase_retry_fixture(fixture: &Repository) -> PhaseRetry {
        let trunk = fixture.trunk();
        let start = head_of(&fixture.holder);
        let id = claim(&fixture.holder, "file:empty.rs", FIRST_RUN);
        GIT.run(
            &fixture.holder,
            ["commit", "--allow-empty", "-qm", "holder"],
        );
        let before = head_of(&fixture.holder);
        GIT.run(trunk, ["commit", "--allow-empty", "-qm", "target"]);
        let target = head_of(trunk);
        let origin = push_to_new_origin(trunk);
        GIT.run(trunk, ["config", "diff.orderFile", "/dev/null"]);
        PhaseRetry {
            origin,
            id,
            start,
            before,
            target,
        }
    }

    #[test]
    fn a_file_change_alone_prevents_release_after_fetch() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let PhaseRetry {
            origin,
            id,
            start,
            before,
            target,
        } = phase_retry_fixture(&fixture);
        age_claims(trunk);
        let missing = fixture.worktrees.path().join("missing");
        fs::rename(origin.path(), &missing).expect("hide origin");
        let (failed, events) = board_with_failed_comparison(&fixture, &start, ScopeRetry::NoChange);
        assert_eq!(
            events,
            [
                format!("{target}...{before}"),
                format!("{start}...{before}"),
                "fetch".to_owned()
            ]
        );
        assert_eq!(
            snapshot(&failed, &id)["lifecycle"]["stage"],
            "active",
            "{failed}"
        );
        fs::rename(missing, origin.path()).expect("restore origin");
        let (observed, events) =
            board_with_failed_comparison(&fixture, &start, ScopeRetry::FileOnly);
        let range = format!("{target}...{before}");
        assert_eq!(
            events,
            [
                range.clone(),
                format!("{start}...{before}"),
                "fetch".to_owned(),
                range
            ]
        );
        assert_eq!(head_of(&fixture.holder), before);
        let reservation = snapshot(&observed, &id);
        assert_eq!(reservation["lifecycle"]["stage"], "active");
        assert_eq!(
            reservation["merge_extent"]["key"]["working_tree"]["untracked_paths"],
            json!(["empty.rs"])
        );
    }

    #[test]
    fn a_failed_phase_comparison_requires_remote_confirmation() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let PhaseRetry {
            origin: _origin,
            id,
            start,
            before,
            target,
        } = phase_retry_fixture(&fixture);
        let clean = claim(&fixture.outsider, "file:clean.rs", SECOND_RUN);
        let dirty = claim(&fixture.outsider, "file:dirty.rs", SECOND_RUN);
        age_claims(trunk);
        let (confirmed, events) = board_with_failed_comparison(
            &fixture,
            &start,
            ScopeRetry::ChangeDuringFetch { target: &target },
        );
        let after = head_of(&fixture.holder);
        assert_ne!(before, after);
        let passes = events.split(|event| event == "fetch").collect::<Vec<_>>();
        assert_eq!(passes.len(), 2, "{events:?}");
        for (pass, tip) in passes.iter().zip([&before, &after]) {
            let mut expected = [
                format!("{target}...{tip}"),
                format!("{start}...{tip}"),
                format!("{target}...{start}"),
            ];
            expected.sort();
            let mut actual = pass.to_vec();
            actual.sort();
            assert_eq!(actual, expected, "{events:?}");
        }
        #[cfg(debug_assertions)]
        assert_eq!(scope_counts(&fixture), (0, 6));
        assert_scope_release(&fixture, &confirmed, &id);
        assert_eq!(
            merge_extent_at_release(snapshot(&confirmed, &id))["key"]["head"],
            after
        );
        assert_scope_release(&fixture, &confirmed, &clean);
        assert_eq!(snapshot(&confirmed, &dirty)["lifecycle"]["stage"], "active");
        assert_eq!(head_of(&fixture.outsider), start);
        assert_eq!(kept_commits(&fixture, &clean), BTreeSet::new());
    }

    #[test]
    fn a_fresh_sibling_protects_the_work_when_the_stale_reservation_ends() {
        let fixture = Repository::with_trunk_requester();
        let cover = claim(&fixture.holder, "file:c.rs", FIRST_RUN);
        save_cover_files(&fixture.holder, &["b.rs"]);
        age_claims(fixture.trunk());
        let sibling = claim(&fixture.holder, "file:d.rs", FIRST_RUN);
        let observed = board(fixture.trunk());
        assert_eq!(
            snapshot(&observed, &cover)["lifecycle"]["stage"],
            "released"
        );
        assert_eq!(
            snapshot(&observed, &sibling)["lifecycle"]["stage"],
            "active"
        );
    }

    #[test]
    fn stale_unchanged_scope_releases_while_other_holder_work_stays_protected() {
        let fixture = Repository::new();
        let empty = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        let changed = claim(&fixture.holder, "file:other.rs", FIRST_RUN);
        commit(&fixture.holder, "other.rs", "other reserved work\n");
        age_claims(fixture.trunk());
        let observed = board(fixture.trunk());
        assert_eq!(
            snapshot(&observed, &empty)["lifecycle"]["disposition"]["kind"],
            "unchanged_scopes"
        );
        assert_eq!(
            snapshot(&observed, &changed)["lifecycle"]["stage"],
            "active"
        );
        assert_ended_without_evidence(fixture.trunk(), &fixture.holder, &empty, "unchanged_scopes");
    }

    #[test]
    fn a_removed_worktree_retires_its_empty_reservation_once() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        board(fixture.trunk());
        GIT.run(
            fixture.trunk(),
            [
                "worktree",
                "remove",
                fixture
                    .holder
                    .to_str()
                    .expect("fixture path should be UTF-8"),
            ],
        );
        let retired = board(fixture.trunk());
        assert_eq!(
            snapshot(&retired, &id)["lifecycle"]["disposition"]["kind"],
            "retired_orphan"
        );
        assert!(
            retired["message"]
                .as_str()
                .is_some_and(|message| message.contains(&id))
        );
        let again = board(fixture.trunk());
        assert!(
            !again["message"]
                .as_str()
                .is_some_and(|message| message.contains(&id))
        );
        assert_ended_without_evidence(fixture.trunk(), fixture.trunk(), &id, "retired_orphan");
    }

    /// The holder is on `main` and its claim branch no longer names the saved commit. The
    /// reservation stays until the target has the work, here through a squash.
    #[test]
    fn a_stale_checkpoint_stays_until_a_squash_lands_its_commit() {
        std::thread::scope(|scope| {
            for leave_saved_commit in [delete_claim_branch, reset_claim_branch] {
                scope.spawn(move || {
                    let fixture = Repository::with_trunk_requester();
                    let id = save_checkpoint(&fixture);
                    let saved = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
                    leave_saved_commit(&fixture.holder);
                    age_claims(fixture.trunk());
                    let kept = assert_board_stage(&fixture, &id, "outstanding");
                    assert_unlanded_work_is_kept(&fixture, &kept, &id, &saved);

                    squash_into_trunk(&fixture, &saved);
                    assert_board_stage(&fixture, &id, "released");
                    assert_eq!(kept_commits(&fixture, &id), BTreeSet::new());
                });
            }
        });
    }

    /// The full count of reservations starts the pass that ends stale reservations. The stale
    /// checkpoint protects no path of its holder, so it uses no slot, and a live claim fills the
    /// limit.
    #[test]
    fn a_claim_at_the_limit_keeps_a_stale_checkpoint_that_did_not_land() {
        let fixture = Repository::new();
        limit_to_one_reservation(&fixture);
        let id = save_checkpoint(&fixture);
        let saved = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        delete_claim_branch(&fixture.holder);
        age_claims(fixture.trunk());
        claim(fixture.trunk(), "file:live.rs", THIRD_RUN);

        for arguments in [
            vec!["check", "file:new.rs", "--json"],
            vec!["claim", "file:new.rs", "--run", SECOND_RUN, "--json"],
        ] {
            let refused = json(&berth(&fixture.outsider, &arguments, SECOND_RUN));
            assert_eq!(refused["status"], "reservation_limit_reached", "{refused}");
            assert_unlanded_work_is_kept(&fixture, &refused, &id, &saved);
        }
        assert_board_stage(&fixture, &id, "outstanding");
    }

    /// The stale checkpoint is the only reservation. It uses no slot, so a new claim fits the
    /// limit, and the checkpoint keeps its work.
    #[test]
    fn a_claim_at_the_limit_is_granted_beside_a_stale_checkpoint() {
        let fixture = Repository::new();
        limit_to_one_reservation(&fixture);
        let saved = save_checkpoint(&fixture);
        delete_claim_branch(&fixture.holder);
        age_claims(fixture.trunk());
        let granted = claim(&fixture.outsider, "file:new.rs", SECOND_RUN);
        assert_board_stage(&fixture, &granted, "active");
        assert_board_stage(&fixture, &saved, "outstanding");
    }

    #[test]
    fn release_waits_for_cover_after_one_squash_of_two_checkpoints() {
        let fixture = Repository::new();
        let root = fixture.trunk();
        GIT.run(root, ["branch", "integration"]);
        let checkpoint = |lane: &Path, run: &str, file: &str| {
            let id = claim_on_integration(lane, run, file);
            save_cover_files(lane, &[file]);
            fixtures::assert_reservation_open(&berth(lane, &["release", &id, "--json"], run));
            id
        };
        let first = checkpoint(&fixture.holder, FIRST_RUN, "a.rs");
        let second = checkpoint(&fixture.outsider, SECOND_RUN, "b.rs");
        // Only the release must see the new tip. A hook could use the first comparison.
        GIT.run_without_hooks(root, ["switch", "--quiet", "integration"]);
        GIT.run_without_hooks(root, ["checkout", "holder", "--", "a.rs"]);
        GIT.run_without_hooks(root, ["checkout", "outsider", "--", "b.rs"]);
        GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "squash both checkpoints"]);
        GIT.run_without_hooks(root, ["switch", "--quiet", "main"]);

        let release = berth(
            &fixture.outsider,
            &["release", &second, "--json"],
            SECOND_RUN,
        );
        let answer = assert_release_answer(&release, RESERVATION_UNJUDGED_EXIT_CODE, "open");
        assert_eq!(answer["payload"]["cause"]["kind"], "target_uncovered");
        assert_eq!(
            answer["message"],
            format!(
                "Target integration is uncovered; reservation {second} remains outstanding. The target has no checkout. The target owner must register a worktree. Run `cargo-berth release {second}`."
            )
        );
        // A board would run another pass and could supply the deferred proof.
        let journal = fixtures::read_journal(root);
        assert_eq!(
            latest_evidence(&journal, &first)["status"]["status"],
            "integrated"
        );
        assert!(
            !journal
                .iter()
                .any(|event| event["op"] == "evidence_revalidated"
                    && event["reservation_id"] == second
                    && event["status"]["status"] == "integrated")
        );
        let observed = assert_board_stage(&fixture, &second, "outstanding");
        assert_eq!(
            snapshot(&observed, &first)["lifecycle"]["stage"],
            "outstanding"
        );
    }

    fn age_on_uncovered_target(fixture: &Repository, id: &str) {
        let trunk = fixture.trunk();
        GIT.run(trunk, ["branch", "integration", "main"]);
        succeed(&berth(
            &fixture.holder,
            &["retarget", id, "--target", "integration", "--json"],
            FIRST_RUN,
        ));
        age_claims(trunk);
    }

    #[test]
    fn a_stale_claim_without_commits_ends_without_a_cover() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        age_on_uncovered_target(&fixture, &id);
        let released = assert_board_stage(&fixture, &id, "released");
        assert_eq!(
            snapshot(&released, &id)["lifecycle"]["disposition"]["kind"],
            "unchanged_scopes"
        );
        assert!(
            released["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("board alerts")
                .iter()
                .all(|alert| alert["kind"] != "target_uncovered"),
            "{released}"
        );
    }

    fn move_integration_to_holder(fixture: &Repository) {
        GIT.run(
            fixture.trunk(),
            ["branch", "--force", "integration", "holder"],
        );
    }

    fn save_cover_files(lane: &Path, files: &[&str]) {
        for file in files {
            write(lane, file, "saved work\n");
        }
        let mut add = vec!["add", "--"];
        add.extend_from_slice(files);
        GIT.run_without_hooks(lane, add);
        GIT.run_without_hooks(lane, ["commit", "-qm", "saved work"]);
    }

    fn stale_integration_checkpoint(fixture: &Repository, scope: &str, files: &[&str]) -> String {
        GIT.run_without_hooks(fixture.trunk(), ["branch", "integration"]);
        let id = claim_integration_scope(&fixture.holder, FIRST_RUN, scope);
        save_cover_files(&fixture.holder, files);
        let saved = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        assert_release_answer(&saved, RESERVATION_OPEN_EXIT_CODE, "open");
        age_claims(fixture.trunk());
        id
    }

    fn land_stale_checkpoint(fixture: &Repository) -> String {
        let id = stale_integration_checkpoint(fixture, "file:branch.rs", &["branch.rs"]);
        move_integration_to_holder(fixture);
        id
    }

    fn assert_waiting_for_cover(observed: &Value, id: &str) {
        assert!(
            observed["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("alerts")
                .iter()
                .any(|entry| {
                    entry["kind"] == "target_uncovered"
                        && entry["target"] == "refs/heads/integration"
                        && entry["waiting_reservations"]
                            .as_array()
                            .is_some_and(|ids| ids.iter().any(|waiting| waiting == id))
                }),
            "{observed}"
        );
    }

    fn traced_orphan_pass(fixture: &Repository, verb: &str, expected_merges: usize) -> Value {
        let trace = fixture.worktrees.path().join(verb);
        let output = capture_git_trace(
            berth_command(BERTH)
                .args([verb, "--json"])
                .env("CARGO_BERTH_RUN", THIRD_RUN)
                .current_dir(fixture.trunk()),
            &trace,
        )
        .expect("trace Git commands");
        succeed(&output);
        let commands = fs::read_to_string(trace).expect("read Git commands");
        assert_eq!(
            commands
                .lines()
                .filter(|line| line.starts_with("merge-tree "))
                .count(),
            expected_merges,
            "{commands}"
        );
        json(&output)
    }

    #[test]
    fn a_merged_active_orphan_waits_for_the_target_checkout() {
        let fixture = Repository::new();
        let root = fixture.trunk();
        GIT.run_without_hooks(root, ["branch", "integration"]);
        let id = claim_on_integration(&fixture.holder, FIRST_RUN, "branch.rs");
        save_cover_files(&fixture.holder, &["branch.rs"]);
        move_integration_to_holder(&fixture);
        let observed = assert_board_stage(&fixture, &id, "active");
        assert_eq!(snapshot(&observed, &id)["merge_extent"]["status"], "empty");
        claim(root, "file:drift.rs", THIRD_RUN);
        remove_holder(&fixture);
        let drift = traced_orphan_pass(&fixture, "drift", 0);
        assert!(
            drift["payload"]["alerts"]
                .as_array()
                .expect("alerts")
                .iter()
                .all(|alert| alert["kind"] != "target_uncovered"),
            "{drift}"
        );
        let waiting = traced_orphan_pass(&fixture, "board", 1);
        assert_eq!(
            snapshot(&waiting, &id)["lifecycle"]["stage"],
            "active",
            "{waiting}"
        );
        assert_waiting_for_cover(&waiting, &id);
        GIT.run_without_hooks(&fixture.outsider, ["switch", "--quiet", "integration"]);
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn an_uncovered_target_permits_retirement_without_work_or_after_landing_on_main() {
        let fixture = Repository::new();
        let root = fixture.trunk();
        GIT.run_without_hooks(root, ["branch", "integration"]);
        let idle = fixture.worktrees.path().join("idle");
        GIT.add_worktree_without_hooks(root, &idle, "idle", "integration");
        let waiting = claim_on_integration(&idle, THIRD_RUN, "tracked.rs");
        // The next claim observes the clean idle branch at the original target tip.
        let landed = claim_on_integration(&fixture.holder, FIRST_RUN, "branch.rs");
        GIT.run_without_hooks(
            root,
            ["worktree", "remove", idle.to_str().expect("idle path")],
        );
        save_cover_files(&fixture.holder, &["branch.rs", "tracked.rs"]);
        move_integration_to_holder(&fixture);
        claim(root, "file:drift.rs", THIRD_RUN);
        traced_orphan_pass(&fixture, "drift", 0);
        let before = assert_board_stage(&fixture, &waiting, "active");
        assert_eq!(
            snapshot(&before, &waiting)["merge_extent"]["retained_evidence"]["status"],
            "empty",
            "{before}"
        );
        assert_waiting_for_cover(&before, &waiting);
        for checkout in [root, fixture.outsider.as_path()] {
            GIT.run_without_hooks(checkout, ["merge", "--quiet", "--ff-only", "integration"]);
        }
        let empty = claim_on_integration(&fixture.outsider, SECOND_RUN, "empty.rs");
        assert_board_stage(&fixture, &landed, "active");
        remove_holder(&fixture);
        GIT.run_without_hooks(
            root,
            [
                "worktree",
                "remove",
                "--force",
                fixture.outsider.to_str().expect("outsider"),
            ],
        );
        let observed = assert_board_stage(&fixture, &landed, "released");
        for id in [empty, landed] {
            assert_eq!(
                snapshot(&observed, &id)["lifecycle"]["disposition"]["kind"],
                "retired_orphan",
                "{observed}"
            );
        }
    }

    #[test]
    fn a_removed_holder_reports_later_work_before_a_missing_cover() {
        let fixture = Repository::new();
        let id = land_stale_checkpoint(&fixture);
        write(&fixture.holder, "branch.rs", "later work\n");
        GIT.run_without_hooks(&fixture.holder, ["commit", "-qam", "later work"]);
        remove_holder(&fixture);
        let open = release_orphan(&fixture, &id, RESERVATION_OPEN_EXIT_CODE, "open");
        assert_eq!(
            open["payload"]["data"]["pending_paths"],
            json!(["branch.rs"]),
            "{open}"
        );
        assert!(
            open["payload"]["alerts"]
                .as_array()
                .expect("alerts")
                .iter()
                .all(|alert| alert["kind"] != "target_uncovered"),
            "{open}"
        );
    }

    #[test]
    fn a_removed_checkout_keeps_its_registration_in_the_cover_alert() {
        let fixture = Repository::new();
        let id = land_stale_checkpoint(&fixture);
        GIT.run_without_hooks(&fixture.outsider, ["switch", "--quiet", "integration"]);
        fs::remove_dir_all(&fixture.outsider).expect("remove the registered checkout");
        let observed = assert_board_stage(&fixture, &id, "outstanding");
        assert_waiting_for_cover(&observed, &id);
        let detail = observed["presentation"].to_string();
        assert!(
            detail.contains(fixture.outsider.to_str().expect("registered path")),
            "{detail}"
        );
        assert!(
            detail.contains("repair or prune the registration"),
            "{detail}"
        );
        assert!(!detail.contains("must register a worktree"), "{detail}");
    }

    fn claim_on_integration(lane: &Path, run: &str, file: &str) -> String {
        claim_integration_scope(lane, run, &format!("file:{file}"))
    }

    fn claim_integration_scope(lane: &Path, run: &str, scope: &str) -> String {
        claim_target_scope(lane, run, scope, "integration")
    }

    fn claim_target_scope(lane: &Path, run: &str, scope: &str, target: &str) -> String {
        let claimed = berth(
            lane,
            &["claim", scope, "--target", target, "--run", run, "--json"],
            run,
        );
        succeed(&claimed);
        json(&claimed)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("reservation")
            .to_owned()
    }

    fn land_other_lane(fixture: &Repository) -> String {
        GIT.run_without_hooks(
            &fixture.outsider,
            ["merge", "--quiet", "--ff-only", "holder"],
        );
        let other = claim_on_integration(&fixture.outsider, SECOND_RUN, "other.rs");
        save_cover_files(&fixture.outsider, &["other.rs"]);
        GIT.run_without_hooks(fixture.trunk(), ["branch", "-f", "integration", "outsider"]);
        other
    }

    #[test]
    fn resolve_abandon_keeps_the_other_reservation_in_the_cover_alert() {
        let fixture = Repository::new();
        let id = land_stale_checkpoint(&fixture);
        let other = land_other_lane(&fixture);
        let resolved = berth(
            fixture.trunk(),
            &[
                "resolve",
                &id,
                "--abandon",
                "--why",
                "discarded work",
                "--json",
            ],
            THIRD_RUN,
        );
        succeed(&resolved);
        let answer = json(&resolved);
        let alert = answer["payload"]["alerts"]
            .as_array()
            .expect("alerts")
            .iter()
            .find(|alert| alert["kind"] == "target_uncovered")
            .expect("shared alert");
        assert_eq!(alert["data"]["waiting_reservations"], json!([other]));
    }

    #[test]
    fn a_cover_checkout_behind_the_upstream_needs_an_update() {
        let fixture = Repository::new();
        let root = fixture.trunk();
        let id = stale_integration_checkpoint(&fixture, "file:branch.rs", &["branch.rs"]);
        GIT.run_without_hooks(root, ["branch", "--set-upstream-to=holder", "integration"]);
        GIT.run_without_hooks(&fixture.outsider, ["switch", "--quiet", "integration"]);
        let observed = assert_board_stage(&fixture, &id, "outstanding");
        assert_waiting_for_cover(&observed, &id);
        let tip = head_of(&fixture.holder);
        let checkout = fixture.outsider.to_str().expect("checkout path");
        let release = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        let answer = assert_release_answer(&release, RESERVATION_UNJUDGED_EXIT_CODE, "open");
        for message in [
            observed["presentation"].to_string(),
            answer["message"].to_string(),
        ] {
            assert!(message.contains(checkout), "{message}");
            assert!(message.contains(&tip), "{message}");
            assert!(
                message.contains("checkout owner must preserve local commits"),
                "{message}"
            );
            assert!(message.contains("publish"), "{message}");
            assert!(message.contains("update"), "{message}");
            assert!(!message.contains("must register a worktree"), "{message}");
        }
        GIT.run_without_hooks(
            &fixture.outsider,
            ["merge", "--quiet", "--ff-only", "holder"],
        );
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn an_unreadable_trunk_explains_the_wait_for_cover() {
        let fixture = Repository::new();
        let id = land_stale_checkpoint(&fixture);
        let other = land_other_lane(&fixture);
        remove_trunk(&fixture);
        let observed = assert_board_stage(&fixture, &id, "outstanding");
        assert_waiting_for_cover(&observed, &id);
        assert_waiting_for_cover(&observed, &other);
        let groups = observed["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .expect("alerts")
            .iter()
            .filter(|entry| entry["kind"] == "target_uncovered")
            .map(|entry| &entry["waiting_reservations"])
            .collect::<Vec<_>>();
        assert_eq!(groups.len(), 2, "{observed}");
        assert!(
            groups.iter().any(|group| group
                .as_array()
                .is_some_and(|ids| matches!(ids.as_slice(), [only] if only == &id))),
            "{observed}"
        );
        assert!(
            groups.iter().any(|ids| ids
                .as_array()
                .is_some_and(|ids| matches!(ids.as_slice(), [only] if only == &other))),
            "{observed}"
        );
        let text = observed["presentation"].to_string();
        assert!(text.contains("Cannot read the trunk main"), "{text}");
        assert!(text.contains("cargo-berth board"), "{text}");
    }

    #[test]
    fn a_partial_merge_into_main_keeps_the_stale_checkpoint() {
        let fixture = Repository::new();
        let id = stale_integration_checkpoint(&fixture, "tree:src", &["src/a.rs", "src/b.rs"]);
        assert_partial_merge(&fixture, &id, "src/a.rs", "src/b.rs");
    }

    #[test]
    fn a_stale_checkpoint_waits_for_its_accepted_file_on_main() {
        let fixture = Repository::new();
        claim(&fixture.outsider, "file:other.rs", SECOND_RUN);
        let id =
            stale_integration_checkpoint(&fixture, "file:branch.rs", &["branch.rs", "other.rs"]);
        assert_partial_merge(&fixture, &id, "branch.rs", "other.rs");
    }

    fn assert_partial_merge(fixture: &Repository, id: &str, first: &str, last: &str) {
        move_integration_to_holder(fixture);
        save_cover_files(fixture.trunk(), &[first]);
        assert_waiting_for_cover(&assert_board_stage(fixture, id, "outstanding"), id);
        save_cover_files(fixture.trunk(), &[last]);
        assert_board_stage(fixture, id, "released");
    }

    #[test]
    fn the_stale_notice_names_main_after_target_deletion() {
        let fixture = Repository::with_trunk_requester();
        GIT.run_without_hooks(fixture.trunk(), ["branch", "integration"]);
        let id = claim_integration_scope(&fixture.holder, FIRST_RUN, "file:c.rs");
        save_cover_files(&fixture.holder, &["b.rs"]);
        GIT.run_without_hooks(fixture.trunk(), ["branch", "-D", "integration"]);
        age_claims(fixture.trunk());
        let held = assert_board_stage(&fixture, &id, "active");
        assert_message_names(&held, &["refs/heads/main lacks, for example in b.rs"]);
    }

    #[test]
    fn main_judges_a_stale_checkpoint_after_target_deletion() {
        let fixture = Repository::new();
        let id = stale_integration_checkpoint(&fixture, "file:branch.rs", &["branch.rs"]);
        GIT.run_without_hooks(fixture.trunk(), ["branch", "-D", "integration"]);
        assert_board_stage(&fixture, &id, "outstanding");
        GIT.run_without_hooks(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn retarget_to_main_ends_a_stale_checkpoint_when_main_has_the_work() {
        let fixture = Repository::new();
        let id = land_stale_checkpoint(&fixture);
        assert_board_stage(&fixture, &id, "outstanding");
        let retarget = berth(
            &fixture.holder,
            &["retarget", &id, "--target", "main", "--json"],
            FIRST_RUN,
        );
        succeed(&retarget);
        let answer = json(&retarget);
        assert!(
            answer["payload"]["alerts"]
                .as_array()
                .expect("alerts")
                .iter()
                .all(|alert| alert["kind"] != "target_uncovered"
                    && alert["kind"] != "target_missing"),
            "{answer}"
        );
        GIT.run_without_hooks(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn a_stale_checkpoint_waits_until_the_first_board_with_a_cover() {
        let fixture = Repository::new();
        let id = land_stale_checkpoint(&fixture);
        assert_board_stage(&fixture, &id, "outstanding");

        GIT.run(&fixture.outsider, ["switch", "--quiet", "integration"]);
        assert_board_stage(&fixture, &id, "released");
    }

    #[test]
    fn a_stale_checkpoint_waits_for_main_without_a_cover_even_after_a_holder_reset() {
        for reset in [false, true] {
            let fixture = Repository::new();
            let id = land_stale_checkpoint(&fixture);
            if reset {
                reset_claim_branch(&fixture.holder);
            }
            assert_board_stage(&fixture, &id, "outstanding");
            GIT.run(
                fixture.trunk(),
                ["merge", "--quiet", "--ff-only", "integration"],
            );
            assert_board_stage(&fixture, &id, "released");
        }
    }

    #[test]
    fn a_renamed_target_uses_main_for_the_stale_checkpoint() {
        let fixture = Repository::new();
        let id = land_stale_checkpoint(&fixture);
        let trunk = fixture.trunk();
        GIT.run(trunk, ["branch", "-m", "integration", "renamed"]);
        assert_board_stage(&fixture, &id, "outstanding");
        GIT.run(trunk, ["merge", "--quiet", "--ff-only", "renamed"]);
        assert_board_stage(&fixture, &id, "released");
    }

    /// The revert leaves no change in the scopes. The checkpoint still gives the successor
    /// a commit to compare until the release cancels the order.
    #[test]
    fn a_stale_release_on_an_uncovered_target_is_followed_by_no_successor_comparison() {
        let fixture = Repository::new();
        let trunk = fixture.trunk();
        let id = save_checkpoint(&fixture);
        age_on_uncovered_target(&fixture, &id);
        let successor = claim_after(
            &fixture.outsider,
            "file:branch.rs",
            SECOND_RUN,
            &id,
            "the saved work lands first",
        );
        GIT.run(&fixture.holder, ["revert", "--no-edit", "HEAD"]);
        move_integration_to_holder(&fixture);
        assert_board_stage(&fixture, &id, "released");
        // The board shows the successor only in a section for reservations that no order holds.
        assert_board_stage(&fixture, &successor, "active");

        let journal = fixtures::read_journal(trunk);
        let release = journal
            .iter()
            .position(|event| event["op"] == "release" && event["reservation_id"] == id.as_str())
            .expect("the pass should release the reservation");
        assert_eq!(
            journal[release]["disposition"]["kind"], "unchanged_scopes",
            "{}",
            journal[release]
        );
        let comparisons = journal[release..]
            .iter()
            .filter(|event| event["predecessor_reservation_id"] == id.as_str())
            .collect::<Vec<_>>();
        assert!(comparisons.is_empty(), "{comparisons:?}");
    }

    /// The target changed the landed line again, so only its history proves the landing. The file
    /// without a reservation prevents the usual end of landed work.
    #[test]
    fn a_stale_checkpoint_ends_when_the_target_changed_its_landed_file() {
        let merge: fn(&Repository, &str) = |fixture, saved| {
            GIT.run(
                fixture.trunk(),
                ["merge", "--quiet", "--ff-only", saved.trim()],
            );
        };
        std::thread::scope(|scope| {
            for land in [merge, squash_into_trunk] {
                scope.spawn(move || {
                    let fixture = Repository::with_trunk_requester();
                    let id = save_checkpoint(&fixture);
                    write(&fixture.holder, "undeclared.rs", "undeclared work\n");
                    land(
                        &fixture,
                        &GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]),
                    );
                    commit(fixture.trunk(), "branch.rs", "later work of the target\n");
                    delete_claim_branch(&fixture.holder);
                    age_claims(fixture.trunk());
                    assert_board_stage(&fixture, &id, "released");
                });
            }
        });
    }

    /// The released commits did not change `src/b.rs`, so its later change on the target does not
    /// keep the reservation of the folder.
    #[test]
    fn a_stale_checkpoint_ends_when_the_target_changed_another_file_of_its_folder() {
        let fixture = Repository::with_trunk_requester();
        let id = save_checkpoint_of(&fixture, "tree:src", &["src/a.rs"]);
        write(&fixture.holder, "undeclared.rs", "undeclared work\n");
        squash_into_trunk(
            &fixture,
            &GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]),
        );
        commit(fixture.trunk(), "src/b.rs", "work of the target\n");
        delete_claim_branch(&fixture.holder);
        age_claims(fixture.trunk());
        assert_board_stage(&fixture, &id, "released");
    }

    /// The target has the reserved file, but not the file that the checkpoint accepted. Another
    /// worktree holds that file, so the release does not add it to the reservation.
    #[test]
    fn a_stale_checkpoint_stays_until_the_target_has_its_accepted_file() {
        let fixture = Repository::new();
        claim(&fixture.outsider, "file:other.rs", SECOND_RUN);
        let id = save_checkpoint_of(&fixture, "file:branch.rs", &["branch.rs", "other.rs"]);
        commit(fixture.trunk(), "branch.rs", "saved work\n");
        delete_claim_branch(&fixture.holder);
        age_claims(fixture.trunk());
        assert_board_stage(&fixture, &id, "outstanding");

        commit(fixture.trunk(), "other.rs", "saved work\n");
        assert_board_stage(&fixture, &id, "released");
    }

    /// The answer names the accepted file and the command that frees it.
    #[test]
    fn a_refusal_names_the_release_that_frees_an_accepted_file() {
        let fixture = Repository::new();
        claim(&fixture.outsider, "file:other.rs", SECOND_RUN);
        let id = save_checkpoint_of(&fixture, "file:branch.rs", &["branch.rs", "other.rs"]);

        let refused = berth(
            fixture.trunk(),
            &["check", "file:other.rs", "--json"],
            THIRD_RUN,
        );
        assert!(!refused.status.success());
        assert_message_names(
            &json(&refused),
            &[
                &format!(
                    "Reservation {id} did not reserve these files, but its saved commits changed them: other.rs."
                ),
                &format!("run `cargo-berth release {id}` to free them."),
            ],
        );
    }

    /// The later commit has no landing, and no branch names it after the end. Its ref stays until
    /// the target has the work.
    #[test]
    fn a_later_commit_keeps_a_ref_until_the_target_has_its_work() {
        std::thread::scope(|scope| {
            for leave_later_commit in [delete_claim_branch, reset_claim_branch] {
                scope.spawn(move || {
                    let fixture = Repository::with_trunk_requester();
                    let (id, [later]) = record_unlanded_commits(&fixture, ["later work\n"]);
                    leave_later_commit(&fixture.holder);
                    let ended = assert_board_stage(&fixture, &id, "released");
                    assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([later.clone()]));
                    assert_message_names(
                        &ended,
                        &[
                            &format!(
                                "Reservation {id} ended, but main has no proof of commit {later}."
                            ),
                            &format!("run `git branch <name> {later}`"),
                            &format!("run `git update-ref -d {}/{later}`", kept_work_ref(&id)),
                        ],
                    );

                    commit(fixture.trunk(), "branch.rs", "later work\n");
                    board(fixture.trunk());
                    assert_eq!(kept_commits(&fixture, &id), BTreeSet::new());
                });
            }
        });
    }

    /// A reservation cannot hold a file name with a backslash. The commit still gets a ref, and the
    /// message comes after its branch goes. The board and the message name the file and the ref.
    #[test]
    fn a_later_commit_with_a_name_that_no_reservation_holds_keeps_a_ref() {
        let fixture = Repository::with_trunk_requester();
        let id = save_checkpoint(&fixture);
        let saved = head_of(&fixture.holder);
        let file = r"bad\name.rs";
        write(&fixture.holder, file, "later work\n");
        GIT.run(&fixture.holder, ["--literal-pathspecs", "add", file]);
        GIT.run(&fixture.holder, ["commit", "--quiet", "-m", "later work"]);
        let later = head_of(&fixture.holder);
        let observed = board(fixture.trunk());
        assert!(kept_commits(&fixture, &id).contains(&later));
        let recorded_ref = format!("refs/cargo-berth/heads/{id}/{later}");
        assert!(
            observed["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("board should list alerts")
                .iter()
                .any(|alert| alert["kind"] == "merge_extent_unavailable"
                    && alert["reservation_id"] == id
                    && alert["failure"].as_str().is_some_and(
                        |failure| failure.contains(file) && failure.contains(&recorded_ref)
                    )),
            "{observed}"
        );

        squash_into_trunk(&fixture, &saved);
        delete_claim_branch(&fixture.holder);
        let ended = assert_board_stage(&fixture, &id, "released");
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([later.clone()]));
        assert_message_names(
            &ended,
            &[
                &format!("no proof of commit {later}"),
                r#""bad\\name.rs""#,
                &format!("{}/{later}", kept_work_ref(&id)),
            ],
        );
        // The commit gets no new proof for the same target.
        let record = proof_results(&fixture).expect("the pass should save its results");
        assert!(
            record.contains("Unproved") && !record.contains("Unavailable"),
            "{record}"
        );
    }

    /// No record names the new HEAD, because no reservation can hold its file. A lock stops its
    /// ref, but the board continues and names the lock. After the lock goes, the next board writes
    /// the ref.
    #[test]
    fn a_refused_ref_of_an_unrecorded_head_does_not_stop_the_board() {
        let fixture = Repository::with_trunk_requester();
        let id = save_checkpoint(&fixture);
        let file = r"bad\name.rs";
        write(&fixture.holder, file, "later work\n");
        GIT.run_without_hooks(&fixture.holder, ["--literal-pathspecs", "add", file]);
        GIT.run_without_hooks(&fixture.holder, ["commit", "--quiet", "-m", "later work"]);
        let later = head_of(&fixture.holder);
        let reference = format!("refs/cargo-berth/heads/{id}/{later}");
        let lock = fixtures::lock_reference(fixture.trunk(), &reference);

        let observed = board(fixture.trunk());
        assert_message_names(
            &observed,
            &[
                &format!("{reference}.lock"),
                &format!("Reservation {id} stays open"),
            ],
        );
        assert!(!kept_commits(&fixture, &id).contains(&later));

        fs::remove_file(lock).expect("fixture removes its own lock");
        board(fixture.trunk());
        assert!(kept_commits(&fixture, &id).contains(&later));
    }

    /// The answer has the same status and holder as for each other overlap. Its message names the
    /// command that gives the proof.
    #[test]
    fn a_claim_beside_a_saved_checkpoint_gives_no_proof() {
        let fixture = Repository::with_trunk_requester();
        let (id, _, refused) = claim_beside_a_replaced_commit(&fixture);

        assert_eq!(refused["status"], "blocked_by_overlap", "{refused}");
        assert_eq!(refused["exit_code"], 1, "{refused}");
        assert_eq!(refused["blocked_by"], serde_json::json!([id]), "{refused}");
        assert_message_names(
            &refused,
            &[&format!(
                "The proof of reservation {id} waits. When the integration target has its work, run `cargo-berth release {id}`."
            )],
        );
    }

    /// The requester runs the command that the refused claim named. The holder left its branch
    /// before, because a file in its checkout that the target does not have keeps the reservation
    /// open.
    #[test]
    fn a_release_after_a_refused_claim_gives_the_proof_and_ends_the_reservation() {
        let fixture = Repository::with_trunk_requester();
        let (id, replaced, _) = claim_beside_a_replaced_commit(&fixture);
        let unlanded = head_of(&fixture.holder);
        squash_into_trunk(&fixture, &replaced);
        delete_claim_branch(&fixture.holder);

        let release = berth(fixture.trunk(), &["release", &id, "--json"], THIRD_RUN);
        assert_release_answer(&release, 0, "ended_now");
        // The target has the replaced commit, but not the last commit.
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([unlanded]));
    }

    /// Save a checkpoint, record one later commit, and replace it with a commit of another file.
    /// Then claim the reserved file from `main`. The claim keeps the ref of the replaced commit and
    /// records no result of a proof. Return the reservation, the replaced commit and the answer.
    fn claim_beside_a_replaced_commit(fixture: &Repository) -> (String, String, Value) {
        let claim_saved_file = || {
            let output = berth(
                fixture.trunk(),
                &["claim", "file:branch.rs", "--run", THIRD_RUN, "--json"],
                THIRD_RUN,
            );
            json(&output)
        };
        let id = save_checkpoint(fixture);
        let saved = head_of(&fixture.holder);
        commit(&fixture.holder, "later.rs", "later work\n");
        let replaced = head_of(&fixture.holder);
        claim_saved_file();
        GIT.run(&fixture.holder, ["reset", "--quiet", "--hard", &saved]);
        commit(&fixture.holder, "other.rs", "other work\n");
        let before = proof_results(fixture);

        let refused = claim_saved_file();
        assert!(kept_commits(fixture, &id).contains(&replaced), "{refused}");
        assert_eq!(proof_results(fixture), before, "{refused}");
        (id, replaced, refused)
    }

    /// Git gives no answer about the branches after the proof. The record keeps the proof, and the
    /// next board gives the message.
    #[test]
    fn a_failed_read_of_the_branches_keeps_the_results_of_the_proofs() {
        let fixture = Repository::with_trunk_requester();
        let (id, [later]) = record_unlanded_commits(&fixture, ["later work\n"]);
        delete_claim_branch(&fixture.holder);
        let failed = berth_with_git_fixture(
            fixture.trunk(),
            &["board", "--json"],
            "*' --ignore-missing '*' --not --branches'*",
            "exit 128",
        );
        succeed(&failed);
        let record = proof_results(&fixture).expect("the pass should save its results");
        assert!(record.contains(&later), "{record}");

        let told = assert_board_stage(&fixture, &id, "released");
        assert_message_names(&told, &[&format!("no proof of commit {later}")]);
    }

    /// Read the file with the results of the proofs, if a pass saved it.
    fn proof_results(fixture: &Repository) -> Option<String> {
        fs::read_to_string(fixture.trunk().join(".git/cargo-berth/kept-work.json")).ok()
    }

    /// A person changed the ref of a kept tip. The landing of that tip proves nothing about the
    /// new value, so the ref and the branch stay. The ref of another landed tip goes in the same
    /// pass.
    #[test]
    fn a_landing_keeps_a_kept_ref_that_a_person_changed() {
        std::thread::scope(|scope| {
            for change in [KeptRefChange::OtherCommit, KeptRefChange::SymbolicRef] {
                scope.spawn(move || assert_landing_keeps_the_changed_ref(change));
            }
        });
    }

    /// How a person changed `kept-work/<id>`. After each change, the ref gives the last commit of
    /// `holder`.
    #[derive(Clone, Copy, Debug)]
    enum KeptRefChange {
        OtherCommit,
        SymbolicRef,
    }

    #[track_caller]
    fn assert_landing_keeps_the_changed_ref(change: KeptRefChange) {
        let fixture = Repository::with_trunk_requester();
        let [changed, unchanged] = ["first.rs", "second.rs"].map(|file| {
            let id = save_checkpoint_of(&fixture, &format!("file:{file}"), &[file]);
            succeed(&keep_work(&fixture, &id));
            kept_work_ref(&id)
        });
        let landed = head_of(&fixture.holder);
        commit(&fixture.holder, "own.rs", "work of a person\n");
        let own = head_of(&fixture.holder);
        match change {
            KeptRefChange::OtherCommit => {
                GIT.run(fixture.trunk(), ["update-ref", &changed, &own]);
            },
            KeptRefChange::SymbolicRef => {
                GIT.run(
                    fixture.trunk(),
                    ["symbolic-ref", &changed, "refs/heads/holder"],
                );
            },
        }
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", &landed]);
        board(fixture.trunk());

        let held = |reference: &str| ref_commit(&fixture, reference);
        assert_eq!(held(&changed), own, "{change:?}");
        assert_eq!(held("refs/heads/holder"), own, "{change:?}");
        assert_eq!(held(&unchanged), "", "{change:?}");
    }

    /// The commit of `reference`, or no text when the ref does not exist.
    fn ref_commit(fixture: &Repository, reference: &str) -> String {
        GIT.stdout(
            fixture.trunk(),
            ["for-each-ref", "--format=%(objectname)", reference],
        )
    }

    /// The target has the commit that the symbolic ref gives, so the ref can go. The branch that it
    /// names stays.
    #[test]
    fn a_landing_keeps_the_branch_that_a_kept_ref_names() {
        let fixture = Repository::with_trunk_requester();
        let id = save_checkpoint_of(&fixture, "file:first.rs", &["first.rs"]);
        succeed(&keep_work(&fixture, &id));
        let kept = kept_work_ref(&id);
        let landed = head_of(&fixture.holder);
        GIT.run(
            fixture.trunk(),
            ["symbolic-ref", &kept, "refs/heads/holder"],
        );
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", &landed]);
        board(fixture.trunk());

        assert_eq!(ref_commit(&fixture, "refs/heads/holder"), landed);
    }

    /// The second reservation starts on the commit of the first one and removes a part of it. The
    /// target gets only the result, so it never had that part.
    #[test]
    fn a_part_that_another_reservation_removed_keeps_a_ref() {
        let fixture = Repository::with_trunk_requester();
        let first = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "first work\nsaved work\n");
        succeed(&berth(
            &fixture.holder,
            &[
                "release",
                &first,
                "--abandon",
                "--why",
                "another reservation continues",
                "--json",
            ],
            FIRST_RUN,
        ));
        let second = save_checkpoint(&fixture);
        let tip = head_of(&fixture.holder);
        squash_into_trunk(&fixture, &tip);
        delete_claim_branch(&fixture.holder);

        assert_end_keeps_commit(&fixture, &second, &tip);
    }

    #[derive(Clone, Copy)]
    enum FileMoveHistory {
        LaterEdit,
        InterveningCommit,
        HolderMergedMain,
        CompleteBeforeMove,
        /// Main has all the work. The proof does not follow the move, so the ref stays. This is
        /// safe.
        EditAfterCompleteMove,
        HolderDeletedFirstFile,
    }

    #[test]
    fn a_ref_stays_after_a_move_on_main_and_a_later_edit() {
        assert_ref_after_file_move(FileMoveHistory::LaterEdit);
    }

    #[test]
    fn a_ref_stays_after_a_move_on_main_with_an_intervening_commit() {
        assert_ref_after_file_move(FileMoveHistory::InterveningCommit);
    }

    #[test]
    fn a_ref_stays_if_the_holder_merged_main_before_the_move() {
        assert_ref_after_file_move(FileMoveHistory::HolderMergedMain);
    }

    #[test]
    fn no_ref_stays_if_main_has_all_the_work_before_the_move() {
        assert_ref_after_file_move(FileMoveHistory::CompleteBeforeMove);
    }

    #[test]
    fn a_ref_stays_if_main_has_all_the_work_then_moves_a_file_and_edits_the_other() {
        assert_ref_after_file_move(FileMoveHistory::EditAfterCompleteMove);
    }

    #[test]
    fn a_ref_stays_if_the_holder_deleted_the_file_that_main_moved() {
        assert_ref_after_file_move(FileMoveHistory::HolderDeletedFirstFile);
    }

    #[derive(Clone, Copy)]
    enum HolderChange {
        Edit,
        Delete,
        EditAndMergeMain,
    }

    /// Only two.txt belongs to the reservation. The holder also edits or deletes one.txt, and
    /// that change needs its own proof. Return the reservation ID, checkpoint and holder tip.
    fn record_file_move_checkpoint(
        fixture: &Repository,
        change: HolderChange,
    ) -> (String, String, String) {
        let main = fixture.trunk();
        let holder = &fixture.holder;
        commit(main, FIRST_FILE, "first\nunchanged text in one.txt\n");
        reset_claim_branch(holder);

        let id = claim(holder, &format!("file:{SECOND_FILE}"), FIRST_RUN);
        commit(
            holder,
            SECOND_FILE,
            &SECOND_FILE_BASE.replace("last", "last part"),
        );
        let saved = head_of(holder);
        fixtures::assert_reservation_open(&berth(holder, &["release", &id, "--json"], FIRST_RUN));

        // Replace the checkpoint on the branch with one commit that changes both files.
        match change {
            HolderChange::Delete => {
                fs::remove_file(holder.join(FIRST_FILE)).expect("delete one.txt");
            },
            HolderChange::Edit | HolderChange::EditAndMergeMain => {
                write(
                    holder,
                    FIRST_FILE,
                    "first edit\nunchanged text in one.txt\n",
                );
            },
        }
        GIT.run(
            holder,
            ["commit", "--quiet", "--amend", "--no-edit", FIRST_FILE],
        );
        if matches!(change, HolderChange::EditAndMergeMain) {
            commit(
                main,
                SECOND_FILE,
                &SECOND_FILE_BASE.replace("side", "side main"),
            );
            GIT.run(holder, ["merge", "--quiet", "--no-edit", "main"]);
        }
        let tip = head_of(holder);
        board(main);
        assert!(
            kept_commits(fixture, &id).contains(&tip),
            "missing ref for {tip}"
        );
        (id, saved, tip)
    }

    #[test]
    fn a_move_over_a_second_file_on_main_keeps_a_ref() {
        let fixture = Repository::with_trunk_requester();
        let main = fixture.trunk();
        // Git can detect a move to two.txt only if the base lacks that path.
        let (id, saved, tip) = record_file_move_checkpoint(&fixture, HolderChange::Edit);
        GIT.run(main, ["merge", "--quiet", "--ff-only", &saved]);
        GIT.run(main, ["mv", "-f", FIRST_FILE, SECOND_FILE]);
        commit(main, SECOND_FILE, "main edit\nunchanged text in one.txt\n");
        delete_claim_branch(&fixture.holder);
        assert_end_keeps_commit(&fixture, &id, &tip);
    }

    fn assert_ref_after_file_move(history: FileMoveHistory) {
        let fixture = Repository::with_trunk_requester();
        let main = fixture.trunk();
        write(main, SECOND_FILE, SECOND_FILE_BASE);
        GIT.run(main, ["add", SECOND_FILE]);
        let move_file = || {
            fs::create_dir(main.join("elsewhere")).expect("create the destination");
            GIT.run(main, ["mv", FIRST_FILE, "elsewhere/one.txt"]);
            GIT.run(main, ["commit", "--quiet", "-m", "move one.txt"]);
        };
        let move_then_land_checkpoint = |change| {
            let (id, saved, tip) = record_file_move_checkpoint(&fixture, change);
            move_file();
            squash_into_trunk(&fixture, &saved);
            (id, tip)
        };
        let land_both_then_move = || {
            let (id, _, tip) = record_file_move_checkpoint(&fixture, HolderChange::Edit);
            squash_into_trunk(&fixture, &tip);
            move_file();
            (id, tip)
        };
        let second_file = || fs::read_to_string(main.join(SECOND_FILE)).expect("read two.txt");
        let (id, tip) = match history {
            FileMoveHistory::LaterEdit => move_then_land_checkpoint(HolderChange::Edit),
            FileMoveHistory::HolderDeletedFirstFile => {
                move_then_land_checkpoint(HolderChange::Delete)
            },
            FileMoveHistory::HolderMergedMain => {
                move_then_land_checkpoint(HolderChange::EditAndMergeMain)
            },
            FileMoveHistory::InterveningCommit => {
                let (id, tip) = move_then_land_checkpoint(HolderChange::Edit);
                commit(main, SECOND_FILE, &second_file().replace("old", "old main"));
                (id, tip)
            },
            FileMoveHistory::EditAfterCompleteMove => land_both_then_move(),
            FileMoveHistory::CompleteBeforeMove => {
                let (id, _) = land_both_then_move();
                delete_claim_branch(&fixture.holder);
                assert_board_stage(&fixture, &id, "released");
                assert_eq!(kept_commits(&fixture, &id), BTreeSet::new());
                return;
            },
        };
        commit(
            main,
            SECOND_FILE,
            &second_file().replace("last part", "later edit"),
        );
        delete_claim_branch(&fixture.holder);
        assert_end_keeps_commit(&fixture, &id, &tip);
    }

    #[test]
    fn a_new_file_in_a_folder_that_main_moved_keeps_a_ref() {
        let fixture = Repository::with_trunk_requester();
        let main = fixture.trunk();
        write(main, "held/dir/a.txt", "a\n");
        write(main, "held/dir/b.txt", "b\n");
        GIT.run(main, ["add", "held/dir"]);
        commit(main, "held/dir/c.txt", "c\n");
        reset_claim_branch(&fixture.holder);
        let id = save_checkpoint(&fixture);
        let saved = head_of(&fixture.holder);
        commit(&fixture.holder, "held/dir/new.txt", "only copy\n");
        let tip = head_of(&fixture.holder);
        board(main);

        GIT.run(main, ["mv", "held/dir", "moved"]);
        GIT.run(main, ["commit", "--quiet", "-m", "move the folder"]);
        squash_into_trunk(&fixture, &saved);
        delete_claim_branch(&fixture.holder);
        assert_end_keeps_commit(&fixture, &id, &tip);
    }

    /// The first line was only a draft, and a later commit of the same reservation removed it. The
    /// target never had that line.
    #[test]
    fn a_part_that_its_own_reservation_removed_keeps_a_ref() {
        let fixture = Repository::with_trunk_requester();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "first work\nsaved work\n");
        commit(&fixture.holder, "branch.rs", "saved work\n");
        let saved = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        assert_release_answer(&saved, RESERVATION_OPEN_EXIT_CODE, "open");
        let tip = head_of(&fixture.holder);
        squash_into_trunk(&fixture, &tip);
        delete_claim_branch(&fixture.holder);

        assert_end_keeps_commit(&fixture, &id, &tip);
    }

    /// The journal has no record of the commit that had the line.
    #[test]
    fn a_line_that_was_undone_before_the_claim_keeps_a_ref() {
        let (fixture, id, tip) = Repository::with_saved_checkpoint(UNDONE_LINE_BEFORE_CLAIM);

        assert_end_keeps_commit(&fixture, &id, &tip);
    }

    /// The reservation ends, and only `commit` keeps a ref.
    #[track_caller]
    fn assert_end_keeps_commit(fixture: &Repository, id: &str, commit: &str) {
        assert_board_stage(fixture, id, "released");
        assert_eq!(
            kept_commits(fixture, id),
            BTreeSet::from([commit.to_owned()])
        );
    }

    #[test]
    fn each_lost_commit_keeps_a_ref_and_one_message_names_them_all() {
        let fixture = Repository::with_trunk_requester();
        let (id, [first, second]) =
            record_unlanded_commits(&fixture, ["later work\n", "other later work\n"]);
        delete_claim_branch(&fixture.holder);
        let ended = assert_board_stage(&fixture, &id, "released");
        assert_eq!(
            kept_commits(&fixture, &id),
            BTreeSet::from([first.clone(), second.clone()])
        );
        assert_message_names(&ended, &[&first, &second]);
    }

    fn land_checkpoint_before_later_work(fixture: &Repository) -> (String, String) {
        let id = save_checkpoint(fixture);
        let saved = head_of(&fixture.holder);
        commit(&fixture.holder, "later.rs", "later work\n");
        let later = head_of(&fixture.holder);
        board(fixture.trunk());
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", &saved]);
        (id, later)
    }

    /// A branch has the kept commit at the end, so the owner gets no message. The message comes
    /// one time after the branch goes.
    #[test]
    fn a_kept_commit_gives_one_message_after_its_last_branch_goes() {
        let fixture = Repository::with_trunk_requester();
        let (id, later) = land_checkpoint_before_later_work(&fixture);
        let names_later_commit = |response: &Value| {
            response["message"]
                .as_str()
                .expect("message")
                .contains(&format!("no proof of commit {later}"))
        };

        let ended = assert_board_stage(&fixture, &id, "released");
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([later.clone()]));
        assert!(!names_later_commit(&ended), "{ended}");

        delete_claim_branch(&fixture.holder);
        let told = board(fixture.trunk());
        assert!(names_later_commit(&told), "{told}");
        let repeated = board(fixture.trunk());
        assert!(!names_later_commit(&repeated), "{repeated}");
    }

    /// `drift` is the pass of the post-commit hook. It gives no proof, so it removes the old ref
    /// only when the new commit is a child of the old one.
    #[test]
    fn a_hook_keeps_the_commit_that_an_amend_replaced() {
        let fixture = Repository::with_trunk_requester();
        let holder = &fixture.holder;
        let id = claim(holder, "file:branch.rs", FIRST_RUN);
        let drift = || {
            berth(
                holder,
                &["drift", "--reservation", &id, "--json"],
                FIRST_RUN,
            )
        };
        commit(holder, "branch.rs", "first work\n");
        let replaced = head_of(holder);
        drift();
        assert_eq!(
            kept_commits(&fixture, &id),
            BTreeSet::from([replaced.clone()])
        );

        write(holder, "branch.rs", "amended work\n");
        GIT.run(
            holder,
            ["commit", "--quiet", "--all", "--amend", "--no-edit"],
        );
        let amended = head_of(holder);
        drift();
        assert_eq!(
            kept_commits(&fixture, &id),
            BTreeSet::from([replaced.clone(), amended.clone()])
        );

        squash_into_trunk(&fixture, &amended);
        delete_claim_branch(holder);
        assert_board_stage(&fixture, &id, "released");
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([replaced]));
    }

    /// The protected commit starts from a commit that no reservation holds. The target has only the
    /// reserved file.
    #[test]
    fn the_end_keeps_a_commit_from_before_the_claim() {
        let fixture = Repository::with_trunk_requester();
        commit(&fixture.holder, "earlier.rs", "earlier work\n");
        let id = save_checkpoint(&fixture);
        let saved = head_of(&fixture.holder);
        commit(fixture.trunk(), "branch.rs", "saved work\n");
        delete_claim_branch(&fixture.holder);
        assert_board_stage(&fixture, &id, "released");
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([saved.clone()]));

        collect_garbage(&fixture);
        GIT.run(fixture.trunk(), ["show", "--quiet", &format!("{saved}^")]);
    }

    /// An earlier version kept only the tip of `--keep-work`, which is `main` here. Only
    /// `reservations/<id>` then holds the protected commit, and that ref goes with the last
    /// dependent reservation.
    #[test]
    fn the_end_of_a_dependent_keeps_a_commit_that_an_earlier_version_left() {
        let fixture = Repository::new();
        commit(&fixture.holder, "earlier.rs", "earlier work\n");
        let id = save_checkpoint(&fixture);
        let saved = head_of(&fixture.holder);
        let dependent = claim_after(
            &fixture.outsider,
            "file:branch.rs",
            THIRD_RUN,
            &id,
            "the dependent continues the work",
        );
        delete_claim_branch(&fixture.holder);
        succeed(&keep_work(&fixture, &id));
        restore_state_of_an_earlier_version(&fixture, &id);
        let retention_ref = format!("{}{id}", super::RETENTION_REF_PREFIX);
        let retained = || {
            GIT.stdout(
                fixture.trunk(),
                ["for-each-ref", "--format=%(objectname)", &retention_ref],
            )
        };
        assert_eq!(retained().trim(), saved);

        succeed(&berth(
            &fixture.outsider,
            &[
                "release",
                &dependent,
                "--abandon",
                "--why",
                "not needed",
                "--json",
            ],
            THIRD_RUN,
        ));
        assert_eq!(retained(), "");
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([saved]));
    }

    /// Remove each kept ref of the ended reservation and the files that an earlier version did not
    /// write.
    fn restore_state_of_an_earlier_version(fixture: &Repository, id: &str) {
        let references = GIT.stdout(
            fixture.trunk(),
            [
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/cargo-berth/heads/{id}"),
                &kept_work_ref(id),
            ],
        );
        for reference in references.lines() {
            GIT.run(fixture.trunk(), ["update-ref", "-d", reference]);
        }
        for file in ["earlier-ends-checked", "kept-work.json"] {
            let path = fixture.trunk().join(".git/cargo-berth").join(file);
            if path.exists() {
                fs::remove_file(path).expect("file of this version should be removed");
            }
        }
    }

    /// The kept tip is `main`, so it does not reach the protected commit.
    #[test]
    fn keep_work_keeps_the_protected_commit_without_its_branch() {
        let fixture = Repository::with_trunk_requester();
        let id = save_checkpoint(&fixture);
        let saved = head_of(&fixture.holder);
        delete_claim_branch(&fixture.holder);
        succeed(&keep_work(&fixture, &id));
        let kept = board(fixture.trunk());
        assert!(kept_commits(&fixture, &id).contains(&saved));
        assert!(
            !kept["message"].as_str().expect("message").contains(&saved),
            "{kept}"
        );

        collect_garbage(&fixture);
        GIT.run(fixture.trunk(), ["show", "--quiet", &saved]);
    }

    /// Git cannot hold `kept-work/<id>` and a name below it. An older program can have the first
    /// name.
    #[test]
    fn a_kept_commit_stays_below_heads_when_its_name_is_in_use() {
        let fixture = Repository::with_trunk_requester();
        let (id, [later]) = record_unlanded_commits(&fixture, ["later work\n"]);
        GIT.run(fixture.trunk(), ["update-ref", &kept_work_ref(&id), "main"]);
        delete_claim_branch(&fixture.holder);
        let ended = assert_board_stage(&fixture, &id, "released");
        assert!(kept_commits(&fixture, &id).contains(&later));
        assert_message_names(
            &ended,
            &[&format!(
                "run `git update-ref -d refs/cargo-berth/heads/{id}/{later}`"
            )],
        );
    }

    /// The last commit has only the work that lands. The ref of that commit also keeps the commit
    /// before it, which had a file that the target never gets.
    #[test]
    fn a_removed_file_keeps_the_commit_that_had_it() {
        let fixture = Repository::with_trunk_requester();
        let id = save_checkpoint_of(&fixture, "tree:src", &["src/saved.rs"]);
        let saved = head_of(&fixture.holder);
        commit(
            &fixture.holder,
            "src/removed.rs",
            "work that did not land\n",
        );
        let removed = head_of(&fixture.holder);
        board(fixture.trunk());
        GIT.run(&fixture.holder, ["rm", "--quiet", "src/removed.rs"]);
        GIT.run(&fixture.holder, ["commit", "--quiet", "-m", "remove"]);
        let last = head_of(&fixture.holder);
        board(fixture.trunk());
        squash_into_trunk(&fixture, &saved);
        delete_claim_branch(&fixture.holder);
        assert_board_stage(&fixture, &id, "released");
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([last]));

        collect_garbage(&fixture);
        GIT.run(fixture.trunk(), ["show", "--quiet", &removed]);
    }

    /// Git refuses a new ref to a missing commit. One transaction moves the refs of all
    /// reservations, so the ref of the missing commit must stay at its place.
    #[test]
    fn a_ref_to_a_missing_commit_does_not_stop_the_end_of_another_reservation() {
        let fixture = Repository::with_trunk_requester();
        let (id, [later]) = record_unlanded_commits(&fixture, ["later work\n"]);
        let missing = "1".repeat(40);
        let reference =
            format!(".git/refs/cargo-berth/heads/01890000-0000-7000-8000-000000000000/{missing}");
        write(fixture.trunk(), &reference, &format!("{missing}\n"));
        delete_claim_branch(&fixture.holder);
        assert_board_stage(&fixture, &id, "released");
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([later]));
        assert!(fixture.trunk().join(&reference).exists());
    }

    /// An interrupted end can leave a name below `kept-work/<id>` before `--keep-work` needs that
    /// name.
    #[test]
    fn keep_work_moves_the_kept_commits_away_from_its_name() {
        let fixture = Repository::with_trunk_requester();
        let (id, [first, second]) =
            record_unlanded_commits(&fixture, ["later work\n", "other later work\n"]);
        GIT.run(
            fixture.trunk(),
            [
                "update-ref",
                &format!("{}/{first}", kept_work_ref(&id)),
                &first,
            ],
        );
        succeed(&keep_work(&fixture, &id));
        assert_eq!(
            GIT.stdout(fixture.trunk(), ["rev-parse", &kept_work_ref(&id)])
                .trim(),
            second
        );
        assert!(kept_commits(&fixture, &id).contains(&first));
    }

    /// The journal still names the kept tip after a person moved or dropped its ref. A pass that
    /// stopped at its limit can leave the refs of the earlier commits.
    #[test]
    fn a_kept_tip_without_its_ref_does_not_prove_the_earlier_commits() {
        let fixture = Repository::with_trunk_requester();
        let id = save_checkpoint(&fixture);
        let saved = head_of(&fixture.holder);
        let mut earlier = BTreeSet::from([saved.clone()]);
        commit(&fixture.holder, "branch.rs", "later work\n");
        earlier.insert(head_of(&fixture.holder));
        commit(&fixture.holder, "branch.rs", "kept work\n");
        succeed(&keep_work(&fixture, &id));
        for commit in &earlier {
            let reference = format!("refs/cargo-berth/heads/{id}/{commit}");
            GIT.run(fixture.trunk(), ["update-ref", &reference, commit]);
        }

        let reference = kept_work_ref(&id);
        for change in [
            ["update-ref", &reference, &saved],
            ["update-ref", "-d", &reference],
        ] {
            GIT.run(fixture.trunk(), change);
            board(fixture.trunk());
            assert_eq!(kept_commits(&fixture, &id), earlier, "{change:?}");
        }
    }

    /// The uncommitted file prevents the usual end, so the end after 24 hours applies.
    #[test]
    fn a_stale_end_in_a_shared_worktree_keeps_the_later_commit() {
        let (fixture, id, saved) = Repository::with_saved_checkpoint(SAVED_ON_CLAIM_BRANCH);
        claim(&fixture.holder, "file:second.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "later work\n");
        let later = head_of(&fixture.holder);
        board(fixture.trunk());
        write(&fixture.holder, "undeclared.rs", "undeclared work\n");
        squash_into_trunk(&fixture, &saved);
        commit(fixture.trunk(), "branch.rs", "later work of the target\n");
        delete_claim_branch(&fixture.holder);
        age_claims(fixture.trunk());
        let (observed, counts) = board_command_counts(&fixture, "retained");
        assert_eq!(counts.get(SCOPE_DIFF), None, "{counts:?}");
        #[cfg(debug_assertions)]
        assert!(matches!(scope_counts(&fixture), (1.., 0)));
        assert_eq!(snapshot(&observed, &id)["lifecycle"]["stage"], "released");
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([later]));
    }

    /// The checkpoint has the content of the phase start, so the target can never get its work. The
    /// commit from before the claim still has no proof.
    #[test]
    fn a_stale_checkpoint_without_a_net_change_ends_and_keeps_its_commit() {
        let fixture = Repository::with_trunk_requester();
        commit(&fixture.holder, "earlier.rs", "earlier work\n");
        let id = claim(&fixture.holder, "file:tracked.rs", FIRST_RUN);
        commit(&fixture.holder, "tracked.rs", "temporary change\n");
        commit(&fixture.holder, "tracked.rs", "base\n");
        let saved = head_of(&fixture.holder);
        commit(fixture.trunk(), "tracked.rs", "work of the target\n");
        let release = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        assert_release_answer(&release, RESERVATION_OPEN_EXIT_CODE, "open");
        delete_claim_branch(&fixture.holder);
        age_claims(fixture.trunk());
        assert_board_stage(&fixture, &id, "released");
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::from([saved]));
    }

    #[test]
    fn abandoned_work_keeps_no_ref() {
        let fixture = Repository::with_trunk_requester();
        let (id, _) = record_unlanded_commits(&fixture, ["later work\n"]);
        succeed(&berth(
            &fixture.holder,
            &["release", &id, "--abandon", "--why", "not needed", "--json"],
            FIRST_RUN,
        ));
        assert_eq!(kept_commits(&fixture, &id), BTreeSet::new());
    }

    fn head_of(root: &Path) -> String { GIT.stdout(root, ["rev-parse", "HEAD"]).trim().to_owned() }

    /// Save a checkpoint, then record one later commit on it for each of the `contents`. Only the
    /// checkpoint lands. Return the reservation and the later commits.
    fn record_unlanded_commits<const COUNT: usize>(
        fixture: &Repository,
        contents: [&str; COUNT],
    ) -> (String, [String; COUNT]) {
        let id = save_checkpoint(fixture);
        let saved = head_of(&fixture.holder);
        let later = contents.map(|text| {
            GIT.run(&fixture.holder, ["reset", "--quiet", "--hard", &saved]);
            commit(&fixture.holder, "branch.rs", text);
            board(fixture.trunk());
            head_of(&fixture.holder)
        });
        squash_into_trunk(fixture, &saved);
        (id, later)
    }

    /// The commits that the refs of a reservation hold, without its protected checkpoint.
    fn kept_commits(fixture: &Repository, id: &str) -> BTreeSet<String> {
        GIT.stdout(
            fixture.trunk(),
            [
                "for-each-ref",
                "--format=%(objectname)",
                &format!("refs/cargo-berth/heads/{id}"),
                &kept_work_ref(id),
            ],
        )
        .lines()
        .map(str::to_owned)
        .collect()
    }

    fn keep_work(fixture: &Repository, id: &str) -> Output {
        berth(
            &fixture.holder,
            &[
                "release",
                id,
                "--keep-work",
                "--why",
                "continue later",
                "--json",
            ],
            FIRST_RUN,
        )
    }

    /// Remove each commit that no ref and no worktree holds.
    fn collect_garbage(fixture: &Repository) {
        GIT.run(
            fixture.trunk(),
            ["reflog", "expire", "--expire=now", "--all"],
        );
        GIT.run(fixture.trunk(), ["gc", "--quiet", "--prune=now"]);
    }

    /// Put the holder on `main` without its claim branch. Only the retention ref then names the
    /// saved commit.
    fn delete_claim_branch(holder: &Path) {
        GIT.run(holder, ["switch", "--quiet", "--detach", "main"]);
        GIT.run(holder, ["branch", "--quiet", "-D", "holder"]);
    }

    fn reset_claim_branch(holder: &Path) {
        GIT.run(holder, ["reset", "--quiet", "--hard", "main"]);
    }

    fn squash_into_trunk(fixture: &Repository, saved: &str) {
        GIT.run(
            fixture.trunk(),
            ["merge", "--quiet", "--squash", saved.trim()],
        );
        GIT.run(fixture.trunk(), ["commit", "--quiet", "-m", "squash"]);
    }

    fn limit_to_one_reservation(fixture: &Repository) {
        for root in [fixture.trunk(), &fixture.holder, &fixture.outsider] {
            write(
                root,
                super::CONFIGURATION_PATH,
                "trunk = \"main\"\nmaximum_reservations = 1\n",
            );
        }
    }

    /// `response` names the saved commit and each way out, and the retention ref still names the
    /// commit.
    #[track_caller]
    fn assert_unlanded_work_is_kept(fixture: &Repository, response: &Value, id: &str, saved: &str) {
        assert_message_names(
            response,
            &[
                &format!(
                    "refs/heads/main has the work of its protected commit {}",
                    saved.trim()
                ),
                &format!("run `cargo-berth release {id}`"),
                &format!("run `cargo-berth resolve {id} --integrated-as <commit>`"),
                &format!("run `cargo-berth release {id} --abandon --why <why>`"),
            ],
        );
        let retention_ref = format!("{}{id}", super::RETENTION_REF_PREFIX);
        assert_eq!(
            GIT.stdout(fixture.trunk(), ["rev-parse", &retention_ref])
                .trim(),
            saved.trim()
        );
    }

    #[track_caller]
    fn assert_board_stage(fixture: &Repository, id: &str, stage: &str) -> Value {
        let observed = board(fixture.trunk());
        assert_eq!(
            snapshot(&observed, id)["lifecycle"]["stage"],
            stage,
            "{observed}"
        );
        observed
    }

    /// A completed observation that proved emptiness stays proof after a later observation fails,
    /// so the reservation refuses nothing and `MergeExtent::protection` answers `Clear`.
    /// Alerting that it "retains its previous merge protection" states the opposite of what
    /// that same field says. The holder worktree is gone here, which is what makes the
    /// distinction matter rather than merely embarrassing: no later observation can succeed, so
    /// an alert raised on this state has no terminal condition and repeats on every invocation.
    #[test]
    fn an_unavailable_extent_retaining_proved_emptiness_raises_no_alert() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        let observed = board(fixture.trunk());
        assert_eq!(
            snapshot(&observed, &id)["merge_extent"]["status"],
            "empty",
            "a holder with no unmerged work should observe an empty extent: {observed}"
        );

        fs::rename(
            &fixture.holder,
            fixture.worktrees.path().join("unavailable-holder"),
        )
        .expect("holder should become unavailable");

        let unavailable = board(fixture.trunk());
        assert_eq!(
            snapshot(&unavailable, &id)["merge_extent"]["retained_evidence"]["status"],
            "empty",
            "the failure should retain the emptiness already proved: {unavailable}"
        );
        assert_eq!(
            unavailable["payload"]["data"]["alerts"]["entries"],
            serde_json::json!([]),
            "an extent that protects nothing should raise no alert: {unavailable}"
        );
    }

    /// `ReservationLifecycle` leaves `Active` only at a checkpoint or a disposition, so a holder
    /// whose worktree git has stopped registering has no transition available and its row stays an
    /// active constraint permanently. `Reservation::is_terminal` cannot reach it either, because
    /// that test requires `!is_active()`. `append_orphan_retirements` supplies the missing ending
    /// from the evidence already on the record, so nobody has to run `resolve --abandon` for a
    /// case berth can prove for itself.
    #[test]
    fn an_orphaned_holder_that_proved_emptiness_retires_itself() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        let observed = board(fixture.trunk());
        assert_eq!(
            snapshot(&observed, &id)["merge_extent"]["status"],
            "empty",
            "a holder with no unmerged work should observe an empty extent: {observed}"
        );

        orphan_holder(&fixture);

        let retired = board(fixture.trunk());
        let reservation = snapshot(&retired, &id);
        assert_eq!(
            reservation["lifecycle"]["stage"], "released",
            "an orphaned holder proved empty should retire: {retired}"
        );
        assert_eq!(
            reservation["lifecycle"]["disposition"]["kind"], "retired_orphan",
            "the ending should record why berth could retire it: {retired}"
        );
    }

    /// The guard is a strict conjunction because the two errors are not symmetric: a retained dead
    /// row costs a reader one puzzled look, while retiring a live holder stops protecting that
    /// holder's work in every session at once. Committed unmerged work leaves
    /// `RetainedMergeEvidence::Protected` rather than `Empty`, so this holder is as orphaned as
    /// the one above and must still be retained -- its branch holds work no worktree can reach.
    #[test]
    fn an_orphaned_holder_with_unmerged_work_is_retained() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "unmerged work\n");
        board(fixture.trunk());

        orphan_holder(&fixture);

        let retained = board(fixture.trunk());
        let reservation = snapshot(&retained, &id);
        assert_eq!(
            reservation["merge_extent"]["retained_evidence"]["status"], "protected",
            "the failure should retain the unmerged work already proved: {retained}"
        );
        assert_eq!(
            reservation["lifecycle"]["stage"], "active",
            "a holder whose branch still holds work must not retire: {retained}"
        );

        GIT.run_without_hooks(fixture.trunk(), ["branch", "integration"]);
        succeed(&berth(
            fixture.trunk(),
            &["retarget", &id, "--target", "integration", "--json"],
            THIRD_RUN,
        ));
        let refused = berth(
            &fixture.outsider,
            &["check", "file:branch.rs", "--json"],
            SECOND_RUN,
        );
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let answer = json(&refused);
        assert!(
            !answer
                .to_string()
                .contains("to check whether it can retire"),
            "{answer}"
        );
    }

    #[test]
    fn a_check_protects_a_later_orphan_commit_before_the_board_compares_the_target() {
        let fixture = Repository::new();
        let root = fixture.trunk();
        GIT.run_without_hooks(root, ["branch", "integration"]);
        save_cover_files(root, &["other.rs"]);
        let id = claim_on_integration(&fixture.holder, FIRST_RUN, "branch.rs");
        let clean = assert_board_stage(&fixture, &id, "active");
        assert_eq!(snapshot(&clean, &id)["merge_extent"]["status"], "empty");
        save_cover_files(&fixture.holder, &["branch.rs"]);
        remove_holder(&fixture);

        let refused = berth(
            &fixture.outsider,
            &["check", "file:branch.rs", "--json"],
            SECOND_RUN,
        );
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        assert_eq!(json(&refused)["blocked_by"], json!([id]));
        let events = fixtures::read_journal(root);
        let latest = events
            .iter()
            .rev()
            .find(|event| fixtures::observes_merge_extent_of(event, &id))
            .expect("the check must record the unmerged work");
        let retained = &latest["extent"]["retained_evidence"];
        assert_eq!(retained["status"], "protected", "{latest}");
        assert_eq!(
            scope_paths(&retained["scopes"]),
            BTreeSet::from(["branch.rs".to_owned()])
        );
    }

    /// The recorded extent is older than the last commit when no command ran between the commit and
    /// the end of the worktree. The branch of the claim still holds that work.
    #[test]
    fn an_orphan_with_a_later_commit_on_its_branch_is_retained() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        let observed = board(fixture.trunk());
        assert_eq!(
            snapshot(&observed, &id)["merge_extent"]["status"],
            "empty",
            "a holder with no unmerged work should observe an empty extent: {observed}"
        );
        commit(&fixture.holder, "branch.rs", "unmerged work\n");

        orphan_holder(&fixture);

        let retained = board(fixture.trunk());
        assert_eq!(
            snapshot(&retained, &id)["lifecycle"]["stage"],
            "active",
            "a claim whose branch holds unmerged work must not retire: {retained}"
        );
        assert_refused(&fixture.outsider, "file:branch.rs", SECOND_RUN, &id);
        assert!(
            retained["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("board should list alerts")
                .iter()
                .any(|alert| alert["kind"] == "merge_extent_unavailable"
                    && alert["reservation_id"] == id
                    && alert["failure"].as_str().is_some_and(|failure| failure
                        .contains(&format!("cargo-berth resolve {id} --retire-orphan")))),
            "the alert should tell a person how to end the reservation: {retained}"
        );

        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        succeed(&berth(
            fixture.trunk(),
            &["release", &id, "--json"],
            THIRD_RUN,
        ));
        let released = board(fixture.trunk());
        assert_eq!(
            snapshot(&released, &id)["lifecycle"]["stage"],
            "released",
            "the named release should end the merged work: {released}"
        );
    }

    /// People remove a merged branch together with its worktree.
    #[test]
    fn an_orphan_without_its_branch_retires_itself() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        board(fixture.trunk());

        orphan_holder(&fixture);
        GIT.run(fixture.trunk(), ["branch", "-D", "holder"]);

        let retired = board(fixture.trunk());
        assert_eq!(
            snapshot(&retired, &id)["lifecycle"]["disposition"]["kind"],
            "retired_orphan",
            "an orphan without a branch should retire: {retired}"
        );
    }

    /// A detached claim names no branch, so there is no later work to find.
    #[test]
    fn an_orphan_with_a_detached_claim_retires_itself() {
        let fixture = Repository::new();
        GIT.run(&fixture.holder, ["checkout", "--quiet", "--detach"]);
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        board(fixture.trunk());

        orphan_holder(&fixture);

        let retired = board(fixture.trunk());
        assert_eq!(
            snapshot(&retired, &id)["lifecycle"]["disposition"]["kind"],
            "retired_orphan",
            "an orphan with a detached claim should retire: {retired}"
        );
    }

    /// A squash merge leaves the branch tip outside the target, but no path stays unmerged.
    #[test]
    fn an_orphan_with_a_squash_merged_branch_retires_itself() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        board(fixture.trunk());
        commit(&fixture.holder, "branch.rs", "merged work\n");
        orphan_holder(&fixture);
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--squash", "holder"]);
        GIT.run(fixture.trunk(), ["commit", "--quiet", "-m", "squash"]);

        let retired = board(fixture.trunk());
        assert_eq!(
            snapshot(&retired, &id)["lifecycle"]["disposition"]["kind"],
            "retired_orphan",
            "an orphan with squash-merged work should retire: {retired}"
        );
    }

    /// A branch that Git cannot read can hold work, so its orphan waits for an answer.
    #[test]
    fn an_orphan_with_an_unreadable_branch_is_retained() {
        let fixture = Repository::new();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        board(fixture.trunk());
        orphan_holder(&fixture);
        let branch = fixture.trunk().join(".git/refs/heads/holder");
        let tip = fs::read(&branch).expect("holder branch should be a loose ref");
        fs::write(&branch, format!("{}\n", "1".repeat(40)))
            .expect("holder branch should name a missing commit");

        let retained = board(fixture.trunk());
        assert_eq!(
            snapshot(&retained, &id)["lifecycle"]["stage"],
            "active",
            "an unreadable branch must not retire its orphan: {retained}"
        );

        fs::write(&branch, tip).expect("holder branch should name its commit again");
        let retired = board(fixture.trunk());
        assert_eq!(
            snapshot(&retired, &id)["lifecycle"]["disposition"]["kind"],
            "retired_orphan",
            "a readable merged branch should let its orphan retire: {retired}"
        );
    }

    /// Save the first commit of the holder as a checkpoint. The reservation stays open.
    fn save_checkpoint(fixture: &Repository) -> String {
        save_checkpoint_of(fixture, "file:branch.rs", &["branch.rs"])
    }

    /// Reserve `scope`, commit each of the `files`, and release them before they land.
    #[track_caller]
    fn save_checkpoint_of(fixture: &Repository, scope: &str, files: &[&str]) -> String {
        let id = claim(&fixture.holder, scope, FIRST_RUN);
        for file in files {
            commit(&fixture.holder, file, "saved work\n");
        }
        let saved = berth(&fixture.holder, &["release", &id, "--json"], FIRST_RUN);
        assert_release_answer(&saved, RESERVATION_OPEN_EXIT_CODE, "open");
        id
    }

    #[track_caller]
    fn release_orphan(fixture: &Repository, id: &str, exit_code: i32, state: &str) -> Value {
        let release = berth(fixture.trunk(), &["release", id, "--json"], THIRD_RUN);
        assert_release_answer(&release, exit_code, state)
    }

    #[track_caller]
    fn assert_message_names(response: &Value, facts: &[&str]) {
        let message = response["message"].as_str().expect("message");
        for fact in facts {
            assert!(message.contains(fact), "{fact} is not in: {message}");
        }
    }

    /// How the target receives the saved commit of an orphan.
    #[derive(Clone, Copy, Debug)]
    enum SavedCommitLanding {
        FastForward,
        Squash,
        Rebase,
    }

    #[test]
    fn a_saved_orphan_ends_after_a_fast_forward_to_its_commit() {
        assert_saved_orphan_ends_when_the_target_has_its_commit(SavedCommitLanding::FastForward);
    }

    #[test]
    fn a_saved_orphan_ends_after_a_squash_of_its_commit() {
        assert_saved_orphan_ends_when_the_target_has_its_commit(SavedCommitLanding::Squash);
    }

    #[test]
    fn a_saved_orphan_ends_after_a_rebase_of_its_commit() {
        assert_saved_orphan_ends_when_the_target_has_its_commit(SavedCommitLanding::Rebase);
    }

    /// No known folder can hold edits after Git and the recorded path both lose the worktree, so
    /// the saved commit decides.
    #[track_caller]
    fn assert_saved_orphan_ends_when_the_target_has_its_commit(
        saved_commit_landing: SavedCommitLanding,
    ) {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let id = save_checkpoint(&fixture);
        orphan_holder(&fixture);
        match saved_commit_landing {
            SavedCommitLanding::FastForward => {
                GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder"]);
            },
            SavedCommitLanding::Squash => {
                commit(trunk, "other.rs", "work of the target\n");
                GIT.run(trunk, ["merge", "--quiet", "--squash", "holder"]);
                GIT.run(trunk, ["commit", "--quiet", "-m", "squash"]);
            },
            SavedCommitLanding::Rebase => {
                commit(trunk, "other.rs", "work of the target\n");
                GIT.run(trunk, ["cherry-pick", "holder"]);
            },
        }

        release_orphan(&fixture, &id, 0, "ended_now");
        let ended = board(trunk);
        assert_eq!(
            snapshot(&ended, &id)["lifecycle"]["stage"],
            "released",
            "{saved_commit_landing:?}: {ended}"
        );
    }

    #[test]
    fn a_saved_orphan_ends_after_the_push_to_the_upstream_of_the_target() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let _origin = push_to_new_origin(trunk);
        let id = save_checkpoint(&fixture);
        remove_holder(&fixture);
        GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder"]);
        release_orphan(&fixture, &id, RESERVATION_OPEN_EXIT_CODE, "open");

        GIT.run(trunk, ["push", "--quiet", "origin", "main"]);
        release_orphan(&fixture, &id, 0, "ended_now");
    }

    /// Why the claim branch does not have the later commit of a saved orphan.
    #[derive(Clone, Copy, Debug)]
    enum MissingLaterCommit {
        OnSecondBranch,
        Detached,
        BranchDeleted,
        BranchMadeAgain,
    }

    #[test]
    fn a_saved_orphan_waits_for_its_last_commit_on_a_second_branch() {
        assert_saved_orphan_waits_for_its_last_recorded_commit(MissingLaterCommit::OnSecondBranch);
    }

    #[test]
    fn a_saved_orphan_waits_for_its_last_commit_on_a_detached_head() {
        assert_saved_orphan_waits_for_its_last_recorded_commit(MissingLaterCommit::Detached);
    }

    #[test]
    fn a_saved_orphan_waits_for_its_last_commit_on_a_deleted_branch() {
        assert_saved_orphan_waits_for_its_last_recorded_commit(MissingLaterCommit::BranchDeleted);
    }

    #[test]
    fn a_saved_orphan_waits_for_its_last_commit_on_a_branch_made_again() {
        assert_saved_orphan_waits_for_its_last_recorded_commit(MissingLaterCommit::BranchMadeAgain);
    }

    /// The journal has the later commit, but the claim branch does not.
    #[track_caller]
    fn assert_saved_orphan_waits_for_its_last_recorded_commit(
        missing_later_commit: MissingLaterCommit,
    ) {
        let template = match missing_later_commit {
            MissingLaterCommit::Detached => SAVED_ON_DETACHED_HEAD,
            MissingLaterCommit::OnSecondBranch
            | MissingLaterCommit::BranchDeleted
            | MissingLaterCommit::BranchMadeAgain => SAVED_ON_CLAIM_BRANCH,
        };
        let (fixture, id, saved) = Repository::with_saved_checkpoint(template);
        let trunk = fixture.trunk();
        match missing_later_commit {
            MissingLaterCommit::OnSecondBranch => {
                GIT.run(&fixture.holder, ["switch", "--quiet", "--create", "next"]);
            },
            MissingLaterCommit::Detached
            | MissingLaterCommit::BranchDeleted
            | MissingLaterCommit::BranchMadeAgain => {},
        }
        commit(&fixture.holder, "branch.rs", "later work\n");
        let later = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        board(trunk);
        remove_holder(&fixture);
        match missing_later_commit {
            MissingLaterCommit::OnSecondBranch | MissingLaterCommit::Detached => {},
            MissingLaterCommit::BranchDeleted => GIT.run(trunk, ["branch", "-D", SAVED_HOLDER]),
            MissingLaterCommit::BranchMadeAgain => {
                GIT.run(trunk, ["branch", "-D", SAVED_HOLDER]);
                GIT.run(trunk, ["branch", SAVED_HOLDER, &saved]);
            },
        }
        GIT.run(trunk, ["merge", "--quiet", "--ff-only", &saved]);

        let open = release_orphan(&fixture, &id, RESERVATION_OPEN_EXIT_CODE, "open");
        let data = &open["payload"]["data"];
        assert_eq!(
            data["status"], "outstanding",
            "{missing_later_commit:?}: {open}"
        );
        assert_eq!(data["pending_paths"], serde_json::json!(["branch.rs"]));
        assert_message_names(&open, &[&format!("the later work of commit {later}")]);

        GIT.run(trunk, ["merge", "--quiet", "--ff-only", &later]);
        release_orphan(&fixture, &id, 0, "ended_now");
    }

    /// `cargo-berth` keeps the recorded commit in a ref. If that ref is lost, only a named commit
    /// can end the wait.
    #[test]
    fn a_named_commit_ends_a_saved_orphan_whose_recorded_commit_is_lost() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let id = save_checkpoint(&fixture);
        commit(&fixture.holder, "branch.rs", "later work\n");
        let recorded = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        board(trunk);
        write(&fixture.holder, "branch.rs", "amended work\n");
        GIT.run(
            &fixture.holder,
            ["commit", "--quiet", "--all", "--amend", "--no-edit"],
        );
        remove_holder(&fixture);
        GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder"]);
        let collect_garbage = || {
            GIT.run(trunk, ["reflog", "expire", "--expire=now", "--all"]);
            GIT.run(trunk, ["gc", "--quiet", "--prune=now"]);
            GIT.output(trunk, ["cat-file", "-e", &recorded])
                .status
                .success()
        };
        assert!(collect_garbage(), "the ref must keep {recorded}");
        release_orphan(&fixture, &id, RESERVATION_OPEN_EXIT_CODE, "open");

        let kept = format!("refs/cargo-berth/heads/{id}/{recorded}");
        GIT.run(trunk, ["update-ref", "-d", &kept]);
        assert!(!collect_garbage(), "Git still has {recorded}");
        release_orphan(&fixture, &id, RESERVATION_UNJUDGED_EXIT_CODE, "open");

        let merge = GIT.stdout(trunk, ["rev-parse", "HEAD"]);
        succeed(&integrate_as(trunk, &id, &merge));
        release_orphan(&fixture, &id, 0, "already_ended");
    }

    /// Where the folder of a saved holder can still hold edits.
    #[derive(Clone, Copy, Debug)]
    enum RemainingFolder {
        AtRecordedPath,
        AtMovedWorktree,
    }

    /// The folder can hold edits although Git does not list it, or lists it at a new path.
    #[test]
    fn a_saved_holder_with_a_folder_that_can_exist_stays_unjudged() {
        for remaining_folder in [
            RemainingFolder::AtRecordedPath,
            RemainingFolder::AtMovedWorktree,
        ] {
            let fixture = Repository::with_trunk_requester();
            let trunk = fixture.trunk();
            let id = save_checkpoint(&fixture);
            let away = fixture.worktrees.path().join("unavailable-holder");
            match remaining_folder {
                RemainingFolder::AtRecordedPath => {
                    orphan_holder(&fixture);
                    fs::rename(&away, &fixture.holder).expect("holder folder should return");
                    write(&fixture.holder, "branch.rs", "uncommitted work\n");
                },
                RemainingFolder::AtMovedWorktree => {
                    let moved = fixture.worktrees.path().join("moved-holder");
                    let [from, to] =
                        [&fixture.holder, &moved].map(|path| path.to_str().expect("a UTF-8 path"));
                    GIT.run(trunk, ["worktree", "move", from, to]);
                    fs::rename(&moved, away).expect("moved holder should become unavailable");
                },
            }
            GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder"]);

            let unjudged = release_orphan(&fixture, &id, RESERVATION_UNJUDGED_EXIT_CODE, "open");
            assert_eq!(
                unjudged["payload"]["cause"]["kind"], "holder_unavailable",
                "{remaining_folder:?}: {unjudged}"
            );
        }
    }

    #[test]
    fn a_saved_orphan_stays_open_until_the_target_has_its_commit() {
        let fixture = Repository::with_trunk_requester();
        let id = save_checkpoint(&fixture);
        let saved = GIT.stdout(&fixture.holder, ["rev-parse", "HEAD"]);
        orphan_holder(&fixture);

        let open = release_orphan(&fixture, &id, RESERVATION_OPEN_EXIT_CODE, "open");
        assert_message_names(
            &open,
            &[
                &format!("Run `cargo-berth integrate {id}`."),
                &format!("When the files are there, run `cargo-berth release {id}`."),
                &saved,
                "is absent from refs/heads/main",
                &format!("run `cargo-berth resolve {id} --integrated-as <commit>`"),
                &format!("run `cargo-berth release {id} --abandon --why <why>`"),
            ],
        );
        assert!(open["payload"].get("cause").is_none(), "{open}");
        let observed = board(fixture.trunk());
        assert_eq!(
            snapshot(&observed, &id)["lifecycle"]["stage"],
            "outstanding",
            "{observed}"
        );
    }

    /// The folder can hold edits while Git lists the worktree.
    #[test]
    fn a_saved_holder_that_git_still_lists_needs_its_folder() {
        let fixture = Repository::with_trunk_requester();
        let id = save_checkpoint(&fixture);
        GIT.run(fixture.trunk(), ["merge", "--quiet", "--ff-only", "holder"]);
        // The merge hook can settle the work of a readable holder, so take the folder first.
        let unavailable = fixture.worktrees.path().join("unavailable-holder");
        fs::rename(&fixture.holder, unavailable).expect("holder should become unavailable");

        let unjudged = release_orphan(&fixture, &id, RESERVATION_UNJUDGED_EXIT_CODE, "open");
        assert_eq!(unjudged["payload"]["cause"]["kind"], "holder_unavailable");

        GIT.run(fixture.trunk(), ["worktree", "prune"]);
        release_orphan(&fixture, &id, 0, "ended_now");
    }

    #[test]
    fn an_active_orphan_with_uncommitted_files_keeps_its_answer() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let id = claim(&fixture.holder, "file:branch.rs", FIRST_RUN);
        commit(&fixture.holder, "branch.rs", "committed work\n");
        write(&fixture.holder, "branch.rs", "uncommitted work\n");
        board(trunk);
        orphan_holder(&fixture);
        GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder"]);

        let refused = release_orphan(&fixture, &id, USAGE_ERROR_EXIT_CODE, "open");
        assert_eq!(refused["status"], "invalid_input", "{refused}");
        let observed = board(trunk);
        assert_eq!(
            snapshot(&observed, &id)["lifecycle"]["stage"],
            "active",
            "{observed}"
        );
    }

    /// What ends the wait for a later commit on the claim branch.
    #[derive(Clone, Copy)]
    enum LaterCommitEnding {
        Merged,
        BranchDeleted,
    }

    #[test]
    fn a_saved_orphan_waits_for_the_merge_of_a_later_commit_on_its_branch() {
        assert_saved_orphan_waits_for_a_later_commit_on_its_branch(LaterCommitEnding::Merged);
    }

    #[test]
    fn a_saved_orphan_waits_for_a_later_commit_until_its_branch_is_deleted() {
        assert_saved_orphan_waits_for_a_later_commit_on_its_branch(
            LaterCommitEnding::BranchDeleted,
        );
    }

    /// The saved commit is on the target, but the branch has more work in the reserved file.
    #[track_caller]
    fn assert_saved_orphan_waits_for_a_later_commit_on_its_branch(
        later_commit_ending: LaterCommitEnding,
    ) {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let id = save_checkpoint(&fixture);
        commit(&fixture.holder, "branch.rs", "later work\n");
        orphan_holder(&fixture);
        GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder~1"]);

        let open = release_orphan(&fixture, &id, RESERVATION_OPEN_EXIT_CODE, "open");
        let data = &open["payload"]["data"];
        assert_eq!(data["status"], "outstanding", "{open}");
        assert_eq!(data["pending_paths"], serde_json::json!(["branch.rs"]));
        assert_message_names(&open, &["refs/heads/holder", "branch.rs"]);

        match later_commit_ending {
            LaterCommitEnding::Merged => {
                GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder"]);
            },
            LaterCommitEnding::BranchDeleted => GIT.run(trunk, ["branch", "-D", "holder"]),
        }
        release_orphan(&fixture, &id, 0, "ended_now");
    }

    /// The branch and the target both changed the reserved file, but the later commit did not.
    #[test]
    fn a_later_commit_on_other_files_does_not_hold_a_saved_orphan() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let id = save_checkpoint(&fixture);
        commit(
            &fixture.holder,
            "other.rs",
            "work outside the reservation\n",
        );
        orphan_holder(&fixture);
        GIT.run(trunk, ["merge", "--quiet", "--squash", "holder~1"]);
        GIT.run(trunk, ["commit", "--quiet", "-m", "squash"]);
        commit(trunk, "branch.rs", "later work of the target\n");

        release_orphan(&fixture, &id, 0, "ended_now");
    }

    #[test]
    fn a_saved_orphan_names_the_uncommitted_files_of_its_last_read() {
        let fixture = Repository::with_trunk_requester();
        let trunk = fixture.trunk();
        let id = save_checkpoint(&fixture);
        write(&fixture.holder, "branch.rs", "uncommitted work\n");
        board(trunk);
        orphan_holder(&fixture);
        let lost = [
            "had uncommitted changes in: branch.rs",
            fixture.holder.to_str().expect("holder path"),
        ];

        let open = release_orphan(&fixture, &id, RESERVATION_OPEN_EXIT_CODE, "open");
        assert_message_names(&open, &lost);
        let message = open["message"].as_str().expect("release message");
        assert!(!message.contains("Commit the change"), "{message}");

        GIT.run(trunk, ["merge", "--quiet", "--ff-only", "holder"]);
        let ended = release_orphan(&fixture, &id, 0, "ended_now");
        assert_message_names(&ended, &lost);
    }

    /// Move the holder checkout away and prune its registration, which is what leaves
    /// `WorktreeRegistry::classify` with no record to match and makes it answer
    /// `WorktreeLiveness::Orphaned`. Renaming alone leaves the registration prunable, which
    /// classifies as `OrphanCandidate` and is deliberately not enough to retire anything.
    fn orphan_holder(fixture: &Repository) {
        fs::rename(
            &fixture.holder,
            fixture.worktrees.path().join("unavailable-holder"),
        )
        .expect("holder should become unavailable");
        GIT.run(fixture.trunk(), ["worktree", "prune"]);
    }

    fn real_git() -> String { super::git_binary() }

    /// The checkout issuing edit requests independently of the holder.
    #[derive(Clone, Copy)]
    enum EditRequester {
        Trunk,
        SeparateBranch,
    }

    /// A holder and its edit requester share a trunk and object storage.
    struct Repository {
        trunk_directory: TempDir,
        worktrees:       TempDir,
        holder:          PathBuf,
        outsider:        PathBuf,
    }

    impl Repository {
        fn new() -> Self { Self::with_requester(EditRequester::SeparateBranch) }

        /// These cases need a foreign requester, but no third branch or checkout.
        fn with_trunk_requester() -> Self { Self::with_requester(EditRequester::Trunk) }

        /// Copy a holder that saved a checkpoint, with `main` as the requester. Return the
        /// reservation and the saved commit too.
        fn with_saved_checkpoint(template: LedgerTemplate) -> (Self, String, String) {
            let worktrees = tempdir().expect("worktree parent should exist");
            let trunk_directory = template.instantiate_with_external_worktrees(worktrees.path());
            let (id, saved) = recorded_checkpoint(trunk_directory.path());
            let fixture = Self {
                holder: worktrees.path().join(SAVED_HOLDER),
                outsider: trunk_directory.path().to_path_buf(),
                trunk_directory,
                worktrees,
            };
            (fixture, id, saved)
        }

        fn with_requester(requester: EditRequester) -> Self {
            let worktrees = tempdir().expect("worktree parent should exist");
            let holder = worktrees.path().join("holder");
            let (repository, outsider) = match requester {
                EditRequester::Trunk => {
                    let repository = super::edges_templates::MERGE_EXTENT_MAIN.instantiate();
                    GIT.run(
                        repository.path(),
                        [
                            "worktree",
                            "add",
                            "--quiet",
                            "-b",
                            "holder",
                            holder.to_str().expect("worktree path should be UTF-8"),
                            "main",
                        ],
                    );
                    let outsider = repository.path().to_path_buf();
                    (repository, outsider)
                },
                EditRequester::SeparateBranch => (
                    super::edges_templates::MERGE_EXTENT_PAIR
                        .instantiate_with_external_worktrees(worktrees.path()),
                    worktrees.path().join("outsider"),
                ),
            };
            Self {
                trunk_directory: repository,
                worktrees,
                holder,
                outsider,
            }
        }

        fn trunk(&self) -> &Path { self.trunk_directory.path() }

        /// Keep the older holder's derived path and the newer holder's declaration distinct.
        fn retain_divergent_protection(&self) -> [String; 2] {
            let oldest = claim(&self.holder, "file:a.rs", FIRST_RUN);
            commit(&self.holder, "a.rs", "unmerged work\n");
            let observed = board(self.trunk());
            let extent = &snapshot(&observed, &oldest)["merge_extent"];
            assert_eq!(extent["status"], "protected");
            assert_eq!(
                scope_paths(&extent["scopes"]),
                BTreeSet::from(["a.rs".to_owned()])
            );
            let newer = claim(&self.holder, "file:b.rs", FIRST_RUN);
            assert!(
                !fixtures::read_journal(self.trunk())
                    .iter()
                    .any(|event| fixtures::observes_merge_extent_of(event, &newer)),
                "the second holder must become unavailable before its first derivation"
            );
            fs::rename(
                &self.holder,
                self.worktrees.path().join("unavailable-holder"),
            )
            .expect("holder checkout should move without updating git metadata");

            let observed = board(self.trunk());
            let retained = &snapshot(&observed, &oldest)["merge_extent"];
            assert_eq!(retained["status"], "unavailable");
            assert_eq!(retained["retained_evidence"]["status"], "protected");
            assert_eq!(
                scope_paths(&retained["retained_evidence"]["scopes"]),
                BTreeSet::from(["a.rs".to_owned()])
            );
            let declared = &snapshot(&observed, &newer)["merge_extent"];
            assert_eq!(declared["status"], "unavailable");
            assert_eq!(declared["retained_evidence"]["status"], "not_derived");
            assert_eq!(
                scope_paths(&declared["retained_evidence"]["protection"]),
                BTreeSet::from(["b.rs".to_owned()])
            );
            [oldest, newer]
        }
    }

    fn write(root: &Path, path: &str, contents: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("fixture file should have a parent"))
            .expect("fixture parent should exist");
        fs::write(path, contents).expect("fixture file should write");
    }

    fn commit(root: &Path, path: &str, contents: &str) {
        write(root, path, contents);
        GIT.run(root, ["add", path]);
        GIT.run(root, ["commit", "--quiet", "-m", "fixture work"]);
    }

    #[track_caller]
    fn succeed(output: &Output) {
        assert!(
            output.status.success(),
            "berth failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn json(output: &Output) -> Value {
        serde_json::from_slice(&output.stdout).expect("berth should emit JSON")
    }

    fn board(root: &Path) -> Value {
        let output = berth(root, &["board", "--json"], THIRD_RUN);
        succeed(&output);
        json(&output)
    }

    fn remove_trunk(fixture: &Repository) {
        GIT.run(fixture.trunk(), ["switch", "--quiet", "--detach"]);
        GIT.run(fixture.trunk(), ["update-ref", "-d", "refs/heads/main"]);
    }

    fn release_outstanding_with_unreadable_trunk(
        fixture: &Repository,
        id: &str,
        reservation: &Value,
    ) -> Value {
        assert_eq!(reservation["lifecycle"]["stage"], "outstanding");
        assert_eq!(reservation["race_extent"]["status"], "ended");
        remove_trunk(fixture);

        // Materialize object_unknown first: otherwise release returns the reconciliation
        // result before it reaches outstanding_operation's unreadable-trunk branch.
        let unavailable = board(fixture.trunk());
        let retained = snapshot(&unavailable, id);
        assert_eq!(retained["lifecycle"]["stage"], "outstanding");
        assert_eq!(retained["race_extent"]["status"], "ended");
        assert_eq!(retained["merge_extent"]["status"], "unavailable");
        assert_eq!(
            retained["merge_extent"]["retained_evidence"],
            reservation["merge_extent"]
        );
        assert_eq!(
            retained["integration_evidence"]["status"]["status"],
            "object_unknown"
        );
        let before_release = fixtures::read_journal(fixture.trunk()).len();

        let released = berth(&fixture.outsider, &["release", id, "--json"], THIRD_RUN);
        let released = assert_release_answer(&released, RESERVATION_UNJUDGED_EXIT_CODE, "open");
        assert_eq!(released["payload"]["cause"]["kind"], "git_inconclusive");
        assert_eq!(released["status"], "object_unknown");
        assert_eq!(
            released["payload"]["data"]["status"],
            "evidence_revalidated"
        );
        let journal = fixtures::read_journal(fixture.trunk());
        assert_eq!(journal.len(), before_release + 1);
        let evidence = journal
            .last()
            .expect("release should append its own evidence");
        assert_eq!(evidence["op"], "evidence_revalidated");
        assert_eq!(evidence["reservation_id"], id);
        assert_eq!(evidence["status"]["status"], "object_unknown");
        assert_evidence_matches_snapshot(fixture.trunk(), id, retained);
        evidence.clone()
    }

    #[track_caller]
    fn latest_evidence<'events>(events: &'events [Value], id: &str) -> &'events Value {
        events
            .iter()
            .rev()
            .find(|event| event["op"] == "evidence_revalidated" && event["reservation_id"] == id)
            .expect("reservation should have recorded evidence")
    }

    #[track_caller]
    fn assert_evidence_matches_snapshot(root: &Path, id: &str, reservation: &Value) {
        let journal = fixtures::read_journal(root);
        let Some(evidence) = journal
            .iter()
            .rev()
            .find(|event| event["op"] == "evidence_revalidated" && event["reservation_id"] == id)
        else {
            assert_eq!(
                reservation["integration_evidence"]["status"],
                serde_json::json!({"status": "not_integrated"})
            );
            return;
        };
        assert_eq!(
            evidence["status"],
            reservation["integration_evidence"]["status"]
        );
        assert_eq!(
            evidence["edit_blocking_status"],
            reservation["edit_blocking_status"]
        );
        let extent_position = journal
            .iter()
            .rposition(|event| fixtures::observes_merge_extent_of(event, id))
            .expect("reservation should have an observed extent");
        let evidence_position = journal
            .iter()
            .rposition(|event| event == evidence)
            .expect("evidence should belong to the journal");
        assert!(
            extent_position < evidence_position || evidence["status"]["status"] == "not_integrated",
            "integrated evidence must follow extent derivation; an unchanged negative needs no new record"
        );
    }

    #[track_caller]
    fn snapshot<'value>(envelope: &'value Value, id: &str) -> &'value Value {
        let data = &envelope["payload"]["data"];
        ["ready_now", "unconstrained_reservations", "resolved"]
            .into_iter()
            .flat_map(|section| data[section]["entries"].as_array().into_iter().flatten())
            .map(|entry| entry.get("reservation").unwrap_or(entry))
            .find(|entry| entry["reservation_id"] == id)
            .expect("reservation should have a board snapshot")
    }

    /// A released row publishes its last observed extent under `at_release`, never as live.
    #[track_caller]
    fn merge_extent_at_release(reservation: &Value) -> &Value {
        assert_eq!(
            reservation["merge_extent"]["status"], "released",
            "{reservation}"
        );
        &reservation["merge_extent"]["at_release"]
    }

    fn scope_paths(scopes: &Value) -> BTreeSet<String> {
        scopes
            .as_array()
            .expect("protected extent should contain scope entries")
            .iter()
            .map(|scope| {
                scope["path"]
                    .as_str()
                    .expect("scope should name a path")
                    .to_owned()
            })
            .collect()
    }

    fn claim(root: &Path, scope: &str, run: &str) -> String {
        let output = berth(root, &["claim", scope, "--run", run, "--json"], run);
        succeed(&output);
        json(&output)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("claim should return an id")
            .to_owned()
    }

    fn claim_after(root: &Path, scope: &str, run: &str, predecessor: &str, reason: &str) -> String {
        let output = berth(
            root,
            &[
                "claim",
                scope,
                "--run",
                run,
                "--after",
                predecessor,
                "--overlap-why",
                reason,
                "--json",
            ],
            run,
        );
        succeed(&output);
        super::reservation_id(&output)
    }

    #[track_caller]
    fn assert_allowed(root: &Path, scope: &str, run: &str) {
        let output = berth(root, &["check", scope, "--json"], run);
        succeed(&output);
        assert_eq!(json(&output)["status"], "clear");
    }

    #[track_caller]
    fn assert_refused(root: &Path, scope: &str, run: &str, holder: &str) {
        let output = berth(root, &["check", scope, "--json"], run);
        let envelope = json(&output);
        assert!(
            !output.status.success(),
            "{scope} should be refused by {holder}: {envelope}"
        );
        assert!(
            envelope.to_string().contains(holder),
            "refusal should name its holder: {envelope}"
        );
    }
}
