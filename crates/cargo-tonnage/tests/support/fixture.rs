//! Keeps test files in memory and limits waits for progress.

use std::fmt::Debug;
use std::io;
use std::time::Duration;
use std::time::Instant;

use tempfile::TempDir;

pub(crate) const HANG_LIMIT: Duration = Duration::from_secs(5);

pub(crate) fn tempdir() -> io::Result<TempDir> { tempfile::tempdir_in("/dev/shm") }

/// Give each attempt a short interval so it can check for an early exit.
pub(crate) fn progress<T, D: Debug>(
    operation: &str,
    last_report: impl Fn() -> D,
    mut attempt: impl FnMut(Duration) -> Option<T>,
) -> T {
    let start = Instant::now();
    loop {
        let remaining = HANG_LIMIT.saturating_sub(start.elapsed());
        if let Some(value) = attempt(remaining.min(Duration::from_millis(2))) {
            return value;
        }
        assert!(
            start.elapsed() < HANG_LIMIT,
            "timed out waiting to {operation}. Last report: {:?}",
            last_report()
        );
    }
}
