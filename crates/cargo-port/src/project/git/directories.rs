use std::path::Path;

use crate::constants::GIT_DIR;
use crate::project::paths::AbsolutePath;

/// `GitEntry` classifies a `.git` path without interpreting a gitfile's contents.
pub(super) enum GitEntry {
    Directory,
    GitFile,
    Missing,
}

impl From<&Path> for GitEntry {
    fn from(git_path: &Path) -> Self {
        let Ok(metadata) = std::fs::metadata(git_path) else {
            return Self::Missing;
        };
        if metadata.is_dir() {
            Self::Directory
        } else if metadata.is_file() {
            Self::GitFile
        } else {
            Self::Missing
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CheckoutGitDirectory {
    MissingEntry,
    UnreadablePointer,
    InvalidPointer,
    Resolved(AbsolutePath),
}

pub(crate) enum CommonGitDirectory {
    CheckoutDirectoryUnavailable,
    UnreadableCommonPointer,
    Resolved(AbsolutePath),
}

/// Resolve the checkout's Git directory.
/// A normal checkout uses `repo_root/.git`.
/// A linked worktree uses the path in its `.git` file.
pub(crate) fn resolve_git_dir(repo_root: &Path) -> CheckoutGitDirectory {
    let git_path = repo_root.join(GIT_DIR);
    match GitEntry::from(git_path.as_path()) {
        GitEntry::Directory => CheckoutGitDirectory::Resolved(git_path.into()),
        GitEntry::GitFile => {
            let Ok(contents) = std::fs::read_to_string(&git_path) else {
                return CheckoutGitDirectory::UnreadablePointer;
            };
            let Some(target) = contents.strip_prefix("gitdir: ") else {
                return CheckoutGitDirectory::InvalidPointer;
            };
            CheckoutGitDirectory::Resolved(AbsolutePath::resolve(target.trim(), repo_root))
        },
        GitEntry::Missing => CheckoutGitDirectory::MissingEntry,
    }
}

/// Resolve the common Git directory for a checkout.
/// A checkout without a `commondir` file uses its own Git directory.
/// A linked worktree can use `commondir` to point to the primary checkout's shared branch refs.
pub(crate) fn resolve_common_git_dir(repo_root: &Path) -> CommonGitDirectory {
    let CheckoutGitDirectory::Resolved(git_dir) = resolve_git_dir(repo_root) else {
        return CommonGitDirectory::CheckoutDirectoryUnavailable;
    };
    let commondir_path = git_dir.join("commondir");
    if !commondir_path.is_file() {
        return CommonGitDirectory::Resolved(git_dir);
    }

    let Ok(contents) = std::fs::read_to_string(&commondir_path) else {
        return CommonGitDirectory::UnreadableCommonPointer;
    };
    CommonGitDirectory::Resolved(AbsolutePath::resolve(contents.trim(), &git_dir))
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::*;

    #[test]
    fn resolve_git_dir_returns_dot_git_for_normal_repo() {
        let tmp = tempfile::tempdir().expect("create normal repo test tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).expect("create normal repo git directory");

        assert_eq!(
            resolve_git_dir(&repo),
            CheckoutGitDirectory::Resolved(repo.join(".git").into())
        );
    }

    #[test]
    fn resolve_git_dir_follows_worktree_gitdir_file() {
        let tmp = tempfile::tempdir().expect("create worktree resolution test tempdir");
        let main_git = tmp
            .path()
            .join("main")
            .join(".git")
            .join("worktrees")
            .join("wt");
        std::fs::create_dir_all(&main_git).expect("create worktree gitdir fixture");

        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).expect("create worktree checkout directory");
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", main_git.display()))
            .expect("write worktree gitdir file fixture");

        assert!(matches!(
            resolve_git_dir(&wt),
            CheckoutGitDirectory::Resolved(path)
                if path.canonicalize().ok() == main_git.canonicalize().ok()
        ));
    }

    #[test]
    fn resolve_git_dir_reports_missing_entry_without_git() {
        let tmp = tempfile::tempdir().expect("create non-git test tempdir");
        assert_eq!(
            resolve_git_dir(tmp.path()),
            CheckoutGitDirectory::MissingEntry
        );
    }
}
