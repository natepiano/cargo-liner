//! The locked gate decision: who is entering, what holds them, and what that permits.

use std::convert::Infallible;
use std::path::Path;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::error::GateError;
use super::error::GateTransactionRejection;
use super::permit;
use super::reference_transaction::PreviousTargetTip;
use super::reference_transaction::ProposedTargetMove;
use super::reference_transaction::ReferenceTransactionPhase;
use crate::alert::Alert;
use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::config::GateMode;
use crate::coordination_identity;
use crate::coordination_identity::CoordinationIdentityValidationContext;
use crate::coordination_identity::CoordinationIdentityValidationError;
use crate::coordination_identity::RecoveryCommandLine;
use crate::coordination_identity::RunnableRecoveryCommandLine;
use crate::edge::IntegrationConstraintProjection;
use crate::edge::IntegrationHold;
use crate::edge::IntegrationReservationFacts;
use crate::edge::IntegrationSubject;
use crate::edge::ReadinessError;
use crate::gate_timing::GateStep;
use crate::git;
use crate::git::GitError;
use crate::git::IntegrationProofRef;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::ids::CoordinationRunId;
use crate::ids::ForcedIntegrationPermitId;
use crate::ids::GitObjectId;
use crate::ids::ProjectionGeneration;
use crate::ids::RepoInstanceId;
use crate::ids::ReservationId;
use crate::ids::WireOrderedReservationIds;
use crate::ledger;
use crate::ledger::BypassCause;
use crate::ledger::BypassOccurrenceTime;
use crate::ledger::BypassRecording;
use crate::ledger::BypassedAction;
use crate::ledger::ForcedIntegrationReason;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerReconciliationOutcome;
use crate::ledger::ReconciliationValidation;
use crate::ledger::ReplayedLedgerState;
use crate::ledger::SkippedDeferral;
use crate::ledger::SkippedIntegrationHoldSet;
use crate::ledger::SkippedOrderingEdge;
use crate::ledger::WorktreeContext;
use crate::pass_times::DecisionTime;
use crate::reconcile;
use crate::reconcile::GateReconciliation;
use crate::reconcile::GateReconciliationAction;
use crate::reconcile::GateReconciliationError;
use crate::reconcile::GateReconciliationPurpose;
use crate::reconcile::GenerationBoundReconciliation;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;

/// The typed integration request produced from clap's force and reason primitives.
#[derive(Clone)]
pub(crate) enum IntegrationRequest {
    /// Apply normal gate policy.
    EnforceOrdering,
    /// Issue a one-use permit carrying this inseparable non-empty reason.
    ForceOnce(ForcedIntegrationReason),
}

/// Which work of an entering reservation the update brings.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum EnteringWork {
    /// The `IntegrationSubject::Commit` enters, or `GateReconciliation::deferred_rewrite_enters`
    /// finds a rewritten tip, or the subject is `IntegrationSubject::WorktreeHeadUnavailable`.
    /// `entering_for_purpose` also gives this value to the reservation of
    /// `GatePurpose::Integrate` when a hold applies to it, also when no commit of it enters.
    #[default]
    Current,
    /// Only this tip of `Reservation::replaced_protected_tips` enters. It counts for the order
    /// alone.
    ReplacedTip(ProtectedReservationTip),
}

impl EnteringWork {
    /// Whether `hold` applies to this work.
    const fn is_held_by(&self, hold: &IntegrationHold) -> bool {
        match self {
            Self::Current => true,
            Self::ReplacedTip(_) => hold.awaits_predecessor_landing(),
        }
    }
}

/// A violation identifies the entering reservation and each hold that applies to its entering work.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct IntegrationViolation {
    /// Facts needed to identify the reservation, plan, phase, and footprint.
    pub(crate) reservation:           IntegrationReservationFacts,
    /// The exact counterpart facts needed to identify every named blocker.
    pub(crate) blocking_reservations: Vec<IntegrationReservationFacts>,
    /// Each edge and unresolved deferral that applies to the entering work.
    pub(crate) holds:                 Vec<IntegrationHold>,
    /// Which work enters; presentation only. The refusal text names a replaced tip.
    #[serde(skip)]
    pub(crate) entering_work:         EnteringWork,
}

/// A reservation whose work a proposed target update brings to the target.
pub(super) struct EnteringReservation {
    reservation_id: ReservationId,
    entering_work:  EnteringWork,
}

