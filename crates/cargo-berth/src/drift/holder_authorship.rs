//! First-parent history for each holder.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use super::classification::PreLockForeignPathClassification;
use super::git_output::IncursionPathCommit;
use super::provenance::IncursionAttributionBatch;
use super::writes::HeadResolution;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::FirstParentChain;
use crate::git::PhaseStartTargetFirstParentHistories;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::ClaimSource;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::worktree::WorktreeHead;

enum HolderTip<'holder> {
    ClaimBranch(&'holder Reservation),
    Protected(ReservationId),
}

#[derive(Default)]
enum HolderReceipt {
    #[default]
    PhaseOnly,
    Octopus,
    Merge {
        head:     GitObjectId,
        received: HashSet<GitObjectId>,
        kept:     HashMap<ReservationId, HashSet<ReservationScopePath>>,
    },
}

impl HolderReceipt {
    fn observe(
        root: &Path,
        ancestry: &PhaseStartTargetFirstParentHistories,
        batch: &IncursionAttributionBatch,
        resolution: &HeadResolution<'_>,
        checked_tips: &[(ReservationId, &GitObjectId)],
    ) -> Self {
        let (head, kept) = match *resolution {
            HeadResolution::NoMerge => return Self::PhaseOnly,
            HeadResolution::DiffUnavailable { head, .. } => (head, HashMap::new()),
            HeadResolution::Compared { head, first } => {
                let paths = batch.merge_paths(head);
                let kept = if paths.is_empty() || checked_tips.is_empty() {
                    HashMap::new()
                } else {
                    git::kept_holder_paths(root, head, first, paths, checked_tips)
                };
                (head, kept)
            },
        };
        Self::Merge {
            head: head.clone(),
            received: batch.received_at_head(ancestry),
            kept,
        }
    }
}

#[derive(Default)]
pub(super) struct HolderAuthorship {
    chains:  HashMap<ReservationId, Vec<FirstParentChain>>,
    receipt: HolderReceipt,
}

impl HolderAuthorship {
    pub(super) fn observe(
        root: &Path,
        reservations: &RetainedReservationSet,
        snapshot: &RepositorySnapshot,
        classification: &PreLockForeignPathClassification,
        ancestry: &PhaseStartTargetFirstParentHistories,
        batch: &IncursionAttributionBatch,
        resolution: &HeadResolution<'_>,
    ) -> Self {
        let mut authorship = Self::default();
        let mut checked_tips = Vec::new();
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
                holders.push(HolderTip::ClaimBranch(holder));
                intervals.push((start, head));
            } else {
                authorship
                    .chains
                    .entry(holder_id)
                    .or_default()
                    .push(FirstParentChain::Unavailable);
            }
            if let ReservationLifecycle::Outstanding { protected_tip } = holder.lifecycle() {
                holders.push(HolderTip::Protected(holder_id));
                intervals.push((start, protected_tip.as_ref()));
            }
        }
        let chains = ancestry.holder_first_parent_chains(root, &intervals);
        for ((tip, (_, head)), chain) in holders.into_iter().zip(intervals).zip(chains) {
            let holder_id = match tip {
                HolderTip::Protected(id) => id,
                HolderTip::ClaimBranch(holder) => {
                    if live_tip_covers_checkpoint(holder, &chain) {
                        checked_tips.push((holder.id(), head));
                    }
                    if let ClaimHeadSnapshot::Branch {
                        full_ref,
                        head: claim,
                    } = holder.head_snapshot()
                        && batch.needs_holder_reflog(
                            reservations,
                            classification,
                            holder.id(),
                            &chain,
                        )
                    {
                        let earlier = ancestry.rewritten_holder_chains(
                            holder.worktree_root().as_ref(),
                            &full_ref.to_string(),
                            holder.claimed_at(),
                            claim.as_ref(),
                            head,
                        );
                        authorship
                            .chains
                            .entry(holder.id())
                            .or_default()
                            .extend(earlier);
                    }
                    holder.id()
                },
            };
            authorship.chains.entry(holder_id).or_default().push(chain);
        }
        authorship.receipt = if ancestry.target_parents().len() > 2 {
            HolderReceipt::Octopus
        } else {
            HolderReceipt::observe(root, ancestry, batch, resolution, &checked_tips)
        };
        authorship
    }

    pub(super) fn excludes(&self, holder_id: ReservationId, commit: &GitObjectId) -> bool {
        self.chains
            .get(&holder_id)
            .is_some_and(|chains| chains.iter().all(|chain| chain.excludes(commit)))
    }

    pub(super) fn received_from(
        &self,
        phase: &FirstParentChain,
        holder_id: ReservationId,
        commit: &GitObjectId,
        path: &ReservationScopePath,
    ) -> bool {
        let received = match &self.receipt {
            HolderReceipt::Octopus => return false,
            HolderReceipt::PhaseOnly => phase.excludes(commit),
            HolderReceipt::Merge {
                head,
                received,
                kept,
            } => {
                if head == commit {
                    return kept
                        .get(&holder_id)
                        .is_some_and(|paths| paths.contains(path));
                }
                phase.excludes(commit) || received.contains(commit)
            },
        };
        received
            && self
                .chains
                .get(&holder_id)
                .is_some_and(|chains| chains.iter().any(|chain| chain.contains(commit)))
    }

    /// A commit before a holder's `claimed_at` could not enter that holder's scope.
    /// A commit that `Self::received_from` attributes to that holder also does not enter it.
    pub(super) fn enters(
        &self,
        reservations: &RetainedReservationSet,
        phase: &FirstParentChain,
        holders: &[ReservationId],
        commit: &IncursionPathCommit,
        path: &ReservationScopePath,
    ) -> bool {
        holders.iter().any(|&holder_id| {
            !self.received_from(phase, holder_id, &commit.commit, path)
                && reservations
                    .reservation(holder_id)
                    .is_ok_and(|holder| !holder.claimed_at().follows(commit.committed_at))
        })
    }
}

fn live_tip_covers_checkpoint(holder: &Reservation, chain: &FirstParentChain) -> bool {
    let FirstParentChain::Known(commits) = chain else {
        return false;
    };
    let ReservationLifecycle::Outstanding { protected_tip } = holder.lifecycle() else {
        return true;
    };
    let tip = protected_tip.as_ref();
    tip == holder.phase_start_head().as_ref() || commits.contains(tip)
}
