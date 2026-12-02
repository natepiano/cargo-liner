//! Scope ownership for claims with the same base session.

use std::collections::HashMap;
use std::path::Path;

use super::checkpoint;
use super::checkpoint::AmbiguousCheckpoint;
use crate::git;
use crate::ids::GitObjectId;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::ReservationScope;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::scope::PathCase;
use crate::session;

/// Claims in one worktree with the same base session.
pub(super) struct PhaseGroup<'claim> {
    pub(super) reservation: &'claim Reservation,
    members:                Vec<&'claim Reservation>,
    resumed:                Vec<&'claim Reservation>,
}

/// The start and protected tip of the checkpoint range.
#[derive(Clone, Copy)]
pub(super) struct PhaseCheckpointRange<'commit> {
    pub(super) start: &'commit GitObjectId,
    pub(super) tip:   &'commit GitObjectId,
}

/// Which paths the checkpoint must prove.
#[derive(Clone, Copy)]
pub(super) enum CheckpointScopeProof<'history> {
    ExcludeEarlierWork,
    RequireOwnership {
        landed: &'history [&'history GitObjectId],
    },
}

impl<'claim> PhaseGroup<'claim> {
    pub(super) fn from_claims(
        reservations: &'claim RetainedReservationSet,
        reservation: &'claim Reservation,
        coordination_events: &[JournalEvent],
    ) -> Self {
        let mut group = Self {
            reservation,
            members: Vec::new(),
            resumed: Vec::new(),
        };
        let mut checkout_claims: HashMap<_, _> =
            checkpoint::other_checkout_claims(reservations, reservation)
                .map(|claim| (claim.id(), claim))
                .collect();
        if checkout_claims.is_empty() {
            return group;
        }
        let Some(session) =
            coordination_events
                .iter()
                .rev()
                .find_map(|event| match &event.operation {
                    JournalOperation::Claim { reservation_id, .. }
                        if *reservation_id == reservation.id() =>
                    {
                        event.harness_session()
                    },
                    _ => None,
                })
        else {
            return group;
        };
        let base = session::phase_session_base(session.as_str());
        for event in coordination_events.iter().rev() {
            let JournalOperation::Claim { reservation_id, .. } = &event.operation else {
                continue;
            };
            if let Some(claim) = checkout_claims.remove(reservation_id)
                && let Some(claim_session) = event.harness_session()
                && session::phase_session_base(claim_session.as_str()) == base
            {
                group.members.push(claim);
                // Activity can resume an earlier active claim that this session opened.
                if claim_session == session
                    && claim.claimed_at() < reservation.claimed_at()
                    && claim.last_activity_at > *reservation.claimed_at()
                    && matches!(claim.lifecycle(), ReservationLifecycle::Active)
                {
                    group.resumed.push(claim);
                }
            }
            if checkout_claims.is_empty() {
                break;
            }
        }
        group
    }

    pub(super) const fn is_empty(&self) -> bool { self.members.is_empty() }

    pub(super) fn contains(&self, reservation: &Reservation) -> bool {
        self.members
            .iter()
            .any(|claim| claim.id() == reservation.id())
    }

    pub(super) fn owns_scope(&self, scope: &ReservationScope, path_case: PathCase) -> bool {
        std::iter::once(self.reservation)
            .chain(self.members.iter().copied())
            .any(|claim| checkpoint::owns_scope(claim, scope, path_case))
    }

    pub(super) fn overlaps_scope(&self, scope: &ReservationScope, path_case: PathCase) -> bool {
        std::iter::once(self.reservation)
            .chain(self.members.iter().copied())
            .any(|claim| checkpoint::overlaps_scope(claim, scope, path_case))
    }

    pub(super) fn prove_range(
        &self,
        repository_root: &Path,
        range: PhaseCheckpointRange<'_>,
        proof: CheckpointScopeProof<'_>,
        path_case: PathCase,
        excludes_earlier_work: impl Fn(&ReservationScope) -> bool,
    ) -> Result<(), AmbiguousCheckpoint> {
        if range.start == range.tip {
            return Ok(());
        }
        if !checkpoint::is_ancestor(repository_root, range.start, range.tip) {
            return Err(AmbiguousCheckpoint);
        }
        let fits = match proof {
            CheckpointScopeProof::ExcludeEarlierWork => checkpoint::range_touches_only(
                repository_root,
                range.start,
                range.tip,
                excludes_earlier_work,
            ),
            CheckpointScopeProof::RequireOwnership { landed } => git::unlanded_commit_paths_fit(
                repository_root,
                range.start,
                range.tip,
                landed,
                |path| {
                    checkpoint::file_scope(path).is_some_and(|scope| {
                        self.owns_scope(&scope, path_case)
                            && excludes_earlier_work(&scope)
                            && self
                                .resumed
                                .iter()
                                .all(|claim| !checkpoint::overlaps_scope(claim, &scope, path_case))
                    })
                },
            ),
        };
        fits.then_some(()).ok_or(AmbiguousCheckpoint)
    }
}
