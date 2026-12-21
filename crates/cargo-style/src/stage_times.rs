//! Record exclusive wall time for the stages of one `next` request.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::env;
use std::io;
use std::io::Write as _;
use std::path::Path;
use std::process;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use serde::Serialize;

use crate::stage_times_constants::STAGE_TIMES_ENV;
use crate::stage_times_constants::STAGE_TIMES_SCHEMA;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    Request,
    Ledger,
    Git,
    Cache,
    Facts,
    Selection,
    Reply,
}

impl Stage {
    const ALL: [Self; 7] = [
        Self::Request,
        Self::Ledger,
        Self::Git,
        Self::Cache,
        Self::Facts,
        Self::Selection,
        Self::Reply,
    ];
}

/// Count one result per lookup. A row counts as a hit only after its input checks.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reuse {
    Cells,
    CodeIdentities,
    Decisions,
    DocumentHistory,
    FollowMemos,
    Membership,
    SelectionInputs,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Miss {
    NoEntry,
    InputsChanged,
    InvalidData,
    Unavailable,
    Unkeyed,
    GitChanged,
    UnstableHistory,
}

#[derive(Default, Serialize)]
struct Counts {
    hits:    u64,
    misses:  u64,
    reasons: BTreeMap<Miss, u64>,
}

impl Reuse {
    const ALL: [Self; 7] = [
        Self::Cells,
        Self::CodeIdentities,
        Self::Decisions,
        Self::DocumentHistory,
        Self::FollowMemos,
        Self::Membership,
        Self::SelectionInputs,
    ];

    /// Check whether this refill already loaded a projection.
    pub(crate) fn lookup<T>(self, entry: Option<T>) -> Option<T> {
        if entry.is_some() {
            self.hit();
        } else {
            self.miss(Miss::NoEntry);
        }
        entry
    }

    pub(crate) fn hit(self) { self.count(|counts| counts.hits += 1); }

    pub(crate) fn miss(self, reason: Miss) {
        self.count(|counts| {
            counts.misses += 1;
            *counts.reasons.entry(reason).or_default() += 1;
        });
    }

    fn count(self, update: impl FnOnce(&mut Counts)) {
        if RECORDING.load(Ordering::Relaxed) {
            ACTIVE.with_borrow_mut(|active| {
                if let Some(times) = active {
                    update(times.reuse.entry(self).or_default());
                }
            });
        }
    }
}

struct StageTimes {
    started:       Instant,
    boundary:      Instant,
    active:        Stage,
    reuse:         BTreeMap<Reuse, Counts>,
    proof_seconds: BTreeMap<&'static str, f64>,
    durations:     [Duration; Stage::ALL.len()],
}

impl StageTimes {
    fn start() -> Self {
        let started = Instant::now();
        Self {
            started,
            boundary: started,
            active: Stage::Request,
            reuse: Reuse::ALL
                .into_iter()
                .map(|store| (store, Counts::default()))
                .collect(),
            proof_seconds: BTreeMap::new(),
            durations: [Duration::ZERO; Stage::ALL.len()],
        }
    }

    fn switch(&mut self, next: Stage) {
        let now = Instant::now();
        self.durations[self.active as usize] += now - self.boundary;
        self.boundary = now;
        self.active = next;
    }

