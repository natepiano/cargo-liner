//! Repository and checkout identities in the shared ledger.

use std::collections::BTreeSet;
use std::fs;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;

use super::authorization::ResolvedEditAuthorization;
use super::birth_mark::Registration;
use super::checkout_entry::CheckoutEntry;
use super::checkout_names::WORKTREE_ID_FILE_NAME;
use super::constants::LOCK_FILE_NAME;
use super::constants::MUTATING_VERB_CONTENTION_TOLERANCE;
use super::error::LedgerError;
use super::journal::JournalReplay;
use super::lock::MutationLock;
use super::preparation;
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
        let mut marker = None;
        let caller = Self::select(context, id, |observed| marker = Some(observed))?;
        // A held check also needs the marker when a session or the environment supplied the run.
        let marker = marker.unwrap_or_else(|| context.observe_marker(id));
        Ok(Self { caller, marker })
    }

    pub(crate) fn claim_caller(
        context: &WorktreeContext,
    ) -> Result<ResolvedEditAuthorization, LedgerError> {
        Self::select(context, worktree_identity(context)?.id, |_| {})
    }

    // Only a caller that needs the marker to select a run must stop on a read error.
    fn select(
        context: &WorktreeContext,
        id: WorktreeId,
        observe: impl FnOnce(MarkerObservation),
    ) -> Result<ResolvedEditAuthorization, LedgerError> {
        let mut selection = Ok(());
        let caller = ResolvedEditAuthorization::resolve_for_worktree(context, id, || match context
            .read_marker(id)
        {
            Ok(marker) => {
                observe(marker);
                marker
            },
            Err((source, error)) => {
                selection = Err(error);
                MarkerObservation::Unreadable(source)
            },
        });
        selection.map(|()| caller)
    }
}

pub(crate) enum IdentityLookup {
    Found(WorktreeId, Registration),
    Missing(Registration),
}

/// Reconciliation creates a missing identity under the ledger lock.
/// The post-commit worker only reads the identity and reports an error if it is absent.
pub(super) enum RecordedIdentity {
    Present(WorktreeId),
    Absent,
}

impl RecordedIdentity {
    fn require(self, context: &WorktreeContext) -> Result<WorktreeId, LedgerError> {
        match self {
            Self::Present(id) => Ok(id),
            Self::Absent => Err(LedgerError::io(
                "read the worktree identity",
                &CheckoutEntry::for_context(context)?.identity_path(),
                ErrorKind::NotFound.into(),
            )),
        }
    }

    fn observe(context: &WorktreeContext) -> Result<Self, LedgerError> {
        Ok(match IdentityLookup::observe(context)? {
            IdentityLookup::Found(id, _) => Self::Present(id),
            IdentityLookup::Missing(_) => Self::Absent,
        })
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

    /// Check for an older program that restored the Git file during the entry read.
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
}

impl IdentityLookup {
    pub(crate) fn observe(context: &WorktreeContext) -> Result<Self, LedgerError> {
        Self::registered(
            context.common_git_directory(),
            context.administrative_directory(),
            context.worktree_kind(),
        )
    }

    pub(crate) fn registered(
        common: &Path,
        directory: &Path,
        kind: WorktreeKind,
    ) -> Result<Self, LedgerError> {
        let registration = Registration::read(directory, kind)?;
        Self::lookup(common, directory, registration)
    }

