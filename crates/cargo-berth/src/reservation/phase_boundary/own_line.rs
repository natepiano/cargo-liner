//! First-parent commits of a unit in a checkpoint range.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::Path;

use super::checkpoint;
use super::checkpoint::EndedClaim;
use super::phase_group::PhaseCheckpointRange;
use crate::git;
use crate::git::CheckpointRefusal;
use crate::git::CommitPaths;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;

/// The first-parent commits of a `PhaseCheckpointRange`, read when a path is outside the
/// `PhaseGroup`.
///
/// A fast-forward or a reset to another branch makes the commits of that branch first-parent
/// commits of the range. The graph does not show who made a commit, so these commits count as
/// commits of the unit.
pub(super) struct OwnLine<'range> {
    repository:             &'range RepositorySnapshot,
    phase_checkpoint_range: PhaseCheckpointRange<'range>,
    target:                 &'range GitObjectId,
    ended:                  &'range [EndedClaim<'range>],
    paths:                  OnceCell<HashMap<GitObjectId, Vec<Vec<u8>>>>,
}

impl<'range> OwnLine<'range> {
    pub(super) const fn new(
        repository: &'range RepositorySnapshot,
        phase_checkpoint_range: PhaseCheckpointRange<'range>,
        target: &'range GitObjectId,
        ended: &'range [EndedClaim<'range>],
    ) -> Self {
        Self {
            repository,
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
    /// has work without a proof on `target`, or when the commits do not continue from the `start`
    /// of the `PhaseCheckpointRange`.
    fn read(&self) -> Result<HashMap<GitObjectId, Vec<Vec<u8>>>, CheckpointRefusal> {
        if !self.ended.iter().all(|ended_claim| {
            checkpoint::prove_ended_work(self.repository, ended_claim, self.target).is_ok()
        }) {
            return Ok(HashMap::new());
        }
        let repository_root = self.repository.repository_root();
        let PhaseCheckpointRange { start, tip, .. } = self.phase_checkpoint_range;
        let commits = git::first_parent_commit_paths(repository_root, start, tip, &[self.target])?;
        if commits
            .first()
            .is_none_or(|commit| commit.first_parent().is_none())
            || commit_off_line(repository_root, start, &commits)?.is_some()
        {
            return Ok(HashMap::new());
        }
        Ok(commits
            .into_iter()
            .map(|commit| (commit.id, commit.paths))
            .collect())
    }
}

/// The first of the first-parent `commits`, when it does not continue from `start`.
///
/// A merge can bring `start` into first-parent commits that another branch made, and a reset can
/// leave `start`. A root commit has no older work below it, so it is not returned.
pub(super) fn commit_off_line<'commits>(
    repository_root: &Path,
    start: &GitObjectId,
    commits: &'commits [CommitPaths],
) -> Result<Option<&'commits CommitPaths>, CheckpointRefusal> {
    let Some(first) = commits.first() else {
        return Ok(None);
    };
    let Some(base) = first.first_parent() else {
        return Ok(None);
    };
    Ok((!git::checkpoint_ancestry(repository_root, start, base)?).then_some(first))
}
