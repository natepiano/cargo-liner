//! The non-recyclable identities stored beside the journal and in each worktree.

use std::collections::BTreeSet;
use std::fs;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;

use super::authorization::EditAuthorization;
use super::authorization::ResolvedEditAuthorization;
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

/// Create or read a worktree's non-recyclable identity inside its administrative directory.
pub(crate) fn worktree_identity(
    administrative_directory: &Path,
    kind: WorktreeKind,
) -> Result<WorktreeIdentity, LedgerError> {
    Ok(WorktreeIdentity {
        id: create_or_read_worktree_id(administrative_directory)?,
        kind,
    })
}

/// Resolve the worktree and coordination-run ids recorded by a journal mutation.
pub(crate) fn resolve_identity(
    worktree_context: &WorktreeContext,
) -> Result<ResolvedEditAuthorization, LedgerError> {
    let worktree_identity = worktree_identity(
        worktree_context.administrative_directory(),
        worktree_context.worktree_kind(),
    )?;
    let edit_authorization =
        EditAuthorization::resolve_for_worktree(worktree_context, worktree_identity.id);
    Ok(ResolvedEditAuthorization::for_edit_authorization(
        worktree_identity.id,
        edit_authorization,
    ))
}

/// Create the worktree's identity on first use and read it on every later one.
fn create_or_read_worktree_id(administrative_directory: &Path) -> Result<WorktreeId, LedgerError> {
    let identity_path = administrative_directory.join(WORKTREE_ID_FILE_NAME);
    match fs::read_to_string(&identity_path) {
        Ok(identifier) => identifier
            .trim()
            .parse()
            .map_err(|error| LedgerError::InvalidWorktreeId(identity_path, error)),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let new_id = WorktreeId::new();
            let mut identity_file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&identity_path)
            {
                Ok(identity_file) => identity_file,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    return create_or_read_worktree_id(administrative_directory);
                },
                Err(error) => {
                    return Err(LedgerError::io(
                        "create the worktree identity",
                        &identity_path,
                        error,
                    ));
                },
            };
            identity_file
                .write_all(format!("{new_id}\n").as_bytes())
                .map_err(LedgerError::io_at(
                    "write the worktree identity",
                    &identity_path,
                ))?;
            identity_file.sync_all().map_err(LedgerError::io_at(
                "sync the worktree identity",
                &identity_path,
            ))?;
            Ok(new_id)
        },
        Err(error) => Err(LedgerError::io(
            "read the worktree identity",
            &identity_path,
            error,
        )),
    }
}

/// Read an existing worktree identity without creating a replacement.
pub(crate) fn read_worktree_identity(
    administrative_directory: &Path,
) -> Result<WorktreeId, LedgerError> {
    read_worktree_id(administrative_directory)
}

fn read_worktree_id(administrative_directory: &Path) -> Result<WorktreeId, LedgerError> {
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

    use tempfile::tempdir;

    use super::Path;
    use super::validate_repositories;
    use super::worktree_identity;
    use crate::ids::RepoInstanceId;
    use crate::ids::WorktreeKind;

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
        let first_identity = worktree_identity(&administrative_directory, WorktreeKind::Linked)
            .expect("first identity should be created");

        fs::remove_dir_all(&administrative_directory)
            .expect("administrative directory should prune");
        fs::create_dir_all(&administrative_directory)
            .expect("administrative directory should recreate");
        let second_identity = worktree_identity(&administrative_directory, WorktreeKind::Linked)
            .expect("second identity should be created");

        assert_ne!(first_identity.id, second_identity.id);
        assert_eq!(second_identity.kind, WorktreeKind::Linked);
    }
}
