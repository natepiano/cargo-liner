//! The failure families reported by ledger reads, transactions, and committed actions.

use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use super::checkout_names::IDENTITY;
use super::journal::JournalError;
use super::lock;
use super::lock::MutationLockError;
use super::projection::ProjectionError;
use crate::config::ConfigError;
use crate::constants::REVIEW_JOURNAL;
use crate::edge::EdgeReplayError;
use crate::git::GitError;
use crate::ids::InvalidUuidV7;
use crate::ids::RepoInstanceId;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::reservation::ReservationReplayError;
use crate::session::SessionIdentityStoreError;

/// A file operation and the operating system error that stopped it.
#[derive(Debug)]
pub(crate) struct FileOperationError {
    operation: String,
    path:      Option<PathBuf>,
    source:    std::io::Error,
}

impl FileOperationError {
    fn with_repair(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let kind = self.source.kind();
        if matches!(kind, ErrorKind::Unsupported | ErrorKind::InvalidInput)
            && self.path.as_ref().is_some_and(|p| p.ends_with("commondir"))
        {
            return Display::fmt(&self.source, f);
        }
        self.fmt(f)?;
        match self.path.as_deref() {
            Some(path) if path.ends_with(IDENTITY) => f.write_str(". Restore access to this entry. If only the commondir modification time changed, restore it from the mark in identity.json. If it is damaged, restore the matching identity.json from a verified backup."),
            Some(path) if path.ends_with("commondir") => f.write_str(". Restore access to commondir. Preserve its registration time and inode."),
            _ => Ok(()),
        }
    }

    pub(crate) fn new(operation: impl Into<String>, path: &Path, source: std::io::Error) -> Self {
        Self {
            operation: operation.into(),
            path: Some(path.to_owned()),
            source,
        }
    }

    pub(crate) const fn opening(&self) -> impl Display + '_ {
        fmt::from_fn(move |formatter| {
            write!(formatter, "Cannot {}", self.operation)?;
            if let Some(path) = &self.path {
                write!(formatter, " at {}", path.display())?;
            }
            Ok(())
        })
    }

    pub(super) fn path_or<'a>(&'a self, fallback: &'a Path) -> &'a Path {
        self.path.as_deref().unwrap_or(fallback)
    }

    pub(crate) const fn cause(&self) -> &std::io::Error { &self.source }

    pub(crate) fn at<'path>(
        operation: &'static str,
        path: &'path Path,
    ) -> impl FnOnce(std::io::Error) -> Self + 'path {
        move |source| Self::new(operation, path, source)
    }
}

impl Display for FileOperationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.opening(), self.source)
    }
}

impl Error for FileOperationError {}

/// A failed Git reference update.
#[derive(Debug)]
pub(crate) struct ReferenceError {
    operation: &'static str,
    reference: String,
    root:      PathBuf,
    source:    Box<GitError>,
}

impl ReferenceError {
    pub(crate) fn new(
        operation: &'static str,
        root: &Path,
        reference: String,
        source: GitError,
    ) -> Self {
        Self {
            operation,
            root: root.to_owned(),
            reference,
            source: Box::new(source),
        }
    }
}

impl Display for ReferenceError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Cannot {} {} at {}: {}",
            self.operation,
            self.reference,
            self.root.display(),
            self.source
        )
    }
}

impl Error for ReferenceError {}

