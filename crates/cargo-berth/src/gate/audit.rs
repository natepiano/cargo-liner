//! Auditing the forced integration permits a committed target move consumed.

use std::path::Path;

use super::decision;
use super::decision::EnteringReservation;
use super::decision::GatePurpose;
use super::decision::HookMoveIntegration;
use super::error::GateError;
use super::error::GateTransactionRejection;
use super::reference_transaction::ProposedTargetMove;
use super::reference_transaction::ReferenceTransactionPhase;
use crate::config::BerthConfig;
use crate::config::GateMode;
use crate::edge::IntegrationConstraintProjection;
use crate::ids::CoordinationRunId;
use crate::ledger;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerReconciliationOutcome;
use crate::ledger::ReconciliationValidation;
use crate::ledger::WorktreeContext;
use crate::pass_times::DecisionTime;
use crate::reconcile;
use crate::reconcile::GateReconciliationPurpose;
use crate::reconcile::PreparedCommittedHookReconciliation;

pub(super) fn commit_forced_permit_audits(
    worktree_context: &WorktreeContext,
    berth_config: &BerthConfig,
    update: &ProposedTargetMove,
    issuing_directory: &Path,
) -> Result<(), GateError> {
    let root = worktree_context.repository_root();
    let purpose = GatePurpose::Hook {
        phase:             ReferenceTransactionPhase::Committed,
        issuing_directory: issuing_directory.to_path_buf(),
    };
    purpose.identity_validation()?;
    let ledger = Ledger::open_without_compaction(worktree_context)?;
    let repository_trunk = berth_config
        .repository_trunk()
        .map_err(GateError::invalid_trunk)?;
    let ledger_repository = ledger.repository_identity()?;
    let journal_mutation_actor = ledger::resolve_identity(worktree_context)?
        .journal_mutation_actor_for(CoordinationRunId::new());
    let repository = crate::git::RepositorySnapshot::new(worktree_context.clone());
    let integration =
        decision::hook_move_integration(&repository, update, &repository_trunk, &purpose)
            .map_err(GateError::Git)?;
    decision::retry_rewrite_reconciliation(|| {
        let outcome = ledger
            .transact_reconciliation(
                journal_mutation_actor.worktree_id,
                journal_mutation_actor.coordination_run_id,
                |state| {
                    let _time = DecisionTime::start();
                    let observation =
                        reconcile::GenerationBoundReconciliation::new(state, &repository);
                    let state = observation.state();
                    let prepared = match decision::prepare_gate_reconciliation(
                        &observation,
                        &ledger,
                        ledger_repository,
                        berth_config,
                        update,
                        GateReconciliationPurpose::CommittedAudit,
                    ) {
                        Ok(prepared) => prepared,
                        Err(error) => return ReconciliationValidation::Reject(error),
                    };
                    let newly_reachable = match decision::newly_reachable_commits(root, update) {
                        Ok(newly_reachable) => newly_reachable,
                        Err(error) => {
                            return ReconciliationValidation::Reject(
                                GateTransactionRejection::Git(error),
                            );
                        },
                    };
                    let entering = decision::entering_reservations(
                        &prepared,
                        &newly_reachable,
                        &update.target,
                        &repository_trunk,
                    );
                    let operations = match permit_operations(
                        root,
                        state.coordination_events(),
                        prepared.constraints(),
                        &entering,
                        &purpose,
                        berth_config.gate_mode,
                        integration,
                    ) {
                        Ok(operations) => operations,
                        Err(error) => return ReconciliationValidation::Reject(error),
                    };
                    let PreparedCommittedHookReconciliation {
                        operations,
                        cover_actors,
                        action,
                    } = match prepared.into_committed_hook_action(operations) {
                        Ok(prepared) => prepared,
                        Err(error) => {
                            return ReconciliationValidation::Reject(
                                GateTransactionRejection::Git(error),
                            );
                        },
                    };
                    ReconciliationValidation::Apply {
                        operations,
                        cover_actors,
                        recoverable_operations: Vec::new(),
                        action,
                    }
                },
                reconcile::CommittedHookReconciliationAction::commit,
            )
            .map_err(|error| match error {
                LedgerCommittedActionError::Transaction(error) => GateError::Transaction(error),
                LedgerCommittedActionError::Action(error) => GateError::Reconciliation(error),
            })?;
        match outcome {
            LedgerReconciliationOutcome::Appended {
                output: maintenance,
                ..
            } => {
                maintenance.report();
                Ok(())
            },
            LedgerReconciliationOutcome::Rejected(rejection) => Err(rejection.into()),
        }
    })
}

/// Record each force permit that the update used. The audit decides each reservation alone, so an
/// uncovered hold of one reservation does not stop the record of another.
fn permit_operations(
    root: &Path,
    events: &[JournalEvent],
    constraints: &IntegrationConstraintProjection,
    entering: &[EnteringReservation],
    purpose: &GatePurpose,
    gate_mode: GateMode,
    integration: HookMoveIntegration,
) -> Result<Vec<JournalOperation>, GateTransactionRejection> {
    let mut operations = Vec::new();
    for entering in entering.chunks(1) {
        let (_, decided) = decision::decide(
            root,
            events,
            constraints,
            entering,
            purpose,
            gate_mode,
            integration,
        )?;
        operations.extend(decided);
    }
    Ok(operations)
}
