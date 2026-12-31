//! User-confirmed orphan recovery, rewritten integration, retirement, and renewal.

use std::convert::Infallible;
use std::path::Path;
use std::path::PathBuf;

use crate::alert;
use crate::config::BerthConfig;
use crate::config::ConfigError;
use crate::config::Enrollment;
use crate::edge::EdgeReplayError;
use crate::edge::OrderingGraph;
use crate::git;
use crate::git::GitError;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::git::RetentionMaintenance;
use crate::ids::CoordinationRunId;
use crate::ids::EventId;
use crate::ids::GitObjectId;
use crate::ids::RecordedAt;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::CommittedActionValidation;
use crate::ledger::IncursionIncidentId;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalActor;
use crate::ledger::JournalOperation;
use crate::ledger::JournalRelease;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerCommittedActionOutcome;
use crate::ledger::LedgerError;
use crate::ledger::LedgerReconciliationOutcome;
use crate::ledger::LedgerTransactionError;
use crate::ledger::LedgerTransactionOutcome;
use crate::ledger::ReconciliationValidation;
use crate::ledger::ReleaseSource;
use crate::ledger::ReservationJudgingBranch;
use crate::ledger::TransactionValidation;
use crate::ledger::WorktreeAdministrativeLocator;
use crate::ledger::WorktreeContext;
use crate::ledger::WorktreeRecoveryAudit;
use crate::output::CommandVerb;
use crate::output::OutputEnvelope;
use crate::output::ResolvePayload;
use crate::reconcile;
use crate::reconcile::ReconciliationReport;
use crate::reconcile::RecoveredBypassReporting;
use crate::reservation;
use crate::reservation::AbandonmentReason;
use crate::reservation::HolderIntegration;
use crate::reservation::HolderIntegrationChecks;
use crate::reservation::HolderIntegrationRefusal;
use crate::reservation::IncursionIncident;
use crate::reservation::IncursionIncidentStatus;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::OrphanRetirementReason;
use crate::reservation::PriorIntegrationStatus;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::RecordedWorkHead;
use crate::reservation::ReleaseDisposition;
use crate::reservation::ReleaseRevalidationSubject;
use crate::reservation::Reservation;
use crate::reservation::ReservationEvidenceState;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedReservationSet;
use crate::reservation::RewrittenIntegrationTrunkCommit;
use crate::reservation::WorktreeRecoveryReason;
use crate::session::SessionIdentityMappingPublication;
use crate::worktree::WorktreeRegistry;
use crate::worktree::liveness::ReservationHolderPresence;
use crate::worktree::liveness::WorktreeRegistryError;

/// A parsed resolution request whose variant contains exactly its required evidence.
pub(crate) struct ResolveRequest {
    /// The reservation receiving the reservation or incident decision.
    pub(crate) reservation_id: ReservationId,
    /// The one user-selected resolution decision.
    pub(crate) decision:       ResolveDecision,
}

/// The reservation or incident decision accepted at the command boundary.
pub(crate) enum ResolveDecision {
    /// Apply one recovery decision to the named reservation.
    Reservation(ReservationRecoveryDecision),
    /// Answer the reservation's outstanding incursion incidents.
    Incursion(IncursionAnswerScope),
}

/// Which of a reservation's outstanding incursion incidents a disposition answers.
///
/// Answering one member of a backlog leaves the rest standing, and the notice that
/// reported them keeps firing, so clearing the set is its own disposition rather than
/// a loop the reader has to run by hand.
#[derive(Clone, Copy)]
pub(crate) enum IncursionAnswerScope {
    /// The single named incident.
    One(IncursionIncidentId),
    /// Every incident outstanding for the reservation.
    Every,
}

/// The mutually exclusive reservation recovery decisions.
#[derive(Clone)]
pub(crate) enum ReservationRecoveryDecision {
    /// Move surviving work to the invoking replacement worktree.
    Recovered,
    /// Recover an absent holder at the same canonical path with an audit reason.
    Rehome(WorktreeRecoveryReason),
    /// Record a verified alternate commit already reachable from the reservation's target.
    IntegratedAs(RewrittenIntegrationTrunkCommit),
    /// The registry and Git verified an active reservation without a checkpoint.
    IntegratedAbsentHolder(HolderIntegration),
    /// Record deliberate user-confirmed abandonment.
    Abandon(AbandonmentReason),
    /// Retire a confirmed orphan while preserving that distinct audit outcome.
    RetireOrphan(OrphanRetirementReason),
}

/// A parsed request to refresh one retained reservation's activity.
#[derive(Clone, Copy)]
pub(crate) struct RenewRequest {
    /// The reservation receiving a renewal fact.
    pub(crate) reservation_id: ReservationId,
}

/// Execute one user-confirmed recovery decision.
pub(crate) fn resolve(resolve_request: ResolveRequest) -> OutputEnvelope {
    if matches!(
        resolve_request.decision,
        ResolveDecision::Reservation(ReservationRecoveryDecision::Rehome(_))
    ) {
        // Recovery validates the old holder before ordinary session validation can refuse it.
        let reservation_id = resolve_request.reservation_id;
        return resolution_output(
            execute_resolution(resolve_request, &RetentionMaintenance::Completed),
            reservation_id,
        );
    }
    resolve_reservation(resolve_request)
}

fn resolve_reservation(resolve_request: ResolveRequest) -> OutputEnvelope {
    let resolved_reservation_id = resolve_request.reservation_id;
    let invocation_directory = match ledger::current_directory() {
        Ok(invocation_directory) => invocation_directory,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Resolve, &error);
        },
    };
    let mut reconciliation_report =
        match reconcile::reconcile(&invocation_directory, RecoveredBypassReporting::Defer) {
            Ok(Enrollment::Enrolled(reconciliation_report)) => reconciliation_report,
            Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            }) => {
                return OutputEnvelope::unconfigured(
                    CommandVerb::Resolve,
                    &expected_configuration_path,
                );
            },
            Err(error) => return error.into_output(CommandVerb::Resolve),
        };
    // An incursion answer does not end the reservation, so it continues.
    if matches!(resolve_request.decision, ResolveDecision::Reservation(_))
        && reconciliation_report.commit_ref_is_refused(resolved_reservation_id)
    {
        return OutputEnvelope::ledger_error(
            CommandVerb::Resolve,
            &LedgerError::CommitRefRefused(resolved_reservation_id),
        )
        .with_retention_maintenance(&reconciliation_report.retention_maintenance)
        .with_alerts(reconciliation_report.alerts);
    }
    let resolution = match &resolve_request.decision {
        ResolveDecision::Reservation(ReservationRecoveryDecision::IntegratedAs(commit))
            if settlement_as(&reconciliation_report, resolved_reservation_id, commit) =>
        {
            Ok(Enrollment::Enrolled(ResolvePayload::Released {
                reservation_id:              resolved_reservation_id,
                disposition:                 ReleaseDisposition::RewrittenIntegration(
                    commit.clone(),
                ),
                session_mapping_publication: reconciliation_report.session_mapping_publication,
            }))
        },
        _ => execute_resolution(
            resolve_request,
            &reconciliation_report.retention_maintenance,
        ),
    };
    let alerts = &mut reconciliation_report.alerts;
    match &resolution {
        Ok(Enrollment::Enrolled(ResolvePayload::Released { .. })) => {
            alert::remove_reservation_from_alerts(alerts, resolved_reservation_id, |_| true);
        },
        Ok(Enrollment::Enrolled(ResolvePayload::Recovered { .. })) => {
            let target = reconciliation_report
                .repository_snapshot
                .holder_extent_target(resolved_reservation_id);
            alert::remove_reservation_from_alerts(alerts, resolved_reservation_id, |alert| {
                alert.concerns_holder(target)
            });
        },
        _ => {},
    }
    resolution_output(resolution, resolved_reservation_id)
        .with_retention_maintenance(&reconciliation_report.retention_maintenance)
        .with_alerts(reconciliation_report.alerts)
}

