#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Behavior tests for edges.

mod support;

use support::fixtures;
use support::git;

#[path = "support/stale_session_index.rs"]
mod stale_session_index;

#[path = "support/edges_fixtures.rs"]
mod edges_fixtures;
use edges_fixtures::BEFORE_RELEASED_PREDECESSOR_REF_RETIRES_ONLY_AFTER_EVERY_SUCCESSOR_IS_TERMINAL;
use edges_fixtures::BEFORE_SAME_TARGET_EDGE_WAITS_FOR_PREDECESSOR_TO_REACH_INTEGRATION;
use edges_fixtures::BEFORE_SEQUENCE_REJECTS_EACH_INVALID_IDENTITY_AND_CARRIES_ALERTS;
use edges_fixtures::BEFORE_SUCCESSOR_HEAD_AND_CURRENT_TRUNK_BOTH_CONTROL_READINESS;
use edges_fixtures::BERTH_EXECUTABLE;
use edges_fixtures::CONFIGURATION_PATH;
use edges_fixtures::CheckpointReadiness;
use edges_fixtures::CheckpointReadinessHistory;
use edges_fixtures::EdgeReadinessFixture;
use edges_fixtures::FIFTH_RUN;
use edges_fixtures::FULLY_LANDED_PREDECESSOR;
use edges_fixtures::GIT;
use edges_fixtures::HISTORY_READINESS_INCORPORATED;
use edges_fixtures::HISTORY_READINESS_MISSING_OBJECT;
use edges_fixtures::HISTORY_READINESS_NOT_INTEGRATED;
use edges_fixtures::INITIALIZED_REPOSITORY;
use edges_fixtures::JOURNAL_PATH;
use edges_fixtures::Output;
use edges_fixtures::PARTLY_LANDED_PREDECESSOR;
use edges_fixtures::Path;
use edges_fixtures::PathBuf;
use edges_fixtures::RELEASED_PREDECESSOR;
use edges_fixtures::ReleasedPredecessor;
use edges_fixtures::ReleasedPredecessorRefRetiresOnlyAfterEverySuccessorIsTerminalState;
use edges_fixtures::SameTargetEdgeWaitsForPredecessorToReachIntegrationState;
use edges_fixtures::SequenceRejectsEachInvalidIdentityAndCarriesAlertsState;
use edges_fixtures::SuccessorHeadAndCurrentTrunkBothControlReadinessState;
use edges_fixtures::THIRD_RUN;
use edges_fixtures::TempDir;
use edges_fixtures::claim;
use edges_fixtures::commit_later_predecessor_work;
use edges_fixtures::defer_claim;
use edges_fixtures::deferred_pair;
use edges_fixtures::dirty_source;
use edges_fixtures::foreign_worktree;
use edges_fixtures::fs;
use edges_fixtures::git;
use edges_fixtures::git_status;
use edges_fixtures::git_stdout;
use edges_fixtures::json_output;
use edges_fixtures::reservation_id;
use edges_fixtures::reservation_ref;
use edges_fixtures::run_berth;
use edges_fixtures::run_berth_with_session;
use edges_fixtures::tempdir;
use edges_fixtures::waiting_action_for;
use edges_templates::INITIAL_INTEGRATION_PAIR;
use edges_templates::sequence;

use crate::fixtures::FIRST_RUN;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::RESERVATION_UNJUDGED_EXIT_CODE;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::assert_success;
use crate::fixtures::berth_command;
use crate::fixtures::claim_id;
use crate::fixtures::write_file;

#[path = "support/edges_templates.rs"]
mod edges_templates;

#[path = "support/recorded_history.rs"]
mod recorded_history;

use crate::fixtures::CrossTargetPair;
use crate::fixtures::DirectorySnapshot;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::SESSION_ENVIRONMENT;
use crate::fixtures::assert_reservation_open;
use crate::fixtures::board_reservation_ids;
use crate::fixtures::capture_git_trace;
pub use crate::fixtures::deferring_run_path;
use crate::fixtures::fixture_tempdir;
use crate::fixtures::journal_events;
use crate::fixtures::json;
use crate::fixtures::last_journal_event;
use crate::fixtures::read_journal;
pub use crate::fixtures::reservation_row;
use crate::fixtures::use_git_read_subprocess;

#[path = "support/linked_checkout.rs"]
mod linked_checkout;

#[path = "support/successor_templates.rs"]
mod successor_templates;

pub use std::os::unix::fs::PermissionsExt;
pub use std::thread;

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

const ALERT_BRANCH_ENVIRONMENT: &str = "CARGO_BERTH_TEST_ALERT_BRANCH";

const FOURTH_RUN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e";

const GIT_BINARY: &str = "git";

const MARKER_PATH_ENVIRONMENT: &str = "CARGO_BERTH_TEST_MARKER_PATH";

const REAL_GIT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_REAL_GIT";

const SESSION_MAPPING_PATH: &str = ".git/cargo-berth/session-identities.json";

const TRACE_ENVIRONMENT: &str = "CARGO_BERTH_TEST_GIT_TRACE";

const UNAVAILABLE_TARGET_ENVIRONMENT: &str = "CARGO_BERTH_TEST_UNAVAILABLE_TARGET";

const STALE_MARKER_GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "$1" = "--no-optional-locks" ] && [ "$2" = "rev-parse" ] && [ "$3" = "$CARGO_BERTH_TEST_ALERT_BRANCH" ]; then
    printf '%s\n' "$CARGO_BERTH_TEST_STALE_RUN" > "$CARGO_BERTH_TEST_MARKER_PATH"
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;

const STALE_RUN_ENVIRONMENT: &str = "CARGO_BERTH_TEST_STALE_RUN";

/// The traced prefix of the merge `git::unmerged_branch_paths` computes for a holder.
const BRANCH_PATH_MERGE_QUERY: &str = "merge-tree --write-tree --name-only ";

/// The traced prefix of the ancestry read that decides whether a holder's run ended.
const RUN_ENDING_ANCESTRY_QUERY: &str = "merge-base --is-ancestor ";

/// The traced prefix of its diff from trunk to that merge's result tree.
const BRANCH_PATH_DIFF_QUERY: &str = "diff --name-only -z --no-renames ";

const TRACING_GIT_WRAPPER: &str = r#"#!/bin/sh

if [ "$1" = "--no-optional-locks" ]; then
    command_line="$*"
    printf '%s\n' "${command_line#--no-optional-locks }" >> "$CARGO_BERTH_TEST_GIT_TRACE"
fi
if { { [ "$2" = "merge-tree" ] && [ "$4" != "--name-only" ]; } \
        || { [ "$2" = "rev-list" ] && [ "$3" = "--cherry-mark" ]; }; } \
    && [ -n "$CARGO_BERTH_TEST_UNAVAILABLE_TARGET" ]; then
    if [ "$CARGO_BERTH_TEST_UNAVAILABLE_TARGET" = "*" ]; then
        exit 2
    fi
    for argument in "$@"; do
        case "$argument" in
            --merge-base=*) ;;
            *"$CARGO_BERTH_TEST_UNAVAILABLE_TARGET") exit 2 ;;
        esac
    done
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;

fn settled_edge_for(board: &serde_json::Value, successor_id: &str) -> bool {
    board["payload"]["data"]["settled_ordering_constraints"]["entries"]
        .as_array()
        .expect("settled edge entries")
        .iter()
        .any(|row| {
            row["successor"] == successor_id
                && row["settlement"] == "fulfilled_successor_contains_predecessor"
        })
}

#[derive(Clone, Copy)]
enum AbandonedEndpoint {
    Predecessor,
    Successor,
}

fn assert_checkpoint_transition(readiness: CheckpointReadiness) {
    let template = match readiness {
        CheckpointReadiness::NotIntegrated => HISTORY_READINESS_NOT_INTEGRATED,
        CheckpointReadiness::Incorporated => HISTORY_READINESS_INCORPORATED,
        CheckpointReadiness::MissingObject => HISTORY_READINESS_MISSING_OBJECT,
    };
    let repository = template.instantiate();
    let CheckpointReadinessHistory {
        predecessor_id,
        successor_id,
        expected,
    } = recorded_history::read(repository.path());
    let sequence = sequence(
        repository.path(),
        &predecessor_id,
        &successor_id,
        "observe checkpoint readiness",
    );
    assert!(sequence.status.success());
    assert_eq!(
        json_output(&sequence)["payload"]["data"]["readiness"],
        expected
    );
}

fn assert_abandoned_endpoint(
    fixture: &EdgeReadinessFixture,
    case: AbandonedEndpoint,
    case_index: usize,
) {
    let (predecessor_root, successor_root) = fixture.start_case(case_index);
    match case {
        AbandonedEndpoint::Predecessor => {
            assert_predecessor_abandonment(fixture, &predecessor_root, &successor_root);
        },
        AbandonedEndpoint::Successor => {
            assert_successor_abandonment(fixture, &predecessor_root, &successor_root);
        },
    }
}

fn assert_predecessor_abandonment(
    fixture: &EdgeReadinessFixture,
    predecessor_root: &Path,
    successor_root: &Path,
) {
    dirty_source(predecessor_root, "src/lib.rs");
    let predecessor = claim(predecessor_root, "tree:src", FIRST_RUN);
    let predecessor_id = reservation_id(&predecessor);
    let successor = defer_claim(
        successor_root,
        "file:src/lib.rs",
        SECOND_RUN,
        &predecessor_id,
    );
    let successor_id = reservation_id(&successor);
    fs::remove_dir_all(predecessor_root).expect("predecessor worktree should be removable");
    git(
        fixture.repository.path(),
        &["worktree", "prune", "--expire", "now"],
    );
    let abandoned = run_berth(
        fixture.repository.path(),
        &[
            "resolve",
            &predecessor_id,
            "--abandon",
            "--why",
            "confirmed predecessor abandonment",
            "--json",
        ],
    );
    assert!(abandoned.status.success());

    let sequence = sequence(
        fixture.repository.path(),
        &predecessor_id,
        &successor_id,
        "record the resolved order",
    );

    assert!(sequence.status.success());
    assert_eq!(
        json_output(&sequence)["payload"]["data"]["readiness"],
        serde_json::json!({"state": "cancelled"})
    );
}

fn assert_successor_abandonment(
    fixture: &EdgeReadinessFixture,
    predecessor_root: &Path,
    successor_root: &Path,
) {
    dirty_source(predecessor_root, "src/lib.rs");
    // Work in the successor's own scope: the answer's reconciliation would otherwise observe a
    // clean successor, and `append_orphan_retirements` retires a provably empty orphan before
    // the abandonment this test confirms.
    dirty_source(successor_root, &deferring_run_path(SECOND_RUN));
    let predecessor = claim(predecessor_root, "tree:src", FIRST_RUN);
    let predecessor_id = reservation_id(&predecessor);
    let successor = defer_claim(
        successor_root,
        "file:src/lib.rs",
        SECOND_RUN,
        &predecessor_id,
    );
    let successor_id = reservation_id(&successor);
    fs::remove_dir_all(successor_root).expect("successor worktree should be removable");
    git(
        fixture.repository.path(),
        &["worktree", "prune", "--expire", "now"],
    );
    let abandoned = run_berth(
        fixture.repository.path(),
        &[
            "resolve",
            &successor_id,
            "--abandon",
            "--why",
            "confirmed successor abandonment",
            "--json",
        ],
    );
    assert!(abandoned.status.success(), "{}", json_output(&abandoned));

    let sequence = sequence(
        fixture.repository.path(),
        &predecessor_id,
        &successor_id,
        "record the terminal successor edge",
    );
    let sequence_json = json_output(&sequence);

    assert!(sequence.status.success());
    assert_eq!(
        sequence_json["payload"]["data"]["readiness"],
        serde_json::json!({"state": "cancelled"})
    );
    assert_eq!(sequence_json["blocked_by"], serde_json::json!([]));
}

struct RewrittenSuccessorFixture {
    repository:       TempDir,
    worktrees:        TempDir,
    predecessor_id:   String,
    successor_id:     String,
    phase_start_head: String,
    protected_tip:    String,
    successor_head:   String,
}

struct SuccessorScaleFixture {
    repository:      TempDir,
    successor_heads: Vec<String>,
}

