//! The drift command: observe, read committed history, classify under the ledger lock, and
//! publish.

use std::convert::Infallible;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use super::classification;
use super::classification::PreLockForeignPathClassification;
use super::classification::RefusedRunPathEntry;
use super::fingerprint;
use super::git_output::DriftFingerprintError;
use super::identity::DriftActingIdentity;
use super::identity::DriftRunValidation;
use super::identity::DriftScopeAcquisition;
use super::observation;
use super::observation::BashChanges;
use super::observation::FingerprintObservation;
use super::observation::PostWriteAuthorship;
use super::observation::PostWriteClaimSubject;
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
use super::selection::PostWriteFirstTouchRequirement;
use super::selection::ResolvedDriftSubjects;
use crate::alert;
use crate::alert::Alert;
use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::coordination_identity;
use crate::coordination_identity::CoordinationIdentityRejection;
use crate::coordination_identity::CoordinationIdentityValidationContext;
use crate::coordination_identity::CoordinationIdentityValidationError;
use crate::coordination_identity::IssuingWorktreeRun;
use crate::coordination_identity::RecoveryCommandLine;
use crate::edge::JudgedTargetTip;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::BashHeadFailure;
use crate::git::ReferenceLookup;
use crate::git::RetentionMaintenance;
use crate::git::WorktreeOperation;
use crate::git::WorktreeSettlement;
use crate::hook;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::EditAuthorization;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerError;
use crate::ledger::LedgerReconciliationOutcome;
use crate::ledger::LedgerTransactionError;
use crate::ledger::ReconciliationValidation;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ResolvedEditAuthorization;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::EngineAnswerOccasion;
use crate::output::OutputEnvelope;
use crate::reconcile;
use crate::reconcile::ReconciledDriftPreflight;
use crate::reconcile::ReconciliationReport;
use crate::reservation::ActingHeadContainment;
use crate::reservation::MergeExtent;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedReservationSet;
use crate::scope::DeclaredReservationScopeSet;
use crate::scope::DeclaredReservationScopeSetError;
use crate::scope::PathCase;
use crate::scope::PathCaseError;
use crate::session;
use crate::session::SessionIdentityLookup;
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

enum PreparedDriftExecution {
    CompletedUnchanged(Box<DriftReport>),
    Observed(Box<ObservedDriftExecution>),
}

struct ObservedDriftExecution {
    bash_head:                   Option<ReferenceLookup>,
    initial_reservations:        RetainedReservationSet,
    initial_subjects:            ResolvedDriftSubjects,
    cache_path:                  Option<PathBuf>,
    observation:                 FingerprintObservation,
    acting_identity:             DriftActingIdentity,
    resolved_edit_authorization: ResolvedEditAuthorization,
    identity_validation:         CoordinationIdentityValidationContext,
}

enum DriftTransactionRejection {
    BashHead(BashHeadFailure),
    CoordinationIdentity(CoordinationIdentityValidationError),
    Replay(ReservationReplayError),
    Selection(DriftSelectionError),
}

impl From<DriftTransactionRejection> for DriftExecutionError {
    fn from(rejection: DriftTransactionRejection) -> Self {
        match rejection {
            DriftTransactionRejection::BashHead(reason) => {
                Self::Claim(ClaimError::BashHead(reason))
            },
            DriftTransactionRejection::CoordinationIdentity(error) => error.into(),
            DriftTransactionRejection::Replay(error) => Self::Replay(error),
            DriftTransactionRejection::Selection(error) => Self::Selection(error),
        }
    }
}

struct DriftMutationContext<'observation> {
    bash_head:                            Option<&'observation ReferenceLookup>,
    request:                              DriftRequest,
    ledger:                               &'observation Ledger,
    worktree_context:                     &'observation WorktreeContext,
    acting_identity:                      DriftActingIdentity,
    resolved_edit_authorization:          ResolvedEditAuthorization,
    identity_validation:                  CoordinationIdentityValidationContext,
    path_case:                            PathCase,
    observation:                          &'observation FingerprintObservation,
    pre_lock_foreign_path_classification: &'observation PreLockForeignPathClassification,
    acting_head_containment:              &'observation ActingHeadContainment,
}

/// Execute one cheap or full drift observation and reconcile any changed paths.
pub(crate) fn execute(
    request: DriftRequest,
    recovery_command_line: &RecoveryCommandLine,
) -> OutputEnvelope {
    execute_with_observation(request, recovery_command_line, None, false)
}