/// Only reconciliation in this call can satisfy the request before command validation.
fn settlement_as(
    report: &ReconciliationReport,
    reservation: ReservationId,
    commit: &RewrittenIntegrationTrunkCommit,
) -> bool {
    report.settlements.iter().any(|settlement| {
        settlement.reservation_id == reservation
            && matches!(
                &settlement.disposition,
                ReleaseDisposition::RewrittenIntegration(witness) if witness == commit
            )
    })
}

fn resolution_output(
    resolution: Result<Enrollment<ResolvePayload>, RecoveryError>,
    reservation_id: ReservationId,
) -> OutputEnvelope {
    match resolution {
        Ok(Enrollment::Enrolled(resolve_payload)) => OutputEnvelope::resolved(resolve_payload),
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => OutputEnvelope::unconfigured(CommandVerb::Resolve, &expected_configuration_path),
        Err(error) => error.into_output(CommandVerb::Resolve, reservation_id),
    }
}

/// Append one activity renewal without changing scopes, edges, or lifecycle.
pub(crate) fn renew(renew_request: RenewRequest) -> OutputEnvelope {
    let invocation_directory = match ledger::current_directory() {
        Ok(invocation_directory) => invocation_directory,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Renew, &error);
        },
    };
    let reconciliation_report =
        match reconcile::reconcile(&invocation_directory, RecoveredBypassReporting::Defer) {
            Ok(Enrollment::Enrolled(reconciliation_report)) => reconciliation_report,
            Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            }) => {
                return OutputEnvelope::unconfigured(
                    CommandVerb::Renew,
                    &expected_configuration_path,
                );
            },
            Err(error) => return error.into_output(CommandVerb::Renew),
        };
    let output_envelope = match execute_renewal(renew_request) {
        Ok(()) => OutputEnvelope::renewed(renew_request.reservation_id),
        Err(error) => error.into_output(CommandVerb::Renew, renew_request.reservation_id),
    };
    output_envelope
        .with_retention_maintenance(&reconciliation_report.retention_maintenance)
        .with_alerts(reconciliation_report.alerts)
}

fn execute_resolution(
    resolve_request: ResolveRequest,
    prior: &RetentionMaintenance,
) -> Result<Enrollment<ResolvePayload>, RecoveryError> {
    match resolve_request.decision {
        ResolveDecision::Reservation(recovery) => {
            execute_reservation_resolution(&ReservationResolutionRequest {
                reservation_id: resolve_request.reservation_id,
                recovery,
            })
        },
        ResolveDecision::Incursion(scope) => {
            execute_incursion_resolution(resolve_request.reservation_id, scope, prior)
                .map(Enrollment::Enrolled)
        },
    }
}

struct ReservationResolutionRequest {
    reservation_id: ReservationId,
    recovery:       ReservationRecoveryDecision,
}

fn execute_incursion_resolution(
    reservation_id: ReservationId,
    scope: IncursionAnswerScope,
    prior: &RetentionMaintenance,
) -> Result<ResolvePayload, RecoveryError> {
    match scope {
        IncursionAnswerScope::One(incident_id) => {
            execute_one_incursion_resolution(reservation_id, incident_id)
        },
        IncursionAnswerScope::Every => execute_every_incursion_resolution(reservation_id, prior),
    }
}

/// Answer every incident outstanding for one reservation's run and worktree in one disposition.
///
/// An incident recorded against any reservation of that run in that worktree covers the
/// entered path for all of them, so each of them answers it.
fn execute_every_incursion_resolution(
    reservation_id: ReservationId,
    prior: &RetentionMaintenance,
) -> Result<ResolvePayload, RecoveryError> {
    let invocation_directory = ledger::current_directory()?;
    let worktree_context = WorktreeContext::discover(&invocation_directory)?;
    let journal_mutation_actor = ledger::resolve_identity(&worktree_context)?;
    let ledger = Ledger::open_from_discovered_worktree(&worktree_context)?;
    let outcome = ledger.transact_reconciliation(
        journal_mutation_actor.worktree_id,
        journal_mutation_actor.coordination_run_id,
        |state| {
            let reservations = match state.reservations() {
                Ok(reservations) => reservations,
                Err(error) => {
                    return ReconciliationValidation::Reject(RecoveryRejection::Replay(error));
                },
            };
            let incident_ids =
                reservations
                    .reservation(reservation_id)
                    .map_or_default(|reservation| {
                        reservations
                            .incursion_incidents_of_coordination_identity(reservation)
                            .filter(|incident| {
                                matches!(incident.status(), IncursionIncidentStatus::Outstanding)
                            })
                            .map(IncursionIncident::id)
                            .collect::<Vec<_>>()
                    });
            if incident_ids.is_empty() {
                return ReconciliationValidation::Reject(
                    RecoveryRejection::NoOutstandingIncursion(reservation_id),
                );
            }
            ReconciliationValidation::Apply {
                cover_actors:           std::collections::HashMap::default(),
                operations:             incident_ids
                    .iter()
                    .map(|incident_id| JournalOperation::ResolveIncursion {
                        incident_id: *incident_id,
                    })
                    .collect(),
                recoverable_operations: Vec::new(),
                action:                 incident_ids,
            }
        },
        |incident_ids, _, failures| {
            Ok::<_, Infallible>((incident_ids, failures.head_maintenance.clone()))
        },
    );
    match outcome {
        Ok(LedgerReconciliationOutcome::Appended {
            output: (incident_ids, maintenance),
            ..
        }) => {
            maintenance.report_new_deletion(prior);
            Ok(ResolvePayload::EveryIncursionResolved {
                reservation_id,
                incident_ids,
            })
        },
        Ok(LedgerReconciliationOutcome::Rejected(rejection)) => Err(RecoveryError::rejected(
            ledger.journal_path().to_owned(),
            rejection,
        )),
        Err(LedgerCommittedActionError::Transaction(error)) => Err(error.into()),
        Err(LedgerCommittedActionError::Action(error)) => match error {},
    }
}

