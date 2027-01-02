//! Atomic first-touch edit claims with one blocked-path reconciliation retry.

use std::path::Path;
use std::path::PathBuf;

use super::claim;
use super::claim::CheckAcquisitionDecision;
use super::claim::CheckReservationSelection;
use super::claim::ClaimCapacityRecovery;
use super::claim::ClaimError;
use super::claim::FirstTouchClaimExecution;
use super::claim::FirstTouchClaimRequest;
use super::claim::FirstTouchConflictHandling;
use super::claim::FirstTouchConflictOutcome;
use super::claim::FirstTouchObservation;
use super::claim::PhaseReservationCandidate;
use super::claim::ReservationAcquisition;
use super::refusal;
use crate::answer::OverlapApprover;
use crate::config::BerthConfig;
use crate::config::DefaultAnswer;
use crate::config::Enrollment;
use crate::coordination_identity;
use crate::coordination_identity::CoordinationIdentityRejection;
use crate::coordination_identity::CoordinationIdentityValidationContext;
use crate::coordination_identity::CoordinationIdentityValidationError;
use crate::coordination_identity::PresentedCoordinationRun;
use crate::coordination_identity::RecoveryCommandLine;
use crate::gate_timing::GateStep;
use crate::git::RepositorySnapshot;
use crate::hook;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger::CheckIdentity;
use crate::ledger::EmptyReservationScopeSet;
use crate::ledger::Ledger;
use crate::ledger::LedgerError;
use crate::ledger::RefusedVerb;
use crate::ledger::ReplayPosition;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ResolvedEditAuthorization;
use crate::ledger::ResolvedJournalMutationActor;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::OutputEnvelope;
use crate::reconcile;
use crate::reservation::ActingHeadContainment;
use crate::reservation::Reservation;
use crate::reservation::ReservationConflict;
use crate::reservation::ReservationFacts;
use crate::reservation::ReservationReplayError;
use crate::scope::DeclaredReservationScopeSet;
use crate::scope::PathCase;
use crate::scope::PathCaseError;
use crate::session;
use crate::uncovered_work;
use crate::unread_holder;
use crate::worktree::WorktreeMarkerSweepContext;
use crate::worktree::WorktreeRegistry;
use crate::worktree::liveness::CheckoutRecovery;

/// How a check treats files that the selected reservation declares.
#[derive(Clone, Copy)]
pub(crate) enum HeldFilePolicy {
    CheckConflicts,
    AcceptDeclared,
}

/// A parsed edit check with lexically valid requested paths.
pub(crate) struct CheckRequest {
    pub(crate) held_file_policy:      HeldFilePolicy,
    /// The exact paths the edit operation proposes to modify.
    pub(crate) declared_scopes:       DeclaredReservationScopeSet,
    /// How locked first-touch validation selects the reservation to continue.
    pub(crate) reservation_selection: CheckReservationSelection,
}

struct CheckDecision {
    requester:         ResolvedJournalMutationActor,
    acquisition:       CheckAcquisitionDecision,
    scopes:            ReservationScopeSet,
    /// The reservations with the `ActingHeadContainment` of this edit.
    reservations:      ReservationFacts,
    conflicts:         Vec<ReservationConflict>,
    merge_observation: MergeObservationRequirement,
    approver:          Option<OverlapApprover>,
    /// The answer that lets an overlapping edit proceed instead of stopping, when configured.
    default_answer:    Option<DefaultAnswer>,
}

/// Whether a cached overlap answer can grant an edit without observing other branches.
enum MergeObservationRequirement {
    /// At least one foreign branch can have acquired new committed or dirty paths.
    Required,
    /// Only this checkout or explicitly released reservations remain.
    NotNeeded,
}

/// A prerequisite that failed before an overlap decision could be reached.
enum CheckDecisionError {
    /// The worktree has no configuration file.
    Unconfigured(PathBuf),
    /// The ledger snapshot could not be read.
    Ledger(LedgerError),
    /// The repository's path-case rule could not be determined.
    PathCase(PathCaseError),
    /// The retained reservation set could not be replayed.
    ReservationReplay(ReservationReplayError),
    /// The process identity is stale or belongs to another worktree.
    CoordinationIdentity(Box<CoordinationIdentityRejection>, Vec<ReservationId>),
    /// More than one reservation declares the edit and the caller has not selected an owner.
    AmbiguousEditHookOwners(Vec<PhaseReservationCandidate>),
}

impl From<CoordinationIdentityValidationError> for CheckDecisionError {
    fn from(error: CoordinationIdentityValidationError) -> Self {
        match error {
            CoordinationIdentityValidationError::Rejected(rejection) => {
                Self::CoordinationIdentity(Box::new(rejection), Vec::new())
            },
            CoordinationIdentityValidationError::InvalidCanonicalWorktreeRoot(path) => {
                Self::Ledger(LedgerError::InvalidCanonicalWorktreeRoot(path))
            },
        }
    }
}

impl CheckDecisionError {
    fn displaced_holder(&self, id: ReservationId) -> bool {
        matches!(self, Self::CoordinationIdentity(_, ids) if ids.contains(&id))
    }

    fn into_output(self, context: &WorktreeContext) -> OutputEnvelope {
        match self {
            Self::Unconfigured(path) => OutputEnvelope::unconfigured(CommandVerb::Check, &path),
            Self::Ledger(error) => OutputEnvelope::ledger_error(CommandVerb::Check, &error),
            Self::PathCase(error) => OutputEnvelope::ledger_unreadable(CommandVerb::Check, &error),
            Self::ReservationReplay(error) => {
                OutputEnvelope::replay_failure(CommandVerb::Check, &context.journal_path(), &error)
            },
            Self::CoordinationIdentity(rejection, _) => {
                OutputEnvelope::coordination_identity_rejected(CommandVerb::Check, *rejection)
            },
            Self::AmbiguousEditHookOwners(candidates) => {
                OutputEnvelope::ambiguous_active_run_reservations(
                    CommandVerb::Check,
                    &candidates,
                    context.repository_root(),
                )
            },
        }
    }
}

/// Permit an already-protected edit immediately; acquire every other edit under the lock.
pub(crate) fn execute(
    check_request: CheckRequest,
    recovery_command_line: &RecoveryCommandLine,
) -> OutputEnvelope {
    let invocation_directory = match session::command_directory() {
        Ok(invocation_directory) => invocation_directory,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Check, &error);
        },
    };
    execute_at(&invocation_directory, check_request, recovery_command_line)
}

fn execute_at(
    invocation_directory: &Path,
    check_request: CheckRequest,
    recovery_command_line: &RecoveryCommandLine,
) -> OutputEnvelope {
    let repository = match RepositorySnapshot::discover(invocation_directory) {
        Ok(repository) => repository,
        Err(error) => return OutputEnvelope::ledger_error(CommandVerb::Check, &error),
    };
    let ledger = if matches!(
        check_request.reservation_selection,
        CheckReservationSelection::EditHook
    ) {
        Ledger::for_edit_check(repository.context())
    } else {
        Ledger::for_command_check(repository.context())
    };
    let inputs = CheckInputs::read(
        &ledger,
        repository.context(),
        check_request.declared_scopes.clone(),
    );
    execute_after_read(
        &repository,
        &ledger,
        check_request,
        recovery_command_line,
        inputs,
    )
}

fn execute_after_read(
    repository: &RepositorySnapshot,
    ledger: &Ledger,
    check_request: CheckRequest,
    recovery_command_line: &RecoveryCommandLine,
    mut inputs: Result<CheckInputs, CheckDecisionError>,
) -> OutputEnvelope {
    let scopes = check_request.declared_scopes.clone();
    let selection = check_request.reservation_selection;
    if matches!(
        check_request.held_file_policy,
        HeldFilePolicy::AcceptDeclared
    ) && !matches!(selection, CheckReservationSelection::EditHook)
        && let Ok(read) = &inputs
    {
        match read.accept_declared(
            ledger,
            repository.context(),
            selection,
            recovery_command_line,
        ) {
            Ok(accepted) => {
                return OutputEnvelope::accepted_files(accepted.scopes, accepted.acquisition);
            },
            Err(OrdinaryCheck::JournalChanged) => {
                inputs = CheckInputs::read(ledger, repository.context(), scopes.clone());
            },
            Err(OrdinaryCheck::NotEligible) => {},
        }
    }
    let mut capacity_recovery = ClaimCapacityRecovery::default();
    let output = match inputs
        .and_then(|inputs| inputs.decide(repository, selection, recovery_command_line))
    {
        Ok(decision) => execute_with_capacity_recovery(
            decision,
            ledger,
            repository,
            check_request,
            recovery_command_line,
            &mut capacity_recovery,
        ),
        Err(CheckDecisionError::CoordinationIdentity(_, ids)) if !ids.is_empty() => {
            reconcile_and_retry(
                ledger,
                repository,
                check_request.declared_scopes,
                selection,
                recovery_command_line,
                &mut capacity_recovery,
            )
        },
        Err(error) => error.into_output(repository.context()),
    };
    let answer = capacity_recovery.into_output(output);
    if let Some(run) = answer.checked_run() {
        hook::mark_hooked(repository, scopes, run);
    } else if matches!(selection, CheckReservationSelection::EditHook) {
        return answer.for_edit_hook();
    }
    answer
}

