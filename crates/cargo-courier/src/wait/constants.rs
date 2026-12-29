//! Mailbox files and the signal interface.

use std::time::Duration;

// files and permissions
pub(crate) const PRIVATE_FILE_MODE: u32 = 0o600;
pub(crate) const SIGNALED: &str = "signaled";
pub(super) const SIGNAL_LOCK: &str = "codex-signal.lock";
pub(super) const TEMPORARY: &str = ".signaled";
pub(super) const WAITER_LOCK: &str = "waiter.lock";

// lock timing
pub(super) const LOCK_RETRY: Duration = Duration::from_millis(100);
pub(super) const TAKEOVER_LIMIT: Duration = Duration::from_secs(60);

// rename events
pub(super) const EVENT_BYTES: usize = 4096;

// signal output
pub(super) const MAIL_DUE: u8 = 2;
pub(crate) const SIGNAL_END: &str =
    "for you from other agents of your user. Run this shell command now: cargo-courier read";

// signal records
pub(super) const AGAIN: &str = "again";
pub(super) const TWICE: &str = "twice";
