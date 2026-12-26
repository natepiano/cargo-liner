//! Stateful target integration through the same locked decision as the git hook.

use std::path::Path;
use std::path::PathBuf;

use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::coordination_identity::RecoveryCommandLine;
use crate::gate;
use crate::gate::GateDecision;
use crate::gate::GateError;
use crate::gate::IntegrationRequest;
use crate::git;
use crate::git::GitError;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger;
use crate::ledger::IntegrationTarget;
use crate::ledger::Ledger;
use crate::ledger::LedgerError;
use crate::ledger::LedgerTransactionError;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::IntegratedGateOutcome;
use crate::output::IntegrationPayload;
use crate::output::OutputEnvelope;
use crate::reconcile::ReconcileError;

/// One reservation and its inseparable normal-or-forced integration policy.
pub(crate) struct IntegrateRequest {
    /// The reservation whose current protected work should enter its judging branch.
    pub(crate) reservation_id: ReservationId,
    /// Whether ordinary policy applies or one forced permit must be issued.
    pub(crate) integration:    IntegrationRequest,
}

/// Reconcile, decide, and atomically update the judging branch when policy permits it.
pub(crate) fn execute(
    integrate_request: IntegrateRequest,
    recovery_command_line: &RecoveryCommandLine,
) -> OutputEnvelope {
    let (invocation_directory, repository_root) = match integration_directories() {
        Ok(directories) => directories,
        Err(output_envelope) => return *output_envelope,
    };
    let configuration = match read_integration_configuration(&repository_root) {
        Ok(configuration) => configuration,
        Err(output_envelope) => return *output_envelope,
    };
    let target = match integration_target(
        &repository_root,
        &configuration,
        integrate_request.reservation_id,
    ) {
        Ok(target) => target,
        Err(output) => return *output,
    };
    execute_for_target(
        integrate_request,
        recovery_command_line,
        &invocation_directory,
        &repository_root,
        target,
    )
}

fn execute_for_target(
    integrate_request: IntegrateRequest,
    recovery_command_line: &RecoveryCommandLine,
    invocation_directory: &Path,
    repository_root: &Path,
    target: IntegrationTarget,
) -> OutputEnvelope {
    let repository = match RepositorySnapshot::discover(repository_root) {
        Ok(repository) => repository,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Integrate, &error);
        },
    };
    let (previous, proposed) = match integration_tips(&repository, &target) {
        Ok(tips) => tips,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Integrate, &error);
        },
    };
    let result = match gate::evaluate_integration(
        invocation_directory,
        integrate_request.reservation_id,
        integrate_request.integration,
        target.clone(),
        previous.clone(),
        proposed.clone(),
        recovery_command_line,
    ) {
        Ok(Enrollment::Enrolled(result)) => result,
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => {
            return OutputEnvelope::unconfigured(
                CommandVerb::Integrate,
                &expected_configuration_path,
            );
        },
        Err(error) => {
            let journal = repository.context().journal_path();
            return gate_error(integrate_request.reservation_id, &journal, error);
        },
    };
    let (generation, gate) = match result.decision {
        GateDecision::Blocked {
            generation,
            violations,
        } => {
            return OutputEnvelope::integration_blocked(
                integrate_request.reservation_id,
                &target,
                generation,
                violations,
            )
            .with_alerts(result.alerts);
        },
        GateDecision::Clear { generation } | GateDecision::Forced { generation, .. } => {
            (generation, IntegratedGateOutcome::Clear)
        },
        GateDecision::Observed {
            generation,
            violations,
        } => (generation, IntegratedGateOutcome::Observed { violations }),
        GateDecision::PermitIssued {
            generation,
            permit_id,
            reservation_id,
            skipped_holds,
            observed_violations,
        } => (
            {
                debug_assert_eq!(reservation_id, integrate_request.reservation_id);
                generation
            },
            IntegratedGateOutcome::Forced {
                permit_id,
                skipped_holds,
                observed_violations,
            },
        ),
    };
    if let Err(error) =
        git::update_local_branch(repository_root, target.short_name(), &proposed, &previous)
    {
        return OutputEnvelope::ledger_unreadable(
            CommandVerb::Integrate,
            &crate::ledger::ReferenceError::new(
                "update the validated integration branch",
                repository_root,
                target.reference().to_string(),
                error,
            ),
        )
        .with_alerts(result.alerts);
    }
    OutputEnvelope::integrated(IntegrationPayload::Integrated {
        reservation_id: integrate_request.reservation_id,
        target,
        previous,
        proposed,
        generation,
        gate,
    })
    .with_alerts(result.alerts)
}

