//! Time the work of each holder reader without a shared recorder lock.

use std::cell::RefCell;
#[cfg(target_os = "linux")]
use std::fs::File;
#[cfg(target_os = "linux")]
use std::os::unix::fs::FileExt as _;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use rustix::time::ClockId;
use rustix::time::Timespec;
use rustix::time::clock_gettime;
use serde::Serialize;
use serde::Serializer;

use crate::pass_times::PassTimes;

#[derive(Clone, Copy, Default)]
struct Milliseconds(Duration);

impl Serialize for Milliseconds {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u128(self.0.as_millis())
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(untagged)]
enum QueueTime {
    Known(Milliseconds),
    Unknown,
}

impl Default for QueueTime {
    fn default() -> Self { Self::Known(Milliseconds::default()) }
}

impl QueueTime {
    const fn unknown(&self) -> bool { matches!(self, Self::Unknown) }

    fn add(&mut self, elapsed: Self) {
        if let (Self::Known(total), Self::Known(time)) = (&mut *self, elapsed) {
            total.0 += time.0;
        } else {
            *self = Self::Unknown;
        }
    }

    const fn since(self, start: Self) -> Self {
        if let (Self::Known(end), Self::Known(begin)) = (self, start)
            && let Some(time) = end.0.checked_sub(begin.0)
        {
            return Self::Known(Milliseconds(time));
        }
        Self::Unknown
    }
}

enum Scheduler {
    #[cfg(target_os = "linux")]
    Available(File),
    Unavailable,
}

impl Scheduler {
    // `schedstat` has three decimal `u64` values, two spaces and a newline.
    #[cfg(target_os = "linux")]
    const SCHEDSTAT_CAPACITY: usize = 3 * 20 + 3;

    #[cfg(target_os = "linux")]
    fn open() -> Self {
        File::open("/proc/thread-self/schedstat").map_or(Self::Unavailable, Self::Available)
    }

    #[cfg(not(target_os = "linux"))]
    const fn open() -> Self { Self::Unavailable }

    #[cfg(not(target_os = "linux"))]
    const fn sample(&self) -> SchedulerSample {
        match self {
            Self::Unavailable => SchedulerSample::Unavailable,
        }
    }

    #[cfg(target_os = "linux")]
    fn sample(&self) -> SchedulerSample {
        let Self::Available(file) = self else {
            return SchedulerSample::Unavailable;
        };
        let mut bytes = [0; Self::SCHEDSTAT_CAPACITY];
        file.read_at(&mut bytes, 0)
            .map_or(SchedulerSample::Unavailable, |size| SchedulerSample::Read {
                bytes,
                size,
            })
    }
}

enum SchedulerSample {
    #[cfg(target_os = "linux")]
    Read {
        bytes: [u8; Scheduler::SCHEDSTAT_CAPACITY],
        size:  usize,
    },
    Unavailable,
}

impl SchedulerSample {
    #[cfg(target_os = "linux")]
    fn queue(&self) -> QueueTime {
        if let Self::Read { bytes, size } = self
            && let Ok(line) = str::from_utf8(&bytes[..*size])
            && let Some(value) = line.split_ascii_whitespace().nth(1)
            && let Ok(ns) = value.parse()
        {
            return QueueTime::Known(Milliseconds(Duration::from_nanos(ns)));
        }
        QueueTime::Unknown
    }

    #[cfg(not(target_os = "linux"))]
    const fn queue(&self) -> QueueTime {
        match self {
            Self::Unavailable => QueueTime::Unknown,
        }
    }
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct LockTimes {
    count:   u64,
    wait_ms: Milliseconds,
    held_ms: Milliseconds,
}

static COUNT: AtomicU64 = AtomicU64::new(0);
static WAIT_NS: AtomicU64 = AtomicU64::new(0);
static HELD_NS: AtomicU64 = AtomicU64::new(0);

impl LockTimes {
    pub(crate) fn snapshot() -> Self {
        Self {
            count:   COUNT.load(Ordering::Relaxed),
            wait_ms: Milliseconds(Duration::from_nanos(WAIT_NS.load(Ordering::Relaxed))),
            held_ms: Milliseconds(Duration::from_nanos(HELD_NS.load(Ordering::Relaxed))),
        }
    }

