//! The later changes that stay without protection when a second release keeps its protected tip.

use std::path::Path;

use super::checkpoint;
use super::phase_group::PhaseCheckpointRange;
use crate::git;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ledger::ReservationScope;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::scope::PathCase;

/// The files whose later changes a kept checkpoint does not protect.
#[derive(Default)]
pub(crate) struct UnprotectedLaterFiles {
    /// An active reservation of this worktree holds these files. Its release protects them.
    pub(crate) active_siblings: Vec<HeldLaterFiles>,
    /// An open reservation of another worktree holds these files.
    pub(crate) other_worktrees: Vec<HeldLaterFiles>,
    /// No other open reservation protects each change of these files.
    pub(crate) unheld:          Vec<ReservationScopePath>,
}

/// The unprotected files that one reservation holds.
pub(crate) struct HeldLaterFiles {
    pub(crate) reservation_id: ReservationId,
    pub(crate) files:          Vec<ReservationScopePath>,
}

impl UnprotectedLaterFiles {
    /// Select the changed `files` of `range` that nothing protects.
    ///
    /// A file that is equal at `target` landed. A file that is equal at the protected tip of a
    /// sibling has the protection of that sibling.
    pub(super) fn read<'claim>(
        repository_root: &Path,
        siblings: &[&Reservation],
        other_worktrees: impl Iterator<Item = &'claim Reservation>,
        range: PhaseCheckpointRange<'_>,
        target: &GitObjectId,
        files: Vec<ReservationScope>,
        path_case: PathCase,
    ) -> Self {
        let mut unprotected = Self::default();
        let mut files = git::differing_files(repository_root, target, range.tip, files);
        for sibling in siblings {
            let held = take_held_files(&mut files, sibling, path_case);
            if held.is_empty() {
                continue;
            }
            if !claimed_before_its_files_changed(repository_root, sibling, range, path_case) {
                files.extend(held);
                continue;
            }
            match sibling.lifecycle() {
                ReservationLifecycle::Active => {
                    unprotected
                        .active_siblings
                        .push(HeldLaterFiles::new(sibling, held));
                },
                ReservationLifecycle::Outstanding { protected_tip } => {
                    files.extend(git::differing_files(
                        repository_root,
                        protected_tip.as_ref(),
                        range.tip,
                        held,
                    ));
                },
                ReservationLifecycle::Released { .. } => files.extend(held),
            }
        }
        for other in other_worktrees {
            let held = take_held_files(&mut files, other, path_case);
            if !held.is_empty() {
                unprotected
                    .other_worktrees
                    .push(HeldLaterFiles::new(other, held));
            }
        }
        unprotected.unheld = paths(files);
        unprotected
    }
}

impl HeldLaterFiles {
    fn new(holder: &Reservation, files: Vec<ReservationScope>) -> Self {
        Self {
            reservation_id: holder.id(),
            files:          paths(files),
        }
    }
}

fn paths(files: Vec<ReservationScope>) -> Vec<ReservationScopePath> {
    files.into_iter().map(|file| file.path).collect()
}

/// Remove the files that `holder` holds from `files`, and return them.
fn take_held_files(
    files: &mut Vec<ReservationScope>,
    holder: &Reservation,
    path_case: PathCase,
) -> Vec<ReservationScope> {
    files
        .extract_if(.., |file| {
            checkpoint::overlaps_scope(holder, file, path_case)
        })
        .collect()
}

/// Whether no commit of `range` before the claim of `sibling` changes one of its files.
///
/// The protection of `sibling` starts at `Reservation::phase_start_head`, so it does not contain an
/// earlier change. A Git error is no proof.
fn claimed_before_its_files_changed(
    repository_root: &Path,
    sibling: &Reservation,
    range: PhaseCheckpointRange<'_>,
    path_case: PathCase,
) -> bool {
    let claim_start = sibling.phase_start_head().as_ref();
    matches!(
        git::checkpoint_ancestry(repository_root, claim_start, range.start),
        Ok(true)
    ) || matches!(
        checkpoint::range_touches_only(repository_root, range.start, claim_start, |file| {
            !checkpoint::overlaps_scope(sibling, file, path_case)
        }),
        Ok(true)
    )
}
