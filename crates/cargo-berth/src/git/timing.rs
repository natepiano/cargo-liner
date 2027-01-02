//! Elapsed times of finished Git processes.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use serde::Serialize;
use serde::Serializer;

use crate::ids::ReservationId;

const MAXIMUM_SLOW_LOGS: usize = 8;

static FINISHED_GIT: Mutex<FinishedGit> = Mutex::new(FinishedGit::EMPTY);

#[cfg(test)]
thread_local! {
    // The caller can inspect the child after the final request consumes it.
    pub(super) static LAST_EXIT: Cell<(Duration, GitWork)> =
        const { Cell::new((Duration::ZERO, GitWork::Lifetime)) };
}

/// `slowest_git` uses the sum of request times for each persistent process.
/// It uses the full lifetime for each other process.
/// `git_ms` sums all finished process lifetimes, including idle time between requests.
#[derive(Clone, Copy)]
pub(super) enum GitWork {
    Lifetime,
    Requests(Duration),
    /// The final reply can end the process. Measure the start from the same clock as its lifetime.
    InRequest {
        total: Duration,
        start: Duration,
    },
}

impl GitWork {
    /// Exclude idle time even if the reader receives no request.
    pub(super) const fn start_requests(&mut self) { *self = Self::Requests(Duration::ZERO); }

    /// A request that ends the process stays open until the exit record.
    pub(super) const fn begin_request(&mut self, lifetime: Duration) {
        if let Self::Requests(total) = *self {
            *self = Self::InRequest {
                total,
                start: lifetime,
            };
        }
    }

    pub(super) const fn end_request(&mut self, lifetime: Duration) {
        if matches!(self, Self::InRequest { .. }) {
            *self = Self::Requests(self.elapsed(lifetime));
        }
    }

