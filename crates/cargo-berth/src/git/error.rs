//! The single failure type every git query in this module returns.

use std::borrow::Cow;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
#[cfg(target_os = "linux")]
use std::io::ErrorKind;
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::str::Utf8Error;
use std::sync::Arc;
use std::sync::OnceLock;

use super::command::GitReply;
use super::constants::GIT_LOCK_EXTENSION;
use super::constants::GIT_LOCK_REFUSAL_PREFIX;
use super::constants::GIT_LOCK_REFUSAL_SUFFIX;
#[cfg(target_os = "linux")]
use super::constants::PROCESS_DESCRIPTORS_DIRECTORY;
#[cfg(target_os = "linux")]
use super::constants::PROCESS_DIRECTORY;
use crate::ids::GitObjectId;
use crate::ids::InvalidGitObjectId;
use crate::ids::InvalidReservationScopePath;
use crate::ids::RecordedAt;
use crate::ids::ReservationScopePath;
use crate::ledger::FullRefName;
use crate::scope::PathCaseError;

/// The Git query or file that supplied the field under inspection.
/// Borrow the source until a parse error needs an owned diagnostic.
#[derive(Clone, Copy)]
pub(crate) enum GitOutputSource<'a> {
    /// The running child's command description includes its working directory.
    Child(&'a str),
    /// An in-process read implements this Git query without a subprocess.
    InProcess(&'static str, &'a Path),
    /// A direct read of Git state has no associated command.
    File(&'a Path),
}

/// Decoded Git text retains the reader for later field checks.
pub(super) struct GitText {
    pub(super) source: String,
    pub(super) text:   String,
}

impl GitText {
    pub(super) fn decode(source: String, bytes: Vec<u8>) -> Result<Self, GitError> {
        let text = GitOutputSource::Child(&source).text(bytes)?;
        Ok(Self { source, text })
    }
}

impl GitOutputSource<'_> {
    pub(super) fn description(self) -> Box<str> {
        match self {
            Self::Child(description) => description.into(),
            Self::InProcess(command, root) => {
                format!("git {command} at {} (in-process)", root.display()).into_boxed_str()
            },
            Self::File(path) => format!("Git file {}", path.display()).into_boxed_str(),
        }
    }

    pub(super) fn reference(self, reference: &str) -> Result<FullRefName, GitError> {
        reference
            .parse()
            .map_err(|_| GitError::InvalidReferenceName {
                source:    self.description(),
                reference: reference.to_owned(),
            })
    }

    /// Decode a field that requires UTF-8.
    pub(crate) fn text(self, bytes: Vec<u8>) -> Result<String, GitError> {
        String::from_utf8(bytes)
            .map_err(|error| GitError::InvalidOutput(self.description(), error.utf8_error()))
    }

    /// Parse one full object ID.
    pub(crate) fn object_id(self, value: &str) -> Result<GitObjectId, GitError> {
        value
            .parse()
            .map_err(|error| GitError::InvalidObjectId(self.description(), error))
    }

    /// Parse a list with one object ID per line.
    pub(crate) fn commits(self, bytes: Vec<u8>) -> Result<Vec<GitObjectId>, GitError> {
        self.text(bytes)?
            .lines()
            .map(|line| self.object_id(line))
            .collect()
    }

    pub(crate) fn path(self, value: &str) -> Result<ReservationScopePath, GitError> {
        value
            .parse()
            .map_err(|error| GitError::InvalidReservationPath(self.description(), error))
    }

    /// Parse one file name of a list that Git printed without quotation.
    pub(crate) fn file_name(self, name: &[u8]) -> Result<ReservationScopePath, GitError> {
        let name = std::str::from_utf8(name).map_err(|_| {
            GitError::InvalidPathEncoding(
                self.description(),
                name.escape_ascii().to_string().into_boxed_str(),
            )
        })?;
        self.path(name)
    }

    pub(super) fn invalid_record(self, line: String) -> GitError {
        GitError::InvalidScopedHistoryLine {
            source: self.description(),
            line,
        }
    }
}

