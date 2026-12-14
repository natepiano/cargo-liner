//! Scope ownership for claims with the same unit part.

use std::collections::HashMap;
use std::path::Path;

use super::checkpoint;
use crate::git;
use crate::git::CheckpointPathOwnership;
use crate::git::CheckpointRefusal;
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

/// Claims in one worktree with the same unit part.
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
        let worktree_events = coordination_events
            .iter()
            .rev()
            .filter(|event| event.actor.worktree == reservation.actor().worktree);
        let claimed_units: HashMap<_, _> = worktree_events
            .clone()
            .filter(|event| matches!(event.operation, JournalOperation::Claim { .. }))
            .filter_map(reservation_session)
            .map(|(id, session)| (id, session::unit_part(session.as_str())))
            .collect();
        let selections = worktree_events.filter_map(reservation_session);
        let Some(session) = selections
            .clone()
            .find_map(|(id, session)| (id == reservation.id()).then_some(session))
        else {
            return group;
        };
        let units = [
            Some(session::unit_part(session.as_str())),
            claimed_units.get(&reservation.id()).copied(),
        ];
        for (reservation_id, claim_session) in selections {
            let selected_unit = session::unit_part(claim_session.as_str());
            let claimed_unit = claimed_units.get(&reservation_id).copied();
            if let Some(claim) = checkout_claims.remove(&reservation_id)
                && (units.contains(&Some(selected_unit))
                    || claimed_unit.is_some_and(|unit| units.contains(&Some(unit))))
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
        git::require_checkpoint_ancestry(repository_root, range.start, range.tip)?;
        let assess = |path: &[u8]| {
            let scope = checkpoint::file_scope(path)?;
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

#[cfg(test)]
mod tests {
    use std::error::Error;

    use serde_json::Error as JsonError;
    use serde_json::json;

    use super::PhaseGroup;
    use crate::ledger::JournalEvent;
    use crate::reservation::RetainedReservationSet;

    #[test]
    fn groups_claims_by_unit_part_in_one_worktree() -> Result<(), Box<dyn Error>> {
        let first = "editor.tools.2026-12-14.12:13:07";
        for (second, grouped) in [
            ("editor.tools.2026-12-14.12:13:08", true),
            ("harness-id.phase-one", false),
            ("builder.tools.2026-12-14.12:13:08", false),
        ] {
            let events = [
                claim_event("01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b", first, "a.rs", 1)?,
                claim_event("01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c", second, "b.rs", 2)?,
            ];
            let reservations = RetainedReservationSet::replay(&events)?;
            for reservation in reservations.iter() {
                let group = PhaseGroup::from_claims(&reservations, reservation, &events);
                assert_eq!(
                    group.members.len(),
                    usize::from(grouped),
                    "{first}, {second}"
                );
            }
        }
        Ok(())
    }

    fn claim_event(
        id: &str,
        name: &str,
        path: &str,
        generation: u64,
    ) -> Result<JournalEvent, JsonError> {
        let head = "1111111111111111111111111111111111111111";
        serde_json::from_value(json!({
            "schema_version": 2,
            "event_id": id,
            "actor": {
                "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d",
                "worktree": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e",
                "run": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f"
            },
            "at": "2026-12-14T12:13:08.000Z",
            "projection_generation": generation,
            "resolved_session": {"status": "available", "session_id": name},
            "op": "claim",
            "reservation_id": id,
            "scopes": [{"path": path, "kind": "file"}],
            "source": {"kind": "explicit"},
            "purpose": {"kind": "not_provided_by_caller"},
            "trunk_at_claim": head,
            "head_snapshot": {"kind": "branch", "full_ref": "refs/heads/unit", "head": head},
            "phase_start_head": head,
            "worktree_root": "/repo",
            "worktree_administrative_locator": ".",
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": "presented"
        }))
    }
}
