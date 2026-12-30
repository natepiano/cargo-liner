//! Elapsed times of finished Git processes.

#[cfg(test)]
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use serde::Serialize;
use serde::Serializer;

static FINISHED_GIT: Mutex<FinishedGit> = Mutex::new(FinishedGit::EMPTY);

#[cfg(test)]
thread_local! {
    // The caller can inspect the child after the final request consumes it.
    pub(super) static LAST_EXIT: Cell<(Duration, GitWork)> =
        const { Cell::new((Duration::ZERO, GitWork::Lifetime)) };
}

/// `slowest_git` uses the sum of request times for each persistent process.
/// It uses the full lifetime for each other process.
/// `git_ms` sums all finished process lifetimes, including idle time between requests.
#[derive(Clone, Copy)]
pub(super) enum GitWork {
    Lifetime,
    Requests(Duration),
    /// The final reply can end the process. Measure the start from the same clock as its lifetime.
    InRequest {
        total: Duration,
        start: Duration,
    },
}

impl GitWork {
    /// Exclude idle time even if the reader receives no request.
    pub(super) const fn start_requests(&mut self) { *self = Self::Requests(Duration::ZERO); }

    /// A request that ends the process stays open until the exit record.
    pub(super) const fn begin_request(&mut self, lifetime: Duration) {
        if let Self::Requests(total) = *self {
            *self = Self::InRequest {
                total,
                start: lifetime,
            };
        }
    }

    pub(super) const fn end_request(&mut self, lifetime: Duration) {
        if matches!(self, Self::InRequest { .. }) {
            *self = Self::Requests(self.elapsed(lifetime));
        }
    }

    pub(super) const fn elapsed(self, lifetime: Duration) -> Duration {
        match self {
            Self::Lifetime => lifetime,
            Self::Requests(total) => total,
            Self::InRequest { total, start } => {
                total.saturating_add(lifetime.saturating_sub(start))
            },
        }
    }
}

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

    pub(super) fn record(&mut self, operation: &str, lifetime: Duration, work: GitWork) {
        self.total += Duration::from_micros(microseconds(lifetime));
        self.slowest_git.record(operation, work.elapsed(lifetime));
    }
}

pub(super) fn record_exit(operation: &str, lifetime: Duration, work: GitWork) {
    #[cfg(test)]
    LAST_EXIT.set((lifetime, work));
    FINISHED_GIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .record(operation, lifetime, work);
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
