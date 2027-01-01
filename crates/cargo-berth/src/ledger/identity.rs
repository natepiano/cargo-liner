//! Repository and checkout identities in the shared ledger.

use std::collections::BTreeSet;
use std::fs;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use super::authorization::ResolvedEditAuthorization;
use super::birth_mark::BirthMark;
use super::checkout_entry::CheckoutEntry;
use super::constants::LEDGER_DIRECTORY_NAME;
use super::constants::LOCK_FILE_NAME;
use super::constants::MUTATING_VERB_CONTENTION_TOLERANCE;
use super::constants::WORKTREE_ID_FILE_NAME;
use super::error::LedgerError;
use super::journal::JournalReplay;
use super::lock::MutationLock;
use super::preparation;
use super::renamed_entry::DisplacedEntries;
use super::renamed_entry::Recovery;
use super::worktree_context::MarkerObservation;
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

/// Keep the marker that the check saw when it identified the caller.
#[derive(Clone, Copy)]
pub(crate) struct CheckIdentity {
    pub(crate) caller: ResolvedEditAuthorization,
    pub(crate) marker: MarkerObservation,
}

impl CheckIdentity {
    pub(crate) fn read(context: &WorktreeContext) -> Result<Self, LedgerError> {
        let id = worktree_identity(context)?.id;
        let marker = context.observe_marker(id);
        let caller = ResolvedEditAuthorization::resolve_for_worktree(context, id, || marker);
        Ok(Self { caller, marker })
    }
}

/// Read the old file first during upgrades and after a rollback.
pub(super) enum CheckoutIdentityObservation {
    Git(WorktreeId),
    Entry(WorktreeId),
    Missing(BirthMark),
    DifferentRegistration {
        mark:     BirthMark,
        previous: BirthMark,
    },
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
                &CheckoutEntry::for_context(context).identity_path(),
                ErrorKind::NotFound.into(),
            )),
        }
    }

    pub(crate) fn observe(context: &WorktreeContext) -> Result<Self, LedgerError> {
        let observed = probe(
            context.common_git_directory(),
            context.administrative_directory(),
            context.worktree_kind(),
        )?;
        Ok(Self::from_observation(observed))
    }

    pub(super) fn git(directory: &Path) -> Result<Self, LedgerError> {
        match read_git_identity(directory) {
            Ok(id) => Ok(Self::Present(id)),
            Err(LedgerError::Io(error)) if error.cause().kind() == ErrorKind::NotFound => {
                Self::after_not_found(directory)
            },
            Err(error) => Err(error),
        }
    }

    /// An older program can restore the Git file between the first read and the entry lookup.
    fn after_not_found(directory: &Path) -> Result<Self, LedgerError> {
        let path = directory.join(WORKTREE_ID_FILE_NAME);
        match path.symlink_metadata() {
            Ok(_) => read_git_identity(directory).map(Self::Present),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::Absent),
            Err(error) => Err(LedgerError::io(
                "inspect the worktree identity",
                &path,
                error,
            )),
        }
    }

    pub(crate) fn registered(
        displaced: &mut DisplacedEntries,
        common: &Path,
        directory: &Path,
        kind: WorktreeKind,
    ) -> Result<Self, LedgerError> {
        recover_identity(common, directory, kind, displaced, Duration::ZERO)
    }

    const fn from_observation(observed: CheckoutIdentityObservation) -> Self {
        match observed {
            CheckoutIdentityObservation::Git(id) | CheckoutIdentityObservation::Entry(id) => {
                Self::Present(id)
            },
            CheckoutIdentityObservation::Missing(_)
            | CheckoutIdentityObservation::DifferentRegistration { .. } => Self::Absent,
        }
    }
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

/// Read an identity without issuing a new one.
pub(crate) fn read_worktree_identity(context: &WorktreeContext) -> Result<WorktreeId, LedgerError> {
    RecordedIdentity::observe(context)?.require(context)
}

/// Recover a renamed holder without creating an identity for an unknown holder.
pub(crate) fn recover_worktree_identity(
    context: &WorktreeContext,
) -> Result<WorktreeId, LedgerError> {
    recover_identity(
        context.common_git_directory(),
        context.administrative_directory(),
        context.worktree_kind(),
        &mut DisplacedEntries::default(),
        MUTATING_VERB_CONTENTION_TOLERANCE,
    )?
    .require(context)
}

fn recover_identity(
    common: &Path,
    directory: &Path,
    kind: WorktreeKind,
    displaced: &mut DisplacedEntries,
    tolerance: Duration,
) -> Result<RecordedIdentity, LedgerError> {
    let observed = probe(common, directory, kind)?;
    if kind == WorktreeKind::Linked
        && let CheckoutIdentityObservation::Missing(mark)
        | CheckoutIdentityObservation::DifferentRegistration { mark, .. } = observed
    {
        if let Recovery::Candidate(source) = displaced.find(common, mark)? {
            serialized(common, tolerance, || {
                DisplacedEntries::recover(common, directory, mark, &source)
            })?;
        }
        // Another caller can move the entry after the first probe and before the search.
        return probe(common, directory, kind).map(RecordedIdentity::from_observation);
    }
    Ok(RecordedIdentity::from_observation(observed))
}

fn probe(
    common: &Path,
    directory: &Path,
    kind: WorktreeKind,
) -> Result<CheckoutIdentityObservation, LedgerError> {
    match RecordedIdentity::git(directory)? {
        RecordedIdentity::Present(id) => Ok(CheckoutIdentityObservation::Git(id)),
        RecordedIdentity::Absent => CheckoutEntry::observe(common, directory, kind),
    }
}

