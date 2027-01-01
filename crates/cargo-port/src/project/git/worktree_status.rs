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
    /// Return the canonical primary root for a `Primary` or `Linked` worktree.
    pub(crate) const fn primary_root(&self) -> PrimaryWorktreeIdentity<'_> {
        match self {
            Self::NotGit => PrimaryWorktreeIdentity::NotDetected,
            Self::Primary { root } => PrimaryWorktreeIdentity::At(root),
            Self::Linked { primary } => PrimaryWorktreeIdentity::At(primary),
        }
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
