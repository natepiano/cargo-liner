//! The drift command: observe, read committed history, classify under the ledger lock, and
//! publish.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use super::classification;
use super::classification::PreLockForeignPathClassification;
use super::classification::RefusedRunPathEntry;
use super::fingerprint;
use super::git_output::DriftFingerprintError;
use super::identity::DriftActingIdentity;
use super::identity::DriftActingRun;
use super::identity::DriftRunValidation;
use super::identity::DriftScopeAcquisition;
use super::narrowing::UnchangedDriftFiles;
use super::observation;
use super::observation::FingerprintObservation;
use super::observation::ObservedDriftChanges;
use super::observation::PostWriteAuthorship;
use super::observation::PostWriteClaimSubject;
use super::ordering;
use super::provenance;
use super::report::DriftNotCheckedReason;
use super::report::DriftOutcome;
use super::report::DriftPathAttributionOutcome;
use super::report::DriftReport;
use super::report::PostWriteFreePathProtection;
use super::report::ReservationDriftResult;
use super::report::UnattributedDriftPathSet;
use super::selection::DriftComparisonChoice;
use super::selection::DriftRequest;
use super::selection::DriftReservationSelection;
use super::selection::DriftSelectionError;
use super::selection::PostCommitWideningSelection;
use super::selection::PostWriteFirstTouchRequirement;
use super::selection::ResolvedDriftSubjects;
use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::coordination_identity;
use crate::coordination_identity::CoordinationIdentityRejection;
use crate::coordination_identity::CoordinationIdentityValidationContext;
use crate::coordination_identity::CoordinationIdentityValidationError;
use crate::coordination_identity::IssuingWorktreeRun;
use crate::coordination_identity::IssuingWorktreeWork;
use crate::coordination_identity::RecoveryCommandLine;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::HeadCommitRecord;
use crate::git::RetentionMaintenance;
use crate::git::WorktreeOperation;
use crate::git::WorktreeSettlement;
use crate::hook;
use crate::hook::PriorBaseline;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::EditAuthorization;
use crate::ledger::IntegrationTarget;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerError;
use crate::ledger::LedgerReconciliationOutcome;
use crate::ledger::LedgerTransactionError;
use crate::ledger::ReconciliationValidation;
use crate::ledger::ReplayPosition;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ResolvedEditAuthorization;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::EngineAnswerOccasion;
use crate::output::OutputEnvelope;
use crate::reconcile;
use crate::reconcile::ForeignHolderRead;
use crate::reconcile::ObservedReservationsStatus;
use crate::reconcile::ReconcileError;
use crate::reconcile::ReconciledDriftPreflight;
use crate::reconcile::ReconciledJournalSnapshot;
use crate::reconcile::ReconciliationReport;
use crate::reservation::ActingHeadContainment;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedProtectedTip;
use crate::reservation::RetainedReservationSet;
use crate::scope::DeclaredReservationScopeSet;
use crate::scope::DeclaredReservationScopeSetError;
use crate::scope::PathCase;
use crate::scope::PathCaseError;
use crate::session;
use crate::session::LocalSessionClaim;
use crate::session::SessionClaims;
use crate::verb::claim;
use crate::verb::claim::ClaimCapacityRecovery;
use crate::verb::claim::ClaimError;
use crate::verb::claim::FirstTouchClaimExecution;
use crate::verb::claim::FirstTouchClaimRequest;
use crate::verb::claim::FirstTouchConflictHandling;
use crate::verb::claim::FirstTouchConflictOutcome;
use crate::verb::claim::ReservationAcquisition;

struct PostWritePathAttribution {
    outcome: DriftPathAttributionOutcome,
    results: Vec<ReservationDriftResult>,
}

impl PostWritePathAttribution {
    fn add_to(self, report: &mut DriftReport) {
        report.path_attribution = self.outcome;
        report.results.extend(self.results);
    }
}

enum PreparedDriftExecution {
    CompletedUnchanged(Box<DriftReport>),
    Observed(Box<ObservedDriftExecution>),
}

enum DriftContainment {
    Required,
    FromBash(ActingHeadContainment),
}

struct ObservedDriftExecution {
    containment:                 DriftContainment,
    initial_reservations:        Arc<RetainedReservationSet>,
    initial_subjects:            ResolvedDriftSubjects,
    cache_path:                  PathBuf,
    observation:                 FingerprintObservation,
    acting_identity:             DriftActingIdentity,
    resolved_edit_authorization: ResolvedEditAuthorization,
    identity_validation:         CoordinationIdentityValidationContext,
}

/// Dirty paths that another unit protects against this Bash caller.
pub(crate) enum ForeignHeldFiles {
    /// The hook could not establish which paths other units protect.
    Unavailable,
    /// No reservation of another unit names a dirty path.
    Unclaimed,
    /// The hook compared the paths with the work of other units. An empty list means that this
    /// worktree already contains that work.
    Checked(Vec<ReservationScopePath>),
}

impl ForeignHeldFiles {
    /// The dirty paths that other units protect, when the hook could establish them.
    pub(crate) fn checked_files(&self) -> Option<&[ReservationScopePath]> {
        match self {
            Self::Unavailable => None,
            Self::Unclaimed => Some(&[]),
            Self::Checked(paths) => Some(paths),
        }
    }
}

/// Keep the dirty paths for `check_bash_files` until `ReconciledJournalSnapshot` supplies the
/// current protection.
#[derive(Default)]
enum BashObservation {
    #[default]
    Unavailable,
    Observed {
        authorization: ResolvedEditAuthorization,
        paths:         Vec<ReservationScopePath>,
        scope:         ProtectionScope,
    },
}

/// The facts that every observation of one Bash call shares.
#[derive(Default)]
struct BashCallObservation {
    dirty_files:    BashObservation,
    prior_baseline: PriorBaseline,
}

impl BashCallObservation {
    /// A Git operation can start after the first observation saved the baseline. The last
    /// observation then compares nothing, so the next call must check these files again.
    fn discard_uncompared_baseline(
        &self,
        last: &Result<PreparedDriftExecution, DriftExecutionError>,
        directory: &Path,
    ) {
        if matches!(last, Ok(PreparedDriftExecution::CompletedUnchanged(_)))
            && self.prior_baseline.was_replaced()
        {
            discard_failed_bash_observation(directory);
        }
    }
}

impl BashObservation {
    /// `RepositorySnapshot::working_tree_status` caches status even when the parallel history read
    /// fails.
    fn from_status(
        repository: &crate::git::RepositorySnapshot,
        authorization: ResolvedEditAuthorization,
    ) -> Self {
        if let Ok(status) = repository.working_tree_status()
            && let Ok(paths) = observation::working_tree_changed_paths(status)
        {
            Self::Observed {
                authorization,
                paths,
                scope: ProtectionScope::DirtyFiles,
            }
        } else {
            Self::Unavailable
        }
    }

    /// For a completed Bash call, read the files that a mismatch keeps from comparison.
    ///
    /// The refusal names each file that no active claim of this worktree covers.
    fn observe_refusal(
        &mut self,
        error: DriftExecutionError,
        repository: &crate::git::RepositorySnapshot,
        reservations: &RetainedReservationSet,
        authorization: ResolvedEditAuthorization,
    ) -> DriftExecutionError {
        if !matches!(
            EngineAnswerOccasion::current(),
            EngineAnswerOccasion::CompletedBashCall
        ) {
            return error;
        }
        let DriftExecutionError::CoordinationIdentity(
            CoordinationIdentityRejection::SessionWorktreeMismatch(rejection),
        ) = error
        else {
            return error;
        };
        *self = Self::from_status(repository, authorization);
        let issuing_work = match &*self {
            Self::Unavailable => IssuingWorktreeWork::Unknown,
            Self::Observed { paths, .. } if paths.is_empty() => {
                committed_work(repository, reservations)
            },
            Self::Observed { paths, .. } => {
                PathCase::read(repository.context().common_git_directory()).map_or(
                    IssuingWorktreeWork::Unknown,
                    |path_case| IssuingWorktreeWork::Present {
                        unclaimed_files: unclaimed_files(
                            paths,
                            authorization.worktree_id,
                            reservations,
                            path_case,
                        ),
                    },
                )
            },
        };
        DriftExecutionError::CoordinationIdentity(
            CoordinationIdentityRejection::SessionWorktreeMismatch(Box::new(
                rejection.with_issuing_work(issuing_work),
            )),
        )
    }
}

/// The work of a worktree without a dirty file: the commits of `HEAD` that are neither on an
/// integration branch nor in the checkpoint of an open reservation. A merge that Git makes by
/// itself is not work.
fn committed_work(
    repository: &crate::git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
) -> IssuingWorktreeWork {
    let Ok(Enrollment::Enrolled(berth_config)) =
        BerthConfig::read(&repository.context().configuration_lookup())
    else {
        return IssuingWorktreeWork::Unknown;
    };
    let Ok(trunk) = berth_config.repository_trunk() else {
        return IssuingWorktreeWork::Unknown;
    };
    let open_reservations = || {
        reservations
            .iter()
            .filter(|reservation| !reservation.is_terminal())
    };
    let branches = open_reservations()
        .map(|reservation| reservation.target().or_trunk(&trunk))
        .chain(std::iter::once(&trunk))
        .map(IntegrationTarget::short_name)
        .collect::<BTreeSet<_>>();
    let checkpoints =
        open_reservations().filter_map(|reservation| match reservation.protected_checkpoint() {
            RetainedProtectedTip::Retained(tip) => Some(tip.as_ref()),
            RetainedProtectedTip::NotCheckpointed => None,
        });
    match git::head_commit_record(repository, &branches, checkpoints) {
        Ok(HeadCommitRecord::Complete) => IssuingWorktreeWork::Nothing,
        Ok(HeadCommitRecord::Incomplete) => IssuingWorktreeWork::Present {
            unclaimed_files: Vec::new(),
        },
        Ok(HeadCommitRecord::Unknown) | Err(_) => IssuingWorktreeWork::Unknown,
    }
}

