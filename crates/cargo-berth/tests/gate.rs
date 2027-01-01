#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Behavior tests for gate.

mod support;

use support::fixtures;
use support::git;

#[path = "support/identity_refusals.rs"]
mod identity_refusals;

#[path = "support/gate_fixtures.rs"]
mod gate_fixtures;

use edges_templates::INITIAL_INTEGRATION_PAIR;
use gate_fixtures::AssertReferenceTransactionRejectsSessionWorktreeMismatchHistory;
use gate_fixtures::AssertReferenceTransactionRejectsStaleMarkerHistory;
use gate_fixtures::AssertReferenceTransactionRejectsStaleSessionMappingHistory;
use gate_fixtures::BEFORE_FORCED_CHECKPOINT_CONSUMES_ITS_PERMIT_BEFORE_ORDINARY_RECONCILIATION_SETTLES_IT;
use gate_fixtures::BEFORE_LISTED_TARGET_IN_REPOSITORY_PATH_WITH_BACKSLASH_IS_GATED;
use gate_fixtures::BEFORE_OBSERVE_ENFORCE_AND_ONE_USE_FORCE_APPLY_TO_BOTH_DEFERRED_ENDPOINTS;
use gate_fixtures::BEFORE_PERMIT_CONSUMPTION_WAITS_FOR_COMMITTED_AND_ABORTED_DOES_NOT_SPEND_IT;
use gate_fixtures::BEFORE_PREPARED_GATE_SCOPED_COMPARISON;
use gate_fixtures::BEFORE_PREPARED_GATE_SETTLES_ACTUAL_TRUNK_EVIDENCE_BUT_NEVER_A_PROPOSED_WITNESS;
use gate_fixtures::BEFORE_RENAMED_TRUNK_REFUSAL_NAMES_ITS_BRANCH;
use gate_fixtures::BEFORE_TARGET_GATE_HOLDS_NEITHER_LANE_AFTER_A_DEFAULT_ANSWERED_OVERLAP;
use gate_fixtures::BEFORE_UNINTERRUPTED_APPLY_REBASE_REANCHORS_ACTIVE_RESERVATION_ABOVE_UNRELATED_TRUNK_WORK;
use gate_fixtures::BERTH_EXECUTABLE;
use gate_fixtures::BYPASS_ENVIRONMENT;
use gate_fixtures::CONFIGURATION_PATH;
use gate_fixtures::CommittedFeatureRebaseHookPhasesHistory;
use gate_fixtures::DEFAULT_ANSWERED_SUCCESSOR_RETRY;
use gate_fixtures::DeferredEndpointsHistory;
use gate_fixtures::DeferredPair;
use gate_fixtures::DeferredPairIds;
use gate_fixtures::EMPTY_CHECKPOINT;
use gate_fixtures::ForcedCheckpointConsumesItsPermitBeforeOrdinaryReconciliationSettlesItState;
use gate_fixtures::ForcedIntegrationPhasesHistory;
use gate_fixtures::GIT;
use gate_fixtures::HISTORY_ASSERT_REFERENCE_TRANSACTION_REJECTS_SESSION_WORKTREE_MISMATCH_PREPARED;
use gate_fixtures::HISTORY_ASSERT_REFERENCE_TRANSACTION_REJECTS_STALE_MARKER_PREPARED;
use gate_fixtures::HISTORY_ASSERT_REFERENCE_TRANSACTION_REJECTS_STALE_SESSION_MAPPING_PREPARED;
use gate_fixtures::HISTORY_COMMITTED_FEATURE_REBASE_HOOK_PHASES_READY;
use gate_fixtures::HISTORY_DEFERRED_ENDPOINT_FORCE;
use gate_fixtures::HISTORY_DEFERRED_ENDPOINT_REPLAY;
use gate_fixtures::HISTORY_DEFERRED_ENDPOINT_REQUESTER;
use gate_fixtures::HISTORY_FORCED_INTEGRATION_PHASES;
use gate_fixtures::HISTORY_INTEGRATE_MOVES_THE_PRESENT_TARGET_AND_MISSING_TARGET_FALLS_BACK_TO_MAIN_MISSING;
use gate_fixtures::HISTORY_INTEGRATE_MOVES_THE_PRESENT_TARGET_AND_MISSING_TARGET_FALLS_BACK_TO_MAIN_PRESENT;
use gate_fixtures::HISTORY_LISTED_TARGET;
use gate_fixtures::HISTORY_LOCK_DEADLINE;
use gate_fixtures::HISTORY_LOWER_BEFORE_UPDATE_REFS;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C0;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C1;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C2;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C14;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C100;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P1C0;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P1C1;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P1C2;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P2C0;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P2C1;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P2C2;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P4C0;
use gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P33C0;
use gate_fixtures::HISTORY_POST_COMMIT_RESERVATION_CARDINALITY_TRACE_1;
use gate_fixtures::HISTORY_POST_COMMIT_RESERVATION_CARDINALITY_TRACE_3;
use gate_fixtures::HISTORY_PREPARED_SUBJECT_PASS_1;
use gate_fixtures::HISTORY_PREPARED_SUBJECT_PASS_2;
use gate_fixtures::HISTORY_PREPARED_SUBJECT_PASS_3;
use gate_fixtures::HISTORY_PREPARED_SUBJECT_PASS_5;
use gate_fixtures::HISTORY_PREPARED_TRUNK_UPDATE_HOOK_PHASES_READY;
use gate_fixtures::HISTORY_SETTLED_PREDECESSOR_GATE;
use gate_fixtures::HISTORY_TRACE_RETENTION_REF_RECONCILIATION_DELETE_1;
use gate_fixtures::HISTORY_TRACE_RETENTION_REF_RECONCILIATION_DELETE_3;
use gate_fixtures::HISTORY_TRACE_RETENTION_REF_RECONCILIATION_REPAIR_1;
use gate_fixtures::HISTORY_TRACE_RETENTION_REF_RECONCILIATION_REPAIR_3;
use gate_fixtures::HOOK_PATH;
use gate_fixtures::HookedGit;
use gate_fixtures::INITIALIZED_REPOSITORY;
use gate_fixtures::IntegrateMovesThePresentTargetAndMissingTargetFallsBackToMainHistory;
use gate_fixtures::JOURNAL_PATH;
use gate_fixtures::ListedTargetHistory;
use gate_fixtures::ListedTargetInRepositoryPathWithBackslashIsGatedState;
use gate_fixtures::OBSERVED_TRUNK_UPDATE_OF_ONE_HELD_RESERVATION;
use gate_fixtures::ORDERED_HOLDER_BRANCH;
use gate_fixtures::ORDERED_HOLDER_PATH;
use gate_fixtures::ORDERED_PEER_PATH;
use gate_fixtures::ORDERED_SUCCESSOR_RETRY;
use gate_fixtures::ObserveEnforceAndOneUseForceApplyToBothDeferredEndpointsState;
use gate_fixtures::OpenOptions;
use gate_fixtures::Output;
use gate_fixtures::Path;
use gate_fixtures::PathBuf;
use gate_fixtures::PermissionsExt;
use gate_fixtures::PermitConsumptionWaitsForCommittedAndAbortedDoesNotSpendItState;
use gate_fixtures::PostCommitCellFixture;
use gate_fixtures::PostCommitPathCommitCardinalityTraceHistory;
use gate_fixtures::PostCommitReservationCardinalityTraceHistory;
use gate_fixtures::PreparedGateComparisonState;
use gate_fixtures::PreparedGateScopedComparisonFixture;
use gate_fixtures::PreparedGateSettlesActualTrunkEvidenceButNeverAProposedWitnessState;
use gate_fixtures::PreparedTrunkUpdateHookPhasesHistory;
use gate_fixtures::RECEIVED_CHECKPOINT;
use gate_fixtures::RECOVERY_BRANCH_HISTORIES;
use gate_fixtures::RUN_ENVIRONMENT;
use gate_fixtures::ReceivedCheckpointState;
use gate_fixtures::ReleaseValve;
use gate_fixtures::RenamedTrunkRefusalNamesItsBranchState;
use gate_fixtures::RetentionRefPass;
use gate_fixtures::SESSION_MAPPING_PATH;
use gate_fixtures::STAGED_CONFIGURATION_REPOSITORY;
use gate_fixtures::SettledPredecessorGateHistory;
use gate_fixtures::Stdio;
use gate_fixtures::THIRD_RUN;
use gate_fixtures::TargetGateHoldsNeitherLaneAfterADefaultAnsweredOverlapState;
use gate_fixtures::TargetGateRetry;
use gate_fixtures::TargetPresence;
use gate_fixtures::TempDir;
use gate_fixtures::TraceRetentionRefReconciliationHistory;
use gate_fixtures::UninterruptedApplyRebaseReanchorsActiveReservationAboveUnrelatedTrunkWorkState;
use gate_fixtures::Write;
use gate_fixtures::add_worktree;
use gate_fixtures::assert_denial_context;
use gate_fixtures::assert_forced_permit_consumed;
use gate_fixtures::assert_prepared_subject_pass;
use gate_fixtures::berth_command;
use gate_fixtures::build_initialized_repository;
use gate_fixtures::build_scratch_repository;
use gate_fixtures::claim;
use gate_fixtures::commit_work;
use gate_fixtures::commit_work_without_hooks;
use gate_fixtures::deferred_pair;
use gate_fixtures::dirty_source;
use gate_fixtures::fs;
use gate_fixtures::git;
use gate_fixtures::git_stdout;
use gate_fixtures::initialized_repository;
use gate_fixtures::install_repository_root_reference_transaction_sentinel;
use gate_fixtures::journal_text;
use gate_fixtures::json_output;
use gate_fixtures::propose_branch;
use gate_fixtures::propose_trunk;
use gate_fixtures::reservation_id;
use gate_fixtures::restore_trunk;
use gate_fixtures::run_berth;
use gate_fixtures::run_berth_with_session;
use gate_fixtures::run_private_hook;
use gate_fixtures::set_gate_mode;
use gate_fixtures::shell_single_quoted;
use gate_fixtures::tempdir;
use gate_fixtures::update_branch;
use gate_fixtures::write_private_hook;

use crate::fixtures::CrossTargetPair;
use crate::fixtures::DirectorySnapshot;
use crate::fixtures::EXECUTABLE_ENVIRONMENT;
use crate::fixtures::FIRST_RUN;
use crate::fixtures::FixtureCommand as Command;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::PENDING_PREFIX;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::SESSION_ENVIRONMENT;
use crate::fixtures::assert_reservation_open;
use crate::fixtures::assert_success;
use crate::fixtures::claim_id;
use crate::fixtures::fixture_tempdir;
use crate::fixtures::git_command;
use crate::fixtures::journal_events;
use crate::fixtures::json;
use crate::fixtures::read_journal;
use crate::fixtures::remove_loose_object;
use crate::fixtures::write_file;

#[path = "support/edges_templates.rs"]
mod edges_templates;

#[path = "support/gate_templates.rs"]
mod gate_templates;

#[path = "support/recorded_history.rs"]
mod recorded_history;

#[path = "support/stale_session_index.rs"]
mod stale_session_index;

#[path = "support/history_restore.rs"]
mod history_restore;

// Shared fixture operations and recorded histories for gate.

#[path = "support/lock_contention.rs"]
mod lock_contention;

#[path = "support/timing.rs"]
mod timing;

#[path = "support/split_rebase.rs"]
mod split_rebase;

pub use edges_templates::COVER_LANDING;
pub use edges_templates::CROSS_TARGET_AFTER_PAIR;
pub use edges_templates::CROSS_TARGET_PAIR;
pub use edges_templates::DIFFERENT_SUCCESSOR;
pub use edges_templates::EQUIVALENT_SUCCESSOR;
pub use edges_templates::HISTORICAL_PROOF;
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

pub use crate::fixtures::CLAUDE_CODE_SESSION_ENVIRONMENT;

#[path = "support/ordered_target_pair_template.rs"]
mod ordered_target_pair_template;

#[path = "support/pending_rewrite_templates.rs"]
mod pending_rewrite_templates;

pub use gate_templates::CrossTargetLandingWitnesses;
pub use gate_templates::ENROLLED_PAIR;
pub use gate_templates::EnrolledPair;
pub use gate_templates::REVALIDATED_CROSS_TARGET_LANDING;
pub use gate_templates::UNENROLLED_PAIR;
pub use gate_templates::enroll_pair;
pub use gate_templates::read_cross_target_landing;
pub use gate_templates::read_enrolled_pair;
pub use pending_rewrite_templates::PENDING_ORDERED_REWRITE;
pub use pending_rewrite_templates::TWO_PENDING_ORDERED_REWRITES;

/// A repository before `cargo-berth init`; see `build_scratch_repository`.
const SCRATCH_REPOSITORY: RepositoryTemplate = RepositoryTemplate {
    name: "scratch",
    build: build_scratch_repository,
    ..INITIALIZED_REPOSITORY
};

pub use std::collections::BTreeMap;
#[cfg(debug_assertions)]
use std::error::Error;
pub use std::ffi::OsStr;
use std::io::Error as IoError;
pub use std::os::unix::fs::MetadataExt;
pub use std::panic;
pub use std::thread;
pub use std::time::Duration;
pub use std::time::Instant;

use lock_contention::LOCK_CONTENTION_TOLERANCE;
#[cfg(debug_assertions)]
use serde_json::Value;
#[cfg(debug_assertions)]
use support::git::TestProcessGroup;
use timing::LOCK_CONTENTION_TOLERANCE_ENVIRONMENT;
use timing::POLL_INTERVAL;
use timing::SCHEDULING_ALLOWANCE;

const BYPASSED_MERGE_IDENTITY_ENVIRONMENT: &str = "CARGO_BERTH_BYPASSED_MERGE_ID";

const MUTATION_LOCK_READY_ENVIRONMENT: &str = "CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH";

const GATE_DEADLINE: Duration = Duration::from_millis(200);

const GATE_DEADLINE_ENVIRONMENT: &str = "CARGO_BERTH_TEST_GATE_DEADLINE_MS";

const GIT_BINARY: &str = "git";

const HOOK_CONTEXT_PATH: &str = ".git/hooks/cargo-berth-hook-context";

const GATE_TARGETS_PATH: &str = ".git/cargo-berth/gate-targets";

const LOCK_PATH: &str = ".git/cargo-berth/mutation.lock";

/// Attribution and merge observations remain fixed for these two holder checkouts, including
/// the acting HEAD read and the merge-tree and diff that narrow the foreign holder to work HEAD
/// lacks. Every branch path read is those two invocations. Authorship also reads the
/// locally available upstream once per distinct integration target.
/// In-process repository reads also discover Git's installation configuration once per process.
/// Ancestry walks read parent links in process, so they start no `rev-list`.
const POST_COMMIT_ENGINE_GIT_PROCESS_CEILING: usize = 4;

const RAW_GIT_BEHAVIOR_ENVIRONMENT: &str = "CARGO_BERTH_TEST_RAW_GIT_BEHAVIOR";

const REAL_GIT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_REAL_GIT";

use gate_fixtures::REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT;

const REFERENCE_TRANSACTION_MARKER: &str = "# cargo-berth managed hook: reference-transaction";

const REPOSITORY_IDENTITY_PATH: &str = ".git/cargo-berth/repo-instance-id";

const TEMPLATE_ENVIRONMENT: &str = "CARGO_BERTH_REFERENCE_TRANSACTION_TEMPLATE";

const TRACE_ENVIRONMENT: &str = "CARGO_BERTH_TEST_GIT_TRACE";

/// The search path the wrapper uses for its own utilities.
///
/// [`RawGitBehavior::RemoveAfterTargetHistory`] narrows the traced process's `PATH` to the
/// wrapper directory alone, which is what makes git unavailable once the wrapper deletes
/// itself. That narrowing also reaches the wrapper's own `rm`, so the wrapper restores this
/// path for itself before running it. Resolving `rm` under `/bin` instead only works where
/// `/bin` holds more than `sh`.
const UTILITY_PATH_ENVIRONMENT: &str = "CARGO_BERTH_TEST_UTILITY_PATH";

/// A `git` that records its arguments under the `TRACE_ENVIRONMENT` directory, then runs the
/// real git or the failure `RAW_GIT_BEHAVIOR_ENVIRONMENT` names.
///
/// Each invocation writes one record file named by its sequence number. With `set -C` the
/// shell creates that file only when the name is new, so concurrent invocations claim distinct
/// numbers with no lock and no sleep, and a claim that loses retries the next number. The
/// claim starts from the count of records already written, so the numbers stay contiguous.
const RAW_TRACING_GIT_WRAPPER: &str = r#"#!/bin/sh

separator=$(printf '\037')
record=git
for argument in "$@"; do
    record="${record}${separator}${argument}"
