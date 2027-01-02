//! Measure record loads and transaction work for one command, including its gate worker.

use std::cell::Cell;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use serde::Serialize;
use serde::Serializer;
use serde::ser::SerializeStruct as _;

use crate::constants::MAX_COUNTER_UPDATES;
use crate::constants::MAX_TIMER_INTERVALS;
use crate::ids::JournalByteOffset;
use crate::ids::ReservationId;
use crate::pass_times::PassTimes;
use crate::reservation::LeftClaimBranch;
use crate::reservation::MergeExtent;
use crate::reservation::MergeExtentKey;

pub(crate) static RECORD_WORK: RecordWork = RecordWork::new();

thread_local! {
    static NESTED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

#[derive(Serialize)]
pub(crate) struct RecordWork {
    pub(crate) validator_us:     Timer,
    pub(crate) small_load_us:    Timer,
    pub(crate) complete_load_us: Timer,
    pub(crate) history_probe_us: Timer,
    pub(crate) stale_scope_us:   Timer,
    stale_comparisons:           StaleComparisons,
    checkpoint_loads:            Counter,
    #[serde(serialize_with = "verified_maximum")]
    checkpoint_bytes:            Counter,
    pub(crate) tail_records:     Counter,
    pub(crate) tail_bytes:       Counter,
    pub(crate) conclude_us:      Timer,
    pub(crate) compaction_us:    Timer,
}

impl RecordWork {
    const fn new() -> Self {
        Self {
            validator_us:      Timer::new(),
            small_load_us:     Timer::new(),
            complete_load_us:  Timer::new(),
            history_probe_us:  Timer::new(),
            stale_scope_us:    Timer::new(),
            stale_comparisons: StaleComparisons {
                started:   AtomicU64::new(0),
                finished:  AtomicU64::new(0),
                target:    ComparisonSum::new(),
                protected: ComparisonSum::new(),
            },
            checkpoint_loads:  Counter::new(),
            checkpoint_bytes:  Counter::new(),
            tail_records:      Counter::new(),
            tail_bytes:        Counter::new(),
            conclude_us:       Timer::new(),
            compaction_us:     Timer::new(),
        }
    }

    pub(crate) fn comparisons(&self) -> ComparisonPass<'_> {
        if !PassTimes::enabled() {
            return ComparisonPass::Inactive;
        }
        let totals = &self.stale_comparisons;
        // Only a successful pass calls `ComparisonPass::finish`. An error leaves the object
        // incomplete.
        totals.started.fetch_add(1, Ordering::Relaxed);
        ComparisonPass::Measuring(StaleObservations {
            totals,
            target: ComparisonTime::default(),
            protected: ComparisonTime::default(),
        })
    }

    pub(crate) fn absent(&self) -> bool {
        self.checkpoint_loads.attempts.load(Ordering::Relaxed) == 0
            && self.tail_bytes.attempts.load(Ordering::Relaxed) == 0
    }

    pub(crate) fn checkpoint_load(&self) {
        if let Admission::Accepted(counter) = self.checkpoint_loads.begin() {
            counter.add(1);
        }
    }

    pub(crate) fn checkpoint_size(&self, bytes: u64) {
        if let Admission::Accepted(counter) = self.checkpoint_bytes.begin() {
            counter.value.fetch_max(bytes, Ordering::Release);
            counter.finished.fetch_add(1, Ordering::Release);
        }
    }
}

/// Use the timestamps from `GateStep::switch`. In `NESTED`, replace child times with
/// the full parent time so that a transaction excludes each interval once.
pub(crate) enum NamedStep {
    Inactive,
    Running { start: Instant, prior: Duration },
}

impl NamedStep {
    pub(crate) fn start(start: Instant) -> Self {
        if PassTimes::enabled() {
            Self::Running {
                start,
                prior: NESTED.get(),
            }
        } else {
            Self::Inactive
        }
    }

    pub(crate) fn finish(&self, end: Instant) {
        if let Self::Running { start, prior } = self {
            NESTED.set(*prior + end.duration_since(*start));
        }
    }
}

/// A streamed read uses the replay offsets and the final incomplete record.
pub(crate) struct StreamStart {
    offset:  JournalByteOffset,
    records: u64,
    read:    Admission<'static, Counter>,
    replay:  Admission<'static, Counter>,
}

impl StreamStart {
    pub(crate) fn new(offset: JournalByteOffset, records: u64) -> Self {
        Self {
            offset,
            records,
            read: RECORD_WORK.tail_bytes.begin(),
            replay: RECORD_WORK.tail_records.begin(),
        }
    }