/// Every way a git query in this module can fail to produce a typed observation.
///
/// The variants cover four kinds of failure. Git itself could not be started or exited
/// unsuccessfully. Its output did not parse as the UTF-8 text, object ids, reference
/// names, or record grammars the caller requires. A required revision could not be
/// resolved to exactly one commit of the expected type, or a history read finished
/// without the walk it was asked for. And an operation ended without a result of its
/// own: a branch update refused because it would not fast-forward, or a parallel reader
/// that stopped before reporting.
#[derive(Debug)]
pub(crate) enum GitError {
    /// Every consumer of a snapshot sees the first unsuccessful read.
    SnapshotReadFailed(Arc<Self>),
    /// An in-process repository read failed; this is never a missing fact.
    RepositoryReadFailed {
        activity:   &'static str,
        diagnostic: String,
    },
    /// Git configuration did not supply a usable path-case policy.
    PathCase(PathCaseError),
    /// Git could not be started or read.
    Io(std::io::Error),
    /// Git completed unsuccessfully.
    CommandFailed {
        /// The failed command and its working directory.
        command: String,
        /// The diagnostic git reported.
        stderr:  String,
    },
    /// A ref write was refused by an existing Git lock; the lock is never removed.
    LockRefused(Box<GitLockRefusal>),
    /// The journal must wait for protection of the new commit.
    RecordedHeadUpdateBlocked(Box<GitLockRefusal>),
    /// Git printed non-UTF-8 output where the operation requires UTF-8.
    InvalidOutput(Box<str>, Utf8Error),
    /// Git printed text that was not a full object id.
    InvalidObjectId(Box<str>, InvalidGitObjectId),
    /// Git printed a path that cannot identify a repository-relative reservation scope.
    InvalidReservationPath(Box<str>, InvalidReservationScopePath),
    /// Git printed a file name that is not UTF-8. The second text is the escaped name.
    InvalidPathEncoding(Box<str>, Box<str>),
    /// A supplied or returned full reference name is invalid.
    InvalidReferenceName {
        source:    Box<str>,
        reference: String,
    },
    /// `cat-file --batch-check` did not classify every submitted object.
    InvalidBatchObjectCount {
        root:     PathBuf,
        expected: usize,
        actual:   usize,
    },
    /// The query returned an incomplete record.
    InvalidBatchObjectLine { source: Box<str>, line: String },
    InvalidObjectExpression {
        source:     Box<str>,
        expression: String,
    },
    /// A batched scoped-history query printed a record outside its typed grammar.
    InvalidScopedHistoryLine { source: Box<str>, line: String },
    /// The expected branch object is not an ancestor of the proposed object.
    NonFastForwardBranchUpdate {
        previous: GitObjectId,
        proposed: GitObjectId,
    },
    /// Git could not verify both objects needed for a fast-forward branch update.
    BranchUpdateObjectUnavailable {
        previous: GitObjectId,
        proposed: GitObjectId,
    },
    /// `rev-list --count` printed something that was not a commit total.
    UncountableCommitRange {
        source: String,
        /// The range whose total could not be read.
        range:  String,
    },
    /// A path-limited first-parent walk returned a commit absent from the full walk.
    ScopedCommitMissingFromTargetWalk {
        root:   PathBuf,
        commit: GitObjectId,
    },
    /// A target-history read completed without identifying its requested tip.
    MissingTargetCommitHistory { source: String, target: String },
    /// No object resolves from a required commit expression.
    MissingCommitExpression {
        root:       PathBuf,
        expression: String,
    },
    /// More than one object matches a required commit expression.
    AmbiguousCommitExpression {
        root:       PathBuf,
        expression: String,
    },
    /// A required commit expression resolves to another object type.
    WrongCommitExpressionType {
        root:        PathBuf,
        expression:  String,
        object_type: String,
    },
    /// One independent Git read ended before returning its typed observation.
    ConcurrentReadWorkerPanicked {
        root:     PathBuf,
        activity: &'static str,
    },
    /// One parallel scoped-proof worker ended before returning its typed observation.
    ScopedPatchWorkerPanicked {
        root:     PathBuf,
        activity: &'static str,
    },
}

/// Redact Git stderr before applying the byte limit.
pub(crate) fn bounded_git_stderr(stderr: &str) -> Cow<'_, str> {
    const STDERR_LIMIT: usize = 1024;
    const TRUNCATED: &str = " [stderr truncated]";

    let stderr = redact_git_stderr(stderr);
    if stderr.len() <= STDERR_LIMIT {
        return stderr;
    }
    let end = stderr.floor_char_boundary(STDERR_LIMIT - TRUNCATED.len());
    Cow::Owned(format!("{}{TRUNCATED}", &stderr[..end]))
}