fn unclaimed_files(
    paths: &[ReservationScopePath],
    worktree_id: WorktreeId,
    reservations: &RetainedReservationSet,
    path_case: PathCase,
) -> Vec<ReservationScopePath> {
    let local_claims = reservations
        .iter()
        .filter(|reservation| {
            reservation
                .is_active_for_coordination_run_and_worktree(reservation.actor().run, worktree_id)
        })
        .collect::<Vec<_>>();
    let mut unclaimed_files = paths
        .iter()
        .filter(|path| {
            !local_claims
                .iter()
                .any(|claim| classification::reservation_covers_path(claim, path, path_case))
        })
        .cloned()
        .collect();
    ordering::normalize_paths(&mut unclaimed_files);
    unclaimed_files
}

enum DriftTransactionRejection {
    CoordinationIdentity(CoordinationIdentityValidationError),
    Replay(ReservationReplayError),
    Selection(DriftSelectionError),
}

impl From<DriftTransactionRejection> for DriftExecutionError {
    fn from(rejection: DriftTransactionRejection) -> Self {
        match rejection {
            DriftTransactionRejection::CoordinationIdentity(error) => error.into(),
            DriftTransactionRejection::Replay(error) => Self::Replay(error),
            DriftTransactionRejection::Selection(error) => Self::Selection(error),
        }
    }
}

struct DriftMutationContext<'observation> {
    request:                              DriftRequest,
    ledger:                               &'observation Ledger,
    worktree_context:                     &'observation WorktreeContext,
    acting_identity:                      DriftActingIdentity,
    resolved_edit_authorization:          ResolvedEditAuthorization,
    identity_validation:                  CoordinationIdentityValidationContext,
    path_case:                            PathCase,
    observation:                          &'observation FingerprintObservation,
    pre_lock_foreign_path_classification: &'observation PreLockForeignPathClassification,
    pre_lock_reservations:                &'observation PreLockReservations,
    unchanged_drift_files:                &'observation UnchangedDriftFiles,
}

/// The reservations and the acting-head containment that drift reads before the lock.
struct PreLockReservations {
    /// The initial reservation set with `containment` applied.
    reservations: RetainedReservationSet,
    containment:  ActingHeadContainment,
    /// The status of `reservations` after the reconciliation.
    status:       ObservedReservationsStatus,
}

impl PreLockReservations {
    /// Return the set at `position` with the containment applied.
    ///
    /// Copy `replayed` when the journal is not at the position of the pre-lock set, or when
    /// `replayed` holds other settled history.
    fn at(
        &self,
        position: ReplayPosition,
        replayed: &RetainedReservationSet,
    ) -> Cow<'_, RetainedReservationSet> {
        if self.status == ObservedReservationsStatus::CurrentAt(position)
            && self.reservations.shares_history_with(replayed)
        {
            Cow::Borrowed(&self.reservations)
        } else {
            Cow::Owned(
                replayed
                    .clone()
                    .with_acting_head_containment(self.containment.clone()),
            )
        }
    }
}

fn git_operation_in_progress(invocation_directory: &Path) -> bool {
    matches!(
        WorktreeContext::discover(invocation_directory)
            .map(|context| WorktreeSettlement::observe(context.administrative_directory())),
        Ok(WorktreeSettlement::GitOperationInProgress)
    )
}

/// Execute one cheap or full drift observation and reconcile any changed paths.
pub(crate) fn execute(
    request: DriftRequest,
    recovery_command_line: &RecoveryCommandLine,
    foreign_held_files: &mut ForeignHeldFiles,
) -> OutputEnvelope {
    let invocation_directory = match session::command_directory() {
        Ok(invocation_directory) => invocation_directory,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Drift, &error);
        },
    };
    // Check before reconciliation writes journal events or caches.
    if git_operation_in_progress(&invocation_directory) {
        return OutputEnvelope::drift(DriftOutcome::NotChecked {
            not_checked: DriftNotCheckedReason::GitOperationInProgress,
        });
    }
    let mut bash_call = BashCallObservation::default();
    let reconciled_drift_preflight = match reconcile::reconcile_for_drift(
        &invocation_directory,
        |repository, _, reservations| {
            let prepared = prepare_drift_execution(
                request,
                repository,
                reservations,
                recovery_command_line,
                &mut bash_call,
            );
            let holder_read = foreign_holder_read(repository, &prepared);
            (prepared, holder_read)
        },
    ) {
        Ok(Enrollment::Enrolled(reconciled_drift_preflight)) => reconciled_drift_preflight,
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => {
            return OutputEnvelope::unconfigured(CommandVerb::Drift, &expected_configuration_path);
        },
        Err(error) => {
            return failed_preflight(error, &invocation_directory, foreign_held_files);
        },
    };
    let ReconciledDriftPreflight {
        repository,
        report: reconciliation_report,
        ledger,
        mut observation,
    } = reconciled_drift_preflight;
    bash_call.discard_uncompared_baseline(&observation, &invocation_directory);
    *foreign_held_files = check_bash_files(
        &repository,
        &reconciliation_report.journal_snapshot,
        &bash_call.dirty_files,
        &mut observation,
    );
    let mut capacity_recovery = claim::ClaimCapacityRecovery::default();
    let result = observation.and_then(|prepared| {
        execute_inner(
            request,
            &repository,
            &ledger,
            prepared,
            &reconciliation_report,
            recovery_command_line,
            &mut capacity_recovery,
        )
    });
    if result.is_err() {
        discard_failed_bash_observation(&invocation_directory);
    }
    let output_envelope = match result {
        Ok(Enrollment::Enrolled(report)) => {
            OutputEnvelope::drift(DriftOutcome::Checked(Box::new(report)))
        },
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => OutputEnvelope::unconfigured(CommandVerb::Drift, &expected_configuration_path),
        Err(DriftExecutionError::Selection(error)) => OutputEnvelope::invalid_input(
            CommandVerb::Drift,
            &error.diagnostic(repository.context().repository_root()),
        ),
        Err(DriftExecutionError::PostWriteClaimRejected(rejection)) => {
            OutputEnvelope::invalid_with_recovery(
                CommandVerb::Drift,
                &rejection.diagnostic(repository.context().repository_root()),
            )
        },
        Err(DriftExecutionError::CoordinationIdentity(rejection)) => {
            OutputEnvelope::coordination_identity_rejected(CommandVerb::Drift, rejection)
        },
        Err(DriftExecutionError::EarlierClaimsNotRead) => {
            OutputEnvelope::earlier_claims_not_read(CommandVerb::Drift)
        },
        Err(DriftExecutionError::Claim(error)) => error.into_output(CommandVerb::Drift),
        Err(DriftExecutionError::Transaction(error)) => {
            OutputEnvelope::transaction_error(CommandVerb::Drift, &error)
        },
        Err(DriftExecutionError::Ledger(error)) => {
            OutputEnvelope::ledger_error(CommandVerb::Drift, &error)
        },
        Err(DriftExecutionError::Replay(error)) => {
            OutputEnvelope::replay_failure(CommandVerb::Drift, ledger.journal_path(), &error)
        },
        Err(error) => OutputEnvelope::ledger_unreadable(CommandVerb::Drift, &error),
    };
    // `alert_routing` uses `EngineAnswerOccasion::current`: hook-driven drift answers one
    // worktree's session, so it carries only that worktree's alerts; drift run by hand carries
    // every alert.
    finish_drift_output(output_envelope, reconciliation_report, capacity_recovery)
}

fn finish_drift_output(
    output_envelope: OutputEnvelope,
    reconciliation_report: ReconciliationReport,
    capacity_recovery: ClaimCapacityRecovery,
) -> OutputEnvelope {
    let alert_routing = reconciliation_report.alert_routing(EngineAnswerOccasion::current());
    let output_envelope = output_envelope
        .with_alerts(alert_routing.route(reconciliation_report.alerts))
        .with_retention_maintenance(&reconciliation_report.retention_maintenance)
        .with_automatic_releases(&reconciliation_report.settlements);
    capacity_recovery.into_output(output_envelope)
}

/// A broken symbolic link prevents the check even when its target does not exist.
fn failed_preflight(
    error: ReconcileError,
    invocation_directory: &Path,
    foreign_held_files: &mut ForeignHeldFiles,
) -> OutputEnvelope {
    if let ReconcileError::Ledger(LedgerError::NotInitialized(directory)) = &error
        && directory
            .symlink_metadata()
            .is_err_and(|error| error.kind() == ErrorKind::NotFound)
    {
        *foreign_held_files = ForeignHeldFiles::Unclaimed;
    }
    discard_failed_bash_observation(invocation_directory);
    error.into_output(CommandVerb::Drift)
}

fn discard_failed_bash_observation(directory: &Path) {
    if matches!(
        EngineAnswerOccasion::current(),
        EngineAnswerOccasion::CompletedBashCall
    ) {
        hook::discard_baseline(directory);
    }
}

/// Drift can also classify committed paths when it has changes to process.
#[derive(Clone, Copy)]
enum ProtectionScope {
    DirtyFiles,
    AllChanges,
}