struct PredecessorScaleFixture {
    repository: TempDir,
    _worktrees: TempDir,
}

struct TracedBerth {
    output:     Output,
    trace_path: PathBuf,
    _directory: TempDir,
}

#[derive(Clone, Copy)]
enum ObservedPredecessorLiveness {
    Live,
    Unavailable,
    OrphanCandidate,
    Unknown,
}

/// Three independent holders whose scopes can be answered by one claim.
struct CycleClaimFixture {
    repository: TempDir,
    worktrees:  Vec<TempDir>,
    holders:    [String; 3],
}

fn cycle_claim_fixture() -> CycleClaimFixture {
    let repository = initialized_repository();
    let mut worktrees = Vec::new();
    let mut holders = Vec::new();
    for (name, run) in [("a", SECOND_RUN), ("b", THIRD_RUN), ("c", FOURTH_RUN)] {
        let (directory, root) = foreign_worktree(&repository, name);
        let path = format!("src/{name}.rs");
        dirty_source(&root, &path);
        let output = claim(&root, &format!("file:{path}"), run);
        assert_success(&output);
        holders.push(reservation_id(&output));
        worktrees.push(directory);
    }
    CycleClaimFixture {
        repository,
        worktrees,
        holders: holders.try_into().expect("three holders should be built"),
    }
}

