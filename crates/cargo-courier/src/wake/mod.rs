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
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod repair_tests;
pub(crate) mod restore;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod restore_tests;
pub(crate) mod slots;
mod state_file;
pub(crate) mod timer;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod timer_tests;