/// A failure that leaves ledger state unreadable or unpublished.
#[derive(Debug)]
pub(crate) enum LedgerError {
    /// The shared ledger has not been initialized for this repository.
    NotInitialized(PathBuf),
    /// No containing `.git` directory or file was found by filesystem traversal.
    RepositoryNotFound(PathBuf),
    /// A `.git` file did not contain a usable `gitdir:` locator.
    InvalidGitDirectoryFile(PathBuf),
    /// A linked-worktree administrative directory had no valid common-directory locator.
    InvalidCommonDirectoryFile(PathBuf),
    /// A linked-worktree administrative directory was outside the common git directory.
    AdministrativeDirectoryOutsideCommonGitDirectory {
        administrative: PathBuf,
        common:         PathBuf,
    },
    /// A discovered administrative path was not UTF-8.
    NonUtf8GitPath(PathBuf),
    /// The derived administrative locator did not satisfy the journal contract.
    InvalidAdministrativeLocator(PathBuf, String),
    /// A canonical worktree root could not be reconstructed during identity validation.
    InvalidCanonicalWorktreeRoot(PathBuf),
    /// Ordinary filesystem access failed.
    Io(FileOperationError),
    /// A Git reference update failed in this repository.
    Reference(ReferenceError),
    /// Git refused the ref of a commit, so a command cannot end this reservation.
    CommitRefRefused(ReservationId),
    /// Git could not remove the reference after a journal failure.
    KeptWorkCleanup {
        append:  Box<Self>,
        cleanup: Box<Self>,
    },
    /// The session store already supplied the operation, path and cause.
    SessionPublication(String),
    /// Repository policy could not be initialized or read.
    Config(ConfigError),
    /// The append-only journal could not be replayed safely.
    Journal(JournalError),
    /// Another command replaced the journal during each read of it.
    JournalReplaced(PathBuf),
    /// The ledger could not decode a record before the append.
    InvalidProposedRecord(PathBuf, usize, String),
    /// Recorded targets could not be reconstructed from the journal.
    ReservationReplay(PathBuf, ReservationReplayError),
    /// Ordering relationships could not be replayed or repaired without losing other edges.
    OrderingReplay(PathBuf, EdgeReplayError),
    /// A Git reference transaction supplied an invalid target.
    InvalidRepositoryTrunk(String),
    /// A validated fact could not be encoded for the journal.
    JournalEncoding(PathBuf, serde_json::Error),
    /// The projection cache could not be validated or published.
    Projection(ProjectionError),
    /// The disposable harness-session mapping could not be read or published.
    SessionIdentityStore(SessionIdentityStoreError),
    /// The mutation lock could not be acquired.
    MutationLock(MutationLockError),
    /// The stored repository identity is not a UUID-v7 value.
    InvalidRepoInstanceId(PathBuf, InvalidUuidV7),
    /// The stored worktree identity is not a UUID-v7 value.
    InvalidWorktreeId(PathBuf, InvalidUuidV7),
    /// The observed worktree ID differs from the recorded holder ID.
    WorktreeIdentityMismatch {
        path:        PathBuf,
        observed_id: WorktreeId,
        holder:      WorktreeId,
    },
    /// A registered checkout did not prove the recorded holder identity.
    WorktreeHolderUnverified { path: PathBuf, holder: WorktreeId },
    /// A journal event names a repository identity different from its ledger.
    RepositoryIdentityMismatch {
        path:     PathBuf,
        recorded: RepoInstanceId,
        expected: RepoInstanceId,
    },
    /// The projection counter can no longer advance.
    ProjectionGenerationExhausted(PathBuf),
    /// The journal size could not be represented by the public reinitialization result.
    JournalSizeUnrepresentable(PathBuf),
}

/// Resolve the process directory before worktree discovery.
pub(crate) fn current_directory() -> Result<PathBuf, LedgerError> {
    std::env::current_dir().map_err(LedgerError::current_directory)
}