fn integration_tips(
    repository: &RepositorySnapshot,
    target: &IntegrationTarget,
) -> Result<(GitObjectId, GitObjectId), GitError> {
    let previous = git::branch_object_id(&repository.object_reader(), target.short_name())?;
    let proposed = repository.head_object_id()?.clone();
    Ok((previous, proposed))
}

fn integration_target(
    repository_root: &Path,
    configuration: &BerthConfig,
    reservation_id: ReservationId,
) -> Result<IntegrationTarget, Box<OutputEnvelope>> {
    let trunk = configuration.repository_trunk().map_err(|error| {
        Box::new(OutputEnvelope::invalid_input(
            CommandVerb::Integrate,
            &error,
        ))
    })?;
    let ledger = Ledger::open(repository_root)
        .map_err(|error| Box::new(OutputEnvelope::ledger_error(CommandVerb::Integrate, &error)))?;
    let reservations = ledger
        .read_validated_journal()
        .map_err(|error| Box::new(OutputEnvelope::ledger_error(CommandVerb::Integrate, &error)))?
        .into_reservations()
        .map_err(|error| {
            Box::new(OutputEnvelope::replay_failure(
                CommandVerb::Integrate,
                ledger.journal_path(),
                &error,
            ))
        })?;
    let recorded = reservations
        .target_of(reservation_id, &trunk)
        .map_err(|error| {
            Box::new(OutputEnvelope::replay_failure(
                CommandVerb::Integrate,
                ledger.journal_path(),
                &error,
            ))
        })?;
    let judging = recorded
        .judging_branch(repository_root, &trunk)
        .map_err(|error| {
            Box::new(OutputEnvelope::ledger_unreadable(
                CommandVerb::Integrate,
                &error,
            ))
        })?;
    Ok(judging.target().clone())
}

/// Resolve the issuing directory and its repository without losing either identity.
fn integration_directories() -> Result<(PathBuf, PathBuf), Box<OutputEnvelope>> {
    let invocation_directory = ledger::current_directory().map_err(|error| {
        Box::new(OutputEnvelope::ledger_unreadable(
            CommandVerb::Integrate,
            &error,
        ))
    })?;
    let repository_root = RepositorySnapshot::discover(&invocation_directory)
        .map(|snapshot| snapshot.repository_root().to_path_buf())
        .map_err(|error| {
            Box::new(OutputEnvelope::ledger_unreadable(
                CommandVerb::Integrate,
                &error,
            ))
        })?;
    Ok((invocation_directory, repository_root))
}

/// Read enrolled integration policy or build the exact fact-free failure response.
fn read_integration_configuration(
    repository_root: &Path,
) -> Result<BerthConfig, Box<OutputEnvelope>> {
    let worktree_context = WorktreeContext::discover(repository_root)
        .map_err(|error| Box::new(OutputEnvelope::ledger_error(CommandVerb::Integrate, &error)))?;
    match BerthConfig::read(&worktree_context.configuration_lookup()) {
        Ok(Enrollment::Enrolled(berth_config)) => Ok(berth_config),
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => Err(Box::new(OutputEnvelope::unconfigured(
            CommandVerb::Integrate,
            &expected_configuration_path,
        ))),
        Err(error) => Err(Box::new(OutputEnvelope::ledger_error(
            CommandVerb::Integrate,
            &LedgerError::Config(error),
        ))),
    }
}

