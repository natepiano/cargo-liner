//! The drift command: observe, read committed history, classify under the ledger lock, and
//! publish.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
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
use super::holder_report::CheckedBashFiles;
use super::holder_report::ForeignFileCheck;
use super::holder_report::HolderReport;
use super::identity::DriftActingIdentity;
use super::identity::DriftActingRun;
use super::identity::DriftRunValidation;
use super::identity::DriftScopeAcquisition;
use super::identity::DriftWideningAuthorization;
use super::observation;
use super::observation::ComparedHistory;
use super::observation::FailedComparison;
use super::observation::FingerprintObservation;
use super::observation::HolderPaths;
use super::observation::ObservedDriftChanges;
use super::observation::PostWriteAuthorship;
use super::observation::PostWriteClaimSubject;
use super::ordering;
use super::provenance;
use super::provenance::CommittedForeignPathHistory;
use super::provenance::FastForwardHolders;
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
use super::unchanged_files::UnchangedDriftFiles;
use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::coordination_identity;
use crate::coordination_identity::ClaimedChanges;
use crate::coordination_identity::CoordinationIdentityRejection;
use crate::coordination_identity::CoordinationIdentityValidationContext;
use crate::coordination_identity::CoordinationIdentityValidationError;
use crate::coordination_identity::IssuingWorktreeRun;
use crate::coordination_identity::IssuingWorktreeWork;
use crate::coordination_identity::RecoveryCommandLine;
use crate::exit::BerthExit;
use crate::gate_timing::GateStep;
use crate::git;
use crate::git::CheckoutChanges;
use crate::git::FailedGitRead;
use crate::git::HeadCommitRecord;
use crate::git::RepositorySnapshot;
use crate::git::RetentionMaintenance;
use crate::git::WorktreeOperation;
use crate::git::WorktreeSettlement;
use crate::hook;
use crate::hook::PriorBaseline;
use crate::ids::CoordinationRunId;
use crate::ids::JournalByteOffset;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::EditAuthorization;
use crate::ledger::EmptyReservationScopeSet;
use crate::ledger::IntegrationTarget;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerError;
use crate::ledger::LedgerReconciliationOutcome;
use crate::ledger::LedgerTransactionError;
use crate::ledger::ReconciliationValidation;
use crate::ledger::ReplayPosition;
use crate::ledger::ReplayedLedgerState;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ResolvedEditAuthorization;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::DriftCheckEnd;
use crate::output::EngineAnswerOccasion;
use crate::output::OutputEnvelope;
use crate::pass_times::DecisionTime;
use crate::reconcile;
use crate::reconcile::ForeignHolderRead;
use crate::reconcile::ObservedReservationsStatus;
use crate::reconcile::ReconcileError;
use crate::reconcile::ReconciledDriftPreflight;
use crate::reconcile::ReconciledJournalSnapshot;
use crate::reconcile::ReconciledPathCase;
use crate::reconcile::ReconciliationReport;
use crate::reservation::ActingHeadContainment;
use crate::reservation::ReservationConflict;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedProtectedTip;
use crate::reservation::RetainedReservationSet;
use crate::scope::DeclaredReservationScopeSet;
use crate::scope::DeclaredReservationScopeSetError;
use crate::scope::PathCase;
use crate::scope::PathCaseError;
use crate::session;
use crate::session::EarlierClaimsNotRead;
use crate::session::LocalSessionClaim;
use crate::session::SessionClaims;
use crate::uncovered_work;
use crate::unread_holder;
use crate::unread_holder::CallerAlerts;
use crate::unread_holder::DriftFileJudgment;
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
    const fn not_needed() -> Self {
        Self {
            outcome: DriftPathAttributionOutcome::NotNeeded,
            results: Vec::new(),
        }
    }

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
    /// The hook checked foreign protection.
    Checked(CheckedBashFiles),
    /// A second reconciliation can change the holders before the hook reports an incursion.
    Observed {
        files:        CheckedBashFiles,
        worktree:     WorktreeId,
        holder_paths: HolderPaths,
        path_case:    PathCase,
    },
}

impl ForeignHeldFiles {
    pub(crate) const fn checked_files(&self) -> Option<&CheckedBashFiles> {
        match self {
            Self::Unavailable => None,
            Self::Checked(files) | Self::Observed { files, .. } => Some(files),
        }
    }

    /// Drift defers all writes during a merge. Read the paths only for the holder report.
    fn during_merge(repository: &RepositorySnapshot, report: &ReconciliationReport) -> Self {
        let ReconciledPathCase::Known(path_case) = report.path_case else {
            return Self::Unavailable;
        };
        let Ok(holder_paths) =
            HolderPaths::during_merge(repository, report.repository_snapshot.repository_trunk())
        else {
            return Self::Unavailable;
        };
        Self::Observed {
            files: CheckedBashFiles {
                foreign_held_files:   ForeignFileCheck::Deferred,
                changed_file_holders: HolderReport::Unknown,
            },
            worktree: report.invoking_worktree(),
            holder_paths,
            path_case,
        }
    }

    /// Keep the comparison policy and paths for a later holder check.
    fn observed(
        worktree: WorktreeId,
        paths: Vec<ReservationScopePath>,
        path_case: PathCase,
        foreign: Vec<ReservationScopePath>,
    ) -> Self {
        Self::Observed {
            files: CheckedBashFiles {
                foreign_held_files:   ForeignFileCheck::Checked(foreign),
                changed_file_holders: HolderReport::Unknown,
            },
            worktree,
            holder_paths: paths.into(),
            path_case,
        }
    }

    /// A failed reconciliation can change the journal before it reports the error.
    pub(crate) fn invalidate_holders(&mut self) {
        match self {
            Self::Checked(files) | Self::Observed { files, .. } => {
                files.changed_file_holders = HolderReport::Unknown;
            },
            Self::Unavailable => {},
        }
    }

    pub(crate) fn refresh_holders(&mut self, snapshot: &ReconciledJournalSnapshot) {
        if let Self::Observed {
            files,
            worktree,
            holder_paths,
            path_case,
        } = self
        {
            files.changed_file_holders =
                HolderReport::collect(snapshot.reservations(), *worktree, holder_paths, *path_case);
        }
    }
}

/// Only the transaction that owns the replay can supply an update after drift.
enum HolderRead {
    Original,
    Updated(JournalByteOffset),
    Unavailable,
}

struct DriftReplay<'a> {
    ledger:             &'a Ledger,
    foreign_held_files: &'a mut ForeignHeldFiles,
    holder_read:        HolderRead,
}

