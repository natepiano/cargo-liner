//! The disposable replay checkpoint, so a replay decodes only the records appended after it.
//!
//! The checkpoint holds a header, six JSON lines for the replay parts, and the history part.
//! The history part has one JSON line for the settled reservations and resolved incidents of each
//! worktree. The core part holds the position of each line, so a drift call reads the history of
//! its own worktree only. The dependencies part holds the settled facts that every drift call
//! needs. The header records the byte length of each part. The parts describe the journal
//! through the last complete record at [`CheckpointHeader::end_offset`]. The parts decode only when
//! the header still describes the journal: this build's [`FOLD_FORMAT_VERSION`], this repository,
//! the same journal file by device and inode, a journal at least `end_offset` bytes long, and an
//! unchanged last checkpointed record, compared by the FNV-1a digest of its bytes at its offset. A
//! checkpoint that is missing, unreadable, or undecodable, or that describes anything else, is
//! ignored and the journal replays from byte 0.
//!
//! A replay can refresh the checkpoint after the byte or record interval. The write
//! budget grows with the complete journal bytes appended since the checkpoint. An ordinary command
//! also refreshes it above that budget when the appended records name finished history that a drift
//! call does not load. Without that write, each drift call loads the state two times.
//! One replay per journal file can publish at a time. The writer checks the current
//! header before serialization. It publishes by rename. A failed write never fails
//! the replay. One process at a time replays a large journal from byte 0. It holds the operating
//! system lock on the journal file, and the other processes wait for its checkpoint. Plain
//! initialization also requires a usable checkpoint for a nonempty journal. Projection repair and
//! reinitialization delete the checkpoint.
//!
//! Only the last checkpointed record is compared with the journal. An edit to, or corruption of,
//! an earlier record inside the checkpointed prefix goes undetected until the checkpoint is
//! deleted or invalidated, and the replay's fingerprint continues from the checkpointed one
//! instead of covering the edited bytes.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::fs::File;
use std::fs::Metadata;
use std::fs::OpenOptions;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::FileOperationError;
use super::compaction::SupersededExtents;
use super::constants::CHECKPOINT_PART_COUNT;
use super::constants::FOLD_FORMAT_VERSION;
use super::constants::HISTORY_PART;
use super::constants::INSPECT_JOURNAL;
use super::constants::LOCK_JOURNAL_FOR_REBUILD;
use super::constants::OPEN_JOURNAL;
use super::constants::READ_JOURNAL;
use super::constants::REPLAY_CHECKPOINT_INTERVAL_BYTES;
use super::constants::REPLAY_CHECKPOINT_INTERVAL_RECORDS;
use super::constants::REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO;
use super::constants::REPLAY_CHECKPOINT_STORE_FAILURE_FILE_NAME;
use super::constants::SEEK_JOURNAL;
use super::history::FinishedHistory;
use super::journal::CheckpointCoordinationRecord;
use super::journal::CheckpointOrderingRecord;
use super::journal::DriftHistory;
use super::journal::HistoryRequest;
use super::journal::JournalError;
use super::journal::JournalEvent;
use super::journal::JournalFileIdentity;
use super::journal::JournalFingerprint;
use super::journal::JournalOperation;
use super::journal::JournalReplay;
use super::journal::JournalReplaySource;
use super::journal::ReplayCore;
use super::journal::ReplayHistory;
use super::journal::ReservationReplay;
use super::lock;
use super::lock::FileLock;
use crate::edge::EdgeReplayError;
use crate::edge::OrderingGraph;
use crate::edge::OrderingReplayRecord;
use crate::gate_timing::GateStep;
use crate::ids::JournalByteOffset;
use crate::ids::RepoInstanceId;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::record_times::Admission;
use crate::record_times::Interval;
use crate::record_times::RECORD_WORK;
use crate::reservation::IncursionIncident;
use crate::reservation::IncursionIncidentStatus;
use crate::reservation::LiveReservationFacts;
use crate::reservation::Reservation;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedReservationSet;

/// Plain initialization must leave a usable checkpoint for the next gate.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum CheckpointPolicy {
    BestEffort,
    Required,
}

/// How long a process waits for a lock while another process prepares the ledger.
///
/// That process updates the engine, or it replays the journal from byte 0.
#[derive(Clone, Copy)]
pub(super) enum PreparationWait {
    /// Stop the wait at this time. A time in the past still tries the lock one time.
    Until(Instant),
    Unlimited,
}

/// The one limit for each wait of a hook process while another process prepares the ledger.
struct HookWait {
    /// The end of each wait while this process has no journal record.
    deadline:              Instant,
    /// The end of each wait after this process appended a journal record.
    deadline_after_record: Instant,
    recorded:              AtomicBool,
    /// The hook did not get a lock that it needed, so its answer is not complete.
    stopped:               AtomicBool,
}

/// The limit of the current process, which is none until a hook records one.
static HOOK_WAIT: OnceLock<HookWait> = OnceLock::new();

impl PreparationWait {
    /// Limit each later wait of this process to `limit` from now, and to `limit_after_record` from
    /// now when the process appended a journal record.
    pub(super) fn limit_hook(limit: Duration, limit_after_record: Duration) {
        HOOK_WAIT.get_or_init(|| {
            let start = Instant::now();
            HookWait {
                deadline:              start + limit,
                deadline_after_record: start + limit_after_record,
                recorded:              AtomicBool::new(false),
                stopped:               AtomicBool::new(false),
            }
        });
    }

    /// The wait that the current process permits.
    pub(super) fn for_this_process() -> Self {
        HOOK_WAIT.get().map_or(Self::Unlimited, |wait| {
            Self::Until(if wait.recorded.load(Ordering::Relaxed) {
                wait.deadline_after_record
            } else {
                wait.deadline
            })
        })
    }

    /// Note that this process appended a journal record.
    pub(super) fn note_record() {
        if let Some(wait) = HOOK_WAIT.get() {
            wait.recorded.store(true, Ordering::Relaxed);
        }
    }

    /// Whether this hook appended a journal record.
    pub(super) fn hook_has_recorded() -> bool {
        HOOK_WAIT
            .get()
            .is_some_and(|wait| wait.recorded.load(Ordering::Relaxed))
    }

    fn lock_journal(self, file: File) -> io::Result<FileLock> {
        let _step = GateStep::JournalLockWait.enter();
        self.lock(file)
    }

    /// Lock `file`, which this process needs to continue.
    ///
    /// A hook that does not get the lock is stopped, for a lock error also.
    pub(super) fn lock(self, file: File) -> io::Result<FileLock> {
        let locked = match self {
            Self::Until(deadline) => {
                lock::lock_file_within(file, deadline.saturating_duration_since(Instant::now()))
            },
            Self::Unlimited => file.lock().map(|()| FileLock::Locked(file)),
        };
        if !matches!(locked, Ok(FileLock::Locked(_)))
            && let Some(wait) = HOOK_WAIT.get()
        {
            wait.stopped.store(true, Ordering::Relaxed);
        }
        locked
    }

    /// Whether this hook did not get a lock that it needed.
    pub(super) fn has_stopped_hook() -> bool {
        HOOK_WAIT
            .get()
            .is_some_and(|wait| wait.stopped.load(Ordering::Relaxed))
    }
}

/// The saved state after [`ReplayCheckpoint::prepare_saved_state`].
pub(super) enum SavedState {
    /// The checkpoint describes the journal, or the journal is too small to need one.
    Ready,
    /// This process replayed the journal from byte 0 and stored the checkpoint.
    Built(Box<(JournalReplay, JournalReplaySource)>),
    /// Another process still replays the journal from byte 0.
    Rebuilding,
}

/// Whether the open journal file holds the lock that serializes checkpoint writers.
#[derive(Clone, Copy, Eq, PartialEq)]
enum JournalLock {
    Free,
    Held,
}

/// How far a replay folds past its start before it rewrites the checkpoint.
#[derive(Clone, Copy)]
struct CheckpointInterval {
    bytes:               u64,
    records:             u64,
    maximum_write_ratio: u64,
}

/// Whether a replay can refresh the checkpoint when the write budget is exceeded.
#[derive(Clone, Copy, Eq, PartialEq)]
enum OverBudgetRefresh {
    /// Refresh when the appended records name finished history that a drift call does not load.
    /// The refresh moves the checkpoint past these records, so they cause only one write.
    ForNamedHistory,
    /// Leave the refresh to the next ordinary command, because this process must end soon.
    LeftToOrdinaryCommand,
}

/// Whether the first load of a drift call holds each fact that the journal tail names.
#[derive(Clone, Copy, Eq, PartialEq)]
enum DriftFirstLoad {
    /// The first load holds each fact.
    Sufficient,
    /// A record names finished history that the first load leaves out.
    LeavesOutNamedHistory,
    /// The checkpoint does not decode, or it is not the one that this process loaded.
    NotKnown,
}

/// A ledger's replay checkpoint file and the repository it belongs to.
pub(super) struct ReplayCheckpoint<'a> {
    path:                &'a Path,
    repo_instance_id:    RepoInstanceId,
    interval:            CheckpointInterval,
    over_budget_refresh: OverBudgetRefresh,
    /// Writes the encoded checkpoint to its temporary file. Tests supply one that counts bytes.
    write_temporary:     fn(&mut File, &[u8]) -> io::Result<()>,
}

/// Where a replay starts, and the checkpoint header it read there.
enum ReplayStart {
    /// The checkpoint describes the journal, and the replay resumes at its end offset.
    Checkpoint {
        header: CheckpointHeader,
        /// The byte length of the checkpoint file.
        bytes:  u64,
    },
    /// The checkpoint does not describe the journal, and the replay starts at byte 0.
    Beginning { observed_header: ObservedHeader },
}

/// The header a replay read from the checkpoint file. A writer replaces the file only while the
/// file still holds this header or no readable header.
#[derive(PartialEq)]
enum ObservedHeader {
    /// The file is missing, has no header line, or its header line does not decode.
    Absent,
    /// The decoded header line, which can describe another journal.
    Present(CheckpointHeader),
}

/// How many bytes a checkpoint refresh can write.
#[derive(Clone, Copy)]
enum WriteBudget {
    /// The replay started at byte 0, or the refresh is an [`OverBudgetRefresh::ForNamedHistory`],
    /// so it has no size limit.
    Unlimited,
    /// The journal bytes appended since the checkpoint, times the maximum write ratio.
    Limited(u64),
    /// The checkpoint is too large for the appended bytes, so the refresh waits for more records.
    Exceeded,
}

/// Whether a replay that holds the journal lock replaces the checkpoint file.
enum PublicationDecision {
    /// The journal path and the published header are as the replay saw them: write.
    Write,
    /// Another journal or another writer's checkpoint is now in place: keep the file.
    Skip,
}

/// What a checkpoint must match before its replay line is decoded.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct CheckpointHeader {
    /// The [`FOLD_FORMAT_VERSION`] of the build that wrote the replay line.
    fold_format_version: u32,
    /// The repository whose ledger holds the checkpoint.
    repo_instance_id:    RepoInstanceId,
    /// The journal file the checkpointed replay was read from.
    journal:             JournalFileIdentity,
    /// The journal length the checkpointed replay covers.
    end_offset:          JournalByteOffset,
    /// The journal offset of the last checkpointed record.
    last_record_offset:  JournalByteOffset,
    /// The FNV-1a digest of the last checkpointed record's bytes, newline included.
    last_record_digest:  JournalFingerprint,
    /// Lengths of core, live, dependencies, ordering, coordination, maintenance, and history
    /// parts. Only the history part can be empty.
    #[serde(default)]
    part_lengths:        [u64; CHECKPOINT_PART_COUNT],
}

struct CheckpointBody {
    reader:  BufReader<File>,
    /// The offset of the first part.
    start:   u64,
    lengths: [u64; CHECKPOINT_PART_COUNT],
}

#[derive(Deserialize, Serialize)]
struct CheckpointCore {
    #[serde(flatten)]
    replay:    ReplayCore,
    /// The IDs of checkpointed claims, in the order of their ordering records.
    claim_ids: Vec<ReservationId>,
    /// The lines of the history part, in file order.
    history:   Vec<HistoryLine>,
}

/// One worktree's line in the history part.
#[derive(Deserialize, Serialize)]
struct HistoryLine {
    worktree: WorktreeId,
    /// The offset from the start of the history part.
    offset:   u64,
    length:   u64,
    /// The settled reservations of the line, with their positions in the complete fold.
    settled:  Vec<(ReservationId, usize)>,
}

/// Settled reservations and incidents, each with its position in the complete fold.
#[derive(Deserialize, Serialize)]
struct SettledHistory<Settled, Incident> {
    settled:   Vec<(usize, Settled)>,
    incidents: Vec<(usize, Incident)>,
}

impl<Settled, Incident> Default for SettledHistory<Settled, Incident> {
    fn default() -> Self {
        Self {
            settled:   Vec::new(),
            incidents: Vec::new(),
        }
    }
}

/// The settled history of a fold, as the checkpoint stores it.
#[derive(Default)]
struct HistoryParts<'replay> {
    /// The facts that a drift call in any worktree needs: each released predecessor of unreleased
    /// work, each open incident, and each released subject of an open incident.
    dependencies: SettledHistory<&'replay Reservation, &'replay IncursionIncident>,
    worktrees:
        BTreeMap<WorktreeId, SettledHistory<&'replay Reservation, &'replay IncursionIncident>>,
}

impl<'replay> HistoryParts<'replay> {
    fn split(
        reservations: &'replay RetainedReservationSet,
        settled: Vec<(usize, &'replay Reservation)>,
        coordination_events: &[JournalEvent],
    ) -> Self {
        let mut parts = Self::default();
        let mut dependencies = BTreeSet::new();
        for (position, incident) in reservations.incursion_incidents().enumerate() {
            let subject = reservations.reservation(incident.reservation_id());
            if let (IncursionIncidentStatus::Resolved { .. }, Ok(subject)) =
                (incident.status(), subject)
            {
                parts
                    .worktrees
                    .entry(subject.actor().worktree)
                    .or_default()
                    .incidents
                    .push((position, incident));
            } else {
                dependencies.insert(incident.reservation_id());
                parts.dependencies.incidents.push((position, incident));
            }
        }
        let graph = OrderingGraph::replay(coordination_events, reservations.checkpoint());
        for (position, reservation) in settled {
            // If the graph cannot answer, every drift call reads the reservation.
            let has_dependent = graph.as_ref().map_or(true, |graph| {
                graph
                    .has_nonterminal_dependent(reservation.id(), reservations)
                    .unwrap_or(true)
            });
            let history = if has_dependent || dependencies.contains(&reservation.id()) {
                &mut parts.dependencies
            } else {
                parts
                    .worktrees
                    .entry(reservation.actor().worktree)
                    .or_default()
            };
            history.settled.push((position, reservation));
        }
        parts
    }
}

/// The reservations and incidents read from one open checkpoint. Each settled reservation and
/// each incident has its position in the complete fold.
pub(crate) struct CheckpointReservationParts {
    pub(crate) live:      LiveReservationFacts,
    pub(crate) settled:   Vec<(usize, Reservation)>,
    pub(crate) incidents: Vec<(usize, IncursionIncident)>,
    /// The settled reservations that stay in the checkpoint, by worktree.
    pub(crate) unloaded:  Vec<(WorktreeId, Vec<(ReservationId, usize)>)>,
}

/// Which history lines a reader of the checkpoint loads.
enum HistorySelection<'worktrees> {
    All,
    Worktrees(&'worktrees BTreeSet<WorktreeId>),
}

impl HistorySelection<'_> {
    fn includes(&self, worktree: WorktreeId) -> bool {
        match self {
            Self::All => true,
            Self::Worktrees(worktrees) => worktrees.contains(&worktree),
        }
    }
}

