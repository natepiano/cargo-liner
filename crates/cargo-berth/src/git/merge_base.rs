//! Merge bases for the commit pairs of one operation, from one read of each commit.

use std::collections::HashMap;
use std::collections::HashSet;

use gix::ObjectId;
use gix::Repository;

#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

/// Git must compare the complete trees when a partial answer lacks evidence.
pub(super) struct MergeRequired;

/// The parent links that the comparisons of one operation read.
///
/// A commit in this history has all its ancestors in it, so a later comparison reads only the
/// commits that no earlier comparison read. The links of a commit never change. The caller must
/// reject a repository that overrides them: a shallow history, a graft or a replacement.
#[derive(Default)]
pub(super) struct SharedHistory {
    numbers:          HashMap<ObjectId, usize>,
    commits:          Vec<ObjectId>,
    parents:          Vec<Vec<usize>>,
    /// The ancestors of each acting commit, which many holders are compared with.
    acting_ancestors: HashMap<usize, Vec<bool>>,
}

impl SharedHistory {
    /// Find the merge base of two commits. Several merge bases, or none, need a merge by Git.
    pub(super) fn unique_merge_base(
        &mut self,
        repository: &Repository,
        acting: ObjectId,
        holder: ObjectId,
    ) -> Result<ObjectId, MergeRequired> {
        self.read(repository, acting, holder)?;
        let acting = *self.numbers.get(&acting).ok_or(MergeRequired)?;
        let holder = *self.numbers.get(&holder).ok_or(MergeRequired)?;
        let acting_ancestors = self
            .acting_ancestors
            .entry(acting)
            .or_insert_with(|| reachable(&self.parents, vec![acting]));
        let mut candidates = Vec::new();
        let mut visited = HashSet::new();
        let mut pending = vec![holder];
        while let Some(number) = pending.pop() {
            if !visited.insert(number) {
                continue;
            }
            // A commit that a later comparison read is not an ancestor, and has no entry.
            if acting_ancestors.get(number) == Some(&true) {
                candidates.push(number);
            } else {
                pending.extend(&self.parents[number]);
            }
        }
        // A candidate is not a merge base if another candidate already contains it.
        if candidates.len() > 1 {
            let parents = candidates
                .iter()
                .flat_map(|&candidate| &self.parents[candidate])
                .copied()
                .collect();
            let contained = reachable(&self.parents, parents);
            candidates.retain(|&candidate| !contained[candidate]);
        }
        match candidates.as_slice() {
            [base] => Ok(self.commits[*base]),
            _ => Err(MergeRequired),
        }
    }

    /// Add the ancestors of both commits. A failed read adds nothing, so it stops only its own
    /// comparison.
    fn read(
        &mut self,
        repository: &Repository,
        acting: ObjectId,
        holder: ObjectId,
    ) -> Result<(), MergeRequired> {
        if self.numbers.contains_key(&acting) && self.numbers.contains_key(&holder) {
            return Ok(());
        }
        #[cfg(test)]
        test_work::record(Work::HistoryRead);
        let mut added = HashMap::new();
        let mut links = Vec::new();
        let walk = repository
            .rev_walk([acting, holder])
            .selected(|id| !self.numbers.contains_key(id))
            .map_err(|_| MergeRequired)?;
        for commit in walk {
            let commit = commit.map_err(|_| MergeRequired)?;
            #[cfg(test)]
            if commit.generation.is_none() {
                test_work::record(Work::HistoryObjectDecode);
            }
            added.insert(commit.id, self.commits.len() + links.len());
            links.push((commit.id, commit.parent_ids));
        }
        let parents = links
            .iter()
            .map(|(_, parents)| {
                parents
                    .iter()
                    .map(|parent| {
                        added
                            .get(parent)
                            .or_else(|| self.numbers.get(parent))
                            .copied()
                            .ok_or(MergeRequired)
                    })
                    .collect()
            })
            .collect::<Result<Vec<Vec<usize>>, _>>()?;
        self.parents.extend(parents);
        self.commits.extend(links.iter().map(|(id, _)| *id));
        self.numbers.extend(added);
        Ok(())
    }
}

/// Mark the commits with these numbers and all their ancestors.
fn reachable(parents: &[Vec<usize>], mut pending: Vec<usize>) -> Vec<bool> {
    let mut reached = vec![false; parents.len()];
    while let Some(number) = pending.pop() {
        if !reached[number] {
            reached[number] = true;
            pending.extend(&parents[number]);
        }
    }
    reached
}

#[cfg(test)]
mod tests {
    use gix::ObjectId;

    use super::SharedHistory;
    use crate::git::RepositorySnapshot;
    use crate::git::command;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PRIMARY_PATH;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::ids::GitObjectId;
    use crate::test_work::WorkCounter;

    /// Commit one file on `first`, then merge `second` into it.
    fn merged(
        fixture: &PatchEquivalenceFixture,
        file: &str,
        first: &GitObjectId,
        second: &GitObjectId,
    ) -> FixtureResult<GitObjectId> {
        fixture.reset_to(first)?;
        fixture.write(file, file)?;
        fixture.commit(file)?;
        fixture.git(&[
            "merge",
            "--no-ff",
            "--no-edit",
            "--quiet",
            &second.to_string(),
        ])?;
        crate::git::refs::head_object_id(fixture.root()).map_err(Into::into)
    }

    fn git_lines(
        fixture: &PatchEquivalenceFixture,
        arguments: &[String],
    ) -> FixtureResult<Vec<String>> {
        let output = command::git_output_dynamic(fixture.root(), arguments)?;
        Ok(String::from_utf8(output.stdout)?
            .lines()
            .map(ToOwned::to_owned)
            .collect())
    }

