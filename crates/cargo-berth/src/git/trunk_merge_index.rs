//! Branch-owned index paths during an open merge.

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

/// The staged paths that the lane must protect during an open merge.
pub(crate) enum TrunkMergeIndex {
    /// Keep each dirty path unless Git can classify a single merge parent.
    Absent,
    /// The index can import target files directly or through a side branch.
    Pending {
        /// Keep conflicts and staged paths that differ from the comparison commit.
        own_paths: HashSet<ReservationScopePath>,
    },
}

impl TrunkMergeIndex {
    /// Only a successful comparison can exclude a staged path.
    pub(crate) fn imports(&self, path: &ReservationScopePath) -> bool {
        matches!(self, Self::Pending { own_paths } if !own_paths.contains(path))
    }

    /// Compare the index with `MERGE_HEAD` if the target contains that commit.
    /// Otherwise, compare the index with the current target when Git confirms both commits exist.
    pub(crate) fn observe(
        root: &Path,
        trunk: &GitObjectId,
        staged: &[ReservationScopePath],
    ) -> Result<Self, GitError> {
        if staged.is_empty() {
            return Ok(Self::Absent);
        }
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
        let comparison = match reachability::reachability(root, parent, trunk)? {
            Reachability::Ancestor => parent,
            Reachability::NotAncestor => trunk,
            Reachability::ObjectUnknown => return Ok(Self::Absent),
        };
        let comparison = comparison.to_string();
        let reply = command::query(
            root,
            [
                GIT_DIFF_COMMAND,
                GIT_CACHED_ARG,
                GIT_NAME_ONLY_ARG,
                GIT_NUL_TERMINATED_ARG,
                GIT_NO_RENAMES_ARG,
                &comparison,
                GIT_PATHSPEC_SEPARATOR,
            ],
        )?
        .success()?;
        let output = reply.output;
        let source = GitOutputSource::Child(&reply.source);
        let own_paths = source
            .text(output.stdout)?
            .split_terminator('\0')
            .map(|path| source.path(path))
            .collect::<Result<HashSet<_>, _>>()?;
        Ok(Self::Pending { own_paths })
    }
}