/// A decision made against one proposed target update at one journal generation.
pub(crate) enum GateDecision {
    /// No newly entering reservation is held.
    Clear {
        /// The exact replay generation validated under the mutation lock.
        generation: ProjectionGeneration,
    },
    /// Policy or upstream integration proof permits the update with observed holds.
    Observed {
        /// The exact replay generation validated under the mutation lock.
        generation: ProjectionGeneration,
        /// Every hold observed without requiring a forced integration permit.
        violations: Vec<IntegrationViolation>,
    },
    /// Enforcing policy rejects these violations.
    Blocked {
        /// The exact replay generation validated under the mutation lock.
        generation: ProjectionGeneration,
        /// Every violation preventing this update.
        violations: Vec<IntegrationViolation>,
    },
    /// A forced integration journalled a permit for the next matching target update.
    PermitIssued {
        /// The exact replay generation validated under the mutation lock.
        generation:          ProjectionGeneration,
        /// The one-use semantic permit identity.
        permit_id:           ForcedIntegrationPermitId,
        /// The reservation the permit authorizes.
        reservation_id:      ReservationId,
        /// Every hold deliberately skipped.
        skipped_holds:       SkippedIntegrationHoldSet,
        /// Holds on other entering reservations reported under observe-only policy.
        observed_violations: Vec<IntegrationViolation>,
    },
    /// Matching one-use permits were consumed and their skipped holds stayed intact.
    Forced {
        /// The exact replay generation validated under the mutation lock.
        generation: ProjectionGeneration,
    },
}

/// A complete gate result with reconciliation alerts from the same lock hold.
pub(crate) struct GateResult {
    /// The local branch whose proposed tip was judged.
    pub(crate) target:   IntegrationTarget,
    /// The integration decision.
    pub(crate) decision: GateDecision,
    /// Durable alerts produced by the preceding actual-trunk reconciliation.
    pub(crate) alerts:   Vec<Alert>,
}

#[derive(Clone)]
pub(super) enum GatePurpose {
    Hook {
        phase:             ReferenceTransactionPhase,
        issuing_directory: PathBuf,
    },
    Integrate {
        reservation_id:      ReservationId,
        request:             IntegrationRequest,
        identity_validation: Box<CoordinationIdentityValidationContext>,
    },
}

/// Whether this hook move repeats integration already proven by trunk's upstream.
#[derive(Clone, Copy)]
pub(super) enum HookMoveIntegration {
    AlreadyIntegratedUpstream,
    SubjectToGatePolicy,
}

pub(super) fn hook_move_integration(
    repository: &RepositorySnapshot,
    update: &ProposedTargetMove,
    repository_trunk: &IntegrationTarget,
    purpose: &GatePurpose,
) -> Result<HookMoveIntegration, GitError> {
    let _step = GateStep::Reconciliation.enter();
    if !matches!(purpose, GatePurpose::Hook { .. }) || &update.target != repository_trunk {
        return Ok(HookMoveIntegration::SubjectToGatePolicy);
    }
    let objects = repository.object_reader();
    let proof = git::IntegrationProofRef::resolve(&objects, repository_trunk.short_name())?;
    let upstream = match proof {
        IntegrationProofRef::Upstream(_) => match proof.commit(&objects) {
            Ok(commit) => commit,
            Err(
                GitError::MissingCommitExpression { .. }
                | GitError::WrongCommitExpressionType { .. },
            ) => {
                return Ok(HookMoveIntegration::SubjectToGatePolicy);
            },
            Err(error) => return Err(error),
        },
        IntegrationProofRef::LocalOnly(_) => {
            return Ok(HookMoveIntegration::SubjectToGatePolicy);
        },
    };
    match git::reachability(repository.repository_root(), &update.proposed, &upstream)? {
        Reachability::Ancestor => Ok(HookMoveIntegration::AlreadyIntegratedUpstream),
        Reachability::NotAncestor | Reachability::ObjectUnknown => {
            Ok(HookMoveIntegration::SubjectToGatePolicy)
        },
    }
}

/// Evaluate one explicit integration request through the same locked decision path as the hook.
pub(crate) fn evaluate_integration(
    invocation_directory: &Path,
    reservation_id: ReservationId,
    request: IntegrationRequest,
    target: IntegrationTarget,
    previous: GitObjectId,
    proposed: GitObjectId,
    recovery_command_line: &RecoveryCommandLine,
) -> Result<Enrollment<GateResult>, GateError> {
    let worktree_context = WorktreeContext::discover(invocation_directory)?;
    let resolved_edit_authorization = ledger::resolve_identity(&worktree_context)?;
    let identity_validation = CoordinationIdentityValidationContext::for_user_command(
        resolved_edit_authorization,
        &worktree_context,
        &recovery_command_line
            .clone()
            .with_reservation(Some(reservation_id)),
    );
    let proposed_target_move = ProposedTargetMove {
        target,
        previous: PreviousTargetTip::Existing(previous),
        proposed,
    };
    let gate_purpose = GatePurpose::Integrate {
        reservation_id,
        request,
        identity_validation: Box::new(identity_validation),
    };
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
    let repository = RepositorySnapshot::new(worktree_context);
    let decision = evaluate_updates(&repository, &berth_config, &gate_purpose, |_, _| {
        Ok::<_, GatePreparationRejection<Infallible>>(proposed_target_move.clone())
    })?;
    match decision {
        Ok(result) => Ok(Enrollment::Enrolled(result)),
        Err(impossible) => match impossible {},
    }
}