fn execute_one_incursion_resolution(
    reservation_id: ReservationId,
    incident_id: IncursionIncidentId,
) -> Result<ResolvePayload, RecoveryError> {
    let invocation_directory = ledger::current_directory()?;
    let worktree_context = WorktreeContext::discover(&invocation_directory)?;
    let journal_mutation_actor = ledger::resolve_identity(&worktree_context)?;
    let ledger = Ledger::open_from_discovered_worktree(&worktree_context)?;
    let outcome = ledger.transact(
        journal_mutation_actor.worktree_id,
        journal_mutation_actor.coordination_run_id,
        |state| {
            let reservations = match state.reservations() {
                Ok(reservations) => reservations,
                Err(error) => {
                    return TransactionValidation::Reject(
                        IncursionResolutionNotAppended::Rejected(RecoveryRejection::Replay(error)),
                    );
                },
            };
            let incident = match reservations.incursion_incident(incident_id) {
                Ok(incident) => incident,
                Err(ReservationReplayError::UnknownIncursionIncident(_)) => {
                    return TransactionValidation::Reject(
                        IncursionResolutionNotAppended::Rejected(
                            RecoveryRejection::UnknownIncursionIncident(incident_id),
                        ),
                    );
                },
                Err(error) => {
                    return TransactionValidation::Reject(
                        IncursionResolutionNotAppended::Rejected(RecoveryRejection::Replay(error)),
                    );
                },
            };
            // A sibling of the same run and worktree shares the incident, as drift reports it.
            if !reservations.reservation(reservation_id).is_ok_and(|reservation| {
                reservations
                    .incursion_incidents_of_coordination_identity(reservation)
                    .any(|shared| shared.id() == incident_id)
            }) {
                return TransactionValidation::Reject(
                    IncursionResolutionNotAppended::Rejected(
                        RecoveryRejection::IncursionReservationMismatch {
                            incident_id,
                            reservation_id,
                        },
                    ),
                );
            }
            if let IncursionIncidentStatus::Resolved {
                resolving_actor,
                resolution_event_id,
                resolved_at,
            } = incident.status()
            {
                if resolving_actor.has_coordination_identity(
                    journal_mutation_actor.worktree_id,
                    journal_mutation_actor.coordination_run_id,
                ) {
                    return TransactionValidation::Reject(
                        IncursionResolutionNotAppended::AlreadyRecordedBySameCoordinationActor,
                    );
                }
                return TransactionValidation::Reject(IncursionResolutionNotAppended::Rejected(
                    RecoveryRejection::IncursionIncidentAlreadyResolvedByDifferentCoordinationActor {
                        reservation_id,
                        incident_id,
                        resolving_actor: resolving_actor.clone(),
                        resolution_event_id: *resolution_event_id,
                        resolved_at: resolved_at.clone(),
                    },
                ));
            }
            TransactionValidation::Append(Box::new(JournalOperation::ResolveIncursion {
                incident_id,
            }))
        },
    )?;
    match outcome {
        LedgerTransactionOutcome::Appended { .. } => Ok(ResolvePayload::RecordedNow {
            reservation_id,
            incident_id,
        }),
        LedgerTransactionOutcome::Rejected(
            IncursionResolutionNotAppended::AlreadyRecordedBySameCoordinationActor,
        ) => Ok(ResolvePayload::AlreadyRecordedBySameCoordinationActor {
            reservation_id,
            incident_id,
        }),
        LedgerTransactionOutcome::Rejected(IncursionResolutionNotAppended::Rejected(rejection)) => {
            Err(RecoveryError::rejected(
                ledger.journal_path().to_owned(),
                rejection,
            ))
        },
    }
}

fn execute_reservation_resolution(
    resolve_request: &ReservationResolutionRequest,
) -> Result<Enrollment<ResolvePayload>, RecoveryError> {
    let invocation_directory = ledger::current_directory()?;
    let worktree_context = WorktreeContext::discover(&invocation_directory)?;
    let journal_mutation_actor = ledger::resolve_identity(&worktree_context)?;
    let berth_config = match BerthConfig::read(&worktree_context.configuration_lookup())? {
        Enrollment::Enrolled(berth_config) => berth_config,
        Enrollment::Unconfigured {
            expected_configuration_path,
        } => {
            return Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            });
        },
    };
    let current_worktree_root = canonical_root(&worktree_context)?;
    let ledger = Ledger::open_from_discovered_worktree(&worktree_context)?;
    let repository_trunk = berth_config
        .repository_trunk()
        .map_err(ConfigError::InvalidTrunk)?;
    let repository = git::RepositorySnapshot::new(worktree_context.clone());
    let outcome = ledger
        .transact_with_committed_action(
            journal_mutation_actor.worktree_id,
            journal_mutation_actor.coordination_run_id,
            |state| {
                let reservations = match state.reservations() {
                    Ok(reservations) => reservations,
                    Err(error) => {
                        return CommittedActionValidation::Reject(RecoveryRejection::Replay(error));
                    },
                };
                let ordering_graph = match state.ordering_graph() {
                    Ok(ordering_graph) => ordering_graph,
                    Err(error) => {
                        return CommittedActionValidation::Reject(RecoveryRejection::EdgeReplay(
                            error,
                        ));
                    },
                };
                let reservation = match reservations.reservation(resolve_request.reservation_id) {
                    Ok(reservation) => reservation,
                    Err(ReservationReplayError::UnknownReservation(_)) => {
                        return CommittedActionValidation::Reject(
                            RecoveryRejection::UnknownReservation,
                        );
                    },
                    Err(error) => {
                        return CommittedActionValidation::Reject(RecoveryRejection::Replay(error));
                    },
                };
                let recovery_request = match validate_recovery_request(
                    &repository,
                    reservations,
                    resolve_request.reservation_id,
                    &repository_trunk,
                    resolve_request.recovery.clone(),
                ) {
                    Ok(recovery_request) => recovery_request,
                    Err(error) => return CommittedActionValidation::Reject(error),
                };
                match recovery_operation(
                    &repository,
                    reservation,
                    resolve_request.reservation_id,
                    recovery_request,
                    journal_mutation_actor.worktree_id,
                    current_worktree_root.clone(),
                    worktree_context.administrative_locator().clone(),
                ) {
                    Ok((operation, resolve_payload_seed, committed_action)) => {
                        let retention_deletions = match recovery_retention_deletions(
                            &operation,
                            ordering_graph,
                            resolve_request.reservation_id,
                            reservations,
                        ) {
                            Ok(retention_deletions) => retention_deletions,
                            Err(error) => return CommittedActionValidation::Reject(error),
                        };
                        CommittedActionValidation::Append {
                            operation: Box::new(operation),
                            action:    RecoveryCommittedAction {
                                committed_action,
                                resolve_payload_seed,
                                retention_deletions,
                            },
                        }
                    },
                    Err(error) => CommittedActionValidation::Reject(error),
                }
            },
            |committed_action| committed_action.commit(&worktree_context),
        )
        .map_err(|error| match error {
            LedgerCommittedActionError::Transaction(error) => RecoveryError::Transaction(error),
            LedgerCommittedActionError::Action(error) => error,
        })?;
    resolution_enrollment_from_outcome(&ledger, outcome)
}

