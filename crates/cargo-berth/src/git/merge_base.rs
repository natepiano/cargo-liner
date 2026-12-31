//! The comparisons of one operation share parent links to find merge bases.

use std::collections::HashMap;
use std::collections::HashSet;

use gix::ObjectId;
use gix::Repository;

use super::parent_graph::CommitBits;
use super::parent_graph::ParentGraph;
use super::timing::ScopeFallback;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

/// Git must compare the complete trees when a partial answer lacks evidence.
pub(super) struct MergeRequired;

/// The parent links that the comparisons of one operation read.
///
/// Each successful read saves the parent links of both commits and all their ancestors.
/// A failed read adds nothing, so a later comparison can read the same commits again.
/// Reject shallow history, grafts and replacements because they change parent links.
#[derive(Default)]
pub(super) struct SharedHistory {
    parent_graph:     ParentGraph<ObjectId>,
    /// The ancestors of each acting commit, which many holders are compared with.
    acting_ancestors: HashMap<usize, CommitBits>,
}

impl SharedHistory {
    /// Find the merge base of two commits. Several merge bases, or none, need a merge by Git.
    pub(super) fn unique_merge_base(
        &mut self,
        repository: &Repository,
        acting: ObjectId,
        holder: ObjectId,
    ) -> Result<ObjectId, ScopeFallback> {
        let unreadable = ScopeFallback::UnreadableHistory;
        self.read(repository, acting, holder)
            .map_err(|_| unreadable)?;
        let acting = self.parent_graph.number(&acting).ok_or(unreadable)?;
        let holder = self.parent_graph.number(&holder).ok_or(unreadable)?;
        let acting_ancestors = self
            .acting_ancestors
            .entry(acting)
            .or_insert_with(|| self.parent_graph.ancestors_including(vec![acting]));
        let mut candidates = Vec::new();
        let mut visited = HashSet::new();
        let mut pending = vec![holder];
        while let Some(number) = pending.pop() {
            if !visited.insert(number) {
                continue;
            }
            // A commit that a later comparison read is not an ancestor, and has no entry.
            if acting_ancestors.contains(number) {
                candidates.push(number);
            } else {
                pending.extend(self.parent_graph.parents(number));
            }
        }
        // A candidate is not a merge base if another candidate already contains it.
        if candidates.len() > 1 {
            let parents = candidates
                .iter()
                .flat_map(|&candidate| self.parent_graph.parents(candidate))
                .copied()
                .collect();
            let contained = self.parent_graph.ancestors_including(parents);
            candidates.retain(|&candidate| !contained.contains(candidate));
        }
        match candidates.as_slice() {
            [base] => Ok(*self.parent_graph.id(*base)),
            [] => Err(ScopeFallback::NoMergeBase),
            _ => Err(ScopeFallback::SeveralMergeBases),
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
        if [acting, holder]
            .iter()
            .all(|commit| self.parent_graph.number(commit).is_some())
        {
            return Ok(());
        }
        #[cfg(test)]
        test_work::record(Work::HistoryRead);
        let mut links = Vec::new();
        let walk = repository
            .rev_walk([acting, holder])
            .selected(|id| self.parent_graph.number(id).is_none())
            .map_err(|_| MergeRequired)?;
        for commit in walk {
            let commit = commit.map_err(|_| MergeRequired)?;
            #[cfg(test)]
            if commit.generation.is_none() {
                test_work::record(Work::HistoryObjectDecode);
            }
            links.push((commit.id, commit.parent_ids));
        }
        self.parent_graph.extend(links).map_err(|_| MergeRequired)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use gix::ObjectId;

    use super::SharedHistory;
    use crate::git::RepositorySnapshot;
    use crate::git::command;
    use crate::git::fixture;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::HistoryCommit;
    use crate::git::fixture::PRIMARY_PATH;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::git::read;
    use crate::git::timing::ScopeFallback;
    use crate::ids::GitObjectId;
    use crate::test_work::WorkCounter;

    fn id(commit: &GitObjectId) -> FixtureResult<ObjectId> {
        Ok(ObjectId::from_hex(commit.to_string().as_bytes())?)
    }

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
    fn a_merge_at_each_holder_stops_the_target_search() -> FixtureResult {
        let checkout = tempfile::tempdir()?;
        // Marks 1 through 60 form the target line. Mark 61 branches from the root.
        let parents = (1..60).map(|mark| [mark]).collect::<Vec<_>>();
        let mut history: Vec<HistoryCommit<'_>> = vec![(&[], &[])];
        for parent in &parents {
            history.push((parent, &[]));
        }
        history.push((&[1], &[]));
        for _ in 0..4 {
            history.push((&[59, 61], &[]));
        }
        let commits = fixture::import_commits(checkout.path(), &history)?;
        let repository = gix::open(checkout.path())?;
        let target = id(&commits[59])?;
        let base = id(&commits[58])?;
        let shared = Mutex::new(SharedHistory::default());
        let work = WorkCounter::start();
        for holder in &commits[61..] {
            assert_eq!(
                read::unique_merge_base(&repository, target, id(holder)?, &shared),
                Ok(base)
            );
        }
        assert_eq!(work.finish().linear_commit_reads, 8);
        Ok(())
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
        let mut shared_history = SharedHistory::default();
        let missing = ObjectId::from_hex(UNAVAILABLE_OBJECT_ID.as_bytes())?;
        let shared = Mutex::new(SharedHistory::default());
        let mut saw_several_bases = false;
        for acting in &commits {
            assert!(
                shared_history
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
                    [] => Err(ScopeFallback::NoMergeBase),
                    [base] => Ok(ObjectId::from_hex(base.as_bytes())?),
                    _ => {
                        saw_several_bases = true;
                        Err(ScopeFallback::SeveralMergeBases)
                    },
                };
                assert_eq!(
                    shared_history.unique_merge_base(&repository, id(acting)?, id(holder)?),
                    expected,
                    "{acting} and {holder}"
                );
                assert_eq!(
                    read::unique_merge_base(&repository, id(acting)?, id(holder)?, &shared),
                    expected,
                    "{acting} and {holder}"
                );
            }
        }
        assert!(
            saw_several_bases,
            "the graph has a pair with several merge bases"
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
        let merge = merged(&fixture, "merge", &tip, &other)?;
        fixture.write("next", "next")?;
        fixture.commit("next")?;
        fixture.write("last", "last")?;
        let newest = fixture.commit("last")?;
        let (folder, name) = lost.split_at(2);
        std::fs::remove_file(fixture.root().join(".git/objects").join(folder).join(name))?;

        let repository = gix::open(fixture.root())?;
        let mut shared_history = SharedHistory::default();
        assert!(
            shared_history
                .unique_merge_base(&repository, id(&other)?, id(&tip)?)
                .is_err()
        );
        assert!(
            shared_history.parent_graph.is_empty(),
            "a failed read adds nothing"
        );
        assert_eq!(
            shared_history
                .unique_merge_base(&repository, id(&other)?, id(&base)?)
                .ok(),
            Some(id(&base)?)
        );
        let shared = Mutex::new(SharedHistory::default());
        assert_eq!(
            read::unique_merge_base(&repository, id(&newest)?, id(&merge)?, &shared),
            Ok(id(&merge)?)
        );
        assert_eq!(
            read::unique_merge_base(&repository, id(&merge)?, id(&other)?, &shared),
            Err(ScopeFallback::UnreadableHistory)
        );
        Ok(())
    }
}
