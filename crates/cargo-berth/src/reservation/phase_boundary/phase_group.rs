//! Scope ownership for claims of one unit.

use std::collections::HashMap;
use std::path::Path;

use super::checkpoint;
use super::checkpoint::EndedClaim;
use super::own_line::OwnLine;
use crate::git;
use crate::git::CheckpointPathOwnership;
use crate::git::CheckpointRefusal;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::ReservationScope;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::scope::PathCase;
use crate::session;
use crate::session::HarnessSessionId;

/// Whether the sessions of one claim name a unit.
enum ClaimNaming {
    /// Each `session::unit_part` of the claim is a plain session ID.
    PlainSession,
    /// At least one `session::unit_part` of the claim names a unit.
    NamedUnit,
}

/// The names that show the unit of one claim.
///
/// `selected_unit` is the `session::unit_part` of the session that selects the claim.
/// `claim_event` is the `JournalOperation::Claim` event, which records the session that made the
/// claim.
struct ClaimNames<'event> {
    selected_unit: &'event str,
    claim_event:   Option<&'event JournalEvent>,
}

impl<'event> ClaimNames<'event> {
    fn new(selected: &'event HarnessSessionId, claim_event: Option<&'event JournalEvent>) -> Self {
        Self {
            selected_unit: session::unit_part(selected.as_str()),
            claim_event,
        }
    }

    fn units(&self) -> impl Iterator<Item = &'event str> {
        let claimed_unit = self
            .claim_event
            .and_then(JournalEvent::harness_session)
            .map(|session| session::unit_part(session.as_str()));
        std::iter::once(self.selected_unit).chain(claimed_unit)
    }

    fn share_unit(&self, other: &Self) -> bool {
        self.units()
            .any(|unit| other.units().any(|other_unit| other_unit == unit))
    }

    /// Whether two claims with the same `run` in `Reservation::actor` are of one unit, although no
    /// `session::unit_part` is the same.
    ///
    /// Two `ClaimNaming::PlainSession` claims are of one unit. A `ClaimNaming::PlainSession` claim
    /// and a `ClaimNaming::NamedUnit` claim are of one unit only when `made` proves it. Two
    /// `ClaimNaming::NamedUnit` claims are of different units.
    fn share_plain_session(&self, other: &Self) -> bool {
        match (self.naming(), other.naming()) {
            (ClaimNaming::PlainSession, ClaimNaming::PlainSession) => true,
            (ClaimNaming::PlainSession, ClaimNaming::NamedUnit) => self.made(other),
            (ClaimNaming::NamedUnit, ClaimNaming::PlainSession) => other.made(self),
            (ClaimNaming::NamedUnit, ClaimNaming::NamedUnit) => false,
        }
    }

    fn naming(&self) -> ClaimNaming {
        if self.units().all(session::is_plain_session_id) {
            ClaimNaming::PlainSession
        } else {
            ClaimNaming::NamedUnit
        }
    }

    /// Whether the `JournalEvent::claude_code_session` of the `named` claim is one of the plain
    /// session IDs that `units` gives.
    fn made(&self, named: &Self) -> bool {
        named
            .claim_event
            .and_then(JournalEvent::claude_code_session)
            .is_some_and(|session| self.units().any(|unit| unit == session.as_str()))
    }
}

/// The start and protected tip of the checkpoint range.
#[derive(Clone, Copy)]
pub(super) struct PhaseCheckpointRange<'commit> {
    pub(super) start:        &'commit GitObjectId,
    pub(super) tip:          &'commit GitObjectId,
    /// The claims with the same start. The range can hold a commit that they also protect.
    pub(super) shared_start: &'commit [&'commit Reservation],
}

/// Which paths the checkpoint must prove.
#[derive(Clone, Copy)]
pub(super) enum CheckpointScopeProof<'target> {
    ExcludeEarlierWork,
    RequireOwnership,
    /// Require ownership, but accept an unreserved path that a commit of `OwnLine` changed.
    /// `OwnLine` holds the first-parent commits of the `PhaseCheckpointRange`. The only other open
    /// claims of the worktree are `SiblingActivity::Dormant`. A dormant claim can hold such a path,
    /// and the release names it.
    AcceptOwnLine {
        target: &'target GitObjectId,
        /// The claims outside the group that ended after the claim of the reservation.
        ended:  &'target [EndedClaim<'target>],
    },
}

