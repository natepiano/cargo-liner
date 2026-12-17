//! Branch-owned index paths during a pending merge of the target branch.

const READ_MERGE_STATE: &str = "read the merge state";

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use super::command;
use super::constants::GIT_CACHED_ARG;
use super::constants::GIT_DIFF_COMMAND;
use super::constants::GIT_MERGE_STATE_PATH;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NO_RENAMES_ARG;
use super::constants::GIT_NUL_TERMINATED_ARG;
use super::constants::GIT_PATHSPEC_SEPARATOR;
use super::error::GitError;
use super::error::GitOutputSource;
use super::reachability;
use super::reachability::Reachability;
use super::worktree_operation::WorktreeOperation;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::WorktreeContext;

/// The index paths that remain branch work during a merge of the target branch.
pub(crate) enum TrunkMergeIndex {
    /// No supported merge of the target branch is pending; keep every dirty path.
    Absent,
    /// These index paths differ from the merged target commit, including conflicts.
    Pending {
        /// Preserve staged work and conflict stages that differ from the target side.
        own_paths: HashSet<ReservationScopePath>,
    },
}

impl TrunkMergeIndex {
    /// Exclude imported index content only when the target already contains its merge parent.
    pub(crate) fn observe(root: &Path, trunk: &GitObjectId) -> Result<Self, GitError> {
        let worktree_context =
            WorktreeContext::discover(root).map_err(|error| GitError::RepositoryReadFailed {
                activity:   "locate merge state",
                diagnostic: error.to_string(),
            })?;
        if WorktreeOperation::observe(worktree_context.administrative_directory())
            != WorktreeOperation::Merge
        {
            return Ok(Self::Absent);
        }
        let path = worktree_context
            .administrative_directory()
            .join(GIT_MERGE_STATE_PATH);
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::Absent),
            Err(error) => return Err(GitError::file_io(READ_MERGE_STATE, &path, error)),
        };
        let parents = contents
            .split_whitespace()
            .map(|parent| GitOutputSource::File(&path).object_id(parent))
            .collect::<Result<Vec<GitObjectId>, _>>()?;
        let [parent] = parents.as_slice() else {
            return Ok(Self::Absent);
        };
        if reachability::reachability(root, parent, trunk)? != Reachability::Ancestor {
            return Ok(Self::Absent);
        }
        let parent = parent.to_string();
        let output = command::git_output(
            root,
            [
                GIT_DIFF_COMMAND,
                GIT_CACHED_ARG,
                GIT_NAME_ONLY_ARG,
                GIT_NUL_TERMINATED_ARG,
                GIT_NO_RENAMES_ARG,
                &parent,
                GIT_PATHSPEC_SEPARATOR,
            ],
        )
        .map_err(GitError::Io)?;
        if !output.status.success() {
            return Err(GitError::CommandFailed {
                command: GIT_DIFF_COMMAND,
                stderr:  String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        let source = GitOutputSource::Command(GIT_DIFF_COMMAND, root);
        let own_paths = source
            .text(output.stdout)?
            .split_terminator('\0')
            .map(|path| source.path(path))
            .collect::<Result<HashSet<_>, _>>()?;
        Ok(Self::Pending { own_paths })
    }
}