done
PATH="$CARGO_BERTH_TEST_UTILITY_PATH"
export PATH
trace_record() {
    set -- "$CARGO_BERTH_TEST_GIT_TRACE"/*
    [ -e "$1" ] || set --
    sequence=$#
    set -C
    until
        sequence=$((sequence + 1))
        printf '%s' "$record" 2>/dev/null >"$CARGO_BERTH_TEST_GIT_TRACE/$sequence"
    do
        if [ ! -e "$CARGO_BERTH_TEST_GIT_TRACE/$sequence" ]; then
            printf '%s\n' 'raw git trace record could not be written' >&2
            exit 24
        fi
    done
    set +C
}
trace_record
if [ "${CARGO_BERTH_TEST_RAW_GIT_BEHAVIOR:-pass_through}" = "fail_phase_diff" ] \
    && [ "$1" = "--no-optional-locks" ] \
    && [ "$2" = "diff-tree" ] \
    && [ "$3" = "--stdin" ]; then
    printf '%s\n' 'injected completed git failure' >&2
    exit 23
fi
if [ "${CARGO_BERTH_TEST_RAW_GIT_BEHAVIOR:-pass_through}" = "fail_origin_classification" ] \
    && [ "$1" = "--no-optional-locks" ] \
    && [ "$2" = "for-each-ref" ]; then
    printf '%s\n' 'injected origin classification failure' >&2
    exit 23
fi
if [ "${CARGO_BERTH_TEST_RAW_GIT_BEHAVIOR:-pass_through}" = "remove_after_target_history" ] \
    && [ "$1" = "--no-optional-locks" ] \
    && [ "$2" = "rev-list" ] \
    && [ "$3" = "--parents" ] \
    && [ -n "${4:-}" ] \
    && [ -z "${5:-}" ]; then
    "$CARGO_BERTH_TEST_REAL_GIT" "$@"
    status=$?
    rm -f "$0"
    exit "$status"
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;

struct TargetPair {
    repository:         IntegrationRepository,
    successor:          PathBuf,
    predecessor_id:     String,
    successor_id:       String,
    integration_before: String,
    predecessor_tip:    String,
    successor_tip:      String,
}

fn target_pair(merge_predecessor: bool) -> TargetPair {
    let template = if merge_predecessor {
        ordered_target_pair_template::MERGED_TARGET_PAIR
    } else {
        ordered_target_pair_template::SEPARATE_TARGET_PAIR
    };
    read_target_pair(IntegrationRepository::from_recorded_template(template))
}

fn read_target_pair(repository: IntegrationRepository) -> TargetPair {
    let witnesses: ordered_target_pair_template::TargetPairWitnesses = serde_json::from_slice(
        &fs::read(
            repository
                .root()
                .join(ordered_target_pair_template::WITNESSES),
        )
        .expect("target pair witnesses should read"),
    )
    .expect("target pair witnesses should decode");
    TargetPair {
        successor: repository.recorded_lane("target-b"),
        predecessor_id: witnesses.predecessor_id,
        successor_id: witnesses.successor_id,
        integration_before: witnesses.integration_before,
        predecessor_tip: witnesses.predecessor_tip,
        successor_tip: witnesses.successor_tip,
        repository,
    }
}

fn trunk_upstream_ordered_pair() -> TargetPair {
    let pair = target_pair(false);
    git(
        pair.repository.root(),
        &["reset", "--hard", &pair.integration_before],
    );
    set_gate_mode(pair.repository.root(), "enforce");
    assert_eq!(
        git_stdout(
            pair.repository.root(),
            &[
                "rev-list",
                "--count",
                &format!("main..{}", pair.successor_tip)
            ]
        ),
        "1"
    );
    pair
}

fn configure_trunk_upstream(root: &Path, tip: &str) {
    git(root, &["config", "remote.origin.url", "."]);
    git(
        root,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    git(root, &["update-ref", "refs/remotes/origin/main", tip]);
    git(root, &["config", "branch.main.remote", "origin"]);
    git(root, &["config", "branch.main.merge", "refs/heads/main"]);
}

/// Assert that the gate refuses `branch` at `proposed` and names each reservation of the order.
fn assert_ordering_refused(
    root: &Path,
    branch: &str,
    proposed: &str,
    ordered_reservation_ids: [&str; 2],
) -> String {
    let previous = git_stdout(root, &["rev-parse", branch]);
    let denied = propose_branch(root, branch, &previous, proposed);
    assert!(
        !denied.status.success(),
        "held move should be refused: {denied:?}"
    );
    let diagnostic = String::from_utf8_lossy(&denied.stderr).into_owned();
    for reservation_id in ordered_reservation_ids {
        assert!(diagnostic.contains(reservation_id), "{diagnostic}");
    }
    assert_eq!(git_stdout(root, &["rev-parse", branch]), previous);
    diagnostic
}

fn assert_pair_ordering_refused(pair: &TargetPair, branch: &str) {
    let root = pair.repository.root();
    assert_eq!(
        git_stdout(root, &["rev-parse", branch]),
        pair.integration_before
    );
    assert_ordering_refused(
        root,
        branch,
        &pair.successor_tip,
        [&pair.predecessor_id, &pair.successor_id],
    );
}

fn assert_trunk_ordering_refused(pair: &TargetPair) { assert_pair_ordering_refused(pair, "main"); }

fn gate_targets(root: &Path) -> Vec<String> {
    match fs::read_to_string(root.join(GATE_TARGETS_PATH)) {
        Ok(contents) => contents.lines().map(str::to_owned).collect(),
        Err(error) => {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::NotFound,
                "gate targets should read: {error}"
            );
            Vec::new()
        },
    }
}

struct MainPredecessorIntegrationSuccessor {
    repository:         IntegrationRepository,
    successor:          PathBuf,
    predecessor_id:     String,
    successor_id:       String,
    main_before:        String,
    integration_before: String,
    predecessor_tip:    String,
    successor_tip:      String,
}

fn main_predecessor_integration_successor() -> MainPredecessorIntegrationSuccessor {
    let repository = IntegrationRepository::from_recorded_template(
        gate_templates::MAIN_PREDECESSOR_INTEGRATION_SUCCESSOR,
    );
    let state: gate_templates::MainPredecessorGateState = serde_json::from_slice(
        &fs::read(
            repository
                .root()
                .join(gate_templates::MAIN_PREDECESSOR_STATE),
        )
        .expect("main predecessor state should read"),
    )
    .expect("main predecessor state should decode");
    MainPredecessorIntegrationSuccessor {
        successor: repository.recorded_lane("integration-successor"),
        predecessor_id: state.predecessor_id,
        successor_id: state.successor_id,
        main_before: state.main_before,
        integration_before: state.integration_before,
        predecessor_tip: state.predecessor_tip,
        successor_tip: state.successor_tip,
        repository,
    }
}

fn enrollment_authorizes_both_edits_but_holds_integration(mode: &str, acting_index: usize) {
    let repository = gate_templates::ENROLLED_PAIR.instantiate();
    let root = repository.path();
    let gate_templates::EnrolledPair {
        base,
        reservation_ids,
    } = gate_templates::read_enrolled_pair(root);
    let worktrees = root.join(".git/fixture-worktrees");
    let first = worktrees.join("enrolled-first");
    let second = worktrees.join("enrolled-second");
    set_gate_mode(root, mode);

    let acting_root = [&first, &second][acting_index];
    let integrated = run_berth(
        acting_root,
        &["integrate", &reservation_ids[acting_index], "--json"],
    );
    assert_enrollment_gate_decision(
        root,
        mode,
        &base,
        &integrated,
        &reservation_ids[1 - acting_index],
    );
}

/// Reconstruct the phase start retained by claim or its latest active reanchor.
fn assert_lower_phase_start(root: &Path, id: &str, trunk: &str, second_split: &str) {
    let events = read_journal(root);
    let latest = events
        .iter()
        .rev()
        .find(|event| {
            event["reservation_id"] == id
                && matches!(event["op"].as_str(), Some("claim" | "resnapshot"))
        })
        .expect("active reservation should retain its anchor");
    let anchor = if latest["op"] == "claim" {
        &latest["phase_start_head"]
    } else {
        assert_eq!(latest["snapshot"]["stage"], "active", "{latest}");
        &latest["snapshot"]["claim_snapshot"]
    };
    assert_eq!(
        anchor, trunk,
        "both split commits must remain protected: {latest}"
    );
    assert_ne!(anchor, second_split);
}

/// The checkpoint must cover the whole split and retain its final commit.
fn assert_split_checkpoint_interval(
    root: &Path,
    id: &str,
    trunk: &str,
    first_split: &str,
    second_split: &str,
) {
    let events = read_journal(root);
    let checkpoint = events
        .iter()
        .rev()
        .find(|event| event["op"] == "checkpoint" && event["reservation_id"] == id)
        .expect("lower should have an outstanding checkpoint");
    assert_lower_phase_start(root, id, trunk, second_split);
    assert_eq!(checkpoint["protected_tip"], second_split, "{checkpoint}");
    let protected_range = git_stdout(
        root,
        &["rev-list", "--reverse", &format!("{trunk}..{second_split}")],
    );
    assert_eq!(
        protected_range.lines().collect::<Vec<_>>(),
        [first_split, second_split]
    );
    assert_eq!(
        git_stdout(
            root,
            &["rev-parse", &format!("refs/cargo-berth/reservations/{id}")]
        ),
        second_split
    );
}

/// The trunk checkout's `git merge --ff-only` onto a lane whose reservation a session holds.
struct SessionLaneFastForward {
    /// The trunk tip before the merge.
    trunk_before: String,
    /// The lane tip a completed merge moves the trunk to.
    lane_tip:     String,
    /// What git reported for the merge.
    merged:       Output,
}

/// Claim and commit in a lane under one session variable, then fast-forward the trunk to it.
///
/// The claim runs in the lane with only `session_environment` naming the session, and the
/// merge runs from the trunk checkout with that same variable in git's environment, as it
/// is when the session itself runs git there.
fn fast_forward_trunk_to_a_session_lane(
    repository_root: &Path,
    worktree_parent: &Path,
    session_environment: &str,
) -> SessionLaneFastForward {
    let session_id = "trunk-fast-forward-session";
    let lane_branch = "fast-forward-lane";
    let lane_root = add_worktree(repository_root, worktree_parent, lane_branch);
    let claimed = run_berth_with_environment(
        &lane_root,
        &[
            "claim",
            "file:tests/lane.rs",
            "--run",
            FIRST_RUN,
            "--why",
            "hold the lane the trunk fast-forwards to",
            "--json",
        ],
        session_environment,
        session_id,
    );
    assert!(
        claimed.status.success(),
        "lane claim failed: {}",
        String::from_utf8_lossy(&claimed.stderr)
    );
    let mapping: serde_json::Value = serde_json::from_slice(
        &fs::read(repository_root.join(SESSION_MAPPING_PATH)).expect("session mapping should read"),
    )
    .expect("session mapping should decode");
    assert_eq!(
        mapping["identities"][session_id]["reservation_id"],
        reservation_id(&claimed)
    );
    let lane_tip = commit_work(&lane_root, "tests/lane.rs", "// lane work\n", "lane work");
    let trunk_before = git_stdout(repository_root, &["rev-parse", "refs/heads/main"]);
    let merged = git_output_with_session(
        repository_root,
        &["merge", "--ff-only", lane_branch],
        session_environment,
        session_id,
    );
    SessionLaneFastForward {
        trunk_before,
        lane_tip,
        merged,
    }
}

fn assert_reference_transaction_rejects_stale_marker(marker_repository: &TempDir) {
    let template = HISTORY_ASSERT_REFERENCE_TRANSACTION_REJECTS_STALE_MARKER_PREPARED;
    history_restore::restore(template, marker_repository.path());
    let AssertReferenceTransactionRejectsStaleMarkerHistory { marker_input } =
        recorded_history::read(marker_repository.path());
    let marker_rejection = run_private_hook(marker_repository.path(), "prepared", &marker_input);
    let marker_diagnostic = String::from_utf8_lossy(&marker_rejection.stderr);
    assert_eq!(marker_rejection.status.code(), Some(5));
    assert!(marker_diagnostic.contains("inactive marker"));
    assert!(marker_diagnostic.contains("cargo-berth board --json"));
    assert!(!marker_diagnostic.contains("__reference-transaction"));
}

fn assert_reference_transaction_rejects_stale_session_mapping(session_repository: &TempDir) {
    let template = HISTORY_ASSERT_REFERENCE_TRANSACTION_REJECTS_STALE_SESSION_MAPPING_PREPARED;
    history_restore::restore(template, session_repository.path());
    let AssertReferenceTransactionRejectsStaleSessionMappingHistory { session_input } =
        recorded_history::read(session_repository.path());
    let session_id = "stale-reference-transaction-session";
    let session_rejection = run_private_hook_with_session(
        session_repository.path(),
        "prepared",
        &session_input,
        session_id,
    );
    let session_diagnostic = String::from_utf8_lossy(&session_rejection.stderr);
    assert_eq!(session_rejection.status.code(), Some(5));
    assert!(session_diagnostic.contains("inactive reservation"));
    assert!(session_diagnostic.contains("cargo-berth identity clear-session --json"));
    assert!(!session_diagnostic.contains("__reference-transaction"));
}

fn assert_reference_transaction_rejects_session_worktree_mismatch(mismatch_repository: &TempDir) {
    let template = HISTORY_ASSERT_REFERENCE_TRANSACTION_REJECTS_SESSION_WORKTREE_MISMATCH_PREPARED;
    history_restore::restore(template, mismatch_repository.path());
    let AssertReferenceTransactionRejectsSessionWorktreeMismatchHistory {
        second_root,
        mismatch_input,
    } = recorded_history::read(mismatch_repository.path());
    let mismatch_session = "foreign-reference-transaction-session";
    let mismatch_rejection =
        run_private_hook_with_session(&second_root, "prepared", &mismatch_input, mismatch_session);
    let mismatch_diagnostic = String::from_utf8_lossy(&mismatch_rejection.stderr);
    assert_eq!(mismatch_rejection.status.code(), Some(5));
    let holding_root = mismatch_repository
        .path()
        .canonicalize()
        .expect("canonical holder");
    let issuing_root = second_root.canonicalize().expect("canonical issuer");
    let mapping: serde_json::Value = serde_json::from_slice(
        &fs::read(holding_root.join(SESSION_MAPPING_PATH)).expect("session mapping should read"),
    )
    .expect("session mapping should decode");
    let mapped_id = mapping["identities"][mismatch_session]["reservation_id"]
        .as_str()
        .expect("mapped reservation");
    let holding_worktree_id = fixtures::checkout_files(&holding_root.join(".git"))
        .expect("holder files")
        .entry_id()
        .expect("holder worktree id");
    let issuing_git_dir = git_stdout(&issuing_root, &["rev-parse", "--absolute-git-dir"]);
    let issuing_worktree_id = fixtures::checkout_files(Path::new(&issuing_git_dir))
        .expect("issuer files")
        .entry_id()
        .expect("issuing worktree id");
    let holding_root = holding_root.display();
    let issuing_root = issuing_root.display();
    assert_eq!(
        mismatch_diagnostic,
        format!(
            "cargo-berth trunk gate: Reservation {mapped_id} for coordination run {THIRD_RUN} is active in {holding_root} ({}). This command ran in {issuing_root} ({}). Session key {mismatch_session:?} selects this reservation. This session works under the work name of {holding_root}. The step belongs to the work in {issuing_root}. Run the step from the session that has that work. For unit work, dispatch the step to the worker of that phase. Run `cargo-berth board --json` in that session to verify the reservation. No state changed.\n",
            holding_worktree_id.trim(),
            issuing_worktree_id.trim(),
        )
    );
}

/// The managed hook as a build before template fingerprints wrote it: identical but for the
/// two lines exporting the fingerprint.
fn hook_written_before_template_fingerprints(current: &str) -> String {
    let fingerprint_export = current
        .lines()
        .find(|line| line.starts_with(&format!("{TEMPLATE_ENVIRONMENT}=")))
        .expect("managed hook should export its template fingerprint");
    let outdated = current.replace(
        &format!("{fingerprint_export}\nexport {TEMPLATE_ENVIRONMENT}\n"),
        "",
    );
    assert!(!outdated.contains(TEMPLATE_ENVIRONMENT));
    outdated
}

/// A replacement changes the inode; an in-place write changes the modification time.
/// Link-count changes from other fixtures do not count as rewrites of this hook.
#[derive(Debug, Eq, PartialEq)]
struct HookFileIdentity {
    inode:            u64,
    modified_seconds: i64,
    modified_nanos:   i64,
}

impl HookFileIdentity {
    fn read(hook_path: &Path) -> Self {
        let metadata = fs::metadata(hook_path).expect("hook metadata should read");
        Self {
            inode:            metadata.ino(),
            modified_seconds: metadata.mtime(),
            modified_nanos:   metadata.mtime_nsec(),
        }
    }
}

enum DeferredGateCase {
    ObserveClosedStderr,
    EnforceEnteringReservations,
}

/// Leave the real rebase marker untouched until the caller enters one gate path.
fn pending_rebase_checkpoint_with_ordering_hold() -> DeferredPair {
    recorded_pending_pair(PENDING_ORDERED_REWRITE)
}

/// Two distinct cold subjects share one trunk target, with the ordered subject second.
struct DeferredRewriteGateFixture {
    pair:            DeferredPair,
    first_id:        String,
    blocked_old_tip: String,
}

fn two_pending_rewrites_with_ordering_hold() -> DeferredRewriteGateFixture {
    let pair = recorded_pending_pair(TWO_PENDING_ORDERED_REWRITES);
    let state: serde_json::Value = serde_json::from_slice(
        &fs::read(
            pair.repository
                .path()
                .join(".git/pending-rewrite-budget.json"),
        )
        .expect("rewrite budget should read"),
    )
    .expect("rewrite budget should decode");
    DeferredRewriteGateFixture {
        pair,
        first_id: state["first_id"]
            .as_str()
            .expect("first reservation should exist")
            .to_owned(),
        blocked_old_tip: state["blocked_old_tip"]
            .as_str()
            .expect("old protected tip should exist")
            .to_owned(),
    }
}

fn assert_second_rewrite_remains_deferred(fixture: &DeferredRewriteGateFixture) {
    let operations = read_journal(fixture.pair.repository.path());
    assert!(operations.iter().any(|event| event["op"] == "resnapshot" && event["reservation_id"] == fixture.first_id),
        "first distinct subject must consume the acceptance budget: {operations:?}");
    assert!(
        !operations.iter().any(|event| event["op"] == "resnapshot"
            && event["reservation_id"] == fixture.pair.blocked_id),
        "second subject must remain deferred so this tests partial projection: {operations:?}"
    );
    assert_eq!(
        git_stdout(
            fixture.pair.repository.path(),
            &[
                "rev-parse",
                &format!("refs/cargo-berth/reservations/{}", fixture.pair.blocked_id)
            ]
        ),
        fixture.blocked_old_tip
    );
    assert_eq!(pending_bypass_count(fixture.pair.repository.path()), 1);
}

/// Tie the one-use consumption and bypass audit to the checkpoint's issued permit.
fn assert_checkpoint_permit_audit(repository_root: &Path, reservation_id: &str) {
    assert_forced_permit_consumed(repository_root);
    let records = read_journal(repository_root);
    let issued = records
        .iter()
        .find(|event| event["op"] == "forced_integration_permit")
        .expect("forced integration should issue a permit");
    let consumed = records
        .iter()
        .find(|event| event["op"] == "consume_forced_integration_permit")
        .expect("committed integration should consume its permit");
    assert_eq!(issued["reservation_id"], reservation_id);
    assert_eq!(consumed["reservation_id"], reservation_id);
    assert_eq!(consumed["permit_id"], issued["permit_id"]);
    let audits = records
        .iter()
        .filter(|event| event["op"] == "bypass" && event["cause"]["kind"] == "forced_integration")
        .collect::<Vec<_>>();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0]["cause"]["permit_id"], issued["permit_id"]);
}

/// A successor carrying the old checkpoint still needs the rewritten trunk witness.
fn assert_prepared_gate_requires_the_settled_predecessor_witness() {
    let repository = HISTORY_SETTLED_PREDECESSOR_GATE.instantiate();
    let SettledPredecessorGateHistory {
        holder_id,
        blocked_id,
        input,
    } = recorded_history::read(repository.path());
    let root = repository.path();
    let first = run_private_hook(root, "prepared", &input);
    assert!(
        !first.status.success(),
        "gate admitted successor without the trunk witness"
    );
    let denial = String::from_utf8_lossy(&first.stderr);
    assert!(denial.contains(&holder_id), "{denial}");
    assert!(denial.contains(&blocked_id), "{denial}");
    assert!(
        journal_events(root, "release")
            .iter()
            .any(|event| event["reservation_id"] == holder_id),
        "actual-trunk settlement must commit even when the proposal is denied"
    );
    let board = run_berth(root, &["board", "--json"]);
    assert!(board.status.success());
    let repeated = run_private_hook(root, "prepared", &input);
    assert_eq!(repeated.status.code(), first.status.code());
    let repeated_denial = String::from_utf8_lossy(&repeated.stderr);
    assert!(repeated_denial.contains(&holder_id), "{repeated_denial}");
    assert!(repeated_denial.contains(&blocked_id), "{repeated_denial}");
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RawGitInvocation {
    arguments: Vec<String>,
}

#[derive(Clone, Copy)]
enum RawGitBehavior {
    PassThrough,
    RemoveAfterTargetHistory,
    FailPhaseDiff,
    FailOriginClassification,
}

impl RawGitBehavior {
    const fn as_str(self) -> &'static str {
        match self {
            Self::PassThrough => "pass_through",
            Self::RemoveAfterTargetHistory => "remove_after_target_history",
            Self::FailPhaseDiff => "fail_phase_diff",
            Self::FailOriginClassification => "fail_origin_classification",
        }
    }
}

struct ManagedHookSpy {
    phase_log: PathBuf,
    stdin_log: PathBuf,
}

#[derive(Clone, Copy)]
enum RebaseHookMode {
    FilteredBypass,
    FilteredLive,
}

fn prepared_gate_scoped_comparison_fixture() -> PreparedGateScopedComparisonFixture {
    let worktrees = tempdir().expect("worktree parent should exist");
    let repository = BEFORE_PREPARED_GATE_SCOPED_COMPARISON
        .instantiate_with_external_worktrees(worktrees.path());
    let PreparedGateComparisonState {
        reservation_ids,
        actual,
        proposed,
    } = recorded_history::read(repository.path());
    PreparedGateScopedComparisonFixture {
        repository,
        _worktrees: worktrees,
        reservation_ids,
        actual,
        proposed,
    }
}

fn assert_target_compared_each_reservation(
    fixture: &PreparedGateScopedComparisonFixture,
    target: &str,
) {
    let records = read_journal(fixture.repository.path())
        .into_iter()
        .filter(|record| {
            record["op"] == "scoped_patch_equivalence_checked" && record["target"] == target
        })
        .collect::<Vec<_>>();
    let mut compared_reservations = records
        .iter()
        .map(|record| {
            record["reservation_id"]
                .as_str()
                .expect("scoped comparison should identify its reservation")
                .to_owned()
        })
        .collect::<Vec<_>>();
    compared_reservations.sort();
    let mut expected_reservations = fixture.reservation_ids.clone();
    expected_reservations.sort();
    assert_eq!(compared_reservations, expected_reservations);
    assert!(
        records
            .iter()
            .all(|record| record["verdict"] == "integrated")
    );
}

fn staged_configuration_repository() -> TempDir { STAGED_CONFIGURATION_REPOSITORY.instantiate() }

fn scratch_repository() -> TempDir { SCRATCH_REPOSITORY.instantiate() }

#[derive(Clone, Copy)]
enum BypassedMergeIdentityEnvironment<'environment> {
    Inherited(&'environment str),
    Unset,
}

#[derive(Clone, Copy)]
enum HookCommandSearchPath<'environment> {
    Inherited,
    Explicit(&'environment OsStr),
}

fn update_main(
    repository_root: &Path,
    previous: &str,
    proposed: &str,
    release_valve: ReleaseValve,
) -> Output {
    update_branch(repository_root, "main", previous, proposed, release_valve)
}

fn pending_bypass_count(repository_root: &Path) -> usize {
    fs::read_dir(repository_root.join(".git"))
        .expect("common git directory should read")
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(PENDING_PREFIX))
        .count()
}

fn environment_bypass_record_count(repository_root: &Path) -> usize {
    journal_events(repository_root, "bypass").len()
}

fn pending_bypass_marker(repository_root: &Path) -> serde_json::Value {
    let marker_path = fs::read_dir(repository_root.join(".git"))
        .expect("common git directory should read")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(PENDING_PREFIX))
        })
        .expect("pending bypass marker should exist");
    let marker = fs::read(marker_path).expect("pending bypass marker should read");
    serde_json::from_slice(&marker).expect("pending bypass marker should contain valid JSON")
}

fn reference_exists(repository_root: &Path, reference: &str) -> bool {
    GIT.succeeds(
        repository_root,
        &["show-ref", "--verify", "--quiet", reference],
    )
}

fn board_reservation_snapshot<'board>(
    data: &'board serde_json::Value,
    reservation_id: &str,
) -> &'board serde_json::Value {
    ["ready_now", "unconstrained_reservations", "resolved"]
        .into_iter()
        .flat_map(|section| data[section]["entries"].as_array().into_iter().flatten())
        .map(|entry| entry.get("reservation").unwrap_or(entry))
        .find(|row| row["reservation_id"] == reservation_id)
        .expect("reservation should have a board row")
}

fn run_gate_with_blocked_mutation_lock(
    deadline_environment: &str,
    deadline: Duration,
) -> (Output, PathBuf) {
    let repository = HISTORY_LOCK_DEADLINE.instantiate();
    let gate_fixtures::LockDeadlineHistory { base, feature_head } =
        recorded_history::read(repository.path());
    let prepared = run_berth(repository.path(), &["board", "--json"]);
    assert!(
        prepared.status.success(),
        "fixture reconciliation failed: {}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(repository.path().join(LOCK_PATH))
        .expect("mutation lock should open");
    lock_file
        .try_lock()
        .expect("test should hold mutation lock");
    let ready_directory = tempdir().expect("lock readiness directory should exist");
    let ready_path = ready_directory.path().join("ready");
    // Measure from launch; the worker starts its deadline before reporting readiness.
    let started_at = Instant::now();
    let mut child = berth_command()
        .args(["__reference-transaction", "prepared", "refs/heads/main"])
        .current_dir(repository.path())
        .env(
            REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT,
            repository.path(),
        )
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env_remove(LOCK_CONTENTION_TOLERANCE_ENVIRONMENT)
        .env_remove(GATE_DEADLINE_ENVIRONMENT)
        .env(deadline_environment, deadline.as_millis().to_string())
        .env(MUTATION_LOCK_READY_ENVIRONMENT, &ready_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("contended private gate should start");
    child
        .stdin
        .take()
        .expect("private gate stdin should exist")
        .write_all(format!("{base} {feature_head} refs/heads/main\n").as_bytes())
        .expect("private gate stdin should write");
    while !ready_path.exists() && started_at.elapsed() < SCHEDULING_ALLOWANCE {
        thread::sleep(POLL_INTERVAL);
    }
    if !ready_path.exists() {
        child
            .kill()
            .expect("gate without a ready signal should stop");
        child.wait().expect("stopped gate should be reaped");
    }
    assert!(
        ready_path.exists(),
        "gate worker should report mutation lock contention"
    );
    let blocked = child
        .wait_with_output()
        .expect("private gate should finish");
    let elapsed = started_at.elapsed();
    assert_eq!(blocked.status.code(), Some(6));
    assert!(elapsed >= deadline, "gate returned too early: {elapsed:?}");
    assert!(
        elapsed < deadline + SCHEDULING_ALLOWANCE,
        "gate took too long: {elapsed:?}"
    );
    drop(lock_file);
    (
        blocked,
        repository
            .path()
            .canonicalize()
            .expect("repository root")
            .join(LOCK_PATH),
    )
}

fn run_installed_prepared_hook(repository_root: &Path, input: &str) -> Output {
    let mut child = Command::new(repository_root.join(HOOK_PATH))
        .arg("prepared")
        .current_dir(repository_root)
        .env(EXECUTABLE_ENVIRONMENT, BERTH_EXECUTABLE)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("installed hook should start");
    child
        .stdin
        .take()
        .expect("installed hook stdin")
        .write_all(input.as_bytes())
        .expect("installed hook input writes");
    child.wait_with_output().expect("installed hook finishes")
}

fn run_private_hook_with_session(
    repository_root: &Path,
    phase: &str,
    input: &str,
    session_id: &str,
) -> Output {
    let mut child = berth_command()
        .args(["__reference-transaction", phase, "refs/heads/main"])
        .current_dir(repository_root)
        .env(
            REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT,
            repository_root,
        )
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env(SESSION_ENVIRONMENT, session_id)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("private gate should start");
    child
        .stdin
        .take()
        .expect("private gate stdin should exist")
        .write_all(input.as_bytes())
        .expect("private gate stdin should write");
    child
        .wait_with_output()
        .expect("private gate should finish")
}

fn run_managed_hook_with_session(
    policy_repository_root: &Path,
    issuing_root: &Path,
    phase: &str,
    input: &str,
    session_id: &str,
) -> Output {
    let mut child = Command::new(policy_repository_root.join(HOOK_PATH))
        .arg(phase)
        .current_dir(issuing_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env(SESSION_ENVIRONMENT, session_id)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .env(EXECUTABLE_ENVIRONMENT, BERTH_EXECUTABLE)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("managed gate should start");
    child
        .stdin
        .take()
        .expect("managed gate stdin should exist")
        .write_all(input.as_bytes())
        .expect("managed gate stdin should write");
    child
        .wait_with_output()
        .expect("managed gate should finish")
}

fn run_hook_script(
    repository_root: &Path,
    phase: &str,
    input: &str,
    release_valve: ReleaseValve,
) -> Output {
    run_hook_at_path(
        &repository_root.join(HOOK_PATH),
        repository_root,
        phase,
        input.as_bytes(),
        release_valve,
        BypassedMergeIdentityEnvironment::Unset,
        HookCommandSearchPath::Inherited,
    )
}

fn run_hook_script_bytes(repository_root: &Path, phase: &str, input: &[u8]) -> Output {
    run_hook_at_path(
        &repository_root.join(HOOK_PATH),
        repository_root,
        phase,
        input,
        ReleaseValve::Unset,
        BypassedMergeIdentityEnvironment::Unset,
        HookCommandSearchPath::Inherited,
    )
}

fn run_hook_script_bytes_with_command_search_path(
    repository_root: &Path,
    phase: &str,
    input: &[u8],
    command_search_path: &OsStr,
) -> Output {
    run_hook_at_path(
        &repository_root.join(HOOK_PATH),
        repository_root,
        phase,
        input,
        ReleaseValve::Unset,
        BypassedMergeIdentityEnvironment::Unset,
        HookCommandSearchPath::Explicit(command_search_path),
    )
}

fn run_hook_script_with_bypassed_merge_identity(
    repository_root: &Path,
    phase: &str,
    input: &str,
    release_valve: ReleaseValve,
    bypassed_merge_identity: &str,
) -> Output {
    run_hook_at_path(
        &repository_root.join(HOOK_PATH),
        repository_root,
        phase,
        input.as_bytes(),
        release_valve,
        BypassedMergeIdentityEnvironment::Inherited(bypassed_merge_identity),
        HookCommandSearchPath::Inherited,
    )
}

fn run_hook_at_path(
    hook_path: &Path,
    repository_root: &Path,
    phase: &str,
    input: &[u8],
    release_valve: ReleaseValve,
    bypassed_merge_identity_environment: BypassedMergeIdentityEnvironment<'_>,
    command_search_path: HookCommandSearchPath<'_>,
) -> Output {
    let mut command = Command::new(hook_path);
    command
        .arg(phase)
        .current_dir(repository_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A hook run straight from its path skips the git invocation that would
        // otherwise name the binary under test, so it names it here. Left to its
        // own resolution the hook finds whatever `cargo install` last left on the
        // machine, and a test then passes or fails on that instead of on the code
        // it was compiled from. A fixture that pins the executable in the script
        // text still wins, because pinning replaces this variable's reader.
        .env(EXECUTABLE_ENVIRONMENT, BERTH_EXECUTABLE)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT);
    if release_valve == ReleaseValve::Set {
        command.env(BYPASS_ENVIRONMENT, "1");
    } else {
        command.env_remove(BYPASS_ENVIRONMENT);
    }
    match bypassed_merge_identity_environment {
        BypassedMergeIdentityEnvironment::Inherited(bypassed_merge_identity) => {
            command.env(BYPASSED_MERGE_IDENTITY_ENVIRONMENT, bypassed_merge_identity);
        },
        BypassedMergeIdentityEnvironment::Unset => {
            command.env_remove(BYPASSED_MERGE_IDENTITY_ENVIRONMENT);
        },
    }
    match command_search_path {
        HookCommandSearchPath::Inherited => {},
        HookCommandSearchPath::Explicit(path) => {
            command.env("PATH", path);
        },
    }
    let mut child = command.spawn().expect("managed hook should start");
    let input_result = child
        .stdin
        .take()
        .expect("managed hook stdin should exist")
        .write_all(input);
    if let Err(error) = input_result {
        // Ignored phases exit before reading stdin. The caller still checks
        // the hook's exit status and whether its worker was dispatched.
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe, "{error}");
    }
    child
        .wait_with_output()
        .expect("managed hook should finish")
}

fn post_commit_reservation_cardinality_trace(
    fixture: &PostCommitCellFixture,
    reservation_count: usize,
) -> Vec<RawGitInvocation> {
    let template = match reservation_count {
        1 => Some(HISTORY_POST_COMMIT_RESERVATION_CARDINALITY_TRACE_1),
        3 => Some(HISTORY_POST_COMMIT_RESERVATION_CARDINALITY_TRACE_3),
        _ => None,
    }
    .expect("the fixture table should contain this population");
    history_restore::restore(template, fixture.repository.path());
    let repository_root = fixture.repository.path();
    let PostCommitReservationCardinalityTraceHistory { subject_root } =
        recorded_history::read(repository_root);
    let subject_root = subject_root.as_path();
    let post_commit_hook = repository_root.join(".git/hooks/post-commit");
    let (output, invocations) =
        run_command_with_raw_git_trace(subject_root, post_commit_hook.as_os_str(), &[]);
    assert!(
        output.status.success(),
        "traced post-commit hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    invocations
}

fn post_commit_path_commit_cardinality_trace(
    fixture: &PostCommitCellFixture,
    path_count: usize,
    commit_count: usize,
) -> Vec<RawGitInvocation> {
    let template = match (path_count, commit_count) {
        (1, 1) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P1C1),
        (1, 2) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P1C2),
        (2, 1) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P2C1),
        (2, 2) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P2C2),
        (0, 0) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C0),
        (0, 1) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C1),
        (0, 2) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C2),
        (0, 14) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C14),
        (0, 100) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C100),
        (1, 0) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P1C0),
        (2, 0) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P2C0),
        (4, 0) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P4C0),
        (33, 0) => Some(HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P33C0),
        _ => None,
    }
    .expect("the fixture table should contain this population");
    history_restore::restore(template, fixture.repository.path());
    let repository_root = fixture.repository.path();
    let PostCommitPathCommitCardinalityTraceHistory { subject_root } =
        recorded_history::read(repository_root);
    let subject_root = subject_root.as_path();
    let post_commit_hook = repository_root.join(".git/hooks/post-commit");
    let (output, invocations) =
        run_command_with_raw_git_trace(subject_root, post_commit_hook.as_os_str(), &[]);
    assert!(
        output.status.success(),
        "traced post-commit hook failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    invocations
}

fn run_berth_with_raw_git_trace(
    repository_root: &Path,
    arguments: &[&str],
) -> (Output, Vec<RawGitInvocation>) {
    run_command_with_raw_git_behavior(
        repository_root,
        OsStr::new(env!("CARGO_BIN_EXE_cargo-berth")),
        arguments,
        RawGitBehavior::PassThrough,
    )
}

fn run_berth_with_raw_git_behavior(
    repository_root: &Path,
    arguments: &[&str],
    raw_git_behavior: RawGitBehavior,
) -> (Output, Vec<RawGitInvocation>) {
    run_command_with_raw_git_behavior(
        repository_root,
        OsStr::new(env!("CARGO_BIN_EXE_cargo-berth")),
        arguments,
        raw_git_behavior,
    )
}

fn run_command_with_raw_git_trace(
    repository_root: &Path,
    executable: &OsStr,
    arguments: &[&str],
) -> (Output, Vec<RawGitInvocation>) {
    run_command_with_raw_git_behavior(
        repository_root,
        executable,
        arguments,
        RawGitBehavior::PassThrough,
    )
}

fn run_command_with_raw_git_behavior(
    repository_root: &Path,
    executable: &OsStr,
    arguments: &[&str],
    raw_git_behavior: RawGitBehavior,
) -> (Output, Vec<RawGitInvocation>) {
    let directory = fixture_tempdir("raw-git-wrapper-");
    let wrapper_path = directory.path().join(GIT_BINARY);
    let trace_path = directory.path().join("raw-trace");
    fs::create_dir(&trace_path).expect("raw git trace directory should exist");
    DirectorySnapshot::write_shared_shell_script(&wrapper_path, RAW_TRACING_GIT_WRAPPER);
    let original_path = std::env::var_os("PATH").expect("test PATH should exist");
    let wrapped_path = match raw_git_behavior {
        RawGitBehavior::RemoveAfterTargetHistory => directory.path().as_os_str().to_owned(),
        RawGitBehavior::PassThrough
        | RawGitBehavior::FailPhaseDiff
        | RawGitBehavior::FailOriginClassification => std::env::join_paths(
            std::iter::once(directory.path().to_path_buf())
                .chain(std::env::split_paths(&original_path)),
        )
        .expect("wrapped PATH should join"),
    };
    let output = Command::new(executable)
        .args(arguments)
        .current_dir(repository_root)
        .env("PATH", wrapped_path)
        .env(RAW_GIT_BEHAVIOR_ENVIRONMENT, raw_git_behavior.as_str())
        .env(REAL_GIT_ENVIRONMENT, git_binary())
        .env(TRACE_ENVIRONMENT, &trace_path)
        .env(UTILITY_PATH_ENVIRONMENT, &original_path)
        // The traced command is a managed hook, or reaches one through the
        // wrapped git, and a hook resolves its own cargo-berth. The wrapped
        // search path still carries the machine's own, so without this the
        // trace counts whatever `cargo install` last left there.
        .env(EXECUTABLE_ENVIRONMENT, BERTH_EXECUTABLE)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .output()
        .expect("cargo-berth should run");
    let records = fs::read_dir(&trace_path)
        .expect("raw git trace should read")
        .map(|entry| {
            let entry = entry.expect("raw git trace record should list");
            let sequence = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<usize>().ok())
                .expect("raw git trace record should be named by its sequence number");
            let record =
                fs::read_to_string(entry.path()).expect("raw git trace record should read");
            (sequence, record)
        })
        .collect::<BTreeMap<_, _>>();
    assert!(
        records.keys().copied().eq(1..=records.len()),
        "raw git trace records should be numbered from one without a gap: {:?}",
        records.keys().collect::<Vec<_>>()
    );
    let invocations = records
        .into_values()
        .map(|record| RawGitInvocation {
            arguments: record.split('\u{1f}').map(str::to_owned).collect(),
        })
        .collect();
    (output, invocations)
}

fn run_berth_with_environment(
    repository_root: &Path,
    arguments: &[&str],
    name: &str,
    value: &str,
) -> Output {
    berth_command()
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(name, value)
        .output()
        .expect("cargo-berth should run")
}

fn run_berth_with_input_and_environment(
    repository_root: &Path,
    arguments: &[&str],
    input: &str,
    name: &str,
    value: &str,
    ceiling: &Path,
) -> Output {
    let mut child = berth_command()
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(name, value)
        .env("GIT_CEILING_DIRECTORIES", ceiling)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("cargo-berth should start");
    child
        .stdin
        .take()
        .expect("cargo-berth stdin should exist")
        .write_all(input.as_bytes())
        .expect("cargo-berth stdin should write");
    child.wait_with_output().expect("cargo-berth should finish")
}

/// Pin a managed hook to one binary in place of the resolution it performs when it runs.
///
/// The installed hook names no binary: it resolves `cargo-berth` at run time so a
/// hook outlives the build that wrote it. A test that needs a stub, a spy, or a
/// path that is deliberately absent replaces that resolution with a fixed answer.
fn pin_managed_hook_executable(installed: &str, executable: &Path) -> String {
    let resolution = format!("cargo_berth_executable=\"${{{EXECUTABLE_ENVIRONMENT}:-}}\"");
    let pinned = installed.replace(
        resolution.as_str(),
        &format!("cargo_berth_executable={}", shell_single_quoted(executable)),
    );
    assert_ne!(
        pinned, installed,
        "managed hook should carry its executable resolution"
    );
    pinned
}

fn replace_managed_hook_executable_with_spy(repository_root: &Path) -> ManagedHookSpy {
    let spy_path = repository_root.join(".git/cargo-berth-hook-spy");
    let phase_log = repository_root.join(".git/cargo-berth-hook-spy-phases");
    let stdin_log = repository_root.join(".git/cargo-berth-hook-spy-stdin");
    // The spy keeps the test's own `PATH`, so a hook run under a narrowed one still records.
    let script = format!(
        "#!/bin/sh\nPATH={}\nexport PATH\nprintf '%s\\n' \"$2\" >> {}\ncat >> {}\n",
        shell_single_quoted(Path::new(
            &std::env::var_os("PATH").expect("test PATH should exist")
        )),
        shell_single_quoted(&phase_log),
        shell_single_quoted(&stdin_log),
    );
    fs::write(&spy_path, script).expect("hook spy should write");
    let mut permissions = fs::metadata(&spy_path)
        .expect("hook spy metadata should read")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&spy_path, permissions).expect("hook spy should be executable");

    let hook_path = repository_root.join(HOOK_PATH);
    let installed = fs::read_to_string(&hook_path).expect("managed hook should read");
    let instrumented = pin_managed_hook_executable(&installed, &spy_path);
    write_private_hook(&hook_path, instrumented);

    ManagedHookSpy {
        phase_log,
        stdin_log,
    }
}

impl ManagedHookSpy {
    fn invoked_phases(&self) -> Vec<String> {
        fs::read_to_string(&self.phase_log)
            .expect("spy phase log should read")
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn prepared_trunk_update_hook_phases() -> Vec<String> {
    let template = HISTORY_PREPARED_TRUNK_UPDATE_HOOK_PHASES_READY;
    let repository = template.instantiate();
    let PreparedTrunkUpdateHookPhasesHistory { base, target } =
        recorded_history::read(repository.path());
    let spy = replace_managed_hook_executable_with_spy(repository.path());

    let updated = update_main(repository.path(), &base, &target, ReleaseValve::Unset);

    assert!(
        updated.status.success(),
        "prepared trunk update failed: {}",
        String::from_utf8_lossy(&updated.stderr)
    );
    spy.invoked_phases()
}

fn committed_feature_rebase_hook_phases() -> Vec<String> {
    let template = HISTORY_COMMITTED_FEATURE_REBASE_HOOK_PHASES_READY;
    let repository = template.instantiate();
    let CommittedFeatureRebaseHookPhasesHistory {} = recorded_history::read(repository.path());
    let spy = replace_managed_hook_executable_with_spy(repository.path());

    let rebased = git_output(repository.path(), &["rebase", "main"]);

    assert!(
        rebased.status.success(),
        "feature rebase failed: {}",
        String::from_utf8_lossy(&rebased.stderr)
    );
    spy.invoked_phases()
}

fn committed_forced_trunk_integration_hook_phases() -> Vec<String> {
    let worktrees = tempdir().expect("worktree parent should exist");
    let repository =
        HISTORY_FORCED_INTEGRATION_PHASES.instantiate_with_external_worktrees(worktrees.path());
    let ForcedIntegrationPhasesHistory {
        blocked_root,
        blocked_id,
        holder_id,
    } = recorded_history::read(repository.path());
    let deferred_pair = DeferredPair {
        repository,
        worktrees,
        blocked_root,
        blocked_id,
        holder_id,
    };
    let repository = &deferred_pair.repository;
    let phase_log = wrap_managed_hook_with_phase_log(repository.path());

    let integrated = run_berth(
        &deferred_pair.blocked_root,
        &[
            "integrate",
            &deferred_pair.blocked_id,
            "--force",
            "--why",
            "exercise forced integration dispatch",
            "--json",
        ],
    );

    assert!(
        integrated.status.success(),
        "forced integration failed: {}",
        String::from_utf8_lossy(&integrated.stdout)
    );
    assert_forced_permit_consumed(repository.path());
    let lifecycle = fs::read_to_string(phase_log)
        .expect("forced-integration phase log should read")
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(lifecycle, ["preparing", "prepared", "committed"]);
    lifecycle
        .into_iter()
        .filter(|phase| phase != "preparing")
        .collect()
}

fn wrap_managed_hook_with_phase_log(repository_root: &Path) -> PathBuf {
    let hook_path = repository_root.join(HOOK_PATH);
    let original_hook_path = repository_root.join(".git/hooks/reference-transaction.original");
    fs::copy(&hook_path, &original_hook_path).expect("managed hook should copy");
    let phase_log = repository_root.join(".git/reference-transaction-phases.log");
    let wrapper = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$1\" >> {}\nexec {} \"$@\"\n",
        shell_single_quoted(&phase_log),
        shell_single_quoted(&original_hook_path),
    );
    write_private_hook(&hook_path, wrapper);
    let mut permissions = fs::metadata(&hook_path)
        .expect("managed hook wrapper metadata should read")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&hook_path, permissions)
        .expect("managed hook wrapper should be executable");
    phase_log
}

fn trace_retention_ref_reconciliation(
    reservation_count: usize,
    pass: RetentionRefPass,
) -> Vec<RawGitInvocation> {
    let template = match (reservation_count, pass) {
        (1, RetentionRefPass::RepairOnly) => {
            Some(HISTORY_TRACE_RETENTION_REF_RECONCILIATION_REPAIR_1)
        },
        (3, RetentionRefPass::RepairOnly) => {
            Some(HISTORY_TRACE_RETENTION_REF_RECONCILIATION_REPAIR_3)
        },
        (1, RetentionRefPass::DeletionOnly) => {
            Some(HISTORY_TRACE_RETENTION_REF_RECONCILIATION_DELETE_1)
        },
        (3, RetentionRefPass::DeletionOnly) => {
            Some(HISTORY_TRACE_RETENTION_REF_RECONCILIATION_DELETE_3)
        },
        _ => None,
    }
    .expect("the fixture table should contain this population");
    let repository = template.instantiate();
    let TraceRetentionRefReconciliationHistory {
        reservation_ids,
        sentinel_log,
    } = recorded_history::read(repository.path());
    let (output, invocations) =
        run_berth_with_raw_git_trace(repository.path(), &["board", "--json"]);
    assert!(
        output.status.success(),
        "traced reconciliation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for reservation_id in &reservation_ids {
        assert_eq!(
            reference_exists(
                repository.path(),
                &format!("refs/cargo-berth/reservations/{reservation_id}")
            ),
            matches!(pass, RetentionRefPass::RepairOnly),
        );
    }
    assert!(!sentinel_log.exists());
    invocations
}

fn assert_one_suppressed_ref_transaction(invocations: &[RawGitInvocation]) {
    let transactions = invocations
        .iter()
        .filter(|invocation| {
            invocation
                .arguments
                .iter()
                .any(|argument| argument == "update-ref")
        })
        .collect::<Vec<_>>();
    assert_eq!(transactions.len(), 1, "raw git trace: {invocations:#?}");
    assert_eq!(
        transactions[0].arguments,
        ["git", "--no-optional-locks", "update-ref", "--stdin"]
    );
}

fn assert_same_git_invocation_sequence(left: &[RawGitInvocation], right: &[RawGitInvocation]) {
    assert_eq!(left.len(), right.len(), "left={left:#?}\nright={right:#?}");
    for (left_invocation, right_invocation) in normalized_git_invocations(left)
        .into_iter()
        .zip(normalized_git_invocations(right))
    {
        assert_eq!(
            left_invocation.arguments.len(),
            right_invocation.arguments.len(),
            "left={left:#?}\nright={right:#?}"
        );
        for (left_argument, right_argument) in left_invocation
            .arguments
            .iter()
            .zip(&right_invocation.arguments)
        {
            assert!(
                left_argument == right_argument
                    || (is_full_git_object_id(left_argument)
                        && is_full_git_object_id(right_argument)),
                "left={left:#?}\nright={right:#?}"
            );
        }
    }
}

fn normalized_git_invocations(invocations: &[RawGitInvocation]) -> Vec<&RawGitInvocation> {
    let mut invocations = invocations.iter().collect::<Vec<_>>();
    let concurrent_startup_reads = invocations
        .iter()
        .take(3)
        .take_while(|invocation| {
            matches!(
                raw_git_command(invocation),
                Some("cat-file" | "config" | "rev-list" | "status" | "worktree")
            )
        })
        .count();
    if concurrent_startup_reads >= 2 {
        invocations[..concurrent_startup_reads]
            .sort_by(|left, right| left.arguments.cmp(&right.arguments));
    }
    invocations
}

fn assert_same_git_process_multiset(left: &[RawGitInvocation], right: &[RawGitInvocation]) {
    assert_eq!(left.len(), right.len(), "left={left:#?}\nright={right:#?}");
    assert_eq!(
        canonical_git_command_multiset(left),
        canonical_git_command_multiset(right),
        "left={left:#?}\nright={right:#?}"
    );
}

fn canonical_git_command_multiset(invocations: &[RawGitInvocation]) -> Vec<String> {
    let mut sequence = raw_git_command_sequence(invocations);
    sequence.sort();
    sequence
}

fn git_command_count(invocations: &[RawGitInvocation], command: &str) -> usize {
    invocations
        .iter()
        .filter(|invocation| raw_git_command(invocation) == Some(command))
        .count()
}

fn raw_git_command_sequence(invocations: &[RawGitInvocation]) -> Vec<String> {
    invocations
        .iter()
        .filter_map(raw_git_command)
        .map(str::to_owned)
        .collect()
}

fn raw_git_command(invocation: &RawGitInvocation) -> Option<&str> {
    let mut arguments = invocation.arguments.iter().skip(1);
    loop {
        match arguments.next().map(String::as_str) {
            Some("--no-optional-locks") => {},
            Some("-c") => {
                let _ = arguments.next();
            },
            command => return command,
        }
    }
}

fn is_full_git_object_id(argument: &str) -> bool {
    matches!(argument.len(), 40 | 64) && argument.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn run_three_commit_rebase_sample(
    repository_root: &Path,
    source_tip: &str,
    hook_mode: RebaseHookMode,
) {
    git(
        repository_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "branch",
            "--force",
            "rebase-trial",
            source_tip,
        ],
    );
    git(
        repository_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "checkout",
            "--quiet",
            "rebase-trial",
        ],
    );
    let mut command = git_command(BERTH_EXECUTABLE);
    command.arg("--no-optional-locks");
    command
        .args(["rebase", "main"])
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT);
    if matches!(hook_mode, RebaseHookMode::FilteredBypass) {
        command.env(BYPASS_ENVIRONMENT, "1");
    }
    let rebased = command.output().expect("three-commit rebase should run");
    assert!(
        rebased.status.success(),
        "three-commit rebase failed: {}",
        String::from_utf8_lossy(&rebased.stderr)
    );
    git(
        repository_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "checkout",
            "--quiet",
            "main",
        ],
    );
}

fn assert_integration_identity_rejection(
    envelope: &serde_json::Value,
    expected_kind: &str,
    expected_action_kinds: &[&str],
) {
    assert_eq!(envelope["payload"]["kind"], "integrate");
    assert_eq!(envelope["payload"]["data"]["status"], "rejected");
    assert_eq!(envelope["payload"]["data"]["reason"]["kind"], expected_kind);
    let actions = envelope["payload"]["data"]["reason"]["recovery_actions"]
        .as_array()
        .expect("identity rejection should carry recovery actions");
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

fn run_berth_with_session_and_run(
    repository_root: &Path,
    arguments: &[&str],
    session_id: &str,
    coordination_run_id: &str,
) -> Output {
    berth_command()
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env(RUN_ENVIRONMENT, coordination_run_id)
        .env(SESSION_ENVIRONMENT, session_id)
        .output()
        .expect("cargo-berth should run")
}

fn git_output(repository_root: &Path, arguments: &[&str]) -> Output {
    GIT.output(repository_root, arguments)
}

fn commit_with_head_tree(repository_root: &Path, parent: &str, message: &str) -> String {
    git_stdout(
        repository_root,
        &["commit-tree", "HEAD^{tree}", "-p", parent, "-m", message],
    )
}

/// Run git with exactly one session variable set, as a harness session's own git command.
///
/// Every other session and run variable is cleared first, so neither this process's
/// environment nor a fixture's reaches the hooks git runs.
fn git_output_with_session(
    repository_root: &Path,
    arguments: &[&str],
    session_environment: &str,
    session_id: &str,
) -> Output {
    git_command(BERTH_EXECUTABLE)
        .arg("--no-optional-locks")
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .env(session_environment, session_id)
        .output()
        .expect("git should run")
}

fn git_binary() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("test PATH should exist"))
        .map(|directory| directory.join(GIT_BINARY))
        .find(|candidate| candidate.is_file())
        .expect("git should exist on PATH")
}

/// Every file under `git_directory` apart from git's own records of commits, refs and `HEAD`,
/// and its `rerere` record `MERGE_RR`.
fn berth_state(git_directory: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let git_record = |path: &Path| {
        ["COMMIT_EDITMSG", "HEAD", "MERGE_RR", "ORIG_HEAD", "index"]
            .iter()
            .any(|record| path == Path::new(record))
            || ["logs", "objects", "refs"]
                .iter()
                .any(|records| path.starts_with(records))
    };
    files_under(git_directory)
        .into_iter()
        .filter(|(path, _)| !git_record(path))
        .collect()
}

/// The paths whose contents differ between `before` and `after`, or that only one holds.
fn changed_paths(
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
) -> Vec<PathBuf> {
    before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect()
}

/// Every file under `root`, keyed by its path relative to `root`.
fn files_under(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory).expect("directory should read") {
            let path = entry.expect("directory entry should read").path();
            if path.is_dir() {
                directories.push(path);
            } else {
                let contents = fs::read(&path).expect("file should read");
                files.insert(
                    path.strip_prefix(root)
                        .expect("entry should lie under its root")
                        .to_path_buf(),
                    contents,
                );
            }
        }
    }
    files
}

fn assert_enrollment_gate_decision(
    root: &Path,
    mode: &str,
    base: &str,
    integrated: &Output,
    other_reservation: &str,
) {
    let envelope = json_output(integrated);
    let data = &envelope["payload"]["data"];
    if mode == "observe" {
        assert!(integrated.status.success(), "{envelope}");
        assert_eq!(data["gate"]["kind"], "observed");
        assert_eq!(
            data["gate"]["violations"][0]["holds"][0]["kind"],
            "deferred_overlap"
        );
        assert_ne!(git_stdout(root, &["rev-parse", "main"]), base);
    } else {
        assert_eq!(integrated.status.code(), Some(2), "{envelope}");
        assert_eq!(envelope["status"], "blocked_by_ordering");
        assert_eq!(
            data["violations"][0]["holds"][0]["kind"],
            "deferred_overlap"
        );
        assert_eq!(
            envelope["blocked_by"],
            serde_json::json!([other_reservation])
        );
        assert_eq!(git_stdout(root, &["rev-parse", "main"]), base);
    }
}

/// Keep the external worktree layout used by the original hooked history.
fn recorded_pending_pair(template: LedgerTemplate) -> DeferredPair {
    let repository = template.instantiate();
    let root = fs::canonicalize(repository.path()).expect("main root should resolve");
    let embedded = root.join(".git/fixture-worktrees");
    let worktrees = tempdir().expect("worktree parent should exist");
    let external = fs::canonicalize(worktrees.path()).expect("worktree parent should resolve");
    let mut linked = DirectorySnapshot::capture(&embedded);
    fs::remove_dir_all(&embedded).expect("embedded checkouts should move outside the repository");
    let mut main = DirectorySnapshot::capture(&root);
    for snapshot in [&mut main, &mut linked] {
        drop(snapshot.replace_text(&embedded.to_string_lossy(), &external.to_string_lossy()));
    }
    main.restore(&root);
    linked.restore(&external);
    let DeferredPairIds {
        blocked_id,
        holder_id,
    } = gate_fixtures::pair_ids(&root);
    DeferredPair {
        repository,
        blocked_root: external.join("pair-blocked"),
        worktrees,
        blocked_id,
        holder_id,
    }
}

#[test]
fn trunk_upstream_contains_held_tip_observes_ordering_without_a_permit() {
    let pair = trunk_upstream_ordered_pair();
    let root = pair.repository.root();
    configure_trunk_upstream(root, &pair.successor_tip);
    let moved = git_command(BERTH_EXECUTABLE)
        .args(["merge", "--ff-only", "origin/main"])
        .current_dir(root)
        .env_remove(BYPASS_ENVIRONMENT)
        .output()
        .expect("fast-forward should run");
    assert_success(&moved);
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), pair.successor_tip);
    assert!(
        String::from_utf8_lossy(&moved.stderr)
            .contains(OBSERVED_TRUNK_UPDATE_OF_ONE_HELD_RESERVATION),
        "held reservation should be observed: {moved:?}"
    );
    let journal = journal_text(root);
    assert!(!journal.contains("\"op\":\"forced_integration_permit\""));
    assert!(!journal.contains("\"op\":\"consume_forced_integration_permit\""));
}

#[test]
fn trunk_upstream_contains_an_ancestor_held_tip_observes_ordering() {
    let pair = trunk_upstream_ordered_pair();
    let root = pair.repository.root();
    let tree = git_stdout(
        root,
        &["rev-parse", &format!("{}^{{tree}}", pair.successor_tip)],
    );
    let upstream = git_stdout(
        root,
        &[
            "commit-tree",
            &tree,
            "-p",
            &pair.successor_tip,
            "-m",
            "upstream later commit",
        ],
    );
    configure_trunk_upstream(root, &upstream);
    let moved = propose_trunk(root, &pair.integration_before, &pair.successor_tip);
    assert_success(&moved);
    assert!(
        String::from_utf8_lossy(&moved.stderr)
            .contains(OBSERVED_TRUNK_UPDATE_OF_ONE_HELD_RESERVATION)
    );
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), pair.successor_tip);
}

#[test]
fn trunk_upstream_without_held_tip_still_refuses_ordering() {
    let pair = trunk_upstream_ordered_pair();
    configure_trunk_upstream(pair.repository.root(), &pair.predecessor_tip);
    assert_trunk_ordering_refused(&pair);
}

#[test]
fn trunk_upstream_with_a_missing_ref_still_refuses_ordering() {
    let pair = trunk_upstream_ordered_pair();
    configure_trunk_upstream(pair.repository.root(), &pair.successor_tip);
    git(
        pair.repository.root(),
        &["update-ref", "-d", "refs/remotes/origin/main"],
    );
    assert_trunk_ordering_refused(&pair);
}

#[test]
fn non_trunk_upstream_contains_held_tip_still_refuses_ordering() {
    let pair = trunk_upstream_ordered_pair();
    let root = pair.repository.root();
    configure_trunk_upstream(root, &pair.successor_tip);
    git(root, &["config", "branch.integration.remote", "origin"]);
    git(
        root,
        &["config", "branch.integration.merge", "refs/heads/main"],
    );
    assert_pair_ordering_refused(&pair, "integration");
}

#[test]
fn trunk_without_upstream_still_refuses_ordering() {
    assert_trunk_ordering_refused(&trunk_upstream_ordered_pair());
}

#[cfg(unix)]
#[test]
fn listed_target_in_repository_path_with_backslash_is_gated() {
    let repository = tempfile::Builder::new()
        .prefix("repo\\tx")
        .tempdir()
        .expect("backslash fixture should exist");
    history_restore::restore(
        BEFORE_LISTED_TARGET_IN_REPOSITORY_PATH_WITH_BACKSLASH_IS_GATED,
        repository.path(),
    );
    let ListedTargetInRepositoryPathWithBackslashIsGatedState {
        successor_id,
        before,
        after,
    } = recorded_history::read(repository.path());
    let denied = propose_branch(repository.path(), "integration", &before, &after);
    assert!(
        !denied.status.success(),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );
    assert!(String::from_utf8_lossy(&denied.stderr).contains(&successor_id));
}

#[test]
fn trunk_gate_checks_successor_recorded_against_another_target() {
    let pair = main_predecessor_integration_successor();
    set_gate_mode(pair.repository.root(), "enforce");
    let denied = propose_trunk(
        pair.repository.root(),
        &pair.main_before,
        &pair.successor_tip,
    );
    let denial = String::from_utf8_lossy(&denied.stderr);
    assert!(!denied.status.success(), "{denial}");
    assert!(denial.contains(&pair.successor_id), "{denial}");
    let landed = propose_trunk(
        pair.repository.root(),
        &pair.main_before,
        &pair.predecessor_tip,
    );
    assert!(
        landed.status.success(),
        "{}",
        String::from_utf8_lossy(&landed.stderr)
    );
    pair.repository.git(
        &pair.successor,
        &["merge", "-s", "ours", "--no-edit", "main"],
    );
    let incorporated = pair
        .repository
        .git_stdout(&pair.successor, &["rev-parse", "HEAD"]);
    let allowed = propose_trunk(pair.repository.root(), &pair.predecessor_tip, &incorporated);
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
}

#[test]
fn cross_target_main_predecessor_recovery_prescribes_integrate() {
    let pair = main_predecessor_integration_successor();
    set_gate_mode(pair.repository.root(), "enforce");
    let denied = propose_branch(
        pair.repository.root(),
        "integration",
        &pair.integration_before,
        &pair.successor_tip,
    );
    let denial = String::from_utf8_lossy(&denied.stderr);
    assert!(!denied.status.success(), "{denial}");
    assert!(
        denial.contains(&format!(
            "run cargo-berth integrate {}",
            pair.predecessor_id
        )),
        "{denial}"
    );
    assert!(!denial.contains("land main on main"), "{denial}");
}

#[test]
fn renamed_trunk_refusal_names_its_branch() {
    let repository = IntegrationRepository::from_recorded_template(
        BEFORE_RENAMED_TRUNK_REFUSAL_NAMES_ITS_BRANCH,
    );
    let RenamedTrunkRefusalNamesItsBranchState { before, after } =
        recorded_history::read(repository.root());
    let denied = propose_branch(repository.root(), "develop", &before, &after);
    assert!(
        !denied.status.success(),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );
    assert!(String::from_utf8_lossy(&denied.stderr).contains("cannot enter develop"));
}

#[test]
fn reinitialization_clears_gate_targets() {
    let repository = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repository.lane("reset-target", "integration");
    write_file(&lane, "held.txt", "held\n");
    assert_success(&repository.claim(&lane, "file:held.txt", FIRST_RUN, Some("integration")));
    assert_eq!(gate_targets(repository.root()), ["refs/heads/integration"]);
    assert_success(&repository.run(
        repository.root(),
        &["init", "--reinitialize-after-review", "--json"],
    ));
    assert_eq!(gate_targets(repository.root()), [] as [String; 0]);
}

#[test]
fn committed_hook_skips_unlisted_fast_forward_before_journal_replay() {
    let repository = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let listed_lane = repository.lane("listed-source", "integration");
    write_file(&listed_lane, "listed.txt", "listed\n");
    assert_success(&repository.claim(
        &listed_lane,
        "file:listed.txt",
        FIRST_RUN,
        Some("integration"),
    ));
    let lane = repository.lane("ordinary-lane", "integration");
    let before = repository.git_stdout(&lane, &["rev-parse", "HEAD"]);
    repository.commit_file(&lane, "ordinary.txt", "ordinary\n", "ordinary work");
    let after = repository.git_stdout(&lane, &["rev-parse", "HEAD"]);
    let integration_before =
        repository.git_stdout(repository.root(), &["rev-parse", "integration"]);
    repository.git(
        &repository.integration,
        &["commit", "--allow-empty", "--quiet", "-m", "listed work"],
    );
    let integration_after = repository.git_stdout(repository.root(), &["rev-parse", "integration"]);
    let mut journal = OpenOptions::new()
        .append(true)
        .open(repository.root().join(JOURNAL_PATH))
        .expect("journal opens for corruption");
    journal.write_all(b"{}\n").expect("corrupt record writes");
    let ordinary = run_private_hook(
        repository.root(),
        "committed",
        &format!("{before} {after} refs/heads/ordinary-lane\n"),
    );
    assert!(
        ordinary.status.success(),
        "{}",
        String::from_utf8_lossy(&ordinary.stderr)
    );
    assert!(
        ordinary.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&ordinary.stderr)
    );
    let listed = run_private_hook(
        repository.root(),
        "committed",
        &format!("{integration_before} {integration_after} refs/heads/integration\n"),
    );
    assert!(
        !listed.stderr.is_empty(),
        "listed target should report journal corruption"
    );
    assert!(
        String::from_utf8_lossy(&listed.stderr).contains("journal"),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
}

#[test]
fn gate_targets_tracks_live_recorded_targets_and_default_is_empty() {
    let default = initialized_repository();
    assert_eq!(gate_targets(default.path()), [] as [String; 0]);
    let repository = IntegrationRepository::from_recorded_template(HISTORY_LISTED_TARGET);
    let ListedTargetHistory { lane, id } = recorded_history::read(repository.root());
    assert_eq!(gate_targets(repository.root()), ["refs/heads/integration"]);
    fs::write(
        repository.root().join(GATE_TARGETS_PATH),
        "refs/heads/stale\n",
    )
    .expect("stale filter writes");
    assert_success(&repository.run(repository.root(), &["board", "--json"]));
    assert_eq!(gate_targets(repository.root()), ["refs/heads/integration"]);
    repository.commit_file(&lane, "listed.txt", "listed\n", "listed work");
    assert_reservation_open(&repository.run(&lane, &["release", &id, "--json"]));
    repository.merge_fast_forward("target-list-lane");
    assert_success(&repository.run(repository.root(), &["board", "--json"]));
    assert_eq!(gate_targets(repository.root()), [] as [String; 0]);
}

#[test]
fn target_gate_rejects_successor_until_predecessor_lands_on_target() {
    let repository = gate_retry_repository(ORDERED_SUCCESSOR_RETRY, GateRetrySource::current());
    let pair: ordered_target_pair_template::TargetPairWitnesses = serde_json::from_slice(
        &fs::read(
            repository
                .path()
                .join(ordered_target_pair_template::WITNESSES),
        )
        .expect("target pair witnesses should read"),
    )
    .expect("target pair witnesses should decode");
    let observations: TargetGateRetry = recorded_history::read(repository.path());
    assert_ne!(
        observations.refusal.exit_code,
        Some(0),
        "successor entered integration before A"
    );
    let text = &observations.refusal.diagnostic;
    assert!(
        text.contains(&format!(
            "Reservation {} cannot enter integration while its integration order is held",
            pair.successor_id
        )),
        "{text}"
    );
    assert!(text.contains("integration"), "{text}");
    assert!(text.contains(&pair.predecessor_id), "{text}");
    assert!(text.contains(&pair.successor_id), "{text}");
    assert_eq!(
        observations.integration_after_refusal,
        pair.integration_before
    );
    assert_target_accepts_landed_predecessor(&observations);
}

/// `default_answer = "first_ready"` records an override, so the target gate holds neither lane:
/// the requester lands first, then the holder lands after merging that work in.
#[test]
fn target_gate_holds_neither_lane_after_a_default_answered_overlap() {
    let repository = IntegrationRepository::from_recorded_template(
        BEFORE_TARGET_GATE_HOLDS_NEITHER_LANE_AFTER_A_DEFAULT_ANSWERED_OVERLAP,
    );
    let TargetGateHoldsNeitherLaneAfterADefaultAnsweredOverlapState {
        holder,
        integration_before,
        requester_tip,
        ..
    } = recorded_history::read(repository.root());
    let requester_first = propose_branch(
        repository.root(),
        "integration",
        &integration_before,
        &requester_tip,
    );
    assert!(
        requester_first.status.success(),
        "{}",
        String::from_utf8_lossy(&requester_first.stderr)
    );
    repository.git(&holder, &["merge", "-s", "ours", "--no-edit", "target-b"]);
    let holder_tip = repository.git_stdout(&holder, &["rev-parse", "HEAD"]);
    let holder_second = propose_branch(
        repository.root(),
        "integration",
        &requester_tip,
        &holder_tip,
    );
    assert!(
        holder_second.status.success(),
        "{}",
        String::from_utf8_lossy(&holder_second.stderr)
    );
}

/// `sequence` orders a pair that `default_answer = "first_ready"` answered with an override: the
/// requester's update is refused until the holder lands, then admitted.
#[test]
fn target_gate_holds_a_default_answered_requester_that_sequence_orders() {
    let repository =
        gate_retry_repository(DEFAULT_ANSWERED_SUCCESSOR_RETRY, GateRetrySource::current());
    let root = repository.path();
    let state: gate_templates::DefaultAnswerGateState = serde_json::from_slice(
        &fs::read(root.join(gate_templates::DEFAULT_ANSWER_STATE))
            .expect("default answer state should read"),
    )
    .expect("default answer state should decode");
    let observations: TargetGateRetry = recorded_history::read(root);
    assert_ne!(
        observations.refusal.exit_code,
        Some(0),
        "requester entered integration before the holder"
    );
    let text = &observations.refusal.diagnostic;
    assert!(text.contains(&state.holder_id), "{text}");
    assert_eq!(
        observations.integration_after_refusal,
        state.integration_before
    );
    assert_target_accepts_landed_predecessor(&observations);
}

#[derive(Clone, Copy)]
enum GateRetrySource {
    Nextest,
    Standalone,
}

impl GateRetrySource {
    fn current() -> Self {
        if std::env::var_os("NEXTEST_RUN_ID").is_some()
            && std::env::var_os("CARGO_BERTH_PREBUILT_TEMPLATES").is_some()
        {
            Self::Nextest
        } else {
            Self::Standalone
        }
    }
}

fn gate_retry_repository(template: LedgerTemplate, source: GateRetrySource) -> TempDir {
    match source {
        GateRetrySource::Nextest => template.instantiate(),
        GateRetrySource::Standalone => {
            let repository = fixture_tempdir("gate-retry-");
            let root = fs::canonicalize(repository.path())
                .expect("standalone gate retry directory should resolve");
            (template.repository.build)(&root);
            repository
        },
    }
}

#[test]
fn standalone_gate_retry_builds_a_fresh_observation() {
    const OBSERVATION: &str = "gate-probe";
    let template = recorded_history::template("standalone-gate-retry-probe", |root| {
        fs::write(root.join(OBSERVATION), uuid::Uuid::now_v7().to_string())
            .expect("observation should record");
    });
    let cached = template.instantiate();
    let fresh = gate_retry_repository(template, GateRetrySource::Standalone);
    let read_observation =
        |root: &Path| fs::read_to_string(root.join(OBSERVATION)).expect("observation should read");
    assert_ne!(
        read_observation(cached.path()),
        read_observation(fresh.path())
    );
}

fn assert_target_accepts_landed_predecessor(observations: &TargetGateRetry) {
    let retry = observations
        .retry
        .as_ref()
        .expect("the refused update should be retried");
    assert_eq!(retry.exit_code, Some(0), "{}", retry.diagnostic);
}

/// `sequence` orders two live reservations that no answer joins, and the edge covers the
/// predecessor's reserved scopes.
#[test]
fn target_gate_holds_the_successor_of_an_unanswered_sequenced_pair() {
    let repository = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let predecessor = repository.lane("target-a", "integration");
    let successor = repository.lane("target-b", "integration");
    let integration_before =
        repository.git_stdout(repository.root(), &["rev-parse", "integration"]);
    write_file(&predecessor, "rename.txt", "A\n");
    let predecessor_claim = repository.claim(
        &predecessor,
        "file:rename.txt",
        FIRST_RUN,
        Some("integration"),
    );
    assert_success(&predecessor_claim);
    let predecessor_id = claim_id(&predecessor_claim);
    write_file(&successor, "ready.txt", "B\n");
    let successor_claim = repository.claim(
        &successor,
        "file:ready.txt",
        SECOND_RUN,
        Some("integration"),
    );
    assert_success(&successor_claim);
    let successor_id = claim_id(&successor_claim);

    let sequenced = repository.sequence(
        &predecessor_id,
        &successor_id,
        "hold the ready lane behind the rename",
    );
    assert_success(&sequenced);
    let edge = &json(&sequenced)["payload"]["data"]["edge"];
    assert_eq!(edge["declaration"], "sequence");
    assert_eq!(edge["scopes"][0]["path"], "rename.txt");
    repository.commit_file(&successor, "ready.txt", "B\n", "B work");
    let successor_tip = repository.git_stdout(&successor, &["rev-parse", "HEAD"]);
    set_gate_mode(repository.root(), "enforce");

    let denied = propose_branch(
        repository.root(),
        "integration",
        &integration_before,
        &successor_tip,
    );
    assert!(
        !denied.status.success(),
        "successor entered integration before the predecessor"
    );
    let text = String::from_utf8_lossy(&denied.stderr);
    assert!(text.contains(&predecessor_id), "{text}");
    assert!(text.contains(&successor_id), "{text}");
}

#[test]
fn listed_target_recreation_is_gated_at_its_proposed_tip() {
    let pair = target_pair(false);
    pair.repository.remove_integration_branch();
    assert_eq!(
        gate_targets(pair.repository.root()),
        ["refs/heads/integration"]
    );
    set_gate_mode(pair.repository.root(), "enforce");
    let absent = "0000000000000000000000000000000000000000";
    let denied = propose_branch(
        pair.repository.root(),
        "integration",
        absent,
        &pair.successor_tip,
    );
    assert!(
        !denied.status.success(),
        "recreated target entered B before A"
    );
    let text = String::from_utf8_lossy(&denied.stderr);
    assert!(text.contains(&pair.predecessor_id), "{text}");
    assert!(text.contains(&pair.successor_id), "{text}");
    let admitted = propose_branch(
        pair.repository.root(),
        "integration",
        absent,
        &pair.predecessor_tip,
    );
    assert!(
        admitted.status.success(),
        "{}",
        String::from_utf8_lossy(&admitted.stderr)
    );
}

/// Git gives the hook no old commit for these commands. The gate reads the present commit of the
/// branch, so the work that the branch already has does not enter again.
#[test]
fn a_move_without_an_old_commit_enters_only_the_new_commits() {
    let pair = target_pair(false);
    let root = pair.repository.root();
    let integration = &pair.repository.integration;
    let landed = &pair.successor_tip;
    let later = commit_with_head_tree(integration, landed, "later");
    set_gate_mode(root, "enforce");
    GIT.run_without_hooks(integration, ["switch", "--quiet", "--detach"]);
    for command in [
        ["update-ref", "refs/heads/integration", &later].as_slice(),
        &["branch", "--force", "integration", &later],
        &["checkout", "--quiet", "-B", "integration", &later],
    ] {
        GIT.run_without_hooks(root, ["update-ref", "refs/heads/integration", landed]);
        let moved = git_output(integration, command);
        assert!(
            moved.status.success(),
            "{command:?}: {}",
            String::from_utf8_lossy(&moved.stderr)
        );
        assert_eq!(git_stdout(root, &["rev-parse", "integration"]), later);
    }
}

/// Without an old commit from Git, the gate still refuses work that the branch does not have.
#[test]
fn a_move_without_an_old_commit_still_holds_an_ordered_successor() {
    assert_successor_held_without_an_old_commit(&target_pair(false));
}

#[test]
fn a_new_branch_without_an_old_commit_cannot_take_held_work_from_another_branch() {
    let pair = target_pair(false);
    pair.repository.remove_integration_branch();
    let root = pair.repository.root();
    GIT.run_without_hooks(
        root,
        [
            "update-ref",
            "refs/heads/refs/heads/integration",
            &pair.successor_tip,
        ],
    );
    set_gate_mode(root, "enforce");
    let refused = git_output(
        root,
        &["update-ref", "refs/heads/integration", &pair.successor_tip],
    );
    let text = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{text}");
    assert!(text.contains(&pair.predecessor_id), "{text}");
    assert!(text.contains(&pair.successor_id), "{text}");
}

/// If the gate cannot read the present commit, it reads all history of the proposed commit.
#[test]
fn a_move_without_an_old_commit_from_an_unreadable_one_still_holds_an_ordered_successor() {
    let pair = target_pair(false);
    let root = pair.repository.root();
    let unreadable = commit_with_head_tree(root, &pair.integration_before, "unreadable");
    GIT.run_without_hooks(root, ["update-ref", "refs/heads/integration", &unreadable]);
    remove_loose_object(root, &unreadable);
    assert_successor_held_without_an_old_commit(&pair);
}

#[track_caller]
fn assert_successor_held_without_an_old_commit(pair: &TargetPair) {
    let root = pair.repository.root();
    let present = git_stdout(root, &["rev-parse", "integration"]);
    set_gate_mode(root, "enforce");
    let refused = git_output(
        root,
        &["update-ref", "refs/heads/integration", &pair.successor_tip],
    );
    let text = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{text}");
    assert!(text.contains(&pair.predecessor_id), "{text}");
    assert!(text.contains(&pair.successor_id), "{text}");
    assert_eq!(git_stdout(root, &["rev-parse", "integration"]), present);
}

#[test]
fn target_gate_observe_and_enforce_messages_name_the_target() {
    let pair = target_pair(true);
    let integration_snapshot = pair.repository.capture();
    for mode in ["observe", "enforce"] {
        pair.repository.restore(&integration_snapshot);
        set_gate_mode(pair.repository.root(), mode);
        let result = propose_branch(
            pair.repository.root(),
            "integration",
            &pair.integration_before,
            &pair.successor_tip,
        );
        let text = String::from_utf8_lossy(&result.stderr);
        if mode == "observe" {
            assert_eq!(result.status.code(), Some(0), "{text}");
            assert_eq!(
                text,
                "cargo-berth (observe-only): enforcing mode would refuse this update of \
                 refs/heads/integration, where 1 entering reservation is held; see `cargo-berth \
                 board`.\n"
            );
        } else {
            assert!(
                text.contains(&format!(
                    "Reservation {} cannot enter integration while its integration order is held",
                    pair.successor_id
                )),
                "{text}"
            );
            assert!(!result.status.success(), "{text}");
            let input = format!(
                "{} {} refs/heads/integration\n",
                pair.integration_before, pair.successor_tip
            );
            let hook = run_installed_prepared_hook(pair.repository.root(), &input);
            assert_eq!(hook.status.code(), Some(2));
        }
    }
}

#[test]
fn unlisted_prepared_branch_update_does_not_start_cargo_berth() {
    let repository = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repository.lane("filter-lane", "integration");
    let claimed = repository.claim(&lane, "file:filter.txt", FIRST_RUN, Some("integration"));
    assert_success(&claimed);
    assert_eq!(gate_targets(repository.root()), ["refs/heads/integration"]);
    repository.commit_file(&lane, "filter.txt", "filter\n", "filter work");
    let before = repository.git_stdout(repository.root(), &["rev-parse", "integration"]);
    let after = repository.git_stdout(&lane, &["rev-parse", "HEAD"]);

    let shim_directory = tempdir().expect("shim directory");
    let marker = shim_directory.path().join("invoked");
    let shim = shim_directory.path().join("cargo-berth");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nprintf '%s\\n' invoked >> {}\nexit 9\n",
            shell_single_quoted(&marker)
        ),
    )
    .expect("recording shim writes");
    let mut permissions = fs::metadata(&shim).expect("shim metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&shim, permissions).expect("shim executes");
    let mut search_path = vec![shim_directory.path().to_path_buf()];
    search_path.extend(std::env::split_paths(
        &std::env::var_os("PATH").expect("PATH exists"),
    ));
    let search_path = std::env::join_paths(search_path).expect("PATH joins");
    let mut child = Command::new(repository.root().join(HOOK_PATH))
        .arg("prepared")
        .current_dir(repository.root())
        .env_remove(EXECUTABLE_ENVIRONMENT)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .env("PATH", &search_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("prepared hook starts");
    child
        .stdin
        .take()
        .expect("prepared stdin")
        .write_all(format!("{before} {after} refs/heads/unlisted\n").as_bytes())
        .expect("prepared input writes");
    let updated = child.wait_with_output().expect("prepared hook finishes");
    assert!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );
    assert!(
        !marker.exists(),
        "unlisted prepared update started cargo-berth"
    );

    let mut child = Command::new(repository.root().join(HOOK_PATH))
        .arg("prepared")
        .current_dir(repository.root())
        .env_remove(EXECUTABLE_ENVIRONMENT)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .env("PATH", &search_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("listed prepared hook starts");
    child
        .stdin
        .take()
        .expect("listed prepared stdin")
        .write_all(format!("{before} {after} refs/heads/integration\n").as_bytes())
        .expect("listed prepared input writes");
    child
        .wait_with_output()
        .expect("listed prepared hook finishes");
    assert!(
        marker.exists(),
        "listed control did not start recording shim"
    );
}

/// `GitDriver::add_worktree_without_hooks` skips the hook this test runs. The hooked add of a
/// branch that is neither the trunk nor a listed gate target starts `cargo-berth` at the
/// committed phase, and every file under the common git directory apart from git's own records
/// of the new branch and its worktree reads the same after it.
#[test]
fn hooked_worktree_add_of_a_new_branch_leaves_the_repository_unchanged() {
    let repository = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repository.lane("claimed-lane", "integration");
    let claimed = repository.claim(&lane, "file:lane.txt", FIRST_RUN, Some("integration"));
    assert_success(&claimed);
    assert_eq!(gate_targets(repository.root()), ["refs/heads/integration"]);
    let common_directory = repository.root().join(".git");
    let before = files_under(&common_directory);
    assert!(
        before.contains_key(Path::new("cargo-berth/journal.ndjson")),
        "the claim should have written the journal"
    );

    let wrapper_directory = tempdir().expect("wrapper directory");
    let phases = wrapper_directory.path().join("phases");
    let wrapper = wrapper_directory.path().join("cargo-berth");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$2\" >> {}\nexec {} \"$@\"\n",
            shell_single_quoted(&phases),
            shell_single_quoted(Path::new(BERTH_EXECUTABLE))
        ),
    )
    .expect("phase-recording wrapper writes");
    let mut permissions = fs::metadata(&wrapper)
        .expect("wrapper metadata")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&wrapper, permissions).expect("wrapper executes");
    let worktree_parent = tempdir().expect("worktree parent");
    let worktree = worktree_parent.path().join("fixture-lane");
    let added = GIT.output_with_environment(
        repository.root(),
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "fixture-lane",
            worktree.to_str().expect("worktree path should be UTF-8"),
            "integration",
        ],
        EXECUTABLE_ENVIRONMENT,
        wrapper.to_str().expect("wrapper path should be UTF-8"),
    );
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    let phases = fs::read_to_string(&phases).expect("the hook should start cargo-berth");
    assert!(
        phases.lines().any(|phase| phase == "committed"),
        "phases: {phases}"
    );

    let after = files_under(&common_directory);
    let branch_records = [
        Path::new("refs/heads/fixture-lane"),
        Path::new("logs/refs/heads/fixture-lane"),
    ];
    let new_branch_record =
        |path: &Path| branch_records.contains(&path) || path.starts_with("worktrees/fixture-lane");
    let changed: Vec<&PathBuf> = before
        .keys()
        .chain(after.keys())
        .filter(|path| !new_branch_record(path) && before.get(*path) != after.get(*path))
        .collect();
    assert!(changed.is_empty(), "the hooked add changed {changed:?}");
    assert_eq!(
        GIT.stdout(
            &worktree,
            [
                "status",
                "--porcelain",
                "--ignored",
                "--untracked-files=all"
            ]
        ),
        ""
    );
}

/// `initialized_repository` and `IntegrationRepository::new` commit the configuration without
/// the hooks this test runs. The hooked commit starts `cargo-berth` at both reference-transaction
/// phases and for the post-commit drift check, and every file under the git directory apart from
/// Git's own records of the commit reads the same after it. Initialization saves the identity.
#[test]
fn hooked_configuration_commit_on_an_unreserved_trunk_leaves_berth_state_unchanged() {
    for source_baseline in [false, true] {
        let repository = staged_configuration_repository();
        // The rewrite builder also adds a source baseline before any reservation exists.
        if source_baseline {
            fs::write(repository.path().join("phase.txt"), "phase baseline\n")
                .expect("source baseline should write");
            GIT.run(repository.path(), ["add", "phase.txt"]);
        }
        let git_directory = repository.path().join(".git");
        let before = files_under(&git_directory);
        let hooked_git = HookedGit::new();
        hooked_git.run(
            repository.path(),
            &["commit", "--quiet", "-m", "configure berth"],
        );
        hooked_git.assert_started(&[
            "__reference-transaction prepared",
            "__reference-transaction committed",
            "drift --full",
        ]);

        let after = files_under(&git_directory);
        let commit_records = [
            Path::new("COMMIT_EDITMSG"),
            Path::new("index"),
            Path::new("logs/HEAD"),
            Path::new("logs/refs/heads/main"),
            Path::new("refs/heads/main"),
        ];
        let commit_record =
            |path: &Path| commit_records.contains(&path) || path.starts_with("objects");
        let changed: Vec<&PathBuf> = before
            .keys()
            .chain(after.keys())
            .filter(|path| !commit_record(path) && before.get(*path) != after.get(*path))
            .collect();
        assert_eq!(changed, Vec::<&PathBuf>::new());
    }
}

/// A copy of `INITIALIZED_REPOSITORY` holds what `build_initialized_repository` writes in place.
/// Apart from objects, git's index and the records that carry a commit time, the copy has the same
/// files, and each reads the same once the in-place root and identities are read as the copy's:
/// every absolute path names the copy, so its hooks never act on the template. Two copies carry
/// different repository and worktree identities.
#[test]
fn repository_template_copy_matches_its_recipe_built_in_place() {
    let copy = initialized_repository();
    let other_copy = initialized_repository();
    let in_place = tempdir().expect("temporary repository should exist");
    build_initialized_repository(in_place.path());
    let copy_root = fs::canonicalize(copy.path()).expect("copy should canonicalize");
    let in_place_root =
        fs::canonicalize(in_place.path()).expect("in-place build should canonicalize");

    let identity = |root: &Path, path: &str| {
        fs::read_to_string(root.join(path))
            .expect("identity should read")
            .trim()
            .to_owned()
    };
    let mut in_place_names = vec![(
        in_place_root.to_string_lossy().into_owned(),
        copy_root.to_string_lossy().into_owned(),
    )];
    let main = fixtures::main_identity_path();
    for path in [
        REPOSITORY_IDENTITY_PATH,
        main.to_str().expect("use the main entry path"),
    ] {
        assert_ne!(
            identity(&copy_root, path),
            identity(other_copy.path(), path)
        );
        in_place_names.push((identity(&in_place_root, path), identity(&copy_root, path)));
    }
    let timed = |path: &Path| {
        path.starts_with(".git/objects")
            || path.starts_with(".git/logs")
            || path == Path::new(".git/index")
            || path == Path::new(".git/refs/heads/main")
    };
    let comparable = |root: &Path| -> BTreeMap<PathBuf, String> {
        files_under(root)
            .into_iter()
            .filter(|(path, _)| !timed(path))
            .map(|(path, contents)| (path, String::from_utf8_lossy(&contents).into_owned()))
            .collect()
    };
    let built: BTreeMap<PathBuf, String> = comparable(&in_place_root)
        .into_iter()
        .map(|(path, contents)| {
            let renamed =
                in_place_names
                    .iter()
                    .fold(contents, |contents, (in_place_name, copy_name)| {
                        contents.replace(in_place_name.as_str(), copy_name)
                    });
            (path, renamed)
        })
        .collect();
    assert_eq!(comparable(&copy_root), built);
}

// Each branch case runs both switches with hooks.
// The recorded history contains the commits and recovery disposition between the switches.
macro_rules! recovery_branch_switch_cases {
    ($($name:ident => $branch:literal),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                let branch = $branch;

    let repository = initialized_repository();
    let root = repository.path();
    let git_directory = root.join(".git");
    let hooked_git = HookedGit::new();
    let before = berth_state(&git_directory);
    hooked_git.run(root, &["switch", "--quiet", "-c", branch]);
    let changed = changed_paths(&before, &berth_state(&git_directory));
    assert!(
        changed.is_empty(),
        "switching to new {branch} changed {changed:?}"
    );
    hooked_git.assert_started(&["__reference-transaction committed"]);

    let template = RECOVERY_BRANCH_HISTORIES
        .iter()
        .find(|(name, _)| *name == branch)
        .map(|(_, template)| *template)
        .expect("recovery branch should have a starting history");
    history_restore::restore(template, root);
    hooked_git.clear_invocations();

    let before = berth_state(&git_directory);
    hooked_git.run(root, &["switch", "--quiet", "main"]);
    let changed = changed_paths(&before, &berth_state(&git_directory));
    assert!(
        changed.is_empty(),
        "switching back from {branch} changed {changed:?}"
    );
    hooked_git.assert_started(&[]);
            }
        )+
    };
}

recovery_branch_switch_cases! {
    hooked_branch_switches_of_the_recovery_fixture_leave_berth_state_unchanged => "abandoned",
    hooked_switches_of_the_retired_recovery_fixture_leave_berth_state_unchanged => "retired",
    hooked_switches_of_the_rewritten_recovery_fixture_leave_berth_state_unchanged => "rewritten",
}

#[test]
fn two_gated_refs_in_one_transaction_refuse_before_journal_changes() {
    let pair = target_pair(true);
    let integration_snapshot = pair.repository.capture();
    for integration_first in [false, true] {
        pair.repository.restore(&integration_snapshot);
        set_gate_mode(pair.repository.root(), "enforce");
        let main = pair
            .repository
            .git_stdout(pair.repository.root(), &["rev-parse", "main"]);
        let entries = [
            format!("update refs/heads/main {} {main}\n", pair.predecessor_tip),
            format!(
                "update refs/heads/integration {} {}\n",
                pair.successor_tip, pair.integration_before
            ),
        ];
        let order = if integration_first { [1, 0] } else { [0, 1] };
        let input = format!(
            "start\n{}{}prepare\ncommit\n",
            entries[order[0]], entries[order[1]]
        );
        let before = fs::read(pair.repository.root().join(JOURNAL_PATH))
            .expect("journal before transaction");
        let mut child = git_command(BERTH_EXECUTABLE)
            .arg("update-ref")
            .arg("--stdin")
            .current_dir(pair.repository.root())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("transaction starts");
        child
            .stdin
            .take()
            .expect("transaction stdin")
            .write_all(input.as_bytes())
            .expect("transaction writes");
        let result = child.wait_with_output().expect("transaction finishes");
        assert!(!result.status.success(), "transaction accepted both refs");
        let text = String::from_utf8_lossy(&result.stderr);
        assert!(
            text.contains("one transaction would move multiple gated refs"),
            "{text}"
        );
        assert!(text.contains("refs/heads/main"), "{text}");
        assert!(text.contains("refs/heads/integration"), "{text}");
        assert!(text.contains("move them one at a time"), "{text}");
        let hook_input = format!(
            "{main} {} refs/heads/main\n{} {} refs/heads/integration\n",
            pair.predecessor_tip, pair.integration_before, pair.successor_tip
        );
        let hook = run_installed_prepared_hook(pair.repository.root(), &hook_input);
        assert_eq!(hook.status.code(), Some(5));
        assert_eq!(
            fs::read(pair.repository.root().join(JOURNAL_PATH)).expect("journal after transaction"),
            before
        );
    }
}

#[test]
fn integrate_moves_the_present_target_and_missing_target_falls_back_to_main() {
    assert_integrate_target_presence(TargetPresence::Present);
}

#[test]
fn blocked_integrate_json_names_the_target() {
    let pair = target_pair(false);
    set_gate_mode(pair.repository.root(), "enforce");
    set_gate_mode(&pair.successor, "enforce");
    let blocked = pair.repository.run(
        &pair.successor,
        &["integrate", &pair.successor_id, "--json"],
    );
    assert_eq!(
        blocked.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&blocked.stdout)
    );
    let envelope = json(&blocked);
    let data = &envelope["payload"]["data"];
    assert_eq!(data["status"], "blocked");
    assert_eq!(data["target"], "refs/heads/integration");
}

#[test]
fn integrate_blocks_when_successor_tip_contains_held_predecessor() {
    let pair = target_pair(true);
    set_gate_mode(pair.repository.root(), "enforce");
    set_gate_mode(&pair.successor, "enforce");

    let blocked = pair.repository.run(
        &pair.successor,
        &["integrate", &pair.successor_id, "--json"],
    );
    assert_eq!(
        blocked.status.code(),
        Some(2),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&blocked.stdout),
        String::from_utf8_lossy(&blocked.stderr)
    );
}

#[test]
fn integrate_from_an_observing_checkout_is_blocked_under_the_main_gate_mode() {
    let pair = target_pair(true);
    set_gate_mode(pair.repository.root(), "enforce");
    set_gate_mode(&pair.successor, "observe");

    let blocked = pair.repository.run(
        &pair.successor,
        &["integrate", &pair.successor_id, "--json"],
    );
    assert_eq!(
        blocked.status.code(),
        Some(2),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&blocked.stdout),
        String::from_utf8_lossy(&blocked.stderr)
    );
}

#[test]
fn held_integrate_is_blocked_even_when_target_tip_is_unchanged() {
    let repository = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let predecessor = repository.lane("noop-a", "integration");
    let successor = repository.lane("noop-b", "integration");
    write_file(&predecessor, "shared.txt", "A\n");
    let claimed = repository.claim(
        &predecessor,
        "file:shared.txt",
        FIRST_RUN,
        Some("integration"),
    );
    assert_success(&claimed);
    let predecessor_id = claim_id(&claimed);
    let deferred = repository.defer_claim_to(
        &successor,
        "file:shared.txt",
        SECOND_RUN,
        &predecessor_id,
        Some("integration"),
    );
    assert_success(&deferred);
    let successor_id = claim_id(&deferred);
    assert_success(&repository.sequence(&predecessor_id, &successor_id, "A lands before B"));
    let target_tip = repository.git_stdout(repository.root(), &["rev-parse", "integration"]);
    assert_eq!(
        repository.git_stdout(&successor, &["rev-parse", "HEAD"]),
        target_tip
    );
    set_gate_mode(repository.root(), "enforce");
    set_gate_mode(&successor, "enforce");

    let blocked = repository.run(&successor, &["integrate", &successor_id, "--json"]);
    assert_eq!(
        blocked.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&blocked.stdout)
    );
    let envelope = json(&blocked);
    assert_eq!(envelope["payload"]["data"]["status"], "blocked");
    assert_eq!(
        envelope["payload"]["data"]["target"],
        "refs/heads/integration"
    );
    assert_eq!(
        repository.git_stdout(repository.root(), &["rev-parse", "integration"]),
        target_tip
    );
}

#[test]
fn trunk_gate_remembers_first_target_landing_after_target_revalidation() {
    let CrossTargetPair {
        repository,
        predecessor_id,
        successor_id: _,
    } = IntegrationRepository::cross_target_pair(gate_templates::REVALIDATED_CROSS_TARGET_LANDING);
    let gate_templates::CrossTargetLandingWitnesses {
        first_landing,
        second_landing,
        successor_tip,
    } = gate_templates::read_cross_target_landing(repository.root());
    assert_eq!(
        repository.git_stdout(repository.root(), &["rev-parse", "main"]),
        first_landing
    );

    assert_ne!(first_landing, second_landing);
    assert_eq!(
        repository.git_stdout(repository.root(), &["rev-parse", "integration"]),
        second_landing
    );
    assert_success(&repository.run(repository.root(), &["board", "--json"]));
    let journal = repository.journal();
    let evidence = journal
        .iter()
        .rfind(|event| {
            event["op"] == "evidence_revalidated" && event["reservation_id"] == predecessor_id
        })
        .expect("the predecessor should have an integration proof");
    assert_eq!(evidence["status"]["proof"], "protected_tip_ancestor");
    assert_eq!(evidence["status"]["trunk_oid"], first_landing);

    assert!(!GIT.succeeds(
        repository.root(),
        &[
            "merge-base",
            "--is-ancestor",
            &second_landing,
            &successor_tip
        ]
    ));
    set_gate_mode(repository.root(), "enforce");
    let admitted = propose_trunk(repository.root(), &first_landing, &successor_tip);
    assert!(
        admitted.status.success(),
        "{}",
        String::from_utf8_lossy(&admitted.stderr)
    );
}

#[test]
fn enforce_gate_rejects_cross_target_successor_before_integration_lands_on_main() {
    let CrossTargetPair {
        repository: repo,
        predecessor_id,
        successor_id,
    } = IntegrationRepository::cross_target_pair(edges_templates::CROSS_TARGET_PAIR);
    let successor = repo.recorded_lane("cross-x");
    repo.merge_by_commit("cross-a");
    let sequenced = repo.sequence(&predecessor_id, &successor_id, "A lands before X");
    assert_success(&sequenced);
    assert_eq!(
        json(&sequenced)["payload"]["data"]["readiness"]["hold"]["reason"],
        "predecessor_not_on_trunk"
    );

    repo.commit_file(&successor, "shared.txt", "X\n", "X work");
    set_gate_mode(repo.root(), "enforce");
    let main = repo.git_stdout(repo.root(), &["rev-parse", "main"]);
    let successor_tip = repo.git_stdout(&successor, &["rev-parse", "HEAD"]);
    let rejected = propose_trunk(repo.root(), &main, &successor_tip);
    assert!(
        !rejected.status.success(),
        "{}",
        String::from_utf8_lossy(&rejected.stderr)
    );
    let denial = String::from_utf8_lossy(&rejected.stderr);
    assert!(denial.contains("Ordering edge"), "{denial}");
    assert!(denial.contains(&predecessor_id), "{denial}");
    assert!(denial.contains(&successor_id), "{denial}");
    assert!(
        denial.contains("integration") && denial.contains("main"),
        "{denial}"
    );
    assert!(
        denial.contains("land integration on main before integrating this reservation"),
        "{denial}"
    );
    assert!(
        !denial.contains(&format!("integrate {predecessor_id}")),
        "{denial}"
    );
    assert_eq!(repo.git_stdout(repo.root(), &["rev-parse", "main"]), main);
    assert_ne!(
        repo.git_stdout(repo.root(), &["rev-parse", "integration"]),
        main
    );
}

/// `HEAD` of the successor holds the predecessor, but neither its released tip nor the earlier tip
/// that this one replaced does.
#[test]
fn enforce_gate_judges_a_cross_target_order_at_the_tip_that_lands() {
    let CrossTargetPair {
        repository: repo,
        predecessor_id,
        successor_id,
    } = IntegrationRepository::cross_target_pair(edges_templates::CROSS_TARGET_PAIR);
    let successor = repo.recorded_lane("cross-x");
    assert_success(&repo.sequence(&predecessor_id, &successor_id, "A lands before X"));
    let [replaced_tip, released_tip] = ["X\n", "X again\n"].map(|contents| {
        repo.commit_file(&successor, "shared.txt", contents, "X work");
        assert_reservation_open(&repo.run(&successor, &["release", &successor_id, "--json"]));
        repo.git_stdout(&successor, &["rev-parse", "HEAD"])
    });
    repo.git(&successor, &["merge", "--no-edit", "-X", "ours", "cross-a"]);
    let merged_head = repo.git_stdout(&successor, &["rev-parse", "HEAD"]);
    set_gate_mode(repo.root(), "enforce");
    let main = repo.git_stdout(repo.root(), &["rev-parse", "main"]);

    let replaced_tip_text = format!(
        "This update brings commit {replaced_tip}, an earlier protected tip of reservation {successor_id}."
    );
    for (proposed, names_replaced_tip) in [(&replaced_tip, true), (&released_tip, false)] {
        let rejected = propose_trunk(repo.root(), &main, proposed);
        let denial = String::from_utf8_lossy(&rejected.stderr);
        assert!(!rejected.status.success(), "{denial}");
        assert!(
            denial.contains("land integration on main before integrating this reservation"),
            "{denial}"
        );
        assert_eq!(
            denial.contains(&replaced_tip_text),
            names_replaced_tip,
            "{denial}"
        );
    }

    let admitted = propose_trunk(repo.root(), &main, &merged_head);
    assert!(
        admitted.status.success(),
        "{}",
        String::from_utf8_lossy(&admitted.stderr)
    );
}

/// `main` has the work of the predecessor only as a squash that no record names. A new release at
/// the merged `HEAD` keeps the recorded tip of the successor. The merge brings commits that the
/// open cover claim of `integration` can own. The tip stays held. The merged `HEAD` can land, as
/// the refusal says.
#[test]
fn enforce_gate_names_the_step_that_works_after_a_squash_of_the_predecessor_target() {
    let CrossTargetPair {
        repository: repo,
        predecessor_id,
        successor_id,
    } = IntegrationRepository::cross_target_pair(edges_templates::CROSS_TARGET_AFTER_PAIR);
    let successor = repo.recorded_lane("cross-x");
    repo.commit_file(&successor, "shared.txt", "X\n", "X work");
    let release = || repo.run(&successor, &["release", &successor_id, "--json"]);
    assert_reservation_open(&release());
    let released_tip = repo.git_stdout(&successor, &["rev-parse", "HEAD"]);
    repo.merge_by_commit("cross-a");
    repo.git_without_hooks(
        &successor,
        &["merge", "--no-edit", "-X", "ours", "integration"],
    );
    let merged_head = repo.git_stdout(&successor, &["rev-parse", "HEAD"]);

    let commit_tree = |tree: &str, parents: &[&str]| {
        let tree = format!("{tree}^{{tree}}");
        let mut arguments = vec!["commit-tree", &tree, "-m", "landing"];
        arguments.extend(parents.iter().flat_map(|parent| ["-p", *parent]));
        repo.git_stdout(repo.root(), &arguments)
    };
    let squash = commit_tree("integration", &["main"]);
    repo.git_without_hooks(repo.root(), &["reset", "--quiet", "--hard", &squash]);
    set_gate_mode(repo.root(), "enforce");
    let [tip_landing, head_landing] =
        [&released_tip, &merged_head].map(|commit| commit_tree(commit, &[&squash, commit]));
    let assert_tip_is_held = || {
        let rejected = propose_trunk(repo.root(), &squash, &tip_landing);
        let denial = String::from_utf8_lossy(&rejected.stderr);
        assert!(!rejected.status.success(), "{denial}");
        assert!(
            denial.contains(&format!(
                "If main gets integration only as new commits, such as a squash or a rebase, this hold can stay. After reservation {predecessor_id} lands on integration, merge integration and the target of reservation {successor_id} into the worktree of reservation {successor_id}. Then land its `HEAD`. This also lands the newer commits of integration."
            )),
            "{denial}"
        );
    };

    assert_tip_is_held();
    assert_reservation_open(&release());
    assert!(
        journal_events(repo.root(), "resnapshot")
            .iter()
            .all(|event| event["reservation_id"] != successor_id)
    );
    assert_tip_is_held();
    let admitted = propose_trunk(repo.root(), &squash, &head_landing);
    assert!(
        admitted.status.success(),
        "{}",
        String::from_utf8_lossy(&admitted.stderr)
    );

    // The merge of `integration` alone does not let `main` fast-forward to the `HEAD`.
    repo.git_without_hooks(repo.root(), &["reset", "--quiet", "--hard", &squash]);
    let descends_from_squash =
        |head: &str| GIT.succeeds(repo.root(), &["merge-base", "--is-ancestor", &squash, head]);
    assert!(!descends_from_squash(&merged_head));
    repo.git_without_hooks(&successor, &["merge", "--no-edit", "-X", "ours", "main"]);
    let updated_head = repo.git_stdout(&successor, &["rev-parse", "HEAD"]);
    assert!(descends_from_squash(&updated_head));
    assert_success(&propose_trunk(repo.root(), &squash, &updated_head));
}

/// The successor has no commit of its own, so its protected tip is the start of its claim. That
/// commit is on `integration`. An update that brings it to `main` brings no work of the successor.
#[test]
fn enforce_gate_admits_an_update_that_brings_only_the_claim_start_of_a_successor() {
    let CrossTargetPair {
        repository: repo,
        predecessor_id,
        ..
    } = IntegrationRepository::cross_target_pair(edges_templates::CROSS_TARGET_PAIR);
    let successor = repo.lane("claim-start", "main");
    let claim_start = repo.git_stdout(&successor, &["rev-parse", "HEAD"]);
    let claimed = repo.claim(&successor, "file:successor.txt", THIRD_RUN, Some("main"));
    assert_success(&claimed);
    let successor_id = claim_id(&claimed);
    assert_success(&repo.sequence(&predecessor_id, &successor_id, "A lands first"));
    write_file(&successor, "successor.txt", "uncommitted\n");
    let release = repo.run(&successor, &["release", &successor_id, "--json"]);
    assert_reservation_open(&release);
    assert_eq!(
        json_output(&release)["payload"]["data"]["protected_tip"],
        claim_start
    );
    repo.git_without_hooks(&successor, &["merge", "--no-ff", "--no-edit", "cross-a"]);
    set_gate_mode(repo.root(), "enforce");
    let main = repo.git_stdout(repo.root(), &["rev-parse", "main"]);
    assert_ne!(claim_start, main);

    assert_success(&propose_trunk(repo.root(), &main, &claim_start));
}

/// The successor merges the commit that has the work of the predecessor, but not the later commit
/// of `integration`.
fn assert_successor_of_a_rewritten_landing_is_admitted(template: LedgerTemplate) {
    let repo = IntegrationRepository::from_recorded_template(template);
    let successor = repo.recorded_lane("cross-x");
    repo.git_without_hooks(
        &successor,
        &["merge", "--no-edit", "-X", "ours", "integration~1"],
    );
    let merged_head = repo.git_stdout(&successor, &["rev-parse", "HEAD"]);
    for absent in ["integration", "cross-a"] {
        assert!(!GIT.succeeds(
            repo.root(),
            &["merge-base", "--is-ancestor", absent, &merged_head]
        ));
    }
    set_gate_mode(repo.root(), "enforce");
    let main = repo.git_stdout(repo.root(), &["rev-parse", "main"]);

    let admitted = propose_trunk(repo.root(), &main, &merged_head);
    assert!(
        admitted.status.success(),
        "{}",
        String::from_utf8_lossy(&admitted.stderr)
    );
}

#[test]
fn enforce_gate_admits_the_successor_of_a_squashed_predecessor() {
    assert_successor_of_a_rewritten_landing_is_admitted(gate_templates::SQUASHED_PREDECESSOR);
}

#[test]
fn enforce_gate_admits_the_successor_of_a_rewritten_predecessor() {
    assert_successor_of_a_rewritten_landing_is_admitted(gate_templates::REWRITTEN_PREDECESSOR);
}

#[test]
fn enrollment_authorizes_both_edits_but_holds_first_integration_under_observe() {
    enrollment_authorizes_both_edits_but_holds_integration("observe", 0);
}

#[test]
fn enrollment_authorizes_both_edits_but_holds_second_integration_under_observe() {
    enrollment_authorizes_both_edits_but_holds_integration("observe", 1);
}

#[test]
fn enrollment_authorizes_both_edits_but_holds_first_integration_under_enforce() {
    enrollment_authorizes_both_edits_but_holds_integration("enforce", 0);
}

#[test]
fn enrollment_authorizes_both_edits_but_holds_second_integration_under_enforce() {
    enrollment_authorizes_both_edits_but_holds_integration("enforce", 1);
}

macro_rules! enrolled_authority_cases {
    ($($name:ident: $operation:ident;)+) => {$(
        #[test]
        fn $name() { $operation(); }
    )+};
}
enrolled_authority_cases! {
    enrollment_checks_and_drift_preserve_shared_authority: assert_initial_enrollment_authority;
    enrollment_authorizes_the_first_lanes_checked_edit_and_drift: assert_first_enrolled_edit;
    enrollment_authority_survives_both_lanes_checked_edits_and_drift: assert_second_enrolled_edit;
}
fn assert_initial_enrollment_authority() {
    let repository = gate_templates::UNENROLLED_PAIR.instantiate();
    drop(gate_templates::begin_enrollment(repository.path()));
}
fn assert_first_enrolled_edit() {
    let repository = gate_templates::ENROLLED_BEFORE_EDITS.instantiate();
    let checkout = repository
        .path()
        .join(".git/fixture-worktrees/enrolled-first");
    drop(gate_templates::check_and_edit_enrolled_lane(
        &checkout,
        "enrolled-first-session",
    ));
}
fn assert_second_enrolled_edit() {
    let repository = gate_templates::ENROLLED_AFTER_FIRST_EDIT.instantiate();
    let checkout = repository
        .path()
        .join(".git/fixture-worktrees/enrolled-second");
    drop(gate_templates::check_and_edit_enrolled_lane(
        &checkout,
        "enrolled-second-session",
    ));
    gate_templates::assert_shared_enrollment_authority(repository.path());
}

/// A reservation of two files, whose branch went back to the commit of the first file.
///
/// That commit also has a file that nobody declared. Its hooks were off, so no drift check saw it.
struct ResetToOwnCommit {
    repository: TempDir,
    _worktrees: TempDir,
    holder:     PathBuf,
    other:      PathBuf,
    id:         String,
}

impl ResetToOwnCommit {
    /// The reset drops the commit of the second file.
    fn after_a_commit() -> Self {
        Self::new(|_, holder| {
            commit_work_without_hooks(holder, "second.txt", "second\n", "second");
        })
    }

    /// The reset drops a merge of the target.
    fn after_a_merge() -> Self {
        Self::new(|repository, holder| {
            commit_work_without_hooks(repository, "target.txt", "target\n", "target");
            GIT.run_without_hooks(holder, ["merge", "--quiet", "--no-edit", "main"]);
        })
    }

    /// `advance` adds the commit that the reset drops.
    fn new(advance: impl FnOnce(&Path, &Path)) -> Self {
        let repository = initialized_repository();
        let worktrees = tempdir().expect("worktree parent should exist");
        let holder = add_worktree(repository.path(), worktrees.path(), "holder");
        let other = add_worktree(repository.path(), worktrees.path(), "other");
        let claimed = run_berth(
            &holder,
            &[
                "claim",
                "file:first.txt",
                "file:second.txt",
                "--run",
                FIRST_RUN,
                "--why",
                "protect two files",
                "--json",
            ],
        );
        assert_success(&claimed);
        fs::write(holder.join("undeclared.txt"), "undeclared\n")
            .expect("the undeclared file should be written");
        git(&holder, &["add", "undeclared.txt"]);
        commit_work_without_hooks(&holder, "first.txt", "first\n", "first");
        advance(repository.path(), &holder);
        git(&holder, &["reset", "--quiet", "--hard", "HEAD~1"]);
        Self {
            id: reservation_id(&claimed),
            repository,
            _worktrees: worktrees,
            holder,
            other,
        }
    }

    /// The answer to another worktree that asks for the file of the commit that the reset kept.
    fn check_first_file(&self) -> String {
        let checked =
            run_berth_with_session(&self.other, &["check", "file:first.txt", "--json"], "other");
        json_output(&checked)["status"].to_string()
    }

    /// Each start that a rewrite of the branch recorded for the reservation.
    fn recorded_starts(&self) -> Vec<serde_json::Value> {
        read_journal(self.repository.path())
            .into_iter()
            .filter(|event| event["op"] == "resnapshot" && event["reservation_id"] == self.id)
            .map(|event| event["snapshot"]["claim_snapshot"].clone())
            .collect()
    }
}

/// No command frees the file of the older commit before the commit is on the target.
#[test]
fn a_reset_to_an_own_commit_frees_no_file_of_the_older_commit() {
    let work = ResetToOwnCommit::after_a_commit();
    let mut answers = vec![("reset", work.check_first_file())];
    let drift = run_berth(
        &work.holder,
        &["drift", "--full", "--reservation", &work.id, "--json"],
    );
    answers.push(("full drift", work.check_first_file()));
    let tip = commit_work(&work.holder, "second.txt", "second again\n", "second again");
    answers.push(("new commit", work.check_first_file()));
    let released = run_berth(&work.holder, &["release", &work.id, "--json"]);
    answers.push(("release", work.check_first_file()));
    // Only the last commit lands. The older one is not on the target.
    GIT.run_without_hooks(work.repository.path(), ["cherry-pick", tip.as_str()]);
    answers.push(("landing of the last commit", work.check_first_file()));
    let settled = run_berth(&work.holder, &["release", &work.id, "--json"]);
    answers.push(("second release", work.check_first_file()));

    assert!(
        answers
            .iter()
            .all(|(_, answer)| answer == "\"blocked_by_overlap\""),
        "{answers:?}\ndrift: {}\nrelease: {}\nsecond release: {}",
        json_output(&drift)["payload"]["data"],
        json_output(&released)["payload"]["data"],
        json_output(&settled)["payload"]["data"],
    );
}

/// A full comparison after the reset still finds an undeclared file of the kept commit.
#[test]
fn a_reset_to_an_own_commit_keeps_an_undeclared_file_in_the_comparison() {
    let work = ResetToOwnCommit::after_a_commit();
    let drift = run_berth(
        &work.holder,
        &["drift", "--full", "--reservation", &work.id, "--json"],
    );

    assert!(
        json_output(&drift)["payload"]["data"]["results"]
            .to_string()
            .contains("undeclared.txt"),
        "{}",
        json_output(&drift)["payload"]["data"]
    );
}

#[test]
fn a_reset_to_an_own_commit_keeps_the_start_of_the_work() {
    for work in [
        ResetToOwnCommit::after_a_commit(),
        ResetToOwnCommit::after_a_merge(),
    ] {
        assert_eq!(work.recorded_starts(), Vec::<serde_json::Value>::new());
    }
}

#[test]
fn uninterrupted_apply_rebase_reanchors_active_reservation_above_unrelated_trunk_work() {
    let repository =
        BEFORE_UNINTERRUPTED_APPLY_REBASE_REANCHORS_ACTIVE_RESERVATION_ABOVE_UNRELATED_TRUNK_WORK
            .instantiate();
    let UninterruptedApplyRebaseReanchorsActiveReservationAboveUnrelatedTrunkWorkState {
        holder,
        id,
        original_tip,
        trunk,
    } = recorded_history::read(repository.path());
    let root = repository.path();
    git(&holder, &["rebase", "--apply", "main"]);
    let rewritten_tip = git_stdout(&holder, &["rev-parse", "HEAD"]);
    assert_ne!(rewritten_tip, original_tip);
    assert_ne!(rewritten_tip, trunk);

    // Read before any berth command can reconcile: the managed hook must already
    // anchor this still-active phase after the unrelated upstream commit.
    let events = read_journal(root);
    let reanchor = events
        .iter()
        .rev()
        .find(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
        .expect("uninterrupted apply rebase should reanchor the active reservation in its hook");
    assert_eq!(reanchor["snapshot"]["stage"], "active", "{reanchor}");
    assert_eq!(reanchor["snapshot"]["claim_snapshot"], trunk, "{reanchor}");
    assert!(!events.iter().any(|event| {
        event["reservation_id"] == id
            && matches!(event["op"].as_str(), Some("checkpoint" | "release"))
    }));

    let checkpointed = run_berth(&holder, &["release", &id, "--json"]);
    assert_reservation_open(&checkpointed);
    assert_eq!(json_output(&checkpointed)["status"], "outstanding");
    let checkpoint = read_journal(root)
        .into_iter()
        .rev()
        .find(|event| event["op"] == "checkpoint" && event["reservation_id"] == id)
        .expect("rebased active work should have an outstanding checkpoint");
    assert_eq!(checkpoint["protected_tip"], rewritten_tip, "{checkpoint}");
    let protected_range = git_stdout(
        root,
        &[
            "rev-list",
            "--reverse",
            &format!("{trunk}..{rewritten_tip}"),
        ],
    );
    assert_eq!(protected_range, rewritten_tip);
    assert_eq!(
        git_stdout(
            root,
            &["rev-parse", &format!("refs/cargo-berth/reservations/{id}")]
        ),
        rewritten_tip
    );
}

#[test]
fn active_lower_reservation_keeps_both_split_commits_after_update_refs() {
    let repository = HISTORY_LOWER_BEFORE_UPDATE_REFS.instantiate();
    let gate_fixtures::LowerBeforeUpdateRefsHistory {
        trunk,
        holder,
        id,
        old_lower,
        old_upper,
        first_split,
        second_split,
    } = recorded_history::read(repository.path());
    let root = repository.path();
    split_rebase::continue_rebase(&holder);
    assert_ne!(git_stdout(&holder, &["rev-parse", "upper"]), old_upper);
    assert_eq!(git_stdout(&holder, &["rev-parse", "lower"]), second_split);
    assert_ne!(second_split, old_lower);

    // Git updates checked-out upper first, then lower in a separate transaction.
    // Lower's active phase must still include the split hidden by upper's new ref.
    assert_lower_phase_start(root, &id, &trunk, &second_split);

    git(&holder, &["switch", "--quiet", "lower"]);
    let checkpoint = run_berth(&holder, &["release", &id, "--json"]);
    assert_reservation_open(&checkpoint);
    assert_eq!(json_output(&checkpoint)["status"], "outstanding");
    assert_split_checkpoint_interval(root, &id, &trunk, &first_split, &second_split);
}

#[test]
fn init_manages_the_common_hook_without_overwriting_an_unmanaged_owner() {
    let repository = scratch_repository();

    let initialized = run_berth(repository.path(), &["init", "--json"]);
    assert!(initialized.status.success());
    let payload = json_output(&initialized);
    assert_eq!(
        payload["payload"]["data"]["hooks"][0]["name"],
        "reference-transaction"
    );
    assert_eq!(
        payload["payload"]["data"]["hooks"][0]["activation"]["status"],
        "active"
    );
    assert_eq!(
        payload["payload"]["data"]["hooks"][0]["activation"]["installation"],
        "installed"
    );
    let hook_path = repository.path().join(HOOK_PATH);
    let installed = fs::read(&hook_path).expect("managed hook should read");
    assert!(installed.starts_with(b"#!/bin/sh\n"));
    assert!(
        installed
            .windows("__reference-transaction".len())
            .any(|window| window == b"__reference-transaction")
    );
    let installed_text = String::from_utf8_lossy(&installed);
    let issuing_directory_assignment = installed_text
        .find("CARGO_BERTH_REFERENCE_TRANSACTION_ISSUING_DIRECTORY=$PWD")
        .expect("managed hook should capture its issuing directory");
    let policy_worktree_change = installed_text
        .find("if [ -d ")
        .expect("managed hook should retain its policy worktree change");
    assert!(issuing_directory_assignment < policy_worktree_change);
    assert!(!String::from_utf8_lossy(&installed).contains("cargo berth drift"));
    assert_ne!(
        fs::metadata(&hook_path)
            .expect("managed hook metadata should read")
            .permissions()
            .mode()
            & 0o111,
        0
    );

    assert!(run_berth(repository.path(), &["init"]).status.success());
    assert_eq!(
        fs::read(&hook_path).expect("idempotent hook should read"),
        installed
    );
    let unmanaged = b"\xff#!/bin/sh\nexit 0\n";
    write_private_hook(&hook_path, unmanaged);

    let preserved = run_berth(repository.path(), &["init"]);
    assert!(preserved.status.success());
    let diagnostic = String::from_utf8_lossy(&preserved.stdout);
    assert!(diagnostic.contains("reference-transaction"));
    assert!(diagnostic.contains("protection for that hook is not active"));
    assert!(diagnostic.contains("wrapper or move it aside"));
    assert_eq!(
        fs::read(&hook_path).expect("unmanaged hook should remain readable"),
        unmanaged
    );
    let preserved_json = run_berth(repository.path(), &["init", "--json"]);
    let payload = json_output(&preserved_json);
    assert_eq!(
        payload["payload"]["data"]["hooks"][0]["activation"]["status"],
        "inactive"
    );
    assert_eq!(
        payload["payload"]["data"]["hooks"][0]["activation"]["reason"]["kind"],
        "preserved_unmanaged"
    );

    let help = run_berth(repository.path(), &["--help"]);
    assert!(help.status.success());
    assert!(!String::from_utf8_lossy(&help.stdout).contains("__reference-transaction"));
}

#[test]
fn init_reports_hook_installation_failure_without_claiming_the_ledger_is_unreadable() {
    let repository = scratch_repository();
    let occupied_hooks_path = repository.path().join("occupied-hooks-path");
    fs::write(&occupied_hooks_path, "not a directory\n").expect("occupied hooks path should write");
    git(
        repository.path(),
        &[
            "config",
            "core.hooksPath",
            occupied_hooks_path
                .to_str()
                .expect("hooks path should be UTF-8"),
        ],
    );

    let initialized = run_berth(repository.path(), &["init", "--json"]);
    assert!(initialized.status.success());
    let payload = json_output(&initialized);
    assert_eq!(payload["status"], "initialized");
    assert_eq!(
        payload["payload"]["data"]["hooks"][0]["activation"]["status"],
        "inactive"
    );
    assert_eq!(
        payload["payload"]["data"]["hooks"][0]["activation"]["reason"]["kind"],
        "installation_failed"
    );
    let cause =
        fs::create_dir_all(&occupied_hooks_path).expect_err("a file occupies the directory");
    assert_eq!(
        payload["payload"]["data"]["hooks"][0]["activation"]["reason"]["diagnostic"],
        format!(
            "Cannot create the hook directory at {}: {cause}",
            occupied_hooks_path.display()
        )
    );
}

#[test]
fn failed_managed_hook_refresh_leaves_the_previous_hook_unchanged() {
    let repository = initialized_repository();
    let hook_path = repository.path().join(HOOK_PATH);
    let previous_hook = fs::read(&hook_path).expect("managed hook should read");
    let configuration_path = repository.path().join(CONFIGURATION_PATH);
    let configuration = fs::read_to_string(&configuration_path).expect("configuration should read");
    let renamed_configuration = configuration.replace("trunk = \"main\"", "trunk = \"renamed\"");
    assert_ne!(renamed_configuration, configuration);
    fs::write(&configuration_path, renamed_configuration).expect("configuration should update");
    let hooks_directory = hook_path.parent().expect("hook should have a parent");
    let original_permissions = fs::metadata(hooks_directory)
        .expect("hooks directory metadata should read")
        .permissions();
    let mut read_only_permissions = original_permissions.clone();
    read_only_permissions.set_mode(0o555);
    fs::set_permissions(hooks_directory, read_only_permissions)
        .expect("hooks directory should become read-only");

    let refreshed = run_berth(repository.path(), &["init", "--json"]);

    fs::set_permissions(hooks_directory, original_permissions)
        .expect("hooks directory permissions should restore");
    assert!(refreshed.status.success());
    let payload = json_output(&refreshed);
    assert_eq!(
        payload["payload"]["data"]["hooks"][0]["activation"]["status"],
        "inactive"
    );
    assert_eq!(
        fs::read(&hook_path).expect("managed hook should remain readable"),
        previous_hook
    );
}

fn commit_phase_work(root: &Path, path: &str) {
    GIT.run_without_hooks(root, ["switch", "--quiet", "-c", "phase"]);
    commit_work_without_hooks(root, path, "phase work\n", "phase work");
}

#[test]
fn session_mapping_authorizes_only_its_live_claim_and_retires_at_checkpoint() {
    let repository = initialized_repository();
    commit_phase_work(repository.path(), "src/lib.rs");
    let session_id = "session-live-claim";
    let claimed = run_berth_with_session(
        repository.path(),
        &[
            "claim",
            "file:src/lib.rs",
            "--run",
            FIRST_RUN,
            "--why",
            "protect mapped work",
            "--json",
        ],
        session_id,
    );
    assert!(claimed.status.success());
    assert_eq!(
        json_output(&claimed)["payload"]["data"]["session_mapping_publication"]["status"],
        "published"
    );
    let reservation_id = reservation_id(&claimed);
    fs::remove_file(fixtures::main_marker(repository.path()).expect("find the run marker"))
        .expect("coordination marker should remove");

    let mapped = run_berth_with_session(
        repository.path(),
        &["check", "file:src/lib.rs", "--json"],
        session_id,
    );
    assert!(mapped.status.success());
    assert_eq!(json_output(&mapped)["status"], "clear");

    let mapping_before_checkpoint =
        fs::read(repository.path().join(SESSION_MAPPING_PATH)).expect("mapping should read");
    let checkpointed = run_berth_with_session(
        repository.path(),
        &["release", &reservation_id, "--json"],
        session_id,
    );
    assert_reservation_open(&checkpointed);
    assert_eq!(
        json_output(&checkpointed)["payload"]["data"]["session_mapping_publication"]["status"],
        "published"
    );
    assert!(
        !fs::read_to_string(repository.path().join(SESSION_MAPPING_PATH))
            .expect("retired mapping should read")
            .contains(session_id)
    );
    let next_claim = claim(
        repository.path(),
        "file:tests/base.rs",
        FIRST_RUN,
        "docs/session.md",
        "phase-after-checkpoint",
    );
    assert!(next_claim.status.success());
    fs::remove_file(fixtures::main_marker(repository.path()).expect("find the run marker"))
        .expect("coordination marker should remove");
    let retired = run_berth_with_session(
        repository.path(),
        &["check", "file:tests/base.rs", "--json"],
        session_id,
    );
    assert_eq!(retired.status.code(), Some(1));
    assert_eq!(json_output(&retired)["status"], "blocked_by_overlap");

    fs::write(
        repository.path().join(SESSION_MAPPING_PATH),
        stale_session_index::without_journal_position(&mapping_before_checkpoint)
            .expect("index with a journal position"),
    )
    .expect("stale mapping should write");
    let stale = run_berth_with_session(
        repository.path(),
        &["check", "file:tests/base.rs", "--json"],
        session_id,
    );
    assert_eq!(stale.status.code(), Some(5));
    let stale_json = json_output(&stale);
    assert_eq!(stale_json["payload"]["kind"], "coordination_identity");
    assert_eq!(
        stale_json["payload"]["data"]["kind"],
        "stale_session_mapping"
    );
    assert_eq!(
        stale_json["payload"]["data"]["recovery_actions"][0]["kind"],
        "clear_session_mapping"
    );
}

#[test]
fn session_mapping_selects_its_reservation_while_marker_only_check_is_ambiguous() {
    let repository = initialized_repository();
    let session_id = "same-run-reservations";
    let first = run_berth_with_session(
        repository.path(),
        &[
            "claim",
            "file:first.txt",
            "--run",
            FIRST_RUN,
            "--why",
            "protect first phase",
            "--json",
        ],
        session_id,
    );
    assert!(first.status.success());
    let first_reservation_id = reservation_id(&first);
    let second = claim(
        repository.path(),
        "file:second.txt",
        FIRST_RUN,
        "docs/session.md",
        "second-phase",
    );
    assert!(second.status.success());
    let second_reservation_id = reservation_id(&second);

    let session_check = run_berth_with_session(
        repository.path(),
        &["check", "file:second.txt", "--json"],
        session_id,
    );
    let marker_check = run_berth(repository.path(), &["check", "file:second.txt", "--json"]);
    let session_envelope = json_output(&session_check);
    let marker_envelope = json_output(&marker_check);
    let mut expected_candidate_ids = vec![first_reservation_id.clone(), second_reservation_id];
    expected_candidate_ids.sort();

    assert!(session_check.status.success());
    assert_eq!(session_envelope["status"], "clear");
    // The sibling already declares the path, so the mapped reservation is not widened onto it.
    assert_eq!(
        session_envelope["payload"]["data"]["acquisition"]["kind"],
        "already_held"
    );
    assert_eq!(
        session_envelope["payload"]["data"]["acquisition"]["reservation_id"],
        first_reservation_id
    );
    assert_eq!(marker_check.status.code(), Some(1));
    assert_eq!(
        marker_envelope["status"],
        "ambiguous_active_run_reservations"
    );
    let candidates = expected_candidate_ids
        .iter()
        .map(|id| {
            if id == &first_reservation_id {
                format!("`{id}` (session {session_id})")
            } else {
                format!("`{id}` (no session)")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        marker_envelope["message"],
        identity_refusals::ambiguous_first_touch_message(repository.path(), &candidates)
    );
    assert_eq!(
        marker_envelope["payload"]["data"]["candidate_reservation_ids"],
        serde_json::json!(expected_candidate_ids)
    );
}

#[test]
fn mapping_publication_failures_are_reported_by_claim_and_checkpoint() {
    let claim_repository = initialized_repository();
    fs::create_dir(claim_repository.path().join(SESSION_MAPPING_PATH))
        .expect("mapping destination directory should exist");
    let claimed = run_berth_with_session(
        claim_repository.path(),
        &[
            "claim",
            "file:claim.txt",
            "--run",
            FIRST_RUN,
            "--why",
            "exercise mapping failure",
            "--json",
        ],
        "claim-publication-failure",
    );
    assert!(claimed.status.success());
    assert_eq!(
        json_output(&claimed)["payload"]["data"]["session_mapping_publication"]["status"],
        "unavailable"
    );

    let checkpoint_repository = initialized_repository();
    commit_phase_work(checkpoint_repository.path(), "checkpoint.txt");
    let checkpoint_claim = run_berth_with_session(
        checkpoint_repository.path(),
        &[
            "claim",
            "file:checkpoint.txt",
            "--run",
            FIRST_RUN,
            "--why",
            "exercise checkpoint mapping failure",
            "--json",
        ],
        "checkpoint-publication-failure",
    );
    assert!(checkpoint_claim.status.success());
    let reservation_id = reservation_id(&checkpoint_claim);
    fs::remove_file(checkpoint_repository.path().join(SESSION_MAPPING_PATH))
        .expect("mapping file should remove");
    fs::create_dir(checkpoint_repository.path().join(SESSION_MAPPING_PATH))
        .expect("mapping destination directory should exist");
    let checkpointed = run_berth_with_session(
        checkpoint_repository.path(),
        &["release", &reservation_id, "--json"],
        "checkpoint-publication-failure",
    );
    assert_reservation_open(&checkpointed);
    assert_eq!(
        json_output(&checkpointed)["payload"]["data"]["session_mapping_publication"]["status"],
        "unavailable"
    );
}

#[test]
fn integrate_rejects_every_invalid_coordination_identity() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let integration_root =
        add_worktree(repository.path(), worktrees.path(), "identity-integration");
    let session_id = "integration-session";
    let mapped_claim = run_berth_with_session(
        repository.path(),
        &["claim", "file:mapped-holder", "--run", FIRST_RUN, "--json"],
        session_id,
    );
    assert!(mapped_claim.status.success());
    let mapped_id = reservation_id(&mapped_claim);
    let mapping_path = repository.path().join(SESSION_MAPPING_PATH);
    let stale_mapping = fs::read(&mapping_path).expect("session mapping should read");
    let integrating_claim = claim(
        &integration_root,
        "file:integrating",
        SECOND_RUN,
        "docs/integrating.md",
        "integration",
    );
    assert!(integrating_claim.status.success());
    let integrating_id = reservation_id(&integrating_claim);
    commit_work(
        &integration_root,
        "integrating",
        "integration work\n",
        "integration work",
    );

    let rejected = run_berth_with_session(
        &integration_root,
        &["integrate", &integrating_id, "--json"],
        session_id,
    );
    assert_eq!(rejected.status.code(), Some(5));
    let mismatch = json_output(&rejected);
    assert_integration_identity_rejection(&mismatch, "session_worktree_mismatch", &[]);
    let message = mismatch["message"]
        .as_str()
        .expect("read the mismatch message");
    let integration_root = integration_root
        .canonicalize()
        .expect("canonical integration root");
    let holding_root = repository.path().canonicalize().expect("canonical holder");
    let reason = &mismatch["payload"]["data"]["reason"];
    let holding_worktree_id = reason["holding_worktree_id"]
        .as_str()
        .expect("holder worktree id");
    let issuing_worktree_id = reason["issuing_worktree_id"]
        .as_str()
        .expect("issuing worktree id");
    let holding_root = holding_root.display();
    let integration_folder = integration_root.display();
    assert_eq!(
        message,
        format!(
            "Reservation {mapped_id} for coordination run {FIRST_RUN} is active in {holding_root} ({holding_worktree_id}). This command ran in {integration_folder} ({issuing_worktree_id}). Session key {session_id:?} selects this reservation. This session works under the work name of {holding_root}. The step belongs to the work in {integration_folder} for reservation {integrating_id}. Run the step from the session that has that work. For unit work, dispatch the step to the worker of that phase. Run `cargo-berth board --json` in that session to verify the reservation. No state changed."
        )
    );

    fixtures::assert_integrated(&run_berth(
        repository.path(),
        &["release", &mapped_id, "--json"],
    ));
    let stale_mapping = stale_session_index::without_journal_position(&stale_mapping)
        .expect("index with a journal position");
    fs::write(&mapping_path, stale_mapping).expect("stale session mapping should write");
    let rejected = run_berth_with_session(
        &integration_root,
        &["integrate", &integrating_id, "--json"],
        session_id,
    );
    let rejected_json = json_output(&rejected);
    assert_eq!(rejected.status.code(), Some(5));
    assert_eq!(rejected_json["status"], "invalid_input");
    assert_integration_identity_rejection(
        &rejected_json,
        "stale_session_mapping",
        &["clear_session_mapping"],
    );
    let diagnostic = rejected_json["message"]
        .as_str()
        .expect("rejection should have a message");
    assert!(diagnostic.contains("Harness session mapping"));
    assert!(!diagnostic.contains("coordination-run marker"));

    let administrative_root = git_stdout(&integration_root, &["rev-parse", "--absolute-git-dir"]);
    fs::write(
        fixtures::checkout_files(Path::new(&administrative_root))
            .and_then(|files| files.marker())
            .expect("find the run marker"),
        format!("{FIRST_RUN}\n"),
    )
    .expect("stale marker should write");
    let rejected = run_berth(&integration_root, &["integrate", &integrating_id, "--json"]);
    assert_eq!(rejected.status.code(), Some(5));
    assert_integration_identity_rejection(
        &json_output(&rejected),
        "stale_marker_run",
        &["reconcile_and_sweep_marker"],
    );
}

#[test]
fn reference_transaction_gate_rejects_every_invalid_coordination_identity() {
    let repository = initialized_repository();
    assert_reference_transaction_rejects_stale_marker(&repository);
    fs::remove_file(fixtures::main_marker(repository.path()).expect("find the run marker"))
        .expect("stale marker should remove");
    assert_reference_transaction_rejects_stale_session_mapping(&repository);
    assert!(
        !fixtures::main_marker(repository.path())
            .expect("find the run marker")
            .exists()
    );
    assert_reference_transaction_rejects_session_worktree_mismatch(&repository);
}

#[test]
fn managed_gate_accepts_a_linked_worktree_session_owned_by_that_worktree() {
    let repository = initialized_repository();
    let previous = git_stdout(repository.path(), &["rev-parse", "refs/heads/main"]);
    let proposed = commit_work(
        repository.path(),
        "tests/linked-session.rs",
        "// linked session gate\n",
        "linked session gate",
    );
    let worktrees = tempdir().expect("worktree parent should exist");
    let linked_root = add_worktree(repository.path(), worktrees.path(), "linked-session-gate");
    let session_id = "linked-reference-transaction-session";
    let linked_claim = run_berth_with_session(
        &linked_root,
        &[
            "claim",
            "file:linked-session-holder",
            "--run",
            FIRST_RUN,
            "--why",
            "hold the linked checkout session",
            "--json",
        ],
        session_id,
    );
    assert!(linked_claim.status.success());
    let input = format!("{previous} {proposed} refs/heads/main\n");

    let permitted = run_managed_hook_with_session(
        repository.path(),
        &linked_root,
        "prepared",
        &input,
        session_id,
    );

    assert!(
        permitted.status.success(),
        "linked-worktree gate rejected its owning session: {}",
        String::from_utf8_lossy(&permitted.stderr)
    );
}

/// A Claude Code session's `git merge --ff-only` from the trunk checkout lands its lane.
///
/// Git hands its hooks the environment of whichever process ran git, and Claude Code sets
/// `CLAUDE_CODE_SESSION_ID` in every command its session runs. A session holding a
/// reservation in a lane that fast-forwards the trunk from the trunk checkout therefore
/// starts the reference-transaction gate with that variable set. The gate reads
/// `CARGO_BERTH_SESSION_ID` alone, so it does not validate the landing as the session's own
/// command run in the wrong worktree, and the trunk moves to the lane tip.
#[test]
fn a_trunk_fast_forward_under_only_the_claude_code_session_is_not_that_sessions_command() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");

    let fast_forward = fast_forward_trunk_to_a_session_lane(
        repository.path(),
        worktrees.path(),
        CLAUDE_CODE_SESSION_ENVIRONMENT,
    );

    let diagnostic = String::from_utf8_lossy(&fast_forward.merged.stderr);
    assert!(
        fast_forward.merged.status.success(),
        "the gate refused a fast-forward the Claude Code session only ran git for: {diagnostic}"
    );
    assert_eq!(
        git_stdout(repository.path(), &["rev-parse", "refs/heads/main"]),
        fast_forward.lane_tip
    );
    assert!(!diagnostic.contains("This command ran in"));
}

/// A trunk fast-forward under `CARGO_BERTH_SESSION_ID` is still that session's command.
///
/// A caller sets `CARGO_BERTH_SESSION_ID` on purpose, so the reference-transaction gate
/// validates the landing as the named session's command. That session's reservation is
/// active in the lane while the merge ran in the trunk checkout, so the gate refuses the
/// landing with the worktree mismatch and the trunk stays where it was.
#[test]
fn a_trunk_fast_forward_under_the_berth_session_still_reports_the_session_worktree_mismatch() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");

    let fast_forward = fast_forward_trunk_to_a_session_lane(
        repository.path(),
        worktrees.path(),
        SESSION_ENVIRONMENT,
    );

    let diagnostic = String::from_utf8_lossy(&fast_forward.merged.stderr);
    assert!(
        !fast_forward.merged.status.success(),
        "the gate permitted a fast-forward run outside the session's worktree"
    );
    assert!(diagnostic.contains("is active in"), "{diagnostic}");
    assert!(diagnostic.contains("This command ran in"), "{diagnostic}");
    assert_eq!(
        git_stdout(repository.path(), &["rev-parse", "refs/heads/main"]),
        fast_forward.trunk_before
    );
}

#[test]
fn a_managed_hook_that_does_not_report_its_issuing_directory_requires_reinitialization() {
    let repository = initialized_repository();
    let previous = git_stdout(repository.path(), &["rev-parse", "refs/heads/main"]);
    let proposed = commit_work(
        repository.path(),
        "tests/uncaptured-hook.rs",
        "// uncaptured hook gate\n",
        "uncaptured hook gate",
    );
    let worktrees = tempdir().expect("worktree parent should exist");
    let linked_root = add_worktree(repository.path(), worktrees.path(), "uncaptured-hook-gate");
    let session_id = "uncaptured-reference-transaction-session";
    let linked_claim = run_berth_with_session(
        &linked_root,
        &[
            "claim",
            "file:uncaptured-hook-holder",
            "--run",
            FIRST_RUN,
            "--why",
            "hold the uncaptured hook issuing session",
            "--json",
        ],
        session_id,
    );
    assert!(linked_claim.status.success());
    let hook_path = repository.path().join(HOOK_PATH);
    let managed_hook = fs::read_to_string(&hook_path).expect("managed hook should read");
    let issuing_directory_capture = format!(
        "{REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT}=$PWD\nexport {REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT}\n"
    );
    let uncaptured_hook = managed_hook.replace(&issuing_directory_capture, "");
    assert_ne!(uncaptured_hook, managed_hook);
    write_private_hook(&hook_path, uncaptured_hook);
    let input = format!("{previous} {proposed} refs/heads/main\n");

    let rejected = run_managed_hook_with_session(
        repository.path(),
        &linked_root,
        "prepared",
        &input,
        session_id,
    );
    let diagnostic = String::from_utf8_lossy(&rejected.stderr);

    assert_eq!(rejected.status.code(), Some(5));
    assert!(diagnostic.contains("cargo-berth init"));
    assert!(diagnostic.contains("CARGO_BERTH_BYPASS=1"));
    assert!(!diagnostic.contains("is active in"));
    assert!(!diagnostic.contains("This command ran in"));
}

#[test]
fn unavailable_session_mapping_falls_through_to_marker_and_environment() {
    let repository = initialized_repository();
    let claimed = claim(
        repository.path(),
        "file:src/lib.rs",
        FIRST_RUN,
        "docs/session.md",
        "phase-session",
    );
    assert!(claimed.status.success());
    let mapping_path = repository.path().join(SESSION_MAPPING_PATH);

    fs::write(&mapping_path, "not json\n").expect("corrupt mapping should write");
    let marker_fallback = run_berth_with_session(
        repository.path(),
        &["check", "file:src/lib.rs", "--json"],
        "session-corrupt-marker",
    );
    assert!(marker_fallback.status.success());
    assert_eq!(json_output(&marker_fallback)["status"], "clear");

    fs::remove_file(&mapping_path).expect("mapping should remove");
    let absent_marker_fallback = run_berth_with_session(
        repository.path(),
        &["check", "file:src/lib.rs", "--json"],
        "session-absent-marker",
    );
    assert!(absent_marker_fallback.status.success());

    fs::write(&mapping_path, "not json\n").expect("corrupt mapping should write");
    fs::remove_file(fixtures::main_marker(repository.path()).expect("find the run marker"))
        .expect("coordination marker should remove");
    let environment_fallback = run_berth_with_session_and_run(
        repository.path(),
        &["check", "file:src/lib.rs", "--json"],
        "session-corrupt-environment",
        FIRST_RUN,
    );
    assert!(environment_fallback.status.success());
    assert_eq!(json_output(&environment_fallback)["status"], "clear");

    fs::remove_file(&mapping_path).expect("mapping should remove");
    let absent_environment_fallback = run_berth_with_session_and_run(
        repository.path(),
        &["check", "file:src/lib.rs", "--json"],
        "session-absent-environment",
        FIRST_RUN,
    );
    assert!(absent_environment_fallback.status.success());
}

#[test]
fn session_mapping_survives_unavailable_marker_publication() {
    let repository = initialized_repository();
    let marker_path = fixtures::main_marker(repository.path()).expect("find the run marker");
    let entry = marker_path.parent().expect("find the checkout entry");
    let original_permissions = fs::metadata(entry)
        .expect("entry metadata should read")
        .permissions();
    let mut read_only_permissions = original_permissions.clone();
    read_only_permissions.set_mode(0o555);
    fs::set_permissions(entry, read_only_permissions).expect("entry should become read-only");
    let claimed = run_berth_with_session(
        repository.path(),
        &[
            "claim",
            "file:src/lib.rs",
            "--run",
            FIRST_RUN,
            "--why",
            "protect mapped work",
            "--json",
        ],
        "session-without-marker",
    );
    fs::set_permissions(entry, original_permissions).expect("entry permissions should restore");
    assert!(claimed.status.success());
    assert_eq!(
        json_output(&claimed)["payload"]["data"]["marker_publication"]["status"],
        "unavailable"
    );
    assert!(!marker_path.exists());

    let mapped = run_berth_with_session(
        repository.path(),
        &["check", "file:src/lib.rs", "--json"],
        "session-without-marker",
    );
    assert!(mapped.status.success());
    assert_eq!(json_output(&mapped)["status"], "clear");
}

#[test]
fn init_installs_into_the_effective_core_hooks_path() {
    let repository = scratch_repository();
    git(
        repository.path(),
        &["config", "core.hooksPath", "custom-hooks"],
    );

    assert!(run_berth(repository.path(), &["init"]).status.success());
    let configured_hook = repository.path().join("custom-hooks/reference-transaction");
    assert!(configured_hook.is_file());
    assert!(!repository.path().join(HOOK_PATH).is_file());
    assert!(
        fs::read(configured_hook)
            .expect("configured hook should read")
            .windows("__reference-transaction".len())
            .any(|window| window == b"__reference-transaction")
    );
}

#[test]
fn retention_ref_writes_and_deletions_suppress_the_repository_root_hook() {
    let repository = initialized_repository();
    // Hook instrumentation is fixture metadata, not uncommitted branch work.
    fs::write(
        repository.path().join(".git/info/exclude"),
        "/repository-root-hooks/\n/reference-transaction-sentinel.log\n",
    )
    .expect("sentinel artifacts should be excluded from merge protection");
    commit_phase_work(repository.path(), "src/lib.rs");
    let sentinel_log = install_repository_root_reference_transaction_sentinel(repository.path());
    let control_ref = "refs/hook-sentinel/control";
    git(repository.path(), &["update-ref", control_ref, "HEAD"]);
    let control_entries =
        fs::read_to_string(&sentinel_log).expect("reference-transaction sentinel log should read");
    assert!(
        control_entries
            .lines()
            .any(|entry| entry.ends_with(control_ref)),
        "reference-transaction sentinel did not observe the control ref: {control_entries}"
    );

    let claimed = claim(
        repository.path(),
        "file:src/lib.rs",
        FIRST_RUN,
        "docs/retention-suppression.md",
        "retention suppression",
    );
    assert!(claimed.status.success());
    let reservation_id = reservation_id(&claimed);
    let retention_ref = format!("refs/cargo-berth/reservations/{reservation_id}");

    let checkpointed = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert_reservation_open(&checkpointed);
    assert_eq!(
        json_output(&checkpointed)["payload"]["data"]["status"],
        "checkpointed"
    );
    assert!(reference_exists(repository.path(), &retention_ref));

    GIT.run_without_hooks(repository.path(), ["switch", "--quiet", "main"]);
    GIT.run_without_hooks(
        repository.path(),
        ["merge", "--quiet", "--ff-only", "phase"],
    );
    let evidence = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert!(evidence.status.success());
    assert_eq!(
        json_output(&evidence)["payload"]["data"]["status"],
        "released"
    );
    let released = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert!(released.status.success());
    assert_eq!(
        json_output(&released)["payload"]["data"]["status"],
        "already_settled"
    );
    assert!(reference_exists(repository.path(), &retention_ref));

    let reconciled = run_berth(repository.path(), &["board", "--json"]);
    assert!(reconciled.status.success());
    assert!(!reference_exists(repository.path(), &retention_ref));
    let sentinel_entries = fs::read_to_string(sentinel_log)
        .expect("reference-transaction sentinel log should read after retention operations");
    let retention_entries = sentinel_entries
        .lines()
        .filter(|entry| entry.contains(" refs/cargo-berth/"))
        .collect::<Vec<_>>();
    assert!(
        retention_entries.is_empty(),
        "sentinel observed retention refs: {retention_entries:#?}"
    );
}

#[test]
fn retention_ref_transactions_have_constant_git_invocations_across_cardinalities() {
    // Each trace builds its own repository, so the four run on parallel threads.
    let [one_repair, three_repairs, one_deletion, three_deletions] = thread::scope(|scope| {
        [
            (1, RetentionRefPass::RepairOnly),
            (3, RetentionRefPass::RepairOnly),
            (1, RetentionRefPass::DeletionOnly),
            (3, RetentionRefPass::DeletionOnly),
        ]
        .map(|(reservation_count, pass)| {
            scope.spawn(move || trace_retention_ref_reconciliation(reservation_count, pass))
        })
        .map(|trace| {
            trace
                .join()
                .unwrap_or_else(|failure| panic::resume_unwind(failure))
        })
    });

    assert_same_git_invocation_sequence(&one_repair, &three_repairs);
    assert_same_git_invocation_sequence(&one_deletion, &three_deletions);
    for trace in [&one_repair, &three_repairs, &one_deletion, &three_deletions] {
        assert_one_suppressed_ref_transaction(trace);
    }
}

#[test]
fn managed_hook_dispatches_only_actionable_phase_and_reference_pairs() {
    let repository = initialized_repository();
    let spy = replace_managed_hook_executable_with_spy(repository.path());
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let trunk = format!("{base} {base} refs/heads/main\n");
    let prefix = format!("{base} {base} refs/heads/main-old\n");
    let detached = format!("{base} {base} HEAD\n");
    let remote = format!("{base} {base} refs/remotes/origin/main\n");
    let local_feature = format!("{base} {base} refs/heads/feature\n");
    let moved_trunk = format!("{base} {} refs/heads/main\n", "1".repeat(40));
    let moved_feature = format!("{base} {} refs/heads/feature\n", "1".repeat(40));

    for (phase, input) in [
        ("preparing", trunk.as_str()),
        ("aborted", trunk.as_str()),
        ("future-phase", trunk.as_str()),
        ("prepared", prefix.as_str()),
        ("prepared", detached.as_str()),
        ("prepared", remote.as_str()),
        ("committed", detached.as_str()),
        ("committed", remote.as_str()),
        ("prepared", trunk.as_str()),
        ("committed", trunk.as_str()),
        ("committed", local_feature.as_str()),
    ] {
        assert!(
            run_hook_script(repository.path(), phase, input, ReleaseValve::Unset)
                .status
                .success()
        );
    }
    assert!(!spy.phase_log.exists());

    assert!(
        run_hook_script(
            repository.path(),
            "prepared",
            &moved_trunk,
            ReleaseValve::Unset,
        )
        .status
        .success()
    );
    assert!(
        run_hook_script(
            repository.path(),
            "committed",
            &moved_feature,
            ReleaseValve::Set,
        )
        .status
        .success()
    );
    assert!(
        run_hook_script(
            repository.path(),
            "prepared",
            "one-field\n",
            ReleaseValve::Unset,
        )
        .status
        .success()
    );
    assert!(
        run_hook_script(
            repository.path(),
            "prepared",
            "invalid invalid refs/heads/feature\n",
            ReleaseValve::Unset,
        )
        .status
        .success()
    );

    assert_eq!(
        fs::read_to_string(&spy.phase_log)
            .expect("spy phase log should read")
            .lines()
            .collect::<Vec<_>>(),
        ["prepared", "committed", "prepared", "prepared"]
    );
}

macro_rules! managed_hook_phase_cases {
    ($($name:ident: $operation:ident => [$($phase:literal),*];)+) => {$(
        #[test]
        fn $name() {
            let phases = $operation();
            eprintln!("reference-transaction binary invocations: {}", phases.len());
            assert_eq!(phases, [$($phase),*]);
        }
    )+};
}
managed_hook_phase_cases! {
    managed_hook_reports_scenario_specific_binary_invocation_counts: committed_forced_trunk_integration_hook_phases => ["prepared", "committed"];
    managed_hook_reports_prepared_trunk_update_invocation_counts: prepared_trunk_update_hook_phases => ["prepared", "committed"];
    managed_hook_reports_feature_rebase_invocation_counts: committed_feature_rebase_hook_phases => ["committed"];
}

#[test]
fn managed_hook_replays_unchanged_transaction_bytes_into_the_binary() {
    let repository = initialized_repository();
    let spy = replace_managed_hook_executable_with_spy(repository.path());
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let input = format!("{base}\t{}  refs/heads/main", "1".repeat(40));

    let dispatched = run_hook_script(repository.path(), "prepared", &input, ReleaseValve::Unset);

    assert!(dispatched.status.success());
    assert_eq!(
        fs::read(&spy.stdin_log).expect("spy stdin log should read"),
        input.as_bytes()
    );
}

#[test]
fn managed_hook_sends_non_ascii_and_control_bytes_to_the_binary() {
    for reference_suffix in [
        b"control\x01byte".as_slice(),
        b"delete\x7fbyte".as_slice(),
        b"non-utf8\xff".as_slice(),
    ] {
        let repository = initialized_repository();
        let spy = replace_managed_hook_executable_with_spy(repository.path());
        let base = git_stdout(repository.path(), &["rev-parse", "main"]);
        let mut input = format!("{base} {base} refs/heads/").into_bytes();
        input.extend_from_slice(reference_suffix);
        input.push(b'\n');

        let dispatched = run_hook_script_bytes(repository.path(), "prepared", &input);

        assert!(dispatched.status.success());
        assert_eq!(
            fs::read_to_string(&spy.phase_log)
                .expect("spy phase log should read")
                .trim(),
            "prepared"
        );
        assert_eq!(
            fs::read(&spy.stdin_log).expect("spy stdin log should read"),
            input
        );
    }
}

/// Every step before the dispatch is a shell builtin. With `PATH` holding only a recording
/// `git`, a transaction the binary has no use for starts nothing while the trunk is a loose ref,
/// and only the `show-ref` trunk probe of a prepared run once the trunk is packed. Trunk and
/// listed gate-target updates still reach the binary byte for byte. A command the hook looked up
/// anywhere else would fail as not found on stderr.
#[test]
fn managed_hook_decides_without_starting_helper_processes() {
    let repository = initialized_repository();
    let spy = replace_managed_hook_executable_with_spy(repository.path());
    let recorder = tempdir().expect("recording git directory should exist");
    let git_log = recorder.path().join("git-invocations");
    let recording_git = recorder.path().join(GIT_BINARY);
    fs::write(
        &recording_git,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexec {} \"$@\"\n",
            shell_single_quoted(&git_log),
            shell_single_quoted(&git_binary()),
        ),
    )
    .expect("recording git should write");
    let mut permissions = fs::metadata(&recording_git)
        .expect("recording git metadata should read")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&recording_git, permissions).expect("recording git should be executable");
    OpenOptions::new()
        .append(true)
        .create(true)
        .open(repository.path().join(GATE_TARGETS_PATH))
        .and_then(|mut targets| targets.write_all(b"refs/heads/integration\n"))
        .expect("gate target should list");
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let hook_run = |phase: &str, input: &str| {
        let output = run_hook_script_bytes_with_command_search_path(
            repository.path(),
            phase,
            input.as_bytes(),
            recorder.path().as_os_str(),
        );
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{phase} hook run: {output:?}"
        );
    };

    hook_run(
        "committed",
        &format!("{base} {base} refs/remotes/origin/main\n{base} {base} HEAD\n"),
    );
    hook_run("prepared", &format!("{base} {base} refs/heads/feature\n"));

    assert!(!spy.phase_log.exists());
    assert!(!git_log.exists(), "a loose trunk ref answers the probe");

    git(
        repository.path(),
        &["-c", "core.hooksPath=/dev/null", "pack-refs", "--all"],
    );
    assert!(!repository.path().join(".git/refs/heads/main").exists());
    hook_run("prepared", &format!("{base} {base} refs/heads/feature\n"));

    assert!(!spy.phase_log.exists());
    assert_eq!(
        fs::read_to_string(&git_log).expect("git invocation log should read"),
        "show-ref --verify --quiet refs/heads/main\n"
    );

    fs::remove_file(&git_log).expect("git invocation log should remove");
    let trunk = format!("{}\t{base}  refs/heads/main", "0".repeat(40));
    let target = format!("{} {base} refs/heads/integration\n", "0".repeat(40));
    hook_run("prepared", &trunk);
    hook_run("prepared", &target);

    assert_eq!(spy.invoked_phases(), ["prepared", "prepared"]);
    assert_eq!(
        fs::read(&spy.stdin_log).expect("spy stdin log should read"),
        format!("{trunk}{target}").into_bytes()
    );
    assert!(!git_log.exists());
}

#[test]
fn renamed_trunk_refreshes_dispatch_before_next_prepared_update() {
    let repository = initialized_repository();
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);

    let renamed = git_output(repository.path(), &["branch", "-m", "main", "renamed"]);

    assert!(
        renamed.status.success(),
        "trunk rename failed: {}",
        String::from_utf8_lossy(&renamed.stderr)
    );
    // Git returns before the detached refresh worker publishes its context.
    let refresh_started_at = Instant::now();
    let refreshed = loop {
        let context = fs::read_to_string(repository.path().join(HOOK_CONTEXT_PATH))
            .expect("refreshed hook context should read");
        if context.contains("cargo_berth_trunk_reference='refs/heads/renamed'")
            || refresh_started_at.elapsed() >= SCHEDULING_ALLOWANCE
        {
            break context;
        }
        thread::sleep(POLL_INTERVAL);
    };
    assert!(
        refreshed.contains("cargo_berth_trunk_reference='refs/heads/renamed'"),
        "hook did not refresh after branch rename: {refreshed}; {}",
        String::from_utf8_lossy(&renamed.stderr)
    );
    assert!(!refreshed.contains("cargo_berth_trunk_reference='refs/heads/main'"));

    let spy = replace_managed_hook_executable_with_spy(repository.path());
    let prepared = run_hook_script(
        repository.path(),
        "prepared",
        &format!("{} {base} refs/heads/renamed\n", "0".repeat(40)),
        ReleaseValve::Unset,
    );
    assert!(prepared.status.success());
    assert_eq!(
        fs::read_to_string(spy.phase_log)
            .expect("spy phase log should read")
            .trim(),
        "prepared"
    );
}

#[test]
fn an_outdated_managed_hook_is_replaced_by_the_first_ref_transaction_it_dispatches() {
    let repository = initialized_repository();
    let hook_path = repository.path().join(HOOK_PATH);
    let current = fs::read_to_string(&hook_path).expect("managed hook should read");
    let outdated = hook_written_before_template_fingerprints(&current);
    write_private_hook(&hook_path, &outdated);

    git(repository.path(), &["branch", "outdated-hook-trigger"]);

    assert_eq!(
        fs::read_to_string(&hook_path).expect("replaced hook should read"),
        current
    );
    assert_ne!(
        fs::metadata(&hook_path)
            .expect("replaced hook metadata should read")
            .permissions()
            .mode()
            & 0o111,
        0
    );
}

#[test]
fn a_current_managed_hook_is_left_in_place_by_the_ref_transactions_it_dispatches() {
    let repository = initialized_repository();
    let hook_path = repository.path().join(HOOK_PATH);
    let current = fs::read(&hook_path).expect("managed hook should read");
    let before = HookFileIdentity::read(&hook_path);
    let head = git_stdout(repository.path(), &["rev-parse", "HEAD"]);

    git(repository.path(), &["branch", "current-hook-trigger"]);
    let direct = run_private_hook(
        repository.path(),
        "committed",
        &format!("{} {head} refs/heads/current-hook-direct\n", "0".repeat(40)),
    );

    assert!(
        direct.status.success(),
        "{}",
        String::from_utf8_lossy(&direct.stderr)
    );
    assert_eq!(HookFileIdentity::read(&hook_path), before);
    assert_eq!(
        fs::read(&hook_path).expect("managed hook should read"),
        current
    );
}

#[test]
fn a_user_owned_hook_that_starts_cargo_berth_is_never_rewritten() {
    let repository = initialized_repository();
    let hook_path = repository.path().join(HOOK_PATH);
    let managed = fs::read_to_string(&hook_path).expect("managed hook should read");
    let user_owned = hook_written_before_template_fingerprints(&managed)
        .replace(&format!("{REFERENCE_TRANSACTION_MARKER}\n"), "");
    assert!(!user_owned.contains(REFERENCE_TRANSACTION_MARKER));
    write_private_hook(&hook_path, &user_owned);
    let head = git_stdout(repository.path(), &["rev-parse", "HEAD"]);

    let dispatched = run_hook_script(
        repository.path(),
        "committed",
        &format!("{} {head} refs/heads/user-hook-probe\n", "0".repeat(40)),
        ReleaseValve::Unset,
    );

    assert!(
        dispatched.status.success(),
        "{}",
        String::from_utf8_lossy(&dispatched.stderr)
    );
    assert_eq!(
        fs::read_to_string(&hook_path).expect("user-owned hook should read"),
        user_owned
    );
}

#[test]
fn deleting_trunk_with_one_unrelated_same_tip_branch_leaves_dispatch_unchanged() {
    for advance_unrelated in [false, true] {
        let repository = initialized_repository();
        let root = repository.path();
        git(root, &["checkout", "--quiet", "-b", "unrelated", "main"]);
        let hook_path = root.join(HOOK_PATH);
        let installed = fs::read(&hook_path).expect("managed hook should read");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join(LOCK_PATH))
            .expect("mutation lock should open");
        lock.try_lock().expect("test should hold mutation lock");

        let deleted = if advance_unrelated {
            let base = git_stdout(root, &["rev-parse", "main"]);
            let next = commit_with_head_tree(root, &base, "unrelated advance");
            let input = format!(
                "delete refs/heads/main {base}\nupdate refs/heads/unrelated {next} {base}\n"
            );
            let mut child = git_command(BERTH_EXECUTABLE)
                .args(["--no-optional-locks", "update-ref", "--stdin"])
                .current_dir(root)
                .env_remove(BYPASS_ENVIRONMENT)
                .env(LOCK_CONTENTION_TOLERANCE_ENVIRONMENT, "50")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("mixed ref transaction should start");
            child
                .stdin
                .take()
                .expect("ref transaction stdin should exist")
                .write_all(input.as_bytes())
                .expect("ref transaction stdin should write");
            child
                .wait_with_output()
                .expect("ref transaction should finish")
        } else {
            GIT.output_with_environment(
                root,
                &["branch", "-D", "main"],
                LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
                "50",
            )
        };

        assert!(
            deleted.status.success(),
            "trunk deletion failed (advance unrelated: {advance_unrelated}): {}",
            String::from_utf8_lossy(&deleted.stderr)
        );
        let retained = fs::read(&hook_path).expect("retained hook should read");
        assert_eq!(retained, installed);
        assert!(
            fs::read_to_string(root.join(HOOK_CONTEXT_PATH))
                .expect("retained hook context should read")
                .contains("cargo_berth_trunk_reference='refs/heads/main'")
        );
    }
}

#[test]
fn deleting_trunk_with_two_proven_same_tip_renames_leaves_dispatch_unchanged() {
    let repository = initialized_repository();
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "branch",
            "-m",
            "main",
            "candidate-a",
        ],
    );
    for candidate in ["main", "candidate-b", "candidate-c"] {
        git(
            repository.path(),
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "branch",
                candidate,
                "candidate-a",
            ],
        );
    }
    let hook_path = repository.path().join(HOOK_PATH);
    let installed = fs::read(&hook_path).expect("managed hook should read");
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "branch",
            "-m",
            "main",
            "candidate-d",
        ],
    );
    for candidate in ["candidate-a", "candidate-d"] {
        let candidate_reference = format!("refs/heads/{candidate}");
        assert_eq!(
            git_stdout(
                repository.path(),
                &[
                    "reflog",
                    "show",
                    "--max-count=1",
                    "--format=%gs",
                    &candidate_reference,
                ],
            ),
            format!("Branch: renamed refs/heads/main to {candidate_reference}")
        );
    }
    let deleted_object_id = "0".repeat(base.len());

    let refreshed = run_hook_script(
        repository.path(),
        "committed",
        &format!("{base} {deleted_object_id} refs/heads/main\n"),
        ReleaseValve::Unset,
    );

    assert!(
        refreshed.status.success(),
        "committed trunk deletion hook failed: {}",
        String::from_utf8_lossy(&refreshed.stderr)
    );
    let retained = fs::read(&hook_path).expect("retained hook should read");
    assert_eq!(retained, installed);
    assert!(
        fs::read_to_string(repository.path().join(HOOK_CONTEXT_PATH))
            .expect("retained hook context should read")
            .contains("cargo_berth_trunk_reference='refs/heads/main'")
    );
}

/// `git gc --auto` packs refs after ordinary commits, and git reports each loose ref it prunes
/// as a deletion even though the branch lives on in `packed-refs`.
#[test]
fn packing_a_loose_trunk_ref_leaves_dispatch_unchanged_without_a_notice() {
    let repository = initialized_repository();
    let loose_trunk = repository.path().join(".git/refs/heads/main");
    assert!(
        loose_trunk.exists(),
        "the fixture trunk ref should start loose"
    );
    let hook_path = repository.path().join(HOOK_PATH);
    let installed = fs::read(&hook_path).expect("managed hook should read");
    let before = HookFileIdentity::read(&hook_path);

    let packed = git_output(repository.path(), &["pack-refs", "--all", "--prune"]);

    assert!(
        packed.status.success(),
        "pack-refs failed: {}",
        String::from_utf8_lossy(&packed.stderr)
    );
    assert!(
        !loose_trunk.exists(),
        "pack-refs should prune the loose trunk ref"
    );
    assert!(
        fs::read_to_string(repository.path().join(".git/packed-refs"))
            .expect("packed refs should read")
            .contains(" refs/heads/main\n")
    );
    assert!(
        packed.stderr.is_empty(),
        "pruning a packed trunk ref is not a deletion: {}",
        String::from_utf8_lossy(&packed.stderr)
    );
    assert_eq!(HookFileIdentity::read(&hook_path), before);
    assert_eq!(
        fs::read(&hook_path).expect("managed hook should read"),
        installed
    );
}

#[test]
fn packing_two_gated_refs_at_the_same_tip_succeeds_without_a_refusal() {
    let repository = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    GIT.run_without_hooks(repository.root(), ["branch", "style/main", "main"]);
    let lane = repository.lane("packing-lane", "style/main");
    let claimed = repository.claim(&lane, "file:shared.txt", FIRST_RUN, Some("style/main"));
    assert_success(&claimed);
    set_gate_mode(repository.root(), "enforce");
    let tip = git_stdout(repository.root(), &["rev-parse", "main"]);
    assert_eq!(
        git_stdout(repository.root(), &["rev-parse", "style/main"]),
        tip
    );
    let before = fs::read(repository.root().join(JOURNAL_PATH)).expect("journal before packing");

    let packed = git_output(repository.root(), &["pack-refs", "--all"]);

    assert!(
        packed.status.success(),
        "packing unchanged gated refs must succeed: {}",
        String::from_utf8_lossy(&packed.stderr)
    );
    assert!(
        packed.stderr.is_empty(),
        "packing unchanged gated refs must not report a refusal: {}",
        String::from_utf8_lossy(&packed.stderr)
    );
    let packed_refs = fs::read_to_string(repository.root().join(".git/packed-refs"))
        .expect("packed refs should read");
    for reference in ["refs/heads/main", "refs/heads/style/main"] {
        assert!(
            packed_refs.contains(&format!("{tip} {reference}\n")),
            "{packed_refs}"
        );
    }
    assert_eq!(
        fs::read(repository.root().join(JOURNAL_PATH)).expect("journal after packing"),
        before
    );
}

#[test]
fn stale_trunk_reference_invokes_for_a_prepared_local_update() {
    let repository = initialized_repository();
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let renamed = git_output(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "branch",
            "-m",
            "main",
            "renamed",
        ],
    );
    assert!(renamed.status.success());
    let spy = replace_managed_hook_executable_with_spy(repository.path());

    let prepared = run_hook_script(
        repository.path(),
        "prepared",
        &format!("{base} {base} refs/heads/renamed\n"),
        ReleaseValve::Unset,
    );

    assert!(prepared.status.success());
    assert_eq!(
        fs::read_to_string(spy.phase_log)
            .expect("spy phase log should read")
            .trim(),
        "prepared"
    );
}

#[test]
fn filtered_three_commit_rebase_succeeds_with_live_hooks() {
    let repository = gate_fixtures::THREE_COMMIT_REBASE.instantiate();
    let gate_fixtures::ThreeCommitRebaseHistory { source_tip } =
        recorded_history::read(repository.path());
    run_three_commit_rebase_sample(repository.path(), &source_tip, RebaseHookMode::FilteredLive);
}

#[test]
fn filtered_three_commit_rebase_succeeds_with_bypassed_hooks() {
    let repository = gate_fixtures::THREE_COMMIT_REBASE.instantiate();
    let gate_fixtures::ThreeCommitRebaseHistory { source_tip } =
        recorded_history::read(repository.path());
    run_three_commit_rebase_sample(
        repository.path(),
        &source_tip,
        RebaseHookMode::FilteredBypass,
    );
}

#[test]
fn managed_hook_fails_open_and_marks_a_bypass_for_an_unavailable_binary() {
    let repository = initialized_repository();
    let hook_path = repository.path().join(HOOK_PATH);
    let installed = fs::read_to_string(&hook_path).expect("managed hook should read");
    let broken = pin_managed_hook_executable(&installed, Path::new("/missing/cargo-berth"));
    write_private_hook(&hook_path, broken);
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let input = format!("{} {base} refs/heads/main\n", "0".repeat(40));

    let permitted = run_hook_script(repository.path(), "prepared", &input, ReleaseValve::Unset);
    assert!(permitted.status.success());
    let expected = "cargo-berth trunk gate executable is unavailable at /missing/cargo-berth. The hook permits this ref transaction. Rerun cargo berth init after restoring cargo-berth. CARGO_BERTH_BYPASS=1 remains the explicit override.\n";
    assert_eq!(String::from_utf8_lossy(&permitted.stderr), expected);

    let bypassed = run_hook_script_with_bypassed_merge_identity(
        repository.path(),
        "prepared",
        &input,
        ReleaseValve::Set,
        "inherited-\"quoted\\identity",
    );
    assert!(bypassed.status.success());
    assert_eq!(String::from_utf8_lossy(&bypassed.stderr), expected);
    assert_eq!(pending_bypass_count(repository.path()), 1);
    let marker = pending_bypass_marker(repository.path());
    let bypassed_merge = marker["cause"]["bypassed_merge"]
        .as_str()
        .expect("pending marker should carry a bypassed merge identity");
    assert!(bypassed_merge.starts_with("git-process-"));
    assert!(
        bypassed_merge
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    );
}

fn repository_with_bypass_record() -> (TempDir, String) {
    let repository = initialized_repository();
    let root = repository.path();
    let base = git_stdout(root, &["rev-parse", "main"]);
    let input = format!("{} {base} refs/heads/main\n", "0".repeat(40));
    let bypass = run_hook_script(root, "prepared", &input, ReleaseValve::Set);
    assert!(bypass.status.success());
    (repository, input)
}

#[test]
fn init_prepares_a_missing_checkpoint_below_the_refresh_interval() {
    let (repository, _) = repository_with_bypass_record();
    let root = repository.path();
    let checkpoint = root
        .join(JOURNAL_PATH)
        .with_file_name("replay-checkpoint.json");
    assert!(!checkpoint.exists());
    let result = run_berth(root, &["init"]);
    assert!(result.status.success(), "{result:?}");
    assert!(checkpoint.is_file());
}

#[test]
fn init_reports_a_failed_checkpoint_write() {
    let (repository, _) = repository_with_bypass_record();
    let root = repository.path();
    let checkpoint = root
        .join(JOURNAL_PATH)
        .with_file_name("replay-checkpoint.json");
    fs::create_dir(checkpoint).expect("block checkpoint publication");
    let result = run_berth(root, &["init", "--json"]);
    assert!(!result.status.success());
    let envelope = json_output(&result);
    assert_eq!(envelope["status"], "ledger_unreadable");
    assert!(
        envelope["message"]
            .as_str()
            .expect("diagnostic")
            .contains("store the replay checkpoint")
    );
}

#[test]
fn init_after_install_replaces_an_invalid_checkpoint_before_the_next_gate() {
    let (repository, input) = repository_with_bypass_record();
    let root = repository.path();
    let journal = root.join(JOURNAL_PATH);
    let length = fs::metadata(&journal).expect("journal metadata").len();
    assert!(length > 0);
    let checkpoint = journal.with_file_name("replay-checkpoint.json");
    fs::write(&checkpoint, "invalid").expect("damage the checkpoint");

    let installed = run_berth(root, &["init"]);
    assert!(installed.status.success(), "{installed:?}");
    let contents = fs::read_to_string(&checkpoint).expect("read the checkpoint");
    let header: serde_json::Value =
        serde_json::from_str(contents.lines().next().expect("checkpoint header"))
            .expect("init must replace the invalid checkpoint");
    assert_eq!(header["end_offset"], length);

    let start = Instant::now();
    let gate = run_private_hook(root, "prepared", &input);
    assert!(gate.status.success(), "{gate:?}");
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn managed_hook_journals_an_environment_bypass_when_the_journal_is_writable() {
    let repository = initialized_repository();
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let input = format!("{} {base} refs/heads/main\n", "0".repeat(40));

    let bypassed = run_hook_script(repository.path(), "prepared", &input, ReleaseValve::Set);
    assert!(
        bypassed.status.success(),
        "bypass should succeed: {}",
        String::from_utf8_lossy(&bypassed.stderr)
    );
    let bypass_record = read_journal(repository.path())
        .into_iter()
        .find(|record| record["op"] == "bypass")
        .expect("environment bypass should be journalled");
    assert_eq!(bypass_record["action"], "integration");
    assert_eq!(bypass_record["cause"]["kind"], "environment_override");
    assert_eq!(pending_bypass_count(repository.path()), 0);
}

#[test]
fn pending_markers_import_the_action_they_name_and_default_to_integration() {
    let repository = initialized_repository();
    let common_git_directory = repository.path().join(".git");
    fs::write(
        common_git_directory.join(format!("{PENDING_PREFIX}edit-test.json")),
        concat!(
            r#"{"action":"editing","cause":{"kind":"environment_override","#,
            r#""bypassed_merge":"edit-hook-1"},"occurrence_time":{"status":"unavailable"}}"#,
            "\n"
        ),
    )
    .expect("editing marker should write");
    fs::write(
        common_git_directory.join(format!("{PENDING_PREFIX}git-test.json")),
        concat!(
            r#"{"cause":{"kind":"environment_override","bypassed_merge":"git-process-1"},"#,
            r#""occurrence_time":{"status":"unavailable"}}"#,
            "\n"
        ),
    )
    .expect("integration marker should write");
    assert_eq!(pending_bypass_count(repository.path()), 2);

    let board = run_berth(repository.path(), &["board", "--json"]);
    assert!(
        board.status.success(),
        "board should import the pending markers: {}",
        String::from_utf8_lossy(&board.stderr)
    );

    let mut actions: Vec<String> = journal_events(repository.path(), "bypass")
        .into_iter()
        .map(|record| {
            assert_eq!(record["cause"]["kind"], "environment_override");
            record["action"]
                .as_str()
                .expect("bypass record should name its action")
                .to_owned()
        })
        .collect();
    actions.sort();
    assert_eq!(actions, ["editing", "integration"]);
    assert_eq!(pending_bypass_count(repository.path()), 0);
}

#[test]
fn one_trunk_transaction_among_merge_hook_invocations_records_one_audit_fact() {
    let repository = initialized_repository();
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let trunk_input = format!("{} {base} refs/heads/main\n", "0".repeat(40));

    let trunk = run_hook_script(
        repository.path(),
        "prepared",
        &trunk_input,
        ReleaseValve::Set,
    );

    assert!(trunk.status.success());
    assert_eq!(environment_bypass_record_count(repository.path()), 1);
    let non_trunk_input = format!(
        "{base} {base} ORIG_HEAD\n{base} {base} AUTO_MERGE\n{base} {base} refs/heads/topic\n"
    );

    let non_trunk = run_hook_script(
        repository.path(),
        "prepared",
        &non_trunk_input,
        ReleaseValve::Set,
    );

    assert!(non_trunk.status.success());
    assert_eq!(environment_bypass_record_count(repository.path()), 1);
    assert_eq!(pending_bypass_count(repository.path()), 0);
    assert_eq!(non_trunk.stderr, [] as [u8; 0]);
}

#[test]
fn an_unconfigured_worktree_bypasses_without_writing_shared_audit_state() {
    let repository = initialized_repository();
    let configuration_path = repository.path().join(CONFIGURATION_PATH);
    let saved_configuration = repository.path().join("berth.toml.saved");
    fs::rename(&configuration_path, &saved_configuration).expect("configuration should move aside");
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let input = format!("{} {base} refs/heads/main\n", "0".repeat(40));

    let bypassed = run_hook_script(repository.path(), "prepared", &input, ReleaseValve::Set);

    assert!(
        bypassed.status.success(),
        "bypass must never fail a ref transaction: {}",
        String::from_utf8_lossy(&bypassed.stderr)
    );
    assert!(
        journal_events(repository.path(), "bypass").is_empty(),
        "an unenrolled worktree must not append a bypass record"
    );
    assert_eq!(pending_bypass_count(repository.path()), 0);
    assert_eq!(bypassed.stderr, [] as [u8; 0]);
}

#[test]
fn a_bypass_the_binary_cannot_record_still_leaves_a_marker() {
    let repository = initialized_repository();
    let hook_path = repository.path().join(HOOK_PATH);
    let installed = fs::read_to_string(&hook_path).expect("managed hook should read");
    let rejecting = installed.replace(
        "__reference-transaction \"$@\"",
        "__reference-transaction --not-a-flag \"$@\"",
    );
    assert_ne!(rejecting, installed);
    write_private_hook(&hook_path, rejecting);
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let input = format!("{} {base} refs/heads/main\n", "0".repeat(40));

    let bypassed = run_hook_script(repository.path(), "prepared", &input, ReleaseValve::Set);
    assert!(
        bypassed.status.success(),
        "bypass must never fail a ref transaction: {}",
        String::from_utf8_lossy(&bypassed.stderr)
    );
    let diagnostic = String::from_utf8_lossy(&bypassed.stderr);
    assert!(diagnostic.contains("could not record this bypass"));
    assert!(diagnostic.contains("CARGO_BERTH_BYPASS=1"));
    assert_eq!(pending_bypass_count(repository.path()), 1);
    assert!(
        journal_events(repository.path(), "bypass").is_empty(),
        "a bypass the binary never recorded must not appear in the journal"
    );
}

#[test]
fn a_trunk_bypass_without_an_invocation_directory_leaves_a_fallback_marker() {
    let repository = initialized_repository();
    let hook_path = repository.path().join(HOOK_PATH);
    let context_path = repository.path().join(HOOK_CONTEXT_PATH);
    let installed = fs::read_to_string(&context_path).expect("managed hook context should read");
    let policy_worktree_path =
        fs::canonicalize(repository.path()).expect("policy worktree should resolve");
    let policy_worktree = shell_single_quoted(&policy_worktree_path);
    let unavailable_policy_worktree =
        shell_single_quoted(&repository.path().join("unavailable-policy-worktree"));
    let detached = installed.replace(&policy_worktree, &unavailable_policy_worktree);
    assert_ne!(detached, installed);
    fs::write(&context_path, detached).expect("detached hook context should write");

    let directory = tempdir().expect("temporary parent should exist");
    let removed_directory = directory.path().join("removed");
    fs::create_dir(&removed_directory).expect("removable directory should exist");
    let command = format!(
        "cd {} && rmdir {} && exec {} prepared",
        shell_single_quoted(&removed_directory),
        shell_single_quoted(&removed_directory),
        shell_single_quoted(&hook_path),
    );
    let mut child = Command::new("sh")
        .args(["-c", &command])
        .env(BYPASS_ENVIRONMENT, "1")
        .env(EXECUTABLE_ENVIRONMENT, BERTH_EXECUTABLE)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("managed hook should run from a removed directory");
    child
        .stdin
        .take()
        .expect("managed hook stdin should exist")
        .write_all(
            b"0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 refs/heads/main\n",
        )
        .expect("reference transaction should write");

    let bypassed = child
        .wait_with_output()
        .expect("managed hook should finish from a removed directory");

    assert!(
        bypassed.status.success(),
        "bypass must never fail a ref transaction: {}",
        String::from_utf8_lossy(&bypassed.stderr)
    );
    let diagnostic = String::from_utf8_lossy(&bypassed.stderr);
    assert!(diagnostic.contains("could not resolve its invocation directory"));
    assert!(diagnostic.contains("could not record this bypass"));
    assert_eq!(pending_bypass_count(repository.path()), 1);
}

#[test]
fn an_unrecorded_binary_bypass_warns_without_blocking_the_ref_update() {
    let non_repository = tempdir().expect("non-repository directory should exist");

    let bypassed = run_berth_with_input_and_environment(
        non_repository.path(),
        &["__reference-transaction", "prepared", "refs/heads/main"],
        "one-field\n",
        BYPASS_ENVIRONMENT,
        "1",
        non_repository
            .path()
            .parent()
            .expect("temporary directory should have a parent"),
    );

    assert_eq!(bypassed.status.code(), Some(4));
    let invocation_directory = non_repository
        .path()
        .canonicalize()
        .expect("canonical directory");
    assert_eq!(
        String::from_utf8_lossy(&bypassed.stderr),
        format!(
            "cargo-berth took the CARGO_BERTH_BYPASS=1 override but could not confirm whether the \
             transaction named the trunk reference. Cannot parse the Git reference transaction from standard input: \
             reference-transaction line 1 must have exactly three fields. Neither the journal nor \
             a pending marker retained the audit fact. no containing git worktree could be found \
             for {}. This ref transaction remains permitted. Restore repository write access, \
             then rerun cargo berth init.\n",
            invocation_directory.display()
        )
    );
}

#[test]
fn a_bypass_without_an_invocation_directory_warns_without_blocking_the_ref_update() {
    let directory = tempdir().expect("temporary parent should exist");
    let removed_directory = directory.path().join("removed");
    fs::create_dir(&removed_directory).expect("removable directory should exist");
    let executable = Path::new(env!("CARGO_BIN_EXE_cargo-berth"));
    let command = format!(
        "cd {} && rmdir {} && exec {} __reference-transaction prepared refs/heads/main",
        shell_single_quoted(&removed_directory),
        shell_single_quoted(&removed_directory),
        shell_single_quoted(executable),
    );

    let mut child = Command::new("sh")
        .args(["-c", &command])
        .env(BYPASS_ENVIRONMENT, "1")
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("private gate should run from a removed directory");
    child
        .stdin
        .take()
        .expect("private gate stdin should exist")
        .write_all(
            b"0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 refs/heads/main\n",
        )
        .expect("reference transaction should write");
    let bypassed = child
        .wait_with_output()
        .expect("private gate should finish from a removed directory");

    assert_eq!(bypassed.status.code(), Some(4));
    let diagnostic = String::from_utf8_lossy(&bypassed.stderr);
    assert!(diagnostic.contains("took the CARGO_BERTH_BYPASS=1 override"));
    assert!(diagnostic.contains("could not resolve its invocation directory"));
    assert!(diagnostic.contains("override could not be recorded here"));
    assert!(diagnostic.contains("marker is being left to report it later"));
    assert!(diagnostic.contains("ref transaction remains permitted"));
    assert!(diagnostic.contains("rerun cargo berth init"));
}

#[test]
fn non_trunk_updates_and_an_unconfigured_trunk_gate_are_silent() {
    let repository = initialized_repository();
    let configuration_path = repository.path().join(CONFIGURATION_PATH);
    let saved_configuration = repository.path().join("berth.toml.saved");
    fs::rename(&configuration_path, &saved_configuration).expect("configuration should move aside");

    let checkout = git_output(repository.path(), &["checkout", "-b", "x"]);
    assert!(
        checkout.status.success(),
        "branch creation failed: {}",
        String::from_utf8_lossy(&checkout.stderr)
    );
    fs::write(repository.path().join("branch.txt"), "branch\n")
        .expect("branch source should write");
    git(repository.path(), &["add", "branch.txt"]);
    let commit = git_output(
        repository.path(),
        &["commit", "--quiet", "-m", "branch work"],
    );
    assert!(
        commit.status.success(),
        "branch commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );

    let branch_head = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    let main = git_stdout(repository.path(), &["rev-parse", "main"]);
    let possible_trunk = propose_trunk(repository.path(), &main, &branch_head);
    assert!(possible_trunk.status.success());
    assert_eq!(possible_trunk.stderr, [] as [u8; 0]);
}

#[test]
fn ungoverned_ref_lines_are_typed_ignored_entries_and_parse_denials_name_bypass() {
    let repository = initialized_repository();
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    fs::write(repository.path().join(JOURNAL_PATH), b"{}\n").expect("corrupt journal should write");

    let ignored = run_private_hook(
        repository.path(),
        "prepared",
        &format!("invalid invalid worktrees/foo/HEAD\n{base} {base} refs/heads/topic\n"),
    );
    assert!(ignored.status.success());

    let malformed = run_private_hook(repository.path(), "prepared", "one-field\n");
    assert_eq!(malformed.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&malformed.stderr).contains("CARGO_BERTH_BYPASS=1"));
}

#[test]
fn observe_enforce_and_one_use_force_apply_to_both_deferred_endpoints() {
    let repository = HISTORY_DEFERRED_ENDPOINT_FORCE.instantiate();
    let DeferredEndpointsHistory {
        base,
        requester_head,
        requester_root,
        requester_id,
        holder_id,
    } = recorded_history::read(repository.path());
    set_gate_mode(repository.path(), "enforce");

    let blocked = propose_trunk(repository.path(), &base, &requester_head);
    let denial = String::from_utf8_lossy(&blocked.stderr);
    assert!(!blocked.status.success());
    assert_denial_context(&denial, &requester_id, &holder_id);
    assert_eq!(git_stdout(repository.path(), &["rev-parse", "main"]), base);

    let forced = run_berth(
        &requester_root,
        &[
            "integrate",
            &requester_id,
            "--force",
            "--why",
            "accept the reviewed ordering exception",
            "--json",
        ],
    );
    assert!(
        forced.status.success(),
        "forced integration failed: {}",
        String::from_utf8_lossy(&forced.stdout)
    );
    assert_eq!(
        git_stdout(repository.path(), &["rev-parse", "main"]),
        requester_head
    );
    assert_forced_permit_consumed(repository.path());
}

#[test]
fn deferred_gate_observes_closed_stderr_then_enforces_every_entering_reservation() {
    let deferred_pair = deferred_pair(initialized_repository());
    let repository = &deferred_pair.repository;
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let blocked_head = commit_work(
        &deferred_pair.blocked_root,
        "src/lib.rs",
        "pub fn blocked_work() {}\n",
        "blocked work",
    );
    for case in [
        DeferredGateCase::ObserveClosedStderr,
        DeferredGateCase::EnforceEnteringReservations,
    ] {
        match case {
            DeferredGateCase::ObserveClosedStderr => {
                let executable = Path::new(env!("CARGO_BIN_EXE_cargo-berth"));
                let command = format!(
                    "exec {} __reference-transaction prepared refs/heads/main 2>&-",
                    shell_single_quoted(executable),
                );
                let mut child = Command::new("sh")
                    .args(["-c", &command])
                    .current_dir(repository.path())
                    .env(
                        REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT,
                        repository.path(),
                    )
                    .env_remove(BYPASS_ENVIRONMENT)
                    .env_remove(RUN_ENVIRONMENT)
                    .env_remove(SESSION_ENVIRONMENT)
                    .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
                    .stdin(Stdio::piped())
                    .spawn()
                    .expect("private gate should start with closed stderr");
                child
                    .stdin
                    .take()
                    .expect("private gate stdin should be piped")
                    .write_all(format!("{base} {blocked_head} refs/heads/main\n").as_bytes())
                    .expect("reference transaction should write");

                let status = child.wait().expect("private gate should exit");

                assert!(status.success());
                assert_eq!(status.code(), Some(0), "private gate must not abort");
            },
            DeferredGateCase::EnforceEnteringReservations => {
                let clear_root = add_worktree(
                    repository.path(),
                    deferred_pair.worktrees.path(),
                    "clear-request",
                );
                let clear = claim(
                    &clear_root,
                    "tree:tests",
                    THIRD_RUN,
                    "docs/clear.md",
                    "clear",
                );
                let clear_id = reservation_id(&clear);
                commit_work(
                    &clear_root,
                    "tests/clear.rs",
                    "// clear reservation\n",
                    "clear work",
                );
                git(
                    &clear_root,
                    &["merge", "--no-ff", "--no-edit", &blocked_head],
                );
                let previous = git_stdout(repository.path(), &["rev-parse", "main"]);
                set_gate_mode(repository.path(), "enforce");
                set_gate_mode(&clear_root, "enforce");

                let integration = run_berth(&clear_root, &["integrate", &clear_id, "--json"]);
                assert_eq!(integration.status.code(), Some(2));
                let denial = String::from_utf8_lossy(&integration.stdout);
                assert!(denial.contains(&deferred_pair.blocked_id));
                assert!(denial.contains(&deferred_pair.holder_id));
                assert_eq!(
                    git_stdout(repository.path(), &["rev-parse", "main"]),
                    previous
                );
            },
        }
    }
}

#[test]
fn integrate_rejects_a_stale_worktree_non_fast_forward() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let stale_root = add_worktree(repository.path(), worktrees.path(), "stale");
    let reservation = claim(&stale_root, "tree:src", FIRST_RUN, "docs/stale.md", "stale");
    let reservation_id = reservation_id(&reservation);
    let stale_head = commit_work(
        &stale_root,
        "src/stale.rs",
        "pub fn stale() {}\n",
        "stale work",
    );
    let newer_main = commit_work(
        repository.path(),
        "newer-main.txt",
        "newer main\n",
        "newer main",
    );

    let integration = run_berth(&stale_root, &["integrate", &reservation_id, "--json"]);
    assert_eq!(integration.status.code(), Some(4));
    let output = String::from_utf8_lossy(&integration.stdout);
    assert!(output.contains("non-fast-forward"));
    assert!(output.contains(&newer_main));
    assert!(output.contains(&stale_head));
    assert_eq!(
        git_stdout(repository.path(), &["rev-parse", "main"]),
        newer_main
    );
}

#[test]
fn unavailable_worktree_heads_surface_as_enforced_violations() {
    let deferred_pair = deferred_pair(initialized_repository());
    let repository = &deferred_pair.repository;
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let blocked_head = commit_work(
        &deferred_pair.blocked_root,
        "src/lib.rs",
        "pub fn unavailable_work() {}\n",
        "unavailable work",
    );
    set_gate_mode(repository.path(), "enforce");
    git(
        repository.path(),
        &[
            "worktree",
            "remove",
            "--force",
            deferred_pair
                .blocked_root
                .to_str()
                .expect("worktree path should be UTF-8"),
        ],
    );

    let blocked = propose_trunk(repository.path(), &base, &blocked_head);
    assert!(!blocked.status.success());
    let denial = String::from_utf8_lossy(&blocked.stderr);
    assert!(denial.contains(&deferred_pair.blocked_id));
    assert!(denial.contains(&deferred_pair.holder_id));
    assert_eq!(git_stdout(repository.path(), &["rev-parse", "main"]), base);
}

#[test]
fn permit_consumption_waits_for_committed_and_aborted_does_not_spend_it() {
    const ABORT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_ABORT_REFERENCE_TRANSACTION";
    let worktrees = tempdir().expect("worktree parent should exist");
    let repository = BEFORE_PERMIT_CONSUMPTION_WAITS_FOR_COMMITTED_AND_ABORTED_DOES_NOT_SPEND_IT
        .instantiate_with_external_worktrees(worktrees.path());
    let PermitConsumptionWaitsForCommittedAndAbortedDoesNotSpendItState {
        blocked_root,
        blocked_id,
        holder_id,
        base,
        blocked_head,
        phase_log,
        hook_path,
    } = recorded_history::read(repository.path());
    let deferred_pair = DeferredPair {
        repository,
        worktrees,
        blocked_root,
        blocked_id,
        holder_id,
    };
    let repository = &deferred_pair.repository;
    let aborted = run_berth_with_environment(
        &deferred_pair.blocked_root,
        &[
            "integrate",
            &deferred_pair.blocked_id,
            "--force",
            "--why",
            "exercise aborted phase",
            "--json",
        ],
        ABORT_ENVIRONMENT,
        "1",
    );
    assert_eq!(aborted.status.code(), Some(4));
    assert_eq!(git_stdout(repository.path(), &["rev-parse", "main"]), base);
    let journal_after_abort = journal_text(repository.path());
    assert_eq!(
        journal_after_abort
            .matches("\"op\":\"forced_integration_permit\"")
            .count(),
        1
    );
    assert!(!journal_after_abort.contains("\"op\":\"consume_forced_integration_permit\""));
    assert!(!journal_after_abort.contains("\"kind\":\"forced_integration\""));

    let abort_phase = run_hook_at_path(
        &hook_path,
        repository.path(),
        "aborted",
        format!("{base} {blocked_head} refs/heads/main\n").as_bytes(),
        ReleaseValve::Unset,
        BypassedMergeIdentityEnvironment::Unset,
        HookCommandSearchPath::Inherited,
    );
    assert!(abort_phase.status.success());
    assert!(
        !journal_text(repository.path()).contains("\"op\":\"consume_forced_integration_permit\"")
    );

    let committed = propose_trunk(repository.path(), &base, &blocked_head);
    assert!(
        committed.status.success(),
        "committed update failed: {}",
        String::from_utf8_lossy(&committed.stderr)
    );
    assert_forced_permit_consumed(repository.path());
    let phases = fs::read_to_string(phase_log).expect("phase log should read");
    assert!(phases.lines().any(|phase| phase == "prepared"));
    assert!(phases.lines().any(|phase| phase == "committed"));
    assert!(phases.lines().any(|phase| phase == "aborted"));
}

/// A lane that holds the first checkpoint of a peer, while the peer moves its protected tip.
struct ReceivedCheckpoint {
    repository: TempDir,
    state:      ReceivedCheckpointState,
}

impl ReceivedCheckpoint {
    fn new(template: LedgerTemplate) -> Self {
        let repository = template.instantiate();
        let state = recorded_history::read(repository.path());
        Self { repository, state }
    }

    fn root(&self) -> &Path { self.repository.path() }

    /// Commit more peer work and release it, so a new tip replaces the received tip.
    fn release_peer_again(&self) {
        commit_work_without_hooks(
            &self.state.peer,
            ORDERED_PEER_PATH,
            "pub fn second() {}\n",
            "second peer work",
        );
        let released = run_berth(
            &self.state.peer,
            &["release", &self.state.peer_id, "--json"],
        );
        assert_eq!(
            json_output(&released)["payload"]["data"]["status"],
            "resnapshotted",
            "{released:?}"
        );
        self.assert_received_tip_replaced();
    }

    /// Assert that the journal moved the peer to its present head, which the lane does not hold.
    fn assert_received_tip_replaced(&self) {
        let peer_head = git_stdout(&self.state.peer, &["rev-parse", "HEAD"]);
        assert_ne!(peer_head, self.state.received_tip);
        let resnapshots = journal_events(self.root(), "resnapshot");
        let replacement = resnapshots
            .iter()
            .rfind(|event| event["reservation_id"] == self.state.peer_id)
            .expect("the peer tip should move");
        assert_eq!(
            replacement["snapshot"]["protected_tip"], peer_head,
            "{replacement}"
        );
    }

    /// Merge main into the lane, so the trunk can move to the lane.
    fn update_lane_from_main(&self) {
        GIT.run_without_hooks(&self.state.lane, ["merge", "--quiet", "--no-edit", "main"]);
    }

    fn trunk(&self) -> String { git_stdout(self.root(), &["rev-parse", "main"]) }

    fn propose_lane(&self, gate_mode: &str) -> Output {
        set_gate_mode(self.root(), gate_mode);
        propose_trunk(self.root(), &self.trunk(), &self.lane_head())
    }

    fn lane_head(&self) -> String { git_stdout(&self.state.lane, &["rev-parse", "HEAD"]) }

    fn assert_lane_refused(&self) {
        set_gate_mode(self.root(), "enforce");
        let diagnostic = assert_ordering_refused(
            self.root(),
            "main",
            &self.lane_head(),
            [&self.state.holder_id, &self.state.peer_id],
        );
        self.assert_names_received_tip(&diagnostic);
    }

    fn assert_lane_lands_with_a_warning(&self) {
        let observed = self.propose_lane("observe");
        assert_success(&observed);
        let diagnostic = String::from_utf8_lossy(&observed.stderr);
        assert!(
            diagnostic.contains(OBSERVED_TRUNK_UPDATE_OF_ONE_HELD_RESERVATION),
            "{diagnostic}"
        );
        self.assert_names_received_tip(&diagnostic);
    }

    /// Assert that `diagnostic` names the commit of the lane that the order holds.
    fn assert_names_received_tip(&self, diagnostic: &str) {
        let named_tip = format!(
            "This update brings commit {}, an earlier protected tip of reservation {}.",
            self.state.received_tip, self.state.peer_id
        );
        assert!(diagnostic.contains(&named_tip), "{diagnostic}");
    }

    fn assert_lane_lands_without_a_warning(&self) {
        let trunk = self.trunk();
        let observed = self.propose_lane("observe");
        assert_success(&observed);
        assert!(
            !String::from_utf8_lossy(&observed.stderr)
                .contains(OBSERVED_TRUNK_UPDATE_OF_ONE_HELD_RESERVATION),
            "{observed:?}"
        );
        restore_trunk(self.root(), &self.trunk(), &trunk);
        assert_success(&self.propose_lane("enforce"));
    }
}

#[test]
fn a_second_release_keeps_the_order_of_the_received_tip() {
    let fixture = ReceivedCheckpoint::new(RECEIVED_CHECKPOINT);
    fixture.release_peer_again();

    fixture.assert_lane_refused();
    fixture.assert_lane_lands_with_a_warning();
}

#[test]
fn a_rebase_keeps_the_order_of_the_received_tip() {
    let fixture = ReceivedCheckpoint::new(RECEIVED_CHECKPOINT);
    commit_work_without_hooks(
        fixture.root(),
        "unrelated.txt",
        "trunk work\n",
        "unrelated trunk work",
    );
    git(&fixture.state.peer, &["rebase", "--quiet", "main"]);
    // The board records the new tip of the rebased checkpoint.
    assert_success(&run_berth(&fixture.state.peer, &["board", "--json"]));
    fixture.assert_received_tip_replaced();
    fixture.update_lane_from_main();

    fixture.assert_lane_refused();
}

#[test]
fn a_replaced_tip_lands_freely_after_its_predecessor() {
    let fixture = ReceivedCheckpoint::new(RECEIVED_CHECKPOINT);
    fixture.release_peer_again();
    let holder = &fixture.state.holder;
    commit_work_without_hooks(
        holder,
        ORDERED_HOLDER_PATH,
        "pub fn held() {}\n",
        "holder work",
    );
    assert_reservation_open(&run_berth(
        holder,
        &["release", &fixture.state.holder_id, "--json"],
    ));
    GIT.run_without_hooks(
        fixture.root(),
        ["merge", "--quiet", "--ff-only", ORDERED_HOLDER_BRANCH],
    );
    fixture.update_lane_from_main();

    fixture.assert_lane_lands_without_a_warning();
}

#[test]
fn a_replaced_tip_that_main_already_holds_does_not_enter_again() {
    let fixture = ReceivedCheckpoint::new(RECEIVED_CHECKPOINT);
    fixture.release_peer_again();
    GIT.run_without_hooks(
        fixture.root(),
        ["merge", "--quiet", "--ff-only", &fixture.state.received_tip],
    );

    fixture.assert_lane_lands_without_a_warning();
}

#[test]
fn a_landed_replaced_tip_leaves_the_reservation_open() {
    let fixture = ReceivedCheckpoint::new(RECEIVED_CHECKPOINT);
    fixture.release_peer_again();
    fixture.assert_lane_lands_with_a_warning();

    let released = run_berth(
        &fixture.state.peer,
        &["release", &fixture.state.peer_id, "--json"],
    );

    assert_reservation_open(&released);
    assert!(
        !journal_events(fixture.root(), "release")
            .iter()
            .any(|event| event["reservation_id"] == fixture.state.peer_id),
        "{released:?}"
    );
}

#[test]
fn an_empty_first_checkpoint_does_not_hold_the_lane_that_it_started_from() {
    let fixture = ReceivedCheckpoint::new(EMPTY_CHECKPOINT);
    assert_eq!(fixture.lane_head(), fixture.state.received_tip);
    fixture.release_peer_again();
    fixture.update_lane_from_main();

    fixture.assert_lane_lands_without_a_warning();
}

#[test]
fn integrate_does_not_accept_a_replaced_tip_as_the_current_work() {
    let fixture = ReceivedCheckpoint::new(RECEIVED_CHECKPOINT);
    fixture.release_peer_again();
    // The end of the holder cancels the order, so no hold applies to the peer.
    assert_success(&run_berth(
        &fixture.state.holder,
        &[
            "release",
            &fixture.state.holder_id,
            "--abandon",
            "--why",
            "discard the holder work",
            "--json",
        ],
    ));
    let trunk = fixture.trunk();

    let integrated = run_berth(
        &fixture.state.lane,
        &["integrate", &fixture.state.peer_id, "--json"],
    );

    assert!(!integrated.status.success(), "{integrated:?}");
    let message = json_output(&integrated)["message"].to_string();
    assert!(
        message.contains("is not newly reachable in the proposed target update"),
        "{message}"
    );
    assert_eq!(fixture.trunk(), trunk);
}

#[test]
fn a_landed_replaced_tip_uses_the_forced_permit_of_its_reservation() {
    let fixture = ReceivedCheckpoint::new(RECEIVED_CHECKPOINT);
    fixture.release_peer_again();
    leave_an_unused_permit(fixture.root(), &fixture.state.peer, &fixture.state.peer_id);

    assert_success(&fixture.propose_lane("enforce"));

    assert_checkpoint_permit_audit(fixture.root(), &fixture.state.peer_id);
}

/// Force the integration of `reservation_id`, and stop the trunk update after the gate issued the
/// permit.
#[track_caller]
fn leave_an_unused_permit(root: &Path, worktree: &Path, reservation_id: &str) {
    let trunk = git_stdout(root, &["rev-parse", "main"]);
    let trunk_lock = root.join(".git/refs/heads/main.lock");
    fs::write(&trunk_lock, "").expect("trunk lock should write");
    let stopped = run_berth(
        worktree,
        &[
            "integrate",
            reservation_id,
            "--force",
            "--why",
            "exercise the permit",
            "--json",
        ],
    );
    fs::remove_file(&trunk_lock).expect("trunk lock should be removable");
    assert!(!stopped.status.success(), "{stopped:?}");
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), trunk);
    assert!(
        journal_events(root, "consume_forced_integration_permit").is_empty(),
        "{stopped:?}"
    );
}

/// The two reservations hold each other, and only the requester has a permit. Their work lands
/// without the gate. The audit then records the permit of the requester.
#[test]
fn an_audit_records_a_permit_beside_a_landed_reservation_without_one() {
    let repository =
        BEFORE_OBSERVE_ENFORCE_AND_ONE_USE_FORCE_APPLY_TO_BOTH_DEFERRED_ENDPOINTS.instantiate();
    let ObserveEnforceAndOneUseForceApplyToBothDeferredEndpointsState {
        base,
        requester_id,
        holder_head,
        requester_root,
        ..
    } = recorded_history::read(repository.path());
    let root = repository.path();
    commit_work(
        &requester_root,
        "src/lib.rs",
        "pub fn requester_work() {}\n",
        "requester work",
    );
    set_gate_mode(root, "enforce");
    leave_an_unused_permit(root, &requester_root, &requester_id);
    GIT.run_without_hooks(
        &requester_root,
        ["merge", "--quiet", "--no-edit", &holder_head],
    );
    let landed = git_stdout(&requester_root, &["rev-parse", "HEAD"]);
    GIT.run_without_hooks(root, ["update-ref", "refs/heads/main", &landed]);

    let audited = run_private_hook(
        root,
        "committed",
        &format!("{base} {landed} refs/heads/main\n"),
    );

    assert_success(&audited);
    assert_checkpoint_permit_audit(root, &requester_id);
}

#[test]
fn pending_rebase_checkpoint_obeys_ordering_in_direct_integration() {
    let fixture = pending_rebase_checkpoint_with_ordering_hold();
    let root = fixture.repository.path();
    let base = git_stdout(root, &["rev-parse", "main"]);
    let rebased_tip = git_stdout(&fixture.blocked_root, &["rev-parse", "HEAD"]);
    let direct = propose_trunk(root, &base, &rebased_tip);
    assert!(
        !direct.status.success(),
        "the ordering hold must reject the fast-forward"
    );
    let denial = String::from_utf8_lossy(&direct.stderr);
    assert!(denial.contains(&fixture.holder_id), "{denial}");
    assert!(denial.contains(&fixture.blocked_id), "{denial}");
    assert!(denial.contains("Ordering edge"), "{denial}");
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), base);
}

/// The amend dropped the protected work and added a file with a name that no reservation can hold.
/// The new commit thus does not replace the checkpoint, and the ordering edge does not hold it.
#[test]
fn an_amend_that_dropped_the_protected_work_enters_without_the_ordering_edge() {
    let fixture = pending_rebase_checkpoint_with_ordering_hold();
    let root = fixture.repository.path();
    let base = git_stdout(root, &["rev-parse", "main"]);
    assert_success(&run_berth(root, &["board", "--json"]));
    assert_eq!(pending_bypass_count(root), 0);
    for (file, contents) in [
        ("src/lib.rs", "pub fn different_work() {}\n"),
        (r"bad\name.txt", "work without a reservation\n"),
    ] {
        fs::write(fixture.blocked_root.join(file), contents).expect("amend source should write");
        git(&fixture.blocked_root, &["--literal-pathspecs", "add", file]);
    }
    git(
        &fixture.blocked_root,
        &["commit", "--quiet", "--amend", "--no-edit"],
    );
    let amended = git_stdout(&fixture.blocked_root, &["rev-parse", "HEAD"]);

    assert_success(&propose_trunk(root, &base, &amended));
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), amended);
}

#[test]
fn pending_rebase_checkpoint_obeys_ordering_in_explicit_integration() {
    let fixture = pending_rebase_checkpoint_with_ordering_hold();
    let root = fixture.repository.path();
    let base = git_stdout(root, &["rev-parse", "main"]);
    let rebased_tip = git_stdout(&fixture.blocked_root, &["rev-parse", "HEAD"]);
    let explicit = run_berth(
        &fixture.blocked_root,
        &["integrate", &fixture.blocked_id, "--json"],
    );
    let decision = json_output(&explicit);
    assert_eq!(explicit.status.code(), Some(2), "{decision}");
    assert_eq!(decision["status"], "blocked_by_ordering", "{decision}");
    assert_eq!(
        decision["blocked_by"],
        serde_json::json!([fixture.holder_id])
    );
    let violation = &decision["payload"]["data"]["violations"][0];
    assert_eq!(
        violation["reservation"]["reservation_id"],
        fixture.blocked_id
    );
    assert_eq!(
        violation["reservation"]["lifecycle"]["protected_tip"],
        rebased_tip
    );
    assert_eq!(violation["holds"][0]["kind"], "ordering_edge");
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), base);
}

#[test]
fn pending_rewrite_board_shares_its_object_reader_with_reconciliation() {
    let fixture = two_pending_rewrites_with_ordering_hold();
    let root = fixture.pair.repository.path();
    let (board, invocations) = run_berth_with_raw_git_trace(root, &["board", "--json"]);
    assert!(
        board.status.success(),
        "{}",
        String::from_utf8_lossy(&board.stderr)
    );
    assert_eq!(
        git_command_count(&invocations, "cat-file"),
        0,
        "{invocations:?}"
    );
    assert_eq!(
        git_command_count(&invocations, "worktree"),
        0,
        "{invocations:?}"
    );
    assert_second_rewrite_remains_deferred(&fixture);
}

#[test]
fn pending_rewrite_gate_shares_its_object_reader_with_preflight() {
    let fixture = two_pending_rewrites_with_ordering_hold();
    let root = fixture.pair.repository.path();
    let base = git_stdout(root, &["rev-parse", "main"]);
    let rewritten_tip = git_stdout(&fixture.pair.blocked_root, &["rev-parse", "HEAD"]);
    let hook = root.join(".git/hooks/reference-transaction");
    let update = format!("{base} {rewritten_tip} refs/heads/main");
    // Git prepends its own executable directory before invoking hooks. Start the
    // installed hook with the same input so its Git children keep our trace PATH.
    let (direct, invocations) = run_command_with_raw_git_trace(
        root,
        OsStr::new("sh"),
        &[
            "-c",
            "printf '%s\n' \"$2\" | \"$1\" prepared",
            "prepared-hook",
            hook.to_str().expect("hook path should be UTF-8"),
            &update,
        ],
    );
    assert!(
        !direct.status.success(),
        "a deferred rewrite must keep its ordering hold"
    );
    assert!(String::from_utf8_lossy(&direct.stderr).contains("Ordering edge"));
    assert_eq!(
        git_command_count(&invocations, "cat-file"),
        0,
        "{invocations:?}"
    );
    assert_eq!(
        git_command_count(&invocations, "worktree"),
        0,
        "{invocations:?}"
    );
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), base);
    assert_second_rewrite_remains_deferred(&fixture);
}

#[test]
fn budget_deferred_rewrite_obeys_ordering_in_direct_integration() {
    let fixture = two_pending_rewrites_with_ordering_hold();
    let root = fixture.pair.repository.path();
    let base = git_stdout(root, &["rev-parse", "main"]);
    let rewritten_tip = git_stdout(&fixture.pair.blocked_root, &["rev-parse", "HEAD"]);
    git(
        root,
        &["merge-base", "--is-ancestor", &base, &rewritten_tip],
    );
    let direct = propose_trunk(root, &base, &rewritten_tip);
    assert!(
        !direct.status.success(),
        "a deferred rewrite must retain its ordering hold"
    );
    let denial = String::from_utf8_lossy(&direct.stderr);
    assert!(denial.contains("Ordering edge"), "{denial}");
    assert!(denial.contains(&fixture.pair.holder_id), "{denial}");
    assert!(denial.contains(&fixture.pair.blocked_id), "{denial}");
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), base);
    assert_second_rewrite_remains_deferred(&fixture);
}

#[test]
fn budget_deferred_rewrite_obeys_ordering_in_explicit_integration() {
    let fixture = two_pending_rewrites_with_ordering_hold();
    let root = fixture.pair.repository.path();
    let base = git_stdout(root, &["rev-parse", "main"]);
    let explicit = run_berth(
        &fixture.pair.blocked_root,
        &["integrate", &fixture.pair.blocked_id, "--json"],
    );
    let decision = json_output(&explicit);
    assert_eq!(explicit.status.code(), Some(2), "{decision}");
    assert_eq!(decision["status"], "blocked_by_ordering", "{decision}");
    assert_eq!(
        decision["blocked_by"],
        serde_json::json!([fixture.pair.holder_id])
    );
    let violation = &decision["payload"]["data"]["violations"][0];
    assert_eq!(
        violation["reservation"]["reservation_id"],
        fixture.pair.blocked_id
    );
    assert_eq!(violation["holds"][0]["kind"], "ordering_edge");
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), base);
    assert_second_rewrite_remains_deferred(&fixture);
}

#[test]
fn forced_checkpoint_consumes_its_permit_before_ordinary_reconciliation_settles_it() {
    let worktrees = tempdir().expect("worktree parent should exist");
    let repository =
        BEFORE_FORCED_CHECKPOINT_CONSUMES_ITS_PERMIT_BEFORE_ORDINARY_RECONCILIATION_SETTLES_IT
            .instantiate_with_external_worktrees(worktrees.path());
    let ForcedCheckpointConsumesItsPermitBeforeOrdinaryReconciliationSettlesItState {
        blocked_root,
        blocked_id,
        holder_id,
        base,
        checkpoint,
    } = recorded_history::read(repository.path());
    let fixture = DeferredPair {
        repository,
        worktrees,
        blocked_root,
        blocked_id,
        holder_id,
    };
    let root = fixture.repository.path();
    let blocked = propose_trunk(root, &base, &checkpoint);
    assert!(!blocked.status.success());
    let denial = String::from_utf8_lossy(&blocked.stderr);
    assert!(denial.contains(&fixture.holder_id), "{denial}");
    assert!(denial.contains(&fixture.blocked_id), "{denial}");
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), base);
    let before = journal_text(root).lines().count();

    let forced = run_berth(
        &fixture.blocked_root,
        &[
            "integrate",
            &fixture.blocked_id,
            "--force",
            "--why",
            "accept checkpoint ordering exception",
            "--json",
        ],
    );
    assert!(forced.status.success(), "{}", json_output(&forced));
    assert_eq!(git_stdout(root, &["rev-parse", "main"]), checkpoint);
    assert_checkpoint_permit_audit(root, &fixture.blocked_id);

    let repeated = run_private_hook(
        root,
        "committed",
        &format!("{base} {checkpoint} refs/heads/main\n"),
    );
    assert!(repeated.status.success());
    assert_checkpoint_permit_audit(root, &fixture.blocked_id);
    assert!(
        read_journal(root).iter().skip(before).all(|event| {
            event["op"] != "release" || event["reservation_id"] != fixture.blocked_id
        }),
        "the committed hook must leave the checkpoint outstanding"
    );
    let board = run_berth(root, &["board", "--json"]);
    assert!(board.status.success(), "{}", json_output(&board));
    let settlements = read_journal(root)
        .into_iter()
        .skip(before)
        .filter(|event| event["op"] == "release" && event["reservation_id"] == fixture.blocked_id)
        .count();
    assert_eq!(
        settlements, 1,
        "board must settle the integrated checkpoint"
    );
    assert_checkpoint_permit_audit(root, &fixture.blocked_id);
}

#[test]
fn committed_hook_persists_one_scoped_patch_evaluation_record() {
    let repository = initialized_repository();
    let previous_trunk = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    let claimed = claim(
        repository.path(),
        "file:src/lib.rs",
        FIRST_RUN,
        "docs/scoped-cache.md",
        "scoped-cache",
    );
    let reservation_id = reservation_id(&claimed);
    fs::write(
        repository.path().join("src/lib.rs"),
        "pub fn protected() {}\n",
    )
    .expect("protected source should write");
    git(repository.path(), &["add", "src/lib.rs"]);
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "protected identity",
        ],
    );
    let protected_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    assert_success(&run_berth(
        repository.path(),
        &["release", &reservation_id, "--json"],
    ));
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "rewritten target",
        ],
    );
    let target = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    assert_ne!(protected_tip, target);
    assert!(!journal_text(repository.path()).contains("scoped_patch_equivalence_checked"));

    // A fast-forward to equivalent work exercises scoped evidence; an amend
    // transaction now accepts the rewrite map before ordinary gate evidence.
    let committed = run_private_hook(
        repository.path(),
        "committed",
        &format!("{previous_trunk} {target} refs/heads/main\n"),
    );
    assert!(
        committed.status.success(),
        "committed hook failed: {}",
        String::from_utf8_lossy(&committed.stderr)
    );
    assert_eq!(
        journal_text(repository.path())
            .matches("\"op\":\"scoped_patch_equivalence_checked\"")
            .count(),
        1
    );
}

macro_rules! prepared_witness_cases {
    ($($name:ident: $location:expr;)+) => {$(
        #[test]
        fn $name() { assert_prepared_witness_case($location); }
    )+};
}
prepared_witness_cases! {
    prepared_gate_settles_actual_trunk_evidence_but_never_a_proposed_witness: WitnessLocation::Actual;
    prepared_gate_does_not_settle_a_proposed_witness: WitnessLocation::Proposed;
}
#[derive(Clone, Copy)]
enum WitnessLocation {
    Actual,
    Proposed,
}

fn assert_prepared_witness_case(witness_location: WitnessLocation) {
    let repository =
        BEFORE_PREPARED_GATE_SETTLES_ACTUAL_TRUNK_EVIDENCE_BUT_NEVER_A_PROPOSED_WITNESS
            .instantiate();
    let PreparedGateSettlesActualTrunkEvidenceButNeverAProposedWitnessState {
        base,
        id,
        checkpoint,
        witness,
        ..
    } = recorded_history::read(repository.path());

    let (actual, proposed, expected_settlements) = match witness_location {
        WitnessLocation::Actual => (witness.clone(), checkpoint, 1),
        WitnessLocation::Proposed => {
            git(
                repository.path(),
                &["-c", "core.hooksPath=/dev/null", "reset", "--hard", &base],
            );
            (base, witness.clone(), 0)
        },
    };
    let before = journal_text(repository.path()).lines().count();
    let input = format!("{actual} {proposed} refs/heads/main\n");

    let prepared = run_private_hook(repository.path(), "prepared", &input);
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    assert_eq!(
        git_stdout(repository.path(), &["rev-parse", "main"]),
        actual
    );
    let operations = read_journal(repository.path())
        .into_iter()
        .skip(before)
        .collect::<Vec<_>>();
    let settlements = operations
        .iter()
        .filter(|event| event["op"] == "release" && event["reservation_id"] == id)
        .collect::<Vec<_>>();
    assert_eq!(settlements.len(), expected_settlements, "{operations:?}");
    if matches!(witness_location, WitnessLocation::Actual) {
        assert_eq!(
            settlements[0]["disposition"]["kind"],
            "rewritten_integration"
        );
        assert_eq!(settlements[0]["disposition"]["evidence"], witness);
        let release_position = operations
            .iter()
            .position(|event| event["op"] == "release" && event["reservation_id"] == id)
            .expect("actual settlement should exist");
        assert_eq!(
            operations[release_position - 1]["op"],
            "evidence_revalidated"
        );
        assert_eq!(operations[release_position - 1]["reservation_id"], id);
    }
}
#[test]
fn prepared_gate_requires_the_settled_predecessor_witness() {
    assert_prepared_gate_requires_the_settled_predecessor_witness();
}

macro_rules! prepared_subject_cases {
    ($($name:ident => $fixture:expr),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                let fixture = $fixture;
                assert_prepared_subject_pass(&fixture);
            }
        )+
    };
}

fn prepared_subject_history(template: LedgerTemplate) -> PreparedGateScopedComparisonFixture {
    let worktrees = tempdir().expect("worktree parent should exist");
    let repository = template.instantiate_with_external_worktrees(worktrees.path());
    let PreparedGateComparisonState {
        reservation_ids,
        actual,
        proposed,
    } = recorded_history::read(repository.path());
    PreparedGateScopedComparisonFixture {
        repository,
        _worktrees: worktrees,
        reservation_ids,
        actual,
        proposed,
    }
}

prepared_subject_cases! {
    prepared_gate_compares_the_first_subject_at_both_targets => prepared_gate_scoped_comparison_fixture(),
    prepared_gate_compares_the_second_subject_at_both_targets => prepared_subject_history(HISTORY_PREPARED_SUBJECT_PASS_1),
    prepared_gate_compares_the_third_subject_at_both_targets => prepared_subject_history(HISTORY_PREPARED_SUBJECT_PASS_2),
    prepared_gate_compares_the_fourth_subject_at_both_targets => prepared_subject_history(HISTORY_PREPARED_SUBJECT_PASS_3),
}

#[test]
fn prepared_gate_compares_the_next_subject_at_both_targets_with_saved_state() {
    let fixture = prepared_gate_scoped_comparison_fixture();
    let journal = fixture.repository.path().join(JOURNAL_PATH);
    // An engine refresh requires a checkpoint even for this small journal.
    fs::write(journal.with_file_name("engine-version"), "previous")
        .expect("engine version should write");
    assert_prepared_subject_pass(&fixture);

    assert!(journal.with_file_name("reservations.json").is_file());
    assert!(journal.with_file_name("replay-checkpoint.json").is_file());
    assert_prepared_subject_pass(&fixture);
}

#[test]
fn prepared_gate_advances_each_subject_at_actual_and_proposed_targets() {
    let fixture = prepared_subject_history(HISTORY_PREPARED_SUBJECT_PASS_5);
    assert_eq!(
        git_stdout(
            fixture.repository.path(),
            &["diff", "--name-only", "--", "src"]
        )
        .lines()
        .count(),
        fixture.reservation_ids.len(),
        "the board must observe the pending edits"
    );
    let extra_edit = fixture.repository.path().join("proof-observation.tmp");
    fs::write(&extra_edit, "pending work\n").expect("pending work should write");
    let before_board = journal_text(fixture.repository.path());
    let dirty_board = run_berth(fixture.repository.path(), &["board", "--json"]);
    assert!(dirty_board.status.success());
    let dirty_data = &json_output(&dirty_board)["payload"]["data"];
    for reservation_id in &fixture.reservation_ids {
        let row = board_reservation_snapshot(dirty_data, reservation_id);
        assert_eq!(row["lifecycle"]["stage"], "outstanding");
        assert_eq!(row["merge_extent"]["status"], "protected");
        assert_eq!(
            row["integration_evidence"]["status"]["status"],
            "not_integrated"
        );
    }
    for target in [&fixture.actual, &fixture.proposed] {
        assert_target_compared_each_reservation(&fixture, target);
    }

    let after_board = journal_text(fixture.repository.path());
    assert!(
        after_board
            .strip_prefix(&before_board)
            .expect("the board must preserve existing journal records")
            .lines()
            .any(
                |record| record.contains("\"op\":\"holder_merge_extent_observed\"")
                    && record.contains("proof-observation.tmp")
            ),
        "the board must record a fresh dirty merge extent"
    );
    fs::remove_file(extra_edit).expect("pending work should clear");
    let compared = journal_text(fixture.repository.path())
        .matches("\"op\":\"scoped_patch_equivalence_checked\"")
        .count();
    git(
        fixture.repository.path(),
        &["restore", "--worktree", "--", "src"],
    );
    let board = run_berth(fixture.repository.path(), &["board", "--json"]);
    assert_eq!(
        journal_text(fixture.repository.path())
            .matches("\"op\":\"scoped_patch_equivalence_checked\"")
            .count(),
        compared,
        "the next board must reuse the proof retained during the dirty observation"
    );
    assert!(board.status.success());
    let data = &json_output(&board)["payload"]["data"];
    for reservation_id in &fixture.reservation_ids {
        let row = board_reservation_snapshot(data, reservation_id);
        assert_eq!(
            row["integration_evidence"]["status"]["status"],
            "integrated"
        );
        assert_eq!(
            row["integration_evidence"]["status"]["proof"],
            "scoped_patch_equivalent"
        );
    }
    assert_target_compared_each_reservation(&fixture, &fixture.actual);
}

#[test]
fn environment_bypass_precedes_corruption_and_confirmed_reinit_recovers() {
    let repository = initialized_repository();
    let configuration_before =
        fs::read(repository.path().join(CONFIGURATION_PATH)).expect("configuration should read");
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let worktrees = tempdir().expect("worktree parent should exist");
    let feature_root = add_worktree(repository.path(), worktrees.path(), "feature");
    fs::write(feature_root.join("feature.txt"), "feature\n").expect("feature source should write");
    git(&feature_root, &["add", "feature.txt"]);
    git(&feature_root, &["commit", "--quiet", "-m", "feature"]);
    let feature_head = git_stdout(&feature_root, &["rev-parse", "HEAD"]);
    fs::write(repository.path().join(JOURNAL_PATH), b"{}\n").expect("corrupt journal should write");

    let closed = propose_trunk(repository.path(), &base, &feature_head);
    assert!(!closed.status.success());
    let closed_error = String::from_utf8_lossy(&closed.stderr);
    assert!(closed_error.contains("could not prove this integration safe"));
    assert!(closed_error.contains("CARGO_BERTH_BYPASS=1"));

    let bypassed = update_main(repository.path(), &base, &feature_head, ReleaseValve::Set);
    assert!(
        bypassed.status.success(),
        "bypass should permit corrupt-ledger update: {}",
        String::from_utf8_lossy(&bypassed.stderr)
    );
    assert_eq!(pending_bypass_count(repository.path()), 1);

    let contradictory = run_berth(
        repository.path(),
        &["init", "--repair-projection", "--reinitialize-after-review"],
    );
    assert_eq!(contradictory.status.code(), Some(5));

    let reinitialized = run_berth(
        repository.path(),
        &["init", "--reinitialize-after-review", "--json"],
    );
    let payload = json_output(&reinitialized);
    assert!(reinitialized.status.success());
    assert_eq!(payload["status"], "reinitialized");
    assert_eq!(
        payload["payload"]["data"]["pending_environment_bypasses"],
        1
    );
    assert_eq!(journal_text(repository.path()), "");
    assert_eq!(
        fs::read(repository.path().join(CONFIGURATION_PATH))
            .expect("configuration should remain readable"),
        configuration_before
    );

    fs::remove_file(repository.path().join(JOURNAL_PATH))
        .expect("journal should be removable for absent-ledger recovery");
    assert!(
        run_berth(repository.path(), &["init", "--reinitialize-after-review"])
            .status
            .success()
    );
    assert_eq!(journal_text(repository.path()), "");
}

#[test]
fn multi_ref_transactions_evaluate_only_the_trunk_update() {
    let repository = initialized_repository();
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let worktrees = tempdir().expect("worktree parent should exist");
    let feature_root = add_worktree(repository.path(), worktrees.path(), "multi-ref");
    let feature_base = commit_work(
        &feature_root,
        "multi-ref.txt",
        "multi ref\n",
        "multi ref work",
    );
    let feature_head =
        commit_with_head_tree(&feature_root, &feature_base, "proposed feature update");
    let trunk_ancestor = commit_with_head_tree(repository.path(), &base, "trunk ancestor");
    let trunk_head =
        commit_with_head_tree(repository.path(), &trunk_ancestor, "proposed trunk update");
    git(
        repository.path(),
        &[
            "worktree",
            "lock",
            "--reason",
            "keep this registered checkout",
            feature_root
                .to_str()
                .expect("worktree path should be UTF-8"),
        ],
    );
    let input = format!(
        "invalid invalid refs/tags/release\n{feature_base} {feature_head} refs/heads/multi-ref\n{base} {trunk_head} refs/heads/main\n"
    );

    let projection = repository.path().join(".git/cargo-berth/reservations.json");
    let expected_projection = fs::read(&projection).expect("projection should read");
    fs::remove_file(&projection).expect("remove the projection before the prepared decision");
    let hook = repository.path().join(HOOK_PATH);
    let (transaction, invocations) = run_command_with_raw_git_trace(
        repository.path(),
        OsStr::new("sh"),
        &[
            "-c",
            r#"printf '%s' "$2" | "$1" prepared"#,
            "prepared-hook",
            hook.to_str().expect("hook path should be UTF-8"),
            &input,
        ],
    );
    assert!(
        transaction.status.success(),
        "multi-ref transaction failed: {}",
        String::from_utf8_lossy(&transaction.stderr)
    );
    assert_eq!(
        git_command_count(&invocations, "rev-list"),
        0,
        "a prepared update without ordering holds must skip the history walk: {invocations:#?}"
    );
    assert_eq!(
        git_command_count(&invocations, "worktree"),
        0,
        "a locked worktree must not require a Git worktree scan: {invocations:#?}"
    );
    assert!(
        invocations.len() <= 1,
        "the prepared hook exceeded its Git process budget: {invocations:#?}"
    );
    assert_eq!(
        fs::read(projection).expect("the prepared decision should rebuild the projection"),
        expected_projection,
    );

    remove_loose_object(repository.path(), &trunk_ancestor);
    let broken = run_private_hook(repository.path(), "prepared", &input);
    let diagnostic = String::from_utf8_lossy(&broken.stderr);
    assert_eq!(broken.status.code(), Some(4), "{diagnostic}");
    assert!(diagnostic.contains(&trunk_ancestor), "{diagnostic}");
}

#[test]
fn hook_boundary_reports_missing_and_corrupt_ledgers_with_exit_four() {
    let repository = initialized_repository();
    let base = git_stdout(repository.path(), &["rev-parse", "main"]);
    let worktrees = tempdir().expect("worktree parent should exist");
    let feature_root = add_worktree(repository.path(), worktrees.path(), "ledger-boundary");
    let feature_head = commit_work(
        &feature_root,
        "ledger-boundary.txt",
        "ledger boundary\n",
        "ledger boundary work",
    );
    let input = format!("{base} {feature_head} refs/heads/main\n");
    fs::remove_file(repository.path().join(JOURNAL_PATH)).expect("journal should remove");

    let missing = run_private_hook(repository.path(), "prepared", &input);
    assert_eq!(missing.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("CARGO_BERTH_BYPASS=1"));

    fs::write(repository.path().join(JOURNAL_PATH), b"{}\n").expect("corrupt journal should write");
    let corrupt = run_private_hook(repository.path(), "prepared", &input);
    assert_eq!(corrupt.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&corrupt.stderr).contains("CARGO_BERTH_BYPASS=1"));
}

#[test]
fn hook_lock_contention_uses_one_shortened_lock_deadline() {
    let (blocked, lock) = run_gate_with_blocked_mutation_lock(
        LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
        LOCK_CONTENTION_TOLERANCE,
    );
    let diagnostic = String::from_utf8_lossy(&blocked.stderr);
    assert_eq!(
        diagnostic.lines().next().expect("lock timeout"),
        format!(
            "cargo-berth trunk gate exhausted its 60-second lock deadline; the ledger was busy and no integration decision was made. Lock file: {}. Run `cargo-berth board --json` before you retry the Git command. To bypass the gate, set CARGO_BERTH_BYPASS=1 to proceed immediately.",
            lock.display()
        )
    );
    assert!(
        diagnostic.contains("lock deadline; the ledger was busy"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("total deadline"), "{diagnostic}");
    assert!(diagnostic.contains("60-second"));
    assert!(diagnostic.contains("CARGO_BERTH_BYPASS=1"));
}

#[cfg(debug_assertions)]
#[test]
fn gate_deadline_records_the_stopped_cover_pass() -> Result<(), Box<dyn Error>> {
    const DEADLINE_MS: u64 = 10;
    let repository = IntegrationRepository::from_recorded_template(HISTORY_LISTED_TARGET);
    let root = repository.root();
    let base = git_stdout(root, &["rev-parse", "main"]);
    let next = commit_with_head_tree(root, &base, "advance main");
    let input = format!("{base} {next} refs/heads/main\n");

    // Keep the main identity so only the cover pass needs the mutation lock.
    let admin = git_stdout(
        &repository.integration,
        &["rev-parse", "--absolute-git-dir"],
    );
    let files = fixtures::checkout_files(Path::new(&admin))?;
    for path in [files.identity, files.legacy_identity] {
        if path.try_exists()? {
            fs::remove_file(path)?;
        }
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join(LOCK_PATH))?;
    lock.try_lock()?;
    let blocked = TestProcessGroup::spawn(
        berth_command()
            .args(["__reference-transaction", "prepared", "refs/heads/main"])
            .current_dir(root)
            .env(REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT, root)
            .env_remove(BYPASS_ENVIRONMENT)
            .env_remove(RUN_ENVIRONMENT)
            .env_remove(SESSION_ENVIRONMENT)
            .env_remove(LOCK_CONTENTION_TOLERANCE_ENVIRONMENT)
            .env(GATE_DEADLINE_ENVIRONMENT, DEADLINE_MS.to_string())
            .env(fixtures::SLOW_CALL_LIMIT_ENVIRONMENT, "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?
    .output_with_input(input.as_bytes())?;
    drop(lock);
    assert_eq!(blocked.status.code(), Some(6), "{blocked:?}");
    let bytes = fs::read(root.join(".git/cargo-berth/slow-calls.jsonl"))?;
    let record: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(record["call"], "__reference-transaction");
    support::assert_passes(&record, &["First"]);
    let pass = &record["passes"][0];
    assert_eq!(pass["stopped"], true);
    assert!(pass["ms"].as_u64().is_some_and(|ms| ms >= DEADLINE_MS));
    Ok(())
}

#[test]
fn hook_outer_gate_deadline_expires_while_worker_waits_on_the_mutation_lock() {
    let (blocked, _) =
        run_gate_with_blocked_mutation_lock(GATE_DEADLINE_ENVIRONMENT, GATE_DEADLINE);
    let diagnostic = String::from_utf8_lossy(&blocked.stderr);
    assert!(
        diagnostic
            .contains("exhausted its 10-second total deadline; no integration decision was made"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains("active=LockWait"), "{diagnostic}");
    assert!(diagnostic.contains("CARGO_BERTH_BYPASS=1"));
}

// These invoke berth's installed git post-commit hook. The external Claude PostToolUse shim is
// outside this repository and is not exercised here. Each test builds its own fixture, and a test
// with several cells restores it before each one, so the cells differ only in what they claim,
// write and commit.

#[test]
fn git_hook_post_commit_reservation_cardinality_is_fixed() {
    let fixture = PostCommitCellFixture::new();
    let one_reservation = post_commit_reservation_cardinality_trace(&fixture, 1);
    let three_reservations = post_commit_reservation_cardinality_trace(&fixture, 3);

    assert_same_git_process_multiset(&one_reservation, &three_reservations);
    assert_eq!(git_command_count(&one_reservation, "config"), 1);
    assert_eq!(git_command_count(&three_reservations, "config"), 1);
    assert_eq!(
        one_reservation.len(),
        POST_COMMIT_ENGINE_GIT_PROCESS_CEILING
    );
    assert!(three_reservations.len() <= POST_COMMIT_ENGINE_GIT_PROCESS_CEILING);
    assert_eq!(
        one_reservation
            .iter()
            .filter(|invocation| raw_git_command(invocation) == Some("log"))
            .count(),
        1
    );
    assert_eq!(
        three_reservations
            .iter()
            .filter(|invocation| raw_git_command(invocation) == Some("log"))
            .count(),
        1
    );
}

#[test]
fn git_hook_post_commit_attributed_path_and_commit_cardinality_is_fixed() {
    let fixture = PostCommitCellFixture::new();
    let attributed_baseline = post_commit_path_commit_cardinality_trace(&fixture, 1, 1);
    assert_eq!(
        attributed_baseline.len(),
        POST_COMMIT_ENGINE_GIT_PROCESS_CEILING
    );
    assert_eq!(git_command_count(&attributed_baseline, "log"), 1);
    assert_eq!(git_command_count(&attributed_baseline, "config"), 1);
    for (path_count, commit_count) in [(1, 2), (2, 1), (2, 2)] {
        let observed =
            post_commit_path_commit_cardinality_trace(&fixture, path_count, commit_count);
        assert!(observed.len() <= POST_COMMIT_ENGINE_GIT_PROCESS_CEILING);
        assert_same_git_process_multiset(&attributed_baseline, &observed);
        assert_eq!(git_command_count(&observed, "log"), 1);
        assert_eq!(git_command_count(&observed, "config"), 1);
    }
}

/// One test per post-commit cell with no changed path or no commit: the hook stays under the git
/// process ceiling and never runs `git log`.
macro_rules! unattributed_post_commit_cells {
    ($($name:ident: $path_count:literal paths, $commit_count:literal commits;)+) => {$(
        #[test]
        fn $name() {
            let fixture = PostCommitCellFixture::new();
            let observed =
                post_commit_path_commit_cardinality_trace(&fixture, $path_count, $commit_count);
            assert!(observed.len() <= POST_COMMIT_ENGINE_GIT_PROCESS_CEILING);
            assert_eq!(git_command_count(&observed, "log"), 0);
        }
    )+};
}

#[test]
fn batched_git_path_distinguishes_spawn_failure_from_completed_failure() {
    let unavailable_repository = initialized_repository();
    let unavailable_reservation = reservation_id(&claim(
        unavailable_repository.path(),
        "file:owned.txt",
        FIRST_RUN,
        "docs/unavailable.md",
        "unavailable git boundary",
    ));
    // Legacy grafts require Git's history semantics, so this still exercises the
    // subprocess failure boundary when ordinary parent walks run in process.
    fs::write(unavailable_repository.path().join(".git/info/grafts"), b"")
        .expect("history fallback fixture should write");
    let (unavailable, unavailable_trace) = run_berth_with_raw_git_behavior(
        unavailable_repository.path(),
        &[
            "drift",
            "--full",
            "--reservation",
            &unavailable_reservation,
            "--json",
        ],
        RawGitBehavior::RemoveAfterTargetHistory,
    );
    let unavailable_envelope = json_output(&unavailable);
    assert_eq!(unavailable_envelope["status"], "ledger_unreadable");
    let missing = IoError::from_raw_os_error(libc::ENOENT).to_string();
    // Drift starts Git commands concurrently. Any command can lose the wrapper first.
    assert!(
        unavailable_envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains(&missing)),
        "spawn failure did not retain its typed diagnostic: {unavailable_envelope}"
    );
    assert!(
        unavailable_trace
            .iter()
            .any(|invocation| raw_git_command(invocation) == Some("rev-list")),
        "the failed batched history read was absent: {unavailable_trace:#?}"
    );
    assert_eq!(git_command_count(&unavailable_trace, "diff-tree"), 0);

    let failed_repository = initialized_repository();
    let failed_reservation = reservation_id(&claim(
        failed_repository.path(),
        "file:owned.txt",
        FIRST_RUN,
        "docs/failed.md",
        "failed git boundary",
    ));
    let (failed, failed_trace) = run_berth_with_raw_git_behavior(
        failed_repository.path(),
        &[
            "drift",
            "--full",
            "--reservation",
            &failed_reservation,
            "--json",
        ],
        RawGitBehavior::FailPhaseDiff,
    );
    let failed_envelope = json_output(&failed);
    assert_eq!(failed_envelope["status"], "ledger_unreadable");
    assert!(
        failed_envelope["message"].as_str().is_some_and(|message| {
            message.contains("failed while computing drift")
                && message.contains("injected completed git failure")
        }),
        "completed failure did not retain its typed diagnostic: {failed_envelope}"
    );
    assert_eq!(git_command_count(&failed_trace, "diff-tree"), 1);
    let description = missing
        .split_once(" (")
        .map_or(missing.as_str(), |(text, _)| text);
    assert!(
        !failed_envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains(description)),
        "a git that ran and exited non-zero must not read as a spawn failure: {failed_envelope}"
    );
    assert_ne!(unavailable_envelope["message"], failed_envelope["message"]);
}

#[test]
fn incursion_report_survives_origin_classification_failure() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let subject_root = add_worktree(
        repository.path(),
        worktrees.path(),
        "origin-classification-failure",
    );
    dirty_source(repository.path(), "held.txt");
    assert!(
        claim(
            repository.path(),
            "file:held.txt",
            FIRST_RUN,
            "docs/origin-holder.md",
            "origin holder",
        )
        .status
        .success()
    );
    let subject_id = reservation_id(&claim(
        &subject_root,
        "file:own.txt",
        SECOND_RUN,
        "docs/origin-subject.md",
        "origin subject",
    ));
    fs::write(subject_root.join("held.txt"), "entered holder scope\n")
        .expect("held path should write");
    git(&subject_root, &["add", "held.txt"]);
    git(
        &subject_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "enter holder scope",
        ],
    );
    let entering_commit = git_stdout(&subject_root, &["rev-parse", "HEAD"]);
    // Multiple merge refs require Git's first-upstream selection, whose failure is injected below.
    git(
        &subject_root,
        &["config", "--add", "branch.main.merge", "refs/heads/main"],
    );
    git(
        &subject_root,
        &["config", "--add", "branch.main.merge", "refs/heads/other"],
    );
    let (reported, trace) = run_berth_with_raw_git_behavior(
        &subject_root,
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        RawGitBehavior::FailOriginClassification,
    );
    let envelope = json_output(&reported);

    assert_eq!(reported.status.code(), Some(1));
    assert_eq!(envelope["status"], "incursion");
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

    let origin_invocation_count = trace
        .iter()
        .filter(|invocation| {
            invocation.arguments
                == [
                    "git",
                    "--no-optional-locks",
                    "for-each-ref",
                    "--format=%(refname)%00%(upstream)",
                    "refs/heads/",
                ]
        })
        .count();
    assert_eq!(origin_invocation_count, 1, "raw git trace: {trace:#?}");
}

#[test]
fn claim_writes_the_recorded_head_in_process() {
    let repository = initialized_repository();
    let trace = trace_recorded_head_claim(repository.path());
    assert_eq!(git_command_count(&trace, "update-ref"), 0, "{trace:#?}");
}

#[test]
fn claim_uses_git_when_gix_cannot_lock_packed_refs() {
    let repository = initialized_repository();
    let root = repository.path();
    git(root, &["pack-refs", "--all"]);
    let lock = root.join(".git/packed-refs.lock");
    fs::write(&lock, "busy").expect("hold packed references");
    let trace = trace_recorded_head_claim(root);
    assert_one_suppressed_ref_transaction(&trace);
    assert_eq!(fs::read_to_string(lock).expect("read the lock"), "busy");
}

fn trace_recorded_head_claim(root: &Path) -> Vec<RawGitInvocation> {
    let (output, trace) =
        run_berth_with_raw_git_trace(root, &["claim", "file:held", "--run", FIRST_RUN, "--json"]);
    assert!(output.status.success(), "{output:?}");
    let id = reservation_id(&output);
    let tip = git_stdout(root, &["rev-parse", "HEAD"]);
    let reference = format!("refs/cargo-berth/heads/{id}/{tip}");
    assert_eq!(git_stdout(root, &["rev-parse", &reference]), tip);
    trace
}

#[test]
fn deleting_the_retention_and_recorded_head_refs_leaves_no_hook_owned_reference() {
    let repository = initialized_repository();
    let worktrees = tempdir().expect("worktree parent should exist");
    let predecessor_root = add_worktree(repository.path(), worktrees.path(), "prunable");
    fs::write(
        predecessor_root.join("src/lib.rs"),
        "pub fn prunable() {}\n",
    )
    .expect("prunable source should write");
    git(&predecessor_root, &["add", "src/lib.rs"]);
    git(&predecessor_root, &["commit", "--quiet", "-m", "prunable"]);
    let protected_tip = git_stdout(&predecessor_root, &["rev-parse", "HEAD"]);
    let predecessor = claim(
        &predecessor_root,
        "tree:src",
        FIRST_RUN,
        "docs/prunable.md",
        "prunable",
    );
    let predecessor_id = reservation_id(&predecessor);
    assert_reservation_open(&run_berth(
        &predecessor_root,
        &["release", &predecessor_id, "--json"],
    ));
    git(
        repository.path(),
        &[
            "worktree",
            "remove",
            "--force",
            predecessor_root
                .to_str()
                .expect("worktree path should be UTF-8"),
        ],
    );
    git(repository.path(), &["branch", "-D", "prunable"]);
    let retention_ref = format!("refs/cargo-berth/reservations/{predecessor_id}");
    let recorded_head = format!("refs/cargo-berth/heads/{predecessor_id}/{protected_tip}");
    git(repository.path(), &["update-ref", "-d", &recorded_head]);
    git(repository.path(), &["update-ref", "-d", &retention_ref]);
    assert!(!reference_exists(repository.path(), &retention_ref));
    git(
        repository.path(),
        &["reflog", "expire", "--expire=now", "--all"],
    );
    assert!(!reference_exists(repository.path(), &retention_ref));
    git(repository.path(), &["gc", "--prune=now"]);
    assert!(!reference_exists(repository.path(), &retention_ref));

    let object_status = git_command(BERTH_EXECUTABLE)
        .arg("--no-optional-locks")
        .args(["cat-file", "-e", &format!("{protected_tip}^{{commit}}")])
        .current_dir(repository.path())
        .status()
        .expect("git cat-file should run");
    assert!(!object_status.success());
}

unattributed_post_commit_cells! {
    git_hook_post_commit_with_0_paths_and_0_commits_runs_no_log: 0 paths, 0 commits;
    git_hook_post_commit_with_0_paths_and_1_commit_runs_no_log: 0 paths, 1 commits;
    git_hook_post_commit_with_0_paths_and_2_commits_runs_no_log: 0 paths, 2 commits;
    git_hook_post_commit_with_0_paths_and_14_commits_runs_no_log: 0 paths, 14 commits;
    git_hook_post_commit_with_0_paths_and_100_commits_runs_no_log: 0 paths, 100 commits;
    git_hook_post_commit_with_1_path_and_0_commits_runs_no_log: 1 paths, 0 commits;
    git_hook_post_commit_with_2_paths_and_0_commits_runs_no_log: 2 paths, 0 commits;
    git_hook_post_commit_with_4_paths_and_0_commits_runs_no_log: 4 paths, 0 commits;
    git_hook_post_commit_with_33_paths_and_0_commits_runs_no_log: 33 paths, 0 commits;
}

macro_rules! deferred_endpoint_observation_cases {
    ($($name:ident: $case:ident;)+) => {$(
        #[test]
        fn $name() { $case(); }
    )+};
}
deferred_endpoint_observation_cases! {
    observe_gate_reports_the_deferred_holder_endpoint: assert_deferred_holder_observation;
    observe_gate_reports_the_deferred_requester_endpoint: assert_deferred_requester_observation;
    consumed_force_permit_does_not_authorize_another_proposal: assert_consumed_force_permit_replay;
}
fn assert_deferred_holder_observation() {
    let repository =
        BEFORE_OBSERVE_ENFORCE_AND_ONE_USE_FORCE_APPLY_TO_BOTH_DEFERRED_ENDPOINTS.instantiate();
    let ObserveEnforceAndOneUseForceApplyToBothDeferredEndpointsState {
        base, holder_head, ..
    } = recorded_history::read(repository.path());
    let holder_observed = propose_trunk(repository.path(), &base, &holder_head);
    assert!(holder_observed.status.success());
    let holder_observation = String::from_utf8_lossy(&holder_observed.stderr);
    assert!(
        holder_observation.contains(OBSERVED_TRUNK_UPDATE_OF_ONE_HELD_RESERVATION),
        "{holder_observation}"
    );
    restore_trunk(repository.path(), &holder_head, &base);
}
fn assert_deferred_requester_observation() {
    let repository = HISTORY_DEFERRED_ENDPOINT_REQUESTER.instantiate();
    let DeferredEndpointsHistory {
        base,
        requester_head,
        ..
    } = recorded_history::read(repository.path());
    let observed = propose_trunk(repository.path(), &base, &requester_head);
    assert!(observed.status.success());
    assert!(
        String::from_utf8_lossy(&observed.stderr)
            .contains(OBSERVED_TRUNK_UPDATE_OF_ONE_HELD_RESERVATION)
    );
    restore_trunk(repository.path(), &requester_head, &base);
}
fn assert_consumed_force_permit_replay() {
    let repository = HISTORY_DEFERRED_ENDPOINT_REPLAY.instantiate();
    let DeferredEndpointsHistory {
        base,
        requester_head,
        ..
    } = recorded_history::read(repository.path());
    restore_trunk(repository.path(), &requester_head, &base);
    let reused = propose_trunk(repository.path(), &base, &requester_head);
    assert!(
        !reused.status.success(),
        "a consumed permit must not replay"
    );
}

use std::collections::BTreeSet;

impl HookedGit {
    pub(crate) fn assert_started(&self, expected: &[&str]) {
        let invocations_path = self.invocations();
        let invocations = fs::read_to_string(&invocations_path).unwrap_or_default();
        self.clear_invocations();
        let started: BTreeSet<&str> = invocations.lines().collect();
        let expected: BTreeSet<&str> = expected.iter().copied().collect();
        assert_eq!(started, expected, "invocations: {invocations}");
    }
    pub(crate) fn clear_invocations(&self) {
        let invocations_path = self.invocations();
        if invocations_path.exists() {
            fs::remove_file(&invocations_path).expect("the invocation record should clear");
        }
    }
}

#[test]
fn integrate_uses_main_after_the_recorded_target_disappears() {
    assert_integrate_target_presence(TargetPresence::Missing);
}

fn assert_integrate_target_presence(target_presence: TargetPresence) {
    let template = match target_presence {
        TargetPresence::Missing => {
            HISTORY_INTEGRATE_MOVES_THE_PRESENT_TARGET_AND_MISSING_TARGET_FALLS_BACK_TO_MAIN_MISSING
        },
        TargetPresence::Present => {
            HISTORY_INTEGRATE_MOVES_THE_PRESENT_TARGET_AND_MISSING_TARGET_FALLS_BACK_TO_MAIN_PRESENT
        },
    };
    let repository = IntegrationRepository::from_recorded_template(template);
    let IntegrateMovesThePresentTargetAndMissingTargetFallsBackToMainHistory {
        lane,
        id,
        tip,
        main_before,
        integration_before,
    } = recorded_history::read(repository.root());
    let integrated = repository.run(&lane, &["integrate", &id, "--json"]);
    assert_success(&integrated);
    let moved = match target_presence {
        TargetPresence::Missing => "main",
        TargetPresence::Present => "integration",
    };
    let envelope = json(&integrated);
    let data = &envelope["payload"]["data"];
    assert_eq!(data["status"], "integrated");
    assert_eq!(data["target"], format!("refs/heads/{moved}"));
    let previous = match target_presence {
        TargetPresence::Missing => main_before.as_str(),
        TargetPresence::Present => integration_before.as_str(),
    };
    assert_eq!(data["previous"], previous);
    assert_eq!(data["proposed"], tip);
    assert_eq!(
        repository.git_stdout(repository.root(), &["rev-parse", moved]),
        tip
    );
    if matches!(target_presence, TargetPresence::Present) {
        assert_eq!(
            repository.git_stdout(repository.root(), &["rev-parse", "main"]),
            main_before
        );
    }
}