impl DriftReplay<'_> {
    fn discard(&mut self) {
        self.holder_read = HolderRead::Unavailable;
        self.ledger.discard_retained_replay();
    }

    /// The ledger releases the lock before it gives us the final replay.
    fn classified(&mut self, state: &ReplayedLedgerState<'_>) {
        if let ForeignHeldFiles::Observed {
            files,
            worktree,
            holder_paths,
            path_case,
        } = self.foreign_held_files
        {
            if let Ok(reservations) = state.reservations() {
                files.changed_file_holders =
                    HolderReport::collect(reservations, *worktree, holder_paths, *path_case);
                self.holder_read = HolderRead::Updated(state.journal_end_offset());
            } else {
                self.holder_read = HolderRead::Unavailable;
            }
        }
    }

    fn include_holders(self, snapshot: &ReconciledJournalSnapshot) {
        if !matches!(self.foreign_held_files, ForeignHeldFiles::Observed { .. }) {
            return;
        }
        let journal = self.ledger.journal_path();
        match self.holder_read {
            HolderRead::Original
                if ReplayPosition::matches_length(journal, snapshot.journal_end_offset()) =>
            {
                self.foreign_held_files.refresh_holders(snapshot);
            },
            HolderRead::Updated(offset) if ReplayPosition::matches_length(journal, offset) => {},
            _ => self.foreign_held_files.invalidate_holders(),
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

impl BashObservation {
    /// `RepositorySnapshot::working_tree_status` caches status even when the parallel history read
    /// fails.
    fn from_status(
        repository: &RepositorySnapshot,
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
        repository: &RepositorySnapshot,
        reservations: &RetainedReservationSet,
        authorization: ResolvedEditAuthorization,
    ) -> DriftExecutionError {
        if !completed_bash_call() {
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
            Self::Unavailable => IssuingWorktreeWork::UncheckedFiles,
            Self::Observed { paths, .. } => {
                if paths.is_empty() {
                    match committed_work(repository, reservations, CheckoutChanges::Clean) {
                        HeadCommitRecord::Complete => IssuingWorktreeWork::Nothing,
                        HeadCommitRecord::Incomplete(missing) => {
                            IssuingWorktreeWork::Commits(missing)
                        },
                        HeadCommitRecord::Unknown => IssuingWorktreeWork::UncheckedCommits,
                    }
                } else {
                    let commits = committed_work(repository, reservations, CheckoutChanges::Dirty);
                    match PathCase::read(repository.context().common_git_directory()) {
                        Ok(path_case) => changed_files(
                            paths,
                            authorization.worktree_id,
                            reservations,
                            path_case,
                            commits,
                        ),
                        Err(_) => IssuingWorktreeWork::UncheckedCoverage(commits),
                    }
                }
            },
        };
        DriftExecutionError::CoordinationIdentity(
            CoordinationIdentityRejection::SessionWorktreeMismatch(Box::new(
                rejection.with_issuing_work(issuing_work),
            )),
        )
    }
}

/// Check the commits even when changed files already require a warning.
fn committed_work(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    changes: CheckoutChanges,
) -> HeadCommitRecord {
    let Ok(Enrollment::Enrolled(berth_config)) =
        BerthConfig::read(&repository.context().configuration_lookup())
    else {
        return HeadCommitRecord::Unknown;
    };
    let Ok(trunk) = berth_config.repository_trunk() else {
        return HeadCommitRecord::Unknown;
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
    git::head_commit_record(repository, &branches, checkpoints, changes)
        .unwrap_or(HeadCommitRecord::Unknown)
}

fn changed_files(
    paths: &[ReservationScopePath],
    worktree_id: WorktreeId,
    reservations: &RetainedReservationSet,
    path_case: PathCase,
    commits: HeadCommitRecord,
) -> IssuingWorktreeWork {
    let mut local_claims = reservations
        .iter()
        .filter(|reservation| {
            reservation
                .is_active_for_coordination_run_and_worktree(reservation.actor().run, worktree_id)
        })
        .collect::<Vec<_>>();
    local_claims.sort_by_cached_key(|claim| claim.id().wire_ordering_key());
    let mut unclaimed_files = paths.to_vec();
    ordering::normalize_paths(&mut unclaimed_files);
    let mut covered_files = Vec::new();
    for claim in local_claims {
        let mut files = Vec::new();
        unclaimed_files.retain(|path| {
            if classification::reservation_covers_path(claim, path, path_case) {
                files.push(path.clone());
                false
            } else {
                true
            }
        });
        if !files.is_empty() {
            covered_files.push(ClaimedChanges {
                reservation_id: claim.id(),
                phase: claim.claim_phase(),
                files,
            });
        }
    }
    IssuingWorktreeWork::ChangedFiles {
        unclaimed_files,
        covered_files,
        commits,
    }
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
    file_judgment:                        DriftFileJudgment,
    widening_authorization:               DriftWideningAuthorization,
    request:                              DriftRequest,
    worktree_context:                     &'observation WorktreeContext,
    acting_identity:                      DriftActingIdentity,
    resolved_edit_authorization:          ResolvedEditAuthorization,
    identity_validation:                  CoordinationIdentityValidationContext,
    path_case:                            PathCase,
    observation:                          &'observation FingerprintObservation,
    pre_lock_foreign_path_classification: &'observation PreLockForeignPathClassification,
    pre_lock_reservations:                &'observation PreLockReservations,
    fast_forward_holders:                 FastForwardHolders,
    unchanged_drift_files:                &'observation UnchangedDriftFiles,
}

/// The reservations and the acting-head containment that drift reads before the lock.
struct PreLockReservations {
    /// The initial reservation set with `containment` applied.
    reservations:                 RetainedReservationSet,
    containment:                  ActingHeadContainment,
    /// The status of `reservations` after the reconciliation.
    observed_reservations_status: ObservedReservationsStatus,
}

impl PreLockReservations {
    fn fast_forward_holders(
        &self,
        repository: &RepositorySnapshot,
        reporting: &[ReservationId],
        changes: &ObservedDriftChanges,
        path_case: PathCase,
    ) -> FastForwardHolders {
        let candidates =
            classification::widening_holders(&self.reservations, reporting, changes, path_case);
        provenance::holders_of_head(repository, &self.reservations, changes, candidates)
    }

    /// Return the set at `position` with the containment applied.
    ///
    /// Copy `replayed` when the journal is not at the position of the pre-lock set, or when
    /// `replayed` holds other settled history.
    fn at(
        &self,
        position: ReplayPosition,
        replayed: &RetainedReservationSet,
    ) -> Cow<'_, RetainedReservationSet> {
        if self.observed_reservations_status == ObservedReservationsStatus::CurrentAt(position)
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
    prior_baseline: &mut PriorBaseline,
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
    let _step = GateStep::DriftComparison.enter();
    let mut dirty_files = BashObservation::default();
    // Until selection finishes, a failed full comparison can hide a commit.
    let mut failure_fingerprint = FailureFingerprint::before_observation(request.comparison);
    let reconciled_drift_preflight = match reconcile::reconcile_for_drift(
        &invocation_directory,
        |repository, _, reservations| {
            let prepared = prepare_drift_execution(
                request,
                repository,
                reservations,
                recovery_command_line,
                &mut dirty_files,
                prior_baseline,
            );
            failure_fingerprint =
                FailureFingerprint::after_observation(request.comparison, &prepared);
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
            failure_fingerprint.apply_after_failed_reconciliation(&invocation_directory);
            prior_baseline.restore_for_retry(&invocation_directory);
            return failed_preflight(error, foreign_held_files);
        },
    };
    let ReconciledDriftPreflight {
        repository,
        report: reconciliation_report,
        ledger,
        mut observation,
    } = reconciled_drift_preflight;
    *foreign_held_files = check_bash_files(
        &repository,
        &reconciliation_report,
        dirty_files,
        &mut observation,
        prior_baseline,
        &invocation_directory,
    );
    let mut capacity_recovery = claim::ClaimCapacityRecovery::default();
    let mut replay = DriftReplay {
        ledger: &ledger,
        foreign_held_files,
        holder_read: HolderRead::Original,
    };
    let result = observation.and_then(|prepared| {
        execute_inner(
            request,
            &repository,
            &mut replay,
            prepared,
            &reconciliation_report,
            recovery_command_line,
            &mut capacity_recovery,
        )
    });
    replay.include_holders(&reconciliation_report.journal_snapshot);
    restore_after_drift(
        &result,
        prior_baseline,
        &invocation_directory,
        failure_fingerprint,
        &repository,
        &reconciliation_report,
    );
    let output = drift_result(result, &ledger, &repository, &reconciliation_report);
    finish_drift_output(
        output,
        reconciliation_report,
        capacity_recovery,
        &repository,
        request.reservation,
    )
}

fn restore_after_drift(
    result: &Result<Enrollment<DriftReport>, DriftExecutionError>,
    prior_baseline: &mut PriorBaseline,
    invocation_directory: &Path,
    failure_fingerprint: FailureFingerprint,
    repository: &RepositorySnapshot,
    reconciliation_report: &ReconciliationReport,
) {
    // A busy baseline lock prevents replacement. In that case the retry keeps the saved baseline.
    let retry = match result {
        Ok(Enrollment::Enrolled(report)) => {
            report.file_judgment.withheld()
                || report.file_judgment.needs_recheck()
                || !matches!(report.scope_acquisition, DriftScopeAcquisition::Permitted)
        },
        Ok(Enrollment::Unconfigured { .. }) => false,
        Err(_) => true,
    };
    if retry {
        prior_baseline.restore_for_retry(invocation_directory);
    }
    if result.is_err() {
        failure_fingerprint.apply(
            repository.common_directory(),
            reconciliation_report.invoking_worktree(),
        );
    }
}

fn drift_result(
    result: Result<Enrollment<DriftReport>, DriftExecutionError>,
    ledger: &Ledger,
    repository: &RepositorySnapshot,
    reconciliation_report: &ReconciliationReport,
) -> OutputEnvelope {
    match result {
        Err(DriftExecutionError::Fingerprint(failure))
            if !reconciliation_report.unread_holders.is_empty() =>
        {
            failed_comparison(&failure.error, repository, reconciliation_report)
        },
        Ok(Enrollment::Enrolled(report)) => {
            if let DriftFileJudgment::Alerts(alerts)
            | DriftFileJudgment::Recheck { alerts, .. }
            | DriftFileJudgment::SharedFiles { alerts, .. } = &report.file_judgment
            {
                return alerts
                    .clone()
                    .show_on(OutputEnvelope::drift(DriftOutcome::Checked(Box::new(
                        report,
                    ))));
            }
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
        Err(DriftExecutionError::EarlierClaimsNotRead(not_read)) => {
            OutputEnvelope::earlier_claims_not_read(CommandVerb::Drift, &not_read)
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
    }
}

/// Return `holder_unread` when the same Git read blocks the comparison and the holder.
/// Otherwise return the original `ledger_unreadable` answer.
fn failed_comparison(
    error: &DriftFingerprintError,
    repository: &RepositorySnapshot,
    report: &ReconciliationReport,
) -> OutputEnvelope {
    let original = || OutputEnvelope::ledger_unreadable(CommandVerb::Drift, error);
    let failure = match error {
        DriftFingerprintError::GitOperation(_, _, cause) => FailedGitRead::from(cause.as_ref()),
        DriftFingerprintError::CommandFailed { command, stderr } => FailedGitRead::Command {
            command: command.clone(),
            stderr:  stderr.clone(),
        },
        _ => return original(),
    };
    if !report
        .unread_holders
        .values()
        .any(|cause| cause == &failure)
    {
        return original();
    }
    let Ok(status) = repository.working_tree_status() else {
        return original();
    };
    let Ok(paths) = observation::working_tree_changed_paths(status) else {
        return original();
    };
    let Ok(files) = DeclaredReservationScopeSet::from_file_paths(paths) else {
        return original();
    };
    let path_case = PathCase::read(repository.common_directory()).unwrap_or(PathCase::Insensitive);
    let files = files.into_exact_file_antichain(path_case);
    // Containment needs another configuration read and can need a HEAD read.
    // A stacked checkout keeps the original error if the recorded extent covers the file.
    let facts = report.journal_snapshot.reservations().checkpoint();
    let DriftFileJudgment::Withheld(refusal) = unread_holder::judge_writes(
        report,
        repository,
        facts,
        files.as_slice(),
        &[],
        path_case,
        |_, _| false,
    ) else {
        return original();
    };
    if !refusal.caused_by(&failure) {
        return original();
    }
    OutputEnvelope::holder_unread(CommandVerb::Drift, refusal)
}

fn judge_drift_files(
    repository: &RepositorySnapshot,
    report: &ReconciliationReport,
    context: &mut DriftMutationContext<'_>,
    subjects: &ResolvedDriftSubjects,
) -> DriftFileJudgment {
    if report.unread_holders.is_empty() {
        return DriftFileJudgment::Clear;
    }
    let prepared = context.pre_lock_reservations;
    let mut writes = classification::writes_to_judge(
        &prepared.reservations,
        subjects,
        &context.observation.changes,
        context.path_case,
        &context.fast_forward_holders,
    );
    if matches!(
        subjects.post_write_first_touch,
        PostWriteFirstTouchRequirement::Required
    ) && let PostWriteClaimSubject::ModifiedPaths(dirty) =
        context.observation.post_write_claim_subject()
    {
        writes.current.extend(dirty);
    }
    if writes.current.is_empty() && writes.committed.is_empty() {
        return DriftFileJudgment::Clear;
    }
    let scopes = |mut paths| {
        ordering::normalize_paths(&mut paths);
        DeclaredReservationScopeSet::from_file_paths(paths)
            .map(|files| files.into_exact_file_antichain(context.path_case))
    };
    let current = scopes(writes.current);
    let committed = scopes(writes.committed.clone());
    let facts = report
        .journal_snapshot
        .reservations()
        .checkpoint()
        .clone()
        .with_acting_head_containment(prepared.containment.clone());
    let judgment = unread_holder::judge_writes(
        report,
        repository,
        &facts,
        current
            .as_ref()
            .map_or(&[][..], ReservationScopeSet::as_slice),
        committed
            .as_ref()
            .map_or(&[][..], ReservationScopeSet::as_slice),
        context.path_case,
        |holder, scope| {
            (context
                .observation
                .changes
                .head_commit_introduced(&scope.path)
                && context.fast_forward_holders.contains(holder))
                || context.pre_lock_foreign_path_classification.inherited_from(
                    &prepared.reservations,
                    holder,
                    &scope.path,
                )
        },
    );
    if judgment.needs_recheck() {
        context.widening_authorization = DriftWideningAuthorization::ExcludePendingRecheck(
            writes.committed.into_iter().collect(),
        );
    }
    judgment
}

fn finish_drift_output(
    mut output_envelope: OutputEnvelope,
    mut reconciliation_report: ReconciliationReport,
    mut capacity_recovery: ClaimCapacityRecovery,
    repository: &RepositorySnapshot,
    selection: DriftReservationSelection,
) -> OutputEnvelope {
    // The managed Git hook suppresses a clear answer. Leave the warning for the next Bash check.
    let managed_hook = matches!(
        selection,
        DriftReservationSelection::EveryActiveForPostCommit { .. }
    ) && !completed_bash_call();
    if !managed_hook
        && output_envelope.exit_code() == BerthExit::Clear
        && matches!(output_envelope.drift_check_end(), DriftCheckEnd::Completed)
    {
        let report = capacity_recovery.latest_or(&mut reconciliation_report);
        let alerts = uncovered_work::judge_drift(report, repository);
        if !alerts.is_empty() {
            output_envelope =
                CallerAlerts::new(report, repository, alerts).show_on(output_envelope);
        }
    }
    let alert_routing = reconciliation_report.alert_routing(EngineAnswerOccasion::current());
    let output_envelope = output_envelope
        .with_alerts(alert_routing.route(reconciliation_report.alerts))
        .with_retention_maintenance(&reconciliation_report.retention_maintenance)
        .with_automatic_releases(&reconciliation_report.settlements);
    capacity_recovery.into_output(output_envelope)
}

enum FailureFingerprint {
    Keep,
    MarkHistoryUnchecked,
}

impl FailureFingerprint {
    const fn before_observation(comparison: DriftComparisonChoice) -> Self {
        match comparison {
            DriftComparisonChoice::FullPhaseStart => Self::MarkHistoryUnchecked,
            DriftComparisonChoice::CheapDelta => Self::Keep,
        }
    }

    fn after_observation(
        comparison: DriftComparisonChoice,
        prepared: &Result<PreparedDriftExecution, DriftExecutionError>,
    ) -> Self {
        let history = match prepared {
            Ok(PreparedDriftExecution::Observed(drift)) => {
                drift.observation.changes.compared_history()
            },
            Err(DriftExecutionError::Fingerprint(failure)) => failure.compared_history,
            Ok(PreparedDriftExecution::CompletedUnchanged(_)) | Err(_) => {
                return Self::before_observation(comparison);
            },
        };
        match history {
            ComparedHistory::ReportingPhase => Self::MarkHistoryUnchecked,
            ComparedHistory::NoReportingPhase => Self::Keep,
        }
    }

    fn apply_after_failed_reconciliation(self, directory: &Path) {
        if matches!(self, Self::Keep) {
            return;
        }
        if let Ok(context) = WorktreeContext::discover(directory)
            && let Ok(worktree) = ledger::read_worktree_identity(context.administrative_directory())
        {
            self.apply(context.common_git_directory(), worktree);
        }
    }

    fn apply(self, common_directory: &Path, worktree: WorktreeId) {
        if matches!(self, Self::MarkHistoryUnchecked) {
            // A commit can leave the worktree clean. The next check must compare the history.
            fingerprint::mark_unchecked_history(&fingerprint::fingerprint_cache_path(
                common_directory,
                worktree,
            ));
        }
    }
}

/// A broken symbolic link prevents the check even when its target does not exist.
fn failed_preflight(
    error: ReconcileError,
    foreign_held_files: &mut ForeignHeldFiles,
) -> OutputEnvelope {
    if let ReconcileError::Ledger(LedgerError::NotInitialized(directory)) = &error
        && directory
            .symlink_metadata()
            .is_err_and(|error| error.kind() == ErrorKind::NotFound)
    {
        *foreign_held_files = ForeignHeldFiles::Checked(CheckedBashFiles::default());
    }
    error.into_output(CommandVerb::Drift)
}

/// Drift can also classify committed paths when it has changes to process.
#[derive(Clone, Copy)]
enum ProtectionScope {
    DirtyFiles,
    AllChanges,
}

/// Check all dirty files, including paths that the Bash baseline excludes from drift.
fn check_bash_files(
    repository: &RepositorySnapshot,
    report: &ReconciliationReport,
    bash_observation: BashObservation,
    prepared: &mut Result<PreparedDriftExecution, DriftExecutionError>,
    prior_baseline: &mut PriorBaseline,
    invocation_directory: &Path,
) -> ForeignHeldFiles {
    // A Git operation can start after an earlier observation saved the Bash baseline.
    // `CompletedUnchanged` compares nothing. The next call must check these files again.
    if matches!(prepared, Ok(PreparedDriftExecution::CompletedUnchanged(_))) {
        prior_baseline.restore_for_retry(invocation_directory);
        if completed_bash_call()
            && WorktreeOperation::observe(repository.context().administrative_directory())
                == WorktreeOperation::Merge
        {
            return ForeignHeldFiles::during_merge(repository, report);
        }
    }
    let BashObservation::Observed {
        authorization,
        paths,
        scope,
    } = bash_observation
    else {
        return ForeignHeldFiles::Unavailable;
    };
    let reservations = report.journal_snapshot.reservations();
    if paths.is_empty() {
        return ForeignHeldFiles::Checked(CheckedBashFiles::default());
    }
    let worktree = authorization.worktree_id;
    if reservations.iter().next().is_none() {
        return match report.path_case {
            ReconciledPathCase::Known(path_case) => {
                ForeignHeldFiles::observed(worktree, paths, path_case, Vec::new())
            },
            ReconciledPathCase::Unavailable => ForeignHeldFiles::Checked(CheckedBashFiles {
                foreign_held_files:   ForeignFileCheck::Checked(Vec::new()),
                changed_file_holders: HolderReport::Unknown,
            }),
        };
    }
    let Ok(path_case) = PathCase::read(repository.context().common_git_directory()) else {
        return ForeignHeldFiles::Unavailable;
    };
    let Ok(dirty) = DeclaredReservationScopeSet::from_file_paths(paths.clone()) else {
        return ForeignHeldFiles::Unavailable;
    };
    let dirty = dirty.into_exact_file_antichain(path_case);
    if reservations.has_failed_foreign_holder_read(authorization) {
        return ForeignHeldFiles::Unavailable;
    }
    if !reservations.has_foreign_drift_overlap(&dirty, authorization, path_case) {
        return ForeignHeldFiles::observed(worktree, paths, path_case, Vec::new());
    }
    let containment = match scope {
        ProtectionScope::DirtyFiles => ActingHeadContainment::observe_for_dirty_files(
            reservations,
            repository,
            authorization,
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
                authorization,
                &changed,
                path_case,
            )
        },
    };
    let result = reservations
        .foreign_file_probe(authorization, &containment, path_case)
        .map_or(ForeignHeldFiles::Unavailable, |probe| {
            let foreign = classification::foreign_held_files(&probe, &paths);
            ForeignHeldFiles::observed(worktree, paths, path_case, foreign)
        });
    if matches!(scope, ProtectionScope::AllChanges)
        && let Ok(PreparedDriftExecution::Observed(drift)) = prepared
        && drift.resolved_edit_authorization == authorization
        && drift.initial_reservations.checkpoint() == reservations.checkpoint()
    {
        drift.containment = DriftContainment::FromBash(containment);
    }
    result
}

/// The reservations that identify earlier Edit checks and local coverage for a Bash call.
pub(super) struct BashReservations<'a> {
    reservations:    &'a RetainedReservationSet,
    reporting:       &'a [ReservationId],
    acting_identity: DriftActingIdentity,
}

impl BashReservations<'_> {
    pub(super) const fn first_touch(&self) -> bool { self.reporting.is_empty() }

    pub(super) fn checked_and_held(
        &self,
        path: &ReservationScopePath,
        checked_run: CoordinationRunId,
    ) -> bool {
        if !matches!(self.acting_identity.acting_run(), DriftActingRun::Identified(run) if run == checked_run)
        {
            return false;
        }
        self.reporting.iter().any(|id| {
            self.reservations.reservation(*id).is_ok_and(|reservation| {
                reservation.actor().run == checked_run
                    && classification::reservation_covers_path(
                        reservation,
                        path,
                        PathCase::Sensitive,
                    )
            })
        })
    }

    pub(super) fn worktree_holds(&self, path: &ReservationScopePath) -> bool {
        self.reservations.iter().any(|reservation| {
            !reservation.is_terminal()
                && reservation.actor().worktree == self.acting_identity.worktree()
                && classification::reservation_covers_path(reservation, path, PathCase::Sensitive)
        })
    }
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
        LocalSessionClaim::NotRead(not_read) => {
            Err(DriftExecutionError::EarlierClaimsNotRead(not_read))
        },
    }
}

fn completed_bash_call() -> bool {
    matches!(
        EngineAnswerOccasion::current(),
        EngineAnswerOccasion::CompletedBashCall
    )
}

fn comparison_readiness(
    worktree: &WorktreeContext,
    request: &DriftRequest,
) -> Result<WorktreeComparisonReadiness, DriftExecutionError> {
    let state = comparable_worktree(worktree, request)?;
    Ok(prepare_worktree_comparison(state, request.comparison))
}

fn prepare_drift_execution(
    request: DriftRequest,
    repository: &RepositorySnapshot,
    initial_reservations: Arc<RetainedReservationSet>,
    recovery_command_line: &RecoveryCommandLine,
    dirty_files: &mut BashObservation,
    prior_baseline: &mut PriorBaseline,
) -> Result<PreparedDriftExecution, DriftExecutionError> {
    let worktree_context = repository.context();
    let bash = completed_bash_call();
    let comparison = || comparison_readiness(worktree_context, &request);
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
        dirty_files.observe_refusal(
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
                *dirty_files =
                    BashObservation::from_status(repository, resolved_edit_authorization);
            }
            return Err(DriftExecutionError::Fingerprint(error));
        },
    };
    if bash {
        record_bash_observation(
            &mut observation,
            repository,
            &cache_path,
            &BashReservations {
                reservations: &initial_reservations,
                reporting: initial_subjects.reporting.as_slice(),
                acting_identity,
            },
            resolved_edit_authorization,
            dirty_files,
            prior_baseline,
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
    repository: &RepositorySnapshot,
    cache_path: &Path,
    reservations: &BashReservations<'_>,
    authorization: ResolvedEditAuthorization,
    dirty_files: &mut BashObservation,
    prior_baseline: &mut PriorBaseline,
) -> Result<(), DriftExecutionError> {
    let filtered =
        observation.filter_bash_writes(repository, cache_path, reservations, prior_baseline);
    *dirty_files = BashObservation::Observed {
        authorization,
        paths: observation
            .cache_value
            .modified_paths()
            .into_iter()
            .cloned()
            .collect(),
        scope: if reservations.first_touch()
            || !observation.changes.has_changes_for(reservations.reporting)
        {
            ProtectionScope::DirtyFiles
        } else {
            ProtectionScope::AllChanges
        },
    };
    filtered.map_err(|error| {
        DriftExecutionError::Fingerprint(FailedComparison {
            error,
            compared_history: observation.changes.compared_history(),
        })
    })
}

/// Name the files whose state in another worktree can change the answer of this drift call.
///
/// A cheap comparison judges its changed files and, for the files that a Bash hook must claim, each
/// dirty file. `holder_read_in_worktree` of the `reconcile` module adds the files that active
/// reservations hold. A full comparison also judges committed files, so it needs the complete
/// status.
fn foreign_holder_read(
    repository: &RepositorySnapshot,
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

struct PreLockDrift<'drift> {
    containment:                 DriftContainment,
    initial_reservations:        Arc<RetainedReservationSet>,
    subjects:                    &'drift ResolvedDriftSubjects,
    observation:                 &'drift FingerprintObservation,
    acting_identity:             DriftActingIdentity,
    resolved_edit_authorization: ResolvedEditAuthorization,
    path_case:                   PathCase,
}

fn pre_lock_reservations_and_classification(
    repository: &RepositorySnapshot,
    reconciliation_report: &ReconciliationReport,
    drift: PreLockDrift<'_>,
) -> Result<(PreLockReservations, PreLockForeignPathClassification), DriftExecutionError> {
    let classify = |reservations: &RetainedReservationSet| {
        classify_foreign_paths_before_lock(
            repository,
            reservations,
            drift.subjects.reporting.as_slice(),
            drift.observation,
            drift.acting_identity,
            reconciliation_report,
            drift.path_case,
        )
    };
    let prepare = |initial_reservations| {
        prepare_pre_lock_reservations(
            drift.containment,
            initial_reservations,
            &reconciliation_report.journal_snapshot,
            repository,
            drift.resolved_edit_authorization,
            &drift.observation.changes,
            drift.path_case,
        )
    };
    // Reconciliation can replace a contained extent before the locked read.
    let initial_reservations = drift.initial_reservations;
    Ok(match &drift.observation.changes {
        ObservedDriftChanges::Full(_) => {
            let classification = classify(&initial_reservations)?;
            (prepare(initial_reservations), classification)
        },
        ObservedDriftChanges::Cheap(_) => {
            let prepared = prepare(initial_reservations);
            let classification = classify(&prepared.reservations)?;
            (prepared, classification)
        },
    })
}

fn classify_writes(
    repository: &RepositorySnapshot,
    reconciliation: &ReconciliationReport,
    request: DriftRequest,
    drift: PreLockDrift<'_>,
    identity_validation: CoordinationIdentityValidationContext,
    unchanged_drift_files: &UnchangedDriftFiles,
    replay: &mut DriftReplay<'_>,
) -> Result<DriftReport, DriftExecutionError> {
    let PreLockDrift {
        subjects,
        observation,
        acting_identity,
        resolved_edit_authorization,
        path_case,
        ..
    } = drift;
    let reporting = subjects.reporting.as_slice();
    let (pre_lock_reservations, pre_lock_foreign_path_classification) =
        pre_lock_reservations_and_classification(repository, reconciliation, drift)?;
    let mut context = DriftMutationContext {
        fast_forward_holders: pre_lock_reservations.fast_forward_holders(
            repository,
            reporting,
            &observation.changes,
            path_case,
        ),
        file_judgment: DriftFileJudgment::Clear,
        widening_authorization: DriftWideningAuthorization::Permitted,
        request,
        worktree_context: repository.context(),
        acting_identity,
        resolved_edit_authorization,
        identity_validation,
        path_case,
        observation,
        pre_lock_foreign_path_classification: &pre_lock_foreign_path_classification,
        pre_lock_reservations: &pre_lock_reservations,
        unchanged_drift_files,
    };
    context.file_judgment = judge_drift_files(repository, reconciliation, &mut context, subjects);
    let (mut report, maintenance) = classify_with_commit_names(&context, replay)?;
    maintenance.report_new_deletion(&reconciliation.retention_maintenance);
    if matches!(report.scope_acquisition, DriftScopeAcquisition::Permitted) {
        report.file_judgment = context.file_judgment;
    }
    Ok(report)
}

fn execute_inner(
    request: DriftRequest,
    repository: &RepositorySnapshot,
    replay: &mut DriftReplay<'_>,
    prepared: PreparedDriftExecution,
    reconciliation_report: &ReconciliationReport,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<Enrollment<DriftReport>, DriftExecutionError> {
    let mut observed = match prepared {
        PreparedDriftExecution::CompletedUnchanged(report) => {
            return Ok(Enrollment::Enrolled(*report));
        },
        PreparedDriftExecution::Observed(observed) => *observed,
    };
    observed.observation.changes.select_unit_writes(
        repository,
        &reconciliation_report.repository_snapshot,
        &observed.initial_reservations,
    )?;
    let unchanged_drift_files = find_unchanged_drift_files(
        request,
        repository,
        &observed,
        &reconciliation_report.repository_snapshot,
    );
    let ObservedDriftExecution {
        containment,
        initial_reservations,
        initial_subjects,
        cache_path,
        observation,
        acting_identity,
        resolved_edit_authorization,
        identity_validation,
    } = observed;
    let reporting = initial_subjects.reporting.as_slice();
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
    if reporting.is_empty()
        && first_touch_required
        && reconciliation_report.unread_holders.is_empty()
    {
        replay.discard();
        let report =
            claim_unassigned_changes(&observation, recovery_command_line, capacity_recovery)?;
        finish_drift_fingerprint(repository, &report, &cache_path, &observation);
        return Ok(Enrollment::Enrolled(report));
    }
    let mut report = classify_writes(
        repository,
        reconciliation_report,
        request,
        PreLockDrift {
            containment,
            initial_reservations,
            subjects: &initial_subjects,
            observation: &observation,
            acting_identity,
            resolved_edit_authorization,
            path_case: PathCase::read(repository.context().common_git_directory())?,
        },
        identity_validation,
        &unchanged_drift_files,
        replay,
    )?;
    if matches!(report.scope_acquisition, DriftScopeAcquisition::Permitted)
        && !report.file_judgment.withheld()
        && first_touch_required
    {
        replay.discard();
        claim_post_write_paths(&observation, recovery_command_line, capacity_recovery)?
            .add_to(&mut report);
    }
    finish_drift_fingerprint(repository, &report, &cache_path, &observation);
    Ok(Enrollment::Enrolled(report))
}

/// Find the files without work that this run can remove from the reporting reservations.
///
/// A run that may not widen a reservation may not remove a file from it.
/// `DriftRunValidation::authorize_scope_acquisition` decides this, and the ledger transaction calls
/// it again.
fn find_unchanged_drift_files(
    request: DriftRequest,
    repository: &RepositorySnapshot,
    observed: &ObservedDriftExecution,
    snapshot: &crate::edge::RepositorySnapshot,
) -> UnchangedDriftFiles {
    let reservations = &observed.initial_reservations;
    let acting_identity = observed.acting_identity;
    let identity_validation = &observed.identity_validation;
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
        observed.initial_subjects.reporting.as_slice(),
        acting_identity.worktree(),
        &observed.observation,
        snapshot,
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
        file_judgment:     DriftFileJudgment::Clear,
        unreserved_files:  Vec::new(),
    })
}

