//! The audit window and the dependency closure that keeps expired history still in use.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::collections::btree_map::Entry;
use std::mem::Discriminant;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;
use serde_json::Value;

use super::journal::IncursionIncidentId;
use super::journal::JournalEvent;
use super::journal::JournalOperation;
use super::journal::JournalReplay;
use crate::git;
use crate::git::CommitCandidateReachability;
use crate::git::CommitTargetReachability;
use crate::git::ReferenceLookup;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ids::RecordedAt;
use crate::ids::ReservationId;
use crate::reservation::IncursionIncidentStatus;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::KeptWork;
use crate::reservation::RecordedTarget;
use crate::reservation::ReleaseDisposition;
use crate::reservation::ReleaseRevalidationSubject;
use crate::reservation::Reservation;
use crate::reservation::ReservationEvidenceState;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedProtectedTip;
use crate::reservation::RetainedReservationSet;

/// Finished audit history remains available for one day, unless a retained fact needs it.
pub(crate) const FINISHED_HISTORY_RETENTION: Duration = Duration::from_hours(24);

/// When reservations finished, and how many journal bytes their history holds.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct FinishedHistory {
    /// When each reservation entered its current terminal state. Evidence refreshes do not renew
    /// it.
    entered:      BTreeMap<ReservationId, RecordedAt>,
    /// The record bytes that each reservation owns, live reservations included.
    /// [`owning_reservation`] gives each record at most one owner. Records with no owner are in no
    /// count.
    record_bytes: BTreeMap<ReservationId, u64>,
}

/// A change to the journal record needed to reconstruct a terminal-state clock.
pub(super) enum HistoryWindowChange {
    /// This record establishes or replaces the terminal-state entry time.
    Started(ReservationId),
    /// The reservation has returned to a nonterminal state.
    Ended(ReservationId),
}

impl FinishedHistory {
    /// Observe a record `record_bytes` long after its reservation fold. Only an operation that can
    /// change terminality changes the window.
    pub(super) fn observe(
        &mut self,
        event: &JournalEvent,
        record_bytes: u64,
        reservations: &RetainedReservationSet,
    ) -> Vec<HistoryWindowChange> {
        if let Some(owner) = owning_reservation(&event.operation) {
            *self.record_bytes.entry(owner).or_default() += record_bytes;
        }
        let ids = match &event.operation {
            JournalOperation::Release { reservation_id, .. }
            | JournalOperation::IntegrateAbsentHolder { reservation_id, .. }
            | JournalOperation::ReplaceReleaseDisposition { reservation_id, .. }
            | JournalOperation::Checkpoint { reservation_id, .. }
            | JournalOperation::Resnapshot { reservation_id, .. }
            | JournalOperation::MergeExtentObserved { reservation_id, .. } => vec![*reservation_id],
            JournalOperation::HolderMergeExtentObserved { reservations, .. } => reservations
                .as_slice()
                .iter()
                .map(|entry| entry.reservation_id)
                .collect(),
            JournalOperation::Claim { .. }
            | JournalOperation::Widen { .. }
            | JournalOperation::Narrow { .. }
            | JournalOperation::Retarget { .. }
            | JournalOperation::UnrecordedTargetsPinned { .. }
            | JournalOperation::Renew { .. }
            | JournalOperation::EvidenceRevalidated { .. }
            | JournalOperation::ScopedPatchEquivalenceChecked { .. }
            | JournalOperation::ScopedPatchComparisonAttempted { .. }
            | JournalOperation::SuccessorScopedPatchEquivalenceChecked { .. }
            | JournalOperation::SuccessorScopedPatchComparisonAttempted { .. }
            | JournalOperation::Answer { .. }
            | JournalOperation::OverlapRefused { .. }
            | JournalOperation::ResolveDefer { .. }
            | JournalOperation::Sequence { .. }
            | JournalOperation::RetireCyclicOrderingEdge { .. }
            | JournalOperation::Incursion { .. }
            | JournalOperation::ResolveIncursion { .. }
            | JournalOperation::ForcedIntegrationPermit { .. }
            | JournalOperation::ConsumeForcedIntegrationPermit { .. }
            | JournalOperation::Bypass { .. }
            | JournalOperation::RebindWorktree { .. }
            | JournalOperation::SelectSessionReservation { .. }
            | JournalOperation::ClearSessionSelection { .. }
            | JournalOperation::RebindSessionReservation { .. }
            | JournalOperation::DelegatePhaseReservation { .. }
            | JournalOperation::RelocateWorktree { .. } => Vec::new(),
        };
        let mut changes = Vec::new();
        for id in ids {
            if reservations
                .reservation(id)
                .is_ok_and(Reservation::is_terminal)
            {
                if matches!(
                    event.operation,
                    JournalOperation::Release { .. }
                        | JournalOperation::ReplaceReleaseDisposition { .. }
                ) {
                    self.entered.insert(id, event.recorded_at().clone());
                    changes.push(HistoryWindowChange::Started(id));
                } else if let Entry::Vacant(entry) = self.entered.entry(id) {
                    entry.insert(event.recorded_at().clone());
                    changes.push(HistoryWindowChange::Started(id));
                }
            } else if self.entered.remove(&id).is_some() {
                changes.push(HistoryWindowChange::Ended(id));
            }
        }
        changes
    }