    fn lookup(
        common: &Path,
        directory: &Path,
        registration: Registration,
    ) -> Result<Self, LedgerError> {
        let git = read_git_identity(directory);
        let entry = CheckoutEntry::registered(common, registration)?;
        let from_git = |id| {
            registration.verify(directory)?;
            Ok(Self::Found(id, registration))
        };
        match git {
            Ok(id) => return from_git(id),
            Err(LedgerError::Io(error)) if error.cause().kind() == ErrorKind::NotFound => {},
            Err(error) => return Err(error),
        }
        let saved = entry.observe(registration.mark());
        if let RecordedIdentity::Present(id) = RecordedIdentity::after_not_found(directory)? {
            return from_git(id);
        }
        Ok(match saved? {
            RecordedIdentity::Present(id) => Self::Found(id, registration),
            RecordedIdentity::Absent => Self::Missing(registration),
        })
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
    let mark = match IdentityLookup::observe(context)? {
        IdentityLookup::Found(id, _) => return Ok(id),
        IdentityLookup::Missing(mark) => mark,
    };
    let ledger = context.ledger_directory();
    if preparation::holds_validation_lock(&ledger) {
        return create_after_wait(context, mark);
    }
    fs::create_dir_all(&ledger).map_err(LedgerError::io_at("create the ledger", &ledger))?;
    let _lock = MutationLock::acquire(
        &ledger.join(LOCK_FILE_NAME),
        MUTATING_VERB_CONTENTION_TOLERANCE,
    )?;
    create_after_wait(context, mark)
}

fn create_after_wait(
    context: &WorktreeContext,
    mark: Registration,
) -> Result<WorktreeId, LedgerError> {
    let directory = context.administrative_directory();
    mark.verify(directory)?;
    match IdentityLookup::lookup(context.common_git_directory(), directory, mark)? {
        IdentityLookup::Found(id, _) => Ok(id),
        IdentityLookup::Missing(_) => CheckoutEntry::create(context, mark),
    }
}

/// The caller holds this checkout's ledger lock.
pub(super) fn ensure_locked(context: &WorktreeContext) -> Result<WorktreeId, LedgerError> {
    match IdentityLookup::observe(context)? {
        IdentityLookup::Found(id, _) => Ok(id),
        IdentityLookup::Missing(mark) => CheckoutEntry::create(context, mark),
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
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;
    use std::time::UNIX_EPOCH;

    use tempfile::tempdir;

    use super::Path;
    use super::RecordedIdentity;
    use super::Registration;
    use super::WORKTREE_ID_FILE_NAME;
    use super::WorktreeContext;
    use super::create_after_wait;
    use super::validate_repositories;
    use super::worktree_identity;
    use crate::ids::RepoInstanceId;
    use crate::ids::WorktreeId;
    use crate::ids::WorktreeKind;
    use crate::ledger::ResolvedCheckout;
    use crate::ledger::constants::LOCK_FILE_NAME;
    use crate::ledger::test_support::REGISTRATION_TIME;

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
    fn a_same_time_replacement_has_its_own_identity_before_the_first_pass()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let common = root.path().canonicalize()?;
        let directory = common.join("worktrees/lane");
        let renamed = directory.with_file_name("renamed");
        let register = |name: &str| -> Result<_, Box<dyn std::error::Error>> {
            let lane = common.join(name);
            fs::create_dir(&lane)?;
            fs::create_dir_all(&directory)?;
            fs::write(
                lane.join(".git"),
                format!("gitdir: {}", directory.display()),
            )?;
            let path = directory.join("commondir");
            fs::write(&path, "../..")?;
            fs::File::open(&path)?
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(123))?;
            let context = WorktreeContext::discover(&lane)?;
            let id = worktree_identity(&context)?.id;
            Ok((lane, id))
        };
        let (original, first) = register("original")?;
        fs::rename(&directory, &renamed)?;
        fs::write(
            original.join(".git"),
            format!("gitdir: {}", renamed.display()),
        )?;
        let (replacement, second) = register("replacement")?;
        assert_ne!(first, second);
        let owner = WorktreeContext::discover(&original)?;
        let other = WorktreeContext::discover(&replacement)?;
        assert_eq!(super::read_worktree_identity(&owner)?, first);
        let checkouts = [
            ResolvedCheckout {
                context:      &owner,
                id:           first,
                registration: Registration::linked(&renamed.join("commondir"))?,
            },
            ResolvedCheckout {
                context:      &other,
                id:           second,
                registration: Registration::linked(&directory.join("commondir"))?,
            },
        ];
        let repairs = super::CheckoutEntry::repair_all(
            &common,
            checkouts.into_iter(),
            |_| false,
            |_, _| false,
        )
        .map_err(|(_, error)| error)?;
        assert!(repairs.unregistered.is_empty() && repairs.failures.is_empty());
        assert_eq!(super::read_worktree_identity(&owner)?, first);
        assert_eq!(super::read_worktree_identity(&other)?, second);
        Ok(())
    }

    #[test]
    fn lookup_rejects_a_git_identity_from_a_replacement_registration()
    -> Result<(), Box<dyn std::error::Error>> {
        let common = tempdir()?;
        let directory = common.path().join("worktrees/lane");
        fs::create_dir_all(&directory)?;
        let path = directory.join("commondir");
        fs::write(&path, "../..")?;
        let registration = Registration::linked(&path)?;
        fs::rename(&directory, directory.with_file_name("moved"))?;
        fs::create_dir(&directory)?;
        fs::write(path, "../..")?;
        fs::write(
            directory.join(WORKTREE_ID_FILE_NAME),
            WorktreeId::new().to_string(),
        )?;
        let error = super::IdentityLookup::lookup(common.path(), &directory, registration)
            .err()
            .ok_or("the lookup accepted a replacement")?;
        assert!(
            error
                .to_string()
                .contains("the registration changed. Run the command again.")
        );
        Ok(())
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
        let mark = Registration::linked(&administrative_directory.join("commondir"))
            .expect("read the original mark");
        let first_identity = worktree_identity(&context).expect("first identity should be created");

        fs::remove_dir_all(&administrative_directory)
            .expect("administrative directory should prune");
        fs::create_dir_all(&administrative_directory)
            .expect("administrative directory should recreate");
        fs::write(administrative_directory.join("commondir"), "../..\n").expect("write commondir");
        fs::File::open(administrative_directory.join("commondir"))
            .expect("open the new registration")
            .set_modified(UNIX_EPOCH + REGISTRATION_TIME)
            .expect("give the registration a distinct time");
        // Resume the locked creation with the mark that the caller saw before the wait.
        assert!(create_after_wait(&context, mark).is_err());
        assert!(matches!(
            RecordedIdentity::observe(&context),
            Ok(RecordedIdentity::Absent)
        ));
        let second_identity =
            worktree_identity(&context).expect("second identity should be created");

        assert_ne!(first_identity.id, second_identity.id);
        assert_eq!(second_identity.kind, WorktreeKind::Linked);
    }
}