pub(crate) fn execute_bash(
    request: DriftRequest,
    recovery: &RecoveryCommandLine,
    changes: BashChanges,
) -> OutputEnvelope {
    execute_with_observation(request, recovery, Some(changes), true)
}

fn execute_with_observation(
    request: DriftRequest,
    recovery_command_line: &RecoveryCommandLine,
    bash: Option<BashChanges>,
    retry: bool,
) -> OutputEnvelope {
    let observing_bash = bash.is_some();
    let candidates = bash
        .as_ref()
        .filter(|_| retry)
        .map(|changes| (changes.changed.clone(), changes.commits.clone()));
    let invocation_directory = match session::command_directory() {
        Ok(invocation_directory) => invocation_directory,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Drift, &error);
        },
    };
    // This must precede reconciliation as well as fingerprint observation: no comparison
    // ran, so this invocation may publish neither journal events nor disposable caches.
    // Discovery failures still receive the existing reconciliation error below.
    if let Ok(context) = WorktreeContext::discover(&invocation_directory) {
        match WorktreeSettlement::observe(context.administrative_directory()) {
            WorktreeSettlement::Settled => {},
            WorktreeSettlement::GitOperationInProgress => {
                return OutputEnvelope::drift(DriftOutcome::NotChecked {
                    not_checked: DriftNotCheckedReason::GitOperationInProgress,
                });
            },
        }
    }
    let reconciled_drift_preflight = match reconcile::reconcile_for_drift(
        &invocation_directory,
        |repository, _, reservations| {
            prepare_drift_execution(
                request,
                repository,
                reservations,
                recovery_command_line,
                bash,
            )
        },
    ) {
        Ok(Enrollment::Enrolled(reconciled_drift_preflight)) => reconciled_drift_preflight,
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => {
            return OutputEnvelope::unconfigured(CommandVerb::Drift, &expected_configuration_path);
        },
        Err(error) => return error.into_output(CommandVerb::Drift),
    };
    let ReconciledDriftPreflight {
        repository,
        report: reconciliation_report,
        ledger,
        observation,
    } = reconciled_drift_preflight;
    let mut capacity_recovery = claim::ClaimCapacityRecovery::default();
    let output_envelope = match observation.and_then(|prepared| {
        execute_inner(
            request,
            &repository,
            &ledger,
            prepared,
            &reconciliation_report,
            recovery_command_line,
            &mut capacity_recovery,
        )
    }) {
        Ok(Enrollment::Enrolled(report)) => {
            OutputEnvelope::drift(DriftOutcome::Checked(Box::new(report)))
        },
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => OutputEnvelope::unconfigured(CommandVerb::Drift, &expected_configuration_path),
        Err(DriftExecutionError::Claim(ClaimError::BashHead(reason))) => {
            if matches!(reason, BashHeadFailure::Changed)
                && let Some((changed, commits)) = candidates
                && let Some(changes) = retry_bash(&invocation_directory, changed, commits)
            {
                return execute_with_observation(
                    request,
                    recovery_command_line,
                    Some(changes),
                    false,
                );
            }
            hook::discard_bash_fingerprint(&repository);
            check_bash(recovery_command_line)
        },
        Err(error) => {
            if observing_bash {
                hook::discard_bash_fingerprint(&repository);
            }
            drift_error(error, &repository, &ledger)
        },
    };
    // `alert_routing` uses `EngineAnswerOccasion::current`: hook-driven drift answers one
    // worktree's session, so it carries only that worktree's alerts; drift run by hand carries
    // every alert.
    let alert_routing = reconciliation_report.alert_routing(EngineAnswerOccasion::current());
    let output_envelope = output_envelope
        .with_alerts(alert_routing.route(reconciliation_report.alerts))
        .with_retention_maintenance(&reconciliation_report.retention_maintenance)
        .with_automatic_releases(&reconciliation_report.settlements);
    capacity_recovery.into_output(output_envelope)
}

// A retry can keep the original writes only while the saved reflog interval remains intact.
fn retry_bash(
    directory: &Path,
    mut changed: Vec<ReservationScopePath>,
    commits: Vec<(GitObjectId, Option<GitObjectId>)>,
) -> Option<BashChanges> {
    let fresh = git::RepositorySnapshot::discover(directory).ok()?;
    let head = fresh.head_object_id().ok()?;
    hook::verify_bash_interval(&fresh, head)?;
    let current = observation::bash_fingerprint(&fresh)?;
    let dirty = current.modified_paths();
    changed.retain(|path| dirty.contains(path));
    (!changed.is_empty() || !commits.is_empty()).then(|| BashChanges {
        head: ReferenceLookup::Present(head.clone()),
        commits,
        changed,
        current,
    })
}