pub(super) enum GatePreparationRejection<StandAside> {
    NoGatedUpdate(StandAside),
    Failed(GateError),
    NotEntering(ReservationId, Box<GateReconciliation>),
}

impl<StandAside> From<GateTransactionRejection> for GatePreparationRejection<StandAside> {
    fn from(error: GateTransactionRejection) -> Self { Self::Failed(error.into()) }
}

/// Select and decide against the same replay before the ledger validates it under lock.
pub(super) fn evaluate_updates<StandAside>(
    repository: &RepositorySnapshot,
    berth_config: &BerthConfig,
    purpose: &GatePurpose,
    select: impl Fn(
        ReplayedLedgerState<'_>,
        &RepositorySnapshot,
    ) -> Result<ProposedTargetMove, GatePreparationRejection<StandAside>>,
) -> Result<Result<GateResult, StandAside>, GateError> {
    let worktree_context = repository.context();
    let identity_validation = purpose.identity_validation()?;
    let repository_trunk = berth_config
        .repository_trunk()
        .map_err(GateError::invalid_trunk)?;
    let ledger = match purpose {
        GatePurpose::Hook { .. } => Ledger::open_without_compaction(worktree_context),
        GatePurpose::Integrate { .. } => Ledger::open_from_discovered_worktree(worktree_context),
    }?;
    let ledger_repository = ledger.repository_identity()?;
    let resolved_edit_authorization = identity_validation.resolved_edit_authorization();
    let journal_mutation_actor = resolved_edit_authorization
        .journal_mutation_actor_for(purpose.coordination_run_id(&identity_validation));
    let context = GateDecisionContext {
        purpose,
        repository_trunk: &repository_trunk,
        identity_validation: &identity_validation,
    };
    retry_rewrite_reconciliation(|| {
        let outcome = ledger
            .transact_reconciliation_then(
                journal_mutation_actor.worktree_id,
                journal_mutation_actor.coordination_run_id,
                |state| {
                    let _time = DecisionTime::start();
                    let observation = GenerationBoundReconciliation::new(state, repository);
                    let update = match select(state, observation.repository()) {
                        Ok(update) => update,
                        Err(rejection) => return ReconciliationValidation::Reject(rejection),
                    };
                    let result = prepare_selected_update(
                        &observation,
                        &ledger,
                        ledger_repository,
                        berth_config,
                        &update,
                        &context,
                    );
                    let (prepared, operations, decision) = match result {
                        Ok(result) => result,
                        Err(rejection) => return ReconciliationValidation::Reject(rejection),
                    };
                    let (operations, cover_actors, action) =
                        prepared.into_action(operations, (update.target, decision));
                    ReconciliationValidation::Apply {
                        operations,
                        cover_actors,
                        recoverable_operations: Vec::new(),
                        action,
                    }
                },
                |action: GateReconciliationAction<(IntegrationTarget, GateDecision)>,
                 state,
                 failures| { action.commit_repairs(state, failures) },
                |action, state, _| action.finish(state, journal_mutation_actor.worktree_id),
            )
            .map_err(|error| match error {
                LedgerCommittedActionError::Transaction(error) => GateError::Transaction(error),
                LedgerCommittedActionError::Action(error) => GateError::Reconciliation(error),
            })?;
        match outcome {
            LedgerReconciliationOutcome::Appended {
                output: (report, (target, decision)),
                ..
            } => {
                report.retention_maintenance.report();
                Ok(Ok(GateResult {
                    target,
                    decision,
                    alerts: Alert::outside_board(report.alerts),
                }))
            },
            LedgerReconciliationOutcome::Rejected(GatePreparationRejection::NoGatedUpdate(
                reason,
            )) => Ok(Err(reason)),
            LedgerReconciliationOutcome::Rejected(GatePreparationRejection::NotEntering(
                id,
                prepared,
            )) => Err(GateError::ReservationNotEntering(id, (*prepared).into())),
            LedgerReconciliationOutcome::Rejected(GatePreparationRejection::Failed(error)) => {
                Err(error)
            },
        }
    })
}

struct GateDecisionContext<'a> {
    purpose:             &'a GatePurpose,
    repository_trunk:    &'a IntegrationTarget,
    identity_validation: &'a CoordinationIdentityValidationContext,
}

fn prepare_selected_update<StandAside>(
    observation: &GenerationBoundReconciliation<'_>,
    ledger: &Ledger,
    ledger_repository: RepoInstanceId,
    berth_config: &BerthConfig,
    update: &ProposedTargetMove,
    context: &GateDecisionContext<'_>,
) -> Result<
    (GateReconciliation, Vec<JournalOperation>, GateDecision),
    GatePreparationRejection<StandAside>,
