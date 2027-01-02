//! Shared liveness, evidence, retention-ref, and marker reconciliation.

use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io::Write;
use std::iter;
use std::mem::take;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::thread;

use crate::alert;
use crate::alert::Alert;
use crate::alert::AlertHolder;
use crate::alert::AlertRouting;
use crate::alert::CoverCause;
use crate::alert::CoverFailure;
use crate::alert::OrphanIntegrationEvidence;
use crate::config::BerthConfig;
use crate::config::ConfigError;
use crate::config::Enrollment;
use crate::constants::CONCURRENT_HOLDER_OBSERVATIONS;
use crate::drift;
use crate::edge::CrossTargetPredecessorEvidence;
use crate::edge::CrossTargetPredecessorReachability;
use crate::edge::EdgeReplayError;
use crate::edge::IntegrationConstraintProjection;
use crate::edge::JudgedTargetTip;
use crate::edge::OrderingGraph;
use crate::edge::PredecessorSuccessorIncorporation;
use crate::edge::ProposedLanding;
use crate::edge::ReadinessError;
use crate::edge::RepositoryReservationEvidence;
use crate::edge::RepositoryReservationSnapshot;
use crate::edge::RepositorySnapshot;
use crate::edge::SuccessorIncorporationEvidence;
use crate::edge::SuccessorLanding;
use crate::edge::TargetObservation;
use crate::gate;
use crate::gate::ProposedTargetMove;
use crate::gate::RewriteCreatedCommits;
use crate::gate::permit;
use crate::gate::permit::CompletedRewriteSubject;
use crate::gate::permit::PendingBranchRewriteMarker;
use crate::gate::permit::PendingBypassMarkerImport;
use crate::gate::permit::RecoveredPendingBypassMarker;
use crate::gate::rewrite_map;
use crate::gate::rewrite_map::MappedPhaseInterval;
use crate::gate::rewrite_map::PhaseRewriteMapping;
use crate::gate::rewrite_map::RewriteMapPair;
use crate::gate::rewrite_map::RewrittenCommit;
use crate::gate_timing::GateStep;
use crate::git;
use crate::git::CandidateHeadReachability;
use crate::git::CheckpointEvidenceStep;
use crate::git::CheckpointRefusal;
use crate::git::CommitCandidateReachability;
use crate::git::CommitTargetReachability;
use crate::git::CommitTargetReachabilityObservation;
use crate::git::EnrollmentMerges;
use crate::git::FailedGitRead;
use crate::git::GitError;
use crate::git::HeldCommits;
use crate::git::HistoricalIntegrationCandidateDiscovery;
use crate::git::IntegrationProofRef;
use crate::git::MergePurpose;
use crate::git::OperationObjectReader;
use crate::git::PhaseStartTargetFirstParentHistories;
use crate::git::PreparedRetentionRefTransaction;
use crate::git::ProtectedTipSuccessorHeadClassification;
use crate::git::ProtectedTipSuccessorHeads;
use crate::git::Reachability;
use crate::git::ReferenceLookup;
use crate::git::ReservationRetentionRefRepair;
use crate::git::ResolvedBatchCommitCandidates;
use crate::git::RetentionMaintenance;
use crate::git::RewriteJudgmentHistory;
use crate::git::RewritePhaseRange;
use crate::git::ScopedPatchComparison;
use crate::git::ScopedPatchTargetHistory;
use crate::git::WorktreeOperation;
use crate::holder_times;
use crate::holder_times::ReaderTime;
use crate::ids::CoordinationRunId;
use crate::ids::GitObjectId;
use crate::ids::JournalByteOffset;
use crate::ids::ProjectionGeneration;
use crate::ids::RecordedAt;
use crate::ids::RepoInstanceId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WireOrderedReservationIds;
use crate::ids::WorktreeId;
use crate::kept_work;
use crate::ledger;
use crate::ledger::BypassOccurrenceTime;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::CheckoutEntry;
use crate::ledger::CheckoutRepairs;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::ClaimSource;
use crate::ledger::ClaimTarget;
use crate::ledger::CommittedActionValidation;
use crate::ledger::CoordinationEvents;
use crate::ledger::CoverClaimActor;
use crate::ledger::ExistingCoordinationRun;
use crate::ledger::FullRefName;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::JournalRelease;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerCommittedActionOutcome;
use crate::ledger::LedgerError;
use crate::ledger::LedgerReconciliationOutcome;
use crate::ledger::LedgerTransactionError;
use crate::ledger::ObservedReservation;
use crate::ledger::ObservedReservationSet;
use crate::ledger::ProtectedPhaseStartHead;
use crate::ledger::ReconciliationValidation;
use crate::ledger::RecoverableReconciliationAppendFailures;
use crate::ledger::ReplayPosition;
use crate::ledger::ReplayedLedgerState;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ReservationSnapshot;
use crate::ledger::ScopeKind;
use crate::ledger::TrunkObservationAtClaim;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::EngineAnswerOccasion;
use crate::output::OutputEnvelope;
use crate::pass_times::BeforeRead;
use crate::pass_times::DecisionTime;
use crate::pass_times::PassReason;
use crate::pass_times::PassTimes;
use crate::record_times::ComparisonPass;
use crate::record_times::ComparisonReason;
use crate::record_times::HolderGroups;
use crate::record_times::RECORD_WORK;
use crate::record_times::TargetUse;
use crate::reservation;
use crate::reservation::DurableScopedPatchComparison;
use crate::reservation::EditBlockingStatus;
use crate::reservation::HolderMergeExtentCoverage;
use crate::reservation::HolderScopeChanges;
use crate::reservation::IntegrationEvidenceObservation;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::IntegrationProof;
use crate::reservation::IntegrationProofSubjectRevision;
use crate::reservation::IntegrationTrunkSnapshot;
use crate::reservation::IntegrationWitness;
use crate::reservation::LeftClaimBranch;
use crate::reservation::MergeExtent;
use crate::reservation::MergeExtentKey;
use crate::reservation::OrphanRetirementReason;
use crate::reservation::PriorIntegrationStatus;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::ReleaseDisposition;
use crate::reservation::ReleaseRevalidationSubject;
use crate::reservation::Reservation;
use crate::reservation::ReservationConflict;
use crate::reservation::ReservationEvidenceState;
use crate::reservation::ReservationFacts;
use crate::reservation::ReservationFreshness;
use crate::reservation::ReservationIntegrationJudgment;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationProtection;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedReservationSet;
use crate::reservation::RewrittenIntegrationTrunkCommit;
use crate::reservation::ScopeChangeEvidence;
use crate::reservation::ScopedPatchComparisonObservation;
use crate::reservation::ScopedPatchEquivalenceVerdict;
use crate::reservation::ScopedPatchEvaluationPriority;
use crate::reservation::ScopedPatchIntegrationEvaluation;
use crate::reservation::ScopedPatchRules;
use crate::reservation::ScopedPatchTargetVerdictAvailability;
use crate::reservation::SuccessorScopedPatchEquivalenceVerdict;
use crate::reservation::SuccessorScopedPatchTargetVerdictAvailability;
use crate::reservation::phase_boundary::RewrittenCheckpoint;
use crate::reservation::phase_boundary::RewrittenRange;
use crate::scope::PathCase;
use crate::scope::PathCaseError;
use crate::session::SessionIdentityMappingPublication;
use crate::slow_call;
use crate::target_upstreams;
use crate::target_upstreams::MergeConfirmation;
use crate::target_upstreams::TargetUpstreamReads;
use crate::target_upstreams::TargetUpstreams;
use crate::target_upstreams::UpstreamReadOutcome;
use crate::unconfirmed_merge;
use crate::worktree;
use crate::worktree::CoverObservation;
use crate::worktree::WorktreeHead;
use crate::worktree::WorktreeLiveness;
use crate::worktree::WorktreeMarkerSweepContext;
use crate::worktree::WorktreeRegistry;
use crate::worktree::WorktreeRelocation;
use crate::worktree::liveness::CheckoutRecovery;
use crate::worktree::liveness::WorktreeEnrollmentCandidate;
use crate::worktree::liveness::WorktreeLivenessObservation;
use crate::worktree::liveness::WorktreeRegistryError;

/// Whether this reconciliation caller will announce recovered bypass markers.
#[derive(Clone, Copy)]
pub(crate) enum RecoveredBypassReporting {
    /// Retire recovered markers under the reconciliation lock and return their identities.
    Report,
    /// Leave recovered markers for a later reporting consumer and return no identities.
    Defer,
}

/// The repository rule for comparing paths in this pass.
#[derive(Clone, Copy)]
pub(crate) enum ReconciledPathCase {
    Known(PathCase),
    Unavailable,
}

/// Alerts that remain after one complete reconciliation.
pub(crate) struct ReconciliationReport {
    pub(crate) path_case:                     ReconciledPathCase,
    /// Release uses this reader to confirm a missing commit after reconciliation.
    pub(crate) object_reader:                 OperationObjectReader,
    pub(crate) retention_maintenance:         RetentionMaintenance,
    /// Reservations that stay open because Git refused the ref of a commit.
    refused_commit_refs:                      Vec<ReservationId>,
    /// Durable alerts derived from retained journal state.
    pub(crate) alerts:                        Vec<Alert>,
    /// Integration conclusions appended by this reconciliation.
    pub(crate) evidence:                      Vec<ReconciledEvidence>,
    /// Reservations released by this actual-trunk reconciliation transaction.
    pub(crate) settlements:                   Vec<ReconciledSettlement>,
    /// Stale reservations that still protect work on the holder branch.
    pub(crate) stale_unlanded:                Vec<StaleUnlandedReservation>,
    /// Target branches that this pass read, could not read, or compared locally.
    pub(crate) target_upstreams:              TargetUpstreams,
    pub(crate) covers:                        TargetCovers,
    pub(crate) uncovered_paths:               UncoveredPaths,
    /// The holders whose files this pass did not observe.
    pub(crate) unread_holders:                UnreadHolders,
    /// Mapping publication returned by the requesting reconciliation transaction.
    pub(crate) session_mapping_publication:   SessionIdentityMappingPublication,
    /// The one complete repository observation shared by edge and board consumers.
    pub(crate) repository_snapshot:           RepositorySnapshot,
    /// The exact locked replay point from which board state is projected.
    pub(crate) journal_snapshot:              ReconciledJournalSnapshot,
    /// Pending bypass markers that could not yet become ordinary audit records.
    pub(crate) unrecorded_bypass_occurrences: Vec<BypassOccurrenceTime>,
    /// Pending bypass markers retired and claimed for reporting by this reconciliation.
    pub(crate) recovered_bypass_markers:      Vec<RecoveredPendingBypassMarker>,
    /// Git query dimensions observed while reconciliation assembled this report.
    pub(crate) git_cost:                      ReconciliationGitCost,
    /// The worktree whose invocation this reconciliation answered.
    invoking_worktree:                        WorktreeId,
}

impl ReconciliationReport {
    pub(crate) const fn warning_path_case(&self) -> PathCase {
        match self.path_case {
            ReconciledPathCase::Known(case) => case,
            ReconciledPathCase::Unavailable => PathCase::Insensitive,
        }
    }

    /// Whether this reservation is an empty orphan that waits for a board and holds a refused
    /// scope.
    pub(crate) fn can_check_orphan_retirement(
        &self,
        reservation: &Reservation,
        conflicts: &[ReservationConflict],
    ) -> bool {
        let ReconciledPathCase::Known(path_case) = self.path_case else {
            return false;
        };
        let id = reservation.id();
        let snapshot = &self.repository_snapshot;
        let Ok(holder) = snapshot.reservation(id) else {
            return false;
        };
        let target = snapshot.recorded_target(id);
        holder.worktree_liveness == WorktreeLiveness::Orphaned
            && matches!(reservation.lifecycle(), ReservationLifecycle::Active)
            && orphan_retirement_key(reservation.merge_extent()).is_some()
            && self.covers.decision(target).check().is_err()
            && conflicts.iter().any(|conflict| {
                reservation.contributes_to_conflict(conflict, self.invoking_worktree, path_case)
            })
    }

    /// Give the caller the recovery for each reservation that blocks this request.
    pub(crate) fn blocked_recovery(
        &mut self,
        blocks: impl Fn(ReservationId) -> bool,
    ) -> Vec<Alert> {
        self.alerts
            .extract_if(.., |alert| {
                if let Alert::HolderWithoutCheckout {
                    caller,
                    reservation_id,
                    ..
                } = alert
                    && blocks(*reservation_id)
                {
                    *caller = true;
                    return true;
                }
                false
            })
            .collect()
    }

    /// State each merge that blocks requested files only because the remote did not confirm it.
    pub(crate) fn unconfirmed_merges(&self, conflicts: &[ReservationConflict]) -> Vec<String> {
        conflicts
            .iter()
            .filter_map(|conflict| {
                let reservation = self
                    .journal_snapshot
                    .reservations()
                    .reservation(conflict.reservation_id)
                    .ok()?;
                unconfirmed_merge::unconfirmed_merge(
                    &self.object_reader,
                    &self.repository_snapshot,
                    reservation,
                    &conflict.overlapping_scopes,
                )
            })
            .collect()
    }

    /// Add the settlements, evidence and bypass markers of an earlier pass to the later report.
    fn followed_by(self, mut later: Self) -> Self {
        later.settlements.splice(0..0, self.settlements);
        let evidence = self
            .evidence
            .into_iter()
            .filter(|earlier| {
                later
                    .evidence
                    .iter()
                    .all(|evidence| evidence.reservation_id != earlier.reservation_id)
            })
            .collect::<Vec<_>>();
        later.evidence.splice(0..0, evidence);
        later
            .recovered_bypass_markers
            .splice(0..0, self.recovered_bypass_markers);
        later
    }

    /// Whether Git refused the ref of a commit of this reservation. A command must not end the
    /// reservation before a ref holds the commit.
    pub(crate) fn commit_ref_is_refused(&self, reservation_id: ReservationId) -> bool {
        self.refused_commit_refs.contains(&reservation_id)
    }

    /// The reservations that this reconciliation ended.
    pub(crate) fn ended(&self) -> impl Iterator<Item = ReservationId> {
        self.settlements
            .iter()
            .map(|settlement| settlement.reservation_id)
    }

    /// The worktree whose hooks consume this report.
    pub(crate) const fn invoking_worktree(&self) -> WorktreeId { self.invoking_worktree }

    /// Carry both durable alerts and deferred maintenance across command boundaries.
    pub(crate) fn into_output(self, output: OutputEnvelope) -> OutputEnvelope {
        output
            .with_alerts(self.alerts)
            .with_retention_maintenance(&self.retention_maintenance)
            .with_automatic_releases(&self.settlements)
            .with_stale_unlanded_work(&self.stale_unlanded)
    }

    /// Route this report's alerts for a response that answers on `occasion`.
    ///
    /// Each retained reservation's holder is its journal actor's worktree, judged by the
    /// liveness this same reconciliation observed; a reservation the repository snapshot did
    /// not observe counts as [`WorktreeLiveness::Unknown`].
    pub(crate) fn alert_routing(&self, occasion: EngineAnswerOccasion) -> AlertRouting {
        let holders = self
            .journal_snapshot
            .reservations()
            .iter()
            .map(|reservation| {
                let liveness = self
                    .repository_snapshot
                    .reservation(reservation.id())
                    .map_or(WorktreeLiveness::Unknown, |snapshot| {
                        snapshot.worktree_liveness
                    });
                (
                    reservation.id(),
                    AlertHolder {
                        worktree: reservation.actor().worktree,
                        liveness,
                    },
                )
            })
            .collect();
        AlertRouting::new(occasion, self.invoking_worktree, holders)
    }

    /// Return the observation at which this reservation was judged.
    pub(crate) fn target_for(&self, reservation_id: ReservationId) -> &JudgedTargetTip {
        self.repository_snapshot.target_for(reservation_id)
    }
}

/// Reconciliation state retained for the drift observation that immediately follows it.
pub(crate) struct ReconciledDriftPreflight<ConcurrentObservation> {
    /// Repository facts shared by reconciliation and the following drift pass.
    pub(crate) repository:  git::RepositorySnapshot,
    /// The one complete reconciliation result whose alerts accompany the drift response.
    pub(crate) report:      ReconciliationReport,
    /// The already-located ledger used by drift's later mutation transaction.
    pub(crate) ledger:      Ledger,
    /// Drift facts read concurrently after current-marker reconciliation.
    pub(crate) observation: ConcurrentObservation,
}

/// Git query dimensions owned by reconciliation rather than board row projection.
pub(crate) struct ReconciliationGitCost {
    /// Calls that attempted to resolve the configured trunk.
    pub(crate) trunk_resolution_calls:               u64,
    /// Calls used to establish orphan recovery evidence.
    pub(crate) orphan_recovery_evidence_queries:     u64,
    /// Status observations shared across the reservations of each live holder.
    pub(crate) merge_extent_worktree_status_queries: u64,
    /// Net branch path queries, including separation of committed paths for settlement.
    pub(crate) merge_extent_path_queries:            u64,
}

/// Attempted Git queries made while preparing all holder merge extents.
#[derive(Default)]
struct MergeExtentGitCost {
    /// Includes attempted status reads that report an observation failure.
    worktree_status_queries: u64,
    /// Actual subprocess queries from fresh committed-path reads, plus the ancestry read
    /// that ends a clean run whose head trunk contains. In-process reads and cache hits
    /// contribute no subprocess queries.
    path_queries:            u64,
    comparison:              HolderComparison,
}

#[derive(Default)]
enum HolderComparison {
    #[default]
    Reused,
    New(Vec<ReservationId>),
}

/// The records that a reconciled replay holds for coordination readers.
enum ReconciledCoordinationEvents {
    Loaded(Vec<JournalEvent>),
    /// A Bash hook reconciles without the complete coordination records.
    NotLoaded,
}

/// Journal truth retained from one reconciliation lock acquisition.
pub(crate) struct ReconciledJournalSnapshot {
    coordination_events: ReconciledCoordinationEvents,
    reservations:        Arc<RetainedReservationSet>,
    position:            ReplayPosition,
    generation:          ProjectionGeneration,
    journal_end_offset:  JournalByteOffset,
}

impl ReconciledJournalSnapshot {
    /// Borrow every record a coordination reader reads at the reconciled replay point.
    ///
    /// See [`crate::ledger::JournalOperation::is_coordination_record`].
    pub(crate) fn coordination_events(&self) -> CoordinationEvents<'_> {
        match &self.coordination_events {
            ReconciledCoordinationEvents::Loaded(events) => CoordinationEvents::Loaded(events),
            ReconciledCoordinationEvents::NotLoaded => CoordinationEvents::NotLoaded,
        }
    }

    /// Borrow the reservation set folded from every event at the reconciled replay point.
    pub(crate) fn reservations(&self) -> &RetainedReservationSet { &self.reservations }

    /// Share the reservation set with a reader that outlives this snapshot.
    pub(crate) fn shared_reservations(&self) -> Arc<RetainedReservationSet> {
        Arc::clone(&self.reservations)
    }

    /// Whether this snapshot still has the reservation set that its caller observed.
    pub(crate) fn observed_reservations(
        &self,
        observed: &Arc<RetainedReservationSet>,
    ) -> ObservedReservationsStatus {
        if Arc::ptr_eq(&self.reservations, observed) {
            ObservedReservationsStatus::CurrentAt(self.position)
        } else {
            ObservedReservationsStatus::Replaced
        }
    }

    /// Return the projection generation shared by every board section.
    pub(crate) const fn generation(&self) -> ProjectionGeneration { self.generation }

    /// Return the journal byte offset shared by every board section.
    pub(crate) const fn journal_end_offset(&self) -> JournalByteOffset { self.journal_end_offset }
}

/// The status of the reservation set that a caller observed before the reconciliation.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ObservedReservationsStatus {
    /// Reconciliation kept the set, which is the set at this replay position.
    CurrentAt(ReplayPosition),
    /// Reconciliation replaced the set by a set from a later replay position.
    Replaced,
}

/// The reservation set that drift reads at one replay position before it reconciles.
struct ObservedReservations {
    position:     ReplayPosition,
    reservations: Arc<RetainedReservationSet>,
}

/// The source of the reservation set in a reconciliation report.
#[derive(Clone, Copy)]
enum ReportReservations<'observed> {
    /// The caller holds no reservation set, so the report copies the set from the replay.
    CopyReplay,
    /// The report shares the set of the caller while the replay position and the loaded history
    /// are the same.
    ShareWhenCurrent(&'observed ObservedReservations),
}

impl ReportReservations<'_> {
    /// Return the reservation set of `replayed`, which is the replay at `position`.
    fn at(
        self,
        position: ReplayPosition,
        replayed: &RetainedReservationSet,
    ) -> Arc<RetainedReservationSet> {
        match self {
            Self::ShareWhenCurrent(observed)
                if observed.position == position
                    && observed.reservations.shares_history_with(replayed) =>
            {
                Arc::clone(&observed.reservations)
            },
            Self::ShareWhenCurrent(_) | Self::CopyReplay => Arc::new(replayed.clone()),
        }
    }
}

/// One evidence conclusion appended before the requesting stateful verb ran.
pub(crate) struct ReconciledEvidence {
    /// The reservation whose evidence changed.
    pub(crate) reservation_id: ReservationId,
    /// The newly materialized integration result.
    pub(crate) status:         IntegrationEvidenceStatus,
}

/// One release disposition appended by this reconciliation.
#[derive(Clone)]
pub(crate) struct ReconciledSettlement {
    /// The reservation this transaction released.
    pub(crate) reservation_id: ReservationId,
    /// The evidence or retirement decision retained by the release.
    pub(crate) disposition:    ReleaseDisposition,
}

/// Why a stale reservation still protects work.
#[derive(Clone)]
pub(crate) enum StaleProtection {
    Released(ProtectedReservationTip),
    Committed(ReservationScopePath),
    Undecided,
}

/// A stale reservation and the reason it stays open for this target.
#[derive(Clone)]
pub(crate) struct StaleUnlandedReservation {
    pub(crate) reservation_id: ReservationId,
    pub(crate) protection:     StaleProtection,
    pub(crate) target:         FullRefName,
}

impl StaleUnlandedReservation {
    /// Return `reservation` when `target_commit`, the tip of `target`, does not have its released
    /// work. An active reservation has no released work.
    fn find(
        repository: &git::RepositorySnapshot,
        reservation: &Reservation,
        target_commit: &GitObjectId,
        target: &FullRefName,
    ) -> Option<Self> {
        let ReservationLifecycle::Outstanding { protected_tip } = reservation.lifecycle() else {
            return None;
        };
        let landed = reservation::phase_boundary::target_has_released_work(
            repository,
            reservation,
            protected_tip.as_ref(),
            target_commit,
        );
        (!landed).then(|| Self {
            reservation_id: reservation.id(),
            protection:     StaleProtection::Released(protected_tip.clone()),
            target:         target.clone(),
        })
    }
}

struct ReconciliationPlan {
    operations:   Vec<JournalOperation>,
    cover_actors: HashMap<ReservationId, CoverClaimActor>,
    action:       ReconciliationAction,
}

struct ReconciliationEvidenceContext<'context> {
    repository:                               &'context git::RepositorySnapshot,
    loaded_coordination_events:               CoordinationEvents<'context>,
    merged_run_endings:                       MergedRunEndings,
    stale_scope_releases:                     StaleScopeReleases,
    target_upstreams:                         &'context TargetUpstreams,
    holder_status_read:                       HolderStatusRead<'context>,
    berth_config:                             &'context BerthConfig,
    evidence_read:                            ReservationEvidenceRead,
    scoped_patch_evaluation_budget: &'context mut ReconciliationScopedPatchEvaluationBudget,
    successor_scoped_patch_evaluation_budget:
        &'context mut ReconciliationSuccessorScopedPatchEvaluationBudget,
    /// See [`RewriteReconciliationPreflight::rewritten_commits`].
    rewritten_commits:                        &'context [(ReservationId, GitObjectId)],
}

struct TargetIntegrationEvidenceContext<'context> {
    repository_root:                &'context Path,
    repository_trunk:               &'context JudgedTargetTip,
    integration_reachability:       &'context TargetIntegrationReachability,
    scoped_patch_evaluation_budget: &'context mut ReconciliationScopedPatchEvaluationBudget,
}

/// Identifies the checkout whose recorded worktree roots a reconciliation classifies against.
#[derive(Clone, Copy)]
struct LedgerCheckoutIdentity<'directory> {
    repository:           RepoInstanceId,
    common_git_directory: &'directory Path,
}

/// Repository facts read once, before any retained reservation is judged against them.
struct ObservedRepositoryFacts {
    worktree_registry:                WorktreeRegistry,
    repository_trunk:                 IntegrationTarget,
    targets:                          BTreeMap<IntegrationTarget, TargetObservation>,
    reservation_targets:              HashMap<ReservationId, IntegrationTarget>,
    resolved_candidates:              ResolvedBatchCommitCandidates,
    landed_kept_work:                 Vec<(ReservationId, GitObjectId)>,
    repository_evidence_observations: Vec<RepositoryEvidenceObservation>,
    trunk_reachability:               TargetIntegrationReachability,
    /// How many times resolving the trunk queried git, reported as this reconciliation's cost.
    trunk_resolution_calls:           u64,
}

/// What every retained reservation contributed once the observed facts were applied to it.
struct ReconciledReservations {
    changes:        ReconciliationChanges,
    alert_subjects: Vec<AlertSubject>,
    snapshots:      Vec<RepositoryReservationSnapshot>,
}

#[derive(Clone)]
struct RepositoryEvidenceObservation {
    evidence:                RepositoryReservationEvidence,
    revalidation:            EvidenceRevalidationObservation,
    scoped_patch_comparison: ScopedPatchComparisonJournalUpdate,
}

struct IntegrationStatusObservation {
    status:                  IntegrationEvidenceStatus,
    revalidation:            EvidenceRevalidationObservation,
    scoped_patch_comparison: ScopedPatchComparisonJournalUpdate,
}

impl IntegrationStatusObservation {
    const fn new(
        status: IntegrationEvidenceStatus,
        revalidation: EvidenceRevalidationObservation,
        scoped_patch_comparison: ScopedPatchComparisonJournalUpdate,
    ) -> Self {
        Self {
            status,
            revalidation,
            scoped_patch_comparison,
        }
    }
}

/// What an affirmative proof already on file settles about the trunk this pass observed.
///
/// Every `IntegrationProof` is a statement about the one trunk commit its `trunk_oid` names:
/// `ProtectedTipAncestor` and `RewrittenWitnessAncestor` place a commit in that trunk's history,
/// and `ScopedPatchEquivalent` matched the reservation's scoped content against it. A trunk that
/// still contains that commit has only added history since, so each of those statements holds in
/// every descendant, and a proof is re-derived only when the commit that carried it is gone --
/// a reset or a rebase. Deriving one afresh each pass could only ever disagree with what the
/// ledger already records, which is what turned a rebased tip into a permanent lost-evidence
/// directive.
enum IntegrationProofStanding {
    /// The trunk that proved integration is still in the observed trunk's history.
    Holds,
    /// No proof covers the observed trunk, so evidence is derived against `previous_trunk`.
    Derive { previous_trunk: GitObjectId },
    /// Git could not classify the trunk commit the proof names.
    ProvingTrunkUnknown,
}

/// Carry a proof that still stands forward onto the trunk this pass observed.
///
/// `trunk_oid` names the trunk a proof was measured against, and `settlement_selection` releases an
/// outstanding reservation only when that commit is the actual trunk -- so a proof left anchored to
/// where it was first taken would keep its reservation open forever. Re-anchoring states what
/// [`IntegrationProofStanding::Holds`] established: trunk has only added commits since, so the same
/// `proof` and `witness` hold here too. For `IntegrationProof::ScopedPatchEquivalent` that also
/// settles what integration means -- the work reached trunk, and a later commit reverting it does
/// not un-reach it, exactly as an ancestry proof already treats the same revert.
///
/// A tip the observed trunk now contains outranks whatever was recorded, so the proof is stated as
/// `IntegrationProof::ProtectedTipAncestor` instead. That is not a re-derivation: the tip is one of
/// the commits `TargetIntegrationReachability` already classified, and the stronger proof keeps
/// `settlement_selection` releasing as `ReleaseDisposition::Integrated` rather than retaining a
/// rewritten-integration witness the repository no longer needs.
fn reanchored_proof(
    materialized: &IntegrationEvidenceStatus,
    observed_trunk: &GitObjectId,
    protected_tip_reachability: Reachability,
) -> IntegrationEvidenceStatus {
    let IntegrationEvidenceStatus::Integrated { proof, witness, .. } = materialized else {
        return materialized.clone();
    };
    let (proof, witness) = match protected_tip_reachability {
        Reachability::Ancestor => (
            IntegrationProof::ProtectedTipAncestor,
            IntegrationWitness::EvaluatedTrunk,
        ),
        Reachability::NotAncestor | Reachability::ObjectUnknown => (*proof, witness.clone()),
    };
    IntegrationEvidenceStatus::Integrated {
        trunk_oid: observed_trunk.clone(),
        proof,
        witness,
    }
}

/// The trunk commit an affirmative proof names, whose ancestry decides whether the proof stands.
const fn proving_trunk(materialized: &IntegrationEvidenceStatus) -> Option<&GitObjectId> {
    match materialized {
        IntegrationEvidenceStatus::Integrated { trunk_oid, .. } => Some(trunk_oid),
        IntegrationEvidenceStatus::NotIntegrated
        | IntegrationEvidenceStatus::TrunkRewritten
        | IntegrationEvidenceStatus::ObjectUnknown => None,
    }
}

impl IntegrationProofStanding {
    fn observe(
        materialized: &IntegrationEvidenceStatus,
        trunk_snapshot: &GitObjectId,
        integration_reachability: &TargetIntegrationReachability,
    ) -> Self {
        let Some(trunk_oid) = proving_trunk(materialized) else {
            return Self::Derive {
                previous_trunk: trunk_snapshot.clone(),
            };
        };
        match integration_reachability.for_ancestor(trunk_oid) {
            Reachability::Ancestor => Self::Holds,
            // The proving trunk left history, so the work has to be located again, and that same
            // commit is the baseline the comparison measures from: trunk moved away from where
            // this reservation was last proven, not from wherever it stood at checkpoint.
            Reachability::NotAncestor => Self::Derive {
                previous_trunk: trunk_oid.clone(),
            },
            Reachability::ObjectUnknown => Self::ProvingTrunkUnknown,
        }
    }
}

/// Every integration-proof ancestor classified against one immutable trunk target.
#[derive(Default)]
struct TargetIntegrationReachability {
    by_ancestor:         HashMap<GitObjectId, Reachability>,
    resolved_candidates: ResolvedBatchCommitCandidates,
    target_histories:    PhaseStartTargetFirstParentHistories,
}

/// Edge ancestors added only when the batch orders edges: it judges the repository trunk, or
/// `cross_target_successor_tips` can be in the proposed tip.
#[derive(Clone, Copy)]
enum EdgeCandidates<'candidates> {
    Excluded,
    Included {
        scope: RepositoryObservationScope,
        /// Commits that the retained predecessors do not name.
        tips:  &'candidates [GitObjectId],
    },
}

impl<'candidates> EdgeCandidates<'candidates> {
    const fn including(
        scope: RepositoryObservationScope,
        tips: &'candidates [GitObjectId],
    ) -> Self {
        Self::Included { scope, tips }
    }
}

/// The reservations whose evidence one pass judges again.
///
/// One value serves the complete pass, so each step excludes the same reservations.
struct ReservationEvidenceRead {
    scope:       ReservationEvidenceScope,
    observed_at: RecordedAt,
}

/// Released audit history is revalidated on demand; live ordering proofs remain current.
#[derive(Clone, Copy)]
enum ReservationEvidenceScope {
    AllRetained,
    LiveConstraints { invoking_worktree: WorktreeId },
}

impl ReservationEvidenceScope {
    fn for_repository(repository: &git::RepositorySnapshot) -> Self {
        match EngineAnswerOccasion::current() {
            EngineAnswerOccasion::CompletedBashCall => {
                ledger::read_worktree_identity(repository.context())
                    .map_or(Self::AllRetained, |invoking_worktree| {
                        Self::LiveConstraints { invoking_worktree }
                    })
            },
            EngineAnswerOccasion::DirectInvocation | EngineAnswerOccasion::OpeningSession => {
                Self::AllRetained
            },
        }
    }

    fn includes(self, reservation: &Reservation) -> bool {
        match self {
            Self::AllRetained => true,
            Self::LiveConstraints { invoking_worktree } => {
                reservation.actor().worktree == invoking_worktree
                    || !matches!(
                        reservation.lifecycle(),
                        ReservationLifecycle::Released { .. }
                    )
            },
        }
    }
}

impl ReservationEvidenceRead {
    fn for_repository(repository: &git::RepositorySnapshot) -> Self {
        Self {
            scope:       ReservationEvidenceScope::for_repository(repository),
            observed_at: RecordedAt::now(),
        }
    }

    /// Whether this pass judges the evidence of `reservation` again.
    ///
    /// A proof that settled before the audit window stays as recorded, because compaction can
    /// remove that work at any time. An unfinished dependent keeps each proof under judgment.
    fn includes(
        &self,
        reservation: &Reservation,
        reservations: &RetainedReservationSet,
        ordering: &OrderingGraph,
    ) -> Result<bool, ReservationReplayError> {
        if self.scope.includes(reservation) && !reservation.has_settled_proof(&self.observed_at) {
            return Ok(true);
        }
        ordering.has_nonterminal_dependent(reservation.id(), reservations)
    }

    /// Judge the evidence of `reservation` again, or keep what the ledger records.
    fn evidence(
        &self,
        reservation: &Reservation,
        reservations: &RetainedReservationSet,
        ordering: &OrderingGraph,
        context: &mut TargetIntegrationEvidenceContext<'_>,
    ) -> Result<RepositoryEvidenceObservation, ReservationReplayError> {
        if self.includes(reservation, reservations, ordering)? {
            repository_evidence(reservation, context)
        } else {
            retained_released_evidence(reservation, context)
        }
    }
}

/// A missing upstream ref permits the local tip as `TargetObservation::ExtentOnly`.
fn unresolved_target(
    repository: &git::RepositorySnapshot,
    branch: &str,
    error: &GitError,
) -> TargetObservation {
    let unavailable = |error: &GitError| {
        if error.is_clear_target_answer() {
            TargetObservation::ObjectUnknown
        } else {
            TargetObservation::NotRead(FailedGitRead::from(error))
        }
    };
    let GitError::MissingCommitExpression { expression, .. } = error else {
        return unavailable(error);
    };
    let objects = repository.object_reader();
    let upstream = match git::IntegrationProofRef::resolve(&objects, branch) {
        Ok(IntegrationProofRef::Upstream(reference)) => reference,
        Ok(IntegrationProofRef::LocalOnly(_)) => return TargetObservation::ObjectUnknown,
        Err(error) => return unavailable(&error),
    };
    if upstream.as_str() != expression.as_str() {
        return TargetObservation::ObjectUnknown;
    }
    match git::reference_lookup(repository.repository_root(), expression) {
        Ok(ReferenceLookup::Missing) => match git::branch_object_id(&objects, branch) {
            Ok(tip) => TargetObservation::ExtentOnly(tip),
            Err(error) => unavailable(&error),
        },
        Ok(ReferenceLookup::Present(_)) => TargetObservation::ObjectUnknown,
        Err(error) => unavailable(&error),
    }
}

impl TargetIntegrationReachability {
    fn observe_configured_trunk(
        repository: &git::RepositorySnapshot,
        reservations: &RetainedReservationSet,
        ordering_graph: &OrderingGraph,
        trunk_branch: &str,
        selected_reservations: &HashSet<ReservationId>,
        edge_candidates: EdgeCandidates<'_>,
        evidence_read: &ReservationEvidenceRead,
    ) -> Result<(TargetObservation, Self), ReservationReplayError> {
        let candidate_ancestors = Self::candidate_ancestors(
            reservations,
            ordering_graph,
            selected_reservations,
            edge_candidates,
            evidence_read,
        )?;
        let observation =
            git::branch_commit_reachability(repository, trunk_branch, &candidate_ancestors);
        let observation = match observation {
            Ok(observation) => observation,
            Err(error) => {
                return Ok((
                    unresolved_target(repository, trunk_branch, &error),
                    Self {
                        by_ancestor:         HashMap::new(),
                        resolved_candidates: git::ResolvedBatchCommitCandidates::default(),
                        target_histories:    git::PhaseStartTargetFirstParentHistories::default(),
                    },
                ));
            },
        };
        let CommitTargetReachabilityObservation {
            reachability,
            resolved_candidates,
            target_histories,
        } = observation;
        let (target, candidates) = match reachability {
            CommitTargetReachability::Resolved { target, candidates } => (target, candidates),
            CommitTargetReachability::Missing => {
                return Ok((
                    TargetObservation::Missing,
                    Self {
                        by_ancestor: HashMap::new(),
                        resolved_candidates,
                        target_histories,
                    },
                ));
            },
            CommitTargetReachability::Ambiguous | CommitTargetReachability::WrongType { .. } => {
                return Ok((
                    TargetObservation::ObjectUnknown,
                    Self {
                        by_ancestor: HashMap::new(),
                        resolved_candidates,
                        target_histories,
                    },
                ));
            },
        };
        let by_ancestor = candidate_ancestors
            .into_iter()
            .zip(candidates)
            .map(|(candidate_ancestor, reachability)| {
                let reachability = match reachability {
                    CommitCandidateReachability::Ancestor => Reachability::Ancestor,
                    CommitCandidateReachability::NotAncestor => Reachability::NotAncestor,
                    CommitCandidateReachability::Missing
                    | CommitCandidateReachability::Ambiguous
                    | CommitCandidateReachability::WrongType { .. } => Reachability::ObjectUnknown,
                };
                (candidate_ancestor, reachability)
            })
            .collect();
        Ok((
            TargetObservation::Resolved(target),
            Self {
                by_ancestor,
                resolved_candidates,
                target_histories,
            },
        ))
    }

    fn observe(
        repository: &git::RepositorySnapshot,
        reservations: &RetainedReservationSet,
        ordering_graph: &OrderingGraph,
        repository_trunk: &JudgedTargetTip,
        selected_reservations: &HashSet<ReservationId>,
        edge_candidates: EdgeCandidates<'_>,
        evidence_read: &ReservationEvidenceRead,
    ) -> Result<Self, ReservationReplayError> {
        let JudgedTargetTip::Resolved(target) = repository_trunk else {
            return Ok(Self {
                by_ancestor:         HashMap::new(),
                resolved_candidates: git::ResolvedBatchCommitCandidates::default(),
                target_histories:    git::PhaseStartTargetFirstParentHistories::default(),
            });
        };
        let candidate_ancestors = Self::candidate_ancestors(
            reservations,
            ordering_graph,
            selected_reservations,
            edge_candidates,
            evidence_read,
        )?;
        let reachability = git::reachability_to_target(repository, &candidate_ancestors, target)
            .unwrap_or_else(|_| vec![Reachability::ObjectUnknown; candidate_ancestors.len()]);
        Ok(Self {
            by_ancestor:         candidate_ancestors.into_iter().zip(reachability).collect(),
            resolved_candidates: git::ResolvedBatchCommitCandidates::default(),
            target_histories:    git::PhaseStartTargetFirstParentHistories::default(),
        })
    }

    fn candidate_ancestors(
        reservations: &RetainedReservationSet,
        ordering_graph: &OrderingGraph,
        selected_reservations: &HashSet<ReservationId>,
        edge_candidates: EdgeCandidates<'_>,
        evidence_read: &ReservationEvidenceRead,
    ) -> Result<Vec<GitObjectId>, ReservationReplayError> {
        let mut candidate_ancestors = HashSet::new();
        for reservation in reservations
            .iter()
            .filter(|reservation| selected_reservations.contains(&reservation.id()))
        {
            if !evidence_read.includes(reservation, reservations, ordering_graph)? {
                continue;
            }
            candidate_ancestors.extend(reservation.known_kept_tip().cloned());
            match reservation.evidence_state()? {
                ReservationEvidenceState::Outstanding {
                    protected_tip,
                    trunk_snapshot,
                    integration_status,
                } => {
                    candidate_ancestors.insert(reservation.phase_start_head().as_ref().clone());
                    candidate_ancestors.insert(protected_tip.as_ref().clone());
                    candidate_ancestors.insert(trunk_snapshot);
                    candidate_ancestors.extend(proving_trunk(&integration_status).cloned());
                },
                ReservationEvidenceState::Released {
                    protected_tip,
                    trunk_snapshot,
                    disposition,
                    integration_status,
                } => {
                    candidate_ancestors.extend(proving_trunk(&integration_status).cloned());
                    if !matches!(
                        disposition.revalidation_subject(),
                        ReleaseRevalidationSubject::None
                    ) {
                        candidate_ancestors.insert(reservation.phase_start_head().as_ref().clone());
                    }
                    match disposition.revalidation_subject() {
                        ReleaseRevalidationSubject::ProtectedTip => {
                            candidate_ancestors.insert(protected_tip.as_ref().clone());
                            // The status of work without a proof depends on this commit.
                            candidate_ancestors.insert(trunk_snapshot);
                        },
                        ReleaseRevalidationSubject::RewrittenIntegration(trunk_commit) => {
                            candidate_ancestors.insert(trunk_commit.as_ref().clone());
                        },
                        ReleaseRevalidationSubject::None => {},
                    }
                    if ordering_graph.has_nonterminal_dependent(reservation.id(), reservations)? {
                        candidate_ancestors.insert(protected_tip.as_ref().clone());
                    }
                },
                ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
                    integration,
                    integration_status,
                } => {
                    candidate_ancestors.insert(integration.work_head);
                    candidate_ancestors.extend(proving_trunk(&integration_status).cloned());
                    candidate_ancestors.insert(integration.target.as_ref().clone());
                },
                ReservationEvidenceState::Active { .. }
                | ReservationEvidenceState::ReleasedWithoutCheckpoint { .. } => {},
            }
        }
        Self::append_edge_candidate_ancestors(
            &mut candidate_ancestors,
            reservations,
            ordering_graph,
            edge_candidates,
        )?;
        Ok(candidate_ancestors.into_iter().collect())
    }

    /// Add the work and proof heads needed by the selected ordering edges.
    fn append_edge_candidate_ancestors(
        candidate_ancestors: &mut HashSet<GitObjectId>,
        reservations: &RetainedReservationSet,
        ordering_graph: &OrderingGraph,
        edge_candidates: EdgeCandidates<'_>,
    ) -> Result<(), ReservationReplayError> {
        if let EdgeCandidates::Included { scope, tips } = edge_candidates {
            candidate_ancestors.extend(tips.iter().cloned());
            for predecessor_id in observed_predecessors(ordering_graph, scope) {
                // `OrderingGraph` requests each predecessor that a nonterminal successor needs.
                if reservations.is_unloaded_settled(predecessor_id) {
                    continue;
                }
                let predecessor = reservations.reservation(predecessor_id)?;
                candidate_ancestors.extend(predecessor.target_proof_commits().iter().cloned());
                match predecessor.evidence_state()? {
                    ReservationEvidenceState::Outstanding {
                        protected_tip,
                        integration_status,
                        ..
                    } => candidate_ancestors.extend(
                        PredecessorLanding::new(protected_tip.as_ref(), &integration_status)
                            .commits()
                            .cloned(),
                    ),
                    ReservationEvidenceState::Released {
                        protected_tip,
                        disposition,
                        integration_status,
                        ..
                    } => candidate_ancestors.extend(
                        PredecessorLanding::released(
                            protected_tip.as_ref(),
                            &disposition,
                            &integration_status,
                        )
                        .commits()
                        .cloned(),
                    ),
                    ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
                        integration,
                        integration_status,
                    } => candidate_ancestors.extend(
                        PredecessorLanding::new(&integration.work_head, &integration_status)
                            .commits()
                            .cloned(),
                    ),
                    ReservationEvidenceState::Active { .. }
                    | ReservationEvidenceState::ReleasedWithoutCheckpoint { .. } => {},
                }
            }
        }
        Ok(())
    }

    fn for_ancestor(&self, ancestor: &GitObjectId) -> Reachability {
        self.by_ancestor
            .get(ancestor)
            .copied()
            .unwrap_or(Reachability::ObjectUnknown)
    }

    /// Whether `target_tip` contains a commit that holds the work of the predecessor.
    fn of_predecessor(
        &self,
        landing: PredecessorLanding<'_>,
        target_proof_commits: &[GitObjectId],
        target_tip: &GitObjectId,
    ) -> CrossTargetPredecessorReachability {
        // A proof that this pass made at `target_tip` is not in the batch.
        let at_target = |commit: &GitObjectId| {
            if commit == target_tip {
                Reachability::Ancestor
            } else {
                self.for_ancestor(commit)
            }
        };
        // A witness that this pass found is also not in the batch. The next pass reads it from the
        // journal, so it does not start a Git process here and is not an unknown object.
        let rewritten_witness = landing
            .rewritten_witness
            .filter(|witness| *witness == target_tip || self.by_ancestor.contains_key(*witness));
        let reachability = iter::once(landing.work_tip)
            .chain(target_proof_commits)
            .chain(landing.proving_trunk)
            .chain(rewritten_witness)
            .map(at_target)
            .collect::<Vec<_>>();
        if reachability.contains(&Reachability::Ancestor) {
            CrossTargetPredecessorReachability::Reached(target_tip.clone())
        } else if reachability.contains(&Reachability::ObjectUnknown) {
            CrossTargetPredecessorReachability::ObjectUnknown
        } else {
            CrossTargetPredecessorReachability::NotReached
        }
    }

    /// Classify commits introduced by this reconciliation after the first trunk batch.
    fn extend_for_snapshot(
        &mut self,
        repository: &git::RepositorySnapshot,
        trunk: &JudgedTargetTip,
        snapshots: &[RepositoryReservationSnapshot],
        reservations: &RetainedReservationSet,
        ordering_graph: &OrderingGraph,
        scope: RepositoryObservationScope,
    ) -> Result<(), ReservationReplayError> {
        let mut additional = Vec::new();
        for predecessor_id in observed_predecessors(ordering_graph, scope) {
            let Some(snapshot) = snapshots
                .iter()
                .find(|snapshot| snapshot.reservation_id == predecessor_id)
            else {
                continue;
            };
            let Some(landing) = PredecessorLanding::of(&snapshot.evidence) else {
                continue;
            };
            additional.push(landing.work_tip.clone());
            additional.extend(
                reservations
                    .reservation(predecessor_id)?
                    .target_proof_commits()
                    .iter()
                    .cloned(),
            );
        }
        let mut seen = HashSet::new();
        additional
            .retain(|commit| !self.by_ancestor.contains_key(commit) && seen.insert(commit.clone()));
        if additional.is_empty() {
            return Ok(());
        }
        let reachability = match trunk {
            JudgedTargetTip::Resolved(target) => {
                git::reachability_to_target(repository, &additional, target)
                    .unwrap_or_else(|_| vec![Reachability::ObjectUnknown; additional.len()])
            },
            JudgedTargetTip::ObjectUnknown => vec![Reachability::ObjectUnknown; additional.len()],
        };
        self.by_ancestor
            .extend(additional.into_iter().zip(reachability));
        Ok(())
    }

    fn target_history_after_phase_start(
        &self,
        phase_start: &GitObjectId,
    ) -> ScopedPatchTargetHistory<'_> {
        self.target_histories.after_phase_start(phase_start)
    }
}

/// The commits that hold the work of an ordering predecessor.
#[derive(Clone, Copy)]
struct PredecessorLanding<'evidence> {
    /// The protected tip, or the work head of a reservation without a checkpoint.
    work_tip:          &'evidence GitObjectId,
    /// The target tip that the current proof names.
    proving_trunk:     Option<&'evidence GitObjectId>,
    /// The commit that brought the work in a rewritten form, for example a squash. It can be
    /// older than `proving_trunk`.
    rewritten_witness: Option<&'evidence GitObjectId>,
}

impl<'evidence> PredecessorLanding<'evidence> {
    fn new(
        work_tip: &'evidence GitObjectId,
        integration_status: &'evidence IntegrationEvidenceStatus,
    ) -> Self {
        let rewritten_witness = match integration_status {
            IntegrationEvidenceStatus::Integrated {
                witness: IntegrationWitness::Historical(witness),
                ..
            } => Some(witness.as_ref()),
            IntegrationEvidenceStatus::Integrated {
                witness: IntegrationWitness::EvaluatedTrunk,
                ..
            }
            | IntegrationEvidenceStatus::NotIntegrated
            | IntegrationEvidenceStatus::TrunkRewritten
            | IntegrationEvidenceStatus::ObjectUnknown => None,
        };
        Self {
            work_tip,
            proving_trunk: proving_trunk(integration_status),
            rewritten_witness,
        }
    }

    fn released(
        protected_tip: &'evidence GitObjectId,
        disposition: &'evidence ReleaseDisposition,
        integration_status: &'evidence IntegrationEvidenceStatus,
    ) -> Self {
        let landing = Self::new(protected_tip, integration_status);
        match disposition.revalidation_subject() {
            ReleaseRevalidationSubject::RewrittenIntegration(witness) => Self {
                rewritten_witness: Some(witness.as_ref()),
                ..landing
            },
            ReleaseRevalidationSubject::ProtectedTip | ReleaseRevalidationSubject::None => landing,
        }
    }

    /// A reservation without a protected tip or a verified work head has no landing.
    fn of(evidence: &'evidence RepositoryReservationEvidence) -> Option<Self> {
        match evidence {
            RepositoryReservationEvidence::Outstanding {
                protected_tip,
                integration_status,
            } => Some(Self::new(protected_tip.as_ref(), integration_status)),
            RepositoryReservationEvidence::Released {
                protected_tip,
                disposition,
                integration_status,
            } => Some(Self::released(
                protected_tip.as_ref(),
                disposition,
                integration_status,
            )),
            RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint {
                integration,
                integration_status,
            } => Some(Self::new(&integration.work_head, integration_status)),
            RepositoryReservationEvidence::Active
            | RepositoryReservationEvidence::ReleasedWithoutCheckpoint { .. } => None,
        }
    }

    fn commits(self) -> impl Iterator<Item = &'evidence GitObjectId> {
        iter::once(self.work_tip)
            .chain(self.proving_trunk)
            .chain(self.rewritten_witness)
    }
}

/// Classify graph predecessors at `target_tip` with its existing batch.
///
/// `target_tip` is the repository trunk, or the proposed tip of a `ProposedLanding`.
fn cross_target_predecessor_evidence(
    ordering_graph: &OrderingGraph,
    repository_observation_scope: RepositoryObservationScope,
    reservations: &RetainedReservationSet,
    snapshots: &[RepositoryReservationSnapshot],
    target_tip: &JudgedTargetTip,
    reachability: &TargetIntegrationReachability,
) -> CrossTargetPredecessorEvidence {
    let by_reservation = snapshots
        .iter()
        .map(|snapshot| (snapshot.reservation_id, &snapshot.evidence))
        .collect::<HashMap<_, _>>();
    let evidence = observed_predecessors(ordering_graph, repository_observation_scope)
        .into_iter()
        .filter_map(|predecessor_id| {
            let evidence = by_reservation.get(&predecessor_id)?;
            let landing = PredecessorLanding::of(evidence)?;
            let outcome = match target_tip {
                JudgedTargetTip::Resolved(target_oid) => reachability.of_predecessor(
                    landing,
                    reservations
                        .reservation(predecessor_id)
                        .map_or_default(Reservation::target_proof_commits),
                    target_oid,
                ),
                JudgedTargetTip::ObjectUnknown => CrossTargetPredecessorReachability::ObjectUnknown,
            };
            Some((predecessor_id, outcome))
        })
        .collect();
    CrossTargetPredecessorEvidence::new(evidence)
}

/// Predecessors from the durable graph and a sequence request not yet appended to it.
fn observed_predecessors(
    ordering_graph: &OrderingGraph,
    repository_observation_scope: RepositoryObservationScope,
) -> HashSet<ReservationId> {
    let mut predecessors = ordering_graph
        .predecessors()
        .map(|predecessor| predecessor.reservation_id)
        .collect::<HashSet<_>>();
    if let RepositoryObservationScope::RequestedOrderingEdge { before, .. } =
        repository_observation_scope
    {
        predecessors.insert(before);
    }
    predecessors
}

/// Current tips that can become newly materialized integration proofs this pass.
fn observed_predecessor_target_tips(
    ordering_graph: &OrderingGraph,
    scope: RepositoryObservationScope,
    repository_trunk: &IntegrationTarget,
    reservation_targets: &HashMap<ReservationId, IntegrationTarget>,
    targets: &BTreeMap<IntegrationTarget, TargetObservation>,
) -> Vec<GitObjectId> {
    observed_predecessors(ordering_graph, scope)
        .into_iter()
        .filter_map(|id| reservation_targets.get(&id))
        .filter(|target| *target != repository_trunk)
        .filter_map(|target| targets.get(target))
        .filter_map(|observation| match observation {
            TargetObservation::Resolved(commit) => Some(commit.clone()),
            TargetObservation::Missing
            | TargetObservation::ExtentOnly(_)
            | TargetObservation::ObjectUnknown
            | TargetObservation::NotRead(_) => None,
        })
        .collect()
}

#[derive(Clone, Copy)]
enum EvidenceRevalidationObservation {
    /// Current git evidence or a retained durable verdict supplies the status.
    Apply,
    /// Keep the stored evidence even when the observation names a newer trunk.
    PreserveMaterialized,
    /// The lifecycle has no git evidence subject to revalidate.
    NotApplicable,
}

#[derive(Clone)]
enum ScopedPatchComparisonJournalUpdate {
    /// No new definitive verdict needs a journal record.
    Unchanged,
    /// A comparison ran but produced no durable verdict to retain.
    Attempted {
        subject: IntegrationProofSubjectRevision,
        target:  GitObjectId,
    },
    /// No retained verdict existed, and the comparison produced a definitive result.
    Checked {
        subject: IntegrationProofSubjectRevision,
        target:  GitObjectId,
        verdict: ScopedPatchEquivalenceVerdict,
        witness: IntegrationWitness,
    },
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct ScopedPatchEvaluationKey {
    phase_start_head: GitObjectId,
    protected_tip:    GitObjectId,
    target_trunk:     GitObjectId,
    scopes:           Vec<ScopedPatchEvaluationScope>,
    /// The comparison destination and location source, distinct from trunk admission.
    destination:      ScopedPatchComparisonDestination,
}

/// The immutable history and location evidence used by one scoped comparison.
#[derive(Clone, Eq, Hash, PartialEq)]
enum ScopedPatchComparisonDestination {
    /// Ordinary integration evidence compares to the admission trunk itself.
    Trunk,
    /// Rewrite acceptance compares to this mapped tip with explicitly located commits.
    Mapped {
        tip:          GitObjectId,
        destinations: Vec<GitObjectId>,
    },
}

struct ProposedTargetObservation {
    snapshot:            RepositorySnapshot,
    operations:          Vec<JournalOperation>,
    judged_reservations: HashSet<ReservationId>,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct ScopedPatchEvaluationScope {
    path:       ReservationScopePath,
    scope_kind: ScopedPatchEvaluationScopeKind,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum ScopedPatchEvaluationScopeKind {
    File,
    Tree,
}

impl From<ScopeKind> for ScopedPatchEvaluationScopeKind {
    fn from(scope_kind: ScopeKind) -> Self {
        match scope_kind {
            ScopeKind::File => Self::File,
            ScopeKind::Tree => Self::Tree,
        }
    }
}

/// Reuses identical proof inputs and admits one scoped comparison per trunk target.
///
/// The throttle bounds git cost for reservations no proof covers, where deferring costs nothing:
/// their materialized status already says the work is not in trunk, so a pass that skips the
/// comparison records and reports exactly what the previous one did. A reservation whose proof
/// still stands never reaches this budget at all -- [`IntegrationProofStanding::Holds`] answers
/// it from the batched ancestry query -- so a deferral can no longer unseat a proof.
#[derive(Clone, Default)]
struct ReconciliationScopedPatchEvaluationBudget {
    evaluations:       HashMap<ScopedPatchEvaluationKey, ScopedPatchIntegrationEvaluation>,
    evaluated_targets: HashSet<GitObjectId>,
    /// Each reservation whose rewrite cannot move, with its target commit. The new commits can
    /// have files that the reservation does not name, so its old commits get no comparison there.
    stopped_rewrites:  HashSet<(ReservationId, GitObjectId)>,
}

/// A fixed per-reconciliation budget shared by every pending successor target.
///
/// Reachability remains batched for all heads. Scoped equivalence is deliberately admitted once,
/// and durable attempt generations rotate the next cold target to the front on later passes.
#[derive(Default)]
enum ReconciliationSuccessorScopedPatchEvaluationBudget {
    /// The one admitted scoped comparison is still available.
    #[default]
    Unspent,
    /// The one admitted scoped comparison has already been performed.
    Spent,
}

impl ReconciliationSuccessorScopedPatchEvaluationBudget {
    fn evaluate(
        &mut self,
        evaluate: impl FnOnce() -> ScopedPatchComparison,
    ) -> SuccessorScopedPatchComparisonObservation {
        match self {
            Self::Spent => SuccessorScopedPatchComparisonObservation::Deferred,
            Self::Unspent => {
                *self = Self::Spent;
                SuccessorScopedPatchComparisonObservation::Observed(evaluate())
            },
        }
    }
}

enum SuccessorScopedPatchComparisonObservation {
    Observed(ScopedPatchComparison),
    Deferred,
}

/// The commit whose incorporation a successor must prove.
enum SuccessorIncorporationSubject {
    /// A fixed checkpoint permits ancestry or complete scoped equivalence.
    CheckpointTip(ProtectedReservationTip),
    /// A rewritten-integration witness requires the witness itself in successor ancestry.
    RewrittenIntegrationWitness(RewrittenIntegrationTrunkCommit),
}

impl SuccessorIncorporationSubject {
    /// Borrow the commit used by the grouped successor ancestry query.
    fn commit(&self) -> &GitObjectId {
        match self {
            Self::CheckpointTip(tip) => tip.as_ref(),
            Self::RewrittenIntegrationWitness(witness) => witness.as_ref(),
        }
    }
}

/// What the predecessor's own integration evidence contributes to a successor's incorporation.
enum PredecessorIntegrationProof {
    /// The predecessor's work reached trunk at this commit.
    ReachedTrunk(GitObjectId),
    /// Nothing on file says the work reached trunk, so no successor can inherit it from there.
    Unproven,
}

impl PredecessorIntegrationProof {
    const fn reached_trunk(&self) -> Option<&GitObjectId> {
        match self {
            Self::ReachedTrunk(trunk_oid) => Some(trunk_oid),
            Self::Unproven => None,
        }
    }
}

struct PredecessorSuccessorEvidenceSubject<'reservation> {
    incorporation_subject: SuccessorIncorporationSubject,
    reservation:           &'reservation Reservation,
    integration_proof:     PredecessorIntegrationProof,
    successor_heads:       Vec<GitObjectId>,
}

struct SuccessorScopedPatchEvaluationCandidate {
    predecessor_index:          usize,
    predecessor_reservation_id: ReservationId,
    subject:                    IntegrationProofSubjectRevision,
    phase_start_head:           GitObjectId,
    scopes:                     ReservationScopeSet,
    protected_tip:              GitObjectId,
    successor_head:             GitObjectId,
    target_history:             SuccessorScopedPatchTargetHistory,
    priority:                   ScopedPatchEvaluationPriority,
}

enum SuccessorScopedPatchTargetHistory {
    ProvenFirstParentInterval { commits: Vec<GitObjectId> },
    NeedsGitQueries,
}

impl SuccessorScopedPatchTargetHistory {
    fn as_git_evidence(&self) -> ScopedPatchTargetHistory<'_> {
        match self {
            Self::ProvenFirstParentInterval { commits } => {
                ScopedPatchTargetHistory::ProvenFirstParentInterval { commits }
            },
            Self::NeedsGitQueries => ScopedPatchTargetHistory::NeedsGitQueries,
        }
    }
}

/// What a predecessor's own recorded evidence says before any successor is consulted.
enum PredecessorEvidenceStanding {
    /// The predecessor holds a protected tip its successors can be measured against.
    Measurable {
        incorporation_subject: SuccessorIncorporationSubject,
        integration_proof:     PredecessorIntegrationProof,
    },
    /// The predecessor never reached a checkpoint, so no successor evidence applies to it.
    NoProtectedTip,
    /// The predecessor is released with `ReleaseRevalidationSubject::None`. This cancels the
    /// orders that wait for it, so no successor comparison has an effect. Replay ignores a saved
    /// comparison only if its proof subject matches the current proof subject.
    OrdersCancelled,
}

impl PredecessorEvidenceStanding {
    fn of(evidence: &RepositoryReservationEvidence) -> Self {
        let (incorporation_subject, integration_status) = match evidence {
            RepositoryReservationEvidence::Outstanding {
                protected_tip,
                integration_status,
            } => (
                SuccessorIncorporationSubject::CheckpointTip(protected_tip.clone()),
                integration_status,
            ),
            RepositoryReservationEvidence::Released {
                protected_tip,
                disposition,
                integration_status,
            } => {
                let subject = match disposition.revalidation_subject() {
                    ReleaseRevalidationSubject::RewrittenIntegration(witness) => {
                        SuccessorIncorporationSubject::RewrittenIntegrationWitness(witness.clone())
                    },
                    ReleaseRevalidationSubject::ProtectedTip => {
                        SuccessorIncorporationSubject::CheckpointTip(protected_tip.clone())
                    },
                    ReleaseRevalidationSubject::None => return Self::OrdersCancelled,
                };
                (subject, integration_status)
            },
            RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint {
                integration,
                integration_status,
            } => (
                SuccessorIncorporationSubject::RewrittenIntegrationWitness(
                    integration.target.clone(),
                ),
                integration_status,
            ),
            RepositoryReservationEvidence::Active
            | RepositoryReservationEvidence::ReleasedWithoutCheckpoint { .. } => {
                return Self::NoProtectedTip;
            },
        };
        Self::Measurable {
            incorporation_subject,
            integration_proof: match integration_status {
                IntegrationEvidenceStatus::Integrated { trunk_oid, .. } => {
                    PredecessorIntegrationProof::ReachedTrunk(trunk_oid.clone())
                },
                IntegrationEvidenceStatus::NotIntegrated
                | IntegrationEvidenceStatus::TrunkRewritten
                | IntegrationEvidenceStatus::ObjectUnknown => PredecessorIntegrationProof::Unproven,
            },
        }
    }
}

/// The grouped ancestry answers for the predecessor's incorporation subject, phase start, and the
/// trunk commit its integration proof names.
#[derive(Clone, Copy)]
struct PredecessorSuccessorReachability<'classification> {
    against_incorporation_subject: &'classification ProtectedTipSuccessorHeadClassification,
    since_phase_start:             &'classification ProtectedTipSuccessorHeadClassification,
    /// Absent when the predecessor holds no proof, so there is no trunk commit to ask about.
    against_reached_trunk:         Option<&'classification ProtectedTipSuccessorHeadClassification>,
}

impl PredecessorSuccessorReachability<'_> {
    /// Whether this successor head's history contains the commit the predecessor's proof names.
    fn reached_trunk_is_ancestor(&self, successor_head: &GitObjectId) -> bool {
        let Some(ProtectedTipSuccessorHeadClassification::Classified(classified_heads)) =
            self.against_reached_trunk
        else {
            return false;
        };
        classified_heads.iter().any(|classified_head| {
            matches!(
                classified_head,
                CandidateHeadReachability::Descendant { head, .. } if head == successor_head
            )
        })
    }

    /// First-parent commits each successor head gained since the predecessor's phase start.
    fn phase_start_target_histories(&self) -> HashMap<GitObjectId, Vec<GitObjectId>> {
        match self.since_phase_start {
            ProtectedTipSuccessorHeadClassification::AncestorObjectUnknown => HashMap::new(),
            ProtectedTipSuccessorHeadClassification::Classified(classified_heads) => {
                classified_heads
                    .iter()
                    .filter_map(|classified_head| match classified_head {
                        CandidateHeadReachability::Descendant {
                            head,
                            first_parent_commits_after_ancestor,
                        } => Some((head.clone(), first_parent_commits_after_ancestor.clone())),
                        CandidateHeadReachability::NotDescendant(_)
                        | CandidateHeadReachability::ObjectUnknown(_) => None,
                    })
                    .collect()
            },
        }
    }
}

/// Everything a pending scoped-patch candidate takes from its predecessor, fixed for the whole
/// classification of that predecessor's successor heads.
struct PendingScopedPatchCandidateContext<'subject> {
    evidence_subject:  &'subject PredecessorSuccessorEvidenceSubject<'subject>,
    predecessor_index: usize,
    subject_revision:  IntegrationProofSubjectRevision,
    target_histories:  HashMap<GitObjectId, Vec<GitObjectId>>,
}

impl PendingScopedPatchCandidateContext<'_> {
    fn candidate(
        &self,
        protected_tip: &ProtectedReservationTip,
        successor_head: &GitObjectId,
    ) -> SuccessorScopedPatchEvaluationCandidate {
        let predecessor = self.evidence_subject.reservation;
        SuccessorScopedPatchEvaluationCandidate {
            predecessor_index:          self.predecessor_index,
            predecessor_reservation_id: predecessor.id(),
            subject:                    self.subject_revision,
            phase_start_head:           predecessor.phase_start_head().as_ref().clone(),
            scopes:                     predecessor.scopes().clone(),
            protected_tip:              protected_tip.as_ref().clone(),
            successor_head:             successor_head.clone(),
            target_history:             self.target_histories.get(successor_head).map_or(
                SuccessorScopedPatchTargetHistory::NeedsGitQueries,
                |commits| SuccessorScopedPatchTargetHistory::ProvenFirstParentInterval {
                    commits: commits.clone(),
                },
            ),
            priority:                   predecessor
                .successor_scoped_patch_evaluation_priority(successor_head),
        }
    }
}

/// Incorporation verdicts reachability alone settled, plus the targets still awaiting one scoped
/// comparison.
///
/// The two fields are positionally coupled: every pending candidate's `predecessor_index` is a
/// position in `by_predecessor`, resolved by indexing when its comparison settles. Filtering,
/// reordering, or deduplicating `by_predecessor` between construction and settlement misaddresses
/// every later candidate, so rebuild the indices with it or do neither.
struct SuccessorIncorporationClassification {
    by_predecessor:      Vec<(ReservationId, PredecessorSuccessorIncorporation)>,
    pending_comparisons: Vec<SuccessorScopedPatchEvaluationCandidate>,
}

struct SuccessorIncorporationObservation {
    by_predecessor: Vec<(ReservationId, PredecessorSuccessorIncorporation)>,
    operations:     Vec<JournalOperation>,
}

impl ReconciliationScopedPatchEvaluationBudget {
    /// Whether [`Self::evaluate`] gives an answer for this key.
    fn admits(&self, key: &ScopedPatchEvaluationKey) -> bool {
        self.evaluations.contains_key(key) || !self.evaluated_targets.contains(&key.target_trunk)
    }

    /// Compare the old commits of `reservation_id` with `target`, unless its rewrite cannot move.
    fn evaluate_reservation(
        &mut self,
        reservation_id: ReservationId,
        key: ScopedPatchEvaluationKey,
        evaluate: impl FnOnce() -> ScopedPatchIntegrationEvaluation,
    ) -> ScopedPatchComparisonObservation {
        if self
            .stopped_rewrites
            .contains(&(reservation_id, key.target_trunk.clone()))
        {
            return ScopedPatchComparisonObservation::Deferred;
        }
        self.evaluate(key, evaluate)
    }

    fn evaluate(
        &mut self,
        scoped_patch_evaluation_key: ScopedPatchEvaluationKey,
        evaluate: impl FnOnce() -> ScopedPatchIntegrationEvaluation,
    ) -> ScopedPatchComparisonObservation {
        if let Some(scoped_patch_comparison) = self.evaluations.get(&scoped_patch_evaluation_key) {
            return ScopedPatchComparisonObservation::Observed(scoped_patch_comparison.clone());
        }
        if !self
            .evaluated_targets
            .insert(scoped_patch_evaluation_key.target_trunk.clone())
        {
            return ScopedPatchComparisonObservation::Deferred;
        }
        let scoped_patch_comparison = evaluate();
        self.evaluations
            .insert(scoped_patch_evaluation_key, scoped_patch_comparison.clone());
        ScopedPatchComparisonObservation::Observed(scoped_patch_comparison)
    }
}

/// The gate caller whose lifecycle rules govern the proposed-trunk decision.
#[derive(Clone, Copy)]
pub(crate) enum GateReconciliationPurpose {
    /// Settle actual-trunk work before deciding whether a proposed integration may proceed.
    PreparedDecision,
    /// Preserve reservation lifecycles so the committed integration consumes its forced permits.
    CommittedAudit,
}

/// Actual repository reconciliation and proposed-target constraints for one journal generation.
pub(crate) struct GateReconciliation {
    reconciliation:            ReconciliationPlan,
    constraints:               IntegrationConstraintProjection,
    reservations:              RetainedReservationSet,
    judged_reservations:       HashSet<ReservationId>,
    /// Unaccepted rewrite destinations still subject to the reservation's ordering holds.
    deferred_rewrite_subjects: Vec<DeferredRewriteIntegrationSubject>,
}

/// A gate decision committed together with any reconciliation and permit records.
pub(crate) struct GateReconciliationAction<Decision> {
    reconciliation: ReconciliationAction,
    decision:       Decision,
}

#[derive(Default)]
struct ReconciliationChanges {
    operations:              Vec<JournalOperation>,
    retention_repairs:       Vec<ReservationRetentionRefRepair>,
    retention_deletions:     Vec<ReservationId>,
    evidence:                Vec<ReconciledEvidence>,
    /// Reservations whose lost-evidence directive two consecutive passes have now derived.
    confirmed_lost_evidence: Vec<ReservationId>,
}

/// Commits that no record names. Each one needs a ref before this pass ends its reservation.
#[derive(Default)]
struct UnrecordedCommits {
    commits:       Vec<(ReservationId, GitObjectId)>,
    /// Reservations for which Git refused a ref. This pass does not end them.
    refused_refs:  Vec<(ReservationId, LedgerError)>,
    /// Reservations that this pass ends if Git accepts their refs.
    withheld_ends: Vec<ReservationId>,
}

/// Whether this pass ends a reservation for which all other conditions of the end are true.
enum PlannedEnd {
    Permitted,
    /// Git refused the ref of its commit.
    Withheld,
}

impl UnrecordedCommits {
    fn write_refs(&mut self, repository_root: &Path, reservations: &RetainedReservationSet) {
        self.refused_refs =
            git::protect_unrecorded_commits(repository_root, reservations, &self.commits);
    }

    /// Withhold and record the end of this reservation if Git refused its ref. Call this only when
    /// all other conditions for the end are true.
    fn plan_end(&mut self, reservation_id: ReservationId) -> PlannedEnd {
        if self
            .refused_refs
            .iter()
            .any(|(refused, _)| *refused == reservation_id)
        {
            self.withheld_ends.push(reservation_id);
            return PlannedEnd::Withheld;
        }
        PlannedEnd::Permitted
    }

    /// Add each refused ref to the `maintenance` that the command reports. Call this after the
    /// ledger lock is released, because the message looks for the holders of the Git lock.
    fn report_with(&self, maintenance: RetentionMaintenance) -> RetentionMaintenance {
        maintenance.with_refused_commit_refs(&self.refused_refs)
    }

    fn refused_reservations(&self) -> Vec<ReservationId> {
        self.refused_refs.iter().map(|(id, _)| *id).collect()
    }
}

struct ReconciliationAction {
    path_case:                     ReconciledPathCase,
    journal:                       PathBuf,
    common_git_directory:          PathBuf,
    cover_marker_publications:     Vec<(WorktreeContext, WorktreeId, CoordinationRunId)>,
    covers:                        TargetCovers,
    uncovered_paths:               UncoveredPaths,
    unread_holders:                UnreadHolders,
    marker_contexts:               Vec<WorktreeMarkerSweepContext>,
    repairs:                       CheckoutRepairs,
    repository_root:               PathBuf,
    object_reader:                 OperationObjectReader,
    retention_repairs:             Vec<ReservationRetentionRefRepair>,
    retention_deletions:           Vec<ReservationId>,
    /// Kept tips that their targets have. Their refs can go.
    landed_kept_work:              Vec<(ReservationId, GitObjectId)>,
    unrecorded_commits:            UnrecordedCommits,
    retention_transaction:         PreparedRetentionRefTransaction,
    retention_maintenance:         RetentionMaintenance,
    alert_subjects:                Vec<AlertSubject>,
    evidence:                      Vec<ReconciledEvidence>,
    /// Reservations whose lost-evidence directive has been derived by two consecutive passes.
    ///
    /// A single pass reads a repository that is still moving -- a push amends, a rebase lands, a
    /// pack is written -- so a judgement it derives alone is as likely to be an artifact of the
    /// moment as a fact about the work. `alert::for_lost_integration_evidence` therefore speaks
    /// only when the status a previous pass recorded and the status this pass derived agree the
    /// proof is gone. A proof genuinely lost is reported one pass late, and every transient
    /// disagreement the next pass overturns is never reported at all.
    confirmed_lost_evidence:       Vec<ReservationId>,
    repository_snapshot:           RepositorySnapshot,
    trunk_reachability:            TargetIntegrationReachability,
    recovered_bypass_reporting:    RecoveredBypassReporting,
    recovered_bypass_markers:      Vec<RecoveredPendingBypassMarker>,
    pending_bypass_imports:        Vec<PendingBypassMarkerImport>,
    /// Rewrite markers fully handled by the appended reconciliation.
    completed_rewrite_markers:     Vec<PendingBranchRewriteMarker>,
    /// Deferred markers whose definitive refusals must not consume future budgets.
    updated_rewrite_markers:       Vec<PendingBranchRewriteMarker>,
    unrecorded_bypass_occurrences: Vec<BypassOccurrenceTime>,
    trunk_resolution_calls:        u64,
    merge_extent_git_cost:         MergeExtentGitCost,
    settlements:                   Vec<ReconciledSettlement>,
    stale_unlanded:                Vec<StaleUnlandedReservation>,
    target_upstreams:              TargetUpstreams,
}

impl ReconciliationAction {
    fn prepare_retention(
        &mut self,
        resolved_candidates: &ResolvedBatchCommitCandidates,
    ) -> Result<(), ReconciliationBuildError> {
        self.retention_transaction = PreparedRetentionRefTransaction::prepare_reconciliation(
            &self.repository_root,
            &self.object_reader,
            &self.retention_repairs,
            &self.retention_deletions,
            resolved_candidates,
        )
        .map_err(ReconciliationBuildError::Git)?;
        Ok(())
    }

    /// Record the wait if the target lacks a cover.
    fn waits_for_cover(&mut self, id: ReservationId) -> bool {
        let target = self.repository_snapshot.recorded_target(id);
        self.covers.branches.get_mut(target).is_some_and(|cover| {
            if cover.state.check().is_ok() {
                return false;
            }
            cover.record_wait(id);
            true
        })
    }

    /// Ask `TargetUpstreams` whether this merged reservation can end in this pass.
    fn confirm_merge(&mut self, reservation_id: ReservationId) -> MergeConfirmation {
        self.target_upstreams.confirm_merge(
            &self.object_reader,
            &self.repository_snapshot,
            reservation_id,
        )
    }
}

#[derive(Clone, Copy)]
struct ActiveHolder {
    worktree_id:         WorktreeId,
    coordination_run_id: CoordinationRunId,
}

struct AlertSubject {
    reservation_id:    ReservationId,
    worktree_liveness: WorktreeLiveness,
}

#[derive(Clone, Copy)]
enum RepositoryObservationScope {
    CurrentOrderingGraph,
    RequestedOrderingEdge {
        before: ReservationId,
        after:  ReservationId,
    },
}

/// Whether this reconciliation may end active runs whose work trunk already contains.
#[derive(Clone, Copy)]
enum MergedRunEndings {
    /// End every such run in this append.
    End,
    /// `MergedRunEndings::CheckpointRequested` permits the named phase to checkpoint beside
    /// independent runs.
    CheckpointRequested {
        reservation_id: ReservationId,
        worktree_id:    WorktreeId,
    },
    /// Leave them for a later reconciliation, so drift attributes a new commit to its run first.
    Defer,
}

impl MergedRunEndings {
    /// The reservation that the release command names.
    const fn requested(self) -> Option<ReservationId> {
        match self {
            Self::CheckpointRequested { reservation_id, .. } => Some(reservation_id),
            Self::End | Self::Defer => None,
        }
    }
}

/// What one reconciliation caller chooses to observe, report and end.
#[derive(Clone, Copy)]
struct ReconciliationRequest<'read> {
    repository_observation_scope: RepositoryObservationScope,
    recovered_bypass_reporting:   RecoveredBypassReporting,
    merged_run_endings:           MergedRunEndings,
    stale_scope_releases:         StaleScopeReleases,
    target_upstream_reads:        TargetUpstreamReads,
    holder_status_read:           HolderStatusRead<'read>,
}

/// How much of the status of each other worktree a drift call must read.
#[cfg_attr(test, derive(Debug, Eq, PartialEq))]
pub(crate) enum ForeignHolderRead {
    /// The answer can depend on each changed file of the other worktree.
    Complete,
    /// The answer depends only on these files. A drift call names the changed and dirty files of
    /// the acting worktree, and [`holder_read_in_worktree`] adds the files of the reservations.
    Judged(Vec<ReservationScopePath>),
}

/// How much of the status of the worktree of `holder` can change this answer or a later edit check.
/// It is complete when an active reservation of another worktree holds a folder.
///
/// The check permits an edit of a file that the acting reservation holds from the recorded
/// protection. So each file that an active reservation holds must have its current protection
/// in each worktree other than its own, also when a third worktree makes this reconciliation.
///
/// `reservations` must be the set of the current preparation. Another process can add a claim
/// during the call, and that claim adds its files to the next preparation.
fn holder_read_in_worktree(
    acting: &[ReservationScopePath],
    reservations: &RetainedReservationSet,
    holder: WorktreeId,
) -> ForeignHolderRead {
    let mut judged = acting.iter().collect::<HashSet<_>>();
    for reservation in reservations.iter().filter(|reservation| {
        reservation.actor().worktree != holder
            && matches!(reservation.lifecycle(), ReservationLifecycle::Active)
    }) {
        for scope in reservation.scopes().as_slice() {
            match scope.kind {
                ScopeKind::File => {
                    judged.insert(&scope.path);
                },
                ScopeKind::Tree => return ForeignHolderRead::Complete,
            }
        }
    }
    ForeignHolderRead::Judged(judged.into_iter().cloned().collect())
}

/// How one reconciliation reads the status of each holder worktree.
#[derive(Clone, Copy)]
enum HolderStatusRead<'read> {
    /// Read the complete status, so the pass records each uncommitted change.
    Complete,
    /// Wait until the drift call names its files, then read only these files.
    JudgedFiles(&'read OnceLock<ForeignHolderRead>),
}

/// Answer the waiting holder reads when the observation ends without an answer.
struct ForeignHolderReadAnswer<'read>(&'read OnceLock<ForeignHolderRead>);

impl Drop for ForeignHolderReadAnswer<'_> {
    fn drop(&mut self) { self.0.get_or_init(|| ForeignHolderRead::Complete); }
}

/// Stale-scope reads run during board maintenance or recovery of a full reservation ledger.
/// This choice also controls the comparison of an orphan's uncovered target with the trunk.
#[derive(Clone, Copy)]
enum StaleScopeReleases {
    Observe,
    Defer,
}

/// Recover capacity only after a locked claim decision finds the reservation limit reached.
pub(crate) fn reconcile_for_claim_capacity(
    repository: &git::RepositorySnapshot,
    ledger: &Ledger,
    config: &BerthConfig,
) -> Result<ReconciliationReport, ReconcileError> {
    reconcile_with_open_ledger(
        &repository.fresh_observation(),
        ledger,
        config,
        ReconciliationRequest {
            repository_observation_scope: RepositoryObservationScope::CurrentOrderingGraph,
            recovered_bypass_reporting:   RecoveredBypassReporting::Defer,
            merged_run_endings:           MergedRunEndings::Defer,
            stale_scope_releases:         StaleScopeReleases::Observe,
            // This recovery also runs for an edit hook, which must not read the remote.
            target_upstream_reads:        TargetUpstreamReads::Deferred,
            holder_status_read:           HolderStatusRead::Complete,
        },
        ReportReservations::CopyReplay,
    )
}

/// Reconcile the board, checking stale scopes and upstreams only for an explicit invocation.
pub(crate) fn reconcile_for_board(
    invocation_directory: &Path,
    recovered_bypass_reporting: RecoveredBypassReporting,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    let (stale_scope_releases, target_upstream_reads) = match EngineAnswerOccasion::current() {
        EngineAnswerOccasion::DirectInvocation => {
            (StaleScopeReleases::Observe, TargetUpstreamReads::Allowed)
        },
        EngineAnswerOccasion::CompletedBashCall | EngineAnswerOccasion::OpeningSession => {
            (StaleScopeReleases::Defer, TargetUpstreamReads::Deferred)
        },
    };
    reconcile_and_end_merged_runs(
        invocation_directory,
        Ledger::open_from_discovered_worktree,
        recovered_bypass_reporting,
        stale_scope_releases,
        target_upstream_reads,
    )
}

/// Refresh an open terminal board without a network read that would stop its display.
pub(crate) fn reconcile_for_board_refresh(
    invocation_directory: &Path,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    reconcile_and_end_merged_runs(
        invocation_directory,
        Ledger::open_from_discovered_worktree,
        RecoveredBypassReporting::Report,
        StaleScopeReleases::Observe,
        TargetUpstreamReads::Deferred,
    )
}

/// Reconcile after a drift call recorded an incursion, so that the hook can state which incidents
/// are outstanding.
///
/// The ledger loads the same small state as the drift call. The next board read reports the
/// recovered bypass markers and checks the stale scopes.
pub(crate) fn reconcile_for_incursion_alert(
    invocation_directory: &Path,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    reconcile_and_end_merged_runs(
        invocation_directory,
        Ledger::open_for_drift,
        RecoveredBypassReporting::Defer,
        StaleScopeReleases::Defer,
        TargetUpstreamReads::Deferred,
    )
}

/// Reconcile the ledger that `open_ledger` opens, and end each merged run.
fn reconcile_and_end_merged_runs(
    invocation_directory: &Path,
    open_ledger: impl FnOnce(&WorktreeContext) -> Result<Ledger, LedgerError>,
    recovered_bypass_reporting: RecoveredBypassReporting,
    stale_scope_releases: StaleScopeReleases,
    target_upstream_reads: TargetUpstreamReads,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    let context = WorktreeContext::discover(invocation_directory)?;
    let config = match BerthConfig::read(&context.configuration_lookup())? {
        Enrollment::Enrolled(config) => config,
        Enrollment::Unconfigured {
            expected_configuration_path,
        } => {
            return Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            });
        },
    };
    let ledger = open_ledger(&context)?;
    let repository = git::RepositorySnapshot::new(context);
    reconcile_with_open_ledger(
        &repository,
        &ledger,
        &config,
        ReconciliationRequest {
            repository_observation_scope: RepositoryObservationScope::CurrentOrderingGraph,
            recovered_bypass_reporting,
            merged_run_endings: MergedRunEndings::End,
            stale_scope_releases,
            target_upstream_reads,
            holder_status_read: HolderStatusRead::Complete,
        },
        ReportReservations::CopyReplay,
    )
    .map(Enrollment::Enrolled)
}

/// Reconcile every retained reservation before a stateful command consumes it.
pub(crate) fn reconcile(
    invocation_directory: &Path,
    recovered_bypass_reporting: RecoveredBypassReporting,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    reconcile_with_scope(
        invocation_directory,
        RepositoryObservationScope::CurrentOrderingGraph,
        recovered_bypass_reporting,
        TargetUpstreamReads::Deferred,
        |_| MergedRunEndings::End,
    )
}

/// Reconcile a typed command that may read target branches from their remotes.
pub(crate) fn reconcile_with_upstream_reads(
    invocation_directory: &Path,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    reconcile_with_scope(
        invocation_directory,
        RepositoryObservationScope::CurrentOrderingGraph,
        RecoveredBypassReporting::Defer,
        TargetUpstreamReads::Allowed,
        |_| MergedRunEndings::End,
    )
}

/// Select `MergedRunEndings::CheckpointRequested` for the phase named by the release command.
pub(crate) fn reconcile_for_release(
    invocation_directory: &Path,
    reservation_id: ReservationId,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    reconcile_with_scope(
        invocation_directory,
        RepositoryObservationScope::CurrentOrderingGraph,
        RecoveredBypassReporting::Defer,
        TargetUpstreamReads::Allowed,
        |worktree_id| MergedRunEndings::CheckpointRequested {
            reservation_id,
            worktree_id,
        },
    )
}

/// Proof that full reconciliation cannot add or answer an overlap on the edited path.
#[derive(Clone, Copy)]
pub(crate) struct DisjointEditProof {
    position: ReplayPosition,
}

impl DisjointEditProof {
    pub(crate) fn matches_replay(self, position: ReplayPosition) -> bool {
        self.position == position
    }
}

/// One read of the holders that found no work in the edited path.
///
/// The read of all the worktrees takes time, and a holder can commit during it. Thus this is not
/// yet a proof.
pub(crate) struct DisjointEditObservation {
    registry: WorktreeRegistry,
    /// The worktrees with a live reservation.
    holders:  HashSet<WorktreeId>,
    position: ReplayPosition,
}

impl DisjointEditObservation {
    /// Read the HEAD of each holder again, and give the proof when no HEAD moved.
    pub(crate) fn prove(&self, repository: &git::RepositorySnapshot) -> Option<DisjointEditProof> {
        let unchanged = self.holders.is_empty()
            || matches!(
                self.registry
                    .compare_holder_heads(repository, &self.holders),
                Ok(git::WorktreeHeadComparison::Unchanged)
            );
        unchanged.then_some(DisjointEditProof {
            position: self.position,
        })
    }
}

/// Observe that whole-worktree reconciliation cannot add or answer an overlap on this path.
///
/// Only `DisjointEditObservation::prove` makes this answer a proof.
pub(crate) fn observe_edit_path(
    repository: &git::RepositorySnapshot,
    reservations: &ReservationFacts,
    acting_worktree: WorktreeId,
    repository_trunk: &IntegrationTarget,
    edit_scope: &ReservationScope,
    path_case: PathCase,
    position: ReplayPosition,
) -> Option<DisjointEditObservation> {
    let _step = GateStep::EditPathObservation.enter();
    if (path_case == PathCase::Insensitive && !edit_scope.path.as_str().is_ascii())
        || reservations.foreign_protection_overlaps(edit_scope, acting_worktree, path_case)
        || !permit::pending_branch_rewrite_markers(repository.common_directory())
            .is_ok_and(|markers| markers.is_empty())
    {
        return None;
    }
    let live = || {
        reservations.iter().filter(|reservation| {
            !matches!(
                reservation.lifecycle(),
                ReservationLifecycle::Released { .. }
            )
        })
    };
    if live().any(|reservation| {
        reservation.actor().worktree == acting_worktree
            || reservation.target().or_trunk(repository_trunk) != repository_trunk
            || matches!(
                reservation.merge_extent(),
                MergeExtent::NotDerived { .. } | MergeExtent::Unavailable { .. }
            )
    }) {
        return None;
    }

    let registry = WorktreeRegistry::read(repository).ok()?;
    let unproven_paths = registry
        .enrollment_candidates()
        .iter()
        .filter(|candidate| match candidate {
            WorktreeEnrollmentCandidate::Eligible(context)
                if context.administrative_directory()
                    == repository.context().administrative_directory() =>
            {
                false
            },
            WorktreeEnrollmentCandidate::Eligible(context) => !matches!(
                git::RepositorySnapshot::edited_path_status_at(
                    context.repository_root(),
                    &edit_scope.path,
                    path_case,
                ),
                Ok(git::EditedPathStatus::Clean)
            ),
            WorktreeEnrollmentCandidate::Unavailable { .. } => true,
        })
        .count();
    if unproven_paths != 0 {
        return None;
    }

    let object_reader = repository.object_reader();
    let trunk = git::IntegrationProofRef::resolve(&object_reader, repository_trunk.short_name())
        .and_then(|proof| proof.commit(&object_reader))
        .ok()?;
    for reservation in live() {
        if !holder_commit_protection_is_disjoint(
            repository,
            &registry,
            reservation,
            &trunk,
            edit_scope,
            path_case,
        ) {
            return None;
        }
    }
    let holders = live()
        .map(|reservation| reservation.actor().worktree)
        .collect();
    Some(DisjointEditObservation {
        registry,
        holders,
        position,
    })
}

fn holder_commit_protection_is_disjoint(
    repository: &git::RepositorySnapshot,
    registry: &WorktreeRegistry,
    reservation: &Reservation,
    trunk: &GitObjectId,
    edit_scope: &ReservationScope,
    path_case: PathCase,
) -> bool {
    let WorktreeLivenessObservation {
        liveness: WorktreeLiveness::Live,
        relocation: WorktreeRelocation::Unchanged,
        head: WorktreeHead::Resolved(head),
    } = registry.classify(
        reservation.actor().repository,
        repository.common_directory(),
        reservation,
    )
    else {
        return false;
    };
    let is_disjoint = |tip: &GitObjectId, purpose| {
        repository
            .unmerged_branch_paths(reservation.worktree_root().as_ref(), trunk, tip, purpose)
            .is_ok_and(|(paths, _)| {
                paths
                    .into_iter()
                    .all(|path| !edit_scope.overlaps(&ReservationScope::file(path), path_case))
            })
    };
    if !is_disjoint(&head, MergePurpose::HolderFiles) {
        return false;
    }
    // Only the reservation's own paths on its claim branch have protection after the holder leaves
    // the branch. A holder that is still on the branch needs no more reads.
    let ClaimHeadSnapshot::Branch { full_ref, .. } = reservation.head_snapshot() else {
        return true;
    };
    if registry
        .context_for_branch(full_ref)
        .is_some_and(|context| {
            context.repository_root() == AsRef::<Path>::as_ref(reservation.worktree_root())
        })
        || !reservation
            .scopes()
            .as_slice()
            .iter()
            .any(|scope| scope.overlaps(edit_scope, path_case))
    {
        return true;
    }
    match reservation.claim_branch_tip(repository.repository_root()) {
        Ok(Some(tip)) => tip == head || is_disjoint(&tip, MergePurpose::PreviousClaim),
        Ok(None) => true,
        Err(_) => false,
    }
}

/// Retain immutable object evidence throughout check's decision and acquisition passes.
pub(crate) fn reconcile_for_check(
    repository: &git::RepositorySnapshot,
    ledger: &Ledger,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    let context = repository.context();
    let config = match BerthConfig::read(&context.configuration_lookup())? {
        Enrollment::Enrolled(config) => config,
        Enrollment::Unconfigured {
            expected_configuration_path,
        } => {
            return Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            });
        },
    };
    reconcile_with_open_ledger(
        &repository.fresh_observation(),
        ledger,
        &config,
        ReconciliationRequest {
            repository_observation_scope: RepositoryObservationScope::CurrentOrderingGraph,
            recovered_bypass_reporting:   RecoveredBypassReporting::Defer,
            merged_run_endings:           MergedRunEndings::End,
            stale_scope_releases:         StaleScopeReleases::Defer,
            target_upstream_reads:        TargetUpstreamReads::Deferred,
            holder_status_read:           HolderStatusRead::Complete,
        },
        ReportReservations::CopyReplay,
    )
    .map(Enrollment::Enrolled)
}

/// Reconcile once while retaining the discovered worktree and opened ledger for drift.
///
/// The ledger keeps one journal replay for all transactions of the drift call. `observe` runs
/// again when it read a reservation set without a fact that it needed.
///
/// `observe` also names the files that decide how much status each other worktree must give. The
/// reconciliation usually waits without the mutation lock. After repeated conflicts, it can
/// wait with the lock. Do not acquire that lock in `observe`.
pub(crate) fn reconcile_for_drift<ConcurrentObservation>(
    invocation_directory: &Path,
    mut observe: impl FnMut(
        &git::RepositorySnapshot,
        &Ledger,
        Arc<RetainedReservationSet>,
    ) -> (ConcurrentObservation, ForeignHolderRead)
    + Send,
) -> Result<Enrollment<ReconciledDriftPreflight<ConcurrentObservation>>, ReconcileError>
where
    ConcurrentObservation: Send,
{
    let worktree_context = WorktreeContext::discover(invocation_directory)?;
    match BerthConfig::read(&worktree_context.configuration_lookup())? {
        Enrollment::Enrolled(berth_config) => {
            let ledger = Ledger::open_for_drift(&worktree_context)?;
            let mut observed = drift_observation_reservations_after_current_marker_sweep(
                &worktree_context,
                &ledger,
            )?;
            let observation_reservations = Arc::clone(&observed.reservations);
            let repository = git::RepositorySnapshot::new(worktree_context.clone());
            let holder_read = OnceLock::new();
            PassTimes::holder_groups(HolderGroups::await_drift);
            let (report, observation) = thread::scope(|scope| {
                let observation_worker = scope.spawn(|| {
                    let _answer = ForeignHolderReadAnswer(&holder_read);
                    let (observation, read) =
                        observe(&repository, &ledger, observation_reservations);
                    holder_read.get_or_init(|| {
                        // The observation runs again, and its files can then change.
                        if observed.reservations.has_history_request() {
                            ForeignHolderRead::Complete
                        } else {
                            read
                        }
                    });
                    observation
                });
                let report = reconcile_with_open_ledger(
                    &repository,
                    &ledger,
                    &berth_config,
                    ReconciliationRequest {
                        repository_observation_scope:
                            RepositoryObservationScope::CurrentOrderingGraph,
                        recovered_bypass_reporting:   RecoveredBypassReporting::Defer,
                        // Post-commit drift must attribute the commit before its run can end.
                        merged_run_endings:           MergedRunEndings::Defer,
                        stale_scope_releases:         StaleScopeReleases::Defer,
                        target_upstream_reads:        TargetUpstreamReads::Deferred,
                        holder_status_read:           HolderStatusRead::JudgedFiles(&holder_read),
                    },
                    ReportReservations::ShareWhenCurrent(&observed),
                );
                let observation = observation_worker.join().map_err(|_| {
                    ReconcileError::ConcurrentObservationWorkerPanicked(
                        worktree_context.repository_root().to_owned(),
                    )
                });
                (report, observation)
            });
            let report = report?;
            let mut observation = observation?;
            // Each read loads what the previous set lacked, so the loop ends.
            while observed.reservations.has_history_request() {
                observed = read_observed_reservations(&worktree_context, &ledger)?;
                (observation, _) =
                    observe(&repository, &ledger, Arc::clone(&observed.reservations));
            }
            Ok(Enrollment::Enrolled(ReconciledDriftPreflight {
                repository,
                report,
                ledger,
                observation,
            }))
        },
        Enrollment::Unconfigured {
            expected_configuration_path,
        } => Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }),
    }
}

fn read_observed_reservations(
    worktree_context: &WorktreeContext,
    ledger: &Ledger,
) -> Result<ObservedReservations, ReconcileError> {
    ledger
        .read_drift_reservations(|reservations, position| {
            reservations.map(|reservations| ObservedReservations {
                position,
                reservations: Arc::new(reservations.clone()),
            })
        })?
        .map_err(|error| ReconcileError::Replay(worktree_context.journal_path(), error))
}

/// First identity creation and marker changes require the mutation lock.
/// Read an existing identity without the lock.
fn drift_observation_reservations_after_current_marker_sweep(
    worktree_context: &WorktreeContext,
    ledger: &Ledger,
) -> Result<ObservedReservations, ReconcileError> {
    let worktree_identity = ledger::worktree_identity(worktree_context)?;
    let observed = read_observed_reservations(worktree_context, ledger)?;
    let names_active_run = |run| {
        observed.reservations.iter().any(|reservation| {
            reservation.is_active_for_coordination_run_and_worktree(run, worktree_identity.id)
        })
    };
    if !Ledger::has_coordination_run_marker(worktree_context, worktree_identity.id)
        || matches!(
            worktree_context.existing_coordination_run(worktree_identity.id),
            Ok(ExistingCoordinationRun::Present(run)) if names_active_run(run)
        )
    {
        return Ok(observed);
    }
    let outcome = ledger
        .transact_with_committed_action(
            worktree_identity.id,
            CoordinationRunId::new(),
            |state| match state.reservations() {
                Ok(reservations) => {
                    CommittedActionValidation::AlreadySatisfied(ObservedReservations {
                        position:     state.replay_position(),
                        reservations: Arc::new(reservations.clone()),
                    })
                },
                Err(error) => CommittedActionValidation::Reject(ReconcileError::Replay(
                    worktree_context.journal_path(),
                    error,
                )),
            },
            |observed| {
                worktree_context
                    .sweep_coordination_run_marker(worktree_identity.id, |run| {
                        observed.reservations.iter().any(|reservation| {
                            reservation.is_active_for_coordination_run_and_worktree(
                                run,
                                worktree_identity.id,
                            )
                        })
                    })
                    .map_err(ReconcileError::Ledger)?;
                Ok::<_, ReconcileError>(observed)
            },
        )
        .map_err(|error| match error {
            LedgerCommittedActionError::Transaction(error) => ReconcileError::Transaction(error),
            LedgerCommittedActionError::Action(error) => error,
        })?;
    match outcome {
        LedgerCommittedActionOutcome::AlreadySatisfied { output, .. } => Ok(output),
        LedgerCommittedActionOutcome::Rejected(error) => Err(error),
        LedgerCommittedActionOutcome::Appended { .. } => Err(
            ReconcileError::UnexpectedDriftPreflightMutation(worktree_context.journal_path()),
        ),
    }
}

/// Reconcile with the ordering graph that would result if one request is admitted.
pub(crate) fn reconcile_for_sequence(
    invocation_directory: &Path,
    before: ReservationId,
    after: ReservationId,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    reconcile_with_scope(
        invocation_directory,
        RepositoryObservationScope::RequestedOrderingEdge { before, after },
        RecoveredBypassReporting::Defer,
        TargetUpstreamReads::Deferred,
        |_| MergedRunEndings::End,
    )
}

fn reconcile_with_scope(
    invocation_directory: &Path,
    repository_observation_scope: RepositoryObservationScope,
    recovered_bypass_reporting: RecoveredBypassReporting,
    target_upstream_reads: TargetUpstreamReads,
    select_merged_run_endings: impl FnOnce(WorktreeId) -> MergedRunEndings,
) -> Result<Enrollment<ReconciliationReport>, ReconcileError> {
    let worktree_context = WorktreeContext::discover(invocation_directory)?;
    match BerthConfig::read(&worktree_context.configuration_lookup())? {
        Enrollment::Enrolled(berth_config) => reconcile_enrolled(
            &worktree_context,
            &berth_config,
            repository_observation_scope,
            recovered_bypass_reporting,
            target_upstream_reads,
            select_merged_run_endings,
        )
        .map(Enrollment::Enrolled),
        Enrollment::Unconfigured {
            expected_configuration_path,
        } => Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }),
    }
}

/// Reconcile only after [`BerthConfig::read`] proves that this worktree is enrolled.
fn reconcile_enrolled(
    worktree_context: &WorktreeContext,
    berth_config: &BerthConfig,
    repository_observation_scope: RepositoryObservationScope,
    recovered_bypass_reporting: RecoveredBypassReporting,
    target_upstream_reads: TargetUpstreamReads,
    select_merged_run_endings: impl FnOnce(WorktreeId) -> MergedRunEndings,
) -> Result<ReconciliationReport, ReconcileError> {
    let ledger = Ledger::open_from_discovered_worktree(worktree_context)?;
    let worktree_id = ledger::worktree_identity(worktree_context)?.id;
    let repository = git::RepositorySnapshot::new(worktree_context.clone());
    reconcile_with_open_ledger(
        &repository,
        &ledger,
        berth_config,
        ReconciliationRequest {
            repository_observation_scope,
            recovered_bypass_reporting,
            merged_run_endings: select_merged_run_endings(worktree_id),
            stale_scope_releases: StaleScopeReleases::Defer,
            target_upstream_reads,
            holder_status_read: HolderStatusRead::Complete,
        },
        ReportReservations::CopyReplay,
    )
}

/// Reconcile through one ledger already located from `worktree_context`.
fn reconcile_with_open_ledger(
    repository: &git::RepositorySnapshot,
    ledger: &Ledger,
    berth_config: &BerthConfig,
    request: ReconciliationRequest<'_>,
    report_reservations: ReportReservations<'_>,
) -> Result<ReconciliationReport, ReconcileError> {
    let _step = GateStep::Reconciliation.enter();
    let mut report = reconcile_with_open_ledger_once(
        repository,
        ledger,
        berth_config,
        request,
        &TargetUpstreams::default(),
        report_reservations,
        PassReason::current(),
    )?;
    if report
        .covers
        .branches
        .values()
        .any(|cover| matches!(cover.state, CoverState::Pending))
    {
        let fresh = repository.fresh_observation();
        let covered = reconcile_with_open_ledger_once(
            &fresh,
            ledger,
            berth_config,
            request,
            &report.target_upstreams,
            report_reservations,
            PassReason::NewCover,
        )?;
        report = report.followed_by(covered);
    }
    let mut saved_work_observation = None;
    // The journal shows no merge when only the local target has the saved work. A release by hand
    // then reads the remote, because the push can be there already. Without a permitted read, the
    // answer must stay the same as for an unpushed merge.
    if let MergedRunEndings::CheckpointRequested { reservation_id, .. } = request.merged_run_endings
        && !target_upstreams::remote_reads_disabled()
        && report
            .journal_snapshot
            .reservations()
            .reservation(reservation_id)
            .is_ok_and(|reservation| {
                unconfirmed_merge::remote_can_confirm_saved_work(
                    &report.object_reader,
                    &report.repository_snapshot,
                    reservation,
                    |target, commit| saved_work_observation = Some((target, commit)),
                )
            })
    {
        report.target_upstreams.confirm_merge(
            &report.object_reader,
            &report.repository_snapshot,
            reservation_id,
        );
    }
    // No journal lock is held here, so other agents do not wait for the network.
    if matches!(request.target_upstream_reads, TargetUpstreamReads::Allowed)
        && matches!(
            report.target_upstreams.read_awaited(
                repository.context().repository_root(),
                |target| {
                    if let Some((branch, commit)) = &saved_work_observation
                        && branch == target
                    {
                        return BeforeRead::observed(&report.object_reader, target, Some(commit));
                    }
                    BeforeRead::from_pass(
                        &report.object_reader,
                        target,
                        report.repository_snapshot.targets().get(target),
                    )
                },
            ),
            UpstreamReadOutcome::Updated
        )
    {
        let fresh = git::RepositorySnapshot::new(repository.context().clone());
        let confirmed = reconcile_with_open_ledger_once(
            &fresh,
            ledger,
            berth_config,
            request,
            &report.target_upstreams,
            report_reservations,
            PassReason::RemoteRead,
        )?;
        report
            .target_upstreams
            .compare_awaited(&confirmed.object_reader, &confirmed.repository_snapshot);
        report = report.followed_by(confirmed);
    }
    Ok(report)
}

fn reconcile_with_open_ledger_once(
    initial_repository: &git::RepositorySnapshot,
    ledger: &Ledger,
    berth_config: &BerthConfig,
    request: ReconciliationRequest<'_>,
    target_upstreams: &TargetUpstreams,
    report_reservations: ReportReservations<'_>,
    reason: PassReason,
) -> Result<ReconciliationReport, ReconcileError> {
    let _reason = reason.enter();
    let worktree_context = initial_repository.context();
    let requested = request.merged_run_endings.requested();
    let mut observation_pass = ReconciliationObservationPass::SharedInitial;
    let ledger_repository = ledger.repository_identity()?;
    let journal_mutation_actor = ledger::resolve_identity(worktree_context)?
        .journal_mutation_actor_for(CoordinationRunId::new());
    retry_rewrite_reconciliation(
        || {
            let outcome = ledger
                .transact_reconciliation_then(
                    journal_mutation_actor.worktree_id,
                    journal_mutation_actor.coordination_run_id,
                    |state| {
                        let _time = DecisionTime::start();
                        let observation = observation_pass.bind(state, initial_repository);
                        let rewrite_repository = observation.repository();
                        let preflight = match read_rewrite_preflight(
                            rewrite_repository,
                            berth_config,
                            requested,
                            || {
                                observation
                                    .state()
                                    .reservations()
                                    .map(|reservations| {
                                        // A rewrite can change a released reservation.
                                        reservations.require_complete_history();
                                        reservations.clone()
                                    })
                                    .map_err(|error| {
                                        ReconcileError::Replay(
                                            worktree_context.journal_path(),
                                            error,
                                        )
                                    })
                            },
                        ) {
                            Ok(preflight) => PreparedRewriteReconciliation {
                                repository: rewrite_repository,
                                preflight,
                            },
                            Err(error) => return ReconciliationValidation::Reject(error),
                        };
                        match prepare_reconciliation_transaction(
                            observation.state(),
                            berth_config,
                            request,
                            target_upstreams,
                            ledger_repository,
                            preflight,
                        ) {
                            Ok(prepared) => ReconciliationValidation::Apply {
                                operations:             prepared.operations,
                                cover_actors:           prepared.cover_actors,
                                recoverable_operations: prepared.recoverable_operations,
                                action:                 prepared.action,
                            },
                            Err(error) => ReconciliationValidation::Reject(
                                ReconcileError::planning(worktree_context, error),
                            ),
                        }
                    },
                    |action: ReconciliationAction, state, recoverable_failures| {
                        action.commit_repairs(state, recoverable_failures)
                    },
                    |action, state, _| {
                        action.finish(
                            state,
                            journal_mutation_actor.worktree_id,
                            report_reservations,
                        )
                    },
                )
                .map_err(|error| match error {
                    LedgerCommittedActionError::Transaction(error) => {
                        ReconcileError::Transaction(error)
                    },
                    LedgerCommittedActionError::Action(error) => error,
                })?;
            reconciliation_report(outcome)
        },
        |error| matches!(error, ReconcileError::RewriteSubjectChanged(_)),
    )
}

fn reconciliation_report(
    outcome: LedgerReconciliationOutcome<ReconcileError, ReconciliationReport>,
) -> Result<ReconciliationReport, ReconcileError> {
    match outcome {
        LedgerReconciliationOutcome::Appended {
            output: mut report,
            session_mapping_publication,
        } => {
            report.session_mapping_publication = session_mapping_publication;
            Ok(report)
        },
        LedgerReconciliationOutcome::Rejected(error) => Err(error),
    }
}

/// Retry a preflight invalidated by a concurrent transaction, at most three times.
/// The caller classifies only rejected validation; committed actions must never be repeated.
pub(crate) fn retry_rewrite_reconciliation<Output, Failure>(
    mut attempt: impl FnMut() -> Result<Output, Failure>,
    subject_changed: impl Fn(&Failure) -> bool,
) -> Result<Output, Failure> {
    let mut result = attempt();
    for _ in 1..3 {
        if !result.as_ref().is_err_and(&subject_changed) {
            break;
        }
        let _reason = PassReason::RewriteChanged.enter();
        result = attempt();
    }
    result
}

/// The outstanding phase revision a rewrite candidate must still describe under the lock.
#[derive(Clone)]
struct RewriteSubjectValidation {
    /// Reservation nominated by the rewrite map.
    reservation_id: ReservationId,
    /// The baseline, protected tip, and scopes used to nominate or accept the rewrite.
    subject:        IntegrationProofSubjectRevision,
}

impl RewriteSubjectValidation {
    /// Capture the phase revision used by a rewrite candidate.
    const fn capture(reservation: &Reservation) -> Self {
        Self {
            reservation_id: reservation.id(),
            subject:        reservation.integration_proof_subject_revision(),
        }
    }

    /// A replayed lifecycle and revision must still describe the nominated outstanding phase.
    fn accepts(&self, reservations: &RetainedReservationSet) -> bool {
        reservations
            .reservation(self.reservation_id)
            .is_ok_and(|reservation| {
                matches!(
                    reservation.lifecycle(),
                    ReservationLifecycle::Outstanding { .. }
                ) && reservation.integration_proof_subject_revision() == self.subject
            })
    }
}

/// Rewrite destinations that must retain ordering holds until their content check completes.
#[derive(Clone)]
struct DeferredRewriteIntegrationSubject {
    /// The outstanding phase expected after all accepted preflight resnapshots.
    validation:     RewriteSubjectValidation,
    /// Candidate commits identify entry only; they never certify protected contents.
    rewritten_tips: Vec<GitObjectId>,
}

impl DeferredRewriteIntegrationSubject {
    /// Follow a later rewrite even while the reservation retains its original anchors.
    fn follow_rewrite(&mut self, marker: &PendingBranchRewriteMarker) {
        let destinations = marker
            .rewrite
            .pairs
            .iter()
            .filter(|pair| self.rewritten_tips.contains(&pair.old))
            .map(|pair| pair.new.clone())
            .collect::<Vec<_>>();
        if destinations.is_empty() {
            return;
        }
        for tip in destinations
            .into_iter()
            .chain(marker.rewrite.new_tips.iter().cloned())
        {
            if !self.rewritten_tips.contains(&tip) {
                self.rewritten_tips.push(tip);
            }
        }
    }
}

/// Concurrent readers share the initial pass; invalidation always starts fresh mutable facts.
enum ReconciliationObservationPass {
    SharedInitial,
    Retry,
}

impl ReconciliationObservationPass {
    fn bind<'replay>(
        &mut self,
        state: ReplayedLedgerState<'replay>,
        repository: &git::RepositorySnapshot,
    ) -> GenerationBoundReconciliation<'replay> {
        let repository = match self {
            Self::SharedInitial => repository.clone(),
            Self::Retry => repository.fresh_observation(),
        };
        *self = Self::Retry;
        GenerationBoundReconciliation { state, repository }
    }
}

/// Mutable repository facts belong to precisely the ledger generation being prepared.
/// A retry constructs another observation through the same operation object reader.
pub(crate) struct GenerationBoundReconciliation<'replay> {
    state:      ReplayedLedgerState<'replay>,
    repository: git::RepositorySnapshot,
}

impl<'replay> GenerationBoundReconciliation<'replay> {
    pub(crate) fn new(
        state: ReplayedLedgerState<'replay>,
        repository: &git::RepositorySnapshot,
    ) -> Self {
        Self {
            state,
            repository: repository.fresh_observation(),
        }
    }

    pub(crate) const fn state(&self) -> &ReplayedLedgerState<'replay> { &self.state }

    pub(crate) const fn repository(&self) -> &git::RepositorySnapshot { &self.repository }
}

/// A rewrite preflight bound to the observation that must judge its transaction.
/// The consumer receives the repository only through this value, so it cannot
/// substitute a fresh snapshot or object reader between preflight and planning.
#[derive(Clone)]
pub(crate) struct PreparedRewriteReconciliation<'operation> {
    repository: &'operation git::RepositorySnapshot,
    preflight:  RewriteReconciliationPreflight,
}

/// The mapped tips of refused moves that the marker pairs must identify on a retry.
type RefusedRewriteTips = HashMap<ReservationId, HashMap<PathBuf, GitObjectId>>;

/// Accepted rewrite proofs, deferred entry candidates, and their shared comparison budget.
#[derive(Clone, Default)]
struct RewriteReconciliationPreflight {
    /// Sequential expected subjects; multiple maps may advance the same reservation.
    validations:            Vec<RewriteSubjectValidation>,
    /// Accepted replacements, in the same order as their expected subjects.
    operations:             Vec<JournalOperation>,
    /// Markers with no deferred candidates, retired only after append.
    completed_markers:      Vec<PendingBranchRewriteMarker>,
    /// Partial marker progress published by the committed action.
    updated_markers:        Vec<PendingBranchRewriteMarker>,
    /// The pass removes each refused tip that the last matching pair identifies.
    tips_without_pair:      RefusedRewriteTips,
    /// Pending destinations conservatively included in the gate's entry decision.
    deferred_subjects:      Vec<DeferredRewriteIntegrationSubject>,
    /// The new commit of each rewrite that did not move its checkpoint. No record names it.
    rewritten_commits:      Vec<(ReservationId, GitObjectId)>,
    /// The commits of each phase that the judgments read, also from before a moved checkpoint.
    phase_commits:          HashMap<ReservationId, HashSet<GitObjectId>>,
    /// Shared admission and comparison cache for this reconciliation pass.
    budget:                 ReconciliationScopedPatchEvaluationBudget,
    /// One comparison for each target, only for the rewrites that cannot move.
    stopped_budget:         ReconciliationScopedPatchEvaluationBudget,
    /// Extra trunk reads used to admit mapped acceptance before the locked observation.
    trunk_resolution_calls: u64,
}

/// Why a rewrite proof cannot be projected onto the prepared reservation replay.
#[derive(Debug)]
enum RewriteProjectionError {
    /// A concurrent transaction changed the phase that was checked.
    RewriteSubjectChanged(ReservationId),
    /// The accepted replacement does not form a valid reservation state.
    Reservation(ReservationReplayError),
}

impl RewriteReconciliationPreflight {
    /// Keep the commits of a judged phase for [`unmoved_rewritten_commits`].
    fn record_phase_commits(
        &mut self,
        reservation_id: ReservationId,
        phase: impl IntoIterator<Item = GitObjectId>,
    ) {
        self.phase_commits
            .entry(reservation_id)
            .or_default()
            .extend(phase);
    }

    /// Retain nominated destinations without claiming that their protected contents match.
    fn defer_subject(
        &mut self,
        reservation: &Reservation,
        marker: &PendingBranchRewriteMarker,
        destinations: impl Iterator<Item = GitObjectId>,
    ) {
        self.deferred_subjects
            .push(DeferredRewriteIntegrationSubject {
                validation:     RewriteSubjectValidation::capture(reservation),
                rewritten_tips: marker
                    .rewrite
                    .new_tips
                    .iter()
                    .cloned()
                    .chain(destinations)
                    .collect(),
            });
    }

    /// Check each preflight proof against the preparation generation before projecting facts.
    fn project<'replay>(
        &self,
        reservations: &'replay RetainedReservationSet,
    ) -> Result<Cow<'replay, RetainedReservationSet>, RewriteProjectionError> {
        let mut projected = Cow::Borrowed(reservations);
        for (validation, operation) in self.validations.iter().zip(&self.operations) {
            if !validation.accepts(&projected) {
                return Err(RewriteProjectionError::RewriteSubjectChanged(
                    validation.reservation_id,
                ));
            }
            projected = Cow::Owned(
                projected
                    .with_pending_resnapshots(std::slice::from_ref(operation))
                    .map_err(RewriteProjectionError::Reservation)?,
            );
        }
        for subject in &self.deferred_subjects {
            if !subject.validation.accepts(&projected) {
                return Err(RewriteProjectionError::RewriteSubjectChanged(
                    subject.validation.reservation_id,
                ));
            }
        }
        Ok(projected)
    }
}

/// The ordered history and introduced commits belonging to one rewritten tip.
struct RewrittenTipHistory {
    /// Complete first-parent history from the root through the rewritten tip.
    first_parent_commits: Vec<GitObjectId>,
    /// Commits introduced by this branch's rewrite, fixed when the event was recorded.
    created:              RewriteCreatedCommits,
}

/// The branch chosen for a rewrite subject, or a Git failure that defers it.
enum RewriteTargetJudgment {
    Available(IntegrationTarget),
    Unavailable,
}

/// Per-preflight branch judgments and the tip observations they select.
#[derive(Default)]
struct RewriteTargetObservations {
    judgments: BTreeMap<IntegrationTarget, RewriteTargetJudgment>,
    tips:      BTreeMap<IntegrationTarget, Result<GitObjectId, GitError>>,
}

/// Observe one recorded target only once across the rewrite subjects in a preflight.
fn rewrite_target_judgment<'cache, ErrorType>(
    judgments: &'cache mut BTreeMap<IntegrationTarget, RewriteTargetJudgment>,
    recorded_target: &IntegrationTarget,
    observe: impl FnOnce(&IntegrationTarget) -> Result<IntegrationTarget, ErrorType>,
) -> &'cache RewriteTargetJudgment {
    judgments.entry(recorded_target.clone()).or_insert_with(|| {
        observe(recorded_target).map_or(
            RewriteTargetJudgment::Unavailable,
            RewriteTargetJudgment::Available,
        )
    })
}

/// Reuse one target tip observation across every rewrite subject at that branch.
fn rewrite_target_tip<'cache, ErrorType>(
    target_tips: &'cache mut BTreeMap<IntegrationTarget, Result<GitObjectId, ErrorType>>,
    target: &IntegrationTarget,
    resolution_calls: &mut u64,
    resolve: impl FnOnce(&IntegrationTarget) -> Result<GitObjectId, ErrorType>,
) -> &'cache Result<GitObjectId, ErrorType> {
    target_tips.entry(target.clone()).or_insert_with(|| {
        *resolution_calls += 1;
        resolve(target)
    })
}

enum RewriteTargetTip<'cache> {
    Resolved(&'cache GitObjectId),
    Unavailable,
}

fn rewrite_target_tip_for_reservation<'cache>(
    repository: &git::RepositorySnapshot,
    reservation_id: ReservationId,
    reservations: &RetainedReservationSet,
    repository_trunk: &IntegrationTarget,
    observations: &'cache mut RewriteTargetObservations,
    resolution_calls: &mut u64,
) -> Result<RewriteTargetTip<'cache>, ReconcileError> {
    let repository_root = repository.repository_root();
    let target = reservations
        .target_of(reservation_id, repository_trunk)
        .map_err(|error| ReconcileError::Replay(repository.context().journal_path(), error))?;
    let RewriteTargetJudgment::Available(judging_target) =
        rewrite_target_judgment(&mut observations.judgments, &target, |target| {
            target
                .judging_branch(repository_root, repository_trunk)
                .map(|judgment| judgment.target().clone())
        })
    else {
        return Ok(RewriteTargetTip::Unavailable);
    };
    Ok(rewrite_target_tip(
        &mut observations.tips,
        judging_target,
        resolution_calls,
        |target| reservation::current_trunk(&repository.object_reader(), target.short_name()),
    )
    .as_ref()
    .map_or(RewriteTargetTip::Unavailable, RewriteTargetTip::Resolved))
}

/// Read ready maps and check protected contents while no ledger mutation lock is held.
pub(crate) fn prepare_rewrite_reconciliation<'operation>(
    repository: &'operation git::RepositorySnapshot,
    ledger: &Ledger,
    berth_config: &BerthConfig,
) -> Result<PreparedRewriteReconciliation<'operation>, ReconcileError> {
    Ok(PreparedRewriteReconciliation {
        repository,
        preflight: read_rewrite_preflight(repository, berth_config, None, || {
            ledger
                .read_validated_journal()?
                .into_reservations()
                .map_err(|error| ReconcileError::Replay(repository.context().journal_path(), error))
        })?,
    })
}

/// Read the pending rewrites, and move the checkpoints that the budget permits.
///
/// One pass admits one comparison for each target commit. A release judges its reservation at once,
/// so `requested` is first in all markers. The other reservations then read the same markers.
fn read_rewrite_preflight(
    repository: &git::RepositorySnapshot,
    berth_config: &BerthConfig,
    requested: Option<ReservationId>,
    read_reservations: impl FnOnce() -> Result<RetainedReservationSet, ReconcileError>,
) -> Result<RewriteReconciliationPreflight, ReconcileError> {
    let worktree_context = repository.context();
    let mut preflight = RewriteReconciliationPreflight::default();
    let pending = permit::pending_branch_rewrite_markers(worktree_context.common_git_directory())?;
    if pending.is_empty() {
        return Ok(preflight);
    }
    let markers = pending
        .iter()
        .filter(|marker| rewrite_is_ready(marker))
        .cloned()
        .collect::<Vec<_>>();
    let mut reservations = read_reservations()?;
    let judgment_history =
        rewrite_judgment_history(repository.repository_root(), &markers, &reservations);
    let mut rewrites = markers
        .iter()
        .enumerate()
        .map(|(position, marker)| PendingRewrite {
            judgment_history: &judgment_history,
            marker:           marker.clone(),
            // Unavailable first-parent histories defer affected subjects, not unrelated markers.
            histories:        rewritten_tip_histories(repository.repository_root(), marker)
                .unwrap_or_default(),
            others:           OtherRewrites::around(&markers, position),
        })
        .collect::<Vec<_>>();
    let requested_then_others: [Vec<ReservationId>; 2] = reservations
        .iter()
        .map(Reservation::id)
        .partition::<Vec<_>, _>(|id| Some(*id) == requested)
        .into();
    let repository_trunk = berth_config
        .repository_trunk()
        .map_err(ConfigError::InvalidTrunk)?;
    let mut target_observations = RewriteTargetObservations::default();
    let mut complete = rewrites.len();
    for candidates in requested_then_others {
        complete = complete.min(import_rewrites(
            repository,
            &mut rewrites,
            &candidates,
            &mut reservations,
            &repository_trunk,
            &mut target_observations,
            &mut preflight,
        )?);
    }
    let mut markers = rewrites.into_iter().map(|rewrite| rewrite.marker);
    preflight.completed_markers = markers.by_ref().take(complete).collect();
    preflight.updated_markers = markers.collect();
    for subject in &mut preflight.deferred_subjects {
        // A later map may accept another replacement for this same outstanding phase.
        subject.validation = RewriteSubjectValidation::capture(
            reservations
                .reservation(subject.validation.reservation_id)
                .map_err(|error| ReconcileError::Replay(worktree_context.journal_path(), error))?,
        );
    }
    preflight.rewritten_commits = unmoved_rewritten_commits(
        repository.repository_root(),
        &pending,
        &reservations,
        &preflight.rewritten_commits,
        std::mem::take(&mut preflight.phase_commits),
        &mut preflight.tips_without_pair,
    );
    Ok(preflight)
}

/// Whether the worktree of this marker has no rebase in progress.
fn rewrite_is_ready(marker: &PendingBranchRewriteMarker) -> bool {
    WorktreeOperation::observe(&marker.rewrite.worktree_administrative_directory)
        != WorktreeOperation::Rebase
}

/// List the newest commit of each rewrite that is not the checkpoint of its reservation.
///
/// The target can have the protected commits already, so the reservation can end in this pass. The
/// new commit then needs its ref first. `markers` has also the rewrites that this pass cannot
/// judge: those of a rebase in progress, and those with a history that Git cannot read.
///
/// A marker belongs to a reservation if it rewrites a commit from
/// [`git::RewritePhase::known_commits`] or a new commit of an earlier marker.
/// The last such pair has the newest commit, also when the rewrite dropped the last protected
/// commit. `mapped` has the commit of each judged rewrite, which can be above that pair after a
/// split.
fn unmoved_rewritten_commits(
    repository_root: &Path,
    markers: &[PendingBranchRewriteMarker],
    reservations: &RetainedReservationSet,
    mapped: &[(ReservationId, GitObjectId)],
    mut phase_commits: HashMap<ReservationId, HashSet<GitObjectId>>,
    tips_without_pair: &mut RefusedRewriteTips,
) -> Vec<(ReservationId, GitObjectId)> {
    let mut unmoved = Vec::new();
    // An earlier pass can have written the ref of a refused rewrite and deleted its marker.
    let held = git::held_commits(repository_root).unwrap_or_default();
    let mut outstanding = Vec::new();
    let mut phases = Vec::new();
    for reservation in reservations.iter() {
        let ReservationLifecycle::Outstanding { protected_tip } = reservation.lifecycle() else {
            continue;
        };
        let id = reservation.id();
        let tips = reservation
            .replaced_protected_tips()
            .iter()
            .chain([protected_tip])
            .map(AsRef::as_ref)
            .chain(held.get(&id).into_iter().flat_map(HeldCommits::commits));
        outstanding.push((id, protected_tip));
        phases.push(git::RewritePhase::new(
            reservation.phase_start_head().as_ref(),
            tips,
            phase_commits.remove(&id).unwrap_or_default(),
        ));
    }
    git::RewritePhase::read_all(repository_root, &mut phases);
    for ((id, protected_tip), phase) in outstanding.into_iter().zip(phases) {
        let mut known = phase.known_commits();
        let mut newest = mapped
            .iter()
            .filter(|(mapped_id, _)| *mapped_id == id)
            .map(|(_, commit)| commit)
            .collect::<HashSet<_>>();
        known.extend(newest.iter().copied().cloned());
        for marker in markers {
            let pairs = &marker.rewrite.pairs;
            let Some(last) = pairs.iter().rfind(|pair| known.contains(&pair.old)) else {
                continue;
            };
            for pair in pairs {
                newest.remove(&pair.old);
            }
            newest.insert(&last.new);
            // A later pass skips a completed subject. It then has only the last matching pair.
            if let Some(tips) = tips_without_pair.get_mut(&id)
                && tips.get(&marker.path) == Some(&last.new)
            {
                tips.remove(&marker.path);
            }
            // After a reset without hooks, a later marker can start at any commit before or in this
            // rewrite. A split gives new commits that no pair names.
            let rewritten = pairs
                .iter()
                .filter(|pair| known.contains(&pair.old))
                .map(|pair| &pair.new)
                .chain(
                    marker
                        .rewrite
                        .created_commits
                        .iter()
                        .filter(|commit| pairs.iter().all(|pair| pair.new != **commit)),
                )
                .cloned()
                .collect::<Vec<_>>();
            known.extend(rewritten);
        }
        newest.remove(protected_tip.as_ref());
        unmoved.extend(newest.into_iter().map(|commit| (id, commit.clone())));
    }
    unmoved
}

/// Read the checkpoints that need a judgment for at least one ready marker.
fn rewrite_judgment_history(
    root: &Path,
    markers: &[PendingBranchRewriteMarker],
    reservations: &RetainedReservationSet,
) -> RewriteJudgmentHistory {
    let mut ranges = Vec::new();
    for reservation in reservations.iter() {
        if let ReservationLifecycle::Outstanding { protected_tip } = reservation.lifecycle()
            && markers
                .iter()
                .any(|marker| !rewrite_subject_is_complete(marker, reservation))
        {
            ranges.push((
                reservation.phase_start_head().as_ref(),
                protected_tip.as_ref(),
            ));
        }
    }
    git::RewriteJudgmentHistory::read(root, &ranges)
}

/// A marker that is ready for import, with the histories that all its reservations use.
struct PendingRewrite<'history> {
    judgment_history: &'history RewriteJudgmentHistory,
    marker:           PendingBranchRewriteMarker,
    /// Empty when Git cannot read them.
    histories:        Vec<RewrittenTipHistory>,
    others:           OtherRewrites,
}

impl PendingRewrite<'_> {
    /// Only a possible match needs the order that Git gives to `map_phase_interval`.
    fn candidate(
        &self,
        root: &Path,
        reservation: &Reservation,
        protected_tip: &ProtectedReservationTip,
        preflight: &mut RewriteReconciliationPreflight,
    ) -> OutstandingRewriteCandidate<'_> {
        let start = reservation.phase_start_head().as_ref();
        if let RewritePhaseRange::Known(commits) =
            self.judgment_history.phase(start, protected_tip.as_ref())
            && !self
                .marker
                .rewrite
                .pairs
                .iter()
                .any(|pair| commits.contains(&pair.old))
        {
            preflight.record_phase_commits(reservation.id(), commits.iter().cloned());
            return OutstandingRewriteCandidate::NotMapped;
        }
        let old_phase = protected_phase_commits(root, reservation, protected_tip);
        if let Ok(commits) = &old_phase {
            preflight.record_phase_commits(reservation.id(), commits.iter().cloned());
        }
        outstanding_rewrite_candidate(
            reservation,
            protected_tip,
            old_phase.as_deref(),
            &self.marker,
            &self.histories,
            &self.others,
        )
    }
}

/// The pairs of the pending markers before and after one marker, in the order of the markers.
///
/// Each reservation reads the markers at its own speed. Thus the ledger can name the commits of a
/// sibling from before an earlier marker, or from after a later one.
struct OtherRewrites {
    earlier: Vec<RewriteMapPair>,
    later:   Vec<RewriteMapPair>,
}

impl OtherRewrites {
    fn around(markers: &[PendingBranchRewriteMarker], position: usize) -> Self {
        let pairs = |markers: &[PendingBranchRewriteMarker]| {
            markers
                .iter()
                .flat_map(|marker| marker.rewrite.pairs.iter().cloned())
                .collect()
        };
        let (earlier, rest) = markers.split_at(position);
        Self {
            earlier: pairs(earlier),
            later:   pairs(rest.get(1..).unwrap_or_default()),
        }
    }
}

/// Import `rewrites` in their order for `candidates`.
///
/// Return how many markers are complete for them. A marker after a deferred one is not complete,
/// because the deferred reservation follows it in a later pass.
fn import_rewrites(
    repository: &git::RepositorySnapshot,
    rewrites: &mut [PendingRewrite<'_>],
    candidates: &[ReservationId],
    reservations: &mut RetainedReservationSet,
    repository_trunk: &IntegrationTarget,
    target_observations: &mut RewriteTargetObservations,
    preflight: &mut RewriteReconciliationPreflight,
) -> Result<usize, ReconcileError> {
    let earlier_subjects = preflight.deferred_subjects.len();
    let mut complete = rewrites.len();
    for (position, rewrite) in rewrites.iter_mut().enumerate() {
        for subject in preflight
            .deferred_subjects
            .iter_mut()
            .skip(earlier_subjects)
        {
            subject.follow_rewrite(&rewrite.marker);
        }
        let deferred = import_rewrite_candidates(
            repository,
            rewrite,
            candidates,
            reservations,
            repository_trunk,
            target_observations,
            preflight,
        )?;
        if deferred {
            complete = complete.min(position);
        }
    }
    Ok(complete)
}

/// Read the first-parent history of each new tip of `marker`.
fn rewritten_tip_histories(
    repository_root: &Path,
    marker: &PendingBranchRewriteMarker,
) -> Result<Vec<RewrittenTipHistory>, GitError> {
    let mut tips = if marker.rewrite.new_tips.is_empty() {
        marker.rewrite.pairs.iter().map(|pair| &pair.new).collect()
    } else {
        marker.rewrite.new_tips.iter().collect::<Vec<_>>()
    };
    let mut distinct_tips = HashSet::new();
    tips.retain(|tip| distinct_tips.insert(*tip));
    tips.into_iter()
        .map(|tip| {
            Ok(RewrittenTipHistory {
                first_parent_commits: gate::rewritten_first_parent_history(repository_root, tip)?,
                created:              RewriteCreatedCommits::from_commits(
                    marker.rewrite.created_commits.iter().cloned(),
                ),
            })
        })
        .collect()
}

/// The rewritten commits of a phase.
struct RewrittenPhase<'rewrite> {
    interval: MappedPhaseInterval,
    /// The created commits from the tip of `interval` down to the base of the rewrite, newest
    /// first.
    commits:  Vec<RewrittenCommit>,
    others:   &'rewrite OtherRewrites,
}

impl RewrittenPhase<'_> {
    /// The created commits below the start of `interval`, newest first.
    fn lower_commits(&self) -> impl Iterator<Item = &RewrittenCommit> + Clone {
        self.commits
            .iter()
            .skip_while(move |rewritten| rewritten.commit != self.interval.phase_start_head)
    }

    /// The commits before the rewrite whose work `commit` has. A commit that the rewrite did not
    /// create has none.
    fn sources(&self, commit: &GitObjectId) -> &[GitObjectId] {
        self.commits
            .iter()
            .find(|rewritten| &rewritten.commit == commit)
            .map_or(&[], |rewritten| rewritten.sources.as_slice())
    }

    /// List `commit` and each commit that has its work before or after a pending rewrite.
    fn versions<'phase>(&'phase self, commit: &'phase GitObjectId) -> Vec<&'phase GitObjectId> {
        let mut later = vec![commit];
        for pair in &self.others.later {
            if later.contains(&&pair.old) {
                later.push(&pair.new);
            }
        }
        let mut versions = self
            .sources(commit)
            .iter()
            .chain([commit])
            .collect::<Vec<_>>();
        for pair in self.others.earlier.iter().rev() {
            if versions.contains(&&pair.new) {
                versions.push(&pair.old);
            }
        }
        versions.append(&mut later);
        versions
    }
}

/// The target commit and the trunk that a rewritten checkpoint is compared with.
#[derive(Clone, Copy)]
struct RewriteTarget<'target> {
    tip:              &'target GitObjectId,
    repository_trunk: &'target IntegrationTarget,
}

/// Whether a pending marker locates an outstanding phase or must retain its entry candidates.
enum OutstandingRewriteCandidate<'rewrite> {
    /// The map gives no interval for this phase, or the reservation already has that interval.
    NotMapped,
    /// Missing history leaves these destinations subject to conservative ordering holds.
    HistoryUnavailable(Vec<GitObjectId>),
    /// Located anchors still need a scoped content comparison before acceptance.
    Mapped(RewrittenPhase<'rewrite>),
}

/// Read the commits that `reservation` protects now, oldest first.
fn protected_phase_commits(
    repository_root: &Path,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
) -> Result<Vec<GitObjectId>, GitError> {
    gate::rewrite_phase_commits(
        repository_root,
        reservation.phase_start_head().as_ref(),
        protected_tip.as_ref(),
    )
}

/// Locate the phase while keeping unavailable Git facts distinct from a refused mapping.
fn outstanding_rewrite_candidate<'rewrite>(
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    old_phase: Result<&[GitObjectId], &GitError>,
    marker: &PendingBranchRewriteMarker,
    histories: &[RewrittenTipHistory],
    others: &'rewrite OtherRewrites,
) -> OutstandingRewriteCandidate<'rewrite> {
    let Ok(old_phase) = old_phase else {
        return OutstandingRewriteCandidate::HistoryUnavailable(
            marker
                .rewrite
                .pairs
                .iter()
                .map(|pair| pair.new.clone())
                .collect(),
        );
    };
    let destinations = marker
        .rewrite
        .pairs
        .iter()
        .filter(|pair| old_phase.contains(&pair.old))
        .map(|pair| &pair.new)
        .collect::<Vec<_>>();
    if destinations.is_empty() {
        return OutstandingRewriteCandidate::NotMapped;
    }
    if histories.is_empty() {
        return OutstandingRewriteCandidate::HistoryUnavailable(
            destinations.into_iter().cloned().collect(),
        );
    }
    histories
        .iter()
        .filter(|history| {
            destinations
                .iter()
                .all(|tip| history.first_parent_commits.contains(tip))
        })
        .find_map(|history| {
            match rewrite_map::map_phase_interval(
                &marker.rewrite.pairs,
                old_phase,
                &history.first_parent_commits,
                &history.created,
            ) {
                PhaseRewriteMapping::Mapped(interval) => {
                    let commits = rewrite_map::rewritten_commits(
                        &marker.rewrite.pairs,
                        &interval.protected_tip,
                        &history.first_parent_commits,
                        &history.created,
                    );
                    Some(RewrittenPhase {
                        interval,
                        commits,
                        others,
                    })
                },
                PhaseRewriteMapping::Refused => None,
            }
        })
        .filter(|RewrittenPhase { interval, .. }| {
            &interval.phase_start_head != reservation.phase_start_head().as_ref()
                || &interval.protected_tip != protected_tip.as_ref()
        })
        .map_or(
            OutstandingRewriteCandidate::NotMapped,
            OutstandingRewriteCandidate::Mapped,
        )
}

/// What a rewrite does with the checkpoint of an outstanding reservation.
enum MappedPhaseOutcome {
    /// The new commits replace the protected commits.
    Moves(Box<JournalOperation>),
    /// The new commits do not have all the protected work.
    Refused,
    /// Git gave no answer, the budget is used, or the new commits gave no checkpoint. A later pass
    /// tries again.
    Waits,
}

/// Decide whether the mapped commits replace the protected commits of `reservation`.
///
/// The new checkpoint names each file of `rewritten_checkpoint` that `reservation` does not hold.
/// Without that list, the reservation can end before the target has the file.
///
/// The checkpoint comes before the comparison. A rewrite that cannot move thus does not use the one
/// comparison of the target, which another reservation needs for its end.
/// [`stopped_phase_outcome`] compares such a rewrite with its own budget.
fn mapped_phase_outcome(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    target: RewriteTarget<'_>,
    rewritten_phase: &RewrittenPhase<'_>,
    preflight: &mut RewriteReconciliationPreflight,
) -> MappedPhaseOutcome {
    let interval = &rewritten_phase.interval;
    let key = mapped_phase_key(reservation, protected_tip, target.tip, interval);
    if !preflight.budget.admits(&key) {
        return MappedPhaseOutcome::Waits;
    }
    let Ok(checkpoint) = rewritten_checkpoint(
        repository,
        reservations,
        reservation,
        target,
        rewritten_phase,
    ) else {
        return stopped_phase_outcome(
            repository.repository_root(),
            reservation,
            protected_tip,
            interval,
            key,
            preflight,
        );
    };
    match compare_mapped_phase(
        repository.repository_root(),
        reservation,
        protected_tip,
        interval,
        key,
        &mut preflight.budget,
    ) {
        ScopedPatchComparisonObservation::Observed(
            ScopedPatchIntegrationEvaluation::Equivalent(_),
        ) => MappedPhaseOutcome::Moves(Box::new(JournalOperation::Resnapshot {
            reservation_id: reservation.id(),
            snapshot:       ReservationSnapshot::Outstanding {
                phase_start_head: Some(ProtectedPhaseStartHead::from(checkpoint.phase_start_head)),
                protected_tip:    ProtectedReservationTip::from(interval.protected_tip.clone()),
                trunk_oid:        target.tip.clone(),
                accepted_files:   checkpoint.accepted_files,
            },
        })),
        ScopedPatchComparisonObservation::Observed(ScopedPatchIntegrationEvaluation::Different) => {
            MappedPhaseOutcome::Refused
        },
        ScopedPatchComparisonObservation::Observed(
            ScopedPatchIntegrationEvaluation::Unavailable
            | ScopedPatchIntegrationEvaluation::HistoricalEvidenceUnavailable,
        )
        | ScopedPatchComparisonObservation::Deferred => MappedPhaseOutcome::Waits,
    }
}

/// Decide whether a rewrite waits when its new commits gave no checkpoint, for example because a
/// file name is not valid. The wait can stay until a person corrects the cause.
///
/// A rewrite that does not have all the protected work does not wait, because no checkpoint can
/// accept it.
fn stopped_phase_outcome(
    repository_root: &Path,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    interval: &MappedPhaseInterval,
    key: ScopedPatchEvaluationKey,
    preflight: &mut RewriteReconciliationPreflight,
) -> MappedPhaseOutcome {
    let target_tip = key.target_trunk.clone();
    let comparison = compare_mapped_phase(
        repository_root,
        reservation,
        protected_tip,
        interval,
        key,
        &mut preflight.stopped_budget,
    );
    if matches!(
        comparison,
        ScopedPatchComparisonObservation::Observed(ScopedPatchIntegrationEvaluation::Different)
    ) {
        return MappedPhaseOutcome::Refused;
    }
    preflight
        .budget
        .stopped_rewrites
        .insert((reservation.id(), target_tip));
    MappedPhaseOutcome::Waits
}

/// Select the checkpoint of `reservation` on the commits of `rewritten_phase`.
fn rewritten_checkpoint(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    target: RewriteTarget<'_>,
    rewritten_phase: &RewrittenPhase<'_>,
) -> Result<RewrittenCheckpoint, CheckpointRefusal> {
    let repository_root = repository.repository_root();
    let interval = &rewritten_phase.interval;
    reservation::phase_boundary::rewritten_checkpoint(
        repository,
        reservations,
        reservation,
        &RewrittenRange {
            start:         &interval.phase_start_head,
            tip:           &interval.protected_tip,
            lower_commits: lower_work_after_phase_start(
                repository_root,
                reservation,
                rewritten_phase,
            )?,
        },
        target.tip,
        target.repository_trunk,
        |claim, commits| commits_protected_by(repository_root, claim, rewritten_phase, commits),
    )
}

/// List each of `commits` that has work which `claim` protects.
///
/// The ledger can name the commits of `claim` from before a pending rewrite or from after it. The
/// phase of an outstanding claim has a start and a tip, so it contains one of the
/// [`RewrittenPhase::versions`] of its commit. An active claim has only a start. A commit from
/// before the claim can also be after that start in the other history. Thus the new commit and one
/// of its sources must be after the start. A commit without sources has only its own position.
fn commits_protected_by(
    repository_root: &Path,
    claim: &Reservation,
    rewritten_phase: &RewrittenPhase<'_>,
    commits: &[&GitObjectId],
) -> Result<HashSet<GitObjectId>, CheckpointRefusal> {
    let start = claim.phase_start_head().as_ref();
    let work_through = |tips: &[&GitObjectId]| {
        gate::rewrite_commits_after(repository_root, tips, start)
            .map(|work| work.into_iter().collect::<HashSet<_>>())
            .map_err(|error| CheckpointEvidenceStep::Ancestry.refusal(start, error))
    };
    let mut protected = commits.to_vec();
    match claim.lifecycle() {
        ReservationLifecycle::Active => {
            let tips = commits
                .iter()
                .flat_map(|commit| rewritten_phase.sources(commit))
                .chain([&rewritten_phase.interval.protected_tip])
                .collect::<Vec<_>>();
            let work = work_through(&tips)?;
            protected.retain(|commit| {
                let sources = rewritten_phase.sources(commit);
                work.contains(*commit)
                    && (sources.is_empty() || sources.iter().any(|source| work.contains(source)))
            });
        },
        ReservationLifecycle::Outstanding { protected_tip } => {
            let work = work_through(&[protected_tip.as_ref()])?;
            protected.retain(|commit| {
                rewritten_phase
                    .versions(commit)
                    .into_iter()
                    .any(|version| work.contains(version))
            });
        },
        ReservationLifecycle::Released { .. } => protected.clear(),
    }
    Ok(protected.into_iter().cloned().collect())
}

/// List each commit below the interval that has work of a commit after the phase start of
/// `reservation`.
fn lower_work_after_phase_start(
    repository_root: &Path,
    reservation: &Reservation,
    rewritten_phase: &RewrittenPhase<'_>,
) -> Result<Vec<GitObjectId>, CheckpointRefusal> {
    let lower_commits = rewritten_phase.lower_commits();
    let sources = lower_commits
        .clone()
        .flat_map(|lower| &lower.sources)
        .collect::<Vec<_>>();
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let phase_start = reservation.phase_start_head().as_ref();
    let later = gate::rewrite_commits_after(repository_root, &sources, phase_start)
        .map_err(|error| CheckpointEvidenceStep::Ancestry.refusal(phase_start, error))?;
    Ok(lower_commits
        .filter(|lower| lower.sources.iter().any(|source| later.contains(source)))
        .map(|lower| lower.commit.clone())
        .collect())
}

/// What a rewrite needs before the checkpoint of its reservation can move.
pub(crate) enum WaitingRewrite {
    /// A later reconciliation can move the checkpoint.
    NextPass,
    /// This cause stopped the move. A person can have to correct it.
    Refused {
        refusal: CheckpointRefusal,
        /// The last rewritten commit. The reservation does not protect it.
        new_tip: GitObjectId,
    },
}

/// Read why the checkpoint of `reservation` is not on its rewritten commits. Without a waiting
/// rewrite there is no answer.
///
/// Without a pending marker, no Git process starts. A marker of another reservation can still start
/// the reads of the histories.
pub(crate) fn waiting_rewrite(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    target_tip: &GitObjectId,
    repository_trunk: &IntegrationTarget,
) -> Option<WaitingRewrite> {
    let ReservationLifecycle::Outstanding { protected_tip } = reservation.lifecycle() else {
        return None;
    };
    let repository_root = repository.repository_root();
    let mut markers =
        permit::pending_branch_rewrite_markers(repository.context().common_git_directory()).ok()?;
    markers.retain(rewrite_is_ready);
    markers
        .iter()
        .enumerate()
        .filter(|(_, marker)| !rewrite_subject_is_complete(marker, reservation))
        .find_map(|(position, marker)| {
            let histories = rewritten_tip_histories(repository_root, marker).unwrap_or_default();
            let others = OtherRewrites::around(&markers, position);
            let old_phase = protected_phase_commits(repository_root, reservation, protected_tip);
            match outstanding_rewrite_candidate(
                reservation,
                protected_tip,
                old_phase.as_deref(),
                marker,
                &histories,
                &others,
            ) {
                OutstandingRewriteCandidate::Mapped(rewritten_phase) => Some(
                    rewritten_checkpoint(
                        repository,
                        reservations,
                        reservation,
                        RewriteTarget {
                            tip: target_tip,
                            repository_trunk,
                        },
                        &rewritten_phase,
                    )
                    .map_or_else(
                        |refusal| WaitingRewrite::Refused {
                            refusal,
                            new_tip: rewritten_phase.interval.protected_tip.clone(),
                        },
                        |_| WaitingRewrite::NextPass,
                    ),
                ),
                // The next pass can fail for the same cause, so it promises no move.
                OutstandingRewriteCandidate::HistoryUnavailable(_)
                | OutstandingRewriteCandidate::NotMapped => None,
            }
        })
}

/// Compare this marker's outstanding phases and retain deferred work for a later pass.
fn import_rewrite_candidates(
    repository: &git::RepositorySnapshot,
    rewrite: &mut PendingRewrite<'_>,
    candidates: &[ReservationId],
    reservations: &mut RetainedReservationSet,
    repository_trunk: &IntegrationTarget,
    target_observations: &mut RewriteTargetObservations,
    preflight: &mut RewriteReconciliationPreflight,
) -> Result<bool, ReconcileError> {
    let repository_root = repository.repository_root();
    let mut deferred = false;
    for &reservation_id in candidates {
        let reservation = reservations
            .reservation(reservation_id)
            .map_err(|error| ReconcileError::Replay(repository.context().journal_path(), error))?;
        let ReservationLifecycle::Outstanding { protected_tip } = reservation.lifecycle() else {
            continue;
        };
        if rewrite_subject_is_complete(&rewrite.marker, reservation) {
            continue;
        }
        let rewritten_phase =
            match rewrite.candidate(repository_root, reservation, protected_tip, preflight) {
                OutstandingRewriteCandidate::NotMapped => continue,
                OutstandingRewriteCandidate::HistoryUnavailable(destinations) => {
                    deferred = true;
                    preflight.defer_subject(reservation, &rewrite.marker, destinations.into_iter());
                    continue;
                },
                OutstandingRewriteCandidate::Mapped(rewritten_phase) => rewritten_phase,
            };
        let target_tip = rewrite_target_tip_for_reservation(
            repository,
            reservation_id,
            reservations,
            repository_trunk,
            target_observations,
            &mut preflight.trunk_resolution_calls,
        )?;
        let outcome = match target_tip {
            RewriteTargetTip::Resolved(tip) => mapped_phase_outcome(
                repository,
                reservations,
                reservation,
                protected_tip,
                RewriteTarget {
                    tip,
                    repository_trunk,
                },
                &rewritten_phase,
                preflight,
            ),
            RewriteTargetTip::Unavailable => MappedPhaseOutcome::Waits,
        };
        if !matches!(outcome, MappedPhaseOutcome::Moves(_)) {
            preflight.rewritten_commits.push((
                reservation_id,
                rewritten_phase.interval.protected_tip.clone(),
            ));
        }
        match outcome {
            MappedPhaseOutcome::Moves(operation) => {
                preflight
                    .validations
                    .push(RewriteSubjectValidation::capture(reservation));
                *reservations = reservations
                    .with_pending_resnapshots(std::slice::from_ref(operation.as_ref()))
                    .map_err(|error| {
                        ReconcileError::Replay(repository.context().journal_path(), error)
                    })?;
                preflight.operations.push(*operation);
            },
            MappedPhaseOutcome::Refused => {
                let mapped_tip = rewritten_phase.interval.protected_tip;
                preflight
                    .tips_without_pair
                    .entry(reservation_id)
                    .or_default()
                    .insert(rewrite.marker.path.clone(), mapped_tip);
                rewrite
                    .marker
                    .rewrite
                    .completed_subjects
                    .push(CompletedRewriteSubject {
                        reservation_id,
                        subject: reservation.integration_proof_subject_revision(),
                    });
            },
            MappedPhaseOutcome::Waits => {
                deferred = true;
                preflight.defer_subject(
                    reservation,
                    &rewrite.marker,
                    rewritten_phase.interval.destinations.into_iter(),
                );
            },
        }
    }
    Ok(deferred)
}

fn rewrite_subject_is_complete(
    marker: &PendingBranchRewriteMarker,
    reservation: &Reservation,
) -> bool {
    marker.rewrite.completed_subjects.iter().any(|completed| {
        completed.reservation_id == reservation.id()
            && completed.subject == reservation.integration_proof_subject_revision()
    })
}

/// Charge rewrite acceptance to the reservation's target.
fn mapped_phase_key(
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    target_tip: &GitObjectId,
    interval: &MappedPhaseInterval,
) -> ScopedPatchEvaluationKey {
    ScopedPatchEvaluationKey {
        phase_start_head: reservation.phase_start_head().as_ref().clone(),
        protected_tip:    protected_tip.as_ref().clone(),
        target_trunk:     target_tip.clone(),
        scopes:           reservation
            .scopes_without_accepted_files()
            .as_slice()
            .iter()
            .map(|scope| ScopedPatchEvaluationScope {
                path:       scope.path.clone(),
                scope_kind: scope.kind.into(),
            })
            .collect(),
        destination:      ScopedPatchComparisonDestination::Mapped {
            tip:          interval.protected_tip.clone(),
            destinations: interval.destinations.clone(),
        },
    }
}

/// Compare the protected commits with the mapped destination.
fn compare_mapped_phase(
    repository_root: &Path,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    interval: &MappedPhaseInterval,
    key: ScopedPatchEvaluationKey,
    budget: &mut ReconciliationScopedPatchEvaluationBudget,
) -> ScopedPatchComparisonObservation {
    let scopes = reservation.scopes_without_accepted_files();
    let comparison = budget.evaluate(key, || {
        git::scoped_patch_equivalence_with_target_history(
            repository_root,
            reservation.phase_start_head().as_ref(),
            &scopes,
            protected_tip.as_ref(),
            &interval.protected_tip,
            ScopedPatchTargetHistory::MappedDestinations {
                commits: &interval.destinations,
            },
        )
        .unwrap_or(ScopedPatchComparison::Unavailable)
        .into()
    });
    if matches!(
        comparison,
        ScopedPatchComparisonObservation::Observed(ScopedPatchIntegrationEvaluation::Equivalent(_))
    ) && let Some(accepted_files) = reservation.accepted_file_scopes()
    {
        // The key has no accepted file, so the budget cannot keep this result.
        return ScopedPatchComparisonObservation::Observed(
            git::rewritten_accepted_files(
                repository_root,
                reservation.phase_start_head().as_ref(),
                protected_tip.as_ref(),
                &interval.phase_start_head,
                &interval.protected_tip,
                &accepted_files,
            )
            .into(),
        );
    }
    comparison
}

struct PreparedReconciliationTransaction {
    operations:             Vec<JournalOperation>,
    cover_actors:           HashMap<ReservationId, CoverClaimActor>,
    recoverable_operations: Vec<JournalOperation>,
    action:                 ReconciliationAction,
}

fn prepare_reconciliation_transaction(
    state: &ReplayedLedgerState<'_>,
    berth_config: &BerthConfig,
    request: ReconciliationRequest<'_>,
    target_upstreams: &TargetUpstreams,
    ledger_repository: RepoInstanceId,
    prepared: PreparedRewriteReconciliation<'_>,
) -> Result<PreparedReconciliationTransaction, ReconciliationPlanningError> {
    let PreparedRewriteReconciliation {
        repository,
        preflight: rewrite_preflight,
    } = prepared;
    let reservations = state
        .reservations()
        .map_err(ReconciliationPlanningError::Reservation)?;
    let reservations = rewrite_preflight.project(reservations)?;
    let ordering_graph = state
        .ordering_graph()
        .map_err(ReconciliationPlanningError::Edge)?;
    let mut scoped_patch_evaluation_budget = rewrite_preflight.budget;
    let mut successor_scoped_patch_evaluation_budget =
        ReconciliationSuccessorScopedPatchEvaluationBudget::default();
    let mut reconciliation_evidence_context = ReconciliationEvidenceContext {
        repository,
        loaded_coordination_events: state.loaded_coordination_events(),
        merged_run_endings: request.merged_run_endings,
        stale_scope_releases: request.stale_scope_releases,
        target_upstreams,
        holder_status_read: request.holder_status_read,
        berth_config,
        evidence_read: ReservationEvidenceRead::for_repository(repository),
        scoped_patch_evaluation_budget: &mut scoped_patch_evaluation_budget,
        successor_scoped_patch_evaluation_budget: &mut successor_scoped_patch_evaluation_budget,
        rewritten_commits: &rewrite_preflight.rewritten_commits,
    };
    let mut reconciliation_plan = build_plan(
        &reservations,
        ordering_graph,
        request.repository_observation_scope,
        ledger_repository,
        repository.context(),
        &mut reconciliation_evidence_context,
    )
    .map_err(|error| match error {
        ReconciliationBuildError::Git(error) => ReconciliationPlanningError::Git(error),
        ReconciliationBuildError::Config(error) => ReconciliationPlanningError::Config(error),
        ReconciliationBuildError::Reservation(error) => {
            ReconciliationPlanningError::Reservation(error)
        },
        ReconciliationBuildError::WorktreeRegistry(error) => {
            ReconciliationPlanningError::WorktreeRegistry(error)
        },
    })?;
    let mut operations = rewrite_preflight.operations;
    operations.append(&mut reconciliation_plan.operations);
    reconciliation_plan.operations = operations;
    reconciliation_plan.action.record_rewrite_progress(
        rewrite_preflight.completed_markers,
        rewrite_preflight.updated_markers,
        &rewrite_preflight.tips_without_pair,
    );
    reconciliation_plan.action.trunk_resolution_calls += rewrite_preflight.trunk_resolution_calls;
    let coordination_events = match state.loaded_coordination_events() {
        CoordinationEvents::Loaded(events) => events,
        // The check below requests the complete history if an import needs it.
        CoordinationEvents::NotLoaded => &[],
    };
    let mut pending_bypasses =
        permit::prepare_pending_bypass_recovery(repository.common_directory(), coordination_events)
            .map_err(ReconciliationPlanningError::PendingBypass)?;
    let pending_bypass_imports = pending_bypasses.take_imports();
    if !pending_bypass_imports.is_empty() {
        // An older record can already hold this import.
        reservations.require_complete_history();
    }
    let recoverable_operations = pending_bypass_imports
        .iter()
        .map(|pending_import| pending_import.operation().clone())
        .collect();
    reconciliation_plan.action.pending_bypass_imports = pending_bypass_imports;
    reconciliation_plan.action.recovered_bypass_reporting = request.recovered_bypass_reporting;
    reconciliation_plan.action.recovered_bypass_markers = pending_bypasses.take_completed_markers();
    reconciliation_plan.action.unrecorded_bypass_occurrences =
        pending_bypasses.take_unrecorded_occurrences();
    Ok(PreparedReconciliationTransaction {
        operations: reconciliation_plan.operations,
        cover_actors: reconciliation_plan.cover_actors,
        recoverable_operations,
        action: reconciliation_plan.action,
    })
}

/// One holder's complete observed merge protection.
#[derive(Clone)]
struct HolderMergeProtection {
    extent:    MergeExtent,
    /// The work that each reservation still has on a claim branch that the holder left.
    left_work: HashMap<ReservationId, LeftClaimBranch>,
}

impl HolderMergeProtection {
    /// Include work on a claim branch that the holder left.
    fn reservation_share(
        &self,
        reservation: &Reservation,
        reservations: &RetainedReservationSet,
        snapshot: &RepositorySnapshot,
    ) -> MergeExtent {
        let share = reservation_merge_extent(reservation, reservations, snapshot, &self.extent);
        match self.left_work.get(&reservation.id()) {
            Some(left_branch) => with_left_branch(share, left_branch),
            None => share,
        }
    }
}

/// Add the work on a claim branch to the share that its reservation has at the holder's commit.
fn with_left_branch(share: MergeExtent, left_branch: &LeftClaimBranch) -> MergeExtent {
    let (key, mut scopes) = match share {
        MergeExtent::Empty { key } => (key, Vec::new()),
        MergeExtent::Protected { key, scopes } => (key, scopes.as_slice().to_vec()),
        extent @ (MergeExtent::NotDerived { .. } | MergeExtent::Unavailable { .. }) => {
            return extent;
        },
    };
    scopes.extend_from_slice(left_branch.scopes.as_slice());
    scopes.sort_by_key(|scope| scope.path.to_string());
    scopes.dedup();
    MergeExtent::derived(
        MergeExtentKey {
            left_branch: Some(left_branch.clone()),
            ..key
        },
        scopes,
    )
}

/// Why a reconciliation has no current observation of a holder.
enum HolderReadFailure {
    /// No folder is proved to be the worktree of the holder, or its target has no commit.
    NotAvailable(String),
    /// The worktree is there, but this pass has no answer about its files.
    NotRead(FailedGitRead),
}

impl HolderReadFailure {
    /// The text that the journal keeps with the last extent.
    fn text(&self) -> String {
        match self {
            Self::NotAvailable(text) => text.clone(),
            Self::NotRead(failure) => failure.to_string(),
        }
    }
}

/// Each holder with a [`HolderReadFailure::NotRead`] in one reconciliation, with its cause.
type UnreadHolders = BTreeMap<(WorktreeId, IntegrationTarget), FailedGitRead>;

/// One result per distinct holder and recorded target in a reconciliation pass.
type HolderMergeExtentObservations =
    HashMap<(WorktreeId, IntegrationTarget), Result<HolderMergeProtection, HolderReadFailure>>;

/// One holder's new merge extent and every reservation of that holder whose extent it replaces.
struct HolderMergeExtentChange {
    holder:       (WorktreeId, IntegrationTarget),
    extent:       MergeExtent,
    reservations: ObservedReservationSet,
}

/// Journal updates and successful holder observations prepared for one journal generation.
struct MergeExtentReconciliation {
    operations:            Vec<JournalOperation>,
    observed_by_holder:    HashMap<(WorktreeId, IntegrationTarget), MergeExtent>,
    unread_by_holder:      UnreadHolders,
    unavailable_by_holder: HashMap<(WorktreeId, IntegrationTarget), String>,
}

impl MergeExtentReconciliation {
    fn from_observations(
        operations: Vec<JournalOperation>,
        observed_by_holder: HashMap<(WorktreeId, IntegrationTarget), MergeExtent>,
        observations: HolderMergeExtentObservations,
    ) -> Self {
        let mut result = Self {
            operations,
            observed_by_holder,
            unread_by_holder: BTreeMap::new(),
            unavailable_by_holder: HashMap::new(),
        };
        for (holder, observation) in observations {
            match observation {
                Err(HolderReadFailure::NotRead(error)) => {
                    result.unread_by_holder.insert(holder, error);
                },
                Err(HolderReadFailure::NotAvailable(reason)) => {
                    result.unavailable_by_holder.insert(holder, reason);
                },
                Ok(_) => {},
            }
        }
        result
    }

    fn cover_failure(
        &self,
        holder: &(WorktreeId, IntegrationTarget),
        snapshot: &RepositorySnapshot,
        objects: &OperationObjectReader,
    ) -> String {
        let mut reason = self
            .unavailable_by_holder
            .get(holder)
            .cloned()
            .or_else(|| self.unread_by_holder.get(holder).map(ToString::to_string))
            .unwrap_or_else(|| "This pass has no complete observation of the checkout.".to_owned());
        if matches!(
            snapshot.extent_target(&holder.1),
            TargetObservation::ExtentOnly(_)
        ) {
            let target = match snapshot.targets().get(&holder.1) {
                Some(TargetObservation::Missing) | None => snapshot.repository_trunk_target(),
                Some(_) => &holder.1,
            };
            reason.push(' ');
            reason.push_str(&missing_upstream_step(objects, target));
        }
        reason
    }
}

/// Share status and net branch reads across every reservation in the same holder checkout.
/// The successful key lives in the journal, so process boundaries do not defeat the cache.
fn derive_merge_extents(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    snapshot: &RepositorySnapshot,
    planned: &[JournalOperation],
    holder_status_read: HolderStatusRead<'_>,
    git_cost: &mut MergeExtentGitCost,
) -> Result<MergeExtentReconciliation, ReservationReplayError> {
    derive_merge_extents_with_observer(
        reservations,
        snapshot,
        planned,
        git_cost,
        |reservation, reservations, snapshot, planned, cost| {
            // A failed read cannot confirm the evidence for a previous claim branch.
            let mut reason = ComparisonReason::Other;
            let result = observe_merge_extent(
                repository,
                reservation,
                reservations,
                snapshot,
                planned,
                holder_status_read,
                cost,
            )
            .and_then(|extent| {
                let holders = holder_group(reservation, reservations, snapshot);
                let left_work = observe_left_work(repository, &holders, &extent, cost)
                    .map_err(HolderReadFailure::NotRead)?;
                if matches!(cost.comparison, HolderComparison::New(_))
                    && matches!(
                        snapshot.holder_extent_target(reservation.id()),
                        TargetObservation::Resolved(_)
                    )
                    && let Some(key) = extent.last_observed_key()
                {
                    reason = ComparisonReason::for_group(
                        key,
                        holders
                            .iter()
                            .map(|holder| (holder.merge_extent(), left_work.get(&holder.id()))),
                    );
                }
                Ok(HolderMergeProtection { extent, left_work })
            });
            if let HolderComparison::New(ids) = take(&mut cost.comparison) {
                PassTimes::holder_groups(|groups| groups.finish(reason, ids));
            }
            result
        },
        |observations| reject_moved_holders(repository, reservations, planned, observations),
    )
}

/// Refuse each observation whose holder changed its HEAD between the reads of its HEAD and files.
///
/// A commit between the two reads gives the old commit with a clean worktree, which looks like a
/// holder without work. One registry read after the last file read finds it for each holder. The
/// refusal keeps the last extent, and no path ends a reservation from a refused observation.
fn reject_moved_holders(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    planned: &[JournalOperation],
    observations: &mut HolderMergeExtentObservations,
) {
    if observations.values().all(Result::is_err) {
        return;
    }
    let current_heads = WorktreeRegistry::read_heads(&repository.fresh_observation())
        .map_err(|error| format!("Cannot read git worktree list: {error}"));
    for ((worktree, _), observation) in observations {
        let Some(observed_head) = observation
            .as_ref()
            .ok()
            .and_then(|protection| protection.extent.last_observed_key())
            .map(|key| &key.head)
        else {
            continue;
        };
        let Some(holder) = reservations.iter().find(|reservation| {
            reservation.actor().worktree == *worktree
                && !matches!(
                    reservation.lifecycle(),
                    ReservationLifecycle::Released { .. }
                )
        }) else {
            continue;
        };
        let root = current_worktree_root(holder, planned);
        let refusal = match &current_heads {
            Ok(heads) => match heads.get(root.as_ref()) {
                Some(WorktreeHead::Resolved(head)) if head == observed_head => continue,
                Some(WorktreeHead::Unavailable) => {
                    format!("git worktree list returned no usable HEAD for {root}")
                },
                _ => MergeExtent::holder_moved(root),
            },
            Err(failure) => failure.clone(),
        };
        *observation = Err(HolderReadFailure::NotRead(FailedGitRead::Diagnostic(
            refusal,
        )));
    }
}

/// The folder of the holder worktree, including a move that this pass records.
fn current_worktree_root<'root>(
    reservation: &'root Reservation,
    planned: &'root [JournalOperation],
) -> &'root CanonicalWorktreeRoot {
    planned
        .iter()
        .find_map(|operation| match operation {
            JournalOperation::RelocateWorktree {
                reservation_id,
                current_root,
                ..
            } if *reservation_id == reservation.id() => Some(current_root),
            _ => None,
        })
        .unwrap_or_else(|| reservation.worktree_root())
}

/// Keep observation injectable within this module so concurrency can be proved without Git.
fn derive_merge_extents_with_observer(
    reservations: &RetainedReservationSet,
    snapshot: &RepositorySnapshot,
    planned: &[JournalOperation],
    git_cost: &mut MergeExtentGitCost,
    observe: impl Fn(
        &Reservation,
        &RetainedReservationSet,
        &RepositorySnapshot,
        &[JournalOperation],
        &mut MergeExtentGitCost,
    ) -> Result<HolderMergeProtection, HolderReadFailure>
    + Sync,
    reject_moved: impl FnOnce(&mut HolderMergeExtentObservations),
) -> Result<MergeExtentReconciliation, ReservationReplayError> {
    let mut observed_by_worktree =
        observe_holder_merge_extents(reservations, snapshot, planned, git_cost, &observe);
    reject_moved(&mut observed_by_worktree);
    let mut changes: Vec<HolderMergeExtentChange> = Vec::new();
    let mut observed_by_holder = HashMap::new();
    for reservation in reservations.iter().filter(|item| item.is_unreleased()) {
        let holder = (
            reservation.actor().worktree,
            snapshot.recorded_target(reservation.id()).clone(),
        );
        let Some(observed) = observed_by_worktree.get(&holder) else {
            continue;
        };
        let recorded = reservation.merge_extent();
        let extent = if matches!(
            snapshot.holder_extent_target(reservation.id()),
            TargetObservation::ExtentOnly(_)
        ) {
            let failure = unavailable_target(snapshot, reservation.id());
            match observed {
                Ok(observation) => recorded.grow_protection_without_target(
                    observation.reservation_share(reservation, reservations, snapshot),
                    failure,
                ),
                Err(_) => recorded.unavailable(failure),
            }
        } else {
            match observed {
                Err(failure) => recorded.unavailable(failure.text()),
                Ok(observation) => {
                    // Only a complete observation counts for cover and HEAD retention.
                    observed_by_holder
                        .entry(holder.clone())
                        .or_insert_with(|| observation.extent.clone());
                    observation.reservation_share(reservation, reservations, snapshot)
                },
            }
        };
        if extent == *recorded {
            continue;
        }
        let observed_reservation = ObservedReservation {
            reservation_id: reservation.id(),
            run_status:     reservation.run_status(),
        };
        // A failed observation keeps each reservation's own retained evidence, so a holder's
        // reservations share a record only where their resulting extents are equal.
        if let Some(change) = changes
            .iter_mut()
            .find(|change| change.holder == holder && change.extent == extent)
        {
            change.reservations.push(observed_reservation);
        } else {
            changes.push(HolderMergeExtentChange {
                holder,
                extent,
                reservations: observed_reservation.into(),
            });
        }
    }
    let mut operations = changes
        .into_iter()
        .map(|change| JournalOperation::HolderMergeExtentObserved {
            extent:       change.extent,
            reservations: change.reservations,
        })
        .collect::<Vec<_>>();
    for incident in reservations.outstanding_incursion_incidents() {
        let subject = reservations.reservation(incident.reservation_id())?;
        let latest = planned_merge_extent(subject.id(), &operations)
            .unwrap_or_else(|| subject.merge_extent());
        // A distinct disposition preserves the incident's history after its branch has no work.
        if matches!(latest, reservation::MergeExtent::Empty { .. }) {
            operations.push(JournalOperation::ResolveIncursion {
                incident_id: incident.id(),
            });
        }
    }
    Ok(MergeExtentReconciliation::from_observations(
        operations,
        observed_by_holder,
        observed_by_worktree,
    ))
}

fn missing_upstream_step(objects: &OperationObjectReader, target: &IntegrationTarget) -> String {
    let Some(upstream) = objects.observed_upstream(target.reference()) else {
        return format!(
            "The repository owner must check the upstream setting of {}.",
            target.short_name()
        );
    };
    let name = upstream.reference().as_str();
    format!(
        "The upstream ref {name} is missing. The repository owner must fetch it or correct the upstream setting."
    )
}

/// The unreleased reservations sharing one holder worktree and target, the reservation included.
fn holder_group<'a>(
    reservation: &Reservation,
    reservations: &'a RetainedReservationSet,
    snapshot: &RepositorySnapshot,
) -> Vec<&'a Reservation> {
    reservations
        .iter()
        .filter(|candidate| {
            candidate.actor().worktree == reservation.actor().worktree
                && snapshot.recorded_target(candidate.id())
                    == snapshot.recorded_target(reservation.id())
                && !matches!(candidate.lifecycle(), ReservationLifecycle::Released { .. })
        })
        .collect()
}

/// Name the reservations that share the merge extent of one holder.
fn holder_extent_coverage(
    reservation: &Reservation,
    holder_group: &[&Reservation],
) -> HolderMergeExtentCoverage {
    let mut reservation_ids = holder_group
        .iter()
        .map(|holder| holder.id())
        .collect::<Vec<_>>();
    reservation_ids.sort_unstable();
    match reservation.merge_extent().holder_coverage() {
        HolderMergeExtentCoverage::FullHolder if reservation_ids.len() == 1 => {
            HolderMergeExtentCoverage::FullHolder
        },
        HolderMergeExtentCoverage::FullHolder
        | HolderMergeExtentCoverage::ReservationShares { .. } => {
            HolderMergeExtentCoverage::ReservationShares { reservation_ids }
        },
    }
}

/// Partition a successful holder observation without leaving unclaimed work unprotected.
fn reservation_merge_extent(
    reservation: &Reservation,
    reservations: &RetainedReservationSet,
    snapshot: &RepositorySnapshot,
    extent: &MergeExtent,
) -> MergeExtent {
    let MergeExtent::Protected { key, scopes } = extent else {
        return extent.clone();
    };
    let own = crate::scope::ScopeContainmentIndex::new(reservation.scopes().as_slice().iter());
    if reservation.is_plan_shrink() {
        return MergeExtent::derived(
            key.clone(),
            scopes
                .as_slice()
                .iter()
                .filter(|path| own.contains(path))
                .cloned()
                .collect(),
        );
    }
    let siblings = holder_group(reservation, reservations, snapshot);
    if siblings.len() == 1 {
        return extent.clone();
    }
    let shared = crate::scope::ScopeContainmentIndex::new(
        siblings
            .iter()
            .flat_map(|sibling| sibling.scopes().as_slice().iter()),
    );
    MergeExtent::derived(
        key.clone(),
        scopes
            .as_slice()
            .iter()
            .filter(|path| own.contains(path) || !shared.contains(path))
            .cloned()
            .collect(),
    )
}

/// Observe distinct holder keys concurrently, but only a few at one time.
fn observe_holder_merge_extents(
    reservations: &RetainedReservationSet,
    snapshot: &RepositorySnapshot,
    planned: &[JournalOperation],
    git_cost: &mut MergeExtentGitCost,
    observe: &(
         impl Fn(
        &Reservation,
        &RetainedReservationSet,
        &RepositorySnapshot,
        &[JournalOperation],
        &mut MergeExtentGitCost,
    ) -> Result<HolderMergeProtection, HolderReadFailure>
         + Sync
     ),
) -> HolderMergeExtentObservations {
    let _step = GateStep::HolderWorktrees.enter();
    let mut seen_holders = HashSet::new();
    let holders = reservations
        .iter()
        .filter(|reservation| {
            !matches!(
                reservation.lifecycle(),
                ReservationLifecycle::Released { .. }
            )
        })
        .filter_map(|reservation| {
            let key = (
                reservation.actor().worktree,
                snapshot.recorded_target(reservation.id()).clone(),
            );
            seen_holders
                .insert(key.clone())
                .then_some((key, reservation))
        })
        .collect::<Vec<_>>();
    let observer_count = holders.len().min(CONCURRENT_HOLDER_OBSERVATIONS);
    let remaining = Mutex::new(holders.into_iter());
    // The guard ends with this call, so no observer holds the lock while it reads a worktree.
    let next_holder = || {
        remaining
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next()
    };
    thread::scope(|scope| {
        // Start every observer before joining any of them; a lazy iterator serializes them.
        let mut observers = Vec::with_capacity(observer_count);
        for _ in 0..observer_count {
            observers.push(scope.spawn(|| {
                ReaderTime::measure(|| {
                    let mut cost = MergeExtentGitCost::default();
                    let mut observations = Vec::new();
                    while let Some((key, reservation)) = next_holder() {
                        let observation =
                            observe(reservation, reservations, snapshot, planned, &mut cost);
                        observations.push((key, observation));
                    }
                    (observations, cost)
                })
            }));
        }
        let mut observed = HashMap::new();
        let mut reads = ReaderTime::Unmeasured;
        for observer in observers {
            let ((observations, cost), reader_time) = observer
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            reads.include(reader_time);
            git_cost.worktree_status_queries += cost.worktree_status_queries;
            git_cost.path_queries += cost.path_queries;
            observed.extend(observations);
        }
        PassTimes::record_holders(reads);
        observed
    })
}

/// The current inputs of one holder's merge extent, except its uncommitted changes.
struct HolderMergeInputs<'holder> {
    root:              &'holder Path,
    trunk:             &'holder GitObjectId,
    head:              &'holder GitObjectId,
    reservation_group: HolderMergeExtentCoverage,
    reservations:      Vec<&'holder Reservation>,
}

impl HolderMergeInputs<'_> {
    /// The recorded extent of the holder, when it still gives the answer of this drift call.
    ///
    /// Each reservation of the holder must record a protected extent for the current inputs and
    /// keep it under the current claims, and each file that the call judges must have its recorded
    /// state. Any other record, such as an empty extent that can end a run, needs the complete
    /// status.
    fn recorded_extent(
        &self,
        repository: &git::RepositorySnapshot,
        reservations: &RetainedReservationSet,
        snapshot: &RepositorySnapshot,
        holder_status_read: HolderStatusRead<'_>,
    ) -> Option<MergeExtent> {
        let HolderStatusRead::JudgedFiles(judged_files) = holder_status_read else {
            return None;
        };
        if self.root == repository.repository_root() {
            return None;
        }
        let mut recorded: Option<&MergeExtentKey> = None;
        for reservation in &self.reservations {
            let MergeExtent::Protected { key, .. } = reservation.merge_extent() else {
                return None;
            };
            let unlanded = snapshot.reservation(reservation.id()).is_ok_and(|holder| {
                matches!(
                    holder.evidence,
                    RepositoryReservationEvidence::Active
                        | RepositoryReservationEvidence::Outstanding {
                            integration_status: IntegrationEvidenceStatus::NotIntegrated,
                            ..
                        }
                )
            });
            if !unlanded
                || self.root != reservation.worktree_root().as_ref()
                || key.trunk != *self.trunk
                || key.head != *self.head
                || key.reservation_group != self.reservation_group
                || recorded.is_some_and(|recorded| recorded != key)
            {
                return None;
            }
            recorded = Some(key);
        }
        let recorded = recorded?;
        // A claim can move a recorded file to another reservation of the holder. A share can then
        // become empty while its reservation has a changed file that no pass recorded.
        let extent = self.combined_extent(recorded.clone());
        if self.reservations.iter().any(|holder| {
            reservation_merge_extent(holder, reservations, snapshot, &extent)
                != *holder.merge_extent()
        }) {
            return None;
        }
        let ForeignHolderRead::Judged(acting) = holder_times::shared_wait(|| judged_files.wait())
        else {
            return None;
        };
        let holder = self.reservations.first()?.actor().worktree;
        let ForeignHolderRead::Judged(files) =
            holder_read_in_worktree(acting, reservations, holder)
        else {
            return None;
        };
        drift::observe_merge_files(self.root, self.trunk, &files)
            .is_ok_and(|current| current.agrees_on(&recorded.working_tree, &files))
            .then_some(extent)
    }

    /// Reassemble the holder's complete surface from the recorded share of each reservation.
    fn combined_extent(&self, key: MergeExtentKey) -> MergeExtent {
        let mut scopes = Vec::new();
        for holder in &self.reservations {
            if let MergeExtent::Protected {
                scopes: protected, ..
            } = holder.merge_extent()
            {
                scopes.extend_from_slice(protected.as_slice());
            }
        }
        scopes.sort_by_key(|scope| scope.path.to_string());
        scopes.dedup();
        MergeExtent::derived(key, scopes)
    }
}

/// Read the HEAD of the checkout that holds `reservation`. No file name can stop this read.
fn observed_holder_head<'snapshot>(
    reservation: &Reservation,
    snapshot: &'snapshot RepositorySnapshot,
) -> Result<&'snapshot GitObjectId, HolderReadFailure> {
    let holder = snapshot.reservation(reservation.id()).map_err(|error| {
        HolderReadFailure::NotRead(FailedGitRead::Diagnostic(error.to_string()))
    })?;
    let unavailable = MergeExtent::holder_unavailable(reservation.worktree_root());
    // A locked registration stays Unavailable in the liveness report, but its HEAD
    // is usable here only after the registry validates the accessible checkout's identity.
    match (&holder.worktree_liveness, &holder.worktree_head) {
        (WorktreeLiveness::Live | WorktreeLiveness::Unavailable, WorktreeHead::Resolved(head)) => {
            Ok(head)
        },
        (WorktreeLiveness::Live, WorktreeHead::Unavailable) => Err(HolderReadFailure::NotRead(
            FailedGitRead::Diagnostic(format!(
                "{unavailable}. git worktree list returned no usable HEAD for {}",
                reservation.worktree_root()
            )),
        )),
        _ => Err(HolderReadFailure::NotAvailable(unavailable)),
    }
}

/// Without a proof target, use the first available recorded trunk commit in reservation ID order.
/// If none is available, keep the local tip or the missing or unknown result. Preserve Git errors.
fn pin_holder_comparisons(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    snapshot: &mut RepositorySnapshot,
) {
    let mut groups = HashMap::new();
    for holder in reservations.iter() {
        let target = snapshot.recorded_target(holder.id());
        if !matches!(holder.lifecycle(), ReservationLifecycle::Released { .. })
            && matches!(
                snapshot.extent_target(target),
                TargetObservation::ExtentOnly(_)
                    | TargetObservation::Missing
                    | TargetObservation::ObjectUnknown
            )
        {
            groups
                .entry((holder.actor().worktree, target.clone()))
                .or_insert_with(Vec::new)
                .push(holder);
        }
    }
    let objects = repository.object_reader();
    let mut comparisons = HashMap::new();
    for mut group in groups.into_values() {
        group.sort_unstable_by_key(|holder| holder.id());
        for holder in &group {
            let Some(key) = holder.merge_extent().last_observed_key() else {
                continue;
            };
            let comparison = match objects.commit_is_available(&key.trunk) {
                Ok(true) => TargetObservation::ExtentOnly(key.trunk.clone()),
                Ok(false) => continue,
                Err(error) => TargetObservation::NotRead(FailedGitRead::from(&error)),
            };
            for member in &group {
                comparisons.insert(member.id(), comparison.clone());
            }
            break;
        }
    }
    snapshot.set_extent_comparisons(comparisons);
}

fn unavailable_target(snapshot: &RepositorySnapshot, reservation_id: ReservationId) -> String {
    format!(
        "cannot derive merge extent: integration target {} is unavailable",
        snapshot.recorded_target(reservation_id).short_name()
    )
}

/// Read the dirty union even on a cache hit: a fingerprint cannot be assumed unchanged. A cheap
/// drift reads only the files that it judges, through [`HolderMergeInputs`].
///
/// The liveness comes before the HEAD: a holder that this pass proved live but has no readable
/// HEAD can have work, so it is not the same as an absent folder.
fn observe_merge_extent(
    repository: &git::RepositorySnapshot,
    reservation: &Reservation,
    reservations: &RetainedReservationSet,
    snapshot: &RepositorySnapshot,
    planned: &[JournalOperation],
    holder_status_read: HolderStatusRead<'_>,
    git_cost: &mut MergeExtentGitCost,
) -> Result<MergeExtent, HolderReadFailure> {
    let trunk = match snapshot.holder_extent_target(reservation.id()) {
        TargetObservation::Resolved(tip) | TargetObservation::ExtentOnly(tip) => tip,
        TargetObservation::NotRead(error) => {
            return Err(HolderReadFailure::NotRead(error.clone()));
        },
        TargetObservation::Missing | TargetObservation::ObjectUnknown => {
            return Err(HolderReadFailure::NotAvailable(unavailable_target(
                snapshot,
                reservation.id(),
            )));
        },
    };
    let head = observed_holder_head(reservation, snapshot)?;
    let root = current_worktree_root(reservation, planned);
    let cached = holder_group(reservation, reservations, snapshot);
    let inputs = HolderMergeInputs {
        root: root.as_ref(),
        trunk,
        head,
        reservation_group: holder_extent_coverage(reservation, &cached),
        reservations: cached,
    };
    // A recorded extent with left work also depends on the tip of the claim branch.
    let has_left_work = inputs.reservations.iter().any(|holder| {
        holder
            .merge_extent()
            .last_observed_key()
            .is_some_and(|key| key.left_branch.is_some())
    });
    if !has_left_work
        && let Some(extent) =
            inputs.recorded_extent(repository, reservations, snapshot, holder_status_read)
    {
        return Ok(extent);
    }
    git_cost.worktree_status_queries += 1;
    let key = MergeExtentKey {
        trunk:             trunk.clone(),
        head:              head.clone(),
        working_tree:      drift::observe_merge_working_tree(repository, root.as_ref(), trunk)
            .map_err(HolderReadFailure::NotRead)?,
        reservation_group: inputs.reservation_group.clone(),
        left_branch:       None,
    };
    if inputs
        .reservations
        .iter()
        .all(|holder| holder.merge_extent().matches_key(&key))
    {
        // Each cached extent is only one reservation's share, so the caller partitions the
        // complete surface again under the current declarations.
        return Ok(inputs.combined_extent(key));
    }
    if PassTimes::enabled() {
        PassTimes::holder_groups(HolderGroups::start);
        git_cost.comparison = HolderComparison::New(
            inputs
                .reservations
                .iter()
                .map(|holder| holder.id())
                .collect(),
        );
    }
    let (committed_paths, path_queries) = repository
        .unmerged_branch_paths(root.as_ref(), trunk, head, MergePurpose::HolderFiles)
        .map_err(|error| {
            HolderReadFailure::NotRead(FailedGitRead::Diagnostic(format!(
                "Cannot compare merge paths from {head} into {trunk}: {error}"
            )))
        })?;
    git_cost.path_queries += path_queries;
    let mut paths = committed_paths;
    paths.extend(key.working_tree.uncommitted_paths().cloned());
    paths.sort_by_key(ToString::to_string);
    paths.dedup();
    let scopes = paths.into_iter().map(ReservationScope::file).collect();
    Ok(reservation::MergeExtent::derived(key, scopes))
}

/// Find the unmerged paths that each reservation of a holder has on a claim branch that the holder
/// left. The current commit of the holder proves nothing about that branch.
///
/// Only the paths of the reservation count, because another holder can use the branch now. Work
/// that the current commit also has does not count: the holder took it along, as the printed
/// release steps do with a cherry-pick. A detached claim or a removed branch has nothing to read.
fn observe_left_work(
    repository: &git::RepositorySnapshot,
    holders: &[&Reservation],
    extent: &MergeExtent,
    git_cost: &mut MergeExtentGitCost,
) -> Result<HashMap<ReservationId, LeftClaimBranch>, FailedGitRead> {
    let Some(key) = extent.last_observed_key() else {
        return Ok(HashMap::new());
    };
    let root = repository.repository_root();
    let mut left_work = HashMap::new();
    for holder in holders {
        let Some(tip) = holder
            .claim_branch_tip(root)
            .map_err(|error| FailedGitRead::from(&error))?
            .filter(|tip| *tip != key.head)
        else {
            continue;
        };
        let (paths, path_queries) = repository
            .unmerged_branch_paths(root, &key.trunk, &tip, MergePurpose::PreviousClaim)
            .map_err(|error| FailedGitRead::from(&error))?;
        git_cost.path_queries += path_queries;
        let landing_scopes = holder.landing_scopes();
        let own = crate::scope::ScopeContainmentIndex::new(landing_scopes.as_slice().iter());
        let mut scopes = paths
            .into_iter()
            .map(ReservationScope::file)
            .filter(|scope| own.contains(scope))
            .collect::<Vec<_>>();
        if scopes.is_empty() {
            continue;
        }
        let (missing, path_queries) = repository
            .unmerged_branch_paths(root, &key.head, &tip, MergePurpose::PreviousClaim)
            .map_err(|error| FailedGitRead::from(&error))?;
        git_cost.path_queries += path_queries;
        scopes.retain(|scope| missing.contains(&scope.path));
        if let Ok(scopes) = ReservationScopeSet::try_from(scopes) {
            left_work.insert(holder.id(), LeftClaimBranch { tip, scopes });
        }
    }
    Ok(left_work)
}

fn build_plan(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    repository_observation_scope: RepositoryObservationScope,
    ledger_repository: RepoInstanceId,
    worktree_context: &WorktreeContext,
    reconciliation_evidence_context: &mut ReconciliationEvidenceContext<'_>,
) -> Result<ReconciliationPlan, ReconciliationBuildError> {
    let observations = observe_repository_facts(
        reservations,
        ordering_graph,
        repository_observation_scope,
        worktree_context,
        reconciliation_evidence_context,
    )?;
    build_plan_from_observations(
        reservations,
        ordering_graph,
        repository_observation_scope,
        ledger_repository,
        worktree_context,
        reconciliation_evidence_context,
        observations,
    )
}

fn build_plan_from_observations(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    repository_observation_scope: RepositoryObservationScope,
    ledger_repository: RepoInstanceId,
    worktree_context: &WorktreeContext,
    reconciliation_evidence_context: &mut ReconciliationEvidenceContext<'_>,
    observations: ObservedRepositoryFacts,
) -> Result<ReconciliationPlan, ReconciliationBuildError> {
    let common_git_directory = worktree_context.common_git_directory();
    let ObservedRepositoryFacts {
        worktree_registry,
        repository_trunk,
        targets,
        reservation_targets,
        resolved_candidates,
        landed_kept_work,
        repository_evidence_observations,
        trunk_reachability,
        trunk_resolution_calls,
    } = observations;
    let reconciled = reconcile_observed_reservations(
        reservations,
        ordering_graph,
        LedgerCheckoutIdentity {
            repository: ledger_repository,
            common_git_directory,
        },
        &worktree_registry,
        repository_evidence_observations,
    )?;
    let changes = reconciled.changes;
    let cross_target_predecessors = cross_target_predecessor_evidence(
        ordering_graph,
        repository_observation_scope,
        reservations,
        &reconciled.snapshots,
        &JudgedTargetTip::repository_trunk(&targets, &repository_trunk),
        &trunk_reachability,
    );
    let repository_snapshot = RepositorySnapshot::new(
        repository_trunk,
        targets,
        reservation_targets,
        reconciled.snapshots.clone(),
        Vec::new(),
        cross_target_predecessors,
    );
    let mut plan = ReconciliationPlan {
        operations:   changes.operations,
        cover_actors: HashMap::new(),
        action:       ReconciliationAction {
            path_case: ReconciledPathCase::Unavailable,
            journal: worktree_context.journal_path(),
            common_git_directory: common_git_directory.to_owned(),
            cover_marker_publications: Vec::new(),
            covers: TargetCovers::default(),
            uncovered_paths: UncoveredPaths::default(),
            unread_holders: UnreadHolders::new(),
            marker_contexts: worktree_registry.marker_sweep_contexts(common_git_directory),
            repairs: ledger::CheckoutRepairs::default(),
            repository_root: worktree_context.repository_root().to_path_buf(),
            object_reader: reconciliation_evidence_context.repository.object_reader(),
            retention_transaction: git::PreparedRetentionRefTransaction::empty(),
            retention_maintenance: RetentionMaintenance::Completed,
            retention_repairs: changes.retention_repairs,
            retention_deletions: changes.retention_deletions,
            landed_kept_work,
            unrecorded_commits: UnrecordedCommits::default(),
            alert_subjects: reconciled.alert_subjects,
            settlements: Vec::new(),
            stale_unlanded: Vec::new(),
            target_upstreams: reconciliation_evidence_context
                .target_upstreams
                .for_next_pass(),
            evidence: changes.evidence,
            confirmed_lost_evidence: changes.confirmed_lost_evidence,
            repository_snapshot,
            trunk_reachability,
            recovered_bypass_reporting: RecoveredBypassReporting::Defer,
            recovered_bypass_markers: Vec::new(),
            pending_bypass_imports: Vec::new(),
            completed_rewrite_markers: Vec::new(),
            updated_rewrite_markers: Vec::new(),
            unrecorded_bypass_occurrences: Vec::new(),
            trunk_resolution_calls,
            merge_extent_git_cost: MergeExtentGitCost::default(),
        },
    };
    complete_reconciliation_plan(
        reservations,
        ordering_graph,
        &worktree_registry,
        repository_observation_scope,
        reconciled.snapshots,
        reconciliation_evidence_context,
        &mut plan,
    )?;
    plan.action.prepare_retention(&resolved_candidates)?;
    Ok(plan)
}

fn active_reservation_holders(reservations: &RetainedReservationSet) -> Vec<ActiveHolder> {
    reservations
        .iter()
        .filter(|reservation| matches!(reservation.lifecycle(), ReservationLifecycle::Active))
        .map(|reservation| ActiveHolder {
            worktree_id:         reservation.actor().worktree,
            coordination_run_id: reservation.actor().run,
        })
        .collect()
}

/// Observe successors against the lifecycle this same actual-trunk transaction will commit.
fn complete_reconciliation_plan(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    worktree_registry: &WorktreeRegistry,
    observation_scope: RepositoryObservationScope,
    mut snapshots: Vec<RepositoryReservationSnapshot>,
    context: &mut ReconciliationEvidenceContext<'_>,
    plan: &mut ReconciliationPlan,
) -> Result<(), ReservationReplayError> {
    append_cover_claims(reservations, worktree_registry, plan);
    pin_holder_comparisons(
        context.repository,
        reservations,
        &mut plan.action.repository_snapshot,
    );
    let extents = derive_merge_extents(
        context.repository,
        reservations,
        &plan.action.repository_snapshot,
        &plan.operations,
        context.holder_status_read,
        &mut plan.action.merge_extent_git_cost,
    )?;
    plan.action.covers.confirm(
        &extents,
        &plan.action.repository_snapshot,
        &plan.action.object_reader,
    );
    plan.operations.extend(extents.operations);
    record_holder_heads(context, reservations, &extents.observed_by_holder, plan);
    list_rewritten_commits(context, &mut plan.action);
    plan.action
        .unrecorded_commits
        .write_refs(&plan.action.repository_root, reservations);
    plan.action.unread_holders = extents.unread_by_holder;
    let policy = PathCase::read(context.repository.context().common_git_directory());
    let path_case = policy.as_ref().copied().ok();
    plan.action.path_case =
        path_case.map_or(ReconciledPathCase::Unavailable, ReconciledPathCase::Known);
    let settlement_extents = judge_live_integration(reservations, &mut snapshots, plan, path_case)?;
    append_evidence_operations(reservations, plan)?;
    append_settlement_operations(
        reservations,
        ordering_graph,
        plan,
        path_case,
        &settlement_extents,
    )?;
    let merged_runs = match context.merged_run_endings {
        MergedRunEndings::End | MergedRunEndings::CheckpointRequested { .. } => {
            append_merged_run_endings(reservations, plan, context)
        },
        MergedRunEndings::Defer => Vec::new(),
    };
    let mut uncovered = UncoveredTargetChanges {
        merges:    EnrollmentMerges::new(context.repository.repository_root()),
        path_case: policy,
        paths:     UncoveredPaths::default(),
    };
    append_orphan_retirements(context, reservations, plan, &mut uncovered);
    if matches!(context.stale_scope_releases, StaleScopeReleases::Observe) {
        let _stale = RECORD_WORK.stale_scope_us.start();
        append_stale_unchanged_releases(
            context.repository,
            reservations,
            ordering_graph,
            &extents.observed_by_holder,
            plan,
            &mut uncovered,
        )?;
    }
    plan.action.uncovered_paths = uncovered.paths;
    end_planned_releases(&mut snapshots, &plan.operations, &merged_runs);
    let successors = successor_incorporation_evidence(
        &plan.action.repository_root,
        reservations,
        ordering_graph,
        observation_scope,
        &snapshots,
        context.successor_scoped_patch_evaluation_budget,
    )?;
    plan.operations.extend(successors.operations);
    replace_completed_repository_snapshot(
        context.repository,
        reservations,
        ordering_graph,
        observation_scope,
        snapshots,
        successors.by_predecessor,
        plan,
    )?;
    Ok(())
}

/// Give each snapshot the release that this pass plans for its reservation.
fn end_planned_releases(
    snapshots: &mut [RepositoryReservationSnapshot],
    operations: &[JournalOperation],
    merged_runs: &[MergedRunEnding],
) {
    for snapshot in snapshots {
        if let Some(merged_run) = merged_runs
            .iter()
            .find(|merged_run| merged_run.reservation_id == snapshot.reservation_id)
        {
            snapshot.evidence = RepositoryReservationEvidence::Released {
                protected_tip:      merged_run.protected_tip.clone(),
                disposition:        merged_run.disposition.clone(),
                integration_status: merged_run.integration_status.clone(),
            };
        }
        for operation in operations {
            if let JournalOperation::Release {
                reservation_id,
                release,
            } = operation
                && *reservation_id == snapshot.reservation_id
            {
                snapshot.evidence = match &snapshot.evidence {
                    RepositoryReservationEvidence::Active => {
                        RepositoryReservationEvidence::ReleasedWithoutCheckpoint {
                            disposition: release.disposition(),
                        }
                    },
                    RepositoryReservationEvidence::Outstanding {
                        protected_tip,
                        integration_status,
                    } => RepositoryReservationEvidence::Released {
                        protected_tip:      protected_tip.clone(),
                        integration_status: integration_status.clone(),
                        disposition:        release.disposition(),
                    },
                    RepositoryReservationEvidence::Released { .. }
                    | RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint {
                        ..
                    }
                    | RepositoryReservationEvidence::ReleasedWithoutCheckpoint { .. } => continue,
                };
            }
        }
    }
}

/// Keep a ref for an unobserved holder HEAD unless the target already has that commit.
fn record_holder_heads(
    context: &ReconciliationEvidenceContext<'_>,
    reservations: &RetainedReservationSet,
    observed_by_holder: &HashMap<(WorktreeId, IntegrationTarget), MergeExtent>,
    plan: &mut ReconciliationPlan,
) {
    let snapshot = &plan.action.repository_snapshot;
    for reservation in reservations.iter().filter(|reservation| {
        !matches!(
            reservation.lifecycle(),
            ReservationLifecycle::Released { .. }
        )
    }) {
        let holder = (
            reservation.actor().worktree,
            snapshot.recorded_target(reservation.id()).clone(),
        );
        if observed_by_holder.contains_key(&holder) {
            continue;
        }
        let Ok(head) = observed_holder_head(reservation, snapshot) else {
            continue;
        };
        if !target_history_has(context.repository, snapshot, reservation.id(), head) {
            plan.action
                .unrecorded_commits
                .commits
                .push((reservation.id(), head.clone()));
        }
    }
}

/// Add the new commits of the rewrites. A commit that the target has needs no ref.
fn list_rewritten_commits(
    context: &ReconciliationEvidenceContext<'_>,
    action: &mut ReconciliationAction,
) {
    let snapshot = &action.repository_snapshot;
    action.unrecorded_commits.commits.extend(
        context
            .rewritten_commits
            .iter()
            .filter(|(id, commit)| !target_history_has(context.repository, snapshot, *id, commit))
            .cloned(),
    );
}

/// Whether the target of the reservation has `commit`. A failed read gives `false`.
fn target_history_has(
    repository: &git::RepositorySnapshot,
    snapshot: &RepositorySnapshot,
    reservation_id: ReservationId,
    commit: &GitObjectId,
) -> bool {
    matches!(
        snapshot.target_for(reservation_id),
        JudgedTargetTip::Resolved(trunk)
            if matches!(
                repository.trunk_history_has(repository.repository_root(), trunk, commit),
                Ok(true)
            )
    )
}

/// Apply the live-path judgment while preserving an orphan's committed-work recovery evidence.
fn judge_live_integration(
    reservations: &RetainedReservationSet,
    snapshots: &mut [RepositoryReservationSnapshot],
    plan: &mut ReconciliationPlan,
    path_case: Option<PathCase>,
) -> Result<HashMap<ReservationId, MergeExtent>, ReservationReplayError> {
    let mut settlement_extents = HashMap::new();
    for snapshot in snapshots {
        let RepositoryReservationEvidence::Outstanding {
            protected_tip,
            integration_status,
        } = &mut snapshot.evidence
        else {
            continue;
        };
        let reservation = reservations.reservation(snapshot.reservation_id)?;
        let extent = planned_merge_extent(reservation.id(), &plan.operations)
            .unwrap_or_else(|| reservation.merge_extent());
        let observed_path_case = observed_target_path_case(
            &plan.action.repository_snapshot,
            reservation.id(),
            path_case,
        );
        let settlement_extent = later_holder_settlement_extent(
            reservations,
            reservation,
            protected_tip,
            integration_status,
            extent,
            plan,
            observed_path_case,
        );
        let status = reservation::judge_checkpoint_integration(
            integration_status,
            settlement_extent.as_ref().unwrap_or(extent),
            protected_tip,
            reservation.scopes(),
            observed_path_case,
        )
        .evidence_status();
        if let Some(settlement_extent) = settlement_extent {
            settlement_extents.insert(reservation.id(), settlement_extent);
        }
        // A deferred committed-work comparison must keep its existing journaling decision.
        if status == *integration_status {
            continue;
        }
        // An orphan's snapshot retains scoped patch proof for recovery when the extent is unknown.
        if snapshot.worktree_liveness != WorktreeLiveness::Orphaned {
            *integration_status = status.clone();
        }
        let ReservationEvidenceState::Outstanding {
            integration_status: materialized,
            ..
        } = reservation.evidence_state()?
        else {
            continue;
        };
        plan.action
            .evidence
            .retain(|evidence| evidence.reservation_id != reservation.id());
        if materialized != status {
            plan.action.evidence.push(ReconciledEvidence {
                reservation_id: reservation.id(),
                status,
            });
        }
    }
    Ok(settlement_extents)
}

/// Use a later claim's boundary to settle a checkpoint on a clean shared checkout.
fn later_holder_settlement_extent(
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    evidence: &IntegrationEvidenceStatus,
    extent: &MergeExtent,
    plan: &ReconciliationPlan,
    path_case: Option<PathCase>,
) -> Option<MergeExtent> {
    let (
        MergeExtent::Protected { key, scopes },
        IntegrationEvidenceStatus::Integrated {
            trunk_oid,
            proof: IntegrationProof::ProtectedTipAncestor,
            ..
        },
        Some(path_case),
    ) = (extent, evidence, path_case)
    else {
        return None;
    };
    if &key.trunk != trunk_oid
        || key.left_branch.is_some()
        || !key.working_tree.tracked_paths.is_empty()
        || !key.working_tree.untracked_paths.is_empty()
    {
        return None;
    }
    let snapshot = &plan.action.repository_snapshot;
    let later = || {
        reservation::phase_boundary::later_holder_claims(reservations, reservation).filter(
            |other| {
                snapshot.recorded_target(other.id()) == snapshot.recorded_target(reservation.id())
            },
        )
    };
    // Several merged checkpoints can share a path with one active claim.
    // Keep the active claim's full merge protection when the older checkpoints settle.
    let mut active =
        later().filter(|other| matches!(other.lifecycle(), ReservationLifecycle::Active));
    if let Some(owner) = active.next()
        && active.next().is_none()
        && let MergeExtent::Protected {
            key: owner_key,
            scopes: protected,
        } = planned_merge_extent(owner.id(), &plan.operations)
            .unwrap_or_else(|| owner.merge_extent())
        && owner_key == key
        && scopes
            .as_slice()
            .iter()
            .all(|scope| protected.as_slice().contains(scope))
    {
        let proof = reservation::phase_boundary::later_claim_protects_paths(
            &plan.action.repository_root,
            owner,
            protected_tip.as_ref(),
            key,
            scopes,
            path_case,
        );
        if later_claim_allows_settlement(&proof, reservation.id(), &mut std::io::stderr()) {
            return Some(MergeExtent::Empty { key: key.clone() });
        }
    }
    let mut later = later();
    let next = later.next()?;
    if later.next().is_some() {
        return None;
    }
    let proof = reservation::phase_boundary::later_claim_owns_suffix(
        &plan.action.repository_root,
        reservation,
        next,
        protected_tip.as_ref(),
        &key.head,
        path_case,
    );
    later_claim_allows_settlement(&proof, reservation.id(), &mut std::io::stderr())
        .then(|| MergeExtent::Empty { key: key.clone() })
}

fn later_claim_allows_settlement(
    proof: &Result<bool, CheckpointRefusal>,
    reservation_id: ReservationId,
    diagnostic: &mut impl Write,
) -> bool {
    if let Err(CheckpointRefusal::UnavailableEvidence(evidence)) = proof {
        let _ = writeln!(
            diagnostic,
            "cargo-berth kept the merge protection of reservation {reservation_id}. {evidence}."
        );
    }
    matches!(proof, Ok(true))
}

fn observed_target_path_case(
    snapshot: &RepositorySnapshot,
    reservation_id: ReservationId,
    path_case: Option<PathCase>,
) -> Option<PathCase> {
    path_case.filter(|_| {
        matches!(
            snapshot
                .targets()
                .get(snapshot.recorded_target(reservation_id)),
            Some(TargetObservation::Resolved(_))
        )
    })
}

/// Rebuild the edge view from the reservation states the completed plan will commit.
fn replace_completed_repository_snapshot(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    observation_scope: RepositoryObservationScope,
    mut snapshots: Vec<RepositoryReservationSnapshot>,
    successor_incorporation: Vec<(ReservationId, PredecessorSuccessorIncorporation)>,
    plan: &mut ReconciliationPlan,
) -> Result<(), ReservationReplayError> {
    let (repository_trunk, mut targets, mut reservation_targets) =
        plan.action.repository_snapshot.target_facts();
    for operation in &plan.operations {
        if let JournalOperation::Claim {
            reservation_id,
            source: ClaimSource::Cover { .. },
            target: Some(target),
            trunk_at_claim,
            head_snapshot,
            ..
        } = operation
        {
            reservation_targets.insert(*reservation_id, target.target.clone());
            if let TrunkObservationAtClaim::Resolved(commit) = trunk_at_claim {
                targets
                    .entry(target.target.clone())
                    .or_insert_with(|| TargetObservation::Resolved(commit.clone()));
            }
            let head = match head_snapshot {
                ClaimHeadSnapshot::Branch { head, .. } | ClaimHeadSnapshot::Detached { head } => {
                    head.as_ref().clone()
                },
            };
            snapshots.push(RepositoryReservationSnapshot {
                reservation_id:    *reservation_id,
                worktree_liveness: WorktreeLiveness::Live,
                worktree_head:     WorktreeHead::Resolved(head),
                evidence:          RepositoryReservationEvidence::Active,
            });
        }
    }
    let observed_trunk = JudgedTargetTip::repository_trunk(&targets, &repository_trunk);
    plan.action.trunk_reachability.extend_for_snapshot(
        repository,
        &observed_trunk,
        &snapshots,
        reservations,
        ordering_graph,
        observation_scope,
    )?;
    let cross_target_predecessors = cross_target_predecessor_evidence(
        ordering_graph,
        observation_scope,
        reservations,
        &snapshots,
        &observed_trunk,
        &plan.action.trunk_reachability,
    );
    let mut completed = RepositorySnapshot::new(
        repository_trunk,
        targets,
        reservation_targets,
        snapshots,
        successor_incorporation,
        cross_target_predecessors,
    );
    completed.inherit_extent_comparisons(&mut plan.action.repository_snapshot);
    plan.action.repository_snapshot = completed;
    Ok(())
}

struct BranchCover {
    waiting:     Vec<ReservationId>,
    state:       CoverState,
    comparisons: Vec<Alert>,
}

impl BranchCover {
    fn record_wait(&mut self, id: ReservationId) {
        if !self.waiting.contains(&id) {
            self.waiting.push(id);
        }
    }
}

pub(crate) enum CoverState {
    NotRequired,
    Pending,
    Confirmed(GitObjectId),
    Missing(CoverCause),
    Observe {
        checkout: String,
        holder:   (WorktreeId, IntegrationTarget),
    },
}

impl CoverState {
    pub(crate) const fn check(&self) -> Result<(), &CoverCause> {
        match self {
            Self::NotRequired | Self::Confirmed(_) => Ok(()),
            Self::Pending => Err(&CoverCause::NewClaim),
            Self::Observe { .. } => Err(&CoverCause::TargetChanged),
            Self::Missing(cause) => Err(cause),
        }
    }

    /// A transaction needs a confirmed cover at the commit of its proof.
    pub(crate) fn at_tip(&self, tip: &GitObjectId) -> Result<(), CoverCause> {
        match self {
            Self::Confirmed(checked) if checked == tip => Ok(()),
            Self::Missing(CoverCause::WrongTip { tip: judged, .. }) if judged != tip => {
                Err(CoverCause::TargetChanged)
            },
            Self::Missing(cause) => Err(cause.clone()),
            Self::Pending => Err(CoverCause::NewClaim),
            Self::NotRequired | Self::Confirmed(_) | Self::Observe { .. } => {
                Err(CoverCause::TargetChanged)
            },
        }
    }
}

#[derive(Default)]
pub(crate) struct TargetCovers {
    branches: BTreeMap<IntegrationTarget, BranchCover>,
}

impl TargetCovers {
    pub(crate) fn decision(&self, target: &IntegrationTarget) -> &CoverState {
        self.branches
            .get(target)
            .map_or(&CoverState::NotRequired, |cover| &cover.state)
    }

    fn confirm(
        &mut self,
        extents: &MergeExtentReconciliation,
        snapshot: &RepositorySnapshot,
        objects: &OperationObjectReader,
    ) {
        for (branch, cover) in &mut self.branches {
            let CoverState::Observe { checkout, holder } = &cover.state else {
                continue;
            };
            cover.state = match extents.observed_by_holder.get(holder) {
                Some(MergeExtent::Empty { key } | MergeExtent::Protected { key, .. }) => {
                    cover_at_tip(snapshot, branch, checkout, &key.head)
                },
                _ => CoverState::Missing(CoverCause::Claim {
                    checkout: checkout.clone(),
                    failure:  CoverFailure::Observation(
                        extents.cover_failure(holder, snapshot, objects),
                    ),
                }),
            };
        }
    }

    fn alerts(&mut self, reservations: &RetainedReservationSet) -> Vec<Alert> {
        let mut alerts = Vec::new();
        for (target, cover) in &mut self.branches {
            let Err(cause) = cover.state.check() else {
                continue;
            };
            let open = |id| {
                reservations
                    .reservation(id)
                    .is_ok_and(Reservation::is_unreleased)
            };
            cover.waiting.retain(|id| open(*id));
            cover
                .comparisons
                .retain_mut(|alert| alert.retain_reservations(open));
            alerts.append(&mut cover.comparisons);
            if !cover.waiting.is_empty() {
                alerts.push(Alert::TargetUncovered {
                    target:               target.clone(),
                    waiting_reservations: take(&mut cover.waiting),
                    cause:                cause.clone(),
                });
            }
        }
        alerts
    }
}

fn cover_at_tip(
    snapshot: &RepositorySnapshot,
    branch: &IntegrationTarget,
    checkout: &str,
    head: &GitObjectId,
) -> CoverState {
    match snapshot.targets().get(branch) {
        Some(TargetObservation::Resolved(tip)) if tip == head => {
            CoverState::Confirmed(head.clone())
        },
        Some(TargetObservation::Resolved(tip)) => CoverState::Missing(CoverCause::WrongTip {
            checkout: checkout.to_owned(),
            tip:      tip.clone(),
        }),
        _ => CoverState::Missing(CoverCause::TargetChanged),
    }
}

/// Give each checked-out integration branch a reservation against its own target.
fn append_cover_claims(
    reservations: &RetainedReservationSet,
    registry: &WorktreeRegistry,
    plan: &mut ReconciliationPlan,
) {
    let snapshot = &plan.action.repository_snapshot;
    let repository_trunk = snapshot.repository_trunk_target().clone();
    for branch in waiting_cover_targets(reservations, snapshot) {
        let state = match registry.checkout_for_branch(branch.reference()) {
            Ok(None) => CoverState::Missing(CoverCause::NoCheckout),
            Err(path) => {
                CoverState::Missing(CoverCause::UnavailableCheckout(path.display().to_string()))
            },
            Ok(Some(context)) => {
                append_cover_for_branch(reservations, context, &branch, &repository_trunk, plan)
                    .unwrap_or_else(|failure| {
                        CoverState::Missing(CoverCause::Claim {
                            checkout: context.repository_root().display().to_string(),
                            failure,
                        })
                    })
            },
        };
        plan.action.covers.branches.insert(
            branch,
            BranchCover {
                waiting: Vec::new(),
                state,
                comparisons: Vec::new(),
            },
        );
    }
}

fn waiting_cover_targets(
    reservations: &RetainedReservationSet,
    snapshot: &RepositorySnapshot,
) -> BTreeSet<IntegrationTarget> {
    let repository_trunk = snapshot.repository_trunk_target();
    let mut waiting = BTreeSet::new();
    for reservation in reservations.iter() {
        if !reservation.is_unreleased() {
            continue;
        }
        let target = snapshot.recorded_target(reservation.id());
        if target != repository_trunk
            && matches!(
                snapshot.targets().get(target),
                Some(TargetObservation::Resolved(_))
            )
        {
            waiting.insert(target.clone());
        }
    }
    waiting
}

enum CoverRun {
    Existing(CoordinationRunId),
    New(CoordinationRunId),
}

impl CoverRun {
    fn select(
        context: &WorktreeContext,
        worktree: WorktreeId,
        reservations: &RetainedReservationSet,
    ) -> Result<Self, LedgerError> {
        Ok(
            match context.cover_coordination_run(worktree, reservations)? {
                ExistingCoordinationRun::Present(run) => Self::Existing(run),
                ExistingCoordinationRun::Absent => Self::New(CoordinationRunId::new()),
            },
        )
    }
}

fn append_cover_for_branch(
    reservations: &RetainedReservationSet,
    context: &WorktreeContext,
    branch: &IntegrationTarget,
    repository_trunk: &IntegrationTarget,
    plan: &mut ReconciliationPlan,
) -> Result<CoverState, CoverFailure> {
    let identity = ledger::worktree_identity(context)
        .map_err(|error| CoverFailure::Identity(error.to_string()))?;
    let parent = ClaimTarget::cover_parent(
        context.common_git_directory(),
        branch,
        repository_trunk,
        |candidate| match git::branch_object_id(&plan.action.object_reader, candidate.short_name())
        {
            Ok(_) => Ok(true),
            Err(GitError::MissingCommitExpression { .. }) => Ok(false),
            Err(error) => Err(error),
        },
    )
    .map_err(CoverFailure::Parent)?;
    let checkout = context.repository_root().display().to_string();
    let has_cover = reservations.iter().any(|reservation| {
        reservation.actor().worktree == identity.id
            && reservation.is_unreleased()
            && reservations
                .target_of(reservation.id(), repository_trunk)
                .is_ok_and(|recorded| recorded == parent.target)
    });
    if has_cover {
        return Ok(CoverState::Observe {
            checkout,
            holder: (identity.id, parent.target),
        });
    }
    let parent_commit =
        git::branch_object_id(&plan.action.object_reader, parent.target.short_name())
            .map_err(|error| CoverFailure::ParentCommit(error.to_string()))?;
    let path_case = PathCase::read(context.common_git_directory())
        .map_err(|error| CoverFailure::PathCase(error.to_string()))?;
    let operation = match worktree::cover_claim(
        context.clone(),
        identity.id,
        branch.clone(),
        parent,
        parent_commit,
        path_case,
    ) {
        Ok(CoverObservation::Claim(operation)) => *operation,
        Ok(CoverObservation::Empty(head)) => {
            return Ok(cover_at_tip(
                &plan.action.repository_snapshot,
                branch,
                &checkout,
                &head,
            ));
        },
        Err(error) => return Err(CoverFailure::Claim(error.diagnostic)),
    };
    let JournalOperation::Claim { reservation_id, .. } = &operation else {
        return Err(CoverFailure::UnexpectedOperation);
    };
    let run = match CoverRun::select(context, identity.id, reservations)
        .map_err(|error| CoverFailure::RunMarker(error.to_string()))?
    {
        CoverRun::Existing(run) => run,
        CoverRun::New(run) => {
            plan.action
                .cover_marker_publications
                .push((context.clone(), identity.id, run));
            run
        },
    };
    plan.cover_actors.insert(
        *reservation_id,
        CoverClaimActor {
            worktree: identity.id,
            run,
        },
    );
    plan.operations.push(operation);
    // The next pass observes the new claim before it can end a reservation.
    Ok(CoverState::Pending)
}

/// Recorded reservation identities partitioned by their integration branch.
struct TargetReservationGroups {
    groups:           BTreeMap<IntegrationTarget, HashSet<ReservationId>>,
    recorded_targets: HashMap<ReservationId, IntegrationTarget>,
}

/// Replay target assignments once before observing any branch.
fn group_reservations_by_target(
    reservations: &RetainedReservationSet,
    repository_trunk: &IntegrationTarget,
) -> TargetReservationGroups {
    let mut groups = BTreeMap::new();
    groups
        .entry(repository_trunk.clone())
        .or_insert_with(HashSet::new);
    let mut recorded_targets = HashMap::new();
    let mut holders = 0;
    let mut reserved_files = 0;
    for reservation in reservations.iter() {
        if !matches!(
            reservation.lifecycle(),
            ReservationLifecycle::Released { .. }
        ) {
            holders += 1;
            reserved_files += reservation
                .scopes()
                .as_slice()
                .iter()
                .filter(|scope| matches!(scope.kind, ScopeKind::File))
                .count();
        }
        let target = reservation.target().or_trunk(repository_trunk).clone();
        groups
            .entry(target.clone())
            .or_default()
            .insert(reservation.id());
        recorded_targets.insert(reservation.id(), target);
    }
    slow_call::remember_reservations(holders, reserved_files);
    TargetReservationGroups {
        groups,
        recorded_targets,
    }
}

fn configured_repository_trunk(
    config: &BerthConfig,
) -> Result<IntegrationTarget, ReconciliationBuildError> {
    config
        .repository_trunk()
        .map_err(|reason| ReconciliationBuildError::Config(ConfigError::InvalidTrunk(reason)))
}

/// Keep unreadable targets in their own groups. Include their candidates in the trunk
/// batch so direct ancestry can confirm a released tip.
fn trunk_candidates(
    groups: &BTreeMap<IntegrationTarget, HashSet<ReservationId>>,
    observations: &BTreeMap<IntegrationTarget, TargetObservation>,
    trunk: &IntegrationTarget,
) -> HashSet<ReservationId> {
    groups
        .iter()
        .filter(|(target, _)| {
            *target == trunk
                || matches!(
                    observations.get(*target),
                    Some(
                        TargetObservation::ExtentOnly(_)
                            | TargetObservation::ObjectUnknown
                            | TargetObservation::NotRead(_)
                    )
                )
        })
        .flat_map(|(_, selected)| selected.iter().copied())
        .collect()
}

/// Add the reservations of each missing target to the group that the repository trunk judges.
fn judge_missing_targets_at_trunk(
    groups: &mut BTreeMap<IntegrationTarget, HashSet<ReservationId>>,
    observations: &BTreeMap<IntegrationTarget, TargetObservation>,
    trunk: &IntegrationTarget,
) {
    let displaced = groups
        .iter()
        .filter(|(target, _)| matches!(observations.get(*target), Some(TargetObservation::Missing)))
        .flat_map(|(_, selected)| selected.iter().copied())
        .collect::<Vec<_>>();
    groups.entry(trunk.clone()).or_default().extend(displaced);
}

/// Read branch reachability and reservation evidence for one repository observation.
fn observe_repository_facts(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    repository_observation_scope: RepositoryObservationScope,
    worktree_context: &WorktreeContext,
    reconciliation_evidence_context: &mut ReconciliationEvidenceContext<'_>,
) -> Result<ObservedRepositoryFacts, ReconciliationBuildError> {
    let repository_root = worktree_context.repository_root();
    let repository = reconciliation_evidence_context.repository;
    let evidence_read = &reconciliation_evidence_context.evidence_read;
    let _step = GateStep::MergeEvidence.enter();
    thread::scope(|scope| {
        let worker_failed =
            |_| WorktreeRegistryError::ObservationWorkerPanicked(repository_root.to_path_buf());
        let registry_worker = scope.spawn(|| WorktreeRegistry::read(repository));
        let repository_trunk =
            configured_repository_trunk(reconciliation_evidence_context.berth_config)?;
        let TargetReservationGroups {
            mut groups,
            recorded_targets: reservation_targets,
        } = group_reservations_by_target(reservations, &repository_trunk);
        let mut target_jobs = Vec::new();
        for (target, selected) in &groups {
            if target == &repository_trunk {
                continue;
            }
            let branch = target.short_name().to_owned();
            let selected = selected.clone();
            target_jobs.push((
                target.clone(),
                scope.spawn(move || {
                    TargetIntegrationReachability::observe_configured_trunk(
                        repository,
                        reservations,
                        ordering_graph,
                        &branch,
                        &selected,
                        EdgeCandidates::Excluded,
                        evidence_read,
                    )
                }),
            ));
        }
        let mut observations = BTreeMap::new();
        let mut reachabilities = BTreeMap::new();
        let mut resolved_candidates = ResolvedBatchCommitCandidates::default();
        for (target, job) in target_jobs {
            let (observation, reachability) = job.join().map_err(worker_failed)??;
            resolved_candidates.extend(reachability.resolved_candidates.clone());
            observations.insert(target.clone(), observation);
            reachabilities.insert(target, reachability);
        }
        judge_missing_targets_at_trunk(&mut groups, &observations, &repository_trunk);
        let trunk_reservations = trunk_candidates(&groups, &observations, &repository_trunk);
        let target_tips = observed_predecessor_target_tips(
            ordering_graph,
            repository_observation_scope,
            &repository_trunk,
            &reservation_targets,
            &observations,
        );
        let (trunk_observation, trunk_reachability) =
            TargetIntegrationReachability::observe_configured_trunk(
                repository,
                reservations,
                ordering_graph,
                repository_trunk.short_name(),
                &trunk_reservations,
                EdgeCandidates::including(repository_observation_scope, &target_tips),
                evidence_read,
            )?;
        resolved_candidates.extend(trunk_reachability.resolved_candidates.clone());
        observations.insert(repository_trunk.clone(), trunk_observation);
        reachabilities.insert(repository_trunk.clone(), trunk_reachability);
        let repository_evidence_observations = observe_target_group_evidence(
            reservations,
            ordering_graph,
            &groups,
            JudgedTargetObservations {
                repository_trunk: &repository_trunk,
                targets: &observations,
                reachabilities: &reachabilities,
                evidence_read,
            },
            repository_root,
            reconciliation_evidence_context.scoped_patch_evaluation_budget,
        )?;
        let landed_kept_work =
            landed_kept_work(reservations, &reservation_targets, &reachabilities);
        let trunk_reachability = reachabilities.remove(&repository_trunk).unwrap_or_default();
        let worktree_registry = registry_worker.join().map_err(worker_failed)??;
        Ok::<_, ReconciliationBuildError>(ObservedRepositoryFacts {
            worktree_registry,
            repository_trunk,
            targets: observations,
            reservation_targets,
            resolved_candidates,
            landed_kept_work,
            repository_evidence_observations,
            trunk_reachability,
            trunk_resolution_calls: groups.len() as u64,
        })
    })
}

fn landed_kept_work(
    reservations: &RetainedReservationSet,
    reservation_targets: &HashMap<ReservationId, IntegrationTarget>,
    reachabilities: &BTreeMap<IntegrationTarget, TargetIntegrationReachability>,
) -> Vec<(ReservationId, GitObjectId)> {
    reservations
        .iter()
        .filter_map(|reservation| {
            let tip = reservation.known_kept_tip()?;
            let target = reservation_targets.get(&reservation.id())?;
            let reachability = reachabilities.get(target)?;
            (reachability.for_ancestor(tip) == Reachability::Ancestor)
                .then(|| (reservation.id(), tip.clone()))
        })
        .collect()
}

/// Branch tips and ancestry that judge one pass of reservation evidence.
#[derive(Clone, Copy)]
struct JudgedTargetObservations<'observation> {
    repository_trunk: &'observation IntegrationTarget,
    targets:          &'observation BTreeMap<IntegrationTarget, TargetObservation>,
    reachabilities:   &'observation BTreeMap<IntegrationTarget, TargetIntegrationReachability>,
    evidence_read:    &'observation ReservationEvidenceRead,
}

impl JudgedTargetObservations<'_> {
    fn confirm_released_tip(self, evidence: &mut RepositoryReservationEvidence) {
        let RepositoryReservationEvidence::Released {
            protected_tip,
            disposition: ReleaseDisposition::Integrated,
            integration_status,
        } = evidence
        else {
            return;
        };
        if let Some(TargetObservation::Resolved(trunk)) = self.targets.get(self.repository_trunk)
            && let Some(batch) = self.reachabilities.get(self.repository_trunk)
            && batch.for_ancestor(protected_tip.as_ref()) == Reachability::Ancestor
        {
            *integration_status = IntegrationEvidenceStatus::Integrated {
                trunk_oid: trunk.clone(),
                proof:     IntegrationProof::ProtectedTipAncestor,
                witness:   IntegrationWitness::EvaluatedTrunk,
            };
        }
    }
}

/// Evaluate each reservation once in the context of the branch that judges it this pass.
fn observe_target_group_evidence(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    groups: &BTreeMap<IntegrationTarget, HashSet<ReservationId>>,
    targets: JudgedTargetObservations<'_>,
    repository_root: &Path,
    budget: &mut ReconciliationScopedPatchEvaluationBudget,
) -> Result<Vec<RepositoryEvidenceObservation>, ReservationReplayError> {
    let JudgedTargetObservations {
        repository_trunk,
        targets: observations,
        reachabilities,
        evidence_read,
    } = targets;
    let mut indexed_evidence = Vec::new();
    let unavailable_reachability = TargetIntegrationReachability::default();
    for (target, selected) in groups {
        if target != repository_trunk
            && matches!(observations.get(target), Some(TargetObservation::Missing))
        {
            continue;
        }
        let judged_target = if matches!(observations.get(target), Some(TargetObservation::Missing))
        {
            repository_trunk
        } else {
            target
        };
        let judged_commit =
            observations
                .get(judged_target)
                .map_or(
                    JudgedTargetTip::ObjectUnknown,
                    |observation| match observation {
                        TargetObservation::Resolved(commit) => {
                            JudgedTargetTip::Resolved(commit.clone())
                        },
                        TargetObservation::Missing
                        | TargetObservation::ExtentOnly(_)
                        | TargetObservation::ObjectUnknown
                        | TargetObservation::NotRead(_) => JudgedTargetTip::ObjectUnknown,
                    },
                );
        let mut context = TargetIntegrationEvidenceContext {
            repository_root,
            repository_trunk: &judged_commit,
            integration_reachability: reachabilities
                .get(judged_target)
                .unwrap_or(&unavailable_reachability),
            scoped_patch_evaluation_budget: budget,
        };
        indexed_evidence.extend(
            scoped_patch_evaluation_order(reservations, selected, &judged_commit)
                .into_iter()
                .map(|(index, reservation)| {
                    let observation =
                        if evidence_read.includes(reservation, reservations, ordering_graph)? {
                            let mut observed = repository_evidence(reservation, &mut context)?;
                            if matches!(judged_commit, JudgedTargetTip::ObjectUnknown) {
                                targets.confirm_released_tip(&mut observed.evidence);
                            }
                            observed
                        } else {
                            retained_released_evidence(reservation, &mut context)?
                        };
                    Ok((index, observation))
                })
                .collect::<Result<Vec<_>, ReservationReplayError>>()?,
        );
    }
    indexed_evidence.sort_by_key(|(index, _)| *index);
    Ok(indexed_evidence
        .into_iter()
        .map(|(_, observation)| observation)
        .collect())
}

/// Apply the observed repository facts to every retained reservation, collecting the journal
/// updates, alert subjects, and snapshot rows the plan is assembled from.
fn reconcile_observed_reservations(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    ledger_checkout: LedgerCheckoutIdentity<'_>,
    worktree_registry: &WorktreeRegistry,
    repository_evidence_observations: Vec<RepositoryEvidenceObservation>,
) -> Result<ReconciledReservations, ReservationReplayError> {
    let mut changes = ReconciliationChanges::default();
    let mut alert_subjects = Vec::new();
    let mut snapshots = Vec::new();
    for (reservation, repository_evidence_observation) in
        reservations.iter().zip(repository_evidence_observations)
    {
        let observation = worktree_registry.classify(
            ledger_checkout.repository,
            ledger_checkout.common_git_directory,
            reservation,
        );
        if let WorktreeRelocation::Relocated { current_root } = &observation.relocation {
            changes.operations.push(JournalOperation::RelocateWorktree {
                reservation_id: reservation.id(),
                worktree_id:    reservation.actor().worktree,
                previous_root:  reservation.worktree_root().clone(),
                current_root:   current_root.clone(),
            });
        }
        alert_subjects.push(AlertSubject {
            reservation_id:    reservation.id(),
            worktree_liveness: observation.liveness,
        });
        append_evidence_and_retention(
            reservation,
            &repository_evidence_observation,
            reservations,
            ordering_graph,
            &mut changes,
        )?;
        snapshots.push(RepositoryReservationSnapshot {
            reservation_id:    reservation.id(),
            worktree_liveness: observation.liveness,
            worktree_head:     observation.head,
            evidence:          repository_evidence_observation.evidence,
        });
    }
    Ok(ReconciledReservations {
        changes,
        alert_subjects,
        snapshots,
    })
}

fn scoped_patch_evaluation_order<'reservation>(
    reservations: &'reservation RetainedReservationSet,
    selected: &HashSet<ReservationId>,
    repository_trunk: &JudgedTargetTip,
) -> Vec<(usize, &'reservation Reservation)> {
    let mut evaluation_order = reservations
        .iter()
        .enumerate()
        .filter(|(_, reservation)| selected.contains(&reservation.id()))
        .collect::<Vec<_>>();
    if let JudgedTargetTip::Resolved(target) = repository_trunk {
        evaluation_order
            .sort_by_key(|(_, reservation)| reservation.scoped_patch_evaluation_priority(target));
    }
    evaluation_order
}

/// Prepare the actual reconciliation and proposed-ref constraint read from one replay.
///
/// Prepared decisions project actual-trunk settlements before observing the proposal. Committed
/// audits keep replayed lifecycles so newly integrated reservations still enter the permit audit.
/// Proposed-target evidence never settles reservations.
///
/// Each observed trunk target uses one `cat-file` batch and one grouped `rev-list` to classify all
/// integration-proof ancestors. Graph predecessor queries use one grouped `rev-list` for every
/// incorporation subject and successor head. The initial object batch also supplies retention
/// availability; newly settled witnesses require one additional batch of the final repairs.
/// One `update-ref` transaction applies every repair and deletion after append succeeds.
/// These invocation counts are independent of the total retained-reservation count. Scoped patch
/// comparisons reuse identical proof inputs and evaluate at most one distinct proof subject for
/// each observed trunk target.
pub(crate) fn prepare_gate_reconciliation(
    state: &ReplayedLedgerState<'_>,
    ledger_repository: RepoInstanceId,
    berth_config: &BerthConfig,
    proposed_move: &ProposedTargetMove,
    purpose: GateReconciliationPurpose,
    prepared: PreparedRewriteReconciliation<'_>,
) -> Result<GateReconciliation, GateReconciliationError> {
    let PreparedRewriteReconciliation {
        repository,
        preflight: rewrite_preflight,
    } = prepared;
    let worktree_context = repository.context();
    let reservations = state
        .reservations()
        .map_err(GateReconciliationError::Reservation)?;
    let reservations = rewrite_preflight.project(reservations)?;
    let ordering_graph = state
        .ordering_graph()
        .map_err(GateReconciliationError::Edge)?;
    let mut scoped_patch_evaluation_budget = rewrite_preflight.budget;
    let mut successor_scoped_patch_evaluation_budget =
        ReconciliationSuccessorScopedPatchEvaluationBudget::default();
    let target_upstreams = TargetUpstreams::default();
    // A gate decides one ref update; runs end on the ordinary reconciliation that follows.
    let mut reconciliation_evidence_context = ReconciliationEvidenceContext {
        repository,
        loaded_coordination_events: state.loaded_coordination_events(),
        merged_run_endings: MergedRunEndings::Defer,
        stale_scope_releases: StaleScopeReleases::Defer,
        target_upstreams: &target_upstreams,
        holder_status_read: HolderStatusRead::Complete,
        berth_config,
        evidence_read: ReservationEvidenceRead::for_repository(repository),
        scoped_patch_evaluation_budget: &mut scoped_patch_evaluation_budget,
        successor_scoped_patch_evaluation_budget: &mut successor_scoped_patch_evaluation_budget,
        rewritten_commits: &rewrite_preflight.rewritten_commits,
    };
    let mut reconciliation = build_plan(
        &reservations,
        ordering_graph,
        RepositoryObservationScope::CurrentOrderingGraph,
        ledger_repository,
        worktree_context,
        &mut reconciliation_evidence_context,
    )
    .map_err(|error| match error {
        ReconciliationBuildError::Git(error) => GateReconciliationError::Git(error),
        ReconciliationBuildError::Config(error) => GateReconciliationError::Config(error),
        ReconciliationBuildError::Reservation(error) => GateReconciliationError::Reservation(error),
        ReconciliationBuildError::WorktreeRegistry(error) => {
            GateReconciliationError::WorktreeRegistry(error)
        },
    })?;
    let mut operations = rewrite_preflight.operations;
    operations.append(&mut reconciliation.operations);
    reconciliation.operations = operations;
    reconciliation.action.record_rewrite_progress(
        rewrite_preflight.completed_markers,
        rewrite_preflight.updated_markers,
        &rewrite_preflight.tips_without_pair,
    );
    reconciliation.action.trunk_resolution_calls += rewrite_preflight.trunk_resolution_calls;
    let reservations = match purpose {
        GateReconciliationPurpose::PreparedDecision => reservations
            .with_pending_settlements(&reconciliation.operations)
            .map_err(GateReconciliationError::Reservation)?,
        GateReconciliationPurpose::CommittedAudit => reservations.into_owned(),
    };
    let proposed_observation = observe_proposed_target(
        &reservations,
        ordering_graph,
        &rewrite_preflight.deferred_subjects,
        &reconciliation.action.repository_snapshot,
        worktree_context,
        proposed_move,
        &mut reconciliation_evidence_context,
    )?;
    for operation in proposed_observation.operations {
        if !reconciliation.operations.contains(&operation) {
            reconciliation.operations.push(operation);
        }
    }
    let constraints = ordering_graph
        .integration_constraints(
            &reservations,
            &proposed_observation.snapshot,
            state.generation(),
        )
        .map_err(|fact| {
            GateReconciliationError::MissingReadinessFact(ReadinessError::at(
                worktree_context.repository_root(),
                fact,
            ))
        })?;
    Ok(GateReconciliation {
        reconciliation,
        constraints,
        reservations,
        judged_reservations: proposed_observation.judged_reservations,
        deferred_rewrite_subjects: rewrite_preflight.deferred_subjects,
    })
}

fn reservations_judged_at_proposed_target(
    reservations: &RetainedReservationSet,
    actual_snapshot: &RepositorySnapshot,
    proposed_target: &IntegrationTarget,
) -> HashSet<ReservationId> {
    reservations
        .iter()
        .filter(|reservation| {
            let target = actual_snapshot.recorded_target(reservation.id());
            target == proposed_target
                || (proposed_target == actual_snapshot.repository_trunk_target()
                    && matches!(
                        actual_snapshot.targets().get(target),
                        Some(TargetObservation::Missing)
                    ))
        })
        .map(Reservation::id)
        .collect()
}

fn observe_proposed_target(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    deferred_rewrite_subjects: &[DeferredRewriteIntegrationSubject],
    actual_snapshot: &RepositorySnapshot,
    worktree_context: &WorktreeContext,
    proposed_move: &ProposedTargetMove,
    reconciliation_evidence_context: &mut ReconciliationEvidenceContext<'_>,
) -> Result<ProposedTargetObservation, GateReconciliationError> {
    let proposed_target = &proposed_move.target;
    let target_tip = JudgedTargetTip::Resolved(proposed_move.proposed.clone());
    let selected =
        reservations_judged_at_proposed_target(reservations, actual_snapshot, proposed_target);
    let (trunk_target, mut targets, reservation_targets) = actual_snapshot.target_facts();
    let successor_tips = cross_target_successor_tips(
        reservations,
        ordering_graph,
        deferred_rewrite_subjects,
        actual_snapshot,
        proposed_target,
        &selected,
    );
    let integration_reachability = proposed_target_reachability(
        reservations,
        ordering_graph,
        actual_snapshot,
        reconciliation_evidence_context,
        proposed_move,
        &selected,
        &successor_tips,
    )?;
    let mut target_evidence_context = TargetIntegrationEvidenceContext {
        repository_root:                worktree_context.repository_root(),
        repository_trunk:               &target_tip,
        integration_reachability:       &integration_reachability,
        scoped_patch_evaluation_budget: reconciliation_evidence_context
            .scoped_patch_evaluation_budget,
    };
    let evidence = proposed_target_evidence(
        reservations,
        ordering_graph,
        &selected,
        &reconciliation_evidence_context.evidence_read,
        &mut target_evidence_context,
    )
    .map_err(GateReconciliationError::Reservation)?;
    let mut operations = Vec::new();
    let reservation_snapshots = proposed_reservation_snapshots(
        worktree_context.repository_root(),
        reservations,
        &selected,
        actual_snapshot,
        evidence,
        &mut operations,
    )?;
    let successor_incorporation = successor_incorporation_evidence(
        worktree_context.repository_root(),
        reservations,
        ordering_graph,
        RepositoryObservationScope::CurrentOrderingGraph,
        &reservation_snapshots,
        reconciliation_evidence_context.successor_scoped_patch_evaluation_budget,
    )
    .map_err(GateReconciliationError::Reservation)?;
    operations.extend(successor_incorporation.operations);
    targets.insert(
        proposed_target.clone(),
        TargetObservation::Resolved(proposed_move.proposed.clone()),
    );
    let proposed_predecessors = cross_target_predecessor_evidence(
        ordering_graph,
        RepositoryObservationScope::CurrentOrderingGraph,
        reservations,
        &reservation_snapshots,
        &target_tip,
        &integration_reachability,
    );
    let cross_target_predecessors = if proposed_target == &trunk_target {
        proposed_predecessors.clone()
    } else {
        actual_snapshot.cross_target_predecessor_evidence().clone()
    };
    let proposed_landing = proposed_landing(
        &successor_tips,
        &integration_reachability,
        proposed_predecessors,
    );
    Ok(ProposedTargetObservation {
        snapshot: RepositorySnapshot::new(
            trunk_target,
            targets,
            reservation_targets,
            reservation_snapshots,
            successor_incorporation.by_predecessor,
            cross_target_predecessors,
        )
        .with_proposed_landing(proposed_landing),
        operations,
        judged_reservations: selected,
    })
}

/// Give each selected reservation its evidence at the proposed tip, and keep the other snapshots.
fn proposed_reservation_snapshots(
    root: &Path,
    reservations: &RetainedReservationSet,
    selected: &HashSet<ReservationId>,
    actual_snapshot: &RepositorySnapshot,
    evidence: Vec<(&Reservation, RepositoryEvidenceObservation)>,
    operations: &mut Vec<JournalOperation>,
) -> Result<Vec<RepositoryReservationSnapshot>, GateReconciliationError> {
    let missing =
        |fact| GateReconciliationError::MissingReadinessFact(ReadinessError::at(root, fact));
    let observed = |id| actual_snapshot.reservation(id).map_err(missing);
    let mut reservation_snapshots = evidence
        .into_iter()
        .map(|(reservation, repository_evidence_observation)| {
            let actual_reservation = observed(reservation.id())?;
            append_scoped_patch_journal_update(
                reservation,
                &repository_evidence_observation.scoped_patch_comparison,
                operations,
            );
            Ok(RepositoryReservationSnapshot {
                reservation_id:    reservation.id(),
                worktree_liveness: actual_reservation.worktree_liveness,
                worktree_head:     actual_reservation.worktree_head.clone(),
                evidence:          repository_evidence_observation.evidence,
            })
        })
        .collect::<Result<Vec<_>, GateReconciliationError>>()?;
    for reservation in reservations
        .iter()
        .filter(|reservation| !selected.contains(&reservation.id()))
    {
        reservation_snapshots.push(observed(reservation.id())?.clone());
    }
    Ok(reservation_snapshots)
}

/// Collect the recorded tips of each open cross-target successor that this update can bring.
///
/// These are the tips that `gate::decision::entering_reservations` accepts, with two exceptions.
/// A worktree `HEAD` that lands brings each predecessor that it contains. A protected tip at the
/// start of the claim brings no work of the successor.
fn cross_target_successor_tips(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    deferred_rewrite_subjects: &[DeferredRewriteIntegrationSubject],
    actual_snapshot: &RepositorySnapshot,
    proposed_target: &IntegrationTarget,
    selected: &HashSet<ReservationId>,
) -> HashMap<ReservationId, Vec<GitObjectId>> {
    let proposes_trunk = proposed_target == actual_snapshot.repository_trunk_target();
    let successors = ordering_graph
        .predecessors()
        .flat_map(|predecessor| {
            predecessor
                .successors
                .iter()
                .copied()
                .filter(move |successor| {
                    !actual_snapshot.shares_judging_target(predecessor.reservation_id, *successor)
                })
        })
        .filter(|successor| proposes_trunk || selected.contains(successor))
        .collect::<HashSet<_>>();
    reservations
        .iter()
        .filter(|reservation| !reservation.is_terminal() && successors.contains(&reservation.id()))
        .map(|reservation| {
            let tips = reservation
                .recorded_protected_tips()
                .map(AsRef::as_ref)
                .chain(deferred_rewrite_tips(
                    deferred_rewrite_subjects,
                    reservation.id(),
                ))
                .cloned()
                .collect::<Vec<_>>();
            (reservation.id(), tips)
        })
        .filter(|(_, tips)| !tips.is_empty())
        .collect()
}

/// The commits that a deferred rewrite of the reservation made.
fn deferred_rewrite_tips(
    deferred_rewrite_subjects: &[DeferredRewriteIntegrationSubject],
    reservation_id: ReservationId,
) -> impl Iterator<Item = &GitObjectId> {
    deferred_rewrite_subjects
        .iter()
        .filter(move |subject| subject.validation.reservation_id == reservation_id)
        .flat_map(|subject| &subject.rewritten_tips)
}

/// Name the successors that the proposed tip lands or can land, with the predecessors that the same
/// tip contains.
fn proposed_landing(
    successor_tips: &HashMap<ReservationId, Vec<GitObjectId>>,
    integration_reachability: &TargetIntegrationReachability,
    predecessors: CrossTargetPredecessorEvidence,
) -> ProposedLanding {
    let successors = successor_tips
        .iter()
        .filter_map(|(successor, tips)| {
            let reachability = tips
                .iter()
                .map(|tip| integration_reachability.for_ancestor(tip))
                .collect::<Vec<_>>();
            if reachability.contains(&Reachability::Ancestor) {
                Some((*successor, SuccessorLanding::Proved))
            } else if reachability.contains(&Reachability::ObjectUnknown) {
                Some((*successor, SuccessorLanding::Unknown))
            } else {
                None
            }
        })
        .collect();
    ProposedLanding {
        successors,
        predecessors,
    }
}

/// Observe the evidence of each selected reservation at the proposed tip, in retained order.
fn proposed_target_evidence<'reservation>(
    reservations: &'reservation RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    selected: &HashSet<ReservationId>,
    evidence_read: &ReservationEvidenceRead,
    context: &mut TargetIntegrationEvidenceContext<'_>,
) -> Result<Vec<(&'reservation Reservation, RepositoryEvidenceObservation)>, ReservationReplayError>
{
    let mut indexed_evidence =
        scoped_patch_evaluation_order(reservations, selected, context.repository_trunk)
            .into_iter()
            .map(|(index, reservation)| {
                evidence_read
                    .evidence(reservation, reservations, ordering_graph, context)
                    .map(|observation| (index, reservation, observation))
            })
            .collect::<Result<Vec<_>, _>>()?;
    indexed_evidence.sort_by_key(|(index, _, _)| *index);
    Ok(indexed_evidence
        .into_iter()
        .map(|(_, reservation, observation)| (reservation, observation))
        .collect())
}

fn proposed_target_reachability(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    actual_snapshot: &RepositorySnapshot,
    context: &ReconciliationEvidenceContext<'_>,
    proposed_move: &ProposedTargetMove,
    selected: &HashSet<ReservationId>,
    successor_tips: &HashMap<ReservationId, Vec<GitObjectId>>,
) -> Result<TargetIntegrationReachability, GateReconciliationError> {
    let scope = RepositoryObservationScope::CurrentOrderingGraph;
    let (trunk_target, targets, reservation_targets) = actual_snapshot.target_facts();
    let orders_edges = proposed_move.target == trunk_target || !successor_tips.is_empty();
    let mut tips = successor_tips
        .values()
        .flatten()
        .cloned()
        .collect::<Vec<_>>();
    if orders_edges {
        tips.extend(observed_predecessor_target_tips(
            ordering_graph,
            scope,
            &trunk_target,
            &reservation_targets,
            &targets,
        ));
        // `reservations` does not name a landing that this pass found.
        tips.extend(
            observed_predecessors(ordering_graph, scope)
                .into_iter()
                .filter_map(|predecessor| actual_snapshot.reservation(predecessor).ok())
                .filter_map(|snapshot| PredecessorLanding::of(&snapshot.evidence))
                .flat_map(PredecessorLanding::commits)
                .cloned(),
        );
    }
    let edge_candidates = if orders_edges {
        EdgeCandidates::including(scope, &tips)
    } else {
        EdgeCandidates::Excluded
    };
    TargetIntegrationReachability::observe(
        context.repository,
        reservations,
        ordering_graph,
        &JudgedTargetTip::Resolved(proposed_move.proposed.clone()),
        selected,
        edge_candidates,
        &context.evidence_read,
    )
    .map_err(GateReconciliationError::Reservation)
}

/// A rejected gate has no append repairs. Report only the refs that Git already refused.
/// Convert after the ledger releases its lock.
impl From<GateReconciliation> for RetentionMaintenance {
    fn from(rejected: GateReconciliation) -> Self {
        rejected
            .reconciliation
            .action
            .unrecorded_commits
            .report_with(Self::Completed)
    }
}

impl GateReconciliation {
    /// Whether this proposed branch update judges the reservation.
    pub(crate) fn judges(&self, reservation_id: ReservationId) -> bool {
        self.judged_reservations.contains(&reservation_id)
    }

    /// Whether this pass ends the reservation if Git accepts the ref of its commit.
    pub(crate) fn only_a_refused_ref_keeps_open(&self, reservation_id: ReservationId) -> bool {
        self.reconciliation
            .action
            .unrecorded_commits
            .withheld_ends
            .contains(&reservation_id)
    }

    /// Borrow the shared gate-and-board projection prepared at this generation.
    pub(crate) const fn constraints(&self) -> &IntegrationConstraintProjection { &self.constraints }

    /// Borrow reservations when a stateful caller validates its marker-derived actor.
    pub(crate) const fn reservations(&self) -> &RetainedReservationSet { &self.reservations }

    /// Keep an unaccepted rewrite subject entering when any nominated destination enters trunk.
    pub(crate) fn deferred_rewrite_enters(
        &self,
        reservation_id: ReservationId,
        newly_reachable: &[GitObjectId],
    ) -> bool {
        deferred_rewrite_tips(&self.deferred_rewrite_subjects, reservation_id)
            .any(|tip| newly_reachable.contains(tip))
    }

    /// The newest replaced protected tip of the reservation that the update brings.
    pub(crate) fn entering_replaced_tip(
        &self,
        reservation_id: ReservationId,
        newly_reachable: &[GitObjectId],
    ) -> Option<&ProtectedReservationTip> {
        self.reservations
            .reservation(reservation_id)
            .ok()?
            .replaced_protected_tips()
            .iter()
            .rfind(|tip| newly_reachable.contains(tip.as_ref()))
    }

    /// Retain durable content checks while leaving actual-trunk lifecycle updates to commands.
    pub(crate) fn into_committed_hook_action(
        self,
        additional_operations: Vec<JournalOperation>,
    ) -> Result<PreparedCommittedHookReconciliation, GitError> {
        let mut operations = self
            .reconciliation
            .operations
            .into_iter()
            .filter(|operation| {
                // Accepted resnapshots move outstanding anchors without releasing them.
                // The remaining records retain immutable content checks and comparison ordering.
                // Evidence and lifecycle changes remain the responsibility of commands.
                matches!(
                    operation,
                    JournalOperation::Resnapshot { .. }
                        | JournalOperation::ScopedPatchEquivalenceChecked { .. }
                        | JournalOperation::ScopedPatchComparisonAttempted { .. }
                        | JournalOperation::SuccessorScopedPatchEquivalenceChecked { .. }
                        | JournalOperation::SuccessorScopedPatchComparisonAttempted { .. }
                )
            })
            .collect::<Vec<_>>();
        let retention_repairs = operations
            .iter()
            .filter_map(|operation| match operation {
                JournalOperation::Resnapshot {
                    reservation_id,
                    snapshot: ReservationSnapshot::Outstanding { protected_tip, .. },
                } => Some((*reservation_id, protected_tip.as_ref().clone())),
                _ => None,
            })
            .collect::<HashMap<_, _>>()
            .into_iter()
            .map(|(id, tip)| ReservationRetentionRefRepair::new(id, tip))
            .collect::<Vec<_>>();
        let retention_transaction = self
            .reconciliation
            .action
            .retention_transaction
            .for_committed_hook(
                &self.reconciliation.action.repository_root,
                &self.reconciliation.action.object_reader,
                &retention_repairs,
            )?;
        operations.extend(additional_operations);
        Ok(PreparedCommittedHookReconciliation {
            operations,
            // The committed audit retains no claim from the reconciliation plan.
            cover_actors: HashMap::new(),
            action: CommittedHookReconciliationAction {
                retention_transaction,
                completed_markers: self.reconciliation.action.completed_rewrite_markers,
                updated_markers: self.reconciliation.action.updated_rewrite_markers,
                unrecorded_commits: self.reconciliation.action.unrecorded_commits,
            },
        })
    }

    /// Join a gate decision and its journal records to the prepared reconciliation.
    pub(crate) fn into_action<Decision>(
        mut self,
        additional_operations: Vec<JournalOperation>,
        decision: Decision,
    ) -> (
        Vec<JournalOperation>,
        HashMap<ReservationId, CoverClaimActor>,
        GateReconciliationAction<Decision>,
    ) {
        self.reconciliation.operations.extend(additional_operations);
        (
            self.reconciliation.operations,
            self.reconciliation.cover_actors,
            GateReconciliationAction {
                reconciliation: self.reconciliation.action,
                decision,
            },
        )
    }
}

/// Journal records and ordered repairs prepared for one committed-hook audit.
pub(crate) struct PreparedCommittedHookReconciliation {
    pub(crate) operations:   Vec<JournalOperation>,
    pub(crate) cover_actors: HashMap<ReservationId, CoverClaimActor>,
    pub(crate) action:       CommittedHookReconciliationAction,
}

/// Post-append repairs for an audit that preserves reservation lifecycles.
pub(crate) struct CommittedHookReconciliationAction {
    /// The complete ref write, with all object availability established before acquisition.
    retention_transaction: PreparedRetentionRefTransaction,
    /// Fully imported maps retired after their resnapshots commit.
    completed_markers:     Vec<PendingBranchRewriteMarker>,
    /// Partial import progress retained for the next pass.
    updated_markers:       Vec<PendingBranchRewriteMarker>,
    unrecorded_commits:    UnrecordedCommits,
}

/// What the audit reports after the ledger lock is released.
pub(crate) struct CommittedHookMaintenance {
    retention:          RetentionMaintenance,
    unrecorded_commits: UnrecordedCommits,
}

impl CommittedHookMaintenance {
    pub(crate) fn report(self) { self.unrecorded_commits.report_with(self.retention).report(); }
}

impl CommittedHookReconciliationAction {
    /// Apply only side effects supported by the filtered committed-hook records.
    pub(crate) fn commit(
        self,
        _state: &ReplayedLedgerState<'_>,
        recoverable_failures: &RecoverableReconciliationAppendFailures,
    ) -> Result<CommittedHookMaintenance, ReconcileError> {
        let retention = self
            .retention_transaction
            .commit_maintenance(&recoverable_failures.head_maintenance)?;
        permit::update_branch_rewrite_markers(&self.updated_markers)?;
        permit::delete_branch_rewrite_markers(&self.completed_markers)?;
        Ok(CommittedHookMaintenance {
            retention,
            unrecorded_commits: self.unrecorded_commits,
        })
    }
}

impl<Decision> GateReconciliationAction<Decision> {
    /// Apply ordered repairs without constructing the response under the lock.
    pub(crate) fn commit_repairs(
        mut self,
        state: &ReplayedLedgerState<'_>,
        failures: &RecoverableReconciliationAppendFailures,
    ) -> Result<Self, ReconcileError> {
        self.reconciliation = self.reconciliation.commit_repairs(state, failures)?;
        Ok(self)
    }

    /// Build the gate report from committed journal truth after unlocking.
    pub(crate) fn finish(
        self,
        state: &ReplayedLedgerState<'_>,
        invoking_worktree: WorktreeId,
    ) -> Result<(ReconciliationReport, Decision), ReconcileError> {
        let report =
            self.reconciliation
                .finish(state, invoking_worktree, ReportReservations::CopyReplay)?;
        Ok((report, self.decision))
    }
}

/// Gate preparation could not produce complete replayed constraints.
#[derive(Debug)]
pub(crate) enum GateReconciliationError {
    Git(GitError),
    Config(ConfigError),
    /// Reservation replay failed.
    Reservation(ReservationReplayError),
    /// Ordering-graph replay failed.
    Edge(EdgeReplayError),
    /// The repository's worktree registry could not be observed.
    WorktreeRegistry(WorktreeRegistryError),
    /// A derived readiness value lacked a required repository fact.
    MissingReadinessFact(ReadinessError),
    /// A concurrent transaction changed an accepted rewrite subject.
    RewriteSubjectChanged(ReservationId),
}

impl Display for GateReconciliationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git(error) => error.fmt(formatter),
            Self::Config(error) => error.fmt(formatter),
            Self::RewriteSubjectChanged(id) => write!(
                formatter,
                "reservation {id} changed during rewrite acceptance. Run `cargo-berth board --json` to retry reconciliation."
            ),
            Self::Reservation(error) => error.fmt(formatter),
            Self::Edge(error) => error.fmt(formatter),
            Self::WorktreeRegistry(error) => error.fmt(formatter),
            Self::MissingReadinessFact(error) => error.fmt(formatter),
        }
    }
}

impl From<RewriteProjectionError> for GateReconciliationError {
    fn from(error: RewriteProjectionError) -> Self {
        match error {
            RewriteProjectionError::Reservation(error) => Self::Reservation(error),
            RewriteProjectionError::RewriteSubjectChanged(id) => Self::RewriteSubjectChanged(id),
        }
    }
}

impl Error for GateReconciliationError {}

fn repository_evidence(
    reservation: &Reservation,
    target_evidence_context: &mut TargetIntegrationEvidenceContext<'_>,
) -> Result<RepositoryEvidenceObservation, ReservationReplayError> {
    match reservation.evidence_state()? {
        ReservationEvidenceState::Active { .. } => Ok(RepositoryEvidenceObservation {
            evidence:                RepositoryReservationEvidence::Active,
            revalidation:            EvidenceRevalidationObservation::NotApplicable,
            scoped_patch_comparison: ScopedPatchComparisonJournalUpdate::Unchanged,
        }),
        ReservationEvidenceState::Outstanding {
            protected_tip,
            trunk_snapshot,
            integration_status: materialized,
        } => Ok(observe_outstanding_repository_evidence(
            target_evidence_context,
            reservation,
            protected_tip,
            &trunk_snapshot,
            materialized,
        )),
        ReservationEvidenceState::Released {
            protected_tip,
            trunk_snapshot,
            disposition,
            integration_status: materialized,
        } => Ok(observe_released_repository_evidence(
            target_evidence_context,
            reservation,
            protected_tip,
            &trunk_snapshot,
            disposition,
            materialized,
        )),
        ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint { integration, .. } => {
            let status = match target_evidence_context.repository_trunk {
                JudgedTargetTip::Resolved(trunk) => {
                    integration.target.revalidate_ancestry(trunk, |ancestor| {
                        target_evidence_context
                            .integration_reachability
                            .for_ancestor(ancestor)
                    })
                },
                JudgedTargetTip::ObjectUnknown => IntegrationEvidenceStatus::ObjectUnknown,
            };
            Ok(RepositoryEvidenceObservation {
                evidence:
                    RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint {
                        integration,
                        integration_status: status,
                    },
                revalidation:            EvidenceRevalidationObservation::Apply,
                scoped_patch_comparison: ScopedPatchComparisonJournalUpdate::Unchanged,
            })
        },
        ReservationEvidenceState::ReleasedWithoutCheckpoint { disposition } => {
            Ok(RepositoryEvidenceObservation {
                evidence:                RepositoryReservationEvidence::ReleasedWithoutCheckpoint {
                    disposition,
                },
                revalidation:            EvidenceRevalidationObservation::NotApplicable,
                scoped_patch_comparison: ScopedPatchComparisonJournalUpdate::Unchanged,
            })
        },
    }
}

/// Carry released audit state through a hook without opening its historical Git objects.
fn retained_released_evidence(
    reservation: &Reservation,
    context: &mut TargetIntegrationEvidenceContext<'_>,
) -> Result<RepositoryEvidenceObservation, ReservationReplayError> {
    let evidence = match reservation.evidence_state()? {
        ReservationEvidenceState::Released {
            protected_tip,
            disposition,
            integration_status,
            ..
        } => RepositoryReservationEvidence::Released {
            protected_tip,
            disposition,
            integration_status,
        },
        ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
            integration,
            integration_status,
        } => RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint {
            integration,
            integration_status,
        },
        ReservationEvidenceState::ReleasedWithoutCheckpoint { disposition } => {
            RepositoryReservationEvidence::ReleasedWithoutCheckpoint { disposition }
        },
        _ => return repository_evidence(reservation, context),
    };
    Ok(RepositoryEvidenceObservation {
        evidence,
        revalidation: EvidenceRevalidationObservation::PreserveMaterialized,
        scoped_patch_comparison: ScopedPatchComparisonJournalUpdate::Unchanged,
    })
}

fn observe_outstanding_repository_evidence(
    target_evidence_context: &mut TargetIntegrationEvidenceContext<'_>,
    reservation: &Reservation,
    protected_tip: ProtectedReservationTip,
    trunk_snapshot: &GitObjectId,
    materialized: IntegrationEvidenceStatus,
) -> RepositoryEvidenceObservation {
    let observation = revalidate_protected_tip(
        target_evidence_context,
        reservation,
        &protected_tip,
        trunk_snapshot,
        materialized,
    );
    RepositoryEvidenceObservation {
        evidence:                RepositoryReservationEvidence::Outstanding {
            protected_tip,
            integration_status: observation.status,
        },
        revalidation:            observation.revalidation,
        scoped_patch_comparison: observation.scoped_patch_comparison,
    }
}

fn observe_released_repository_evidence(
    target_evidence_context: &mut TargetIntegrationEvidenceContext<'_>,
    reservation: &Reservation,
    protected_tip: ProtectedReservationTip,
    trunk_snapshot: &GitObjectId,
    disposition: ReleaseDisposition,
    materialized: IntegrationEvidenceStatus,
) -> RepositoryEvidenceObservation {
    let observation = match disposition.revalidation_subject() {
        ReleaseRevalidationSubject::ProtectedTip => revalidate_protected_tip(
            target_evidence_context,
            reservation,
            &protected_tip,
            trunk_snapshot,
            materialized,
        ),
        ReleaseRevalidationSubject::RewrittenIntegration(trunk_commit) => {
            IntegrationStatusObservation::new(
                match target_evidence_context.repository_trunk {
                    JudgedTargetTip::Resolved(trunk) => {
                        trunk_commit.revalidate_ancestry(trunk, |witness| {
                            target_evidence_context
                                .integration_reachability
                                .for_ancestor(witness)
                        })
                    },
                    JudgedTargetTip::ObjectUnknown => IntegrationEvidenceStatus::ObjectUnknown,
                },
                EvidenceRevalidationObservation::Apply,
                ScopedPatchComparisonJournalUpdate::Unchanged,
            )
        },
        ReleaseRevalidationSubject::None => IntegrationStatusObservation::new(
            materialized,
            EvidenceRevalidationObservation::NotApplicable,
            ScopedPatchComparisonJournalUpdate::Unchanged,
        ),
    };
    RepositoryEvidenceObservation {
        evidence:                RepositoryReservationEvidence::Released {
            protected_tip,
            disposition,
            integration_status: observation.status,
        },
        revalidation:            observation.revalidation,
        scoped_patch_comparison: observation.scoped_patch_comparison,
    }
}

/// Answer one reservation's integration against the observed trunk, re-deriving only when needed.
fn revalidate_protected_tip(
    target_evidence_context: &mut TargetIntegrationEvidenceContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    trunk_snapshot: &GitObjectId,
    materialized: IntegrationEvidenceStatus,
) -> IntegrationStatusObservation {
    let JudgedTargetTip::Resolved(current_trunk_oid) = target_evidence_context.repository_trunk
    else {
        return IntegrationStatusObservation::new(
            IntegrationEvidenceStatus::ObjectUnknown,
            EvidenceRevalidationObservation::Apply,
            ScopedPatchComparisonJournalUpdate::Unchanged,
        );
    };
    match IntegrationProofStanding::observe(
        &materialized,
        trunk_snapshot,
        target_evidence_context.integration_reachability,
    ) {
        IntegrationProofStanding::Holds => {
            let status = reanchored_proof(
                &materialized,
                current_trunk_oid,
                target_evidence_context
                    .integration_reachability
                    .for_ancestor(protected_tip.as_ref()),
            );
            // Settlement needs the current trunk. A released tip can keep its earlier proof.
            let revalidation = match (reservation.lifecycle(), &materialized, &status) {
                (
                    ReservationLifecycle::Released { .. },
                    IntegrationEvidenceStatus::Integrated {
                        trunk_oid,
                        proof: IntegrationProof::ProtectedTipAncestor,
                        witness,
                    },
                    IntegrationEvidenceStatus::Integrated {
                        trunk_oid: observed,
                        proof: IntegrationProof::ProtectedTipAncestor,
                        witness: current_witness,
                    },
                ) if trunk_oid != observed && witness == current_witness => {
                    EvidenceRevalidationObservation::PreserveMaterialized
                },
                _ => EvidenceRevalidationObservation::Apply,
            };
            IntegrationStatusObservation::new(
                status,
                revalidation,
                ScopedPatchComparisonJournalUpdate::Unchanged,
            )
        },
        IntegrationProofStanding::ProvingTrunkUnknown => IntegrationStatusObservation::new(
            IntegrationEvidenceStatus::ObjectUnknown,
            EvidenceRevalidationObservation::Apply,
            ScopedPatchComparisonJournalUpdate::Unchanged,
        ),
        IntegrationProofStanding::Derive { previous_trunk } => {
            integration_status_with_retained_verdict(
                target_evidence_context,
                reservation,
                protected_tip,
                current_trunk_oid,
                &previous_trunk,
                materialized,
            )
        },
    }
}

fn integration_status_with_retained_verdict(
    target_evidence_context: &mut TargetIntegrationEvidenceContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    target: &GitObjectId,
    previous_trunk: &GitObjectId,
    materialized: IntegrationEvidenceStatus,
) -> IntegrationStatusObservation {
    let subject = reservation.integration_proof_subject_revision();
    match reservation
        .retained_scoped_patch_target_verdicts()
        .lookup(subject, target)
    {
        ScopedPatchTargetVerdictAvailability::Hit {
            comparison,
            witness,
        } => IntegrationStatusObservation::new(
            integration_status_from_retained_scoped_patch_comparison(
                comparison,
                witness,
                protected_tip,
                target,
                previous_trunk,
                target_evidence_context.integration_reachability,
            ),
            EvidenceRevalidationObservation::Apply,
            ScopedPatchComparisonJournalUpdate::Unchanged,
        ),
        ScopedPatchTargetVerdictAvailability::Miss => {
            let repository_root = target_evidence_context.repository_root;
            let integration_reachability = target_evidence_context.integration_reachability;
            let scoped_patch_evaluation_budget =
                &mut *target_evidence_context.scoped_patch_evaluation_budget;
            let scoped_patch_evaluation_key = ScopedPatchEvaluationKey {
                phase_start_head: reservation.phase_start_head().as_ref().clone(),
                protected_tip:    protected_tip.as_ref().clone(),
                target_trunk:     target.clone(),
                scopes:           reservation
                    .landing_scopes()
                    .as_slice()
                    .iter()
                    .map(|scope| ScopedPatchEvaluationScope {
                        path:       scope.path.clone(),
                        scope_kind: scope.kind.into(),
                    })
                    .collect(),
                destination:      ScopedPatchComparisonDestination::Trunk,
            };
            let evidence_observation = reservation::observe_outstanding_integration_status(
                integration_reachability.for_ancestor(protected_tip.as_ref()),
                integration_reachability.for_ancestor(previous_trunk),
                target,
                || {
                    scoped_patch_evaluation_budget.evaluate_reservation(
                        reservation.id(),
                        scoped_patch_evaluation_key,
                        || {
                            evaluate_reservation_scoped_integration(
                                repository_root,
                                reservation,
                                protected_tip,
                                target,
                                integration_reachability,
                            )
                        },
                    )
                },
            );
            match evidence_observation {
                IntegrationEvidenceObservation::Reachability(status) => {
                    IntegrationStatusObservation::new(
                        status,
                        EvidenceRevalidationObservation::Apply,
                        ScopedPatchComparisonJournalUpdate::Unchanged,
                    )
                },
                IntegrationEvidenceObservation::ScopedPatchComparison { status, evaluation } => {
                    let scoped_patch_comparison =
                        scoped_patch_journal_update(subject, target, &status, &evaluation);
                    IntegrationStatusObservation::new(
                        status,
                        EvidenceRevalidationObservation::Apply,
                        scoped_patch_comparison,
                    )
                },
                // Nothing this pass ran judged the content, so that answer is never written down:
                // a journaled status reads as settled, and the next pass would report a proof lost
                // that its own comparison was about to restore. Every pass re-derives the same
                // answer until the budget admits the comparison and records what it found.
                IntegrationEvidenceObservation::ScopedPatchComparisonDeferred => {
                    IntegrationStatusObservation::new(
                        deferred_integration_status(
                            materialized,
                            previous_trunk,
                            integration_reachability,
                        ),
                        EvidenceRevalidationObservation::PreserveMaterialized,
                        ScopedPatchComparisonJournalUpdate::Unchanged,
                    )
                },
            }
        },
    }
}

/// Evaluate historical and current locations for one admitted reservation subject.
fn evaluate_reservation_scoped_integration(
    repository_root: &Path,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    target: &GitObjectId,
    integration_reachability: &TargetIntegrationReachability,
) -> ScopedPatchIntegrationEvaluation {
    let landing_scopes = reservation.landing_scopes();
    evaluate_historical_then_current_trunk(
        target,
        || {
            git::discover_historical_integration_candidate(
                repository_root,
                reservation.phase_start_head().as_ref(),
                &landing_scopes,
                protected_tip.as_ref(),
                target,
                &integration_reachability.target_histories,
            )
        },
        |destination| {
            let history = if destination == target {
                integration_reachability
                    .target_history_after_phase_start(reservation.phase_start_head().as_ref())
            } else {
                ScopedPatchTargetHistory::NeedsGitQueries
            };
            git::scoped_patch_equivalence_with_target_history(
                repository_root,
                reservation.phase_start_head().as_ref(),
                &landing_scopes,
                protected_tip.as_ref(),
                destination,
                history,
            )
            .unwrap_or(ScopedPatchComparison::Unavailable)
        },
    )
}

/// Certify a nominated historical witness before falling back to current trunk replay.
/// Both operations belong to the same admitted proof subject and observed trunk.
fn evaluate_historical_then_current_trunk(
    target: &GitObjectId,
    discover: impl FnOnce() -> HistoricalIntegrationCandidateDiscovery,
    mut compare: impl FnMut(&GitObjectId) -> ScopedPatchComparison,
) -> ScopedPatchIntegrationEvaluation {
    let historical_unavailable = match discover() {
        HistoricalIntegrationCandidateDiscovery::Nominated(candidate) => {
            match compare(&candidate) {
                ScopedPatchComparison::Equivalent => {
                    return ScopedPatchIntegrationEvaluation::Equivalent(
                        IntegrationWitness::Historical(RewrittenIntegrationTrunkCommit::from(
                            candidate,
                        )),
                    );
                },
                ScopedPatchComparison::Different => false,
                ScopedPatchComparison::Unavailable => true,
            }
        },
        HistoricalIntegrationCandidateDiscovery::NoMatch => false,
        HistoricalIntegrationCandidateDiscovery::Unavailable => true,
    };
    match compare(target) {
        ScopedPatchComparison::Different if historical_unavailable => {
            ScopedPatchIntegrationEvaluation::HistoricalEvidenceUnavailable
        },
        comparison => comparison.into(),
    }
}

fn scoped_patch_journal_update(
    subject: IntegrationProofSubjectRevision,
    target: &GitObjectId,
    status: &IntegrationEvidenceStatus,
    evaluation: &ScopedPatchIntegrationEvaluation,
) -> ScopedPatchComparisonJournalUpdate {
    if matches!(
        evaluation,
        ScopedPatchIntegrationEvaluation::HistoricalEvidenceUnavailable
    ) {
        return ScopedPatchComparisonJournalUpdate::Attempted {
            subject,
            target: target.clone(),
        };
    }
    match status {
        IntegrationEvidenceStatus::Integrated {
            proof: IntegrationProof::ScopedPatchEquivalent,
            witness,
            ..
        } => ScopedPatchComparisonJournalUpdate::Checked {
            subject,
            target: target.clone(),
            verdict: ScopedPatchEquivalenceVerdict::Integrated,
            witness: witness.clone(),
        },
        IntegrationEvidenceStatus::TrunkRewritten => ScopedPatchComparisonJournalUpdate::Checked {
            subject,
            target: target.clone(),
            verdict: ScopedPatchEquivalenceVerdict::TrunkRewritten,
            witness: IntegrationWitness::EvaluatedTrunk,
        },
        IntegrationEvidenceStatus::NotIntegrated => ScopedPatchComparisonJournalUpdate::Checked {
            subject,
            target: target.clone(),
            verdict: ScopedPatchEquivalenceVerdict::NotIntegrated,
            witness: IntegrationWitness::EvaluatedTrunk,
        },
        IntegrationEvidenceStatus::ObjectUnknown => ScopedPatchComparisonJournalUpdate::Attempted {
            subject,
            target: target.clone(),
        },
        IntegrationEvidenceStatus::Integrated {
            proof:
                IntegrationProof::ProtectedTipAncestor | IntegrationProof::RewrittenWitnessAncestor,
            ..
        } => ScopedPatchComparisonJournalUpdate::Unchanged,
    }
}

fn integration_status_from_retained_scoped_patch_comparison(
    scoped_patch_comparison: DurableScopedPatchComparison,
    witness: IntegrationWitness,
    protected_tip: &ProtectedReservationTip,
    target: &GitObjectId,
    previous_trunk: &GitObjectId,
    integration_reachability: &TargetIntegrationReachability,
) -> IntegrationEvidenceStatus {
    match scoped_patch_comparison {
        DurableScopedPatchComparison::Equivalent => IntegrationEvidenceStatus::Integrated {
            trunk_oid: target.clone(),
            proof: IntegrationProof::ScopedPatchEquivalent,
            witness,
        },
        DurableScopedPatchComparison::Different
            if integration_reachability.for_ancestor(protected_tip.as_ref())
                == Reachability::ObjectUnknown =>
        {
            IntegrationEvidenceStatus::ObjectUnknown
        },
        DurableScopedPatchComparison::Different => {
            unproven_integration_status(previous_trunk, integration_reachability)
        },
    }
}

/// What to report when the budget admitted no comparison, so this pass judged no content.
///
/// A status already on file that names no proving trunk was derived by an earlier pass from the
/// same ancestry answers this one holds, so repeating it verbatim keeps the board reading the same
/// across every deferred pass -- and keeps an `IntegrationEvidenceStatus::ObjectUnknown` saying
/// that git could not answer instead of degrading to a `NotIntegrated` nothing established. An
/// affirmative proof whose trunk left history is the one thing this pass did refute, so it gives
/// way to whatever ancestry alone now supports.
fn deferred_integration_status(
    materialized: IntegrationEvidenceStatus,
    previous_trunk: &GitObjectId,
    integration_reachability: &TargetIntegrationReachability,
) -> IntegrationEvidenceStatus {
    if proving_trunk(&materialized).is_none() {
        return materialized;
    }
    unproven_integration_status(previous_trunk, integration_reachability)
}

/// Separate work trunk never took from work a rewritten trunk dropped.
///
/// Both answers say no proof stands; they differ in whether the trunk this reservation was last
/// measured against is still in the observed trunk's history.
fn unproven_integration_status(
    previous_trunk: &GitObjectId,
    integration_reachability: &TargetIntegrationReachability,
) -> IntegrationEvidenceStatus {
    match integration_reachability.for_ancestor(previous_trunk) {
        Reachability::Ancestor => IntegrationEvidenceStatus::NotIntegrated,
        Reachability::NotAncestor => IntegrationEvidenceStatus::TrunkRewritten,
        Reachability::ObjectUnknown => IntegrationEvidenceStatus::ObjectUnknown,
    }
}

fn append_evidence_and_retention(
    reservation: &Reservation,
    repository_evidence_observation: &RepositoryEvidenceObservation,
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    changes: &mut ReconciliationChanges,
) -> Result<(), ReservationReplayError> {
    let (retained_commit, evidence, retention) = match &repository_evidence_observation.evidence {
        RepositoryReservationEvidence::Active
        | RepositoryReservationEvidence::ReleasedWithoutCheckpoint { .. } => return Ok(()),
        RepositoryReservationEvidence::Outstanding {
            protected_tip,
            integration_status,
        } => (
            protected_tip.as_ref(),
            integration_status,
            RetentionDecision::Repair,
        ),
        RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint {
            integration,
            integration_status,
        } => (
            integration.target.as_ref(),
            integration_status,
            released_retention_decision(reservation.id(), reservations, ordering_graph)?,
        ),
        RepositoryReservationEvidence::Released {
            protected_tip,
            integration_status,
            disposition,
        } => {
            let retention =
                released_retention_decision(reservation.id(), reservations, ordering_graph)?;
            let retained_commit = match disposition.revalidation_subject() {
                ReleaseRevalidationSubject::RewrittenIntegration(witness) => witness.as_ref(),
                ReleaseRevalidationSubject::ProtectedTip | ReleaseRevalidationSubject::None => {
                    protected_tip.as_ref()
                },
            };
            (retained_commit, integration_status, retention)
        },
    };
    match retention {
        RetentionDecision::Repair => {
            changes
                .retention_repairs
                .push(git::ReservationRetentionRefRepair::new(
                    reservation.id(),
                    retained_commit.clone(),
                ));
        },
        RetentionDecision::Delete => changes.retention_deletions.push(reservation.id()),
    }
    append_revalidated_evidence(
        reservation,
        repository_evidence_observation,
        evidence,
        changes,
    )
}

/// Retain released evidence only while an unfinished dependent needs it.
fn released_retention_decision(
    reservation_id: ReservationId,
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
) -> Result<RetentionDecision, ReservationReplayError> {
    Ok(
        if ordering_graph.has_nonterminal_dependent(reservation_id, reservations)? {
            RetentionDecision::Repair
        } else {
            RetentionDecision::Delete
        },
    )
}

/// Record a changed integration result and the scoped comparison that established it.
fn append_revalidated_evidence(
    reservation: &Reservation,
    repository_evidence_observation: &RepositoryEvidenceObservation,
    evidence: &IntegrationEvidenceStatus,
    changes: &mut ReconciliationChanges,
) -> Result<(), ReservationReplayError> {
    let evidence_revalidation = match repository_evidence_observation.revalidation {
        EvidenceRevalidationObservation::Apply => EvidenceRevalidation::Required(evidence),
        EvidenceRevalidationObservation::PreserveMaterialized => {
            EvidenceRevalidation::PreserveMaterialized
        },
        EvidenceRevalidationObservation::NotApplicable => EvidenceRevalidation::NotApplicable,
    };
    let EvidenceRevalidation::Required(evidence) = evidence_revalidation else {
        return Ok(());
    };
    let materialized = match reservation.evidence_state()? {
        ReservationEvidenceState::Outstanding {
            integration_status, ..
        }
        | ReservationEvidenceState::Released {
            integration_status, ..
        }
        | ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
            integration_status,
            ..
        } => integration_status,
        ReservationEvidenceState::Active { .. }
        | ReservationEvidenceState::ReleasedWithoutCheckpoint { .. } => return Ok(()),
    };
    if proving_trunk(&materialized).is_none() && proving_trunk(evidence).is_none() {
        changes.confirmed_lost_evidence.push(reservation.id());
    }
    if materialized != *evidence {
        changes.evidence.push(ReconciledEvidence {
            reservation_id: reservation.id(),
            status:         evidence.clone(),
        });
    }
    append_scoped_patch_journal_update(
        reservation,
        &repository_evidence_observation.scoped_patch_comparison,
        &mut changes.operations,
    );
    Ok(())
}

/// Whether actual-trunk evidence permits ending this outstanding reservation.
#[derive(Debug, Eq, PartialEq)]
enum SettlementSelection {
    /// The lifecycle, target, or remaining branch work prevents settlement.
    Unchanged,
    /// The complete protected work reached the actual trunk under this disposition.
    Release(ReleaseDisposition),
}

/// Select from state so a previously appended proof can finish settlement after a restart.
fn settlement_selection(
    reservation: &Reservation,
    evidence: &IntegrationEvidenceStatus,
    actual_trunk: &JudgedTargetTip,
    merge_extent: &MergeExtent,
    observed_target_path_case: Option<PathCase>,
) -> SettlementSelection {
    let ReservationLifecycle::Outstanding { protected_tip, .. } = reservation.lifecycle() else {
        return SettlementSelection::Unchanged;
    };
    let (
        ReservationIntegrationJudgment::Integrated {
            trunk_oid,
            proof,
            witness,
        },
        JudgedTargetTip::Resolved(actual),
    ) = (
        reservation::judge_checkpoint_integration(
            evidence,
            merge_extent,
            protected_tip,
            reservation.scopes(),
            observed_target_path_case,
        ),
        actual_trunk,
    )
    else {
        return SettlementSelection::Unchanged;
    };
    if &trunk_oid != actual {
        return SettlementSelection::Unchanged;
    }
    SettlementSelection::Release(integrated_disposition(proof, &witness, &trunk_oid))
}

fn integrated_disposition(
    proof: IntegrationProof,
    witness: &IntegrationWitness,
    trunk_oid: &GitObjectId,
) -> ReleaseDisposition {
    match proof {
        IntegrationProof::ProtectedTipAncestor => ReleaseDisposition::Integrated,
        IntegrationProof::ScopedPatchEquivalent | IntegrationProof::RewrittenWitnessAncestor => {
            ReleaseDisposition::RewrittenIntegration(witness.resolve(trunk_oid))
        },
    }
}

fn record_settlement(
    plan: &mut ReconciliationPlan,
    reservation_id: ReservationId,
    disposition: ReleaseDisposition,
) {
    plan.operations.push(JournalOperation::Release {
        reservation_id,
        release: JournalRelease::reconciled(disposition.clone()),
    });
    plan.action.settlements.push(ReconciledSettlement {
        reservation_id,
        disposition,
    });
}

/// Finish ordinary actual-trunk settlement after fresh merge extents and evidence are planned.
fn append_settlement_operations(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    reconciliation: &mut ReconciliationPlan,
    path_case: Option<PathCase>,
    settlement_extents: &HashMap<ReservationId, MergeExtent>,
) -> Result<(), ReservationReplayError> {
    for reservation in reservations.iter() {
        let ReservationEvidenceState::Outstanding {
            integration_status, ..
        } = reservation.evidence_state()?
        else {
            continue;
        };
        let evidence = planned_integration_status(
            reservation.id(),
            &integration_status,
            &reconciliation.action.evidence,
        );
        let extent = settlement_extents
            .get(&reservation.id())
            .or_else(|| planned_merge_extent(reservation.id(), &reconciliation.operations))
            .unwrap_or_else(|| reservation.merge_extent());
        let SettlementSelection::Release(disposition) = settlement_selection(
            reservation,
            evidence,
            reconciliation
                .action
                .repository_snapshot
                .target_for(reservation.id()),
            extent,
            observed_target_path_case(
                &reconciliation.action.repository_snapshot,
                reservation.id(),
                path_case,
            ),
        ) else {
            continue;
        };
        let status = evidence.clone();
        if reconciliation.action.waits_for_cover(reservation.id()) {
            continue;
        }
        if matches!(
            reconciliation.action.confirm_merge(reservation.id()),
            MergeConfirmation::Withheld
        ) || matches!(
            reconciliation
                .action
                .unrecorded_commits
                .plan_end(reservation.id()),
            PlannedEnd::Withheld
        ) {
            continue;
        }
        reconciliation.operations.retain(|operation| !matches!(operation,
            JournalOperation::EvidenceRevalidated { reservation_id, .. } if *reservation_id == reservation.id()
        ));
        reconciliation
            .operations
            .push(JournalOperation::EvidenceRevalidated {
                reservation_id: reservation.id(),
                status,
                edit_blocking_status: EditBlockingStatus::Clear,
            });
        record_settlement(reconciliation, reservation.id(), disposition);
    }
    rebuild_settlement_retention(reservations, ordering_graph, reconciliation)
}

/// The evidence this plan records for an outstanding reservation, or its materialized status.
fn planned_integration_status<'status>(
    reservation_id: ReservationId,
    materialized: &'status IntegrationEvidenceStatus,
    planned: &'status [ReconciledEvidence],
) -> &'status IntegrationEvidenceStatus {
    planned
        .iter()
        .find(|evidence| evidence.reservation_id == reservation_id)
        .map_or(materialized, |evidence| &evidence.status)
}

/// An active run this pass ended because trunk already contains all of its work.
struct MergedRunEnding {
    reservation_id:     ReservationId,
    protected_tip:      ProtectedReservationTip,
    integration_status: IntegrationEvidenceStatus,
    disposition:        ReleaseDisposition,
}

/// Check that the holder committed a change to the plan after the hold began.
fn plan_shrink_has_committed_work(
    reservation: &Reservation,
    key: &MergeExtentKey,
    repository: &git::RepositorySnapshot,
    git_cost: &mut MergeExtentGitCost,
) -> bool {
    let [scope] = reservation.scopes().as_slice() else {
        return false;
    };
    let Ok((paths, path_queries)) = repository.unmerged_branch_paths(
        repository.repository_root(),
        reservation.phase_start_head().as_ref(),
        &key.head,
        MergePurpose::HolderFiles,
    ) else {
        return false;
    };
    git_cost.path_queries += path_queries;
    paths.contains(&scope.path)
}

/// Find the commit and proof that permit the reservation to end.
fn merged_run_integration(
    reservation: &Reservation,
    key: &MergeExtentKey,
    head: &GitObjectId,
    repository: &git::RepositorySnapshot,
    git_cost: &mut MergeExtentGitCost,
) -> Option<(ProtectedReservationTip, IntegrationEvidenceStatus)> {
    let protected_tip = ProtectedReservationTip::from(head.clone());
    let repository_root = repository.repository_root();
    // A plan hold reserves one plan file for a worktree without an active phase. It thus ends when
    // the target has that file. Its other files need their own claims, and a file without a claim
    // has no protection. The end of the hold changes no branch, and it keeps a ref to each commit
    // without a proof on the target.
    if reservation.is_plan_shrink() {
        if !plan_shrink_has_committed_work(reservation, key, repository, git_cost) {
            return None;
        }
        git_cost.path_queries += 1;
        let status = reservation::integration_status(
            repository_root,
            reservation.phase_start_head(),
            reservation.scopes(),
            &protected_tip,
            &key.trunk,
            PriorIntegrationStatus::Unproven,
        )
        .ok()?;
        return Some((protected_tip, status));
    }
    if *head != key.trunk {
        git_cost.path_queries += 1;
        if !matches!(
            git::reachability(repository_root, head, &key.trunk),
            Ok(Reachability::Ancestor)
        ) {
            return None;
        }
    }
    Some((
        protected_tip,
        IntegrationEvidenceStatus::Integrated {
            trunk_oid: key.trunk.clone(),
            proof:     IntegrationProof::ProtectedTipAncestor,
            witness:   IntegrationWitness::EvaluatedTrunk,
        },
    ))
}

/// Select a tip only when the target resolves and the holder has a complete observation.
fn merged_run_head<'head>(
    reservation: &Reservation,
    reservations: &RetainedReservationSet,
    extent: &'head MergeExtent,
    context: &ReconciliationEvidenceContext<'_>,
    snapshot: &RepositorySnapshot,
) -> Option<(&'head MergeExtentKey, GitObjectId)> {
    if matches!(
        snapshot.target_for(reservation.id()),
        JudgedTargetTip::ObjectUnknown
    ) {
        return None;
    }
    let checkpoint_requested = matches!(
        context.merged_run_endings,
        MergedRunEndings::CheckpointRequested { reservation_id, worktree_id }
            if reservation_id == reservation.id() && worktree_id == reservation.actor().worktree
    );
    let key = match extent {
        MergeExtent::Empty { key } => key,
        MergeExtent::Protected { key, .. }
            if checkpoint_requested
                && key.left_branch.is_none()
                && key.working_tree.tracked_paths.is_empty()
                && key.working_tree.untracked_paths.is_empty() =>
        {
            key
        },
        _ => return None,
    };
    // Shared worktrees require an explicit checkpoint request for each phase.
    if !reservation.is_plan_shrink()
        && matches!(
            key.reservation_group,
            HolderMergeExtentCoverage::ReservationShares { .. }
        )
        && !checkpoint_requested
    {
        return None;
    }
    let head = if checkpoint_requested && !reservation.is_plan_shrink() {
        let CoordinationEvents::Loaded(coordination_events) = context.loaded_coordination_events
        else {
            reservations.require_complete_history();
            return None;
        };
        reservation::phase_boundary::first_checkpoint(
            context.repository,
            reservations,
            reservation,
            &key.head,
            &key.trunk,
            snapshot.repository_trunk_target(),
            coordination_events,
        )
        .ok()?
        .tip
    } else {
        key.head.clone()
    };
    if head == key.head {
        return matches!(extent, MergeExtent::Empty { .. }).then_some((key, head));
    }
    // A partial landing needs proof at the reservation's recorded target.
    matches!(
        snapshot.targets().get(snapshot.recorded_target(reservation.id())),
        Some(TargetObservation::Resolved(target)) if *target == key.trunk
    )
    .then_some((key, head))
}

/// Whether an active run made work that a merge could contain.
fn run_did_work(reservation: &Reservation, key: &MergeExtentKey) -> bool {
    // Enrollment requires a nonempty observed footprint. Its immutable source preserves
    // that evidence even if a preceding drift or gate already recorded an empty extent.
    matches!(
        reservation.source(),
        ClaimSource::Enrolled | ClaimSource::Cover { .. }
    ) || reservation.merge_extent().observed_unmerged_work()
        || key.head != *reservation.phase_start_head().as_ref()
}

/// Checkpoint and release eligible merged runs in one journal append.
fn append_merged_run_endings(
    reservations: &RetainedReservationSet,
    reconciliation: &mut ReconciliationPlan,
    context: &ReconciliationEvidenceContext<'_>,
) -> Vec<MergedRunEnding> {
    let mut merged_runs = Vec::new();
    for reservation in reservations.iter() {
        if !matches!(reservation.lifecycle(), ReservationLifecycle::Active) {
            continue;
        }
        let extent = planned_merge_extent(reservation.id(), &reconciliation.operations)
            .unwrap_or_else(|| reservation.merge_extent());
        let Some((key, head)) = merged_run_head(
            reservation,
            reservations,
            extent,
            context,
            &reconciliation.action.repository_snapshot,
        ) else {
            continue;
        };
        if !run_did_work(reservation, key) {
            continue;
        }
        let Some((protected_tip, integration_status)) = merged_run_integration(
            reservation,
            key,
            &head,
            context.repository,
            &mut reconciliation.action.merge_extent_git_cost,
        ) else {
            continue;
        };
        let ReservationIntegrationJudgment::Integrated {
            trunk_oid,
            proof,
            witness,
        } = reservation::judge_integration(
            &integration_status,
            &MergeExtent::Empty { key: key.clone() },
        )
        else {
            continue;
        };
        if reconciliation.action.waits_for_cover(reservation.id()) {
            continue;
        }
        if matches!(
            reconciliation.action.confirm_merge(reservation.id()),
            MergeConfirmation::Withheld
        ) {
            continue;
        }
        let disposition = integrated_disposition(proof, &witness, &trunk_oid);
        let trunk_snapshot = key.trunk.clone();
        reconciliation
            .operations
            .push(JournalOperation::Checkpoint {
                reservation_id: reservation.id(),
                protected_tip: protected_tip.clone(),
                trunk_snapshot,
                accepted_files: Vec::new(),
            });
        reconciliation
            .operations
            .push(JournalOperation::EvidenceRevalidated {
                reservation_id:       reservation.id(),
                status:               integration_status.clone(),
                edit_blocking_status: EditBlockingStatus::Clear,
            });
        reconciliation.operations.push(JournalOperation::Release {
            reservation_id: reservation.id(),
            release:        JournalRelease::reconciled(disposition.clone()),
        });
        reconciliation
            .action
            .settlements
            .push(ReconciledSettlement {
                reservation_id: reservation.id(),
                disposition:    disposition.clone(),
            });
        merged_runs.push(MergedRunEnding {
            reservation_id: reservation.id(),
            protected_tip,
            integration_status,
            disposition,
        });
    }
    merged_runs
}

/// End an `Active` run whose worktree git no longer registers and whose last completed observation
/// proved its branch had nothing left to integrate.
///
/// That observation can be older than the last commit, so [`orphan_branch_work`] reads the claim
/// branch again. Unmerged work on it becomes the retained protection of the reservation.
///
/// `Reservation::is_terminal` cannot reach such a reservation: it requires `!is_active()`, and
/// `ReservationLifecycle` leaves `Active` only at a checkpoint or a disposition, so an orphaned
/// `Active` holder has no transition available and its row stays on the board permanently. The
/// retirement is journaled rather than filtered during replay because its evidence does not exist
/// at replay time -- liveness, the trunk the key was taken against, and the working-tree
/// fingerprint all come from the repository observation this plan is built on.
///
/// Every condition is required and doubt retains, because the two errors are not symmetric: a
/// retained dead row costs a reader one puzzled look, while retiring a live holder stops
/// protecting that holder's work in every session at once. So `WorktreeLiveness::Orphaned` is the
/// only liveness accepted -- a locked registration reads `Unavailable`, a prunable one
/// `OrphanCandidate`, an unestablished identity `Unknown`, and each of those keeps the
/// reservation, since a worktree that cannot be read now is not a worktree that is gone. An
/// `Outstanding` orphan is kept as well: it checkpointed a commit, and
/// `alert::for_orphaned_outstanding` reports it with a recoverability verdict, so retiring it here
/// would end the reservation that alert exists to recover.
fn append_orphan_retirements(
    context: &ReconciliationEvidenceContext<'_>,
    reservations: &RetainedReservationSet,
    reconciliation: &mut ReconciliationPlan,
    uncovered: &mut UncoveredTargetChanges<'_>,
) {
    let repository = context.repository;
    let mut retired = Vec::new();
    let mut retained = Vec::new();
    for reservation in reservations.iter() {
        if !matches!(reservation.lifecycle(), ReservationLifecycle::Active) {
            continue;
        }
        let action = &mut reconciliation.action;
        let snapshot = &action.repository_snapshot;
        let Ok(holder) = snapshot.reservation(reservation.id()) else {
            continue;
        };
        if holder.worktree_liveness != WorktreeLiveness::Orphaned {
            continue;
        }
        // Keep an integration that an earlier step recorded.
        if has_planned_release(reservation.id(), &reconciliation.operations) {
            continue;
        }
        // The planned unavailable extent retains the last proof for the orphan.
        let extent = planned_merge_extent(reservation.id(), &reconciliation.operations)
            .unwrap_or_else(|| reservation.merge_extent());
        let Some(key) = orphan_retirement_key(extent) else {
            continue;
        };
        let tip = snapshot.target_for(reservation.id());
        let JudgedTargetTip::Resolved(target) = tip else {
            continue;
        };
        let work = orphan_branch_work(
            repository,
            reservation,
            target,
            key,
            &mut action.merge_extent_git_cost,
        );
        match work {
            OrphanBranchWork::NoCommit | OrphanBranchWork::Landed => {
                let keep_open = match context.stale_scope_releases {
                    StaleScopeReleases::Defer => {
                        let branch = snapshot.recorded_target(reservation.id());
                        tip != snapshot.repository_trunk()
                            && action.covers.decision(branch).check().is_err()
                    },
                    StaleScopeReleases::Observe => uncovered.keeps_open(
                        &mut action.covers,
                        &action.object_reader,
                        snapshot,
                        target,
                        reservation,
                    ),
                };
                if keep_open {
                    continue;
                }
                let unchanged = matches!(work, OrphanBranchWork::NoCommit)
                    && !run_did_work(reservation, key)
                    && target_holds_claimed_work(repository, reservation);
                if unchanged
                    || matches!(
                        action.confirm_merge(reservation.id()),
                        MergeConfirmation::Confirmed
                    )
                {
                    retired.push(reservation.id());
                }
            },
            OrphanBranchWork::Unmerged(merge_extent) => {
                retained.push(JournalOperation::HolderMergeExtentObserved {
                    extent:       merge_extent
                        .unavailable(MergeExtent::holder_unavailable(reservation.worktree_root())),
                    reservations: ObservedReservation {
                        reservation_id: reservation.id(),
                        run_status:     reservation.run_status(),
                    }
                    .into(),
                });
            },
            OrphanBranchWork::Unknown => {},
        }
    }
    reconciliation.operations.extend(retained);
    for reservation_id in retired {
        let disposition = ReleaseDisposition::RetiredOrphan(OrphanRetirementReason::derived());
        record_settlement(reconciliation, reservation_id, disposition);
    }
}

fn orphan_retirement_key(extent: &MergeExtent) -> Option<&MergeExtentKey> {
    extent
        .proved_empty_key()
        .filter(|key| key.proves_nothing_outstanding())
}

/// The work that the claim branch of an orphan holds after its last observation.
enum OrphanBranchWork {
    /// The branch, or the recorded head of an orphan without one, is still at the phase start.
    NoCommit,
    /// The target has all the work of the branch.
    Landed,
    /// The branch has these paths and the target does not.
    Unmerged(Box<MergeExtent>),
    /// Git gave no answer, so the next pass asks again.
    Unknown,
}

/// Compare the claim branch with the target, as for a holder that still has its worktree.
/// Without a branch, the last recorded head is the only witness of the work.
///
/// A holder that changed to another branch leaves that work on a branch that no record names.
fn orphan_branch_work(
    repository: &git::RepositorySnapshot,
    reservation: &Reservation,
    target: &GitObjectId,
    proved_empty: &MergeExtentKey,
    git_cost: &mut MergeExtentGitCost,
) -> OrphanBranchWork {
    let root = repository.repository_root();
    let tip = match reservation.claim_branch_tip(root) {
        Ok(Some(tip)) => tip,
        Ok(None) => proved_empty.head.clone(),
        Err(_) => return OrphanBranchWork::Unknown,
    };
    let Ok((paths, path_queries)) = repository.unmerged_orphan_paths(target, &tip) else {
        return OrphanBranchWork::Unknown;
    };
    git_cost.path_queries += path_queries;
    let scopes = paths.into_iter().map(ReservationScope::file).collect();
    let at_phase_start = tip == *reservation.phase_start_head().as_ref();
    let key = MergeExtentKey {
        trunk: target.clone(),
        head: tip,
        ..proved_empty.clone()
    };
    match MergeExtent::derived(key, scopes) {
        merge_extent @ MergeExtent::Protected { .. } => {
            OrphanBranchWork::Unmerged(Box::new(merge_extent))
        },
        _ if at_phase_start => OrphanBranchWork::NoCommit,
        _ => OrphanBranchWork::Landed,
    }
}

/// A pass compares each uncovered tip with the trunk once, including failed reads.
struct UncoveredTargetChanges<'root> {
    merges:    EnrollmentMerges<'root>,
    path_case: Result<PathCase, PathCaseError>,
    paths:     UncoveredPaths,
}

/// Keep successful and failed comparisons for requests after the pass.
#[derive(Default)]
pub(crate) struct UncoveredPaths(HashMap<GitObjectId, Result<Vec<ReservationScopePath>, String>>);

impl UncoveredPaths {
    pub(crate) fn compare<E: ToString>(
        &mut self,
        target: &GitObjectId,
        read: impl FnOnce() -> Result<Vec<ReservationScopePath>, E>,
    ) -> Result<&[ReservationScopePath], &str> {
        self.0
            .entry(target.clone())
            .or_insert_with(|| read().map_err(|error| error.to_string()))
            .as_deref()
            .map_err(String::as_str)
    }
}

impl UncoveredTargetChanges<'_> {
    /// The cover protects the files. An outstanding reservation with an empty extent does not.
    fn keeps_open(
        &mut self,
        covers: &mut TargetCovers,
        objects: &OperationObjectReader,
        snapshot: &RepositorySnapshot,
        target: &GitObjectId,
        reservation: &Reservation,
    ) -> bool {
        let branch = snapshot.recorded_target(reservation.id());
        let Some(cover) = covers.branches.get_mut(branch) else {
            return false;
        };
        if cover.state.check().is_ok() {
            return false;
        }
        let mut failed = |cause| {
            cover.waiting.retain(|id| *id != reservation.id());
            alert::add_uncovered(&mut cover.comparisons, branch, reservation.id(), cause);
            true
        };
        let JudgedTargetTip::Resolved(trunk) = snapshot.repository_trunk() else {
            let name = snapshot.repository_trunk_target();
            let detail = match snapshot.targets().get(name) {
                Some(TargetObservation::NotRead(error)) => {
                    format!(
                        "{} ({error}). The repository owner must correct the read error.",
                        name.short_name()
                    )
                },
                Some(TargetObservation::ExtentOnly(_)) => {
                    format!(
                        "{}. {}",
                        name.short_name(),
                        missing_upstream_step(objects, name)
                    )
                },
                _ => format!(
                    "{}. The repository owner must restore the trunk.",
                    name.short_name()
                ),
            };
            return failed(CoverCause::TrunkUnread(detail));
        };
        let path_case = match &self.path_case {
            Ok(policy) => *policy,
            Err(error) => return failed(CoverCause::Comparison(error.to_string())),
        };
        let paths = match self
            .paths
            .compare(target, || self.merges.paths(trunk, target))
        {
            Ok(paths) => paths,
            Err(error) => {
                return failed(CoverCause::Comparison(error.to_string()));
            },
        };
        let scopes = reservation.landing_scopes();
        let changed = paths
            .iter()
            .any(|path| scopes.contains_file_path(path.as_str().as_bytes(), path_case));
        if changed {
            cover.record_wait(reservation.id());
        }
        changed
    }
}

fn stale_release_candidate(
    reservation: &Reservation,
    now: &RecordedAt,
    plan: &ReconciliationPlan,
) -> bool {
    reservation.is_unreleased()
        && matches!(
            reservation.freshness(now),
            ReservationFreshness::Stale { .. }
        )
        && !has_planned_release(reservation.id(), &plan.operations)
        && !plan.action.target_upstreams.withholds(reservation.id())
}

/// Name the ref that supplied the resolved target commit. The trunk replaces a missing branch.
fn stale_proof_ref(
    snapshot: &RepositorySnapshot,
    objects: &OperationObjectReader,
    recorded: &IntegrationTarget,
) -> FullRefName {
    let branch = match snapshot.targets().get(recorded) {
        Some(TargetObservation::Resolved(_)) => recorded,
        _ => snapshot.repository_trunk_target(),
    };
    match objects.observed_upstream(branch.reference()) {
        Some(IntegrationProofRef::Upstream(reference)) => reference,
        _ => branch.reference().clone(),
    }
}

/// Keep the last reservation for committed changes or an undecided comparison.
/// One open ordinary sibling protects all files. A plan hold protects only its own files.
fn needs_last_reservation(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    extent: &MergeExtent,
    id: ReservationId,
    operations: &[JournalOperation],
    target: FullRefName,
    notices: &mut Vec<StaleUnlandedReservation>,
) -> bool {
    let MergeExtent::Protected { key, scopes } = extent else {
        return false;
    };
    let mut plans = Vec::new();
    if let HolderMergeExtentCoverage::ReservationShares { reservation_ids } = &key.reservation_group
    {
        for &other in reservation_ids {
            if other == id || has_planned_release(other, operations) {
                continue;
            }
            let Some(sibling) = reservations.iter().find(|item| item.id() == other) else {
                continue;
            };
            if !sibling.is_unreleased() {
                continue;
            }
            if !sibling.is_plan_shrink() {
                return false;
            }
            plans.extend(sibling.scopes().as_slice().iter());
        }
    }
    let covered = crate::scope::ScopeContainmentIndex::new(plans.into_iter());
    let dirty = key.working_tree.modified_paths();
    let mut requested = Vec::new();
    let keep = |protection| {
        notices.push(StaleUnlandedReservation {
            reservation_id: id,
            protection,
            target,
        });
        true
    };
    for scope in scopes.as_slice() {
        if covered.contains(scope) {
            continue;
        }
        if !dirty.contains(&scope.path) {
            return keep(StaleProtection::Committed(scope.path.clone()));
        }
        requested.push(&scope.path);
    }
    match repository.dirty_files_to_protect(&key.trunk, &key.head, &requested) {
        Ok(paths) => paths
            .into_iter()
            .next()
            .is_some_and(|path| keep(StaleProtection::Committed(path))),
        Err(_) => keep(StaleProtection::Undecided),
    }
}

/// Release stale declarations only after a complete observation of the holder.
/// A saved checkpoint also needs proof that its work reached the target.
fn append_stale_unchanged_releases(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    observed_by_holder: &HashMap<(WorktreeId, IntegrationTarget), MergeExtent>,
    plan: &mut ReconciliationPlan,
    uncovered: &mut UncoveredTargetChanges<'_>,
) -> Result<(), ReservationReplayError> {
    let Ok(path_case) = uncovered.path_case else {
        return Ok(());
    };
    let now = RecordedAt::now();
    let mut checks = StaleScopeChecks {
        repository,
        path_case,
        comparisons: RECORD_WORK.comparisons(),
        observations: HashMap::new(),
    };
    for reservation in reservations.iter() {
        if !stale_release_candidate(reservation, &now, plan) {
            continue;
        }
        let id = reservation.id();
        let snapshot = &plan.action.repository_snapshot;
        let Ok(holder) = snapshot.reservation(id) else {
            continue;
        };
        let branch = snapshot.recorded_target(id);
        let observed_holder = (reservation.actor().worktree, branch.clone());
        let Some(extent) = observed_by_holder.get(&observed_holder) else {
            continue;
        };
        if holder.worktree_liveness != WorktreeLiveness::Live {
            continue;
        }
        let (WorktreeHead::Resolved(head), JudgedTargetTip::Resolved(target)) =
            (&holder.worktree_head, snapshot.target_for(id))
        else {
            continue;
        };
        let root = current_worktree_root(reservation, &plan.operations).as_ref();
        let share = LazyCell::new(|| stale_reservation_share(reservation, &plan.operations));
        let Ok(ScopeChangeEvidence::Unchanged(evidence)) =
            checks.target_changes(reservation, || *share, root, target, head)
        else {
            continue;
        };
        let share = *share;
        if share.protects_any(reservation.scopes()) {
            continue;
        }
        let objects = &plan.action.object_reader;
        let proof = stale_proof_ref(snapshot, objects, branch);
        if let Some(unlanded) =
            StaleUnlandedReservation::find(repository, reservation, target, &proof)
        {
            plan.action.stale_unlanded.push(unlanded);
            continue;
        }
        // Report the protected commit before checking the branch that the holder left.
        let key = share.last_observed_key();
        if key.is_some_and(|key| key.left_branch.is_some()) {
            continue;
        }
        let covers = &mut plan.action.covers;
        if uncovered.keeps_open(covers, objects, snapshot, target, reservation) {
            continue;
        }
        if (checks.committed_in_scopes(reservation, root, head)
            || !target_holds_claimed_work(repository, reservation))
            && matches!(plan.action.confirm_merge(id), MergeConfirmation::Withheld)
        {
            continue;
        }
        let work = if reservation.is_plan_shrink() {
            share
        } else {
            extent
        };
        if needs_last_reservation(
            repository,
            reservations,
            work,
            id,
            &plan.operations,
            proof,
            &mut plan.action.stale_unlanded,
        ) || matches!(
            plan.action.unrecorded_commits.plan_end(id),
            PlannedEnd::Withheld
        ) {
            continue;
        }
        record_settlement(plan, id, ReleaseDisposition::UnchangedScopes(evidence));
    }
    rebuild_settlement_retention(reservations, ordering_graph, plan)
        .inspect(|()| checks.comparisons.finish())
}

/// Whether the target already held the commits of the holder when it made the claim.
///
/// Work from before the claim is not after the phase start, so only this check finds it. A
/// checkpoint replaces the target commit of the claim, so it counts as work.
fn target_holds_claimed_work(
    repository: &git::RepositorySnapshot,
    reservation: &Reservation,
) -> bool {
    let IntegrationTrunkSnapshot::AtClaim(TrunkObservationAtClaim::Resolved(target)) =
        reservation.comparison_snapshot()
    else {
        return false;
    };
    let phase_start = reservation.phase_start_head().as_ref();
    phase_start == target
        || matches!(
            git::reachability(repository.repository_root(), phase_start, target),
            Ok(Reachability::Ancestor)
        )
}

fn stale_reservation_share<'a>(
    reservation: &'a Reservation,
    operations: &'a [JournalOperation],
) -> &'a MergeExtent {
    planned_merge_extent(reservation.id(), operations).unwrap_or_else(|| reservation.merge_extent())
}

/// Check containment without a second `ScopeContainmentIndex`.
///
/// Only a tree contains other paths, so each other match is an equal scope.
pub(super) fn measured_protection(share: &MergeExtent, scopes: &ReservationScopeSet) -> bool {
    let ReservationProtection::Protected(protected) = share.protection() else {
        return false;
    };
    let scopes = scopes.as_slice();
    let mut trees = scopes.iter().filter(|scope| scope.kind == ScopeKind::Tree);
    trees.any(|tree| {
        // Reject a missing prefix before `ReservationScope::contains` compares path components.
        protected.as_slice().iter().any(|candidate| {
            candidate.path.as_str().starts_with(tree.path.as_str())
                && tree.contains(candidate, PathCase::Sensitive)
        })
    }) || protected
        .as_slice()
        .iter()
        .any(|candidate| scopes.contains(candidate))
}

type TargetChanges = (Result<HolderScopeChanges, String>, TargetUse);

struct StaleScopeChecks<'a> {
    repository:   &'a git::RepositorySnapshot,
    path_case:    PathCase,
    comparisons:  ComparisonPass<'a>,
    observations: HashMap<(PathBuf, GitObjectId, GitObjectId), TargetChanges>,
}

impl StaleScopeChecks<'_> {
    fn target_changes<'share>(
        &mut self,
        reservation: &Reservation,
        share: impl FnOnce() -> &'share MergeExtent,
        root: &Path,
        target: &GitObjectId,
        head: &GitObjectId,
    ) -> Result<ScopeChangeEvidence, &str> {
        let (observation, usage) = self
            .observations
            .entry((root.to_path_buf(), target.clone(), head.clone()))
            .or_insert_with(|| {
                self.comparisons
                    .target(|| HolderScopeChanges::observe(self.repository, root, target, head))
            });
        self.comparisons
            .candidate(usage, || measured_protection(share(), reservation.scopes()));
        observation
            .as_ref()
            .map(|changes| changes.for_scopes(reservation.scopes(), self.path_case))
            .map_err(String::as_str)
    }

    /// An unreadable history counts as a change since the phase start.
    fn committed_in_scopes(
        &self,
        reservation: &Reservation,
        root: &Path,
        head: &GitObjectId,
    ) -> bool {
        let phase_start = reservation.phase_start_head().as_ref();
        phase_start != head
            && !HolderScopeChanges::observe(self.repository, root, phase_start, head).is_ok_and(
                |changes| {
                    matches!(
                        changes.for_scopes(reservation.scopes(), self.path_case),
                        ScopeChangeEvidence::Unchanged(_)
                    )
                },
            )
    }
}

/// The merge extent this plan already records for a reservation, if it observes one.
pub(super) fn planned_merge_extent(
    reservation_id: ReservationId,
    operations: &[JournalOperation],
) -> Option<&MergeExtent> {
    operations
        .iter()
        .rev()
        .find_map(|operation| operation.observed_merge_extent(reservation_id))
}

/// The disposition this plan already records for a reservation, if it ends one.
fn has_planned_release(reservation_id: ReservationId, operations: &[JournalOperation]) -> bool {
    operations.iter().any(|operation| {
        matches!(operation,
        JournalOperation::Release { reservation_id: released, .. } if *released == reservation_id)
    })
}

/// Choose one final ref action per reservation after this pass selects its settlements.
fn rebuild_settlement_retention(
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    reconciliation: &mut ReconciliationPlan,
) -> Result<(), ReservationReplayError> {
    let settled = reconciliation
        .action
        .settlements
        .iter()
        .map(|settlement| (settlement.reservation_id, settlement.disposition.clone()))
        .collect::<HashMap<_, _>>();
    // Rebuild the ref actions so no transaction updates and deletes the same ref. These
    // actions still run only after the entire evidence-and-release append succeeds.
    reconciliation.action.retention_repairs.clear();
    reconciliation.action.retention_deletions.clear();
    for reservation in reservations.iter() {
        let (protected_tip, disposition) = match reservation.evidence_state()? {
            ReservationEvidenceState::Outstanding { protected_tip, .. } => {
                (protected_tip, settled.get(&reservation.id()).cloned())
            },
            ReservationEvidenceState::Released {
                protected_tip,
                disposition,
                ..
            } => (protected_tip, Some(disposition)),
            ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
                integration, ..
            } => {
                match released_retention_decision(reservation.id(), reservations, ordering_graph)? {
                    RetentionDecision::Repair => reconciliation.action.retention_repairs.push(
                        ReservationRetentionRefRepair::new(
                            reservation.id(),
                            integration.target.as_ref().clone(),
                        ),
                    ),
                    RetentionDecision::Delete => reconciliation
                        .action
                        .retention_deletions
                        .push(reservation.id()),
                }
                continue;
            },
            ReservationEvidenceState::Active { .. }
            | ReservationEvidenceState::ReleasedWithoutCheckpoint { .. } => continue,
        };
        if disposition.is_some()
            && !ordering_graph.has_nonterminal_dependent(reservation.id(), reservations)?
        {
            reconciliation
                .action
                .retention_deletions
                .push(reservation.id());
        } else {
            let retained_commit = match &disposition {
                Some(ReleaseDisposition::RewrittenIntegration(witness)) => witness.as_ref(),
                _ => protected_tip.as_ref(),
            };
            reconciliation
                .action
                .retention_repairs
                .push(ReservationRetentionRefRepair::new(
                    reservation.id(),
                    retained_commit.clone(),
                ));
        }
    }
    Ok(())
}

/// Construct evidence records only after the transaction has planned its merge extents.
/// Ordinary reconciliation appends settlements after these evidence records.
fn append_evidence_operations(
    reservations: &RetainedReservationSet,
    reconciliation: &mut ReconciliationPlan,
) -> Result<(), ReservationReplayError> {
    // Scheduling records follow the evidence they accompany, even though both wait
    // for extent derivation. Keep their relative order for durable retry priorities.
    let (scheduling_operations, mut operations): (Vec<_>, Vec<_>) =
        reconciliation.operations.drain(..).partition(|operation| {
            matches!(
                operation,
                JournalOperation::ScopedPatchEquivalenceChecked { .. }
                    | JournalOperation::ScopedPatchComparisonAttempted { .. }
                    | JournalOperation::SuccessorScopedPatchEquivalenceChecked { .. }
                    | JournalOperation::SuccessorScopedPatchComparisonAttempted { .. }
            )
        });
    for evidence in &reconciliation.action.evidence {
        let reservation = reservations.reservation(evidence.reservation_id)?;
        let planned_extent = planned_merge_extent(reservation.id(), &operations);
        let edit_blocking_status = planned_extent.map_or_else(
            || reservation.edit_blocking_status(),
            |extent| {
                reservation
                    .with_merge_extent(extent.clone())
                    .edit_blocking_status()
            },
        );
        operations.push(JournalOperation::EvidenceRevalidated {
            reservation_id: reservation.id(),
            status: evidence.status.clone(),
            edit_blocking_status,
        });
    }
    operations.extend(scheduling_operations);
    reconciliation.operations = operations;
    Ok(())
}

fn append_scoped_patch_journal_update(
    reservation: &Reservation,
    scoped_patch_comparison: &ScopedPatchComparisonJournalUpdate,
    operations: &mut Vec<JournalOperation>,
) {
    match scoped_patch_comparison {
        ScopedPatchComparisonJournalUpdate::Unchanged => {},
        ScopedPatchComparisonJournalUpdate::Attempted { subject, target } => {
            match reservation.scoped_patch_evaluation_priority(target) {
                ScopedPatchEvaluationPriority::NotAttempted => {
                    operations.push(JournalOperation::ScopedPatchComparisonAttempted {
                        reservation_id: reservation.id(),
                        subject:        *subject,
                        target:         target.clone(),
                    });
                },
                ScopedPatchEvaluationPriority::LastAttemptedAt(_) => {},
            }
        },
        ScopedPatchComparisonJournalUpdate::Checked {
            subject,
            target,
            verdict,
            witness,
        } => operations.push(JournalOperation::ScopedPatchEquivalenceChecked {
            reservation_id:    reservation.id(),
            subject:           *subject,
            target:            target.clone(),
            verdict:           *verdict,
            witness:           witness.clone(),
            evaluator_version: ScopedPatchRules::CURRENT.evaluator_version,
            position_rules:    ScopedPatchRules::CURRENT.position_rules,
        }),
    }
}

#[derive(Clone, Copy)]
enum RetentionDecision {
    Repair,
    Delete,
}

enum EvidenceRevalidation<'evidence> {
    Required(&'evidence IntegrationEvidenceStatus),
    PreserveMaterialized,
    NotApplicable,
}

/// Prove which successors already carry each predecessor's work.
///
/// Reachability is classified for every predecessor at once; only the successors reachability
/// leaves undecided reach the scoped-patch budget, which admits one comparison per reconciliation.
fn successor_incorporation_evidence(
    repository_root: &Path,
    reservations: &RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    repository_observation_scope: RepositoryObservationScope,
    reservation_snapshots: &[RepositoryReservationSnapshot],
    evaluation_budget: &mut ReconciliationSuccessorScopedPatchEvaluationBudget,
) -> Result<SuccessorIncorporationObservation, ReservationReplayError> {
    let evidence_subjects = predecessor_successor_evidence_subjects(
        reservations,
        ordering_graph,
        repository_observation_scope,
        reservation_snapshots,
    )?;
    let classification = classify_successor_incorporation(repository_root, evidence_subjects);
    Ok(settle_pending_scoped_patch_comparisons(
        repository_root,
        classification,
        evaluation_budget,
    ))
}

/// Collect every predecessor holding a protected tip whose successors have resolvable heads.
///
/// Predecessors are visited in wire order so the candidates a later pass ranks are built in a
/// stable sequence regardless of how the ordering graph enumerated them.
fn predecessor_successor_evidence_subjects<'reservation>(
    reservations: &'reservation RetainedReservationSet,
    ordering_graph: &OrderingGraph,
    repository_observation_scope: RepositoryObservationScope,
    reservation_snapshots: &[RepositoryReservationSnapshot],
) -> Result<Vec<PredecessorSuccessorEvidenceSubject<'reservation>>, ReservationReplayError> {
    let snapshots_by_reservation = reservation_snapshots
        .iter()
        .map(|snapshot| (snapshot.reservation_id, snapshot))
        .collect::<HashMap<_, _>>();
    let mut successors_by_predecessor = ordering_graph
        .predecessors()
        .map(|predecessor| (predecessor.reservation_id, predecessor.successors.to_vec()))
        .collect::<HashMap<_, _>>();
    if let RepositoryObservationScope::RequestedOrderingEdge { before, after } =
        repository_observation_scope
    {
        let successors = successors_by_predecessor.entry(before).or_default();
        if !successors.contains(&after) {
            successors.push(after);
        }
    }
    let ordered_predecessor_ids =
        WireOrderedReservationIds::sorted(successors_by_predecessor.keys().copied().collect());
    let mut evidence_subjects = Vec::new();
    for &predecessor_id in ordered_predecessor_ids.as_slice() {
        // Every ordered identifier is a key of the map the ordering was built from, so this
        // takes each predecessor's successors once rather than looking one up and reading a
        // miss as a skip condition it can never be.
        let successors = successors_by_predecessor
            .remove(&predecessor_id)
            .unwrap_or_default();
        let Some(predecessor_snapshot) = snapshots_by_reservation.get(&predecessor_id) else {
            continue;
        };
        let PredecessorEvidenceStanding::Measurable {
            incorporation_subject,
            integration_proof,
        } = PredecessorEvidenceStanding::of(&predecessor_snapshot.evidence)
        else {
            continue;
        };
        let successor_heads = resolved_successor_heads(&successors, &snapshots_by_reservation);
        if successor_heads.is_empty() {
            continue;
        }
        evidence_subjects.push(PredecessorSuccessorEvidenceSubject {
            incorporation_subject,
            reservation: reservations.reservation(predecessor_id)?,
            integration_proof,
            successor_heads,
        });
    }
    Ok(evidence_subjects)
}

/// The distinct resolved worktree heads of one predecessor's successors, in the order the
/// successors were supplied.
fn resolved_successor_heads(
    successors: &[ReservationId],
    snapshots_by_reservation: &HashMap<ReservationId, &RepositoryReservationSnapshot>,
) -> Vec<GitObjectId> {
    let mut successor_heads = Vec::new();
    for successor in successors {
        let Some(successor_snapshot) = snapshots_by_reservation.get(successor) else {
            continue;
        };
        let WorktreeHead::Resolved(head) = &successor_snapshot.worktree_head else {
            continue;
        };
        if !successor_heads.contains(head) {
            successor_heads.push(head.clone());
        }
    }
    successor_heads
}

/// Where one predecessor's grouped ancestry answers sit in the single batched query.
///
/// Positions rather than a fixed stride, because a predecessor holding no proof contributes no
/// reached-trunk query and the batch is ragged.
struct SubjectQueryPositions {
    incorporation_subject: usize,
    phase_start:           usize,
    reached_trunk:         Option<usize>,
}

/// Add one ancestor-against-heads question to the batch and report where its answer will land.
fn push_successor_head_query<'commits>(
    queries: &mut Vec<ProtectedTipSuccessorHeads<'commits>>,
    ancestor: &'commits GitObjectId,
    successor_heads: &'commits [GitObjectId],
) -> usize {
    queries.push(ProtectedTipSuccessorHeads::new(ancestor, successor_heads));
    queries.len() - 1
}

/// Decide every successor head reachability can settle, queueing the rest for one scoped
/// comparison apiece.
fn classify_successor_incorporation(
    repository_root: &Path,
    evidence_subjects: Vec<PredecessorSuccessorEvidenceSubject<'_>>,
) -> SuccessorIncorporationClassification {
    let mut subject_successor_heads = Vec::new();
    let mut query_positions = Vec::new();
    for subject in &evidence_subjects {
        let successor_heads = subject.successor_heads.as_slice();
        query_positions.push(SubjectQueryPositions {
            incorporation_subject: push_successor_head_query(
                &mut subject_successor_heads,
                subject.incorporation_subject.commit(),
                successor_heads,
            ),
            phase_start:           push_successor_head_query(
                &mut subject_successor_heads,
                subject.reservation.phase_start_head().as_ref(),
                successor_heads,
            ),
            reached_trunk:         subject.integration_proof.reached_trunk().map(|trunk_oid| {
                push_successor_head_query(&mut subject_successor_heads, trunk_oid, successor_heads)
            }),
        });
    }
    let Ok(subject_successor_classifications) =
        git::descendant_commits(repository_root, &subject_successor_heads)
    else {
        return SuccessorIncorporationClassification {
            by_predecessor:      evidence_subjects
                .into_iter()
                .map(|subject| {
                    (
                        subject.reservation.id(),
                        PredecessorSuccessorIncorporation::QueryFailed,
                    )
                })
                .collect(),
            pending_comparisons: Vec::new(),
        };
    };
    let mut by_predecessor = Vec::new();
    let mut pending_comparisons = Vec::new();
    for (evidence_subject, positions) in evidence_subjects.into_iter().zip(query_positions) {
        let predecessor_id = evidence_subject.reservation.id();
        let incorporation = predecessor_successor_incorporation(
            &evidence_subject,
            PredecessorSuccessorReachability {
                against_incorporation_subject: &subject_successor_classifications
                    [positions.incorporation_subject],
                since_phase_start:             &subject_successor_classifications
                    [positions.phase_start],
                against_reached_trunk:         positions
                    .reached_trunk
                    .map(|position| &subject_successor_classifications[position]),
            },
            by_predecessor.len(),
            &mut pending_comparisons,
        );
        by_predecessor.push((predecessor_id, incorporation));
    }
    SuccessorIncorporationClassification {
        by_predecessor,
        pending_comparisons,
    }
}

/// Classify successor heads against the predecessor's checkpoint or integration witness.
fn predecessor_successor_incorporation(
    evidence_subject: &PredecessorSuccessorEvidenceSubject<'_>,
    reachability: PredecessorSuccessorReachability<'_>,
    predecessor_index: usize,
    pending_comparisons: &mut Vec<SuccessorScopedPatchEvaluationCandidate>,
) -> PredecessorSuccessorIncorporation {
    let ProtectedTipSuccessorHeadClassification::Classified(classified_heads) =
        reachability.against_incorporation_subject
    else {
        return PredecessorSuccessorIncorporation::PredecessorObjectUnknown;
    };
    let candidate_context = PendingScopedPatchCandidateContext {
        evidence_subject,
        predecessor_index,
        subject_revision: evidence_subject
            .reservation
            .integration_proof_subject_revision(),
        target_histories: reachability.phase_start_target_histories(),
    };
    let mut evidence_by_head = HashMap::new();
    for classified_head in classified_heads {
        let (head, evidence) = match classified_head {
            CandidateHeadReachability::Descendant { head, .. } => {
                (head, SuccessorIncorporationEvidence::ProtectedTipAncestor)
            },
            CandidateHeadReachability::ObjectUnknown(head) => {
                (head, SuccessorIncorporationEvidence::SuccessorUnknown)
            },
            CandidateHeadReachability::NotDescendant(head) => (
                head,
                unreached_successor_evidence(
                    &candidate_context,
                    reachability,
                    head,
                    pending_comparisons,
                ),
            ),
        };
        evidence_by_head.insert(head.clone(), evidence);
    }
    PredecessorSuccessorIncorporation::Classified(evidence_by_head)
}

/// Decide a successor head the predecessor's incorporation subject does not reach.
///
/// The predecessor's own proof is asked first: it names the trunk commit the protected work landed
/// as, and a successor whose history contains that commit contains the work. Nothing about the
/// successor's current content can unmake that, so this answer is as final as an ancestry proof and
/// costs no comparison -- the batched query already classified the commit. Reaching only for the
/// protected tip left the branch that merged trunk indistinguishable from the branch that ignored
/// it, because an amending push rewrites the tip away while the commit it landed as stays put, so
/// every pass re-ran a content comparison that could only answer `Different` as the successor
/// developed its own work on those paths -- a hold with no terminal condition.
///
/// Failing that, a retained verdict settles it outright; otherwise it joins the queue competing for
/// the one scoped comparison this reconciliation admits.
fn unreached_successor_evidence(
    candidate_context: &PendingScopedPatchCandidateContext<'_>,
    reachability: PredecessorSuccessorReachability<'_>,
    successor_head: &GitObjectId,
    pending_comparisons: &mut Vec<SuccessorScopedPatchEvaluationCandidate>,
) -> SuccessorIncorporationEvidence {
    if reachability.reached_trunk_is_ancestor(successor_head) {
        return SuccessorIncorporationEvidence::IntegratedTrunkAncestor;
    }
    let evidence_subject = candidate_context.evidence_subject;
    let SuccessorIncorporationSubject::CheckpointTip(protected_tip) =
        &evidence_subject.incorporation_subject
    else {
        return SuccessorIncorporationEvidence::NotIncorporated;
    };
    if evidence_subject.integration_proof.reached_trunk().is_none() {
        return SuccessorIncorporationEvidence::NotIncorporated;
    }
    match evidence_subject
        .reservation
        .retained_successor_scoped_patch_target_verdicts()
        .lookup(candidate_context.subject_revision, successor_head)
    {
        SuccessorScopedPatchTargetVerdictAvailability::Hit(
            SuccessorScopedPatchEquivalenceVerdict::Equivalent,
        ) => SuccessorIncorporationEvidence::ScopedPatchEquivalent,
        SuccessorScopedPatchTargetVerdictAvailability::Hit(
            SuccessorScopedPatchEquivalenceVerdict::Different,
        ) => SuccessorIncorporationEvidence::NotIncorporated,
        SuccessorScopedPatchTargetVerdictAvailability::Miss => {
            pending_comparisons.push(candidate_context.candidate(protected_tip, successor_head));
            SuccessorIncorporationEvidence::NotIncorporated
        },
    }
}

/// Spend the one admitted scoped comparison on the highest-priority pending target and record
/// every verdict it settles.
fn settle_pending_scoped_patch_comparisons(
    repository_root: &Path,
    classification: SuccessorIncorporationClassification,
    evaluation_budget: &mut ReconciliationSuccessorScopedPatchEvaluationBudget,
) -> SuccessorIncorporationObservation {
    let SuccessorIncorporationClassification {
        mut by_predecessor,
        mut pending_comparisons,
    } = classification;
    pending_comparisons.sort_by_key(|candidate| {
        (
            candidate.priority,
            candidate.predecessor_reservation_id.wire_ordering_key(),
            candidate.successor_head.to_string(),
        )
    });
    let mut operations = Vec::new();
    for candidate in pending_comparisons {
        let comparison = evaluation_budget.evaluate(|| {
            git::scoped_patch_equivalence_with_target_history(
                repository_root,
                &candidate.phase_start_head,
                &candidate.scopes,
                &candidate.protected_tip,
                &candidate.successor_head,
                candidate.target_history.as_git_evidence(),
            )
            .unwrap_or(ScopedPatchComparison::Unavailable)
        });
        let SuccessorScopedPatchComparisonObservation::Observed(comparison) = comparison else {
            continue;
        };
        let PredecessorSuccessorIncorporation::Classified(evidence_by_head) =
            &mut by_predecessor[candidate.predecessor_index].1
        else {
            continue;
        };
        record_successor_scoped_patch_verdict(
            candidate,
            comparison,
            evidence_by_head,
            &mut operations,
        );
    }
    SuccessorIncorporationObservation {
        by_predecessor,
        operations,
    }
}

/// Journal one settled scoped comparison and update the head's evidence where it changed.
fn record_successor_scoped_patch_verdict(
    candidate: SuccessorScopedPatchEvaluationCandidate,
    comparison: ScopedPatchComparison,
    evidence_by_head: &mut HashMap<GitObjectId, SuccessorIncorporationEvidence>,
    operations: &mut Vec<JournalOperation>,
) {
    match comparison {
        ScopedPatchComparison::Equivalent => {
            evidence_by_head.insert(
                candidate.successor_head.clone(),
                SuccessorIncorporationEvidence::ScopedPatchEquivalent,
            );
            operations.push(JournalOperation::SuccessorScopedPatchEquivalenceChecked {
                predecessor_reservation_id: candidate.predecessor_reservation_id,
                subject:                    candidate.subject,
                successor_head:             candidate.successor_head,
                verdict:                    SuccessorScopedPatchEquivalenceVerdict::Equivalent,
                evaluator_version:          ScopedPatchRules::CURRENT.evaluator_version,
                position_rules:             ScopedPatchRules::CURRENT.position_rules,
            });
        },
        ScopedPatchComparison::Different => {
            operations.push(JournalOperation::SuccessorScopedPatchEquivalenceChecked {
                predecessor_reservation_id: candidate.predecessor_reservation_id,
                subject:                    candidate.subject,
                successor_head:             candidate.successor_head,
                verdict:                    SuccessorScopedPatchEquivalenceVerdict::Different,
                evaluator_version:          ScopedPatchRules::CURRENT.evaluator_version,
                position_rules:             ScopedPatchRules::CURRENT.position_rules,
            });
        },
        ScopedPatchComparison::Unavailable => {
            evidence_by_head.insert(
                candidate.successor_head.clone(),
                SuccessorIncorporationEvidence::ComparisonFailed,
            );
            operations.push(JournalOperation::SuccessorScopedPatchComparisonAttempted {
                predecessor_reservation_id: candidate.predecessor_reservation_id,
                subject:                    candidate.subject,
                successor_head:             candidate.successor_head,
            });
        },
    }
}

/// Tell why the merge extent of `reservation` is unavailable, and what a person can do.
///
/// A HEAD that no record names has only its ref, so the text names that ref.
fn merge_extent_failure(
    repository_root: &Path,
    reservation: &Reservation,
    repository_snapshot: &RepositorySnapshot,
    failure: &str,
) -> String {
    let id = reservation.id();
    // An outstanding orphan has its own alert, which names its recovery.
    if matches!(reservation.lifecycle(), ReservationLifecycle::Active)
        && repository_snapshot
            .reservation(id)
            .is_ok_and(|holder| holder.worktree_liveness == WorktreeLiveness::Orphaned)
    {
        let merged = if repository_snapshot.recorded_target(id)
            == repository_snapshot.repository_trunk_target()
        {
            format!("If the work is merged, run `cargo-berth release {id}`.")
        } else {
            "Before retirement, confirm that the target has all the work or that you no longer need it.".to_owned()
        };
        return format!(
            "{failure}. {merged} To retire the orphan when you no longer need its protection, run `cargo-berth resolve {id} --retire-orphan --why <reason>`. To continue the work, run `cargo-berth resolve {id} --recovered` in a new worktree of its branch"
        );
    }
    observed_holder_head(reservation, repository_snapshot)
        .ok()
        .filter(|head| *head != reservation::phase_boundary::recorded_claim_tip(reservation))
        .and_then(|head| kept_work::commit_location(repository_root, id, head))
        .map_or_else(
            || failure.to_owned(),
            |location| format!("{failure}. {location}"),
        )
}

/// Collect every alert the retained reservations raise against the observed repository.
fn reservation_alerts(
    journal: &Path,
    repository_root: &Path,
    reservations: &RetainedReservationSet,
    repository_snapshot: &RepositorySnapshot,
    confirmed_lost_evidence: &[ReservationId],
    unregistered: &HashSet<WorktreeId>,
    contexts: &[WorktreeMarkerSweepContext],
) -> Result<Vec<Alert>, ReconcileError> {
    let mut alerts = Vec::new();
    for reservation in reservations.iter() {
        // Only a directive two consecutive passes derived reaches a reader. See
        // `ReconciliationAction::confirmed_lost_evidence`.
        if confirmed_lost_evidence.contains(&reservation.id()) {
            alerts.extend(
                alert::for_lost_integration_evidence(
                    reservation,
                    repository_snapshot.target_for(reservation.id()),
                )
                .map_err(|error| ReconcileError::Replay(journal.to_owned(), error))?,
            );
        }
        // Released reservations no longer refresh merge extents, but their integration
        // evidence must still report when the proof for released work is lost.
        if !reservation.is_unreleased() {
            continue;
        }
        let target = repository_snapshot.recorded_target(reservation.id());
        if target != repository_snapshot.repository_trunk_target()
            && matches!(
                repository_snapshot.targets().get(target),
                Some(TargetObservation::Missing)
            )
        {
            alerts.push(Alert::TargetMissing {
                reservation_id: reservation.id(),
                target:         target.clone(),
                commands:       vec![format!(
                    "cargo-berth retarget {} --target <branch>",
                    reservation.id()
                )],
            });
        }
        let id = reservation.id();
        let old = reservation.actor().worktree;
        if unregistered.contains(&old)
            && let CheckoutRecovery::Candidate(candidate) =
                WorktreeMarkerSweepContext::recovery_candidate(contexts, reservation)
        {
            alerts.push(Alert::HolderWithoutCheckout {
                caller:         false,
                reservation_id: id,
                recovery:       candidate.recovery_message(reservation),
            });
        }
        let merge_extent = reservation.merge_extent();
        if let MergeExtent::Unavailable { failure, .. } = merge_extent
            && merge_extent.retains_protection()
        {
            alerts.push(Alert::MergeExtentUnavailable {
                reservation_id: reservation.id(),
                failure:        merge_extent_failure(
                    repository_root,
                    reservation,
                    repository_snapshot,
                    failure,
                ),
            });
        }
    }
    Ok(alerts)
}

impl ReconciliationAction {
    /// Only the marker names the commit of a rewrite that did not move its checkpoint.
    /// If Git refuses a ref, keep all markers in `updated_rewrite_markers` and leave
    /// `completed_rewrite_markers` empty. Repeat comparisons for refused refs in
    /// `tips_without_pair`.
    fn record_rewrite_progress(
        &mut self,
        completed: Vec<PendingBranchRewriteMarker>,
        updated: Vec<PendingBranchRewriteMarker>,
        tips_without_pair: &RefusedRewriteTips,
    ) {
        self.updated_rewrite_markers = updated;
        if self.unrecorded_commits.refused_refs.is_empty() {
            self.completed_rewrite_markers = completed;
            return;
        }
        self.updated_rewrite_markers.extend(completed);
        for (id, _) in &self.unrecorded_commits.refused_refs {
            let Some(tips) = tips_without_pair.get(id) else {
                continue;
            };
            for marker in &mut self.updated_rewrite_markers {
                if tips.contains_key(&marker.path) {
                    marker
                        .rewrite
                        .completed_subjects
                        .retain(|subject| subject.reservation_id != *id);
                }
            }
        }
    }

    fn finish_cover_markers(
        repairs: &mut CheckoutRepairs,
        marker_contexts: &[WorktreeMarkerSweepContext],
        active_holders: &[ActiveHolder],
        cover_marker_publications: &[(WorktreeContext, WorktreeId, CoordinationRunId)],
    ) -> Result<(), ReconcileError> {
        let active = |worktree, run| {
            active_holders
                .iter()
                .any(|holder| holder.worktree_id == worktree && holder.coordination_run_id == run)
        };
        let mut result = Ok(());
        for context in marker_contexts {
            context.sweep_coordination_run_marker(repairs, active);
        }
        for (context, worktree, run) in cover_marker_publications {
            if repairs.duplicates.contains(worktree)
                || repairs.blocked.contains(context.administrative_directory())
            {
                continue;
            }
            let published = context.publish_cover_marker(*worktree, *run, repairs, |current| {
                active(*worktree, current)
            });
            result = result.and(published);
        }
        result.map_err(ReconcileError::from)
    }

    fn commit_repairs(
        mut self,
        state: &ReplayedLedgerState<'_>,
        recoverable_failures: &RecoverableReconciliationAppendFailures,
    ) -> Result<Self, ReconcileError> {
        for pending_import in std::mem::take(&mut self.pending_bypass_imports) {
            if recoverable_failures.contains(pending_import.operation()) {
                self.unrecorded_bypass_occurrences
                    .push(pending_import.occurrence_time().clone());
            } else {
                self.recovered_bypass_markers
                    .push(pending_import.into_recovered_marker());
            }
        }
        self.retention_maintenance = std::mem::replace(
            &mut self.retention_transaction,
            PreparedRetentionRefTransaction::empty(),
        )
        .commit_maintenance(&recoverable_failures.head_maintenance)?;
        git::remove_landed_kept_work(&self.repository_root, &self.landed_kept_work);
        permit::update_branch_rewrite_markers(&self.updated_rewrite_markers)?;
        permit::delete_branch_rewrite_markers(&self.completed_rewrite_markers)?;
        let reservations = state
            .reservations()
            .map_err(|error| ReconcileError::Replay(self.journal.clone(), error))?;
        let repair = {
            let _step = GateStep::IdentityFiles.enter();
            CheckoutEntry::repair_all(
                &self.common_git_directory,
                self.marker_contexts
                    .iter()
                    .filter_map(WorktreeMarkerSweepContext::resolved_checkout),
                |id| {
                    reservations
                        .iter()
                        .any(|r| r.actor().worktree == id && r.is_unreleased())
                },
                |id, run| {
                    reservations
                        .iter()
                        .any(|r| r.is_active_for_coordination_run_and_worktree(run, id))
                },
            )
        };
        match repair {
            Ok(repairs) => self.repairs = repairs,
            Err(error) => {
                self.marker_contexts
                    .retain(|item| item.administrative_directory() == self.common_git_directory);
                self.cover_marker_publications.retain(|(context, id, _)| {
                    ledger::read_worktree_identity(context).is_ok_and(|current| current == *id)
                });
                self.repairs.failures.push(error);
            },
        }
        Self::finish_cover_markers(
            &mut self.repairs,
            &self.marker_contexts,
            &active_reservation_holders(reservations),
            &self.cover_marker_publications,
        )?;
        if matches!(
            self.recovered_bypass_reporting,
            RecoveredBypassReporting::Report
        ) {
            permit::delete_recovered_bypass_markers(&self.recovered_bypass_markers)?;
        }
        Ok(self)
    }

    fn finish(
        mut self,
        state: &ReplayedLedgerState<'_>,
        invoking_worktree: WorktreeId,
        report_reservations: ReportReservations<'_>,
    ) -> Result<ReconciliationReport, ReconcileError> {
        let reservations = state
            .reservations()
            .map_err(|error| ReconcileError::Replay(self.journal.clone(), error))?;
        let position = state.replay_position();
        let mut alerts = reservation_alerts(
            &self.journal,
            &self.repository_root,
            reservations,
            &self.repository_snapshot,
            &self.confirmed_lost_evidence,
            &self.repairs.unregistered,
            &self.marker_contexts,
        )?;
        alerts.extend(self.covers.alerts(reservations));
        for alert_subject in self.alert_subjects {
            alerts.extend(alert::for_orphaned_outstanding(
                &self.repository_root,
                &self.object_reader,
                reservations
                    .reservation(alert_subject.reservation_id)
                    .map_err(|error| ReconcileError::Replay(self.journal.clone(), error))?,
                alert_subject.worktree_liveness,
                OrphanIntegrationEvidence::from(
                    &self
                        .repository_snapshot
                        .reservation(alert_subject.reservation_id)
                        .map_err(|fact| {
                            ReconcileError::MissingReadinessFact(ReadinessError::at(
                                &self.repository_root,
                                fact,
                            ))
                        })?
                        .evidence,
                ),
            )?);
        }
        alerts.extend(self.repairs.failures.into_iter().map(|(path, failure)| {
            Alert::CheckoutRepairFailed {
                path: path.display().to_string(),
                failure,
            }
        }));
        let orphan_recovery_evidence_queries = alerts
            .iter()
            .map(Alert::recovery_evidence_query_count)
            .sum();
        let recovered_bypass_markers = match self.recovered_bypass_reporting {
            RecoveredBypassReporting::Report => self.recovered_bypass_markers,
            RecoveredBypassReporting::Defer => Vec::new(),
        };
        Ok(ReconciliationReport {
            path_case: self.path_case,
            object_reader: self.object_reader,
            refused_commit_refs: self.unrecorded_commits.refused_reservations(),
            retention_maintenance: self
                .unrecorded_commits
                .report_with(self.retention_maintenance),
            alerts,
            evidence: self.evidence,
            settlements: self.settlements,
            stale_unlanded: self.stale_unlanded,
            target_upstreams: self.target_upstreams,
            covers: self.covers,
            uncovered_paths: self.uncovered_paths,
            unread_holders: self.unread_holders,
            session_mapping_publication: SessionIdentityMappingPublication::Published,
            repository_snapshot: self.repository_snapshot,
            journal_snapshot: ReconciledJournalSnapshot {
                coordination_events: match state.loaded_coordination_events() {
                    CoordinationEvents::Loaded(events) => {
                        ReconciledCoordinationEvents::Loaded(events.to_vec())
                    },
                    CoordinationEvents::NotLoaded => ReconciledCoordinationEvents::NotLoaded,
                },
                reservations: report_reservations.at(position, reservations),
                position,
                generation: state.generation(),
                journal_end_offset: state.journal_end_offset(),
            },
            unrecorded_bypass_occurrences: self.unrecorded_bypass_occurrences,
            recovered_bypass_markers,
            git_cost: ReconciliationGitCost {
                trunk_resolution_calls: self.trunk_resolution_calls,
                orphan_recovery_evidence_queries,
                merge_extent_worktree_status_queries: self
                    .merge_extent_git_cost
                    .worktree_status_queries,
                merge_extent_path_queries: self.merge_extent_git_cost.path_queries,
            },
            invoking_worktree,
        })
    }
}

#[derive(Debug)]
enum ReconciliationPlanningError {
    Git(GitError),
    Config(ConfigError),
    Reservation(ReservationReplayError),
    Edge(EdgeReplayError),
    WorktreeRegistry(WorktreeRegistryError),
    PendingBypass(LedgerError),
    /// A concurrent mutation invalidated a preflight rewrite proof.
    RewriteSubjectChanged(ReservationId),
}

impl From<RewriteProjectionError> for ReconciliationPlanningError {
    fn from(error: RewriteProjectionError) -> Self {
        match error {
            RewriteProjectionError::Reservation(error) => Self::Reservation(error),
            RewriteProjectionError::RewriteSubjectChanged(id) => Self::RewriteSubjectChanged(id),
        }
    }
}

enum ReconciliationBuildError {
    Git(GitError),
    Config(ConfigError),
    Reservation(ReservationReplayError),
    WorktreeRegistry(WorktreeRegistryError),
}

impl From<ReservationReplayError> for ReconciliationBuildError {
    fn from(error: ReservationReplayError) -> Self { Self::Reservation(error) }
}

impl From<WorktreeRegistryError> for ReconciliationBuildError {
    fn from(error: WorktreeRegistryError) -> Self { Self::WorktreeRegistry(error) }
}

/// A reconciliation failure classified for command-boundary exit behavior.
#[derive(Debug)]
pub(crate) enum ReconcileError {
    Config(ConfigError),
    Git(GitError),
    Ledger(LedgerError),
    Replay(PathBuf, ReservationReplayError),
    MissingReadinessFact(ReadinessError),
    Transaction(LedgerTransactionError),
    WorktreeRegistry(WorktreeRegistryError),
    ConcurrentObservationWorkerPanicked(PathBuf),
    UnexpectedDriftPreflightMutation(PathBuf),
    /// A concurrent mutation requires rewrite acceptance to be evaluated again.
    RewriteSubjectChanged(ReservationId),
}

impl ReconcileError {
    /// Convert a failed prerequisite into the requesting verb's public response.
    pub(crate) fn into_output(self, command_verb: CommandVerb) -> OutputEnvelope {
        match self {
            Self::Transaction(error) => OutputEnvelope::transaction_error(command_verb, &error),
            Self::Config(error) => {
                OutputEnvelope::ledger_error(command_verb, &LedgerError::Config(error))
            },
            Self::Git(error) => OutputEnvelope::ledger_unreadable(command_verb, &error),
            Self::Ledger(error) => OutputEnvelope::ledger_error(command_verb, &error),
            Self::Replay(path, error) => {
                OutputEnvelope::replay_failure(command_verb, &path, &error)
            },
            Self::MissingReadinessFact(error) => {
                OutputEnvelope::ledger_unreadable(command_verb, &error)
            },
            Self::WorktreeRegistry(error) => {
                OutputEnvelope::ledger_unreadable(command_verb, &error)
            },
            Self::RewriteSubjectChanged(reservation_id) => OutputEnvelope::contention(
                command_verb,
                &format!(
                    "reservation {reservation_id} changed during rewrite acceptance. Run `cargo-berth board --json` to retry reconciliation."
                ),
            ),
            error @ (Self::ConcurrentObservationWorkerPanicked(_)
            | Self::UnexpectedDriftPreflightMutation(_)) => {
                OutputEnvelope::ledger_unreadable(command_verb, &error)
            },
        }
    }
}

impl Display for ReconcileError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => error.fmt(formatter),
            Self::Git(error) => error.fmt(formatter),
            Self::Ledger(error) => error.fmt(formatter),
            Self::Replay(path, error) => write!(
                formatter,
                "reservation replay failed for {}: {error}",
                path.display()
            ),
            Self::MissingReadinessFact(error) => error.fmt(formatter),
            Self::Transaction(error) => error.fmt(formatter),
            Self::WorktreeRegistry(error) => error.fmt(formatter),
            Self::ConcurrentObservationWorkerPanicked(path) => {
                write!(
                    formatter,
                    "concurrent drift observation worker panicked at {}",
                    path.display()
                )
            },
            Self::RewriteSubjectChanged(reservation_id) => write!(
                formatter,
                "reservation {reservation_id} changed during rewrite acceptance. Run `cargo-berth board --json` to retry reconciliation."
            ),
            Self::UnexpectedDriftPreflightMutation(path) => {
                write!(
                    formatter,
                    "drift marker preflight unexpectedly appended a journal event at {}",
                    path.display()
                )
            },
        }
    }
}

impl Error for ReconcileError {}

impl From<ConfigError> for ReconcileError {
    fn from(error: ConfigError) -> Self { Self::Config(error) }
}

impl From<GitError> for ReconcileError {
    fn from(error: GitError) -> Self { Self::Git(error) }
}

impl From<LedgerError> for ReconcileError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

impl From<WorktreeRegistryError> for ReconcileError {
    fn from(error: WorktreeRegistryError) -> Self { Self::WorktreeRegistry(error) }
}

impl ReconcileError {
    fn planning(context: &WorktreeContext, error: ReconciliationPlanningError) -> Self {
        match error {
            ReconciliationPlanningError::Git(error) => Self::Git(error),
            ReconciliationPlanningError::Config(error) => Self::Config(error),
            ReconciliationPlanningError::Reservation(error) => {
                Self::Replay(context.journal_path(), error)
            },
            ReconciliationPlanningError::Edge(error) => {
                Self::Ledger(LedgerError::OrderingReplay(context.journal_path(), error))
            },
            ReconciliationPlanningError::WorktreeRegistry(error) => Self::WorktreeRegistry(error),
            ReconciliationPlanningError::RewriteSubjectChanged(reservation_id) => {
                Self::RewriteSubjectChanged(reservation_id)
            },
            ReconciliationPlanningError::PendingBypass(error) => Self::Ledger(error),
        }
    }
}

#[cfg(test)]
pub(crate) use tests::ChangedFileFixture;
#[cfg(test)]
pub(crate) use tests::cover_events;

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::collections::HashMap;
    use std::collections::HashSet;
    use std::error::Error;
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;
    use std::sync::OnceLock;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::CONCURRENT_HOLDER_OBSERVATIONS;
    use super::CoverRun;
    use super::CoverState;
    use super::ForeignHolderRead;
    use super::HistoricalIntegrationCandidateDiscovery;
    use super::HistoricalIntegrationCandidateDiscovery as Discovery;
    use super::HolderStatusRead;
    use super::MergedRunEndings;
    use super::PassReason;
    use super::ReconcileError;
    use super::ReconciliationEvidenceContext;
    use super::ReconciliationScopedPatchEvaluationBudget;
    use super::ReconciliationSuccessorScopedPatchEvaluationBudget;
    use super::RepositoryObservationScope;
    use super::ReservationEvidenceRead;
    use super::RewriteTargetJudgment;
    use super::ScopedPatchComparisonDestination;
    use super::ScopedPatchEvaluationKey;
    use super::SettlementSelection;
    use super::StaleScopeReleases;
    use super::UncoveredPaths;
    use super::holder_read_in_worktree;
    use super::later_claim_allows_settlement;
    use super::rewrite_target_judgment;
    use super::rewrite_target_tip;
    use crate::alert::CoverCause;
    use crate::config::BerthConfig;
    use crate::config::Enrollment;
    use crate::drift::WorkingTreeFingerprint;
    use crate::edge::CrossTargetPredecessorEvidence;
    use crate::edge::CrossTargetPredecessorReachability;
    use crate::edge::JudgedTargetTip;
    use crate::edge::OrderingGraph;
    use crate::edge::RepositoryReservationEvidence;
    use crate::edge::RepositoryReservationSnapshot;
    use crate::edge::RepositorySnapshot;
    use crate::edge::SuccessorLanding;
    use crate::edge::TargetObservation;
    use crate::fixtures;
    use crate::gate::permit::PendingBranchRewriteMarker;
    use crate::git;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::EnrollmentMerges;
    use crate::git::Reachability;
    use crate::git::ScopedPatchComparison;
    use crate::git::ScopedPatchComparison as Comparison;
    use crate::ids::CoordinationRunId;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger;
    use crate::ledger::CheckoutRepairs;
    use crate::ledger::CoordinationEvents;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::JournalActor;
    use crate::ledger::JournalEvent;
    use crate::ledger::JournalOperation;
    use crate::ledger::Ledger;
    use crate::ledger::LedgerTransactionOutcome;
    use crate::ledger::MarkerRestore;
    use crate::ledger::ObservedReservation;
    use crate::ledger::ReservationJudgingBranch;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::ScopeKind;
    use crate::ledger::TransactionValidation;
    use crate::ledger::WorktreeContext;
    use crate::ledger::publication::sync_tests;
    use crate::ledger::publication::sync_tests::MarkerStep;
    use crate::output::CommandVerb;
    use crate::pass_times::PassTimes;
    use crate::record_times::RECORD_WORK;
    use crate::reservation::HolderMergeExtentCoverage;
    use crate::reservation::IntegrationEvidenceObservation;
    use crate::reservation::IntegrationEvidenceStatus;
    use crate::reservation::IntegrationProof;
    use crate::reservation::IntegrationWitness;
    use crate::reservation::MergeExtent;
    use crate::reservation::MergeExtentKey;
    use crate::reservation::ReleaseDisposition;
    use crate::reservation::Reservation;
    use crate::reservation::ReservationEvidenceState;
    use crate::reservation::ReservationLifecycle;
    use crate::reservation::ReservationProtection;
    use crate::reservation::RetainedReservationSet;
    use crate::reservation::RewrittenIntegrationTrunkCommit;
    use crate::reservation::ScopedPatchComparisonObservation;
    use crate::reservation::ScopedPatchIntegrationEvaluation;
    use crate::reservation::ScopedPatchIntegrationEvaluation as Evaluation;
    use crate::target_upstreams::TargetUpstreams;
    use crate::test_work::WorkCounter;
    use crate::worktree::WorktreeHead;
    use crate::worktree::WorktreeLiveness;

    const RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f";
    const TRUNK: &str = "1111111111111111111111111111111111111111";
    const TIP: &str = "2222222222222222222222222222222222222222";
    /// The requester of the sequence edge whose predecessor is `RESERVATION_ID`.
    const SUCCESSOR_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a2f";

    #[test]
    fn a_stored_target_comparison_needs_no_repository() -> Result<(), Box<dyn Error>> {
        let directory = TempDir::new()?;
        let mut merges = EnrollmentMerges::new(directory.path());
        let trunk = TRUNK.parse()?;
        let target: GitObjectId = TIP.parse()?;
        let mut paths = UncoveredPaths::default();
        paths.0.insert(target.clone(), Ok(Vec::new()));
        assert!(
            paths
                .compare(&target, || merges.paths(&trunk, &target))
                .is_ok_and(<[_]>::is_empty)
        );
        Ok(())
    }

    pub(crate) fn cover_events() -> Result<[JournalEvent; 3], serde_json::Error> {
        let [claim, checkpoint] = checkpoint_events()?;
        let mut sibling = foreign_claim(3, "sibling", ScopeKind::File)?;
        sibling.actor.worktree = claim.actor.worktree;
        Ok([claim, checkpoint, sibling])
    }

    #[test]
    fn a_cover_requires_local_activity_for_a_known_run() -> Result<(), Box<dyn Error>> {
        let root = TempDir::new()?;
        let [claim, checkpoint, sibling] = cover_events()?;
        let worktree = claim.actor.worktree;
        let run = claim.actor.run;
        let (context, marker, entry) = WorktreeContext::for_cover_test(root.path(), worktree)?;
        let select = |events: &[JournalEvent]| -> Result<_, Box<dyn Error>> {
            let reservations = RetainedReservationSet::replay(events)?;
            Ok(CoverRun::select(&context, worktree, &reservations)?)
        };
        let transfer = journal_event(
            2,
            &json!({
                "op": "rebind_worktree", "reservation_id": RESERVATION_ID,
                "previous_worktree_id": worktree, "current_worktree_id": WorktreeId::new(),
                "current_worktree_root": "/other",
                "current_worktree_administrative_locator": "worktrees/other",
            }),
        )?;
        let transferred = [claim.clone(), transfer];
        let mut events = vec![claim, checkpoint, sibling];
        for path in [&entry, &marker] {
            fs::write(path, run.to_string())?;
            assert!(
                matches!(select(&transferred)?, CoverRun::New(_)),
                "a transferred reservation cannot supply the local cover run"
            );
            assert!(matches!(select(&events[..2])?, CoverRun::New(_)));
            assert!(matches!(select(&events)?, CoverRun::Existing(id) if id == run));
            fs::remove_file(path)?;
        }
        fs::write(&marker, run.to_string())?;

        let local = CoordinationRunId::new();
        events.last_mut().ok_or("missing sibling")?.actor.run = local;
        fs::write(&entry, local.to_string())?;
        assert!(matches!(select(&events)?, CoverRun::Existing(id) if id == local));
        fs::remove_file(marker)?;
        fs::write(entry, CoordinationRunId::new().to_string())?;
        assert!(matches!(select(&events)?, CoverRun::New(_)));
        Ok(())
    }

    #[test]
    fn a_cover_keeps_a_run_restored_after_selection() -> Result<(), Box<dyn Error>> {
        let root = TempDir::new()?;
        let [claim, mut release, mut sibling] = cover_events()?;
        release.operation = JournalOperation::Release {
            reservation_id: RESERVATION_ID.parse()?,
            release:        super::JournalRelease::new(
                ReleaseDisposition::Abandoned("finished".parse()?),
                None,
            ),
        };
        let JournalOperation::Claim { target, .. } = &mut sibling.operation else {
            return Err("missing sibling claim".into());
        };
        *target = Some(Box::new(serde_json::from_value(json!({
            "target": IntegrationTarget::from_branch_argument("other")?,
            "source": "claim_argument",
        }))?));
        let worktree = claim.actor.worktree;
        let active = CoordinationRunId::new();
        sibling.actor.run = active;
        let (context, marker, entry) = WorktreeContext::for_cover_test(root.path(), worktree)?;
        fs::write(&entry, claim.actor.run.to_string())?;
        let mut events = vec![claim, release, sibling];
        let reservations = RetainedReservationSet::replay(&events)?;
        let CoverRun::New(cover) = CoverRun::select(&context, worktree, &reservations)? else {
            return Err("expected a new cover run".into());
        };
        // The held check restores the sibling run before the pass takes the lock.
        let observed = context.observe_marker(worktree);
        assert_eq!(
            context.restore_marker_if_current(worktree, active, observed)?,
            MarkerRestore::Published
        );
        let mut committed = foreign_claim(4, "cover", ScopeKind::File)?;
        committed.actor.worktree = worktree;
        committed.actor.run = cover;
        events.push(committed);
        let holders = super::active_reservation_holders(&RetainedReservationSet::replay(&events)?);
        let sweep = super::WorktreeMarkerSweepContext::for_main_test(context.clone(), worktree);
        let publications = [(context.clone(), worktree, cover)];
        for path in [&entry, &marker] {
            if path == &marker {
                fs::rename(&entry, &marker)?;
            }
            super::ReconciliationAction::finish_cover_markers(
                &mut CheckoutRepairs::default(),
                std::slice::from_ref(&sweep),
                &holders,
                &publications,
            )?;
            assert_eq!(fs::read_to_string(path)?.trim(), active.to_string());
        }
        assert!(!entry.try_exists()?);
        fs::remove_file(&marker)?;
        let publish = || {
            super::ReconciliationAction::finish_cover_markers(
                &mut CheckoutRepairs::default(),
                std::slice::from_ref(&sweep),
                &holders,
                &publications,
            )
        };
        let git = marker.clone();
        sync_tests::at_marker_step(
            MarkerStep::Decision,
            move || assert!(fs::write(git, active.to_string()).is_ok()),
            publish,
        )?;
        assert_eq!(fs::read_to_string(&marker)?.trim(), active.to_string());
        assert!(context.observe_marker(worktree).names(active));
        fs::remove_file(marker)?;
        fs::remove_file(&entry)?;
        let observed = context.observe_marker(worktree);
        sync_tests::at_marker_step(
            MarkerStep::Decision,
            move || {
                assert!(matches!(
                    context.restore_marker_if_current(worktree, active, observed),
                    Ok(MarkerRestore::Published)
                ));
            },
            publish,
        )?;
        assert_eq!(fs::read_to_string(entry)?.trim(), active.to_string());
        Ok(())
    }

    #[test]
    fn a_failed_sweep_still_sweeps_other_checkouts_and_publishes_covers()
    -> Result<(), Box<dyn Error>> {
        let root = TempDir::new()?;
        let worktree = WorktreeId::new();
        let checkout = |name: &str| -> Result<_, Box<dyn Error>> {
            let path = root.path().join(name);
            fs::create_dir(&path)?;
            WorktreeContext::for_cover_test(&path, worktree)
        };
        let (first_context, _, first) = checkout("first")?;
        let (second_context, second, _) = checkout("second")?;
        let (ended_context, _, ended) = checkout("ended")?;
        let (publication, _, cover) = checkout("cover")?;
        fs::write(&first, [0xff])?;
        fs::write(&second, [0xff])?;
        fs::write(&ended, CoordinationRunId::new().to_string())?;
        let sweeps = [first_context.clone(), second_context, ended_context]
            .map(|context| super::WorktreeMarkerSweepContext::for_main_test(context, worktree));
        let run = CoordinationRunId::new();
        let mut repairs = CheckoutRepairs::default();
        super::ReconciliationAction::finish_cover_markers(
            &mut repairs,
            &sweeps,
            &[],
            &[(first_context, worktree, run), (publication, worktree, run)],
        )?;
        assert!(!ended.try_exists()?);
        assert_eq!(fs::read_to_string(cover)?.trim(), run.to_string());
        assert_eq!(repairs.failures.len(), 2);
        for path in [first, second] {
            assert!(repairs.failures.iter().any(|(failed, _)| *failed == path));
            assert_eq!(fs::read(path)?, [0xff]);
        }
        Ok(())
    }

    #[test]
    fn a_cover_at_the_previous_tip_cannot_authorize_a_release() -> Result<(), Box<dyn Error>> {
        let cover = CoverState::Confirmed(TRUNK.parse()?);
        assert_eq!(cover.at_tip(&TIP.parse()?), Err(CoverCause::TargetChanged));
        Ok(())
    }

    #[test]
    fn replay_failure_keeps_the_original_journal_outside_a_worktree()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let id = ReservationId::new();
        let error = ReconcileError::Replay(
            root.join("journal.ndjson"),
            super::ReservationReplayError::UnknownReservation(id),
        );
        assert_eq!(
            error.to_string(),
            format!(
                "reservation replay failed for {}/journal.ndjson: journal operation names unknown reservation {id}",
                root.display()
            )
        );
        let output = serde_json::to_value(error.into_output(CommandVerb::Board))?;
        assert_eq!(output["payload"]["kind"], "replay_failure");
        assert_eq!(
            output["message"],
            format!(
                "reservation replay failed for {0}/journal.ndjson: journal operation names unknown reservation {id}. Review the journal. If the retained order is invalid and you can discard it, run `cargo-berth init --reinitialize-after-review --json`.",
                root.display()
            )
        );
        Ok(())
    }

    #[test]
    fn reconciliation_protects_batch_heads_before_a_failed_replay_append()
    -> Result<(), Box<dyn std::error::Error>> {
        crate::ledger::Ledger::check_failed_batch_heads(|root, _| {
            let result = super::reconcile(root, super::RecoveredBypassReporting::Defer);
            assert!(matches!(result, Err(ReconcileError::Replay(..))));
            Ok(())
        })
    }

    #[test]
    fn a_checkpoint_release_keeps_shared_phase_reservations_active()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_shared_checkpoint_preserves_siblings(2)
    }

    #[test]
    fn the_reported_checkpoint_release_keeps_shared_phase_reservations_active()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_shared_checkpoint_preserves_siblings(4)
    }

    fn fixture_git(
        root: &Path,
        arguments: &[impl AsRef<OsStr>],
    ) -> Result<String, Box<dyn std::error::Error>> {
        let output = fixtures::fixture_git_command()
            .args(arguments)
            .current_dir(root)
            .bounded_output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    #[test]
    fn settlement_suffix_uses_the_later_claims_observed_head()
    -> Result<(), Box<dyn std::error::Error>> {
        let (directory, _, checkpoint) = shared_checkpoint_repository()?;
        let root = directory.path();
        std::fs::write(root.join("later.rs"), "later work\n")?;
        fixture_git(root, &["add", "later.rs"])?;
        fixture_git(root, &["commit", "--quiet", "-m", "later work"])?;
        let head: GitObjectId = fixture_git(root, &["rev-parse", "HEAD"])?.parse()?;
        let [claim, _] = checkpoint_events()?;
        let earlier_id = RESERVATION_ID.parse()?;
        let later_id = ReservationId::new();

        let before_checkpoint: GitObjectId =
            fixture_git(root, &["rev-parse", "HEAD^1^1"])?.parse()?;
        let later_claim = |observed_head: &GitObjectId| {
            journal_event(
                3,
                &json!({
                    "op": "claim", "reservation_id": later_id,
                    "scopes": [{"path": "later.rs", "kind": "file"}],
                    "source": {"kind": "explicit"}, "purpose": {"kind": "not_provided_by_caller"},
                    "trunk_at_claim": TRUNK,
                    "head_snapshot": {"kind": "branch", "full_ref": "refs/heads/main",
                        "head": observed_head},
                    "phase_start_head": checkpoint, "worktree_root": "/repo",
                    "worktree_administrative_locator": ".", "authorization": {"kind": "no_conflict"},
                    "coordination_identity_provenance": "presented",
                }),
            )
        };
        let mut diagnostic = Vec::new();
        for (observed_head, current_head, expected) in [
            (&checkpoint, &head, true),
            (&head, &head, false),
            (&checkpoint, &checkpoint, false),
            (&checkpoint, &before_checkpoint, false),
        ] {
            let reservations =
                RetainedReservationSet::replay(&[claim.clone(), later_claim(observed_head)?])?;
            let proof = crate::reservation::phase_boundary::later_claim_owns_suffix(
                root,
                reservations.reservation(earlier_id)?,
                reservations.reservation(later_id)?,
                &checkpoint,
                current_head,
                super::PathCase::Sensitive,
            );
            assert!(
                matches!(&proof, Ok(answer) if *answer == expected),
                "{proof:?}"
            );
            assert_eq!(
                later_claim_allows_settlement(&proof, earlier_id, &mut diagnostic),
                expected,
            );
            assert_eq!(diagnostic, [] as [u8; 0]);
        }

        // Keep the invalid name in Git because APFS requires UTF-8 names.
        std::fs::write(root.join("bad.rs"), "unreadable path\n")?;
        let blob = fixture_git(root, &["hash-object", "-w", "bad.rs"])?;
        fixture_git(
            root,
            &[
                OsStr::new("update-index"),
                OsStr::new("--add"),
                OsStr::new("--cacheinfo"),
                OsStr::new("100644"),
                OsStr::new(&blob),
                OsStr::from_bytes(b"bad\xff.rs"),
            ],
        )?;
        fixture_git(root, &["commit", "--quiet", "-m", "add invalid path"])?;
        let invalid_head = fixture_git(root, &["rev-parse", "HEAD"])?.parse()?;
        let reservations = RetainedReservationSet::replay(&[claim, later_claim(&checkpoint)?])?;
        let proof = crate::reservation::phase_boundary::later_claim_owns_suffix(
            root,
            reservations.reservation(earlier_id)?,
            reservations.reservation(later_id)?,
            &checkpoint,
            &invalid_head,
            super::PathCase::Sensitive,
        );
        assert!(!later_claim_allows_settlement(
            &proof,
            earlier_id,
            &mut diagnostic
        ));
        let cause = String::from_utf8(b"bad\xff.rs".to_vec())
            .err()
            .ok_or("expected an invalid Git path")?;
        assert_eq!(
            String::from_utf8(diagnostic)?,
            format!(
                "cargo-berth kept the merge protection of reservation {earlier_id}. Cannot read the reservation scope for path \"bad\\xff.rs\": {cause}.\n"
            ),
        );
        Ok(())
    }

    fn shared_checkpoint_repository()
    -> Result<(TempDir, String, GitObjectId), Box<dyn std::error::Error>> {
        let directory = fixtures::fixture_tempdir("shared-phase-");
        let root = directory.path().canonicalize()?;
        let git = |arguments: &[&str]| fixture_git(&root, arguments);
        git(&["init", "--quiet", "--initial-branch=main"])?;
        let configuration = root.join(".git/config");
        let contents = std::fs::read_to_string(&configuration)?
            + "\n[user]\n name = Test\n email = test@example.invalid\n";
        std::fs::write(configuration, contents)?;
        git(&["commit", "--quiet", "--allow-empty", "-m", "phase start"])?;
        let start = git(&["rev-parse", "HEAD"])?;
        git(&[
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "checkpoint work",
        ])?;
        let head = git(&["rev-parse", "HEAD"])?.parse()?;
        crate::ledger::Ledger::initialize(&root)?;
        crate::config::BerthConfig::exclude_from_git(&root.join(".git"))?;
        Ok((directory, start, head))
    }

    #[test]
    fn stale_comparisons_count_only_fully_protected_targets() -> Result<(), Box<dyn Error>> {
        let (directory, start, _) = shared_checkpoint_repository()?;
        let root = directory.path().canonicalize()?;
        fixture_git(&root, &["branch", "other", &start])?;
        fs::write(root.join("first.rs"), "protected work")?;
        fs::write(root.join("other.rs"), "other protected work")?;
        let context = WorktreeContext::discover(&root)?;
        let actor = JournalActor {
            repository: Ledger::open(&root)?.repository_identity()?,
            worktree:   ledger::worktree_identity(&context)?.id,
            run:        CoordinationRunId::new(),
        };
        let [claim, _] = checkpoint_events_for(&start, &start)?;
        let mut events = Vec::new();
        for path in ["first.rs", "a.rs", "b.rs", "other.rs"] {
            let mut event = serde_json::to_value(&claim)?;
            event["actor"] = json!(actor);
            event["at"] = json!("2020-01-01T00:00:00.000Z");
            event["reservation_id"] = json!(ReservationId::new());
            event["projection_generation"] = json!(events.len() + 1);
            event["scopes"] = json!([{"kind":"file", "path":path}]);
            event["worktree_root"] = json!(root);
            event["head_snapshot"]["full_ref"] = json!("refs/heads/main");
            if path == "other.rs" {
                event["target"] = json!({
                    "target": IntegrationTarget::from_branch_argument("other")?,
                    "source": "claim_argument"
                });
            }
            events.push(serde_json::from_value::<JournalEvent>(event)?);
        }

        let releases = |claims: &[JournalEvent]| -> Result<Vec<_>, Box<dyn Error>> {
            let repository = git::RepositorySnapshot::discover(&root)?;
            let reservations = RetainedReservationSet::replay(claims)?;
            let mut evidence = ReconciliationEvidenceContext {
                repository:                               &repository,
                loaded_coordination_events:               CoordinationEvents::Loaded(claims),
                merged_run_endings:                       MergedRunEndings::Defer,
                stale_scope_releases:                     StaleScopeReleases::Observe,
                target_upstreams:                         &TargetUpstreams::default(),
                holder_status_read:                       HolderStatusRead::Complete,
                berth_config:                             &BerthConfig::default(),
                evidence_read:                            ReservationEvidenceRead::for_repository(
                    &repository,
                ),
                scoped_patch_evaluation_budget:
                    &mut ReconciliationScopedPatchEvaluationBudget::default(),
                successor_scoped_patch_evaluation_budget:
                    &mut ReconciliationSuccessorScopedPatchEvaluationBudget::default(),
                rewritten_commits:                        &[],
            };
            let plan = super::build_plan(
                &reservations,
                &OrderingGraph::default(),
                RepositoryObservationScope::CurrentOrderingGraph,
                actor.repository,
                repository.context(),
                &mut evidence,
            )
            .map_err(|_| "could not plan stale releases")?;
            Ok(plan
                .action
                .settlements
                .into_iter()
                .map(|release| (release.reservation_id, release.disposition))
                .collect())
        };

        // The second pass visits a protected reservation first on the shared target.
        let cases = [&events[1..], events.as_slice()];
        let expected = [releases(cases[0])?, releases(cases[1])?];
        PassTimes::enable();
        for (index, claims) in cases.into_iter().enumerate() {
            assert_eq!(releases(claims)?, expected[index]);
            let totals = serde_json::to_value(&RECORD_WORK)?;
            let comparisons = &totals["stale_comparisons"];
            let passes = index + 1;
            assert_eq!(comparisons["target_count"], 2 * passes);
            assert_eq!(comparisons["protected_count"], passes);
        }

        assert_protection_matches_decision()
    }

    fn assert_protection_matches_decision() -> Result<(), Box<dyn Error>> {
        let inside = ReservationScope::file("inside.rs".parse()?);
        let outside = ReservationScope::file("outside.rs".parse()?);
        let share = MergeExtent::NotDerived {
            protection: ReservationScopeSet::try_from(vec![outside, inside.clone()])?,
        };
        assert!(super::measured_protection(
            &share,
            &ReservationScopeSet::from(inside.clone())
        ));
        let folder = ReservationScope {
            path: "src".parse()?,
            kind: ScopeKind::Tree,
        };
        let file = ReservationScope::file("src/lib.rs".parse()?);
        let child = MergeExtent::NotDerived {
            protection: file.clone().into(),
        };
        let parent = MergeExtent::NotDerived {
            protection: folder.clone().into(),
        };
        for (extent, reserved, expected) in [
            (&child, folder, true),
            (&parent, file.clone(), false),
            (&share, inside, true),
            (&share, file, false),
        ] {
            let scopes = ReservationScopeSet::from(reserved);
            assert_eq!(extent.protects_any(&scopes), expected);
            assert_eq!(super::measured_protection(extent, &scopes), expected);
        }
        Ok(())
    }

    fn assert_shared_checkpoint_preserves_siblings(
        reservation_count: usize,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let fixture: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/shared_phase_checkpoint.json"
        ))?;
        let (directory, start, head) = shared_checkpoint_repository()?;
        let root = directory.path().canonicalize()?;
        let ledger = crate::ledger::Ledger::open(&root)?;
        let context = crate::ledger::WorktreeContext::discover(&root)?;
        let actor = JournalActor {
            repository: ledger.repository_identity()?,
            worktree:   crate::ledger::worktree_identity(&context)?.id,
            run:        crate::ids::CoordinationRunId::new(),
        };
        let claims = fixture["claims"].as_array().ok_or("snapshot claims")?;
        let mut phases = Vec::new();
        for original in claims.iter().take(reservation_count) {
            let mut claim = original.clone();
            claim["trunk_at_claim"] = json!(start);
            claim["phase_start_head"] = json!(start);
            claim["head_snapshot"] = json!({
                "kind": "branch", "full_ref": "refs/heads/main", "head": start,
            });
            claim["worktree_root"] = json!(root);
            claim["worktree_administrative_locator"] = json!(".");
            claim["authorization"] = json!({"kind": "no_conflict"});
            let id = claim["reservation_id"]
                .as_str()
                .ok_or("phase id")?
                .parse::<ReservationId>()?;
            phases.push((id, claim["scopes"].clone()));
            let event: JournalEvent = serde_json::from_value(claim)?;
            ledger.append_legacy_journal_operation(actor.clone(), event.operation)?;
        }
        let mut observation = fixture["empty_share"].clone();
        observation["extent"]["key"]["head"] = json!(head);
        observation["extent"]["key"]["trunk"] = json!(head);
        observation["extent"]["key"]["working_tree"]["tracked_paths"] = json!([]);
        observation["extent"]["key"]["reservation_group"]["reservation_ids"] =
            json!(phases.iter().map(|(id, _)| id).collect::<Vec<_>>());
        observation["reservations"] = json!(
            phases
                .iter()
                .map(|(id, _)| { json!({"reservation_id": id, "run_status": "editing"}) })
                .collect::<Vec<_>>()
        );
        let observation: JournalEvent = serde_json::from_value(observation)?;
        ledger.append_legacy_journal_operation(actor.clone(), observation.operation)?;
        if let Some((_, scopes)) = phases.get(2) {
            let pending = root.join(scopes[0]["path"].as_str().ok_or("pending phase path")?);
            std::fs::create_dir_all(pending.parent().ok_or("pending phase directory")?)?;
            std::fs::write(pending, "pending phase work\n")?;
        }
        let checkpointed = phases[0].0;
        ledger.append_legacy_journal_operation(
            actor,
            JournalOperation::Checkpoint {
                reservation_id: checkpointed,
                protected_tip:  head.clone().into(),
                trunk_snapshot: head,
                accepted_files: Vec::new(),
            },
        )?;
        // A second reconcile_for_board call must preserve MergeExtentKey.reservation_group after
        // the checkpointed phase releases.
        for _ in 0..2 {
            let Enrollment::Enrolled(report) =
                super::reconcile_for_board(&root, super::RecoveredBypassReporting::Defer)?
            else {
                return Err("fixture must enroll".into());
            };
            let released = serde_json::to_value(crate::board::reservation_lifecycle_snapshot(
                &report,
                checkpointed,
            )?)?;
            assert_eq!(released["lifecycle"]["status"], "released_after_checkpoint");
            for (id, scopes) in &phases[1..] {
                let sibling = serde_json::to_value(crate::board::reservation_lifecycle_snapshot(
                    &report, *id,
                )?)?;
                assert_eq!(
                    sibling["lifecycle"]["status"], "active",
                    "sibling {id}: {sibling}"
                );
                assert_eq!(&sibling["race_extent"]["scopes"], scopes);
            }
        }
        Ok(())
    }

    #[test]
    fn post_tool_use_does_not_walk_released_audit_history() -> Result<(), Box<dyn std::error::Error>>
    {
        let [claim, checkpoint] = checkpoint_events()?;
        let evidence = journal_event(
            3,
            &json!({"op":"evidence_revalidated", "reservation_id":RESERVATION_ID,
            "status":{"status":"integrated","trunk_oid":TRUNK}, "edit_blocking_status":"clear"}),
        )?;
        let release = journal_event(
            4,
            &json!({"op":"release", "reservation_id":RESERVATION_ID,
            "disposition":{"kind":"integrated"}}),
        )?;
        let reservations = RetainedReservationSet::replay(&[claim, checkpoint, evidence, release])?;
        let ordering = crate::edge::OrderingGraph::replay(&[], reservations.checkpoint())?;
        let selected = reservations.iter().map(Reservation::id).collect();
        let released = reservations.iter().next().ok_or("released reservation")?;
        let evidence_read = |scope| super::ReservationEvidenceRead {
            scope,
            observed_at: released.claimed_at().clone(),
        };
        let candidates = super::TargetIntegrationReachability::candidate_ancestors(
            &reservations,
            &ordering,
            &selected,
            super::EdgeCandidates::Excluded,
            &evidence_read(super::ReservationEvidenceScope::LiveConstraints {
                invoking_worktree: crate::ids::WorktreeId::new(),
            }),
        )?;
        assert_eq!(
            candidates,
            Vec::new(),
            "unrelated released audit history must not seed a hook history walk"
        );
        assert!(
            evidence_read(super::ReservationEvidenceScope::LiveConstraints {
                invoking_worktree: released.actor().worktree,
            })
            .includes(released, &reservations, &ordering)?,
            "the caller's released proof must stay current for lost-evidence alerts"
        );
        assert!(
            !super::TargetIntegrationReachability::candidate_ancestors(
                &reservations,
                &ordering,
                &selected,
                super::EdgeCandidates::Excluded,
                &evidence_read(super::ReservationEvidenceScope::AllRetained),
            )?
            .is_empty(),
            "direct reads still revalidate released history"
        );
        Ok(())
    }

    #[test]
    fn merge_partition_indexes_unrelated_first_components() -> Result<(), Box<dyn std::error::Error>>
    {
        let [claim, _] = checkpoint_events()?;
        let mut claim = serde_json::to_value(claim)?;
        claim["scopes"] = json!(
            (0..128)
                .map(|index| json!({"path":format!("module_{index}/held.rs"), "kind":"file"}))
                .collect::<Vec<_>>()
        );
        let mut sibling = claim.clone();
        sibling["reservation_id"] = json!(ReservationId::new());
        sibling["projection_generation"] = json!(2);
        sibling["scopes"] = json!([{"path":"sibling/held.rs","kind":"file"}]);
        let reservations = RetainedReservationSet::replay(&[
            serde_json::from_value(claim)?,
            serde_json::from_value(sibling)?,
        ])?;
        let reservation = reservations.iter().next().ok_or("claim")?;
        let snapshot = RepositorySnapshot::new(
            IntegrationTarget::from_branch_argument("main")?,
            BTreeMap::new(),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            crate::edge::CrossTargetPredecessorEvidence::default(),
        );
        let mut extent = serde_json::to_value(later_work_extent("src/later.rs")?)?;
        extent["scopes"] = json!(
            (0..128)
                .map(|index| json!({"path":format!("other_{index}/changed.rs"), "kind":"file"}))
                .collect::<Vec<_>>()
        );
        let extent: MergeExtent = serde_json::from_value(extent)?;
        let counter = crate::test_work::WorkCounter::start();
        let partition =
            super::reservation_merge_extent(reservation, &reservations, &snapshot, &extent);
        let counts = counter.finish();
        assert_eq!(partition, extent, "unclaimed work remains protected");
        assert!(
            counts.scope_comparisons <= 256,
            "unrelated roots must not be compared: {counts:?}"
        );
        Ok(())
    }

    #[test]
    fn merge_extent_observations_run_concurrently_in_holder_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let [claim, _] = checkpoint_events()?;
        let mut events = Vec::new();
        let mut ids = Vec::new();
        for index in 0..3 {
            let mut event = serde_json::to_value(&claim)?;
            let id = ReservationId::new();
            event["reservation_id"] = json!(id);
            event["actor"]["worktree"] = json!(crate::ids::WorktreeId::new());
            event["projection_generation"] = json!(index + 1);
            events.push(serde_json::from_value::<JournalEvent>(event)?);
            ids.push(id);
        }
        // A sibling must share its holder's observation, without spawning a fourth observer.
        let mut sibling = serde_json::to_value(&events[0])?;
        let sibling_id = ReservationId::new();
        sibling["reservation_id"] = json!(sibling_id);
        sibling["projection_generation"] = json!(4);
        events.push(serde_json::from_value(sibling)?);
        let reservations = RetainedReservationSet::replay(&events)?;
        let snapshot = crate::edge::RepositorySnapshot::new(
            IntegrationTarget::from_branch_argument("main")?,
            BTreeMap::new(),
            std::collections::HashMap::new(),
            Vec::new(),
            Vec::new(),
            crate::edge::CrossTargetPredecessorEvidence::default(),
        );
        let extent = later_work_extent("src/later.rs")?;
        let expected_extent = extent.clone();
        let barrier = std::sync::Barrier::new(3);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut cost = super::MergeExtentGitCost::default();
            let result = super::derive_merge_extents_with_observer(
                &reservations,
                &snapshot,
                &[],
                &mut cost,
                |_, _, _, _, cost| {
                    barrier.wait();
                    cost.worktree_status_queries += 1;
                    cost.path_queries += 2;
                    Ok(super::HolderMergeProtection {
                        extent:    extent.clone(),
                        left_work: HashMap::new(),
                    })
                },
                |_| {},
            );
            let _ = sender.send((result, cost));
        });
        let (result, cost) = receiver.recv_timeout(std::time::Duration::from_millis(400))?;
        let reconciliation = result?;
        assert_eq!(cost.worktree_status_queries, 3);
        assert_eq!(cost.path_queries, 6);
        let groups = reconciliation
            .operations
            .iter()
            .map(|operation| {
                let JournalOperation::HolderMergeExtentObserved {
                    extent,
                    reservations,
                } = operation
                else {
                    return Err("expected a holder extent observation");
                };
                assert_eq!(extent, &expected_extent);
                Ok(reservations
                    .as_slice()
                    .iter()
                    .map(|reservation| reservation.reservation_id)
                    .collect::<Vec<_>>())
            })
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            groups,
            [vec![ids[0], sibling_id], vec![ids[1]], vec![ids[2]]]
        );
        assert_eq!(reconciliation.observed_by_holder.len(), 3);
        Ok(())
    }

    #[test]
    fn a_pass_limits_the_holders_it_reads_at_one_time() -> Result<(), Box<dyn std::error::Error>> {
        let holder_count = 3 * CONCURRENT_HOLDER_OBSERVATIONS;
        let events = (1..)
            .take(holder_count)
            .map(|generation| foreign_claim(generation, "src", ScopeKind::Tree))
            .collect::<Result<Vec<_>, _>>()?;
        let reservations = RetainedReservationSet::replay(&events)?;
        let snapshot = RepositorySnapshot::new(
            IntegrationTarget::from_branch_argument("main")?,
            BTreeMap::new(),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            crate::edge::CrossTargetPredecessorEvidence::default(),
        );
        let extent = later_work_extent("src/later.rs")?;
        let active = AtomicUsize::new(0);
        let highest = AtomicUsize::new(0);
        let mut cost = super::MergeExtentGitCost::default();
        let observed = super::observe_holder_merge_extents(
            &reservations,
            &snapshot,
            &[],
            &mut cost,
            &|_: &Reservation,
              _: &RetainedReservationSet,
              _: &RepositorySnapshot,
              _: &[JournalOperation],
              cost: &mut super::MergeExtentGitCost| {
                highest.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(2));
                active.fetch_sub(1, Ordering::SeqCst);
                cost.worktree_status_queries += 1;
                Ok(super::HolderMergeProtection {
                    extent:    extent.clone(),
                    left_work: HashMap::new(),
                })
            },
        );
        assert_eq!(observed.len(), holder_count);
        assert_eq!(cost.worktree_status_queries, u64::try_from(holder_count)?);
        assert!(highest.into_inner() <= CONCURRENT_HOLDER_OBSERVATIONS);
        Ok(())
    }

    /// The state of each reservation in a [`MergeExtentComparisonFixture`].
    enum ComparedReservationState {
        Active,
        Outstanding(IntegrationEvidenceStatus),
    }

    impl ComparedReservationState {
        fn evidence(&self, tip: &GitObjectId) -> RepositoryReservationEvidence {
            match self {
                Self::Active => RepositoryReservationEvidence::Active,
                Self::Outstanding(integration_status) => {
                    RepositoryReservationEvidence::Outstanding {
                        protected_tip:      tip.clone().into(),
                        integration_status: integration_status.clone(),
                    }
                },
            }
        }
    }

    /// Real Git inputs for comparing serial and concurrent holder observations.
    struct MergeExtentComparisonFixture {
        worktree:     TempDir,
        events:       Vec<JournalEvent>,
        reservations: RetainedReservationSet,
        snapshot:     RepositorySnapshot,
    }

    fn merge_extent_comparison_fixture(
        reservation_state: &ComparedReservationState,
    ) -> Result<MergeExtentComparisonFixture, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let git = |arguments: &[&str]| -> Result<String, Box<dyn std::error::Error>> {
            let output = fixtures::fixture_git_command()
                .args(arguments)
                .current_dir(root)
                .bounded_output()?;
            assert!(output.status.success(), "{output:?}");
            Ok(String::from_utf8(output.stdout)?.trim().to_owned())
        };
        git(&["init", "--quiet", "--initial-branch=main"])?;
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "base",
        ])?;
        let base = git(&["rev-parse", "HEAD"])?.parse::<GitObjectId>()?;
        std::fs::write(root.join("committed.rs"), "committed work\n")?;
        git(&["add", "committed.rs"])?;
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "holder work",
        ])?;
        let head = git(&["rev-parse", "HEAD"])?.parse::<GitObjectId>()?;
        std::fs::write(root.join("dirty.rs"), "dirty work\n")?;
        let main = IntegrationTarget::from_branch_argument("main")?;
        let other = IntegrationTarget::from_branch_argument("other")?;
        let [claim, _] = checkpoint_events()?;
        let mut events = Vec::new();
        let mut facts = Vec::new();
        let mut recorded_targets = HashMap::new();
        for index in 0..3 {
            let id = ReservationId::new();
            let mut event = serde_json::to_value(&claim)?;
            event["reservation_id"] = json!(id);
            event["projection_generation"] = json!(index + 1);
            event["worktree_root"] = json!(if index == 2 {
                root.join("unavailable")
            } else {
                root.to_path_buf()
            });
            if index == 2 {
                event["actor"]["worktree"] = json!(crate::ids::WorktreeId::new());
            }
            events.push(serde_json::from_value::<JournalEvent>(event)?);
            recorded_targets.insert(
                id,
                if index == 1 {
                    other.clone()
                } else {
                    main.clone()
                },
            );
            facts.push(RepositoryReservationSnapshot {
                reservation_id:    id,
                worktree_liveness: if index == 2 {
                    WorktreeLiveness::Unavailable
                } else {
                    WorktreeLiveness::Live
                },
                worktree_head:     WorktreeHead::Resolved(head.clone()),
                evidence:          reservation_state.evidence(&head),
            });
        }
        let reservations = RetainedReservationSet::replay(&events)?;
        let snapshot = RepositorySnapshot::new(
            main.clone(),
            BTreeMap::from([
                (main, TargetObservation::Resolved(base)),
                (other, TargetObservation::Resolved(head)),
            ]),
            recorded_targets,
            facts,
            Vec::new(),
            crate::edge::CrossTargetPredecessorEvidence::default(),
        );
        Ok(MergeExtentComparisonFixture {
            worktree: directory,
            events,
            reservations,
            snapshot,
        })
    }

    fn serial_merge_extent_reference(
        reservations: &RetainedReservationSet,
        snapshot: &RepositorySnapshot,
    ) -> Result<
        (super::MergeExtentReconciliation, super::MergeExtentGitCost),
        Box<dyn std::error::Error>,
    > {
        // This reference invokes the real observer serially, with the same accumulated counter.
        // Each fixture reservation has a distinct (worktree, target), so none may be deduplicated.
        let repository = crate::git::RepositorySnapshot::discover(
            reservations
                .iter()
                .next()
                .ok_or("fixture has no holders")?
                .worktree_root()
                .as_ref(),
        )?;
        let mut serial_cost = super::MergeExtentGitCost::default();
        let mut serial_operations = Vec::new();
        let mut serial_observed = HashMap::new();
        let mut serial_unread = super::UnreadHolders::new();
        for reservation in reservations.iter() {
            let key = (
                reservation.actor().worktree,
                snapshot.recorded_target(reservation.id()).clone(),
            );
            let observed = super::observe_merge_extent(
                &repository,
                reservation,
                reservations,
                snapshot,
                &[],
                HolderStatusRead::Complete,
                &mut serial_cost,
            );
            let extent = match observed {
                Ok(extent) => {
                    serial_observed.insert(key, extent.clone());
                    extent
                },
                Err(failure) => {
                    let extent = reservation.merge_extent().unavailable(failure.text());
                    if let super::HolderReadFailure::NotRead(failure) = failure {
                        serial_unread.insert(key, failure);
                    }
                    extent
                },
            };
            serial_operations.push(JournalOperation::HolderMergeExtentObserved {
                extent,
                reservations: ObservedReservation {
                    reservation_id: reservation.id(),
                    run_status:     reservation.run_status(),
                }
                .into(),
            });
        }
        Ok((
            super::MergeExtentReconciliation {
                operations:            serial_operations,
                observed_by_holder:    serial_observed,
                unread_by_holder:      serial_unread,
                unavailable_by_holder: HashMap::new(),
            },
            serial_cost,
        ))
    }

    /// The claim event of another worktree.
    fn foreign_claim(
        generation: u64,
        path: &str,
        kind: ScopeKind,
    ) -> Result<JournalEvent, serde_json::Error> {
        let [claim, _] = checkpoint_events()?;
        let mut event = serde_json::to_value(&claim)?;
        event["reservation_id"] = json!(ReservationId::new());
        event["actor"]["worktree"] = json!(WorktreeId::new());
        event["projection_generation"] = json!(generation);
        event["scopes"] = json!([{"path": path, "kind": kind}]);
        serde_json::from_value(event)
    }

    /// `MAXIMUM_HEAD_LOOKUPS` and `MAXIMUM_STATUS_PATHSPECS` of the `git` module count files, so a
    /// file that has two claims counts one time.
    #[test]
    fn a_file_with_many_claims_is_judged_once() -> Result<(), Box<dyn std::error::Error>> {
        let mut events = vec![
            foreign_claim(1, "shared.rs", ScopeKind::File)?,
            foreign_claim(2, "shared.rs", ScopeKind::File)?,
            foreign_claim(3, "other.rs", ScopeKind::File)?,
        ];
        let holder = events.first().ok_or("no claim")?.actor.worktree;
        let acting = ["acting.rs".parse()?, "shared.rs".parse()?];
        let judged = |events: &[JournalEvent], holder| -> Result<_, Box<dyn std::error::Error>> {
            let reservations = RetainedReservationSet::replay(events)?;
            let mut read = holder_read_in_worktree(&acting, &reservations, holder);
            if let ForeignHolderRead::Judged(files) = &mut read {
                files.sort_by_cached_key(ToString::to_string);
            }
            Ok(read)
        };
        let every_file = ForeignHolderRead::Judged(vec![
            "acting.rs".parse()?,
            "other.rs".parse()?,
            "shared.rs".parse()?,
        ]);
        assert_eq!(judged(&events, holder)?, every_file);

        let tree = foreign_claim(4, "src", ScopeKind::Tree)?;
        let tree_holder = tree.actor.worktree;
        events.push(tree);
        assert_eq!(judged(&events, tree_holder)?, every_file);
        assert_eq!(judged(&events, holder)?, ForeignHolderRead::Complete);
        Ok(())
    }

    /// A repository with one active reservation and one changed file outside its scope.
    pub(crate) struct ChangedFileFixture {
        directory:                 TempDir,
        pub(crate) reservation_id: ReservationId,
    }

    impl ChangedFileFixture {
        /// The changed file. No claim holds it.
        pub(crate) const CHANGED_FILE: &str = "changed.txt";
        /// The file that the active reservation holds.
        const CLAIMED_FILE: &str = "claimed.txt";
        /// A file that the fixture does not create. No claim holds it.
        pub(crate) const NEW_FILE: &str = "new.txt";

        /// Reconcile the change one time, then store a checkpoint of the complete journal.
        pub(crate) fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let directory = drift_repository()?;
            let root = directory.path();
            let worktree_context = WorktreeContext::discover(root)?;
            let worktree = ledger::worktree_identity(&worktree_context)?;
            let run = CoordinationRunId::new();
            let reservation_id =
                append_file_claim(root, worktree.id, run, Self::CLAIMED_FILE, "main", None)?;
            worktree_context.publish_coordination_run_marker(worktree.id, run)?;
            std::fs::write(root.join(Self::CHANGED_FILE), "changed content\n")?;
            assert!(matches!(
                super::reconcile_for_drift(root, |_, _, _| ((), ForeignHolderRead::Complete)),
                Ok(Enrollment::Enrolled(_))
            ));
            Ledger::open(root)?.write_replay_checkpoint_for_test()?;
            Ok(Self {
                directory,
                reservation_id,
            })
        }

        pub(crate) fn root(&self) -> &Path { self.directory.path() }

        /// Append a claim of `path` for a new run in a new worktree.
        pub(crate) fn append_foreign_file_claim(
            &self,
            path: &str,
        ) -> Result<ReservationId, Box<dyn std::error::Error>> {
            append_file_claim(
                self.root(),
                WorktreeId::new(),
                CoordinationRunId::new(),
                path,
                "main",
                None,
            )
        }
    }

    fn drift_repository() -> Result<TempDir, Box<dyn Error>> {
        let directory =
            fixtures::copy_git_repository_seed("drift-changed-file", build_changed_file_seed);
        let root = directory.path();
        Ledger::initialize(root)?;
        BerthConfig::exclude_from_git(&root.join(".git"))?;
        Ok(directory)
    }

    fn build_changed_file_seed(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
        fixture_git(root, &["init", "--quiet", "--initial-branch=main"])?;
        fixture_git(root, &["config", "user.name", "Drift Test"])?;
        fixture_git(root, &["config", "user.email", "drift@example.com"])?;
        std::fs::write(root.join(ChangedFileFixture::CLAIMED_FILE), "claimed\n")?;
        std::fs::write(root.join(ChangedFileFixture::CHANGED_FILE), "original\n")?;
        fixture_git(root, &["add", "."])?;
        fixture_git(root, &["commit", "--quiet", "-m", "initial"])?;
        Ok(())
    }

    /// Append a claim with a separate ledger handle, as another process does.
    fn append_file_claim(
        root: &Path,
        worktree: WorktreeId,
        run: CoordinationRunId,
        path: &str,
        branch: &str,
        target: Option<IntegrationTarget>,
    ) -> Result<ReservationId, Box<dyn std::error::Error>> {
        let reservation_id = ReservationId::new();
        let head = git::head_object_id(root)?;
        let worktree_root = root.canonicalize()?;
        let context = WorktreeContext::discover(root)?;
        let full_ref = format!("refs/heads/{branch}");
        let target = target.map(|target| json!({"target": target, "source": "claim_argument"}));
        let claim: JournalOperation = serde_json::from_value(json!({
            "op": "claim",
            "reservation_id": reservation_id,
            "scopes": [{"path": path, "kind": "file"}],
            "source": {"kind": "explicit"},
            "purpose": {"kind": "not_provided_by_caller"},
            "trunk_at_claim": head,
            "target": target,
            "head_snapshot": {"kind": "branch", "full_ref": full_ref, "head": head},
            "phase_start_head": head,
            "worktree_root": worktree_root,
            "worktree_administrative_locator": context.administrative_locator(),
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": "presented"
        }))?;
        let outcome = Ledger::open(root)?.transact(worktree, run, |_| {
            TransactionValidation::<()>::Append(Box::new(claim.clone()))
        })?;
        assert!(matches!(outcome, LedgerTransactionOutcome::Appended { .. }));
        Ok(reservation_id)
    }

    #[test]
    fn bash_drift_reuses_orphan_history_until_either_tip_moves() -> Result<(), Box<dyn Error>> {
        let directory = drift_repository()?;
        let root = directory.path();
        let parent = TempDir::new()?;
        let orphan = parent.path().join("orphan");
        fixture_git(root, &["branch", "integration"])?;
        fixture_git(
            root,
            &[
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("-b"),
                OsStr::new("orphan"),
                orphan.as_os_str(),
            ],
        )?;
        let context = WorktreeContext::discover(&orphan)?;
        let worktree = ledger::worktree_identity(&context)?;
        let id = append_file_claim(
            &orphan,
            worktree.id,
            CoordinationRunId::new(),
            ChangedFileFixture::CLAIMED_FILE,
            "orphan",
            Some(IntegrationTarget::from_branch_argument("integration")?),
        )?;
        let pass = || -> Result<_, Box<dyn Error>> {
            let work = WorkCounter::start();
            let Enrollment::Enrolled(preflight) =
                super::reconcile_for_drift(root, |_, _, _| ((), ForeignHolderRead::Complete))?
            else {
                return Err("expected an enrolled repository".into());
            };
            let report = preflight.report;
            let reservation = report.journal_snapshot.reservations().reservation(id)?;
            assert!(matches!(
                reservation.lifecycle(),
                ReservationLifecycle::Active
            ));
            Ok((report, work.finish().history_reads))
        };

        // Record a clean holder at the target before its branch advances.
        pass()?;
        std::fs::write(orphan.join(ChangedFileFixture::CLAIMED_FILE), "landed\n")?;
        fixture_git(&orphan, &["commit", "-am", "landed"])?;
        fixture_git(&orphan, &["checkout", "-B", "integration"])?;
        fixture_git(
            &orphan,
            &["commit", "--allow-empty", "-m", "advance target"],
        )?;
        std::fs::remove_dir_all(&orphan)?;
        fixture_git(root, &["worktree", "prune", "--expire", "now"])?;

        let check = |reads: usize| -> Result<(), Box<dyn Error>> {
            let (report, history_reads) = pass()?;
            let target = report.repository_snapshot.recorded_target(id);
            assert!(matches!(
                report.covers.decision(target),
                CoverState::Missing(CoverCause::NoCheckout)
            ));
            assert_eq!(history_reads, reads);
            Ok(())
        };
        check(1)?;
        check(0)?;
        fixture_git(root, &["checkout", "integration"])?;
        fixture_git(root, &["commit", "--allow-empty", "-m", "move target"])?;
        fixture_git(root, &["checkout", "main"])?;
        check(1)?;

        fixture_git(root, &["checkout", "orphan"])?;
        std::fs::write(root.join(ChangedFileFixture::CHANGED_FILE), "unmerged\n")?;
        fixture_git(root, &["commit", "-am", "new orphan work"])?;
        fixture_git(root, &["checkout", "main"])?;
        let (report, _) = pass()?;
        let reservation = report.journal_snapshot.reservations().reservation(id)?;
        let ReservationProtection::Protected(scopes) = reservation.merge_extent().protection()
        else {
            return Err("expected protection for the new orphan work".into());
        };
        let changed = ChangedFileFixture::CHANGED_FILE.parse()?;
        assert!(scopes.as_slice().iter().any(|scope| scope.path == changed));
        Ok(())
    }

    /// Another process claims a file after this call reads the reservations. The reconciliation
    /// then prepares again, and that preparation must judge the file in each other worktree.
    #[test]
    fn a_claim_during_a_drift_call_adds_its_file_to_the_judged_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = ChangedFileFixture::new()?;
        std::fs::write(fixture.root().join(ChangedFileFixture::NEW_FILE), "new\n")?;
        let directory = tempfile::tempdir()?;
        let acting = directory.path().join("acting");
        fixture_git(
            fixture.root(),
            &[
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--quiet"),
                OsStr::new("--detach"),
                acting.as_os_str(),
            ],
        )?;

        let Enrollment::Enrolled(preflight) = super::reconcile_for_drift(&acting, |_, _, _| {
            let foreign_claim = fixture
                .append_foreign_file_claim(ChangedFileFixture::NEW_FILE)
                .map_err(|error| error.to_string());
            (foreign_claim, ForeignHolderRead::Judged(Vec::new()))
        })?
        else {
            return Err("the fixture repository should stay enrolled".into());
        };
        preflight.observation?;

        let events = Ledger::open(fixture.root())?.journal_events_for_test()?;
        let new_file = ChangedFileFixture::NEW_FILE.parse()?;
        assert!(
            events.iter().any(|event| matches!(
                &event.operation,
                JournalOperation::HolderMergeExtentObserved {
                    extent: MergeExtent::Protected { scopes, .. },
                    ..
                } if scopes.as_slice().iter().any(|scope| scope.path == new_file)
            )),
            "the changed file of the other worktree should be recorded: {events:?}"
        );
        Ok(())
    }

    /// The number of complete status reads that each set of judged files needs in one holder.
    #[test]
    fn a_recorded_extent_answers_for_an_unlanded_holder_with_only_known_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let integrated = IntegrationEvidenceStatus::Integrated {
            trunk_oid: TRUNK.parse()?,
            proof:     IntegrationProof::default(),
            witness:   IntegrationWitness::default(),
        };
        for (reservation_state, landed) in [
            (ComparedReservationState::Active, 0),
            (
                ComparedReservationState::Outstanding(IntegrationEvidenceStatus::NotIntegrated),
                0,
            ),
            (ComparedReservationState::Outstanding(integrated), 1),
        ] {
            let MergeExtentComparisonFixture {
                worktree,
                mut events,
                reservations,
                snapshot,
            } = merge_extent_comparison_fixture(&reservation_state)?;
            let (serial, _) = serial_merge_extent_reference(&reservations, &snapshot)?;
            // The claim of the third worktree holds a folder.
            events.truncate(2);
            events.push(journal_event(
                3,
                &serde_json::to_value(serial.operations.first().ok_or("no operation")?)?,
            )?);
            let reservations = RetainedReservationSet::replay(&events)?;
            let reservation = reservations.iter().next().ok_or("no holder")?;
            let folder = tempfile::tempdir()?;
            let acting = folder.path().join("acting");
            let added = fixtures::fixture_git_command()
                .args(["worktree", "add", "--quiet", "--detach"])
                .arg(&acting)
                .current_dir(worktree.path())
                .bounded_output()?;
            assert!(added.status.success(), "{added:?}");
            let acting = crate::git::RepositorySnapshot::discover(&acting)?;
            std::fs::write(worktree.path().join("unrecorded.rs"), "later work\n")?;
            // One answer of the drift call serves every preparation of the reconciliation.
            let complete_reads = |acting_files: &[&str], reservations: &RetainedReservationSet| {
                let files = acting_files
                    .iter()
                    .map(|path| path.parse())
                    .collect::<Result<Vec<_>, _>>()?;
                let read = OnceLock::from(ForeignHolderRead::Judged(files));
                let mut cost = super::MergeExtentGitCost::default();
                super::observe_merge_extent(
                    &acting,
                    reservation,
                    reservations,
                    &snapshot,
                    &[],
                    HolderStatusRead::JudgedFiles(&read),
                    &mut cost,
                )
                .map_err(|failure| failure.text())?;
                Ok::<_, Box<dyn std::error::Error>>(cost.worktree_status_queries)
            };
            assert_eq!(complete_reads(&[], &reservations)?, landed, "no file");
            assert_eq!(complete_reads(&["dirty.rs"], &reservations)?, landed);
            assert_eq!(complete_reads(&["unrecorded.rs"], &reservations)?, 1);
            for (path, kind, expected) in [
                ("dirty.rs", ScopeKind::File, landed),
                ("missing.rs", ScopeKind::File, landed),
                ("unrecorded.rs", ScopeKind::File, 1),
                ("src", ScopeKind::Tree, 1),
            ] {
                let mut events = events.clone();
                events.push(foreign_claim(4, path, kind)?);
                let reservations = RetainedReservationSet::replay(&events)?;
                assert_eq!(complete_reads(&[], &reservations)?, expected, "{path}");
            }
        }
        Ok(())
    }

    #[test]
    fn concurrent_merge_extents_match_serial_targets_and_unavailable_holder()
    -> Result<(), Box<dyn std::error::Error>> {
        let MergeExtentComparisonFixture {
            worktree: _worktree,
            reservations,
            snapshot,
            ..
        } = merge_extent_comparison_fixture(&ComparedReservationState::Active)?;
        let (serial, serial_cost) = serial_merge_extent_reference(&reservations, &snapshot)?;
        assert_eq!(
            serial.observed_by_holder.len(),
            2,
            "the missing checkout must fail observation"
        );
        assert_eq!(serial_cost.worktree_status_queries, 3);
        assert!(
            serial_cost.path_queries > 0,
            "exercise real branch path queries"
        );
        let repository = crate::git::RepositorySnapshot::discover(
            reservations
                .iter()
                .next()
                .ok_or("fixture has no holders")?
                .worktree_root()
                .as_ref(),
        )?;
        let calls = std::sync::Mutex::new(Vec::new());
        let mut concurrent_cost = super::MergeExtentGitCost::default();
        let concurrent = super::derive_merge_extents_with_observer(
            &reservations,
            &snapshot,
            &[],
            &mut concurrent_cost,
            |reservation, reservations, snapshot, planned, cost| {
                calls
                    .lock()
                    .map_err(|_| {
                        super::HolderReadFailure::NotRead(super::FailedGitRead::Diagnostic(
                            "observer call mutex poisoned".to_owned(),
                        ))
                    })?
                    .push(reservation.id());
                super::observe_merge_extent(
                    &repository,
                    reservation,
                    reservations,
                    snapshot,
                    planned,
                    HolderStatusRead::Complete,
                    cost,
                )
                .map(|extent| super::HolderMergeProtection {
                    extent,
                    left_work: HashMap::new(),
                })
            },
            |observations| {
                super::reject_moved_holders(&repository, &reservations, &[], observations);
            },
        )?;
        let mut calls = calls
            .into_inner()
            .map_err(|_| "observer call mutex poisoned")?;
        calls.sort();
        let mut ids = reservations.iter().map(Reservation::id).collect::<Vec<_>>();
        ids.sort();
        assert_eq!(
            calls, ids,
            "observe both targets on the shared worktree and the unavailable holder exactly once"
        );
        assert_eq!(
            serde_json::to_value(&concurrent.operations)?,
            serde_json::to_value(&serial.operations)?,
            "journal order and retained failure evidence"
        );
        assert_eq!(concurrent.observed_by_holder, serial.observed_by_holder);
        assert_eq!(concurrent.unread_by_holder, serial.unread_by_holder);
        assert_eq!(
            concurrent_cost.worktree_status_queries,
            serial_cost.worktree_status_queries
        );
        assert_eq!(concurrent_cost.path_queries, serial_cost.path_queries);
        Ok(())
    }

    #[test]
    fn a_holder_that_commits_during_the_pass_is_unread() -> Result<(), Box<dyn std::error::Error>> {
        let MergeExtentComparisonFixture {
            worktree,
            reservations,
            snapshot,
            ..
        } = merge_extent_comparison_fixture(&ComparedReservationState::Active)?;
        let repository = crate::git::RepositorySnapshot::discover(worktree.path())?;
        let reconciliation = super::derive_merge_extents_with_observer(
            &reservations,
            &snapshot,
            &[],
            &mut super::MergeExtentGitCost::default(),
            |reservation, reservations, snapshot, planned, cost| {
                super::observe_merge_extent(
                    &repository,
                    reservation,
                    reservations,
                    snapshot,
                    planned,
                    HolderStatusRead::Complete,
                    cost,
                )
                .map(|extent| super::HolderMergeProtection {
                    extent,
                    left_work: HashMap::new(),
                })
            },
            |observations| {
                let committed = fixtures::fixture_git_command()
                    .args([
                        "-c",
                        "user.name=Test",
                        "-c",
                        "user.email=test@example.invalid",
                    ])
                    .args(["commit", "--quiet", "--allow-empty", "-m", "later work"])
                    .current_dir(worktree.path())
                    .bounded_output();
                assert!(committed.is_ok_and(|output| output.status.success()));
                super::reject_moved_holders(&repository, &reservations, &[], observations);
            },
        )?;
        let moved = MergeExtent::holder_moved(
            reservations
                .iter()
                .next()
                .ok_or("fixture has no holders")?
                .worktree_root(),
        );

        assert!(reconciliation.observed_by_holder.is_empty());
        assert_eq!(
            reconciliation
                .unread_by_holder
                .values()
                .filter(|failure| failure.to_string() == moved)
                .count(),
            2,
            "both targets of the worktree that moved"
        );
        Ok(())
    }

    #[test]
    fn a_live_holder_without_a_head_is_unread() -> Result<(), Box<dyn std::error::Error>> {
        let MergeExtentComparisonFixture {
            worktree,
            reservations,
            snapshot,
            ..
        } = merge_extent_comparison_fixture(&ComparedReservationState::Active)?;
        let repository = crate::git::RepositorySnapshot::discover(worktree.path())?;
        let holder = reservations.iter().next().ok_or("fixture has no holders")?;
        let JudgedTargetTip::Resolved(trunk) = snapshot.target_for(holder.id()) else {
            return Err("fixture has no target commit".into());
        };
        let main = snapshot.recorded_target(holder.id()).clone();
        let mut facts = snapshot.reservation(holder.id())?.clone();
        facts.worktree_head = WorktreeHead::Unavailable;
        let snapshot = RepositorySnapshot::new(
            main.clone(),
            BTreeMap::from([(main.clone(), TargetObservation::Resolved(trunk.clone()))]),
            HashMap::from([(holder.id(), main)]),
            vec![facts],
            Vec::new(),
            CrossTargetPredecessorEvidence::default(),
        );

        assert!(matches!(
            super::observe_merge_extent(
                &repository,
                holder,
                &reservations,
                &snapshot,
                &[],
                HolderStatusRead::Complete,
                &mut super::MergeExtentGitCost::default(),
            ),
            Err(super::HolderReadFailure::NotRead(failure))
                if failure.to_string().contains("git worktree list returned no usable HEAD")
        ));
        Ok(())
    }

    #[test]
    fn rewrite_target_tips_are_resolved_once_per_distinct_branch()
    -> Result<(), Box<dyn std::error::Error>> {
        let integration = IntegrationTarget::from_branch_argument("integration")?;
        let other = IntegrationTarget::from_branch_argument("other")?;
        let integration_tip = TRUNK.parse::<GitObjectId>()?;
        let other_tip = TIP.parse::<GitObjectId>()?;
        let mut judgments = BTreeMap::new();
        let mut existence_checks = 0;
        for _ in 0..2 {
            let judgment = rewrite_target_judgment(&mut judgments, &integration, |target| {
                existence_checks += 1;
                Ok::<_, ()>(target.clone())
            });
            assert!(
                matches!(judgment, RewriteTargetJudgment::Available(target) if target == &integration)
            );
        }
        let mut tips = BTreeMap::<_, Result<GitObjectId, ()>>::new();
        let mut calls = 0;
        assert_eq!(
            rewrite_target_tip(&mut tips, &integration, &mut calls, |_| {
                Ok(integration_tip.clone())
            }),
            &Ok(integration_tip.clone())
        );
        assert_eq!(
            rewrite_target_tip(&mut tips, &integration, &mut calls, |_| Err(())),
            &Ok(integration_tip)
        );
        assert_eq!(
            rewrite_target_tip(&mut tips, &other, &mut calls, |_| Ok(other_tip.clone())),
            &Ok(other_tip)
        );
        assert_eq!(calls, 2);
        assert_eq!(existence_checks, 1);
        let repository_trunk = IntegrationTarget::from_branch_argument("main")?;
        assert!(!tips.contains_key(&repository_trunk));
        Ok(())
    }

    #[test]
    fn missing_rewrite_target_resolves_the_trunk_tip_once() -> Result<(), Box<dyn std::error::Error>>
    {
        let repository = tempfile::tempdir()?;
        let initialized = fixtures::fixture_git_command()
            .args(["init", "--quiet"])
            .current_dir(repository.path())
            .bounded_output()?;
        assert!(initialized.status.success());
        let integration = IntegrationTarget::from_branch_argument("integration")?;
        let repository_trunk = IntegrationTarget::from_branch_argument("main")?;
        let mut judgments = BTreeMap::new();
        let mut existence_checks = 0;
        let trunk_tip = TRUNK.parse::<GitObjectId>()?;
        let mut tips = BTreeMap::<_, Result<GitObjectId, ()>>::new();
        let mut calls = 0;
        for _ in 0..2 {
            let judgment = rewrite_target_judgment(&mut judgments, &integration, |target| {
                existence_checks += 1;
                target
                    .judging_branch(repository.path(), &repository_trunk)
                    .map(|judgment| {
                        assert!(matches!(
                            judgment,
                            ReservationJudgingBranch::MissingTargetFallback(_)
                        ));
                        judgment.target().clone()
                    })
            });
            let RewriteTargetJudgment::Available(judging_target) = judgment else {
                return Err(std::io::Error::other("missing target must use trunk").into());
            };
            assert_eq!(
                rewrite_target_tip(&mut tips, judging_target, &mut calls, |_| {
                    Ok(trunk_tip.clone())
                }),
                &Ok(trunk_tip.clone())
            );
        }
        assert_eq!(calls, 1);
        assert_eq!(existence_checks, 1);
        assert!(!tips.contains_key(&integration));
        Ok(())
    }

    #[test]
    fn ancestry_precedes_candidate_and_current_trunk_inside_one_admitted_evaluation()
    -> Result<(), Box<dyn std::error::Error>> {
        let target = TRUNK.parse::<GitObjectId>()?;
        let candidate = TIP.parse::<GitObjectId>()?;
        let key = || ScopedPatchEvaluationKey {
            phase_start_head: candidate.clone(),
            protected_tip:    candidate.clone(),
            target_trunk:     target.clone(),
            scopes:           Vec::new(),
            destination:      ScopedPatchComparisonDestination::Trunk,
        };
        let mut budget = ReconciliationScopedPatchEvaluationBudget::default();
        let calls = RefCell::new(Vec::new());
        let observation = crate::reservation::observe_outstanding_integration_status(
            {
                calls.borrow_mut().push("ancestry");
                Reachability::NotAncestor
            },
            Reachability::Ancestor,
            &target,
            || {
                budget.evaluate(key(), || {
                    calls.borrow_mut().push("admitted");
                    super::evaluate_historical_then_current_trunk(
                        &target,
                        || {
                            calls.borrow_mut().push("candidate");
                            HistoricalIntegrationCandidateDiscovery::Nominated(candidate.clone())
                        },
                        |destination| {
                            calls.borrow_mut().push(if destination == &candidate {
                                "certify"
                            } else {
                                "current_trunk"
                            });
                            ScopedPatchComparison::Different
                        },
                    )
                })
            },
        );
        assert_eq!(
            *calls.borrow(),
            [
                "ancestry",
                "admitted",
                "candidate",
                "certify",
                "current_trunk"
            ]
        );
        assert!(matches!(
            observation,
            IntegrationEvidenceObservation::ScopedPatchComparison {
                status:     IntegrationEvidenceStatus::NotIntegrated,
                evaluation: ScopedPatchIntegrationEvaluation::Different,
            }
        ));
        assert_eq!(budget.evaluated_targets.len(), 1);
        let cached = budget.evaluate(key(), || {
            calls.borrow_mut().push("unexpected_duplicate");
            ScopedPatchIntegrationEvaluation::Unavailable
        });
        assert!(matches!(
            cached,
            ScopedPatchComparisonObservation::Observed(ScopedPatchIntegrationEvaluation::Different)
        ));
        let mut other = key();
        other.protected_tip = target.clone();
        let deferred = budget.evaluate(other, || {
            calls.borrow_mut().push("unexpected_second_subject");
            ScopedPatchIntegrationEvaluation::Unavailable
        });
        assert!(matches!(
            deferred,
            ScopedPatchComparisonObservation::Deferred
        ));
        assert_eq!(calls.borrow().len(), 5);
        Ok(())
    }

    #[test]
    fn historical_witness_is_cached_and_unavailable_history_keeps_negatives_retryable()
    -> Result<(), Box<dyn std::error::Error>> {
        let target = TRUNK.parse()?;
        let candidate: GitObjectId = TIP.parse()?;
        let certified = super::evaluate_historical_then_current_trunk(
            &target,
            || Discovery::Nominated(candidate.clone()),
            |destination| {
                assert_eq!(destination, &candidate);
                Comparison::Equivalent
            },
        );
        assert_eq!(
            certified,
            Evaluation::Equivalent(IntegrationWitness::Historical(candidate.into()))
        );
        let key = || super::ScopedPatchEvaluationKey {
            phase_start_head: target.clone(),
            protected_tip:    target.clone(),
            target_trunk:     target.clone(),
            scopes:           Vec::new(),
            destination:      ScopedPatchComparisonDestination::Trunk,
        };
        let mut budget = super::ReconciliationScopedPatchEvaluationBudget::default();
        let first = budget.evaluate(key(), || certified.clone());
        let reused = budget.evaluate(key(), || Evaluation::Unavailable);
        for observation in [first, reused] {
            let super::ScopedPatchComparisonObservation::Observed(evaluation) = observation else {
                return Err("identical subject should reuse admitted result".into());
            };
            assert_eq!(evaluation, certified);
        }
        let retryable = super::evaluate_historical_then_current_trunk(
            &target,
            || Discovery::Unavailable,
            |_| Comparison::Different,
        );
        assert_eq!(retryable, Evaluation::HistoricalEvidenceUnavailable);
        Ok(())
    }

    #[test]
    fn scoped_patch_budget_admits_one_subject_per_target() -> Result<(), Box<dyn std::error::Error>>
    {
        let first: GitObjectId = TRUNK.parse()?;
        let second: GitObjectId = TIP.parse()?;
        let key = |target: GitObjectId, tip: GitObjectId| ScopedPatchEvaluationKey {
            phase_start_head: first.clone(),
            protected_tip:    tip,
            target_trunk:     target,
            scopes:           Vec::new(),
            destination:      ScopedPatchComparisonDestination::Trunk,
        };
        let mut budget = ReconciliationScopedPatchEvaluationBudget::default();
        assert!(matches!(
            budget.evaluate(key(first.clone(), first.clone()), || Evaluation::Different),
            ScopedPatchComparisonObservation::Observed(Evaluation::Different)
        ));
        assert!(matches!(
            budget.evaluate(key(first.clone(), second.clone()), || Evaluation::Different),
            ScopedPatchComparisonObservation::Deferred
        ));
        assert!(matches!(
            budget.evaluate(key(second.clone(), second), || Evaluation::Different),
            ScopedPatchComparisonObservation::Observed(Evaluation::Different)
        ));
        assert_eq!(budget.evaluated_targets.len(), 2);
        Ok(())
    }

    #[test]
    fn a_missing_sibling_cannot_protect_committed_work() -> Result<(), Box<dyn Error>> {
        let directory = drift_repository()?;
        let repository = git::RepositorySnapshot::discover(directory.path())?;
        let retained = RetainedReservationSet::replay(&checkpoint_events()?)?;
        let id = RESERVATION_ID.parse()?;
        let mut extent = later_work_extent("other.rs")?;
        let MergeExtent::Protected { key, .. } = &mut extent else {
            return Err("expected a protected extent".into());
        };
        key.reservation_group = HolderMergeExtentCoverage::ReservationShares {
            reservation_ids: vec![id, ReservationId::new()],
        };
        assert!(super::needs_last_reservation(
            &repository,
            &retained,
            &extent,
            id,
            &[],
            "refs/heads/main".parse()?,
            &mut Vec::new(),
        ));
        Ok(())
    }

    #[test]
    fn settlement_selection() -> Result<(), Box<dyn std::error::Error>> {
        let empty_extent = MergeExtent::Empty {
            key: MergeExtentKey {
                left_branch:       None,
                reservation_group: HolderMergeExtentCoverage::FullHolder,
                trunk:             TRUNK.parse()?,
                head:              TIP.parse()?,
                working_tree:      WorkingTreeFingerprint {
                    tracked_paths:   Vec::new(),
                    untracked_paths: Vec::new(),
                },
            },
        };
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, checkpoint] = checkpoint_events()?;
        let actual_trunk = JudgedTargetTip::Resolved(TRUNK.parse()?);
        let other_trunk = JudgedTargetTip::Resolved(TIP.parse()?);
        let extent = later_work_extent("other/later.rs")?;
        let in_scope_extent = later_work_extent("src/later.rs")?;
        for proof in [
            IntegrationProof::ProtectedTipAncestor,
            IntegrationProof::ScopedPatchEquivalent,
        ] {
            let status = IntegrationEvidenceStatus::Integrated {
                trunk_oid: TRUNK.parse()?,
                proof,
                witness: IntegrationWitness::EvaluatedTrunk,
            };
            let integrated = integrated_evidence_event(&status)?;
            let events = [claim.clone(), checkpoint.clone(), integrated.clone()];
            let retained = RetainedReservationSet::replay(&events)?;
            let reservation = retained.reservation(reservation_id)?;
            let ReservationEvidenceState::Outstanding {
                integration_status, ..
            } = reservation.evidence_state()?
            else {
                return Err("the seeded proof must remain outstanding until settlement".into());
            };
            let disposition = match proof {
                IntegrationProof::ProtectedTipAncestor => ReleaseDisposition::Integrated,
                IntegrationProof::ScopedPatchEquivalent
                | IntegrationProof::RewrittenWitnessAncestor => {
                    ReleaseDisposition::RewrittenIntegration(RewrittenIntegrationTrunkCommit::from(
                        TRUNK.parse::<GitObjectId>()?,
                    ))
                },
            };
            assert_eq!(
                select_settlement(
                    reservation,
                    &integration_status,
                    &actual_trunk,
                    &empty_extent
                ),
                SettlementSelection::Release(disposition.clone())
            );
            let unavailable_extent = extent.unavailable("holder missing".to_owned());
            let expected_with_later_work = if proof == IntegrationProof::ProtectedTipAncestor {
                SettlementSelection::Release(disposition.clone())
            } else {
                SettlementSelection::Unchanged
            };
            assert_eq!(
                select_settlement(reservation, &integration_status, &actual_trunk, &extent),
                expected_with_later_work
            );
            for (trunk, extent) in [
                (&actual_trunk, &in_scope_extent),
                (&other_trunk, &empty_extent),
                (&actual_trunk, &unavailable_extent),
            ] {
                assert_eq!(
                    select_settlement(reservation, &integration_status, trunk, extent),
                    SettlementSelection::Unchanged
                );
            }
            assert_eq!(
                select_settlement(
                    reservation,
                    &IntegrationEvidenceStatus::NotIntegrated,
                    &actual_trunk,
                    &empty_extent
                ),
                SettlementSelection::Unchanged
            );
            assert_released_checkpoint_stays_settled(
                [claim.clone(), checkpoint.clone(), integrated],
                &disposition,
                &status,
                &actual_trunk,
                &empty_extent,
            )?;
        }
        Ok(())
    }

    fn assert_released_checkpoint_stays_settled(
        [claim, checkpoint, integrated]: [JournalEvent; 3],
        disposition: &ReleaseDisposition,
        status: &IntegrationEvidenceStatus,
        actual_trunk: &JudgedTargetTip,
        extent: &MergeExtent,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let release = journal_event(
            4,
            &json!({
                "op": "release", "reservation_id": RESERVATION_ID, "disposition": disposition,
            }),
        )?;
        let released = RetainedReservationSet::replay(&[claim, checkpoint, integrated, release])?;
        let reservation = released.reservation(RESERVATION_ID.parse()?)?;
        assert_eq!(
            select_settlement(reservation, status, actual_trunk, extent),
            SettlementSelection::Unchanged
        );
        assert!(
            matches!(reservation.evidence_state()?, ReservationEvidenceState::Released {
                integration_status, ..
            } if integration_status == *status)
        );
        Ok(())
    }

    #[test]
    fn settlement_preserves_historical_witness_only_for_actual_trunk()
    -> Result<(), Box<dyn std::error::Error>> {
        let empty_extent = MergeExtent::Empty {
            key: MergeExtentKey {
                left_branch:       None,
                reservation_group: HolderMergeExtentCoverage::FullHolder,
                trunk:             TRUNK.parse()?,
                head:              TIP.parse()?,
                working_tree:      WorkingTreeFingerprint {
                    tracked_paths:   Vec::new(),
                    untracked_paths: Vec::new(),
                },
            },
        };
        let retained = RetainedReservationSet::replay(&checkpoint_events()?)?;
        let reservation = retained.reservation(RESERVATION_ID.parse()?)?;
        let witness = RewrittenIntegrationTrunkCommit::from(
            "3333333333333333333333333333333333333333".parse::<GitObjectId>()?,
        );
        let evidence = IntegrationEvidenceStatus::Integrated {
            trunk_oid: TRUNK.parse()?,
            proof:     IntegrationProof::ScopedPatchEquivalent,
            witness:   IntegrationWitness::Historical(witness.clone()),
        };
        for (trunk, expected) in [
            (
                TRUNK,
                SettlementSelection::Release(ReleaseDisposition::RewrittenIntegration(witness)),
            ),
            (TIP, SettlementSelection::Unchanged),
        ] {
            assert_eq!(
                select_settlement(
                    reservation,
                    &evidence,
                    &JudgedTargetTip::Resolved(trunk.parse()?),
                    &empty_extent
                ),
                expected,
            );
        }
        Ok(())
    }

    #[test]
    fn rewrite_subject_races_retry_but_other_failures_do_not()
    -> Result<(), Box<dyn std::error::Error>> {
        let id = RESERVATION_ID.parse::<ReservationId>()?;
        let changed =
            |error: &ReconcileError| matches!(error, ReconcileError::RewriteSubjectChanged(_));
        let mut attempts = 0;
        super::retry_rewrite_reconciliation(
            || {
                attempts += 1;
                if attempts > 1 {
                    assert_eq!(PassReason::current(), PassReason::RewriteChanged);
                }
                if attempts < 3 {
                    Err(ReconcileError::RewriteSubjectChanged(id))
                } else {
                    Ok(())
                }
            },
            changed,
        )?;
        assert_eq!(attempts, 3);
        attempts = 0;
        let result = super::retry_rewrite_reconciliation::<(), _>(
            || {
                attempts += 1;
                Err(ReconcileError::UnexpectedDriftPreflightMutation(
                    "/repo/journal".into(),
                ))
            },
            changed,
        );
        assert_eq!(attempts, 1);
        assert_eq!(
            result.as_ref().err().map(ToString::to_string).as_deref(),
            Some("drift marker preflight unexpectedly appended a journal event at /repo/journal")
        );
        assert_eq!(
            ReconcileError::ConcurrentObservationWorkerPanicked("/repo".into()).to_string(),
            "concurrent drift observation worker panicked at /repo"
        );
        assert!(matches!(
            result,
            Err(ReconcileError::UnexpectedDriftPreflightMutation(_))
        ));
        Ok(())
    }

    #[test]
    fn persistent_rewrite_subject_races_report_contention() -> Result<(), Box<dyn std::error::Error>>
    {
        let id = RESERVATION_ID.parse::<ReservationId>()?;
        let mut attempts = 0;
        let result = super::retry_rewrite_reconciliation::<(), _>(
            || {
                attempts += 1;
                Err(ReconcileError::RewriteSubjectChanged(id))
            },
            |error| matches!(error, ReconcileError::RewriteSubjectChanged(_)),
        );
        assert_eq!(attempts, 3);
        let Err(error) = result else {
            return Err("persistent subject changes must remain retryable errors".into());
        };
        let output = serde_json::to_value(error.into_output(CommandVerb::Board))?;
        assert_eq!(output["status"], "contention");
        assert!(
            output["message"]
                .as_str()
                .is_some_and(|message| message.contains("retry"))
        );
        Ok(())
    }

    fn base_rewrite_marker(
        root: &Path,
        base: &str,
    ) -> Result<PendingBranchRewriteMarker, serde_json::Error> {
        let new = "3333333333333333333333333333333333333333";
        Ok(PendingBranchRewriteMarker {
            path:    root.join("pending-rewrite.json"),
            rewrite: serde_json::from_value(json!({
                "kind": "branch_rewrite",
                "pairs": [{"old": base, "new": new}],
                "new_tips": [new],
                "created_commits": [new],
                "worktree_administrative_directory": ".git",
            }))?,
        })
    }

    #[test]
    fn pending_rewrite_history_distinguishes_a_missing_start_from_an_unrelated_phase()
    -> Result<(), Box<dyn std::error::Error>> {
        let (directory, base, tip) = shared_checkpoint_repository()?;
        let root = directory.path();
        let marker = base_rewrite_marker(root, &base)?;
        let id = RESERVATION_ID.parse::<ReservationId>()?;
        let tip_text = tip.to_string();
        for start in [TRUNK, base.as_str(), tip_text.as_str()] {
            let events = checkpoint_events_for(start, &tip_text)?;
            let reservations = RetainedReservationSet::replay(&events)?;
            let reservation = reservations.reservation(id)?;
            let super::ReservationLifecycle::Outstanding { protected_tip } =
                reservation.lifecycle()
            else {
                return Err("the checkpoint must be outstanding".into());
            };
            let markers = std::slice::from_ref(&marker);
            let judgment_history = super::rewrite_judgment_history(root, markers, &reservations);
            let rewrite = super::PendingRewrite {
                judgment_history: &judgment_history,
                marker:           marker.clone(),
                histories:        Vec::new(),
                others:           super::OtherRewrites::around(markers, 0),
            };
            let mut preflight = super::RewriteReconciliationPreflight::default();
            if start == TRUNK {
                assert!(matches!(
                    rewrite.candidate(root, reservation, protected_tip, &mut preflight),
                    super::OutstandingRewriteCandidate::HistoryUnavailable(destinations)
                        if destinations == marker.rewrite.new_tips
                ));
            } else {
                // Git cannot start in this directory. The saved range must give the answer.
                let absent = root.join("absent");
                assert!(matches!(
                    rewrite.candidate(&absent, reservation, protected_tip, &mut preflight),
                    super::OutstandingRewriteCandidate::NotMapped
                ));
                let expected = if start == base {
                    HashSet::from([tip.clone()])
                } else {
                    HashSet::new()
                };
                assert_eq!(preflight.phase_commits[&id], expected);
            }
        }
        Ok(())
    }

    #[test]
    fn pending_rewrite_history_excludes_a_base_when_the_phase_start_is_missing()
    -> Result<(), Box<dyn std::error::Error>> {
        let (directory, base, tip) = shared_checkpoint_repository()?;
        let events = checkpoint_events_for(TRUNK, &tip.to_string())?;
        let reservations = RetainedReservationSet::replay(&events)?;
        let marker = base_rewrite_marker(directory.path(), &base)?;
        let unmoved = super::unmoved_rewritten_commits(
            directory.path(),
            &[marker],
            &reservations,
            &[],
            HashMap::new(),
            &mut HashMap::new(),
        );
        assert!(unmoved.is_empty(), "{unmoved:?}");
        Ok(())
    }

    #[test]
    fn deferred_rewrite_entry_follows_later_markers() -> Result<(), Box<dyn std::error::Error>> {
        let outstanding = RetainedReservationSet::replay(&checkpoint_events()?)?;
        let id = RESERVATION_ID.parse::<ReservationId>()?;
        let first = "3333333333333333333333333333333333333333";
        let second = "4444444444444444444444444444444444444444";
        let third = "5555555555555555555555555555555555555555";
        let branch_tip = "6666666666666666666666666666666666666666";
        let mut subject = super::DeferredRewriteIntegrationSubject {
            validation:     super::RewriteSubjectValidation::capture(outstanding.reservation(id)?),
            rewritten_tips: vec![first.parse()?],
        };
        for (old, new, new_tips) in [
            (TRUNK, TIP, Vec::new()),
            (first, second, Vec::new()),
            (second, third, vec![branch_tip]),
        ] {
            let marker = PendingBranchRewriteMarker {
                path:    std::path::PathBuf::from("pending-rewrite.json"),
                rewrite: serde_json::from_value(json!({
                    "kind": "branch_rewrite",
                    "pairs": [{"old": old, "new": new}],
                    "new_tips": new_tips,
                    "created_commits": [new],
                    "worktree_administrative_directory": ".git",
                }))?,
            };
            subject.follow_rewrite(&marker);
        }
        assert_eq!(
            subject.rewritten_tips,
            vec![
                first.parse()?,
                second.parse()?,
                third.parse()?,
                branch_tip.parse()?,
            ]
        );
        assert!(subject.validation.accepts(&outstanding));
        Ok(())
    }

    #[test]
    fn deferred_rewrite_entry_ignores_an_independent_branch_marker()
    -> Result<(), Box<dyn std::error::Error>> {
        let outstanding = RetainedReservationSet::replay(&checkpoint_events()?)?;
        let id = RESERVATION_ID.parse::<ReservationId>()?;
        let deferred_tip = "3333333333333333333333333333333333333333".parse()?;
        let independent_old = "4444444444444444444444444444444444444444";
        let independent_new = "5555555555555555555555555555555555555555";
        let independent_tip = "6666666666666666666666666666666666666666";
        let original_tips = vec![deferred_tip];
        let mut subject = super::DeferredRewriteIntegrationSubject {
            validation:     super::RewriteSubjectValidation::capture(outstanding.reservation(id)?),
            rewritten_tips: original_tips.clone(),
        };
        let marker = PendingBranchRewriteMarker {
            path:    std::path::PathBuf::from("independent-branch-rewrite.json"),
            rewrite: serde_json::from_value(json!({
                "kind": "branch_rewrite",
                "pairs": [{"old": independent_old, "new": independent_new}],
                "new_tips": [independent_tip],
                "created_commits": [independent_new, independent_tip],
                "worktree_administrative_directory": ".git",
            }))?,
        };
        subject.follow_rewrite(&marker);
        assert_eq!(subject.rewritten_tips, original_tips);
        assert!(subject.validation.accepts(&outstanding));
        Ok(())
    }

    #[test]
    fn deferred_rewrite_subject_validation() -> Result<(), Box<dyn std::error::Error>> {
        let [claim, checkpoint] = checkpoint_events()?;
        let id = RESERVATION_ID.parse::<ReservationId>()?;
        let outstanding = RetainedReservationSet::replay(&[claim.clone(), checkpoint.clone()])?;
        let validation = super::RewriteSubjectValidation::capture(outstanding.reservation(id)?);
        let preflight = super::RewriteReconciliationPreflight {
            deferred_subjects: vec![super::DeferredRewriteIntegrationSubject {
                validation,
                rewritten_tips: vec![TRUNK.parse()?],
            }],
            ..super::RewriteReconciliationPreflight::default()
        };
        assert!(matches!(
            preflight.project(&outstanding),
            Ok(std::borrow::Cow::Borrowed(projected))
                if std::ptr::eq(projected, &raw const outstanding)
        ));
        for operation in [
            json!({
                "op": "resnapshot", "reservation_id": RESERVATION_ID,
                "snapshot": {"stage": "outstanding", "protected_tip": TIP, "trunk_oid": TRUNK,
                    "phase_start_head": "3333333333333333333333333333333333333333"}
            }),
            json!({
                "op": "release", "reservation_id": RESERVATION_ID,
                "disposition": {"kind": "abandoned", "evidence": "concurrent phase change"}
            }),
        ] {
            let changed = RetainedReservationSet::replay(&[
                claim.clone(),
                checkpoint.clone(),
                journal_event(3, &operation)?,
            ])?;
            assert!(matches!(
                preflight.project(&changed),
                Err(super::RewriteProjectionError::RewriteSubjectChanged(changed)) if changed == id
            ));
        }
        Ok(())
    }

    #[test]
    fn resnapshot_validation() -> Result<(), Box<dyn std::error::Error>> {
        let [claim, checkpoint] = checkpoint_events()?;
        let id = RESERVATION_ID.parse::<ReservationId>()?;
        let outstanding = RetainedReservationSet::replay(&[claim.clone(), checkpoint.clone()])?;
        let validation = super::RewriteSubjectValidation::capture(outstanding.reservation(id)?);
        assert!(validation.accepts(&outstanding));

        let resnapshot = journal_event(
            3,
            &json!({
                "op": "resnapshot", "reservation_id": RESERVATION_ID,
                "snapshot": {"stage": "outstanding", "protected_tip": TIP, "trunk_oid": TRUNK,
                    "phase_start_head": "3333333333333333333333333333333333333333"}
            }),
        )?;
        let advanced = RetainedReservationSet::replay(&[
            claim.clone(),
            checkpoint.clone(),
            resnapshot.clone(),
        ])?;
        assert!(!validation.accepts(&advanced));
        let preflight = super::RewriteReconciliationPreflight {
            validations: vec![validation],
            operations: vec![resnapshot.operation],
            ..super::RewriteReconciliationPreflight::default()
        };
        assert!(preflight.project(&outstanding).is_ok());
        assert!(
            matches!(preflight.project(&advanced), Err(super::RewriteProjectionError::RewriteSubjectChanged(changed)) if changed == id)
        );

        let released = RetainedReservationSet::replay(&[
            claim,
            checkpoint,
            journal_event(
                3,
                &json!({"op": "release", "reservation_id": RESERVATION_ID,
                "disposition": {"kind": "abandoned", "evidence": "discarded during concurrent decision"}}),
            )?,
        ])?;
        assert!(!preflight.validations[0].accepts(&released));
        assert!(
            matches!(preflight.project(&released), Err(super::RewriteProjectionError::RewriteSubjectChanged(changed)) if changed == id)
        );
        Ok(())
    }

    /// Rule R keeps each cross-target answer: `cross_target_predecessor_evidence` gives the same
    /// answer for a released predecessor with the kept proof list as with every proof commit.
    /// The trunks are one without the tip, one that merged a later lane tip, and two force
    /// pushes: onto the first lane tip and onto an unrelated root.
    #[test]
    fn released_tip_anchored_proofs_keep_every_cross_target_answer()
    -> Result<(), Box<dyn std::error::Error>> {
        let history = ReleasedLaneHistory::new()?;
        let predecessor_id = RESERVATION_ID.parse::<ReservationId>()?;
        let kept = RetainedReservationSet::replay(&history.events()?)?;
        assert_eq!(
            kept.reservation(predecessor_id)?.target_proof_commits(),
            &history.lane_tips[..1]
        );
        let mut serialized = serde_json::to_value(&kept)?;
        let every_lane_tip = serde_json::to_value(&history.lane_tips)?;
        for reservation in serialized["reservations"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            reservation["target_proof_commits"] = every_lane_tip.clone();
        }
        let every_proof = serde_json::from_value::<RetainedReservationSet>(serialized)?;
        assert_eq!(
            every_proof
                .reservation(predecessor_id)?
                .target_proof_commits(),
            &history.lane_tips
        );

        let repository =
            crate::git::RepositorySnapshot::discover(&history.directory.path().canonicalize()?)?;
        for (trunk_oid, expected_answer) in &history.trunks {
            let kept_answer = cross_target_answer(&repository, &kept, predecessor_id, trunk_oid)?;
            let every_proof_answer =
                cross_target_answer(&repository, &every_proof, predecessor_id, trunk_oid)?;
            assert_eq!(kept_answer, every_proof_answer, "trunk {trunk_oid}");
            assert_eq!(
                kept_answer,
                CrossTargetPredecessorEvidence::new(HashMap::from([(
                    predecessor_id,
                    expected_answer.clone()
                )])),
                "trunk {trunk_oid}"
            );
        }
        Ok(())
    }

    /// A failed query gives `Reachability::ObjectUnknown` for each commit, so it is not a proof
    /// that the successor stays out.
    #[test]
    fn a_proposed_landing_keeps_an_unknown_successor() -> Result<(), Box<dyn std::error::Error>> {
        let successor = SUCCESSOR_ID.parse::<ReservationId>()?;
        let tips = [TRUNK.parse::<GitObjectId>()?, TIP.parse::<GitObjectId>()?];
        let successor_tips = HashMap::from([(successor, tips.to_vec())]);
        for (reachability, expected) in [
            (
                [Reachability::ObjectUnknown, Reachability::ObjectUnknown],
                Some(SuccessorLanding::Unknown),
            ),
            (
                [Reachability::NotAncestor, Reachability::ObjectUnknown],
                Some(SuccessorLanding::Unknown),
            ),
            (
                [Reachability::ObjectUnknown, Reachability::Ancestor],
                Some(SuccessorLanding::Proved),
            ),
            ([Reachability::NotAncestor, Reachability::NotAncestor], None),
        ] {
            let landing = super::proposed_landing(
                &successor_tips,
                &super::TargetIntegrationReachability {
                    by_ancestor: tips.iter().cloned().zip(reachability).collect(),
                    ..Default::default()
                },
                CrossTargetPredecessorEvidence::default(),
            );
            assert_eq!(landing.successors.get(&successor).copied(), expected);
        }
        Ok(())
    }

    /// Answer `cross_target_predecessor_evidence` for one released predecessor at `trunk_oid`.
    /// The predecessor comes from a sequence request, and `TargetIntegrationReachability::observe`
    /// gathers the candidate commits that the request needs.
    fn cross_target_answer(
        repository: &crate::git::RepositorySnapshot,
        reservations: &RetainedReservationSet,
        predecessor_id: ReservationId,
        trunk_oid: &GitObjectId,
    ) -> Result<CrossTargetPredecessorEvidence, Box<dyn std::error::Error>> {
        let ReservationEvidenceState::Released {
            protected_tip,
            disposition,
            integration_status,
            ..
        } = reservations.reservation(predecessor_id)?.evidence_state()?
        else {
            return Err("the predecessor is not released after a checkpoint".into());
        };
        let snapshot = RepositoryReservationSnapshot {
            reservation_id:    predecessor_id,
            worktree_liveness: WorktreeLiveness::Live,
            worktree_head:     WorktreeHead::Resolved(protected_tip.as_ref().clone()),
            evidence:          RepositoryReservationEvidence::Released {
                protected_tip,
                disposition,
                integration_status,
            },
        };
        let scope = RepositoryObservationScope::RequestedOrderingEdge {
            before: predecessor_id,
            after:  SUCCESSOR_ID.parse()?,
        };
        let ordering_graph = OrderingGraph::default();
        let trunk = JudgedTargetTip::Resolved(trunk_oid.clone());
        let reachability = super::TargetIntegrationReachability::observe(
            repository,
            reservations,
            &ordering_graph,
            &trunk,
            &HashSet::new(),
            super::EdgeCandidates::Included { scope, tips: &[] },
            &super::ReservationEvidenceRead::for_repository(repository),
        )?;
        Ok(super::cross_target_predecessor_evidence(
            &ordering_graph,
            scope,
            reservations,
            &[snapshot],
            &trunk,
            &reachability,
        ))
    }

    /// A git history where a protected tip lands on a lane that advances three times, and four
    /// trunks: one without the tip, one that merged the second lane tip, one force pushed onto
    /// the first lane tip, and one force pushed onto an unrelated root.
    struct ReleasedLaneHistory {
        directory:     TempDir,
        phase_start:   GitObjectId,
        protected_tip: GitObjectId,
        lane_tips:     [GitObjectId; 3],
        /// Each trunk with the answer that `cross_target_predecessor_evidence` must give for it.
        trunks:        [(GitObjectId, CrossTargetPredecessorReachability); 4],
    }

    impl ReleasedLaneHistory {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let directory = fixtures::fixture_tempdir("released-proof-");
            let root = directory.path().canonicalize()?;
            let git = |arguments: &[&str]| fixture_git(&root, arguments);
            let head = || -> Result<GitObjectId, Box<dyn std::error::Error>> {
                Ok(git(&["rev-parse", "HEAD"])?.parse()?)
            };
            let commit = |message: &str| -> Result<GitObjectId, Box<dyn std::error::Error>> {
                git(&["commit", "--quiet", "--allow-empty", "-m", message])?;
                head()
            };
            git(&["init", "--quiet", "--initial-branch=main"])?;
            git(&["config", "--local", "user.name", "Test"])?;
            git(&["config", "--local", "user.email", "test@example.invalid"])?;
            let phase_start = commit("phase start")?;
            git(&["checkout", "--quiet", "-b", "lane"])?;
            let protected_tip = commit("protected work")?;
            let lane_tips = [
                commit("first lane advance")?,
                commit("second lane advance")?,
                commit("third lane advance")?,
            ];
            git(&["checkout", "--quiet", "main"])?;
            let unrelated_main = commit("unrelated main work")?;
            git(&[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "merge",
                &lane_tips[1].to_string(),
            ])?;
            let merged_main = head()?;
            git(&["reset", "--quiet", "--hard", &phase_start.to_string()])?;
            git(&[
                "merge",
                "--quiet",
                "--no-ff",
                "-m",
                "merge",
                &lane_tips[0].to_string(),
            ])?;
            let forced_onto_first_lane_tip = head()?;
            git(&["checkout", "--quiet", "--orphan", "rewritten"])?;
            let forced_onto_unrelated_root = commit("unrelated root")?;
            let trunks = [
                (
                    unrelated_main,
                    CrossTargetPredecessorReachability::NotReached,
                ),
                (
                    merged_main.clone(),
                    CrossTargetPredecessorReachability::Reached(merged_main),
                ),
                (
                    forced_onto_first_lane_tip.clone(),
                    CrossTargetPredecessorReachability::Reached(forced_onto_first_lane_tip),
                ),
                (
                    forced_onto_unrelated_root,
                    CrossTargetPredecessorReachability::NotReached,
                ),
            ];
            Ok(Self {
                directory,
                phase_start,
                protected_tip,
                lane_tips,
                trunks,
            })
        }

        /// The predecessor's journal: claim, checkpoint, integration at the first lane tip,
        /// release, then two tip-anchored revalidations at the later lane tips.
        fn events(&self) -> Result<[JournalEvent; 6], serde_json::Error> {
            let [claim, _] = checkpoint_events()?;
            let integrated = |generation: u64, trunk_oid: &GitObjectId| {
                journal_event(
                    generation,
                    &json!({
                        "op": "evidence_revalidated", "reservation_id": RESERVATION_ID,
                        "status": {"status": "integrated", "trunk_oid": trunk_oid,
                            "proof": "protected_tip_ancestor"},
                        "edit_blocking_status": "clear",
                    }),
                )
            };
            Ok([
                claim,
                journal_event(
                    2,
                    &json!({
                        "op": "checkpoint", "reservation_id": RESERVATION_ID,
                        "protected_tip": self.protected_tip, "trunk_snapshot": self.phase_start,
                    }),
                )?,
                integrated(3, &self.lane_tips[0])?,
                journal_event(
                    4,
                    &json!({
                        "op": "release", "reservation_id": RESERVATION_ID,
                        "disposition": {"kind": "integrated"},
                    }),
                )?,
                integrated(5, &self.lane_tips[1])?,
                integrated(6, &self.lane_tips[2])?,
            ])
        }
    }

    /// Select settlement using the reservation's current share of merge work.
    fn select_settlement(
        reservation: &Reservation,
        evidence: &IntegrationEvidenceStatus,
        actual_trunk: &JudgedTargetTip,
        merge_extent: &MergeExtent,
    ) -> SettlementSelection {
        super::settlement_selection(
            reservation,
            evidence,
            actual_trunk,
            merge_extent,
            Some(super::PathCase::Sensitive),
        )
    }

    /// A durable proof that can settle without another evidence change.
    fn integrated_evidence_event(
        status: &IntegrationEvidenceStatus,
    ) -> Result<JournalEvent, serde_json::Error> {
        journal_event(
            3,
            &json!({
                "op": "evidence_revalidated", "reservation_id": RESERVATION_ID,
                "status": status, "edit_blocking_status": "clear",
            }),
        )
    }

    /// The holder has later work beyond the checkpoint.
    fn later_work_extent(path: &str) -> Result<MergeExtent, serde_json::Error> {
        serde_json::from_value(json!({
            "status": "protected",
            "key": {"trunk": TRUNK, "head": "3333333333333333333333333333333333333333",
                "working_tree": {"tracked_paths": [], "untracked_paths": []}},
            "scopes": [{"path": path, "kind": "file"}],
        }))
    }

    fn checkpoint_events() -> Result<[JournalEvent; 2], serde_json::Error> {
        checkpoint_events_for(TRUNK, TIP)
    }

    fn checkpoint_events_for(
        start: &str,
        tip: &str,
    ) -> Result<[JournalEvent; 2], serde_json::Error> {
        let claim = journal_event(
            1,
            &json!({
                "op": "claim", "reservation_id": RESERVATION_ID,
                "scopes": [{"path": "src", "kind": "tree"}],
                "source": {"kind": "explicit"}, "purpose": {"kind": "not_provided_by_caller"},
                "trunk_at_claim": start,
                "head_snapshot": {"kind": "branch", "full_ref": "refs/heads/phase", "head": tip},
                "phase_start_head": start, "worktree_root": "/repo",
                "worktree_administrative_locator": ".", "authorization": {"kind": "no_conflict"},
                "coordination_identity_provenance": "presented",
            }),
        )?;
        let checkpoint = journal_event(
            2,
            &json!({
                "op": "checkpoint", "reservation_id": RESERVATION_ID,
                "protected_tip": tip, "trunk_snapshot": start,
            }),
        )?;
        Ok([claim, checkpoint])
    }

    fn journal_event(
        generation: u64,
        operation: &Value,
    ) -> Result<JournalEvent, serde_json::Error> {
        let mut event = json!({
            "schema_version": 2, "event_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b",
            "actor": {
                "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c",
                "worktree": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d",
                "run": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e"
            },
            "at": "2026-08-23T17:34:54.123Z", "projection_generation": generation,
        });
        if let (Some(event), Some(operation)) = (event.as_object_mut(), operation.as_object()) {
            event.extend(operation.clone());
        }
        serde_json::from_value(event)
    }
}