fn drift_error(
    error: DriftExecutionError,
    repository: &crate::git::RepositorySnapshot,
    ledger: &Ledger,
) -> OutputEnvelope {
    match error {
        DriftExecutionError::Selection(error) => OutputEnvelope::invalid_input(
            CommandVerb::Drift,
            &error.diagnostic(repository.context().repository_root()),
        ),
        DriftExecutionError::PostWriteClaimRejected(rejection) => {
            OutputEnvelope::invalid_with_recovery(
                CommandVerb::Drift,
                &rejection.diagnostic(repository.context().repository_root()),
            )
        },
        DriftExecutionError::CoordinationIdentity(rejection) => {
            OutputEnvelope::coordination_identity_rejected(CommandVerb::Drift, rejection)
        },
        DriftExecutionError::Claim(error) => error.into_output(CommandVerb::Drift),
        DriftExecutionError::Transaction(error) => {
            OutputEnvelope::transaction_error(CommandVerb::Drift, &error)
        },
        DriftExecutionError::Ledger(error) => {
            OutputEnvelope::ledger_error(CommandVerb::Drift, &error)
        },
        DriftExecutionError::Replay(error) => {
            OutputEnvelope::replay_failure(CommandVerb::Drift, ledger.journal_path(), &error)
        },
        error => OutputEnvelope::ledger_unreadable(CommandVerb::Drift, &error),
    }
}

/// Check the retained state without reconciliation, marker updates or drift publication.
pub(crate) fn check_bash(recovery: &RecoveryCommandLine) -> OutputEnvelope {
    let directory = match session::command_directory() {
        Ok(directory) => directory,
        Err(error) => return OutputEnvelope::ledger_unreadable(CommandVerb::Drift, &error),
    };
    let repository = match crate::git::RepositorySnapshot::discover(&directory) {
        Ok(repository) => repository,
        Err(error) => return OutputEnvelope::ledger_error(CommandVerb::Drift, &error),
    };
    let ledger = match Ledger::open_from_discovered_worktree(repository.context()) {
        Ok(ledger) => ledger,
        Err(error) => return OutputEnvelope::ledger_error(CommandVerb::Drift, &error),
    };
    match retained_alerts(&repository, &ledger, recovery) {
        Ok(alerts) => OutputEnvelope::drift(DriftOutcome::Checked(Box::new(
            DriftReport::unchanged(DriftComparisonChoice::CheapDelta.report_mode(), &[]),
        )))
        .with_alerts(alerts),
        Err(error) => drift_error(error, &repository, &ledger),
    }
}

fn retained_alerts(
    repository: &crate::git::RepositorySnapshot,
    ledger: &Ledger,
    recovery: &RecoveryCommandLine,
) -> Result<Vec<Alert>, DriftExecutionError> {
    let reservations = ledger.read_validated_journal()?.into_reservations()?;
    let context = repository.context();
    let mut alerts = Vec::new();
    let identity = match ledger::read_worktree_identity(context.administrative_directory()) {
        Ok(_) => ledger::resolve_identity(context)?,
        Err(LedgerError::Io(error)) if error.cause().kind() == ErrorKind::NotFound => {
            let SessionIdentityLookup::Mapped(mapped) =
                session::resolve(&context.ledger_directory())
            else {
                return Ok(alerts);
            };
            // A new checkout cannot own a recorded selection. Validate it without writing an ID.
            let worktree_id = WorktreeId::new();
            ResolvedEditAuthorization::for_edit_authorization(
                worktree_id,
                EditAuthorization::Session {
                    coordination_run_id: mapped.coordination_run_id(),
                    reservation_id: mapped.reservation_id(),
                    worktree_id,
                },
            )
        },
        Err(error) => return Err(error.into()),
    };
    let worktree = identity.worktree_id;
    let validation =
        CoordinationIdentityValidationContext::for_user_command(identity, context, recovery);
    coordination_identity::validate_coordination_identity(&reservations, &validation)?;
    let Ok(Enrollment::Enrolled(config)) = BerthConfig::read(&context.configuration_lookup())
    else {
        return Ok(alerts);
    };
    let Ok(trunk) = config.repository_trunk() else {
        return Ok(alerts);
    };
    for reservation in reservations
        .iter()
        .filter(|reservation| reservation.actor().worktree == worktree)
    {
        let target = reservation.target().or_trunk(&trunk);
        let branch = target
            .judging_branch(context.repository_root(), &trunk)
            .ok();
        if matches!(
            reservation.lifecycle(),
            ReservationLifecycle::Released { .. }
        ) {
            let tip = branch
                .and_then(|branch| {
                    git::branch_object_id(&repository.object_reader(), branch.target().short_name())
                        .ok()
                })
                .map_or(JudgedTargetTip::ObjectUnknown, JudgedTargetTip::Resolved);
            alerts.extend(alert::for_lost_integration_evidence(reservation, &tip)?);
            continue;
        }
        if branch.is_some_and(|branch| branch.target() != target) {
            alerts.push(Alert::TargetMissing {
                reservation_id: reservation.id(),
                target:         target.clone(),
                commands:       vec![format!(
                    "cargo-berth retarget {} --target <branch>",
                    reservation.id()
                )],
            });
        }
        if let MergeExtent::Unavailable { failure, .. } = reservation.merge_extent()
            && reservation.merge_extent().retains_protection()
        {
            alerts.push(Alert::MergeExtentUnavailable {
                reservation_id: reservation.id(),
                failure:        failure.clone(),
            });
        }
    }
    Ok(alerts)
}

