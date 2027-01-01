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
use crate::ids::GitObjectId;
use crate::ledger::FullRefName;
use crate::ledger::IntegrationTarget;

static TIMES: OnceLock<Mutex<PassTimes>> = OnceLock::new();

#[derive(Clone, Default, Serialize)]
pub(crate) struct PassTimes {
    passes:       Vec<Pass>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    remote_reads: Vec<RemoteRead>,
}

impl PassTimes {
    pub(crate) fn enable() { TIMES.get_or_init(Mutex::default); }

    pub(crate) fn enabled() -> bool { TIMES.get().is_some() }

    fn lock() -> Option<MutexGuard<'static, Self>> {
        Some(TIMES.get()?.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn snapshot() -> Self { Self::lock().map_or_default(|times| times.clone()) }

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
    Timed { reason: PassReason, start: Instant },
}

impl DecisionTime {
    pub(crate) fn start() -> Self {
        if !PassTimes::enabled() {
            return Self::Untimed;
        }
        Self::Timed {
            reason: PassReason::current(),
            start:  Instant::now(),
        }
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
        let Self::Timed { reason, start } = self else {
            return;
        };
        let ms = start.elapsed().as_millis();
        if let Some(mut times) = PassTimes::lock() {
            // A first-touch check can reach capacity recovery before its first reconciliation.
            let reason = if times.passes.is_empty() {
                PassReason::First
            } else {
                *reason
            };
            times.passes.push(Pass { reason, ms });
        }
    }
}

#[derive(Clone, Serialize)]
struct Pass {
    reason: PassReason,
    ms:     u128,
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
    fn only_a_changed_file_adds_a_pass_outside_reconciliation() -> Result<(), Box<dyn Error>> {
        PassTimes::enable();
        drop(DecisionTime::start());
        let _cover = PassReason::NewCover.enter();
        let mut decision = DecisionTime::start();
        let DecisionTime::Timed { start, .. } = &mut decision else {
            return Err("missing timer".into());
        };
        // Set an earlier start so the test needs no sleep.
        *start = start.checked_sub(Duration::from_millis(5)).ok_or("start")?;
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