    pub(crate) fn finish(self, end: JournalByteOffset, records: u64, trailing: usize) {
        if let Admission::Accepted(counter) = self.read
            && let Some(length) = u64::from(end).checked_sub(u64::from(self.offset))
            && let Ok(extra) = u64::try_from(trailing)
            && let Some(bytes) = length.checked_add(extra)
        {
            counter.add(bytes);
        }
        self.replay.applied(self.records, records);
    }
}

type Counter = Measurement<MAX_COUNTER_UPDATES, 1>;
type Timer = Measurement<MAX_TIMER_INTERVALS, 1000>;

pub(crate) enum Admission<'a, T> {
    Skipped,
    Accepted(&'a T),
}

impl Admission<'_, Counter> {
    pub(crate) fn read_bytes(self, length: usize) {
        if let Self::Accepted(counter) = self
            && let Ok(bytes) = u64::try_from(length)
        {
            counter.add(bytes);
        }
    }

    pub(crate) fn applied(self, before: u64, after: u64) {
        if let Self::Accepted(counter) = self
            && let Some(count) = after.checked_sub(before)
        {
            counter.add(count);
        }
    }
}

/// A timer sums nanoseconds before conversion to whole microseconds.
pub(crate) struct Measurement<const LIMIT: u64, const DIVISOR: u64> {
    attempts: AtomicU64,
    finished: AtomicU64,
    value:    AtomicU64,
}

impl<const LIMIT: u64, const DIVISOR: u64> Measurement<LIMIT, DIVISOR> {
    const fn new() -> Self {
        Self {
            attempts: AtomicU64::new(0),
            finished: AtomicU64::new(0),
            value:    AtomicU64::new(0),
        }
    }

    pub(crate) fn begin(&self) -> Admission<'_, Self> {
        if PassTimes::enabled() && self.attempts.fetch_add(1, Ordering::Relaxed) < LIMIT {
            Admission::Accepted(self)
        } else {
            Admission::Skipped
        }
    }

    fn add(&self, amount: u64) {
        let previous = self.value.fetch_add(amount, Ordering::Release);
        if previous.checked_add(amount).is_some() {
            self.finished.fetch_add(1, Ordering::Release);
        }
    }
}

impl<const LIMIT: u64, const DIVISOR: u64> Serialize for Measurement<LIMIT, DIVISOR> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Read `attempts` last. A release of `value` or `finished` also shows its attempt, so a
        // retry cannot hide an earlier failure.
        let finished = self.finished.load(Ordering::Acquire);
        let value = self.value.load(Ordering::Acquire);
        if self.attempts.load(Ordering::Relaxed) == finished {
            serializer.serialize_u64(value / DIVISOR)
        } else {
            serializer.serialize_none()
        }
    }
}

pub(crate) enum Interval<'a> {
    Inactive,
    Running {
        timer: &'a Timer,
        start: Instant,
        prior: Duration,
    },
}

impl Timer {
    #[cfg(test)]
    pub(crate) fn finished_intervals(&self) -> u64 { self.finished.load(Ordering::Acquire) }

    pub(crate) fn start(&self) -> Interval<'_> {
        if let Admission::Accepted(timer) = self.begin() {
            Interval::Running {
                timer,
                start: Instant::now(),
                prior: NESTED.get(),
            }
        } else {
            Interval::Inactive
        }
    }
}

impl Drop for Interval<'_> {
    fn drop(&mut self) {
        if let Self::Running {
            timer,
            start,
            prior,
        } = self
            && let Some(nested) = NESTED.get().checked_sub(*prior)
            && let Some(elapsed) = start.elapsed().checked_sub(nested)
            && let Ok(ns) = u64::try_from(elapsed.as_nanos())
        {
            timer.add(ns);
        }
    }
}

fn verified_maximum<S: Serializer>(counter: &Counter, serializer: S) -> Result<S::Ok, S::Error> {
    if counter.finished.load(Ordering::Relaxed) == 0 {
        serializer.serialize_none()
    } else {
        counter.serialize(serializer)
    }
}

#[derive(Default)]
struct ComparisonTime {
    count:   u64,
    elapsed: Duration,
}

impl ComparisonTime {
    fn add(&mut self, elapsed: Duration) {
        self.count += 1;
        self.elapsed += elapsed;
    }
}

struct ComparisonSum {
    count: AtomicU64,
    nanos: AtomicU64,
}