    fn report(mut self) -> Report {
        self.switch(self.active);
        let stages = Stage::ALL.map(|name| Measurement {
            name,
            seconds: self.durations[name as usize].as_secs_f64(),
        });
        Report {
            schema: STAGE_TIMES_SCHEMA,
            total_seconds: (self.boundary - self.started).as_secs_f64(),
            stages,
            proof_seconds: self.proof_seconds,
            reuse: self.reuse,
        }
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<StageTimes>> = const { RefCell::new(None) };
}

pub(crate) static RECORDING: AtomicBool = AtomicBool::new(false);

/// Charge an operation to a stage only when `next` enables recording.
macro_rules! during {
    ($stage:expr, $run:expr) => {{
        if $crate::stage_times::RECORDING.load(std::sync::atomic::Ordering::Relaxed) {
            $crate::stage_times::measure($stage, $run)
        } else {
            ($run)()
        }
    }};
}

pub(crate) use during;

#[derive(Serialize)]
struct Report {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    proof_seconds: BTreeMap<&'static str, f64>,
    reuse:         BTreeMap<Reuse, Counts>,
    schema:        u32,
    total_seconds: f64,
    stages:        [Measurement; Stage::ALL.len()],
}

#[derive(Serialize)]
struct Measurement {
    name:    Stage,
    seconds: f64,
}

struct ResumeStage(Stage);

impl Drop for ResumeStage {
    fn drop(&mut self) {
        ACTIVE.with_borrow_mut(|times| {
            if let Some(times) = times {
                times.switch(self.0);
            }
        });
    }
}

/// Include nested Git and ledger reads in each proof time.
pub(crate) fn proof<T>(name: &'static str, run: impl FnOnce() -> T) -> T {
    if !RECORDING.load(Ordering::Relaxed) {
        return run();
    }
    let start = Instant::now();
    let result = run();
    ACTIVE.with_borrow_mut(|times| {
        if let Some(times) = times {
            *times.proof_seconds.entry(name).or_default() += start.elapsed().as_secs_f64();
        }
    });
    result
}

/// Write a report after the command returns, including when it refuses the request.
pub(crate) fn record<T>(run: impl FnOnce() -> T) -> T {
    let Some(folder) = env::var_os(STAGE_TIMES_ENV).filter(|folder| !folder.is_empty()) else {
        return run();
    };
    ACTIVE.with_borrow_mut(|times| *times = Some(StageTimes::start()));
    RECORDING.store(true, Ordering::Relaxed);
    let result = run();
    RECORDING.store(false, Ordering::Relaxed);
    if let Some(times) = ACTIVE.with_borrow_mut(Option::take) {
        // Errors from `write_all` or `persist` must preserve the `next` reply and exit code.
        let _ = write_report(Path::new(&folder), &times.report());
    }
    result
}

fn write_report(folder: &Path, report: &Report) -> io::Result<()> {
    let bytes = serde_json::to_vec(report)?;
    let mut temporary = tempfile::NamedTempFile::new_in(folder)?;
    temporary.write_all(&bytes)?;
    let _ = temporary.persist(folder.join(format!("cargo-style-{}.json", process::id())))?;
    Ok(())
}

/// Charge a nested operation to its stage, then resume the enclosing stage.
pub(crate) fn measure<T>(stage: Stage, run: impl FnOnce() -> T) -> T {
    let resume = ACTIVE.with_borrow_mut(|times| {
        let times = times.as_mut()?;
        if times.active == stage {
            return None;
        }
        let previous = times.active;
        times.switch(stage);
        Some(ResumeStage(previous))
    });
    let result = run();
    drop(resume);
    result
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::ACTIVE;
    use super::Miss;
    use super::RECORDING;
    use super::Reuse;
    use super::StageTimes;

    #[test]
    fn each_request_counts_hits_and_one_reason_per_miss() -> Result<(), &'static str> {
        ACTIVE.with_borrow_mut(|times| *times = Some(StageTimes::start()));
        RECORDING.store(true, Ordering::Relaxed);
        Reuse::Cells.hit();
        Reuse::Cells.miss(Miss::InputsChanged);
        Reuse::FollowMemos.miss(Miss::NoEntry);
        RECORDING.store(false, Ordering::Relaxed);
        let report = ACTIVE
            .with_borrow_mut(Option::take)
            .ok_or("missing report")?
            .report();
        let cells = &report.reuse[&Reuse::Cells];
        assert_eq!((cells.hits, cells.misses), (1, 1));
        assert_eq!(cells.reasons[&Miss::InputsChanged], 1);
        let memos = &report.reuse[&Reuse::FollowMemos];
        assert_eq!(memos.reasons[&Miss::NoEntry], 1);
        let fresh = StageTimes::start().report();
        assert!(
            fresh
                .reuse
                .values()
                .all(|row| row.hits == 0 && row.misses == 0 && row.reasons.is_empty())
        );
        Ok(())
    }
}