fn redact_git_stderr(stderr: &str) -> Cow<'_, str> {
    if !stderr.contains('@') {
        return Cow::Borrowed(stderr);
    }

    let mut redacted = String::new();
    let mut copied = 0;
    let mut offset = 0;
    for token in stderr.split_inclusive(|character: char| {
        character.is_whitespace() || matches!(character, '"' | '`' | '<' | '>')
    }) {
        let token_start = offset;
        offset += token.len();
        // A comma can separate URLs or occur inside user-info.
        let urls = token.match_indices("://").map(|(index, separator)| {
            let scheme = token[..index]
                .rsplit(|character: char| {
                    !character.is_ascii_alphanumeric() && !matches!(character, '+' | '-' | '.')
                })
                .next()
                .unwrap_or_default();
            (index + separator.len(), scheme)
        });
        // Check the start of the token for an SSH address without a scheme.
        for (start, scheme) in std::iter::once((0, "")).chain(urls) {
            let authority = token[start..]
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default();
            let user_info = match scheme {
                "" => authority.split_once('@'),
                _ => authority.rsplit_once('@'),
            };
            let Some((user_info, host)) = user_info else {
                continue;
            };
            let password_offset = || user_info.find(':').map(|colon| colon + 1);
            let secret_offset = match scheme {
                "" if host.contains(':') => password_offset(),
                "" => None,
                _ if ["ssh", "git+ssh", "ssh+git"]
                    .iter()
                    .any(|name| scheme.eq_ignore_ascii_case(name)) =>
                {
                    password_offset()
                },
                _ => Some(0),
            };
            let Some(secret_offset) = secret_offset else {
                continue;
            };

            let user_info_start = token_start + start;
            redacted.push_str(&stderr[copied..user_info_start + secret_offset]);
            redacted.push_str("***");
            copied = user_info_start + user_info.len();
        }
    }
    if copied == 0 {
        return Cow::Borrowed(stderr);
    }
    redacted.push_str(&stderr[copied..]);
    Cow::Owned(redacted)
}

fn lookup_failure(
    f: &mut Formatter<'_>,
    root: &Path,
    expression: &str,
    reason: impl Display,
) -> fmt::Result {
    write!(
        f,
        "Commit lookup at {}: expression {expression:?} {reason}",
        root.display()
    )
}

fn worker_panic(f: &mut Formatter<'_>, root: &Path, worker: &str, activity: &str) -> fmt::Result {
    write!(
        f,
        "{worker} worker panicked while attempting to {activity} at {}",
        root.display()
    )
}

pub(super) fn command_failure(f: &mut Formatter<'_>, command: &str, stderr: &str) -> fmt::Result {
    write!(f, "{command} failed: {}", bounded_git_stderr(stderr))
}

pub(super) fn repository_read_failure(
    f: &mut Formatter<'_>,
    activity: &str,
    diagnostic: &str,
) -> fmt::Result {
    write!(f, "could not {activity}: {diagnostic}")
}

impl Display for GitError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::SnapshotReadFailed(error) => Display::fmt(error, f),
            Self::PathCase(error) => error.fmt(f),
            Self::RepositoryReadFailed {
                activity,
                diagnostic,
            } => repository_read_failure(f, activity, diagnostic),
            Self::Io(error) => error.fmt(f),
            Self::CommandFailed { command, stderr } => command_failure(f, command, stderr),
            Self::LockRefused(lock) => Display::fmt(lock, f),
            Self::RecordedHeadUpdateBlocked(lock) => lock.fmt_blocked_update(f),
            Self::InvalidOutput(source, error) => {
                write!(f, "{source}: non-UTF-8 output: {error}")
            },
            Self::InvalidObjectId(source, error) => {
                write!(f, "{source}: {error}")
            },
            Self::InvalidReservationPath(source, error) => {
                write!(f, "{source}: {error}")
            },
            Self::InvalidPathEncoding(source, name) => {
                write!(f, "{source}: file name that is not UTF-8: \"{name}\"")
            },
            Self::InvalidReferenceName { source, reference } => {
                write!(
                    f,
                    "{source}: invalid full git reference name: {reference:?}"
                )
            },
            Self::InvalidBatchObjectCount {
                root,
                expected,
                actual,
            } => write!(
                f,
                "Object lookup at {} classified {actual} objects when {expected} were submitted",
                root.display()
            ),
            Self::InvalidBatchObjectLine { source, line } => {
                write!(f, "{source}: invalid record: {line:?}")
            },
            Self::InvalidObjectExpression { source, expression } => {
                write!(f, "{source}: invalid object expression: {expression:?}")
            },
            Self::InvalidScopedHistoryLine { source, line } => {
                write!(f, "{source}: invalid scoped-history record: {line:?}")
            },
            Self::NonFastForwardBranchUpdate { previous, proposed } => write!(
                f,
                "refusing non-fast-forward branch update from {previous} to {proposed}"
            ),
            Self::BranchUpdateObjectUnavailable { previous, proposed } => write!(
                f,
                "could not verify a fast-forward branch update from {previous} to {proposed}"
            ),
            Self::UncountableCommitRange { source, range } => {
                write!(f, "{source} could not count the commits in {range}")
            },
            Self::ScopedCommitMissingFromTargetWalk { root, commit } => write!(
                f,
                "Scoped commit {commit} is outside the target first-parent walk at {}",
                root.display()
            ),
            Self::MissingTargetCommitHistory { source, target } => {
                write!(
                    f,
                    "{source} returned an empty commit history for target {target}"
                )
            },
            Self::MissingCommitExpression { root, expression } => {
                lookup_failure(f, root, expression, "does not resolve")
            },
            Self::AmbiguousCommitExpression { root, expression } => {
                lookup_failure(f, root, expression, "is ambiguous")
            },
            Self::WrongCommitExpressionType {
                root,
                expression,
                object_type,
            } => lookup_failure(
                f,
                root,
                expression,
                format_args!("resolves to a {object_type} object"),
            ),
            Self::ConcurrentReadWorkerPanicked { activity, root } => {
                worker_panic(f, root, "git read", activity)
            },
            Self::ScopedPatchWorkerPanicked { activity, root } => {
                worker_panic(f, root, "scoped patch", activity)
            },
        }
    }
}