fn assert_cycle_claim_refused(root: &Path, output: &Output, before: &[u8], cycle: &[&str]) {
    assert_eq!(
        output.status.code(),
        Some(2),
        "cycle-closing claim should be refused: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let envelope = json(output);
    assert_eq!(envelope["status"], "ordering_cycle");
    assert_eq!(envelope["exit_code"], 2);
    let message = envelope["message"]
        .as_str()
        .expect("refusal should explain the cycle");
    let traversal = message
        .strip_prefix("The requested ordering would create cycle ")
        .and_then(|message| message.strip_suffix(". No ordering was recorded. Run `cargo-berth board --json` to inspect the reservations and their order."))
        .expect("refusal should name a complete cycle")
        .split(" -> ")
        .collect::<Vec<_>>();
    assert_eq!(traversal.len(), 4, "three reservations close this cycle");
    assert_eq!(traversal.first(), traversal.last(), "cycle must close");
    let ring = &traversal[..traversal.len() - 1];
    let start = ring
        .iter()
        .position(|reservation| *reservation == cycle[0])
        .expect("cycle should contain its first expected reservation");
    for (offset, reservation) in cycle.iter().enumerate() {
        assert_eq!(
            ring[(start + offset) % ring.len()],
            *reservation,
            "cycle reservations must follow directed edges: {message}"
        );
    }
    assert_eq!(
        fs::read(root.join(JOURNAL_PATH)).expect("journal should read"),
        before
    );
    assert_success(&run_berth(root, &["board", "--json"]));
}

fn assert_sequence_stale_marker_rejection(
    repository_root: &Path,
    holder_id: &str,
    requester_id: &str,
    orphan_id: &str,
) {
    let rejected = run_berth_with_stale_marker(
        repository_root,
        "refs/heads/orphan-alert",
        &[
            "sequence",
            holder_id,
            requester_id,
            "--why",
            "the holder must land first",
            "--json",
        ],
    );
    let rejected_json = json_output(&rejected);

    assert_eq!(rejected.status.code(), Some(5));
    assert_eq!(rejected_json["exit_code"], 5);
    assert_eq!(rejected_json["status"], "invalid_input");
    assert_coordination_identity_rejection(
        &rejected_json,
        "stale_marker_run",
        &["reconcile_and_sweep_marker"],
    );
    assert_eq!(
        rejected_json["payload"]["data"]["coordination_run_id"],
        FOURTH_RUN
    );
    assert_eq!(rejected_json["blocked_by"], serde_json::json!([]));
    let orphan_alert = rejected_json["payload"]["alerts"]
        .as_array()
        .expect("rejection should carry alerts")
        .iter()
        .find(|alert| alert["kind"] == "orphaned_outstanding")
        .expect("rejection should retain the orphan alert alongside derivation failure");
    assert_eq!(orphan_alert["data"]["reservation_id"], orphan_id);
    assert_eq!(resolve_defer_count(repository_root), 0);
}

fn assert_legacy_negative_retries_once(successor_gap: SuccessorGap) {
    let repository = edges_templates::legacy_negative_template(successor_gap).instantiate();
    let root = repository.path();
    let state = edges_templates::legacy_negative_state(root);
    let first = run_berth_with_git_trace(
        root,
        &[
            "sequence",
            &state.predecessor_id,
            &state.successor_id,
            "--why",
            "retry a legacy successor proof under scoped contiguity",
            "--json",
        ],
        "",
    );
    assert!(
        first.output.status.success(),
        "{}",
        json_output(&first.output)
    );
    let expected = match successor_gap {
        SuccessorGap::Protected => {
            serde_json::json!({"state": "holding", "hold": {"reason": "awaiting_successor_incorporation"}})
        },
        SuccessorGap::Unrelated => serde_json::json!({"state": "fulfilled"}),
    };
    assert_eq!(
        json_output(&first.output)["payload"]["data"]["readiness"],
        expected
    );
    assert_eq!(successor_cherry_queries(&first, &state.successor_head), 1);
    let verdicts = successor_verdicts(root);
    assert_eq!(verdicts.len(), 2);
    assert!(verdicts[0].get("evaluator_version").is_none());
    assert_eq!(
        verdicts[1]["verdict"],
        match successor_gap {
            SuccessorGap::Protected => "different",
            SuccessorGap::Unrelated => "equivalent",
        }
    );
    assert_eq!(verdicts[1]["evaluator_version"], "historical_candidate");
    for _ in 0..2 {
        let restarted = run_berth_with_git_trace(root, &["board", "--json"], "");
        assert!(restarted.output.status.success());
        assert_eq!(
            successor_cherry_queries(&restarted, &state.successor_head),
            0
        );
        assert_eq!(scoped_patch_comparison_count(&restarted), 0);
        assert_eq!(successor_verdicts(root), verdicts);
    }
}

/// Read the board, keeping the git trace the comparison counters are read from.
fn run_traced_board(repository_root: &Path) -> TracedBerth {
    let traced = run_berth_with_git_trace(repository_root, &["board", "--json"], "");
    assert!(
        traced.output.status.success(),
        "{}",
        json_output(&traced.output)
    );
    traced
}

/// Count the successor comparator even when a protected-path gap rejects before tree replay.
fn successor_cherry_queries(traced: &TracedBerth, head: &str) -> usize {
    git_trace(traced)
        .iter()
        .filter(|line| {
            line.starts_with("rev-list --cherry-mark --left-right ") && line.contains(head)
        })
        .count()
}

/// Read both the legacy and replacement successor verdicts after replay.
fn successor_verdicts(root: &Path) -> Vec<serde_json::Value> {
    journal_events(root, "successor_scoped_patch_equivalence_checked")
}

/// Take the witness out of trunk, then put it back, and watch the evidence follow both ways.
///
/// Equivalent replacement content cannot reaffirm a witness removed from actual trunk, so the
/// reservation loses its proof here -- but the pass that meets the reset only records that, and the
/// pass reading that row back is the one that reports it. See
/// `ReconciliationAction::confirmed_lost_evidence`.
fn assert_witness_loss_is_reported_then_recovered(
    fixture: &RewrittenSuccessorFixture,
    root: &Path,
    witness: &str,
) {
    git(root, &["reset", "--hard", &fixture.successor_head]);
    let deriving = run_berth_with_git_trace(root, &["board", "--json"], "");
    assert_witness_evidence(
        &deriving,
        fixture,
        "trunk_rewritten",
        LostEvidenceAlert::Absent,
    );
    let lost = run_berth_with_git_trace(root, &["board", "--json"], "");
    assert_witness_evidence(&lost, fixture, "trunk_rewritten", LostEvidenceAlert::Raised);
    assert_explicit_witness_evidence(root, &fixture.predecessor_id, "trunk_rewritten", witness);

    git(root, &["reset", "--hard", witness]);
    let recovered = run_berth_with_git_trace(root, &["board", "--json"], "");
    assert_witness_evidence(&recovered, fixture, "integrated", LostEvidenceAlert::Absent);
    assert_successor_round_robin_progress(&recovered.output, 1, 1);
}

/// Explicit release revalidates the same surviving witness without consulting the old phase.
fn assert_explicit_witness_evidence(
    root: &Path,
    reservation_id: &str,
    status: &str,
    witness: &str,
) {
    let released = run_berth_with_git_trace(root, &["release", reservation_id, "--json"], "");
    let expected_exit = if status == "integrated" { 0 } else { 2 };
    assert_eq!(released.output.status.code(), Some(expected_exit));
    assert_eq!(scoped_patch_comparison_count(&released), 0);
    let output = json_output(&released.output);
    assert_eq!(output["payload"]["data"]["status"], "already_settled");
    assert_eq!(output["payload"]["data"]["evidence"]["status"], status);
    if status == "integrated" {
        assert_eq!(
            output["payload"]["data"]["evidence"],
            serde_json::json!({
                "status": "integrated",
                "trunk_oid": git_stdout(root, &["rev-parse", "HEAD"]),
                "proof": "rewritten_witness_ancestor",
                "witness": {"kind": "historical", "commit": witness},
            })
        );
    }
}

/// Rebase the holder, settle against its trunk witness, and collect the original protected tip.
fn prepare_pruned_witness(fixture: &RewrittenSuccessorFixture) -> String {
    let root = fixture.repository.path();
    assert_eq!(journal_operation_count(root, "release"), 0);
    git(root, &["config", "core.hooksPath", "/dev/null"]);
    let witness = git_stdout(root, &["rev-parse", "HEAD"]);
    assert_ne!(witness, fixture.protected_tip);
    assert_ne!(witness, fixture.successor_head);
    assert!(!git_status(
        root,
        &[
            "merge-base",
            "--is-ancestor",
            &fixture.protected_tip,
            &witness
        ]
    ));
    assert!(!git_status(
        root,
        &[
            "merge-base",
            "--is-ancestor",
            &witness,
            &fixture.successor_head
        ]
    ));
    assert_eq!(
        git_stdout(root, &["rev-parse", &format!("{witness}^{{tree}}")]),
        git_stdout(
            root,
            &["rev-parse", &format!("{}^{{tree}}", fixture.successor_head)]
        ),
        "the successor has equivalent content without the recorded witness"
    );

    // Establish the dependency before trunk integration so settlement must retain its witness.
    git(root, &["reset", "--hard", &fixture.phase_start_head]);
    let ordered = sequence(
        root,
        &fixture.predecessor_id,
        &fixture.successor_id,
        "the successor must contain the integration witness",
    );
    assert!(ordered.status.success(), "{}", json_output(&ordered));
    git(root, &["reset", "--hard", &witness]);

    // Model the holder after its branch was rebased onto the equivalent trunk commit.
    let predecessor_root = fixture.worktrees.path().join("predecessor");
    git(&predecessor_root, &["reset", "--hard", &witness]);
    commit_successor_fixture_file(
        root,
        "src/lib.rs",
        "fn later_trunk_work() {}\n",
        "rewrite the integrated hunk after its witness",
    );
    let evaluated_trunk = git_stdout(root, &["rev-parse", "HEAD"]);
    assert_ne!(evaluated_trunk, witness);
    assert_equivalence_settlement(fixture, &witness);
    assert_eq!(
        git_stdout(
            root,
            &["rev-parse", &reservation_ref(&fixture.predecessor_id)]
        ),
        witness
    );

    // Remove every ref and reflog retaining the old tip, then prove actual collection.
    git(
        &predecessor_root,
        &["reset", "--hard", &fixture.phase_start_head],
    );
    git(
        root,
        &[
            "update-ref",
            "-d",
            &reservation_ref(&fixture.predecessor_id),
        ],
    );
    git(root, &["reflog", "expire", "--expire=now", "--all"]);
    // These fixtures create loose objects with auto-maintenance disabled. Prune
    // the unreachable tip directly; repacking reachable history is unrelated.
    git(root, &["prune", "--expire=now"]);
    assert!(!git_status(
        root,
        &["cat-file", "-e", &fixture.protected_tip]
    ));
    assert!(git_status(root, &["cat-file", "-e", &witness]));
    witness
}

/// Settlement records the affirmative scoped proof directly before its witness disposition.
fn assert_equivalence_settlement(fixture: &RewrittenSuccessorFixture, witness: &str) {
    let root = fixture.repository.path();
    let settled = run_berth_with_git_trace(root, &["board", "--json"], "");
    assert!(settled.output.status.success());
    let settled_board = json_output(&settled.output);
    let predecessor = witness_reservation_snapshot(&settled_board, &fixture.predecessor_id);
    assert_eq!(predecessor["lifecycle"]["stage"], "released");
    assert_eq!(
        predecessor["lifecycle"]["disposition"],
        serde_json::json!({"kind": "rewritten_integration", "evidence": witness})
    );
    assert_eq!(
        predecessor["integration_evidence"]["status"]["status"],
        "integrated"
    );
    assert_eq!(
        predecessor["integration_evidence"]["status"]["proof"],
        "scoped_patch_equivalent"
    );
    assert!(
        settled_board["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .expect("board alerts should exist")
            .iter()
            .all(|alert| alert["reservation_id"] != fixture.predecessor_id)
    );
    let events = read_journal(root);
    let release_index = events
        .iter()
        .position(|event| {
            event["op"] == "release" && event["reservation_id"] == fixture.predecessor_id
        })
        .expect("equivalence must append a release");
    let evidence = &events[release_index
        .checked_sub(1)
        .expect("release must follow evidence")];
    assert_eq!(evidence["op"], "evidence_revalidated");
    assert_eq!(evidence["reservation_id"], fixture.predecessor_id);
    assert_eq!(evidence["status"]["proof"], "scoped_patch_equivalent");
    assert_eq!(
        evidence["status"]["trunk_oid"],
        git_stdout(root, &["rev-parse", "HEAD"])
    );
    assert_ne!(evidence["status"]["trunk_oid"], witness);
    assert_eq!(
        evidence["status"]["witness"],
        serde_json::json!({"kind": "historical", "commit": witness})
    );
}

/// Find a settled predecessor in the board's durable reservation snapshots.
fn witness_reservation_snapshot<'board>(
    board: &'board serde_json::Value,
    reservation_id: &str,
) -> &'board serde_json::Value {
    ["ready_now", "unconstrained_reservations", "resolved"]
        .into_iter()
        .flat_map(|section| {
            board["payload"]["data"][section]["entries"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .map(|entry| entry.get("reservation").unwrap_or(entry))
        .find(|snapshot| snapshot["reservation_id"] == reservation_id)
        .expect("predecessor should have a board snapshot")
}

/// Whether the board must report a lost-integration-evidence alert for the reservation.
#[derive(Clone, Copy, Eq, PartialEq)]
enum LostEvidenceAlert {
    Absent,
    Raised,
}

/// Revalidation remains ancestry-only even when the original protected object is absent.
///
/// A successor that leaves `successor_head` starts the proof of that commit, which is not a
/// revalidation.
fn assert_witness_evidence(
    traced: &TracedBerth,
    fixture: &RewrittenSuccessorFixture,
    status: &str,
    lost_evidence_alert: LostEvidenceAlert,
) {
    assert!(
        traced.output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&traced.output.stdout),
        String::from_utf8_lossy(&traced.output.stderr)
    );
    let revalidations = scoped_patch_comparisons(traced)
        .into_iter()
        .filter(|line| line.split_whitespace().last() != Some(fixture.successor_head.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        revalidations,
        Vec::<String>::new(),
        "witness revalidation must never replay patches"
    );
    let reservation_id = fixture.predecessor_id.as_str();
    let board = json_output(&traced.output);
    let snapshot = witness_reservation_snapshot(&board, reservation_id);
    assert_eq!(snapshot["lifecycle"]["stage"], "released");
    assert_eq!(snapshot["integration_evidence"]["status"]["status"], status);
    if status == "integrated" {
        assert_eq!(
            snapshot["integration_evidence"]["status"]["proof"],
            "rewritten_witness_ancestor"
        );
        assert_eq!(
            snapshot["integration_evidence"]["status"]["witness"],
            serde_json::json!({
                "kind": "historical",
                "commit": snapshot["lifecycle"]["disposition"]["evidence"],
            })
        );
    }
    let alerts = board["payload"]["data"]["alerts"]["entries"]
        .as_array()
        .expect("board alerts should exist");
    assert_eq!(
        alerts.iter().any(|alert| {
            alert["kind"] == "lost_integration_evidence"
                && alert["reservation_id"] == reservation_id
        }),
        lost_evidence_alert == LostEvidenceAlert::Raised
    );
    assert!(alerts.iter().all(|alert| {
        alert["kind"] != "orphaned_outstanding" || alert["reservation_id"] != reservation_id
    }));
}

/// Derivation scales once per holder checkout, independently of the fixed ancestry batch. A
/// holder whose extent is empty after doing work also pays one ancestry read to decide whether
/// its run ended.
fn assert_merge_observation_budget(queries: &[String], worktrees: usize) {
    assert!(
        queries
            .iter()
            .filter(|query| query.starts_with(RUN_ENDING_ANCESTRY_QUERY))
            .count()
            <= worktrees
    );
    assert_eq!(
        queries
            .iter()
            .filter(|query| query.starts_with("status "))
            .count(),
        0,
        "checkout status is read in process"
    );
    assert!(
        queries
            .iter()
            .filter(|query| query.starts_with(BRANCH_PATH_MERGE_QUERY))
            .count()
            <= worktrees
    );
}

fn canonical_git_command_sequence(invocations: &[String]) -> Vec<&str> {
    let mut commands = invocations
        .iter()
        .filter(|line| {
            !line.starts_with("status ")
                && !line.starts_with(RUN_ENDING_ANCESTRY_QUERY)
                && !is_branch_path_query(line)
        })
        .filter_map(|line| line.split_whitespace().next())
        .collect::<Vec<_>>();
    commands.sort_unstable();
    commands
}

fn assert_successor_round_robin_progress(
    output: &Output,
    successor_count: usize,
    compared_count: usize,
) {
    let board = json_output(output);
    let data = &board["payload"]["data"];
    let waiting = data["waiting"]["entries"]
        .as_array()
        .expect("waiting entries should be an array");
    assert_eq!(waiting.len(), successor_count - compared_count);
    assert!(
        waiting
            .iter()
            .all(|entry| { entry["action"]["reason"] == "successor_must_incorporate_predecessor" })
    );
    let settled = data["settled_ordering_constraints"]["entries"]
        .as_array()
        .expect("settled entries should be an array");
    assert_eq!(settled.len(), compared_count);
    assert!(
        settled
            .iter()
            .all(|entry| { entry["settlement"] == "fulfilled_successor_contains_predecessor" })
    );
}

fn assert_claim_time_direction(flag: &str, direction: &str) {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let holder = claim(repository.path(), "tree:src", FIRST_RUN);
    let holder_id = reservation_id(&holder);
    let applied = run_berth(
        &second_root,
        &[
            "claim",
            "file:src/lib.rs",
            "--run",
            SECOND_RUN,
            flag,
            &holder_id,
            "--overlap-why",
            "the shared API needs an explicit order",
            "--why",
            "update the requester",
            "--json",
        ],
    );
    assert!(applied.status.success());
    let event = last_journal_event(repository.path());
    assert_eq!(event["authorization"]["kind"], "sequence");
    assert_eq!(event["authorization"]["blocker"], holder_id);
    assert_eq!(event["authorization"]["direction"], direction);
    assert_ne!(
        event["authorization"]["edge_id"], event["event_id"],
        "edge and event identities have different roles"
    );
}

fn rewritten_successor_fixture(successor_is_equivalent: bool) -> RewrittenSuccessorFixture {
    let worktrees = tempdir().expect("worktree parent should exist");
    let template = if successor_is_equivalent {
        edges_templates::EQUIVALENT_SUCCESSOR
    } else {
        edges_templates::DIFFERENT_SUCCESSOR
    };
    let repository = template.instantiate_with_external_worktrees(worktrees.path());
    let edges_templates::RewrittenSuccessorState {
        predecessor_id,
        successor_id,
        phase_start_head,
        protected_tip,
        successor_head,
    } = edges_templates::successor_history_state(repository.path());
    RewrittenSuccessorFixture {
        repository,
        worktrees,
        predecessor_id,
        successor_id,
        phase_start_head,
        protected_tip,
        successor_head,
    }
}

/// Exercise legacy protected-tip cache subjects independently of automatic rewritten witnesses.
fn retain_protected_tip_release(fixture: &RewrittenSuccessorFixture) {
    edges_templates::retain_release(fixture.repository.path(), &fixture.predecessor_id);
}

fn successor_scale_fixture(template: LedgerTemplate) -> SuccessorScaleFixture {
    let repository = template.instantiate();
    let successor_heads = serde_json::from_slice(
        &fs::read(repository.path().join(".git/successor-heads.json"))
            .expect("recorded successor heads should read"),
    )
    .expect("recorded successor heads should decode");
    SuccessorScaleFixture {
        repository,
        successor_heads,
    }
}

fn predecessor_scale_fixture(template: LedgerTemplate) -> PredecessorScaleFixture {
    let worktrees = tempdir().expect("worktree parent should exist");
    let repository = template.instantiate_with_external_worktrees(worktrees.path());
    PredecessorScaleFixture {
        repository,
        _worktrees: worktrees,
    }
}

fn linked_worktree_administrative_directory(worktree_root: &Path) -> PathBuf {
    linked_checkout::administrative_directory(worktree_root)
}

fn readiness_for_predecessor_liveness(
    fixture: &EdgeReadinessFixture,
    predecessor_root: &Path,
    predecessor_id: &str,
    successor_id: &str,
    worktree_liveness: ObservedPredecessorLiveness,
) -> serde_json::Value {
    match worktree_liveness {
        ObservedPredecessorLiveness::Live => {},
        ObservedPredecessorLiveness::Unavailable => git(
            fixture.repository.path(),
            &[
                "worktree",
                "lock",
                predecessor_root
                    .to_str()
                    .expect("predecessor path should be UTF-8"),
            ],
        ),
        ObservedPredecessorLiveness::OrphanCandidate => {
            fs::remove_dir_all(predecessor_root).expect("predecessor worktree should be removable");
        },
        ObservedPredecessorLiveness::Unknown => {
            fs::write(
                fixtures::checkout_files(&linked_worktree_administrative_directory(
                    predecessor_root,
                ))
                .expect("find the predecessor entry")
                .identity,
                "invalid",
            )
            .expect("invalidate the predecessor identity");
        },
    }

    let sequence = sequence(
        fixture.repository.path(),
        predecessor_id,
        successor_id,
        "compare predecessor liveness",
    );
    let sequence_json = json_output(&sequence);
    assert!(sequence.status.success());
    assert_eq!(
        sequence_json["blocked_by"],
        serde_json::json!([predecessor_id])
    );
    sequence_json["payload"]["data"]["readiness"].clone()
}

fn reference_exists(repository_root: &Path, reference: &str) -> bool {
    GIT.succeeds(
        repository_root,
        &["show-ref", "--verify", "--quiet", reference],
    )
}

fn initialized_repository() -> TempDir { INITIALIZED_REPOSITORY.instantiate() }

fn set_config_limit(repository_root: &Path, key: &str, limit: u32) {
    let config_path = repository_root.join(".claude/config/berth.toml");
    let config = fs::read_to_string(&config_path).expect("configuration should read");
    let updated = config
        .lines()
        .map(|line| {
            if line.starts_with(key) {
                format!("{key} = {limit}")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(config_path, format!("{updated}\n")).expect("configuration should write");
}

fn resolve_defer_count(repository_root: &Path) -> usize {
    journal_text(repository_root)
        .lines()
        .filter(|line| line.contains("\"op\":\"resolve_defer\""))
        .count()
}

fn journal_text(repository_root: &Path) -> String {
    fs::read_to_string(repository_root.join(JOURNAL_PATH)).expect("journal should read")
}

fn journal_record_count(repository_root: &Path) -> usize {
    journal_text(repository_root).lines().count()
}

fn journal_operation_count(repository_root: &Path, operation: &str) -> usize {
    journal_events(repository_root, operation).len()
}

fn journal_operation_field_values(
    repository_root: &Path,
    operation: &str,
    field: &str,
) -> Vec<String> {
    let mut values = journal_events(repository_root, operation)
        .iter()
        .filter_map(|event| event[field].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    values.sort();
    values.dedup();
    values
}

fn run_berth_with_git_trace(
    repository_root: &Path,
    arguments: &[&str],
    unavailable_target: &str,
) -> TracedBerth {
    let directory = fixture_tempdir("git-trace-");
    let wrapper_path = directory.path().join(GIT_BINARY);
    let trace_path = directory.path().join("trace");
    if unavailable_target.is_empty() {
        let mut command = berth_command(BERTH_EXECUTABLE);
        command
            .args(arguments)
            .current_dir(repository_root)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove(SESSION_ENVIRONMENT);
        let output = capture_git_trace(&mut command, &trace_path)
            .expect("cargo-berth should run with native Git tracing");
        return TracedBerth {
            output,
            trace_path,
            _directory: directory,
        };
    }
    DirectorySnapshot::write_shared_shell_script(&wrapper_path, TRACING_GIT_WRAPPER);
    let original_path = std::env::var_os("PATH").expect("test PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(directory.path().to_path_buf())
            .chain(std::env::split_paths(&original_path)),
    )
    .expect("wrapped PATH should join");
    let output = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env("PATH", wrapped_path)
        .env(REAL_GIT_ENVIRONMENT, git_binary())
        .env(TRACE_ENVIRONMENT, &trace_path)
        .env(UNAVAILABLE_TARGET_ENVIRONMENT, unavailable_target)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove(SESSION_ENVIRONMENT)
        .output()
        .expect("cargo-berth should run with traced git");
    TracedBerth {
        output,
        trace_path,
        _directory: directory,
    }
}

fn git_trace(traced: &TracedBerth) -> Vec<String> {
    fs::read_to_string(&traced.trace_path)
        .expect("git trace should read")
        .lines()
        .map(str::to_owned)
        .collect()
}

fn scoped_patch_comparison_count(traced: &TracedBerth) -> usize {
    scoped_patch_comparisons(traced).len()
}

fn scoped_patch_comparisons(traced: &TracedBerth) -> Vec<String> {
    git_trace(traced)
        .into_iter()
        .filter(|line| line.starts_with("merge-tree ") && !is_branch_path_query(line))
        .collect()
}

/// The merge-tree and result-tree diff behind one holder's committed merge-extent paths.
fn is_branch_path_query(line: &str) -> bool {
    line.starts_with(BRANCH_PATH_MERGE_QUERY) || line.starts_with(BRANCH_PATH_DIFF_QUERY)
}

fn scoped_patch_comparisons_for_target(
    traced: &TracedBerth,
    phase_start_head: &str,
    target: &str,
) -> usize {
    git_trace(traced)
        .iter()
        .filter(|line| {
            line.starts_with("merge-tree ")
                && line.contains(&format!("--merge-base={phase_start_head}"))
                && line.split_whitespace().any(|argument| argument == target)
        })
        .count()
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

fn run_berth_with_stale_marker(
    repository_root: &Path,
    alert_branch: &str,
    arguments: &[&str],
) -> Output {
    let wrapper_directory = fixture_tempdir("git-marker-");
    let wrapper_path = wrapper_directory.path().join(GIT_BINARY);
    DirectorySnapshot::write_shared_shell_script(&wrapper_path, STALE_MARKER_GIT_WRAPPER);
    let original_path = std::env::var_os("PATH").expect("test PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(wrapper_directory.path().to_path_buf())
            .chain(std::env::split_paths(&original_path)),
    )
    .expect("wrapped PATH should join");
    use_git_read_subprocess(&mut berth_command(env!("CARGO_BIN_EXE_cargo-berth")))
        .args(arguments)
        .current_dir(repository_root)
        .env("PATH", wrapped_path)
        .env(ALERT_BRANCH_ENVIRONMENT, alert_branch)
        .env(
            MARKER_PATH_ENVIRONMENT,
            fixtures::main_marker(repository_root).expect("find the run marker"),
        )
        .env(REAL_GIT_ENVIRONMENT, git_binary())
        .env(STALE_RUN_ENVIRONMENT, FOURTH_RUN)
        .env_remove("CARGO_BERTH_RUN")
        .output()
        .expect("cargo-berth should run with wrapped git")
}

fn git_binary() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("test PATH should exist"))
        .map(|directory| directory.join(GIT_BINARY))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
        .expect("git should exist on PATH")
}

#[test]
fn board_replays_a_recorded_template_without_its_projection() {
    let repository = edges_templates::RECORDED_PROJECTION.instantiate();
    let root = repository.path();
    let projection = root.join(".git/cargo-berth/reservations.json");
    assert!(!projection.exists());
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    assert_eq!(board_reservation_ids(&json(&board)).len(), 1);
    assert!(
        projection.is_file(),
        "board should rebuild the missing projection from the journal"
    );
}

#[test]
fn initialized_main_copies_keep_independent_owners_and_hook_contexts() {
    let first = fixture_tempdir("first-repository-");
    let second = fixture_tempdir("second-repository-");
    IntegrationRepository::build_main_template(first.path(), BERTH_EXECUTABLE);
    IntegrationRepository::build_main_template(second.path(), BERTH_EXECUTABLE);
    assert_eq!(
        GIT.stdout(first.path(), ["rev-parse", "HEAD"]),
        GIT.stdout(second.path(), ["rev-parse", "HEAD"])
    );
    for identity in [
        Path::new(".git/cargo-berth/repo-instance-id").to_owned(),
        fixtures::main_identity_path(),
    ] {
        assert_ne!(
            fs::read(first.path().join(&identity)).expect("first identity should read"),
            fs::read(second.path().join(identity)).expect("second identity should read")
        );
    }
    for root in [first.path(), second.path()] {
        let context = fs::read_to_string(root.join(".git/hooks/cargo-berth-hook-context"))
            .expect("hook context should read");
        let canonical = fs::canonicalize(root).expect("repository should canonicalize");
        assert!(context.contains(canonical.to_str().expect("fixture path should be UTF-8")));
    }
    let claim = run_berth(
        first.path(),
        &["claim", "file:README.md", "--run", FIRST_RUN, "--json"],
    );
    assert_success(&claim);
    let second_board = run_berth(second.path(), &["board", "--json"]);
    assert_success(&second_board);
    assert_eq!(
        board_reservation_ids(&json(&second_board)),
        Vec::<String>::new()
    );
    fs::write(first.path().join("README.md"), "private work\n").expect("first source should write");
    assert_eq!(
        fs::read_to_string(second.path().join("README.md")).expect("second source should read"),
        "initial\n"
    );
}

#[test]
fn integration_fixture_copies_keep_checkout_owners_and_ledger_state_private() {
    let first = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let second = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    for relative in [
        Path::new(".git/cargo-berth/repo-instance-id").to_owned(),
        fixtures::main_identity_path(),
    ] {
        assert_ne!(
            fs::read_to_string(first.root().join(&relative)).expect("first owner should read"),
            fs::read_to_string(second.root().join(relative)).expect("second owner should read"),
        );
    }
    let linked_owner = |checkout: &Path| {
        fixtures::checkout_files(&linked_checkout::administrative_directory(checkout))
            .expect("find the linked entry")
            .entry_id()
            .expect("linked owner should read")
    };
    assert_ne!(
        linked_owner(&first.integration),
        linked_owner(&second.integration)
    );
    write_file(&first.integration, "integration.txt", "private change\n");
    assert_eq!(
        fs::read_to_string(second.integration.join("integration.txt"))
            .expect("other copy should read"),
        "integration\n",
    );
    write_file(&first.integration, "integration.txt", "integration\n");
    let lane = first.main_lane("private-lane");
    let claimed = first.claim(&lane, "file:private.txt", FIRST_RUN, Some("main"));
    assert_success(&claimed);
    let id = claim_id(&claimed);
    assert_eq!(board_reservation_ids(&first.board()), vec![id],);
    assert_eq!(board_reservation_ids(&second.board()), Vec::<String>::new(),);
}

#[test]
fn same_target_edge_waits_for_predecessor_to_reach_integration() {
    let repo = IntegrationRepository::from_recorded_template(
        BEFORE_SAME_TARGET_EDGE_WAITS_FOR_PREDECESSOR_TO_REACH_INTEGRATION,
    );
    let SameTargetEdgeWaitsForPredecessorToReachIntegrationState {
        successor,
        predecessor_id,
        successor_id,
    } = recorded_history::read(repo.root());
    let ordered = sequence(
        repo.root(),
        &predecessor_id,
        &successor_id,
        "A reaches I first",
    );
    assert_success(&ordered);
    assert_eq!(
        json_output(&ordered)["payload"]["data"]["readiness"],
        serde_json::json!({
            "state": "holding",
            "hold": {"reason": "predecessor_not_on_trunk", "evidence": "not_integrated"}
        })
    );
    let waiting = repo.board();
    let row = waiting["payload"]["data"]["waiting"]["entries"]
        .as_array()
        .expect("waiting entries")
        .iter()
        .find(|row| row["successor"] == successor_id)
        .expect("successor waiting row");
    assert_eq!(
        row["action"]["instruction"],
        "wait for the predecessor to reach integration"
    );
    for root in [repo.root(), successor.as_path()] {
        let configuration = root.join(CONFIGURATION_PATH);
        let contents = fs::read_to_string(&configuration).expect("gate configuration reads");
        assert!(contents.contains("gate_mode = \"observe\""));
        fs::write(
            configuration,
            contents.replace("gate_mode = \"observe\"", "gate_mode = \"enforce\""),
        )
        .expect("gate configuration writes");
    }
}

#[test]
fn active_cross_target_predecessor_released_during_sequence_has_trunk_evidence() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let predecessor = repo.lane("active-cross-a", "integration");
    let successor = repo.main_lane("active-cross-x");
    write_file(&predecessor, "shared.txt", "A\n");
    let predecessor_id = claim_id(&repo.claim(&predecessor, "file:shared.txt", FIRST_RUN, None));
    let successor_id =
        claim_id(&repo.defer_claim(&successor, "file:shared.txt", SECOND_RUN, &predecessor_id));
    repo.commit_file(&predecessor, "shared.txt", "A\n", "A work");
    repo.merge_by_commit("active-cross-a");

    let ordered = sequence(repo.root(), &predecessor_id, &successor_id, "A before X");
    assert_success(&ordered);
    assert_eq!(
        json_output(&ordered)["payload"]["data"]["readiness"],
        serde_json::json!({"state": "holding", "hold": {"reason": "predecessor_not_on_trunk", "evidence": "not_integrated"}})
    );
}

#[test]
fn cross_target_edge_keeps_earlier_landed_proof_after_target_revalidation() {
    let CrossTargetPair {
        repository: repo,
        predecessor_id,
        successor_id,
    } = IntegrationRepository::cross_target_pair(edges_templates::CROSS_TARGET_PAIR);
    repo.git_without_hooks(&repo.integration, &["merge", "--squash", "cross-a"]);
    repo.git_without_hooks(
        &repo.integration,
        &["commit", "--quiet", "-m", "first landing"],
    );
    let first_landing = repo.git_stdout(&repo.integration, &["rev-parse", "HEAD"]);
    let first_board = repo.board();
    assert_eq!(
        reservation_row(&first_board, &predecessor_id)["integration_evidence"]["status"]["trunk_oid"],
        first_landing
    );
    repo.git_without_hooks(repo.root(), &["merge", "--ff-only", "integration"]);

    write_file(&repo.integration, "later.txt", "later\n");
    repo.git_without_hooks(&repo.integration, &["add", "later.txt"]);
    repo.git_without_hooks(
        &repo.integration,
        &["commit", "--quiet", "-m", "later target commit"],
    );
    let later_landing = repo.git_stdout(&repo.integration, &["rev-parse", "HEAD"]);
    assert_ne!(first_landing, later_landing);
    let revalidated = repo.board();
    assert_eq!(
        reservation_row(&revalidated, &predecessor_id)["integration_evidence"]["status"]["trunk_oid"],
        later_landing,
        "revalidation must carry the earlier proof onto the later target tip"
    );

    let ordered = sequence(
        repo.root(),
        &predecessor_id,
        &successor_id,
        "landed A before X",
    );
    assert_success(&ordered);
    assert_eq!(
        json_output(&ordered)["payload"]["data"]["readiness"],
        serde_json::json!({"state": "holding", "hold": {"reason": "awaiting_successor_incorporation"}})
    );
}

#[test]
fn cross_target_edge_waits_for_integration_to_land_on_main_then_successor() {
    let CrossTargetPair {
        repository: repo,
        predecessor_id,
        successor_id,
    } = IntegrationRepository::cross_target_pair(edges_templates::CROSS_TARGET_PAIR);
    let successor = repo.recorded_lane("cross-x");
    repo.git_without_hooks(
        &repo.integration,
        &["merge", "--no-ff", "--no-edit", "cross-a"],
    );

    let ordered = sequence(
        repo.root(),
        &predecessor_id,
        &successor_id,
        "A lands before X",
    );
    assert_success(&ordered);
    assert_eq!(
        json_output(&ordered)["payload"]["data"]["readiness"],
        serde_json::json!({
            "state": "holding",
            "hold": {"reason": "predecessor_not_on_trunk", "evidence": "not_integrated"}
        }),
        "the board wire name stays stable while I already contains A"
    );
    let board = repo.board();
    assert_eq!(
        waiting_action_for(&board, &successor_id),
        "predecessor_not_integrated"
    );

    repo.git_without_hooks(repo.root(), &["merge", "--ff-only", "integration"]);
    let board = repo.board();
    assert_eq!(
        waiting_action_for(&board, &successor_id),
        "successor_must_incorporate_predecessor"
    );
    repo.git_without_hooks(&successor, &["merge", "--no-edit", "main"]);
    let board = repo.board();
    assert!(settled_edge_for(&board, &successor_id), "{board}");
}

#[test]
fn cross_target_edge_is_fulfilled_when_successor_merges_outstanding_predecessor() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let predecessor = repo.lane("early-a", "integration");
    let successor = repo.main_lane("early-x");
    write_file(&predecessor, "shared.txt", "A\n");
    let claimed = repo.claim(&predecessor, "file:shared.txt", FIRST_RUN, None);
    assert_success(&claimed);
    let predecessor_id = claim_id(&claimed);
    let deferred = repo.defer_claim(&successor, "file:shared.txt", SECOND_RUN, &predecessor_id);
    assert_success(&deferred);
    let successor_id = claim_id(&deferred);
    repo.commit_file(&predecessor, "shared.txt", "A\n", "A work");
    assert_reservation_open(&repo.run(&predecessor, &["release", &predecessor_id, "--json"]));
    repo.git(&successor, &["merge", "--no-edit", "early-a"]);
    let ordered = sequence(repo.root(), &predecessor_id, &successor_id, "X contains A");
    assert_success(&ordered);
    assert_eq!(
        json_output(&ordered)["payload"]["data"]["readiness"],
        serde_json::json!({"state": "fulfilled"})
    );
    assert_eq!(
        repo.git_stdout(repo.root(), &["rev-parse", "main"]),
        repo.git_stdout(&repo.integration, &["merge-base", "main", "integration"])
    );
}

/// The target lacks the protected tip.
#[test]
fn a_release_from_another_worktree_keeps_a_predecessor_with_unlanded_work() {
    let (repo, predecessor) = predecessor_fixture(RELEASED_PREDECESSOR);
    assert_release_from_successor_keeps(&repo, &predecessor);
}

/// The predecessor added a commit after its first release attempt. Its merge extent comes from its
/// current branch, so that commit also keeps the reservation open.
#[test]
fn a_release_from_another_worktree_keeps_a_predecessor_with_more_unlanded_work() {
    let (repo, predecessor) = predecessor_fixture(RELEASED_PREDECESSOR);
    commit_later_predecessor_work(&repo);
    assert_release_from_successor_keeps(&repo, &predecessor);
}

/// The target has the protected tip but lacks the later commit, which keeps the reservation open.
#[test]
fn a_release_from_another_worktree_keeps_a_predecessor_when_only_the_protected_tip_lands() {
    let (repo, predecessor) = predecessor_fixture(PARTLY_LANDED_PREDECESSOR);
    assert_release_from_successor_keeps(&repo, &predecessor);
}

/// The target now has both commits.
#[test]
fn a_release_from_another_worktree_succeeds_after_the_later_commit_lands() {
    let (repo, predecessor) = predecessor_fixture(FULLY_LANDED_PREDECESSOR);
    assert_success(&release_from_successor(&repo, &predecessor));
}

fn predecessor_fixture(template: LedgerTemplate) -> (IntegrationRepository, ReleasedPredecessor) {
    let repo = IntegrationRepository::from_recorded_template(template);
    let predecessor = recorded_history::read(repo.root());
    (repo, predecessor)
}

fn release_from_successor(
    repo: &IntegrationRepository,
    predecessor: &ReleasedPredecessor,
) -> Output {
    repo.run(
        &repo.recorded_lane("early-x"),
        &["release", &predecessor.reservation_id, "--json"],
    )
}

#[track_caller]
fn assert_release_from_successor_keeps(
    repo: &IntegrationRepository,
    predecessor: &ReleasedPredecessor,
) {
    let release = release_from_successor(repo, predecessor);
    assert_reservation_open(&release);
    assert_eq!(
        json_output(&release)["payload"]["data"]["pending_paths"],
        serde_json::json!(["shared.txt"])
    );
    let board = repo.board();
    assert_eq!(
        reservation_row(&board, &predecessor.reservation_id)["lifecycle"],
        serde_json::json!({"stage": "outstanding", "protected_tip": &predecessor.protected_tip})
    );
}

#[test]
fn release_names_the_missing_checkpoint_and_keeps_the_reservation_open() {
    let repository = HISTORY_READINESS_MISSING_OBJECT.instantiate();
    let root = repository.path();
    let CheckpointReadinessHistory { predecessor_id, .. } = recorded_history::read(root);
    let checkpoint = read_journal(root)
        .into_iter()
        .find(|event| event["op"] == "checkpoint" && event["reservation_id"] == predecessor_id)
        .expect("the predecessor has a checkpoint");
    let refs = || git_stdout(root, &["for-each-ref", "refs/cargo-berth/"]);
    let before = refs();
    let release = run_berth(root, &["release", &predecessor_id, "--json"]);
    let answer = json_output(&release);
    assert_eq!(
        release.status.code(),
        Some(RESERVATION_UNJUDGED_EXIT_CODE),
        "{answer}"
    );
    assert_eq!(answer["status"], "object_unknown");
    let cause = &answer["payload"]["cause"];
    assert_eq!(cause["kind"], "object_missing");
    assert_eq!(cause["object_id"], checkpoint["protected_tip"]);
    assert_eq!(refs(), before);

    let board = json_output(&run_berth(root, &["board", "--json"]));
    assert_eq!(
        reservation_row(&board, &predecessor_id)["lifecycle"]["stage"],
        "outstanding"
    );
}

#[test]
fn checkpoint_readiness_covers_incorporation_and_missing_objects() {
    for readiness in [
        CheckpointReadiness::NotIntegrated,
        CheckpointReadiness::Incorporated,
        CheckpointReadiness::MissingObject,
    ] {
        assert_checkpoint_transition(readiness);
    }
}

#[test]
fn confirmed_abandonment_of_either_endpoint_cancels_the_edge() {
    let fixture = EdgeReadinessFixture::new();
    for (case_index, case) in [AbandonedEndpoint::Predecessor, AbandonedEndpoint::Successor]
        .into_iter()
        .enumerate()
    {
        assert_abandoned_endpoint(&fixture, case, case_index);
    }
}

#[test]
fn widening_claim_refuses_an_indirect_cycle_without_changing_the_journal() {
    let fixture = cycle_claim_fixture();
    let root = fixture.repository.path();
    let [a, b, c] = &fixture.holders;
    let subject = claim(root, "file:tests/base.rs", FIRST_RUN);
    assert_success(&subject);
    let subject = reservation_id(&subject);
    assert_success(&sequence(root, &subject, b, "subject before B"));
    assert_success(&sequence(root, b, a, "B before A"));
    let before = fs::read(root.join(JOURNAL_PATH)).expect("journal should read");
    let refused = run_berth(
        root,
        &[
            "claim",
            "--reservation",
            &subject,
            "file:src/a.rs",
            "file:src/b.rs",
            "file:src/c.rs",
            "--run",
            FIRST_RUN,
            "--after",
            a,
            "--before",
            b,
            "--before",
            c,
            "--overlap-why",
            "order all three holders",
            "--json",
        ],
    );
    assert_cycle_claim_refused(root, &refused, &before, &[a, &subject, b]);
    drop(fixture.worktrees);
}

#[test]
fn one_claim_checks_its_new_edges_together_before_appending() {
    let fixture = cycle_claim_fixture();
    let root = fixture.repository.path();
    let [a, b, c] = &fixture.holders;
    assert_success(&sequence(root, a, b, "A before B"));
    let before = fs::read(root.join(JOURNAL_PATH)).expect("journal should read");
    let refused = run_berth(
        root,
        &[
            "claim",
            "file:src/a.rs",
            "file:src/b.rs",
            "file:src/c.rs",
            "--run",
            FIRST_RUN,
            "--before",
            a,
            "--after",
            b,
            "--before",
            c,
            "--overlap-why",
            "check this answer as one set",
            "--json",
        ],
    );
    assert_cycle_claim_refused(root, &refused, &before, &[a, b]);
    drop(fixture.worktrees);
}

#[test]
fn claim_time_directions_keep_the_embedded_edge_and_claim_event_id() {
    assert_claim_time_direction("--after", "holder_before_requester");
    assert_claim_time_direction("--before", "requester_before_holder");
}

#[test]
fn deferred_ordering_is_replayable_and_duplicate_or_reverse_resolution_is_rejected() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (holder_id, requester_id) = deferred_pair(repository.path(), &second_root);

    let sequenced = sequence(
        repository.path(),
        &holder_id,
        &requester_id,
        "the holder API must land first",
    );
    let sequenced_json = json_output(&sequenced);
    assert!(
        sequenced.status.success(),
        "sequence failed: {}",
        String::from_utf8_lossy(&sequenced.stdout)
    );
    assert_eq!(sequenced_json["status"], "sequenced");
    assert_eq!(sequenced_json["exit_code"], 0);
    assert_eq!(sequenced_json["payload"]["kind"], "sequence");
    assert_eq!(sequenced_json["payload"]["data"]["status"], "sequenced");
    assert_eq!(
        sequenced_json["payload"]["data"]["edge"]["declaration"],
        "deferred_resolution"
    );
    assert_eq!(
        sequenced_json["payload"]["data"]["edge"]["before"],
        holder_id
    );
    assert_eq!(
        sequenced_json["payload"]["data"]["edge"]["after"],
        requester_id
    );
    assert_eq!(
        sequenced_json["payload"]["data"]["readiness"],
        serde_json::json!({
            "state": "holding",
            "hold": {"reason": "awaiting_predecessor_checkpoint"}
        })
    );
    let resolution = last_journal_event(repository.path());
    assert_eq!(resolution["op"], "resolve_defer");
    assert_eq!(
        resolution["edge_id"],
        sequenced_json["payload"]["data"]["edge"]["edge_id"]
    );
    assert_eq!(
        resolution["event_id"],
        sequenced_json["payload"]["data"]["edge"]["declaration_event_id"]
    );
    assert!(!journal_text(repository.path()).contains("declare_ordering_edge"));

    let duplicate = sequence(repository.path(), &holder_id, &requester_id, "repeat");
    assert_eq!(duplicate.status.code(), Some(2));
    let duplicate_json = json_output(&duplicate);
    assert_eq!(duplicate_json["status"], "duplicate_ordering_edge");
    assert_eq!(duplicate_json["exit_code"], 2);
    assert_eq!(duplicate_json["blocked_by"], serde_json::json!([holder_id]));

    let reverse = sequence(repository.path(), &requester_id, &holder_id, "reverse");
    assert_eq!(reverse.status.code(), Some(2));
    let reverse_json = json_output(&reverse);
    assert_eq!(reverse_json["status"], "ordering_cycle");
    assert_eq!(reverse_json["exit_code"], 2);
    let message = &reverse_json["message"];
    let traversals = [
        format!("{holder_id} -> {requester_id} -> {holder_id}"),
        format!("{requester_id} -> {holder_id} -> {requester_id}"),
    ];
    assert!(
        traversals.iter().any(|cycle| {
            *message
                == format!(
                    "The requested ordering would create cycle {cycle}. No ordering was recorded. Run `cargo-berth board --json` to inspect the reservations and their order."
                )
        }),
        "{message}"
    );
    assert_eq!(reverse_json["blocked_by"], serde_json::json!([holder_id]));
    assert_eq!(resolve_defer_count(repository.path()), 1);
}

#[test]
fn sequence_rejects_each_invalid_identity_and_carries_alerts() {
    let repository = BEFORE_SEQUENCE_REJECTS_EACH_INVALID_IDENTITY_AND_CARRIES_ALERTS.instantiate();
    let SequenceRejectsEachInvalidIdentityAndCarriesAlertsState {
        holder_id,
        requester_id,
        orphan_id,
        third_root,
        mapped_reservation_id,
    } = recorded_history::read(repository.path());
    let session_id = "foreign-sequence-session";
    let rejected = run_berth_with_session(
        repository.path(),
        &[
            "sequence",
            &holder_id,
            &requester_id,
            "--why",
            "the holder must land first",
            "--json",
        ],
        session_id,
    );
    let rejected_json = json_output(&rejected);

    assert_eq!(rejected.status.code(), Some(5));
    assert_coordination_identity_rejection(
        &rejected_json,
        "session_worktree_mismatch",
        &["rerun_from_holding_worktree"],
    );
    assert_eq!(resolve_defer_count(repository.path()), 0);
    let mapping_path = repository.path().join(SESSION_MAPPING_PATH);
    let stale_mapping = fs::read(&mapping_path).expect("session mapping should read");
    fixtures::assert_integrated(&run_berth(
        &third_root,
        &["release", &mapped_reservation_id, "--json"],
    ));
    assert!(
        run_berth(repository.path(), &["board", "--json"])
            .status
            .success()
    );
    let stale_mapping = stale_session_index::without_journal_position(&stale_mapping)
        .expect("index with a journal position");
    fs::write(&mapping_path, stale_mapping).expect("stale session mapping should write");

    let rejected = run_berth_with_session(
        repository.path(),
        &[
            "sequence",
            &holder_id,
            &requester_id,
            "--why",
            "the holder must land first",
            "--json",
        ],
        session_id,
    );
    let rejected_json = json_output(&rejected);
    let diagnostic = rejected_json["message"]
        .as_str()
        .expect("sequence rejection should have a message");

    assert_eq!(rejected.status.code(), Some(5));
    assert_coordination_identity_rejection(
        &rejected_json,
        "stale_session_mapping",
        &["clear_session_mapping"],
    );
    assert!(diagnostic.contains("Harness session mapping"));
    assert!(!diagnostic.contains("coordination-run marker"));
    assert_eq!(resolve_defer_count(repository.path()), 0);
    assert_sequence_stale_marker_rejection(
        repository.path(),
        &holder_id,
        &requester_id,
        &orphan_id,
    );
}

#[test]
fn concurrent_opposite_resolutions_append_exactly_one_edge() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (holder_id, requester_id) = deferred_pair(repository.path(), &second_root);
    let repository_root = repository.path().to_path_buf();
    let first_holder = holder_id.clone();
    let first_requester = requester_id.clone();
    let first = thread::spawn(move || {
        sequence(
            &repository_root,
            &first_holder,
            &first_requester,
            "holder first",
        )
    });
    let repository_root = repository.path().to_path_buf();
    let second = thread::spawn(move || {
        sequence(
            &repository_root,
            &requester_id,
            &holder_id,
            "requester first",
        )
    });
    let first = first.join().expect("first sequence process should finish");
    let second = second
        .join()
        .expect("second sequence process should finish");
    let successes = usize::from(first.status.success()) + usize::from(second.status.success());
    assert_eq!(successes, 1);
    assert_eq!(resolve_defer_count(repository.path()), 1);
}

#[test]
fn reservation_and_ordering_edge_limits_have_distinct_typed_outcomes() {
    let reservation_repository = initialized_repository();
    set_config_limit(reservation_repository.path(), "maximum_reservations", 1);
    let first = claim(reservation_repository.path(), "tree:src", FIRST_RUN);
    assert!(first.status.success());
    // One run, because the limit is what this claim must run into. A second run in this
    // worktree is refused occupancy before any limit is consulted.
    let over_limit = claim(reservation_repository.path(), "tree:tests", FIRST_RUN);
    let over_limit_json = json_output(&over_limit);
    assert_eq!(over_limit.status.code(), Some(1));
    assert_eq!(over_limit_json["status"], "reservation_limit_reached");
    assert_eq!(
        over_limit_json["payload"]["data"]["status"],
        "reservation_limit_reached"
    );

    let edge_repository = initialized_repository();
    let (_edge_second_directory, edge_second_root) = foreign_worktree(&edge_repository, "second");
    let (holder_id, requester_id) = deferred_pair(edge_repository.path(), &edge_second_root);
    set_config_limit(edge_repository.path(), "maximum_ordering_edges", 0);
    let over_limit = sequence(
        edge_repository.path(),
        &holder_id,
        &requester_id,
        "the holder must land first",
    );
    let over_limit_json = json_output(&over_limit);
    assert_eq!(over_limit.status.code(), Some(2));
    assert_eq!(over_limit_json["status"], "ordering_edge_limit_reached");
    assert_eq!(
        over_limit_json["payload"]["data"]["reason"]["kind"],
        "ordering_edge_limit_reached"
    );
    assert_eq!(over_limit_json["blocked_by"], serde_json::json!([]));
    assert_eq!(resolve_defer_count(edge_repository.path()), 0);
}

#[test]
fn claim_after_many_holders_uses_the_live_transitive_edge_budget() {
    let repository = edges_fixtures::MANY_ORDERED_HOLDERS.instantiate();
    let root = repository.path();
    let holders: Vec<String> = recorded_history::read(root);
    set_config_limit(
        root,
        "maximum_ordering_edges",
        edges_fixtures::REDUCED_LIVE_EDGE_COUNT + 1,
    );

    let mut arguments = vec![
        "claim",
        "file:src/lib.rs",
        "--run",
        FIRST_RUN,
        "--overlap-why",
        "the existing holders land before the new claim",
        "--json",
    ];
    for holder in &holders {
        arguments.extend_from_slice(&["--after", holder]);
    }
    let output = run_berth(root, &arguments);
    assert_success(&output);
    let record = last_journal_event(root);
    assert_eq!(record["reservation_id"], reservation_id(&output));
    assert_eq!(record["authorization"]["kind"], "sequence_per_holder");
    let mut stored_holders = record["authorization"]["holders"]
        .as_array()
        .expect("the claim should record its holder edges")
        .iter()
        .map(|edge| edge["blocker"].as_str().expect("the holder ID"))
        .collect::<Vec<_>>();
    stored_holders.sort_unstable();
    let mut expected_holders = holders.iter().map(String::as_str).collect::<Vec<_>>();
    expected_holders.sort_unstable();
    assert_eq!(stored_holders, expected_holders);
}

#[test]
fn sequence_uses_the_same_live_edge_budget_as_claim() {
    let repository = edges_fixtures::MANY_ORDERED_HOLDERS.instantiate();
    let root = repository.path();
    let holders: Vec<String> = recorded_history::read(root);
    set_config_limit(
        root,
        "maximum_ordering_edges",
        edges_fixtures::REDUCED_LIVE_EDGE_COUNT,
    );
    let ordered = sequence(
        root,
        &holders[0],
        holders.last().expect("the last holder"),
        "record a direct order between these holders",
    );
    assert_success(&ordered);
}

#[test]
fn successor_head_and_current_trunk_both_control_readiness() {
    let repository = BEFORE_SUCCESSOR_HEAD_AND_CURRENT_TRUNK_BOTH_CONTROL_READINESS.instantiate();
    let SuccessorHeadAndCurrentTrunkBothControlReadinessState {
        base,
        predecessor_id,
        first_successor_id,
        second_successor_id,
    } = recorded_history::read(repository.path());
    let awaiting_incorporation = sequence(
        repository.path(),
        &predecessor_id,
        &first_successor_id,
        "predecessor first",
    );
    let awaiting_incorporation_json = json_output(&awaiting_incorporation);
    assert!(awaiting_incorporation.status.success());
    assert_eq!(
        awaiting_incorporation_json["payload"]["data"]["readiness"],
        serde_json::json!({
            "state": "holding",
            "hold": {"reason": "awaiting_successor_incorporation"}
        })
    );
    assert_eq!(
        awaiting_incorporation_json["blocked_by"],
        serde_json::json!([predecessor_id])
    );

    git(repository.path(), &["reset", "--hard", &base]);
    let rewritten = sequence(
        repository.path(),
        &predecessor_id,
        &second_successor_id,
        "predecessor first after rewrite",
    );
    assert!(rewritten.status.success());
    assert_eq!(
        json_output(&rewritten)["payload"]["data"]["readiness"],
        serde_json::json!({
            "state": "holding",
            "hold": {
                "reason": "predecessor_not_on_trunk",
                "evidence": "trunk_rewritten"
            }
        })
    );
}

#[test]
fn rewritten_successor_content_is_cached_for_fulfilled_and_holding_edges() {
    for successor_is_equivalent in [true, false] {
        let fixture = rewritten_successor_fixture(successor_is_equivalent);
        retain_protected_tip_release(&fixture);
        assert!(!git_status(
            fixture.repository.path(),
            &[
                "merge-base",
                "--is-ancestor",
                &fixture.protected_tip,
                &fixture.successor_head,
            ],
        ));

        let first = run_berth_with_git_trace(
            fixture.repository.path(),
            &[
                "sequence",
                &fixture.predecessor_id,
                &fixture.successor_id,
                "--why",
                "predecessor content must reach the successor",
                "--json",
            ],
            "",
        );
        assert!(
            first.output.status.success(),
            "{}",
            String::from_utf8_lossy(&first.output.stdout)
        );
        assert_eq!(
            scoped_patch_comparisons_for_target(
                &first,
                &fixture.phase_start_head,
                &fixture.successor_head,
            ),
            1
        );
        let expected_readiness = if successor_is_equivalent {
            serde_json::json!({"state": "fulfilled"})
        } else {
            serde_json::json!({
                "state": "holding",
                "hold": {"reason": "awaiting_successor_incorporation"}
            })
        };
        assert_eq!(
            json_output(&first.output)["payload"]["data"]["readiness"],
            expected_readiness
        );
        assert_eq!(
            journal_operation_count(
                fixture.repository.path(),
                "successor_scoped_patch_equivalence_checked"
            ),
            1
        );
        let stable_journal_records = journal_record_count(fixture.repository.path());

        for _ in 0..2 {
            let replayed =
                run_berth_with_git_trace(fixture.repository.path(), &["board", "--json"], "");
            assert!(replayed.output.status.success());
            assert_eq!(
                scoped_patch_comparisons_for_target(
                    &replayed,
                    &fixture.phase_start_head,
                    &fixture.successor_head,
                ),
                0
            );
        }
        assert_eq!(
            journal_record_count(fixture.repository.path()),
            stable_journal_records
        );
    }
}

#[test]
fn old_successor_position_refusal_retries_once() {
    let repository =
        edges_templates::legacy_negative_template(SuccessorGap::Protected).instantiate();
    let root = repository.path();
    let state = edges_templates::legacy_negative_state(root);
    append_edge_fixture_event(
        root,
        serde_json::json!({
            "op": "successor_scoped_patch_equivalence_checked",
            "predecessor_reservation_id": state.predecessor_id,
            "subject": 1,
            "successor_head": state.successor_head,
            "verdict": "different",
            "evaluator_version": "historical_candidate",
        }),
    );
    let first = run_berth_with_git_trace(
        root,
        &[
            "sequence",
            &state.predecessor_id,
            &state.successor_id,
            "--why",
            "check the protected gap",
            "--json",
        ],
        "",
    );
    assert!(
        first.output.status.success(),
        "{}",
        json_output(&first.output)
    );
    assert_eq!(successor_cherry_queries(&first, &state.successor_head), 1);
    let verdicts = successor_verdicts(root);
    assert_eq!(verdicts.len(), 3);
    assert_eq!(verdicts[2]["verdict"], "different");
    assert_eq!(verdicts[2]["position_rules"], "shared_history");
    let restarted = run_traced_board(root);
    assert_eq!(
        successor_cherry_queries(&restarted, &state.successor_head),
        0
    );
    assert_eq!(successor_verdicts(root), verdicts);
}

#[test]
fn legacy_negative_unrelated_gap_retries_once_under_scoped_contiguity() {
    assert_legacy_negative_retries_once(SuccessorGap::Unrelated);
}

#[test]
fn legacy_negative_protected_gap_retries_once_under_scoped_contiguity() {
    assert_legacy_negative_retries_once(SuccessorGap::Protected);
}

/// A successor that merged the trunk commit its predecessor's proof names has the predecessor's
/// work, whatever its own copy of those files says now.
///
/// The protected tip alone could not see that: an amending push rewrites the tip away while the
/// commit the work landed as stays in trunk forever, so every pass fell through to a content
/// comparison that answered `different` as soon as the successor developed those paths further --
/// a hold that repeated on every reconciliation with nothing able to clear it. Measured in
/// `~/rust/hana` on 2026-09-17: seven `successor_scoped_patch_equivalence_checked` verdicts of
/// `different` across five hours, against a successor branch that was fully merged with main.
#[test]
fn a_successor_that_merged_trunk_incorporates_its_predecessor_without_a_comparison() {
    let fixture = rewritten_successor_fixture(false);
    let root = fixture.repository.path();
    retain_protected_tip_release(&fixture);
    let successor_root = fs::canonicalize(fixture.worktrees.path().join("successor"))
        .expect("successor worktree should canonicalize");

    let holding = sequence(
        root,
        &fixture.predecessor_id,
        &fixture.successor_id,
        "the predecessor's work must reach the successor",
    );
    assert!(holding.status.success(), "{}", json_output(&holding));
    assert_eq!(
        json_output(&holding)["payload"]["data"]["readiness"],
        serde_json::json!({
            "state": "holding",
            "hold": {"reason": "awaiting_successor_incorporation"}
        }),
        "the successor has neither the protected tip nor the trunk commit yet"
    );
    let verdicts_before = successor_verdicts(root);

    // The successor merges trunk -- which carries the predecessor's work under a commit the
    // protected tip never reaches -- and then keeps developing the same file, so content alone
    // answers `different` from here on.
    let integrated_trunk = git_stdout(root, &["rev-parse", "HEAD"]);
    git(
        &successor_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "--no-ff",
            "--no-edit",
            "--quiet",
            &integrated_trunk,
        ],
    );
    fs::write(
        successor_root.join("src/lib.rs"),
        "pub fn successor_moved_on() {}\n",
    )
    .expect("successor source should write");
    git(&successor_root, &["add", "src/lib.rs"]);
    git(
        &successor_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "successor work after the merge",
        ],
    );
    let merged_successor_head = git_stdout(&successor_root, &["rev-parse", "HEAD"]);

    let fulfilled_board = run_traced_board(root);
    let fulfilled = json_output(&fulfilled_board.output);
    let data = &fulfilled["payload"]["data"];
    assert_eq!(
        data["waiting"]["entries"],
        serde_json::json!([]),
        "a successor holding the trunk commit the proof names has the work: {data:#}"
    );
    assert_eq!(
        data["settled_ordering_constraints"]["entries"][0]["settlement"],
        "fulfilled_successor_contains_predecessor"
    );
    assert_eq!(
        successor_verdicts(root),
        verdicts_before,
        "ancestry settled it, so no scoped comparison may be run or recorded"
    );
    assert_eq!(
        successor_cherry_queries(&fulfilled_board, &merged_successor_head),
        0,
        "the batched ancestry answer already settled this head"
    );
}