fn execute_with_capacity_recovery(
    first_decision: CheckDecision,
    ledger: &Ledger,
    repository: &RepositorySnapshot,
    check_request: CheckRequest,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> OutputEnvelope {
    if let CheckAcquisitionDecision::HeldBySelectedReservation(held) = first_decision.acquisition {
        let (acquisition, scopes) = held.publish(repository.context());
        return OutputEnvelope::clear_check(scopes, acquisition, None);
    }
    if matches!(
        first_decision.merge_observation,
        MergeObservationRequirement::Required
    ) {
        if matches!(
            check_request.reservation_selection,
            CheckReservationSelection::EditHook
        ) && first_decision.conflicts.is_empty()
        {
            let acquisition = acquire_first_touch(
                ledger,
                repository,
                check_request.declared_scopes.clone(),
                check_request.reservation_selection,
                FirstTouchObservation::EditedPath,
                recovery_command_line,
                capacity_recovery,
            );
            if !matches!(acquisition, Err(ClaimError::FullReconciliationRequired(_))) {
                return render_acquisition(
                    acquisition,
                    first_decision.approver,
                    first_decision.requester,
                    ledger,
                );
            }
        }
        return reconcile_and_retry(
            ledger,
            repository,
            check_request.declared_scopes,
            check_request.reservation_selection,
            recovery_command_line,
            capacity_recovery,
        );
    }
    if first_decision.conflicts.is_empty() {
        return match acquire_first_touch(
            ledger,
            repository,
            check_request.declared_scopes.clone(),
            check_request.reservation_selection,
            FirstTouchObservation::Retained,
            recovery_command_line,
            capacity_recovery,
        ) {
            Ok(Enrollment::Enrolled(FirstTouchClaimExecution::Blocked { .. })) => {
                reconcile_and_retry(
                    ledger,
                    repository,
                    check_request.declared_scopes,
                    check_request.reservation_selection,
                    recovery_command_line,
                    capacity_recovery,
                )
            },
            acquisition => render_acquisition(
                acquisition,
                first_decision.approver,
                first_decision.requester,
                ledger,
            ),
        };
    }
    reconcile_and_retry(
        ledger,
        repository,
        check_request.declared_scopes,
        check_request.reservation_selection,
        recovery_command_line,
        capacity_recovery,
    )
}

/// Repeat the decision after reconciliation.
fn reconcile_and_retry(
    ledger: &Ledger,
    repository: &RepositorySnapshot,
    declared_scopes: DeclaredReservationScopeSet,
    reservation_selection: CheckReservationSelection,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> OutputEnvelope {
    let mut reconciliation_report = match reconcile::reconcile_for_check(repository, ledger) {
        Ok(Enrollment::Enrolled(reconciliation_report)) => reconciliation_report,
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => {
            return OutputEnvelope::unconfigured(CommandVerb::Check, &expected_configuration_path);
        },
        Err(error) => return error.into_output(CommandVerb::Check),
    };
    let retried_decision =
        match CheckInputs::read(ledger, repository.context(), declared_scopes.clone()).and_then(
            |inputs| inputs.decide(repository, reservation_selection, recovery_command_line),
        ) {
            Ok(decision) => decision,
            Err(error) => {
                let recovery =
                    reconciliation_report.blocked_recovery(|id| error.displaced_holder(id));
                return error
                    .into_output(repository.context())
                    .with_caller_alerts(recovery)
                    .with_alerts(reconciliation_report.alerts)
                    .with_retention_maintenance(&reconciliation_report.retention_maintenance)
                    .with_automatic_releases(&reconciliation_report.settlements);
            },
        };
    // A configured default answer records itself under the lock before the edit is protected.
    let output =
        if retried_decision.conflicts.is_empty() || retried_decision.default_answer.is_some() {
            match unread_holder::judge(
                &reconciliation_report,
                repository,
                &retried_decision.reservations,
                &retried_decision.scopes,
            ) {
                Ok(mut alerts) => {
                    let answer = render_acquisition(
                        acquire_first_touch(
                            ledger,
                            repository,
                            declared_scopes,
                            reservation_selection,
                            FirstTouchObservation::Retained,
                            recovery_command_line,
                            capacity_recovery,
                        ),
                        retried_decision.approver,
                        retried_decision.requester,
                        ledger,
                    );
                    if answer.checked_run().is_some() {
                        let report = capacity_recovery.latest_or(&mut reconciliation_report);
                        alerts
                            .alerts
                            .extend(uncovered_work::judge(report, repository, |_| {
                                retried_decision.scopes.as_slice().into()
                            }));
                    }
                    alerts.show_on(answer)
                },
                Err(refusal) => {
                    let recovery = reconciliation_report
                        .blocked_recovery(|id| refusal.reservations.contains(&id));
                    OutputEnvelope::holder_unread(CommandVerb::Check, refusal)
                        .with_caller_alerts(recovery)
                },
            }
        } else {
            refusal::record(
                ledger,
                retried_decision.requester,
                RefusedVerb::Check,
                &retried_decision.scopes,
                &retried_decision.conflicts,
            );
            let recovery = reconciliation_report.blocked_recovery(|id| {
                retried_decision
                    .conflicts
                    .iter()
                    .any(|c| c.reservation_id == id)
            });
            OutputEnvelope::blocked_check(
                retried_decision.scopes,
                retried_decision.conflicts,
                retried_decision.approver,
            )
            .with_caller_alerts(recovery)
        };
    output
        .with_blocking_holder_notices(&reconciliation_report)
        .with_alerts(reconciliation_report.alerts)
        .with_retention_maintenance(&reconciliation_report.retention_maintenance)
        .with_automatic_releases(&reconciliation_report.settlements)
}

fn acquire_first_touch(
    ledger: &Ledger,
    repository: &RepositorySnapshot,
    declared_scopes: DeclaredReservationScopeSet,
    reservation_selection: CheckReservationSelection,
    observation: FirstTouchObservation,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<Enrollment<FirstTouchClaimExecution>, ClaimError> {
    claim::acquire_first_touch_for_check(
        FirstTouchClaimRequest {
            declared_scopes,
            conflict_handling: FirstTouchConflictHandling::RefuseRequest,
        },
        reservation_selection,
        repository,
        ledger,
        observation,
        recovery_command_line,
        capacity_recovery,
    )
}

fn render_acquisition(
    acquisition: Result<Enrollment<FirstTouchClaimExecution>, ClaimError>,
    approver: Option<OverlapApprover>,
    requester: ResolvedJournalMutationActor,
    ledger: &Ledger,
) -> OutputEnvelope {
    match acquisition {
        // Only a post-write request can lose all its paths. A check always names a scope.
        Ok(Enrollment::Enrolled(FirstTouchClaimExecution::NotNeeded)) => {
            OutputEnvelope::invalid_input(CommandVerb::Check, &EmptyReservationScopeSet.to_string())
        },
        Ok(Enrollment::Enrolled(FirstTouchClaimExecution::Acquired {
            acquisition,
            scopes,
            conflicts: FirstTouchConflictOutcome::None,
        })) => OutputEnvelope::clear_check(scopes, acquisition, None),
        Ok(Enrollment::Enrolled(FirstTouchClaimExecution::Acquired {
            acquisition,
            scopes,
            conflicts: FirstTouchConflictOutcome::AnsweredByDefault { answered },
        })) => OutputEnvelope::clear_check(scopes, acquisition, Some(answered)),
        Ok(Enrollment::Enrolled(FirstTouchClaimExecution::Acquired {
            scopes,
            conflicts: FirstTouchConflictOutcome::PostWriteIncursion { conflicts, .. },
            ..
        })) => OutputEnvelope::blocked_check(scopes, conflicts, approver),
        Ok(Enrollment::Enrolled(FirstTouchClaimExecution::Blocked { scopes, conflicts })) => {
            refusal::record(ledger, requester, RefusedVerb::Check, &scopes, &conflicts);
            OutputEnvelope::blocked_check(scopes, conflicts, approver)
        },
        Ok(Enrollment::Enrolled(FirstTouchClaimExecution::ReservationLimitReached(maximum))) => {
            OutputEnvelope::check_reservation_limit_reached(maximum, ledger.journal_path())
        },
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => OutputEnvelope::unconfigured(CommandVerb::Check, &expected_configuration_path),
        Err(error) => error.into_output(CommandVerb::Check),
    }
}

enum OrdinaryCheck {
    NotEligible,
    JournalChanged,
}

struct AcceptedFiles {
    acquisition: ReservationAcquisition,
    scopes:      ReservationScopeSet,
}

struct CheckInputs {
    configuration:      BerthConfig,
    reservations:       ReservationFacts,
    replay_position:    ReplayPosition,
    path_case:          PathCase,
    acquisition_scopes: ReservationScopeSet,
    scopes:             ReservationScopeSet,
    identity:           CheckIdentity,
}

impl CheckInputs {
    fn read(
        ledger: &Ledger,
        worktree_context: &WorktreeContext,
        declared_scopes: DeclaredReservationScopeSet,
    ) -> Result<Self, CheckDecisionError> {
        let _step = GateStep::Decision.enter();
        let configuration = match BerthConfig::read(&worktree_context.configuration_lookup())
            .map_err(LedgerError::from)
            .map_err(CheckDecisionError::Ledger)?
        {
            Enrollment::Enrolled(configuration) => configuration,
            Enrollment::Unconfigured {
                expected_configuration_path,
            } => {
                return Err(CheckDecisionError::Unconfigured(
                    expected_configuration_path,
                ));
            },
        };
        let (reservations, replay_position) = ledger
            .with_validated_reservation_facts(|facts, replay_position| {
                (facts.cloned().map_err(Clone::clone), replay_position)
            })
            .map_err(CheckDecisionError::Ledger)?;
        let path_case = PathCase::read(worktree_context.common_git_directory())
            .map_err(CheckDecisionError::PathCase)?;
        // Refusal follows the full declared edit, including every child of a tree scope.
        // First-touch acquisition separately retains its exact-file scope contract.
        let acquisition_scopes = declared_scopes.clone().into_exact_file_antichain(path_case);
        let scopes = declared_scopes.into_minimal_antichain(path_case);
        let reservations = reservations.map_err(CheckDecisionError::ReservationReplay)?;
        let identity = CheckIdentity::read(worktree_context).map_err(CheckDecisionError::Ledger)?;
        Ok(Self {
            configuration,
            reservations,
            replay_position,
            path_case,
            acquisition_scopes,
            scopes,
            identity,
        })
    }

    fn accept_declared(
        &self,
        ledger: &Ledger,
        context: &WorktreeContext,
        selection: CheckReservationSelection,
        recovery: &RecoveryCommandLine,
    ) -> Result<AcceptedFiles, OrdinaryCheck> {
        let result = self.accept_published(context, selection, recovery);
        // The session check reads the journal again. Another process can add a record before or
        // during that read, so compare the length after it.
        if !ReplayPosition::matches_length(ledger.journal_path(), self.replay_position.end_offset())
        {
            return Err(OrdinaryCheck::JournalChanged);
        }
        result
    }

    fn accept_published(
        &self,
        context: &WorktreeContext,
        selection: CheckReservationSelection,
        recovery: &RecoveryCommandLine,
    ) -> Result<AcceptedFiles, OrdinaryCheck> {
        let held = CheckAcquisitionDecision::accept_declared(
            &self.reservations,
            &self
                .configuration
                .repository_trunk()
                .map_err(|_| OrdinaryCheck::NotEligible)?,
            &self.scopes,
            selection,
            self.identity,
            self.path_case,
            context,
        )
        .ok_or(OrdinaryCheck::NotEligible)?;
        // The ordinary check reports identity errors in its usual order.
        validate_caller(&self.reservations, self.identity.caller, context, recovery)
            .map_err(|_| OrdinaryCheck::NotEligible)?;
        let (acquisition, scopes) = held.already_published();
        Ok(AcceptedFiles {
            acquisition,
            scopes,
        })
    }

    fn decide(
        self,
        repository: &RepositorySnapshot,
        reservation_selection: CheckReservationSelection,
        recovery_command_line: &RecoveryCommandLine,
    ) -> Result<CheckDecision, CheckDecisionError> {
        let _step = GateStep::Decision.enter();
        let Self {
            configuration,
            reservations,
            path_case,
            acquisition_scopes,
            scopes,
            identity,
            ..
        } = self;
        let caller_identity = identity.caller;
        let worktree_context = repository.context();
        let edit_hook = matches!(reservation_selection, CheckReservationSelection::EditHook);
        let edit_authorization = if edit_hook {
            claim::edit_hook_authorization(
                &reservations,
                caller_identity,
                &acquisition_scopes,
                path_case,
                &worktree_context.ledger_directory(),
            )
            .map_err(CheckDecisionError::AmbiguousEditHookOwners)
        } else {
            Ok(caller_identity)
        };
        let repository = check_repository_observation(repository);
        let acting_head_containment = ActingHeadContainment::observe_for_edit(
            &reservations,
            &repository,
            *edit_authorization.as_ref().unwrap_or(&caller_identity),
            &scopes,
            path_case,
        );
        let reservations = reservations.with_acting_head_containment(acting_head_containment);
        if let Err(mut error) = validate_caller(
            &reservations,
            caller_identity,
            worktree_context,
            recovery_command_line,
        ) {
            // A copy can retain a marker or session from another path.
            if let CheckDecisionError::CoordinationIdentity(rejection, ids) = &mut error
                && let Some(run) = rejection.displaced_run()
            {
                let contexts = WorktreeRegistry::read(&repository).map(|registry| {
                    registry.marker_sweep_contexts(worktree_context.common_git_directory())
                });
                ids.extend(
                    reservations
                        .iter()
                        .filter(|r| r.is_active_for_coordination_run(run))
                        .filter(|r| {
                            // After a failed read, reconciliation decides for every reservation.
                            contexts.as_ref().map_or(true, |all| {
                                matches!(
                                    WorktreeMarkerSweepContext::recovery_candidate(all, r),
                                    CheckoutRecovery::Candidate(_)
                                )
                            })
                        })
                        .map(Reservation::id),
                );
            }
            return Err(error);
        }
        let resolved_edit_authorization = edit_authorization?;
        let conflicts =
            reservations.conflicts_for_edit(&scopes, resolved_edit_authorization, path_case);
        let acquisition = if conflicts.is_empty()
            && resolved_edit_authorization == caller_identity
            && !session::command_selection_needs_publication(&worktree_context.ledger_directory())
            && let Ok(repository_trunk) = configuration.repository_trunk()
        {
            claim::selected_reservation_check_acquisition(
                &reservations,
                &repository_trunk,
                acquisition_scopes,
                reservation_selection,
                identity,
                path_case,
            )
        } else {
            CheckAcquisitionDecision::NeedsLockedDecision
        };
        let merge_observation =
            merge_observation_requirement(&reservations, resolved_edit_authorization.worktree_id);
        Ok(CheckDecision {
            acquisition,
            scopes,
            reservations,
            conflicts,
            merge_observation,
            approver: configuration.overlap_approver(worktree_context.repository_root()),
            default_answer: configuration.default_answer,
            requester: resolved_edit_authorization
                .journal_mutation_actor_for(resolved_edit_authorization.coordination_run_id),
        })
    }
}

fn validate_caller(
    reservations: &ReservationFacts,
    caller_identity: ResolvedEditAuthorization,
    worktree_context: &WorktreeContext,
    recovery_command_line: &RecoveryCommandLine,
) -> Result<(), CheckDecisionError> {
    let identity_validation = CoordinationIdentityValidationContext::for_user_command(
        caller_identity,
        worktree_context,
        recovery_command_line,
    );
    coordination_identity::validate_coordination_identity(reservations, &identity_validation)
        .map_err(CheckDecisionError::from)?;
    validate_edit_worktree_occupancy(reservations, worktree_context, caller_identity)
        .map_err(CheckDecisionError::from)?;
    Ok(())
}

/// A live holder in another worktree requires a merge observation.
fn merge_observation_requirement(
    reservations: &ReservationFacts,
    worktree_id: WorktreeId,
) -> MergeObservationRequirement {
    let foreign_live_holder = reservations.iter().any(|holder| {
        holder.actor().worktree != worktree_id
            && !matches!(
                holder.lifecycle(),
                crate::reservation::ReservationLifecycle::Released { .. }
            )
    });
    if foreign_live_holder {
        MergeObservationRequirement::Required
    } else {
        MergeObservationRequirement::NotNeeded
    }
}

/// Refuse a pre-edit check whose run is not the one occupying the issuing worktree.
///
/// The occupancy rule holds between two coordination runs that both presented an identity, so
/// only [`crate::ledger::EditAuthorization::Environment`] can reach it here --- which is what
/// [`PresentedCoordinationRun::from_edit_authorization`] answers, rather than a variant match
/// repeated at this site. A session mapping and a worktree marker each require an active
/// reservation of their own run in this worktree, which this same rule stops a second run from
/// ever acquiring, and an unidentified caller presented nothing.
///
/// Deciding this before overlap is what makes the refusal repairable. Left to the overlap pass,
/// a second run in an occupied worktree was refused with the generic overlap answer, whose
/// stated remedy is to record one answer for the named holder --- a
/// `claim --run <second> --override <holder>` that this same rule refuses before any conflict
/// is evaluated. The occupancy refusal names the repair that works instead.
fn validate_edit_worktree_occupancy(
    reservations: &ReservationFacts,
    worktree_context: &WorktreeContext,
    resolved_edit_authorization: ResolvedEditAuthorization,
) -> Result<(), CoordinationIdentityValidationError> {
    let Some(acting_run) = PresentedCoordinationRun::from_edit_authorization(
        resolved_edit_authorization.edit_authorization(),
    ) else {
        return Ok(());
    };
    coordination_identity::validate_worktree_occupancy(
        reservations,
        worktree_context,
        resolved_edit_authorization.worktree_id,
        acting_run,
    )
}

/// Refresh mutable checkout facts while retaining this check's immutable evidence.
fn check_repository_observation(repository: &RepositorySnapshot) -> RepositorySnapshot {
    repository.fresh_observation()
}

#[cfg(test)]
mod cost_tests {
    use std::error::Error;
    use std::fs;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::process::Stdio;

    use serde_json::Value;
    use tempfile::TempDir;

    use super::CheckAcquisitionDecision;
    use super::CheckInputs;
    use super::CheckRequest;
    use super::CheckReservationSelection;
    use super::HeldFilePolicy;
    use super::OrdinaryCheck;
    use super::check_repository_observation;
    use super::execute_after_read;
    use super::execute_at;
    use crate::cli::BINARY_NAME;
    use crate::cli::Cli;
    use crate::config::Enrollment;
    use crate::coordination_identity::RecoveryCommandLine;
    use crate::exit::BerthExit;
    use crate::fixtures;
    use crate::fixtures::berth_command;
    use crate::gate;
    use crate::gate::IssuingCheckout;
    use crate::gate::ReferenceTransactionPhase;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::FailedGitRead;
    use crate::git::MergePurpose;
    use crate::git::RepositorySnapshot;
    use crate::git::TestProcessGroup;
    use crate::hook::pre_tool_use;
    use crate::ids::CoordinationRunId;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger;
    use crate::ledger::AnswerSubject;
    use crate::ledger::ClaimSource;
    use crate::ledger::CoordinationRunMarkerRemoval;
    use crate::ledger::EditAuthorization;
    use crate::ledger::ExistingCoordinationRun;
    use crate::ledger::HARNESS_SESSION_ENVIRONMENT;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::JournalOperation;
    use crate::ledger::JournalRelease;
    use crate::ledger::Ledger;
    use crate::ledger::LedgerTransactionOutcome;
    use crate::ledger::ReservationScope;
    use crate::ledger::ScopeKind;
    use crate::ledger::TransactionValidation;
    use crate::ledger::WorktreeContext;
    use crate::ledger::publication::sync_tests;
    use crate::ledger::publication::sync_tests::SyncStep;
    use crate::output::OutputEnvelope;
    use crate::reconcile;
    use crate::reconcile::RecoveredBypassReporting;
    use crate::reservation::MergeExtent;
    use crate::reservation::ReleaseDisposition;
    use crate::reservation::ReservationRunStatus;
    use crate::scope::DeclaredReservationScopeSet;
    use crate::scope::PathCase;
    use crate::session;
    use crate::session::HarnessSessionId;
    use crate::test_work::WorkCounter;
    use crate::unread_holder;

    const TEST_COMPACTION_THRESHOLD_BYTES: u64 = 1;
    const HELD_PATH: &str = "held.rs";
    const UNRESERVED_PATH: &str = "new.rs";

    #[test]
    fn claim_and_check_require_a_birth_time() -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::claim_and_check_require_a_birth_time",
            || {
                let fixture = EditCheckFixture::new()?;
                let context = WorktreeContext::discover(&fixture.foreign)?;
                let path = context.administrative_directory().join("commondir");
                let previous = std::env::current_dir()?;
                std::env::set_current_dir(&fixture.foreign)?;
                ledger::NO_BIRTH_TIME.set(true);
                for verb in ["claim", "check"] {
                    let response = serde_json::to_value(Cli::test_command(verb)?)?;
                    assert_eq!(response["status"], "ledger_unreadable", "{response}");
                    assert!(response.to_string().contains(&path.display().to_string()));
                }
                std::env::set_current_dir(previous)?;
                Ok(())
            },
        )
    }

    #[test]
    fn held_publication_preserves_a_newer_run() -> Result<(), Box<dyn Error>> {
        held_publication_after(MarkerChange::DuringSync(CoordinationRunId::new()))?;
        held_publication_after(MarkerChange::DuringReplacement(CoordinationRunId::new()))?;
        held_publication_after(MarkerChange::SameRun)?;
        held_publication_after(MarkerChange::ChangedSource)?;
        held_publication_after(MarkerChange::Replacement(CoordinationRunId::new()))
    }

    #[test]
    fn held_publication_does_not_restore_a_released_run() -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::held_publication_does_not_restore_a_released_run",
            || {
                held_publication_after(MarkerChange::Release)?;
                held_publication_after(MarkerChange::SessionlessReleaseAfterRead)
            },
        )
    }

    #[test]
    fn board_removes_a_sessionless_restore_after_release() -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::board_removes_a_sessionless_restore_after_release",
            || held_publication_after(MarkerChange::RestoreAfterRelease),
        )
    }

    #[derive(Clone, Copy)]
    enum MarkerChange {
        SameRun,
        ChangedSource,
        DuringReplacement(CoordinationRunId),
        Replacement(CoordinationRunId),
        Release,
        SessionlessReleaseAfterRead,
        RestoreAfterRelease,
        DuringSync(CoordinationRunId),
    }

    fn release_held_run(
        ledger: &Ledger,
        context: &WorktreeContext,
        worktree: WorktreeId,
        run: CoordinationRunId,
        reservation_id: ReservationId,
        expected: CoordinationRunMarkerRemoval,
    ) -> Result<(), Box<dyn Error>> {
        let release = JournalRelease::new(ReleaseDisposition::Abandoned("finished".parse()?), None);
        let outcome = ledger.transact(worktree, run, |_| {
            TransactionValidation::<()>::Append(Box::new(JournalOperation::Release {
                reservation_id,
                release: release.clone(),
            }))
        })?;
        assert!(matches!(outcome, LedgerTransactionOutcome::Appended { .. }));
        let removed = context.remove_coordination_run_marker(worktree, run)?;
        assert_eq!(removed, expected);
        Ok(())
    }

    fn held_publication_after(change: MarkerChange) -> Result<(), Box<dyn Error>> {
        let directory = initialized_check_repository()?;
        let root = directory.path();
        let session = "held-publication".parse::<HarnessSessionId>()?;
        let mapped = CheckReservationSelection::SessionMappingOrNew;
        let first = session::with_test_harness_session(Some(session.clone()), || {
            check_with_selection(root, HELD_PATH, mapped)
        })?;
        assert_eq!(first.exit_code(), BerthExit::Clear, "{first:?}");
        let repository = RepositorySnapshot::discover(root)?;
        let context = repository.context();
        let ledger = Ledger::for_command_check(context);
        let events = ledger.journal_events_for_test()?;
        let (actor, reservation_id) = events
            .iter()
            .find_map(|event| match &event.operation {
                JournalOperation::Claim { reservation_id, .. } => {
                    Some((&event.actor, *reservation_id))
                },
                _ => None,
            })
            .ok_or("missing claim")?;
        let worktree = actor.worktree;
        let run = actor.run;
        let (session, selection) = match change {
            MarkerChange::RestoreAfterRelease => {
                assert_eq!(
                    context.remove_coordination_run_marker(worktree, run)?,
                    CoordinationRunMarkerRemoval::Removed
                );
                (None, CheckReservationSelection::Explicit(reservation_id))
            },
            MarkerChange::SessionlessReleaseAfterRead => {
                (None, CheckReservationSelection::Explicit(reservation_id))
            },
            MarkerChange::SameRun => {
                context.move_marker_to_git(worktree)?;
                (Some(session), mapped)
            },
            MarkerChange::DuringSync(_) => {
                assert_eq!(
                    context.remove_coordination_run_marker(worktree, run)?,
                    CoordinationRunMarkerRemoval::Removed
                );
                (Some(session), mapped)
            },
            MarkerChange::DuringReplacement(_) => {
                context.publish_coordination_run_marker(worktree, CoordinationRunId::new())?;
                (Some(session), mapped)
            },
            MarkerChange::ChangedSource | MarkerChange::Replacement(_) | MarkerChange::Release => {
                (Some(session), mapped)
            },
        };
        session::with_test_harness_session(session, || {
            exercise_held_publication(
                change,
                &repository,
                &ledger,
                selection,
                worktree,
                run,
                reservation_id,
            )
        })
    }

    fn exercise_held_publication(
        change: MarkerChange,
        repository: &RepositorySnapshot,
        ledger: &Ledger,
        selection: CheckReservationSelection,
        worktree: WorktreeId,
        run: CoordinationRunId,
        reservation_id: ReservationId,
    ) -> Result<(), Box<dyn Error>> {
        let context = repository.context();
        let root = context.repository_root();
        let mapped = CheckReservationSelection::SessionMappingOrNew;
        let release = || {
            release_held_run(
                ledger,
                context,
                worktree,
                run,
                reservation_id,
                CoordinationRunMarkerRemoval::Removed,
            )
        };
        let scopes =
            DeclaredReservationScopeSet::parse(vec![PathBuf::from(HELD_PATH)], ScopeKind::File)?;
        let recovery = RecoveryCommandLine::try_from(
            [BINARY_NAME, "check", HELD_PATH]
                .into_iter()
                .map(Into::into)
                .collect::<Vec<_>>(),
        )?;
        let mut inputs = CheckInputs::read(ledger, context, scopes)
            .map_err(|error| format!("{:?}", error.into_output(context)))?;
        if matches!(change, MarkerChange::RestoreAfterRelease) {
            assert_eq!(inputs.identity.marker, ledger::MarkerObservation::Absent);
            inputs.identity.caller = ledger::ResolvedEditAuthorization::for_edit_authorization(
                worktree,
                EditAuthorization::Environment {
                    coordination_run_id: run,
                    worktree_id:         worktree,
                },
            );
            release_held_run(
                ledger,
                context,
                worktree,
                run,
                reservation_id,
                CoordinationRunMarkerRemoval::AlreadyAbsent,
            )?;
        }
        if matches!(change, MarkerChange::SessionlessReleaseAfterRead) {
            assert!(matches!(
                inputs.identity.caller.edit_authorization(),
                EditAuthorization::Marker { .. }
            ));
            release()?;
        }
        let observed = inputs.identity.marker;
        let decision = inputs
            .decide(repository, selection, &recovery)
            .map_err(|error| format!("{:?}", error.into_output(context)))?;
        let CheckAcquisitionDecision::HeldBySelectedReservation(held) = decision.acquisition else {
            return Err("expected a held reservation".into());
        };
        match change {
            MarkerChange::SameRun => {
                let parallel = check_with_selection(root, HELD_PATH, mapped)?;
                assert_eq!(parallel.exit_code(), BerthExit::Clear, "{parallel:?}");
                let envelope = serde_json::to_value(parallel)?;
                let acquisition = &envelope["payload"]["data"]["acquisition"];
                assert_eq!(acquisition["marker_publication"]["status"], "published");
                assert_eq!(context.observe_marker(worktree), observed);
            },
            MarkerChange::ChangedSource => {
                context.move_marker_to_git(worktree)?;
                let current = context.observe_marker(worktree);
                assert_ne!(current, observed);
                assert!(current.names(run));
            },
            MarkerChange::Replacement(next) => {
                context.publish_coordination_run_marker(worktree, next)?;
            },
            MarkerChange::Release => release()?,
            MarkerChange::SessionlessReleaseAfterRead
            | MarkerChange::RestoreAfterRelease
            | MarkerChange::DuringSync(_)
            | MarkerChange::DuringReplacement(_) => {},
        }
        let (acquisition, _) = if let MarkerChange::DuringSync(next)
        | MarkerChange::DuringReplacement(next) = change
        {
            let marker = context.test_entry_marker(worktree)?;
            let result = sync_tests::replace_marker_during_sync(marker.clone(), next, || {
                held.publish(context)
            });
            for item in fs::read_dir(marker.parent().ok_or("missing entry")?)? {
                assert!(!item?.file_name().to_string_lossy().ends_with(".tmp"));
            }
            result
        } else {
            held.publish(context)
        };
        let answer = serde_json::to_value(acquisition)?;
        assert_held_marker(change, context, worktree, run, &answer)
    }

    fn assert_held_marker(
        change: MarkerChange,
        context: &WorktreeContext,
        worktree: WorktreeId,
        run: CoordinationRunId,
        answer: &Value,
    ) -> Result<(), Box<dyn Error>> {
        assert_eq!(answer["kind"], "already_held");
        assert_eq!(answer["coordination_run_id"], run.to_string());
        let marker = context.existing_coordination_run(worktree)?;
        if matches!(change, MarkerChange::RestoreAfterRelease) {
            assert_eq!(answer["marker_publication"]["status"], "published");
            assert!(matches!(marker, ExistingCoordinationRun::Present(id) if id == run));
            board_settlements(context.repository_root())?;
            assert!(matches!(
                context.existing_coordination_run(worktree)?,
                ExistingCoordinationRun::Absent
            ));
            return Ok(());
        }
        if matches!(change, MarkerChange::SameRun | MarkerChange::ChangedSource) {
            assert_eq!(answer["marker_publication"]["status"], "published");
            return Ok(());
        }
        assert!(match (change, marker) {
            (
                MarkerChange::Replacement(next)
                | MarkerChange::DuringSync(next)
                | MarkerChange::DuringReplacement(next),
                ExistingCoordinationRun::Present(id),
            ) => id == next,
            (
                MarkerChange::Release | MarkerChange::SessionlessReleaseAfterRead,
                ExistingCoordinationRun::Absent,
            ) => true,
            _ => false,
        });
        assert_eq!(answer["marker_publication"]["status"], "unavailable");
        Ok(())
    }

    #[test]
    fn held_check_reports_marker_publication_after_both_syncs() -> Result<(), Box<dyn Error>> {
        assert_held_check_publication("marker_publication")
    }

    #[test]
    fn held_check_reports_mapping_publication_after_both_syncs() -> Result<(), Box<dyn Error>> {
        assert_held_check_publication("session_mapping_publication")
    }

    fn assert_held_check_publication(field: &str) -> Result<(), Box<dyn Error>> {
        let directory = initialized_check_repository()?;
        let root = directory.path();
        let repository = RepositorySnapshot::discover(root)?;
        session::with_test_harness_session(Some("publication-test".parse()?), || {
            let check = || {
                check_with_selection(
                    root,
                    HELD_PATH,
                    CheckReservationSelection::SessionMappingOrNew,
                )
            };
            let first = check()?;
            assert_eq!(first.exit_code(), BerthExit::Clear, "{first:?}");
            let context = repository.context();
            let worktree = ledger::read_worktree_identity(context)?;
            let ExistingCoordinationRun::Present(run) =
                context.existing_coordination_run(worktree)?
            else {
                return Err("missing first run".into());
            };
            let publication_directory = if field == "marker_publication" {
                context
                    .test_entry_marker(worktree)?
                    .parent()
                    .ok_or("missing entry")?
                    .to_owned()
            } else {
                context.ledger_directory()
            };
            let counter = WorkCounter::start();
            if field == "marker_publication" {
                let (result, steps) = sync_tests::record(&publication_directory, None, check);
                let envelope = serde_json::to_value(result?)?;
                let publication = &envelope["payload"]["data"]["acquisition"][field];
                assert_eq!(publication["status"], "published");
                assert_eq!(steps, [] as [SyncStep; 0]);
            }
            for (fail_at, status, expected_steps) in [
                (Some(SyncStep::File), "unavailable", &[SyncStep::File][..]),
                (
                    Some(SyncStep::Directory),
                    "unavailable",
                    &[SyncStep::File, SyncStep::Directory],
                ),
                (None, "published", &[SyncStep::File, SyncStep::Directory]),
            ] {
                if field == "marker_publication" {
                    context.remove_coordination_run_marker(worktree, run)?;
                }
                let (result, steps) = sync_tests::record(&publication_directory, fail_at, check);
                let result = result?;
                assert_eq!(result.exit_code(), BerthExit::Clear, "{result:?}");
                let envelope = serde_json::to_value(result)?;
                let acquisition = &envelope["payload"]["data"]["acquisition"];
                assert_eq!(acquisition["kind"], "already_held", "{envelope}");
                let publication = &acquisition[field];
                assert_eq!(publication["status"], status, "{envelope}");
                if let Some(step) = fail_at {
                    let diagnostic = format!("injected {step:?} sync failure");
                    assert!(
                        publication["diagnostic"]
                            .as_str()
                            .is_some_and(|value| value.contains(&diagnostic)),
                        "{publication}"
                    );
                }
                assert_eq!(steps, expected_steps);
            }
            assert_eq!(counter.finish().mutation_lock_attempts, 0);
            Ok(())
        })
    }

    #[test]
    fn checkpoint_gap_hold_reports_whether_a_mapping_is_required() -> Result<(), Box<dyn Error>> {
        let directory = initialized_check_repository()?;
        let root = directory.path();
        let trunk_snapshot = RepositorySnapshot::discover(root)?
            .head_object_id()?
            .clone();
        run_git(root, &["switch", "--quiet", "-c", "phase"])?;
        let harness_session_id: HarnessSessionId = "plan-owner".parse()?;
        let claimed = session::with_test_harness_session(Some(harness_session_id.clone()), || {
            edit_check(root, HELD_PATH)
        })?;
        assert_eq!(claimed.exit_code(), BerthExit::Clear, "{claimed:?}");
        let ledger = Ledger::open(root)?;
        let events = ledger.journal_events_for_test()?;
        let (actor, reservation_id) = events
            .iter()
            .find_map(|event| match &event.operation {
                JournalOperation::Claim {
                    reservation_id,
                    source: ClaimSource::FirstTouch,
                    ..
                } => Some((&event.actor, *reservation_id)),
                _ => None,
            })
            .ok_or("expected the first-touch reservation")?;
        fs::write(root.join(HELD_PATH), "checkpointed work\n")?;
        run_git(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "-am",
                "checkpoint work",
            ],
        )?;
        let protected_tip = RepositorySnapshot::discover(root)?
            .head_object_id()?
            .clone();
        let checkpoint = ledger.transact(actor.worktree, actor.run, |_| {
            TransactionValidation::<()>::Append(Box::new(JournalOperation::Checkpoint {
                reservation_id,
                protected_tip: protected_tip.clone().into(),
                trunk_snapshot: trunk_snapshot.clone(),
                accepted_files: Vec::new(),
            }))
        })?;
        assert!(matches!(
            checkpoint,
            LedgerTransactionOutcome::Appended { .. }
        ));

        let repository = RepositorySnapshot::discover(root)?;
        let removed = repository
            .context()
            .remove_coordination_run_marker(actor.worktree, actor.run)?;
        assert_eq!(removed, CoordinationRunMarkerRemoval::Removed);
        for (path, harness_session_id, expected) in [
            (UNRESERVED_PATH, Some(harness_session_id), "left_unmapped"),
            ("another.rs", None, "published"),
        ] {
            session::with_test_harness_session(harness_session_id, || {
                let result = edit_check(root, path)?;
                assert_eq!(result.exit_code(), BerthExit::Clear, "{result:?}");
                let envelope = serde_json::to_value(result)?;
                let acquisition = &envelope["payload"]["data"]["acquisition"];
                assert_eq!(acquisition["kind"], "appended", "{envelope}");
                assert!(matches!(
                    session::resolve(&repository.context().ledger_directory()),
                    session::SessionIdentityLookup::Unavailable
                ));
                let events = ledger.journal_events_for_test()?;
                assert!(
                    events.last().is_some_and(|event| {
                        matches!(&event.operation, JournalOperation::Claim {
                        source: ledger::ClaimSource::PlanShrink, scopes, ..
                    } if scopes.covers_path(path.as_bytes()))
                    }),
                    "{envelope}"
                );
                assert_eq!(
                    acquisition["session_mapping_publication"]["status"], expected,
                    "{envelope}"
                );
                Ok::<_, Box<dyn Error>>(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn edit_hook_first_touch_decodes_checkpoint_once() -> Result<(), Box<dyn Error>> {
        const CHILD_MODE: &str = "CARGO_BERTH_TEST_COUNT_PRE_TOOL_USE_DECODES";
        const TEST: &str = "verb::check::cost_tests::edit_hook_first_touch_decodes_checkpoint_once";
        if std::env::var_os(CHILD_MODE).is_some() {
            let (exit_code, decodes) =
                Ledger::with_compaction_threshold_for_test(TEST_COMPACTION_THRESHOLD_BYTES, || {
                    ledger::count_checkpoint_decodes(pre_tool_use::execute)
                });
            assert_eq!(exit_code, ExitCode::SUCCESS);
            assert_eq!(decodes, 1);
            return Ok(());
        }

        let fixture = EditCheckFixture::new()?;
        let ledger = Ledger::open(fixture.root())?;
        let events = ledger.journal_events_for_test()?;
        let (actor, reservation_id, scopes) = events
            .iter()
            .find_map(|event| match &event.operation {
                JournalOperation::Claim {
                    reservation_id,
                    scopes,
                    ..
                } => Some((&event.actor, *reservation_id, scopes)),
                _ => None,
            })
            .ok_or("expected the foreign claim")?;
        let observation = JournalOperation::MergeExtentObserved {
            reservation_id,
            extent: MergeExtent::NotDerived {
                protection: scopes.clone(),
            },
            run_status: ReservationRunStatus::default(),
        };
        ledger.append_legacy_journal_operation(actor.clone(), observation.clone())?;
        ledger.append_legacy_journal_operation(actor.clone(), observation)?;
        Ledger::repair_projection(fixture.root())?;
        ledger.write_replay_checkpoint_for_test()?;
        let before_hook = ledger.journal_events_for_test()?;
        let journal = fixture.root().join(".git/cargo-berth/journal.ndjson");
        let original_bytes = fs::read(&journal)?;
        let original_inode = fs::metadata(&journal)?.ino();
        let payload = serde_json::to_vec(&serde_json::json!({
            "tool_name": "Write",
            "cwd": fixture.root(),
            "tool_input": {"file_path": fixture.root().join(UNRESERVED_PATH)},
        }))?;
        let mut command = berth_command(std::env::current_exe()?);
        let child = TestProcessGroup::spawn(
            command
                .args(["--exact", TEST, "--nocapture"])
                .env(CHILD_MODE, "1")
                .env_remove("CARGO_BERTH_BYPASS")
                .env_remove("CARGO_BERTH_RUN")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )?;
        let output = child.output_with_input(&payload)?;
        assert!(output.status.success(), "{output:?}");

        assert!(
            fs::read(&journal)?.starts_with(&original_bytes),
            "the edit hook must preserve the journal byte prefix"
        );
        assert_eq!(
            fs::metadata(&journal)?.ino(),
            original_inode,
            "the edit hook must keep the journal inode"
        );
        let events = ledger.journal_events_for_test()?;
        assert!(
            events.starts_with(&before_hook),
            "the edit hook must preserve due history"
        );
        let appended = &events[before_hook.len()..];
        assert!(appended.iter().any(|event| {
            matches!(
                &event.operation,
                JournalOperation::HolderMergeExtentObserved { .. }
            )
        }));
        assert!(appended.iter().any(|event| {
            matches!(
                &event.operation,
                JournalOperation::Claim { scopes, .. } if scopes.covers_path(UNRESERVED_PATH.as_bytes())
            )
        }));
        assert!(
            ledger::superseded_bytes(&ledger)? >= TEST_COMPACTION_THRESHOLD_BYTES,
            "compaction must still be due after the edit hook"
        );
        assert_ordinary_renewal_compacts_journal(
            fixture.root(),
            &ledger,
            reservation_id,
            events.len(),
        )
    }

    fn assert_ordinary_renewal_compacts_journal(
        root: &Path,
        ledger: &Ledger,
        reservation_id: ReservationId,
        records_before_renewal: usize,
    ) -> Result<(), Box<dyn Error>> {
        let outcome =
            Ledger::with_compaction_threshold_for_test(TEST_COMPACTION_THRESHOLD_BYTES, || {
                Ledger::open(root)?.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                    TransactionValidation::<()>::Append(Box::new(JournalOperation::Renew {
                        reservation_id,
                    }))
                })
            })?;
        assert!(matches!(outcome, LedgerTransactionOutcome::Appended { .. }));
        let compacted = ledger.journal_events_for_test()?;
        assert!(
            compacted.len() < records_before_renewal + 1,
            "the ordinary mutation must compact"
        );
        assert!(compacted.last().is_some_and(|event| {
            matches!(event.operation, JournalOperation::Renew { reservation_id: renewed } if renewed == reservation_id)
        }));
        assert_eq!(
            ledger::superseded_bytes(ledger)?,
            0,
            "the ordinary mutation must remove all superseded bytes"
        );
        ledger.read_validated_journal()?;
        Ok(())
    }

    #[test]
    fn edit_hook_keeps_first_touch_held_and_refused_answers() -> Result<(), Box<dyn Error>> {
        const CHILD_MODE: &str = "CARGO_BERTH_TEST_CHECK_EDIT_HOOK_ANSWERS";
        const TEST: &str =
            "verb::check::cost_tests::edit_hook_keeps_first_touch_held_and_refused_answers";
        if std::env::var_os(CHILD_MODE).is_none() {
            // `edit_check` calls `execute_at` directly. The fixture needs a process without
            // a harness session or run identity from the test launcher.
            let output = berth_command(std::env::current_exe()?)
                .args(["--exact", TEST, "--nocapture"])
                .env(CHILD_MODE, "1")
                .env_remove(HARNESS_SESSION_ENVIRONMENT)
                .env_remove("CARGO_BERTH_RUN")
                .bounded_output()?;
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let fixture = EditCheckFixture::new()?;
        let ledger = Ledger::open(fixture.root())?;
        ledger.write_replay_checkpoint_for_test()?;

        let first = serde_json::to_value(edit_check(fixture.root(), UNRESERVED_PATH)?)?;
        assert_eq!(first["status"], "clear", "{first}");
        assert_eq!(
            first["message"],
            "No foreign reservation overlaps the requested paths; a first-touch reservation was acquired."
        );
        let before_held = ledger.journal_events_for_test()?.len();
        let held = serde_json::to_value(edit_check(fixture.root(), UNRESERVED_PATH)?)?;
        assert_eq!(held["status"], "clear", "{held}");
        assert_eq!(held["reservations"], first["reservations"]);
        assert_eq!(
            held["message"],
            "No foreign reservation overlaps the requested paths; the acting run already holds them."
        );
        let events = ledger.journal_events_for_test()?;
        let appended = &events[before_held..];
        assert!(
            appended.iter().all(|event| {
                !matches!(
                    event.operation,
                    JournalOperation::Claim { .. } | JournalOperation::Widen { .. }
                )
            }),
            "an already-held edit acquired scope again: {appended:?}"
        );

        let (refusal, decodes) =
            ledger::count_checkpoint_decodes(|| edit_check(fixture.root(), HELD_PATH));
        let refusal = serde_json::to_value(refusal?)?;
        assert_eq!(refusal["status"], "blocked_by_overlap", "{refusal}");
        assert_eq!(refusal["blocked_by"], fixture.holder);
        assert_eq!(decodes, 1);
        let events = ledger.journal_events_for_test()?;
        assert!(events.last().is_some_and(|event| {
            matches!(event.operation, JournalOperation::OverlapRefused { .. })
        }));
        Ok(())
    }

    #[test]
    fn prepared_gate_reads_each_registration_once_and_keeps_both_dirty_paths()
    -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::prepared_gate_reads_each_registration_once_and_keeps_both_dirty_paths",
            || {
                let fixture = EditCheckFixture::new()?;
                let root = fixture.root();
                let answer = edit_check(root, UNRESERVED_PATH)?;
                assert_eq!(answer.exit_code(), BerthExit::Clear);
                fixture.commit_holder()?;
                fs::write(fixture.foreign.join(HELD_PATH), "inside the update\n")?;
                fs::write(root.join(UNRESERVED_PATH), "outside the update\n")?;
                let previous = RepositorySnapshot::discover(root)?
                    .head_object_id()?
                    .clone();
                let proposed = RepositorySnapshot::discover(&fixture.foreign)?
                    .head_object_id()?
                    .clone();
                let transaction = gate::parse_reference_transaction(
                    ReferenceTransactionPhase::Prepared,
                    &format!("{previous} {proposed} refs/heads/main\n"),
                )?;
                let before = WorktreeContext::registered_path_reads();
                let results = gate::evaluate_reference_transaction(
                    root,
                    IssuingCheckout::Reported(root),
                    &transaction,
                    &"refs/heads/main".parse()?,
                )?;
                let reads = WorktreeContext::registered_path_reads() - before;
                assert_eq!(results.len(), 1);
                assert!(matches!(
                    results[0].decision,
                    gate::GateDecision::Clear { .. }
                ));
                let holders = Ledger::open(root)?.read_validated_live_reservations()??;
                assert_eq!(holders.len(), 2);
                let foreign = fixture.holder_reservation_id()?;
                for holder in &holders {
                    let key = holder
                        .merge_extent()
                        .last_observed_key()
                        .ok_or("missing merge evidence")?;
                    if holder.id() == foreign {
                        assert_eq!(key.working_tree.tracked_paths, [HELD_PATH.parse()?]);
                    } else {
                        assert_eq!(key.working_tree.untracked_paths, [UNRESERVED_PATH.parse()?]);
                    }
                }
                assert_eq!(reads, holders.len());
                Ok(())
            },
        )
    }

    #[test]
    fn accept_held_reads_a_foreign_holder_added_after_the_first_read() -> Result<(), Box<dyn Error>>
    {
        check_changed_journal(SelectionEligibility::Eligible)
    }

    #[test]
    fn accept_held_reads_again_after_an_ineligible_selection() -> Result<(), Box<dyn Error>> {
        check_changed_journal(SelectionEligibility::Ineligible)
    }

    #[derive(Clone, Copy)]
    enum SelectionEligibility {
        Eligible,
        Ineligible,
    }

    fn check_changed_journal(eligibility: SelectionEligibility) -> Result<(), Box<dyn Error>> {
        let fixture = EditCheckFixture::new()?;
        let root = fixture.root();
        session::with_test_harness_session(Some("journal-change".parse()?), || {
            let selection = CheckReservationSelection::SessionMappingOrNew;
            if matches!(eligibility, SelectionEligibility::Eligible) {
                let first = check_with_selection(root, UNRESERVED_PATH, selection)?;
                assert_eq!(first.exit_code(), BerthExit::Clear, "{first:?}");
            }
            let repository = RepositorySnapshot::discover(root)?;
            let context = repository.context();
            let ledger = Ledger::for_command_check(context);
            let request = CheckRequest {
                held_file_policy:      HeldFilePolicy::AcceptDeclared,
                declared_scopes:       DeclaredReservationScopeSet::parse(
                    vec![PathBuf::from(UNRESERVED_PATH)],
                    ScopeKind::File,
                )?,
                reservation_selection: selection,
            };
            let recovery = RecoveryCommandLine::try_from(
                [BINARY_NAME, "check", "--accept-held", UNRESERVED_PATH]
                    .into_iter()
                    .map(Into::into)
                    .collect::<Vec<_>>(),
            )?;
            let inputs = CheckInputs::read(&ledger, context, request.declared_scopes.clone());
            assert!(inputs.as_ref().is_ok_and(|read| {
                read.accept_declared(&ledger, context, selection, &recovery)
                    .is_ok()
                    == matches!(eligibility, SelectionEligibility::Eligible)
            }));
            fs::write(fixture.foreign.join(UNRESERVED_PATH), "foreign edit\n")?;
            let _ = board_settlements(root)?;
            assert!(inputs.as_ref().is_ok_and(|read| matches!(
                read.accept_declared(&ledger, context, selection, &recovery),
                Err(OrdinaryCheck::JournalChanged)
            )));
            let answer = execute_after_read(&repository, &ledger, request, &recovery, inputs);
            let answer = serde_json::to_value(answer)?;
            assert_eq!(answer["status"], "blocked_by_overlap", "{answer}");
            assert_eq!(answer["blocked_by"], fixture.holder);
            Ok(())
        })
    }

    #[test]
    fn edit_hook_observes_a_foreign_change_outside_the_foreign_claim() -> Result<(), Box<dyn Error>>
    {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_observes_a_foreign_change_outside_the_foreign_claim",
            || {
                let fixture = EditCheckFixture::new()?;
                assert_eq!(
                    board_settlements(fixture.root())?,
                    Vec::<ReservationId>::new()
                );
                fs::write(fixture.foreign.join(UNRESERVED_PATH), "foreign edit\n")?;

                let refusal = serde_json::to_value(edit_check(fixture.root(), UNRESERVED_PATH)?)?;
                assert_eq!(refusal["status"], "blocked_by_overlap", "{refusal}");
                assert_eq!(refusal["blocked_by"], fixture.holder);
                Ok(())
            },
        )
    }

    #[test]
    fn edit_hook_observes_an_ascii_case_variant_in_a_foreign_checkout() -> Result<(), Box<dyn Error>>
    {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_observes_an_ascii_case_variant_in_a_foreign_checkout",
            || {
                let fixture = EditCheckFixture::new()?;
                run_git(fixture.root(), &["config", "core.ignorecase", "true"])?;
                assert_eq!(
                    board_settlements(fixture.root())?,
                    Vec::<ReservationId>::new()
                );
                fs::write(fixture.foreign.join("NEW.rs"), "foreign edit\n")?;

                let path = UNRESERVED_PATH.parse()?;
                assert!(matches!(
                    RepositorySnapshot::edited_path_status_at(
                        &fixture.foreign,
                        &path,
                        crate::scope::PathCase::Insensitive,
                    )?,
                    crate::git::EditedPathStatus::Changed
                ));
                let refusal = serde_json::to_value(edit_check(fixture.root(), UNRESERVED_PATH)?)?;
                assert_eq!(refusal["status"], "blocked_by_overlap", "{refusal}");
                assert_eq!(refusal["blocked_by"], fixture.holder);
                Ok(())
            },
        )
    }

    #[test]
    fn edit_hook_refuses_a_reserved_file_of_a_holder_that_it_cannot_read()
    -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_refuses_a_reserved_file_of_a_holder_that_it_cannot_read",
            || {
                let faults: [HolderFault; 2] = [
                    |fixture| Ok(fixture.damage_holder_index()?),
                    |fixture| run_git(fixture.root(), &["update-ref", "-d", "refs/heads/holder"]),
                ];
                for fault in faults {
                    let fixture = EditCheckFixture::new()?;
                    fixture.record_a_clean_holder()?;
                    fault(&fixture)?;

                    let refusal = serde_json::to_value(edit_check(fixture.root(), HELD_PATH)?)?;
                    assert_eq!(refusal["status"], "holder_unread", "{refusal}");
                    assert_eq!(refusal["exit_code"], 6);
                    assert_eq!(refusal["blocked_by"], fixture.holder);
                    let events = Ledger::open(fixture.root())?.journal_events_for_test()?;
                    let claims = events
                        .iter()
                        .filter(|event| matches!(event.operation, JournalOperation::Claim { .. }))
                        .count();
                    assert_eq!(claims, 1, "a refused edit records no claim");
                }
                Ok(())
            },
        )
    }

    #[test]
    fn edit_hook_states_a_holder_that_it_cannot_read_one_time() -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_states_a_holder_that_it_cannot_read_one_time",
            || {
                let fixture = EditCheckFixture::new()?;
                fixture.record_a_clean_holder()?;
                fixture.damage_holder_index()?;

                fixture.assert_unread_holder_alert(UNRESERVED_PATH)?;
                assert_eq!(
                    fixture.unread_holder_alerts("second.rs")?,
                    Vec::<Value>::new()
                );
                Ok(())
            },
        )
    }

    /// An edit that is not permitted must not use the one alert of the day.
    #[test]
    fn edit_hook_states_an_unread_holder_after_a_failed_acquisition() -> Result<(), Box<dyn Error>>
    {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_states_an_unread_holder_after_a_failed_acquisition",
            || {
                let fixture = EditCheckFixture::new()?;
                fixture.record_a_clean_holder()?;
                fixture.damage_holder_index()?;
                fixture.set_reservation_limit_to_one()?;
                let failed = edit_check(fixture.root(), UNRESERVED_PATH)?;
                assert_ne!(failed.exit_code(), BerthExit::Clear, "{failed:?}");

                fs::write(
                    fixture
                        .root()
                        .join(crate::config::BerthConfig::relative_path()),
                    "trunk = \"main\"\n",
                )?;
                fixture.assert_unread_holder_alert(UNRESERVED_PATH)
            },
        )
    }

    /// The last extent still protects its files, but it says nothing about the other files.
    #[test]
    fn edit_hook_keeps_the_last_protection_of_a_holder_that_it_cannot_read()
    -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_keeps_the_last_protection_of_a_holder_that_it_cannot_read",
            || {
                let fixture = EditCheckFixture::new()?;
                board_settlements(fixture.root())?;
                fixture.damage_holder_index()?;

                let refusal = serde_json::to_value(edit_check(fixture.root(), HELD_PATH)?)?;
                assert_eq!(refusal["status"], "blocked_by_overlap", "{refusal}");
                fixture.assert_unread_holder_alert(UNRESERVED_PATH)
            },
        )
    }

    #[test]
    fn edit_hook_passes_a_reserved_file_of_an_absent_clean_holder() -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_passes_a_reserved_file_of_an_absent_clean_holder",
            || {
                let fixture = EditCheckFixture::new()?;
                fixture.record_a_clean_holder()?;
                fs::remove_dir_all(&fixture.foreign)?;

                assert_eq!(
                    fixture.unread_holder_alerts(HELD_PATH)?,
                    Vec::<Value>::new()
                );
                Ok(())
            },
        )
    }

    /// A commit of the holder during the pass stops only an edit of a file that has its work.
    #[test]
    fn a_second_read_judges_only_the_requested_files_of_a_moved_holder()
    -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::a_second_read_judges_only_the_requested_files_of_a_moved_holder",
            || {
                let fixture = EditCheckFixture::new()?;
                fixture.record_a_clean_holder()?;
                fs::write(fixture.root().join(HELD_PATH), "work of the target\n")?;
                commit_tracked_files(fixture.root(), "change the held file in the target")?;
                let repository = RepositorySnapshot::discover(fixture.root())?;
                let ledger = Ledger::for_edit_check(repository.context());
                let Enrollment::Enrolled(mut report) =
                    crate::reconcile::reconcile_for_check(&repository, &ledger)?
                else {
                    return Err("expected an enrolled repository".into());
                };
                assert!(report.unread_holders.is_empty());
                let holder = fixture.holder_reservation_id()?;
                let worktree = report
                    .journal_snapshot
                    .reservations()
                    .reservation(holder)?
                    .actor()
                    .worktree;
                let target = report.repository_snapshot.recorded_target(holder).clone();
                report.unread_holders.insert(
                    (worktree, target),
                    FailedGitRead::Diagnostic("the HEAD changed".to_owned()),
                );
                let reservations = report.journal_snapshot.reservations().checkpoint();
                let refusal = |file: &str| -> Result<Option<String>, Box<dyn Error>> {
                    let requested = DeclaredReservationScopeSet::parse(
                        vec![PathBuf::from(file)],
                        ScopeKind::File,
                    )?
                    .into_minimal_antichain(PathCase::Sensitive);
                    let judged =
                        unread_holder::judge(&report, &repository, reservations, &requested);
                    Ok(match judged {
                        Ok(judged) => {
                            assert!(judged.alerts.is_empty(), "the second read must succeed");
                            None
                        },
                        Err(refusal) => Some(refusal.message),
                    })
                };

                assert_eq!(
                    refusal(HELD_PATH)?,
                    None,
                    "only the target changed the held file"
                );
                fs::write(fixture.foreign.join(HELD_PATH), "work of the holder\n")?;
                assert!(refusal(HELD_PATH)?.is_some_and(|text| text.contains("has work in")));
                fixture.commit_holder()?;
                assert!(refusal(HELD_PATH)?.is_some_and(|text| text.contains("has work in")));
                assert_eq!(refusal(UNRESERVED_PATH)?, None);
                run_git(
                    &fixture.foreign,
                    &["checkout", "--quiet", "--detach", "main"],
                )?;
                assert!(
                    refusal(HELD_PATH)?.is_some_and(|text| text.contains("has work in")),
                    "the claim branch still has the work"
                );
                Ok(())
            },
        )
    }

    /// Work of a holder that comes after its status read must not pass the short check.
    #[test]
    fn a_holder_that_moves_its_head_gives_the_short_check_no_proof() -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::a_holder_that_moves_its_head_gives_the_short_check_no_proof",
            || {
                let fixture = EditCheckFixture::new()?;
                fixture.record_a_clean_holder()?;

                assert!(fixture.short_check_proves(UNRESERVED_PATH, || Ok(()))?);
                assert!(
                    !fixture.short_check_proves(UNRESERVED_PATH, || {
                        fs::write(fixture.foreign.join(UNRESERVED_PATH), "holder work\n")?;
                        run_git(&fixture.foreign, &["add", UNRESERVED_PATH])?;
                        fixture.commit_holder()
                    })?,
                    "the holder committed the edited file"
                );
                assert!(fixture.short_check_proves("second.rs", || Ok(()))?);
                assert!(
                    !fixture.short_check_proves("second.rs", || {
                        run_git(&fixture.foreign, &["reset", "--quiet", "--hard", "HEAD~1"])
                    })?,
                    "the holder moved back to its first commit"
                );
                Ok(())
            },
        )
    }

    #[test]
    fn edit_hook_fully_observes_non_ascii_edits_in_a_case_insensitive_checkout()
    -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_fully_observes_non_ascii_edits_in_a_case_insensitive_checkout",
            || {
                let fixture = EditCheckFixture::new()?;
                run_git(fixture.root(), &["config", "core.ignorecase", "true"])?;
                fixture.integrate_holder()?;

                let answer = edit_check(fixture.root(), "é.rs")?;
                assert_eq!(answer.exit_code(), BerthExit::Clear, "{answer:?}");
                let holder = fixture.holder_reservation_id()?;
                let events = Ledger::open(fixture.root())?.journal_events_for_test()?;
                assert!(events.iter().any(|event| {
                    matches!(event.operation, JournalOperation::Release { reservation_id, .. } if reservation_id == holder)
                }));
                Ok(())
            },
        )
    }

    #[test]
    fn edit_hook_keeps_an_integrated_holder_with_an_untracked_path() -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_keeps_an_integrated_holder_with_an_untracked_path",
            || {
                let fixture = EditCheckFixture::new()?;
                fixture.integrate_holder()?;
                fs::write(fixture.foreign.join("untracked.rs"), "uncommitted work\n")?;

                let answer = edit_check(fixture.root(), UNRESERVED_PATH)?;
                assert_eq!(answer.exit_code(), BerthExit::Clear, "{answer:?}");
                fixture.assert_holder_not_released()?;
                Ok(())
            },
        )
    }

    #[test]
    fn edit_hook_leaves_clean_holder_settlement_to_the_board() -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_leaves_clean_holder_settlement_to_the_board",
            || {
                let fixture = EditCheckFixture::new()?;
                fixture.integrate_holder()?;

                Ledger::open(fixture.root())?.write_replay_checkpoint_for_test()?;
                let (answer, parts) = ledger::count_checkpoint_part_decodes(|| {
                    edit_check(fixture.root(), UNRESERVED_PATH)
                });
                let answer = answer?;
                assert_eq!(
                    parts, 3,
                    "read the core, reservations, and ordering records"
                );

                assert_eq!(answer.exit_code(), BerthExit::Clear, "{answer:?}");
                fixture.assert_holder_not_released()?;

                assert_eq!(
                    board_settlements(fixture.root())?,
                    [fixture.holder_reservation_id()?]
                );
                assert_eq!(
                    board_settlements(fixture.root())?,
                    Vec::<ReservationId>::new()
                );
                Ok(())
            },
        )
    }

    #[test]
    fn edit_hook_reconciles_an_integrated_holder_at_capacity() -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_reconciles_an_integrated_holder_at_capacity",
            || {
                let fixture = EditCheckFixture::new()?;
                fixture.integrate_holder()?;
                fixture.set_reservation_limit_to_one()?;

                let answer = edit_check(fixture.root(), UNRESERVED_PATH)?;
                assert_eq!(answer.exit_code(), BerthExit::Clear, "{answer:?}");
                assert_eq!(
                    board_settlements(fixture.root())?,
                    Vec::<ReservationId>::new()
                );
                let holder = fixture.holder_reservation_id()?;
                let journal = Ledger::open(fixture.root())?.journal_events_for_test()?;
                assert!(journal.iter().any(|event| {
                    matches!(event.operation, JournalOperation::Release { reservation_id, .. } if reservation_id == holder)
                }));
                Ok(())
            },
        )
    }

    /// The claim branch of a checkpointed holder that moved to a different commit.
    #[derive(Clone, Copy)]
    enum LeftClaimBranch {
        /// The branch keeps the paths of its work protected.
        Kept,
        /// No branch has the work, so no path is protected.
        Deleted,
    }

    #[test]
    fn edit_hook_counts_a_checkpointed_holder_with_new_work_at_capacity()
    -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_counts_a_checkpointed_holder_with_new_work_at_capacity",
            || assert_new_work_counts_at_capacity(LeftClaimBranch::Deleted),
        )
    }

    #[test]
    fn edit_hook_counts_a_checkpointed_holder_with_a_claim_branch_at_capacity()
    -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_counts_a_checkpointed_holder_with_a_claim_branch_at_capacity",
            || assert_new_work_counts_at_capacity(LeftClaimBranch::Kept),
        )
    }

    fn assert_new_work_counts_at_capacity(
        left_claim_branch: LeftClaimBranch,
    ) -> Result<(), Box<dyn Error>> {
        let fixture = EditCheckFixture::new()?;
        fixture.set_reservation_limit_to_one()?;
        fixture.checkpoint_holder()?;
        run_git(&fixture.foreign, &["switch", "--quiet", "--detach", "main"])?;
        match left_claim_branch {
            LeftClaimBranch::Kept => {},
            LeftClaimBranch::Deleted => {
                run_git(fixture.root(), &["branch", "--quiet", "-D", "holder"])?;
            },
        }
        assert_eq!(
            board_settlements(fixture.root())?,
            Vec::<ReservationId>::new()
        );
        let ledger = Ledger::open(fixture.root())?;
        let holder = fixture.holder_reservation_id()?;
        let reservations = ledger.read_validated_live_reservations()??;
        let reservation = reservations
            .iter()
            .find(|reservation| reservation.id() == holder)
            .ok_or("expected the checkpointed holder")?;
        assert_eq!(reservation.run_status(), ReservationRunStatus::Ended);
        match left_claim_branch {
            LeftClaimBranch::Kept => assert!(matches!(
                reservation.merge_extent(),
                MergeExtent::Protected { .. }
            )),
            LeftClaimBranch::Deleted => assert!(matches!(
                reservation.merge_extent(),
                MergeExtent::Empty { .. }
            )),
        }
        fs::write(fixture.foreign.join("z.rs"), "uncommitted work\n")?;

        let edit = serde_json::to_value(edit_check(fixture.root(), UNRESERVED_PATH)?)?;
        let full = serde_json::to_value(check_with_selection(
            fixture.root(),
            UNRESERVED_PATH,
            CheckReservationSelection::SessionMappingOrSingleActive,
        )?)?;
        let expected = serde_json::to_value(OutputEnvelope::check_reservation_limit_reached(
            1,
            ledger.journal_path(),
        ))?;
        assert_eq!(edit["status"], expected["status"], "{edit}");
        assert_eq!(
            edit["payload"]["data"], expected["payload"]["data"],
            "{edit}"
        );
        assert_eq!(edit["status"], full["status"], "{full}");
        assert_eq!(edit["payload"]["data"], full["payload"]["data"], "{full}");
        fixture.assert_holder_not_released()
    }

    #[test]
    fn edit_hook_rechecks_exact_overlap_revision_when_other_paths_change()
    -> Result<(), Box<dyn Error>> {
        run_edit_observation_test(
            "verb::check::cost_tests::edit_hook_rechecks_exact_overlap_revision_when_other_paths_change",
            || {
                let fixture = EditCheckFixture::new()?;
                let ledger = Ledger::open(fixture.root())?;
                assert_eq!(
                    board_settlements(fixture.root())?,
                    Vec::<ReservationId>::new()
                );
                record_exact_overlap_answer(&fixture, &ledger)?;
                fs::write(
                    fixture.foreign.join(UNRESERVED_PATH),
                    "change full revision\n",
                )?;

                let refusal = serde_json::to_value(edit_check(fixture.root(), HELD_PATH)?)?;
                assert_eq!(refusal["status"], "blocked_by_overlap", "{refusal}");
                assert_eq!(refusal["blocked_by"], fixture.holder);
                let before_full_observation = ledger.journal_events_for_test()?.len();
                board_settlements(fixture.root())?;
                let after_full = serde_json::to_value(edit_check(fixture.root(), HELD_PATH)?)?;
                assert_eq!(after_full["status"], refusal["status"]);
                assert_eq!(after_full["blocked_by"], refusal["blocked_by"]);
                assert!(ledger.journal_events_for_test()?.len() > before_full_observation);
                Ok(())
            },
        )
    }

    fn record_exact_overlap_answer(
        fixture: &EditCheckFixture,
        ledger: &Ledger,
    ) -> Result<(), Box<dyn Error>> {
        let scopes =
            DeclaredReservationScopeSet::parse(vec![PathBuf::from(HELD_PATH)], ScopeKind::File)?
                .into_minimal_antichain(PathCase::Sensitive);
        let overlaps = crate::answer::AuthorizedOverlapSet::try_from(vec![
            crate::answer::AuthorizedOverlap {
                reservation_id: fixture.holder_reservation_id()?,
                scope_revision: crate::answer::OverlapScopeRevision::from(&scopes),
                scopes:         scopes.clone().into(),
            },
        ])?;
        let answer = JournalOperation::Answer {
            subject:        AnswerSubject::Unbound,
            scopes:         scopes.clone(),
            authorizations: vec![
                crate::answer::ConflictAuthorization::ExistingAnswersCoverEveryOverlap { overlaps },
            ],
        };
        let context = WorktreeContext::discover(fixture.root())?;
        let identity = ledger::resolve_identity(&context)?;
        let run = CoordinationRunId::new();
        let conflicts = || {
            ledger.with_validated_reservation_facts(|facts, _| {
                facts.map_err(Clone::clone).map(|facts| {
                    facts.conflicts_for_first_touch(
                        &scopes,
                        run,
                        identity.worktree_id,
                        PathCase::Sensitive,
                    )
                })
            })
        };
        let before = conflicts()??;
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].reservation_id, fixture.holder_reservation_id()?);
        let outcome = ledger.transact(identity.worktree_id, run, |_| {
            TransactionValidation::<()>::Append(Box::new(answer.clone()))
        })?;
        assert!(matches!(outcome, LedgerTransactionOutcome::Appended { .. }));
        assert!(
            conflicts()??.is_empty(),
            "the answer must cover the original extent"
        );
        Ok(())
    }

    fn board_settlements(root: &Path) -> Result<Vec<ReservationId>, Box<dyn Error>> {
        let Enrollment::Enrolled(report) =
            crate::reconcile::reconcile_for_board(root, RecoveredBypassReporting::Report)?
        else {
            return Err("expected an enrolled board".into());
        };
        Ok(report
            .settlements
            .into_iter()
            .map(|settlement| settlement.reservation_id)
            .collect())
    }

    fn run_edit_observation_test(
        name: &str,
        exercise: impl FnOnce() -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        const CHILD_MODE: &str = "CARGO_BERTH_TEST_EDIT_OBSERVATION";
        if std::env::var_os(CHILD_MODE).is_some() {
            return exercise();
        }
        let output = berth_command(std::env::current_exe()?)
            .args(["--exact", name, "--nocapture"])
            .env(CHILD_MODE, "1")
            .env_remove(HARNESS_SESSION_ENVIRONMENT)
            .env_remove("CARGO_BERTH_RUN")
            .bounded_output()?;
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    /// A step that makes the holder worktree unreadable.
    type HolderFault = fn(&EditCheckFixture) -> Result<(), Box<dyn Error>>;

    struct EditCheckFixture {
        directory:          TempDir,
        _foreign_directory: TempDir,
        foreign:            PathBuf,
        holder:             Value,
    }

    impl EditCheckFixture {
        fn new() -> Result<Self, Box<dyn Error>> {
            let directory = initialized_check_repository()?;
            let root = directory.path();

            let foreign_directory = tempfile::tempdir()?;
            let foreign = foreign_directory.path().join("holder");
            let foreign_argument = foreign.to_str().ok_or("worktree path must be UTF-8")?;
            run_git(
                root,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "-b",
                    "holder",
                    foreign_argument,
                ],
            )?;
            let answer = edit_check(&foreign, HELD_PATH)?;
            assert_eq!(answer.exit_code(), BerthExit::Clear, "{answer:?}");
            std::fs::write(foreign.join(HELD_PATH), "holder edit\n")?;
            let holder = serde_json::to_value(answer)?["reservations"].clone();
            Ok(Self {
                directory,
                _foreign_directory: foreign_directory,
                foreign,
                holder,
            })
        }

        fn root(&self) -> &Path { self.directory.path() }

        fn integrate_holder(&self) -> Result<(), Box<dyn Error>> {
            assert_eq!(board_settlements(self.root())?, Vec::<ReservationId>::new());
            self.commit_holder()?;
            run_git(self.root(), &["merge", "--quiet", "--ff-only", "holder"])
        }

        fn set_reservation_limit_to_one(&self) -> Result<(), std::io::Error> {
            fs::write(
                self.root()
                    .join(crate::config::BerthConfig::relative_path()),
                "trunk = \"main\"\nmaximum_reservations = 1\n",
            )
        }

        fn checkpoint_holder(&self) -> Result<(), Box<dyn Error>> {
            self.commit_holder()?;
            let trunk_snapshot = RepositorySnapshot::discover(self.root())?
                .head_object_id()?
                .clone();
            let protected_tip = RepositorySnapshot::discover(&self.foreign)?
                .head_object_id()?
                .clone();
            let ledger = Ledger::open(self.root())?;
            let reservation_id = self.holder_reservation_id()?;
            let holder = ledger
                .read_validated_live_reservations()??
                .into_iter()
                .find(|reservation| reservation.id() == reservation_id)
                .ok_or("expected holder")?;
            let actor = holder.actor();
            let outcome = ledger.transact(actor.worktree, actor.run, |_| {
                TransactionValidation::<()>::Append(Box::new(JournalOperation::Checkpoint {
                    reservation_id,
                    protected_tip: protected_tip.clone().into(),
                    trunk_snapshot: trunk_snapshot.clone(),
                    accepted_files: Vec::new(),
                }))
            })?;
            assert!(matches!(outcome, LedgerTransactionOutcome::Appended { .. }));
            Ok(())
        }

        fn commit_holder(&self) -> Result<(), Box<dyn Error>> {
            commit_tracked_files(&self.foreign, "land holder work")
        }

        /// Restore the held file and let one pass record that the holder has no work.
        fn record_a_clean_holder(&self) -> Result<(), Box<dyn Error>> {
            run_git(&self.foreign, &["checkout", "--quiet", "--", HELD_PATH])?;
            board_settlements(self.root())?;
            let holder = self.holder_reservation_id()?;
            let reservations = Ledger::open(self.root())?.read_validated_live_reservations()??;
            assert!(
                reservations.iter().any(|reservation| {
                    reservation.id() == holder
                        && matches!(reservation.merge_extent(), MergeExtent::Empty { .. })
                }),
                "the last extent of the holder must be empty"
            );
            Ok(())
        }

        /// Whether the short check of the edit hook gives a proof when the holder makes a step
        /// after the status read.
        fn short_check_proves(
            &self,
            file: &str,
            holder_step: impl Fn() -> Result<(), Box<dyn Error>>,
        ) -> Result<bool, Box<dyn Error>> {
            let repository = RepositorySnapshot::discover(self.root())?;
            let acting_worktree = ledger::resolve_identity(repository.context())?.worktree_id;
            let trunk = IntegrationTarget::from_branch_argument("main")?;
            let scope = ReservationScope::file(file.parse()?);
            Ledger::for_edit_check(repository.context()).with_validated_reservation_facts(
                |reservations, position| {
                    let observation = reconcile::observe_edit_path(
                        &repository,
                        reservations.map_err(ToString::to_string)?,
                        acting_worktree,
                        &trunk,
                        &scope,
                        PathCase::Sensitive,
                        position,
                    )
                    .ok_or("the first reads must find no work in the file")?;
                    holder_step()?;
                    Ok(observation.prove(&repository).is_some())
                },
            )?
        }

        fn damage_holder_index(&self) -> Result<(), std::io::Error> {
            fs::write(
                self.root().join(".git/worktrees/holder/index"),
                "not an index",
            )
        }

        /// Assert that an edit passes, and return its alerts about unread holders.
        fn unread_holder_alerts(&self, file: &str) -> Result<Vec<Value>, Box<dyn Error>> {
            let answer = serde_json::to_value(edit_check(self.root(), file)?)?;
            assert_eq!(answer["status"], "clear", "{answer}");
            Ok(answer["payload"]["alerts"]
                .as_array()
                .ok_or("expected the alerts")?
                .iter()
                .filter(|alert| alert["kind"] == "holder_unread")
                .map(|alert| alert["data"].clone())
                .collect())
        }

        /// Assert that an edit passes with only the alert that names the unread holder.
        fn assert_unread_holder_alert(&self, file: &str) -> Result<(), Box<dyn Error>> {
            let alerts = self.unread_holder_alerts(file)?;
            assert_eq!(alerts.len(), 1, "{alerts:?}");
            assert_eq!(alerts[0]["reservations"], self.holder);
            assert_eq!(
                alerts[0]["worktree"].as_str().map(Path::new),
                Some(self.foreign.canonicalize()?.as_path())
            );
            Ok(())
        }

        fn holder_reservation_id(&self) -> Result<ReservationId, Box<dyn Error>> {
            Ok(self.holder[0]
                .as_str()
                .ok_or("expected holder ID")?
                .parse()?)
        }

        fn assert_holder_not_released(&self) -> Result<(), Box<dyn Error>> {
            let holder = self.holder_reservation_id()?;
            let events = Ledger::open(self.root())?.journal_events_for_test()?;
            assert!(
                events.iter().all(|event| {
                    !matches!(event.operation, JournalOperation::Release { reservation_id, .. } if reservation_id == holder)
                }),
                "the edit hook must keep the foreign holder"
            );
            Ok(())
        }
    }

    fn initialized_check_repository() -> Result<TempDir, Box<dyn Error>> {
        let directory = fixtures::copy_git_repository_seed("edit-check-base", |root| {
            run_git(root, &["init", "--quiet", "-b", "main"])?;
            run_git(root, &["config", "core.ignorecase", "false"])?;
            fs::write(root.join(HELD_PATH), "base\n")?;
            run_git(root, &["add", HELD_PATH])?;
            run_git(
                root,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "--quiet",
                    "-m",
                    "base",
                ],
            )
        });
        Ledger::initialize(directory.path())?;
        Ok(directory)
    }

    fn edit_check(root: &Path, file: &str) -> Result<OutputEnvelope, Box<dyn Error>> {
        check_with_selection(root, file, CheckReservationSelection::EditHook)
    }

    fn check_with_selection(
        root: &Path,
        file: &str,
        reservation_selection: CheckReservationSelection,
    ) -> Result<OutputEnvelope, Box<dyn Error>> {
        let recovery = RecoveryCommandLine::try_from(
            [BINARY_NAME, "check", "--path", file]
                .into_iter()
                .map(Into::into)
                .collect::<Vec<_>>(),
        )?;
        Ok(execute_at(
            root,
            CheckRequest {
                held_file_policy: HeldFilePolicy::CheckConflicts,
                declared_scopes: DeclaredReservationScopeSet::parse(
                    vec![PathBuf::from(file)],
                    ScopeKind::File,
                )?,
                reservation_selection,
            },
            &recovery,
        ))
    }

    fn commit_tracked_files(root: &Path, message: &str) -> Result<(), Box<dyn Error>> {
        run_git(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "-am",
                message,
            ],
        )
    }

    fn run_git(root: &Path, arguments: &[&str]) -> Result<(), Box<dyn Error>> {
        let status = fixtures::fixture_git_command()
            .args(arguments)
            .current_dir(root)
            .bounded_status()?;
        assert!(status.success(), "git {arguments:?} failed");
        Ok(())
    }

    #[test]
    fn check_reuses_merge_pairs_across_decision_passes() -> Result<(), Box<dyn std::error::Error>> {
        let root = fixtures::copy_git_repository_seed("check-pair-cache", |root| {
            for args in [
                vec!["init", "--quiet"],
                vec![
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "--quiet",
                    "--allow-empty",
                    "-m",
                    "base",
                ],
            ] {
                let status = std::process::Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(args)
                    .bounded_status()?;
                assert!(status.success());
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        });
        let repository = RepositorySnapshot::discover(root.path())?;
        let trunk = repository.head_object_id()?.clone();
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root.path())
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "head",
            ])
            .bounded_status()?;
        assert!(status.success());
        let head = repository.fresh_observation().head_object_id()?.clone();
        let (expected, queries) = repository.unmerged_branch_paths(
            root.path(),
            &trunk,
            &head,
            MergePurpose::Containment,
        )?;
        assert_eq!(queries, 1);
        let next_pass = check_repository_observation(&repository);
        let (observed, queries) = next_pass.unmerged_branch_paths(
            root.path(),
            &trunk,
            &head,
            MergePurpose::Containment,
        )?;
        assert_eq!(observed, expected);
        assert_eq!(queries, 0, "one merge-tree per pair for the entire check");
        Ok(())
    }
}
