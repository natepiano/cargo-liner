//! Locked declaration of one ordering edge between two reservations.
//!
//! A pending deferral between the pair is resolved into the edge. Without one, any two live
//! reservations can be ordered, whether an `Override` answer joins them or no answer does.

use std::cell::RefCell;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::PathBuf;

use crate::config::BerthConfig;
use crate::config::ConfigError;
use crate::config::Enrollment;
use crate::coordination_identity;
use crate::coordination_identity::CoordinationIdentityRejection;
use crate::coordination_identity::CoordinationIdentityValidationContext;
use crate::coordination_identity::CoordinationIdentityValidationError;
use crate::coordination_identity::RecoveryCommandLine;
use crate::edge::EdgeDeclarationRejection;
use crate::edge::MissingReadinessFact;
use crate::edge::OrderingEdge;
use crate::edge::OrderingReason;
use crate::edge::PreparedOrderingEdge;
use crate::edge::ReadinessError;
use crate::edge::RepositorySnapshot;
use crate::ids::ReservationId;
use crate::ledger;
use crate::ledger::Ledger;
use crate::ledger::LedgerError;
use crate::ledger::LedgerTransactionError;
use crate::ledger::LedgerTransactionOutcome;
use crate::ledger::TransactionValidation;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::OutputEnvelope;
use crate::output::SequenceRejectionKind;
use crate::reconcile;
use crate::reservation::ReservationReplayError;

/// A parsed request to order two reservations.
pub(crate) struct SequenceRequest {
    /// The reservation whose protected work must be incorporated first.
    pub(crate) first:  ReservationId,
    /// The reservation held until it incorporates `first`.
    pub(crate) then:   ReservationId,
    /// Why the user selected this order.
    pub(crate) reason: OrderingReason,
}

/// Execute one stateful edge declaration and attach preceding reconciliation alerts.
pub(crate) fn execute(
    sequence_request: &SequenceRequest,
    recovery_command_line: &RecoveryCommandLine,
) -> OutputEnvelope {
    let invocation_directory = match ledger::current_directory() {
        Ok(invocation_directory) => invocation_directory,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Sequence, &error);
        },
    };
    let reconciliation_report = match reconcile::reconcile_for_sequence(
        &invocation_directory,
        sequence_request.first,
        sequence_request.then,
    ) {
        Ok(Enrollment::Enrolled(reconciliation_report)) => reconciliation_report,
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => {
            return OutputEnvelope::unconfigured(
                CommandVerb::Sequence,
                &expected_configuration_path,
            );
        },
        Err(error) => return error.into_output(CommandVerb::Sequence),
    };
    let output_envelope = match execute_sequence(
        sequence_request,
        recovery_command_line,
        &reconciliation_report.repository_snapshot,
    ) {
        Ok(Enrollment::Enrolled(edge)) => {
            match edge.readiness(&reconciliation_report.repository_snapshot) {
                Ok(readiness) => OutputEnvelope::sequenced(edge, readiness),
                Err(error) => OutputEnvelope::ledger_unreadable(CommandVerb::Sequence, &error),
            }
        },
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => OutputEnvelope::unconfigured(CommandVerb::Sequence, &expected_configuration_path),
        Err(SequenceError::Rejected(SequenceRejection::Declaration(rejection))) => {
            match rejection {
                EdgeDeclarationRejection::Cycle(cycle) => {
                    let mut output = OutputEnvelope::sequence_rejected(
                        sequence_request.first,
                        sequence_request.then,
                        SequenceRejectionKind::Cycle,
                    );
                    output.describe_ordering_cycle(&cycle);
                    output
                },
                rejection => OutputEnvelope::sequence_rejected(
                    sequence_request.first,
                    sequence_request.then,
                    SequenceRejectionKind::from(rejection),
                ),
            }
        },
        Err(SequenceError::Rejected(SequenceRejection::EdgeLimitReached(maximum))) => {
            OutputEnvelope::sequence_rejected(
                sequence_request.first,
                sequence_request.then,
                SequenceRejectionKind::OrderingEdgeLimitReached { maximum },
            )
        },
        Err(SequenceError::Rejected(SequenceRejection::CoordinationIdentity(rejection))) => {
            OutputEnvelope::coordination_identity_rejected(CommandVerb::Sequence, rejection)
        },
        Err(SequenceError::Rejected(SequenceRejection::ReservationReplay(path, error))) => {
            OutputEnvelope::replay_failure(CommandVerb::Sequence, &path, &error)
        },
        Err(SequenceError::Transaction(error)) => {
            OutputEnvelope::transaction_error(CommandVerb::Sequence, &error)
        },
        Err(SequenceError::Ledger(error)) => {
            OutputEnvelope::ledger_error(CommandVerb::Sequence, &error)
        },
        Err(SequenceError::Config(error)) => {
            OutputEnvelope::ledger_error(CommandVerb::Sequence, &LedgerError::Config(error))
        },
        Err(error) => OutputEnvelope::ledger_unreadable(CommandVerb::Sequence, &error),
    };
    reconciliation_report.into_output(output_envelope)
}

