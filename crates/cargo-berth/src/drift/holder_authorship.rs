//! First-parent history for each holder.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use super::classification::PreLockForeignPathClassification;
use super::git_output::IncursionPathCommit;
use super::provenance::HolderLogs;
use super::provenance::HolderPathLog;
use super::provenance::IncursionAnchorAttribution;
use super::provenance::IncursionAttributionBatch;
use super::writes::HeadResolution;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::FirstParentChain;
use crate::git::PathLogHistory;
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

/// `HolderAuthorship::entry_rule` selects how `HolderAuthorship::enters` judges commits outside the
/// target.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CommitEntryRule {
    /// The holder is in `ForeignPathCandidate::holders`.
    /// `HolderAuthorship::received_from` or `claimed_at` can exclude each commit.
    FirstRead,
    /// The file at `HEAD` matches the holder's version at the unique merge base.
    /// `PathReceipt::received_from` names this holder for all applicable commits.
    Received,
    /// `PathReceipt::first_holders` is empty and drift cannot prove receipt.
    Unproven,
    /// The first read found another holder, and the lane did not receive every commit from this new
    /// holder. Only `claimed_at` can exclude a commit.
    ClaimTimeOnly,
}

impl CommitEntryRule {
    pub(super) const fn path_log_history(self) -> PathLogHistory {
        match self {
            Self::FirstRead => PathLogHistory::Simplified,
            Self::Received | Self::Unproven | Self::ClaimTimeOnly => PathLogHistory::AllParents,
        }
    }
}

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
        log: &HolderPathLog,
        resolution: &HeadResolution<'_>,
        checked_tips: &[(ReservationId, &GitObjectId)],
    ) -> Self {
        if ancestry.target_parents().len() > 2 {
            return Self::Octopus;
        }
        let (head, kept) = match *resolution {
            HeadResolution::NoMerge => return Self::PhaseOnly,
            HeadResolution::DiffUnavailable { head, .. } => (head, HashMap::new()),
            HeadResolution::Compared { head, first } => {
                let paths = log
                    .commits
                    .iter()
                    .find(|commit| &commit.commit == head)
                    .map_or(&[][..], |commit| commit.paths.as_slice());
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
            received: log
                .commits
                .iter()
                .filter(|commit| ancestry.entered_with_target_merge(&commit.commit))
                .map(|commit| commit.commit.clone())
                .collect(),
            kept,
        }
    }
}

/// Evidence for a path that reconciliation added to a holder's `MergeExtent`.
pub(super) struct PathReceipt {
    pub(super) first_holders: Vec<ReservationId>,
    pub(super) received_from: HashSet<ReservationId>,
}

/// Except for `ClaimSource::Cover`, only `Current`, a live or protected tip, can prove receipt for
/// a new holder. `HistoryOnly` holds a reflog chain or an unavailable chain.
enum HolderTipChain {
    Current {
        tip:   GitObjectId,
        chain: FirstParentChain,
    },
    HistoryOnly(FirstParentChain),
}

impl HolderTipChain {
    const fn chain(&self) -> &FirstParentChain {
        match self {
            Self::Current { chain, .. } | Self::HistoryOnly(chain) => chain,
        }
    }
}

#[derive(Default)]
pub(super) struct HolderAuthorship {
    chains:                         HashMap<ReservationId, Vec<HolderTipChain>>,
    receipt:                        HolderLogs<HolderReceipt>,
    pub(super) new_holder_receipts:
        HashMap<ReservationId, HashMap<ReservationScopePath, PathReceipt>>,
}