    /// The reservations that finished longer ago than the retention window. A plan can still keep
    /// some of them: [`ExpiredHistory::of`] also reads their evidence and dependencies.
    pub(super) fn expired(&self, now: &RecordedAt) -> BTreeSet<ReservationId> {
        self.entered
            .iter()
            .filter(|(_, finished)| finished.elapsed_until(now) > FINISHED_HISTORY_RETENTION)
            .map(|(id, _)| *id)
            .collect()
    }

    /// The record bytes that `reservations` own.
    pub(super) fn record_bytes_of(&self, reservations: &BTreeSet<ReservationId>) -> u64 {
        reservations
            .iter()
            .filter_map(|id| self.record_bytes.get(id))
            .sum()
    }

    /// Forget the reservations that compaction removes.
    fn remove(&mut self, reservations: &BTreeSet<ReservationId>) {
        self.entered.retain(|id, _| !reservations.contains(id));
        self.record_bytes.retain(|id, _| !reservations.contains(id));
    }
}

/// The one reservation whose record bytes include `operation`, so that no record counts two times.
///
/// Compaction drops the record only with this reservation. `None` for a merge extent observation,
/// which `SupersededExtents` counts. Also `None` for a record with no single owner, for example an
/// overlap refusal or an answer without a reservation. No count includes that record, but
/// compaction can drop it with the reservations that it names.
const fn owning_reservation(operation: &JournalOperation) -> Option<ReservationId> {
    match operation {
        JournalOperation::Claim { reservation_id, .. }
        | JournalOperation::Widen { reservation_id, .. }
        | JournalOperation::Narrow { reservation_id, .. }
        | JournalOperation::Checkpoint { reservation_id, .. }
        | JournalOperation::Resnapshot { reservation_id, .. }
        | JournalOperation::Retarget { reservation_id, .. }
        | JournalOperation::Renew { reservation_id, .. }
        | JournalOperation::Release { reservation_id, .. }
        | JournalOperation::IntegrateAbsentHolder { reservation_id, .. }
        | JournalOperation::ReplaceReleaseDisposition { reservation_id, .. }
        | JournalOperation::EvidenceRevalidated { reservation_id, .. }
        | JournalOperation::ScopedPatchEquivalenceChecked { reservation_id, .. }
        | JournalOperation::ScopedPatchComparisonAttempted { reservation_id, .. }
        | JournalOperation::SuccessorScopedPatchEquivalenceChecked {
            predecessor_reservation_id: reservation_id,
            ..
        }
        | JournalOperation::SuccessorScopedPatchComparisonAttempted {
            predecessor_reservation_id: reservation_id,
            ..
        }
        | JournalOperation::ResolveDefer {
            deferred_reservation_id: reservation_id,
            ..
        }
        | JournalOperation::Sequence {
            successor: reservation_id,
            ..
        }
        | JournalOperation::Incursion { reservation_id, .. }
        | JournalOperation::ForcedIntegrationPermit { reservation_id, .. }
        | JournalOperation::ConsumeForcedIntegrationPermit { reservation_id, .. }
        | JournalOperation::RebindWorktree { reservation_id, .. }
        | JournalOperation::RelocateWorktree { reservation_id, .. }
        | JournalOperation::SelectSessionReservation { reservation_id, .. } => {
            Some(*reservation_id)
        },
        JournalOperation::Answer { subject, .. } => subject.reservation_id(),
        JournalOperation::MergeExtentObserved { .. }
        | JournalOperation::HolderMergeExtentObserved { .. }
        | JournalOperation::UnrecordedTargetsPinned { .. }
        | JournalOperation::OverlapRefused { .. }
        | JournalOperation::RetireCyclicOrderingEdge { .. }
        | JournalOperation::ResolveIncursion { .. }
        | JournalOperation::Bypass { .. }
        | JournalOperation::ClearSessionSelection { .. }
        | JournalOperation::RebindSessionReservation { .. }
        | JournalOperation::DelegatePhaseReservation { .. } => None,
    }
}