/// Convert one committed reservation-resolution transaction into its enrolled result.
fn resolution_enrollment_from_outcome(
    ledger: &Ledger,
    outcome: LedgerCommittedActionOutcome<RecoveryRejection, ResolvePayloadSeed>,
) -> Result<Enrollment<ResolvePayload>, RecoveryError> {
    match outcome {
        LedgerCommittedActionOutcome::Appended {
            output: resolve_payload_seed,
            session_mapping_publication,
        }
        | LedgerCommittedActionOutcome::AlreadySatisfied {
            output: resolve_payload_seed,
            session_mapping_publication,
        } => Ok(Enrollment::Enrolled(
            resolve_payload_seed.into_payload(session_mapping_publication),
        )),
        LedgerCommittedActionOutcome::Rejected(RecoveryRejection::Git(error)) => {
            Err(RecoveryError::Git(error))
        },
        LedgerCommittedActionOutcome::Rejected(rejection) => Err(RecoveryError::rejected(
            ledger.journal_path().to_owned(),
            rejection,
        )),
    }
}

fn recovery_retention_deletions(
    operation: &JournalOperation,
    ordering_graph: &OrderingGraph,
    terminal_successor: ReservationId,
    reservations: &RetainedReservationSet,
) -> Result<Vec<ReservationId>, RecoveryRejection> {
    if !matches!(
        operation,
        JournalOperation::Release { .. } | JournalOperation::IntegrateAbsentHolder { .. }
    ) {
        return Ok(Vec::new());
    }
    ordering_graph
        .retention_refs_retired_by_terminal(terminal_successor, reservations)
        .map_err(RecoveryRejection::Replay)
}

fn execute_renewal(renew_request: RenewRequest) -> Result<(), RecoveryError> {
    let invocation_directory = ledger::current_directory()?;
    let worktree_context = WorktreeContext::discover(&invocation_directory)?;
    let journal_mutation_actor = ledger::resolve_identity(&worktree_context)?;
    let ledger = Ledger::open_from_discovered_worktree(&worktree_context)?;
    let outcome = ledger.transact(
        journal_mutation_actor.worktree_id,
        journal_mutation_actor.coordination_run_id,
        |state| {
            let reservations = match state.reservations() {
                Ok(reservations) => reservations,
                Err(error) => {
                    return TransactionValidation::Reject(RecoveryRejection::Replay(error));
                },
            };
            let reservation = match reservations.reservation(renew_request.reservation_id) {
                Ok(reservation) => reservation,
                Err(ReservationReplayError::UnknownReservation(_)) => {
                    return TransactionValidation::Reject(RecoveryRejection::UnknownReservation);
                },
                Err(error) => {
                    return TransactionValidation::Reject(RecoveryRejection::Replay(error));
                },
            };
            if matches!(
                reservation.lifecycle(),
                ReservationLifecycle::Released { .. }
            ) {
                return TransactionValidation::Reject(RecoveryRejection::AlreadyResolved);
            }
            TransactionValidation::Append(Box::new(JournalOperation::Renew {
                reservation_id: renew_request.reservation_id,
            }))
        },
    )?;
    match outcome {
        LedgerTransactionOutcome::Appended { .. } => Ok(()),
        LedgerTransactionOutcome::Rejected(rejection) => Err(RecoveryError::rejected(
            ledger.journal_path().to_owned(),
            rejection,
        )),
    }
}

#[derive(Clone, Copy, Debug)]
enum IntegrationEvidenceReachabilityBasis {
    RepositoryTrunk,
    ReservationTarget,
}

fn validate_recovery_request(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation_id: ReservationId,
    repository_trunk: &IntegrationTarget,
    recovery_request: ReservationRecoveryDecision,
) -> Result<ReservationRecoveryDecision, RecoveryRejection> {
    let repository_root = repository.repository_root();
    let ReservationRecoveryDecision::IntegratedAs(trunk_commit) = recovery_request else {
        return Ok(recovery_request);
    };
    let target = reservations
        .target_of(reservation_id, repository_trunk)
        .map_err(|_| RecoveryRejection::UnknownReservation)?;
    let judging_branch = target
        .judging_branch(repository_root, repository_trunk)
        .map_err(RecoveryRejection::Git)?;
    let reachability_basis = match judging_branch {
        ReservationJudgingBranch::ReservationTarget(_) => {
            IntegrationEvidenceReachabilityBasis::ReservationTarget
        },
        ReservationJudgingBranch::RepositoryTrunk(_)
        | ReservationJudgingBranch::MissingTargetFallback(_) => {
            IntegrationEvidenceReachabilityBasis::RepositoryTrunk
        },
    };
    let target_oid = reservation::current_trunk(
        &repository.object_reader(),
        judging_branch.target().short_name(),
    )
    .map_err(RecoveryRejection::Git)?;
    match git::reachability(repository_root, trunk_commit.as_ref(), &target_oid)
        .map_err(RecoveryRejection::Git)?
    {
        Reachability::Ancestor => {
            let reservation = reservations
                .reservation(reservation_id)
                .map_err(RecoveryRejection::Replay)?;
            if matches!(reservation.lifecycle(), ReservationLifecycle::Active) {
                validate_absent_holder_integration(
                    repository,
                    reservation,
                    repository_trunk,
                    trunk_commit,
                )
            } else {
                Ok(ReservationRecoveryDecision::IntegratedAs(trunk_commit))
            }
        },
        Reachability::NotAncestor | Reachability::ObjectUnknown => {
            Err(RecoveryRejection::UnreachableIntegrationEvidence {
                commit: trunk_commit,
                target: target_oid,
                basis:  reachability_basis,
            })
        },
    }
}

/// Verify a clean work head and ancestry at the repository trunk.
fn validate_absent_holder_integration(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    trunk: &IntegrationTarget,
    target: RewrittenIntegrationTrunkCommit,
) -> Result<ReservationRecoveryDecision, RecoveryRejection> {
    let holder_observation = repository.fresh_observation();
    let registry =
        WorktreeRegistry::read(&holder_observation).map_err(RecoveryRejection::Registry)?;
    let work_head =
        HolderIntegration::observe_work_head(&holder_observation, &registry, reservation).map_err(
            |refusal| {
                // Use the release check only to select guidance after integration failed.
                if matches!(refusal, HolderIntegrationRefusal::CheckpointRequired)
                    && matches!(
                        reservation.recorded_work_head(),
                        RecordedWorkHead::Unverified
                    )
                    && matches!(
                        registry.reservation_holder_presence(
                            holder_observation.context().common_git_directory(),
                            reservation,
                        ),
                        ReservationHolderPresence::Absent
                    )
                {
                    RecoveryRejection::AbsentHolderWithoutCleanHead(
                        reservation.absent_holder_checkpoint_refusal(),
                    )
                } else {
                    RecoveryRejection::from(refusal)
                }
            },
        )?;
    let claim_branch_at_target = work_head
        .claim_branch_at_target(reservation, repository.repository_root(), target.as_ref())
        .map_err(RecoveryRejection::Git)?;
    let trunk_head = reservation::current_trunk(&repository.object_reader(), trunk.short_name())
        .map_err(RecoveryRejection::Git)?;
    let work_head_at_target = git::reachability(
        repository.repository_root(),
        work_head.id(),
        target.as_ref(),
    )
    .map_err(RecoveryRejection::Git)?;
    let target_at_trunk =
        git::reachability(repository.repository_root(), target.as_ref(), &trunk_head)
            .map_err(RecoveryRejection::Git)?;
    HolderIntegration::verify(
        work_head,
        target,
        &HolderIntegrationChecks {
            work_head_at_target,
            claim_branch_at_target,
            target_at_trunk,
        },
    )
    .map(ReservationRecoveryDecision::IntegratedAbsentHolder)
    .map_err(RecoveryRejection::from)
}