    fn add(&mut self, other: &Self) {
        self.count += other.count;
        self.wait_ms.0 += other.wait_ms.0;
        self.held_ms.0 += other.held_ms.0;
    }
}

#[derive(Clone, Default, Serialize)]
struct ReaderLock {
    #[serde(flatten)]
    times:             LockTimes,
    held_processor_ms: Milliseconds,
}

impl ReaderLock {
    fn add(&mut self, other: &Self) {
        self.times.add(&other.times);
        self.held_processor_ms.0 += other.held_processor_ms.0;
    }
}

#[derive(Clone, Default, Serialize)]
struct OpenTimes {
    #[serde(flatten)]
    lock:          ReaderLock,
    #[serde(skip_serializing_if = "QueueTime::unknown")]
    held_queue_ms: QueueTime,
}

#[derive(Clone, Default, Serialize)]
struct IndexTimes {
    count:        usize,
    ms:           Milliseconds,
    processor_ms: Milliseconds,
}

#[derive(Clone, Serialize)]
pub(crate) struct HolderReads {
    pub(crate) pass:   usize,
    #[serde(flatten)]
    pub(crate) totals: Box<ReaderTotals>,
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct ReaderTotals {
    readers:        usize,
    selected:       usize,
    complete:       usize,
    promoted:       usize,
    ms:             Milliseconds,
    processor_ms:   Milliseconds,
    #[serde(skip_serializing_if = "QueueTime::unknown")]
    queue_ms:       QueueTime,
    setup:          ReaderLock,
    open:           OpenTimes,
    other_lock:     LockTimes,
    index:          IndexTimes,
    shared_wait_ms: Milliseconds,
}

struct Reader {
    scheduler: Scheduler,
    totals:    Box<ReaderTotals>,
}

thread_local! {
    static READER: RefCell<ReaderState> = const { RefCell::new(ReaderState::Inactive) };
}

enum ReaderState {
    Inactive,
    Running(Reader),
}

impl ReaderState {
    const fn active(&self) -> bool { matches!(self, Self::Running(_)) }

    fn sample() -> SchedulerSample {
        READER.with_borrow(|current| match current {
            Self::Running(reader) => reader.scheduler.sample(),
            Self::Inactive => SchedulerSample::Unavailable,
        })
    }
}

pub(crate) enum ReaderTime {
    Unmeasured,
    Complete(Box<ReaderTotals>),
}

impl ReaderTime {
    pub(crate) fn measure<T>(work: impl FnOnce() -> T) -> (T, Self) {
        if !PassTimes::enabled() {
            return (work(), Self::Unmeasured);
        }
        let start = Instant::now();
        let cpu = processor();
        let scheduler = Scheduler::open();
        let queue = scheduler.sample().queue();
        READER.set(ReaderState::Running(Reader {
            scheduler,
            totals: Box::default(),
        }));
        let result = work();
        let ReaderState::Running(Reader {
            scheduler,
            mut totals,
        }) = READER.replace(ReaderState::Inactive)
        else {
            return (result, Self::Unmeasured);
        };
        totals.queue_ms = scheduler.sample().queue().since(queue);
        if totals.queue_ms.unknown() {
            totals.open.held_queue_ms = QueueTime::Unknown;
        }
        totals.processor_ms.0 = processor_elapsed(cpu, processor());
        totals.ms.0 = start.elapsed();
        totals.readers = 1;
        (result, Self::Complete(totals))
    }

    pub(crate) fn include(&mut self, reader_time: Self) {
        if let Self::Complete(totals) = reader_time {
            match self {
                Self::Unmeasured => *self = Self::Complete(totals),
                Self::Complete(previous) => previous.add(&totals),
            }
        }
    }
}

impl ReaderTotals {
    pub(crate) fn add(&mut self, reader: &Self) {
        self.readers += reader.readers;
        self.selected += reader.selected;
        self.complete += reader.complete;
        self.promoted += reader.promoted;
        self.ms.0 += reader.ms.0;
        self.processor_ms.0 += reader.processor_ms.0;
        self.queue_ms.add(reader.queue_ms);
        self.setup.add(&reader.setup);
        self.open.lock.add(&reader.open.lock);
        self.open.held_queue_ms.add(reader.open.held_queue_ms);
        self.other_lock.add(&reader.other_lock);
        self.index.count += reader.index.count;
        self.index.ms.0 += reader.index.ms.0;
        self.index.processor_ms.0 += reader.index.processor_ms.0;
        self.shared_wait_ms.0 += reader.shared_wait_ms.0;
    }
}

pub(crate) enum StatusRead {
    Selected,
    Complete,
    Promoted,
}

impl StatusRead {
    pub(crate) fn record(self) {
        if PassTimes::enabled() {
            READER.with_borrow_mut(|current| {
                if let ReaderState::Running(reader) = current {
                    let totals = &mut reader.totals;
                    match self {
                        Self::Selected => totals.selected += 1,
                        Self::Complete => totals.complete += 1,
                        Self::Promoted => totals.promoted += 1,
                    }
                }
            });
        }
    }
}

pub(crate) enum LockAcquisition {
    Process,
    #[cfg(test)]
    Immediate,
}

pub(crate) enum LockSite {
    Setup,
    Open,
    Other,
}

pub(crate) struct LockRequest {
    site:    LockSite,
    request: Instant,
}

pub(crate) struct LockSamples {
    acquired: Instant,
    ended:    Instant,
    detail:   LockDetail,
}

enum LockDetail {
    WallTime,
    Reader {
        before:      Timespec,
        after:       Timespec,
        start_queue: SchedulerSample,
        end_queue:   SchedulerSample,
    },
}

impl LockSite {
    pub(crate) fn request(self) -> LockRequest {
        let site = if READER.with_borrow(ReaderState::active) {
            self
        } else {
            Self::Other
        };
        LockRequest {
            site,
            request: Instant::now(),
        }
    }
}

impl LockRequest {
    fn scheduler_sample(&self) -> SchedulerSample {
        match self.site {
            LockSite::Open => ReaderState::sample(),
            LockSite::Setup | LockSite::Other => SchedulerSample::Unavailable,
        }
    }