/// The edit facts and the unread transaction parts from their open checkpoint.
pub(super) struct DeferredReplay {
    checkpoint: ReservationReplay,
    claim_ids:  Vec<ReservationId>,
    history:    Vec<HistoryLine>,
    appended:   Option<Box<DeferredTail>>,
    ordering:   Option<Vec<CheckpointOrderingRecord>>,
    body:       CheckpointBody,
}

/// A current checkpoint with no part decoded, and the journal bytes after it.
struct SmallStart {
    body:       CheckpointBody,
    end_offset: JournalByteOffset,
    appended:   Vec<u8>,
    source:     JournalReplaySource,
    refresh:    CheckpointRefresh,
}

/// Whether the journal bytes after a checkpoint are enough to write it again.
#[derive(Clone, Copy, Eq, PartialEq)]
enum CheckpointRefresh {
    Due,
    NotDue,
}

struct DeferredTail {
    replay:       ReservationReplay,
    bytes:        Vec<u8>,
    coordination: Vec<JournalEvent>,
}

#[derive(Deserialize, Serialize)]
struct Maintenance<Superseded, History> {
    superseded:       Superseded,
    finished_history: History,
}

impl CheckpointBody {
    fn read_part<T: DeserializeOwned>(&mut self, length: u64) -> Option<T> {
        let mut bytes = vec![0; usize::try_from(length).ok()?];
        self.reader.read_exact(&mut bytes).ok()?;
        let part = serde_json::from_slice(bytes.strip_suffix(b"\n")?).ok()?;
        #[cfg(test)]
        CHECKPOINT_PART_DECODES.update(|decodes| decodes + 1);
        Some(part)
    }

    /// Read `length` bytes at `offset` from the start of the first part.
    fn read_at<T: DeserializeOwned>(&mut self, offset: u64, length: u64) -> Option<T> {
        self.reader
            .seek(SeekFrom::Start(self.start.checked_add(offset)?))
            .ok()?;
        self.read_part(length)
    }

    fn defer(mut self, end_offset: JournalByteOffset) -> Option<DeferredReplay> {
        RECORD_WORK.checkpoint_load();
        let [core_length, reservations_length, ..] = self.lengths;
        let CheckpointCore {
            replay: core,
            claim_ids,
            history,
        } = self.read_part(core_length)?;
        if core.end_offset != end_offset {
            return None;
        }
        let reservations: Result<LiveReservationFacts, ReservationReplayError> =
            self.read_part(reservations_length)?;
        #[cfg(test)]
        CHECKPOINT_DECODES.update(|decodes| decodes + 1);
        Some(DeferredReplay {
            checkpoint: ReservationReplay { core, reservations },
            claim_ids,
            history,
            appended: None,
            ordering: None,
            body: self,
        })
    }
}

enum DriftReplayPurpose<'a> {
    Load(Interval<'a>),
    HistoryProbe,
}

impl DeferredReplay {
    pub(super) fn reservation_replay(&self) -> &ReservationReplay {
        self.appended
            .as_ref()
            .map_or(&self.checkpoint, |tail| &tail.replay)
    }

