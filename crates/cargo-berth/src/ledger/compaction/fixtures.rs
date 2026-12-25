//! Journal fixtures shared by the unit tests of the compaction submodules.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;

use crate::answer::ConflictAuthorization;
use crate::ids::CoordinationRunId;
use crate::ids::EventId;
use crate::ids::ProjectionGeneration;
use crate::ids::RecordedAt;
use crate::ids::RepoInstanceId;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger::LedgerTransactionOutcome;
use crate::ledger::TransactionValidation;
use crate::ledger::handle::Ledger;
use crate::ledger::history::FINISHED_HISTORY_RETENTION;
use crate::ledger::journal;
use crate::ledger::journal::IncursionIncidentId;
use crate::ledger::journal::Journal;
use crate::ledger::journal::JournalEvent;
use crate::ledger::journal::JournalOperation;
use crate::ledger::test_support;

/// The time from the old records to the plan. It is longer than the retention window, so the
/// old records are expired.
pub(super) const PLAN_DELAY: Duration = FINISHED_HISTORY_RETENTION.saturating_mul(2);
/// The time from the old records to a recent release. The release is half a retention window
/// before the plan, so it is not expired.
const RECENT_RELEASE_DELAY: Duration = PLAN_DELAY.saturating_sub(Duration::from_secs(
    FINISHED_HISTORY_RETENTION.as_secs() / 2,
));

/// The byte length, newline included, of every merge extent observation whose every
/// reservation a later observation names.
pub(super) fn superseded_record_bytes(events: &[JournalEvent]) -> Result<u64, Box<dyn Error>> {
    let mut total = 0;
    for (index, event) in events.iter().enumerate() {
        let Some(reservations) = event.operation.merge_extent_reservations() else {
            continue;
        };
        let named_later = events[index + 1..]
            .iter()
            .filter_map(|later| later.operation.merge_extent_reservations())
            .flatten()
            .collect::<BTreeSet<_>>();
        if reservations.is_subset(&named_later) {
            total += u64::try_from(serde_json::to_vec(event)?.len() + 1)?;
        }
    }
    Ok(total)
}

/// The journal holding `events`, and the byte offset after each record, starting at zero.
pub(super) fn journal_bytes(
    events: &[JournalEvent],
) -> Result<(Vec<u8>, Vec<usize>), serde_json::Error> {
    let mut bytes = Vec::new();
    let mut record_ends = vec![0];
    for event in events {
        bytes.extend(serde_json::to_vec(event)?);
        bytes.push(b'\n');
        record_ends.push(bytes.len());
    }
    Ok((bytes, record_ends))
}

/// The [`journal_bytes`] of `events` with consecutive generations, and the new repository that each
/// event names.
pub(super) fn repository_journal(
    mut events: Vec<JournalEvent>,
) -> Result<(RepoInstanceId, Vec<u8>, Vec<usize>), serde_json::Error> {
    let repository = RepoInstanceId::new();
    number_generations(&mut events);
    name_repository(&mut events, repository);
    let (journal, record_ends) = journal_bytes(&events)?;
    Ok((repository, journal, record_ends))
}

pub(super) fn legacy_extent(
    reservation_id: ReservationId,
) -> Result<JournalOperation, serde_json::Error> {
    operation(&serde_json::json!({
        "op": "merge_extent_observed",
        "reservation_id": reservation_id.to_string(),
        "extent": empty_extent(),
        "run_status": "editing",
    }))
}

pub(super) fn holder_extent(
    reservation_ids: &[ReservationId],
) -> Result<JournalOperation, serde_json::Error> {
    let reservations = reservation_ids
        .iter()
        .map(|reservation_id| {
            serde_json::json!({
                "reservation_id": reservation_id.to_string(),
                "run_status": "editing",
            })
        })
        .collect::<Vec<_>>();
    operation(&serde_json::json!({
        "op": "holder_merge_extent_observed",
        "extent": empty_extent(),
        "reservations": reservations,
    }))
}

pub(super) fn empty_extent() -> Value {
    serde_json::json!({
        "status": "empty",
        "key": {
            "trunk": "1111111111111111111111111111111111111111",
            "head": "2222222222222222222222222222222222222222",
            "working_tree": {"tracked_paths": [], "untracked_paths": []},
        },
    })
}