    pub(crate) fn hold<T>(&self, operation: impl FnOnce() -> T) -> (T, LockSamples) {
        let acquired = Instant::now();
        if matches!(self.site, LockSite::Other) {
            let result = operation();
            let ended = Instant::now();
            return (
                result,
                LockSamples {
                    acquired,
                    ended,
                    detail: LockDetail::WallTime,
                },
            );
        }
        let start_queue = self.scheduler_sample();
        let before = processor();
        let result = operation();
        let ended = Instant::now();
        let after = processor();
        let end_queue = self.scheduler_sample();
        (
            result,
            LockSamples {
                acquired,
                ended,
                detail: LockDetail::Reader {
                    before,
                    after,
                    start_queue,
                    end_queue,
                },
            },
        )
    }

    pub(crate) fn record(self, samples: LockSamples) {
        let held = samples.ended.duration_since(samples.acquired);
        let wait = samples.acquired.duration_since(self.request);
        READER.with_borrow_mut(|current| {
            let ReaderState::Running(reader) = current else {
                COUNT.fetch_add(1, Ordering::Relaxed);
                WAIT_NS.fetch_add(
                    u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
                HELD_NS.fetch_add(
                    u64::try_from(held.as_nanos()).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
                return;
            };
            let totals = &mut reader.totals;
            let lock = match samples.detail {
                LockDetail::WallTime => &mut totals.other_lock,
                LockDetail::Reader {
                    before,
                    after,
                    start_queue,
                    end_queue,
                } => {
                    let detail = if matches!(self.site, LockSite::Open) {
                        totals
                            .open
                            .held_queue_ms
                            .add(end_queue.queue().since(start_queue.queue()));
                        &mut totals.open.lock
                    } else {
                        &mut totals.setup
                    };
                    detail.held_processor_ms.0 += processor_elapsed(before, after);
                    &mut detail.times
                },
            };
            lock.count += 1;
            lock.wait_ms.0 += wait;
            lock.held_ms.0 += held;
        });
    }
}

fn processor() -> Timespec { clock_gettime(ClockId::ThreadCPUTime) }

fn processor_elapsed(start: Timespec, end: Timespec) -> Duration {
    Duration::try_from(end - start).unwrap_or_default()
}

pub(crate) fn index<T>(read: impl FnOnce() -> T) -> T {
    if !PassTimes::enabled() || !READER.with_borrow(ReaderState::active) {
        return read();
    }
    let start = Instant::now();
    let cpu = processor();
    let result = read();
    let elapsed = processor_elapsed(cpu, processor());
    READER.with_borrow_mut(|current| {
        if let ReaderState::Running(reader) = current {
            let index = &mut reader.totals.index;
            index.count += 1;
            index.ms.0 += start.elapsed();
            index.processor_ms.0 += elapsed;
        }
    });
    result
}

pub(crate) fn shared_wait<T>(wait: impl FnOnce() -> T) -> T {
    if !PassTimes::enabled() {
        return wait();
    }
    let start = Instant::now();
    let result = wait();
    READER.with_borrow_mut(|current| {
        if let ReaderState::Running(reader) = current {
            reader.totals.shared_wait_ms.0 += start.elapsed();
        }
    });
    result
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::io;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use super::LockAcquisition;
    use super::LockSite;
    use super::ReaderTime;
    use super::StatusRead;
    use super::index;
    use super::processor;
    use super::shared_wait;
    use crate::git;
    use crate::pass_times::DecisionTime;
    use crate::pass_times::PassTimes;

    #[test]
    fn a_reader_waits_for_the_spawn_lock_and_times_its_use() -> Result<(), Box<dyn Error>> {
        PassTimes::enable();
        let release = AtomicBool::new(false);
        let (acquired_after_signal, reader_time) = thread::scope(|scope| -> io::Result<_> {
            let (attempt, waiting) = LockSite::Open.observed(|| release.load(Ordering::Acquire));
            let (worker, contended) = git::with_spawn_lock(|| {
                let worker = scope.spawn(|| ReaderTime::measure(attempt));
                let contended = waiting();
                release.store(true, Ordering::Release);
                (worker, contended)
            })?;
            let completed = worker
                .join()
                .map_err(|_| io::Error::other("reader panic"))?;
            assert!(contended?);
            Ok(completed)
        })?;
        assert!(acquired_after_signal?);
        let ReaderTime::Complete(totals) = reader_time else {
            return Err("missing reader time".into());
        };
        let lock = totals.open.lock.times;
        assert_eq!(lock.count, 1);
        assert!(lock.wait_ms.0 > Duration::ZERO);
        assert!(lock.held_ms.0 > Duration::ZERO);
        Ok(())
    }

    fn processor_time() -> io::Result<Duration> {
        Duration::try_from(processor()).map_err(io::Error::other)
    }

    fn elapsed_since(start: Duration) -> io::Result<Duration> {
        processor_time()?
            .checked_sub(start)
            .ok_or_else(|| io::Error::other("processor clock moved backwards"))
    }

    fn measure_pass(expected_count: usize) -> io::Result<Duration> {
        let decision = DecisionTime::start();
        let DecisionTime::Timed { index: position } = decision else {
            return Err(io::Error::other("missing decision time"));
        };
        // Exclude `Scope::spawn` and `ScopedJoinHandle::join`.
        // `LockAcquisition::Immediate` keeps `LockRequest::hold` and skips the mutex and its
        // observer.
        let cost = thread::scope(|scope| -> io::Result<Duration> {
            let mut workers = Vec::new();
            for offset in 0..8 {
                workers.push(scope.spawn(move || -> io::Result<_> {
                    let start = processor_time()?;
                    let (outcome, reader_time) = ReaderTime::measure(|| -> io::Result<()> {
                        for _ in (offset..89).step_by(8) {
                            shared_wait(|| {});
                            StatusRead::Selected.record();
                            LockSite::Setup.run_with(LockAcquisition::Immediate, || {})?;
                            LockSite::Open.run_with(LockAcquisition::Immediate, || {})?;
                            index(|| {});
                        }
                        Ok(())
                    });
                    outcome?;
                    Ok((reader_time, elapsed_since(start)?))
                }));
            }
            let mut cost = Duration::ZERO;
            let mut reads = ReaderTime::Unmeasured;
            for worker in workers {
                let (reader_time, elapsed) = worker
                    .join()
                    .map_err(|_| io::Error::other("reader panic"))??;
                let start = processor_time()?;
                reads.include(reader_time);
                cost += elapsed + elapsed_since(start)?;
            }
            let start = processor_time()?;
            PassTimes::record_holders(reads);
            Ok(cost + elapsed_since(start)?)
        })?;
        drop(decision);
        let snapshot = PassTimes::snapshot();
        assert_eq!(snapshot.holder_reads.len(), expected_count);
        let Some(entry) = snapshot.holder_reads.last() else {
            return Err(io::Error::other("missing holder pass"));
        };
        assert_eq!(entry.pass, position);
        let totals = &entry.totals;
        assert_eq!(totals.readers, 8);
        assert_eq!(totals.selected, 89);
        assert_eq!(totals.setup.times.count, 89);
        assert_eq!(totals.open.lock.times.count, 89);
        assert_eq!(totals.index.count, 89);
        #[cfg(target_os = "linux")]
        {
            assert!(!totals.queue_ms.unknown());
            assert!(!totals.open.held_queue_ms.unknown());
        }
        Ok(cost)
    }

    #[test]
    fn added_cost_of_one_pass_is_less_than_one_millisecond() -> io::Result<()> {
        PassTimes::enable();
        drop(DecisionTime::start());
        let mut smallest = Duration::MAX;
        let mut largest = Duration::ZERO;
        for expected_count in 1..=8 {
            let cost = measure_pass(expected_count)?;
            smallest = smallest.min(cost);
            largest = largest.max(cost);
        }
        println!(
            "Added processor time for one pass = {} µs (largest = {} µs)",
            smallest.as_micros(),
            largest.as_micros()
        );
        assert!(smallest < Duration::from_millis(1));
        Ok(())
    }
}