fn serialized<T>(
    common: &Path,
    tolerance: Duration,
    action: impl FnOnce() -> Result<T, LedgerError>,
) -> Result<T, LedgerError> {
    let ledger = common.join(LEDGER_DIRECTORY_NAME);
    let path = ledger.join(LOCK_FILE_NAME);
    if preparation::holds_validation_lock(&ledger) {
        return action();
    }
    fs::create_dir_all(&ledger).map_err(LedgerError::io_at("create the ledger", &ledger))?;
    let _lock = MutationLock::acquire(&path, tolerance)?;
    action()
}

/// Resolve the checkout identity before selecting a run.
pub(crate) fn worktree_identity(
    context: &WorktreeContext,
) -> Result<WorktreeIdentity, LedgerError> {
    Ok(WorktreeIdentity {
        id:   create_or_read_worktree_id(context)?,
        kind: context.worktree_kind(),
    })
}

/// Resolve the checkout before selecting a run for a journal mutation.
pub(crate) fn resolve_identity(
    context: &WorktreeContext,
) -> Result<ResolvedEditAuthorization, LedgerError> {
    Ok(authorization_for_identity(
        context,
        worktree_identity(context)?.id,
    ))
}

/// Use the known identity without another lookup or lock acquisition.
pub(crate) fn authorization_for_identity(
    context: &WorktreeContext,
    id: WorktreeId,
) -> ResolvedEditAuthorization {
    ResolvedEditAuthorization::resolve_for_worktree(context, id, || context.observe_marker(id))
}

fn create_or_read_worktree_id(context: &WorktreeContext) -> Result<WorktreeId, LedgerError> {
    if let RecordedIdentity::Present(id) = RecordedIdentity::observe(context)? {
        return Ok(id);
    }
    serialized(
        context.common_git_directory(),
        MUTATING_VERB_CONTENTION_TOLERANCE,
        || ensure_locked(context),
    )
}

/// The caller holds this checkout's ledger lock.
pub(super) fn ensure_locked(context: &WorktreeContext) -> Result<WorktreeId, LedgerError> {
    let common = context.common_git_directory();
    let directory = context.administrative_directory();
    let kind = context.worktree_kind();
    let observed = probe(common, directory, kind)?;
    let mark = match observed {
        CheckoutIdentityObservation::Git(id) | CheckoutIdentityObservation::Entry(id) => {
            return Ok(id);
        },
        CheckoutIdentityObservation::Missing(mark)
        | CheckoutIdentityObservation::DifferentRegistration { mark, .. } => mark,
    };
    if kind == WorktreeKind::Linked {
        let mut displaced = DisplacedEntries::default();
        if let Recovery::Candidate(source) = displaced.find(common, mark)? {
            DisplacedEntries::recover(common, directory, mark, &source)?;
            return read_worktree_identity(context);
        }
        if let CheckoutIdentityObservation::DifferentRegistration { previous, .. } = observed {
            displaced.protect(common, previous)?;
        }
    }
    CheckoutEntry::create(context, mark)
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
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;

    use tempfile::tempdir;

    use super::Path;
    use super::RecordedIdentity;
    use super::WORKTREE_ID_FILE_NAME;
    use super::WorktreeContext;
    use super::validate_repositories;
    use super::worktree_identity;
    use crate::ids::RepoInstanceId;
    use crate::ids::WorktreeId;
    use crate::ids::WorktreeKind;
    use crate::ledger::constants::LOCK_FILE_NAME;

    #[test]
    fn a_read_only_ledger_keeps_the_git_file_answers() -> std::io::Result<()> {
        let directory = tempdir()?;
        fs::write(directory.path().join(".git"), "gitdir: .")?;
        let context = WorktreeContext::discover(directory.path()).expect("discover the checkout");
        let ledger = context.ledger_directory();
        fs::create_dir(&ledger)?;
        let git = directory.path().join(WORKTREE_ID_FILE_NAME);
        let saved = WorktreeId::new();
        let original = fs::metadata(&ledger)?.permissions();
        fs::set_permissions(&ledger, fs::Permissions::from_mode(0o555))?;
        let error = worktree_identity(&context).expect_err("first creation needs the ledger lock");
        assert!(
            error
                .to_string()
                .contains(&ledger.join(LOCK_FILE_NAME).display().to_string())
        );
        assert!(!git.try_exists()?);
        fs::write(&git, saved.to_string())?;
        let identity = worktree_identity(&context).expect("read the Git identity");
        assert_eq!(identity.id, saved);
        assert!(git.is_file());
        fs::set_permissions(ledger, original)?;
        assert_eq!(
            worktree_identity(&context)
                .expect("read without migration")
                .id,
            saved
        );
        assert!(git.is_file());
        Ok(())
    }

    #[test]
    fn the_registry_reads_an_identity_restored_after_not_found() -> std::io::Result<()> {
        let directory = tempdir()?;
        let id = WorktreeId::new();
        fs::write(directory.path().join("saved"), id.to_string())?;
        symlink("saved", directory.path().join(WORKTREE_ID_FILE_NAME))?;
        assert!(matches!(
            RecordedIdentity::after_not_found(directory.path()),
            Ok(RecordedIdentity::Present(found)) if found == id
        ));
        Ok(())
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
        fs::File::open(administrative_directory.join("commondir"))
            .expect("open the new registration")
            .set_modified(std::time::UNIX_EPOCH)
            .expect("give the registration a distinct time");
        let second_identity =
            worktree_identity(&context).expect("second identity should be created");

        assert_ne!(first_identity.id, second_identity.id);
        assert_eq!(second_identity.kind, WorktreeKind::Linked);
    }
}
