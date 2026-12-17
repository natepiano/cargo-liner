//! Named values owned by flat top-level modules.

// gate timings
pub(crate) const GATE_TIMINGS_ENVIRONMENT: &str = "CARGO_BERTH_GATE_TIMINGS";

// `OVERLAP_WHY_ARGUMENT`, `OVERLAP_WHY_ARGUMENT_ID` and `OVERLAP_WHY_VALUE_NAME` name claim-overlap
// arguments.
pub(crate) const OVERLAP_WHY_ARGUMENT: &str = "overlap-why";
pub(crate) const OVERLAP_WHY_ARGUMENT_ID: &str = "overlap_why";
pub(crate) const OVERLAP_WHY_VALUE_NAME: &str = "REASON";

// orphan retirement
/// The explanation `OrphanRetirementReason::derived` records when reconciliation, rather than the
/// user, ends an orphaned reservation. It names the two facts that authorized it, because the
/// journal entry is the only account a later reader gets.
pub(crate) const DERIVED_ORPHAN_RETIREMENT_REASON: &str = "berth retired this orphan: \
     git no longer registers the holder worktree, and the last completed merge-extent \
     observation proved the branch level with its integration target and nothing uncommitted, so the \
     reservation protected nothing and no later observation could change that";

/// Summary shared by all renderers of deferred retention maintenance.
pub(crate) const RETENTION_MAINTENANCE_DEFERRED_SUMMARY: &str =
    "Retention-ref maintenance deferred.";
