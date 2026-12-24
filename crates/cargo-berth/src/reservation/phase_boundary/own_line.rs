//! First-parent commits of a unit in a checkpoint range.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::Path;

use super::checkpoint;
use super::checkpoint::EndedClaim;
use super::phase_group::PhaseCheckpointRange;
use crate::git;
use crate::git::CheckpointRefusal;
use crate::ids::GitObjectId;

/// The first-parent commits of a `PhaseCheckpointRange`, read when a path is outside the
/// `PhaseGroup`.
///
/// A fast-forward or a reset to another branch makes the commits of that branch first-parent
/// commits of the range. The graph does not show who made a commit, so these commits count as
/// commits of the unit.
pub(super) struct OwnLine<'range> {
    repository_root:        &'range Path,
    phase_checkpoint_range: PhaseCheckpointRange<'range>,
    target:                 &'range GitObjectId,
    ended:                  &'range [EndedClaim<'range>],
    paths:                  OnceCell<HashMap<GitObjectId, Vec<Vec<u8>>>>,
}

impl<'range> OwnLine<'range> {
    pub(super) const fn new(
        repository_root: &'range Path,
        phase_checkpoint_range: PhaseCheckpointRange<'range>,
        target: &'range GitObjectId,
        ended: &'range [EndedClaim<'range>],
    ) -> Self {
        Self {
            repository_root,
            phase_checkpoint_range,
            target,
            ended,
            paths: OnceCell::new(),
        }
    }

    /// Whether `commit` is one of these first-parent commits and changed `path` against its first
    /// parent.
    pub(super) fn changed(
        &self,
        commit: &GitObjectId,
        path: &[u8],
    ) -> Result<bool, CheckpointRefusal> {
        let paths = if let Some(paths) = self.paths.get() {
            paths
        } else {
            let paths = self.read()?;
            self.paths.get_or_init(|| paths)
        };
        Ok(paths
            .get(commit)
            .is_some_and(|changed| changed.iter().any(|candidate| candidate == path)))
    }

    /// Read the paths that each first-parent commit changed. Return no commit when an `EndedClaim`
    /// has work that is not on `target`, or when the commits do not continue from the `start` of
    /// the `PhaseCheckpointRange`.
    fn read(&self) -> Result<HashMap<GitObjectId, Vec<Vec<u8>>>, CheckpointRefusal> {
        if !self.ended.iter().all(|ended_claim| {
            checkpoint::ended_work_is_on(self.repository_root, ended_claim, self.target)
        }) {
            return Ok(HashMap::new());
        }
        let PhaseCheckpointRange { start, tip, .. } = self.phase_checkpoint_range;
        let commits =
            git::first_parent_commit_paths(self.repository_root, start, tip, self.target)?;
        let Some(base) = commits
            .first()
            .and_then(|commit| commit.first_parent.as_ref())
        else {
            return Ok(HashMap::new());
        };
        // A merge can bring `start` into first-parent commits that another branch made.
        if !git::checkpoint_ancestry(self.repository_root, start, base)? {
            return Ok(HashMap::new());
        }
        Ok(commits
            .into_iter()
            .map(|commit| (commit.id, commit.paths))
            .collect())
    }
}
