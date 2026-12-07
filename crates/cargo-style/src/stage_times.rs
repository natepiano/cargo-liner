//! Record exclusive wall time for the stages of one `next` request.

use std::cell::RefCell;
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

struct StageTimes {
    started:   Instant,
    boundary:  Instant,
    active:    Stage,
    durations: [Duration; Stage::ALL.len()],
}

impl StageTimes {
    fn start() -> Self {
        let started = Instant::now();
        Self {
            started,
            boundary: started,
            active: Stage::Request,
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

/// Transfer the wall time of parallel Git children from the enclosing stage to `Git`.
pub(crate) fn charge_parallel_git(elapsed: Duration) {
    ACTIVE.with_borrow_mut(|times| {
        if let Some(times) = times
            && times.active != Stage::Git
        {
            times.switch(times.active);
            times.durations[times.active as usize] -= elapsed;
            times.durations[Stage::Git as usize] += elapsed;
        }
    });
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