fn prepare_drift_execution(
    request: DriftRequest,
    repository: &crate::git::RepositorySnapshot,
    initial_reservations: RetainedReservationSet,
    recovery_command_line: &RecoveryCommandLine,
    bash: Option<BashChanges>,
) -> Result<PreparedDriftExecution, DriftExecutionError> {
    let worktree_context = repository.context();
    let (resolved_edit_authorization, worktree_id) = match request.reservation {
        DriftReservationSelection::EveryActiveForPostCommit { .. } => {
            let worktree_id = match prepare_worktree_comparison(
                comparable_worktree(worktree_context, &request)?,
                request.comparison,
            ) {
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
            let worktree_id = match prepare_worktree_comparison(
                comparable_worktree(worktree_context, &request)?,
                request.comparison,
            ) {
                WorktreeComparisonReadiness::Ready(worktree_id) => worktree_id,
                WorktreeComparisonReadiness::CompletedUnchanged(report) => {
                    return Ok(PreparedDriftExecution::CompletedUnchanged(report));
                },
            };
            (resolved_edit_authorization, worktree_id)
        },
    };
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
    )?;
    let initial_subjects = request
        .reservation
        .resolve(&initial_reservations, acting_identity)?;
    let cache_path =
        fingerprint::fingerprint_cache_path(worktree_context.common_git_directory(), worktree_id);
    let direct = bash.is_none();
    let bash_head = bash.as_ref().map(|changes| changes.head.clone());
    let observation = match bash {
        Some(changes) => changes.into_observation(
            repository,
            &initial_reservations,
            initial_subjects.reporting.as_slice(),
        )?,
        None => observation::observe(
            request.comparison,
            repository,
            &initial_reservations,
            initial_subjects.reporting.as_slice(),
            &cache_path,
        )?,
    };
    Ok(PreparedDriftExecution::Observed(Box::new(
        ObservedDriftExecution {
            bash_head,
            initial_reservations,
            initial_subjects,
            cache_path: direct.then_some(cache_path),
            observation,
            acting_identity,
            resolved_edit_authorization,
            identity_validation,
        },
    )))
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
        bash_head,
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
    if !observation.changes.has_changes_for(reporting) {
        let report = DriftReport::unchanged(observation.comparison, reporting);
        if !reporting.is_empty() {
            finish_drift_fingerprint(&report, cache_path.as_deref(), &observation);
        }
        return Ok(Enrollment::Enrolled(report));
    }
    let first_touch_required = matches!(
        initial_subjects.post_write_first_touch,
        PostWriteFirstTouchRequirement::Required
    );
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
    if initial_subjects.reporting.is_empty() && first_touch_required {
        let attribution = claim_post_write_paths(
            &observation,
            bash_head,
            recovery_command_line,
            capacity_recovery,
        )?;
        let report = DriftReport {
            comparison:        observation.comparison,
            path_attribution:  attribution.outcome,
            results:           attribution.results,
            scope_acquisition: DriftScopeAcquisition::Permitted,
        };
        finish_drift_fingerprint(&report, cache_path.as_deref(), &observation);
        return Ok(Enrollment::Enrolled(report));
    }
    let path_case = PathCase::read(worktree_context.common_git_directory())?;
    let (initial_reservations, acting_head_containment) = prepared_acting_head_containment(
        initial_reservations,
        repository,
        resolved_edit_authorization,
    );
    let pre_lock_foreign_path_classification = classify_foreign_paths_before_lock(
        repository,
        &initial_reservations,
        initial_subjects.reporting.as_slice(),
        &observation,
        acting_identity,
        &reconciliation_report.repository_snapshot,
        path_case,
    )?;
    let drift_mutation_context = DriftMutationContext {
        bash_head: bash_head.as_ref(),
        request,
        ledger,
        worktree_context,
        acting_identity,
        resolved_edit_authorization,
        identity_validation,
        path_case,
        observation: &observation,
        pre_lock_foreign_path_classification: &pre_lock_foreign_path_classification,
        acting_head_containment: &acting_head_containment,
    };
    let (mut report, maintenance) = transact_classification(&drift_mutation_context)?;
    maintenance.report_new_deletion(&reconciliation_report.retention_maintenance);
    provenance::name_incursion_commits(
        &initial_reservations,
        &observation.changes,
        pre_lock_foreign_path_classification.committed_history(),
        &mut report,
    );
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
    let acquisition_permitted =
        matches!(report.scope_acquisition, DriftScopeAcquisition::Permitted);
    if acquisition_permitted && first_touch_required {
        let attribution = claim_post_write_paths(
            &observation,
            bash_head,
            recovery_command_line,
            capacity_recovery,
        )?;
        report.path_attribution = attribution.outcome;
        report.results.extend(attribution.results);
    }
    finish_drift_fingerprint(&report, cache_path.as_deref(), &observation);
    Ok(Enrollment::Enrolled(report))
}