    pub(super) const fn elapsed(self, lifetime: Duration) -> Duration {
        match self {
            Self::Lifetime => lifetime,
            Self::Requests(total) => total,
            Self::InRequest { total, start } => {
                total.saturating_add(lifetime.saturating_sub(start))
            },
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(untagged)]
enum SlowestGit {
    NoProcess,
    Finished {
        operation: String,
        #[serde(rename = "ms", serialize_with = "serialize_milliseconds")]
        elapsed:   Duration,
    },
}

impl SlowestGit {
    fn record(&mut self, operation: &str, elapsed: Duration) {
        if matches!(self, Self::Finished { elapsed: longest, .. } if *longest >= elapsed) {
            return;
        }
        *self = Self::Finished {
            operation: operation.trim_start_matches('-').to_owned(),
            elapsed,
        };
    }
}

/// Declaration order gives the record alphabetical order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) enum ScopeFallback {
    DiffOrder,
    Gitlink,
    NoMergeBase,
    RepositorySettings,
    SeveralMergeBases,
    SpawnLock,
    UnreadableHistory,
    UnreadableTree,
    UnsupportedPath,
}

#[derive(Clone, Serialize)]
struct ScopeTimes {
    reason:     ScopeFallback,
    count:      u64,
    #[serde(serialize_with = "serialize_milliseconds")]
    search_ms:  Duration,
    #[serde(serialize_with = "serialize_milliseconds")]
    git_ms:     Duration,
    #[serde(serialize_with = "serialize_milliseconds")]
    longest_ms: Duration,
}

pub(super) fn record_scope_fallback(reason: ScopeFallback, search: Duration, git: Duration) {
    let search = Duration::from_micros(microseconds(search));
    let git = Duration::from_micros(microseconds(git));
    FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert_scope_fallback(reason, search, git);
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) enum LogLookup {
    Found,
    Missing,
    NotPossible,
    FailedRead,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) enum LogSave {
    Saved,
    NotPossible,
    FailedSave,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MergePurpose {
    HolderFiles,
    Containment,
    PreviousClaim,
    ScopedPatch,
    Checkpoint,
    ManualMerge,
    UncoveredWork,
}

#[derive(Clone, Default, Serialize)]
struct MergeTimes {
    merge_tree_requests: u64,
    #[serde(serialize_with = "serialize_milliseconds")]
    merge_tree_ms:       Duration,
}

impl MergeTimes {
    const fn is_empty(&self) -> bool { self.merge_tree_requests == 0 }
}

pub(super) fn record_merge(purpose: MergePurpose, elapsed: Duration) {
    FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .add_merge(purpose, elapsed);
}

#[derive(Clone, Default, Serialize)]
struct HolderGroups {
    target_only:     u64,
    other:           u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    outside_request: Option<u64>,
    #[serde(skip)]
    selection:       GroupSelection,
}

// Drift selects its reservations in parallel with the first pass.
#[derive(Clone, Default)]
enum GroupSelection {
    #[default]
    Unspecified,
    AwaitingDrift(Vec<Vec<ReservationId>>),
    Requested(Vec<ReservationId>),
}

impl HolderGroups {
    const fn is_empty(&self) -> bool { self.target_only == 0 && self.other == 0 }

    fn add(&mut self, target_only: bool, ids: Vec<ReservationId>) {
        if target_only {
            self.target_only += 1;
        } else {
            self.other += 1;
        }
        match &mut self.selection {
            GroupSelection::Unspecified => {},
            GroupSelection::AwaitingDrift(groups) => groups.push(ids),
            GroupSelection::Requested(requested) => {
                if ids.iter().all(|id| !requested.contains(id)) {
                    *self.outside_request.get_or_insert(0) += 1;
                }
            },
        }
    }

    fn select(&mut self, ids: &[ReservationId]) {
        if ids.is_empty() {
            return;
        }
        let mut outside = 0;
        if let GroupSelection::AwaitingDrift(groups) = &self.selection {
            for group in groups {
                if group.iter().all(|id| !ids.contains(id)) {
                    outside += 1;
                }
            }
        }
        self.selection = GroupSelection::Requested(ids.to_vec());
        self.outside_request = Some(outside);
    }
}

pub(crate) fn await_drift_selection() {
    FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .holder_groups
        .selection = GroupSelection::AwaitingDrift(Vec::new());
}

pub(crate) fn requested_reservations(ids: &[ReservationId]) {
    FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .holder_groups
        .select(ids);
}

pub(crate) fn record_holder_group(target_only: bool, ids: Vec<ReservationId>) {
    FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .holder_groups
        .add(target_only, ids);
}

#[derive(Clone, Serialize)]
pub(crate) struct FinishedGit {
    #[serde(rename = "git_ms", serialize_with = "serialize_milliseconds")]
    total:                 Duration,
    slowest_git:           SlowestGit,
    #[serde(flatten, skip_serializing_if = "MergeTimes::is_empty")]
    merges:                MergeTimes,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    merge_tree_by_purpose: BTreeMap<MergePurpose, MergeTimes>,
    #[serde(skip_serializing_if = "HolderGroups::is_empty")]
    holder_groups:         HolderGroups,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    git_logs:              Vec<SlowLog>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    scope_fallbacks:       Vec<ScopeTimes>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    log_lookups:           BTreeMap<LogLookup, u64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    log_saves:             BTreeMap<LogSave, u64>,
}

impl FinishedGit {
    pub(super) const EMPTY: Self = Self {
        total:                 Duration::ZERO,
        slowest_git:           SlowestGit::NoProcess,
        merges:                MergeTimes {
            merge_tree_requests: 0,
            merge_tree_ms:       Duration::ZERO,
        },
        merge_tree_by_purpose: BTreeMap::new(),
        holder_groups:         HolderGroups {
            target_only:     0,
            other:           0,
            outside_request: None,
            selection:       GroupSelection::Unspecified,
        },
        git_logs:              Vec::new(),
        scope_fallbacks:       Vec::new(),
        log_lookups:           BTreeMap::new(),
        log_saves:             BTreeMap::new(),
    };

    fn add_merge(&mut self, purpose: MergePurpose, elapsed: Duration) {
        let entry = self.merge_tree_by_purpose.entry(purpose).or_default();
        for times in [&mut self.merges, entry] {
            times.merge_tree_requests += 1;
            times.merge_tree_ms += elapsed;
        }
    }

    pub(crate) fn snapshot() -> Self {
        FINISHED_GIT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn scope_git_fallbacks(&self) -> u64 {
        self.scope_fallbacks.iter().map(|entry| entry.count).sum()
    }

    pub(super) fn record(&mut self, operation: &str, lifetime: Duration, work: GitWork) {
        self.total += Duration::from_micros(microseconds(lifetime));
        self.slowest_git.record(operation, work.elapsed(lifetime));
    }
}

pub(super) fn record_exit(operation: &str, lifetime: Duration, work: GitWork) {
    LAST_PROCESS_TIME.set(Some(lifetime));
    #[cfg(test)]
    LAST_EXIT.set((lifetime, work));
    FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .record(operation, lifetime, work);
}

pub(super) fn microseconds(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
}

fn serialize_milliseconds<S: Serializer>(
    elapsed: &Duration,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_u128(elapsed.as_millis())
}

thread_local! {
    // The two holder queries can finish on different threads at the same time.
    pub(super) static LAST_PROCESS_TIME: Cell<Option<Duration>> = const { Cell::new(None) };
}

#[derive(Clone, Copy, Serialize)]
pub(crate) enum LogReason {
    Requested,
    StateUnavailable,
    HistoryUnchecked,
    ChangedFiles,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) enum LogKind {
    UnitWrites,
    HolderIncursions,
    ReservationRemoval,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum PathLogHistory {
    Simplified,
    /// Git keeps commits that a merge rejected with `--full-history`.
    AllParents,
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct LogContext {
    pub(super) kind:    LogKind,
    pub(super) reason:  LogReason,
    pub(super) history: PathLogHistory,
}

#[derive(Clone, Copy, Default, Serialize)]
#[serde(untagged)]
pub(crate) enum LogStarts {
    #[default]
    Unknown,
    Known {
        starts_in_head:     usize,
        starts_beside_head: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(super) enum CompleteLogReason {
    MissingObject,
    TooManyEdges,
    GitFailed,
    NoBoundary,
}

#[derive(Clone, Default, Serialize)]
pub(super) struct LogExtent {
    pub(super) commits:         Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) complete_reason: Option<CompleteLogReason>,
    #[serde(flatten)]
    pub(super) starts:          LogStarts,
}

impl LogExtent {
    pub(super) const fn failed(mut self) -> Self {
        self.commits = None;
        self.complete_reason = Some(CompleteLogReason::GitFailed);
        self
    }
}

#[derive(Clone, Serialize)]
pub(super) struct SlowLog {
    #[serde(flatten)]
    pub(super) context:  LogContext,
    #[serde(rename = "ms", serialize_with = "serialize_milliseconds")]
    pub(super) elapsed:  Duration,
    pub(super) lookup:   LogLookup,
    pub(super) save:     LogSave,
    pub(super) paths:    usize,
    #[serde(flatten)]
    pub(super) extent:   LogExtent,
    pub(super) checkout: String,
    pub(super) question: String,
}

pub(super) fn record_lookup(lookup: LogLookup) {
    *FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .log_lookups
        .entry(lookup)
        .or_default() += 1;
}

pub(super) fn record_log(elapsed: Duration, save: LogSave, log: impl FnOnce() -> SlowLog) {
    FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert_log(elapsed, save, log);
}

impl FinishedGit {
    fn insert_scope_fallback(&mut self, reason: ScopeFallback, search: Duration, git: Duration) {
        let entries = &mut self.scope_fallbacks;
        match entries.binary_search_by_key(&reason, |entry| entry.reason) {
            Ok(index) => {
                let entry = &mut entries[index];
                entry.count += 1;
                entry.search_ms += search;
                entry.git_ms += git;
                entry.longest_ms = entry.longest_ms.max(search + git);
            },
            Err(index) => entries.insert(
                index,
                ScopeTimes {
                    reason,
                    count: 1,
                    search_ms: search,
                    git_ms: git,
                    longest_ms: search + git,
                },
            ),
        }
    }

    pub(super) fn insert_log(
        &mut self,
        elapsed: Duration,
        save: LogSave,
        log: impl FnOnce() -> SlowLog,
    ) {
        *self.log_saves.entry(save).or_default() += 1;
        let logs = &mut self.git_logs;
        let index = logs.partition_point(|entry| entry.elapsed >= elapsed);
        if index < MAXIMUM_SLOW_LOGS {
            if logs.len() == MAXIMUM_SLOW_LOGS {
                logs.pop();
            }
            logs.insert(index, log());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::hint::black_box;
    use std::sync::Mutex;
    use std::sync::PoisonError;
    use std::time::Duration;

    use rustix::time::ClockId;
    use rustix::time::clock_gettime;
    use serde_json::json;

    use super::FinishedGit;
    use super::GroupSelection;
    use super::HolderGroups;
    use super::MergePurpose;
    use crate::drift::WorkingTreeFingerprint;
    use crate::git::fixture;
    use crate::ids::ReservationId;
    use crate::reservation::HolderMergeExtentCoverage;
    use crate::reservation::MergeExtent;
    use crate::reservation::MergeExtentKey;

    fn current_key() -> Result<MergeExtentKey, Box<dyn Error>> {
        Ok(MergeExtentKey {
            trunk:             "1111111111111111111111111111111111111111".parse()?,
            head:              "2222222222222222222222222222222222222222".parse()?,
            working_tree:      WorkingTreeFingerprint {
                tracked_paths:   Vec::new(),
                untracked_paths: Vec::new(),
            },
            reservation_group: HolderMergeExtentCoverage::FullHolder,
            left_branch:       None,
        })
    }

    #[test]
    fn group_reasons_and_requested_reservations() -> Result<(), Box<dyn Error>> {
        let current = current_key()?;
        let mut target = current.clone();
        target.trunk = current.head.clone();
        let mut holder = current.clone();
        holder.head = current.trunk.clone();
        let mut both = target.clone();
        both.head = holder.head.clone();
        let missing = MergeExtent::NotDerived {
            protection: fixture::file_scopes(&["file"])?,
        };
        let requested = ReservationId::new();
        let other = ReservationId::new();
        let mut groups = HolderGroups {
            selection: GroupSelection::AwaitingDrift(Vec::new()),
            ..HolderGroups::default()
        };
        let mut release = HolderGroups::default();
        release.select(&[requested]);
        for (extent, expected, ids) in [
            (
                MergeExtent::Empty { key: target },
                true,
                vec![other, requested],
            ),
            (MergeExtent::Empty { key: holder }, false, vec![other]),
            (MergeExtent::Empty { key: both }, false, vec![requested]),
            (missing, false, vec![other]),
        ] {
            let target_only = extent.only_target_changed(&current);
            assert_eq!(target_only, expected);
            release.add(target_only, ids.clone());
            groups.add(target_only, ids);
        }
        let mut board = HolderGroups::default();
        board.add(true, vec![other]);
        assert_eq!(
            serde_json::to_value(board)?,
            json!({"target_only": 1, "other": 0})
        );
        groups.select(&[requested]);
        let expected = json!({"target_only": 1, "other": 3, "outside_request": 2});
        assert_eq!(serde_json::to_value(groups)?, expected);
        assert_eq!(serde_json::to_value(release)?, expected);
        Ok(())
    }

    #[test]
    fn added_cost_of_merge_numbers_is_below_100_microseconds() -> Result<(), Box<dyn Error>> {
        let current = current_key()?;
        let mut old = current.clone();
        old.trunk = current.head.clone();
        let extent = MergeExtent::Empty { key: old };
        let ids = (0..90).map(|_| ReservationId::new()).collect::<Vec<_>>();
        let mut smallest = Duration::MAX;
        for _ in 0..8 {
            let start = clock_gettime(ClockId::ThreadCPUTime);
            let recorder = Mutex::new(FinishedGit::EMPTY);
            let lock = || recorder.lock().unwrap_or_else(PoisonError::into_inner);
            lock().holder_groups.selection = GroupSelection::AwaitingDrift(Vec::new());
            for id in &ids {
                let target_only = extent.only_target_changed(black_box(&current));
                let group = vec![*id];
                lock().holder_groups.add(target_only, group);
            }
            lock().holder_groups.select(&ids[..1]);
            let purposes = [
                MergePurpose::HolderFiles,
                MergePurpose::Containment,
                MergePurpose::PreviousClaim,
                MergePurpose::ScopedPatch,
                MergePurpose::Checkpoint,
                MergePurpose::ManualMerge,
                MergePurpose::UncoveredWork,
            ];
            for index in 0..200 {
                lock().add_merge(purposes[index % purposes.len()], Duration::from_millis(1));
            }
            let record = lock().clone();
            black_box(serde_json::to_vec(&record)?);
            let elapsed = Duration::try_from(clock_gettime(ClockId::ThreadCPUTime) - start)?;
            smallest = smallest.min(elapsed);
        }
        println!(
            "Added processor time for merge numbers = {} µs",
            smallest.as_micros()
        );
        assert!(smallest < Duration::from_micros(100));
        Ok(())
    }
}