fn execute_sequence(
    sequence_request: &SequenceRequest,
    recovery_command_line: &RecoveryCommandLine,
    repository_snapshot: &RepositorySnapshot,
) -> Result<Enrollment<OrderingEdge>, SequenceError> {
    let invocation_directory = ledger::current_directory()?;
    let worktree_context = WorktreeContext::discover(&invocation_directory)?;
    let resolved_edit_authorization = ledger::resolve_identity(&worktree_context)?;
    let journal_mutation_actor = resolved_edit_authorization
        .journal_mutation_actor_for(resolved_edit_authorization.coordination_run_id);
    let identity_validation = CoordinationIdentityValidationContext::for_user_command(
        resolved_edit_authorization,
        &worktree_context,
        recovery_command_line,
    );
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
    let ledger = Ledger::open_from_discovered_worktree(&worktree_context)?;
    let prepared_edge = RefCell::<PreparedEdgeState>::new(PreparedEdgeState::NotPrepared);
    let outcome = ledger.transact(
        journal_mutation_actor.worktree_id,
        journal_mutation_actor.coordination_run_id,
        |state| {
            let reservations = match state.reservations() {
                Ok(reservations) => reservations,
                Err(error) => {
                    return TransactionValidation::Reject(SequenceRejection::ReservationReplay(
                        ledger.journal_path().to_owned(),
                        error,
                    ));
                },
            };
            if let Err(error) = coordination_identity::validate_coordination_identity(
                reservations,
                &identity_validation,
            ) {
                let rejection = match error {
                    CoordinationIdentityValidationError::Rejected(rejection) => {
                        SequenceRejection::CoordinationIdentity(rejection)
                    },
                    CoordinationIdentityValidationError::InvalidCanonicalWorktreeRoot(path) => {
                        SequenceRejection::Ledger(LedgerError::InvalidCanonicalWorktreeRoot(path))
                    },
                };
                return TransactionValidation::Reject(rejection);
            }
            let ordering_graph = match state.ordering_graph() {
                Ok(ordering_graph) => ordering_graph,
                Err(error) => {
                    return TransactionValidation::Reject(SequenceRejection::Ledger(
                        LedgerError::OrderingReplay(ledger.journal_path().to_owned(), error),
                    ));
                },
            };
            let edge = match ordering_graph.prepare_edge(
                sequence_request.first,
                sequence_request.then,
                sequence_request.reason.clone(),
                reservations,
            ) {
                Ok(edge) => edge,
                Err(error) => {
                    return TransactionValidation::Reject(SequenceRejection::Declaration(error));
                },
            };
            if ordering_graph.sequence_exceeds_live_ordering_limit(
                &edge,
                reservations,
                berth_config.maximum_ordering_edges,
            ) {
                return TransactionValidation::Reject(SequenceRejection::EdgeLimitReached(
                    berth_config.maximum_ordering_edges,
                ));
            }
            if let Err(fact) = require_observed(repository_snapshot, sequence_request) {
                return TransactionValidation::Reject(SequenceRejection::NotObserved(
                    ReadinessError::at(worktree_context.repository_root(), fact),
                ));
            }
            let operation = edge.operation();
            prepared_edge.replace(PreparedEdgeState::Prepared(edge));
            TransactionValidation::Append(Box::new(operation))
        },
    )?;
    match outcome {
        LedgerTransactionOutcome::Appended { event, .. } => {
            let PreparedEdgeState::Prepared(edge) = prepared_edge.into_inner() else {
                return Err(SequenceError::MissingPreparedEdge(
                    ledger.journal_path().to_owned(),
                ));
            };
            Ok(Enrollment::Enrolled(edge.into_edge(event.event_id())))
        },
        LedgerTransactionOutcome::Rejected(rejection) => Err(SequenceError::Rejected(rejection)),
    }
}

/// Require the observation of both reservations, because the answer after the record needs it.
fn require_observed(
    repository_snapshot: &RepositorySnapshot,
    sequence_request: &SequenceRequest,
) -> Result<(), MissingReadinessFact> {
    repository_snapshot.reservation(sequence_request.first)?;
    repository_snapshot.reservation(sequence_request.then)?;
    Ok(())
}

enum PreparedEdgeState {
    NotPrepared,
    Prepared(PreparedOrderingEdge),
}

#[derive(Debug)]
enum SequenceRejection {
    ReservationReplay(PathBuf, ReservationReplayError),

    Declaration(EdgeDeclarationRejection),
    EdgeLimitReached(u32),
    CoordinationIdentity(CoordinationIdentityRejection),
    NotObserved(ReadinessError),
    Ledger(LedgerError),
}

