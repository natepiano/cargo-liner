//! The end of a reservation whose holder worktree is removed.

use std::iter;
use std::path::Path;

use super::ObservedIntegration;
use super::ReleaseAppend;
use super::ReleaseNotice;
use super::ReleasePayloadSeed;
use super::ReleaseRepositoryContext;
use super::evidence_operation;
use super::git_diagnostic;
use super::proven_release_operation;
use super::require_absent_holder;
use crate::git::MergePurpose;
use crate::git::Reachability;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::ClaimHeadSnapshot;
use crate::output::LaterWorkSource;
use crate::output::ReleaseDiagnostic;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::MergeExtent;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::Reservation;

/// Whether the holder worktree is gone, so that no known folder can hold its edits.
///
/// The proof is the same as for an absent holder without a checkpoint. No registration can belong
/// to the holder, also not a prunable one, and nothing is at the recorded path. A folder at that
/// path can hold edits although Git does not list it, for example after `git worktree prune` ran
/// while its disk was away. A replacement checkout is also at that path.
///
/// Only an unavailable extent needs a check of the worktree list.
pub(super) fn holder_worktree_is_removed(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
) -> bool {
    if !matches!(
        release_repository_context.merge_extent,
        MergeExtent::Unavailable { .. }
    ) {
        return false;
    }
    let recorded_root: &Path = reservation.worktree_root().as_ref();
    require_absent_holder(release_repository_context.repository, reservation).is_ok()
        && matches!(recorded_root.try_exists(), Ok(false))
}

/// Use the commit that reconciliation found in the history of the target.
///
/// A later edit on the target can hide a squash or a rebase from a comparison with its tip.
pub(super) fn removed_holder_evidence(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    protected_tip: &ProtectedReservationTip,
    current_trunk: &GitObjectId,
    evidence: IntegrationEvidenceStatus,
) -> IntegrationEvidenceStatus {
    if !matches!(
        evidence,
        IntegrationEvidenceStatus::NotIntegrated | IntegrationEvidenceStatus::TrunkRewritten
    ) {
        return evidence;
    }
    let ObservedIntegration::Historical {
        protected_tip: observed_tip,
        witness,
    } = release_repository_context.observed_integration
    else {
        return evidence;
    };
    if observed_tip != protected_tip {
        return evidence;
    }
    match release_repository_context.witness_ancestry(witness.as_ref(), current_trunk) {
        Ok(Reachability::Ancestor) => {
            witness.revalidate_ancestry(current_trunk, |_| Reachability::Ancestor)
        },
        _ => evidence,
    }
}

/// Judge the saved commit of a holder whose worktree is gone.
///
/// Earlier scopes can contain work outside the recorded commits. Keep the reservation open in this
/// case. The answer lists uncommitted files from the last read. These files alone do not keep the
/// reservation open because no folder contains them now.
pub(super) fn removed_holder_operation(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    current_trunk: &GitObjectId,
    evidence: IntegrationEvidenceStatus,
    diagnostic: ReleaseDiagnostic,
) -> ReleaseAppend {
    let target = release_repository_context.judging_branch.target();
    let open = |evidence, diagnostic| {
        evidence_operation(
            release_repository_context,
            reservation,
            evidence,
            protected_tip.clone(),
            diagnostic,
        )
    };
    let extent = release_repository_context.merge_extent;
    let append = if let IntegrationEvidenceStatus::Integrated { witness, .. } = &evidence {
        match later_work(
            release_repository_context,
            reservation,
            protected_tip,
            current_trunk,
        ) {
            Ok(None) if extent.has_kept_scopes() => open(
                IntegrationEvidenceStatus::ObjectUnknown,
                ReleaseDiagnostic::RemovedHolderWithKeptWork {
                    root:  reservation.worktree_root().clone(),
                    paths: extent.kept_path_list(),
                },
            ),
            Ok(None) => {
                proven_release_operation(reservation.id(), protected_tip, witness, evidence.clone())
            },
            Ok(Some(LaterWork { source, paths })) => {
                let mut append = open(
                    IntegrationEvidenceStatus::NotIntegrated,
                    ReleaseDiagnostic::Conclusive,
                );
                append.payload_seed = ReleasePayloadSeed::LaterWork {
                    reservation_id: reservation.id(),
                    source,
                    pending_paths: paths,
                    protected_tip: protected_tip.clone(),
                    target: target.clone(),
                };
                append
            },
            Err(diagnostic) => open(IntegrationEvidenceStatus::ObjectUnknown, diagnostic),
        }
    } else {
        open(evidence, diagnostic)
    };
    let uncommitted_paths: Vec<_> = release_repository_context
        .merge_extent
        .last_observed_key()
        .into_iter()
        .flat_map(|key| key.working_tree.uncommitted_paths())
        .cloned()
        .collect();
    if uncommitted_paths.is_empty() {
        return append;
    }
    append.with_notice(ReleaseNotice::UncommittedPathsOfRemovedWorktree {
        worktree_root: reservation.worktree_root().clone(),
        uncommitted_paths,
    })
}

/// Reserved files that a commit after the saved one changed.
struct LaterWork {
    source: LaterWorkSource,
    paths:  Vec<ReservationScopePath>,
}

/// Find work after the saved commit that the holder has and the target does not.
///
/// The claim branch can have such work. The journal can also name such work that the claim branch
/// does not have: the holder used a second branch or a detached HEAD, or the claim branch was
/// deleted or made again.
fn later_work(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    current_trunk: &GitObjectId,
) -> Result<Option<LaterWork>, ReleaseDiagnostic> {
    let mut candidates = Vec::new();
    if let ClaimHeadSnapshot::Branch { full_ref, .. } = reservation.head_snapshot()
        && let Some(tip) = reservation
            .claim_branch_tip(release_repository_context.repository.repository_root())
            .map_err(|error| ReleaseDiagnostic::GitFailure(error.to_string()))?
    {
        candidates.push((
            LaterWorkSource::Branch(full_ref.clone()),
            tip,
            MergePurpose::PreviousClaim,
        ));
    }
    if let Some(key) = release_repository_context.merge_extent.last_observed_key() {
        let left_tip = key.left_branch.as_ref().map(|left_branch| &left_branch.tip);
        for (commit, purpose) in iter::once((&key.head, MergePurpose::HolderFiles))
            .chain(left_tip.map(|tip| (tip, MergePurpose::PreviousClaim)))
        {
            if candidates.iter().all(|(_, tip, _)| tip != commit) {
                candidates.push((
                    LaterWorkSource::Commit(commit.clone()),
                    commit.clone(),
                    purpose,
                ));
            }
        }
    }
    let repository = release_repository_context.repository;
    let saved = protected_tip.as_ref();
    for (source, tip, purpose) in candidates {
        let paths = reservation
            .paths_after_saved_commit(repository, saved, current_trunk, &tip, purpose)
            .map_err(|error| {
                git_diagnostic(
                    &repository.object_reader(),
                    &[&tip, saved, current_trunk],
                    error,
                )
            })?;
        if !paths.is_empty() {
            return Ok(Some(LaterWork { source, paths }));
        }
    }
    Ok(None)
}
