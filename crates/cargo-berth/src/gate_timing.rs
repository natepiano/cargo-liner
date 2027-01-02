//! `ClockRole` selects the thread that can change the active `GateStep`.
//! Only one thread has that role at a time.
//! The deadline thread can read the clock during a blocked call.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::time::Duration;
use std::time::Instant;

use rustix::time::ClockId;
use rustix::time::Timespec;
use rustix::time::clock_gettime;
use serde::Serialize;

use crate::record_times::NamedStep;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ClockRole {
    Observer,
    Command,
    GatePreparation,
    Gate,
}

thread_local! {
    static ROLE: Cell<ClockRole> = const { Cell::new(ClockRole::Observer) };
}

static TIMING: OnceLock<Mutex<GateTiming>> = OnceLock::new();

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) enum GateStep {
    InputRead,
    Discovery,
    LockWait,
    JournalReplay,
    Validation,
    IdentityFiles,
    Reconciliation,
    JournalWrite,
    ProjectionPublication,
    CheckpointLoad,
    JournalRead,
    RecordDecode,
    Other,
    Decision,
    EnginePreparation,
    BashStateRead,
    EditPathObservation,
    JournalLockWait,
    EngineLockWait,
    RemoteRead,
    HolderWorktrees,
    MergeEvidence,
    DriftComparison,
    AnswerWrite,
}

#[derive(Clone, Copy)]
struct Reading {
    wall:      Instant,
    processor: Timespec,
}