#[test]
fn witness_survives_pruning_and_controls_successors() {
    let fixture = rewritten_successor_fixture(true);
    let root = fixture.repository.path();
    append_edge_fixture_event(
        root,
        serde_json::json!({
            "op": "successor_scoped_patch_equivalence_checked",
            "predecessor_reservation_id": fixture.predecessor_id,
            "subject": 1, "successor_head": fixture.successor_head,
            "verdict": "different",
        }),
    );

    let witness = prepare_pruned_witness(&fixture);

    let revalidated = run_berth_with_git_trace(root, &["board", "--json"], "");
    assert_witness_evidence(
        &revalidated,
        &fixture,
        "integrated",
        LostEvidenceAlert::Absent,
    );
    assert_explicit_witness_evidence(root, &fixture.predecessor_id, "integrated", &witness);

    git(
        root,
        &[
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "advance beyond witness",
        ],
    );
    let evaluated_trunk = git_stdout(root, &["rev-parse", "HEAD"]);
    assert_ne!(evaluated_trunk, witness);
    let advanced = run_berth_with_git_trace(root, &["board", "--json"], "");
    assert_witness_evidence(&advanced, &fixture, "integrated", LostEvidenceAlert::Absent);
    let advanced_board = json_output(&advanced.output);
    let predecessor = witness_reservation_snapshot(&advanced_board, &fixture.predecessor_id);
    assert_eq!(
        predecessor["lifecycle"]["disposition"],
        serde_json::json!({"kind": "rewritten_integration", "evidence": witness})
    );
    assert_eq!(
        predecessor["integration_evidence"]["status"],
        serde_json::json!({
            "status": "integrated",
            "trunk_oid": evaluated_trunk,
            "proof": "rewritten_witness_ancestor",
            "witness": {"kind": "historical", "commit": witness},
        })
    );
    assert_explicit_witness_evidence(root, &fixture.predecessor_id, "integrated", &witness);

    let holding = run_berth_with_git_trace(root, &["board", "--json"], "");
    assert!(holding.output.status.success());
    assert_eq!(scoped_patch_comparison_count(&holding), 0);
    assert_eq!(
        successor_cherry_queries(&holding, &fixture.successor_head),
        0
    );
    assert_eq!(successor_verdicts(root).len(), 1);
    assert_successor_round_robin_progress(&holding.output, 1, 0);

    let successor_root = fixture.worktrees.path().join("successor");
    git(&successor_root, &["reset", "--hard", &witness]);
    // Uncommitted work keeps the successor's run from ending now that its head is on trunk.
    dirty_source(&successor_root, "tests/successor_pending.rs");
    let fulfilled = run_berth_with_git_trace(root, &["board", "--json"], "");
    assert_witness_evidence(
        &fulfilled,
        &fixture,
        "integrated",
        LostEvidenceAlert::Absent,
    );
    assert_successor_round_robin_progress(&fulfilled.output, 1, 1);

    assert_witness_loss_is_reported_then_recovered(&fixture, root, &witness);
    assert!(!git_status(
        root,
        &["cat-file", "-e", &fixture.protected_tip]
    ));
    assert_eq!(journal_operation_count(root, "release"), 1);
}