#[derive(Debug)]
enum SequenceError {
    Config(ConfigError),
    Ledger(LedgerError),
    Transaction(LedgerTransactionError),
    Rejected(SequenceRejection),
    MissingPreparedEdge(PathBuf),
}

impl Display for SequenceError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => error.fmt(formatter),
            Self::Ledger(error) => error.fmt(formatter),
            Self::Transaction(error) => error.fmt(formatter),
            Self::Rejected(rejection) => rejection.fmt(formatter),
            Self::MissingPreparedEdge(path) => {
                write!(
                    formatter,
                    "the sequence operation appended to {} lost its prepared edge",
                    path.display()
                )
            },
        }
    }
}

impl Display for SequenceRejection {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReservationReplay(_, error) => error.fmt(formatter),
            Self::Declaration(error) => error.fmt(formatter),
            Self::EdgeLimitReached(maximum) => write!(
                formatter,
                "the configured maximum of {maximum} ordering edges has been reached"
            ),
            Self::CoordinationIdentity(rejection) => rejection.fmt(formatter),
            Self::NotObserved(error) => error.fmt(formatter),
            Self::Ledger(error) => error.fmt(formatter),
        }
    }
}

impl Error for SequenceError {}

impl From<ConfigError> for SequenceError {
    fn from(error: ConfigError) -> Self { Self::Config(error) }
}

impl From<LedgerError> for SequenceError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

impl From<LedgerTransactionError> for SequenceError {
    fn from(error: LedgerTransactionError) -> Self { Self::Transaction(error) }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::collections::HashMap;
    use std::error::Error;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;
    use std::path::PathBuf;

    use super::ReadinessError;
    use super::RepositorySnapshot;
    use super::SequenceError;
    use super::SequenceRejection;
    use super::SequenceRequest;
    use crate::edge::CrossTargetPredecessorEvidence;
    use crate::edge::EdgeReplayError;
    use crate::edge::RepositoryReservationEvidence;
    use crate::edge::RepositoryReservationSnapshot;
    use crate::ids::ReservationId;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::LedgerError;
    use crate::worktree::WorktreeHead;
    use crate::worktree::WorktreeLiveness;

    fn snapshot_of(observed: &[ReservationId]) -> Result<RepositorySnapshot, Box<dyn Error>> {
        Ok(RepositorySnapshot::new(
            IntegrationTarget::from_branch_argument("main")?,
            BTreeMap::new(),
            HashMap::new(),
            observed
                .iter()
                .map(|reservation_id| RepositoryReservationSnapshot {
                    reservation_id:    *reservation_id,
                    worktree_liveness: WorktreeLiveness::Live,
                    worktree_head:     WorktreeHead::Unavailable,
                    evidence:          RepositoryReservationEvidence::Active,
                })
                .collect(),
            Vec::new(),
            CrossTargetPredecessorEvidence::default(),
        ))
    }

    #[test]
    fn sequence_requires_the_observation_of_both_reservations() -> Result<(), Box<dyn Error>> {
        let request = SequenceRequest {
            first:  ReservationId::new(),
            then:   ReservationId::new(),
            reason: "the second work uses the first".parse()?,
        };
        super::require_observed(&snapshot_of(&[request.first, request.then])?, &request)?;
        for (observed, absent) in [(request.first, request.then), (request.then, request.first)] {
            let fact = super::require_observed(&snapshot_of(&[observed])?, &request)
                .err()
                .ok_or("an absent row must stop the sequence")?;
            assert_eq!(
                SequenceError::Rejected(SequenceRejection::NotObserved(ReadinessError::at(
                    Path::new("/repo"),
                    fact,
                )))
                .to_string(),
                format!(
                    "Cannot determine readiness at /repo: repository snapshot has no reservation {absent}"
                )
            );
        }
        Ok(())
    }

    #[test]
    fn sequence_names_the_invalid_root_and_the_path_requirements() {
        assert_eq!(
            SequenceError::MissingPreparedEdge("/repo/journal".into()).to_string(),
            "the sequence operation appended to /repo/journal lost its prepared edge"
        );
        let event = crate::ids::EventId::new();
        let rejection =
            SequenceError::Rejected(SequenceRejection::Ledger(LedgerError::OrderingReplay(
                "/ledger/journal.ndjson".into(),
                EdgeReplayError::MissingDeclaration(event),
            )));
        assert_eq!(
            rejection.to_string(),
            format!(
                "ordering replay failed for /ledger/journal.ndjson: ordering edge declaration {event} is absent from the journal"
            )
        );
        let path = PathBuf::from(OsStr::from_bytes(b"/repo/w\xff"));
        let error = SequenceError::Rejected(SequenceRejection::Ledger(
            LedgerError::InvalidCanonicalWorktreeRoot(path),
        ));
        assert_eq!(
            error.to_string(),
            r"worktree root /repo/w\xff must be an absolute normalized UTF-8 path"
        );
    }
}
