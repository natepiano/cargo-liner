//! Validation that a registered worktree still represents the recorded holder.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::ids::RepoInstanceId;
use crate::ids::WorktreeId;
use crate::ids::WorktreeKind;
use crate::ledger;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::CheckoutEntry;
use crate::ledger::LedgerError;
use crate::ledger::WorktreeAdministrativeLocator;
use crate::ledger::WorktreeContext;

/// The opaque identity observed with one registered-worktree snapshot.
#[derive(Clone, Copy)]
pub(super) enum RegisteredWorktreeIdentity {
    /// The Git file or the matching entry gives the identity.
    Resolved(WorktreeId),
    /// Neither source gives an identity.
    Missing,
    /// The registry cannot verify the identity.
    Unavailable,
}

impl RegisteredWorktreeIdentity {
    /// Share the observed identity with every reader of this registry snapshot.
    pub(super) fn observe(candidate: &WorktreeContext) -> Self {
        Self::read(
            candidate.administrative_directory(),
            candidate.worktree_kind(),
        )
    }

    pub(super) fn prunable(directory: &Path) -> Self { Self::read(directory, WorktreeKind::Linked) }

    fn read(directory: &Path, kind: WorktreeKind) -> Self {
        match ledger::read_worktree_identity(directory) {
            Ok(identity) => Self::Resolved(identity),
            Err(LedgerError::Io(error)) if error.cause().kind() == ErrorKind::NotFound => {
                Self::after_not_found(directory, kind)
            },
            Err(_) => Self::Unavailable,
        }
    }

    fn after_not_found(directory: &Path, kind: WorktreeKind) -> Self {
        let file = directory.join(ledger::WORKTREE_ID_FILE_NAME);
        match file.symlink_metadata() {
            // Another command can restore the identity between the two reads.
            Ok(metadata) if metadata.is_file() => {
                return ledger::read_worktree_identity(directory)
                    .map_or(Self::Unavailable, Self::Resolved);
            },
            Err(error) if error.kind() == ErrorKind::NotFound && directory.is_dir() => {},
            _ => return Self::Unavailable,
        }
        match CheckoutEntry::saved_identity(directory, kind) {
            Ok(Some(id)) => Self::Resolved(id),
            Ok(None) => Self::Missing,
            Err(_) => Self::Unavailable,
        }
    }
}

/// The administrative backlink observed with one registered-worktree snapshot.
#[derive(Clone, Copy)]
pub(super) enum RegisteredWorktreeBacklink {
    /// The administrative backlink names the registered worktree root.
    Matches,
    /// The backlink was absent, unreadable, or named another root.
    Unavailable,
}

impl RegisteredWorktreeBacklink {
    /// Read the backlink once for every consumer of one registry snapshot.
    pub(super) fn observe(candidate: &WorktreeContext) -> Self {
        match backlink_matches(candidate) {
            Ok(true) => Self::Matches,
            Ok(false) | Err(_) => Self::Unavailable,
        }
    }
}

/// The validated location of the same non-recyclable worktree holder.
pub(super) enum ValidatedWorktreeOwner {
    /// The opaque identity remains at the recorded canonical root.
    RecordedRoot,
    /// The opaque identity remains valid after `git worktree move` changed its root.
    Relocated { current_root: CanonicalWorktreeRoot },
}

/// The durable identity and location recorded for one reservation owner.
#[derive(Clone, Copy)]
pub(super) struct RecordedWorktreeOwner<'recorded> {
    pub(super) repository: RepoInstanceId,
    pub(super) worktree:   WorktreeId,
    pub(super) root:       &'recorded CanonicalWorktreeRoot,
    pub(super) locator:    &'recorded WorktreeAdministrativeLocator,
}

/// One registry snapshot's evidence about a possible reservation owner.
#[derive(Clone, Copy)]
pub(super) struct RegisteredWorktreeOwnerObservation<'observed> {
    pub(super) context:  &'observed WorktreeContext,
    pub(super) identity: RegisteredWorktreeIdentity,
    pub(super) backlink: RegisteredWorktreeBacklink,
}