/// Why compaction must keep the evidence of an expired reservation, if a rule needs it.
fn evidence_cause(
    reservation: &Reservation,
    reservations: &RetainedReservationSet,
    repository_root: &Path,
) -> Option<RetentionCause> {
    if let ReservationLifecycle::Released {
        disposition: ReleaseDisposition::KeptOnBranch(kept),
    } = reservation.lifecycle()
    {
        match &kept.work {
            KeptWork::Known(tip)
                if !kept_work_can_expire(repository_root, reservation, tip, reservations) =>
            {
                return Some(RetentionCause::KeptWork);
            },
            KeptWork::Unknown => return Some(RetentionCause::KeptWork),
            KeptWork::HoldTransfer | KeptWork::Known(_) => {},
        }
    }
    match reservation.evidence_state() {
        // An outstanding checkpoint may be needed for an orphan alert.
        Ok(ReservationEvidenceState::Outstanding { .. }) => Some(RetentionCause::Outstanding),
        Ok(ReservationEvidenceState::Released {
            disposition,
            integration_status,
            ..
        }) if matches!(
            disposition.revalidation_subject(),
            ReleaseRevalidationSubject::None
        ) || matches!(
            integration_status,
            IntegrationEvidenceStatus::Integrated { .. }
        ) =>
        {
            None
        },
        Ok(
            ReservationEvidenceState::Active { .. }
            | ReservationEvidenceState::ReleasedWithoutCheckpoint { .. }
            | ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
                integration_status: IntegrationEvidenceStatus::Integrated { .. },
                ..
            },
        ) => None,
        Ok(
            ReservationEvidenceState::Released { .. }
            | ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint { .. },
        )
        | Err(_) => Some(RetentionCause::UnprovenIntegration),
    }
}

/// Expire kept work only when each live holder uses the same target and Git proves landing.
fn kept_work_can_expire(
    repository_root: &Path,
    reservation: &Reservation,
    tip: &GitObjectId,
    reservations: &RetainedReservationSet,
) -> bool {
    let RecordedTarget::Recorded { target, .. } = reservation.target() else {
        return false;
    };
    if reservations.iter().any(|holder| {
        !matches!(holder.lifecycle(), ReservationLifecycle::Released { .. })
            && !matches!(holder.target(), RecordedTarget::Recorded { target: other, .. } if other == target)
    }) {
        return false;
    }
    if !matches!(
        git::reference_lookup(repository_root, &git::kept_work_ref_name(reservation.id())),
        Ok(ReferenceLookup::Missing)
    ) {
        return false;
    }
    // An absent ref can also result from manual deletion. Check the target independently.
    let Ok(repository) = RepositorySnapshot::discover(repository_root) else {
        return false;
    };
    let mut tips = vec![tip.clone()];
    if let RetainedProtectedTip::Retained(checkpoint) = reservation.protected_checkpoint()
        && checkpoint.as_ref() != tip
    {
        tips.push(checkpoint.as_ref().clone());
    }
    git::branch_commit_reachability(&repository, target.short_name(), &tips)
        .is_ok_and(|observation| {
            matches!(
                observation.reachability,
                CommitTargetReachability::Resolved { candidates, .. }
                    if candidates.iter().all(|candidate| *candidate == CommitCandidateReachability::Ancestor)
            )
        })
}