/// Check all dirty files, including paths that the Bash baseline excludes from drift.
fn check_bash_files(
    repository: &crate::git::RepositorySnapshot,
    snapshot: &ReconciledJournalSnapshot,
    bash_observation: &BashObservation,
    prepared: &mut Result<PreparedDriftExecution, DriftExecutionError>,
) -> ForeignHeldFiles {
    let BashObservation::Observed {
        authorization,
        paths,
        scope,
    } = bash_observation
    else {
        return ForeignHeldFiles::Unavailable;
    };
    let reservations = snapshot.reservations();
    if paths.is_empty() || reservations.iter().next().is_none() {
        return ForeignHeldFiles::Unclaimed;
    }
    let Ok(path_case) = PathCase::read(repository.context().common_git_directory()) else {
        return ForeignHeldFiles::Unavailable;
    };
    let Ok(dirty) = DeclaredReservationScopeSet::from_file_paths(paths.clone()) else {
        return ForeignHeldFiles::Unavailable;
    };
    let dirty = dirty.into_exact_file_antichain(path_case);
    if reservations.has_failed_foreign_holder_read(*authorization) {
        return ForeignHeldFiles::Unavailable;
    }
    if !reservations.has_foreign_drift_overlap(&dirty, *authorization, path_case) {
        return ForeignHeldFiles::Unclaimed;
    }
    let containment = match scope {
        ProtectionScope::DirtyFiles => ActingHeadContainment::observe_for_dirty_files(
            reservations,
            repository,
            *authorization,
            &dirty,
            path_case,
        ),
        ProtectionScope::AllChanges => {
            // Drift reuses this result, so it must also cover the paths that only drift reads.
            let mut changed = paths.clone();
            if let Ok(PreparedDriftExecution::Observed(drift)) = prepared {
                changed.extend(drift.observation.changes.changed_paths());
            }
            ActingHeadContainment::observe_for_drift(
                reservations,
                repository,
                *authorization,
                &changed,
                path_case,
            )
        },
    };
    let result = reservations
        .foreign_file_probe(*authorization, &containment, path_case)
        .map_or(ForeignHeldFiles::Unavailable, |probe| {
            ForeignHeldFiles::Checked(classification::foreign_held_files(&probe, paths))
        });
    if matches!(scope, ProtectionScope::AllChanges)
        && let Ok(PreparedDriftExecution::Observed(drift)) = prepared
        && drift.resolved_edit_authorization == *authorization
        && drift.initial_reservations.checkpoint() == reservations.checkpoint()
    {
        drift.containment = DriftContainment::FromBash(containment);
    }
    result
}

fn filter_bash_writes(
    observation: &mut FingerprintObservation,
    repository: &crate::git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reporting: &[ReservationId],
    acting_identity: DriftActingIdentity,
    prior: &mut PriorBaseline,
) -> Result<(), DriftFingerprintError> {
    observation.filter_bash_writes(repository, reporting.is_empty(), prior, |path, checked_run| {
        if !matches!(acting_identity.acting_run(), DriftActingRun::Identified(run) if run == checked_run) {
            return false;
        }
        reporting.iter().any(|id| {
            reservations.reservation(*id).is_ok_and(|reservation| {
                reservation.actor().run == checked_run
                    && classification::reservation_covers_path(reservation, path, PathCase::Sensitive)
            })
        })
    })
}

/// Leave explicit selections and stale identities for `validated_drift_identity`.
fn drift_authorization(
    selection: DriftReservationSelection,
    authorization: ResolvedEditAuthorization,
    worktree: &WorktreeContext,
    reservations: &RetainedReservationSet,
) -> Result<ResolvedEditAuthorization, DriftExecutionError> {
    let EditAuthorization::Session {
        coordination_run_id,
        reservation_id,
        worktree_id,
    } = authorization.edit_authorization()
    else {
        return Ok(authorization);
    };
    if matches!(
        selection,
        DriftReservationSelection::Explicit(_)
            | DriftReservationSelection::EveryActiveForPostCommit {
                widening: PostCommitWideningSelection::Explicit(_),
            }
    ) {
        return Ok(authorization);
    }
    // A released reservation is not active for a run, so its record cannot change the answer.
    if reservations.is_unloaded_settled(reservation_id) {
        return Ok(authorization);
    }
    let Ok(selected) = reservations.reservation(reservation_id) else {
        return Ok(authorization);
    };
    if selected.actor().worktree == worktree_id
        || !selected.is_active_for_coordination_run(coordination_run_id)
    {
        return Ok(authorization);
    }
    let Ok(claims) = SessionClaims::read(&worktree.ledger_directory()) else {
        return Ok(authorization);
    };
    match claims.local_session_claim(
        session::SessionReservationIdentity::new(coordination_run_id, reservation_id),
        worktree_id,
        reservations,
    ) {
        LocalSessionClaim::Unique(local) => Ok(ResolvedEditAuthorization::for_edit_authorization(
            worktree_id,
            EditAuthorization::Session {
                coordination_run_id: local.coordination_run_id(),
                reservation_id: local.reservation_id(),
                worktree_id,
            },
        )),
        LocalSessionClaim::Unproved => Ok(authorization),
        LocalSessionClaim::NotRead => Err(DriftExecutionError::EarlierClaimsNotRead),
    }
}

fn prepare_drift_execution(
    request: DriftRequest,
    repository: &crate::git::RepositorySnapshot,
    initial_reservations: Arc<RetainedReservationSet>,
    recovery_command_line: &RecoveryCommandLine,
    bash_call: &mut BashCallObservation,
) -> Result<PreparedDriftExecution, DriftExecutionError> {
    let worktree_context = repository.context();
    let bash = matches!(
        EngineAnswerOccasion::current(),
        EngineAnswerOccasion::CompletedBashCall
    );
    let comparison = || {
        comparable_worktree(worktree_context, &request)
            .map(|state| prepare_worktree_comparison(state, request.comparison))
    };
    let (resolved_edit_authorization, worktree_id) = match request.reservation {
        DriftReservationSelection::EveryActiveForPostCommit { .. } => {
            let worktree_id = match comparison()? {
                WorktreeComparisonReadiness::Ready(worktree_id) => worktree_id,
                WorktreeComparisonReadiness::CompletedUnchanged(report) => {
                    return Ok(PreparedDriftExecution::CompletedUnchanged(report));
                },
            };
            (ledger::resolve_identity(worktree_context)?, worktree_id)
        },
        DriftReservationSelection::Explicit(_)
        | DriftReservationSelection::SessionMappingOrSingleActive => {
            let resolved_edit_authorization = ledger::resolve_identity(worktree_context)?;
            let worktree_id = match comparison()? {
                WorktreeComparisonReadiness::Ready(worktree_id) => worktree_id,
                WorktreeComparisonReadiness::CompletedUnchanged(report) => {
                    return Ok(PreparedDriftExecution::CompletedUnchanged(report));
                },
            };
            (resolved_edit_authorization, worktree_id)
        },
    };
    let resolved_edit_authorization = drift_authorization(
        request.reservation,
        resolved_edit_authorization,
        worktree_context,
        &initial_reservations,
    )?;
    let identity_validation = CoordinationIdentityValidationContext::for_user_command(
        resolved_edit_authorization,
        worktree_context,
        recovery_command_line,
    );
    let acting_identity = validated_drift_identity(
        worktree_context.repository_root(),
        worktree_id,
        &initial_reservations,
        &identity_validation,
    )
    .map_err(|error| {
        bash_call.dirty_files.observe_refusal(
            error,
            repository,
            &initial_reservations,
            resolved_edit_authorization,
        )
    })?;
    let initial_subjects = request
        .reservation
        .resolve(&initial_reservations, acting_identity)?;
    let cache_path =
        fingerprint::fingerprint_cache_path(worktree_context.common_git_directory(), worktree_id);
    let mut observation = match observation::observe(
        request.comparison,
        repository,
        &initial_reservations,
        initial_subjects.reporting.as_slice(),
        &cache_path,
    ) {
        Ok(observation) => observation,
        Err(error) => {
            if bash {
                bash_call.dirty_files =
                    BashObservation::from_status(repository, resolved_edit_authorization);
            }
            return Err(error.into());
        },
    };
    if bash {
        record_bash_observation(
            &mut observation,
            repository,
            &initial_reservations,
            initial_subjects.reporting.as_slice(),
            acting_identity,
            resolved_edit_authorization,
            bash_call,
        )?;
    }
    Ok(PreparedDriftExecution::Observed(Box::new(
        ObservedDriftExecution {
            containment: DriftContainment::Required,
            initial_reservations,
            initial_subjects,
            cache_path,
            observation,
            acting_identity,
            resolved_edit_authorization,
            identity_validation,
        },
    )))
}

/// Keep all dirty paths even when the Bash filter excludes an old write from drift.
fn record_bash_observation(
    observation: &mut FingerprintObservation,
    repository: &crate::git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reporting: &[ReservationId],
    acting_identity: DriftActingIdentity,
    authorization: ResolvedEditAuthorization,
    bash_call: &mut BashCallObservation,
) -> Result<(), DriftFingerprintError> {
    let filtered = filter_bash_writes(
        observation,
        repository,
        reservations,
        reporting,
        acting_identity,
        &mut bash_call.prior_baseline,
    );
    bash_call.dirty_files = BashObservation::Observed {
        authorization,
        paths: observation
            .cache_value
            .modified_paths()
            .into_iter()
            .cloned()
            .collect(),
        scope: if reporting.is_empty() || !observation.changes.has_changes_for(reporting) {
            ProtectionScope::DirtyFiles
        } else {
            ProtectionScope::AllChanges
        },
    };
    filtered
}