fn unchanged_report(
    repository: &RepositorySnapshot,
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
    repository: &RepositorySnapshot,
    report: &DriftReport,
    cache_path: &Path,
    observation: &FingerprintObservation,
) {
    if report.file_judgment.withheld() || report.file_judgment.needs_recheck() {
        // Check the history again while the reservation stays active.
        // After release, a first claim needs the earlier baseline to identify the writer.
        if observation.changes.compared_history() == ComparedHistory::ReportingPhase {
            fingerprint::mark_unchecked_history(cache_path);
        }
        return;
    }
    let permitted = matches!(report.scope_acquisition, DriftScopeAcquisition::Permitted);
    if !permitted || report.has_blocking_effect() {
        // `execute_inner` returns an unchanged report before it checks for refusal.
        // After a clean commit, an old empty fingerprint can hide the refusal on the next call.
        fingerprint::invalidate_fingerprint(cache_path);
        if !permitted {
            return;
        }
    } else {
        publish_drift_fingerprint(repository, cache_path, observation);
    }
    // An incursion skips `publish_drift_fingerprint` but keeps the Bash baseline.
    // Run `hook::remove_baseline_paths` for incursions too.
    let protection = &observation.protection;
    if completed_bash_call() && protection.has_vanished_files() {
        hook::remove_baseline_paths(repository, |path| protection.vanished(path));
    }
}

