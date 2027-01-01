//! The non-recyclable identities stored beside the journal and in each worktree.

use std::collections::BTreeSet;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;

use uuid::Uuid;

use super::authorization::EditAuthorization;
use super::authorization::ResolvedEditAuthorization;
use super::checkout_entry::BirthMark;
use super::checkout_entry::CheckoutEntry;
use super::constants::WORKTREE_ID_FILE_NAME;
use super::error::LedgerError;
use super::journal::JournalReplay;
use super::worktree_context::WorktreeContext;
use crate::ids::RepoInstanceId;
use crate::ids::WorktreeId;
use crate::ids::WorktreeKind;

/// A stored worktree identity paired with its separate worktree role.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WorktreeIdentity {
    /// The opaque identity issued for this administrative directory instance.
    pub(crate) id: WorktreeId,
    /// Whether this is the main or a linked worktree.
    kind:          WorktreeKind,
}

pub(super) fn read_repo_instance_id(path: &Path) -> Result<RepoInstanceId, LedgerError> {
    fs::read_to_string(path)
        .map_err(LedgerError::io_at("read the repository identity", path))?
        .trim()
        .parse()
        .map_err(|error| LedgerError::InvalidRepoInstanceId(path.to_owned(), error))
}

pub(super) fn validate_journal_repository(
    path: &Path,
    repo_instance_id: RepoInstanceId,
    replay: &JournalReplay,
) -> Result<(), LedgerError> {
    validate_repositories(path, repo_instance_id, &replay.repositories)
}

pub(super) fn validate_repositories(
    path: &Path,
    repo_instance_id: RepoInstanceId,
    repositories: &BTreeSet<RepoInstanceId>,
) -> Result<(), LedgerError> {
    match repositories
        .iter()
        .find(|&&recorded| recorded != repo_instance_id)
    {
        Some(&recorded) => Err(LedgerError::RepositoryIdentityMismatch {
            path: path.to_owned(),
            recorded,
            expected: repo_instance_id,
        }),
        None => Ok(()),
    }
}

/// Read or create the clone-wide identity stored beside the journal.
pub(super) fn read_or_create_repo_instance_id(path: &Path) -> Result<RepoInstanceId, LedgerError> {
    match fs::read_to_string(path) {
        Ok(identifier) => identifier
            .trim()
            .parse()
            .map_err(|error| LedgerError::InvalidRepoInstanceId(path.to_owned(), error)),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let repo_instance_id = RepoInstanceId::new();
            let mut identity_file = match OpenOptions::new().write(true).create_new(true).open(path)
            {
                Ok(identity_file) => identity_file,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    return read_or_create_repo_instance_id(path);
                },
                Err(error) => {
                    return Err(LedgerError::io(
                        "create the repository identity",
                        path,
                        error,
                    ));
                },
            };
            identity_file
                .write_all(format!("{repo_instance_id}\n").as_bytes())
                .map_err(LedgerError::io_at("write the repository identity", path))?;
            identity_file
                .sync_all()
                .map_err(LedgerError::io_at("sync the repository identity", path))?;
            Ok(repo_instance_id)
        },
        Err(error) => Err(LedgerError::io("read the repository identity", path, error)),
    }
}

/// Only a verified entry can restore a missing Git file.
pub(super) enum CheckoutIdentityObservation {
    Git(WorktreeId),
    Entry { id: WorktreeId, mark: BirthMark },
    Missing(BirthMark),
    DifferentRegistration(BirthMark),
    UnknownBirthMark(BirthMark),
}

/// A failed read is an error. Only a missing recording lets post-commit drift stand aside.
pub(crate) enum RecordedIdentity {
    Present(WorktreeId),
    Absent,
}

impl RecordedIdentity {
    pub(crate) fn require(self, context: &WorktreeContext) -> Result<WorktreeId, LedgerError> {
        match self {
            Self::Present(id) => Ok(id),
            Self::Absent => Err(LedgerError::io(
                "read the worktree identity",
                &context
                    .administrative_directory()
                    .join(WORKTREE_ID_FILE_NAME),
                ErrorKind::NotFound.into(),
            )),
        }
    }

    pub(crate) fn observe(context: &WorktreeContext) -> Result<Self, LedgerError> {
        Self::registered(
            context.common_git_directory(),
            context.administrative_directory(),
            context.worktree_kind(),
        )
    }

