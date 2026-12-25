//! The timers of the mailboxes and the work that they start.

mod agenda;
mod batch;
pub(crate) mod constants;
pub(crate) mod pass;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod pass_tests;
pub(crate) mod repair;
pub(crate) mod restore;
pub(crate) mod slots;
pub(crate) mod timer;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod timer_tests;
