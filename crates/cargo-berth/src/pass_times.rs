//! Decision times and remote reads for one call.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::time::Instant;

use serde::Serialize;

use crate::edge::TargetObservation;
use crate::git::IntegrationProofRef;
use crate::git::OperationObjectReader;
use crate::holder_times::HolderReads;
use crate::holder_times::ReaderTime;
use crate::ids::GitObjectId;
use crate::ledger::FullRefName;
use crate::ledger::IntegrationTarget;
use crate::record_times::HolderGroups;

static TIMES: OnceLock<Mutex<PassTimes>> = OnceLock::new();

#[derive(Default)]
pub(crate) struct PassTimes {
    holder_groups: HolderGroups,
    passes:        Vec<Pass>,
    holder_reads:  Vec<HolderReads>,
    remote_reads:  Vec<RemoteRead>,
}

#[derive(Default, Serialize)]
pub(crate) struct PassSnapshot {
    #[serde(skip_serializing_if = "HolderGroups::is_empty")]
    holder_groups:           HolderGroups,
    passes:                  Vec<RecordedPass>,
    #[serde(skip)]
    pub(crate) holder_reads: Vec<HolderReads>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    remote_reads:            Vec<RemoteRead>,
}

impl PassTimes {
    pub(crate) fn enable() { TIMES.get_or_init(Mutex::default); }

    pub(crate) fn enabled() -> bool { TIMES.get().is_some() }