fn finish_drift_fingerprint(
    report: &DriftReport,
    cache_path: Option<&Path>,
    observation: &FingerprintObservation,
) {
    let Some(cache_path) = cache_path else { return };
    if matches!(report.scope_acquisition, DriftScopeAcquisition::Permitted)
        && !report.has_blocking_effect()
    {
        fingerprint::publish_fingerprint(cache_path, &observation.cache_value);
    } else {
        fingerprint::invalidate_fingerprint(cache_path);
    }
}

/// Read acting-head containment before the lock and carry it into the replay.
fn prepared_acting_head_containment(
    reservations: RetainedReservationSet,
    repository: &crate::git::RepositorySnapshot,
    resolved_edit_authorization: ResolvedEditAuthorization,
) -> (RetainedReservationSet, ActingHeadContainment) {
    let containment = ActingHeadContainment::observe_for_actor(
        &reservations,
        repository,
        resolved_edit_authorization,
    );
    let reservations = reservations.with_acting_head_containment(containment.clone());
    (reservations, containment)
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
    bash_head: Option<ReferenceLookup>,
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
        bash_head,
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
    let outcome = context.ledger.transact_guarded_reconciliation(
        journal_mutation_actor.worktree_id,
        journal_mutation_actor.coordination_run_id,
        || {
            context
                .bash_head
                .and_then(|head| head.failure(context.worktree_context.repository_root()))
                .map(DriftTransactionRejection::BashHead)
        },
        |state| {
            let reservations = match state.reservations() {
                Ok(reservations) => reservations
                    .clone()
                    .with_acting_head_containment(context.acting_head_containment.clone()),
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
                Ok(decision) => {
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
        |output, _, _| Ok(output),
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
    use std::io::ErrorKind;
    use std::path::PathBuf;

    use serde_json::Value;
    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::DriftSelectionError;
    use super::PostWriteClaimRejection;
    use super::PreparedDriftExecution;
    use super::prepare_drift_execution;
    use crate::coordination_identity::RecoveryCommandLine;
    use crate::drift::constants::DRIFT_CACHE_FILE_PREFIX;
    use crate::drift::identity::DriftScopeAcquisition;
    use crate::drift::report::DriftComparisonMode;
    use crate::drift::report::DriftPathAttributionOutcome;
    use crate::drift::report::DriftReport;
    use crate::drift::selection::DriftComparisonChoice;
    use crate::drift::selection::DriftRequest;
    use crate::drift::selection::DriftReservationSelection;
    use crate::drift::selection::PostCommitWideningSelection;
    use crate::ledger;
    use crate::ledger::LedgerError;
    use crate::ledger::WorktreeContext;
    use crate::output::OutputEnvelope;
    use crate::reservation::RetainedReservationSet;
    use crate::scope::DeclaredReservationScopeSetError;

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
            RetainedReservationSet::default(),
            &RecoveryCommandLine::current_process(),
            None,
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
                RetainedReservationSet::default(),
                &RecoveryCommandLine::current_process(),
                None,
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