/// Validate repository, administrative directory, backlink, identity, and root together.
pub(super) fn validate_same_owner(
    ledger_repository: RepoInstanceId,
    common_git_directory: &Path,
    recorded: RecordedWorktreeOwner<'_>,
    observed: RegisteredWorktreeOwnerObservation<'_>,
) -> Result<ValidatedWorktreeOwner, LedgerError> {
    if recorded.repository != ledger_repository
        || observed.context.common_git_directory() != common_git_directory
        || observed.context.administrative_locator() != recorded.locator
        || !matches!(
            observed.identity,
            RegisteredWorktreeIdentity::Resolved(candidate_worktree_id)
                if candidate_worktree_id == recorded.worktree
        )
        || !matches!(observed.backlink, RegisteredWorktreeBacklink::Matches)
    {
        return Err(LedgerError::WorktreeHolderUnverified {
            path:   observed.context.repository_root().to_path_buf(),
            holder: recorded.worktree,
        });
    }
    let root = observed.context.repository_root();
    let current_root = root
        .to_str()
        .ok_or_else(|| LedgerError::NonUtf8GitPath(root.to_path_buf()))?
        .parse()
        .map_err(|_| LedgerError::InvalidCanonicalWorktreeRoot(root.to_path_buf()))?;
    if &current_root == recorded.root {
        Ok(ValidatedWorktreeOwner::RecordedRoot)
    } else {
        Ok(ValidatedWorktreeOwner::Relocated { current_root })
    }
}

fn backlink_matches(candidate: &WorktreeContext) -> Result<bool, LedgerError> {
    match candidate.worktree_kind() {
        WorktreeKind::Main => {
            Ok(candidate.administrative_directory() == candidate.common_git_directory())
        },
        WorktreeKind::Linked => {
            let locator = candidate.administrative_directory().join("gitdir");
            let backlink = fs::read_to_string(&locator).map_err(LedgerError::io_at(
                "read the linked worktree Git locator",
                &locator,
            ))?;
            let backlink = Path::new(backlink.trim());
            let backlink = if backlink.is_absolute() {
                backlink.to_path_buf()
            } else {
                candidate.administrative_directory().join(backlink)
            };
            let registered_git_file = candidate.repository_root().join(".git");
            if backlink == registered_git_file {
                return Ok(true);
            }
            let canonical_backlink = fs::canonicalize(&backlink).map_err(LedgerError::io_at(
                "resolve the linked worktree Git backlink",
                &backlink,
            ))?;
            let canonical_git_file =
                fs::canonicalize(&registered_git_file).map_err(LedgerError::io_at(
                    "resolve the registered worktree Git file",
                    &registered_git_file,
                ))?;
            Ok(canonical_backlink == canonical_git_file)
        },
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::io;
    use std::os::unix::fs::symlink;

    use tempfile::tempdir;

    use super::RegisteredWorktreeIdentity;
    use crate::ids::WorktreeId;
    use crate::ids::WorktreeKind;
    use crate::ledger::WORKTREE_ID_FILE_NAME;

    #[test]
    fn the_registry_reads_an_identity_restored_after_not_found() -> io::Result<()> {
        let directory = tempdir()?;
        let id = WorktreeId::new();
        fs::write(directory.path().join(WORKTREE_ID_FILE_NAME), id.to_string())?;
        assert!(matches!(
            RegisteredWorktreeIdentity::after_not_found(directory.path(), WorktreeKind::Linked),
            RegisteredWorktreeIdentity::Resolved(found) if found == id
        ));
        Ok(())
    }

    #[test]
    fn a_broken_identity_link_or_a_lost_git_directory_prevents_verification() -> io::Result<()> {
        let parent = tempdir()?;
        let directory = parent.path().join("registration");
        fs::create_dir(&directory)?;
        symlink("missing", directory.join(WORKTREE_ID_FILE_NAME))?;
        assert!(matches!(
            RegisteredWorktreeIdentity::prunable(&directory),
            RegisteredWorktreeIdentity::Unavailable
        ));
        fs::remove_dir_all(&directory)?;
        assert!(matches!(
            RegisteredWorktreeIdentity::prunable(&directory),
            RegisteredWorktreeIdentity::Unavailable
        ));
        Ok(())
    }
}