/// Why a compaction keeps a reservation. The order decides which cause counts a record that more
/// than one cause keeps.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RetentionCause {
    /// The holder can still change the reserved paths.
    Active,
    /// A checkpoint waits for its integration, or an orphan alert can need its protected tip.
    Outstanding,
    /// The retention window of the release did not end.
    RecentlyFinished,
    /// An incident without a resolution names the reservation.
    OpenIncursion,
    /// The evidence of the release is lost, not integrated or not readable.
    UnprovenIntegration,
    /// The release kept work that cannot expire.
    KeptWork,
    /// The last record names the reservation. It keeps the generation of the journal.
    FinalRecord,
    /// A rebind receipt or a phase delegation names the reservation.
    SessionReceipt,
    /// The reservation is the last selection of a session.
    LastSelection,
}

impl RetentionCause {
    /// Every cause, in the order of the variants. It gives the zero rows of `KeptHistory::empty`. A
    /// variant that is not in this list loses only its zero row.
    pub(super) const ALL: [Self; 9] = [
        Self::Active,
        Self::Outstanding,
        Self::RecentlyFinished,
        Self::OpenIncursion,
        Self::UnprovenIntegration,
        Self::KeptWork,
        Self::FinalRecord,
        Self::SessionReceipt,
        Self::LastSelection,
    ];

    /// The cause that keeps a reservation with this `lifecycle` before it expires.
    const fn of_unexpired(lifecycle: &ReservationLifecycle) -> Self {
        match lifecycle {
            ReservationLifecycle::Active => Self::Active,
            ReservationLifecycle::Outstanding { .. } => Self::Outstanding,
            ReservationLifecycle::Released { .. } => Self::RecentlyFinished,
        }
    }

    /// The root that this cause makes of each reservation.
    fn roots<'ids>(
        self,
        reservations: impl IntoIterator<Item = &'ids ReservationId>,
    ) -> impl Iterator<Item = HistoryRoot> {
        reservations.into_iter().map(move |id| HistoryRoot {
            cause:          self,
            reservation_id: *id,
        })
    }
}

/// A reservation that a compaction keeps, also when no other kept record names it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) struct HistoryRoot {
    pub(super) cause: RetentionCause,
    reservation_id:   ReservationId,
}

/// How a compaction plan reaches a kept record.
pub(super) enum RecordRoot {
    /// The record names no reservation of the journal.
    NoReservation,
    /// The record names the root.
    Direct(HistoryRoot),
    /// The record does not name the root. Other records connect a reservation that it names to the
    /// root.
    Chained(HistoryRoot),
}

/// The records that a compaction plan treats differently.
enum RecordKind {
    /// A later observation can supersede this record.
    MergeExtentObservation,
    /// A session receipt. It needs its source acquisition and target lifecycle on every retry.
    SessionReceipt,
    /// The disposition of this incident. The record references what the incident references.
    IncidentResolution(IncursionIncidentId),
    Other,
}

/// Whether a compacted journal holds a record of the original journal.
pub(super) enum RecordRetention {
    Keep,
    Remove,
}

/// What a compaction plan needs from one complete journal record.
pub(super) struct RecordFacts {
    /// The byte length of the record, newline included.
    bytes:      u64,
    operation:  Discriminant<JournalOperation>,
    kind:       RecordKind,
    /// Each identity in the operation that can be a reservation. An edge or an event has the same
    /// form, so [`Self::references`] keeps only the known reservations.
    identities: BTreeSet<ReservationId>,
}

impl RecordFacts {
    /// The identities are read from the complete wire operation, including nested authorizations,
    /// replaced edges, permits and incident holder coverage.
    pub(super) fn of(event: &JournalEvent, bytes: u64) -> Result<Self, Error> {
        let kind = match &event.operation {
            JournalOperation::RebindSessionReservation { .. }
            | JournalOperation::DelegatePhaseReservation { .. } => RecordKind::SessionReceipt,
            JournalOperation::ResolveIncursion { incident_id } => {
                RecordKind::IncidentResolution(*incident_id)
            },
            operation if operation.is_merge_extent_observation() => {
                RecordKind::MergeExtentObservation
            },
            _ => RecordKind::Other,
        };
        Ok(Self {
            bytes,
            operation: std::mem::discriminant(&event.operation),
            kind,
            identities: reservation_identities(&serde_json::to_value(&event.operation)?),
        })
    }

