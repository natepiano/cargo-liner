//! First-parent history for each holder.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use super::classification::PreLockForeignPathClassification;
use super::git_output::IncursionPathCommit;
use crate::edge::RepositorySnapshot;
use crate::git::HolderChain;
use crate::git::PhaseStartTargetFirstParentHistories;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::ClaimSource;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::worktree::WorktreeHead;

/// `chains` holds the first-parent `HolderChain` values for each holder.
/// `received` holds the path log commits that entered with the merge at `HEAD`.
/// After a fast-forward, a shared commit still rules out `IncursionCommitOrigin::PhaseAuthored`.
#[derive(Default)]
pub(super) struct HolderAuthorship {
    chains:   HashMap<ReservationId, Vec<HolderChain>>,
    received: HashSet<GitObjectId>,
}

impl HolderAuthorship {
    pub(super) fn observe(
        root: &Path,
        reservations: &RetainedReservationSet,
        snapshot: &RepositorySnapshot,
        classification: &PreLockForeignPathClassification,
        ancestry: &PhaseStartTargetFirstParentHistories,
        commits: &[IncursionPathCommit],
    ) -> Self {
        let mut authorship = Self::default();
        let mut holders = Vec::new();
        let mut intervals = Vec::new();
        let mut seen = HashSet::new();
        for holder_id in classification.committed_holders() {
            if !seen.insert(holder_id) {
                continue;
            }
            let Ok(holder) = reservations.reservation(holder_id) else {
                continue;
            };
            if matches!(holder.source(), ClaimSource::Cover { .. }) {
                continue;
            }
            let start = holder.phase_start_head().as_ref();
            if let Ok(observed) = snapshot.reservation(holder_id)
                && let WorktreeHead::Resolved(head) = &observed.worktree_head
                && let Ok(Some(tip)) = holder.claim_branch_tip(root)
                && &tip == head
            {
                holders.push(holder_id);
                intervals.push((start, head));
            } else {
                authorship
                    .chains
                    .entry(holder_id)
                    .or_default()
                    .push(HolderChain::Unavailable);
            }
            if let ReservationLifecycle::Outstanding { protected_tip } = holder.lifecycle() {
                holders.push(holder_id);
                intervals.push((start, protected_tip.as_ref()));
            }
        }
        let chains = ancestry.holder_first_parent_chains(root, &intervals);
        for (holder_id, chain) in holders.into_iter().zip(chains) {
            authorship.chains.entry(holder_id).or_default().push(chain);
        }
        if ancestry.target_parents().len() > 2 {
            return authorship;
        }
        authorship.received.extend(
            commits
                .iter()
                .filter(|commit| ancestry.entered_with_target_merge(&commit.commit))
                .map(|commit| commit.commit.clone()),
        );
        authorship
    }

    pub(super) fn excludes(&self, holder_id: ReservationId, commit: &GitObjectId) -> bool {
        self.chains.get(&holder_id).is_some_and(|chains| {
            chains.iter().all(
                |chain| matches!(chain, HolderChain::Known(commits) if !commits.contains(commit)),
            )
        })
    }

    pub(super) fn received_from(&self, holder_id: ReservationId, commit: &GitObjectId) -> bool {
        self.received.contains(commit)
            && self.chains.get(&holder_id).is_some_and(|chains| {
                chains.iter().any(|chain| {
                    matches!(chain, HolderChain::Known(commits) if commits.contains(commit))
                })
            })
    }

    /// A commit before a holder's `claimed_at` could not enter that holder's scope.
    /// A commit that `Self::received_from` attributes to that holder also does not enter it.
    pub(super) fn enters(
        &self,
        reservations: &RetainedReservationSet,
        holders: &[ReservationId],
        commit: &IncursionPathCommit,
    ) -> bool {
        holders.iter().any(|&holder_id| {
            !self.received_from(holder_id, &commit.commit)
                && reservations
                    .reservation(holder_id)
                    .is_ok_and(|holder| !holder.claimed_at().follows(commit.committed_at))
        })
    }
}
