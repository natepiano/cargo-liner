//! Replace a live reservation's durable integration branch.

use super::claim;
use crate::config::Enrollment;
use crate::ids::ReservationId;
use crate::ledger;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalOperation;
use crate::ledger::Ledger;
use crate::ledger::LedgerTransactionOutcome;
use crate::ledger::TargetRefusal;
use crate::ledger::TargetSource;
use crate::ledger::TransactionValidation;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::OutputEnvelope;
use crate::output::TargetView;
use crate::reconcile;
use crate::reconcile::ReconciliationReport;
use crate::reconcile::RecoveredBypassReporting;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationReplayError;

enum RetargetRejection {
    InvalidInput(String),
    InvalidTarget(TargetRefusal),
    Replay(ReservationReplayError),
}

/// Reconcile and append a replacement target for one unreleased reservation.
pub(crate) fn execute(reservation_id: ReservationId, target_argument: &str) -> OutputEnvelope {
    let invocation_directory = match ledger::current_directory() {
        Ok(directory) => directory,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Retarget, &error);
        },
    };
    let mut report =
        match reconcile::reconcile(&invocation_directory, RecoveredBypassReporting::Defer) {
            Ok(Enrollment::Enrolled(report)) => report,
            Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            }) => {
                return OutputEnvelope::unconfigured(
                    CommandVerb::Retarget,
                    &expected_configuration_path,
                );
            },
            Err(error) => return error.into_output(CommandVerb::Retarget),
        };
    let response = execute_after_reconciliation(reservation_id, target_argument, &mut report);
    report.into_output(response)
}

fn execute_after_reconciliation(
    reservation_id: ReservationId,
    target_argument: &str,
    report: &mut ReconciliationReport,
) -> OutputEnvelope {
    let target = match IntegrationTarget::from_branch_argument(target_argument) {
        Ok(target) => target,
        Err(reason) => {
            return OutputEnvelope::invalid_with_recovery(
                CommandVerb::Retarget,
                &TargetRefusal::invalid_argument(reason).message(),
            );
        },
    };
    let invocation_directory = match ledger::current_directory() {
        Ok(directory) => directory,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Retarget, &error);
        },
    };
    let context = match WorktreeContext::discover(&invocation_directory) {
        Ok(context) => context,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Retarget, &error);
        },
    };
    let Ok(target_commit) = claim::read_reference(&context, target.reference().as_str()) else {
        return OutputEnvelope::invalid_with_recovery(
            CommandVerb::Retarget,
            &TargetRefusal::unresolved(target_argument).message(),
        );
    };
    let actor = match ledger::resolve_identity(&context) {
        Ok(actor) => actor,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Retarget, &error);
        },
    };
    let ledger = match Ledger::open_from_discovered_worktree(&context) {
        Ok(ledger) => ledger,
        Err(error) => return OutputEnvelope::ledger_error(CommandVerb::Retarget, &error),
    };
    let outcome = ledger.transact(actor.worktree_id, actor.coordination_run_id, |state| {
        let reservations = match state.reservations() {
            Ok(reservations) => reservations,
            Err(error) => return TransactionValidation::Reject(RetargetRejection::Replay(error)),
        };
        let Ok(reservation) = reservations.reservation(reservation_id) else {
            return TransactionValidation::Reject(RetargetRejection::InvalidInput(format!(
                "reservation {reservation_id} does not exist"
            )));
        };
        if matches!(
            reservation.lifecycle(),
            ReservationLifecycle::Released { .. }
        ) {
            return TransactionValidation::Reject(RetargetRejection::InvalidInput(format!(
                "reservation {reservation_id} is released"
            )));
        }
        if let ClaimHeadSnapshot::Branch { full_ref, .. } = reservation.head_snapshot()
            && full_ref == target.reference()
        {
            return TransactionValidation::Reject(RetargetRejection::InvalidTarget(
                TargetRefusal::own_branch(target_argument),
            ));
        }
        TransactionValidation::Append(Box::new(JournalOperation::Retarget {
            reservation_id,
            target: target.clone(),
            source: TargetSource::ClaimArgument,
            target_commit: target_commit.clone(),
        }))
    });
    match outcome {
        Ok(LedgerTransactionOutcome::Appended { .. }) => {
            let snapshot = &report.repository_snapshot;
            let previous = snapshot.recorded_target(reservation_id);
            let observation = snapshot.holder_extent_target(reservation_id);
            report.alerts.retain_mut(|alert| {
                alert.retain_after_retarget(reservation_id, previous, observation, &target)
            });
            OutputEnvelope::retargeted(
                reservation_id,
                TargetView::retargeted(&target, &target_commit),
            )
        },
        Ok(LedgerTransactionOutcome::Rejected(RetargetRejection::InvalidInput(error))) => {
            OutputEnvelope::invalid_input(CommandVerb::Retarget, &error)
        },
        Ok(LedgerTransactionOutcome::Rejected(RetargetRejection::InvalidTarget(refusal))) => {
            OutputEnvelope::invalid_with_recovery(CommandVerb::Retarget, &refusal.message())
        },
        Ok(LedgerTransactionOutcome::Rejected(RetargetRejection::Replay(error))) => {
            OutputEnvelope::replay_failure(CommandVerb::Retarget, ledger.journal_path(), &error)
        },
        Err(error) => OutputEnvelope::transaction_error(CommandVerb::Retarget, &error),
    }
}