    #[test]
    fn holders_with_merges_share_one_read_of_each_commit() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = fixture.phase_start_head.clone();
        fixture.write("side", "side")?;
        let side = fixture.commit("side")?;
        fixture.reset_to(&base)?;
        fixture.write("acting", "acting")?;
        let acting = fixture.commit("acting")?;
        let mut holders = Vec::new();
        for file in ["first", "second", "third", "fourth"] {
            merged(&fixture, file, &base, &side)?;
            fixture.write(PRIMARY_PATH, file)?;
            fixture.commit("change the requested file")?;
            fixture.git(&["commit", "--quiet", "--allow-empty", "-m", "last"])?;
            holders.push(crate::git::refs::head_object_id(fixture.root())?);
        }
        let path = PRIMARY_PATH.parse()?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let work = WorkCounter::start();
        for holder in &holders {
            let (paths, queries) = snapshot.dirty_file_remainders(&acting, holder, &[&path])?;
            assert_eq!((paths.as_slice(), queries), ([path.clone()].as_slice(), 0));
        }
        let first = work.finish();
        let mut arguments = vec!["rev-list".to_owned(), acting.to_string()];
        arguments.extend(holders.iter().map(ToString::to_string));
        assert_eq!(
            first.history_object_decodes,
            git_lines(&fixture, &arguments)?.len(),
            "the comparisons of one call read each commit one time"
        );
        let work = WorkCounter::start();
        let retry = snapshot.fresh_observation();
        for holder in &holders {
            retry.dirty_file_remainders(&acting, holder, &[&path])?;
        }
        assert_eq!(work.finish().history_reads, 0);
        Ok(())
    }

    #[test]
    fn shared_history_finds_the_merge_bases_of_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = fixture.phase_start_head.clone();
        fixture.write("left", "left")?;
        let left = fixture.commit("left")?;
        fixture.reset_to(&base)?;
        fixture.write("right", "right")?;
        let right = fixture.commit("right")?;
        let left_merge = merged(&fixture, "left_merge", &left, &right)?;
        let right_merge = merged(&fixture, "right_merge", &right, &left)?;
        let later = merged(&fixture, "later", &left, &left_merge)?;
        let both = merged(&fixture, "both", &later, &right_merge)?;
        fixture.git(&["checkout", "--quiet", "--orphan", "unrelated"])?;
        let unrelated = fixture.commit("unrelated")?;
        fixture.reset_to(&base)?;
        fixture.write("octopus", "octopus")?;
        fixture.commit("octopus")?;
        fixture.git(&[
            "merge",
            "--no-edit",
            "--quiet",
            &left.to_string(),
            &right.to_string(),
        ])?;
        let octopus = crate::git::refs::head_object_id(fixture.root())?;
        let parents = git_lines(&fixture, &["rev-parse", "HEAD^@"].map(ToOwned::to_owned))?;
        assert_eq!(parents.len(), 3, "the merge has three parents");
        let commits = [
            base,
            left,
            right,
            left_merge,
            right_merge,
            later,
            both,
            octopus,
            unrelated,
        ];
        let repository = gix::open(fixture.root())?;
        let mut history = SharedHistory::default();
        let missing = ObjectId::from_hex(UNAVAILABLE_OBJECT_ID.as_bytes())?;
        let mut undecided = 0;
        for acting in &commits {
            let id = |commit: &GitObjectId| ObjectId::from_hex(commit.to_string().as_bytes());
            assert!(
                history
                    .unique_merge_base(&repository, id(acting)?, missing)
                    .is_err(),
                "a commit that Git cannot read stops only its own comparison"
            );
            for holder in &commits {
                let arguments = ["merge-base", "--all"]
                    .into_iter()
                    .map(ToOwned::to_owned)
                    .chain([acting.to_string(), holder.to_string()])
                    .collect::<Vec<_>>();
                let bases = git_lines(&fixture, &arguments)?;
                let expected = match bases.as_slice() {
                    [base] => Some(base.clone()),
                    _ => None,
                };
                undecided += usize::from(expected.is_none());
                assert_eq!(
                    history
                        .unique_merge_base(&repository, id(acting)?, id(holder)?)
                        .ok()
                        .map(|base| base.to_string()),
                    expected,
                    "{acting} and {holder}"
                );
            }
        }
        assert!(
            undecided > 2 * (commits.len() - 1),
            "the graph has a pair with two merge bases"
        );
        Ok(())
    }

    #[test]
    fn a_missing_ancestor_stops_only_its_own_comparison() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = fixture.phase_start_head.clone();
        fixture.write("other", "other")?;
        let other = fixture.commit("other")?;
        fixture.reset_to(&base)?;
        fixture.write("lost", "lost")?;
        let lost = fixture.commit("lost")?.to_string();
        fixture.write("tip", "tip")?;
        let tip = fixture.commit("tip")?;
        let (folder, name) = lost.split_at(2);
        std::fs::remove_file(fixture.root().join(".git/objects").join(folder).join(name))?;

        let repository = gix::open(fixture.root())?;
        let id = |commit: &GitObjectId| ObjectId::from_hex(commit.to_string().as_bytes());
        let mut history = SharedHistory::default();
        assert!(
            history
                .unique_merge_base(&repository, id(&other)?, id(&tip)?)
                .is_err()
        );
        assert!(history.commits.is_empty(), "a failed read adds nothing");
        assert_eq!(
            history
                .unique_merge_base(&repository, id(&other)?, id(&base)?)
                .ok(),
            Some(id(&base)?)
        );
        Ok(())
    }
}
