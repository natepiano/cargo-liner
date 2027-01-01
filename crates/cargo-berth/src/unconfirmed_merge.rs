//! The advice of a refusal or an open release when only the remote can confirm a merge.

use crate::edge::EdgeJudgingTarget;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::IntegrationProofRef;
use crate::git::OperationObjectReader;
use crate::git::Reachability;
use crate::git::RemoteBranchCopy;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::IntegrationTarget;
use crate::ledger::ReservationScopeSet;
use crate::ledger::WorktreeContext;
use crate::reservation::Reservation;
use crate::reservation::ReservationEvidenceState;
use crate::scope::PathCase;
use crate::worktree::WorktreeHead;

/// The work of a reservation that a push of the target branch can free.
enum MergeableWork {
    /// The commit that the target must contain: the checkpoint, the head of the holder, or the tip
    /// of the claim branch that the holder left.
    Commit(GitObjectId),
    /// That commit is the phase start, so the reservation has no commit of its own.
    NoCommit,
    /// No read gave the commit of the work.
    Unknown,
}

impl MergeableWork {
    fn of(
        objects: &OperationObjectReader,
        snapshot: &RepositorySnapshot,
        reservation: &Reservation,
    ) -> Self {
        let head = match snapshot
            .reservation(reservation.id())
            .map(|facts| &facts.worktree_head)
        {
            Ok(WorktreeHead::Resolved(head)) => Some(head),
            _ => None,
        };
        match reservation.evidence_state() {
            Ok(ReservationEvidenceState::Outstanding { protected_tip, .. }) => {
                let checkpoint: &GitObjectId = protected_tip.as_ref();
                // The holder can commit on top of its checkpoint. The new commit is then also work.
                let work = head
                    .filter(|head| contains_commit(objects, head, checkpoint))
                    .unwrap_or(checkpoint);
                if work == reservation.phase_start_head().as_ref() {
                    return Self::NoCommit;
                }
                return Self::Commit(work.clone());
            },
            Ok(_) => {},
            Err(_) => return Self::Unknown,
        }
        let Some(head) = head else {
            return Self::Unknown;
        };
        match reservation.left_branch_tip(reservation.merge_extent(), objects.root()) {
            Ok(Some(tip)) => Self::Commit(tip),
            Ok(None) if head == reservation.phase_start_head().as_ref() => Self::NoCommit,
            Ok(None) => Self::Commit(head.clone()),
            Err(_) => Self::Unknown,
        }
    }
}

/// Whether the holder changed one of these files after its last commit.
pub(crate) fn has_uncommitted_change(
    objects: &OperationObjectReader,
    reservation: &Reservation,
    scopes: &ReservationScopeSet,
) -> bool {
    let Some(key) = reservation.merge_extent().last_observed_key() else {
        return false;
    };
    let mut changed = key.working_tree.uncommitted_paths().peekable();
    if changed.peek().is_none() {
        return false;
    }
    // A scope can have the letter case of the request. These reads start no Git process. After a
    // failed read, the wider comparison prevents false advice.
    let path_case = WorktreeContext::discover(objects.root())
        .ok()
        .and_then(|context| PathCase::read(context.common_git_directory()).ok())
        .unwrap_or(PathCase::Insensitive);
    changed.any(|path| {
        scopes
            .as_slice()
            .iter()
            .any(|scope| scope.contains_file_path(path.as_str().as_bytes(), path_case))
    })
}

/// Whether the history of `tip` has this commit. A failed read is not a proof.
fn contains_commit(
    objects: &OperationObjectReader,
    tip: &GitObjectId,
    commit: &GitObjectId,
) -> bool {
    matches!(
        git::reachability(objects.root(), commit, tip),
        Ok(Reachability::Ancestor)
    )
}