#[test]
fn unavailable_successor_comparison_is_retried_instead_of_cached() {
    let fixture = rewritten_successor_fixture(false);
    retain_protected_tip_release(&fixture);
    let unavailable = run_berth_with_git_trace(
        fixture.repository.path(),
        &[
            "sequence",
            &fixture.predecessor_id,
            &fixture.successor_id,
            "--why",
            "transient successor evidence remains pending",
            "--json",
        ],
        &fixture.successor_head,
    );
    assert!(
        unavailable.output.status.success(),
        "{}",
        String::from_utf8_lossy(&unavailable.output.stdout)
    );
    assert_eq!(
        journal_operation_count(
            fixture.repository.path(),
            "successor_scoped_patch_comparison_attempted"
        ),
        1,
        "unavailable successor argv: {:?}",
        git_trace(&unavailable),
    );
    assert_eq!(
        journal_operation_count(
            fixture.repository.path(),
            "successor_scoped_patch_equivalence_checked"
        ),
        0
    );

    let retried = run_berth_with_git_trace(fixture.repository.path(), &["board", "--json"], "");
    assert!(retried.output.status.success());
    assert_eq!(
        scoped_patch_comparisons_for_target(
            &retried,
            &fixture.phase_start_head,
            &fixture.successor_head,
        ),
        1
    );
    assert_eq!(
        journal_operation_count(
            fixture.repository.path(),
            "successor_scoped_patch_equivalence_checked"
        ),
        1
    );
}