    fn extend(mut self, bytes: Vec<u8>) -> Result<Option<Self>, JournalError> {
        if bytes.is_empty() {
            return Ok(Some(self));
        }
        let mut coordination = Vec::new();
        let fold = RECORD_WORK.tail_records.begin();
        let Some(replay) = self
            .checkpoint
            .clone()
            .extended_over_visiting(&bytes, |event| {
                if event.operation.is_coordination_record() {
                    coordination.push(event.clone());
                }
            })?
        else {
            return Ok(None);
        };
        fold.applied(self.checkpoint.core.record_count, replay.core.record_count);
        let new_claims = coordination
            .iter()
            .filter_map(|event| match &event.operation {
                JournalOperation::Claim { reservation_id, .. } => Some(*reservation_id),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        if !new_claims.is_empty() && self.claim_ids.iter().any(|id| new_claims.contains(id)) {
            // Complete replay reports a duplicate of a settled ID.
            return Ok(None);
        }
        self.appended = Some(Box::new(DeferredTail {
            replay,
            bytes,
            coordination,
        }));
        Ok(Some(self))
    }

    fn read_ordering_records(&mut self) -> Option<Vec<CheckpointOrderingRecord>> {
        let [core, live, dependencies, ordering, ..] = self.body.lengths;
        self.body.read_at(core + live + dependencies, ordering)
    }

    /// Read only the checkpoint part that supplies ordering facts.
    pub(super) fn read_ordering_graph(&mut self) -> Option<Result<OrderingGraph, EdgeReplayError>> {
        if self.ordering.is_none() {
            self.ordering = Some(self.read_ordering_records()?);
        }
        let records =
            CheckpointOrderingRecord::replay_records(self.ordering.as_deref()?, &self.claim_ids)?;
        let tail = self.appended.iter().flat_map(|tail| &tail.coordination);
        Some(OrderingGraph::replay_records(
            records
                .into_iter()
                .chain(tail.map(OrderingReplayRecord::Event)),
            self.reservation_replay()
                .reservations
                .as_ref()
                .ok()?
                .edit_facts(),
        ))
    }

    pub(super) fn into_reservation_replay(self) -> ReservationReplay {
        self.appended.map_or(self.checkpoint, |tail| tail.replay)
    }

    /// Join the live facts with the dependencies and the selected history lines.
    fn read_reservations(
        &mut self,
        live: LiveReservationFacts,
        selection: &HistorySelection<'_>,
    ) -> Option<RetainedReservationSet> {
        let [
            core,
            live_length,
            dependencies,
            ordering,
            coordination,
            maintenance,
            _,
        ] = self.body.lengths;
        let SettledHistory {
            mut settled,
            mut incidents,
        } = self.body.read_at(core + live_length, dependencies)?;
        let history_start =
            core + live_length + dependencies + ordering + coordination + maintenance;
        let mut unloaded = Vec::new();
        for line in &self.history {
            if selection.includes(line.worktree) {
                let history: SettledHistory<Reservation, IncursionIncident> = self
                    .body
                    .read_at(history_start.checked_add(line.offset)?, line.length)?;
                settled.extend(history.settled);
                incidents.extend(history.incidents);
            } else {
                unloaded.push((line.worktree, line.settled.clone()));
            }
        }
        let parts = CheckpointReservationParts {
            live,
            settled,
            incidents,
            unloaded,
        };
        match selection {
            HistorySelection::All => RetainedReservationSet::from_checkpoint_parts(parts),
            HistorySelection::Worktrees(_) => {
                RetainedReservationSet::partial_from_checkpoint_parts(parts)
            },
        }
    }

    pub(super) fn complete(mut self) -> Option<JournalReplay> {
        let [
            core,
            live,
            dependencies,
            ordering,
            coordination,
            maintenance,
            _,
        ] = self.body.lengths;
        let reservations = match self.checkpoint.reservations.clone() {
            Ok(live) => Ok(self.read_reservations(live, &HistorySelection::All)?),
            Err(error) => Err(error),
        };
        let ordering_records = match self.ordering.take() {
            Some(ordering_records) => ordering_records,
            None => self.read_ordering_records()?,
        };
        let coordination_start = core + live + dependencies + ordering;
        let coordination_records: Vec<CheckpointCoordinationRecord> =
            self.body.read_at(coordination_start, coordination)?;
        let maintenance: Maintenance<SupersededExtents, FinishedHistory> = self
            .body
            .read_at(coordination_start + coordination, maintenance)?;
        let coordination_events = CheckpointCoordinationRecord::restore(
            self.claim_ids,
            ordering_records,
            coordination_records,
        )?;
        let core = self.checkpoint.core;
        let replay = JournalReplay {
            reservations,
            coordination_events,
            repositories: core.repositories,
            record_count: core.record_count,
            end_offset: core.end_offset,
            fingerprint: core.fingerprint,
            generation: core.generation,
            superseded: maintenance.superseded,
            finished_history: maintenance.finished_history,
            history: ReplayHistory::Complete,
        };
        match self.appended {
            Some(tail) => {
                let before = replay.record_count;
                let fold = RECORD_WORK.tail_records.begin();
                let (replay, _) = replay.extended_over(&tail.bytes).ok()?;
                fold.applied(before, replay.record_count);
                Some(replay)
            },
            None => Some(replay),
        }
    }

    /// Read the state for one drift call: the live facts, the dependencies, the ordering records,
    /// and the settled history of `worktrees`.
    ///
    /// Return nothing when the checkpoint has no valid reservation fold. Only the complete state
    /// reports that failure.
    fn into_drift_replay(
        mut self,
        worktrees: &BTreeSet<WorktreeId>,
        appended: &[u8],
        purpose: DriftReplayPurpose<'_>,
    ) -> Result<Option<(JournalReplay, usize)>, JournalError> {
        let Ok(live) = self.checkpoint.reservations.clone() else {
            return Ok(None);
        };
        let Some(reservations) =
            self.read_reservations(live, &HistorySelection::Worktrees(worktrees))
        else {
            return Ok(None);
        };
        let Some(ordering) = self.read_ordering_records() else {
            return Ok(None);
        };
        if CheckpointOrderingRecord::replay_records(&ordering, &self.claim_ids).is_none() {
            return Ok(None);
        }
        let core = self.checkpoint.core;
        let replay = JournalReplay {
            reservations:        Ok(reservations),
            coordination_events: Vec::new(),
            repositories:        core.repositories,
            record_count:        core.record_count,
            end_offset:          core.end_offset,
            fingerprint:         core.fingerprint,
            generation:          core.generation,
            superseded:          SupersededExtents::default(),
            finished_history:    FinishedHistory::default(),
            history:             ReplayHistory::Drift(Arc::new(DriftHistory {
                worktrees: worktrees.clone(),
                claim_ids: self.claim_ids,
                ordering,
            })),
        };
        let before = replay.record_count;
        let fold = match purpose {
            DriftReplayPurpose::Load(load) => {
                drop(load);
                RECORD_WORK.tail_records.begin()
            },
            DriftReplayPurpose::HistoryProbe => Admission::Skipped,
        };
        let (replay, end) = replay.extended_over(appended)?;
        fold.applied(before, replay.record_count);
        Ok(Some((replay, end)))
    }
}

impl<'a> ReplayCheckpoint<'a> {
    /// The checkpoint at `path` in the ledger of `repo_instance_id`.
    pub(super) const fn new(path: &'a Path, repo_instance_id: RepoInstanceId) -> Self {
        Self {
            path,
            repo_instance_id,
            interval: CheckpointInterval {
                bytes:               REPLAY_CHECKPOINT_INTERVAL_BYTES,
                records:             REPLAY_CHECKPOINT_INTERVAL_RECORDS,
                maximum_write_ratio: REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO,
            },
            over_budget_refresh: OverBudgetRefresh::LeftToOrdinaryCommand,
            write_temporary: <File as Write>::write_all,
        }
    }

    /// This checkpoint for an ordinary command, which can refresh it at `WriteBudget::Exceeded`. A
    /// tool hook has `PreparationWait::Until` and must end soon, so it cannot.
    pub(super) fn for_ordinary_command(self) -> Self {
        Self {
            over_budget_refresh: match PreparationWait::for_this_process() {
                PreparationWait::Unlimited => OverBudgetRefresh::ForNamedHistory,
                PreparationWait::Until(_) => OverBudgetRefresh::LeftToOrdinaryCommand,
            },
            ..self
        }
    }

    /// Replay the complete records of the journal at `journal_path`, resuming after this
    /// checkpoint when it still describes that journal.
    ///
    /// Keep the source file open for as long as the caller can reuse the replay.
    pub(super) fn replay_journal(
        &self,
        journal_path: &Path,
    ) -> Result<(JournalReplay, JournalReplaySource), JournalError> {
        self.replay_with_policy(journal_path, CheckpointPolicy::BestEffort)
    }

    pub(super) fn replay_with_policy(
        &self,
        journal_path: &Path,
        policy: CheckpointPolicy,
    ) -> Result<(JournalReplay, JournalReplaySource), JournalError> {
        if let Some(built) = self.prepare_load(journal_path)?
            && policy == CheckpointPolicy::BestEffort
        {
            return Ok(*built);
        }
        let journal_file =
            File::open(journal_path).map_err(FileOperationError::at(OPEN_JOURNAL, journal_path))?;
        self.replay_open_journal(journal_file, JournalLock::Free, journal_path, policy)
    }

    /// Make the checkpoint usable for a load. Return the replay if this process made one.
    ///
    /// In a hook, a rebuild that continues past the deadline is an error.
    fn prepare_load(
        &self,
        journal_path: &Path,
    ) -> Result<Option<Box<(JournalReplay, JournalReplaySource)>>, JournalError> {
        match self.prepare_saved_state(journal_path, PreparationWait::for_this_process())? {
            SavedState::Ready => Ok(None),
            SavedState::Built(built) => Ok(Some(built)),
            SavedState::Rebuilding => Err(FileOperationError::new(
                LOCK_JOURNAL_FOR_REBUILD,
                journal_path,
                io::Error::from(ErrorKind::TimedOut),
            )
            .into()),
        }
    }

    /// Whether a replay of the journal can start at this checkpoint.
    pub(super) fn describes_journal(&self, journal_path: &Path) -> Result<bool, JournalError> {
        let mut journal_file =
            File::open(journal_path).map_err(FileOperationError::at(OPEN_JOURNAL, journal_path))?;
        let metadata = journal_file
            .metadata()
            .map_err(FileOperationError::at(INSPECT_JOURNAL, journal_path))?;
        Ok(self.describes(&mut journal_file, &metadata))
    }

    /// Make the checkpoint usable, with at most one process at a time replaying from byte 0.
    ///
    /// The journal file lock elects that process. The operating system releases the lock when its
    /// holder ends for any reason, and the next process then checks the checkpoint again. A small
    /// journal needs no election: it can have no checkpoint, and its replay is fast.
    pub(super) fn prepare_saved_state(
        &self,
        journal_path: &Path,
        wait: PreparationWait,
    ) -> Result<SavedState, JournalError> {
        loop {
            let mut journal_file = File::open(journal_path)
                .map_err(FileOperationError::at(OPEN_JOURNAL, journal_path))?;
            if !self.needs_rebuild(&mut journal_file, journal_path)? {
                return Ok(SavedState::Ready);
            }
            let locked = wait
                .lock_journal(journal_file)
                .map_err(FileOperationError::at(
                    LOCK_JOURNAL_FOR_REBUILD,
                    journal_path,
                ))?;
            let FileLock::Locked(mut journal_file) = locked else {
                return Ok(SavedState::Rebuilding);
            };
            if !self.needs_rebuild(&mut journal_file, journal_path)? {
                return Ok(SavedState::Ready);
            }
            // A compaction can replace the journal during the wait. Then lock the new file.
            if journal_identity(&journal_file, journal_path)?
                == fs::metadata(journal_path)
                    .map(|metadata| JournalFileIdentity::from(&metadata))
                    .map_err(FileOperationError::at(INSPECT_JOURNAL, journal_path))?
            {
                return self
                    .replay_open_journal(
                        journal_file,
                        JournalLock::Held,
                        journal_path,
                        CheckpointPolicy::BestEffort,
                    )
                    .map(|built| SavedState::Built(Box::new(built)));
            }
        }
    }

    /// Whether a replay of this large journal must start at byte 0.
    fn needs_rebuild(
        &self,
        journal_file: &mut File,
        journal_path: &Path,
    ) -> Result<bool, JournalError> {
        let metadata = journal_file
            .metadata()
            .map_err(FileOperationError::at(INSPECT_JOURNAL, journal_path))?;
        Ok(metadata.len() >= self.interval.bytes && !self.describes(journal_file, &metadata))
    }

    fn describes(&self, journal_file: &mut File, metadata: &Metadata) -> bool {
        matches!(
            self.open_parts(
                journal_file,
                JournalFileIdentity::from(metadata),
                metadata.len()
            )
            .1,
            ReplayStart::Checkpoint { .. }
        )
    }

    /// Replay the open journal. Release its lock, whether this call or its caller took it.
    fn replay_open_journal(
        &self,
        mut journal_file: File,
        mut journal_lock: JournalLock,
        journal_path: &Path,
        policy: CheckpointPolicy,
    ) -> Result<(JournalReplay, JournalReplaySource), JournalError> {
        let load = GateStep::CheckpointLoad.enter();
        let (metadata, journal, start, replay_start) = loop {
            let metadata = journal_file
                .metadata()
                .map_err(FileOperationError::at(INSPECT_JOURNAL, journal_path))?;
            let journal = JournalFileIdentity::from(&metadata);
            let (start, replay_start) = self.load(&mut journal_file, journal, metadata.len());
            if journal_lock == JournalLock::Held
                || metadata.len() < self.interval.bytes
                || matches!(replay_start, ReplayStart::Checkpoint { .. })
            {
                break (metadata, journal, start, replay_start);
            }
            // The header describes the journal, but a part does not decode. The process that gets
            // the lock first replays from byte 0, and the others load its checkpoint.
            journal_file = lock_for_rebuild(journal_file, journal_path)?;
            journal_lock = JournalLock::Held;
        };
        drop(load);
        let read = GateStep::JournalRead.enter();
        let start_offset = u64::from(start.end_offset);
        let start_record_count = start.record_count;
        let tail = RECORD_WORK.tail_bytes.begin();
        journal_file
            .seek(SeekFrom::Start(start_offset))
            .map_err(FileOperationError::at(SEEK_JOURNAL, journal_path))?;
        let mut appended = Vec::new();
        journal_file
            .read_to_end(&mut appended)
            .map_err(FileOperationError::at(READ_JOURNAL, journal_path))?;
        tail.read_bytes(appended.len());

        drop(read);
        let decode = GateStep::RecordDecode.enter();
        let fold = RECORD_WORK.tail_records.begin();
        let (replay, complete_end) = start
            .replay_tail(&appended)
            .map_err(JournalError::at(journal_path))?;
        fold.applied(start_record_count, replay.record_count);
        drop(decode);
        let growth = u64::from(replay.end_offset) - start_offset;
        let interval_reached = growth >= self.interval.bytes
            || replay.record_count - start_record_count >= self.interval.records;
        let mut write_budget = replay_start.write_budget(growth, self.interval.maximum_write_ratio);
        if interval_reached
            && policy == CheckpointPolicy::BestEffort
            && matches!(write_budget, WriteBudget::Exceeded)
            && self.over_budget_refresh == OverBudgetRefresh::ForNamedHistory
            && self.drift_first_load(&mut journal_file, &metadata, &replay_start, &appended)
                == DriftFirstLoad::LeavesOutNamedHistory
        {
            write_budget = WriteBudget::Unlimited;
        }
        let required = policy == CheckpointPolicy::Required;
        let rebuild =
            required && growth > 0 && matches!(replay_start, ReplayStart::Beginning { .. });
        let refresh = interval_reached && !matches!(write_budget, WriteBudget::Exceeded);
        if rebuild || refresh {
            if journal_lock == JournalLock::Free {
                if required {
                    journal_file = lock_for_rebuild(journal_file, journal_path)?;
                } else if journal_file.try_lock().is_err() {
                    return Ok((replay, JournalReplaySource::new(journal_file, journal)));
                }
                journal_lock = JournalLock::Held;
            }
            if matches!(
                self.publication_decision(
                    journal_path,
                    journal,
                    &replay_start.into_observed_header()
                ),
                PublicationDecision::Write
            ) {
                let publication =
                    self.store(&replay, journal, &appended[..complete_end], write_budget);
                if required {
                    publication.map_err(FileOperationError::at(
                        "store the replay checkpoint",
                        self.path,
                    ))?;
                }
            }
            // Another writer can publish first. Check its result with the same reader.
            if required
                && !matches!(
                    self.load(&mut journal_file, journal, metadata.len()).1,
                    ReplayStart::Checkpoint { .. }
                )
            {
                return Err(FileOperationError::new(
                    "verify the replay checkpoint",
                    self.path,
                    io::Error::other("The checkpoint cannot resume journal replay."),
                )
                .into());
            }
        }
        if journal_lock == JournalLock::Held {
            journal_file
                .unlock()
                .map_err(FileOperationError::at("unlock the journal", journal_path))?;
        }
        Ok((replay, JournalReplaySource::new(journal_file, journal)))
    }

    /// Whether `appended`, the journal bytes after `replay_start`, makes a drift call load the
    /// state again, because a record names finished history that its first load leaves out.
    ///
    /// `DeferredReplay::into_drift_replay` with an empty worktree set answers this, as for a
    /// worktree without finished history. It decodes the checkpoint again, but not the lines of
    /// `HISTORY_PART`.
    fn drift_first_load(
        &self,
        journal_file: &mut File,
        metadata: &Metadata,
        replay_start: &ReplayStart,
        appended: &[u8],
    ) -> DriftFirstLoad {
        let _probe = RECORD_WORK.history_probe_us.start();
        let (Some(body), start) = self.open_parts(
            journal_file,
            JournalFileIdentity::from(metadata),
            metadata.len(),
        ) else {
            return DriftFirstLoad::NotKnown;
        };
        let (
            ReplayStart::Checkpoint { header, .. },
            ReplayStart::Checkpoint {
                header: replayed, ..
            },
        ) = (&start, replay_start)
        else {
            return DriftFirstLoad::NotKnown;
        };
        // Another writer can replace the checkpoint after this process loaded it.
        if header != replayed {
            return DriftFirstLoad::NotKnown;
        }
        let Some((replay, _)) = body.defer(header.end_offset).and_then(|deferred| {
            deferred
                .into_drift_replay(&BTreeSet::new(), appended, DriftReplayPurpose::HistoryProbe)
                .ok()
                .flatten()
        }) else {
            return DriftFirstLoad::NotKnown;
        };
        match replay.history_request() {
            HistoryRequest::Satisfied => DriftFirstLoad::Sufficient,
            HistoryRequest::Worktrees(_) | HistoryRequest::Complete => {
                DriftFirstLoad::LeavesOutNamedHistory
            },
        }
    }

    /// Read the reservation fold. An incursion in the tail needs every part.
    pub(super) fn replay_reservations(
        &self,
        journal_path: &Path,
    ) -> Result<(ReservationReplay, JournalReplaySource), JournalError> {
        if let Some((deferred, source)) = self.deferred_edit_start(journal_path)? {
            return Ok((deferred.into_reservation_replay(), source));
        }
        let (replay, source) = self.replay_journal(journal_path)?;
        Ok((ReservationReplay::from(replay), source))
    }

    /// Start an edit check from a current checkpoint. A later transaction can load the rest.
    pub(super) fn deferred_edit_start(
        &self,
        journal_path: &Path,
    ) -> Result<Option<(DeferredReplay, JournalReplaySource)>, JournalError> {
        let Some(start) = self.small_start(journal_path)? else {
            return Ok(None);
        };
        if start.appended.last().is_some_and(|byte| *byte != b'\n') {
            return Ok(None);
        }
        let Some(replay) = start.body.defer(start.end_offset) else {
            return Ok(None);
        };
        Ok(replay
            .extend(start.appended)
            .map_err(JournalError::at(journal_path))?
            .map(|replay| (replay, start.source)))
    }

    /// Read the state that one drift call needs, with the settled history of `worktrees`.
    pub(super) fn replay_for_drift(
        &self,
        journal_path: &Path,
        worktrees: &BTreeSet<WorktreeId>,
    ) -> Result<Option<(JournalReplay, JournalReplaySource)>, JournalError> {
        let Some(start) = self.small_start(journal_path)? else {
            return Ok(None);
        };
        let load = RECORD_WORK.small_load_us.start();
        let Some(replay) = start.body.defer(start.end_offset) else {
            return Ok(None);
        };
        Ok(replay
            .into_drift_replay(worktrees, &start.appended, DriftReplayPurpose::Load(load))
            .map_err(JournalError::at(journal_path))?
            .map(|(replay, _)| (replay, start.source)))
    }

    /// Open a current checkpoint, and refresh it first when that is due.
    ///
    /// The process that gets the journal lock does the refresh. The others continue with the
    /// longer tail.
    fn small_start(&self, journal_path: &Path) -> Result<Option<SmallStart>, JournalError> {
        self.prepare_load(journal_path)?;
        let start = self.read_small_start(journal_path)?;
        if !is_refresh_due(start.as_ref()) {
            return Ok(start);
        }
        let journal_file =
            File::open(journal_path).map_err(FileOperationError::at(OPEN_JOURNAL, journal_path))?;
        if journal_file.try_lock().is_err() {
            return Ok(start);
        }
        // Another process can complete the refresh before this process gets the lock.
        let current = self.read_small_start(journal_path)?;
        if !is_refresh_due(current.as_ref()) {
            return Ok(current);
        }
        self.replay_open_journal(
            journal_file,
            JournalLock::Held,
            journal_path,
            CheckpointPolicy::BestEffort,
        )?;
        self.read_small_start(journal_path)
    }

    /// Open a current checkpoint, and read the journal bytes after it.
    fn read_small_start(&self, journal_path: &Path) -> Result<Option<SmallStart>, JournalError> {
        let mut file =
            File::open(journal_path).map_err(FileOperationError::at(OPEN_JOURNAL, journal_path))?;
        let metadata = file
            .metadata()
            .map_err(FileOperationError::at(INSPECT_JOURNAL, journal_path))?;
        let identity = JournalFileIdentity::from(&metadata);
        let (body, start) = self.open_parts(&mut file, identity, metadata.len());
        let (Some(body), ReplayStart::Checkpoint { header, .. }) = (body, &start) else {
            return Ok(None);
        };
        let mut appended = Vec::new();
        let mut refresh = CheckpointRefresh::NotDue;
        if metadata.len() > u64::from(header.end_offset) {
            let tail = RECORD_WORK.tail_bytes.begin();
            file.seek(SeekFrom::Start(u64::from(header.end_offset)))
                .map_err(FileOperationError::at(SEEK_JOURNAL, journal_path))?;
            file.read_to_end(&mut appended)
                .map_err(FileOperationError::at(READ_JOURNAL, journal_path))?;
            tail.read_bytes(appended.len());
            if start
                .should_refresh(&appended, self.interval)
                .map_err(JournalError::at(journal_path))?
            {
                refresh = CheckpointRefresh::Due;
            }
        }
        Ok(Some(SmallStart {
            body,
            end_offset: header.end_offset,
            appended,
            source: JournalReplaySource::new(file, identity),
            refresh,
        }))
    }

    fn load(
        &self,
        journal_file: &mut File,
        journal: JournalFileIdentity,
        journal_length: u64,
    ) -> (JournalReplay, ReplayStart) {
        let (body, start) = self.open_parts(journal_file, journal, journal_length);
        if let (Some(body), ReplayStart::Checkpoint { header, .. }) = (body, &start)
            && let Some(replay) = body
                .defer(header.end_offset)
                .and_then(DeferredReplay::complete)
        {
            return (replay, start);
        }
        (
            JournalReplay::empty(),
            ReplayStart::Beginning {
                observed_header: start.into_observed_header(),
            },
        )
    }

    /// Check the header before reading any replay part.
    fn open_parts(
        &self,
        journal_file: &mut File,
        journal: JournalFileIdentity,
        journal_length: u64,
    ) -> (Option<CheckpointBody>, ReplayStart) {
        let absent = (
            None,
            ReplayStart::Beginning {
                observed_header: ObservedHeader::Absent,
            },
        );
        let Ok(file) = File::open(self.path) else {
            return absent;
        };
        let Ok(metadata) = file.metadata() else {
            return absent;
        };
        let mut reader = BufReader::new(file);
        let Ok(buffer) = reader.fill_buf() else {
            return absent;
        };
        let Some(header_end) = buffer.iter().position(|byte| *byte == b'\n') else {
            return absent;
        };
        let Ok(header) = serde_json::from_slice::<CheckpointHeader>(&buffer[..header_end]) else {
            return absent;
        };
        let header_length = header_end + 1;
        let total_length = header.part_lengths.iter().try_fold(
            u64::try_from(header_length).unwrap_or(u64::MAX),
            |total, part| total.checked_add(*part),
        );
        if header.fold_format_version != FOLD_FORMAT_VERSION
            || header.repo_instance_id != self.repo_instance_id
            || header.journal != journal
            || journal_length < u64::from(header.end_offset)
            || total_length != Some(metadata.len())
            || header.part_lengths[..HISTORY_PART].contains(&0)
            || !Self::last_record_matches(journal_file, &header)
        {
            return (
                None,
                ReplayStart::Beginning {
                    observed_header: ObservedHeader::Present(header),
                },
            );
        }
        RECORD_WORK.checkpoint_size(metadata.len());
        reader.consume(header_length);
        let body = CheckpointBody {
            reader,
            start: u64::try_from(header_length).unwrap_or(u64::MAX),
            lengths: header.part_lengths,
        };
        (
            Some(body),
            ReplayStart::Checkpoint {
                header,
                bytes: metadata.len(),
            },
        )
    }

    fn last_record_matches(journal_file: &mut File, header: &CheckpointHeader) -> bool {
        let last_record_offset = u64::from(header.last_record_offset);
        let length = u64::from(header.end_offset)
            .checked_sub(last_record_offset)
            .and_then(|length| usize::try_from(length).ok());
        let Some(length) = length else {
            return false;
        };
        let mut last_record = vec![0; length];
        journal_file
            .seek(SeekFrom::Start(last_record_offset))
            .is_ok()
            && journal_file.read_exact(&mut last_record).is_ok()
            && JournalFingerprint::EMPTY.continued(&last_record) == header.last_record_digest
    }

    /// Check the journal path and the published header while the writer holds the file lock.
    fn publication_decision(
        &self,
        journal_path: &Path,
        journal: JournalFileIdentity,
        observed_header: &ObservedHeader,
    ) -> PublicationDecision {
        let published_header = self.read_header();
        if fs::metadata(journal_path)
            .is_ok_and(|metadata| JournalFileIdentity::from(&metadata) == journal)
            && (published_header == ObservedHeader::Absent || published_header == *observed_header)
        {
            PublicationDecision::Write
        } else {
            PublicationDecision::Skip
        }
    }

    /// The header line of the published checkpoint file.
    fn read_header(&self) -> ObservedHeader {
        let Ok(file) = File::open(self.path) else {
            return ObservedHeader::Absent;
        };
        let mut reader = BufReader::new(file);
        let Ok(bytes) = reader.fill_buf() else {
            return ObservedHeader::Absent;
        };
        bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .and_then(|header_end| serde_json::from_slice(&bytes[..header_end]).ok())
            .map_or(ObservedHeader::Absent, ObservedHeader::Present)
    }

    /// Write `replay` as the checkpoint of the journal file `journal` describes, where `folded`
    /// holds complete records ending at the replay's end offset.
    ///
    /// The checkpoint follows that file through a rename, which keeps its device and inode.
    pub(super) fn store_for_journal_file(
        &self,
        replay: &JournalReplay,
        journal: &Metadata,
        folded: &[u8],
    ) -> io::Result<()> {
        self.encode(
            replay,
            JournalFileIdentity::from(journal),
            folded,
            WriteBudget::Unlimited,
        )?
        .map_or(Ok(()), |contents| self.publish(&contents))
    }

    /// Write `replay` as the checkpoint of the ledger, and mark the result for the Bash hook.
    fn store(
        &self,
        replay: &JournalReplay,
        journal: JournalFileIdentity,
        folded: &[u8],
        write_budget: WriteBudget,
    ) -> io::Result<()> {
        let Some(contents) = self.encode(replay, journal, folded, write_budget)? else {
            return Ok(());
        };
        let publication = self.publish(&contents);
        mark_store_result(self.path, &publication);
        publication
    }

    /// The checkpoint file of `replay` for the journal file `journal`, where `folded` holds the
    /// complete records the replay just folded, ending at its end offset.
    ///
    /// There is none without a folded record, or when the write is over `write_budget`.
    ///
    /// Refuses a replay that omits settled history, because the checkpoint would lose it.
    fn encode(
        &self,
        replay: &JournalReplay,
        journal: JournalFileIdentity,
        folded: &[u8],
        write_budget: WriteBudget,
    ) -> io::Result<Option<Vec<u8>>> {
        if matches!(replay.history, ReplayHistory::Drift(_)) {
            return Err(io::Error::other(
                "The replay omits the settled history of some worktrees.",
            ));
        }
        let Some((_, before_final_newline)) = folded.split_last() else {
            return Ok(None);
        };
        let last_record_start = before_final_newline
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        let last_record = &folded[last_record_start..];
        let last_record_length = u64::try_from(last_record.len()).map_err(io::Error::other)?;
        let (live, history) = match replay.reservations.as_ref() {
            Ok(reservations) => {
                let (live, settled) = reservations.checkpoint_parts();
                (
                    Ok(live),
                    HistoryParts::split(reservations, settled, &replay.coordination_events),
                )
            },
            Err(error) => (Err(error), HistoryParts::default()),
        };
        let mut history_part = Vec::new();
        let mut history_lines = Vec::new();
        for (worktree, settled_history) in &history.worktrees {
            history_lines.push(HistoryLine {
                worktree: *worktree,
                offset:   u64::try_from(history_part.len()).map_err(io::Error::other)?,
                length:   write_part(&mut history_part, settled_history)?,
                settled:  settled_history
                    .settled
                    .iter()
                    .map(|(position, reservation)| (reservation.id(), *position))
                    .collect(),
            });
        }
        let (claim_ids, ordering, coordination) =
            CheckpointCoordinationRecord::split(&replay.coordination_events);
        let core = CheckpointCore {
            replay: ReplayCore::from(replay),
            claim_ids,
            history: history_lines,
        };
        let mut body = Vec::new();
        let lengths = [
            write_part(&mut body, &core)?,
            write_part(&mut body, &live)?,
            write_part(&mut body, &history.dependencies)?,
            write_part(&mut body, &ordering)?,
            write_part(&mut body, &coordination)?,
            write_part(
                &mut body,
                &Maintenance {
                    superseded:       &replay.superseded,
                    finished_history: &replay.finished_history,
                },
            )?,
            u64::try_from(history_part.len()).map_err(io::Error::other)?,
        ];
        body.extend(history_part);
        let header = CheckpointHeader {
            fold_format_version: FOLD_FORMAT_VERSION,
            repo_instance_id: self.repo_instance_id,
            journal,
            end_offset: replay.end_offset,
            last_record_offset: JournalByteOffset::from(
                u64::from(replay.end_offset) - last_record_length,
            ),
            last_record_digest: JournalFingerprint::EMPTY.continued(last_record),
            part_lengths: lengths,
        };
        let mut contents = serde_json::to_vec(&header)?;
        contents.push(b'\n');
        if !write_budget
            .admits(u64::try_from(contents.len() + body.len()).map_err(io::Error::other)?)
        {
            return Ok(None);
        }
        contents.extend(body);
        Ok(Some(contents))
    }

    /// Replace the checkpoint file with `contents`.
    ///
    /// The sync comes before the rename. After a power loss, the checkpoint file is then the old
    /// one or the complete new one.
    fn publish(&self, contents: &[u8]) -> io::Result<()> {
        let mut temporary_path = self.path.as_os_str().to_owned();
        temporary_path.push(format!(".{}.tmp", Uuid::now_v7()));
        let mut temporary = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary_path)?;
        let publication = temporary.lock().and_then(|()| {
            (self.write_temporary)(&mut temporary, contents)?;
            temporary.sync_all()?;
            fs::rename(&temporary_path, self.path)
        });
        if publication.is_err() {
            std::mem::drop(fs::remove_file(&temporary_path));
        }
        publication
    }
}

/// Keep a marker file beside `checkpoint_path` while the last store is a failed one.
///
/// Without a checkpoint, each command replays the complete journal. A Bash hook that finds the
/// journal lock busy reads the marker and states the cause.
pub(super) fn mark_store_result(checkpoint_path: &Path, publication: &io::Result<()>) {
    let marker = checkpoint_path.with_file_name(REPLAY_CHECKPOINT_STORE_FAILURE_FILE_NAME);
    std::mem::drop(match publication {
        Ok(()) => remove(&marker),
        Err(_) => File::create(&marker).map(drop),
    });
}

fn is_refresh_due(start: Option<&SmallStart>) -> bool {
    start.is_some_and(|start| start.refresh == CheckpointRefresh::Due)
}

/// Wait for the lock of the process that replays the journal from byte 0. In a hook, the wait ends
/// at the limit of the process.
fn lock_for_rebuild(journal_file: File, journal_path: &Path) -> Result<File, JournalError> {
    PreparationWait::for_this_process()
        .lock_journal(journal_file)
        .and_then(|locked| match locked {
            FileLock::Locked(journal_file) => Ok(journal_file),
            FileLock::Busy => Err(ErrorKind::TimedOut.into()),
        })
        .map_err(|error| {
            FileOperationError::new(LOCK_JOURNAL_FOR_REBUILD, journal_path, error).into()
        })
}

fn journal_identity(
    journal_file: &File,
    journal_path: &Path,
) -> Result<JournalFileIdentity, JournalError> {
    let metadata = journal_file
        .metadata()
        .map_err(FileOperationError::at(INSPECT_JOURNAL, journal_path))?;
    Ok(JournalFileIdentity::from(&metadata))
}

fn write_part(contents: &mut Vec<u8>, part: &impl Serialize) -> io::Result<u64> {
    let start = contents.len();
    serde_json::to_writer(&mut *contents, part)?;
    contents.push(b'\n');
    u64::try_from(contents.len() - start).map_err(io::Error::other)
}

#[cfg(test)]
thread_local! {
    static CHECKPOINT_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CHECKPOINT_PART_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn count_checkpoint_decodes<Output>(action: impl FnOnce() -> Output) -> (Output, usize) {
    let before = CHECKPOINT_DECODES.get();
    let output = action();
    (output, CHECKPOINT_DECODES.get() - before)
}

#[cfg(test)]
pub(crate) fn count_checkpoint_part_decodes<Output>(
    action: impl FnOnce() -> Output,
) -> (Output, usize) {
    let before = CHECKPOINT_PART_DECODES.get();
    let output = action();
    (output, CHECKPOINT_PART_DECODES.get() - before)
}

impl ReplayStart {
    fn should_refresh(
        &self,
        appended: &[u8],
        interval: CheckpointInterval,
    ) -> Result<bool, JournalError> {
        let complete_end = appended
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        let growth = u64::try_from(complete_end).map_err(JournalError::too_large)?;
        let records = usize::try_from(interval.records).unwrap_or(usize::MAX);
        Ok(!matches!(
            self.write_budget(growth, interval.maximum_write_ratio),
            WriteBudget::Exceeded
        ) && (growth >= interval.bytes
            || appended[..complete_end]
                .split_inclusive(|byte| *byte == b'\n')
                .take(records)
                .count()
                >= records))
    }

    /// The bytes a refresh can write after the replay folds `growth` journal bytes past this start.
    const fn write_budget(&self, growth: u64, maximum_write_ratio: u64) -> WriteBudget {
        match self {
            Self::Checkpoint { bytes, .. } => {
                let limit = growth.saturating_mul(maximum_write_ratio);
                // The refresh writes the checkpoint again, with the appended records added.
                if *bytes <= limit.saturating_sub(growth) {
                    WriteBudget::Limited(limit)
                } else {
                    WriteBudget::Exceeded
                }
            },
            Self::Beginning { .. } => WriteBudget::Unlimited,
        }
    }

    /// The header a writer expects to find before it replaces the checkpoint file.
    const fn into_observed_header(self) -> ObservedHeader {
        match self {
            Self::Checkpoint { header, .. } => ObservedHeader::Present(header),
            Self::Beginning { observed_header } => observed_header,
        }
    }
}

impl WriteBudget {
    /// Whether a checkpoint of `bytes` fits this budget.
    const fn admits(self, bytes: u64) -> bool {
        match self {
            Self::Unlimited => true,
            Self::Limited(limit) => bytes <= limit,
            Self::Exceeded => false,
        }
    }
}

/// Delete the checkpoint at `path`, so the next replay starts from byte 0.
pub(super) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::error::Error;
    use std::fs;
    use std::fs::File;
    use std::fs::OpenOptions;
    use std::io;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Instant;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::CHECKPOINT_PART_DECODES;
    use super::CheckpointCore;
    use super::CheckpointHeader;
    use super::CheckpointInterval;
    use super::HistoryLine;
    use super::JournalFileIdentity;
    use super::OverBudgetRefresh;
    use super::PreparationWait;
    use super::ReplayCheckpoint;
    use super::ReplayStart;
    use super::SavedState;
    use super::WriteBudget;
    use crate::ids::EdgeId;
    use crate::ids::ProjectionGeneration;
    use crate::ids::RepoInstanceId;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger::IncursionIncidentId;
    use crate::ledger::constants::FOLD_FORMAT_VERSION;
    use crate::ledger::constants::HISTORY_PART;
    use crate::ledger::constants::JOURNAL_FILE_NAME;
    use crate::ledger::constants::REPLAY_CHECKPOINT_FILE_NAME;
    use crate::ledger::constants::REPLAY_CHECKPOINT_INTERVAL_BYTES;
    use crate::ledger::constants::REPLAY_CHECKPOINT_INTERVAL_RECORDS;
    use crate::ledger::constants::REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO;
    use crate::ledger::constants::REPLAY_CHECKPOINT_STORE_FAILURE_FILE_NAME;
    use crate::ledger::handle;
    use crate::ledger::journal;
    use crate::ledger::journal::HistoryRequest;
    use crate::ledger::journal::Journal;
    use crate::ledger::journal::JournalActor;
    use crate::ledger::journal::JournalEvent;
    use crate::ledger::journal::JournalOperation;
    use crate::ledger::journal::JournalReplay;
    use crate::ledger::test_support;
    use crate::reservation::LiveReservationFacts;
    use crate::reservation::ReservationReplayError;
    use crate::reservation::RetainedReservationSet;

    /// The audit records in the large checkpoint. The first refresh skips while the checkpoint
    /// is larger than `TEST_RECORD_INTERVAL * (ratio - 1)` appended records, and each record
    /// adds about one record of bytes to the checkpoint. Half again as many records keeps the
    /// first refresh over budget at every ratio from 4 to 256.
    const RETAINED_RECORDS: u64 =
        TEST_RECORD_INTERVAL * REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO * 3 / 2;
    const TEST_RECORD_INTERVAL: u64 = 4;
    const PREVIOUS_FOLD_FORMAT_VERSION: u32 = 3;
    const FOLD_FORMAT_VERSION_BEFORE_KEPT: u32 = 15;
    /// A scope revision digest for the `answer` record of the previous fold checkpoint.
    const PREVIOUS_FOLD_SCOPE_REVISION: &str =
        "abababababababababababababababababababababababababababababababab";
    /// The trunks of the two revalidations after the release in the previous fold checkpoint.
    const PREVIOUS_FOLD_SECOND_TRUNK: &str = "4444444444444444444444444444444444444444";
    const PREVIOUS_FOLD_THIRD_TRUNK: &str = "5555555555555555555555555555555555555555";
    /// The tip that replaces the checkpointed tip of the fold sequence.
    const REPLACEMENT_TIP: &str = "3333333333333333333333333333333333333333";

    /// An edit replay reads the core and live parts.
    const EDIT_PARTS: usize = 2;
    const CONCURRENT_STARTS: usize = 16;
    const LIVE_PART: usize = 1;
    const COORDINATION_PART: usize = 4;
    /// A drift replay reads the core, live, dependencies, and ordering parts.
    const DRIFT_PARTS: usize = COORDINATION_PART;
    const MAINTENANCE_PART: usize = 5;

    static REBUILD_WRITES: AtomicUsize = AtomicUsize::new(0);

    thread_local! {
        static TEMPORARY_BYTES_WRITTEN: Cell<u64> = const { Cell::new(0) };
    }

    /// Write `contents` to the temporary checkpoint file and count the writes of all threads.
    fn counting_rebuild_write(file: &mut File, contents: &[u8]) -> io::Result<()> {
        REBUILD_WRITES.fetch_add(1, Ordering::SeqCst);
        file.write_all(contents)
    }

    /// The claim ID of a claim record.
    fn claimed_id(event: &JournalEvent) -> Result<ReservationId, Box<dyn Error>> {
        match event.operation {
            JournalOperation::Claim { reservation_id, .. } => Ok(reservation_id),
            _ => Err("expected a claim".into()),
        }
    }

    /// Write `contents` to the temporary checkpoint file and count the bytes written.
    fn counting_write(file: &mut File, contents: &[u8]) -> io::Result<()> {
        file.write_all(contents)?;
        let written = u64::try_from(contents.len()).map_err(io::Error::other)?;
        TEMPORARY_BYTES_WRITTEN.with(|bytes| bytes.set(bytes.get() + written));
        Ok(())
    }

    #[test]
    fn a_replay_resumed_from_a_checkpoint_equals_a_whole_journal_replay()
    -> Result<(), Box<dyn Error>> {
        let (events, _) = journal::round_trip_sequence_events()?;
        for checkpointed_records in 1..=events.len() {
            let fixture = CheckpointFixture::new()?;
            let (checkpointed, appended) = events.split_at(checkpointed_records);
            fixture.journal.append_events(checkpointed)?;
            let checkpointed_replay = fixture.write_checkpoint()?;
            fixture.journal.append_events(appended)?;
            fixture.append_incomplete_record()?;

            assert_eq!(
                fixture.load(&fixture.kept_checkpoint())?,
                Some(checkpointed_replay),
                "the replays below resume from the checkpoint"
            );
            fixture.assert_replays_equal_whole_journal_replays(&fixture.kept_checkpoint())?;
        }
        Ok(())
    }

    #[test]
    fn edit_preparation_defers_incidents_and_completes_from_its_open_checkpoint()
    -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let (events, rejected) = journal::round_trip_sequence_events()?;
        fixture.journal.append_events(&events[..rejected])?;
        let whole = fixture.write_checkpoint()?;
        assert!(
            whole
                .reservations
                .as_ref()
                .map_err(ToString::to_string)?
                .incursion_incidents()
                .next()
                .is_some()
        );

        let decodes_before = CHECKPOINT_PART_DECODES.get();
        let (deferred, _) = fixture
            .checkpoint()
            .deferred_edit_start(&fixture.journal_path)?
            .ok_or("expected a deferred replay")?;
        assert_eq!(
            deferred.reservation_replay().reservations,
            super::ReservationReplay::from(whole.clone()).reservations
        );
        assert_eq!(CHECKPOINT_PART_DECODES.get() - decodes_before, 2);

        let bypass = test_support::first_bypass(&events[..rejected]);
        let appended = JournalEvent::for_operation(
            bypass.actor.clone(),
            handle::next_projection_generation(whole.generation, fixture.directory.path())?,
            bypass.operation.clone(),
        );
        fixture.journal.append(&appended)?;
        let replacement = fixture.write_checkpoint()?;
        assert_eq!(fixture.header()?.end_offset, replacement.end_offset);
        assert_ne!(replacement.coordination_events, whole.coordination_events);
        assert_eq!(
            deferred.complete(),
            Some(whole),
            "completion must read the original checkpoint"
        );
        Ok(())
    }

