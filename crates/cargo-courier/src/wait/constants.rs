//! Mailbox files and the signal interface.

pub(super) const NEW: &str = "new";
pub(super) const WAITER_LOCK: &str = "waiter.lock";
pub(super) const SIGNAL_LOCK: &str = "codex-signal.lock";
pub(super) const QUIET_UNTIL: &str = "quiet-until";
pub(super) const SIGNALED: &str = "signaled";
pub(super) const TEMPORARY: &str = ".signaled";
pub(super) const MAIL_DUE: u8 = 2;
pub(super) const EVENT_BYTES: usize = 4096;
pub(super) const SIGNAL_END: &str =
    "for you from other agents of your user. Read them now: cargo-courier read";