#[test]
fn successor_board_has_fixed_cold_cost() {
    let one = successor_scale_fixture(successor_templates::ONE_SUCCESSOR);
    let one_cold = run_berth_with_git_trace(one.repository.path(), &["board", "--json"], "*");
    assert!(one_cold.output.status.success());
    let one_argv = git_trace(&one_cold);

    let two = successor_scale_fixture(successor_templates::TWO_SUCCESSORS);
    let two_cold = run_berth_with_git_trace(two.repository.path(), &["board", "--json"], "*");
    assert!(two_cold.output.status.success());
    let two_argv = git_trace(&two_cold);
    assert_ne!(one_argv, [] as [String; 0]);
    assert_merge_observation_budget(&one_argv, 2);
    assert_merge_observation_budget(&two_argv, 3);
    assert_eq!(
        canonical_git_command_sequence(&two_argv).len(),
        canonical_git_command_sequence(&one_argv).len(),
        "one successor argv: {one_argv:?}; two successor argv: {two_argv:?}"
    );
    assert_eq!(
        canonical_git_command_sequence(&two_argv),
        canonical_git_command_sequence(&one_argv)
    );
}

#[test]
fn successor_round_robin_covers_every_head() {
    let four = successor_scale_fixture(successor_templates::FOUR_SUCCESSORS);
    let mut latest_unavailable =
        run_berth_with_git_trace(four.repository.path(), &["board", "--json"], "*");
    assert!(latest_unavailable.output.status.success());
    for _ in 1..four.successor_heads.len() {
        latest_unavailable =
            run_berth_with_git_trace(four.repository.path(), &["board", "--json"], "*");
        assert!(latest_unavailable.output.status.success());
    }
    let attempted_heads = journal_operation_field_values(
        four.repository.path(),
        "successor_scoped_patch_comparison_attempted",
        "successor_head",
    );
    assert_eq!(attempted_heads.len(), four.successor_heads.len());
    for successor_head in &four.successor_heads {
        assert!(attempted_heads.contains(successor_head));
    }
    let unavailable_board =
        String::from_utf8(latest_unavailable.output.stdout).expect("board output should be UTF-8");
    assert!(unavailable_board.contains("successor_must_incorporate_predecessor"));
    assert!(!unavailable_board.contains("\"state\":\"fulfilled\""));

    let available_comparison_count = four.successor_heads.len() / 2;
    let mut partially_checked =
        run_berth_with_git_trace(four.repository.path(), &["board", "--json"], "");
    assert!(partially_checked.output.status.success());
    for _ in 1..available_comparison_count {
        partially_checked =
            run_berth_with_git_trace(four.repository.path(), &["board", "--json"], "");
        assert!(partially_checked.output.status.success());
    }
    assert_successor_round_robin_progress(
        &partially_checked.output,
        four.successor_heads.len(),
        available_comparison_count,
    );

    for _ in available_comparison_count..four.successor_heads.len() {
        let remaining = run_berth_with_git_trace(four.repository.path(), &["board", "--json"], "");
        assert!(remaining.output.status.success());
    }
    let checked_heads = journal_operation_field_values(
        four.repository.path(),
        "successor_scoped_patch_equivalence_checked",
        "successor_head",
    );
    assert_eq!(checked_heads.len(), four.successor_heads.len());
    for successor_head in &four.successor_heads {
        assert!(checked_heads.contains(successor_head));
    }
    let stable_journal_records = journal_record_count(four.repository.path());
    for _ in 0..2 {
        let cached = run_berth_with_git_trace(four.repository.path(), &["board", "--json"], "");
        assert!(cached.output.status.success());
        assert_eq!(
            scoped_patch_comparison_count(&cached),
            0,
            "every unchanged successor head should read from its durable cache"
        );
    }
    assert_eq!(
        journal_record_count(four.repository.path()),
        stable_journal_records
    );
}

