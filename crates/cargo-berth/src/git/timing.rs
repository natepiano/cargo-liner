//! Elapsed times of finished Git processes.

use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use serde::Serialize;
use serde::Serializer;

static FINISHED_GIT: Mutex<FinishedGit> = Mutex::new(FinishedGit::EMPTY);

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

#[derive(Clone, Serialize)]
pub(crate) struct FinishedGit {
    #[serde(rename = "git_ms", serialize_with = "serialize_milliseconds")]
    total:       Duration,
    slowest_git: SlowestGit,
}

impl FinishedGit {
    pub(super) const EMPTY: Self = Self {
        total:       Duration::ZERO,
        slowest_git: SlowestGit::NoProcess,
    };

    pub(crate) fn snapshot() -> Self {
        FINISHED_GIT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn record(&mut self, operation: &str, elapsed: Duration) {
        self.total += Duration::from_micros(microseconds(elapsed));
        self.slowest_git.record(operation, elapsed);
    }
}

pub(super) fn record_exit(operation: &str, elapsed: Duration) {
    FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .record(operation, elapsed);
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
