//! One reference transaction runs in each hook process. Only the gate worker changes
//! steps after input. The deadline thread can read the active step during a blocked call.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::time::Duration;
use std::time::Instant;

static TIMING: OnceLock<Mutex<GateTiming>> = OnceLock::new();

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum GateStep {
    InputRead,
    Discovery,
    LockWait,
    JournalReplay,
    Validation,
    Reconciliation,
    JournalWrite,
    ProjectionPublication,
    CheckpointLoad,
    JournalRead,
    RecordDecode,
}

struct GateTiming {
    active:  GateStep,
    since:   Instant,
    elapsed: BTreeMap<GateStep, Duration>,
}

impl GateTiming {
    fn switch(&mut self, next: GateStep, now: Instant) -> GateStep {
        *self.elapsed.entry(self.active).or_default() += now.duration_since(self.since);
        self.since = now;
        std::mem::replace(&mut self.active, next)
    }

    fn report(&self, now: Instant) -> String {
        let mut elapsed = self.elapsed.clone();
        *elapsed.entry(self.active).or_default() += now.duration_since(self.since);
        let steps = [
            GateStep::InputRead,
            GateStep::Discovery,
            GateStep::LockWait,
            GateStep::JournalReplay,
            GateStep::Validation,
            GateStep::Reconciliation,
            GateStep::JournalWrite,
            GateStep::ProjectionPublication,
            GateStep::CheckpointLoad,
            GateStep::JournalRead,
            GateStep::RecordDecode,
        ];
        let replay = [
            GateStep::CheckpointLoad,
            GateStep::JournalRead,
            GateStep::RecordDecode,
        ]
        .iter()
        .filter_map(|step| elapsed.get(step))
        .sum::<Duration>();
        *elapsed.entry(GateStep::JournalReplay).or_default() += replay;
        let times = steps.map(|step| {
            let duration = elapsed.get(&step).copied().unwrap_or_default();
            format!("{step:?}={}", duration.as_micros())
        });
        format!(
            "Gate times (us) {} active={:?}",
            times.join(" "),
            self.active
        )
    }
}

pub(crate) fn start(started_at: Instant) {
    TIMING.get_or_init(|| {
        Mutex::new(GateTiming {
            active:  GateStep::InputRead,
            since:   started_at,
            elapsed: BTreeMap::new(),
        })
    });
}

pub(crate) fn report() -> String {
    TIMING.get().map_or_else(String::new, |timing| {
        let timing = timing.lock().unwrap_or_else(PoisonError::into_inner);
        timing.report(Instant::now())
    })
}

pub(crate) struct ResumeStep(GateStep);

impl GateStep {
    pub(crate) fn enter(self) -> Option<ResumeStep> {
        let mut timing = TIMING.get()?.lock().unwrap_or_else(PoisonError::into_inner);
        Some(ResumeStep(timing.switch(self, Instant::now())))
    }
}

impl Drop for ResumeStep {
    fn drop(&mut self) {
        if let Some(timing) = TIMING.get() {
            let mut timing = timing.lock().unwrap_or_else(PoisonError::into_inner);
            timing.switch(self.0, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_counts_the_active_step_and_resumes_the_parent() {
        let start = Instant::now();
        let mut timing = GateTiming {
            active:  GateStep::Validation,
            since:   start,
            elapsed: BTreeMap::new(),
        };
        let parent = timing.switch(GateStep::JournalReplay, start + Duration::from_micros(3));
        timing.switch(parent, start + Duration::from_micros(8));
        let report = timing.report(start + Duration::from_micros(10));
        assert!(report.contains("JournalReplay=5 Validation=5 Reconciliation=0"));
        assert!(report.ends_with("active=Validation"));
    }
}
