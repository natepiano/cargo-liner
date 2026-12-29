//! Provides short socket paths and limits waits for progress.

use std::fmt::Debug;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

pub(crate) const HANG_LIMIT: Duration = Duration::from_secs(5);

/// Keep the parent open while the socket uses this path.
/// The server uses `O_NOFOLLOW`, so the last component must be a real folder.
pub(crate) fn runtime_path(parent: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}/run", parent.as_raw_fd()))
}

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