/// Name the files whose state in another worktree can change the answer of this drift call.
///
/// A cheap comparison judges its changed files and, for the files that a Bash hook must claim, each
/// dirty file. The reconciliation adds the files that active reservations hold. A full comparison
/// also judges committed files, so it needs the complete status.
fn foreign_holder_read(
    repository: &crate::git::RepositorySnapshot,
    prepared: &Result<PreparedDriftExecution, DriftExecutionError>,
) -> ForeignHolderRead {
    let Ok(PreparedDriftExecution::Observed(prepared)) = prepared else {
        return ForeignHolderRead::Complete;
    };
    let observation = &prepared.observation;
    if !matches!(observation.changes, ObservedDriftChanges::Cheap(_))
        || !matches!(
            PathCase::read(repository.context().common_git_directory()),
            Ok(PathCase::Sensitive)
        )
    {
        return ForeignHolderRead::Complete;
    }
    let mut files = observation.changes.changed_paths();
    files.extend(
        observation
            .cache_value
            .modified_paths()
            .into_iter()
            .cloned(),
    );
    ordering::normalize_paths(&mut files);
    ForeignHolderRead::Judged(files)
}

fn execute_inner(
    request: DriftRequest,
    repository: &crate::git::RepositorySnapshot,
    ledger: &Ledger,
    prepared: PreparedDriftExecution,
    reconciliation_report: &ReconciliationReport,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<Enrollment<DriftReport>, DriftExecutionError> {
    let worktree_context = repository.context();
    let ObservedDriftExecution {
        containment,
        initial_reservations,
        initial_subjects,
        cache_path,
        mut observation,
        acting_identity,
        resolved_edit_authorization,
        identity_validation,
    } = match prepared {
        PreparedDriftExecution::CompletedUnchanged(report) => {
            return Ok(Enrollment::Enrolled(*report));
        },
        PreparedDriftExecution::Observed(observed) => *observed,
    };
    observation.changes.select_unit_writes(
        repository,
        &reconciliation_report.repository_snapshot,
        &initial_reservations,
    )?;
    let reporting = initial_subjects.reporting.as_slice();
    let unchanged_drift_files = find_unchanged_drift_files(
        request,
        repository,
        &initial_reservations,
        reporting,
        acting_identity,
        &identity_validation,
        &observation,
    );
    if unchanged_drift_files.is_empty() && !observation.changes.has_changes_for(reporting) {
        let report = unchanged_report(repository, &cache_path, &observation, reporting);
        return Ok(Enrollment::Enrolled(report));
    }
    // This branch returns before `transact_classification` decides refusal, stating
    // `DriftScopeAcquisition::Permitted` without asking. Two facts make that right; both are
    // needed.
    //
    // The acquisition it performs is not unguarded: `claim_post_write_paths` goes through
    // `claim::acquire_first_touch`, which asks the same occupancy question through the same
    // `coordination_identity::validate_worktree_occupancy` from inside its own ledger
    // transaction. A second presented run reaching here is refused by the claim, not waved
    // through.
    //
    // The reported `Permitted` is a statement about this worktree, and it holds because
    // `reporting` is empty. Post-commit subject selection matches every `Active` reservation
    // whose actor worktree is this one, with the acting run deliberately dropped from the
    // filter (`PostCommitWideningSelection::resolve_post_commit`), so an empty reporting set
    // means no `Active` reservation exists here at all. Occupancy requires an `Active` holder,
    // so there is no incumbent for the question to find. Widening the reporting filter to ask
    // about the run would break that implication and this branch with it.
    let first_touch_required = matches!(
        initial_subjects.post_write_first_touch,
        PostWriteFirstTouchRequirement::Required
    );
    if reporting.is_empty() && first_touch_required {
        ledger.discard_retained_replay();
        let report =
            claim_unassigned_changes(&observation, recovery_command_line, capacity_recovery)?;
        finish_drift_fingerprint(repository, &report, &cache_path, &observation);
        return Ok(Enrollment::Enrolled(report));
    }
    let path_case = PathCase::read(repository.context().common_git_directory())?;
    let pre_lock_reservations = prepare_pre_lock_reservations(
        containment,
        initial_reservations,
        &reconciliation_report.journal_snapshot,
        repository,
        resolved_edit_authorization,
        &observation.changes,
        path_case,
    );
    let pre_lock_foreign_path_classification = classify_foreign_paths_before_lock(
        repository,
        &pre_lock_reservations.reservations,
        reporting,
        &observation,
        acting_identity,
        &reconciliation_report.repository_snapshot,
        path_case,
    )?;
    let drift_mutation_context = DriftMutationContext {
        request,
        ledger,
        worktree_context,
        acting_identity,
        resolved_edit_authorization,
        identity_validation,
        path_case,
        observation: &observation,
        pre_lock_foreign_path_classification: &pre_lock_foreign_path_classification,
        pre_lock_reservations: &pre_lock_reservations,
        unchanged_drift_files: &unchanged_drift_files,
    };
    let (mut report, maintenance) = classify_with_commit_names(&drift_mutation_context)?;
    maintenance.report_new_deletion(&reconciliation_report.retention_maintenance);
    // A refusal in `report.scope_acquisition` withholds every remaining acquisition: the
    // post-write first touch below, and the fingerprint publication that would move the
    // worktree's shared comparison baseline under the run that does occupy it. The previous
    // fingerprint is invalidated too: a clean commit can otherwise match an older empty
    // baseline and skip the next full comparison that would report this refusal. Nothing else
    // above is withheld, so the refused run's report states what its commit did before it
    // states that it may take nothing here.
    //
    // The unchanged early return sits outside that account entirely. An observation that finds
    // no change for any reporting subject publishes the fingerprint and returns above, before
    // the lock that decides refusal, so such a run is never refused and never told it was.
    if matches!(report.scope_acquisition, DriftScopeAcquisition::Permitted) && first_touch_required
    {
        ledger.discard_retained_replay();
        claim_post_write_paths(&observation, recovery_command_line, capacity_recovery)?
            .add_to(&mut report);
    }
    finish_drift_fingerprint(repository, &report, &cache_path, &observation);
    Ok(Enrollment::Enrolled(report))
}

/// Find the files without work that this run can remove from the reporting reservations.
///
/// A run that may not widen a reservation may not remove a file from it. The ledger transaction
/// asks the same question again.
fn find_unchanged_drift_files(
    request: DriftRequest,
    repository: &crate::git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reporting: &[ReservationId],
    acting_identity: DriftActingIdentity,
    identity_validation: &CoordinationIdentityValidationContext,
    observation: &FingerprintObservation,
) -> UnchangedDriftFiles {
    let permitted = acting_identity
        .run_for_mutation(request.reservation)
        .is_ok()
        && matches!(
            DriftRunValidation::resolve(identity_validation.resolved_edit_authorization())
                .authorize_scope_acquisition(
                    reservations,
                    repository.context(),
                    identity_validation
                ),
            Ok(DriftScopeAcquisition::Permitted)
        );
    if !permitted {
        return UnchangedDriftFiles::default();
    }
    UnchangedDriftFiles::find(
        repository,
        reservations,
        reporting,
        acting_identity.worktree(),
        observation,
    )
}

/// Claim the changed paths for a worktree that has no active reservation.
fn claim_unassigned_changes(
    observation: &FingerprintObservation,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<DriftReport, DriftExecutionError> {
    let attribution =
        claim_post_write_paths(observation, recovery_command_line, capacity_recovery)?;
    Ok(DriftReport {
        comparison:        observation.comparison,
        path_attribution:  attribution.outcome,
        results:           attribution.results,
        scope_acquisition: DriftScopeAcquisition::Permitted,
        unreserved_files:  Vec::new(),
    })
}

fn unchanged_report(
    repository: &crate::git::RepositorySnapshot,
    cache_path: &Path,
    observation: &FingerprintObservation,
    reporting: &[ReservationId],
) -> DriftReport {
    if !reporting.is_empty() {
        publish_drift_fingerprint(repository, cache_path, observation);
    }
    DriftReport::unchanged(observation.comparison, reporting)
}

fn finish_drift_fingerprint(
    repository: &crate::git::RepositorySnapshot,
    report: &DriftReport,
    cache_path: &Path,
    observation: &FingerprintObservation,
) {
    if matches!(report.scope_acquisition, DriftScopeAcquisition::Permitted)
        && !report.has_blocking_effect()
    {
        publish_drift_fingerprint(repository, cache_path, observation);
    } else {
        fingerprint::invalidate_fingerprint(cache_path);
        if !matches!(report.scope_acquisition, DriftScopeAcquisition::Permitted) {
            discard_failed_bash_observation(repository.repository_root());
        }
    }
}

fn publish_drift_fingerprint(
    repository: &crate::git::RepositorySnapshot,
    cache_path: &Path,
    observation: &FingerprintObservation,
) {
    fingerprint::publish_fingerprint(cache_path, &observation.cache_value);
    if !matches!(
        EngineAnswerOccasion::current(),
        EngineAnswerOccasion::CompletedBashCall
    ) {
        hook::refresh_baseline(repository, &observation.cache_value);
    }
}

/// Read acting-head containment before the lock and carry it into the replay.
fn prepare_pre_lock_reservations(
    prepared: DriftContainment,
    reservations: Arc<RetainedReservationSet>,
    journal_snapshot: &ReconciledJournalSnapshot,
    repository: &crate::git::RepositorySnapshot,
    resolved_edit_authorization: ResolvedEditAuthorization,
    changes: &ObservedDriftChanges,
    path_case: PathCase,
) -> PreLockReservations {
    let status = journal_snapshot.observed_reservations(&reservations);
    let containment = match prepared {
        DriftContainment::FromBash(observed) => observed,
        DriftContainment::Required => ActingHeadContainment::observe_for_drift(
            &reservations,
            repository,
            resolved_edit_authorization,
            &changes.changed_paths(),
            path_case,
        ),
    };
    PreLockReservations {
        reservations: Arc::unwrap_or_clone(reservations)
            .with_acting_head_containment(containment.clone()),
        containment,
        status,
    }
}

/// Refuse a drift invocation whose resolved identity is stale, then name what it acts as.
///
/// Only the staleness questions a session mapping or a worktree marker raises are answered
/// here. The same-worktree occupancy question belongs to the acquisition step and is asked
/// there, under the ledger lock, by [`DriftRunValidation::authorize_scope_acquisition`]:
/// answering it here aborts the invocation before [`observation::observe`] runs, which would
/// leave a second presented run's commits with no incursion record against any foreign holder
/// in the repository.
/// Classify changed foreign paths before the lock, reading any commits they name.
///
/// The pre-lock pass names the paths a phase committed into a present foreign holder's
/// scope; their commits are read here, outside the lock, so the locked pass judges each
/// such path against the holders in force when it was committed and the report naming
/// reuses the same batch. The lock holds no git, and nothing is read when there is
/// no such path.
fn classify_foreign_paths_before_lock(
    repository: &crate::git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reporting: &[ReservationId],
    observation: &FingerprintObservation,
    acting_identity: DriftActingIdentity,
    repository_snapshot: &RepositorySnapshot,
    path_case: PathCase,
) -> Result<PreLockForeignPathClassification, DriftExecutionError> {
    let classification = PreLockForeignPathClassification::build(
        reservations,
        reporting,
        &observation.changes,
        path_case,
    )?;
    let committed_foreign_path_history = provenance::read_committed_foreign_paths(
        repository,
        reservations,
        &observation.changes,
        acting_identity,
        repository_snapshot,
        &classification.committed_foreign_paths(),
    )?;
    Ok(classification.with_committed_history(committed_foreign_path_history))
}

fn validated_drift_identity(
    root: &Path,
    worktree_id: WorktreeId,
    reservations: &RetainedReservationSet,
    identity_validation: &CoordinationIdentityValidationContext,
) -> Result<DriftActingIdentity, DriftExecutionError> {
    let resolved_edit_authorization = identity_validation.resolved_edit_authorization();
    if resolved_edit_authorization.worktree_id != worktree_id {
        return Err(DriftExecutionError::Ledger(
            LedgerError::WorktreeIdentityMismatch {
                path:        root.to_owned(),
                observed_id: worktree_id,
                holder:      resolved_edit_authorization.worktree_id,
            },
        ));
    }
    coordination_identity::validate_coordination_identity(reservations, identity_validation)?;
    Ok(DriftActingIdentity::resolve(
        resolved_edit_authorization,
        reservations,
    ))
}

/// Whether this run can compare the current worktree now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WorktreeComparability {
    /// The worktree has an identity and Git has no pending operation.
    Comparable(WorktreeId),
    /// No identity has been recorded yet for the worktree.
    IdentityNotRecorded,
    /// Git has a pending operation, so its intermediate changes are not lane work.
    DeferredPendingOperation,
}

/// Whether drift should observe the worktree or return its completed no-change report.
enum WorktreeComparisonReadiness {
    /// The worktree can proceed to fingerprint observation.
    Ready(WorktreeId),
    /// No worktree comparison ran and the empty unchanged report is complete.
    CompletedUnchanged(Box<DriftReport>),
}

/// Determine whether this run can compare the current worktree now.
///
/// A post-commit run stands aside for a worktree with no recorded identity, and every run
/// stands aside while Git records a rebase, merge, cherry-pick, or revert in progress.
/// Their intermediate paths and history are not this phase's edits. This decision
/// precedes fingerprint observation and committed-path attribution, including upstream
/// lookup, so none of those reads can acquire or accuse paths from a pending operation.
fn comparable_worktree(
    worktree_context: &WorktreeContext,
    request: &DriftRequest,
) -> Result<WorktreeComparability, DriftExecutionError> {
    let worktree_id =
        match ledger::read_worktree_identity(worktree_context.administrative_directory()) {
            Ok(worktree_id) => worktree_id,
            Err(LedgerError::Io(error))
                if matches!(
                    request.reservation,
                    DriftReservationSelection::EveryActiveForPostCommit { .. }
                ) && error.cause().kind() == ErrorKind::NotFound =>
            {
                return Ok(WorktreeComparability::IdentityNotRecorded);
            },
            Err(error) => return Err(error.into()),
        };
    Ok(
        match WorktreeOperation::observe(worktree_context.administrative_directory()) {
            WorktreeOperation::Idle => WorktreeComparability::Comparable(worktree_id),
            WorktreeOperation::Rebase
            | WorktreeOperation::Merge
            | WorktreeOperation::CherryPick
            | WorktreeOperation::Revert => WorktreeComparability::DeferredPendingOperation,
        },
    )
}

/// Convert worktree comparability into either observation readiness or a final report.
fn prepare_worktree_comparison(
    comparability: WorktreeComparability,
    comparison: DriftComparisonChoice,
) -> WorktreeComparisonReadiness {
    match comparability {
        WorktreeComparability::Comparable(worktree_id) => {
            WorktreeComparisonReadiness::Ready(worktree_id)
        },
        WorktreeComparability::IdentityNotRecorded
        | WorktreeComparability::DeferredPendingOperation => {
            WorktreeComparisonReadiness::CompletedUnchanged(Box::new(DriftReport::unchanged(
                comparison.report_mode(),
                &[],
            )))
        },
    }
}

fn claim_post_write_paths(
    observation: &FingerprintObservation,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<PostWritePathAttribution, DriftExecutionError> {
    let paths = match observation.post_write_claim_subject() {
        PostWriteClaimSubject::NoModifiedPath => {
            return Ok(PostWritePathAttribution {
                outcome: DriftPathAttributionOutcome::NotNeeded,
                results: Vec::new(),
            });
        },
        PostWriteClaimSubject::ModifiedPaths(paths) => paths,
    };
    let authorship = observation.post_write_authorship();
    let declared_scopes = DeclaredReservationScopeSet::from_file_paths(paths)
        .map_err(PostWriteClaimRejection::InvalidDeclaredScopes)
        .map_err(DriftExecutionError::PostWriteClaimRejected)?;
    let acquisition = claim::acquire_first_touch(
        FirstTouchClaimRequest {
            declared_scopes,
            conflict_handling: FirstTouchConflictHandling::ProtectFreePaths,
        },
        recovery_command_line,
        capacity_recovery,
    )?;
    match acquisition {
        Enrollment::Enrolled(FirstTouchClaimExecution::Acquired {
            acquisition,
            scopes,
            conflicts:
                FirstTouchConflictOutcome::None | FirstTouchConflictOutcome::AnsweredByDefault { .. },
        }) => {
            let results = first_touch_results(&acquisition);
            Ok(PostWritePathAttribution {
                outcome: DriftPathAttributionOutcome::FirstTouchReserved {
                    acquisition,
                    scopes,
                },
                results,
            })
        },
        // `FirstTouchClaimExecution::Acquired` protects free paths either way. Accusing the
        // foreign-held remainder requires known authorship: `PostWriteAuthorship::Indeterminate`
        // reports only acquired protection, because those paths may predate the call and cannot
        // establish that this caller's write entered a reservation.
        Enrollment::Enrolled(FirstTouchClaimExecution::Acquired {
            acquisition,
            scopes,
            conflicts:
                FirstTouchConflictOutcome::PostWriteIncursion {
                    scopes: conflicting_scopes,
                    conflicts,
                },
        }) => {
            let results = first_touch_results(&acquisition);
            let outcome = match authorship {
                PostWriteAuthorship::ThisCall => DriftPathAttributionOutcome::IncursionDetected {
                    paths: paths_from_scopes(&conflicting_scopes)?,
                    conflicts,
                    protection: PostWriteFreePathProtection::Acquired {
                        acquisition,
                        scopes,
                    },
                },
                PostWriteAuthorship::Indeterminate => {
                    DriftPathAttributionOutcome::FirstTouchReserved {
                        acquisition,
                        scopes,
                    }
                },
            };
            Ok(PostWritePathAttribution { outcome, results })
        },
        // `FirstTouchClaimExecution::Blocked` protects nothing, so
        // `PostWriteAuthorship::Indeterminate` has neither an acquisition to report nor standing
        // to accuse, and reports nothing.
        Enrollment::Enrolled(FirstTouchClaimExecution::Blocked { scopes, conflicts }) => {
            let outcome = match authorship {
                PostWriteAuthorship::ThisCall => DriftPathAttributionOutcome::IncursionDetected {
                    paths: paths_from_scopes(&scopes)?,
                    conflicts,
                    protection: PostWriteFreePathProtection::NotAcquired,
                },
                PostWriteAuthorship::Indeterminate => DriftPathAttributionOutcome::NotNeeded,
            };
            Ok(PostWritePathAttribution {
                outcome,
                results: Vec::new(),
            })
        },
        Enrollment::Enrolled(FirstTouchClaimExecution::ReservationLimitReached(maximum)) => {
            Err(DriftExecutionError::PostWriteClaimRejected(
                PostWriteClaimRejection::ReservationLimitReached(maximum),
            ))
        },
        Enrollment::Unconfigured {
            expected_configuration_path,
        } => Err(DriftExecutionError::PostWriteClaimRejected(
            PostWriteClaimRejection::EnrollmentDisappeared(expected_configuration_path),
        )),
    }
}

fn first_touch_results(acquisition: &ReservationAcquisition) -> Vec<ReservationDriftResult> {
    std::iter::once(acquisition.reservation_id)
        .chain(
            acquisition
                .additional_acquisitions
                .iter()
                .map(|extra| extra.reservation_id),
        )
        .map(|reservation_id| ReservationDriftResult::Unchanged { reservation_id })
        .collect()
}

fn paths_from_scopes(
    scopes: &ReservationScopeSet,
) -> Result<UnattributedDriftPathSet, DriftExecutionError> {
    UnattributedDriftPathSet::try_from(
        scopes
            .as_slice()
            .iter()
            .map(|scope| scope.path.clone())
            .collect::<Vec<_>>(),
    )
    .map_err(|_| {
        DriftExecutionError::PostWriteClaimRejected(PostWriteClaimRejection::MissingChangedPath)
    })
}

/// Classify under the ledger lock, then name the commits of each incursion in the report.
fn classify_with_commit_names(
    context: &DriftMutationContext<'_>,
) -> Result<(DriftReport, RetentionMaintenance), DriftExecutionError> {
    let (mut report, maintenance) = transact_classification(context)?;
    provenance::name_incursion_commits(
        &context.pre_lock_reservations.reservations,
        &context.observation.changes,
        context
            .pre_lock_foreign_path_classification
            .committed_history(),
        &mut report,
    );
    Ok((report, maintenance))
}

/// Prepare classification before acquisition, then commit only against its journal generation.
fn transact_classification(
    context: &DriftMutationContext<'_>,
) -> Result<(DriftReport, RetentionMaintenance), DriftExecutionError> {
    let actor_run = context
        .acting_identity
        .run_for_mutation(context.request.reservation)?
        .into_coordination_run_id();
    let journal_mutation_actor = context
        .resolved_edit_authorization
        .journal_mutation_actor_for(actor_run);
    let outcome = context.ledger.transact_reconciliation(
        journal_mutation_actor.worktree_id,
        journal_mutation_actor.coordination_run_id,
        |state| {
            let reservations = match state.reservations() {
                Ok(reservations) => context
                    .pre_lock_reservations
                    .at(state.replay_position(), reservations),
                Err(error) => {
                    return ReconciliationValidation::Reject(DriftTransactionRejection::Replay(
                        error,
                    ));
                },
            };
            let acquisition = match DriftRunValidation::resolve(context.resolved_edit_authorization)
                .authorize_scope_acquisition(
                    &reservations,
                    context.worktree_context,
                    &context.identity_validation,
                ) {
                Ok(acquisition) => acquisition,
                Err(error) => {
                    return ReconciliationValidation::Reject(
                        DriftTransactionRejection::CoordinationIdentity(error),
                    );
                },
            };
            let subjects = match context
                .request
                .reservation
                .resolve(&reservations, context.acting_identity)
            {
                Ok(subject_ids) => subject_ids,
                Err(error) => {
                    return ReconciliationValidation::Reject(DriftTransactionRejection::Selection(
                        error,
                    ));
                },
            };
            match classification::classify_locked(
                &reservations,
                &subjects,
                &context.observation.changes,
                context.pre_lock_foreign_path_classification,
                context.path_case,
                context.observation.comparison,
                acquisition.widening_authorization(),
            ) {
                Ok(mut decision) => {
                    if matches!(acquisition, DriftScopeAcquisition::Permitted) {
                        context
                            .unchanged_drift_files
                            .remove_from(&reservations, &mut decision);
                    }
                    let mut report = decision.report;
                    // `DriftScopeAcquisition::RefusedToSecondRun` means the run holds nothing here,
                    // so no subject can carry its entry into the incumbent's own scopes:
                    // the incumbent is the subject, and a
                    // reservation never enters its own scopes. The same locked reservation set
                    // that answered the occupancy question answers this one.
                    if let DriftScopeAcquisition::RefusedToSecondRun { .. } = acquisition
                        && let RefusedRunPathEntry::HoldersEntered(attribution) =
                            classification::attribute_refused_run_entry(
                                &reservations,
                                &context.observation.changes,
                                context.pre_lock_foreign_path_classification,
                                IssuingWorktreeRun {
                                    coordination_run_id: actor_run,
                                    worktree_id:         journal_mutation_actor.worktree_id,
                                },
                                context.path_case,
                            )
                    {
                        report.path_attribution = *attribution;
                    }
                    report.scope_acquisition = acquisition;
                    ReconciliationValidation::Apply {
                        operations:             decision.operations,
                        cover_actors:           std::collections::HashMap::default(),
                        recoverable_operations: Vec::new(),
                        action:                 report,
                    }
                },
                Err(error) => {
                    ReconciliationValidation::Reject(DriftTransactionRejection::Replay(error))
                },
            }
        },
        |report, _, failures| Ok::<_, Infallible>((report, failures.head_maintenance.clone())),
    );
    finish_classification(outcome)
}

/// Return pending deletions with the report.
fn finish_classification(
    outcome: Result<
        LedgerReconciliationOutcome<DriftTransactionRejection, (DriftReport, RetentionMaintenance)>,
        LedgerCommittedActionError<Infallible>,
    >,
) -> Result<(DriftReport, RetentionMaintenance), DriftExecutionError> {
    match outcome {
        Ok(LedgerReconciliationOutcome::Appended { output, .. }) => Ok(output),
        Ok(LedgerReconciliationOutcome::Rejected(rejection)) => Err(rejection.into()),
        Err(LedgerCommittedActionError::Transaction(error)) => {
            Err(DriftExecutionError::Transaction(error))
        },
        Err(LedgerCommittedActionError::Action(error)) => match error {},
    }
}

/// A drift command failed before it could publish a coherent result.
#[derive(Debug)]
enum DriftExecutionError {
    Ledger(LedgerError),
    Replay(ReservationReplayError),
    Selection(DriftSelectionError),
    Fingerprint(DriftFingerprintError),
    PathCase(PathCaseError),
    Transaction(LedgerTransactionError),
    Claim(ClaimError),
    CoordinationIdentity(CoordinationIdentityRejection),
    /// The session index does not hold the claims from before an update yet.
    EarlierClaimsNotRead,
    PostWriteClaimRejected(PostWriteClaimRejection),
}

#[derive(Debug)]
enum PostWriteClaimRejection {
    InvalidDeclaredScopes(DeclaredReservationScopeSetError),
    ReservationLimitReached(u32),
    EnrollmentDisappeared(PathBuf),
    MissingChangedPath,
}

impl Display for DriftExecutionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ledger(error) => error.fmt(formatter),
            Self::Replay(error) => error.fmt(formatter),
            Self::Selection(error) => error.fmt(formatter),
            Self::Fingerprint(error) => error.fmt(formatter),
            Self::PathCase(error) => error.fmt(formatter),
            Self::Transaction(error) => error.fmt(formatter),
            Self::Claim(error) => error.fmt(formatter),
            Self::CoordinationIdentity(rejection) => rejection.fmt(formatter),
            Self::EarlierClaimsNotRead => {
                formatter.write_str("the session index does not hold the earlier claims yet")
            },
            Self::PostWriteClaimRejected(rejection) => rejection.fmt(formatter),
        }
    }
}

