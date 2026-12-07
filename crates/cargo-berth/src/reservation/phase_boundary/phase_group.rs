//! Scope ownership for claims with the same base session.

use std::collections::HashMap;
use std::path::Path;

use super::checkpoint;
use crate::git;
use crate::git::CheckpointPathOwnership;
use crate::git::CheckpointRefusal;
use crate::git::Reachability;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::ReservationScope;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::scope::PathCase;
use crate::session;
use crate::session::HarnessSessionId;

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
        let selections = coordination_events
            .iter()
            .rev()
            .filter(|event| event.actor.worktree == reservation.actor().worktree)
            .filter_map(reservation_session);
        let Some(session) = selections
            .clone()
            .find_map(|(id, session)| (id == reservation.id()).then_some(session))
        else {
            return group;
        };
        let base = session::phase_session_base(session.as_str());
        for (reservation_id, claim_session) in selections {
            if let Some(claim) = checkout_claims.remove(&reservation_id)
                && session::phase_session_base(claim_session.as_str()) == base
            {
                group.members.push(claim);
                // Activity can resume an earlier active claim in the same session.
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
        protecting_claim: impl Fn(&ReservationScope) -> Option<ReservationId>,
    ) -> Result<(), CheckpointRefusal> {
        if range.start == range.tip {
            return Ok(());
        }
        match git::reachability(repository_root, range.start, range.tip) {
            Ok(Reachability::Ancestor) => {},
            Ok(Reachability::NotAncestor | Reachability::ObjectUnknown) | Err(_) => {
                return Err(CheckpointRefusal::UnavailableEvidence);
            },
        }
        let assess = |path: &[u8]| {
            let scope =
                checkpoint::file_scope(path).ok_or(CheckpointRefusal::UnavailableEvidence)?;
            if matches!(proof, CheckpointScopeProof::RequireOwnership { .. })
                && !self.owns_scope(&scope, path_case)
            {
                return Ok(CheckpointPathOwnership::OutsideGroup(scope.path));
            }
            let reservation_id = protecting_claim(&scope).or_else(|| {
                self.resumed
                    .iter()
                    .find(|claim| checkpoint::overlaps_scope(claim, &scope, path_case))
                    .map(|claim| claim.id())
            });
            Ok(match reservation_id {
                Some(reservation_id) => CheckpointPathOwnership::ProtectedByOtherWork {
                    path: scope.path,
                    reservation_id,
                },
                None => CheckpointPathOwnership::Owned,
            })
        };
        match proof {
            CheckpointScopeProof::ExcludeEarlierWork => {
                CheckpointPathOwnership::prove_commit_diffs(
                    repository_root,
                    range.start,
                    range.tip,
                    std::convert::identity,
                    assess,
                )
            },
            CheckpointScopeProof::RequireOwnership { landed } => git::unlanded_commit_paths_fit(
                repository_root,
                range.start,
                range.tip,
                landed,
                assess,
            ),
        }
    }
}

fn reservation_session(event: &JournalEvent) -> Option<(ReservationId, &HarnessSessionId)> {
    match &event.operation {
        JournalOperation::Claim { reservation_id, .. } => {
            Some((*reservation_id, event.harness_session()?))
        },
        JournalOperation::SelectSessionReservation {
            reservation_id,
            session_id,
        } => Some((*reservation_id, session_id)),
        _ => None,
    }
}