> {
    let repository = observation.repository();
    let integration = hook_move_integration(
        repository,
        update,
        context.repository_trunk,
        context.purpose,
    )
    .map_err(GateTransactionRejection::Git)?;
    let prepared = prepare_gate_reconciliation(
        observation,
        ledger,
        ledger_repository,
        berth_config,
        update,
        GateReconciliationPurpose::PreparedDecision,
    )?;
    validate_gate_identity(prepared.reservations(), context.identity_validation)?;
    let entering = if matches!(context.purpose, GatePurpose::Hook { .. })
        && holds_are_empty(prepared.constraints())
        && update_history_is_complete(repository, update)
    {
        Vec::new()
    } else {
        let newly_reachable = newly_reachable_commits(repository.repository_root(), update)
            .map_err(GateTransactionRejection::Git)?;
        entering_for_purpose(
            &prepared,
            &newly_reachable,
            context.purpose,
            &update.target,
            context.repository_trunk,
        )
    };
    let (outcome, operations) = decide(
        repository.repository_root(),
        observation.state().coordination_events(),
        prepared.constraints(),
        &entering,
        context.purpose,
        berth_config.gate_mode,
        integration,
    )?;
    match outcome {
        GateDecisionOutcome::Decided(decision) => Ok((prepared, operations, decision)),
        GateDecisionOutcome::NotEntering(id) => Err(GatePreparationRejection::NotEntering(
            id,
            Box::new(prepared),
        )),
    }
}

/// An empty hold set in the `IntegrationConstraintProjection` cannot cause an ordering violation.
fn holds_are_empty(constraints: &IntegrationConstraintProjection) -> bool {
    constraints.reservations.iter().all(|reservation| {
        constraints
            .holds_for(reservation.reservation_id)
            .next()
            .is_none()
    })
}

fn update_history_is_complete(
    repository: &RepositorySnapshot,
    update: &ProposedTargetMove,
) -> bool {
    let _step = GateStep::Reconciliation.enter();
    let root = repository.repository_root();
    match &update.previous {
        PreviousTargetTip::Existing(previous) => {
            git::has_complete_history(root, &[previous, &update.proposed])
        },
        PreviousTargetTip::Absent => git::has_complete_history(root, &[&update.proposed]),
    }
}

/// Prepare gate evidence against the fresh facts belonging to this replay generation.
pub(super) fn prepare_gate_reconciliation(
    generation_bound_reconciliation: &GenerationBoundReconciliation<'_>,
    ledger: &Ledger,
    ledger_repository: RepoInstanceId,
    berth_config: &BerthConfig,
    proposed_target_move: &ProposedTargetMove,
    gate_reconciliation_purpose: GateReconciliationPurpose,
) -> Result<GateReconciliation, GateTransactionRejection> {
    let _step = GateStep::Reconciliation.enter();
    let rewrite_preflight = reconcile::prepare_rewrite_reconciliation(
        generation_bound_reconciliation.repository(),
        ledger,
        berth_config,
    )
    .map_err(GateTransactionRejection::ReconciliationPreparation)?;
    reconcile::prepare_gate_reconciliation(
        generation_bound_reconciliation.state(),
        ledger_repository,
        berth_config,
        proposed_target_move,
        gate_reconciliation_purpose,
        rewrite_preflight,
    )
    .map_err(GateTransactionRejection::Reconciliation)
}

/// Retry only rejected rewrite validation and report persistent races as contention.
pub(super) fn retry_rewrite_reconciliation<Output>(
    attempt: impl FnMut() -> Result<Output, GateError>,
) -> Result<Output, GateError> {
    reconcile::retry_rewrite_reconciliation(attempt, |error| {
        matches!(
            error,
            GateError::Planning(reconcile::GateReconciliationError::RewriteSubjectChanged(_))
        )
    })
    .map_err(|error| match error {
        GateError::Planning(GateReconciliationError::RewriteSubjectChanged(id)) => {
            GateError::RewriteSubjectChanged(id)
        },
        error => error,
    })
}

/// Preserve typed identity rejections before authorizing any gate records.
fn validate_gate_identity(
    reservations: &RetainedReservationSet,
    identity_validation: &CoordinationIdentityValidationContext,
) -> Result<(), GateTransactionRejection> {
    coordination_identity::validate_coordination_identity(reservations, identity_validation)
        .map_err(|error| match error {
            CoordinationIdentityValidationError::Rejected(rejection) => {
                GateTransactionRejection::CoordinationIdentity(rejection)
            },
            CoordinationIdentityValidationError::InvalidCanonicalWorktreeRoot(path) => {
                GateTransactionRejection::InvalidCanonicalWorktreeRoot(path)
            },
        })
}