impl std::error::Error for GitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SnapshotReadFailed(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl GitError {
    /// Git answered the lookup, but the reference cannot identify one commit.
    pub(crate) fn is_clear_target_answer(&self) -> bool {
        match self {
            Self::SnapshotReadFailed(error) => error.is_clear_target_answer(),
            Self::MissingCommitExpression { .. }
            | Self::WrongCommitExpressionType { .. }
            | Self::AmbiguousCommitExpression { .. }
            | Self::InvalidReferenceName { .. } => true,
            Self::RepositoryReadFailed { .. }
            | Self::PathCase(_)
            | Self::Io(_)
            | Self::CommandFailed { .. }
            | Self::LockRefused(_)
            | Self::RecordedHeadUpdateBlocked(_)
            | Self::InvalidOutput(..)
            | Self::InvalidObjectId(..)
            | Self::InvalidReservationPath(..)
            | Self::InvalidPathEncoding(..)
            | Self::InvalidBatchObjectCount { .. }
            | Self::InvalidBatchObjectLine { .. }
            | Self::InvalidObjectExpression { .. }
            | Self::InvalidScopedHistoryLine { .. }
            | Self::NonFastForwardBranchUpdate { .. }
            | Self::BranchUpdateObjectUnavailable { .. }
            | Self::UncountableCommitRange { .. }
            | Self::ScopedCommitMissingFromTargetWalk { .. }
            | Self::MissingTargetCommitHistory { .. }
            | Self::ConcurrentReadWorkerPanicked { .. }
            | Self::ScopedPatchWorkerPanicked { .. } => false,
        }
    }

    /// The quoted name of the file that no reservation can hold, when it caused this failure.
    pub(crate) fn unholdable_file(&self) -> Option<String> {
        match self {
            Self::InvalidReservationPath(_, error) => Some(format!("{:?}", error.as_str())),
            Self::InvalidPathEncoding(_, name) => Some(format!("\"{name}\"")),
            _ => None,
        }
    }

    pub(crate) fn file_io(operation: &'static str, path: &Path, source: std::io::Error) -> Self {
        Self::Io(std::io::Error::new(
            source.kind(),
            crate::ledger::FileOperationError::new(operation, path, source),
        ))
    }
}

/// A refused Git write and the lock observed at that refusal.
/// Holder discovery is delayed until reporting, after the ledger lock is released.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GitLockRefusal {
    path:       PathBuf,
    written:    GitLockTime,
    holders:    OnceLock<GitLockHolders>,
    diagnostic: String,
}

/// The time of the last write of the lock file.
///
/// The time stays the same until a different lock replaces the file. An agent thus receives the
/// line about this lock again only if the holders of the lock change. An age makes each line new.
#[derive(Clone, Debug, Eq, PartialEq)]
enum GitLockTime {
    Observed(RecordedAt),
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum GitLockHolders {
    OpenByProcesses(Vec<u32>),
    NoProcessHoldsIt,
    Unavailable,
}

impl GitLockRefusal {
    fn fmt_blocked_update(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("Git refused the update because ")?;
        self.fmt_lock(formatter)?;
        if matches!(self.holders.get(), Some(GitLockHolders::OpenByProcesses(_))) {
            formatter.write_str(" exists. Run the command again after these processes end.")
        } else {
            // A Git process can hold the lock without an open file.
            write!(
                formatter,
                " exists. Make sure that no Git process runs in this repository. Then remove {} and run the command again.",
                redact_git_stderr(&self.path.to_string_lossy())
            )
        }
    }

