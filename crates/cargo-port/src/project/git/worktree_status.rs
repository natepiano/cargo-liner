use std::path::Path;

use super::directories::GitEntry;
use crate::constants::GIT_DIR;
use crate::project::paths::AbsolutePath;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrimaryWorktreeIdentity<'a> {
    /// The worktree classification did not identify a primary root.
    NotDetected,
    At(&'a AbsolutePath),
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