/// Find each open reservation whose current work or replaced protected tip enters the target.
pub(super) fn entering_reservations(
    gate_reconciliation: &GateReconciliation,
    newly_reachable: &[GitObjectId],
    proposed_target: &IntegrationTarget,
    repository_trunk: &IntegrationTarget,
) -> Vec<EnteringReservation> {
    gate_reconciliation
        .constraints()
        .reservations
        .iter()
        .filter(|reservation| {
            proposed_target == repository_trunk
                || gate_reconciliation.judges(reservation.reservation_id)
        })
        .filter(|reservation| {
            !matches!(reservation.lifecycle, ReservationLifecycle::Released { .. })
        })
        .filter_map(|reservation| {
            let reservation_id = reservation.reservation_id;
            let entering_work = match &reservation.subject {
                _ if gate_reconciliation
                    .deferred_rewrite_enters(reservation_id, newly_reachable) =>
                {
                    EnteringWork::Current
                },
                IntegrationSubject::Commit { object_id } if newly_reachable.contains(object_id) => {
                    EnteringWork::Current
                },
                IntegrationSubject::WorktreeHeadUnavailable => EnteringWork::Current,
                IntegrationSubject::Commit { .. } => EnteringWork::ReplacedTip(
                    gate_reconciliation
                        .entering_replaced_tip(reservation_id, newly_reachable)?
                        .clone(),
                ),
                IntegrationSubject::NotApplicable => return None,
            };
            Some(EnteringReservation {
                reservation_id,
                entering_work,
            })
        })
        .collect()
}

fn entering_for_purpose(
    reconciliation: &GateReconciliation,
    newly_reachable: &[GitObjectId],
    purpose: &GatePurpose,
    proposed_target: &IntegrationTarget,
    repository_trunk: &IntegrationTarget,
) -> Vec<EnteringReservation> {
    let mut entering = entering_reservations(
        reconciliation,
        newly_reachable,
        proposed_target,
        repository_trunk,
    );
    // A refused ref stops no update, so the gate decides as if the reservation had ended.
    entering.retain(|entering_reservation| {
        !reconciliation.only_a_refused_ref_keeps_open(entering_reservation.reservation_id)
    });
    if let GatePurpose::Integrate { reservation_id, .. } = purpose {
        // `GatePurpose::Integrate` answers "integrated" for this reservation, so an
        // `EnteringWork::ReplacedTip` cannot stand for its current work.
        entering.retain(|entering_reservation| {
            entering_reservation.reservation_id != *reservation_id
                || entering_reservation.entering_work == EnteringWork::Current
        });
        if (proposed_target == repository_trunk || reconciliation.judges(*reservation_id))
            && reconciliation
                .constraints()
                .holds_for(*reservation_id)
                .next()
                .is_some()
            && !reconciliation.only_a_refused_ref_keeps_open(*reservation_id)
            && !contains_reservation(&entering, *reservation_id)
        {
            entering.push(EnteringReservation {
                reservation_id: *reservation_id,
                entering_work:  EnteringWork::Current,
            });
        }
    }
    entering
}

fn contains_reservation(entering: &[EnteringReservation], reservation_id: ReservationId) -> bool {
    entering
        .iter()
        .any(|entering_reservation| entering_reservation.reservation_id == reservation_id)
}

pub(super) enum GateDecisionOutcome {
    Decided(GateDecision),
    NotEntering(ReservationId),
}

pub(super) fn decide(
    repository_root: &Path,
    events: &[JournalEvent],
    integration_constraint_projection: &IntegrationConstraintProjection,
    entering: &[EnteringReservation],
    gate_purpose: &GatePurpose,
    gate_mode: GateMode,
    integration: HookMoveIntegration,
) -> Result<(GateDecisionOutcome, Vec<JournalOperation>), GateTransactionRejection> {
    let mut violations = Vec::new();
    for entering_reservation in entering {
        let holds = integration_constraint_projection
            .holds_for(entering_reservation.reservation_id)
            .filter(|hold| entering_reservation.entering_work.is_held_by(hold))
            .cloned()
            .collect::<Vec<_>>();
        if holds.is_empty() {
            continue;
        }
        let reservation = integration_constraint_projection
            .reservation(entering_reservation.reservation_id)
            .map_err(|fact| {
                GateTransactionRejection::MissingConstraintFact(ReadinessError::at(
                    repository_root,
                    fact,
                ))
            })?
            .clone();
        let blocking_reservations = blocking_reservations(
            repository_root,
            integration_constraint_projection,
            entering_reservation.reservation_id,
            &holds,
        )?;
        violations.push(IntegrationViolation {
            reservation,
            blocking_reservations,
            holds,
            entering_work: entering_reservation.entering_work.clone(),
        });
    }
    let (decision, operations) = match gate_purpose {
        GatePurpose::Hook { phase, .. } => decide_hook(
            events,
            integration_constraint_projection.generation,
            &violations,
            gate_mode,
            *phase,
            integration,
        ),
        GatePurpose::Integrate { reservation_id, .. }
            if !contains_reservation(entering, *reservation_id) =>
        {
            return Ok((
                GateDecisionOutcome::NotEntering(*reservation_id),
                Vec::new(),
            ));
        },
        GatePurpose::Integrate {
            reservation_id,
            request,
            ..
        } => decide_integration(
            integration_constraint_projection.generation,
            *reservation_id,
            request,
            violations,
            gate_mode,
        ),
    }?;
    Ok((GateDecisionOutcome::Decided(decision), operations))
}

