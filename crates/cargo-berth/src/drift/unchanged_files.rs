//! Files that a drift check added to a reservation and that hold no work any more.

use super::classification::DriftTransactionDecision;
use super::observation::FingerprintObservation;
use super::observation::ObservedDriftChanges;
use crate::git;
use crate::git::FullCheck;
use crate::git::GitError;
use crate::git::HeadAttachment;
use crate::git::RepositorySnapshot;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::JournalOperation;
use crate::ledger::ProtectedPhaseStartHead;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeRemovalSet;
use crate::reservation::Reservation;
use crate::reservation::RetainedReservationSet;
use crate::worktree::WorktreeHead;

struct UnchangedReservationFiles {
    reservation_id: ReservationId,
    /// The start of the work that the files were compared with.
    phase_start:    ProtectedPhaseStartHead,
    files:          Vec<ReservationScope>,
}

/// The files without work that this drift check can remove, found before the ledger lock.
#[derive(Default)]
pub(super) struct UnchangedDriftFiles(Vec<UnchangedReservationFiles>);

impl UnchangedDriftFiles {
    /// Find the drift-added files of `reporting` that are the same as at the start of the work.
    ///
    /// Only the worktree of the holder can prove that. A file stays when Git gives no answer.
    pub(super) fn find(
        repository: &RepositorySnapshot,
        reservations: &RetainedReservationSet,
        reporting: &[ReservationId],
        worktree: WorktreeId,
        observation: &FingerprintObservation,
        snapshot: &crate::edge::RepositorySnapshot,
    ) -> Self {
        Self(
            reporting
                .iter()
                .filter_map(|reservation_id| reservations.reservation(*reservation_id).ok())
                .filter(|reservation| reservation.actor().worktree == worktree)
                .filter_map(|reservation| {
                    let files = files_without_work(
                        repository,
                        reservations,
                        reservation,
                        observation,
                        snapshot,
                    )
                    .unwrap_or_default();
                    (!files.is_empty()).then(|| UnchangedReservationFiles {
                        reservation_id: reservation.id(),
                        phase_start: reservation.phase_start_head().clone(),
                        files,
                    })
                })
                .collect(),
        )
    }

    pub(super) const fn is_empty(&self) -> bool { self.0.is_empty() }

    /// Add one removal record and one result effect for each reservation that loses files.
    ///
    /// `reservations` is the set under the ledger lock. A file stays when an answer or the unit
    /// names it now, or when the start of the work is different.
    pub(super) fn remove_from(
        &self,
        reservations: &RetainedReservationSet,
        decision: &mut DriftTransactionDecision,
    ) {
        for unchanged in &self.0 {
            let Ok(reservation) = reservations.reservation(unchanged.reservation_id) else {
                continue;
            };
            if *reservation.phase_start_head() != unchanged.phase_start {
                continue;
            }
            let removable = reservation.removable_drift_files();
            let removed = unchanged
                .files
                .iter()
                .filter(|file| removable.contains(file))
                .cloned()
                .collect();
            let removed =
                reservations.without_answered_files(reservation.actor().worktree, removed);
            let Ok(removed_scopes) = ReservationScopeRemovalSet::try_from(removed) else {
                continue;
            };
            decision.operations.push(JournalOperation::Narrow {
                reservation_id: unchanged.reservation_id,
                removed_scopes: removed_scopes.clone(),
            });
            decision
                .report
                .record_narrowing(unchanged.reservation_id, removed_scopes);
        }
    }
}

/// Find the drift-added files of `reservation` without a change and without a commit.
///
/// The files of another branch do not show the work of the reservation. So no file is in the
/// result when `HEAD` is detached, or when it is on another branch than the one of the claim.
fn files_without_work(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    observation: &FingerprintObservation,
    snapshot: &crate::edge::RepositorySnapshot,
) -> Result<Vec<ReservationScope>, GitError> {
    let removable = reservation.removable_drift_files();
    if removable.is_empty() {
        return Ok(Vec::new());
    }
    let unchanged =
        observation.files_without_work(reservation.id(), removable.iter().map(|file| &file.path));
    if unchanged.is_empty() {
        return Ok(Vec::new());
    }
    let ClaimHeadSnapshot::Branch {
        full_ref: branch,
        head: claim_head,
    } = reservation.head_snapshot()
    else {
        return Ok(Vec::new());
    };
    if !matches!(repository.head_attachment()?, HeadAttachment::Branch { full_ref } if full_ref == branch)
    {
        return Ok(Vec::new());
    }
    let repository_root = repository.repository_root();
    let candidates = reservations.without_answered_files(
        reservation.actor().worktree,
        removable
            .iter()
            .filter(|file| unchanged.contains(&file.path))
            .cloned()
            .collect(),
    );
    let mut unchanged = candidates
        .iter()
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    if !unchanged.is_empty() {
        unchanged = git::files_that_status_can_show(repository_root, unchanged)?;
    }
    // A rewrite of the branch can move the start of the work past commits of the reservation. The
    // commit of the claim never moves, so a moved start needs a second comparison.
    let phase_start = reservation.phase_start_head().as_ref();
    let claim_head = Some(claim_head.as_ref()).filter(|claim_head| *claim_head != phase_start);
    for start in std::iter::once(phase_start).chain(claim_head) {
        if !unchanged.is_empty() {
            let reason = match &observation.changes {
                ObservedDriftChanges::Cheap(_) => FullCheck::ChangedFiles,
                ObservedDriftChanges::Full(full) => full.full_check,
            };
            let head = snapshot
                .reservation(reservation.id())
                .map_or(&WorktreeHead::Unavailable, |holder| &holder.worktree_head);
            unchanged = git::files_without_commits_since(
                repository_root,
                start,
                branch,
                unchanged,
                reason,
                head,
            )?;
        }
    }
    Ok(candidates
        .into_iter()
        .filter(|file| unchanged.contains(&file.path))
        .collect())
}