    pub(super) const fn bytes(&self) -> u64 { self.bytes }

    /// Which operation the record holds.
    pub(super) const fn operation(&self) -> Discriminant<JournalOperation> { self.operation }

    pub(super) const fn is_merge_extent_observation(&self) -> bool {
        matches!(self.kind, RecordKind::MergeExtentObservation)
    }

    /// The reservations in `known` that the record names.
    fn references(
        &self,
        known: &BTreeSet<ReservationId>,
        incident_references: &HashMap<IncursionIncidentId, BTreeSet<ReservationId>>,
    ) -> BTreeSet<ReservationId> {
        if let RecordKind::IncidentResolution(incident_id) = &self.kind {
            return incident_references
                .get(incident_id)
                .cloned()
                .unwrap_or_default();
        }
        self.identities.intersection(known).copied().collect()
    }
}

/// Expired reservation identities proven unnecessary to the remaining journal.
pub(super) struct ExpiredHistory {
    ids:        BTreeSet<ReservationId>,
    /// The reservation references of each complete record, in journal order.
    references: Vec<BTreeSet<ReservationId>>,
    /// The root that keeps each retained reservation.
    retained:   BTreeMap<ReservationId, HistoryRoot>,
}

impl ExpiredHistory {
    /// Keep all live/recent reservations, open evidence alerts, and their transitive references.
    /// Unknown/global facts are kept. `records` and `extent_retentions` describe each complete
    /// record, in journal order.
    pub(super) fn of(
        replay: &JournalReplay,
        records: &[RecordFacts],
        extent_retentions: &[RecordRetention],
        now: &RecordedAt,
        repository_root: &Path,
        session_roots: &BTreeSet<ReservationId>,
    ) -> Result<Self, Error> {
        let Ok(reservations) = &replay.reservations else {
            return Ok(Self {
                ids:        BTreeSet::new(),
                references: Vec::new(),
                retained:   BTreeMap::new(),
            });
        };
        let known = reservations
            .iter()
            .map(Reservation::id)
            .collect::<BTreeSet<_>>();
        let expired = replay.finished_history.expired(now);
        let mut roots = reservations
            .iter()
            .filter_map(|reservation| {
                let cause = if expired.contains(&reservation.id()) {
                    evidence_cause(reservation, reservations, repository_root)
                } else {
                    Some(RetentionCause::of_unexpired(reservation.lifecycle()))
                };
                cause.map(|cause| HistoryRoot {
                    cause,
                    reservation_id: reservation.id(),
                })
            })
            .collect::<BTreeSet<_>>();
        roots.extend(RetentionCause::LastSelection.roots(session_roots.intersection(&known)));
        let mut incident_references = HashMap::new();
        for incident in reservations.incursion_incidents() {
            let refs = reservation_references(&serde_json::to_value(incident)?, &known);
            if matches!(incident.status(), IncursionIncidentStatus::Outstanding) {
                roots.extend(RetentionCause::OpenIncursion.roots(&refs));
            }
            incident_references.insert(incident.id(), refs);
        }
        let references = records
            .iter()
            .map(|record| record.references(&known, &incident_references))
            .collect::<Vec<_>>();
        for (record, references) in records.iter().zip(&references) {
            if matches!(record.kind, RecordKind::SessionReceipt) {
                roots.extend(RetentionCause::SessionReceipt.roots(references));
            }
        }
        // Keep the final record to preserve the monotonic generation even if its owner expired.
        if let Some(last) = references.last() {
            roots.extend(RetentionCause::FinalRecord.roots(last));
        }
        let retained = retained_reservations(&roots, &references, extent_retentions);
        Ok(Self {
            ids: known
                .into_iter()
                .filter(|id| !retained.contains_key(id))
                .collect(),
            references,
            retained,
        })
    }

    /// The root that keeps the record at `ordinal`. The compaction must keep this record.
    pub(super) fn record_root(&self, ordinal: usize) -> RecordRoot {
        let references = &self.references[ordinal];
        let root = references
            .iter()
            .filter_map(|id| self.retained.get(id))
            .min();
        match root {
            None => RecordRoot::NoReservation,
            Some(root) if references.contains(&root.reservation_id) => RecordRoot::Direct(*root),
            Some(root) => RecordRoot::Chained(*root),
        }
    }

