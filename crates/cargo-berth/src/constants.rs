//! Named values owned by flat top-level modules.

use std::time::Duration;

// concurrent holder reads
/// The largest number of holder worktrees that one pass reads at the same time.
///
/// Each read holds the decoded Git index of its worktree, so the memory of a pass grows with this
/// number and not with the number of holders.
pub(crate) const CONCURRENT_HOLDER_OBSERVATIONS: usize = 8;

// earlier claims and incidents
pub(crate) const EARLIER_CLAIMS_NOT_READ_DETAIL: &str =
    "Repeat the edit or the cargo-berth command.";
/// The summary while the session index does not hold the claims from before an update.
pub(crate) const EARLIER_CLAIMS_NOT_READ_SUMMARY: &str = "cargo-berth made no decision, because it does not have the earlier claims of this repository yet.";
/// The largest number of earlier open incidents that one Bash answer states with a line each.
pub(crate) const MAXIMUM_EARLIER_INCIDENTS: usize = 5;

// gate timings
pub(crate) const GATE_TIMINGS_ENVIRONMENT: &str = "CARGO_BERTH_GATE_TIMINGS";

// holder reads
/// The summary of a refusal because of a holder worktree that the reads did not settle.
pub(crate) const HOLDER_UNREAD_SUMMARY: &str =
    "cargo-berth could not read a worktree with a reservation and did not permit this change.";
/// The number of files that one refusal of an unread holder names.
pub(crate) const NAMED_UNREAD_HOLDER_FILES: usize = 3;

// immediate stop
/// The summary of `post_tool_use_feedback` for each stop, of the block for collisions and an
/// ambiguous attribution in `drift_non_incursion_presentation`, and of the board block for
/// outstanding incursions.
pub(crate) const IMMEDIATE_STOP_SUMMARY: &str =
    "cargo-berth detected drift that requires an immediate stop.";

// kept work
/// The first step of each message that asks for a rewrite of commits that can have no kept ref.
pub(crate) const KEEP_HEAD_STEP: &str =
    "First run `git branch <name> HEAD`, because a rewrite can remove the last ref of a commit.";
/// The `--why` value of each `release --keep-work` command that a refusal proposes.
pub(crate) const KEEP_WORK_REASON: &str = "Keep the saved work";
/// File in the ledger directory with the judgments and the messages of the kept commits.
pub(crate) const KEPT_WORK_RECORD_FILE_NAME: &str = "kept-work.json";
/// Summary of each message about kept commits.
pub(crate) const KEPT_WORK_SUMMARY: &str =
    "cargo-berth keeps commits that have no proof on the target.";
/// Most kept commits that one full pass judges, and also most proofs that it gives. Each commit of
/// a range needs its own proof. The next pass continues after the proved commits.
pub(crate) const MAXIMUM_KEPT_WORK_PROOFS: usize = 8;

// orphan retirement
/// The explanation `OrphanRetirementReason::derived` records when reconciliation, rather than the
/// user, ends an orphaned reservation. It names the two facts that authorized it, because the
/// journal entry is the only account a later reader gets.
pub(crate) const DERIVED_ORPHAN_RETIREMENT_REASON: &str = "berth retired this orphan: \
     git no longer registers the holder worktree, and the last completed merge-extent \
     observation proved the branch level with its integration target and nothing uncommitted, so the \
     reservation protected nothing and no later observation could change that";

/// Summary of a maintenance notice that names a reservation kept open by a refused commit ref.
pub(crate) const COMMIT_REF_REFUSED_SUMMARY: &str = "Git refused the ref of a reservation commit.";
/// Summary of each other notice about deferred retention maintenance.
pub(crate) const RETENTION_MAINTENANCE_DEFERRED_SUMMARY: &str =
    "Retention-ref maintenance deferred.";

// overlap arguments
pub(crate) const OVERLAP_WHY_ARGUMENT: &str = "overlap-why";
pub(crate) const OVERLAP_WHY_ARGUMENT_ID: &str = "overlap_why";
pub(crate) const OVERLAP_WHY_VALUE_NAME: &str = "REASON";

// refusal recovery
pub(crate) const LIST_RESERVATIONS: &str = "Run `cargo-berth board --json` to list reservations.";
pub(crate) const REVIEW_JOURNAL: &str = "Review the journal. If the retained order is invalid and you can discard it, run `cargo-berth init --reinitialize-after-review --json`.";
pub(crate) const REVIEW_ORDER: &str =
    "Run `cargo-berth board --json` to inspect the reservations and their order.";

// release passes
/// Test-only signal for each completed release pass.
#[cfg(debug_assertions)]
pub(crate) const RELEASE_PASSES_ENVIRONMENT: &str = "CARGO_BERTH_TEST_RELEASE_PASSES";

// remote reads
/// With the value `1`, a command judges merges only by the local copy of the remote branch.
pub(crate) const NO_REMOTE_READ_ENVIRONMENT: &str = "CARGO_BERTH_NO_REMOTE_READ";

// saved work
/// The edit hook uses this summary for each saved work warning.
pub(crate) const SAVED_WORK_SYSTEM_MESSAGE: &str =
    "cargo-berth found a possible conflict with saved work.";

// session and worktree mismatch
/// The number of characters in a commit ID in a mismatch warning.
pub(crate) const COMMIT_ID_CHARACTERS: usize = 12;
/// The most commits that one warning names.
pub(crate) const MAXIMUM_NAMED_COMMITS: usize = 3;
/// One warning shares this limit across all local claims.
pub(crate) const MAXIMUM_NAMED_COVERED_FILES: usize = 5;
/// The most changed files that one warning names without a claim.
pub(crate) const MAXIMUM_NAMED_UNCLAIMED_FILES: usize = 20;

// slow calls
pub(crate) const MAX_COUNTER_UPDATES: u64 = 64;
pub(crate) const MAX_TIMER_INTERVALS: u64 = 16;
pub(crate) const MAXIMUM_SLOW_CALL_BYTES: u64 = 8 * 1_048_576;
pub(crate) const RETAINED_SLOW_CALL_BYTES: u64 = MAXIMUM_SLOW_CALL_BYTES / 2;
pub(crate) const SLOW_CALL_FILE_NAME: &str = "slow-calls.jsonl";
pub(crate) const SLOW_CALL_LIMIT: Duration = Duration::from_secs(1);
pub(crate) const SLOW_CALL_LIMIT_ENVIRONMENT: &str = "CARGO_BERTH_SLOW_CALL_MS";
pub(crate) const SLOW_LOG_LIMIT: Duration = Duration::from_millis(500);
pub(crate) const SLOW_LOG_LIMIT_ENVIRONMENT: &str = "CARGO_BERTH_SLOW_LOG_MS";