pub(super) fn newly_reachable_commits(
    repository_root: &Path,
    proposed_target_move: &ProposedTargetMove,
) -> Result<Vec<GitObjectId>, GitError> {
    let _step = GateStep::Reconciliation.enter();
    match &proposed_target_move.previous {
        PreviousTargetTip::Existing(previous) => {
            git::newly_reachable_commits(repository_root, previous, &proposed_target_move.proposed)
        },
        PreviousTargetTip::Absent => {
            git::reachable_commits(repository_root, &proposed_target_move.proposed)
        },
    }
}

fn blocking_reservations(
    repository_root: &Path,
    integration_constraint_projection: &IntegrationConstraintProjection,
    subject: ReservationId,
    holds: &[IntegrationHold],
) -> Result<Vec<IntegrationReservationFacts>, GateTransactionRejection> {
    let wire_ordered_reservation_ids = WireOrderedReservationIds::sorted_and_deduplicated(
        holds
            .iter()
            .map(|hold| match hold {
                IntegrationHold::OrderingEdge { predecessor, .. } => *predecessor,
                IntegrationHold::DeferredOverlap {
                    deferred, blocker, ..
                } if *deferred == subject => *blocker,
                IntegrationHold::DeferredOverlap { deferred, .. } => *deferred,
            })
            .collect(),
    );
    wire_ordered_reservation_ids
        .into_vec()
        .into_iter()
        .map(|blocker_id| {
            integration_constraint_projection
                .reservation(blocker_id)
                .cloned()
                .map_err(|fact| {
                    GateTransactionRejection::MissingConstraintFact(ReadinessError::at(
                        repository_root,
                        fact,
                    ))
                })
        })
        .collect()
}

fn decide_hook(
    events: &[JournalEvent],
    generation: ProjectionGeneration,
    violations: &[IntegrationViolation],
    gate_mode: GateMode,
    phase: ReferenceTransactionPhase,
    integration: HookMoveIntegration,
) -> Result<(GateDecision, Vec<JournalOperation>), GateTransactionRejection> {
    if violations.is_empty() {
        return Ok((GateDecision::Clear { generation }, Vec::new()));
    }
    match integration {
        HookMoveIntegration::AlreadyIntegratedUpstream => {
            return Ok((
                GateDecision::Observed {
                    generation,
                    violations: violations.to_vec(),
                },
                Vec::new(),
            ));
        },
        HookMoveIntegration::SubjectToGatePolicy => {},
    }
    let permits = permit::available_forced_integration_permits(events)
        .map_err(GateTransactionRejection::PermitReplay)?;
    let mut covered = Vec::new();
    let mut uncovered = Vec::new();
    for integration_violation in violations {
        let covering_permit = permits.iter().find(|permit| {
            permit.reservation_id == integration_violation.reservation.reservation_id
                && skipped_set_covers(&permit.skipped_holds, &integration_violation.holds)
        });
        if let Some(permit) = covering_permit {
            covered.push(permit);
        } else {
            uncovered.push(integration_violation.clone());
        }
    }
    if gate_mode.enforces() && !uncovered.is_empty() {
        return Ok((
            GateDecision::Blocked {
                generation,
                violations: uncovered,
            },
            Vec::new(),
        ));
    }
    let operations = match phase {
        ReferenceTransactionPhase::Committed => covered
            .into_iter()
            .flat_map(|permit| {
                [
                    JournalOperation::ConsumeForcedIntegrationPermit {
                        permit_id:      permit.permit_id,
                        reservation_id: permit.reservation_id,
                    },
                    JournalOperation::Bypass {
                        action:          BypassedAction::Integration,
                        cause:           BypassCause::ForcedIntegration {
                            permit_id: permit.permit_id,
                            reason:    permit.reason.clone(),
                        },
                        occurrence_time: BypassOccurrenceTime::EventRecordedAt,
                        recording:       BypassRecording::Direct,
                    },
                ]
            })
            .collect(),
        ReferenceTransactionPhase::Preparing
        | ReferenceTransactionPhase::Prepared
        | ReferenceTransactionPhase::Aborted
        | ReferenceTransactionPhase::Unrecognized => Vec::new(),
    };
    if uncovered.is_empty() {
        Ok((GateDecision::Forced { generation }, operations))
    } else {
        Ok((
            GateDecision::Observed {
                generation,
                violations: uncovered,
            },
            operations,
        ))
    }
}