#[test]
fn predecessor_graph_has_fixed_cold_cost() {
    let one = predecessor_scale_fixture(edges_templates::ONE_PREDECESSOR);
    let one_cold = run_berth_with_git_trace(one.repository.path(), &["board", "--json"], "*");
    assert!(one_cold.output.status.success());
    let one_argv = git_trace(&one_cold);

    let two = predecessor_scale_fixture(edges_templates::TWO_PREDECESSORS);
    let two_cold = run_berth_with_git_trace(two.repository.path(), &["board", "--json"], "*");
    assert!(two_cold.output.status.success());
    let two_argv = git_trace(&two_cold);
    assert_ne!(one_argv, [] as [String; 0]);
    assert_merge_observation_budget(&one_argv, 2);
    assert_merge_observation_budget(&two_argv, 3);
    assert_eq!(
        canonical_git_command_sequence(&two_argv).len(),
        canonical_git_command_sequence(&one_argv).len(),
        "one predecessor argv: {one_argv:?}; two predecessor argv: {two_argv:?}"
    );
    assert_eq!(
        canonical_git_command_sequence(&two_argv),
        canonical_git_command_sequence(&one_argv)
    );
}

#[test]
fn released_predecessor_ref_retires_only_after_every_successor_is_terminal() {
    let repository = BEFORE_RELEASED_PREDECESSOR_REF_RETIRES_ONLY_AFTER_EVERY_SUCCESSOR_IS_TERMINAL
        .instantiate();
    let ReleasedPredecessorRefRetiresOnlyAfterEverySuccessorIsTerminalState {
        predecessor_id,
        successor_id,
    } = recorded_history::read(repository.path());
    let predecessor_ref = reservation_ref(&predecessor_id);
    assert!(reference_exists(repository.path(), &predecessor_ref));

    let repair_subject = claim(repository.path(), "tree:tests", THIRD_RUN);
    let repair_subject_id = reservation_id(&repair_subject);
    dirty_source(repository.path(), "tests/repair.rs");
    assert_reservation_open(&run_berth(
        repository.path(),
        &["release", &repair_subject_id, "--json"],
    ));
    let repair_ref = reservation_ref(&repair_subject_id);
    git(repository.path(), &["update-ref", "-d", &repair_ref]);
    assert!(!reference_exists(repository.path(), &repair_ref));

    let terminal = run_berth(
        repository.path(),
        &[
            "resolve",
            &successor_id,
            "--abandon",
            "--why",
            "the successor work is deliberately discarded",
            "--json",
        ],
    );
    assert!(terminal.status.success());
    assert!(!reference_exists(repository.path(), &predecessor_ref));

    let reconciliation = run_berth(repository.path(), &["renew", &predecessor_id, "--json"]);
    assert_eq!(reconciliation.status.code(), Some(5));
    assert!(!reference_exists(repository.path(), &predecessor_ref));
    assert!(reference_exists(repository.path(), &repair_ref));
    let further_reconciliation =
        run_berth(repository.path(), &["renew", &predecessor_id, "--json"]);
    assert_eq!(further_reconciliation.status.code(), Some(5));
    assert!(!reference_exists(repository.path(), &predecessor_ref));
}