    fn fmt_lock(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} (written: ",
            redact_git_stderr(&self.path.to_string_lossy())
        )?;
        match &self.written {
            GitLockTime::Observed(time) => write!(formatter, "{time}")?,
            GitLockTime::Unavailable => formatter.write_str("unavailable")?,
        }
        formatter.write_str("; ")?;
        match self.holders.get_or_init(|| git_lock_holders(&self.path)) {
            GitLockHolders::OpenByProcesses(processes) => {
                write!(formatter, "held open by processes {processes:?}")?;
            },
            GitLockHolders::NoProcessHoldsIt => formatter.write_str("no process holds it")?,
            GitLockHolders::Unavailable => formatter.write_str("process holders unavailable")?,
        }
        formatter.write_str(")")
    }

    /// Render only a deferred refusal, never a successful maintenance result.
    pub(super) fn maintenance_notice(&self) -> String {
        format!(
            "Retention-ref maintenance deferred: {self}. The next reconciliation will retry the maintenance."
        )
    }
}

impl Display for GitLockRefusal {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("git ref write refused by lock ")?;
        self.fmt_lock(formatter)?;
        write!(formatter, ": {}", bounded_git_stderr(&self.diagnostic))
    }
}

/// Classify only Git's existing-lock refusal, preserving every other command failure.
pub(super) fn ref_write_result(repository_root: &Path, reply: &GitReply) -> Result<(), GitError> {
    if reply.output.status.success() {
        return Ok(());
    }
    Err(ref_write_failure(repository_root, reply))
}

fn ref_write_failure(repository_root: &Path, reply: &GitReply) -> GitError {
    let diagnostic = String::from_utf8_lossy(&reply.output.stderr)
        .trim()
        .to_owned();
    // Git quotes the pathname as a whole, so apostrophes within it are preserved.
    let lock_path = diagnostic
        .split_once(GIT_LOCK_REFUSAL_PREFIX)
        .and_then(|(_, refusal)| refusal.split_once(GIT_LOCK_REFUSAL_SUFFIX))
        .map(|(quoted, _)| quoted)
        .filter(|quoted| {
            Path::new(quoted)
                .extension()
                .is_some_and(|extension| extension == GIT_LOCK_EXTENSION)
        });
    if let Some(quoted) = lock_path {
        let path = repository_root.join(quoted);
        let written = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .map_or(GitLockTime::Unavailable, |time| {
                GitLockTime::Observed(RecordedAt::at(time))
            });
        return GitError::LockRefused(Box::new(GitLockRefusal {
            path,
            written,
            holders: OnceLock::new(),
            diagnostic,
        }));
    }
    GitError::CommandFailed {
        command: reply.source.clone(),
        stderr:  diagnostic,
    }
}

#[cfg(target_os = "linux")]
fn git_lock_holders(path: &Path) -> GitLockHolders {
    let Ok(path) = std::fs::canonicalize(path) else {
        return GitLockHolders::Unavailable;
    };
    let Ok(metadata) = std::fs::metadata(&path) else {
        return GitLockHolders::Unavailable;
    };
    inspect_git_lock_holders(Path::new(PROCESS_DIRECTORY), &path, metadata.uid())
}

/// An incomplete inspection of a lock-owner process cannot establish absence.
#[cfg(target_os = "linux")]
fn inspect_git_lock_holders(process_root: &Path, path: &Path, lock_owner: u32) -> GitLockHolders {
    let Ok(processes) = std::fs::read_dir(process_root) else {
        return GitLockHolders::Unavailable;
    };
    let mut holders = Vec::new();
    let mut incomplete = false;
    for process in processes {
        let Ok(process) = process else {
            incomplete = true;
            continue;
        };
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let metadata = match process.metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                incomplete = true;
                continue;
            },
        };
        let owned = metadata.uid() == lock_owner;
        let Ok(descriptors) = std::fs::read_dir(process.path().join(PROCESS_DESCRIPTORS_DIRECTORY))
        else {
            incomplete |= owned && process.path().exists();
            continue;
        };
        for descriptor in descriptors {
            match descriptor.and_then(|descriptor| std::fs::read_link(descriptor.path())) {
                Ok(target) if target == path => {
                    holders.push(pid);
                    break;
                },
                Ok(_) => {},
                Err(error) if error.kind() == ErrorKind::NotFound => {},
                Err(_) => incomplete |= owned,
            }
        }
    }
    if !holders.is_empty() {
        GitLockHolders::OpenByProcesses(holders)
    } else if incomplete {
        GitLockHolders::Unavailable
    } else {
        GitLockHolders::NoProcessHoldsIt
    }
}

#[cfg(target_os = "macos")]
#[path = "lock_holders_macos.rs"]
mod lock_holders_macos;