impl Reading {
    fn now() -> Self {
        Self {
            wall:      Instant::now(),
            processor: clock_gettime(ClockId::ProcessCPUTime),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Elapsed {
    wall:      Duration,
    processor: Timespec,
}

impl Elapsed {
    fn add(&mut self, since: Reading, now: Reading) {
        self.wall += now.wall.duration_since(since.wall);
        self.processor += now.processor - since.processor;
    }
}

#[derive(Serialize)]
pub(crate) struct StepTime {
    name:         GateStep,
    ms:           u128,
    processor_ms: Option<u128>,
}

#[derive(Serialize)]
pub(crate) struct CallTime {
    pub(crate) ms:           u128,
    pub(crate) processor_ms: Option<u128>,
    pub(crate) steps:        Vec<StepTime>,
}

struct GateTiming {
    active:  GateStep,
    started: Reading,
    since:   Reading,
    elapsed: BTreeMap<GateStep, Elapsed>,
}

impl GateTiming {
    fn switch(&mut self, next: GateStep, now: Reading) -> GateStep {
        self.elapsed
            .entry(self.active)
            .or_default()
            .add(self.since, now);
        self.since = now;
        std::mem::replace(&mut self.active, next)
    }

    fn snapshot(&self, now: Reading) -> BTreeMap<GateStep, Elapsed> {
        let mut elapsed = self.elapsed.clone();
        elapsed.entry(self.active).or_default().add(self.since, now);
        elapsed
    }

    fn report(&self, now: Reading) -> String {
        let mut elapsed = self.snapshot(now);
        if let Some(identity) = elapsed.remove(&GateStep::IdentityFiles) {
            elapsed.entry(GateStep::Validation).or_default().wall += identity.wall;
        }
        let replay = [
            GateStep::CheckpointLoad,
            GateStep::JournalRead,
            GateStep::RecordDecode,
        ]
        .iter()
        .filter_map(|step| elapsed.get(step).map(|time| time.wall))
        .sum::<Duration>();
        elapsed.entry(GateStep::JournalReplay).or_default().wall += replay;
        let times = GateStep::GATE.map(|step| {
            let duration = elapsed.get(&step).copied().unwrap_or_default();
            format!("{step:?}={}", duration.wall.as_micros())
        });
        format!(
            "Gate times (us) {} active={:?}",
            times.join(" "),
            self.active.report_step()
        )
    }
}

pub(crate) fn set_role(role: ClockRole) { ROLE.set(role); }

pub(crate) fn start(role: ClockRole) -> Instant {
    let started = Reading::now();
    set_role(role);
    TIMING.get_or_init(|| {
        Mutex::new(GateTiming {
            active: match role {
                ClockRole::Gate => GateStep::InputRead,
                ClockRole::GatePreparation => GateStep::EnginePreparation,
                ClockRole::Command | ClockRole::Observer => GateStep::Other,
            },
            started,
            since: started,
            elapsed: BTreeMap::new(),
        })
    });
    started.wall
}

/// Start the gate report. All earlier work stays in `GateStep::EnginePreparation`, which the report
/// does not show.
pub(crate) fn start_gate() {
    set_role(ClockRole::Gate);
    let _ = GateStep::InputRead.switch();
}

fn processor_milliseconds(time: Timespec) -> Option<u128> {
    Duration::try_from(time)
        .ok()
        .map(|duration| duration.as_millis())
}

pub(crate) fn call_time() -> Option<CallTime> {
    let timing = TIMING.get()?.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Reading::now();
    let steps = timing
        .snapshot(now)
        .into_iter()
        .map(|(name, elapsed)| StepTime {
            name,
            ms: elapsed.wall.as_millis(),
            processor_ms: processor_milliseconds(elapsed.processor),
        })
        .collect();
    Some(CallTime {
        ms: now.wall.duration_since(timing.started.wall).as_millis(),
        processor_ms: processor_milliseconds(now.processor - timing.started.processor),
        steps,
    })
}

pub(crate) fn report() -> String {
    TIMING.get().map_or_else(String::new, |timing| {
        let timing = timing.lock().unwrap_or_else(PoisonError::into_inner);
        timing.report(Reading::now())
    })
}

pub(crate) struct ResumeStep(GateStep, NamedStep);

enum ClockSwitch {
    Inactive,
    Active { parent: GateStep, start: Instant },
}

impl GateStep {
    const GATE: [Self; 11] = [
        Self::InputRead,
        Self::Discovery,
        Self::LockWait,
        Self::JournalReplay,
        Self::Validation,
        Self::Reconciliation,
        Self::JournalWrite,
        Self::ProjectionPublication,
        Self::CheckpointLoad,
        Self::JournalRead,
        Self::RecordDecode,
    ];

    const fn report_step(self) -> Self {
        match self {
            Self::IdentityFiles => Self::Validation,
            step => step,
        }
    }

    pub(crate) fn enter(self) -> Option<ResumeStep> {
        match self.switch() {
            ClockSwitch::Inactive => None,
            ClockSwitch::Active { parent, start } => {
                Some(ResumeStep(parent, NamedStep::start(start)))
            },
        }
    }

    fn switch(self) -> ClockSwitch {
        match ROLE.get() {
            ClockRole::Observer | ClockRole::GatePreparation => return ClockSwitch::Inactive,
            ClockRole::Gate if !Self::GATE.contains(&self.report_step()) => {
                return ClockSwitch::Inactive;
            },
            ClockRole::Gate | ClockRole::Command => {},
        }
        let Some(clock) = TIMING.get() else {
            return ClockSwitch::Inactive;
        };
        let mut timing = clock.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Reading::now();
        ClockSwitch::Active {
            parent: timing.switch(self, now),
            start:  now.wall,
        }
    }
}

impl Drop for ResumeStep {
    fn drop(&mut self) {
        if let ClockSwitch::Active { start: end, .. } = self.0.switch() {
            self.1.finish(end);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn a_parallel_step_cannot_change_the_owner_clock() {
        let _ = start(ClockRole::Command);
        let step = GateStep::Validation.enter();
        thread::scope(|scope| {
            scope.spawn(|| {
                let _parallel = GateStep::JournalReplay.enter();
                assert!(report().ends_with("active=Validation"));
            });
        });
        assert!(report().ends_with("active=Validation"));
        drop(step);
        set_role(ClockRole::Observer);
    }

    #[test]
    fn the_gate_reports_identity_files_as_validation() {
        let start = Reading::now();
        let after = |micros| Reading {
            wall: start.wall + Duration::from_micros(micros),
            ..start
        };
        let mut timing = GateTiming {
            active:  GateStep::Validation,
            started: start,
            since:   start,
            elapsed: BTreeMap::new(),
        };
        timing.switch(GateStep::IdentityFiles, after(3));
        let report = timing.report(after(8));
        assert!(report.contains(" Validation=8 "));
        assert!(!report.contains("IdentityFiles"));
        assert!(report.ends_with("active=Validation"));
    }

    #[test]
    fn deadline_counts_the_active_step_and_resumes_the_parent() {
        let start = Reading::now();
        let after = |micros, nanoseconds| Reading {
            wall:      start.wall + Duration::from_micros(micros),
            processor: start.processor
                + Timespec {
                    tv_sec:  0,
                    tv_nsec: nanoseconds,
                },
        };
        let mut timing = GateTiming {
            active:  GateStep::Validation,
            started: start,
            since:   start,
            elapsed: BTreeMap::new(),
        };
        timing
            .elapsed
            .entry(GateStep::EnginePreparation)
            .or_default()
            .wall = Duration::from_secs(1);
        let parent = timing.switch(GateStep::JournalReplay, after(3, 1000));
        timing.switch(parent, after(8, 4000));
        let report = timing.report(after(10, 5000));
        assert!(!report.contains("EnginePreparation"));
        assert!(report.contains("JournalReplay=5 Validation=5 Reconciliation=0"));
        assert!(report.ends_with("active=Validation"));
        assert_eq!(
            timing.snapshot(after(10, 5000))[&GateStep::Validation]
                .processor
                .tv_nsec,
            2000
        );
    }
}