    fn lock() -> Option<MutexGuard<'static, Self>> {
        Some(TIMES.get()?.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn snapshot() -> PassSnapshot {
        Self::lock().map_or_default(|times| {
            let now = Instant::now();
            PassSnapshot {
                holder_groups: times.holder_groups.clone(),
                passes:        times.passes.iter().map(|pass| pass.record(now)).collect(),
                remote_reads:  times.remote_reads.clone(),
                holder_reads:  times
                    .holder_reads
                    .iter()
                    .filter(|reads| {
                        matches!(times.passes[reads.pass].state, PassState::Complete(_))
                    })
                    .cloned()
                    .collect(),
            }
        })
    }

    pub(crate) fn holder_groups(update: impl FnOnce(&mut HolderGroups)) {
        if let Some(mut times) = Self::lock() {
            update(&mut times.holder_groups);
        }
    }

    pub(crate) fn record_holders(reads: ReaderTime) {
        if let ReaderTime::Complete(totals) = reads
            && let Some(mut times) = Self::lock()
            && let Some(index) = times
                .passes
                .iter()
                .rposition(|pass| matches!(pass.state, PassState::Running(_)))
        {
            if let Some(previous) = times
                .holder_reads
                .last_mut()
                .filter(|last| last.pass == index)
            {
                previous.totals.add(&totals);
            } else {
                times.holder_reads.push(HolderReads {
                    pass: index,
                    totals,
                });
            }
        }
    }

    pub(crate) fn failed_read() {
        if let Some(mut times) = Self::lock() {
            times.record_read(ReadResult::Failed);
        }
    }

    fn record_read(&mut self, result: ReadResult) -> usize {
        let index = self.remote_reads.len();
        self.remote_reads.push(RemoteRead {
            result,
            target: TargetChange::Unknown,
        });
        index
    }
}

thread_local! {
    // An observation worker must never inherit the caller's retry.
    static REASON: Cell<PassReason> = const { Cell::new(PassReason::First) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(crate) enum PassReason {
    First,
    LostRace,
    MissingHistory,
    NewCover,
    RemoteRead,
    RewriteChanged,
    Incursion,
    ReleaseCheckpoint,
    ClaimCapacity,
    FileDecision,
}

impl PassReason {
    pub(crate) fn current() -> Self { REASON.get() }

    /// Restore the outer reason on return, error or panic.
    pub(crate) fn enter(self) -> PreviousReason { PreviousReason(REASON.replace(self)) }
}

#[must_use]
pub(crate) struct PreviousReason(PassReason);

impl Drop for PreviousReason {
    fn drop(&mut self) { REASON.set(self.0); }
}

#[must_use]
pub(crate) enum DecisionTime {
    Untimed,
    Timed { index: usize },
}

impl DecisionTime {
    pub(crate) fn start() -> Self {
        let Some(mut times) = PassTimes::lock() else {
            return Self::Untimed;
        };
        let index = times.passes.len();
        // A first-touch check can reach capacity recovery before its first reconciliation.
        let reason = if index == 0 {
            PassReason::First
        } else {
            PassReason::current()
        };
        times.passes.push(Pass {
            reason,
            state: PassState::Running(Instant::now()),
        });
        Self::Timed { index }
    }

    pub(crate) fn file_retry() -> Self {
        match PassReason::current() {
            PassReason::FileDecision => Self::start(),
            _ => Self::Untimed,
        }
    }
}

impl Drop for DecisionTime {
    fn drop(&mut self) {
        if let Self::Timed { index } = self
            && let Some(mut times) = PassTimes::lock()
            && let Some(pass) = times.passes.get_mut(*index)
            && let PassState::Running(start) = pass.state
        {
            pass.state = PassState::Complete(start.elapsed().as_millis());
        }
    }
}

enum PassState {
    Running(Instant),
    Complete(u128),
}

struct Pass {
    reason: PassReason,
    state:  PassState,
}

impl Pass {
    fn record(&self, now: Instant) -> RecordedPass {
        let (ms, stopped) = match self.state {
            PassState::Running(start) => (now.duration_since(start).as_millis(), Some(true)),
            PassState::Complete(ms) => (ms, None),
        };
        RecordedPass {
            reason: self.reason,
            ms,
            stopped,
        }
    }
}

#[derive(Serialize)]
struct RecordedPass {
    reason:  PassReason,
    ms:      u128,
    #[serde(skip_serializing_if = "Option::is_none")]
    stopped: Option<bool>,
}

#[derive(Clone, Copy, Serialize)]
enum ReadResult {
    Updated,
    Failed,
}

#[derive(Clone, Copy, Serialize)]
enum TargetChange {
    Moved,
    Unchanged,
    Unknown,
}

#[derive(Clone, Serialize)]
struct RemoteRead {
    result: ReadResult,
    target: TargetChange,
}

/// Only the cached proof ref identifies the commit that the decision used.
#[derive(Clone, Debug, Default)]
pub(crate) enum BeforeRead {
    #[default]
    Unknown,
    Known {
        reference: FullRefName,
        commit:    GitObjectId,
    },
}

impl BeforeRead {
    pub(crate) fn observed(
        objects: &OperationObjectReader,
        target: &IntegrationTarget,
        commit: Option<&GitObjectId>,
    ) -> Self {
        if PassTimes::enabled()
            && let Some(commit) = commit
            && let Some(IntegrationProofRef::Upstream(reference)) =
                objects.observed_upstream(target.reference())
        {
            return Self::Known {
                reference,
                commit: commit.clone(),
            };
        }
        Self::Unknown
    }

    pub(crate) fn from_pass(
        objects: &OperationObjectReader,
        target: &IntegrationTarget,
        observation: Option<&TargetObservation>,
    ) -> Self {
        let Some(TargetObservation::Resolved(commit)) = observation else {
            return Self::Unknown;
        };
        Self::observed(objects, target, Some(commit))
    }
}

/// Only the recorder can associate an observation with a list entry.
#[derive(Clone, Default)]
pub(crate) struct UpdatedTarget {
    before: BeforeRead,
    index:  usize,
}

impl UpdatedTarget {
    pub(crate) fn record(before: BeforeRead) -> Self {
        let Some(mut times) = PassTimes::lock() else {
            return Self::default();
        };
        Self {
            before,
            index: times.record_read(ReadResult::Updated),
        }
    }

    pub(crate) fn compare(
        &self,
        objects: &OperationObjectReader,
        target: &IntegrationTarget,
        after: &GitObjectId,
    ) {
        let BeforeRead::Known { reference, commit } = &self.before else {
            return;
        };
        let Some(IntegrationProofRef::Upstream(current)) =
            objects.observed_upstream(target.reference())
        else {
            return;
        };
        if current != *reference {
            return;
        }
        if let Some(mut times) = PassTimes::lock()
            && let Some(read) = times.remote_reads.get_mut(self.index)
            && matches!(read.target, TargetChange::Unknown)
        {
            read.target = if commit == after {
                TargetChange::Unchanged
            } else {
                TargetChange::Moved
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::time::Duration;

    use super::DecisionTime;
    use super::PassReason;
    use super::PassTimes;

    #[test]
    fn a_snapshot_marks_only_the_running_pass_as_stopped() -> Result<(), Box<dyn Error>> {
        PassTimes::enable();
        let _race = PassReason::LostRace.enter();
        drop(DecisionTime::start());
        let retry = DecisionTime::start();
        let snapshot = PassTimes::snapshot();
        drop(retry);
        let running = serde_json::to_value(snapshot)?;
        let complete = serde_json::to_value(PassTimes::snapshot())?;
        for record in [&running, &complete] {
            let passes = record["passes"].as_array().ok_or("missing passes")?;
            assert_eq!(passes.len(), 2);
            assert_eq!(passes[0]["reason"], "First");
            assert!(passes[0].get("stopped").is_none());
            assert_eq!(passes[1]["reason"], "LostRace");
            assert!(passes[1]["ms"].is_u64());
        }
        assert_eq!(running["passes"][1]["stopped"], true);
        assert!(complete["passes"][1].get("stopped").is_none());
        Ok(())
    }

    #[test]
    fn only_a_changed_file_adds_a_pass_outside_reconciliation() -> Result<(), Box<dyn Error>> {
        PassTimes::enable();
        drop(DecisionTime::start());
        let _cover = PassReason::NewCover.enter();
        let decision = DecisionTime::start();
        let mut times = PassTimes::lock().ok_or("missing recorder")?;
        let pass = times.passes.last_mut().ok_or("missing pass")?;
        let super::PassState::Running(start) = &mut pass.state else {
            return Err("missing timer".into());
        };
        *start = start.checked_sub(Duration::from_millis(5)).ok_or("start")?;
        drop(times);
        drop(decision);
        drop(DecisionTime::file_retry());
        let _file = PassReason::FileDecision.enter();
        drop(DecisionTime::file_retry());
        let record = serde_json::to_value(PassTimes::snapshot())?;
        let passes = record["passes"].as_array().ok_or("missing passes")?;
        assert_eq!(passes.len(), 3);
        assert_eq!(passes[0]["reason"], "First");
        assert_eq!(passes[1]["reason"], "NewCover");
        assert!(passes[1]["ms"].as_u64().is_some_and(|ms| ms >= 5));
        assert_eq!(passes[2]["reason"], "FileDecision");
        assert!(passes[2]["ms"].is_u64());
        Ok(())
    }
}