#[cfg(target_os = "macos")]
fn git_lock_holders(path: &Path) -> GitLockHolders { lock_holders_macos::open_file_holders(path) }

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn git_lock_holders(_: &Path) -> GitLockHolders { GitLockHolders::Unavailable }

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use std::os::unix::fs::MetadataExt as _;

    use tempfile::tempdir;

    use super::GitError;
    use super::GitLockHolders;
    use super::GitOutputSource;
    use super::Path;
    #[cfg(target_os = "linux")]
    use super::inspect_git_lock_holders;
    use crate::drift::test_support;
    use crate::git::RetentionMaintenance;
    use crate::output::CommandVerb;
    use crate::output::PostToolUseRendering;

    #[test]
    fn invalid_names_and_ambiguous_or_non_commit_targets_give_clear_answers() {
        let source = GitOutputSource::Child("git cat-file --batch-check");
        for (expression, reply) in [
            (
                "refs/heads/topic",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa blob",
            ),
            ("abcd", "abcd ambiguous"),
        ] {
            let read = crate::git::object::commit_object_resolution(source, reply)
                .and_then(|answer| answer.required(Path::new("/repo"), expression));
            assert!(
                read.is_err_and(|error| error.is_clear_target_answer()),
                "{reply}"
            );
        }
        assert!(
            GitOutputSource::Child("git for-each-ref")
                .reference("refs/heads/bad..name")
                .is_err_and(|error| error.is_clear_target_answer())
        );
    }

    #[test]
    fn worker_and_write_errors_name_the_repository() -> Result<(), Box<dyn std::error::Error>> {
        let error = GitError::ConcurrentReadWorkerPanicked {
            root:     "/repo".into(),
            activity: "read target commit history",
        };
        assert_eq!(
            error.to_string(),
            "git read worker panicked while attempting to read target commit history at /repo"
        );
        let error = super::ref_write_failure(
            Path::new("/repo"),
            &crate::git::command_fixture(Path::new("/repo"), "update-ref", 1, b"", b"refused")?,
        );
        assert_eq!(error.to_string(), "git update-ref at /repo failed: refused");
        Ok(())
    }

    #[test]
    fn malformed_fields_name_the_git_query_and_directory() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = tempdir()?;
        let root = directory.path();
        let bytes = vec![b'a', 0xff];
        let cause = String::from_utf8(bytes.clone())
            .err()
            .ok_or("expected invalid UTF-8")?;
        let error = GitOutputSource::Child(&format!("git symbolic-ref at {}", root.display()))
            .text(bytes)
            .err()
            .ok_or("expected invalid reference bytes")?;
        assert_eq!(
            error.to_string(),
            format!(
                "git symbolic-ref at {}: non-UTF-8 output: {cause}",
                root.display()
            )
        );
        let error = GitOutputSource::Child(&format!("git rev-list at {}", root.display()))
            .commits(b"bad-id\n".to_vec())
            .err()
            .ok_or("expected an invalid commit")?;
        assert_eq!(
            error.to_string(),
            format!(
                "git rev-list at {}: invalid lowercase full git object identifier: bad-id",
                root.display()
            )
        );
        let error = GitOutputSource::Child(&format!("git diff at {}", root.display()))
            .path("../outside")
            .err()
            .ok_or("expected an invalid path")?;
        assert_eq!(
            error.to_string(),
            format!(
                "git diff at {}: invalid repository-relative reservation scope path: ../outside",
                root.display()
            )
        );
        let error = GitOutputSource::InProcess("diff", root)
            .path("/outside")
            .err()
            .ok_or("expected an absolute path error")?;
        assert_eq!(
            error.to_string(),
            format!(
                "git diff at {} (in-process): invalid repository-relative reservation scope path: /outside",
                root.display()
            )
        );
        let file = root.join("MERGE_HEAD");
        let error = GitOutputSource::File(&file)
            .object_id("broken")
            .err()
            .ok_or("expected an invalid merge parent")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Git file {}: invalid lowercase full git object identifier: broken",
                file.display()
            )
        );
        Ok(())
    }

    fn blocked_update(holders: GitLockHolders) -> GitError {
        GitError::RecordedHeadUpdateBlocked(Box::new(super::GitLockRefusal {
            path:       "/repo/HEAD.lock".into(),
            written:    super::GitLockTime::Observed(super::RecordedAt::at(
                std::time::UNIX_EPOCH + std::time::Duration::from_millis(1250),
            )),
            holders:    holders.into(),
            diagnostic: String::from("File exists"),
        }))
    }

    #[test]
    fn blocked_update_names_the_processes_that_hold_the_lock() {
        assert_eq!(
            blocked_update(GitLockHolders::OpenByProcesses(vec![42, 73])).to_string(),
            "Git refused the update because /repo/HEAD.lock (written: 1970-01-01T00:00:01.250Z; held open by processes [42, 73]) exists. Run the command again after these processes end."
        );
    }

    #[test]
    fn blocked_update_names_the_lock_to_remove_and_the_check_before_it() {
        for (holders, state) in [
            (GitLockHolders::NoProcessHoldsIt, "no process holds it"),
            (GitLockHolders::Unavailable, "process holders unavailable"),
        ] {
            assert_eq!(
                blocked_update(holders).to_string(),
                format!(
                    "Git refused the update because /repo/HEAD.lock (written: 1970-01-01T00:00:01.250Z; {state}) exists. Make sure that no Git process runs in this repository. Then remove /repo/HEAD.lock and run the command again."
                )
            );
        }
    }

    #[test]
    fn command_failure_bounds_stderr_at_a_character_boundary() {
        let prefix = "a".repeat(1004);
        let error = GitError::CommandFailed {
            command: "git merge-tree at /repo".into(),
            stderr:  format!("{prefix}雪{}", "tail".repeat(12)),
        };
        assert_eq!(
            error.to_string(),
            format!("git merge-tree at /repo failed: {prefix} [stderr truncated]")
        );
    }

    #[test]
    fn command_failure_redacts_http_user_info() {
        let error = GitError::CommandFailed {
            command: "git fetch at /repo".into(),
            stderr:  concat!(
                "fatal: unable to access 'https://user:token@host/repo': ",
                "redirected to http://user:token@other/repo"
            )
            .to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "git fetch at /repo failed: fatal: unable to access 'https://***@host/repo': redirected to http://***@other/repo"
        );
    }

    #[test]
    fn command_failure_redacts_a_token_in_the_http_user_name() {
        let error = GitError::CommandFailed {
            command: "git fetch at /repo".into(),
            stderr:  "fatal: unable to access 'https://token@host'".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "git fetch at /repo failed: fatal: unable to access 'https://***@host'"
        );
    }

    #[test]
    fn command_failure_keeps_ssh_user_names_and_redacts_passwords() {
        let error = GitError::CommandFailed {
            command: "git fetch at /repo".into(),
            stderr:  concat!(
                "ssh user@host ssh://user@host user@host:repo ",
                "ssh://user:token@host user:token@host:repo"
            )
            .to_owned(),
        };
        assert_eq!(
            error.to_string(),
            concat!(
                "git fetch at /repo failed: ssh user@host ssh://user@host user@host:repo ",
                "ssh://user:***@host user:***@host:repo"
            )
        );
    }

    #[test]
    fn command_failure_redacts_user_info_for_other_schemes() {
        for scheme in ["ftp", "ftps", "custom"] {
            let error = GitError::CommandFailed {
                command: "git fetch at /repo".into(),
                stderr:  format!("fatal: '{scheme}://user:token@host'"),
            };
            assert_eq!(
                error.to_string(),
                format!("git fetch at /repo failed: fatal: '{scheme}://***@host'")
            );
        }
    }

    #[test]
    fn command_failure_keeps_user_names_for_git_ssh_schemes() {
        for scheme in ["git+ssh", "ssh+git"] {
            let error = GitError::CommandFailed {
                command: "git fetch at /repo".into(),
                stderr:  format!("fatal: '{scheme}://user:token@host'"),
            };
            assert_eq!(
                error.to_string(),
                format!("git fetch at /repo failed: fatal: '{scheme}://user:***@host'")
            );
        }
    }

    #[test]
    fn command_failure_redacts_each_url_in_a_comma_separated_list() {
        let error = GitError::CommandFailed {
            command: "git fetch at /repo".into(),
            stderr:  "fatal: https://one,two@host/repo,git+ssh://user:token@other/repo".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "git fetch at /repo failed: fatal: https://***@host/repo,git+ssh://user:***@other/repo"
        );
    }

    #[test]
    fn command_failure_keeps_plain_urls() {
        let error = GitError::CommandFailed {
            command: "git fetch at /repo".into(),
            stderr:  "fatal: unable to access 'https://host:8443/repo/user@team?contact=user@host'"
                .to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "git fetch at /repo failed: fatal: unable to access 'https://host:8443/repo/user@team?contact=user@host'"
        );
    }

    #[test]
    fn command_failure_redacts_user_info_before_truncation() {
        let token = "secret".repeat(200);
        let error = GitError::CommandFailed {
            command: "git fetch at /repo".into(),
            stderr:  format!("fatal: unable to access 'https://{token}@host'"),
        };
        assert_eq!(
            error.to_string(),
            "git fetch at /repo failed: fatal: unable to access 'https://***@host'"
        );
    }

    #[test]
    fn history_and_batch_errors_name_the_read() -> Result<(), Box<dyn std::error::Error>> {
        let commit = "1111111111111111111111111111111111111111".parse()?;
        assert_eq!(
            GitError::ScopedCommitMissingFromTargetWalk {
                root: "/repo".into(),
                commit
            }
            .to_string(),
            "Scoped commit 1111111111111111111111111111111111111111 is outside the target first-parent walk at /repo"
        );
        assert_eq!(
            GitError::UncountableCommitRange {
                source: "git rev-list at /repo".into(),
                range:  "a..b".into(),
            }
            .to_string(),
            "git rev-list at /repo could not count the commits in a..b"
        );
        assert_eq!(
            GitError::InvalidBatchObjectCount {
                root:     "/repo".into(),
                expected: 2,
                actual:   1,
            }
            .to_string(),
            "Object lookup at /repo classified 1 objects when 2 were submitted"
        );
        Ok(())
    }

    #[test]
    fn empty_target_history_names_the_target() {
        assert_eq!(
            GitError::MissingTargetCommitHistory {
                source: "git rev-list at /repo".into(),
                target: "refs/heads/landing".to_owned(),
            }
            .to_string(),
            "git rev-list at /repo returned an empty commit history for target refs/heads/landing",
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_uninspectable_lock_owner_process_prevents_a_no_holder_diagnosis()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = tempfile::tempdir()?;
        let lock = scratch.path().join("packed-refs.lock");
        std::fs::write(&lock, b"")?;
        let process = scratch.path().join("123");
        std::fs::create_dir(&process)?;
        // A surviving owner process whose descriptor directory cannot be read.
        std::fs::write(process.join("fd"), b"unavailable")?;
        let owner = std::fs::metadata(&lock)?.uid();
        assert!(matches!(
            inspect_git_lock_holders(scratch.path(), &lock, owner),
            GitLockHolders::Unavailable
        ));
        std::fs::remove_file(process.join("fd"))?;
        std::fs::create_dir(process.join("fd"))?;
        assert!(matches!(
            inspect_git_lock_holders(scratch.path(), &lock, owner),
            GitLockHolders::NoProcessHoldsIt
        ));
        Ok(())
    }
    #[test]
    fn deferred_feedback_is_added_once_without_deduplicating_the_primary_answer()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = tempfile::tempdir()?;
        let lock = scratch.path().join("packed-refs.lock");
        std::fs::write(&lock, b"")?;
        let diagnostic = format!("Unable to create '{}': File exists", lock.display());
        let GitError::LockRefused(refusal) = super::ref_write_failure(
            scratch.path(),
            &crate::git::command_fixture(
                scratch.path(),
                "update-ref",
                1,
                b"",
                diagnostic.as_bytes(),
            )?,
        ) else {
            return Err("expected a typed refusal".into());
        };
        let notice = refusal.maintenance_notice();
        let maintenance = RetentionMaintenance::defer_retention(refusal);
        let output = crate::output::OutputEnvelope::invalid_input(CommandVerb::Drift, &notice)
            .with_retention_maintenance(&maintenance)
            .with_retention_maintenance(&maintenance);
        let published = serde_json::to_value(&output)?;
        let message = published["message"].as_str().ok_or("message")?;
        assert_eq!(
            message
                .matches("Retention-ref maintenance deferred:")
                .count(),
            2,
            "the primary answer is independent of the single attached maintenance outcome"
        );
        let Ok(PostToolUseRendering::Feedback { detail, .. }) = output.post_tool_use_rendering()
        else {
            return Err("expected hook feedback".into());
        };
        assert_eq!(
            detail
                .matches("Retention-ref maintenance deferred:")
                .count(),
            2,
            "rendering must not suppress maintenance because the primary answer contains the same text"
        );
        let plain = crate::output::OutputEnvelope::invalid_input(CommandVerb::Drift, "primary")
            .with_retention_maintenance(&maintenance)
            .with_retention_maintenance(&maintenance);
        assert_eq!(
            plain
                .render_text()
                .matches("Retention-ref maintenance deferred:")
                .count(),
            1
        );
        let report = test_support::permitted_report(
            &serde_json::json!({"status": "not_needed"}),
            &serde_json::json!([]),
        )?;
        let refreshed = test_support::drift_envelope(report)
            .with_retention_maintenance(&maintenance)
            .with_alerts(Vec::new());
        let published = serde_json::to_value(&refreshed)?;
        assert_eq!(
            published["presentation"]["blocks"]
                .as_array()
                .ok_or("presentation blocks")?
                .len(),
            1,
            "refreshing alerts must not bake maintenance into the primary presentation"
        );
        Ok(())
    }
}