impl LedgerError {
    pub(crate) const fn recovery(&self) -> Option<&'static str> {
        match self {
            // The maintenance notice of the same answer names the lock and the next step.
            Self::NotInitialized(_)
            | Self::CommitRefRefused(_)
            | Self::Projection(ProjectionError::CacheAhead(_)) => Some(""),
            Self::Io(error) if error.path.is_none() => {
                Some("Enter an accessible worktree. Run `git status`.")
            },
            Self::RepositoryNotFound(_) => Some("Enter the repository worktree. Run `git status`."),
            Self::InvalidGitDirectoryFile(_)
            | Self::InvalidCommonDirectoryFile(_)
            | Self::AdministrativeDirectoryOutsideCommonGitDirectory { .. }
            | Self::NonUtf8GitPath(_)
            | Self::InvalidAdministrativeLocator(..)
            | Self::InvalidCanonicalWorktreeRoot(_)
            | Self::WorktreeHolderUnverified { .. }
            | Self::WorktreeIdentityMismatch { .. } => {
                Some("Check the worktree registration with `git worktree list --porcelain`.")
            },
            Self::Config(_) | Self::InvalidRepositoryTrunk(_) => Some(
                "Correct the branch or configuration in berth.toml. Run `cargo-berth board --json`.",
            ),
            Self::JournalReplaced(_) => Some("Run the command again."),
            Self::Projection(ProjectionError::Io(_)) => None,
            Self::Projection(_) => Some(
                "Verify the journal first. Run `cargo-berth init --repair-projection` to rebuild the projection.",
            ),
            Self::OrderingReplay(_, EdgeReplayError::Cycle) => Some(
                "Review the cycle. Run `cargo-berth init --repair-ordering-cycle --json` to retire the edge that closes it.",
            ),
            Self::ReservationReplay(..) | Self::OrderingReplay(..) => Some(REVIEW_JOURNAL),
            Self::Journal(_)
            | Self::JournalEncoding(..)
            | Self::InvalidProposedRecord(..)
            | Self::JournalSizeUnrepresentable(_) => Some(
                "Preserve journal.ndjson. Verify the journal with a compatible cargo-berth version. Run `cargo-berth board --json`.",
            ),
            Self::MutationLock(_) => Some(
                "Restore access to the lock file. Run `cargo-berth board --json` after the lock clears.",
            ),
            Self::InvalidRepoInstanceId(..)
            | Self::InvalidWorktreeId(..)
            | Self::RepositoryIdentityMismatch { .. } => Some(
                "Restore the original identity file from backup. Run `cargo-berth board --json`.",
            ),
            _ => None,
        }
    }

    pub(crate) fn current_directory(source: std::io::Error) -> Self {
        Self::Io(FileOperationError {
            operation: "resolve the current directory".to_owned(),
            path: None,
            source,
        })
    }

    /// Attach the operation and file path when an I/O result fails.
    pub(crate) fn io_at<'path>(
        operation: &'static str,
        path: &'path Path,
    ) -> impl FnOnce(std::io::Error) -> Self + 'path {
        move |source| Self::io(operation, path, source)
    }

    /// Keep the operation, file path and source of the failure.
    pub(crate) fn io(operation: &'static str, path: &Path, source: std::io::Error) -> Self {
        Self::Io(FileOperationError::new(operation, path, source))
    }

    pub(crate) fn reference(
        operation: &'static str,
        root: &Path,
        reference: String,
        source: GitError,
    ) -> Self {
        Self::Reference(ReferenceError::new(operation, root, reference, source))
    }
}

fn missing_locator(f: &mut Formatter<'_>, path: &Path, kind: &str) -> fmt::Result {
    write!(f, "Worktree file {} has no {kind} locator.", path.display())
}

fn unverified_holder(f: &mut Formatter<'_>, path: &Path, holder: WorktreeId) -> fmt::Result {
    write!(
        f,
        "cannot verify worktree at {} as recorded holder ID {holder}",
        path.display()
    )
}

fn holder_mismatch(
    f: &mut Formatter<'_>,
    path: &Path,
    observed_id: &WorktreeId,
    holder: &WorktreeId,
) -> fmt::Result {
    write!(
        f,
        "observed worktree ID {observed_id} at {} does not match recorded holder ID {holder}",
        path.display()
    )
}

fn repository_mismatch(
    f: &mut Formatter<'_>,
    path: &Path,
    recorded: &RepoInstanceId,
    expected: &RepoInstanceId,
) -> fmt::Result {
    write!(
        f,
        "journal at {} records repository instance {recorded}, but the ledger expects {expected}",
        path.display()
    )
}