impl PostWriteClaimRejection {
    fn diagnostic(&self, root: &Path) -> String {
        let action = match self {
            Self::InvalidDeclaredScopes(_) | Self::MissingChangedPath => {
                "Run `git status --short` to check the changed paths."
            },
            Self::ReservationLimitReached(_) => {
                "Run `cargo-berth board --json` to find finished reservations to release."
            },
            Self::EnrollmentDisappeared(_) => {
                "Restore the configuration. Run `cargo-berth board --json` to verify enrollment."
            },
        };
        format!(
            "Cannot claim after the write in {}: {self}. {action}",
            root.display()
        )
    }
}

impl Display for PostWriteClaimRejection {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDeclaredScopes(error) => error.fmt(formatter),
            Self::ReservationLimitReached(maximum) => write!(
                formatter,
                "repository policy permits at most {maximum} live reservations"
            ),
            Self::EnrollmentDisappeared(expected_configuration_path) => write!(
                formatter,
                "repository enrollment disappeared while claiming; expected {}",
                expected_configuration_path.display()
            ),
            Self::MissingChangedPath => formatter.write_str("no path changed"),
        }
    }
}

impl Error for DriftExecutionError {}

impl From<LedgerError> for DriftExecutionError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

impl From<ReservationReplayError> for DriftExecutionError {
    fn from(error: ReservationReplayError) -> Self { Self::Replay(error) }
}

