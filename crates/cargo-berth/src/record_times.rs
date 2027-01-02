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
use crate::pass_times::PassTimes;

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
    use std::time::Duration;
    use std::time::Instant;

    use rustix::time::ClockId;
    use rustix::time::clock_gettime;
    use serde::Serialize;
    use serde_json::to_vec;

    use super::ComparisonPass;
    use super::Counter;
    use super::NamedStep;
    use super::RecordWork;
    use super::TargetUse;
    use super::Timer;
    use crate::constants::MAX_COUNTER_UPDATES;
    use crate::constants::MAX_TIMER_INTERVALS;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ledger::JournalOperation;
    use crate::ledger::ObservedReservation;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::ScopeKind;
    use crate::pass_times::PassTimes;
    use crate::reconcile;
    use crate::reservation::MergeExtent;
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
}
