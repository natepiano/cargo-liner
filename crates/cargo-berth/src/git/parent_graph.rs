//! Numbered commits with their parent links, and sets of these commits with one bit for each
//! commit.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

use super::constants::COMMITS_PER_WORD;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

/// A new commit names a parent that has no number.
pub(super) struct UnnumberedParent;

struct NumberedCommit<Id> {
    id:      Id,
    parents: Vec<usize>,
}

/// One number for each commit, and the parent links between these numbers.
pub(super) struct ParentGraph<Id> {
    numbers: HashMap<Id, usize>,
    commits: Vec<NumberedCommit<Id>>,
}

impl<Id: Clone + Eq + Hash> ParentGraph<Id> {
    /// Number each commit that these parent links name.
    ///
    /// A parent can have no links of its own, as at the edge of a shallow history. It also has a
    /// number, because it is an ancestor of its child.
    pub(super) fn new(parents_by_commit: &HashMap<Id, Vec<Id>>) -> Self {
        let mut numbers = HashMap::with_capacity(parents_by_commit.len());
        let mut ids = Vec::with_capacity(parents_by_commit.len());
        for id in parents_by_commit
            .iter()
            .flat_map(|(commit, parents)| std::iter::once(commit).chain(parents))
        {
            numbers.entry(id.clone()).or_insert_with(|| {
                ids.push(id);
                ids.len() - 1
            });
        }
        let commits = ids
            .into_iter()
            .map(|id| NumberedCommit {
                id:      id.clone(),
                parents: parents_by_commit
                    .get(id)
                    .into_iter()
                    .flatten()
                    .map(|parent| numbers[parent])
                    .collect(),
            })
            .collect();
        Self { numbers, commits }
    }

    /// Add new commits with their parents. If a parent is not in `links` and has no number, add
    /// nothing.
    pub(super) fn extend<Parents: AsRef<[Id]>>(
        &mut self,
        links: Vec<(Id, Parents)>,
    ) -> Result<(), UnnumberedParent> {
        let added = links
            .iter()
            .enumerate()
            .map(|(index, (id, _))| (id.clone(), self.commits.len() + index))
            .collect::<HashMap<_, _>>();
        let commits = links
            .into_iter()
            .map(|(id, parents)| {
                let parents = parents
                    .as_ref()
                    .iter()
                    .map(|parent| {
                        added
                            .get(parent)
                            .or_else(|| self.numbers.get(parent))
                            .copied()
                            .ok_or(UnnumberedParent)
                    })
                    .collect::<Result<_, _>>()?;
                Ok(NumberedCommit { id, parents })
            })
            .collect::<Result<Vec<_>, UnnumberedParent>>()?;
        self.commits.extend(commits);
        self.numbers.extend(added);
        Ok(())
    }

    pub(super) fn number<Query>(&self, id: &Query) -> Option<usize>
    where
        Id: Borrow<Query>,
        Query: Eq + Hash + ?Sized,
    {
        self.numbers.get(id).copied()
    }
}

impl<Id> ParentGraph<Id> {
    pub(super) fn id(&self, number: usize) -> &Id { &self.commits[number].id }

    pub(super) fn parents(&self, number: usize) -> &[usize] { &self.commits[number].parents }

    /// The commits with these numbers and all their ancestors.
    pub(super) fn ancestors_including(&self, mut pending: Vec<usize>) -> CommitBits {
        let mut ancestors = CommitBits(vec![0; self.commits.len().div_ceil(COMMITS_PER_WORD)]);
        while let Some(number) = pending.pop() {
            if !ancestors.insert(number) {
                continue;
            }
            #[cfg(test)]
            test_work::record(Work::AncestryParents);
            pending.extend(self.parents(number));
        }
        ancestors
    }

    /// The commits whose bits are set in `words`. The first word is for the first commit numbers.
    pub(super) fn commits_in_words(
        &self,
        words: impl Iterator<Item = u64>,
    ) -> impl Iterator<Item = &Id> {
        words
            .zip(self.commits.chunks(COMMITS_PER_WORD))
            .filter(|(word, _)| *word != 0)
            .flat_map(|(word, commits)| {
                commits
                    .iter()
                    .enumerate()
                    .filter(move |(bit, _)| (word >> bit) & 1 == 1)
                    .map(|(_, commit)| &commit.id)
            })
    }

    #[cfg(test)]
    pub(super) const fn is_empty(&self) -> bool { self.commits.is_empty() }
}

impl<Id> Default for ParentGraph<Id> {
    fn default() -> Self {
        Self {
            numbers: HashMap::new(),
            commits: Vec::new(),
        }
    }
}

/// One bit for each commit number. A number above the last word is not in the set, because the
/// graph can get more commits after the walk that made the set.
#[derive(Clone, Default)]
pub(super) struct CommitBits(Vec<u64>);

impl CommitBits {
    /// Add the commit with this number. Return `false` if the set has it.
    fn insert(&mut self, number: usize) -> bool {
        let word = &mut self.0[number / COMMITS_PER_WORD];
        let bit = 1_u64 << (number % COMMITS_PER_WORD);
        let is_new = *word & bit == 0;
        *word |= bit;
        is_new
    }

    pub(super) fn contains(&self, number: usize) -> bool {
        (self.word(number / COMMITS_PER_WORD) >> (number % COMMITS_PER_WORD)) & 1 == 1
    }

    pub(super) const fn words(&self) -> &[u64] { self.0.as_slice() }

    pub(super) fn word(&self, index: usize) -> u64 {
        self.0.get(index).copied().unwrap_or_default()
    }

    pub(super) fn retain_common(&mut self, other: &Self) {
        for (index, word) in self.0.iter_mut().enumerate() {
            *word &= other.word(index);
        }
    }

    #[cfg(test)]
    pub(super) const fn capacity_in_bytes(&self) -> usize { self.0.capacity() * size_of::<u64>() }
}
