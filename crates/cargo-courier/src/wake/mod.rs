//! The timers of the mailboxes and the work that they start.

mod agenda;
pub(crate) mod constants;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod direct_tests;
mod notices;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod notices_tests;
pub(crate) mod notifier;
pub(crate) mod pass;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod pass_tests;
pub(crate) mod program;
pub(crate) mod repair;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod repair_tests;
pub(crate) mod restore;
mod restore_failure;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod restore_tests;
pub(crate) mod slots;
pub(crate) mod state_file;
pub(crate) mod timer;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod timer_tests;
mod wake_check;

#[cfg(test)]
pub(crate) use pass_tests::Machine;
#[cfg(test)]
pub(crate) use pass_tests::alerts;
