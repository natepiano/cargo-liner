//! The first-parent commit of a target that brought each of its commits.

use std::collections::HashMap;
use std::path::Path;

use super::command;
use super::constants::GIT_EXCLUDE_REVISION_PREFIX;
use super::constants::GIT_PARENTS_ARG;
use super::constants::GIT_REV_LIST_COMMAND;
use super::error::GitError;
use super::error::GitOutputSource;
use super::error::GitText;
use crate::ids::GitObjectId;

/// The target commits that neither the phase start nor the protected tip reaches.
///
/// The first-parent commit that brought a commit is the oldest one that contains it. An ordinary
/// first-parent commit brought itself. A merge also brought the commits of the merged branch.
pub(super) struct TargetIntroductions {
    brought_by: HashMap<GitObjectId, GitObjectId>,
}

impl TargetIntroductions {
    /// Each change on a linear target enters through its own commit.
    pub(super) fn linear<'a>(commits: impl Iterator<Item = &'a GitObjectId>) -> Self {
        Self {
            brought_by: commits
                .map(|commit| (commit.clone(), commit.clone()))
                .collect(),
        }
    }

    /// Read the parents of all these commits with one `rev-list`. `first_parent_commits` is newest
    /// first.
    pub(super) fn read(
        repository_root: &Path,
        phase_start_head: &GitObjectId,
        protected_tip: &GitObjectId,
        target: &GitObjectId,
        first_parent_commits: &[GitObjectId],
    ) -> Result<Self, GitError> {
        let parents =
            parents_by_commit(repository_root, target, [phase_start_head, protected_tip])?;
        Ok(Self::from_parents(&parents, first_parent_commits))
    }

    fn from_parents(
        parents: &HashMap<GitObjectId, Vec<GitObjectId>>,
        first_parent_commits: &[GitObjectId],
    ) -> Self {
        let mut brought_by = HashMap::new();
        for first_parent_commit in first_parent_commits.iter().rev() {
            let mut pending = vec![first_parent_commit];
            while let Some(commit) = pending.pop() {
                let Some(commit_parents) = parents.get(commit) else {
                    continue;
                };
                if brought_by.contains_key(commit) {
                    continue;
                }
                brought_by.insert(commit.clone(), first_parent_commit.clone());
                pending.extend(commit_parents);
            }
        }
        Self { brought_by }
    }

    /// The first-parent commit that brought `commit`, or `None` when `commit` is not one of the
    /// target commits of this type.
    pub(super) fn brought_by(&self, commit: &GitObjectId) -> Option<&GitObjectId> {
        self.brought_by.get(commit)
    }
}

/// The parents of each commit that `tip` reaches and no commit of `excluded` reaches.
pub(super) fn parents_by_commit(
    repository_root: &Path,
    tip: &GitObjectId,
    excluded: [&GitObjectId; 2],
) -> Result<HashMap<GitObjectId, Vec<GitObjectId>>, GitError> {
    let [first_excluded, second_excluded] = excluded;
    let reply = command::query(
        repository_root,
        [
            GIT_REV_LIST_COMMAND.to_owned(),
            GIT_PARENTS_ARG.to_owned(),
            tip.to_string(),
            format!("{GIT_EXCLUDE_REVISION_PREFIX}{first_excluded}"),
            format!("{GIT_EXCLUDE_REVISION_PREFIX}{second_excluded}"),
        ],
    )?
    .success()?;
    let GitText {
        source: description,
        text: output,
    } = GitText::decode(reply.source, reply.output.stdout)?;
    let source = GitOutputSource::Child(&description);
    let mut parents = HashMap::new();
    for line in output.lines() {
        let mut commit_and_parents = line.split_whitespace().map(|id| source.object_id(id));
        let Some(commit) = commit_and_parents.next().transpose()? else {
            return Err(source.invalid_record(line.to_owned()));
        };
        parents.insert(commit, commit_and_parents.collect::<Result<Vec<_>, _>>()?);
    }
    Ok(parents)
}
