//! The change from the wake of a mailbox to a new one.

use super::Mailbox;
use super::MailboxError;
use crate::budget::Budget;
use crate::config::Settings;
use crate::message::Timestamp;
use crate::wake::timer::ArmedWake;
use crate::wake::timer::Timers;
use crate::wake::timer::WakeRequest;

/// Starts a timer for `at` and stores it in the schedule. The caller committed version `version` of
/// the schedule, which no other timer has, and holds no lock.
pub(crate) fn start_wake(
    mailbox: &Mailbox,
    version: u64,
    at: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<(), MailboxError> {
    let request = WakeRequest {
        mailbox: mailbox.id.clone(),
        version,
        at,
    };
    let armed = timers.arm(&request, settings, &budget.deadline)?;
    let lock = mailbox.lock(budget)?;
    let (mut schedule, _) = Mailbox::read(&lock, budget)?;
    let version = schedule.version;
    let unused = schedule.keep_later_wake(armed);
    schedule.commit(&lock, version, budget)?;
    drop(lock);
    retire(unused, timers, budget);
    Ok(())
}

/// Starts one more pass of the mailbox at `at`.
pub(crate) fn wake_again(
    mailbox: &Mailbox,
    at: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<(), MailboxError> {
    let schedule = {
        let lock = mailbox.lock(budget)?;
        let (schedule, _) = Mailbox::read(&lock, budget)?;
        let version = schedule.version;
        schedule.commit(&lock, version, budget)?
    };
    start_wake(mailbox, schedule.version, at, timers, settings, budget)
}

/// Stops a timer that has no use. A timer that stays starts one pass that finds no work.
pub(crate) fn retire(wake: Option<ArmedWake>, timers: &Timers, budget: &Budget) {
    if let Some(wake) = wake {
        let _ = timers.retire(&wake.unit, &budget.deadline);
    }
}