fn decide_integration(
    generation: ProjectionGeneration,
    reservation_id: ReservationId,
    request: &IntegrationRequest,
    violations: Vec<IntegrationViolation>,
    gate_mode: GateMode,
) -> Result<(GateDecision, Vec<JournalOperation>), GateTransactionRejection> {
    match request {
        IntegrationRequest::ForceOnce(reason) => {
            let Some(integration_violation) = violations
                .iter()
                .find(|violation| violation.reservation.reservation_id == reservation_id)
            else {
                return Err(GateTransactionRejection::NoHoldToForce(reservation_id));
            };
            let observed_violations = violations
                .iter()
                .filter(|violation| violation.reservation.reservation_id != reservation_id)
                .cloned()
                .collect::<Vec<_>>();
            if gate_mode.enforces() && !observed_violations.is_empty() {
                return Ok((
                    GateDecision::Blocked {
                        generation,
                        violations,
                    },
                    Vec::new(),
                ));
            }
            let skipped_holds = skipped_holds(reservation_id, &integration_violation.holds)?;
            let permit_id = ForcedIntegrationPermitId::new();
            Ok((
                GateDecision::PermitIssued {
                    generation,
                    permit_id,
                    reservation_id,
                    skipped_holds: skipped_holds.clone(),
                    observed_violations,
                },
                vec![JournalOperation::ForcedIntegrationPermit {
                    permit_id,
                    reservation_id,
                    reason: reason.clone(),
                    skipped_holds,
                }],
            ))
        },
        IntegrationRequest::EnforceOrdering if !violations.is_empty() && gate_mode.enforces() => {
            Ok((
                GateDecision::Blocked {
                    generation,
                    violations,
                },
                Vec::new(),
            ))
        },
        IntegrationRequest::EnforceOrdering if !violations.is_empty() => Ok((
            GateDecision::Observed {
                generation,
                violations,
            },
            Vec::new(),
        )),
        IntegrationRequest::EnforceOrdering => Ok((GateDecision::Clear { generation }, Vec::new())),
    }
}

fn skipped_holds(
    reservation_id: ReservationId,
    holds: &[IntegrationHold],
) -> Result<SkippedIntegrationHoldSet, GateTransactionRejection> {
    let mut edges = Vec::new();
    let mut deferrals = Vec::new();
    for hold in holds {
        match hold {
            IntegrationHold::OrderingEdge {
                edge_id,
                predecessor,
                ..
            } => edges.push(SkippedOrderingEdge {
                edge_id:     *edge_id,
                predecessor: *predecessor,
            }),
            IntegrationHold::DeferredOverlap {
                declaration_event_id,
                deferred,
                blocker,
                ..
            } => deferrals.push(SkippedDeferral {
                declaration_event_id: *declaration_event_id,
                deferred:             *deferred,
                blocker:              *blocker,
            }),
        }
    }
    SkippedIntegrationHoldSet::new(edges, deferrals)
        .map_err(|_| GateTransactionRejection::NoHoldToForce(reservation_id))
}

fn skipped_set_covers(
    skipped_holds: &SkippedIntegrationHoldSet,
    holds: &[IntegrationHold],
) -> bool {
    let edge_ids = holds
        .iter()
        .filter_map(|hold| match hold {
            IntegrationHold::OrderingEdge { edge_id, .. } => Some(*edge_id),
            IntegrationHold::DeferredOverlap { .. } => None,
        })
        .collect::<Vec<_>>();
    let deferral_event_ids = holds
        .iter()
        .filter_map(|hold| match hold {
            IntegrationHold::DeferredOverlap {
                declaration_event_id,
                ..
            } => Some(*declaration_event_id),
            IntegrationHold::OrderingEdge { .. } => None,
        })
        .collect::<Vec<_>>();
    skipped_holds.covers(&edge_ids, &deferral_event_ids)
}

impl GatePurpose {
    pub(super) fn identity_validation(
        &self,
    ) -> Result<CoordinationIdentityValidationContext, GateError> {
        match self {
            Self::Hook {
                issuing_directory, ..
            } => {
                let worktree_context = WorktreeContext::discover(issuing_directory)?;
                let resolved_edit_authorization = ledger::resolve_identity(&worktree_context)?;
                Ok(CoordinationIdentityValidationContext::for_git_gate(
                    resolved_edit_authorization,
                    &worktree_context,
                    RunnableRecoveryCommandLine::clear_session_mapping(),
                    RunnableRecoveryCommandLine::board(),
                ))
            },
            Self::Integrate {
                identity_validation,
                ..
            } => Ok(identity_validation.as_ref().clone()),
        }
    }

