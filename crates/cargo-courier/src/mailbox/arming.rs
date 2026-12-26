//! The change from the wake of a mailbox to a new one.

use super::Mailbox;
use super::MailboxError;
use super::lock::MailboxLock;
use super::schedule;
use super::schedule::Schedule;
use super::schedule::StoredSchedule;
use crate::budget::Budget;
use crate::config::Settings;
use crate::message::Timestamp;
use crate::wake::timer::ArmedWake;
use crate::wake::timer::Timers;
use crate::wake::timer::WakeRequest;

/// A wake that the schedule names with `WakeState::Starting`. Its timer starts after the commit, so
/// a process that stops between the two leaves a wake that `restore` finds.
#[must_use = "the schedule names a wake that has no timer before `start`"]
pub(crate) struct PreparedWake {
    request:  WakeRequest,
    /// The wake that was in the schedule before. Its timer continues until the new one is
    /// confirmed.
    replaced: Option<ArmedWake>,
}

/// What `replace_wake` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Replacement {
    Armed,
    /// The schedule has another wake, or its mailbox needs no new one now.
    NotNeeded,
}

impl PreparedWake {
    /// Puts a wake for `at` in `schedule`. The caller stores this schedule with its next commit,
    /// whose version names the timer, and then calls `start`.
    pub(crate) fn store_in(
        schedule: &mut Schedule,
        mailbox: &Mailbox,
        at: Timestamp,
        settings: &Settings,
    ) -> Result<Self, MailboxError> {
        let version = schedule::next_version(schedule.version)?;
        let request = WakeRequest::new(&mailbox.id, version, at, settings)?;
        let replaced = schedule.wake.replace(request.starting_wake());
        Ok(Self { request, replaced })
    }

    /// Starts the timer and confirms the wake. The caller holds no lock. When the timer does not
    /// start, the replaced wake is in the schedule again.
    ///
    /// The schedule can name another wake at that time, because a pass used this one or a later
    /// writer replaced it. Then the schedule stays as it is. The new timer stops, but it continues
    /// while the other wake is not confirmed. The writer of that wake stops it after a good start,
    /// and puts this wake in the schedule again after a start that fails.
    pub(crate) fn start(
        self,
        mailbox: &Mailbox,
        timers: &Timers,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let Self { request, replaced } = self;
        let unit = request.unit();
        match timers.arm(&request, settings, budget) {
            Ok(armed) => {
                let unused = replace_named(mailbox, &unit, Some(armed), budget)?;
                retire(replaced, timers, budget);
                retire(unused, timers, budget);
                Ok(())
            },
            Err(error) => {
                // After an error here, the schedule names a wake with no timer. `restore` finds it.
                let _ = replace_named(mailbox, &unit, replaced, budget);
                Err(error.into())
            },
        }
    }
}

/// Starts one more pass of the mailbox at `at`. It reads only the schedule, so an index that is
/// newer than the schedule does not stop it. The next pass repairs that index. A mailbox with no
/// schedule has no work, so it gets no pass.
pub(crate) fn wake_again(
    mailbox: &Mailbox,
    at: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<(), MailboxError> {
    let lock = mailbox.lock(budget)?;
    match StoredSchedule::read(mailbox, budget)? {
        StoredSchedule::Absent => Ok(()),
        StoredSchedule::Present(schedule) => {
            wake_from(mailbox, lock, *schedule, at, timers, settings, budget)
        },
    }
}

/// Arms a wake in the place of the wake `stored`, which has no timer or starts too late.
/// `next_wake` gives its time from the schedule under the lock, or `None` when the mailbox needs no
/// new wake. Only that schedule decides, because another writer can change it before the lock. Mail
/// with no schedule is an error.
pub(crate) fn replace_wake(
    mailbox: &Mailbox,
    stored: Option<&ArmedWake>,
    next_wake: impl FnOnce(&MailboxLock, &Schedule, &mut Budget) -> Option<Timestamp>,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Replacement, MailboxError> {
    let lock = mailbox.lock(budget)?;
    let StoredSchedule::Present(schedule) = mailbox.stored_schedule(budget)? else {
        return Ok(Replacement::NotNeeded);
    };
    if schedule.wake.as_ref() != stored {
        return Ok(Replacement::NotNeeded);
    }
    let Some(at) = next_wake(&lock, &schedule, budget) else {
        return Ok(Replacement::NotNeeded);
    };
    wake_from(mailbox, lock, *schedule, at, timers, settings, budget)?;
    Ok(Replacement::Armed)
}

/// The wake that the schedule of `mailbox` names.
pub(crate) fn stored_wake(
    mailbox: &Mailbox,
    budget: &mut Budget,
) -> Result<Option<ArmedWake>, MailboxError> {
    Ok(match StoredSchedule::read(mailbox, budget)? {
        StoredSchedule::Absent => None,
        StoredSchedule::Present(schedule) => schedule.wake,
    })
}

/// Stops a timer that has no use. A timer that stays starts one pass that finds no work.
pub(crate) fn retire(wake: Option<ArmedWake>, timers: &Timers, budget: &Budget) {
    if let Some(wake) = wake {
        let _ = timers.retire(&wake.unit, &budget.deadline);
    }
}

/// Stores a wake for `at` in `schedule`, releases the lock and starts the timer.
fn wake_from(
    mailbox: &Mailbox,
    lock: MailboxLock,
    mut schedule: Schedule,
    at: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<(), MailboxError> {
    let version = schedule.version;
    let prepared = PreparedWake::store_in(&mut schedule, mailbox, at, settings)?;
    schedule.commit(&lock, version, budget)?;
    drop(lock);
    prepared.start(mailbox, timers, settings, budget)
}

/// Puts `wake` in the place of the wake `unit`. When the schedule does not name that unit, it
/// stays as it is, and `wake` comes back if its timer has no use. A mailbox with no schedule uses
/// no timer.
fn replace_named(
    mailbox: &Mailbox,
    unit: &str,
    wake: Option<ArmedWake>,
    budget: &mut Budget,
) -> Result<Option<ArmedWake>, MailboxError> {
    let lock = mailbox.lock(budget)?;
    let StoredSchedule::Present(mut schedule) = StoredSchedule::read(mailbox, budget)? else {
        return Ok(wake);
    };
    if schedule
        .wake
        .as_ref()
        .is_none_or(|stored| stored.unit != unit)
    {
        return Ok(wake.and_then(|wake| schedule.unused(wake)));
    }
    let version = schedule.version;
    schedule.wake = wake;
    schedule.commit(&lock, version, budget)?;
    Ok(None)
}