impl ComparisonSum {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            nanos: AtomicU64::new(0),
        }
    }

    fn add(&self, time: &ComparisonTime) {
        self.count.fetch_add(time.count, Ordering::Release);
        self.nanos.fetch_add(
            u64::try_from(time.elapsed.as_nanos()).unwrap_or(u64::MAX),
            Ordering::Release,
        );
    }

    fn micros(&self) -> u64 { self.nanos.load(Ordering::Acquire) / 1000 }
}

/// The greatest difference in a group determines its reason.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ComparisonReason {
    Unchanged,
    TargetOnly,
    Other,
}

impl ComparisonReason {
    pub(crate) fn for_group<'a>(
        current: &MergeExtentKey,
        shares: impl IntoIterator<Item = (&'a MergeExtent, Option<&'a LeftClaimBranch>)>,
    ) -> Self {
        let mut reason = Self::Unchanged;
        for (extent, left) in shares {
            let (MergeExtent::Empty { key } | MergeExtent::Protected { key, .. }) = extent else {
                return Self::Other;
            };
            if key.head != current.head
                || key.working_tree != current.working_tree
                || key.reservation_group != current.reservation_group
                || key.left_branch.as_ref() != left
            {
                return Self::Other;
            }
            if key.trunk != current.trunk {
                reason = reason.max(Self::TargetOnly);
            }
        }
        reason
    }
}

#[derive(Clone, Default)]
pub(crate) struct HolderGroups {
    started:     u64,
    target_only: u64,
    unchanged:   u64,
    other:       u64,
    selection:   GroupSelection,
}

#[derive(Clone, Default)]
enum GroupSelection {
    #[default]
    Unspecified,
    AwaitingDrift(Vec<Vec<ReservationId>>),
    Requested {
        ids:             Vec<ReservationId>,
        outside_request: u64,
    },
}

impl HolderGroups {
    pub(crate) const fn is_empty(&self) -> bool { self.started == 0 }

    pub(crate) const fn start(&mut self) { self.started += 1; }

    pub(crate) fn await_drift(&mut self) {
        self.selection = GroupSelection::AwaitingDrift(Vec::new());
    }

    pub(crate) fn finish(&mut self, reason: ComparisonReason, group: Vec<ReservationId>) {
        match reason {
            ComparisonReason::TargetOnly => self.target_only += 1,
            ComparisonReason::Unchanged => self.unchanged += 1,
            ComparisonReason::Other => self.other += 1,
        }
        match &mut self.selection {
            GroupSelection::Unspecified => {},
            GroupSelection::AwaitingDrift(groups) => groups.push(group),
            GroupSelection::Requested {
                ids,
                outside_request,
            } => {
                if group.iter().all(|id| !ids.contains(id)) {
                    *outside_request += 1;
                }
            },
        }
    }

    pub(crate) fn discard_selection(&mut self) { self.selection = GroupSelection::Unspecified; }

    pub(crate) fn select(&mut self, ids: Vec<ReservationId>) {
        let mut outside_request = 0;
        if let GroupSelection::AwaitingDrift(groups) = &self.selection {
            for group in groups {
                if group.iter().all(|id| !ids.contains(id)) {
                    outside_request += 1;
                }
            }
        }
        self.selection = GroupSelection::Requested {
            ids,
            outside_request,
        };
    }
}

impl Serialize for HolderGroups {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Each completed comparison contributes to exactly one count.
        if self.started != self.target_only + self.unchanged + self.other {
            return serializer.serialize_none();
        }
        let selected = matches!(self.selection, GroupSelection::Requested { .. });
        let mut totals = serializer.serialize_struct("HolderGroups", 3 + usize::from(selected))?;
        totals.serialize_field("target_only", &self.target_only)?;
        totals.serialize_field("unchanged", &self.unchanged)?;
        totals.serialize_field("other", &self.other)?;
        if let GroupSelection::Requested {
            outside_request, ..
        } = &self.selection
        {
            totals.serialize_field("outside_request", outside_request)?;
        }
        totals.end()
    }
}

struct StaleComparisons {
    started:   AtomicU64,
    finished:  AtomicU64,
    target:    ComparisonSum,
    protected: ComparisonSum,
}

