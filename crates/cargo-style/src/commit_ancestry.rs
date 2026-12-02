//! Answer commit ancestry from the object database, with no git process for each pair.

use std::collections::HashMap;

use gix::ObjectId;
use gix::Repository;

/// What the object database proves about one ancestry question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ancestry {
    Ancestor,
    NotAncestor,
    /// An abbreviated id, a missing object or a non-commit object: `git merge-base` decides.
    Unproved,
}

/// The parents of each commit read so far, and the commits each tip reaches.
#[derive(Default)]
pub(crate) struct CommitAncestry {
    /// The dense index of each commit id met so far.
    indexes:   HashMap<ObjectId, usize>,
    ids:       Vec<ObjectId>,
    parents:   Vec<Parents>,
    reachable: HashMap<usize, Reach>,
}

#[derive(Clone)]
enum Parents {
    Unread,
    Read(Vec<usize>),
    /// The object is missing or is not a commit.
    Unreadable,
}

enum Reach {
    Walked(CommitSet),
    /// The walk met a commit that the object database cannot read.
    Incomplete,
}

/// A set of dense commit indexes.
#[derive(Default)]
struct CommitSet(Vec<u64>);

impl CommitSet {
    fn contains(&self, index: usize) -> bool {
        self.0
            .get(index / 64)
            .is_some_and(|word| word & (1 << (index % 64)) != 0)
    }

    /// Add `index`; false when it was already present.
    fn insert(&mut self, index: usize) -> bool {
        let word = index / 64;
        if self.0.len() <= word {
            self.0.resize(word + 1, 0);
        }
        let bit = 1 << (index % 64);
        let absent = self.0[word] & bit == 0;
        self.0[word] |= bit;
        absent
    }

    fn extend(&mut self, other: &Self) {
        if self.0.len() < other.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        for (word, bits) in self.0.iter_mut().zip(&other.0) {
            *word |= bits;
        }
    }
}

impl CommitAncestry {
    /// Whether `base` is `tip` or an ancestor of it, as `git merge-base --is-ancestor` answers.
    pub(crate) fn ancestry(&mut self, repository: &Repository, base: &str, tip: &str) -> Ancestry {
        let (Ok(base), Ok(tip)) = (
            ObjectId::from_hex(base.as_bytes()),
            ObjectId::from_hex(tip.as_bytes()),
        ) else {
            return Ancestry::Unproved;
        };
        let base = self.index(base);
        if matches!(self.parents_of(repository, base), Parents::Unreadable) {
            return Ancestry::Unproved;
        }
        let tip = self.index(tip);
        if !self.reachable.contains_key(&tip) {
            let reach = self.walk(repository, tip);
            let _ = self.reachable.insert(tip, reach);
        }
        match &self.reachable[&tip] {
            Reach::Walked(set) if set.contains(base) => Ancestry::Ancestor,
            Reach::Walked(_) => Ancestry::NotAncestor,
            Reach::Incomplete => Ancestry::Unproved,
        }
    }

    fn walk(&mut self, repository: &Repository, tip: usize) -> Reach {
        let mut set = CommitSet::default();
        let mut pending = vec![tip];
        while let Some(commit) = pending.pop() {
            if !set.insert(commit) {
                continue;
            }
            let Parents::Read(parents) = self.parents_of(repository, commit) else {
                return Reach::Incomplete;
            };
            for parent in parents {
                match self.reachable.get(&parent) {
                    Some(Reach::Walked(known)) => set.extend(known),
                    Some(Reach::Incomplete) => return Reach::Incomplete,
                    None => pending.push(parent),
                }
            }
        }
        Reach::Walked(set)
    }

    /// The parents of the commit at `index`, read from the object database on first use.
    fn parents_of(&mut self, repository: &Repository, index: usize) -> Parents {
        if matches!(self.parents[index], Parents::Unread) {
            let parents = repository
                .find_commit(self.ids[index])
                .map(|commit| commit.parent_ids().map(gix::Id::detach).collect::<Vec<_>>());
            let read = parents.map_or(Parents::Unreadable, |parents| {
                Parents::Read(
                    parents
                        .into_iter()
                        .map(|parent| self.index(parent))
                        .collect(),
                )
            });
            self.parents[index] = read;
        }
        self.parents[index].clone()
    }

    /// The dense index of `id`; its parents stay unread until a walk needs them.
    fn index(&mut self, id: ObjectId) -> usize {
        if let Some(&index) = self.indexes.get(&id) {
            return index;
        }
        let index = self.ids.len();
        let _ = self.indexes.insert(id, index);
        self.ids.push(id);
        self.parents.push(Parents::Unread);
        index
    }
}