/// Claims of one unit in one worktree.
///
/// Claims are of one unit when they share a `session::unit_part`. A plain session ID names no unit.
/// Two claims that have only plain session IDs are of one unit when they share the `run` of
/// `Reservation::actor`. A claim that has only plain session IDs is also of one unit with a named
/// claim of its `run` when the same Claude Code session made the named claim. The
/// `JournalEvent::claude_code_session` of the named claim identifies that session.
pub(super) struct PhaseGroup<'claim> {
    pub(super) reservation: &'claim Reservation,
    members:                Vec<&'claim Reservation>,
    resumed:                Vec<&'claim Reservation>,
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
        let claim_events: HashMap<_, _> = worktree_events
            .clone()
            .filter_map(|event| match &event.operation {
                JournalOperation::Claim { reservation_id, .. } => Some((*reservation_id, event)),
                _ => None,
            })
            .collect();
        let mut selections = worktree_events.filter_map(reservation_session);
        let Some(session) = selections
            .clone()
            .find_map(|(id, session)| (id == reservation.id()).then_some(session))
        else {
            return group;
        };
        let names = ClaimNames::new(session, claim_events.get(&reservation.id()).copied());
        while !checkout_claims.is_empty()
            && let Some((reservation_id, claim_session)) = selections.next()
        {
            let claim_names =
                ClaimNames::new(claim_session, claim_events.get(&reservation_id).copied());
            if let Some(claim) = checkout_claims.remove(&reservation_id)
                && (names.share_unit(&claim_names)
                    || claim.actor().run == reservation.actor().run
                        && names.share_plain_session(&claim_names))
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

    /// Prove the commits of `range`, and return the accepted paths that no claim of the group
    /// holds.
    pub(super) fn prove_range(
        &self,
        repository_root: &Path,
        range: PhaseCheckpointRange<'_>,
        proof: CheckpointScopeProof<'_>,
        landed: &[&GitObjectId],
        path_case: PathCase,
        protecting_claim: impl Fn(&ReservationScope) -> Option<ReservationId>,
    ) -> Result<Vec<ReservationScopePath>, CheckpointRefusal> {
        if range.start == range.tip {
            return Ok(Vec::new());
        }
        git::require_checkpoint_ancestry(repository_root, range.start, range.tip)?;
        let own_line = match proof {
            CheckpointScopeProof::ExcludeEarlierWork | CheckpointScopeProof::RequireOwnership => {
                None
            },
            CheckpointScopeProof::AcceptOwnLine { target, ended } => {
                Some(OwnLine::new(repository_root, range, target, ended))
            },
        };
        let assess = |commit: &GitObjectId, path: &[u8]| {
            let scope = checkpoint::file_scope(path)?;
            if !matches!(proof, CheckpointScopeProof::ExcludeEarlierWork)
                && !self.owns_scope(&scope, path_case)
                && !range
                    .shared_start
                    .iter()
                    .any(|shared| checkpoint::owns_scope(shared, &scope, path_case))
            {
                let protecting_claim = protecting_claim(&scope);
                if protecting_claim.is_none()
                    && let Some(own_line) = &own_line
                    && own_line.changed(commit, path)?
                {
                    return Ok(CheckpointPathOwnership::Unreserved(scope.path));
                }
                return Ok(CheckpointPathOwnership::OutsideGroup {
                    protecting_claim,
                    path: scope.path,
                });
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
        // A trunk merge can import paths that an earlier claim protects.
        git::unlanded_commit_paths_fit(repository_root, range.start, range.tip, landed, assess)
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
    use serde_json::Value;
    use serde_json::json;

    use super::PhaseGroup;
    use crate::ledger::JournalEvent;
    use crate::reservation::RetainedReservationSet;

    const FIRST_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b";
    const SECOND_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c";
    const RUN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f";
    const OTHER_RUN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a20";
    const WORKTREE: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e";
    const OTHER_WORKTREE: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a21";
    const PLAIN: &str = "9ee6e5e4-3643-40d6-a006-ad72b92068ab";
    const OTHER_PLAIN: &str = "f08da3d7-5a71-4344-823a-2a748df480be.phase-1";
    const NAMED: &str = "editor.2026-12-14.12:13:07";
    const OTHER_NAMED: &str = "builder.2026-12-14.12:13:08";

    #[test]
    fn groups_claims_by_unit_part_in_one_worktree() -> Result<(), Box<dyn Error>> {
        let first = "editor.tools.2026-12-14.12:13:07";
        for (second, members) in [
            ("editor.tools.2026-12-14.12:13:08", 1),
            ("harness-id.phase-one", 0),
            ("builder.tools.2026-12-14.12:13:08", 0),
            (PLAIN, 0),
        ] {
            assert_pair_groups(first, (second, RUN, WORKTREE), members)?;
        }
        Ok(())
    }

    #[test]
    fn groups_plain_session_ids_by_run_in_one_worktree() -> Result<(), Box<dyn Error>> {
        for (second, members) in [
            ((OTHER_PLAIN, RUN, WORKTREE), 1),
            ((OTHER_PLAIN, OTHER_RUN, WORKTREE), 0),
            ((OTHER_PLAIN, RUN, OTHER_WORKTREE), 0),
            (("harness-id.phase-one", RUN, WORKTREE), 0),
        ] {
            assert_pair_groups(PLAIN, second, members)?;
        }
        Ok(())
    }

    #[test]
    fn groups_a_plain_session_id_with_a_named_claim_of_the_same_session()
    -> Result<(), Box<dyn Error>> {
        let named = (NAMED, RUN, WORKTREE);
        for (claimant, second, members) in [
            (PLAIN, (PLAIN, RUN, WORKTREE), 1),
            (OTHER_PLAIN, (PLAIN, RUN, WORKTREE), 0),
            (PLAIN, (PLAIN, OTHER_RUN, WORKTREE), 0),
            (PLAIN, (PLAIN, RUN, OTHER_WORKTREE), 0),
            (PLAIN, (OTHER_NAMED, RUN, WORKTREE), 0),
        ] {
            let events = [
                claim_event_of_session(claimant, FIRST_ID, named, 1)?,
                claim_event_of_session(claimant, SECOND_ID, second, 2)?,
            ];
            assert_group_sizes(&events, members)?;
        }
        Ok(())
    }

    #[test]
    fn a_plain_selector_does_not_join_claims_of_two_named_units() -> Result<(), Box<dyn Error>> {
        let claims = [
            claim_event(FIRST_ID, (NAMED, RUN, WORKTREE), 1)?,
            claim_event(SECOND_ID, (OTHER_NAMED, RUN, WORKTREE), 2)?,
        ];
        let selections = [(FIRST_ID, PLAIN, 3), (SECOND_ID, OTHER_PLAIN, 4)]
            .into_iter()
            .map(|(id, session, generation)| selection_event(id, session, generation))
            .collect::<Result<Vec<_>, _>>()?;
        let events: Vec<_> = claims.into_iter().chain(selections).collect();
        assert_group_sizes(&events, 0)
    }

    fn assert_pair_groups(
        first: &str,
        second: (&str, &str, &str),
        members: usize,
    ) -> Result<(), Box<dyn Error>> {
        let events = [
            claim_event(FIRST_ID, (first, RUN, WORKTREE), 1)?,
            claim_event(SECOND_ID, second, 2)?,
        ];
        assert_group_sizes(&events, members)
    }

    fn assert_group_sizes(events: &[JournalEvent], members: usize) -> Result<(), Box<dyn Error>> {
        let reservations = RetainedReservationSet::replay(events)?;
        assert_eq!(reservations.iter().count(), 2);
        for reservation in reservations.iter() {
            let group = PhaseGroup::from_claims(&reservations, reservation, events);
            assert_eq!(group.members.len(), members, "{events:?}");
        }
        Ok(())
    }

    fn selection_event(
        id: &str,
        session: &str,
        generation: u64,
    ) -> Result<JournalEvent, JsonError> {
        serde_json::from_value(json!({
            "schema_version": 2,
            "event_id": format!("01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0b{generation:02}"),
            "actor": {
                "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d",
                "worktree": WORKTREE,
                "run": RUN
            },
            "at": "2026-12-14T12:14:08.000Z",
            "projection_generation": generation,
            "op": "select_session_reservation",
            "reservation_id": id,
            "session_id": session
        }))
    }

    fn claim_event(
        id: &str,
        names: (&str, &str, &str),
        generation: u64,
    ) -> Result<JournalEvent, JsonError> {
        serde_json::from_value(claim_record(id, names, generation))
    }

    /// A claim that the Claude Code session `claimant` made.
    fn claim_event_of_session(
        claimant: &str,
        id: &str,
        names: (&str, &str, &str),
        generation: u64,
    ) -> Result<JournalEvent, JsonError> {
        let mut record = claim_record(id, names, generation);
        let unset = json!({"status": "unset"});
        record["identity_inputs"] = json!({
            "status": "recorded",
            "invocation_directory": {"status": "utf8", "path": "/repo"},
            "cargo_berth_session_id": {"status": "utf8", "value": names.0},
            "claude_code_session_id": {"status": "utf8", "value": claimant},
            "cargo_berth_run": unset,
            "git_dir": unset,
            "git_common_dir": unset
        });
        serde_json::from_value(record)
    }

    fn claim_record(id: &str, (name, run, worktree): (&str, &str, &str), generation: u64) -> Value {
        let head = "1111111111111111111111111111111111111111";
        json!({
            "schema_version": 2,
            "event_id": id,
            "actor": {
                "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d",
                "worktree": worktree,
                "run": run
            },
            "at": "2026-12-14T12:13:08.000Z",
            "projection_generation": generation,
            "resolved_session": {"status": "available", "session_id": name},
            "op": "claim",
            "reservation_id": id,
            "scopes": [{"path": format!("{generation}.rs"), "kind": "file"}],
            "source": {"kind": "explicit"},
            "purpose": {"kind": "not_provided_by_caller"},
            "trunk_at_claim": head,
            "head_snapshot": {"kind": "branch", "full_ref": "refs/heads/unit", "head": head},
            "phase_start_head": head,
            "worktree_root": "/repo",
            "worktree_administrative_locator": ".",
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": "presented"
        })
    }
}