    pub(crate) fn git(directory: &Path) -> Result<Self, LedgerError> {
        let path = directory.join(WORKTREE_ID_FILE_NAME);
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => read_git_identity(directory).map(Self::Present),
            Ok(_) => Err(LedgerError::io(
                "read the worktree identity",
                &path,
                io::Error::other("expected a regular file"),
            )),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::Absent),
            Err(error) => Err(LedgerError::io(
                "inspect the worktree identity",
                &path,
                error,
            )),
        }
    }

    pub(crate) fn registered(
        common: &Path,
        directory: &Path,
        kind: WorktreeKind,
    ) -> Result<Self, LedgerError> {
        Ok(match observe_checkout_identity(common, directory, kind)? {
            CheckoutIdentityObservation::Git(id)
            | CheckoutIdentityObservation::Entry { id, .. } => Self::Present(id),
            CheckoutIdentityObservation::Missing(_)
            | CheckoutIdentityObservation::DifferentRegistration(_)
            | CheckoutIdentityObservation::UnknownBirthMark(_) => Self::Absent,
        })
    }
}

/// Return the identity without restoring or creating a file.
pub(crate) fn read_worktree_identity(context: &WorktreeContext) -> Result<WorktreeId, LedgerError> {
    RecordedIdentity::observe(context)?.require(context)
}

fn observe_checkout_identity(
    common: &Path,
    directory: &Path,
    kind: WorktreeKind,
) -> Result<CheckoutIdentityObservation, LedgerError> {
    match RecordedIdentity::git(directory)? {
        RecordedIdentity::Present(id) => Ok(CheckoutIdentityObservation::Git(id)),
        RecordedIdentity::Absent => CheckoutEntry::observe(common, directory, kind),
    }
}

/// Resolve the checkout identity and restore its Git file when necessary.
pub(crate) fn worktree_identity(
    context: &WorktreeContext,
) -> Result<WorktreeIdentity, LedgerError> {
    Ok(WorktreeIdentity {
        id:   create_or_read_worktree_id(context)?,
        kind: context.worktree_kind(),
    })
}

/// Resolve the worktree and coordination-run ids recorded by a journal mutation.
pub(crate) fn resolve_identity(
    worktree_context: &WorktreeContext,
) -> Result<ResolvedEditAuthorization, LedgerError> {
    let worktree_identity = worktree_identity(worktree_context)?;
    let edit_authorization =
        EditAuthorization::resolve_for_worktree(worktree_context, worktree_identity.id);
    Ok(ResolvedEditAuthorization::for_edit_authorization(
        worktree_identity.id,
        edit_authorization,
    ))
}

/// Create the worktree's identity on first use and read it on every later one.
fn create_or_read_worktree_id(context: &WorktreeContext) -> Result<WorktreeId, LedgerError> {
    let directory = context.administrative_directory();
    let kind = context.worktree_kind();
    let observed = observe_checkout_identity(context.common_git_directory(), directory, kind)?;
    let (id, mark) = match observed {
        CheckoutIdentityObservation::Git(id) => return Ok(id),
        CheckoutIdentityObservation::Entry { id, mark } => (id, mark),
        CheckoutIdentityObservation::Missing(mark)
        | CheckoutIdentityObservation::DifferentRegistration(mark)
        | CheckoutIdentityObservation::UnknownBirthMark(mark) => (WorktreeId::new(), mark),
    };
    let path = directory.join(WORKTREE_ID_FILE_NAME);
    let temporary = path.with_extension(format!("{}.tmp", Uuid::now_v7()));
    let file = File::create_new(&temporary).map_err(LedgerError::io_at(
        "create the worktree identity",
        &temporary,
    ))?;
    let result = write_identity(file, id)
        .and_then(|()| publish_identity(fs::hard_link(&temporary, &path), &path, id));
    drop(fs::remove_file(temporary));
    match result {
        Ok(()) => {},
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            return read_worktree_identity(context);
        },
        Err(error) => return Err(LedgerError::io("write the worktree identity", &path, error)),
    }
    let current_mark = BirthMark::read(directory, kind);
    if current_mark.as_ref().ok() != Some(&mark) {
        if read_git_identity(directory).is_ok_and(|current| current == id) {
            drop(fs::remove_file(&path));
        }
        current_mark?;
        let error = io::Error::other("checkout birth mark changed");
        return Err(LedgerError::io(
            "verify the identity",
            &directory.join("commondir"),
            error,
        ));
    }
    Ok(id)
}

