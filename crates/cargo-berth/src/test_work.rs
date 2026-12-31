//! Per-test observations of expensive scope and history work at the operations themselves.

use std::cell::Cell;
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

/// Start the reads together. Fail the test if a worker cannot start.
pub(crate) struct ReaderStart {
    remaining: Mutex<usize>,
    ready:     Condvar,
}

impl ReaderStart {
    /// Only a worker that never starts reaches this limit.
    const LIMIT: Duration = Duration::from_secs(60);

    pub(crate) fn new(readers: usize) -> Self {
        Self {
            remaining: Mutex::new(readers),
            ready:     Condvar::new(),
        }
    }

    pub(crate) fn wait(&self) {
        let wait = {
            let mut remaining = self
                .remaining
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *remaining -= 1;
            self.ready.notify_all();
            self.ready
                .wait_timeout_while(remaining, Self::LIMIT, |count| *count != 0)
                .unwrap_or_else(PoisonError::into_inner)
                .1
        };
        assert!(!wait.timed_out(), "some readers did not start");
    }
}

/// Work that must stay bounded as retained holders, paths and history grow.
#[derive(Clone, Copy)]
pub(crate) enum Work {
    ScopeKey,
    ScopeComparison,
    HolderProtection,
    IncursionReservation,
    AncestryParents,
    HistoryObjectDecode,
    HistoryRead,
    LinearCommitRead,
    MutationLockAttempt,
    MutationLockWait,
}

/// Actual operation counts on this test thread.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WorkCounts {
    pub(crate) scope_keys:             usize,
    pub(crate) scope_comparisons:      usize,
    pub(crate) holder_protections:     usize,
    pub(crate) incursion_reservations: usize,
    pub(crate) ancestry_parents:       usize,
    pub(crate) history_object_decodes: usize,
    pub(crate) history_reads:          usize,
    pub(crate) linear_commit_reads:    usize,
    pub(crate) mutation_lock_attempts: usize,
    pub(crate) mutation_lock_waits:    usize,
}

thread_local! {
    static COUNTS: Cell<WorkCounts> = const { Cell::new(WorkCounts {
        scope_keys: 0,
        scope_comparisons: 0,
        holder_protections: 0,
        incursion_reservations: 0,
        ancestry_parents: 0,
        history_object_decodes: 0,
        history_reads: 0,
        linear_commit_reads: 0,
        mutation_lock_attempts: 0,
        mutation_lock_waits: 0,
    }) };
}

/// A fresh counting interval that restores its enclosing interval even on unwind.
pub(crate) struct WorkCounter(WorkCounts);

impl WorkCounter {
    pub(crate) fn start() -> Self { Self(COUNTS.replace(WorkCounts::default())) }

    pub(crate) fn finish(self) -> WorkCounts {
        let counts = COUNTS.get();
        drop(self);
        counts
    }
}

impl Drop for WorkCounter {
    fn drop(&mut self) { COUNTS.set(self.0); }
}

pub(crate) fn record(work: Work) {
    COUNTS.update(|mut counts| {
        match work {
            Work::ScopeKey => counts.scope_keys += 1,
            Work::ScopeComparison => counts.scope_comparisons += 1,
            Work::HolderProtection => counts.holder_protections += 1,
            Work::IncursionReservation => counts.incursion_reservations += 1,
            Work::AncestryParents => counts.ancestry_parents += 1,
            Work::HistoryObjectDecode => counts.history_object_decodes += 1,
            Work::HistoryRead => counts.history_reads += 1,
            Work::LinearCommitRead => counts.linear_commit_reads += 1,
            Work::MutationLockAttempt => counts.mutation_lock_attempts += 1,
            Work::MutationLockWait => counts.mutation_lock_waits += 1,
        }
        counts
    });
}