impl From<DriftSelectionError> for DriftExecutionError {
    fn from(error: DriftSelectionError) -> Self { Self::Selection(error) }
}

impl From<DriftFingerprintError> for DriftExecutionError {
    fn from(error: DriftFingerprintError) -> Self { Self::Fingerprint(error) }
}

impl From<PathCaseError> for DriftExecutionError {
    fn from(error: PathCaseError) -> Self { Self::PathCase(error) }
}

impl From<ClaimError> for DriftExecutionError {
    fn from(error: ClaimError) -> Self { Self::Claim(error) }
}

impl From<CoordinationIdentityValidationError> for DriftExecutionError {
    fn from(error: CoordinationIdentityValidationError) -> Self {
        match error {
            CoordinationIdentityValidationError::Rejected(rejection) => {
                Self::CoordinationIdentity(rejection)
            },
            CoordinationIdentityValidationError::InvalidCanonicalWorktreeRoot(path) => {
                Self::Ledger(LedgerError::InvalidCanonicalWorktreeRoot(path))
            },
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "tests should panic on unexpected fixture and preparation states"
)]
mod tests {
    use std::fs;
    use std::io;
    use std::io::ErrorKind;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::Arc;

    use cargo_berth_test_support::CommandDeadlineExt as _;
    use cargo_berth_test_support::copy_git_repository_seed;
    use cargo_berth_test_support::fixture_git_command;
    use serde_json::Value;
    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::BashCallObservation;
    use super::DriftExecutionError;
    use super::DriftSelectionError;
    use super::PostWriteClaimRejection;
    use super::PreparedDriftExecution;
    use super::execute_inner;
    use super::prepare_drift_execution;
    use crate::config::BerthConfig;
    use crate::config::Enrollment;
    use crate::coordination_identity::RecoveryCommandLine;
    use crate::drift::constants::DRIFT_CACHE_FILE_PREFIX;
    use crate::drift::identity::DriftScopeAcquisition;
    use crate::drift::report::DriftComparisonMode;
    use crate::drift::report::DriftEffect;
    use crate::drift::report::DriftPathAttributionOutcome;
    use crate::drift::report::DriftReport;
    use crate::drift::report::ReservationDriftResult;
    use crate::drift::selection::DriftComparisonChoice;
    use crate::drift::selection::DriftRequest;
    use crate::drift::selection::DriftReservationSelection;
    use crate::drift::selection::PostCommitWideningSelection;
    use crate::git;
    use crate::ids::CoordinationRunId;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger;
    use crate::ledger::JournalOperation;
    use crate::ledger::Ledger;
    use crate::ledger::LedgerError;
    use crate::ledger::LedgerTransactionOutcome;
    use crate::ledger::TransactionValidation;
    use crate::ledger::WorktreeContext;
    use crate::output::OutputEnvelope;
    use crate::reconcile;
    use crate::reconcile::ForeignHolderRead;
    use crate::reconcile::ObservedReservationsStatus;
    use crate::reconcile::ReconciledDriftPreflight;
    use crate::reservation::MergeExtent;
    use crate::scope::DeclaredReservationScopeSetError;
    use crate::verb::claim::ClaimCapacityRecovery;