pub(super) fn finished_history_events()
-> Result<(Vec<JournalEvent>, ReservationId, ReservationId), Box<dyn Error>> {
    let old = "2020-01-01T00:00:00.000Z".parse::<RecordedAt>()?;
    let mut claim = journal::fold_sequence_events()?
        .into_iter()
        .find(|event| matches!(event.operation, JournalOperation::Claim { .. }))
        .ok_or("claim fixture")?;
    claim.at = old;
    let expired = ReservationId::new();
    if let JournalOperation::Claim {
        reservation_id,
        authorization,
        ..
    } = &mut claim.operation
    {
        *reservation_id = expired;
        **authorization = ConflictAuthorization::NoConflict;
    }
    let mut release = claim.clone();
    release.event_id = EventId::new();
    release.operation = operation(
        &serde_json::json!({"op":"release", "reservation_id":expired, "disposition":{"kind":"retired_orphan", "evidence":"finished audit fixture"}}),
    )?;
    let mut live_claim = claim.clone();
    let live = ReservationId::new();
    live_claim.event_id = EventId::new();
    live_claim.at = crate::ids::RecordedAt::now();
    if let JournalOperation::Claim { reservation_id, .. } = &mut live_claim.operation {
        *reservation_id = live;
    }
    let mut events = vec![claim, release, live_claim];
    number_generations(&mut events);
    Ok((events, expired, live))
}

pub(super) fn recent_round_trip_events() -> Result<(Vec<JournalEvent>, usize), Box<dyn Error>> {
    let (mut events, rejected) = journal::round_trip_sequence_events()?;
    for event in &mut events {
        event.at = crate::ids::RecordedAt::now();
    }
    Ok((events, rejected))
}

pub(super) fn operation(operation: &Value) -> Result<JournalOperation, serde_json::Error> {
    serde_json::from_value(operation.clone())
}

/// Makes the old records of synthetic journals. Each record has the time and the actor of one claim
/// without a conflict.
pub(super) struct HistoryRecords {
    claim: JournalEvent,
}

impl HistoryRecords {
    pub(super) fn new() -> Result<Self, Box<dyn Error>> {
        let (events, ..) = finished_history_events()?;
        let claim = events
            .into_iter()
            .next()
            .ok_or("the history starts with a claim")?;
        Ok(Self { claim })
    }

    /// The time that is `interval` after the records.
    pub(super) fn later_by(&self, interval: Duration) -> RecordedAt {
        self.claim.at.later_by(interval)
    }

    pub(super) fn claim(&self, id: ReservationId) -> JournalEvent {
        let mut claim = self.claim.clone();
        claim.event_id = EventId::new();
        if let JournalOperation::Claim { reservation_id, .. } = &mut claim.operation {
            *reservation_id = id;
        }
        claim
    }

    pub(super) fn record(&self, value: &Value) -> Result<JournalEvent, serde_json::Error> {
        let mut record = self.claim.clone();
        record.event_id = EventId::new();
        record.operation = operation(value)?;
        Ok(record)
    }

    /// A release that needs no evidence after it.
    pub(super) fn release(&self, id: ReservationId) -> Result<JournalEvent, serde_json::Error> {
        self.record(&serde_json::json!({
            "op": "release", "reservation_id": id,
            "disposition": {"kind": "retired_orphan", "evidence": "finished audit fixture"},
        }))
    }

    /// The claim and the release of a reservation.
    pub(super) fn finished(
        &self,
        id: ReservationId,
    ) -> Result<Vec<JournalEvent>, serde_json::Error> {
        Ok(vec![self.claim(id), self.release(id)?])
    }
}

/// The records of one retention cause.
pub(super) struct RootCase {
    /// The rule that makes the root.
    pub(super) cause:        &'static str,
    /// A compaction keeps these records, because the rule needs a reservation that they name.
    pub(super) with_root:    Vec<JournalEvent>,
    /// The same reservations without that root. A compaction removes these records.
    pub(super) without_root: Vec<JournalEvent>,
}

pub(super) fn root_cases(records: &HistoryRecords) -> Result<Vec<RootCase>, Box<dyn Error>> {
    let mut cases = lifecycle_cases(records)?;
    cases.extend(evidence_cases(records)?);
    cases.extend(session_cases(records)?);
    Ok(cases)
}