fn gate_error(reservation_id: ReservationId, path: &Path, error: GateError) -> OutputEnvelope {
    match error {
        GateError::Transaction(error @ LedgerTransactionError::LockContention(_)) => {
            OutputEnvelope::contention(
                CommandVerb::Integrate,
                &format!(
                    "{error} No integration decision was made. Run cargo-berth integrate {reservation_id} again."
                ),
            )
        },
        GateError::RewriteSubjectChanged(_) => OutputEnvelope::contention(
            CommandVerb::Integrate,
            &format!(
                "Integration with journal {}: {error} Run cargo-berth integrate {reservation_id} again.",
                path.display()
            ),
        ),
        GateError::Transaction(error) => {
            OutputEnvelope::transaction_error(CommandVerb::Integrate, &error)
        },
        GateError::CoordinationIdentity(rejection) => {
            OutputEnvelope::integration_rejected(reservation_id, rejection)
        },
        GateError::ReservationNotEntering(..) | GateError::NoHoldToForce(_) => {
            let output = OutputEnvelope::invalid_with_recovery(
                CommandVerb::Integrate,
                &format!(
                    "Integration with journal {}: {error}. Run `cargo-berth board --reservation {reservation_id} --json` to inspect the target and holds.",
                    path.display()
                ),
            );
            if let GateError::ReservationNotEntering(_, maintenance) = error {
                return output.with_retention_maintenance(&maintenance);
            }
            output
        },
        GateError::HookReportedNoIssuingDirectory(_) => OutputEnvelope::invalid_with_recovery(
            CommandVerb::Integrate,
            &format!("{error}. Run `cargo-berth init` to reinstall the hook."),
        ),
        GateError::Config(error) => {
            OutputEnvelope::ledger_error(CommandVerb::Integrate, &LedgerError::Config(error))
        },
        GateError::Ledger(error) => OutputEnvelope::ledger_error(CommandVerb::Integrate, &error),
        // Integration reports these prerequisite failures as unreadable ledger errors.
        GateError::Reconciliation(
            ReconcileError::RewriteSubjectChanged(_)
            | ReconcileError::Ledger(_)
            | ReconcileError::Transaction(
                LedgerTransactionError::LockContention(_)
                | LedgerTransactionError::CorrectableInput(_)
                | LedgerTransactionError::LedgerUnreadable(_),
            ),
        )
        | GateError::Planning(_)
        | GateError::MissingConstraintFact(_)
        | GateError::UnsupportedSymbolicTargetUpdate(_)
        | GateError::MultipleGatedReferences(_)
        | GateError::Git(_) => OutputEnvelope::ledger_unreadable(CommandVerb::Integrate, &error),
        GateError::Reconciliation(error) => error.into_output(CommandVerb::Integrate),
        GateError::PermitReplay(error) => {
            OutputEnvelope::forced_integration_permit_replay_failure(path, &error)
        },
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::path::Path;

    use super::GateError;
    use super::LedgerTransactionError;
    use super::ReconcileError;
    use super::ReservationId;
    use super::gate_error;
    use crate::gate::permit::ForcedIntegrationPermitReplayError;
    use crate::git::RetentionMaintenance;
    use crate::ids::ForcedIntegrationPermitId;
    use crate::reservation::ReservationReplayError;

    #[test]
    fn integration_names_the_changed_reservation_and_retries_the_requested_one() {
        let requested = ReservationId::new();
        let changed = ReservationId::new();
        let output = gate_error(
            requested,
            Path::new("/ledger/journal.ndjson"),
            GateError::RewriteSubjectChanged(changed),
        );
        let value = serde_json::to_value(output).expect("integration response should serialize");
        assert_eq!(value["status"], "contention");
        assert_eq!(
            value["message"],
            format!(
                "Integration with journal /ledger/journal.ndjson: Reservation {changed} changed during rewrite acceptance. No integration decision was made. Run cargo-berth integrate {requested} again."
            )
        );
    }

    #[test]
    fn integration_refusals_name_the_journal_and_reservation()
    -> Result<(), Box<dyn std::error::Error>> {
        let id = ReservationId::new();
        for (error, reason) in [
            (
                GateError::ReservationNotEntering(id, RetentionMaintenance::Completed),
                "is not newly reachable in the proposed target update",
            ),
            (
                GateError::NoHoldToForce(id),
                "has no integration hold to force",
            ),
        ] {
            let output = gate_error(id, Path::new("/ledger/journal"), error);
            assert_eq!(
                serde_json::to_value(output)?["message"],
                format!(
                    "Integration with journal /ledger/journal: reservation {id} {reason}. Run `cargo-berth board --reservation {id} --json` to inspect the target and holds."
                )
            );
        }
        Ok(())
    }

    #[test]
    fn integration_timeout_names_the_lock() {
        let id = ReservationId::new();
        let failure = LedgerTransactionError::LockContention("/ledger/mutation.lock".into());
        let output = gate_error(
            id,
            Path::new("/ledger/journal.ndjson"),
            GateError::Transaction(failure),
        );
        let value = serde_json::to_value(output).expect("integration response should serialize");
        assert_eq!(
            value["message"],
            format!(
                "Timed out waiting for the ledger lock at /ledger/mutation.lock. Another cargo-berth operation is still running. Please wait for it to finish, then retry. No integration decision was made. Run cargo-berth integrate {id} again."
            )
        );
    }

    #[test]
    fn integration_preserves_a_proposed_cycle_during_reconciliation() {
        let before = ReservationId::new();
        let after = ReservationId::new();
        let failure = LedgerTransactionError::ProposedOrderingCycle(before, after);
        let output = gate_error(
            before,
            Path::new("/ledger/journal.ndjson"),
            GateError::Reconciliation(ReconcileError::Transaction(failure)),
        );
        let value = serde_json::to_value(output).expect("integration response should serialize");
        assert_eq!(value["status"], "ordering_cycle");
        assert_eq!(value["exit_code"], 2);
        assert_eq!(
            value["message"],
            format!(
                "proposed ordering edge {before} -> {after} creates a cycle. Run `cargo-berth board --json` to inspect the reservations and their order."
            )
        );
        assert_eq!(value["payload"]["kind"], "no_facts");
    }

    #[test]
    fn integration_keeps_a_reconciliation_lock_failure_separate_from_a_gate_timeout() {
        let failure = LedgerTransactionError::LockContention("/ledger/mutation.lock".into());
        let message = format!(
            "cargo-berth integrate failed. {failure} After the lock clears, run `cargo-berth board --json` to check the ledger."
        );
        let output = gate_error(
            ReservationId::new(),
            Path::new("/ledger/journal.ndjson"),
            GateError::Reconciliation(ReconcileError::Transaction(failure)),
        );
        let value = serde_json::to_value(output).expect("integration response should serialize");
        assert_eq!(value["status"], "ledger_unreadable");
        assert_eq!(value["exit_code"], 4);
        assert_eq!(value["message"], message);
    }

    #[test]
    fn reconciliation_replay_error_preserves_reason_and_subject() {
        let reservation_id = ReservationId::new();
        let output_envelope = gate_error(
            reservation_id,
            Path::new("/ledger/journal.ndjson"),
            GateError::Reconciliation(ReconcileError::Replay(
                "/ledger/journal.ndjson".into(),
                ReservationReplayError::UnknownReservation(reservation_id),
            )),
        );
        let value =
            serde_json::to_value(output_envelope).expect("integration response should serialize");
        assert_eq!(value["payload"]["kind"], "replay_failure");
        assert_eq!(
            value["message"],
            format!(
                "reservation replay failed for /ledger/journal.ndjson: journal operation names unknown reservation {reservation_id}. Review the journal. If the retained order is invalid and you can discard it, run `cargo-berth init --reinitialize-after-review --json`."
            )
        );
        assert_eq!(value["payload"]["data"]["reason"], "unknown_reservation");
        assert_eq!(value["payload"]["data"]["subject"]["kind"], "reservation");
        assert_eq!(
            value["payload"]["data"]["subject"]["id"],
            reservation_id.to_string()
        );
    }

    #[test]
    fn permit_replay_error_preserves_reason_and_subject() {
        let reservation_id = ReservationId::new();
        let permit_id = ForcedIntegrationPermitId::new();
        let output_envelope = gate_error(
            reservation_id,
            Path::new("/ledger/journal.ndjson"),
            GateError::PermitReplay(ForcedIntegrationPermitReplayError::UnknownPermit(permit_id)),
        );
        let value =
            serde_json::to_value(output_envelope).expect("integration response should serialize");
        assert_eq!(value["payload"]["kind"], "replay_failure");
        assert_eq!(
            value["message"],
            format!(
                "forced-integration permit replay failed for /ledger/journal.ndjson: forced-integration permit {permit_id} was consumed before it was issued. Review the journal. If the retained order is invalid and you can discard it, run `cargo-berth init --reinitialize-after-review --json`."
            )
        );
        assert_eq!(value["payload"]["data"]["reason"], "unknown_permit");
        assert_eq!(
            value["payload"]["data"]["subject"]["kind"],
            "forced_integration_permit"
        );
        assert_eq!(
            value["payload"]["data"]["subject"]["id"],
            permit_id.to_string()
        );
    }
}
