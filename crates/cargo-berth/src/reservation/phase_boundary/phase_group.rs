//! Scope ownership for claims of one unit.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::Path;

use super::checkpoint;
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

/// Claims of one unit in one worktree.
///
/// Claims are of one unit when they share a unit part. A plain session ID names no unit. Two claims
/// that have only plain session IDs are of one unit when they share a run. A claim that has only
/// plain session IDs is also of one unit with a named claim of its run that the same Claude Code
/// session made.
pub(super) struct PhaseGroup<'claim> {
    pub(super) reservation: &'claim Reservation,
    members:                Vec<&'claim Reservation>,
    resumed:                Vec<&'claim Reservation>,
}

/// The sessions that select and made one claim.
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

    /// Whether plain session IDs join two claims of one run.
    fn share_plain_session(&self, other: &Self) -> bool {
        match (self.are_plain(), other.are_plain()) {
            (true, true) => true,
            (true, false) => self.made(other),
            (false, true) => other.made(self),
            (false, false) => false,
        }
    }

    fn are_plain(&self) -> bool { self.units().all(session::is_plain_session_id) }

    /// Whether the Claude Code session with one of these plain IDs made the `named` claim.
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
    /// Require ownership, but accept an unreserved path that a commit on the unit's own line
    /// changed. The only other open claims of the worktree are dormant. A dormant claim can hold
    /// such a path, and the release names it.
    AcceptOwnLine {
        target: &'target GitObjectId,
        /// The claims outside the group that ended after the claim of the reservation.
        ended:  &'target [&'target Reservation],
    },
}

/// The first-parent commits of a checkpoint range, read when a path is outside the group.
///
/// A fast-forward or a reset to another branch puts the commits of that branch on this line. The
/// graph does not show who made a commit, so these commits count as commits of the unit.
struct OwnLine<'range> {
    repository_root: &'range Path,
    range:           PhaseCheckpointRange<'range>,
    target:          &'range GitObjectId,
    ended:           &'range [&'range Reservation],
    paths:           OnceCell<HashMap<GitObjectId, Vec<Vec<u8>>>>,
}

impl<'range> OwnLine<'range> {
    const fn new(
        repository_root: &'range Path,
        range: PhaseCheckpointRange<'range>,
        target: &'range GitObjectId,
        ended: &'range [&'range Reservation],
    ) -> Self {
        Self {
            repository_root,
            range,
            target,
            ended,
            paths: OnceCell::new(),
        }
    }

    /// Whether `commit` is on the line and changed `path` against its first parent.
    fn changed(&self, commit: &GitObjectId, path: &[u8]) -> Result<bool, CheckpointRefusal> {
        let paths = if let Some(paths) = self.paths.get() {
            paths
        } else {
            let paths = self.read()?;
            self.paths.get_or_init(|| paths)
        };
        Ok(paths
            .get(commit)
            .is_some_and(|changed| changed.iter().any(|candidate| candidate == path)))
    }

    /// Read the line. Return no commit when an ended claim has work that is not on the target, or
    /// when the line does not continue from the claim start.
    fn read(&self) -> Result<HashMap<GitObjectId, Vec<Vec<u8>>>, CheckpointRefusal> {
        if !self
            .ended
            .iter()
            .all(|claim| checkpoint::ended_work_is_on(self.repository_root, claim, self.target))
        {
            return Ok(HashMap::new());
        }
        let PhaseCheckpointRange { start, tip, .. } = self.range;
        let commits =
            git::first_parent_commit_paths(self.repository_root, start, tip, self.target)?;
        let Some(base) = commits
            .first()
            .and_then(|commit| commit.first_parent.as_ref())
        else {
            return Ok(HashMap::new());
        };
        // A merge can bring the claim start into a line that another branch made.
        if !git::checkpoint_ancestry(self.repository_root, start, base)? {
            return Ok(HashMap::new());
        }
        Ok(commits
            .into_iter()
            .map(|commit| (commit.id, commit.paths))
            .collect())
    }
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
        let named = ("editor.2026-12-14.12:13:07", RUN, WORKTREE);
        for (claimant, second, members) in [
            (PLAIN, (PLAIN, RUN, WORKTREE), 1),
            (OTHER_PLAIN, (PLAIN, RUN, WORKTREE), 0),
            (PLAIN, (PLAIN, OTHER_RUN, WORKTREE), 0),
            (PLAIN, (PLAIN, RUN, OTHER_WORKTREE), 0),
            (PLAIN, ("builder.2026-12-14.12:13:08", RUN, WORKTREE), 0),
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
            claim_event(FIRST_ID, ("editor.2026-12-14.12:13:07", RUN, WORKTREE), 1)?,
            claim_event(SECOND_ID, ("builder.2026-12-14.12:13:08", RUN, WORKTREE), 2)?,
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