fn recovery_operation(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    reservation_id: ReservationId,
    recovery_request: ReservationRecoveryDecision,
    current_worktree_id: WorktreeId,
    current_worktree_root: CanonicalWorktreeRoot,
    current_worktree_administrative_locator: WorktreeAdministrativeLocator,
) -> Result<
    (
        JournalOperation,
        ResolvePayloadSeed,
        PostCommitRecoveryMarkerAction,
    ),
    RecoveryRejection,
> {
    let recovery = match &recovery_request {
        ReservationRecoveryDecision::Rehome(reason) => {
            validate_recreated_holder(
                repository.repository_root(),
                reservation,
                &current_worktree_root,
            )?;
            WorktreeRecoveryAudit::RecreatedHolder {
                why: reason.clone(),
            }
        },
        _ => WorktreeRecoveryAudit::ReplacementWorktree,
    };
    match recovery_request {
        ReservationRecoveryDecision::Recovered | ReservationRecoveryDecision::Rehome(_) => {
            if reservation.actor().worktree == current_worktree_id {
                return Err(RecoveryRejection::SameWorktreeRecovery);
            }
            let committed_action = match reservation.lifecycle() {
                ReservationLifecycle::Active => PostCommitRecoveryMarkerAction::PublishMarker(
                    current_worktree_id,
                    reservation.actor().run,
                ),
                ReservationLifecycle::Outstanding { .. } => {
                    PostCommitRecoveryMarkerAction::NoMarkerPublicationRequired
                },
                ReservationLifecycle::Released { .. } => {
                    return Err(RecoveryRejection::AlreadyResolved);
                },
            };
            Ok((
                JournalOperation::RebindWorktree {
                    reservation_id,
                    previous_worktree_id: reservation.actor().worktree,
                    current_worktree_id,
                    current_worktree_root,
                    current_worktree_administrative_locator,
                    recovery,
                },
                ResolvePayloadSeed::Recovered {
                    reservation_id,
                    worktree_id: current_worktree_id,
                },
                committed_action,
            ))
        },
        ReservationRecoveryDecision::IntegratedAs(trunk_commit) => {
            rewritten_integration_operation(repository, reservation, reservation_id, &trunk_commit)
        },
        ReservationRecoveryDecision::IntegratedAbsentHolder(evidence) => Ok((
            JournalOperation::IntegrateAbsentHolder {
                reservation_id,
                evidence: evidence.clone(),
            },
            ResolvePayloadSeed::Released {
                reservation_id,
                disposition: ReleaseDisposition::RewrittenIntegration(evidence.target),
            },
            PostCommitRecoveryMarkerAction::NoMarkerPublicationRequired,
        )),
        ReservationRecoveryDecision::Abandon(reason) => disposition_operation(
            reservation,
            reservation_id,
            ReleaseDisposition::Abandoned(reason),
        ),
        ReservationRecoveryDecision::RetireOrphan(reason) => {
            retire_orphan_operation(reservation, reservation_id, reason)
        },
    }
}

/// Record an alternate integration witness only after checking the protected work.
fn rewritten_integration_operation(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    reservation_id: ReservationId,
    trunk_commit: &RewrittenIntegrationTrunkCommit,
) -> Result<
    (
        JournalOperation,
        ResolvePayloadSeed,
        PostCommitRecoveryMarkerAction,
    ),
    RecoveryRejection,
> {
    let disposition = ReleaseDisposition::RewrittenIntegration(trunk_commit.clone());
    let evidence_state = reservation
        .evidence_state()
        .map_err(RecoveryRejection::Replay)?;
    let (operation, protected_tip) = match evidence_state {
        ReservationEvidenceState::Outstanding { protected_tip, .. } => (
            JournalOperation::Release {
                reservation_id,
                release: JournalRelease::without_kept_tip(
                    disposition.clone(),
                    ReleaseSource::Command,
                ),
            },
            protected_tip,
        ),
        ReservationEvidenceState::Released {
            protected_tip,
            disposition: superseded,
            integration_status,
            ..
        } if release_evidence_is_lost(&superseded, &integration_status) => (
            JournalOperation::ReplaceReleaseDisposition {
                reservation_id,
                superseded,
                replacement: disposition.clone(),
            },
            protected_tip,
        ),
        ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
            integration,
            integration_status,
        } if !matches!(
            integration_status,
            IntegrationEvidenceStatus::Integrated { .. }
        ) =>
        {
            let superseded = ReleaseDisposition::RewrittenIntegration(integration.target);
            if !matches!(
                git::reachability(
                    repository.repository_root(),
                    &integration.work_head,
                    trunk_commit.as_ref()
                )
                .map_err(RecoveryRejection::Git)?,
                Reachability::Ancestor
            ) {
                return Err(RecoveryRejection::CheckpointRequired);
            }
            return Ok((
                JournalOperation::ReplaceReleaseDisposition {
                    reservation_id,
                    superseded,
                    replacement: disposition.clone(),
                },
                ResolvePayloadSeed::Released {
                    reservation_id,
                    disposition,
                },
                PostCommitRecoveryMarkerAction::NoMarkerPublicationRequired,
            ));
        },
        ReservationEvidenceState::Released { .. }
        | ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint { .. }
        | ReservationEvidenceState::ReleasedWithoutCheckpoint { .. } => {
            return Err(RecoveryRejection::AlreadyResolved);
        },
        ReservationEvidenceState::Active { .. } => {
            return Err(RecoveryRejection::CheckpointRequired);
        },
    };
    verify_integration_commit_carries_work(repository, reservation, &protected_tip, trunk_commit)?;
    Ok((
        operation,
        ResolvePayloadSeed::Released {
            reservation_id,
            disposition,
        },
        PostCommitRecoveryMarkerAction::NoMarkerPublicationRequired,
    ))
}

/// Check the recorded path and the reservation holder before rehome.
fn validate_recreated_holder(
    repository_root: &Path,
    reservation: &Reservation,
    current_root: &CanonicalWorktreeRoot,
) -> Result<(), RecoveryRejection> {
    if reservation.worktree_root() != current_root {
        return Err(RecoveryRejection::RecoveryPathMismatch(
            reservation.worktree_root().clone(),
        ));
    }
    let context = WorktreeContext::discover(repository_root).map_err(RecoveryRejection::Ledger)?;
    let snapshot = RepositorySnapshot::new(context);
    let registry = WorktreeRegistry::read(&snapshot).map_err(RecoveryRejection::Registry)?;
    match registry
        .reservation_holder_presence(snapshot.context().common_git_directory(), reservation)
    {
        ReservationHolderPresence::Live => Err(RecoveryRejection::OldHolderStillLive(
            reservation.actor().worktree,
        )),
        ReservationHolderPresence::Unverifiable(blockers) => {
            Err(RecoveryRejection::OldHolderUnverifiable {
                holder: reservation.actor().worktree,
                blockers,
            })
        },
        ReservationHolderPresence::Absent => Ok(()),
    }
}

