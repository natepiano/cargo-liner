use std::path::Path;

use crate::constants::GIT_DIR;
use crate::project::paths::AbsolutePath;
#[cfg(test)]
use crate::test_support;

/// Whether a project path lives inside a git repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GitRepoPresence {
    InRepo,
    OutsideRepo,
}

impl GitRepoPresence {
    /// Find whether `project_dir` or one of its ancestors holds a `.git` entry.
    pub(crate) fn of(project_dir: &Path) -> Self {
        match git_repo_root(project_dir) {
            GitRepositoryRoot::Detected(_) => Self::InRepo,
            GitRepositoryRoot::NotDetected => Self::OutsideRepo,
        }
    }

    pub(crate) const fn is_in_repo(self) -> bool { matches!(self, Self::InRepo) }
}

pub(crate) enum GitRepositoryRoot {
    /// The ancestor search did not detect a `.git` entry.
    NotDetected,
    Detected(AbsolutePath),
}

pub(crate) fn git_repo_root(project_dir: &Path) -> GitRepositoryRoot {
    let mut ancestors = project_dir.ancestors();
    #[cfg(test)]
    let mut ancestors = {
        let ceiling = test_support::git_ceiling(project_dir);
        ancestors.by_ref().take_while(move |dir| *dir != ceiling)
    };
    ancestors
        .find(|dir| {
            let git_path = dir.join(GIT_DIR);
            git_path.is_dir() || git_path.is_file()
        })
        .map_or(GitRepositoryRoot::NotDetected, |root| {
            GitRepositoryRoot::Detected(AbsolutePath::from(root))
        })
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::*;

    #[test]
    fn git_repo_root_finds_ancestor_git_directory() {
        let tmp = tempfile::tempdir().expect("create git-root test tempdir");
        let repo_root = tmp.path().join("repo");
        let nested = repo_root.join("crates").join("demo");
        std::fs::create_dir_all(repo_root.join(".git")).expect("create git directory fixture");
        std::fs::create_dir_all(&nested).expect("create nested project directory");

        assert!(matches!(
            git_repo_root(&nested),
            GitRepositoryRoot::Detected(root) if root.as_path() == repo_root.as_path()
        ));
    }

    #[test]
    fn git_repo_root_finds_worktree_git_file() {
        let tmp = tempfile::tempdir().expect("create worktree gitfile test tempdir");
        let repo_root = tmp.path().join("repo");
        let nested = repo_root.join("crates").join("demo");
        std::fs::create_dir_all(&nested).expect("create nested worktree project directory");
        std::fs::write(repo_root.join(".git"), "gitdir: /tmp/fake\n")
            .expect("write worktree gitfile fixture");

        assert!(matches!(
            git_repo_root(&nested),
            GitRepositoryRoot::Detected(root) if root.as_path() == repo_root.as_path()
        ));
    }
}