    #[test]
    fn a_reservation_replay_matches_whole_replay_after_an_append() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let (events, _) = journal::round_trip_sequence_events()?;
        let resolution = events
            .iter()
            .position(|event| matches!(event.operation, JournalOperation::ResolveIncursion { .. }))
            .ok_or("expected an incident resolution")?;
        let release = events
            .iter()
            .position(|event| matches!(event.operation, JournalOperation::Release { .. }))
            .ok_or("expected a release")?;
        fixture.journal.append_events(&events[..release])?;
        fixture.write_checkpoint()?;
        fixture.journal.append(&events[release])?;
        fixture.assert_reservation_replay_parts(2)?;
        let decodes_before = CHECKPOINT_PART_DECODES.get();
        let (deferred, _) = fixture
            .checkpoint()
            .deferred_edit_start(&fixture.journal_path)?
            .ok_or("an ordinary tail can defer the other checkpoint parts")?;
        assert_eq!(CHECKPOINT_PART_DECODES.get() - decodes_before, 2);
        let whole = Journal::replay_read_only(&fixture.journal_path)?;
        assert_eq!(
            deferred.reservation_replay().core,
            super::ReplayCore::from(&whole)
        );
        assert_eq!(
            deferred.reservation_replay().reservations,
            super::ReservationReplay::from(whole.clone()).reservations,
            "deferred facts must include the release before completion"
        );
        assert_eq!(deferred.complete(), Some(whole));