fn lifecycle_cases(records: &HistoryRecords) -> Result<Vec<RootCase>, Box<dyn Error>> {
    let id = ReservationId::new();
    let holder = ReservationId::new();
    let mut recent_release = records.release(id)?;
    recent_release.at = records.later_by(RECENT_RELEASE_DELAY);
    let incident_id = IncursionIncidentId::new();
    let mut incursion = [records.finished(id)?, records.finished(holder)?].concat();
    incursion.push(records.record(&serde_json::json!({
        "op": "incursion", "incident_id": incident_id, "reservation_id": id,
        "blocked_paths": [{"path": "entered.rs", "holders": [holder]}],
    }))?);
    let mut resolved_incursion = incursion.clone();
    resolved_incursion.push(
        records
            .record(&serde_json::json!({"op": "resolve_incursion", "incident_id": incident_id}))?,
    );
    let empty_outstanding = vec![
        records.claim(id),
        records.record(&checkpoint(id))?,
        records.record(&serde_json::json!({
            "op": "merge_extent_observed", "reservation_id": id,
            "extent": empty_extent(), "run_status": "ended",
        }))?,
    ];
    let mut released_empty = empty_outstanding.clone();
    released_empty.push(records.release(id)?);
    Ok(vec![
        RootCase {
            cause:        "active",
            with_root:    vec![records.claim(id)],
            without_root: records.finished(id)?,
        },
        RootCase {
            cause:        "outstanding (not finished, and an orphan alert)",
            with_root:    vec![records.claim(id), records.record(&checkpoint(id))?],
            without_root: vec![
                records.claim(id),
                records.record(&checkpoint(id))?,
                records.release(id)?,
            ],
        },
        RootCase {
            cause:        "outstanding (empty merge extent)",
            with_root:    empty_outstanding,
            without_root: released_empty,
        },
        RootCase {
            cause:        "recently_finished",
            with_root:    vec![records.claim(id), recent_release],
            without_root: records.finished(id)?,
        },
        RootCase {
            cause:        "open_incursion",
            with_root:    incursion,
            without_root: resolved_incursion,
        },
    ])
}

fn evidence_cases(records: &HistoryRecords) -> Result<Vec<RootCase>, Box<dyn Error>> {
    let id = ReservationId::new();
    let evidence = |status: Value| {
        records.record(&serde_json::json!({
            "op": "evidence_revalidated", "reservation_id": id, "status": status,
            "edit_blocking_status": "clear",
        }))
    };
    let integrated = vec![
        records.claim(id),
        records.record(&checkpoint(id))?,
        evidence(serde_json::json!({"status": "integrated", "trunk_oid": "1".repeat(40)}))?,
        records.record(&serde_json::json!({
            "op": "release", "reservation_id": id, "disposition": {"kind": "integrated"},
        }))?,
    ];
    let mut lost = integrated.clone();
    lost.push(evidence(serde_json::json!({"status": "not_integrated"}))?);
    let mut kept_release = serde_json::json!({
        "op": "release", "reservation_id": id,
        "disposition": {"kind": "kept_on_branch", "evidence": "a later phase"},
    });
    let unknown_state = records.record(&kept_release)?;
    kept_release["kept_work"] = serde_json::json!({"kind": "hold_transfer"});
    Ok(vec![
        RootCase {
            cause:        "unproven_integration",
            with_root:    lost,
            without_root: integrated,
        },
        RootCase {
            cause:        "kept_work",
            with_root:    vec![records.claim(id), unknown_state],
            without_root: vec![records.claim(id), records.record(&kept_release)?],
        },
    ])
}

fn session_cases(records: &HistoryRecords) -> Result<Vec<RootCase>, Box<dyn Error>> {
    let id = ReservationId::new();
    let source = ReservationId::new();
    let rebound = [records.finished(source)?, records.finished(id)?].concat();
    let mut receipt = rebound.clone();
    receipt.push(records.record(&serde_json::json!({
        "op": "rebind_session_reservation",
        "receipt": {
            "operation_id": EventId::new(), "caller": "director",
            "session_id": "director.phase-one", "phase_record": "/run/phases/one.json",
            "source": source, "target": id, "run": CoordinationRunId::new(),
            "worktree_id": WorktreeId::new(), "checkout": "/repository",
            "baseline": "1".repeat(40), "scopes": [{"path": "src", "kind": "tree"}],
        },
    }))?);
    // The receipt also selects its target. Without this record, two roots keep the target.
    receipt.push(records.record(&selection_clear("director.phase-one"))?);
    let mut delegated = records.finished(id)?;
    delegated.push(records.record(&serde_json::json!({
        "op": "delegate_phase_reservation",
        "delegation": {
            "director": "director", "session_id": "director.phase-one",
            "phase_record": "/run/phases/one.json", "reservation_id": id,
        },
    }))?);
    Ok(vec![
        RootCase {
            cause:        "session_receipt (rebind)",
            with_root:    receipt,
            without_root: rebound,
        },
        RootCase {
            cause:        "session_receipt (delegation)",
            with_root:    delegated,
            without_root: records.finished(id)?,
        },
        RootCase {
            cause:        "last_selection",
            with_root:    vec![
                records.claim(id),
                records.record(&selection("ended-session", id))?,
                records.release(id)?,
            ],
            without_root: records.finished(id)?,
        },
    ])
}

/// The records around the history of a [`RootCase`].
pub(super) struct Neighbors {
    /// A finished reservation that no rule keeps.
    pub(super) unneeded: Vec<JournalEvent>,
    /// The last record of the journal. The rule for the last record thus keeps no case.
    live_claim:          JournalEvent,
}