    fn coordination_run_id(
        &self,
        identity_validation: &CoordinationIdentityValidationContext,
    ) -> CoordinationRunId {
        match self {
            Self::Hook { .. } => CoordinationRunId::new(),
            Self::Integrate { .. } => {
                identity_validation
                    .resolved_edit_authorization()
                    .coordination_run_id
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::sync::Once;

    use super::GateError;
    use super::GatePreparationRejection;
    use super::GatePurpose;
    use super::ReferenceTransactionPhase;
    use super::skipped_holds;
    use crate::config::BerthConfig;
    use crate::git::RepositorySnapshot;
    use crate::ids::ReservationId;
    use crate::ledger;
    use crate::ledger::Ledger;
    use crate::pass_times::PassTimes;
    use crate::reconcile::GateReconciliationError;
    use crate::reconcile::ReconcileError;

    #[test]
    fn gate_records_a_lost_race_when_the_journal_changes() -> Result<(), Box<dyn Error>> {
        let directory = ledger::scratch_repository();
        let root = directory.path();
        Ledger::initialize(root)?;
        let repository = RepositorySnapshot::discover(root)?;
        let purpose = GatePurpose::Hook {
            phase:             ReferenceTransactionPhase::Prepared,
            issuing_directory: root.to_owned(),
        };
        let journal = repository.context().journal_path();
        let replacement = Once::new();
        PassTimes::enable();
        let result =
            super::evaluate_updates(&repository, &BerthConfig::default(), &purpose, |_, _| {
                replacement.call_once(|| ledger::replace_journal(&journal));
                Err(GatePreparationRejection::NoGatedUpdate(()))
            })?;
        assert!(matches!(result, Err(())));
        let record = serde_json::to_value(PassTimes::snapshot())?;
        let passes = record["passes"].as_array().ok_or("missing passes")?;
        assert_eq!(passes.len(), 2);
        assert_eq!(passes[0]["reason"], "First");
        assert_eq!(passes[1]["reason"], "LostRace");
        Ok(())
    }

    #[test]
    fn gate_protects_batch_heads_before_a_failed_replay_append()
    -> Result<(), Box<dyn std::error::Error>> {
        super::Ledger::check_failed_batch_heads(|root, tip| {
            let repository = super::RepositorySnapshot::discover(root)?;
            let config = super::BerthConfig::default();
            let target = config.repository_trunk()?;
            let purpose = super::GatePurpose::Hook {
                phase:             super::ReferenceTransactionPhase::Prepared,
                issuing_directory: root.to_owned(),
            };
            let result = super::evaluate_updates::<()>(&repository, &config, &purpose, |_, _| {
                Ok(super::ProposedTargetMove {
                    target:   target.clone(),
                    previous: super::PreviousTargetTip::Absent,
                    proposed: tip.clone(),
                })
            });
            assert!(matches!(
                result,
                Err(GateError::Reconciliation(ReconcileError::Replay(..)))
            ));
            Ok(())
        })
    }

    #[test]
    fn empty_forced_integration_holds_name_the_reservation() {
        let reservation = ReservationId::new();
        let result = skipped_holds(reservation, &[]).map_err(GateError::from);
        assert!(matches!(
            result,
            Err(ref error) if error.to_string() == format!("reservation {reservation} has no integration hold to force")
        ));
    }

    #[test]
    fn gate_retries_rejected_subjects_and_reports_persistent_contention() {
        let id = ReservationId::new();
        let mut attempts = 0;
        let result = super::retry_rewrite_reconciliation::<()>(|| {
            attempts += 1;
            Err(GateError::Planning(
                GateReconciliationError::RewriteSubjectChanged(id),
            ))
        });
        assert_eq!(attempts, 3);
        assert!(matches!(
            result,
            Err(GateError::RewriteSubjectChanged(changed)) if changed == id
        ));

        attempts = 0;
        let result = super::retry_rewrite_reconciliation(|| {
            attempts += 1;
            if attempts == 1 {
                Err(GateError::Planning(
                    GateReconciliationError::RewriteSubjectChanged(id),
                ))
            } else {
                Ok(())
            }
        });
        assert!(result.is_ok());
        assert_eq!(attempts, 2);
    }

    #[test]
    fn gate_never_retries_a_committed_action_failure() {
        let mut attempts = 0;
        let result = super::retry_rewrite_reconciliation::<()>(|| {
            attempts += 1;
            Err(GateError::Reconciliation(
                ReconcileError::RewriteSubjectChanged(ReservationId::new()),
            ))
        });
        assert_eq!(attempts, 1);
        assert!(matches!(result, Err(GateError::Reconciliation(_))));
    }
}
