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

/// The git worktree status of a project directory.
///
/// Captures the mutually exclusive ways a project can relate to git:
/// not in a repo at all, inside a primary (unlinked) repo, or inside a
/// linked worktree. `Primary.root` and `Linked.primary` are both the
/// canonical path of the repo where `.git/` (a directory) lives —
/// distinguishing the two ensures we always know whether this project
/// sits on the main checkout or on a linked one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum WorktreeStatus {
    #[default]
    NotGit,
    Primary {
        root: AbsolutePath,
    },
    Linked {
        primary: AbsolutePath,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrimaryWorktreeIdentity<'a> {
    /// The worktree classification did not identify a primary root.
    NotDetected,
    At(&'a AbsolutePath),
}

impl WorktreeStatus {
    pub(crate) const fn is_linked_worktree(&self) -> bool { matches!(self, Self::Linked { .. }) }

    /// Return the canonical primary root for a `Primary` or `Linked` worktree.
    pub(crate) const fn primary_root(&self) -> PrimaryWorktreeIdentity<'_> {
        match self {
            Self::NotGit => PrimaryWorktreeIdentity::NotDetected,
            Self::Primary { root } => PrimaryWorktreeIdentity::At(root),
            Self::Linked { primary } => PrimaryWorktreeIdentity::At(primary),
        }
    }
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

/// `GitEntry` classifies a `.git` path without interpreting a gitfile's contents.
enum GitEntry {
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

pub(crate) enum CommonGitDirectory {
    CheckoutDirectoryUnavailable,
    UnreadableCommonPointer,
    Resolved(AbsolutePath),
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

/// Resolve the primary worktree root for a linked worktree.
///
/// A linked worktree's git dir holds a `commondir` file. The primary root is the
/// parent of the common `.git` directory. A primary checkout, a submodule and a
/// bare common directory return `None`.
pub(super) fn linked_primary_root(repo_root: &Path) -> Option<AbsolutePath> {
    let CheckoutGitDirectory::Resolved(git_dir) = resolve_git_dir(repo_root) else {
        return None;
    };
    let contents = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common_git_dir = AbsolutePath::resolve(contents.trim(), &git_dir);
    if common_git_dir.as_path().file_name() != Some(std::ffi::OsStr::new(GIT_DIR)) {
        return None;
    }
    common_git_dir.as_path().parent().map(AbsolutePath::from)
}

/// Whether a worktree's `.git` file points to a valid gitdir.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WorktreeHealth {
    /// Not a worktree, or health not yet checked.
    #[default]
    Normal,
    /// The `.git` file's gitdir target does not exist on disk.
    Broken,
}

/// Check if a project directory is a broken worktree — `.git` is a file whose
/// gitdir target does not exist on disk.
pub(crate) fn get_worktree_health(project_dir: &Path) -> WorktreeHealth {
    let git_path = project_dir.join(GIT_DIR);
    match GitEntry::from(git_path.as_path()) {
        GitEntry::Directory | GitEntry::Missing => return WorktreeHealth::Normal,
        GitEntry::GitFile => {},
    }
    let Ok(contents) = std::fs::read_to_string(&git_path) else {
        return WorktreeHealth::Broken;
    };
    let Some(gitdir_str) = contents.strip_prefix("gitdir: ") else {
        return WorktreeHealth::Broken;
    };
    let gitdir = AbsolutePath::resolve_no_canonicalize(gitdir_str.trim(), project_dir);
    if gitdir.exists() {
        WorktreeHealth::Normal
    } else {
        WorktreeHealth::Broken
    }
}

/// Get the git worktree status for a project directory by walking up
/// until a `.git` entry is found: file → `Linked`, directory → `Primary`,
/// nothing found → `NotGit`.
pub(crate) fn get_worktree_status(project_dir: &Path) -> WorktreeStatus {
    let mut dir = project_dir;
    loop {
        let git_path = dir.join(GIT_DIR);
        match GitEntry::from(git_path.as_path()) {
            GitEntry::GitFile => return linked_status_from_gitfile(&git_path, dir),
            GitEntry::Directory => {
                return dir
                    .canonicalize()
                    .map_or(WorktreeStatus::NotGit, |canonical| {
                        WorktreeStatus::Primary {
                            root: AbsolutePath::from(canonical),
                        }
                    });
            },
            GitEntry::Missing => {},
        }
        let Some(parent) = dir.parent() else {
            return WorktreeStatus::NotGit;
        };
        dir = parent;
    }
}

fn linked_status_from_gitfile(git_path: &Path, dir: &Path) -> WorktreeStatus {
    let Ok(contents) = std::fs::read_to_string(git_path) else {
        return WorktreeStatus::NotGit;
    };
    let Some(gitdir_str) = contents.strip_prefix("gitdir: ") else {
        return WorktreeStatus::NotGit;
    };
    let gitdir = AbsolutePath::resolve(gitdir_str.trim(), dir);
    // `gitdir` names `<primary>/.git/worktrees/<name>`; the three `Path::parent`
    // steps recover `primary_root`.
    let Some(primary_root) = gitdir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    else {
        return WorktreeStatus::NotGit;
    };
    WorktreeStatus::Linked {
        primary: AbsolutePath::from(primary_root.to_path_buf()),
    }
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