#[test]
fn orphaned_middle_predecessor_recovers_without_losing_its_outgoing_edge() {
    let repository = edges_fixtures::ORPHANED_MIDDLE_START.instantiate();
    let edges_fixtures::OrphanedMiddleStart {
        first_id,
        middle_id,
        ordinary_readiness,
    } = recorded_history::read(repository.path());
    let worktrees = repository.path().join(".git/fixture-worktrees");
    let middle_root = worktrees.join("middle");
    let orphaned_root = worktrees.join("while-orphaned");
    let recovered_root = worktrees.join("after-recovery");
    fs::remove_dir_all(&middle_root).expect("middle worktree should be removable");
    git(repository.path(), &["worktree", "prune", "--expire", "now"]);

    let orphaned = defer_claim(
        &orphaned_root,
        "file:right/orphaned.rs",
        FOURTH_RUN,
        &middle_id,
    );
    let orphaned_id = reservation_id(&orphaned);
    let orphaned_edge = sequence(
        repository.path(),
        &middle_id,
        &orphaned_id,
        "middle before the orphan-time successor",
    );
    assert!(orphaned_edge.status.success());
    assert_eq!(
        json_output(&orphaned_edge)["payload"]["data"]["readiness"],
        ordinary_readiness
    );

    let replacement_root = worktrees.join("replacement-middle");
    git(
        &replacement_root,
        &["merge", "--quiet", "--ff-only", "middle"],
    );
    let recovered = run_berth(
        &replacement_root,
        &["resolve", &middle_id, "--recovered", "--json"],
    );
    assert!(recovered.status.success());
    let duplicate = sequence(
        repository.path(),
        &middle_id,
        &orphaned_id,
        "verify the retained outgoing edge",
    );
    assert_eq!(duplicate.status.code(), Some(2));
    assert_eq!(json_output(&duplicate)["status"], "duplicate_ordering_edge");

    let after_recovery = defer_claim(
        &recovered_root,
        "file:right/recovered.rs",
        FIFTH_RUN,
        &middle_id,
    );
    let after_recovery_id = reservation_id(&after_recovery);
    let recovered_edge = sequence(
        repository.path(),
        &middle_id,
        &after_recovery_id,
        "middle before the recovered successor",
    );
    assert!(recovered_edge.status.success());
    assert_eq!(
        json_output(&recovered_edge)["payload"]["data"]["readiness"],
        ordinary_readiness
    );
    let journal = journal_text(repository.path());
    assert!(!journal.contains(&format!(
        "\"before\":\"{first_id}\",\"after\":\"{orphaned_id}\""
    )));
}

#[test]
fn predecessor_liveness_observations_have_live_edge_readiness_parity() {
    let fixture = EdgeReadinessFixture::new();
    let (predecessor_root, successor_root) = fixture.start_case(0);
    dirty_source(&predecessor_root, "src/lib.rs");
    let predecessor_id = reservation_id(&claim(&predecessor_root, "tree:src", FIRST_RUN));
    let successor_id = reservation_id(&defer_claim(
        &successor_root,
        "file:src/lib.rs",
        SECOND_RUN,
        &predecessor_id,
    ));
    let identity_path =
        fixtures::checkout_files(&linked_worktree_administrative_directory(&predecessor_root))
            .expect("find the predecessor entry")
            .identity;
    let baseline_journal =
        fs::read(fixture.repository.path().join(JOURNAL_PATH)).expect("pair journal should read");
    let identity = fs::read(&identity_path).expect("worktree identity should read");
    let live = readiness_for_predecessor_liveness(
        &fixture,
        &predecessor_root,
        &predecessor_id,
        &successor_id,
        ObservedPredecessorLiveness::Live,
    );
    for worktree_liveness in [
        ObservedPredecessorLiveness::Unavailable,
        ObservedPredecessorLiveness::Unknown,
        ObservedPredecessorLiveness::OrphanCandidate,
    ] {
        fs::write(
            fixture.repository.path().join(JOURNAL_PATH),
            &baseline_journal,
        )
        .expect("pair journal should restore before each liveness observation");
        fs::remove_file(
            fixture
                .repository
                .path()
                .join(".git/cargo-berth/reservations.json"),
        )
        .expect("sequence projection should remove");
        assert_eq!(
            readiness_for_predecessor_liveness(
                &fixture,
                &predecessor_root,
                &predecessor_id,
                &successor_id,
                worktree_liveness
            ),
            live
        );
        match worktree_liveness {
            ObservedPredecessorLiveness::Unavailable => git(
                fixture.repository.path(),
                &[
                    "worktree",
                    "unlock",
                    predecessor_root
                        .to_str()
                        .expect("worktree path should be UTF-8"),
                ],
            ),
            ObservedPredecessorLiveness::Unknown => {
                fs::write(&identity_path, &identity).expect("worktree identity should restore");
            },
            ObservedPredecessorLiveness::Live | ObservedPredecessorLiveness::OrphanCandidate => {},
        }
    }
}

#[test]
fn same_target_edge_refuses_integration_before_the_predecessor() {
    let repo = IntegrationRepository::from_recorded_template(
        edges_fixtures::HISTORY_SAME_TARGET_EDGE_REFUSES_INTEGRATION_BEFORE_THE_PREDECESSOR,
    );
    let edges_fixtures::SameTargetEdgeRefusesIntegrationBeforeThePredecessorHistory {
        successor,
        predecessor_id,
        successor_id,
    } = recorded_history::read(repo.root());
    let denied = repo.run(&successor, &["integrate", &successor_id, "--json"]);
    let denied_json = json(&denied);
    assert_eq!(
        denied_json["status"], "blocked_by_ordering",
        "{denied_json}"
    );
    assert!(
        denied_json["message"]
            .as_str()
            .expect("denial message")
            .contains(&format!(
                "integrate reservation {predecessor_id} into integration"
            ))
    );

    repo.git(repo.root(), &["worktree", "remove", "same-target-a"]);
    let removed = repo.run(&successor, &["integrate", &successor_id, "--json"]);
    assert_eq!(removed.status.code(), denied.status.code());
    assert!(
        json(&removed)["payload"]["alerts"]
            .as_array()
            .expect("read alerts")
            .iter()
            .all(|alert| alert["kind"] != "holder_without_checkout")
    );
    let replacement = repo.recorded_lane("same-target-a");
    repo.git_without_hooks(
        repo.root(),
        &[
            "worktree",
            "add",
            replacement.to_str().expect("read the path"),
            "same-target-a",
        ],
    );
    let refused = repo.run(&successor, &["integrate", &successor_id]);
    assert_eq!(refused.status.code(), denied.status.code());
    let text = String::from_utf8_lossy(&refused.stdout);
    assert!(
        text.contains(&format!("cargo-berth resolve {predecessor_id} --recovered")),
        "{text}"
    );
}

#[test]
fn same_target_edge_requires_incorporation_after_the_predecessor_lands() {
    let repo = IntegrationRepository::from_recorded_template(
        edges_fixtures::HISTORY_SAME_TARGET_EDGE_REQUIRES_INCORPORATION_AFTER_THE_PREDECESSOR_LANDS,
    );
    let edges_fixtures::SameTargetEdgeRequiresIncorporationAfterThePredecessorLandsHistory {
        successor_id,
        ..
    } = recorded_history::read(repo.root());
    repo.merge_by_commit("same-target-a");
    let board = repo.board();
    assert_eq!(
        waiting_action_for(&board, &successor_id),
        "successor_must_incorporate_predecessor"
    );
    let row = board["payload"]["data"]["waiting"]["entries"]
        .as_array()
        .expect("waiting entries")
        .iter()
        .find(|row| row["successor"] == successor_id)
        .expect("successor waiting row");
    assert!(
        row["action"]["instruction"]
            .as_str()
            .expect("instruction")
            .contains("current integration")
    );
    assert_ne!(
        repo.git_stdout(repo.root(), &["rev-parse", "main"]),
        repo.git_stdout(repo.root(), &["rev-parse", "integration"])
    );
}

#[test]
fn same_target_edge_settles_after_successor_incorporation() {
    let repo = IntegrationRepository::from_recorded_template(
        edges_fixtures::HISTORY_SAME_TARGET_EDGE_SETTLES_AFTER_SUCCESSOR_INCORPORATION,
    );
    let edges_fixtures::SameTargetEdgeSettlesAfterSuccessorIncorporationHistory {
        successor,
        successor_id,
        ..
    } = recorded_history::read(repo.root());
    repo.git(&successor, &["merge", "--no-edit", "integration"]);
    let board = repo.board();
    assert!(settled_edge_for(&board, &successor_id), "{board}");
}