impl Display for LedgerError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInitialized(path) => write!(
                f,
                "The cargo-berth ledger at {} is not initialized. Run cargo-berth init and retry.",
                path.display(),
            ),
            Self::RepositoryNotFound(directory) => write!(
                f,
                "no containing git worktree could be found for {}",
                directory.display()
            ),
            Self::InvalidGitDirectoryFile(path) => missing_locator(f, path, "valid gitdir"),
            Self::InvalidCommonDirectoryFile(path) => missing_locator(f, path, "common directory"),
            Self::AdministrativeDirectoryOutsideCommonGitDirectory {
                administrative,
                common,
            } => format_directory_mismatch(f, administrative, common),
            Self::NonUtf8GitPath(path) => write!(
                f,
                "Git path {} is not UTF-8",
                path.as_os_str().as_encoded_bytes().escape_ascii()
            ),
            Self::InvalidAdministrativeLocator(path, locator) => {
                write!(
                    f,
                    "invalid worktree administrative locator in {}: {locator:?}",
                    path.display()
                )
            },
            Self::InvalidCanonicalWorktreeRoot(path) => write!(
                f,
                "worktree root {} must be an absolute normalized UTF-8 path",
                path.as_os_str().as_encoded_bytes().escape_ascii()
            ),
            Self::Reference(error) => error.fmt(f),
            Self::KeptWorkCleanup { append, cleanup } => write!(f, "{append}. {cleanup}"),
            Self::CommitRefRefused(reservation_id) => write!(
                f,
                "Git refused the ref of a commit of reservation {reservation_id}, so this command did not change the reservation."
            ),
            Self::SessionPublication(diagnostic) => f.write_str(diagnostic),
            Self::Config(error @ ConfigError::InvalidTrunk(_)) => error.fmt(f),
            Self::Config(error) => write!(f, "ledger configuration failed: {error}"),
            Self::Io(error) => error.with_repair(f),
            Self::Journal(JournalError::Io(error))
            | Self::Projection(ProjectionError::Io(error)) => error.fmt(f),
            Self::JournalReplaced(path) => write!(
                f,
                "the journal at {} was replaced during each read",
                path.display()
            ),
            Self::InvalidProposedRecord(path, line, error) => write!(
                f,
                "proposed record {line} for {} is corrupt: {error}",
                path.display()
            ),
            Self::Journal(error) => write!(f, "journal replay failed: {error}"),
            Self::ReservationReplay(path, error) => {
                journal_failure(f, path, "reservation replay", error)
            },
            Self::OrderingReplay(path, error) => journal_failure(f, path, "ordering replay", error),
            Self::InvalidRepositoryTrunk(error) => write!(
                f,
                "invalid target in the Git reference transaction: {error}"
            ),
            Self::JournalEncoding(path, error) => {
                write!(f, "journal encoding failed for {}: {error}", path.display())
            },
            Self::Projection(error @ ProjectionError::Serialization(..)) => error.fmt(f),
            Self::Projection(error) => write!(f, "projection validation failed: {error}"),
            Self::SessionIdentityStore(error) => error.fmt(f),
            Self::MutationLock(error) => write!(f, "ledger mutation lock failed: {error}"),
            Self::InvalidRepoInstanceId(path, error) => {
                identity_error(f, "repository", path, error)
            },
            Self::InvalidWorktreeId(path, error) => identity_error(f, "worktree", path, error),
            Self::WorktreeIdentityMismatch {
                path,
                observed_id,
                holder,
            } => holder_mismatch(f, path, observed_id, holder),
            Self::WorktreeHolderUnverified { path, holder } => unverified_holder(f, path, *holder),
            Self::RepositoryIdentityMismatch {
                path,
                recorded,
                expected,
            } => repository_mismatch(f, path, recorded, expected),
            Self::ProjectionGenerationExhausted(path) => write!(
                f,
                "projection generation counter is exhausted for {}",
                path.display()
            ),
            Self::JournalSizeUnrepresentable(path) => {
                write!(f, "the size of {} cannot be represented", path.display())
            },
        }
    }
}

impl Error for LedgerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(&error.source),
            Self::Reference(error) => Some(error.source.as_ref()),
            Self::KeptWorkCleanup { append, .. } => Some(append.as_ref()),
            _ => None,
        }
    }
}

impl From<ConfigError> for LedgerError {
    fn from(error: ConfigError) -> Self { Self::Config(error) }
}

impl From<JournalError> for LedgerError {
    fn from(error: JournalError) -> Self { Self::Journal(error) }
}

impl From<ProjectionError> for LedgerError {
    fn from(error: ProjectionError) -> Self { Self::Projection(error) }
}

impl From<MutationLockError> for LedgerError {
    fn from(error: MutationLockError) -> Self { Self::MutationLock(error) }
}

/// A transaction failure classified for a stateful command boundary.
#[derive(Debug)]
pub(crate) enum LedgerTransactionError {
    /// Durable state could not be read or published reliably.
    LedgerUnreadable(LedgerError),
    /// The proposed edge closes a cycle in the ordering graph.
    ProposedOrderingCycle(ReservationId, ReservationId),
    /// The lock deadline expired at this path.
    LockContention(PathBuf),
    /// The proposal is validly classified as caller-correctable input.
    CorrectableInput(CorrectableTransactionInput),
    /// A record the engine derived from the repository exceeded its own ceiling.
    ///
    /// Kept apart from [`Self::CorrectableInput`] because there is nothing for a caller to
    /// correct: the size came from a branch's surface, not from anything they declared. Reporting
    /// it as correctable is what once told a blocked session to reduce scopes it never named.
    DerivedRecordTooLarge {
        path:          PathBuf,
        /// The proposed record size including its newline.
        bytes:         usize,
        /// The ceiling that applies to engine-derived records.
        maximum_bytes: usize,
    },
}

