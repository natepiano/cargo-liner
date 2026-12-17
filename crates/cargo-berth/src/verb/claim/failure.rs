//! Claim rejections and error output.

use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::PathBuf;

use super::incomplete_answer::IncompleteClaimAnswerRejection;
use super::phase_candidate::PhaseReservationCandidate;
use super::request::ClaimRunValidationError;
use crate::answer::ContradictedOrdering;
use crate::config::ConfigError;
use crate::coordination_identity::CoordinationIdentityRejection;
use crate::edge::EdgeReplayError;
use crate::edge::OrderingCycle;
use crate::git::GitError;
use crate::ids::InvalidGitObjectId;
use crate::ids::ReservationId;
use crate::ledger::LedgerError;
use crate::ledger::LedgerTransactionError;
use crate::ledger::TargetRefusal;
use crate::output::CommandVerb;
use crate::output::OutputEnvelope;
use crate::reconcile::ReconcileError;
use crate::reservation::ReservationConflict;
use crate::reservation::ReservationReplayError;
use crate::scope::PathCaseError;

impl From<ClaimRunValidationError> for ClaimRejection {
    fn from(error: ClaimRunValidationError) -> Self {
        match error {
            ClaimRunValidationError::CoordinationIdentity(rejection) => {
                Self::CoordinationIdentity(rejection)
            },
            ClaimRunValidationError::InvalidCanonicalWorktreeRoot(path) => {
                Self::InvalidCanonicalWorktreeRoot(path)
            },
        }
    }
}

pub(super) enum ClaimRejection {
    IneligibleExplicitReservation(ReservationId),
    Conflict(Vec<ReservationConflict>),
    /// The supplied answer left current holders unanswered or named stale holders.
    IncompleteAnswer(Box<IncompleteClaimAnswerRejection>),
    /// An overlap answer named these blockers while nothing overlapped the requested scopes.
    AnsweredWithoutOverlap(Vec<ReservationId>),
    /// A sequence answer without `--replace` points opposite to these live edges.
    ContradictsLiveOrdering(Vec<ContradictedOrdering>),
    OrderingCycle(OrderingCycle),
    /// A `--replace` answer to these holders contradicted no live edge.
    NothingToReplace(Vec<ReservationId>),
    Replay(ReservationReplayError),
    CoordinationIdentity(CoordinationIdentityRejection),
    InvalidCanonicalWorktreeRoot(PathBuf),
    ReservationLimitReached(u32),
    OrderingEdgeLimitReached(u32),
    EdgeReplay(EdgeReplayError),
}

#[derive(Debug)]
pub(crate) enum ClaimError {
    FullReconciliationRequired,
    CapacityRecovery(Box<ReconcileError>),
    InvalidTarget(TargetRefusal),
    InvalidRepositoryTrunk(String),
    Git(GitError),
    Config(ConfigError),
    Ledger(LedgerError),
    PathCase(PathCaseError),
    Transaction(LedgerTransactionError),
    ReservationReplay(PathBuf, ReservationReplayError),
    CoordinationIdentity(CoordinationIdentityRejection),
    InvalidGitObjectId(InvalidGitObjectId),
    InvalidHeadReference(PathBuf, String),
    InvalidTrunkReference(PathBuf, String),
    MissingReference(String),
    InvalidStoredReference(String),
    SymbolicReferenceDepthExceeded {
        reference: String,
        maximum:   u8,
    },
    NonUtf8WorktreeRoot(PathBuf),
    InvalidCanonicalWorktreeRoot(PathBuf),
    IneligibleExplicitReservation(ReservationId),
    AmbiguousActiveRunReservations {
        /// The checkout in which these reservations are active.
        repository_root: PathBuf,
        candidates:      Vec<PhaseReservationCandidate>,
    },
}