impl HolderAuthorship {
    pub(super) fn observe(
        root: &Path,
        reservations: &RetainedReservationSet,
        snapshot: &RepositorySnapshot,
        classification: &PreLockForeignPathClassification,
        ancestry: &PhaseStartTargetFirstParentHistories,
        batch: &IncursionAttributionBatch,
        resolution: &HolderLogs<HeadResolution<'_>>,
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
                    .push(HolderTipChain::HistoryOnly(FirstParentChain::Unavailable));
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
                            .extend(earlier.into_iter().map(HolderTipChain::HistoryOnly));
                    }
                    holder.id()
                },
            };
            authorship
                .chains
                .entry(holder_id)
                .or_default()
                .push(HolderTipChain::Current {
                    tip: head.clone(),
                    chain,
                });
        }
        let observe = |log, resolution| {
            HolderReceipt::observe(root, ancestry, log, resolution, &checked_tips)
        };
        authorship.receipt = HolderLogs {
            known:          observe(&batch.logs.known, &resolution.known),
            newly_recorded: observe(&batch.logs.newly_recorded, &resolution.newly_recorded),
        };
        authorship
    }

    pub(super) fn excludes(&self, holder_id: ReservationId, commit: &GitObjectId) -> bool {
        self.chains
            .get(&holder_id)
            .is_some_and(|chains| chains.iter().all(|chain| chain.chain().excludes(commit)))
    }

    pub(super) fn current_tips(
        &self,
        holder: ReservationId,
    ) -> impl Iterator<Item = (&GitObjectId, &FirstParentChain)> {
        self.chains
            .get(&holder)
            .into_iter()
            .flatten()
            .filter_map(|tip_chain| match tip_chain {
                HolderTipChain::Current { tip, chain } => Some((tip, chain)),
                HolderTipChain::HistoryOnly(_) => None,
            })
    }

    pub(super) fn received_from(
        &self,
        path_log_history: PathLogHistory,
        phase: &FirstParentChain,
        holder_id: ReservationId,
        chain: &FirstParentChain,
        commit: &GitObjectId,
        path: &ReservationScopePath,
    ) -> bool {
        let receipt = self.receipt.get(path_log_history);
        let received = match receipt {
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
        received && chain.contains(commit)
    }

    /// Classification and the incursion report share the evidence in `new_holder_receipts`.
    pub(super) fn entry_rule(
        &self,
        subject: ReservationId,
        holder: ReservationId,
        path: &ReservationScopePath,
    ) -> CommitEntryRule {
        let Some(path_receipt) = self
            .new_holder_receipts
            .get(&subject)
            .and_then(|paths| paths.get(path))
        else {
            return CommitEntryRule::FirstRead;
        };
        if path_receipt.first_holders.contains(&holder) {
            CommitEntryRule::FirstRead
        } else if path_receipt.received_from.contains(&holder) {
            CommitEntryRule::Received
        } else if path_receipt.first_holders.is_empty() {
            CommitEntryRule::Unproven
        } else {
            CommitEntryRule::ClaimTimeOnly
        }
    }

    pub(super) fn receipt_excludes_commit(
        &self,
        phase: &FirstParentChain,
        holder: ReservationId,
        commit: &GitObjectId,
        path: &ReservationScopePath,
        rule: CommitEntryRule,
    ) -> bool {
        match rule {
            CommitEntryRule::FirstRead => self.chains.get(&holder).is_some_and(|chains| {
                chains.iter().any(|tip_chain| {
                    self.received_from(
                        rule.path_log_history(),
                        phase,
                        holder,
                        tip_chain.chain(),
                        commit,
                        path,
                    )
                })
            }),
            CommitEntryRule::Received => true,
            CommitEntryRule::ClaimTimeOnly | CommitEntryRule::Unproven => false,
        }
    }

    /// `Unproven` keeps the collision even for finished work or a commit before the claim.
    /// Otherwise receipt, finished work or `claimed_at` can exclude the commit.
    pub(super) fn enters(
        &self,
        reservations: &RetainedReservationSet,
        anchor: &IncursionAnchorAttribution,
        holder_id: ReservationId,
        commit: &IncursionPathCommit,
        path: &ReservationScopePath,
        rule: CommitEntryRule,
    ) -> bool {
        rule == CommitEntryRule::Unproven
            || (!anchor.finished_work.contains(&commit.commit)
                && !self.receipt_excludes_commit(
                    &anchor.phase_chain,
                    holder_id,
                    &commit.commit,
                    path,
                    rule,
                )
                && reservations
                    .reservation(holder_id)
                    .is_ok_and(|holder| !holder.claimed_at().follows(commit.committed_at)))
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