/// State why a reservation still blocks when only its remote can prove the merge.
///
/// The local copy of the remote branch judges each reservation. This text separates a merge that
/// the copy does not have from work that has no merge. It makes no network read.
///
/// `blocked` has the requested files that this reservation blocks. There is no text when one of
/// them has an uncommitted change, or when the holder has no commit after its claim. The refusal
/// already names the reservation that blocks.
pub(crate) fn unconfirmed_merge(
    objects: &OperationObjectReader,
    snapshot: &RepositorySnapshot,
    reservation: &Reservation,
    blocked: &ReservationScopeSet,
) -> Option<String> {
    let id = reservation.id();
    let target = snapshot.recorded_target(id);
    let branch = target.short_name();
    let proof = IntegrationProofRef::resolve(objects, branch).ok()?;
    if !proof.is_remote() || has_uncommitted_change(objects, reservation, blocked) {
        return None;
    }
    let work = MergeableWork::of(objects, snapshot, reservation);
    if matches!(work, MergeableWork::NoCommit) {
        return None;
    }
    let Ok(copied) = proof.commit(objects) else {
        return missing_copy(objects, id, branch);
    };
    let MergeableWork::Commit(work) = work else {
        return None;
    };
    if !only_local_branch_contains(objects, branch, &copied, &work) {
        return None;
    }
    local_only_merge(objects, id, branch)
}

/// Name the fetch when this repository has no copy of the remote branch that judges a merge into
/// `branch`.
pub(crate) fn missing_copy(
    objects: &OperationObjectReader,
    id: ReservationId,
    branch: &str,
) -> Option<String> {
    let proof = IntegrationProofRef::resolve(objects, branch).ok()?;
    if proof.commit(objects).is_ok() {
        return None;
    }
    let RemoteBranchCopy {
        name: copy,
        fetch_command,
        ..
    } = RemoteBranchCopy::of(objects, branch).ok()??;
    Some(format!(
        "Reservation {id}: a merge into {branch} is not confirmed, because this repository has no copy of {copy}. Run `{fetch_command}`, then try again."
    ))
}

/// Name the push for work that only the local `branch` contains.
///
/// The caller proves that state. A branch with no remote has no text, because the local branch
/// judges it.
pub(crate) fn local_only_merge(
    objects: &OperationObjectReader,
    id: ReservationId,
    branch: &str,
) -> Option<String> {
    let RemoteBranchCopy {
        name: copy,
        remote,
        fetch_command,
    } = RemoteBranchCopy::of(objects, branch).ok()??;
    Some(format!(
        "Reservation {id}: the local branch {branch} contains this work, but {copy} is not confirmed to contain it. Push {branch}. If {remote} already has the merge, run `{fetch_command}`. Then try again."
    ))
}

/// Whether only a read of the remote can prove that the saved work of a reservation landed.
///
/// An uncommitted change of a file of the reservation keeps it open in each case, so no read is
/// necessary then. A holder whose `HEAD` is not the saved commit may move its checkpoint. That must
/// not need a network, so no read occurs then.
pub(crate) fn remote_can_confirm_saved_work(
    objects: &OperationObjectReader,
    snapshot: &RepositorySnapshot,
    reservation: &Reservation,
    observe: impl FnOnce(IntegrationTarget, GitObjectId),
) -> bool {
    let Ok(ReservationEvidenceState::Outstanding { protected_tip, .. }) =
        reservation.evidence_state()
    else {
        return false;
    };
    let saved: &GitObjectId = protected_tip.as_ref();
    if snapshot.reservation(reservation.id()).is_ok_and(
        |facts| matches!(&facts.worktree_head, WorktreeHead::Resolved(head) if head != saved),
    ) {
        return false;
    }
    let EdgeJudgingTarget::Branch(target) = snapshot.judging_target(reservation.id()) else {
        return false;
    };
    let branch = target.short_name();
    let Ok(proof) = IntegrationProofRef::resolve(objects, branch) else {
        return false;
    };
    if !proof.is_remote() {
        return false;
    }
    let Ok(copied) = proof.commit(objects) else {
        return false;
    };
    let only_local = only_local_branch_contains(objects, branch, &copied, saved);
    observe(target, copied);
    only_local && !has_uncommitted_change(objects, reservation, &reservation.landing_scopes())
}

/// Whether the local `branch` contains `work`, and the commit that judges a merge does not.
fn only_local_branch_contains(
    objects: &OperationObjectReader,
    branch: &str,
    copied: &GitObjectId,
    work: &GitObjectId,
) -> bool {
    git::branch_object_id(objects, branch).is_ok_and(|local| {
        contains_commit(objects, &local, work) && !contains_commit(objects, copied, work)
    })
}