/// Retire an unreleased orphan, or replace a released disposition whose git evidence is lost.
fn retire_orphan_operation(
    reservation: &Reservation,
    reservation_id: ReservationId,
    reason: OrphanRetirementReason,
) -> Result<
    (
        JournalOperation,
        ResolvePayloadSeed,
        PostCommitRecoveryMarkerAction,
    ),
    RecoveryRejection,
> {
    let disposition = ReleaseDisposition::RetiredOrphan(reason);
    if !matches!(
        reservation.lifecycle(),
        ReservationLifecycle::Released { .. }
    ) {
        return disposition_operation(reservation, reservation_id, disposition);
    }
    let (superseded, integration_status) = match reservation
        .evidence_state()
        .map_err(RecoveryRejection::Replay)?
    {
        ReservationEvidenceState::Released {
            disposition,
            integration_status,
            ..
        } => (disposition, integration_status),
        ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
            integration,
            integration_status,
        } => (
            ReleaseDisposition::RewrittenIntegration(integration.target),
            integration_status,
        ),
        _ => return Err(RecoveryRejection::AlreadyResolved),
    };
    if release_evidence_is_lost(&superseded, &integration_status) {
        Ok((
            JournalOperation::ReplaceReleaseDisposition {
                reservation_id,
                superseded,
                replacement: disposition.clone(),
            },
            ResolvePayloadSeed::Released {
                reservation_id,
                disposition,
            },
            PostCommitRecoveryMarkerAction::NoMarkerPublicationRequired,
        ))
    } else {
        Err(RecoveryRejection::AlreadyResolved)
    }
}

/// Whether a released disposition rests on git evidence that no longer proves integration.
///
/// Only such a disposition may be replaced, by `--integrated-as` naming a commit that carries the
/// work or by `--retire-orphan` when the work landed where git cannot match it; every other
/// released reservation is already resolved.
const fn release_evidence_is_lost(
    disposition: &ReleaseDisposition,
    integration_status: &IntegrationEvidenceStatus,
) -> bool {
    !matches!(
        disposition.revalidation_subject(),
        ReleaseRevalidationSubject::None
    ) && matches!(
        integration_status,
        IntegrationEvidenceStatus::NotIntegrated
            | IntegrationEvidenceStatus::TrunkRewritten
            | IntegrationEvidenceStatus::ObjectUnknown
    )
}

/// Refuse an `--integrated-as` commit unless it contains the protected work.
///
/// Target reachability alone accepted any target commit, and a `RewrittenIntegration` witness is
/// revalidated by ancestry alone afterwards, so a commit lacking the work would stand forever.
fn verify_integration_commit_carries_work(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    commit: &RewrittenIntegrationTrunkCommit,
) -> Result<(), RecoveryRejection> {
    match reservation::integration_status(
        repository.repository_root(),
        reservation.phase_start_head(),
        &reservation.landing_scopes(),
        protected_tip,
        commit.as_ref(),
        PriorIntegrationStatus::Unproven,
    )
    .map_err(RecoveryRejection::Git)?
    {
        IntegrationEvidenceStatus::Integrated { .. } => Ok(()),
        IntegrationEvidenceStatus::NotIntegrated | IntegrationEvidenceStatus::TrunkRewritten => {
            Err(RecoveryRejection::IntegrationCommitLacksWork {
                retirement_advice: orphan_retirement_advice(repository, reservation),
                commit:            commit.clone(),
                protected_tip:     protected_tip.clone(),
            })
        },
        IntegrationEvidenceStatus::ObjectUnknown => {
            Err(RecoveryRejection::IntegrationCommitUncompared {
                commit:        commit.clone(),
                protected_tip: protected_tip.clone(),
            })
        },
    }
}

fn disposition_operation(
    reservation: &Reservation,
    reservation_id: ReservationId,
    disposition: ReleaseDisposition,
) -> Result<
    (
        JournalOperation,
        ResolvePayloadSeed,
        PostCommitRecoveryMarkerAction,
    ),
    RecoveryRejection,
> {
    match reservation.lifecycle() {
        ReservationLifecycle::Active | ReservationLifecycle::Outstanding { .. } => Ok((
            JournalOperation::Release {
                reservation_id,
                release: JournalRelease::without_kept_tip(
                    disposition.clone(),
                    ReleaseSource::Command,
                ),
            },
            ResolvePayloadSeed::Released {
                reservation_id,
                disposition,
            },
            PostCommitRecoveryMarkerAction::NoMarkerPublicationRequired,
        )),
        ReservationLifecycle::Released { .. } => Err(RecoveryRejection::AlreadyResolved),
    }
}

fn canonical_root(
    worktree_context: &WorktreeContext,
) -> Result<CanonicalWorktreeRoot, RecoveryError> {
    let repository_root = worktree_context.repository_root();
    repository_root
        .to_str()
        .ok_or_else(|| LedgerError::InvalidCanonicalWorktreeRoot(repository_root.to_owned()))?
        .parse()
        .map_err(|_| LedgerError::InvalidCanonicalWorktreeRoot(repository_root.to_owned()).into())
}

struct RecoveryCommittedAction {
    committed_action:     PostCommitRecoveryMarkerAction,
    resolve_payload_seed: ResolvePayloadSeed,
    retention_deletions:  Vec<ReservationId>,
}

enum PostCommitRecoveryMarkerAction {
    /// The reservation's lifecycle publishes no coordination-run marker.
    NoMarkerPublicationRequired,
    /// The reservation publishes this coordination run as its marker.
    PublishMarker(WorktreeId, CoordinationRunId),
}

impl RecoveryCommittedAction {
    fn commit(
        self,
        worktree_context: &WorktreeContext,
    ) -> Result<ResolvePayloadSeed, RecoveryError> {
        git::delete_reservation_retention_refs(
            worktree_context.repository_root(),
            &self.retention_deletions,
        )?;
        match self.committed_action {
            PostCommitRecoveryMarkerAction::NoMarkerPublicationRequired => {},
            PostCommitRecoveryMarkerAction::PublishMarker(worktree_id, coordination_run_id) => {
                worktree_context
                    .publish_coordination_run_marker(worktree_id, coordination_run_id)?;
            },
        }
        Ok(self.resolve_payload_seed)
    }
}

enum ResolvePayloadSeed {
    Recovered {
        reservation_id: ReservationId,
        worktree_id:    WorktreeId,
    },
    Released {
        reservation_id: ReservationId,
        disposition:    ReleaseDisposition,
    },
}