impl LedgerTransactionError {
    pub(super) fn from_ledger_error(error: LedgerError) -> Self {
        match error {
            LedgerError::MutationLock(MutationLockError::AcquisitionTimedOut(path)) => {
                Self::LockContention(path)
            },
            ledger_error => Self::LedgerUnreadable(ledger_error),
        }
    }
}

impl From<LedgerError> for LedgerTransactionError {
    fn from(error: LedgerError) -> Self { Self::from_ledger_error(error) }
}

impl Display for LedgerTransactionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::LedgerUnreadable(error) => error.fmt(formatter),
            Self::ProposedOrderingCycle(before, after) => write!(
                formatter,
                "proposed ordering edge {before} -> {after} creates a cycle"
            ),
            Self::LockContention(path) => lock::format_timeout(formatter, path),
            Self::CorrectableInput(error) => error.fmt(formatter),
            Self::DerivedRecordTooLarge {
                path,
                bytes,
                maximum_bytes,
            } => write!(
                formatter,
                "The record for {} has {bytes} bytes. Repository evidence exceeds the {maximum_bytes}-byte limit. You cannot reduce this record by changing your claim. Report the oversized repository evidence.",
                path.display()
            ),
        }
    }
}

impl Error for LedgerTransactionError {}

/// A failure before or after an append that authorizes one committed side effect.
#[derive(Debug)]
pub(crate) enum LedgerCommittedActionError<CommittedActionError> {
    /// The locked journal transaction itself failed.
    Transaction(LedgerTransactionError),
    /// The journal append committed, but its authorized side effect failed.
    Action(CommittedActionError),
}

impl<CommittedActionError: fmt::Display> Display
    for LedgerCommittedActionError<CommittedActionError>
{
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transaction(error) => error.fmt(formatter),
            Self::Action(error) => error.fmt(formatter),
        }
    }
}

impl<CommittedActionError> Error for LedgerCommittedActionError<CommittedActionError> where
    CommittedActionError: Error + 'static
{
}

/// A rejected mutation input that the caller can reduce and submit again.
#[derive(Debug)]
pub(crate) enum CorrectableTransactionInput {
    /// The encoded journal fact exceeded the bounded record format.
    RecordTooLarge {
        path:          PathBuf,
        /// The proposed record size including its newline.
        bytes:         usize,
        /// The maximum accepted record size.
        maximum_bytes: usize,
    },
}

impl Display for CorrectableTransactionInput {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecordTooLarge {
                path,
                bytes,
                maximum_bytes,
            } => write!(
                formatter,
                // Terminated, because a caller appends its own recovery clause after this one
                // with only a space between them.
                "The proposed reservation record for {} has {bytes} bytes. The limit is {maximum_bytes} bytes. Reduce its scopes or shorten its provenance and purpose. Then retry.",
                path.display()
            ),
        }
    }
}

impl Error for CorrectableTransactionInput {}

fn journal_failure(
    formatter: &mut Formatter<'_>,
    path: &Path,
    operation: &str,
    error: &impl Display,
) -> fmt::Result {
    write!(
        formatter,
        "{operation} failed for {}: {error}",
        path.display()
    )
}

fn identity_error(
    formatter: &mut Formatter<'_>,
    identity: &str,
    path: &Path,
    error: &InvalidUuidV7,
) -> fmt::Result {
    write!(
        formatter,
        "invalid stored {identity} identity at {}: {error}",
        path.display()
    )
}