fn publish_drift_fingerprint(
    repository: &RepositorySnapshot,
    cache_path: &Path,
    observation: &FingerprintObservation,
) {
    let protection = &observation.protection;
    let mut current = Cow::Borrowed(&observation.cache_value);
    if protection.has_vanished_files() {
        current
            .to_mut()
            .untracked_paths
            .retain(|path| !protection.vanished(path));
    }
    fingerprint::publish_fingerprint(cache_path, &current);
    if !completed_bash_call() {
        hook::refresh_baseline(repository, &current);
    }
}

/// Read acting-head containment before the lock and carry it into the replay.
fn prepare_pre_lock_reservations(
    prepared: DriftContainment,
    reservations: Arc<RetainedReservationSet>,
    journal_snapshot: &ReconciledJournalSnapshot,
    repository: &RepositorySnapshot,
    resolved_edit_authorization: ResolvedEditAuthorization,
    changes: &ObservedDriftChanges,
    path_case: PathCase,
) -> PreLockReservations {
    let observed_reservations_status = journal_snapshot.observed_reservations(&reservations);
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
        observed_reservations_status,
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
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reporting: &[ReservationId],
    observation: &FingerprintObservation,
    acting_identity: DriftActingIdentity,
    reconciliation_report: &ReconciliationReport,
    path_case: PathCase,
) -> Result<PreLockForeignPathClassification, DriftExecutionError> {
    let classification = PreLockForeignPathClassification::build(
        reservations,
        reconciliation_report.journal_snapshot.reservations(),
        reporting,
        &observation.changes,
        path_case,
    )?;
    let committed_foreign_path_history = match provenance::read_committed_foreign_paths(
        repository,
        reservations,
        &observation.changes,
        acting_identity,
        &reconciliation_report.repository_snapshot,
        &classification,
    ) {
        Ok(history) => history,
        Err(error) if classification.requires_history() => return Err(error.into()),
        // Without proof of receipt, a new blocker still causes a collision.
        Err(_) => CommittedForeignPathHistory::Unavailable,
    };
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

/// Claim every free file. Report only conflicts that this call caused.
fn claim_post_write_paths(
    observation: &FingerprintObservation,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<PostWritePathAttribution, DriftExecutionError> {
    let paths = match observation.post_write_claim_subject() {
        PostWriteClaimSubject::NoModifiedPath => return Ok(PostWritePathAttribution::not_needed()),
        PostWriteClaimSubject::ModifiedPaths(paths) => paths,
    };
    let declared_scopes = DeclaredReservationScopeSet::from_file_paths(paths)
        .map_err(PostWriteClaimRejection::InvalidDeclaredScopes)
        .map_err(DriftExecutionError::PostWriteClaimRejected)?;
    let acquisition = claim::acquire_first_touch(
        FirstTouchClaimRequest {
            declared_scopes,
            conflict_handling: FirstTouchConflictHandling::ProtectFreePaths(Arc::clone(
                &observation.protection,
            )),
        },
        recovery_command_line,
        capacity_recovery,
    )?;
    match acquisition {
        Enrollment::Enrolled(FirstTouchClaimExecution::NotNeeded) => {
            Ok(PostWritePathAttribution::not_needed())
        },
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
        // Keep the acquisition even if every conflicting write can predate this call.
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
            let outcome = report_conflicts(
                observation,
                conflicting_scopes,
                conflicts,
                PostWriteFreePathProtection::Acquired {
                    acquisition,
                    scopes,
                },
            )?;
            Ok(PostWritePathAttribution { outcome, results })
        },
        // `FirstTouchClaimExecution::Blocked` protects nothing. Without a proved write there is
        // nothing to report.
        Enrollment::Enrolled(FirstTouchClaimExecution::Blocked { scopes, conflicts }) => {
            // A blocked widening can return every requested file, including free files.
            let overlaps = conflicts
                .iter()
                .map(|conflict| &conflict.overlapping_scopes);
            let Ok(scopes) = blocked_files(&scopes, overlaps) else {
                return Ok(PostWritePathAttribution::not_needed());
            };
            let outcome = report_conflicts(
                observation,
                scopes,
                conflicts,
                PostWriteFreePathProtection::NotAcquired,
            )?;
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

/// A first claim requests exact files. Keep the request order even if several holders overlap.
fn blocked_files<'a>(
    requested: &ReservationScopeSet,
    overlaps: impl Iterator<Item = &'a ReservationScopeSet>,
) -> Result<ReservationScopeSet, EmptyReservationScopeSet> {
    let held = overlaps
        .flat_map(ReservationScopeSet::as_slice)
        .map(|scope| &scope.path)
        .collect::<HashSet<_>>();
    requested
        .as_slice()
        .iter()
        .filter(|scope| held.contains(&scope.path))
        .cloned()
        .collect::<Vec<_>>()
        .try_into()
}

/// When only some writes have proof, omit the other holders and their scopes from the report.
fn report_conflicts(
    observation: &FingerprintObservation,
    scopes: ReservationScopeSet,
    conflicts: Vec<ReservationConflict>,
    protection: PostWriteFreePathProtection,
) -> Result<DriftPathAttributionOutcome, DriftExecutionError> {
    let PostWriteAuthorship::ThisCall(files) = observation.post_write_authorship(scopes) else {
        return Ok(match protection {
            PostWriteFreePathProtection::NotAcquired => DriftPathAttributionOutcome::NotNeeded,
            PostWriteFreePathProtection::Acquired {
                acquisition,
                scopes,
            } => DriftPathAttributionOutcome::FirstTouchReserved {
                acquisition,
                scopes,
            },
        });
    };
    // A first claim requests exact files. Each overlap names the requested file.
    let conflicts = conflicts
        .into_iter()
        .filter_map(|conflict| conflict.retain_overlap(|scope| files.as_slice().contains(scope)))
        .collect();
    Ok(DriftPathAttributionOutcome::IncursionDetected {
        paths: paths_from_scopes(&files)?,
        conflicts,
        protection,
    })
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
    replay: &mut DriftReplay<'_>,
) -> Result<(DriftReport, RetentionMaintenance), DriftExecutionError> {
    let (mut report, maintenance) = transact_classification(context, replay)?;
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

/// A refused run has no subject for its own writes. A first claim also has no subject.
/// In both cases, keep the entries into readable holders that this call can prove.
fn needs_entry_attribution(
    acquisition: &DriftScopeAcquisition,
    subjects: &ResolvedDriftSubjects,
    context: &DriftMutationContext<'_>,
) -> bool {
    matches!(
        acquisition,
        DriftScopeAcquisition::RefusedToSecondRun { .. }
    ) || (context.file_judgment.withheld()
        && subjects.reporting.as_slice().is_empty()
        // Entry attribution checks the entire comparison, including the HEAD commit.
        && context.observation.attributes_all_changes())
}

fn attribute_entry(
    report: &mut DriftReport,
    reservations: &RetainedReservationSet,
    subjects: &ResolvedDriftSubjects,
    context: &DriftMutationContext<'_>,
    issuer: IssuingWorktreeRun,
) {
    if needs_entry_attribution(&report.scope_acquisition, subjects, context)
        && let RefusedRunPathEntry::HoldersEntered(attribution) =
            classification::attribute_refused_run_entry(
                reservations,
                &context.observation.changes,
                context.pre_lock_foreign_path_classification,
                issuer,
                context.path_case,
            )
    {
        report.path_attribution = *attribution;
    }
}

fn validate_classification(
    context: &DriftMutationContext<'_>,
    state: ReplayedLedgerState<'_>,
    issuer: IssuingWorktreeRun,
) -> ReconciliationValidation<DriftTransactionRejection, DriftReport> {
    context.observation.protection.begin_preparation();
    let reservations = match state.reservations() {
        Ok(reservations) => context
            .pre_lock_reservations
            .at(state.replay_position(), reservations),
        Err(error) => {
            return ReconciliationValidation::Reject(DriftTransactionRejection::Replay(error));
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
            return ReconciliationValidation::Reject(DriftTransactionRejection::Selection(error));
        },
    };
    let may_widen = matches!(acquisition, DriftScopeAcquisition::Permitted)
        && !context.file_judgment.withheld();
    match classification::classify_locked(
        &reservations,
        &subjects,
        context.observation,
        context.pre_lock_foreign_path_classification,
        context.path_case,
        &context.fast_forward_holders,
        if may_widen {
            &context.widening_authorization
        } else {
            &DriftWideningAuthorization::Withheld
        },
    ) {
        Ok(mut decision) => {
            if may_widen {
                context
                    .unchanged_drift_files
                    .remove_from(&reservations, &mut decision);
            }
            let mut report = decision.report;
            report.scope_acquisition = acquisition;
            attribute_entry(&mut report, &reservations, &subjects, context, issuer);
            ReconciliationValidation::Apply {
                operations:             decision.operations,
                cover_actors:           HashMap::default(),
                recoverable_operations: Vec::new(),
                action:                 report,
            }
        },
        Err(error) => ReconciliationValidation::Reject(DriftTransactionRejection::Replay(error)),
    }
}

/// Commit the classification only if the journal, session mappings and file decisions still agree.
fn transact_classification(
    context: &DriftMutationContext<'_>,
    replay: &mut DriftReplay<'_>,
) -> Result<(DriftReport, RetentionMaintenance), DriftExecutionError> {
    let actor_run = context
        .acting_identity
        .run_for_mutation(context.request.reservation)?
        .into_coordination_run_id();
    let journal_mutation_actor = context
        .resolved_edit_authorization
        .journal_mutation_actor_for(actor_run);
    let protection = &context.observation.protection;
    let ledger = replay.ledger;
    let outcome = ledger.transact_with_rechecked_reconciliation(
        journal_mutation_actor.worktree_id,
        journal_mutation_actor.coordination_run_id,
        |state| {
            let _time = DecisionTime::file_retry();
            validate_classification(
                context,
                state,
                IssuingWorktreeRun {
                    coordination_run_id: actor_run,
                    worktree_id:         journal_mutation_actor.worktree_id,
                },
            )
        },
        || protection.decisions_still_current(),
        |report, _, failures| Ok::<_, Infallible>((report, failures.head_maintenance.clone())),
        |output, state, _| {
            replay.classified(state);
            Ok(output)
        },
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
    Fingerprint(FailedComparison),
    PathCase(PathCaseError),
    Transaction(LedgerTransactionError),
    Claim(ClaimError),
    CoordinationIdentity(CoordinationIdentityRejection),
    /// The session index does not hold the claims from before an update yet.
    EarlierClaimsNotRead(EarlierClaimsNotRead),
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
            Self::Fingerprint(failure) => failure.error.fmt(formatter),
            Self::PathCase(error) => error.fmt(formatter),
            Self::Transaction(error) => error.fmt(formatter),
            Self::Claim(error) => error.fmt(formatter),
            Self::CoordinationIdentity(rejection) => rejection.fmt(formatter),
            Self::EarlierClaimsNotRead(_) => {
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
    fn from(error: DriftFingerprintError) -> Self {
        Self::Fingerprint(FailedComparison {
            error,
            compared_history: ComparedHistory::NoReportingPhase,
        })
    }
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
    use std::error::Error;
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::Arc;

    use serde_json::Value;
    use serde_json::to_value;
    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::BashObservation;
    use super::DriftExecutionError;
    use super::DriftReplay;
    use super::DriftSelectionError;
    use super::ForeignHeldFiles;
    use super::HeadCommitRecord;
    use super::HolderRead;
    use super::IssuingWorktreeWork;
    use super::PathCase;
    use super::PostWriteClaimRejection;
    use super::PreparedDriftExecution;
    use super::PriorBaseline;
    use super::ReservationScopePath;
    use super::RetainedReservationSet;
    use super::WorktreeId;
    use super::changed_files;
    use super::execute_inner;
    use super::prepare_drift_execution;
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
    use crate::ledger;
    use crate::ledger::JournalOperation;
    use crate::ledger::Ledger;
    use crate::ledger::LedgerError;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::WorktreeContext;
    use crate::output::OutputEnvelope;
    use crate::reconcile;
    use crate::reconcile::ChangedFileFixture;
    use crate::reconcile::ForeignHolderRead;
    use crate::reconcile::ObservedReservationsStatus;
    use crate::reconcile::ReconciledDriftPreflight;
    use crate::scope::DeclaredReservationScopeSetError;
    use crate::unread_holder::DriftFileJudgment;
    use crate::verb::claim::ClaimCapacityRecovery;

    #[test]
    fn a_blocked_claim_omits_free_files_from_the_stop() -> Result<(), Box<dyn Error>> {
        let requested: ReservationScopeSet = serde_json::from_value(serde_json::json!([
            {"kind":"file","path":"free.rs"},
            {"kind":"file","path":"held.rs"}
        ]))?;
        let held = ReservationScopeSet::from(requested.as_slice()[1].clone());
        assert_eq!(
            super::blocked_files(&requested, [&held].into_iter()).ok(),
            Some(held)
        );
        Ok(())
    }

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
            &mut BashObservation::default(),
            &mut PriorBaseline::default(),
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
                &mut BashObservation::default(),
                &mut PriorBaseline::default(),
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

    /// Run drift for the active reservation of the fixture.
    impl ChangedFileFixture {
        const fn request(&self) -> DriftRequest {
            DriftRequest {
                comparison:  DriftComparisonChoice::FullPhaseStart,
                reservation: DriftReservationSelection::Explicit(self.reservation_id),
            }
        }

        fn observe(
            &self,
        ) -> ReconciledDriftPreflight<Result<PreparedDriftExecution, DriftExecutionError>> {
            let mut dirty_files = BashObservation::default();
            let mut prior_baseline = PriorBaseline::default();
            let recovery_command_line = RecoveryCommandLine::current_process();
            let Enrollment::Enrolled(preflight) =
                reconcile::reconcile_for_drift(self.root(), |repository, _, reservations| {
                    let prepared = prepare_drift_execution(
                        self.request(),
                        repository,
                        reservations,
                        &recovery_command_line,
                        &mut dirty_files,
                        &mut prior_baseline,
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
                &mut DriftReplay {
                    ledger:             &ledger,
                    foreign_held_files: &mut ForeignHeldFiles::Unavailable,
                    holder_read:        HolderRead::Original,
                },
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

    #[test]
    fn the_first_reservation_id_wins_when_two_claims_cover_one_file() -> Result<(), Box<dyn Error>>
    {
        let fixture = ChangedFileFixture::new()?;
        let path = ChangedFileFixture::NEW_FILE;
        let first = fixture.append_foreign_file_claim(path)?;
        let second = fixture.append_foreign_file_claim(path)?;
        let mut events = Ledger::open(fixture.root())?.journal_events_for_test()?;
        // Replay both claims in one checkout, with the larger ID first.
        let worktree = WorktreeId::new();
        let mut ids = [first.max(second), first.min(second)].into_iter();
        for event in &mut events {
            if let JournalOperation::Claim { reservation_id, .. } = &mut event.operation
                && [first, second].contains(reservation_id)
            {
                event.actor.worktree = worktree;
                *reservation_id = ids.next().expect("each claim has one ID");
            }
        }
        let reservations = RetainedReservationSet::replay(&events)?;
        let work = changed_files(
            &[path.parse()?],
            worktree,
            &reservations,
            PathCase::Sensitive,
            HeadCommitRecord::Complete,
        );
        let IssuingWorktreeWork::ChangedFiles {
            unclaimed_files,
            covered_files,
            ..
        } = work
        else {
            panic!("the file changed");
        };
        assert_eq!(unclaimed_files, Vec::new());
        assert_eq!(covered_files.len(), 1);
        assert_eq!(covered_files[0].reservation_id, first.min(second));
        assert_eq!(covered_files[0].files[0].as_str(), path);
        Ok(())
    }

    #[test]
    fn full_checks_distinguish_missing_state_and_unchecked_history() -> Result<(), Box<dyn Error>> {
        let fixture = ChangedFileFixture::new()?;
        let preflight = fixture.observe();
        let Ok(PreparedDriftExecution::Observed(observed)) = preflight.observation else {
            return Err("missing observation".into());
        };
        let cache = fixture.root().join(".git/test-fingerprint");
        for reason in ["StateUnavailable", "HistoryUnchecked"] {
            let observation = super::observation::observe(
                DriftComparisonChoice::CheapDelta,
                &preflight.repository,
                &observed.initial_reservations,
                &[fixture.reservation_id],
                &cache,
            )
            .map_err(|failure| failure.error.to_string())?;
            let super::observation::ObservedDriftChanges::Full(full) = observation.changes else {
                return Err("expected a full check".into());
            };
            assert_eq!(to_value(full.reason)?, reason);
            if reason == "StateUnavailable" {
                super::fingerprint::publish_fingerprint(&cache, &observation.cache_value);
                super::fingerprint::mark_unchecked_history(&cache);
            }
        }
        Ok(())
    }

    #[test]
    fn a_changed_drift_call_decodes_the_complete_checkpoint_once() {
        let fixture = ChangedFileFixture::new().expect("fixture should be created");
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
    fn locked_widening_excludes_only_the_file_pending_recheck() {
        let fixture = ChangedFileFixture::new().expect("fixture should be created");
        fs::write(fixture.root().join(ChangedFileFixture::NEW_FILE), "new\n")
            .expect("new file should write");
        let preflight = fixture.observe();
        let Ok(PreparedDriftExecution::Observed(observed)) = preflight.observation else {
            panic!("drift should observe both files");
        };
        let reservations = &observed.initial_reservations;
        let changes = &observed.observation.changes;
        let path_case = PathCase::Sensitive;
        let prior = super::PreLockForeignPathClassification::build(
            reservations,
            reservations,
            observed.initial_subjects.reporting.as_slice(),
            changes,
            path_case,
        )
        .expect("drift should classify both files");
        let holders = super::provenance::holders_of_head(
            &preflight.repository,
            reservations,
            changes,
            std::collections::HashSet::new(),
        );
        let excluded = ChangedFileFixture::CHANGED_FILE
            .parse()
            .expect("path should parse");
        let decision = super::classification::classify_locked(
            reservations,
            &observed.initial_subjects,
            &observed.observation,
            &prior,
            path_case,
            &holders,
            &super::DriftWideningAuthorization::ExcludePendingRecheck([excluded].into()),
        )
        .expect("drift should classify the free files under the lock");
        let [
            JournalOperation::Widen {
                reservation_id,
                added_scopes,
                ..
            },
        ] = decision.operations.as_slice()
        else {
            panic!("drift should record one widening");
        };
        assert_eq!(*reservation_id, fixture.reservation_id);
        assert_eq!(
            serde_json::to_value(added_scopes).expect("scopes should serialize"),
            serde_json::json!([{"path": ChangedFileFixture::NEW_FILE, "kind": "file"}])
        );
    }

    #[test]
    fn a_failed_holder_read_keeps_the_foreign_files() -> Result<(), Box<dyn Error>> {
        let fixture = ChangedFileFixture::new()?;
        let preflight = fixture.observe();
        let authorization = ledger::resolve_identity(preflight.repository.context())?;
        let observation = BashObservation::from_status(&preflight.repository, authorization);
        let BashObservation::Observed { paths, .. } = observation else {
            panic!("the fixture must have dirty paths");
        };
        let expected = paths.clone();
        assert_ne!(expected, [] as [ReservationScopePath; 0]);
        let mut result = ForeignHeldFiles::observed(
            authorization.worktree_id,
            paths,
            PathCase::Sensitive,
            expected.clone(),
        );
        fs::remove_file(preflight.ledger.journal_path())?;
        DriftReplay {
            ledger:             &preflight.ledger,
            foreign_held_files: &mut result,
            holder_read:        HolderRead::Original,
        }
        .include_holders(&preflight.report.journal_snapshot);
        let files = result.checked_files().expect("the first check succeeded");
        let answer = to_value(files)?;
        assert_eq!(answer["foreign_held_files"], to_value(expected)?);
        assert!(answer.get("changed_file_holders").is_none());
        Ok(())
    }

    #[test]
    fn drift_reads_an_append_after_its_observation_without_a_new_checkpoint_decode() {
        let fixture = ChangedFileFixture::new().expect("fixture should be created");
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
        fixture
            .append_foreign_file_claim(ChangedFileFixture::CHANGED_FILE)
            .expect("claim should append");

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
        let fixture = ChangedFileFixture::new().expect("fixture should be created");
        fs::write(fixture.root().join(ChangedFileFixture::NEW_FILE), "new\n")
            .expect("new file should write");
        let preflight = fixture.observe();
        let foreign = fixture
            .append_foreign_file_claim(ChangedFileFixture::CHANGED_FILE)
            .expect("claim should append");
        let ledger = Ledger::open(fixture.root()).expect("ledger should open");
        let journal = ledger.journal_path();
        let inode = |path: &Path| fs::metadata(path).expect("journal should exist").ino();
        let observed_inode = inode(journal);
        ledger::replace_journal(journal);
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
            [ChangedFileFixture::CHANGED_FILE
                .parse()
                .expect("path should parse")]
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
            serde_json::json!([{"path": ChangedFileFixture::NEW_FILE, "kind": "file"}])
        );
        ledger
            .read_validated_journal()
            .expect("the journal and its projection should agree");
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
                file_judgment:     DriftFileJudgment::Clear,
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