impl ResolvePayloadSeed {
    fn into_payload(
        self,
        session_mapping_publication: SessionIdentityMappingPublication,
    ) -> ResolvePayload {
        match self {
            Self::Recovered {
                reservation_id,
                worktree_id,
            } => ResolvePayload::Recovered {
                reservation_id,
                worktree_id,
            },
            Self::Released {
                reservation_id,
                disposition,
            } => ResolvePayload::Released {
                reservation_id,
                disposition,
                session_mapping_publication,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum OrphanRetirementAdvice {
    Offered,
    Withheld,
}

#[derive(Debug)]
enum RecoveryRejection {
    UnknownReservation,
    UnknownIncursionIncident(IncursionIncidentId),
    IncursionIncidentAlreadyResolvedByDifferentCoordinationActor {
        reservation_id:      ReservationId,
        incident_id:         IncursionIncidentId,
        resolving_actor:     JournalActor,
        resolution_event_id: EventId,
        resolved_at:         RecordedAt,
    },
    IncursionReservationMismatch {
        incident_id:    IncursionIncidentId,
        reservation_id: ReservationId,
    },
    NoOutstandingIncursion(ReservationId),
    Replay(ReservationReplayError),
    CheckpointRequired,
    AbsentHolderWithoutCleanHead(String),
    AlreadyResolved,
    SameWorktreeRecovery,
    RecoveryPathMismatch(CanonicalWorktreeRoot),
    OldHolderStillLive(WorktreeId),
    OldHolderUnverifiable {
        holder:   WorktreeId,
        blockers: String,
    },
    Registry(WorktreeRegistryError),
    Ledger(LedgerError),
    UnreachableIntegrationEvidence {
        commit: RewrittenIntegrationTrunkCommit,
        target: GitObjectId,
        basis:  IntegrationEvidenceReachabilityBasis,
    },
    IntegrationCommitLacksWork {
        retirement_advice: OrphanRetirementAdvice,
        commit:            RewrittenIntegrationTrunkCommit,
        protected_tip:     ProtectedReservationTip,
    },
    IntegrationCommitUncompared {
        commit:        RewrittenIntegrationTrunkCommit,
        protected_tip: ProtectedReservationTip,
    },
    Git(GitError),
    EdgeReplay(EdgeReplayError),
}

impl From<HolderIntegrationRefusal> for RecoveryRejection {
    fn from(refusal: HolderIntegrationRefusal) -> Self {
        match refusal {
            HolderIntegrationRefusal::CheckpointRequired => Self::CheckpointRequired,
            HolderIntegrationRefusal::Git(error) => Self::Git(error),
        }
    }
}

#[derive(Debug)]
enum IncursionResolutionNotAppended {
    AlreadyRecordedBySameCoordinationActor,
    Rejected(RecoveryRejection),
}

#[derive(Debug)]
enum RecoveryError {
    Config(ConfigError),
    Git(GitError),
    Ledger(LedgerError),
    Transaction(LedgerTransactionError),
    Rejected(Box<(PathBuf, RecoveryRejection)>),
}

impl RecoveryError {
    fn rejected(path: PathBuf, rejection: RecoveryRejection) -> Self {
        Self::Rejected(Box::new((path, rejection)))
    }

    fn into_output(
        self,
        command_verb: CommandVerb,
        reservation_id: ReservationId,
    ) -> OutputEnvelope {
        match self {
            Self::Transaction(error) => OutputEnvelope::transaction_error(command_verb, &error),
            Self::Rejected(details) => {
                let (path, rejection) = *details;
                rejection.into_output(command_verb, reservation_id, &path)
            },
            Self::Config(error) => {
                OutputEnvelope::ledger_error(command_verb, &LedgerError::Config(error))
            },
            Self::Git(error) => OutputEnvelope::ledger_unreadable(command_verb, &error),
            Self::Ledger(error) => OutputEnvelope::ledger_error(command_verb, &error),
        }
    }
}

impl RecoveryRejection {
    fn into_output(
        self,
        command_verb: CommandVerb,
        reservation_id: ReservationId,
        path: &Path,
    ) -> OutputEnvelope {
        match self {
            Self::Replay(error) => OutputEnvelope::replay_failure(command_verb, path, &error),
            Self::EdgeReplay(error) => OutputEnvelope::ledger_error(
                command_verb,
                &LedgerError::OrderingReplay(path.to_owned(), error),
            ),
            Self::IncursionIncidentAlreadyResolvedByDifferentCoordinationActor {
                reservation_id,
                incident_id,
                resolving_actor,
                resolution_event_id,
                resolved_at,
            } => OutputEnvelope::incursion_resolution_recorded_by_different_actor(
                reservation_id,
                incident_id,
                resolving_actor.worktree,
                resolving_actor.run,
                resolution_event_id,
                resolved_at,
            ),
            rejection => OutputEnvelope::invalid_with_recovery(
                command_verb,
                &rejection.message(reservation_id),
            ),
        }
    }

    fn message(&self, reservation: ReservationId) -> String {
        match self {
            Self::UnknownReservation => format!(
                "Reservation {reservation} does not exist. Run `cargo-berth board --json` to list reservations."
            ),
            Self::RecoveryPathMismatch(path) => {
                format!(
                    "Reservation {reservation} requires its recorded holder path {path}. Run `cd {} && cargo-berth resolve {reservation} --rehome --why 'Restored the holder path'` only after you verify the replacement.",
                    crate::coordination_identity::shell_quote(&path.to_string())
                )
            },
            Self::OldHolderStillLive(holder) => format!(
                "Cannot rehome reservation {reservation} because old holder identity {holder} is still live. Run `git worktree list` to find its current worktree."
            ),
            Self::OldHolderUnverifiable { holder, blockers } => format!(
                "Cannot rehome reservation {reservation} because cargo-berth could not verify holder identity {holder}. {blockers} Repair the worktree registration. Run `git worktree list` to verify it."
            ),
            Self::Registry(error) => {
                format!(
                    "Cannot read the worktree registry for reservation {reservation}: {error}. Restore registry access. Run `git worktree list`."
                )
            },
            Self::Ledger(error) => {
                format!(
                    "Cannot read the holder worktree of reservation {reservation}: {error}. Restore worktree access. Run `cargo-berth board --reservation {reservation} --json`."
                )
            },
            Self::UnknownIncursionIncident(incident_id) => {
                format!(
                    "incursion incident {incident_id} does not exist. Run `cargo-berth board --json` to check the incident ID."
                )
            },
            Self::IncursionIncidentAlreadyResolvedByDifferentCoordinationActor {
                incident_id,
                resolving_actor,
                resolution_event_id,
                resolved_at,
                ..
            } => format!(
                "incursion incident {incident_id} was already resolved by worktree {} in coordination run {}, event {resolution_event_id} at {resolved_at}",
                resolving_actor.worktree, resolving_actor.run
            ),
            Self::IncursionReservationMismatch {
                incident_id,
                reservation_id,
            } => format!(
                "incursion incident {incident_id} does not belong to reservation {reservation_id}. Run `cargo-berth board --json` to check the incident owner."
            ),
            Self::NoOutstandingIncursion(reservation_id) => {
                format!(
                    "reservation {reservation_id} has no outstanding incursion incident. Run `cargo-berth board --reservation {reservation_id} --json` to check its history."
                )
            },
            Self::Replay(error) => error.to_string(),
            Self::AbsentHolderWithoutCleanHead(message) => message.clone(),
            Self::CheckpointRequired => format!(
                "Reservation {reservation} needs a protected checkpoint. Run `cargo-berth release {reservation}`."
            ),
            Self::AlreadyResolved => format!(
                "Reservation {reservation} is already resolved. Run `cargo-berth board --reservation {reservation} --json` to inspect the disposition."
            ),
            Self::SameWorktreeRecovery => format!(
                "To use --recovered for reservation {reservation}, select a replacement worktree with a new identity. Run `cargo-berth resolve {reservation} --recovered` there."
            ),
            Self::UnreachableIntegrationEvidence {
                commit,
                target,
                basis,
            } => {
                let basis = match basis {
                    IntegrationEvidenceReachabilityBasis::ReservationTarget => "integration target",
                    IntegrationEvidenceReachabilityBasis::RepositoryTrunk => "repository trunk",
                };
                format!(
                    "Cargo-berth could not verify --integrated-as commit {} for reservation {reservation}. Use a commit reachable from {basis} {target}. Run `git log --oneline {target}`.",
                    commit.as_ref()
                )
            },
            Self::IntegrationCommitLacksWork {
                retirement_advice,
                commit,
                protected_tip,
            } => {
                integration_commit_guidance(reservation, commit, protected_tip, *retirement_advice)
            },
            Self::IntegrationCommitUncompared {
                commit,
                protected_tip,
            } => format!(
                "git could not compare the --integrated-as commit {} with protected tip {protected_tip}, so it cannot record that commit as carrying the work. Restore the commits. Run `cargo-berth resolve {reservation} --integrated-as {}`.",
                commit.as_ref(),
                commit.as_ref()
            ),
            Self::Git(error) => {
                format!(
                    "Cannot verify Git evidence for reservation {reservation}: {error}. Run `git fsck --full` to check the Git objects."
                )
            },
            Self::EdgeReplay(error) => error.to_string(),
        }
    }
}

fn orphan_retirement_advice(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
) -> OrphanRetirementAdvice {
    if !matches!(
        reservation.lifecycle(),
        ReservationLifecycle::Outstanding { .. }
    ) {
        return OrphanRetirementAdvice::Offered;
    }
    if let Ok(registry) = WorktreeRegistry::read(repository)
        && matches!(
            registry.reservation_holder_presence(
                repository.context().common_git_directory(),
                reservation,
            ),
            ReservationHolderPresence::Absent
        )
    {
        OrphanRetirementAdvice::Offered
    } else {
        OrphanRetirementAdvice::Withheld
    }
}

fn integration_commit_guidance(
    reservation: ReservationId,
    commit: &RewrittenIntegrationTrunkCommit,
    protected_tip: &ProtectedReservationTip,
    retirement_advice: OrphanRetirementAdvice,
) -> String {
    let guidance = format!(
        "The --integrated-as commit {} does not contain protected tip {protected_tip} or an equivalent of its scoped changes. Name an integration target commit that carries this work.",
        commit.as_ref()
    );
    if matches!(retirement_advice, OrphanRetirementAdvice::Offered) {
        format!(
            "{guidance} If Git cannot match the integrated work, run `cargo-berth resolve {reservation} --retire-orphan --why <reason>`."
        )
    } else {
        guidance
    }
}

impl From<ConfigError> for RecoveryError {
    fn from(error: ConfigError) -> Self { Self::Config(error) }
}

impl From<GitError> for RecoveryError {
    fn from(error: GitError) -> Self { Self::Git(error) }
}

impl From<LedgerError> for RecoveryError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

impl From<LedgerTransactionError> for RecoveryError {
    fn from(error: LedgerTransactionError) -> Self { Self::Transaction(error) }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::CommandVerb;
    use super::RecoveryError;
    use super::RecoveryRejection;
    use super::ReservationId;
    use super::ReservationReplayError;
    use super::WorktreeId;

    #[test]
    fn refusal_recovery_resolve_name_the_reservation_and_recorded_holder() {
        let reservation: ReservationId = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f"
            .parse()
            .expect("valid reservation");
        let holder: WorktreeId = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a2f"
            .parse()
            .expect("valid worktree");
        let path = "/recorded/holder".parse().expect("valid holder path");
        for (refusal, message) in [
            (
                RecoveryRejection::UnknownReservation,
                format!(
                    "Reservation {reservation} does not exist. Run `cargo-berth board --json` to list reservations."
                ),
            ),
            (
                RecoveryRejection::RecoveryPathMismatch(path),
                format!(
                    "Reservation {reservation} requires its recorded holder path /recorded/holder. Run `cd /recorded/holder && cargo-berth resolve {reservation} --rehome --why 'Restored the holder path'` only after you verify the replacement."
                ),
            ),
            (
                RecoveryRejection::OldHolderStillLive(holder),
                format!(
                    "Cannot rehome reservation {reservation} because old holder identity {holder} is still live. Run `git worktree list` to find its current worktree."
                ),
            ),
            (
                RecoveryRejection::OldHolderUnverifiable {
                    holder,
                    blockers:
                        "/git/worktrees/a (worktree /a): cannot read the cargo-berth identity."
                            .to_owned(),
                },
                format!(
                    "Cannot rehome reservation {reservation} because cargo-berth could not verify holder identity {holder}. /git/worktrees/a (worktree /a): cannot read the cargo-berth identity. Repair the worktree registration. Run `git worktree list` to verify it."
                ),
            ),
            (
                RecoveryRejection::SameWorktreeRecovery,
                format!(
                    "To use --recovered for reservation {reservation}, select a replacement worktree with a new identity. Run `cargo-berth resolve {reservation} --recovered` there."
                ),
            ),
        ] {
            assert_eq!(refusal.message(reservation), message);
        }
    }

    #[test]
    fn refusal_recovery_ordering_replay_rejection_preserves_reason_and_subject() {
        let event = crate::ids::EventId::new();
        let ordering = RecoveryError::rejected(
            "/ledger/journal.ndjson".into(),
            RecoveryRejection::EdgeReplay(super::EdgeReplayError::MissingDeclaration(event)),
        )
        .into_output(CommandVerb::Resolve, ReservationId::new());
        assert_eq!(
            serde_json::to_value(ordering).expect("ordering response")["message"],
            format!(
                "cargo-berth resolve failed. ordering replay failed for /ledger/journal.ndjson: ordering edge declaration {event} is absent from the journal. Review the journal. If the retained order is invalid and you can discard it, run `cargo-berth init --reinitialize-after-review --json`."
            )
        );
        let reservation_id = ReservationId::new();
        let output_envelope = RecoveryError::rejected(
            "/ledger/journal.ndjson".into(),
            RecoveryRejection::Replay(ReservationReplayError::UnknownReservation(reservation_id)),
        )
        .into_output(CommandVerb::Resolve, reservation_id);
        let value =
            serde_json::to_value(output_envelope).expect("recovery response should serialize");
        assert_eq!(value["payload"]["kind"], "replay_failure");
        assert_eq!(value["payload"]["data"]["reason"], "unknown_reservation");
        assert_eq!(
            value["payload"]["data"]["subject"],
            serde_json::json!({
                "kind": "reservation",
                "id": reservation_id.to_string(),
            })
        );
    }
}