fn format_directory_mismatch(
    formatter: &mut Formatter<'_>,
    administrative: &Path,
    common: &Path,
) -> fmt::Result {
    write!(
        formatter,
        "worktree administrative directory {} is outside common git directory {}",
        administrative.display(),
        common.display(),
    )
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::Path;
    use std::path::PathBuf;

    use super::LedgerError;
    use super::ProjectionError;
    use crate::git::GitError;
    use crate::ids::WorktreeId;
    use crate::ledger::constants::ACQUIRE_LEDGER_MUTATION_LOCK;
    use crate::ledger::constants::CREATE_JOURNAL;
    use crate::ledger::constants::CREATE_TEMPORARY_PROJECTION;
    use crate::ledger::constants::INSPECT_JOURNAL;
    use crate::ledger::constants::OPEN_JOURNAL;
    use crate::ledger::constants::OPEN_LEDGER_MUTATION_LOCK;
    use crate::ledger::constants::OPEN_LOCK_ACQUISITION_LOG;
    use crate::ledger::constants::OPEN_LOCK_WAIT_LOG;
    use crate::ledger::constants::READ_JOURNAL;
    use crate::ledger::constants::READ_PROJECTION;
    use crate::ledger::constants::REPLACE_PROJECTION;
    use crate::ledger::constants::SEEK_JOURNAL;
    use crate::ledger::constants::START_WAITER_LEDGER_MUTATION_LOCK;
    use crate::ledger::constants::SYNC_JOURNAL;
    use crate::ledger::constants::TRUNCATE_JOURNAL;
    use crate::ledger::constants::WRITE_LOCK_ACQUISITION_LOG;
    use crate::ledger::constants::WRITE_LOCK_WAIT_LOG;
    use crate::ledger::constants::WRITE_TEMPORARY_PROJECTION;

    #[test]
    fn invalid_locator_names_the_git_file() {
        assert_eq!(
            LedgerError::InvalidAdministrativeLocator("/wt/.git".into(), "../bad".into())
                .to_string(),
            "invalid worktree administrative locator in /wt/.git: \"../bad\""
        );
    }

    #[test]
    fn ledger_errors_name_the_input_file() {
        let id = crate::ids::ReservationId::new();
        let event = crate::ids::EventId::new();
        let invalid = || super::InvalidUuidV7::WrongVersion(uuid::Uuid::nil());
        let json = || serde_json::Error::io(io::Error::other("denied"));
        assert_eq!(
            LedgerError::ReservationReplay(
                "/ledger/journal.ndjson".into(),
                super::ReservationReplayError::UnknownReservation(id)
            )
            .to_string(),
            format!(
                "reservation replay failed for /ledger/journal.ndjson: journal operation names unknown reservation {id}"
            )
        );
        assert_eq!(
            LedgerError::OrderingReplay(
                "/ledger/journal.ndjson".into(),
                super::EdgeReplayError::MissingDeclaration(event)
            )
            .to_string(),
            format!(
                "ordering replay failed for /ledger/journal.ndjson: ordering edge declaration {event} is absent from the journal"
            )
        );
        assert_eq!(
            LedgerError::InvalidRepositoryTrunk("empty".into()).to_string(),
            "invalid target in the Git reference transaction: empty"
        );
        assert_eq!(
            LedgerError::JournalEncoding("/ledger/journal.ndjson".into(), json()).to_string(),
            "journal encoding failed for /ledger/journal.ndjson: denied"
        );
        assert_eq!(
            LedgerError::InvalidRepoInstanceId("/ledger/repo-instance-id".into(), invalid())
                .to_string(),
            "invalid stored repository identity at /ledger/repo-instance-id: 00000000-0000-0000-0000-000000000000 is not a UUID-v7 identifier"
        );
        assert_eq!(
            LedgerError::InvalidWorktreeId("/git/cargo-berth-worktree-id".into(), invalid())
                .to_string(),
            "invalid stored worktree identity at /git/cargo-berth-worktree-id: 00000000-0000-0000-0000-000000000000 is not a UUID-v7 identifier"
        );
        assert_eq!(
            LedgerError::JournalReplaced("/ledger/journal.ndjson".into()).to_string(),
            "the journal at /ledger/journal.ndjson was replaced during each read"
        );
        assert_eq!(
            LedgerError::ProjectionGenerationExhausted("/ledger/reservations.json".into())
                .to_string(),
            "projection generation counter is exhausted for /ledger/reservations.json"
        );
        assert_eq!(
            LedgerError::JournalSizeUnrepresentable("/ledger/journal.ndjson".into()).to_string(),
            "the size of /ledger/journal.ndjson cannot be represented"
        );
        assert_eq!(
            LedgerError::MutationLock(super::MutationLockError::BindNotificationSocket(
                io::Error::other("denied")
            ))
            .to_string(),
            "ledger mutation lock failed: Cannot bind the ledger mutation lock wait socket at 127.0.0.1:0: denied"
        );
    }

    #[test]
    fn projection_failures_keep_the_path_through_the_ledger() {
        let path = || PathBuf::from("/ledger/reservations.json");
        let json = || serde_json::Error::io(io::Error::other("denied"));
        let serialized = ProjectionError::Serialization(path(), json());
        assert_eq!(
            serialized.to_string(),
            "could not serialize projection at /ledger/reservations.json: denied"
        );
        assert_eq!(
            LedgerError::Projection(serialized).to_string(),
            "could not serialize projection at /ledger/reservations.json: denied"
        );
        for (error, expected) in [
            (
                ProjectionError::Deserialization(path(), json()),
                "could not decode projection at /ledger/reservations.json: denied",
            ),
            (
                ProjectionError::UnsupportedSchemaVersion(
                    path(),
                    crate::ids::SchemaVersion::from(3),
                ),
                "projection schema version 3 at /ledger/reservations.json is unsupported",
            ),
            (
                ProjectionError::RepositoryIdentityMismatch(path()),
                "projection at /ledger/reservations.json belongs to a different repository instance",
            ),
            (
                ProjectionError::CacheAhead(path()),
                "projection at /ledger/reservations.json is ahead of the journal. Run cargo-berth init --repair-projection to rebuild the cache from the journal.",
            ),
            (
                ProjectionError::JournalFingerprintMismatch(path()),
                "projection fingerprint at /ledger/reservations.json does not match the current journal",
            ),
        ] {
            assert_eq!(error.to_string(), expected);
            assert_eq!(
                LedgerError::Projection(error).to_string(),
                format!("projection validation failed: {expected}")
            );
        }
    }

    #[test]
    fn journal_operations_name_the_path_and_cause() {
        for (operation, expected) in [
            (
                OPEN_JOURNAL,
                "Cannot open the journal at /ledger/file: denied",
            ),
            (
                INSPECT_JOURNAL,
                "Cannot inspect the journal at /ledger/file: denied",
            ),
            (
                SEEK_JOURNAL,
                "Cannot seek in the journal at /ledger/file: denied",
            ),
            (
                CREATE_JOURNAL,
                "Cannot create the journal at /ledger/file: denied",
            ),
            (
                SYNC_JOURNAL,
                "Cannot sync the journal at /ledger/file: denied",
            ),
            (
                TRUNCATE_JOURNAL,
                "Cannot truncate the journal at /ledger/file: denied",
            ),
            (
                READ_JOURNAL,
                "Cannot read the journal at /ledger/file: denied",
            ),
        ] {
            let error =
                LedgerError::Journal(super::JournalError::Io(super::FileOperationError::new(
                    operation,
                    Path::new("/ledger/file"),
                    io::Error::other("denied"),
                )));
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn projection_operations_name_the_path_and_cause() {
        for (operation, expected) in [
            (
                CREATE_TEMPORARY_PROJECTION,
                "Cannot create the temporary projection at /ledger/file: denied",
            ),
            (
                WRITE_TEMPORARY_PROJECTION,
                "Cannot write the temporary projection at /ledger/file: denied",
            ),
            (
                REPLACE_PROJECTION,
                "Cannot replace the projection at /ledger/file: denied",
            ),
            (
                READ_PROJECTION,
                "Cannot read the projection at /ledger/file: denied",
            ),
        ] {
            let error =
                LedgerError::Projection(ProjectionError::Io(super::FileOperationError::new(
                    operation,
                    Path::new("/ledger/file"),
                    io::Error::other("denied"),
                )));
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn mutation_lock_operations_name_the_path_and_cause() {
        for (operation, expected) in [
            (
                OPEN_LOCK_WAIT_LOG,
                "ledger mutation lock failed: Cannot open the lock wait log at /ledger/file: denied",
            ),
            (
                WRITE_LOCK_WAIT_LOG,
                "ledger mutation lock failed: Cannot write the lock wait log at /ledger/file: denied",
            ),
            (
                ACQUIRE_LEDGER_MUTATION_LOCK,
                "ledger mutation lock failed: Cannot acquire the ledger mutation lock at /ledger/file: denied",
            ),
            (
                OPEN_LOCK_ACQUISITION_LOG,
                "ledger mutation lock failed: Cannot open the lock acquisition log at /ledger/file: denied",
            ),
            (
                WRITE_LOCK_ACQUISITION_LOG,
                "ledger mutation lock failed: Cannot write the lock acquisition log at /ledger/file: denied",
            ),
            (
                START_WAITER_LEDGER_MUTATION_LOCK,
                "ledger mutation lock failed: Cannot start the waiter for the ledger mutation lock at /ledger/file: denied",
            ),
            (
                OPEN_LEDGER_MUTATION_LOCK,
                "ledger mutation lock failed: Cannot open the ledger mutation lock at /ledger/file: denied",
            ),
        ] {
            let error = LedgerError::MutationLock(super::MutationLockError::Io(
                super::FileOperationError::new(
                    operation,
                    Path::new("/ledger/file"),
                    io::Error::other("denied"),
                ),
            ));
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn lock_wait_notification_names_the_udp_destination() {
        let error = LedgerError::MutationLock(super::MutationLockError::Notification {
            destination: "127.0.0.1:9999".to_owned(),
            source:      io::Error::other("denied"),
        });
        assert_eq!(
            error.to_string(),
            "ledger mutation lock failed: Cannot send the ledger mutation lock wait notification to UDP destination 127.0.0.1:9999: denied"
        );
    }

    #[test]
    fn ledger_io_message_names_the_operation_path_and_cause() {
        let error = LedgerError::io(
            "read the repository identity",
            Path::new("/repo/.git/cargo-berth/repo-instance-id"),
            io::Error::other("permission denied"),
        );
        assert_eq!(
            error.to_string(),
            "Cannot read the repository identity at /repo/.git/cargo-berth/repo-instance-id: permission denied"
        );
    }

    #[test]
    fn branch_updates_name_the_reference_repository_and_cause() {
        for (operation, reference, expected) in [
            (
                "write the kept-work reference",
                "refs/cargo-berth/kept-work/123",
                "Cannot write the kept-work reference refs/cargo-berth/kept-work/123 at /repo: git update-ref at /repo failed: locked",
            ),
            (
                "update the validated integration branch",
                "refs/heads/main",
                "Cannot update the validated integration branch refs/heads/main at /repo: git update-ref at /repo failed: locked",
            ),
        ] {
            let error = LedgerError::reference(
                operation,
                Path::new("/repo"),
                reference.to_owned(),
                GitError::CommandFailed {
                    command: "git update-ref at /repo".into(),
                    stderr:  "locked".to_owned(),
                },
            );
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn kept_work_cleanup_preserves_the_exact_journal_failure_once() {
        for operation in [
            "open the journal for append",
            "inspect the journal before append",
        ] {
            let append = LedgerError::io(
                operation,
                Path::new("/repo/.git/cargo-berth/journal.ndjson"),
                io::Error::other("permission denied"),
            );
            let cleanup = LedgerError::reference(
                "remove the kept-work reference",
                Path::new("/repo"),
                "refs/cargo-berth/kept-work/123".to_owned(),
                GitError::CommandFailed {
                    command: "git update-ref at /repo".into(),
                    stderr:  "locked".to_owned(),
                },
            );
            let error = LedgerError::KeptWorkCleanup {
                append:  Box::new(append),
                cleanup: Box::new(cleanup),
            };
            assert_eq!(
                error.to_string(),
                format!(
                    "Cannot {operation} at /repo/.git/cargo-berth/journal.ndjson: permission denied. Cannot remove the kept-work reference refs/cargo-berth/kept-work/123 at /repo: git update-ref at /repo failed: locked"
                )
            );
        }
    }

    #[test]
    fn holder_validation_names_the_observed_id_or_worktree_path() {
        let observed_id = WorktreeId::new();
        let holder = WorktreeId::new();
        let mismatch = LedgerError::WorktreeIdentityMismatch {
            path: "/work/phase".into(),
            observed_id,
            holder,
        };
        let unverified = LedgerError::WorktreeHolderUnverified {
            path: PathBuf::from("/work/phase"),
            holder,
        };
        assert_eq!(
            mismatch.to_string(),
            format!(
                "observed worktree ID {observed_id} at /work/phase does not match recorded holder ID {holder}"
            )
        );
        assert_eq!(
            unverified.to_string(),
            format!("cannot verify worktree at /work/phase as recorded holder ID {holder}")
        );
    }

    #[test]
    fn invalid_canonical_root_names_the_path() {
        let error = LedgerError::InvalidCanonicalWorktreeRoot(PathBuf::from("/work/../phase"));
        assert_eq!(
            error.to_string(),
            "worktree root /work/../phase must be an absolute normalized UTF-8 path"
        );
    }
}