impl Serialize for StaleComparisons {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Release and acquire make each total publish the start and each finish publish all totals.
        let finished = self.finished.load(Ordering::Acquire);
        let target_count = self.target.count.load(Ordering::Acquire);
        let target_us = self.target.micros();
        let protected_count = self.protected.count.load(Ordering::Acquire);
        let protected_us = self.protected.micros();
        let started = self.started.load(Ordering::Relaxed);
        if started != finished {
            return serializer.serialize_none();
        }
        let mut totals = serializer.serialize_struct("StaleComparisons", 4)?;
        totals.serialize_field("target_count", &target_count)?;
        totals.serialize_field("target_us", &target_us)?;
        totals.serialize_field("protected_count", &protected_count)?;
        totals.serialize_field("protected_us", &protected_us)?;
        totals.end()
    }
}

/// Keep this state with each shared result of `HolderScopeChanges::observe`, including errors.
pub(crate) enum TargetUse {
    ProtectedOnly(Duration),
    Required,
}

pub(crate) enum ComparisonPass<'a> {
    Inactive,
    Measuring(StaleObservations<'a>),
}

pub(crate) struct StaleObservations<'a> {
    totals:    &'a StaleComparisons,
    target:    ComparisonTime,
    protected: ComparisonTime,
}

impl ComparisonPass<'_> {
    pub(crate) fn target<T>(&mut self, observe: impl FnOnce() -> T) -> (T, TargetUse) {
        let Self::Measuring(pass) = self else {
            return (observe(), TargetUse::Required);
        };
        let start = Instant::now();
        let result = observe();
        let elapsed = start.elapsed();
        pass.target.add(elapsed);
        // `ComparisonPass::candidate` subtracts this time for the first unprotected reservation.
        // `TargetUse::Required` prevents another subtraction for the same key.
        pass.protected.add(elapsed);
        (result, TargetUse::ProtectedOnly(elapsed))
    }

    pub(crate) fn candidate(&mut self, usage: &mut TargetUse, protected: impl FnOnce() -> bool) {
        if let Self::Measuring(pass) = self
            && let TargetUse::ProtectedOnly(elapsed) = usage
            && !protected()
        {
            pass.protected.count -= 1;
            pass.protected.elapsed -= *elapsed;
            *usage = TargetUse::Required;
        }
    }

    pub(crate) fn finish(self) {
        if let Self::Measuring(pass) = self {
            pass.totals.target.add(&pass.target);
            pass.totals.protected.add(&pass.protected);
            pass.totals.finished.fetch_add(1, Ordering::Release);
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
    use std::time::Instant;

    use rustix::time::ClockId;
    use rustix::time::clock_gettime;
    use serde::Serialize;
    use serde_json::json;
    use serde_json::to_vec;

    use super::ComparisonPass;
    use super::ComparisonReason;
    use super::Counter;
    use super::HolderGroups;
    use super::NamedStep;
    use super::RecordWork;
    use super::TargetUse;
    use super::Timer;
    use crate::constants::MAX_COUNTER_UPDATES;
    use crate::constants::MAX_TIMER_INTERVALS;
    use crate::drift::WorkingTreeFingerprint;
    use crate::git::FinishedGit;
    use crate::git::MergePurpose;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ledger::JournalOperation;
    use crate::ledger::ObservedReservation;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::ScopeKind;
    use crate::pass_times::PassTimes;
    use crate::reconcile;
    use crate::reservation::HolderMergeExtentCoverage;
    use crate::reservation::LeftClaimBranch;
    use crate::reservation::MergeExtent;
    use crate::reservation::MergeExtentKey;
    use crate::reservation::ReservationRunStatus;

    #[derive(Serialize)]
    struct MeasuredCall<'a> {
        #[serde(skip_serializing_if = "RecordWork::absent")]
        record_work: &'a RecordWork,
    }

    #[test]
    fn incomplete_interval_and_excess_counter_update_give_null() -> Result<(), Box<dyn Error>> {
        PassTimes::enable();
        let timer = Timer::new();
        let interval = timer.start();
        assert!(serde_json::to_value(&timer)?.is_null());
        drop(interval);
        assert!(serde_json::to_value(&timer)?.is_u64());

        let counter = Counter::new();
        for _ in 0..MAX_COUNTER_UPDATES {
            counter.begin().applied(0, 1);
        }
        assert_eq!(serde_json::to_value(&counter)?, MAX_COUNTER_UPDATES);
        counter.begin().applied(0, 1);
        assert!(serde_json::to_value(&counter)?.is_null());
        Ok(())
    }

    #[test]
    fn added_cost_of_record_work_is_below_300_microseconds() -> Result<(), Box<dyn Error>> {
        PassTimes::enable();
        let targets = (0..90)
            .map(|index| format!("{index:040x}").parse::<GitObjectId>())
            .collect::<Result<Vec<_>, _>>()?;
        let mut files = Vec::new();
        for index in 0..20 {
            files.push(ReservationScope::file(
                format!("src/file{index}.rs").parse()?,
            ));
        }
        let mut protected = vec![files.last().ok_or("missing reserved file")?.clone()];
        let scopes = ReservationScopeSet::try_from(files)?;
        for index in 0..19 {
            protected.push(ReservationScope::file(
                format!("src/other{index}.rs").parse()?,
            ));
        }
        let share = MergeExtent::NotDerived {
            protection: ReservationScopeSet::try_from(protected)?,
        };
        measure_record_cost("", Duration::from_micros(300), |pass| {
            for target in &targets {
                let (_, mut usage) = pass.target(|| black_box(target));
                pass.candidate(&mut usage, || {
                    reconcile::measured_protection(&share, &scopes)
                });
            }
        })
    }

    #[test]
    fn added_cost_of_record_work_on_the_long_way_is_below_400_microseconds()
    -> Result<(), Box<dyn Error>> {
        PassTimes::enable();
        let mut reserved = Vec::new();
        let mut protected = Vec::new();
        for index in 0..19 {
            reserved.push(ReservationScope::file(
                format!("src/file{index}.rs").parse()?,
            ));
        }
        reserved.push(ReservationScope {
            path: "src/lib".parse()?,
            kind: ScopeKind::Tree,
        });
        for index in 0..20 {
            let folder = if index < 10 { "src" } else { "src/lib" };
            protected.push(ReservationScope::file(
                format!("{folder}/other{index}.rs").parse()?,
            ));
        }
        let scopes = ReservationScopeSet::try_from(reserved)?;
        let share = MergeExtent::NotDerived {
            protection: ReservationScopeSet::try_from(protected)?,
        };
        let mut targets = Vec::new();
        let mut operations = Vec::new();
        for _ in 0..80 {
            let reservation_id = ReservationId::new();
            targets.push(reservation_id);
            let observed = ObservedReservation {
                reservation_id,
                run_status: ReservationRunStatus::Editing,
            };
            operations.push(JournalOperation::HolderMergeExtentObserved {
                extent:       share.clone(),
                reservations: observed.into(),
            });
        }
        measure_record_cost(", long way", Duration::from_micros(400), |pass| {
            for &target in &targets {
                let (id, mut usage) = pass.target(|| black_box(target));
                pass.candidate(&mut usage, || {
                    reconcile::planned_merge_extent(id, &operations)
                        .is_some_and(|extent| reconcile::measured_protection(extent, &scopes))
                });
                assert!(matches!(usage, TargetUse::ProtectedOnly(_)));
            }
        })
    }

    fn measure_record_cost(
        case: &str,
        limit: Duration,
        candidates: impl Fn(&mut ComparisonPass<'_>),
    ) -> Result<(), Box<dyn Error>> {
        let mut smallest = Duration::MAX;
        for _ in 0..8 {
            let start = clock_gettime(ClockId::ThreadCPUTime);
            let work = RecordWork::new();
            for _ in 0..MAX_TIMER_INTERVALS {
                let validator = work.validator_us.start();
                let now = Instant::now();
                NamedStep::start(now).finish(now);
                drop(validator);
                drop(work.small_load_us.start());
                drop(work.complete_load_us.start());
                drop(work.history_probe_us.start());
                drop(work.stale_scope_us.start());
                drop(work.conclude_us.start());
                drop(work.compaction_us.start());
            }
            for size in 1..=MAX_COUNTER_UPDATES {
                work.checkpoint_load();
                work.checkpoint_size(size);
                work.tail_bytes.begin().read_bytes(1024);
                work.tail_records.begin().applied(0, size);
            }
            let mut pass = work.comparisons();
            candidates(&mut pass);
            pass.finish();
            black_box(to_vec(&MeasuredCall { record_work: &work })?);
            let elapsed = Duration::try_from(clock_gettime(ClockId::ThreadCPUTime) - start)?;
            smallest = smallest.min(elapsed);
        }
        println!(
            "Added processor time for the record numbers of one call{case} = {} µs",
            smallest.as_micros()
        );
        assert!(smallest < limit);
        Ok(())
    }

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
        let scopes = ReservationScopeSet::try_from(vec![ReservationScope::file("file".parse()?)])?;
        let left = LeftClaimBranch {
            tip:    "3333333333333333333333333333333333333333".parse()?,
            scopes: scopes.clone(),
        };
        let empty = MergeExtent::Empty {
            key: target.clone(),
        };
        target.left_branch = Some(left.clone());
        let protected = MergeExtent::Protected {
            key:    target,
            scopes: scopes.clone(),
        };
        let mut same = current.clone();
        same.left_branch = Some(left.clone());
        let unchanged = MergeExtent::Protected {
            key:    same,
            scopes: scopes.clone(),
        };
        assert_eq!(
            ComparisonReason::for_group(&current, [(&empty, None), (&unchanged, Some(&left))]),
            ComparisonReason::TargetOnly
        );
        let missing = MergeExtent::NotDerived { protection: scopes };
        let requested = ReservationId::new();
        let other = ReservationId::new();
        let mut groups = HolderGroups::default();
        groups.await_drift();
        let mut release = HolderGroups::default();
        release.select(vec![requested]);
        for (extent, fresh, expected, ids) in [
            (empty, None, ComparisonReason::TargetOnly, vec![requested]),
            (
                unchanged,
                Some(&left),
                ComparisonReason::Unchanged,
                vec![requested],
            ),
            (
                protected,
                Some(&left),
                ComparisonReason::TargetOnly,
                vec![other, requested],
            ),
            (
                MergeExtent::Empty { key: holder },
                None,
                ComparisonReason::Other,
                vec![requested],
            ),
            (
                MergeExtent::Empty { key: both },
                None,
                ComparisonReason::Other,
                vec![requested],
            ),
            (missing, None, ComparisonReason::Other, vec![other]),
        ] {
            let reason = ComparisonReason::for_group(&current, [(&extent, fresh)]);
            assert_eq!(reason, expected);
            release.start();
            release.finish(reason, ids.clone());
            groups.start();
            groups.finish(reason, ids);
            if expected == ComparisonReason::TargetOnly {
                assert_eq!(serde_json::to_value(&release)?["outside_request"], 0);
            }
        }
        let mut board = HolderGroups::default();
        board.start();
        assert!(serde_json::to_value(&board)?.is_null());
        board.finish(ComparisonReason::TargetOnly, vec![other]);
        assert_eq!(
            serde_json::to_value(board)?,
            json!({"target_only": 1, "unchanged": 0, "other": 0})
        );
        let mut failed = groups.clone();
        failed.discard_selection();
        let failed = serde_json::to_value(failed)?;
        assert!(failed.get("outside_request").is_none());
        let mut unreserved = groups.clone();
        unreserved.select(Vec::new());
        assert_eq!(serde_json::to_value(unreserved)?["outside_request"], 6);
        groups.select(vec![requested]);
        let expected = json!({"target_only": 2, "unchanged": 1, "other": 3, "outside_request": 1});
        assert_eq!(serde_json::to_value(groups)?, expected);
        assert_eq!(serde_json::to_value(release)?, expected);
        Ok(())
    }

    // One call can use 1 ms for all new numbers, less 429 µs measured for the others:
    // 310 µs for the holder reads and 119 µs for the record.
    #[test]
    fn added_cost_of_merge_numbers_is_below_500_microseconds() -> Result<(), Box<dyn Error>> {
        let current = current_key()?;
        let mut old = current.clone();
        old.trunk = current.head.clone();
        let extent = MergeExtent::Empty { key: old };
        let ids = (0..90).map(|_| ReservationId::new()).collect::<Vec<_>>();
        let mut smallest = Duration::MAX;
        for _ in 0..8 {
            let start = clock_gettime(ClockId::ThreadCPUTime);
            let recorder = Mutex::new((FinishedGit::EMPTY, HolderGroups::default()));
            let lock = || recorder.lock().unwrap_or_else(PoisonError::into_inner);
            lock().1.await_drift();
            for id in &ids {
                lock().1.start();
                let reason = ComparisonReason::for_group(black_box(&current), [(&extent, None)]);
                let group = vec![*id];
                lock().1.finish(reason, group);
            }
            lock().1.select(vec![ids[0]]);
            let purposes = [
                MergePurpose::HolderFiles,
                MergePurpose::Containment,
                MergePurpose::PreviousClaim,
                MergePurpose::ScopedPatch,
                MergePurpose::Checkpoint,
                MergePurpose::KeptCommitProof,
                MergePurpose::ManualMerge,
                MergePurpose::UncoveredWork,
            ];
            for index in 0..200 {
                lock()
                    .0
                    .add_merge(purposes[index % purposes.len()], Duration::from_millis(1));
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
        assert!(smallest < Duration::from_micros(500));
        Ok(())
    }
}
