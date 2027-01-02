//! The ancestors of one tip as one bit for each commit.

use std::sync::Arc;

use super::parent_graph::CommitBits;
use super::parent_graph::ParentGraph;
use crate::ids::GitObjectId;

#[derive(Clone)]
enum AncestorSetMembers {
    Numbered(CommitBits),
    /// The graph does not name the tip, so the set has no other commit.
    UnnumberedTip(GitObjectId),
}

/// One tip and all its ancestors, with one bit for each commit of the graph.
///
/// A graph keeps one set for each tip that a caller compares. A repository can have hundreds of
/// worktrees and thousands of commits, so a set must not hold the commit ids.
#[derive(Clone)]
pub(super) struct AncestorSet {
    parent_graph: Arc<ParentGraph<GitObjectId>>,
    members:      AncestorSetMembers,
}

impl AncestorSet {
    pub(super) fn new(parent_graph: &Arc<ParentGraph<GitObjectId>>, tip: &GitObjectId) -> Self {
        Self {
            parent_graph: Arc::clone(parent_graph),
            members:      parent_graph.number(tip).map_or_else(
                || AncestorSetMembers::UnnumberedTip(tip.clone()),
                |number| {
                    AncestorSetMembers::Numbered(parent_graph.ancestors_including(vec![number]))
                },
            ),
        }
    }

    pub(super) fn contains(&self, commit: &GitObjectId) -> bool {
        match &self.members {
            AncestorSetMembers::Numbered(commit_bits) => self
                .parent_graph
                .number(commit)
                .is_some_and(|number| commit_bits.contains(number)),
            AncestorSetMembers::UnnumberedTip(tip) => tip == commit,
        }
    }

    pub(super) fn commits(&self) -> impl Iterator<Item = &GitObjectId> {
        let words = self
            .commit_bits()
            .into_iter()
            .flat_map(|bits| bits.words().iter().copied());
        self.parent_graph
            .commits_in_words(words)
            .chain(self.unnumbered_tip())
    }

    /// Keep only the commits that `other`, a set of the same graph, also has.
    pub(super) fn retain_common(&mut self, other: &Self) {
        match (&mut self.members, &other.members) {
            (
                AncestorSetMembers::Numbered(commit_bits),
                AncestorSetMembers::Numbered(other_commit_bits),
            ) => commit_bits.retain_common(other_commit_bits),
            (
                AncestorSetMembers::UnnumberedTip(tip),
                AncestorSetMembers::UnnumberedTip(other_tip),
            ) if *tip == *other_tip => {},
            _ => self.members = AncestorSetMembers::Numbered(CommitBits::default()),
        }
    }

    /// The commits of this set that `other`, a set of the same graph, does not have.
    pub(super) fn difference<'set>(
        &'set self,
        other: &'set Self,
    ) -> impl Iterator<Item = &'set GitObjectId> {
        self.numbered_commits(other, |word, other_word| word & !other_word)
            .chain(self.unnumbered_tip().filter(|&tip| !other.contains(tip)))
    }

    /// The commits that this set and `other`, a set of the same graph, have.
    pub(super) fn intersection<'set>(
        &'set self,
        other: &'set Self,
    ) -> impl Iterator<Item = &'set GitObjectId> {
        self.numbered_commits(other, |word, other_word| word & other_word)
            .chain(self.unnumbered_tip().filter(|&tip| other.contains(tip)))
    }

    pub(super) fn is_disjoint(&self, other: &Self) -> bool {
        self.intersection(other).next().is_none()
    }

    const fn unnumbered_tip(&self) -> Option<&GitObjectId> {
        match &self.members {
            AncestorSetMembers::Numbered(_) => None,
            AncestorSetMembers::UnnumberedTip(tip) => Some(tip),
        }
    }

    const fn commit_bits(&self) -> Option<&CommitBits> {
        match &self.members {
            AncestorSetMembers::Numbered(commit_bits) => Some(commit_bits),
            AncestorSetMembers::UnnumberedTip(_) => None,
        }
    }

    fn numbered_commits<'set>(
        &'set self,
        other: &'set Self,
        combine: fn(u64, u64) -> u64,
    ) -> impl Iterator<Item = &'set GitObjectId> {
        let other_commit_bits = other.commit_bits();
        let words = self
            .commit_bits()
            .into_iter()
            .flat_map(|commit_bits| commit_bits.words().iter().enumerate())
            .map(move |(index, &word)| {
                let other_word = other_commit_bits.map_or(0, |commit_bits| commit_bits.word(index));
                combine(word, other_word)
            });
        self.parent_graph.commits_in_words(words)
    }

    /// The memory that the bits of this set use.
    #[cfg(test)]
    pub(super) fn capacity_in_bytes(&self) -> usize {
        self.commit_bits().map_or(0, CommitBits::capacity_in_bytes)
    }
}