fn write_identity(mut file: File, id: WorktreeId) -> io::Result<()> {
    writeln!(file, "{id}")?;
    file.sync_all()
}

/// A hard link exposes the complete file at once. A file system without hard links needs exclusive
/// creation.
fn publish_identity(link: io::Result<()>, path: &Path, id: WorktreeId) -> io::Result<()> {
    match link {
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::Unsupported | ErrorKind::PermissionDenied
            ) =>
        {
            write_identity(File::create_new(path)?, id)
        },
        result => result,
    }
}

/// Read an existing worktree identity without creating a replacement.
fn read_git_identity(administrative_directory: &Path) -> Result<WorktreeId, LedgerError> {
    let path = administrative_directory.join(WORKTREE_ID_FILE_NAME);
    fs::read_to_string(&path)
        .map_err(LedgerError::io_at("read the worktree identity", &path))?
        .trim()
        .parse()
        .map_err(|error| LedgerError::InvalidWorktreeId(path, error))
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;

    use tempfile::tempdir;

    use super::Path;
    use super::WorktreeContext;
    use super::validate_repositories;
    use super::worktree_identity;
    use crate::ids::RepoInstanceId;
    use crate::ids::WorktreeId;
    use crate::ids::WorktreeKind;
    use crate::ledger::constants::LEDGER_DIRECTORY_NAME;

    #[test]
    fn a_read_only_ledger_keeps_the_git_file_answers() -> std::io::Result<()> {
        let directory = tempdir()?;
        fs::write(directory.path().join(".git"), "gitdir: .")?;
        let context = WorktreeContext::discover(directory.path()).expect("discover the checkout");
        let ledger = directory.path().join(LEDGER_DIRECTORY_NAME);
        fs::create_dir(&ledger)?;
        let original = fs::metadata(&ledger)?.permissions();
        fs::set_permissions(&ledger, fs::Permissions::from_mode(0o555))?;
        let identity = worktree_identity(&context).expect("create the Git identity");
        let saved = super::read_git_identity(directory.path()).expect("read the identity");
        assert_eq!(saved, identity.id);
        fs::set_permissions(ledger, original)
    }

    #[test]
    fn exclusive_creation_without_hard_links() {
        let directory = tempdir().expect("create a directory");
        let path = directory.path().join(super::WORKTREE_ID_FILE_NAME);
        let id = WorktreeId::new();
        let publish = || super::publish_identity(Err(ErrorKind::Unsupported.into()), &path, id);
        publish().expect("create the identity");
        let saved = super::read_git_identity(directory.path()).expect("read the identity");
        assert_eq!(saved, id);
        let error = publish().expect_err("preserve the first file");
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
    }

    #[test]
    fn journal_validation_names_both_repository_instances() {
        let expected = RepoInstanceId::new();
        let recorded = RepoInstanceId::new();
        let repositories = BTreeSet::from([expected, recorded]);
        let result = validate_repositories(Path::new("/repo/journal"), expected, &repositories);
        assert_eq!(
            result.as_ref().err().map(ToString::to_string),
            Some(format!(
                "journal at /repo/journal records repository instance {recorded}, but the ledger expects {expected}"
            ))
        );
    }

    #[test]
    fn recycled_administrative_directory_creates_a_new_worktree_identity() {
        let temporary_directory = tempdir().expect("temporary directory should exist");
        let administrative_directory = temporary_directory.path().join("worktrees").join("phase");
        fs::create_dir_all(&administrative_directory)
            .expect("administrative directory should exist");
        fs::write(administrative_directory.join("commondir"), "../..\n").expect("write commondir");
        fs::write(
            temporary_directory.path().join(".git"),
            "gitdir: worktrees/phase",
        )
        .expect("write the Git locator");
        let context = WorktreeContext::discover(temporary_directory.path()).expect("find checkout");
        let first_identity = worktree_identity(&context).expect("first identity should be created");

        fs::remove_dir_all(&administrative_directory)
            .expect("administrative directory should prune");
        fs::create_dir_all(&administrative_directory)
            .expect("administrative directory should recreate");
        fs::write(administrative_directory.join("commondir"), "../..\n").expect("write commondir");
        let second_identity =
            worktree_identity(&context).expect("second identity should be created");

        assert_ne!(first_identity.id, second_identity.id);
        assert_eq!(second_identity.kind, WorktreeKind::Linked);
    }
}