impl Neighbors {
    pub(super) fn new(records: &HistoryRecords) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            unneeded:   records.finished(ReservationId::new())?,
            live_claim: records.claim(ReservationId::new()),
        })
    }

    /// The journal that holds `history` between these records.
    pub(super) fn around(&self, history: &[JournalEvent]) -> Vec<JournalEvent> {
        let mut events = [self.unneeded.as_slice(), history].concat();
        events.push(self.live_claim.clone());
        events
    }
}

fn checkpoint(id: ReservationId) -> Value {
    serde_json::json!({
        "op": "checkpoint", "reservation_id": id,
        "protected_tip": "2".repeat(40), "trunk_snapshot": "1".repeat(40),
    })
}

pub(super) fn renewal(id: ReservationId) -> Value {
    serde_json::json!({"op": "renew", "reservation_id": id})
}

pub(super) fn selection(session: &str, id: ReservationId) -> Value {
    serde_json::json!({
        "op": "select_session_reservation", "session_id": session, "reservation_id": id,
    })
}

pub(super) fn selection_clear(session: &str) -> Value {
    serde_json::json!({"op": "clear_session_selection", "session_id": session})
}

/// An overlap refusal that names `holders`. The record has no single owner.
pub(super) fn refusal(holders: &[ReservationId]) -> Value {
    let scopes = serde_json::json!([{"kind": "file", "path": "shared.rs"}]);
    let holders = holders
        .iter()
        .map(|id| serde_json::json!({"reservation_id": id, "scopes": scopes}))
        .collect::<Vec<_>>();
    serde_json::json!({
        "op": "overlap_refused", "verb": "check", "scopes": scopes, "holders": holders,
    })
}

/// A ledger in a scratch repository whose journal holds chosen events, beside that journal's
/// projection.
pub(super) struct CompactionFixture {
    pub(super) repository:       TempDir,
    pub(super) ledger:           Ledger,
    pub(super) repo_instance_id: RepoInstanceId,
}

impl CompactionFixture {
    /// A ledger whose journal holds `events`, each rewritten to name the ledger's repository.
    pub(super) fn holding(mut events: Vec<JournalEvent>) -> Result<Self, Box<dyn Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let repo_instance_id = ledger.repository_identity()?;
        name_repository(&mut events, repo_instance_id);
        fs::write(&ledger.paths.journal, journal_bytes(&events)?.0)?;
        Ledger::repair_projection(repository.path())?;
        Ok(Self {
            repository,
            ledger,
            repo_instance_id,
        })
    }

    /// A ledger whose journal holds the round-trip sequence before its rejected record,
    /// which supersedes two observations.
    pub(super) fn round_trip() -> Result<Self, Box<dyn Error>> {
        let (events, rejected) = recent_round_trip_events()?;
        Self::holding(events[..rejected].to_vec())
    }

    pub(super) fn journal(&self) -> std::io::Result<Vec<u8>> {
        fs::read(&self.ledger.paths.journal)
    }
}

/// A renewal of the reservation of the latest legacy merge extent observation in `events`,
/// and that observation, whose append supersedes it.
pub(super) fn renewal_and_observation(
    events: &[JournalEvent],
) -> Result<(JournalOperation, JournalOperation), Box<dyn Error>> {
    let (reservation_id, observation) = events
        .iter()
        .rev()
        .find_map(|event| match &event.operation {
            JournalOperation::MergeExtentObserved { reservation_id, .. } => {
                Some((*reservation_id, event.operation.clone()))
            },
            _ => None,
        })
        .ok_or("the events record a legacy observation")?;
    Ok((JournalOperation::Renew { reservation_id }, observation))
}

/// The superseded record bytes of `ledger`'s journal.
pub(crate) fn superseded_bytes(ledger: &Ledger) -> Result<u64, Box<dyn Error>> {
    let droppable = Journal::replay_read_only(&ledger.paths.journal)?
        .superseded
        .droppable_bytes;
    Ok(droppable)
}

/// Append `operation` through a ledger transaction and return its event id.
pub(super) fn append(ledger: &Ledger, operation: &JournalOperation) -> Result<EventId, String> {
    match ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
        TransactionValidation::<()>::Append(Box::new(operation.clone()))
    }) {
        Ok(LedgerTransactionOutcome::Appended { event, .. }) => Ok(event.event_id),
        Ok(LedgerTransactionOutcome::Rejected(())) => Err("the append was rejected".to_owned()),
        Err(error) => Err(error.to_string()),
    }
}

/// Give the events the consecutive generations of a journal that starts at generation one.
pub(super) fn number_generations(events: &mut [JournalEvent]) {
    for (generation, event) in (1_u64..).zip(events) {
        event.projection_generation = ProjectionGeneration::from(generation);
    }
}

/// Rewrite every event to name `repository`, as a journal a compaction accepts does.
pub(super) fn name_repository(events: &mut [JournalEvent], repository: RepoInstanceId) {
    for event in events {
        event.actor.repository = repository;
    }
}