    struct WorktreeComparisonFixture {
        repository:       TempDir,
        worktree_context: WorktreeContext,
    }

    impl WorktreeComparisonFixture {
        fn new() -> Self {
            let repository = tempdir().expect("temporary repository should exist");
            let git_directory = repository.path().join(".git");
            fs::create_dir(&git_directory).expect("git administrative directory should exist");
            fs::write(git_directory.join("HEAD"), "ref: refs/heads/main\n")
                .expect("git HEAD should exist");
            fs::create_dir(git_directory.join("objects")).expect("git objects should exist");
            fs::create_dir(git_directory.join("refs")).expect("git refs should exist");
            let worktree_context = WorktreeContext::discover(repository.path())
                .expect("worktree should be discovered");
            Self {
                repository,
                worktree_context,
            }
        }

        fn fingerprint_cache_paths(&self) -> Vec<PathBuf> {
            let cache_directory = self.repository.path().join(".git/cargo-berth");
            fs::read_dir(cache_directory).map_or_else(
                |_| Vec::new(),
                |entries| {
                    entries
                        .filter_map(Result::ok)
                        .filter(|entry| {
                            entry
                                .file_name()
                                .to_str()
                                .is_some_and(|name| name.starts_with(DRIFT_CACHE_FILE_PREFIX))
                        })
                        .map(|entry| entry.path())
                        .collect()
                },
            )
        }

        fn assert_worktree_identity_absent(&self) {
            let error =
                ledger::read_worktree_identity(self.worktree_context.administrative_directory())
                    .expect_err("worktree identity file should remain absent");
            let LedgerError::Io(error) = error else {
                panic!("missing worktree identity should report a filesystem error");
            };
            assert_eq!(error.cause().kind(), ErrorKind::NotFound);
        }
    }

    #[test]
    fn invalid_drift_input_names_the_worktree() {
        let root = PathBuf::from("/repo");
        assert_eq!(
            DriftSelectionError::NoPostCommitCandidate.diagnostic(&root),
            "Cannot select a reservation for drift in /repo: post-commit drift found no active reservation candidate"
        );
        assert_eq!(
            DriftSelectionError::UnidentifiedActingRun.diagnostic(&root),
            "Cannot select a reservation for drift in /repo: drift requires a live session mapping, active coordination-run marker, or CARGO_BERTH_RUN"
        );
        assert_eq!(
            PostWriteClaimRejection::ReservationLimitReached(4).diagnostic(&root),
            "Cannot claim after the write in /repo: repository policy permits at most 4 live reservations. Run `cargo-berth board --json` to find finished reservations to release."
        );
        assert_eq!(
            PostWriteClaimRejection::InvalidDeclaredScopes(DeclaredReservationScopeSetError::Empty)
                .diagnostic(&root),
            "Cannot claim after the write in /repo: provide at least one reservation path and retry. Run `git status --short` to check the changed paths."
        );
        assert_eq!(
            PostWriteClaimRejection::EnrollmentDisappeared("/repo/config".into()).diagnostic(&root),
            "Cannot claim after the write in /repo: repository enrollment disappeared while claiming; expected /repo/config. Restore the configuration. Run `cargo-berth board --json` to verify enrollment."
        );
        assert_eq!(
            PostWriteClaimRejection::MissingChangedPath.diagnostic(&root),
            "Cannot claim after the write in /repo: no path changed. Run `git status --short` to check the changed paths."
        );
    }

    #[test]
    fn drift_reports_no_change_when_worktree_identity_is_not_recorded() {
        let worktree_comparison_fixture = WorktreeComparisonFixture::new();
        let drift_request = post_commit_request();

        worktree_comparison_fixture.assert_worktree_identity_absent();
        let prepared = prepare_drift_execution(
            drift_request,
            &crate::git::RepositorySnapshot::new(
                worktree_comparison_fixture.worktree_context.clone(),
            ),
            Arc::default(),
            &RecoveryCommandLine::current_process(),
            &mut BashCallObservation::default(),
        )
        .expect("missing post-commit identity should be accepted");

        worktree_comparison_fixture.assert_worktree_identity_absent();
        assert_eq!(
            worktree_comparison_fixture.fingerprint_cache_paths(),
            [] as [PathBuf; 0]
        );
        assert_unchanged_empty_report(prepared);
        assert_eq!(
            worktree_comparison_fixture.fingerprint_cache_paths(),
            [] as [PathBuf; 0]
        );
    }

    #[test]
    fn drift_reports_no_change_while_a_git_operation_is_pending() {
        let worktree_comparison_fixture = WorktreeComparisonFixture::new();
        ledger::resolve_identity(&worktree_comparison_fixture.worktree_context)
            .expect("worktree identity should be available");
        for marker in [
            "rebase-merge",
            "rebase-apply",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
        ] {
            let marker_path = worktree_comparison_fixture
                .worktree_context
                .administrative_directory()
                .join(marker);
            fs::write(&marker_path, "pending").expect("operation marker should exist");

            let prepared = prepare_drift_execution(
                post_commit_request(),
                &crate::git::RepositorySnapshot::new(
                    worktree_comparison_fixture.worktree_context.clone(),
                ),
                Arc::default(),
                &RecoveryCommandLine::current_process(),
                &mut BashCallObservation::default(),
            )
            .expect("pending operation should defer comparison");

            assert_eq!(
                worktree_comparison_fixture.fingerprint_cache_paths(),
                [] as [PathBuf; 0]
            );
            assert_unchanged_empty_report(prepared);
            assert_eq!(
                worktree_comparison_fixture.fingerprint_cache_paths(),
                [] as [PathBuf; 0]
            );
            fs::remove_file(marker_path).expect("operation should end");
        }
    }

    const CHANGED_FILE: &str = "changed.txt";
    const CLAIMED_FILE: &str = "claimed.txt";
    const NEW_FILE: &str = "new.txt";

    /// A repository with one active reservation and one changed file outside its scope.
    struct ChangedFileFixture {
        directory:      TempDir,
        reservation_id: ReservationId,
    }

    impl ChangedFileFixture {
        /// Reconcile the change one time, then store a checkpoint of the complete journal.
        fn new() -> Self {
            let directory = copy_git_repository_seed("drift-changed-file", build_changed_file_seed);
            let root = directory.path();
            Ledger::initialize(root).expect("ledger should initialize");
            BerthConfig::exclude_from_git(&root.join(".git"))
                .expect("configuration should be excluded");
            let context = WorktreeContext::discover(root).expect("worktree should be discovered");
            let worktree = ledger::worktree_identity(
                context.administrative_directory(),
                context.worktree_kind(),
            )
            .expect("worktree identity should be available");
            let run = CoordinationRunId::new();
            let reservation_id = append_file_claim(root, worktree.id, run, CLAIMED_FILE);
            context
                .publish_coordination_run_marker(run)
                .expect("run marker should publish");
            fs::write(root.join(CHANGED_FILE), "changed content\n").expect("file should change");
            assert!(matches!(
                reconcile::reconcile_for_drift(root, |_, _, _| ((), ForeignHolderRead::Complete)),
                Ok(Enrollment::Enrolled(_))
            ));
            Ledger::open(root)
                .expect("ledger should open")
                .write_replay_checkpoint_for_test()
                .expect("checkpoint should store");
            Self {
                directory,
                reservation_id,
            }
        }

        fn root(&self) -> &Path { self.directory.path() }

        const fn request(&self) -> DriftRequest {
            DriftRequest {
                comparison:  DriftComparisonChoice::FullPhaseStart,
                reservation: DriftReservationSelection::Explicit(self.reservation_id),
            }
        }

        fn observe(
            &self,
        ) -> ReconciledDriftPreflight<Result<PreparedDriftExecution, DriftExecutionError>> {
            let mut bash_call = BashCallObservation::default();
            let recovery_command_line = RecoveryCommandLine::current_process();
            let Enrollment::Enrolled(preflight) =
                reconcile::reconcile_for_drift(self.root(), |repository, _, reservations| {
                    let prepared = prepare_drift_execution(
                        self.request(),
                        repository,
                        reservations,
                        &recovery_command_line,
                        &mut bash_call,
                    );
                    (prepared, ForeignHolderRead::Complete)
                })
                .expect("drift preflight should reconcile")
            else {
                panic!("the fixture repository should be enrolled");
            };
            preflight
        }