        fixture
            .journal
            .append_events(&events[release + 1..resolution])?;
        fixture.write_checkpoint()?;
        fixture.journal.append(&events[resolution])?;
        fixture.append_incomplete_record()?;
        let history_lines = fixture.history_lines()?.len();
        fixture.assert_reservation_replay_parts(HISTORY_PART + history_lines)?;
        Ok(())
    }

    #[test]
    fn a_checkpoint_rewritten_after_every_append_keeps_replays_equal_to_whole_journal_replays()
    -> Result<(), Box<dyn Error>> {
        let events = journal::fold_sequence_events()?;
        let fixture = CheckpointFixture::new()?;
        for (appended_records, event) in events.iter().enumerate() {
            assert_eq!(
                fixture.load(&fixture.rewritten_checkpoint())?.is_some(),
                appended_records > 0,
                "every replay after the first resumes from the checkpoint"
            );
            fixture.journal.append(event)?;
            let replay = fixture
                .assert_replays_equal_whole_journal_replays(&fixture.rewritten_checkpoint())?;
            assert_eq!(fixture.header()?.end_offset, replay.end_offset);
        }
        Ok(())
    }

    #[test]
    fn valid_checkpoint_replays_only_the_tail() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let events = journal::fold_sequence_events()?;
        let (prefix, tail) = events.split_at(events.len() / 2);
        fixture.journal.append_events(prefix)?;
        let saved = fixture.write_checkpoint()?;
        fixture.journal.append_events(tail)?;
        let before = CHECKPOINT_PART_DECODES.get();
        let (actual, _) = fixture
            .kept_checkpoint()
            .replay_journal(&fixture.journal_path)?;
        assert!(CHECKPOINT_PART_DECODES.get() > before);
        assert_eq!(actual, Journal::replay_read_only(&fixture.journal_path)?);
        assert_eq!(fixture.load(&fixture.checkpoint())?, Some(saved));
        Ok(())
    }

    #[test]
    fn a_loaded_checkpoint_keeps_the_replaced_protected_tips() -> Result<(), Box<dyn Error>> {
        let mut events = journal::fold_sequence_events()?;
        let (checkpoint, reservation_id, replaced_tip) = events
            .iter()
            .enumerate()
            .find_map(|(index, event)| match &event.operation {
                JournalOperation::Checkpoint {
                    reservation_id,
                    protected_tip,
                    ..
                } => Some((index, *reservation_id, protected_tip.clone())),
                _ => None,
            })
            .ok_or("expected a checkpoint")?;
        events.truncate(checkpoint + 1);
        let actor = events[checkpoint].actor.clone();
        let fixture = CheckpointFixture::new()?;
        fixture.journal.append_events(&events)?;
        fixture.append_operation(
            &actor,
            serde_json::from_value(json!({
                "op": "resnapshot",
                "reservation_id": reservation_id,
                "snapshot": {
                    "stage": "outstanding",
                    "protected_tip": REPLACEMENT_TIP,
                    "trunk_oid": replaced_tip,
                },
            }))?,
        )?;
        fixture.write_checkpoint()?;

        let loaded = fixture
            .load(&fixture.kept_checkpoint())?
            .ok_or("expected the checkpoint to load")?;

        assert_eq!(
            loaded
                .reservations?
                .reservation(reservation_id)?
                .replaced_protected_tips(),
            [replaced_tip]
        );
        Ok(())
    }

    fn assert_rebuilt_once(invalidation: Invalidation) -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::fold_sequence_events()?)?;
        fixture.write_checkpoint()?;
        fixture.invalidate(invalidation)?;
        let expected = Journal::replay_read_only(&fixture.journal_path)?;
        let checkpoint = fixture.rewritten_checkpoint();
        assert_eq!(fixture.load(&checkpoint)?, None);
        assert_eq!(
            checkpoint.replay_journal(&fixture.journal_path)?.0,
            expected
        );
        assert_eq!(fixture.load(&checkpoint)?.as_ref(), Some(&expected));
        let published = File::open(&fixture.checkpoint_path)?;
        assert_eq!(
            checkpoint.replay_journal(&fixture.journal_path)?.0,
            expected
        );
        assert_eq!(
            JournalFileIdentity::from(&published.metadata()?),
            JournalFileIdentity::from(&fs::metadata(&fixture.checkpoint_path)?)
        );
        Ok(())
    }

    #[test]
    fn missing_checkpoint_rebuilds_once() -> Result<(), Box<dyn Error>> {
        assert_rebuilt_once(Invalidation::Missing)
    }

    #[test]
    fn corrupt_checkpoint_rebuilds_once() -> Result<(), Box<dyn Error>> {
        assert_rebuilt_once(Invalidation::Unparsable)
    }

    #[test]
    fn shorter_journal_rebuilds_checkpoint_once() -> Result<(), Box<dyn Error>> {
        assert_rebuilt_once(Invalidation::JournalShortened)
    }

    #[test]
    fn changed_fold_format_rebuilds_checkpoint_once() -> Result<(), Box<dyn Error>> {
        assert_rebuilt_once(Invalidation::FoldFormatVersion)
    }

    #[test]
    fn a_checkpoint_that_no_longer_describes_the_journal_is_ignored() -> Result<(), Box<dyn Error>>
    {
        let events = journal::fold_sequence_events()?;
        let (checkpointed, appended) = events.split_at(events.len() / 2);
        for invalidation in [
            Invalidation::Missing,
            Invalidation::Unparsable,
            Invalidation::FoldFormatVersion,
            Invalidation::OtherRepository,
            Invalidation::JournalReplacedByCopy,
            Invalidation::JournalShortened,
            Invalidation::LastRecordRewritten,
        ] {
            let fixture = CheckpointFixture::new()?;
            fixture.journal.append_events(checkpointed)?;
            fixture.write_checkpoint()?;
            fixture.journal.append_events(appended)?;
            assert!(fixture.load(&fixture.kept_checkpoint())?.is_some());

            let checkpoint = fixture.invalidate(invalidation)?;
            assert_eq!(fixture.load(&checkpoint)?, None, "{invalidation:?}");
            fixture.assert_replays_equal_whole_journal_replays(&checkpoint)?;
        }
        Ok(())
    }

    #[test]
    fn the_gate_replay_keeps_unreleased_reservations_only() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let (events, _) = previous_fold_events()?;
        fixture.journal.append_events(&events)?;
        let whole = fixture.write_checkpoint()?;
        let whole = whole.reservations?;
        assert!(whole.iter().any(|reservation| matches!(
            reservation.lifecycle(),
            crate::reservation::ReservationLifecycle::Released { .. }
        )));
        assert!(LiveReservationFacts::try_from(whole.checkpoint().clone()).is_err());
        fixture.assert_reservation_replay_parts(2)?;
        let claim = events.first().ok_or("expected a claim")?;
        fixture.append_claim(claim, ReservationId::new())?;
        fixture.assert_reservation_replay_parts(2)?;
        let (live, _) = fixture
            .kept_checkpoint()
            .replay_reservations(&fixture.journal_path)?;
        assert!(
            live.into_reservations()?
                .iter()
                .all(|reservation| !matches!(
                    reservation.lifecycle(),
                    crate::reservation::ReservationLifecycle::Released { .. }
                ))
        );
        Ok(())
    }

    #[test]
    fn a_tail_claim_cannot_reuse_a_settled_id() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let (events, released_id) = previous_fold_events()?;
        let released_id: ReservationId = serde_json::from_value(released_id)?;
        fixture.journal.append_events(&events)?;
        fixture.write_checkpoint()?;
        fixture.append_claim(events.first().ok_or("expected a claim")?, released_id)?;

        let checkpoint = fixture.kept_checkpoint();
        assert!(
            checkpoint
                .deferred_edit_start(&fixture.journal_path)?
                .is_none()
        );
        let (partial, _) = checkpoint.replay_reservations(&fixture.journal_path)?;
        let whole = Journal::replay_read_only(&fixture.journal_path)?;
        assert_eq!(
            whole.reservations,
            Err(ReservationReplayError::DuplicateClaim(released_id))
        );
        assert_eq!(
            partial.reservations,
            super::ReservationReplay::from(whole).reservations
        );
        Ok(())
    }

    #[test]
    fn settled_evidence_in_the_tail_requires_complete_replay() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let (events, released_id) = previous_fold_events()?;
        let released_id: ReservationId = serde_json::from_value(released_id)?;
        let release = events
            .iter()
            .position(|event| matches!(
                event.operation,
                JournalOperation::Release { reservation_id, .. } if reservation_id == released_id
            ))
            .ok_or("expected a settled reservation")?;
        let first_revalidation = release + 1;
        assert!(matches!(
            events[first_revalidation].operation,
            JournalOperation::EvidenceRevalidated { reservation_id, .. }
                if reservation_id == released_id
        ));
        let (prefix, tail) = events.split_at(first_revalidation);
        fixture.journal.append_events(prefix)?;
        let before = fixture.write_checkpoint()?.reservations?;
        let reservation = before.reservation(released_id)?;
        assert!(matches!(
            reservation.lifecycle(),
            crate::reservation::ReservationLifecycle::Released { .. }
        ));
        fixture.journal.append_events(tail)?;

        let checkpoint = fixture.kept_checkpoint();
        assert!(
            checkpoint
                .deferred_edit_start(&fixture.journal_path)?
                .is_none(),
            "settled evidence must go to complete replay before scoped validation"
        );
        let replay =
            fixture.assert_replays_equal_whole_journal_replays(&fixture.rewritten_checkpoint())?;
        let after = replay.reservations?;
        let updated = after.reservation(released_id)?;
        assert_ne!(reservation, updated);
        Ok(())
    }

    #[test]
    fn ordering_claims_require_exactly_one_id_each() -> Result<(), Box<dyn Error>> {
        let events = journal::fold_sequence_events()?;
        for expected_extra in [-1_i8, 1] {
            let fixture = CheckpointFixture::new()?;
            fixture.journal.append_events(&events)?;
            fixture.write_checkpoint()?;
            fixture.edit_core(|core| {
                let ids = core["claim_ids"]
                    .as_array_mut()
                    .ok_or("expected claim IDs")?;
                if expected_extra < 0 {
                    ids.pop().ok_or("expected a claim ID")?;
                } else {
                    ids.push(serde_json::to_value(ReservationId::new())?);
                }
                Ok(())
            })?;
            let checkpoint = fixture.kept_checkpoint();
            let (mut deferred, _) = checkpoint
                .deferred_edit_start(&fixture.journal_path)?
                .ok_or("expected the live reservation parts to be readable")?;
            assert!(deferred.read_ordering_graph().is_none());
            assert!(deferred.complete().is_none());
        }
        Ok(())
    }

    #[test]
    fn ordering_cycle_checkpoint_uses_releases_in_the_tail() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let mut events = crate::edge::released_cycle_events()?;
        let mut later = events[0].clone();
        if let JournalOperation::Claim { reservation_id, .. } = &mut later.operation {
            *reservation_id = ReservationId::new();
        }
        events.push(later);
        let mut observed = events[0].clone();
        let JournalOperation::Claim { reservation_id, .. } = &observed.operation else {
            return Err("expected the first claim".into());
        };
        observed.operation = serde_json::from_value(json!({
            "op": "merge_extent_observed", "reservation_id": reservation_id,
            "run_status": "editing", "extent": {"status":"empty","key":{
                "trunk":"1111111111111111111111111111111111111111",
                "head":"2222222222222222222222222222222222222222",
                "working_tree":{"tracked_paths":[],"untracked_paths":[]}}}
        }))?;
        events.push(observed);
        let repository = events[0].actor.repository;
        for (index, event) in events.iter_mut().enumerate() {
            event.actor.repository = repository;
            *event = JournalEvent::for_operation(
                event.actor.clone(),
                ProjectionGeneration::from(u64::try_from(index)? + 1),
                event.operation.clone(),
            );
        }
        fixture.journal.append_events(&events[..2])?;
        fixture.write_checkpoint()?;
        fixture.journal.append_events(&events[2..])?;
        let read_graph = || -> Result<_, Box<dyn Error>> {
            let (mut deferred, _) = fixture
                .kept_checkpoint()
                .deferred_edit_start(&fixture.journal_path)?
                .ok_or("expected deferred replay")?;
            Ok(deferred
                .read_ordering_graph()
                .ok_or("missing ordering records")??)
        };
        let from_tail = read_graph()?;
        let whole = fixture.write_checkpoint()?;
        assert_eq!(
            from_tail,
            crate::edge::OrderingGraph::replay(
                &whole.coordination_events,
                whole.reservations?.checkpoint()
            )?
        );
        assert_eq!(from_tail.edge_count(), 3);
        assert_eq!(from_tail, read_graph()?);
        Ok(())
    }

    #[test]
    fn scoped_ordering_replay_skips_the_other_coordination_records() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let events = journal::fold_sequence_events()?;
        let [first, second, ..] = events.as_slice() else {
            return Err("expected two claims".into());
        };
        let (
            JournalOperation::Claim {
                reservation_id: predecessor,
                scopes,
                ..
            },
            JournalOperation::Claim {
                reservation_id: successor,
                ..
            },
        ) = (&first.operation, &second.operation)
        else {
            return Err("expected two claims".into());
        };
        let bypass = test_support::first_bypass(&events);
        let ordering = JournalEvent::for_operation(
            second.actor.clone(),
            handle::next_projection_generation(
                bypass.projection_generation(),
                fixture.directory.path(),
            )?,
            JournalOperation::Sequence {
                predecessor: *predecessor,
                successor:   *successor,
                edge_id:     crate::ids::EdgeId::new(),
                scopes:      scopes.clone(),
                reason:      "The predecessor must integrate first.".parse()?,
            },
        );
        fixture.journal.append_events(&[
            first.clone(),
            second.clone(),
            bypass.clone(),
            ordering,
        ])?;
        let whole = fixture.write_checkpoint()?;
        fixture.corrupt_body_at(fixture.part_start(COORDINATION_PART)?)?;

        let (mut deferred, _) = fixture
            .checkpoint()
            .deferred_edit_start(&fixture.journal_path)?
            .ok_or("expected the reservation parts to remain readable")?;
        assert_eq!(
            deferred
                .read_ordering_graph()
                .ok_or("expected a readable ordering part")??,
            crate::edge::OrderingGraph::replay(
                &whole.coordination_events,
                whole.reservations?.checkpoint()
            )?
        );
        assert!(deferred.complete().is_none());
        Ok(())
    }

    #[test]
    fn an_unsplit_checkpoint_is_rebuilt() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let events = journal::fold_sequence_events()?;
        fixture.journal.append_events(&events)?;
        let whole = fixture.write_checkpoint()?;
        let reservations = whole.reservations.as_ref();
        let incidents = reservations.as_ref().map_or_else(
            |_| Vec::new(),
            |set| set.incursion_incidents().collect::<Vec<_>>(),
        );
        let mut body = Vec::new();
        let lengths = [
            super::write_part(&mut body, &super::ReplayCore::from(&whole))?,
            super::write_part(
                &mut body,
                &reservations.map(RetainedReservationSet::checkpoint),
            )?,
            super::write_part(&mut body, &incidents)?,
            super::write_part(&mut body, &whole.coordination_events)?,
            super::write_part(
                &mut body,
                &super::Maintenance {
                    superseded:       &whole.superseded,
                    finished_history: &whole.finished_history,
                },
            )?,
        ];
        let mut header = serde_json::to_value(fixture.header()?)?;
        header["fold_format_version"] = json!(5);
        header["part_lengths"] = json!(lengths);
        let mut bytes = serde_json::to_vec(&header)?;
        bytes.push(b'\n');
        bytes.extend(body);
        std::fs::write(fixture.checkpoint().path, bytes)?;

        assert_eq!(fixture.load(&fixture.kept_checkpoint())?, None);
        assert_eq!(
            fixture.assert_replays_equal_whole_journal_replays(&fixture.rewritten_checkpoint())?,
            whole
        );
        assert_eq!(fixture.header()?.fold_format_version, FOLD_FORMAT_VERSION);
        Ok(())
    }

    #[test]
    fn a_checkpoint_without_claim_ids_is_rebuilt() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::fold_sequence_events()?)?;
        let whole = fixture.write_checkpoint()?;
        fixture.edit_core(|core| {
            core.as_object_mut()
                .ok_or("expected a checkpoint core object")?
                .remove("claim_ids")
                .ok_or("expected a claim_ids field")?;
            Ok(())
        })?;

        assert_eq!(fixture.header()?.fold_format_version, FOLD_FORMAT_VERSION);
        assert!(
            fixture
                .kept_checkpoint()
                .deferred_edit_start(&fixture.journal_path)?
                .is_none(),
            "the partial reader must reject a core without claim IDs"
        );
        assert_eq!(fixture.load(&fixture.kept_checkpoint())?, None);
        assert_eq!(
            fixture.assert_replays_equal_whole_journal_replays(&fixture.rewritten_checkpoint())?,
            whole
        );
        assert_eq!(fixture.header()?.fold_format_version, FOLD_FORMAT_VERSION);
        assert_eq!(fixture.load(&fixture.kept_checkpoint())?, Some(whole));
        Ok(())
    }

    /// Version 3 keeps the proof commits and full answer records. Replay starts at byte 0 and
    /// replaces the checkpoint with one that matches a whole-journal replay.
    #[test]
    fn a_checkpoint_of_the_previous_fold_rebuilds_from_the_journal() -> Result<(), Box<dyn Error>> {
        assert_ne!(FOLD_FORMAT_VERSION, PREVIOUS_FOLD_FORMAT_VERSION);
        let fixture = CheckpointFixture::new()?;
        let (events, released_id) = previous_fold_events()?;
        fixture.journal.append_events(&events)?;
        let current = fixture.write_checkpoint()?;
        let previous_fold_replay = previous_fold_checkpoint(&fixture, &released_id)?;
        assert_ne!(
            previous_fold_replay,
            serde_json::to_value(&current)?,
            "the previous fold keeps content the current fold does not"
        );
        assert_checkpoint_rebuilds_from_journal(&fixture, current)
    }

    #[test]
    fn a_checkpoint_before_kept_rebuilds_from_the_journal() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::fold_sequence_events()?)?;
        let current = fixture.write_checkpoint()?;
        assert!(fixture.load(&fixture.kept_checkpoint())?.is_some());
        rewrite_fold_version(&fixture, FOLD_FORMAT_VERSION_BEFORE_KEPT, |_| Ok(()))?;
        assert_checkpoint_rebuilds_from_journal(&fixture, current)
    }

    fn assert_checkpoint_rebuilds_from_journal(
        fixture: &CheckpointFixture,
        current: JournalReplay,
    ) -> Result<(), Box<dyn Error>> {
        assert_eq!(fixture.load(&fixture.kept_checkpoint())?, None);
        let rebuilt =
            fixture.assert_replays_equal_whole_journal_replays(&fixture.rewritten_checkpoint())?;
        assert_eq!(rebuilt, current);
        assert_eq!(fixture.header()?.fold_format_version, FOLD_FORMAT_VERSION);
        assert_eq!(fixture.load(&fixture.kept_checkpoint())?, Some(current));
        Ok(())
    }

    /// The fold sequence up to its release, then two `ProtectedTipAncestor` revalidations of the
    /// released reservation and one `answer` record. Also returns the released reservation id.
    fn previous_fold_events() -> Result<(Vec<JournalEvent>, Value), Box<dyn Error>> {
        let mut events = journal::fold_sequence_events()?;
        let release_index = events
            .iter()
            .position(|event| matches!(event.operation, JournalOperation::Release { .. }))
            .ok_or("the fold sequence should release a reservation")?;
        events.truncate(release_index + 1);
        let release = events[release_index].clone();
        let released_id = serde_json::to_value(&release.operation)?["reservation_id"].clone();
        let operations = [PREVIOUS_FOLD_SECOND_TRUNK, PREVIOUS_FOLD_THIRD_TRUNK]
            .into_iter()
            .map(|trunk_oid| {
                json!({
                    "op": "evidence_revalidated",
                    "reservation_id": released_id,
                    "status": {
                        "status": "integrated",
                        "trunk_oid": trunk_oid,
                        "proof": "protected_tip_ancestor"
                    },
                    "edit_blocking_status": "clear",
                })
            })
            .chain(std::iter::once(json!({
                "op": "answer",
                "scopes": [{"path": "src", "kind": "tree"}],
                "authorizations": [previous_fold_defer(&released_id)],
            })));
        for (operation, projection_generation) in
            operations.zip(u64::from(release.projection_generation) + 1..)
        {
            let mut event = test_support::copies_with_new_event_ids(&release, 1)
                .pop()
                .ok_or("one copy of the release")?;
            event.operation = serde_json::from_value(operation)?;
            event.projection_generation = ProjectionGeneration::from(projection_generation);
            events.push(event);
        }
        Ok((events, released_id))
    }

    /// A `defer` answer to `holder` over the `src` tree.
    fn previous_fold_defer(holder: &Value) -> Value {
        json!({
            "kind": "defer",
            "overlaps": [{
                "reservation_id": holder,
                "scope_revision": PREVIOUS_FOLD_SCOPE_REVISION,
                "scopes": [{"path": "src", "kind": "tree"}],
            }],
            "blocker": holder,
            "reason": "decide the order later",
        })
    }

    fn rewrite_fold_version(
        fixture: &CheckpointFixture,
        version: u32,
        edit_body: impl FnOnce(&mut Vec<u8>) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        let contents = fs::read(&fixture.checkpoint_path)?;
        let header_end = contents
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or("the checkpoint should hold a header line")?;
        let mut header = serde_json::from_slice::<CheckpointHeader>(&contents[..header_end])?;
        header.fold_format_version = version;
        let mut body = contents[header_end + 1..].to_vec();
        edit_body(&mut body)?;
        let mut rewritten = serde_json::to_vec(&header)?;
        rewritten.push(b'\n');
        rewritten.extend(body);
        fs::write(&fixture.checkpoint_path, rewritten)?;
        Ok(())
    }

    /// Write a version-3 checkpoint with all proof commits and full answer records.
    /// Return its replay line.
    fn previous_fold_checkpoint(
        fixture: &CheckpointFixture,
        released_id: &Value,
    ) -> Result<Value, Box<dyn Error>> {
        let mut replay = serde_json::to_value(Journal::replay_read_only(&fixture.journal_path)?)?;
        let retained = &mut replay["reservations"]["Ok"];
        let released = retained["reservations"]
            .as_array_mut()
            .and_then(|reservations| {
                reservations
                    .iter_mut()
                    .find(|reservation| reservation["id"] == *released_id)
            })
            .ok_or("the checkpoint should hold the released reservation")?;
        let target_proof_commits = released["target_proof_commits"]
            .as_array_mut()
            .filter(|commits| !commits.is_empty())
            .ok_or("the checkpoint should hold the proof recorded before release")?;
        target_proof_commits.extend(
            [PREVIOUS_FOLD_SECOND_TRUNK, PREVIOUS_FOLD_THIRD_TRUNK]
                .map(|trunk_oid| json!(trunk_oid)),
        );
        for answer_record in retained["answer_records"]
            .as_array_mut()
            .ok_or("the checkpoint should hold answer records")?
        {
            *answer_record = json!({
                "worktree": answer_record["worktree"].clone(),
                "authorizations": [previous_fold_defer(released_id)],
            });
        }
        rewrite_fold_version(fixture, PREVIOUS_FOLD_FORMAT_VERSION, |body| {
            *body = serde_json::to_vec(&replay)?;
            body.push(b'\n');
            Ok(())
        })?;
        Ok(replay)
    }

    #[test]
    fn a_version_four_checkpoint_rebuilds_from_the_journal() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::fold_sequence_events()?)?;
        let current = fixture.write_checkpoint()?;
        let mut header = serde_json::to_value(fixture.header()?)?;
        header["fold_format_version"] = json!(4);
        header
            .as_object_mut()
            .ok_or("expected checkpoint header")?
            .remove("part_lengths");
        let previous = format!("{header}\n{}\n", serde_json::to_string(&current)?);
        fs::write(&fixture.checkpoint_path, previous)?;

        assert_eq!(fixture.load(&fixture.kept_checkpoint())?, None);
        assert_eq!(
            fixture
                .rewritten_checkpoint()
                .replay_journal(&fixture.journal_path)?
                .0,
            current
        );
        assert_eq!(fixture.header()?.fold_format_version, FOLD_FORMAT_VERSION);
        assert_eq!(fixture.load(&fixture.kept_checkpoint())?, Some(current));
        Ok(())
    }

    #[test]
    fn a_replay_rewrites_the_checkpoint_once_it_folds_the_record_interval()
    -> Result<(), Box<dyn Error>> {
        let events = journal::fold_sequence_events()?;
        let smallest = events
            .iter()
            .min_by_key(|event| serde_json::to_vec(event).map_or(usize::MAX, |record| record.len()))
            .ok_or("the fold sequence should hold records")?;
        let interval = usize::try_from(REPLAY_CHECKPOINT_INTERVAL_RECORDS)?;
        let fixture = CheckpointFixture::new()?;

        fixture
            .journal
            .append_events(&test_support::copies_with_new_event_ids(
                smallest,
                interval - 1,
            ))?;
        fixture.replay()?;
        assert!(!fixture.checkpoint_path.exists());

        fixture
            .journal
            .append_events(&test_support::copies_with_new_event_ids(smallest, 1))?;
        let checkpointed = fixture.replay()?;
        assert!(
            u64::from(checkpointed.end_offset) < REPLAY_CHECKPOINT_INTERVAL_BYTES,
            "the record interval is reached before the byte interval"
        );
        assert_eq!(fixture.header()?.end_offset, checkpointed.end_offset);

        fixture
            .journal
            .append_events(&test_support::copies_with_new_event_ids(
                smallest,
                interval - 1,
            ))?;
        fixture.replay()?;
        assert_eq!(
            fixture.header()?.end_offset,
            checkpointed.end_offset,
            "records count from the loaded checkpoint"
        );

        fixture
            .journal
            .append_events(&test_support::copies_with_new_event_ids(smallest, 1))?;
        let rewritten = fixture.replay()?;
        assert_eq!(fixture.header()?.end_offset, rewritten.end_offset);
        assert_eq!(
            fs::read_dir(fixture.directory.path())?.count(),
            2,
            "only the journal and the checkpoint remain"
        );
        Ok(())
    }

    #[test]
    fn a_replay_rewrites_the_checkpoint_once_it_folds_the_byte_interval()
    -> Result<(), Box<dyn Error>> {
        let events = journal::fold_sequence_events()?;
        let largest = events
            .iter()
            .max_by_key(|event| serde_json::to_vec(event).map_or(0, |record| record.len()))
            .ok_or("the fold sequence should hold records")?;
        let record_length = u64::try_from(serde_json::to_vec(largest)?.len() + 1)?;
        let records_to_interval = REPLAY_CHECKPOINT_INTERVAL_BYTES.div_ceil(record_length);
        assert!(
            records_to_interval < REPLAY_CHECKPOINT_INTERVAL_RECORDS,
            "the byte interval is reached before the record interval"
        );
        let fixture = CheckpointFixture::new()?;

        fixture
            .journal
            .append_events(&test_support::copies_with_new_event_ids(
                largest,
                usize::try_from(records_to_interval - 1)?,
            ))?;
        fixture.replay()?;
        assert!(!fixture.checkpoint_path.exists());

        fixture
            .journal
            .append_events(&test_support::copies_with_new_event_ids(largest, 1))?;
        let checkpointed = fixture.replay()?;
        assert_eq!(fixture.header()?.end_offset, checkpointed.end_offset);
        Ok(())
    }

    #[test]
    fn a_large_checkpoint_limits_bytes_written_per_appended_record() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let events = journal::fold_sequence_events()?;
        let event = test_support::first_bypass(&events);
        append_audit_records(&fixture, event, 0, RETAINED_RECORDS)?;
        let initial = fixture.write_checkpoint()?;
        let initial_bytes = fs::metadata(&fixture.checkpoint_path)?.len();
        let checkpoint = ReplayCheckpoint {
            interval: CheckpointInterval {
                records: TEST_RECORD_INTERVAL,
                ..fixture.checkpoint().interval
            },
            write_temporary: counting_write,
            ..fixture.checkpoint()
        };

        TEMPORARY_BYTES_WRITTEN.with(|bytes| bytes.set(0));
        append_audit_records(&fixture, event, initial.record_count, TEST_RECORD_INTERVAL)?;
        let skipped =
            Journal::replay_read_only_from_checkpoint(&fixture.journal_path, &checkpoint)?;
        assert_eq!(
            skipped.record_count,
            initial.record_count + TEST_RECORD_INTERVAL
        );
        let skipped_growth = u64::from(skipped.end_offset) - u64::from(initial.end_offset);
        assert!(
            initial_bytes > skipped_growth * (REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO - 1),
            "the fixture checkpoint must exceed the first refresh's budget"
        );
        assert_eq!(fixture.header()?.end_offset, initial.end_offset);
        assert_eq!(
            TEMPORARY_BYTES_WRITTEN.with(Cell::get),
            0,
            "an over-budget refresh must write no temporary data"
        );

        let record_bytes = skipped_growth / TEST_RECORD_INTERVAL;
        let growth_needed = initial_bytes.div_ceil(REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO - 1);
        let remaining_records = (growth_needed.div_ceil(record_bytes) + 1)
            .checked_sub(TEST_RECORD_INTERVAL)
            .ok_or("the records within budget must follow the skipped records")?;
        append_audit_records(&fixture, event, skipped.record_count, remaining_records)?;
        let refreshed =
            Journal::replay_read_only_from_checkpoint(&fixture.journal_path, &checkpoint)?;
        assert_eq!(fixture.header()?.end_offset, refreshed.end_offset);

        let written = TEMPORARY_BYTES_WRITTEN.with(Cell::get);
        let published = fs::metadata(&fixture.checkpoint_path)?.len();
        let appended_records = refreshed.record_count - initial.record_count;
        let appended_bytes = u64::from(refreshed.end_offset) - u64::from(initial.end_offset);
        let budget = appended_bytes * REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO;
        assert_eq!(
            written, published,
            "the refresh must write exactly one temporary checkpoint"
        );
        assert!(
            written <= budget,
            "the checkpoint must stay within the write budget"
        );
        eprintln!(
            "checkpoint wrote {written} bytes over {appended_records} records ({} bytes per record)",
            written.div_ceil(appended_records)
        );
        Ok(())
    }

    fn append_audit_records(
        fixture: &CheckpointFixture,
        template: &JournalEvent,
        previous_records: u64,
        count: u64,
    ) -> Result<(), Box<dyn Error>> {
        let mut events = test_support::copies_with_new_event_ids(template, usize::try_from(count)?);
        for (generation, event) in (previous_records + 1..).zip(&mut events) {
            event.projection_generation = ProjectionGeneration::from(generation);
        }
        fixture.journal.append_events(&events)?;
        Ok(())
    }

    #[test]
    fn a_failed_checkpoint_rename_counts_the_temporary_write() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::fold_sequence_events()?)?;
        fs::create_dir(&fixture.checkpoint_path)?;

        TEMPORARY_BYTES_WRITTEN.with(|bytes| bytes.set(0));
        let replay = Journal::replay_read_only_from_checkpoint(
            &fixture.journal_path,
            &ReplayCheckpoint {
                write_temporary: counting_write,
                ..fixture.rewritten_checkpoint()
            },
        )?;
        assert!(replay.record_count > 0);
        assert!(
            TEMPORARY_BYTES_WRITTEN.with(Cell::get) > 0,
            "count the bytes before removing the temporary file"
        );
        assert!(fixture.checkpoint_path.is_dir());
        let entries = fs::read_dir(fixture.directory.path())?
            .map(|entry| Ok(entry?.path()))
            .collect::<io::Result<BTreeSet<_>>>()?;
        assert_eq!(
            entries,
            BTreeSet::from([
                fixture.journal_path.clone(),
                fixture.checkpoint_path.clone(),
                fixture.failure_marker(),
            ]),
            "remove the temporary file and keep the marker of the failed store"
        );
        Ok(())
    }

    #[test]
    fn only_a_store_of_the_ledger_checkpoint_removes_the_failure_marker()
    -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::fold_sequence_events()?)?;
        let marker = fixture.failure_marker();
        File::create(&marker)?;

        let compacted_path = fixture.directory.path().join("compacted-checkpoint.json");
        ReplayCheckpoint::new(&compacted_path, fixture.repo_instance_id).store_for_journal_file(
            &Journal::replay_read_only(&fixture.journal_path)?,
            &fs::metadata(&fixture.journal_path)?,
            &fs::read(&fixture.journal_path)?,
        )?;
        assert!(compacted_path.is_file());
        assert!(marker.is_file(), "the ledger has no new checkpoint");

        fixture.write_checkpoint()?;
        assert!(!marker.exists());
        Ok(())
    }

    #[test]
    fn required_refresh_waits_for_the_journal_lock() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let events = journal::fold_sequence_events()?;
        let (prefix, tail) = events.split_at(events.len() / 2);
        fixture.journal.append_events(prefix)?;
        fixture.write_checkpoint()?;
        fixture.journal.append_events(tail)?;
        let holder = File::open(&fixture.journal_path)?;
        holder.try_lock()?;

        let (finished, completion) = std::sync::mpsc::channel::<()>();
        let result = std::thread::scope(|scope| {
            scope.spawn(move || {
                let early = completion.recv_timeout(std::time::Duration::from_millis(50));
                drop(holder);
                assert_eq!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout));
            });
            let replay = fixture
                .rewritten_checkpoint()
                .replay_with_policy(&fixture.journal_path, super::CheckpointPolicy::Required);
            drop(finished);
            replay
        });
        let (replay, _) = result?;
        assert_eq!(fixture.header()?.end_offset, replay.end_offset);
        Ok(())
    }

    #[test]
    fn a_checkpoint_writer_defers_to_a_held_journal_lock() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let events = journal::fold_sequence_events()?;
        let (prefix, tail) = events.split_at(events.len() / 2);
        fixture.journal.append_events(prefix)?;
        let saved = fixture.write_checkpoint()?;
        fixture.journal.append_events(tail)?;
        let holder = File::open(&fixture.journal_path)?;
        holder.try_lock()?;

        let checkpoint = fixture.rewritten_checkpoint();
        let replay = Journal::replay_read_only_from_checkpoint(&fixture.journal_path, &checkpoint)?;
        assert_eq!(fixture.header()?.end_offset, saved.end_offset);
        drop(holder);

        let refreshed =
            Journal::replay_read_only_from_checkpoint(&fixture.journal_path, &checkpoint)?;
        assert_eq!(replay, refreshed);
        assert_eq!(fixture.header()?.end_offset, replay.end_offset);
        Ok(())
    }

    #[test]
    fn concurrent_starts_after_a_version_change_replay_the_journal_once()
    -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::settled_history_events()?)?;
        let expected = fixture.write_checkpoint()?;
        fixture.invalidate(Invalidation::FoldFormatVersion)?;
        let checkpoint = ReplayCheckpoint {
            write_temporary: counting_rebuild_write,
            ..fixture.rewritten_checkpoint()
        };
        let journal_path = &fixture.journal_path;
        let start = Barrier::new(CONCURRENT_STARTS);
        let built = AtomicUsize::new(0);
        let ready = AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..CONCURRENT_STARTS {
                scope.spawn(|| {
                    start.wait();
                    match checkpoint.prepare_saved_state(journal_path, PreparationWait::Unlimited) {
                        Ok(SavedState::Built(_)) => built.fetch_add(1, Ordering::SeqCst),
                        Ok(SavedState::Ready) => ready.fetch_add(1, Ordering::SeqCst),
                        Ok(SavedState::Rebuilding) | Err(_) => 0,
                    }
                });
            }
        });

        assert_eq!(built.into_inner(), 1, "one start replays from byte 0");
        assert_eq!(ready.into_inner(), CONCURRENT_STARTS - 1);
        assert_eq!(REBUILD_WRITES.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.load(&fixture.kept_checkpoint())?, Some(expected));
        Ok(())
    }

    #[test]
    fn concurrent_starts_with_a_due_refresh_load_the_complete_state_once()
    -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let events = journal::settled_history_events()?;
        fixture.journal.append_events(&events)?;
        fixture.write_checkpoint()?;
        fixture.append_claim(&events[0], ReservationId::new())?;
        let checkpoint = fixture.rewritten_checkpoint();
        let journal_path = &fixture.journal_path;
        let start = Barrier::new(CONCURRENT_STARTS);
        let small = AtomicUsize::new(0);
        let complete = AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..CONCURRENT_STARTS {
                scope.spawn(|| {
                    start.wait();
                    let (replay, decodes) = super::count_checkpoint_part_decodes(|| {
                        checkpoint.deferred_edit_start(journal_path)
                    });
                    if matches!(replay, Ok(Some(_))) {
                        if decodes == EDIT_PARTS {
                            small.fetch_add(1, Ordering::SeqCst);
                        } else {
                            complete.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                });
            }
        });

        assert_eq!(complete.into_inner(), 1, "one start refreshes");
        assert_eq!(small.into_inner(), CONCURRENT_STARTS - 1);
        assert_eq!(
            u64::from(fixture.header()?.end_offset),
            fs::metadata(journal_path)?.len()
        );
        Ok(())
    }

    /// The header of this checkpoint is current, so only a load finds the damage.
    #[test]
    fn concurrent_starts_with_an_unreadable_part_replay_the_journal_once()
    -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::settled_history_events()?)?;
        let expected = fixture.write_checkpoint()?;
        let complete_parts = HISTORY_PART + fixture.history_lines()?.len();
        fixture.corrupt_body_at(fixture.part_start(LIVE_PART)?)?;
        let checkpoint = fixture.rewritten_checkpoint();
        let journal_path = &fixture.journal_path;
        let start = Barrier::new(CONCURRENT_STARTS);
        let from_journal = AtomicUsize::new(0);
        let from_checkpoint = AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..CONCURRENT_STARTS {
                scope.spawn(|| {
                    start.wait();
                    let (replay, decodes) = super::count_checkpoint_part_decodes(|| {
                        checkpoint.replay_journal(journal_path)
                    });
                    if replay.is_ok_and(|(replay, _)| replay == expected) {
                        if decodes < complete_parts {
                            from_journal.fetch_add(1, Ordering::SeqCst);
                        } else {
                            from_checkpoint.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                });
            }
        });

        assert_eq!(
            from_journal.into_inner(),
            1,
            "one start replays from byte 0"
        );
        assert_eq!(from_checkpoint.into_inner(), CONCURRENT_STARTS - 1);
        assert_eq!(fixture.load(&fixture.kept_checkpoint())?, Some(expected));
        Ok(())
    }

    #[test]
    fn a_limited_wait_reports_a_rebuild_of_another_process() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::settled_history_events()?)?;
        let checkpoint = fixture.rewritten_checkpoint();
        let prepare = || {
            checkpoint.prepare_saved_state(
                &fixture.journal_path,
                PreparationWait::Until(Instant::now()),
            )
        };
        let holder = File::open(&fixture.journal_path)?;
        holder.try_lock()?;
        assert!(matches!(prepare()?, SavedState::Rebuilding));
        assert!(!fixture.checkpoint_path.exists());

        drop(holder);
        assert!(matches!(prepare()?, SavedState::Built(_)));
        assert!(matches!(prepare()?, SavedState::Ready));
        Ok(())
    }

    #[test]
    fn a_rebuild_continues_after_its_process_dies() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::settled_history_events()?)?;
        let checkpoint = fixture.rewritten_checkpoint();
        let lock = File::open(&fixture.journal_path)?;
        lock.try_lock()?;
        // The child holds the only descriptor of the locked file.
        let mut builder = Command::new("sleep").arg("60").stdin(lock).spawn()?;
        let during = checkpoint.prepare_saved_state(
            &fixture.journal_path,
            PreparationWait::Until(Instant::now()),
        );
        let stopped = builder.kill();
        builder.wait()?;
        stopped?;
        assert!(matches!(during?, SavedState::Rebuilding));

        assert!(matches!(
            checkpoint.prepare_saved_state(&fixture.journal_path, PreparationWait::Unlimited)?,
            SavedState::Built(_)
        ));
        assert_eq!(
            fixture.load(&fixture.kept_checkpoint())?,
            Some(Journal::replay_read_only(&fixture.journal_path)?)
        );
        Ok(())
    }

    #[test]
    fn a_drift_replay_decodes_its_own_history_and_no_other() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let events = journal::settled_history_events()?;
        let (own, foreign) = (&events[0], &events[events.len() / 2]);
        let (own_id, foreign_id) = (claimed_id(own)?, claimed_id(foreign)?);
        let both = BTreeSet::from([own.actor.worktree, foreign.actor.worktree]);
        fixture.journal.append_events(&events)?;
        let whole = fixture.write_checkpoint()?.reservations?;

        let (replay, decodes) =
            super::count_checkpoint_part_decodes(|| fixture.drift_replay(&both));
        let loaded = replay?.reservations?;
        assert_eq!(decodes, DRIFT_PARTS + both.len());
        assert_eq!(
            loaded.reservation(foreign_id)?,
            whole.reservation(foreign_id)?
        );

        let foreign_line = fixture
            .history_lines()?
            .into_iter()
            .find(|line| line.worktree == foreign.actor.worktree)
            .ok_or("expected a history line of the foreign worktree")?;
        for offset in [
            fixture.part_start(COORDINATION_PART)?,
            fixture.part_start(MAINTENANCE_PART)?,
            fixture.part_start(HISTORY_PART)? + foreign_line.offset,
        ] {
            fixture.corrupt_body_at(offset)?;
        }
        let own_worktree = BTreeSet::from([own.actor.worktree]);
        let (replay, decodes) =
            super::count_checkpoint_part_decodes(|| fixture.drift_replay(&own_worktree));
        let replay = replay?;
        assert_eq!(decodes, DRIFT_PARTS + own_worktree.len());
        let small = replay.reservations.as_ref().map_err(ToString::to_string)?;
        assert_eq!(small.reservation(own_id)?, whole.reservation(own_id)?);

        assert!(small.reservation(ReservationId::new()).is_err());
        assert_eq!(
            replay.history_request(),
            HistoryRequest::Satisfied,
            "an absent reservation is not an unloaded one"
        );
        assert!(small.reservation(foreign_id).is_err());
        assert_eq!(replay.history_request(), HistoryRequest::Worktrees(both));
        Ok(())
    }

    #[test]
    fn a_checkpoint_refuses_a_replay_without_the_complete_history() -> Result<(), Box<dyn Error>> {
        let fixture = CheckpointFixture::new()?;
        let events = journal::settled_history_events()?;
        fixture.journal.append_events(&events)?;
        fixture.write_checkpoint()?;
        let stored = fs::read(&fixture.checkpoint_path)?;
        let partial = fixture.drift_replay(&BTreeSet::from([events[0].actor.worktree]))?;

        let checkpoint = fixture.checkpoint();
        let journal = fs::metadata(&fixture.journal_path)?;
        let folded = fs::read(&fixture.journal_path)?;
        let refusals = [
            checkpoint.store_for_journal_file(&partial, &journal, &folded),
            checkpoint.store(
                &partial,
                JournalFileIdentity::from(&journal),
                &folded,
                WriteBudget::Unlimited,
            ),
        ];
        assert!(refusals.iter().all(Result::is_err), "{refusals:?}");
        assert_eq!(fs::read(&fixture.checkpoint_path)?, stored);
        assert!(!fixture.failure_marker().exists());
        Ok(())
    }

    #[test]
    fn a_tail_record_that_names_unloaded_history_requests_it() -> Result<(), Box<dyn Error>> {
        let events = journal::settled_history_events()?;
        let (own, foreign) = (&events[0], &events[events.len() / 2]);
        let foreign_id = claimed_id(foreign)?;
        let own_worktree = BTreeSet::from([own.actor.worktree]);
        let both = BTreeSet::from([own.actor.worktree, foreign.actor.worktree]);
        let revalidation = test_support::first_evidence_revalidation(&events[events.len() / 2..]);
        // The second record reuses the ID of the unloaded reservation.
        for named in [revalidation, foreign] {
            let fixture = CheckpointFixture::new()?;
            fixture.journal.append_events(&events)?;
            fixture.write_checkpoint()?;
            fixture.append_operation(&named.actor, named.operation.clone())?;

            assert_eq!(
                fixture.drift_replay(&own_worktree)?.history_request(),
                HistoryRequest::Worktrees(both.clone())
            );
            let reservation_in = |replay: JournalReplay| {
                replay
                    .reservations
                    .and_then(|reservations| reservations.reservation(foreign_id).cloned())
            };
            assert_eq!(
                reservation_in(fixture.drift_replay(&both)?),
                reservation_in(Journal::replay_read_only(&fixture.journal_path)?)
            );
        }
        Ok(())
    }

    /// What successive replays above the write budget do to the checkpoint file.
    enum CheckpointRefresh {
        Once,
        Skipped,
    }

    #[test]
    fn an_ordinary_command_writes_above_the_budget_once_for_named_history()
    -> Result<(), Box<dyn Error>> {
        let events = journal::settled_history_events()?;
        let naming = test_support::first_evidence_revalidation(&events[events.len() / 2..]);
        let fold_sequence = journal::fold_sequence_events()?;
        let unnamed = test_support::first_bypass(&fold_sequence);
        let other_worktree = BTreeSet::from([WorktreeId::new()]);
        for (over_budget_refresh, appended, checkpoint_refresh) in [
            (
                OverBudgetRefresh::ForNamedHistory,
                naming,
                CheckpointRefresh::Once,
            ),
            (
                OverBudgetRefresh::ForNamedHistory,
                unnamed,
                CheckpointRefresh::Skipped,
            ),
            (
                OverBudgetRefresh::LeftToOrdinaryCommand,
                naming,
                CheckpointRefresh::Skipped,
            ),
        ] {
            let fixture = CheckpointFixture::new()?;
            fixture.journal.append_events(&events)?;
            let initial = fixture.write_checkpoint()?;
            for _ in 0..TEST_RECORD_INTERVAL {
                fixture.append_operation(&naming.actor, appended.operation.clone())?;
            }
            // A ratio of one leaves no budget for the bytes that the checkpoint already has.
            let checkpoint = ReplayCheckpoint {
                interval: CheckpointInterval {
                    records: TEST_RECORD_INTERVAL,
                    maximum_write_ratio: 1,
                    ..fixture.checkpoint().interval
                },
                over_budget_refresh,
                write_temporary: counting_write,
                ..fixture.checkpoint()
            };

            TEMPORARY_BYTES_WRITTEN.with(|bytes| bytes.set(0));
            let mut replay = initial.clone();
            for _ in 0..2 {
                replay =
                    Journal::replay_read_only_from_checkpoint(&fixture.journal_path, &checkpoint)?;
            }
            let written = TEMPORARY_BYTES_WRITTEN.with(Cell::get);
            let end_offset = fixture.header()?.end_offset;
            match checkpoint_refresh {
                CheckpointRefresh::Once => {
                    assert_eq!(written, fs::metadata(&fixture.checkpoint_path)?.len());
                    assert_eq!(end_offset, replay.end_offset);
                    assert_eq!(
                        fixture.drift_replay(&other_worktree)?.history_request(),
                        HistoryRequest::Satisfied,
                        "the first load of a drift call must hold each fact"
                    );
                },
                CheckpointRefresh::Skipped => {
                    assert_eq!(written, 0);
                    assert_eq!(end_offset, initial.end_offset);
                },
            }
        }
        Ok(())
    }

    #[test]
    fn a_drift_replay_in_any_worktree_holds_the_dependencies() -> Result<(), Box<dyn Error>> {
        let events = journal::settled_history_events()?;
        let (subject, dependent) = events.split_at(events.len() / 2);
        let (subject_id, dependent_id) = (claimed_id(&subject[0])?, claimed_id(&dependent[0])?);
        let mut live_claim = serde_json::to_value(&dependent[0].operation)?;
        live_claim["scopes"] = json!([{"path": "docs", "kind": "tree"}]);
        let edge = json!({
            "op": "sequence",
            "predecessor": subject_id,
            "successor": dependent_id,
            "edge_id": EdgeId::new(),
            "scopes": [{"path": "src", "kind": "tree"}],
            "reason": "The predecessor must integrate first.",
        });
        let incident = json!({
            "op": "incursion",
            "incident_id": IncursionIncidentId::new(),
            "reservation_id": subject_id,
            "blocked_paths": [{"path": "src/lib.rs", "holders": [dependent_id]}],
        });
        for dependency in [edge, incident] {
            let fixture = CheckpointFixture::new()?;
            fixture.journal.append(&subject[0])?;
            for operation in [&live_claim, &dependency] {
                fixture.append_operation(
                    &dependent[0].actor,
                    serde_json::from_value(operation.clone())?,
                )?;
            }
            for settling in &subject[1..] {
                fixture.append_operation(&settling.actor, settling.operation.clone())?;
            }
            let whole = fixture.write_checkpoint()?.reservations?;
            assert!(matches!(
                whole.reservation(subject_id)?.lifecycle(),
                crate::reservation::ReservationLifecycle::Released { .. }
            ));

            let other_worktree = BTreeSet::from([dependent[0].actor.worktree]);
            let (replay, decodes) =
                super::count_checkpoint_part_decodes(|| fixture.drift_replay(&other_worktree));
            let replay = replay?;
            assert_eq!(decodes, DRIFT_PARTS);
            let small = replay.reservations.as_ref().map_err(ToString::to_string)?;
            assert_eq!(
                small.reservation(subject_id)?,
                whole.reservation(subject_id)?
            );
            assert!(small.incursion_incidents().eq(whole.incursion_incidents()));
            assert_eq!(replay.history_request(), HistoryRequest::Satisfied);
        }
        Ok(())
    }

    #[test]
    fn a_checkpoint_that_cannot_be_written_leaves_the_replay_complete() -> Result<(), Box<dyn Error>>
    {
        let fixture = CheckpointFixture::new()?;
        fixture
            .journal
            .append_events(&journal::fold_sequence_events()?)?;
        let unwritable_path = fixture
            .directory
            .path()
            .join("missing")
            .join(REPLAY_CHECKPOINT_FILE_NAME);
        let checkpoint = ReplayCheckpoint {
            path: &unwritable_path,
            ..fixture.rewritten_checkpoint()
        };

        assert_eq!(
            Journal::replay_read_only_from_checkpoint(&fixture.journal_path, &checkpoint)?,
            Journal::replay_read_only(&fixture.journal_path)?
        );
        assert!(!unwritable_path.exists());
        Ok(())
    }

    /// A change after which a replay must ignore the checkpoint.
    #[derive(Clone, Copy, Debug)]
    enum Invalidation {
        Missing,
        Unparsable,
        FoldFormatVersion,
        OtherRepository,
        JournalReplacedByCopy,
        JournalShortened,
        LastRecordRewritten,
    }

    /// A journal and its checkpoint in a temporary ledger directory.
    struct CheckpointFixture {
        directory:        TempDir,
        journal:          Journal,
        journal_path:     PathBuf,
        checkpoint_path:  PathBuf,
        repo_instance_id: RepoInstanceId,
    }

    impl CheckpointFixture {
        fn new() -> Result<Self, Box<dyn Error>> {
            let directory = tempdir()?;
            let journal_path = directory.path().join(JOURNAL_FILE_NAME);
            let (journal, _) = Journal::open_or_create(&journal_path)?;
            Ok(Self {
                checkpoint_path: directory.path().join(REPLAY_CHECKPOINT_FILE_NAME),
                directory,
                journal,
                journal_path,
                repo_instance_id: RepoInstanceId::new(),
            })
        }

        /// The checkpoint with the interval production replays use.
        fn checkpoint(&self) -> ReplayCheckpoint<'_> {
            ReplayCheckpoint::new(&self.checkpoint_path, self.repo_instance_id)
        }

        fn failure_marker(&self) -> PathBuf {
            self.directory
                .path()
                .join(REPLAY_CHECKPOINT_STORE_FAILURE_FILE_NAME)
        }

        /// The checkpoint with an interval every replay of one record reaches.
        fn rewritten_checkpoint(&self) -> ReplayCheckpoint<'_> {
            ReplayCheckpoint {
                interval: CheckpointInterval {
                    bytes:               1,
                    records:             1,
                    maximum_write_ratio: u64::MAX,
                },
                ..self.checkpoint()
            }
        }

        /// The checkpoint with an interval no replay reaches, so replays leave it unchanged.
        fn kept_checkpoint(&self) -> ReplayCheckpoint<'_> {
            ReplayCheckpoint {
                interval: CheckpointInterval {
                    bytes:               u64::MAX,
                    records:             u64::MAX,
                    maximum_write_ratio: u64::MAX,
                },
                ..self.checkpoint()
            }
        }

        /// Replay the journal as a lock-free production read does.
        fn replay(&self) -> Result<JournalReplay, Box<dyn Error>> {
            Ok(Journal::replay_read_only_from_checkpoint(
                &self.journal_path,
                &self.checkpoint(),
            )?)
        }

        /// Write a checkpoint at the end of the journal's complete records.
        fn write_checkpoint(&self) -> Result<JournalReplay, Box<dyn Error>> {
            Ok(Journal::replay_read_only_from_checkpoint(
                &self.journal_path,
                &self.rewritten_checkpoint(),
            )?)
        }

        fn assert_reservation_replay_parts(
            &self,
            expected_parts: usize,
        ) -> Result<(), Box<dyn Error>> {
            let before = super::CHECKPOINT_PART_DECODES.get();
            let (partial, _) = self
                .kept_checkpoint()
                .replay_reservations(&self.journal_path)?;
            assert_eq!(
                super::CHECKPOINT_PART_DECODES.get() - before,
                expected_parts
            );

            let whole = Journal::replay_read_only(&self.journal_path)?;
            assert!(whole.reservations.is_ok());
            let whole = super::ReservationReplay::from(whole);
            assert_eq!(partial.core, whole.core);
            assert_eq!(
                partial.reservations, whole.reservations,
                "the partial replay must fold the appended reservation state"
            );
            Ok(())
        }

        fn append_claim(
            &self,
            claim: &JournalEvent,
            id: ReservationId,
        ) -> Result<(), Box<dyn Error>> {
            let mut operation = claim.operation.clone();
            let JournalOperation::Claim { reservation_id, .. } = &mut operation else {
                return Err("expected a claim prototype".into());
            };
            *reservation_id = id;
            self.append_operation(&claim.actor, operation)
        }

        /// Append `operation` with a new event id and the next generation.
        fn append_operation(
            &self,
            actor: &JournalActor,
            operation: JournalOperation,
        ) -> Result<(), Box<dyn Error>> {
            let generation = Journal::replay_read_only(&self.journal_path)?.generation;
            self.journal.append(&JournalEvent::for_operation(
                actor.clone(),
                handle::next_projection_generation(generation, self.directory.path())?,
                operation,
            ))?;
            Ok(())
        }

        /// The small state that a drift call in `worktrees` reads, without a refresh.
        fn drift_replay(
            &self,
            worktrees: &BTreeSet<WorktreeId>,
        ) -> Result<JournalReplay, Box<dyn Error>> {
            self.kept_checkpoint()
                .replay_for_drift(&self.journal_path, worktrees)?
                .map(|(replay, _)| replay)
                .ok_or_else(|| "expected a small state".into())
        }

        /// The lines of the history part, as the checkpoint core lists them.
        fn history_lines(&self) -> Result<Vec<HistoryLine>, Box<dyn Error>> {
            let contents = fs::read(&self.checkpoint_path)?;
            let core = contents
                .split(|byte| *byte == b'\n')
                .nth(1)
                .ok_or("expected the checkpoint core")?;
            Ok(serde_json::from_slice::<CheckpointCore>(core)?.history)
        }

        /// The offset of a part from the start of the first part.
        fn part_start(&self, part: usize) -> Result<u64, Box<dyn Error>> {
            Ok(self.header()?.part_lengths[..part].iter().sum())
        }

        /// Make the byte at `offset` from the start of the first part invalid JSON.
        fn corrupt_body_at(&self, offset: u64) -> Result<(), Box<dyn Error>> {
            let mut contents = fs::read(&self.checkpoint_path)?;
            let body_start = contents
                .iter()
                .position(|byte| *byte == b'\n')
                .ok_or("expected a checkpoint header")?
                + 1;
            contents[body_start + usize::try_from(offset)?] = b'!';
            fs::write(&self.checkpoint_path, contents)?;
            Ok(())
        }

        fn edit_core(
            &self,
            edit: impl FnOnce(&mut Value) -> Result<(), Box<dyn Error>>,
        ) -> Result<(), Box<dyn Error>> {
            let checkpoint = fs::read(&self.checkpoint_path)?;
            let mut lines = checkpoint.splitn(3, |byte| *byte == b'\n');
            let mut header: CheckpointHeader =
                serde_json::from_slice(lines.next().ok_or("expected a header")?)?;
            let mut core: Value =
                serde_json::from_slice(lines.next().ok_or("expected the checkpoint core")?)?;
            edit(&mut core)?;
            let mut body = Vec::new();
            header.part_lengths[0] = super::write_part(&mut body, &core)?;
            body.extend(
                lines
                    .next()
                    .ok_or("expected the remaining checkpoint parts")?,
            );
            let mut bytes = serde_json::to_vec(&header)?;
            bytes.push(b'\n');
            bytes.extend(body);
            fs::write(&self.checkpoint_path, bytes)?;
            Ok(())
        }

        /// The replay `checkpoint` resumes from, or `None` when a replay starts at byte 0.
        fn load(
            &self,
            checkpoint: &ReplayCheckpoint<'_>,
        ) -> Result<Option<JournalReplay>, Box<dyn Error>> {
            let mut journal_file = File::open(&self.journal_path)?;
            let metadata = journal_file.metadata()?;
            match checkpoint.load(
                &mut journal_file,
                JournalFileIdentity::from(&metadata),
                metadata.len(),
            ) {
                (replay, ReplayStart::Checkpoint { .. }) => Ok(Some(replay)),
                (_, ReplayStart::Beginning { .. }) => Ok(None),
            }
        }

        fn header(&self) -> Result<CheckpointHeader, Box<dyn Error>> {
            let contents = fs::read(&self.checkpoint_path)?;
            let header_line = contents
                .split(|byte| *byte == b'\n')
                .next()
                .ok_or("the checkpoint should hold a header line")?;
            Ok(serde_json::from_slice(header_line)?)
        }

        fn append_incomplete_record(&self) -> Result<(), Box<dyn Error>> {
            OpenOptions::new()
                .append(true)
                .open(&self.journal_path)?
                .write_all(b"{\"op\":")?;
            Ok(())
        }

        /// Apply `invalidation` and return the checkpoint a replay then reads.
        fn invalidate(
            &self,
            invalidation: Invalidation,
        ) -> Result<ReplayCheckpoint<'_>, Box<dyn Error>> {
            let mut checkpoint = self.kept_checkpoint();
            match invalidation {
                Invalidation::Missing => fs::remove_file(&self.checkpoint_path)?,
                Invalidation::Unparsable => fs::write(&self.checkpoint_path, b"not json\n")?,
                Invalidation::FoldFormatVersion => {
                    let contents = fs::read(&self.checkpoint_path)?;
                    let header_end = contents
                        .iter()
                        .position(|byte| *byte == b'\n')
                        .ok_or("the checkpoint should hold a header line")?;
                    let mut header =
                        serde_json::from_slice::<CheckpointHeader>(&contents[..header_end])?;
                    header.fold_format_version += 1;
                    let mut rewritten = serde_json::to_vec(&header)?;
                    rewritten.extend_from_slice(&contents[header_end..]);
                    fs::write(&self.checkpoint_path, rewritten)?;
                },
                Invalidation::OtherRepository => {
                    checkpoint.repo_instance_id = RepoInstanceId::new();
                },
                Invalidation::JournalReplacedByCopy => {
                    test_support::replace_journal(&self.journal_path);
                },
                Invalidation::JournalShortened => {
                    OpenOptions::new()
                        .write(true)
                        .open(&self.journal_path)?
                        .set_len(u64::from(self.header()?.last_record_offset))?;
                },
                Invalidation::LastRecordRewritten => {
                    let journal_bytes = fs::read(&self.journal_path)?;
                    let last_record_offset = u64::from(self.header()?.last_record_offset);
                    let rewritten = journal::complete_record_events(
                        &journal_bytes[usize::try_from(last_record_offset)?..],
                    )?
                    .iter()
                    .flat_map(|event| test_support::copies_with_new_event_ids(event, 1))
                    .collect::<Vec<_>>();
                    OpenOptions::new()
                        .write(true)
                        .open(&self.journal_path)?
                        .set_len(last_record_offset)?;
                    self.journal.append_events(&rewritten)?;
                    assert_eq!(
                        fs::read(&self.journal_path)?.len(),
                        journal_bytes.len(),
                        "the rewritten records keep their length"
                    );
                },
            }
            Ok(checkpoint)
        }

        /// Require that the locked and lock-free replays through `checkpoint` equal checkpoint-free
        /// replays of the whole journal, and return the locked replay.
        fn assert_replays_equal_whole_journal_replays(
            &self,
            checkpoint: &ReplayCheckpoint<'_>,
        ) -> Result<JournalReplay, Box<dyn Error>> {
            let whole = Journal::replay_read_only(&self.journal_path)?;
            assert_eq!(
                Journal::replay_read_only_from_checkpoint(&self.journal_path, checkpoint)?,
                whole
            );
            let mut repaired =
                Journal::replay_read_only_from_checkpoint(&self.journal_path, checkpoint)?;
            self.journal.advance_repairing_tail(&mut repaired)?;
            assert_eq!(repaired, whole);
            assert_eq!(repaired, self.journal.replay_repairing_tail()?);
            assert_eq!(
                fs::metadata(&self.journal_path)?.len(),
                u64::from(repaired.end_offset),
                "the incomplete final record is repaired"
            );
            Ok(repaired)
        }
    }
}
