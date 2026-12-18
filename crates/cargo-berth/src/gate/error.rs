//! The failure families a gate decision reports, and the internal rejection it converts from.

use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::PathBuf;

use super::permit::ForcedIntegrationPermitReplayError;
use crate::config::ConfigError;
use crate::coordination_identity::CoordinationIdentityRejection;
use crate::edge::ReadinessError;
use crate::git::GitError;
use crate::ids::ReservationId;
use crate::ledger::FullRefName;
use crate::ledger::IntegrationTarget;
use crate::ledger::LedgerError;
use crate::ledger::LedgerTransactionError;
use crate::reconcile::GateReconciliationError;
use crate::reconcile::ReconcileError;

#[derive(Debug)]
pub(super) enum GateTransactionRejection {
    ReconciliationPreparation(ReconcileError),
    Reconciliation(GateReconciliationError),
    Git(GitError),
    PermitReplay(ForcedIntegrationPermitReplayError),
    CoordinationIdentity(CoordinationIdentityRejection),
    InvalidCanonicalWorktreeRoot(PathBuf),
    ReservationNotEntering(ReservationId),
    NoHoldToForce(ReservationId),
    MissingConstraintFact(ReadinessError),
}

/// A gate decision failed before it could establish safe integration facts.
#[derive(Debug)]
pub(crate) enum GateError {
    Config(ConfigError),
    Ledger(LedgerError),
    Transaction(LedgerTransactionError),
    /// The reservation changed even on the last attempt to accept the rewrite.
    RewriteSubjectChanged(ReservationId),
    Reconciliation(ReconcileError),
    Planning(GateReconciliationError),
    Git(GitError),
    PermitReplay(ForcedIntegrationPermitReplayError),
    CoordinationIdentity(CoordinationIdentityRejection),
    ReservationNotEntering(ReservationId),
    NoHoldToForce(ReservationId),
    MissingConstraintFact(ReadinessError),
    HookReportedNoIssuingDirectory(PathBuf),
    UnsupportedSymbolicTargetUpdate(IntegrationTarget),
    MultipleGatedReferences(Vec<FullRefName>),
}

impl GateError {
    pub(crate) const fn recovery(&self) -> &'static str {
        match self {
            Self::Reconciliation(ReconcileError::Transaction(
                LedgerTransactionError::LockContention(_),
            )) => "After the lock clears, run `cargo-berth board --json` to check the ledger.",
            Self::MultipleGatedReferences(_) => {
                "Run `git show-ref --heads` to check the branches before you update each branch separately."
            },
            Self::UnsupportedSymbolicTargetUpdate(_) => {
                "Run `git show-ref --heads` to select a direct commit update."
            },
            Self::Git(_) => {
                "Check the target and repair missing Git objects. Run `git fsck --full`."
            },
            _ => "Check the repository and ledger with `cargo-berth board --json`.",
        }
    }

    // The gate permits transactions on configuration read errors. An invalid trunk must block them.
    pub(crate) const fn invalid_trunk(reason: String) -> Self {
        Self::Ledger(LedgerError::Config(ConfigError::InvalidTrunk(reason)))
    }
}

impl Display for GateError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => error.fmt(formatter),
            Self::Ledger(error) => error.fmt(formatter),
            Self::Transaction(error) => error.fmt(formatter),
            Self::RewriteSubjectChanged(id) => write!(
                formatter,
                "Reservation {id} changed during rewrite acceptance. No integration decision was made."
            ),
            Self::Reconciliation(error) => error.fmt(formatter),
            Self::Planning(error) => error.fmt(formatter),
            Self::Git(error) => error.fmt(formatter),
            Self::PermitReplay(error) => error.fmt(formatter),
            Self::CoordinationIdentity(coordination_identity_rejection) => {
                coordination_identity_rejection.fmt(formatter)
            },
            Self::ReservationNotEntering(reservation_id) => write!(
                formatter,
                "reservation {reservation_id} is not newly reachable in the proposed target update"
            ),
            Self::NoHoldToForce(reservation_id) => write!(
                formatter,
                "reservation {reservation_id} has no integration hold to force"
            ),
            Self::MissingConstraintFact(error) => error.fmt(formatter),
            Self::HookReportedNoIssuingDirectory(directory) => write!(
                formatter,
                "the managed reference-transaction hook running in {} did not report its issuing directory",
                directory.display(),
            ),
            Self::UnsupportedSymbolicTargetUpdate(integration_target) => write!(
                formatter,
                "target {} received a symbolic-ref update instead of a commit update",
                integration_target.short_name(),
            ),
            Self::MultipleGatedReferences(references) => write!(
                formatter,
                "one transaction would move multiple gated refs ({}); move them one at a time",
                references
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        }
    }
}

impl Error for GateError {}

impl From<GateTransactionRejection> for GateError {
    fn from(gate_transaction_rejection: GateTransactionRejection) -> Self {
        match gate_transaction_rejection {
            GateTransactionRejection::ReconciliationPreparation(error) => {
                Self::Reconciliation(error)
            },
            GateTransactionRejection::Reconciliation(error) => Self::Planning(error),
            GateTransactionRejection::Git(error) => Self::Git(error),
            GateTransactionRejection::PermitReplay(error) => Self::PermitReplay(error),
            GateTransactionRejection::CoordinationIdentity(coordination_identity_rejection) => {
                Self::CoordinationIdentity(coordination_identity_rejection)
            },
            GateTransactionRejection::InvalidCanonicalWorktreeRoot(path) => {
                Self::Ledger(LedgerError::InvalidCanonicalWorktreeRoot(path))
            },
            GateTransactionRejection::ReservationNotEntering(reservation_id) => {
                Self::ReservationNotEntering(reservation_id)
            },
            GateTransactionRejection::NoHoldToForce(reservation_id) => {
                Self::NoHoldToForce(reservation_id)
            },
            GateTransactionRejection::MissingConstraintFact(error) => {
                Self::MissingConstraintFact(error)
            },
        }
    }
}

impl From<ConfigError> for GateError {
    fn from(error: ConfigError) -> Self { Self::Config(error) }
}

impl From<LedgerError> for GateError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::GateError;

    #[test]
    fn missing_hook_issuing_directory_names_the_invocation_directory() {
        let error = GateError::HookReportedNoIssuingDirectory(PathBuf::from("/policy"));
        assert_eq!(
            error.to_string(),
            "the managed reference-transaction hook running in /policy did not report its issuing directory",
        );
    }
}