        fn execute(
            &self,
            preflight: ReconciledDriftPreflight<
                Result<PreparedDriftExecution, DriftExecutionError>,
            >,
        ) -> DriftReport {
            let ReconciledDriftPreflight {
                repository,
                report,
                ledger,
                observation,
            } = preflight;
            let Enrollment::Enrolled(drift_report) = execute_inner(
                self.request(),
                &repository,
                &ledger,
                observation.expect("drift should observe the change"),
                &report,
                &RecoveryCommandLine::current_process(),
                &mut ClaimCapacityRecovery::default(),
            )
            .expect("drift should execute") else {
                panic!("the fixture repository should stay enrolled");
            };
            drift_report
        }
    }

    fn build_changed_file_seed(root: &Path) -> io::Result<()> {
        fixture_git(root, &["init", "--quiet", "--initial-branch=main"])?;
        fixture_git(root, &["config", "user.name", "Drift Test"])?;
        fixture_git(root, &["config", "user.email", "drift@example.com"])?;
        fs::write(root.join(CLAIMED_FILE), "claimed\n")?;
        fs::write(root.join(CHANGED_FILE), "original\n")?;
        fixture_git(root, &["add", "."])?;
        fixture_git(root, &["commit", "--quiet", "-m", "initial"])
    }

    fn fixture_git(root: &Path, arguments: &[&str]) -> io::Result<()> {
        let output = fixture_git_command()
            .args(arguments)
            .current_dir(root)
            .bounded_output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ))
        }
    }

    /// Append a claim with a separate ledger handle, as another process does.
    fn append_file_claim(
        root: &Path,
        worktree: WorktreeId,
        run: CoordinationRunId,
        path: &str,
    ) -> ReservationId {
        let reservation_id = ReservationId::new();
        let head = git::head_object_id(root).expect("fixture HEAD should resolve");
        let claim: JournalOperation = serde_json::from_value(serde_json::json!({
            "op": "claim",
            "reservation_id": reservation_id,
            "scopes": [{"path": path, "kind": "file"}],
            "source": {"kind": "explicit"},
            "purpose": {"kind": "not_provided_by_caller"},
            "trunk_at_claim": head,
            "head_snapshot": {"kind": "branch", "full_ref": "refs/heads/main", "head": head},
            "phase_start_head": head,
            "worktree_root": root.canonicalize().expect("fixture root should canonicalize"),
            "worktree_administrative_locator": ".",
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": "presented"
        }))
        .expect("claim should decode");
        let outcome = Ledger::open(root)
            .expect("ledger should open")
            .transact(worktree, run, |_| {
                TransactionValidation::<()>::Append(Box::new(claim.clone()))
            })
            .expect("claim should append");
        assert!(matches!(outcome, LedgerTransactionOutcome::Appended { .. }));
        reservation_id
    }

    #[test]
    fn a_changed_drift_call_decodes_the_complete_checkpoint_once() {
        let fixture = ChangedFileFixture::new();
        let ledger = Ledger::open(fixture.root()).expect("ledger should open");
        let (journal, complete_decode) =
            ledger::count_checkpoint_part_decodes(|| ledger.read_validated_journal());
        assert!(journal.is_ok());
        assert_ne!(complete_decode, 0);

        let (report, drift_decode) =
            ledger::count_checkpoint_part_decodes(|| fixture.execute(fixture.observe()));

        assert!(report.has_reportable_effect());
        assert_eq!(drift_decode, complete_decode);
    }

    #[test]
    fn drift_reads_an_append_after_its_observation_without_a_new_checkpoint_decode() {
        let fixture = ChangedFileFixture::new();
        let preflight = fixture.observe();
        let Ok(PreparedDriftExecution::Observed(observed)) = &preflight.observation else {
            panic!("drift should observe the change");
        };
        assert!(
            matches!(
                preflight
                    .report
                    .journal_snapshot
                    .observed_reservations(&observed.initial_reservations),
                ObservedReservationsStatus::CurrentAt(_)
            ),
            "the report should share the observed reservation set"
        );
        append_file_claim(
            fixture.root(),
            WorktreeId::new(),
            CoordinationRunId::new(),
            CHANGED_FILE,
        );

        let (report, drift_decode) =
            ledger::count_checkpoint_part_decodes(|| fixture.execute(preflight));

        assert!(
            report.has_blocking_effect(),
            "drift must report the foreign claim: {report:?}"
        );
        assert_eq!(drift_decode, 0);
    }

    /// The changed path had no holder at the observation, so the later claim is a collision, which
    /// has no journal record. The new file shows that drift appends to the replacement.
    #[test]
    fn drift_reads_a_journal_that_was_replaced_after_its_observation() {
        let fixture = ChangedFileFixture::new();
        fs::write(fixture.root().join(NEW_FILE), "new\n").expect("new file should write");
        let preflight = fixture.observe();
        let foreign = append_file_claim(
            fixture.root(),
            WorktreeId::new(),
            CoordinationRunId::new(),
            CHANGED_FILE,
        );
        let ledger = Ledger::open(fixture.root()).expect("ledger should open");
        let journal = ledger.journal_path();
        let inode = |path: &Path| fs::metadata(path).expect("journal should exist").ino();
        let observed_inode = inode(journal);
        let replacement = journal.with_extension("replacement");
        fs::copy(journal, &replacement).expect("replacement should copy");
        fs::rename(&replacement, journal).expect("replacement should publish");
        let replaced_inode = inode(journal);
        assert_ne!(replaced_inode, observed_inode);
        let before = ledger
            .journal_events_for_test()
            .expect("journal should decode");

        let report = fixture.execute(preflight);

        let [ReservationDriftResult::Changed { effects, .. }] = report.results.as_slice() else {
            panic!("drift should change one reservation: {report:?}");
        };
        let [
            DriftEffect::Widened {
                added_scopes: reported_scopes,
            },
            DriftEffect::Collision {
                foreign_reservation_ids,
                paths,
            },
        ] = effects.as_slice()
        else {
            panic!("drift should widen one path and refuse the other: {effects:?}");
        };
        assert_eq!(foreign_reservation_ids.as_slice(), [foreign]);
        assert_eq!(
            paths.as_slice(),
            [CHANGED_FILE.parse().expect("path should parse")]
        );
        let after = ledger
            .journal_events_for_test()
            .expect("journal should decode");
        assert_eq!(inode(journal), replaced_inode);
        assert_eq!(after[..before.len()], before);
        let [appended] = &after[before.len()..] else {
            panic!("drift should record one widening: {after:?}");
        };
        let JournalOperation::Widen {
            reservation_id,
            added_scopes,
            ..
        } = &appended.operation
        else {
            panic!("drift should record a widening: {appended:?}");
        };
        assert_eq!(*reservation_id, fixture.reservation_id);
        assert_eq!(added_scopes, reported_scopes);
        assert_eq!(
            serde_json::to_value(added_scopes).expect("scopes should serialize"),
            serde_json::json!([{"path": NEW_FILE, "kind": "file"}])
        );
        ledger
            .read_validated_journal()
            .expect("the journal and its projection should agree");
    }

    /// Another process claims a file after this call reads the reservations. The reconciliation
    /// then prepares again, and that preparation must judge the file in each other worktree.
    #[test]
    fn a_claim_during_a_drift_call_adds_its_file_to_the_judged_files() {
        let fixture = ChangedFileFixture::new();
        fs::write(fixture.root().join(NEW_FILE), "new\n").expect("new file should write");
        let directory = tempdir().expect("folder should be created");
        let acting = directory.path().join("acting");
        fixture_git(
            fixture.root(),
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                acting.to_str().expect("path should be UTF-8"),
            ],
        )
        .expect("worktree should be added");

        let preflight = reconcile::reconcile_for_drift(&acting, |_, _, _| {
            append_file_claim(
                fixture.root(),
                WorktreeId::new(),
                CoordinationRunId::new(),
                NEW_FILE,
            );
            ((), ForeignHolderRead::Judged(Vec::new()))
        });

        assert!(matches!(preflight, Ok(Enrollment::Enrolled(_))));
        let events = Ledger::open(fixture.root())
            .expect("ledger should open")
            .journal_events_for_test()
            .expect("journal should decode");
        let new_file = NEW_FILE.parse().expect("path should parse");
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
    }

    fn post_commit_request() -> DriftRequest {
        DriftRequest {
            comparison:  DriftComparisonChoice::FullPhaseStart,
            reservation: DriftReservationSelection::EveryActiveForPostCommit {
                widening: PostCommitWideningSelection::SessionMappingOrSingleCandidate,
            },
        }
    }

    fn assert_unchanged_empty_report(prepared: PreparedDriftExecution) {
        let PreparedDriftExecution::CompletedUnchanged(report) = prepared else {
            panic!("non-comparable worktree should complete without observation");
        };
        let report = *report;
        assert_eq!(
            report,
            DriftReport {
                comparison:        DriftComparisonMode::FullPhaseStart,
                path_attribution:  DriftPathAttributionOutcome::NotNeeded,
                results:           Vec::new(),
                scope_acquisition: DriftScopeAcquisition::Permitted,
                unreserved_files:  Vec::new(),
            }
        );
        assert!(!report.has_reportable_effect());
        assert!(!report.has_blocking_effect());

        let output_envelope = serde_json::to_value(OutputEnvelope::drift(
            crate::drift::DriftOutcome::Checked(Box::new(report)),
        ))
        .expect("drift output should serialize");
        assert_eq!(output_envelope["status"], "clear");
        assert_eq!(output_envelope["exit_code"], 0);
        assert_eq!(output_envelope["reservations"], Value::Array(Vec::new()));
        assert_eq!(output_envelope["blocked_by"], Value::Array(Vec::new()));
        assert_eq!(output_envelope["payload"]["kind"], "drift");
        assert_eq!(
            output_envelope["payload"]["data"]["widening"]["status"],
            "not_needed"
        );
        assert_eq!(
            output_envelope["payload"]["data"]["results"],
            Value::Array(Vec::new())
        );
    }
}