impl Display for ClaimError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::FullReconciliationRequired => {
                formatter.write_str("this edit requires a complete repository observation")
            },
            Self::CapacityRecovery(error) => Display::fmt(error, formatter),
            Self::InvalidTarget(error) => formatter.write_str(&error.message()),
            Self::InvalidRepositoryTrunk(error) => formatter.write_str(error),
            Self::Git(error) => error.fmt(formatter),
            Self::Config(error) => error.fmt(formatter),
            Self::Ledger(error) => error.fmt(formatter),
            Self::PathCase(error) => error.fmt(formatter),
            Self::Transaction(error) => error.fmt(formatter),
            Self::ReservationReplay(path, error) => {
                write!(
                    formatter,
                    "reservation replay failed for {}: {error}",
                    path.display()
                )
            },

            Self::CoordinationIdentity(rejection) => rejection.fmt(formatter),
            Self::InvalidGitObjectId(error) => error.fmt(formatter),
            Self::InvalidHeadReference(path, reference) => {
                write!(
                    formatter,
                    "invalid HEAD reference in {}: {reference:?}",
                    path.display()
                )
            },
            Self::InvalidTrunkReference(path, trunk) => {
                write!(
                    formatter,
                    "invalid trunk reference in {}: {trunk:?}",
                    path.display()
                )
            },
            Self::MissingReference(reference) => {
                write!(formatter, "git reference {reference} does not exist")
            },
            Self::InvalidStoredReference(reference) => {
                write!(
                    formatter,
                    "git reference {reference} does not contain a full object id"
                )
            },
            Self::SymbolicReferenceDepthExceeded { reference, maximum } => write!(
                formatter,
                "git symbolic reference resolution reached its maximum depth of {maximum} at {reference}"
            ),
            Self::NonUtf8WorktreeRoot(path) => {
                write!(
                    formatter,
                    "worktree root {} is not UTF-8",
                    path.as_os_str().as_encoded_bytes().escape_ascii()
                )
            },
            Self::InvalidCanonicalWorktreeRoot(path) => {
                write!(
                    formatter,
                    "worktree root {} must be an absolute normalized UTF-8 path",
                    path.as_os_str().as_encoded_bytes().escape_ascii()
                )
            },
            Self::IneligibleExplicitReservation(reservation_id) => write!(
                formatter,
                "reservation {reservation_id} is not active work held by the acting coordination run and worktree"
            ),
            Self::AmbiguousActiveRunReservations { candidates, .. } => write!(
                formatter,
                "first-touch reservation selection is ambiguous among active reservations {}",
                candidates
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl Error for ClaimError {}

impl ClaimError {
    pub(crate) fn into_output(self, command_verb: CommandVerb) -> OutputEnvelope {
        match self {
            Self::CapacityRecovery(error) => error.into_output(command_verb),
            Self::InvalidTarget(error) => {
                OutputEnvelope::invalid_input(command_verb, &error.message())
            },
            Self::InvalidRepositoryTrunk(error) => {
                OutputEnvelope::invalid_input(command_verb, &error)
            },
            Self::Transaction(error) => match error {
                LedgerTransactionError::CorrectableInput(error) => {
                    OutputEnvelope::invalid_input(command_verb, &error.to_string())
                },
                LedgerTransactionError::LockContention(_) => {
                    OutputEnvelope::contention(command_verb, &error.to_string())
                },
                LedgerTransactionError::LedgerUnreadable(error) => {
                    OutputEnvelope::ledger_error(command_verb, &error)
                },
                error @ LedgerTransactionError::DerivedRecordTooLarge { .. } => {
                    OutputEnvelope::ledger_unreadable(command_verb, &error)
                },
            },
            Self::CoordinationIdentity(rejection) => {
                OutputEnvelope::coordination_identity_rejected(command_verb, rejection)
            },
            Self::Config(error) => {
                OutputEnvelope::ledger_error(command_verb, &LedgerError::Config(error))
            },
            Self::Ledger(error) => OutputEnvelope::ledger_error(command_verb, &error),
            Self::ReservationReplay(path, error) => {
                OutputEnvelope::replay_failure(command_verb, &path, &error)
            },
            Self::IneligibleExplicitReservation(reservation_id) => OutputEnvelope::invalid_input(
                command_verb,
                &format!(
                    "reservation {reservation_id} is not active work held by the acting coordination run and worktree"
                ),
            ),
            Self::AmbiguousActiveRunReservations {
                candidates,
                repository_root,
            } => OutputEnvelope::ambiguous_active_run_reservations(
                command_verb,
                &candidates,
                &repository_root,
            ),
            error => OutputEnvelope::ledger_unreadable(command_verb, &error),
        }
    }
}

impl From<GitError> for ClaimError {
    fn from(error: GitError) -> Self { Self::Git(error) }
}

impl From<ConfigError> for ClaimError {
    fn from(error: ConfigError) -> Self { Self::Config(error) }
}

impl From<LedgerError> for ClaimError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

impl From<PathCaseError> for ClaimError {
    fn from(error: PathCaseError) -> Self { Self::PathCase(error) }
}

impl From<LedgerTransactionError> for ClaimError {
    fn from(error: LedgerTransactionError) -> Self { Self::Transaction(error) }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;

    use super::ClaimError;

    #[test]
    fn claim_names_invalid_references_and_roots() {
        let event = crate::ids::EventId::new();
        let error = ClaimError::Ledger(super::LedgerError::OrderingReplay(
            "/ledger/journal.ndjson".into(),
            super::EdgeReplayError::MissingDeclaration(event),
        ));
        assert_eq!(
            error.to_string(),
            format!(
                "ordering replay failed for /ledger/journal.ndjson: ordering edge declaration {event} is absent from the journal"
            )
        );
        assert_eq!(
            ClaimError::InvalidHeadReference(
                "/repo/.git/HEAD".into(),
                "refs/heads/bad name".into()
            )
            .to_string(),
            r#"invalid HEAD reference in /repo/.git/HEAD: "refs/heads/bad name""#
        );
        assert_eq!(
            ClaimError::InvalidTrunkReference(
                "/repo/.claude/config/berth.toml".into(),
                "bad name".into()
            )
            .to_string(),
            r#"invalid trunk reference in /repo/.claude/config/berth.toml: "bad name""#
        );
        assert_eq!(
            ClaimError::InvalidCanonicalWorktreeRoot("relative".into()).to_string(),
            "worktree root relative must be an absolute normalized UTF-8 path"
        );
        #[cfg(unix)]
        {
            let root = std::ffi::OsStr::from_bytes(b"/repo/\xff");
            assert_eq!(
                ClaimError::NonUtf8WorktreeRoot(root.into()).to_string(),
                r"worktree root /repo/\xff is not UTF-8"
            );
        }
    }
}