    /// The reservations that compaction removes.
    pub(super) fn into_ids(self) -> BTreeSet<ReservationId> { self.ids }

    pub(super) fn keeps(&self, ordinal: usize) -> bool {
        let refs = &self.references[ordinal];
        refs.is_empty() || !refs.is_subset(&self.ids)
    }

    /// The expected retained fold. Unresolved incidents already seeded the dependency closure.
    pub(super) fn prune(&self, replay: &mut JournalReplay) -> Result<(), Error> {
        let keeps = |value: &Value| reservation_references(value, &self.ids).is_empty();
        if let Ok(reservations) = &mut replay.reservations {
            reservations.retain_wire_entries(keeps)?;
        }
        replay.coordination_events.retain(|event| {
            serde_json::to_value(&event.operation).is_ok_and(|value| keeps(&value))
        });
        replay.finished_history.remove(&self.ids);
        Ok(())
    }
}

/// The `roots` and each reservation that kept records connect to them, with the root that reaches
/// it first. The causes go in their order, and each record is followed at most one time.
fn retained_reservations(
    roots: &BTreeSet<HistoryRoot>,
    references: &[BTreeSet<ReservationId>],
    extent_retentions: &[RecordRetention],
) -> BTreeMap<ReservationId, HistoryRoot> {
    // A superseded observation connects nothing, because the plan removes it.
    let mut unread = references
        .iter()
        .zip(extent_retentions)
        .map(|(names, extent)| matches!(extent, RecordRetention::Keep).then_some(names))
        .collect::<Vec<_>>();
    let mut records_naming = BTreeMap::<ReservationId, Vec<usize>>::new();
    for (ordinal, names) in unread.iter().enumerate() {
        for id in names.iter().copied().flatten() {
            records_naming.entry(*id).or_default().push(ordinal);
        }
    }
    // The set has the order of the causes, so the roots of one cause are together.
    let roots = roots.iter().copied().collect::<Vec<_>>();
    let mut retained = BTreeMap::new();
    for roots_of_cause in roots.chunk_by(|root, next| root.cause == next.cause) {
        let mut reached = VecDeque::new();
        for root in roots_of_cause {
            if let Entry::Vacant(entry) = retained.entry(root.reservation_id) {
                entry.insert(*root);
                reached.push_back((root.reservation_id, *root));
            }
        }
        while let Some((id, root)) = reached.pop_front() {
            for ordinal in records_naming.get(&id).into_iter().flatten() {
                for other in unread[*ordinal].take().into_iter().flatten() {
                    if let Entry::Vacant(entry) = retained.entry(*other) {
                        entry.insert(root);
                        reached.push_back((*other, root));
                    }
                }
            }
        }
    }
    retained
}

/// Whether a record in `records` names one of `reservations`. Replay reports a record that does not
/// parse, so this check skips it.
pub(super) fn records_name_any(records: &[u8], reservations: &BTreeSet<ReservationId>) -> bool {
    !reservations.is_empty()
        && records
            .split_inclusive(|byte| *byte == b'\n')
            .filter_map(|record| serde_json::from_slice::<Value>(record).ok())
            .any(|record| !reservation_references(&record, reservations).is_empty())
}

/// Conservatively recognize every retained reservation identity anywhere in a wire value.
fn reservation_references(
    value: &Value,
    known: &BTreeSet<ReservationId>,
) -> BTreeSet<ReservationId> {
    let mut references = reservation_identities(value);
    references.retain(|id| known.contains(id));
    references
}

/// Each identity anywhere in a wire value that can be a reservation.
fn reservation_identities(value: &Value) -> BTreeSet<ReservationId> {
    match value {
        Value::String(text) => text.parse::<ReservationId>().into_iter().collect(),
        Value::Array(values) => values.iter().flat_map(reservation_identities).collect(),
        Value::Object(fields) => fields.values().flat_map(reservation_identities).collect(),
        Value::Null | Value::Bool(_) | Value::Number(_) => BTreeSet::new(),
    }
}
