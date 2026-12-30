//! Reservation state derived solely from append-only journal events.
//!
//! Each submodule owns one type cluster and the work that belongs to it: the retained set a
//! replay produces and the incursion incidents recorded against it, the per-holder record
//! and the readings taken from it, the foreign holder that blocks a requested scope, how
//! retained reservations partition into the caller's own work and foreign holds, the durable
//! scoped patch verdicts and the schedule that orders them, observed integration evidence,
//! the lifecycle and its transitions, and the faults that stop a replay. This root declares
//! them and re-exports the names the rest of the crate uses.

mod absent_holder;
mod conflict;
mod constants;
mod containment;
mod evidence;
mod later_work;
mod lifecycle;
mod merge_extent;
mod overlap_answers;
mod partition;
pub(crate) mod phase_boundary;
mod record;
mod replay;
mod retention;
mod scoped_patch_evaluation;
mod unchanged;

pub(crate) use absent_holder::HolderIntegration;
pub(crate) use absent_holder::HolderIntegrationChecks;
pub(crate) use absent_holder::HolderIntegrationRefusal;
pub(crate) use absent_holder::RecordedWorkHead;
pub(crate) use conflict::IntegrationProofState;
pub(crate) use conflict::ReservationConflict;
pub(crate) use containment::ActingHeadContainment;
pub(crate) use evidence::IntegrationEvidenceObservation;
pub(crate) use evidence::PriorIntegrationStatus;
pub(crate) use evidence::ProtectedReservationTip;
pub(crate) use evidence::ReservationIntegrationJudgment;
pub(crate) use evidence::ScopedPatchComparisonObservation;
pub(crate) use evidence::ScopedPatchIntegrationEvaluation;
pub(crate) use evidence::current_trunk;
pub(crate) use evidence::integration_status;
pub(crate) use evidence::judge_checkpoint_integration;
pub(crate) use evidence::judge_integration;
pub(crate) use evidence::observe_outstanding_integration_status;
pub(crate) use evidence::outstanding_integration_status;
pub(crate) use evidence::retain_protected_tip;
pub(crate) use lifecycle::AbandonmentReason;
pub(crate) use lifecycle::EditBlockingStatus;
pub(crate) use lifecycle::IntegrationEvidenceStatus;
pub(crate) use lifecycle::IntegrationProof;
pub(crate) use lifecycle::IntegrationWitness;
pub(crate) use lifecycle::KeptWork;
pub(crate) use lifecycle::KeptWorkReason;
pub(crate) use lifecycle::KeptWorkRelease;
pub(crate) use lifecycle::LifecycleTransitionError;
pub(crate) use lifecycle::OrphanRetirementReason;
pub(crate) use lifecycle::PresentedReservationLifecycle;
pub(crate) use lifecycle::ReleaseDisposition;
pub(crate) use lifecycle::ReleaseRevalidationSubject;
pub(crate) use lifecycle::ReservationLifecycle;
pub(crate) use lifecycle::RewrittenIntegrationTrunkCommit;
pub(crate) use lifecycle::WorktreeRecoveryReason;
pub(crate) use merge_extent::EffectiveMergeExtent;
pub(crate) use merge_extent::HolderMergeExtentCoverage;
pub(crate) use merge_extent::LeftClaimBranch;
pub(crate) use merge_extent::MergeExtent;
pub(crate) use merge_extent::MergeExtentKey;
pub(crate) use merge_extent::ReservationProtection;
pub(crate) use partition::AuthorizedEditingIdentity;
pub(crate) use partition::DriftBlockingCoverage;
pub(crate) use partition::WidenScopeBinding;
pub(crate) use record::RaceExtent;
pub(crate) use record::RecordedTarget;
pub(crate) use record::Reservation;
pub(crate) use record::ReservationEvidenceState;
pub(crate) use record::ReservationFreshness;
pub(crate) use record::ReservationLifecycleSnapshot;
pub(crate) use record::ReservationRunStatus;
pub(crate) use replay::ReservationReplayError;
pub(crate) use retention::DriftCoverageProbe;
pub(crate) use retention::IncursionIncident;
pub(crate) use retention::IncursionIncidentStatus;
pub(crate) use retention::IncursionObservation;
pub(crate) use retention::IntegrationTrunkSnapshot;
pub(crate) use retention::LiveReservationFacts;
pub(crate) use retention::ReservationFacts;
pub(crate) use retention::RetainedProtectedTip;
pub(crate) use retention::RetainedReservationSet;
pub(crate) use retention::WorktreeOccupancy;
pub(crate) use scoped_patch_evaluation::DurableScopedPatchComparison;
pub(crate) use scoped_patch_evaluation::IntegrationProofSubjectRevision;
pub(crate) use scoped_patch_evaluation::ScopedPatchEquivalenceVerdict;
pub(crate) use scoped_patch_evaluation::ScopedPatchEvaluationPriority;
pub(crate) use scoped_patch_evaluation::ScopedPatchEvaluatorVersion;
pub(crate) use scoped_patch_evaluation::ScopedPatchPositionRules;
pub(crate) use scoped_patch_evaluation::ScopedPatchRules;
pub(crate) use scoped_patch_evaluation::ScopedPatchTargetVerdictAvailability;
pub(crate) use scoped_patch_evaluation::SuccessorScopedPatchEquivalenceVerdict;
pub(crate) use scoped_patch_evaluation::SuccessorScopedPatchTargetVerdictAvailability;
pub(crate) use scoped_patch_evaluation::is_default;
pub(crate) use unchanged::HolderScopeChanges;
pub(crate) use unchanged::ScopeChangeEvidence;
