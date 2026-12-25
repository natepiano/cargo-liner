//! The check of the wake of one mailbox. It arms a wake when no timer covers the work.

use std::path::Path;
use std::time::Duration;

use super::agenda;
use super::constants::REPAIR_COMMAND;
use super::constants::RESTORE_COMMAND;
use super::pass;
use super::pass::WakeVersion;
use super::timer::ArmedWake;
use super::timer::Timers;
use super::timer::UnitState;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::cli;
use crate::config::Settings;
use crate::identity::MailboxId;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::arming;
use crate::mailbox::arming::Replacement;
use crate::mailbox::delivery::IndexBuild;
use crate::mailbox::delivery::RecipientFacts;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::schedule;
use crate::mailbox::schedule::Schedule;
use crate::mailbox::schedule::StoredSchedule;
use crate::mailbox::settlement::Terms;
use crate::message::Hold;
use crate::message::Timestamp;
use crate::routing::RoutingError;

/// What the check of a mailbox gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Checked {
    /// A timer covers the work, another writer changed the schedule during the check, or the
    /// mailbox needs no wake.
    Verified,
    /// The wake was missing or too late.
    Armed,
}

impl Checked {
    pub(super) const fn word(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Armed => "armed",
        }
    }
}

/// Reads the facts about the recipient of a mailbox.
pub(super) type ReadFacts<'a> =
    dyn Fn(&MailboxId, &Settings, &mut Budget) -> Result<RecipientFacts, RoutingError> + 'a;

/// Why a mailbox gets a check.
#[derive(Clone, Copy, Debug)]
pub(super) enum CheckReason {
    Restore,
    /// The pass of this version failed.
    Repair(WakeVersion),
}

impl CheckReason {
    const fn command(self) -> &'static str {
        match self {
            Self::Restore => RESTORE_COMMAND,
            Self::Repair(_) => REPAIR_COMMAND,
        }
    }

    /// The timer that started the failed pass. It starts no other pass.
    fn used_unit(self, id: &MailboxId, settings: &Settings) -> Option<String> {
        match self {
            Self::Restore => None,
            Self::Repair(failed) => failed.unit(id, settings),
        }
    }
}

/// The wake that the schedule of a mailbox names.
pub(super) enum StoredWake {
    Absent,
    /// Its timer started the failed pass, so it starts no other one.
    Used(ArmedWake),
    /// It starts a pass when the service manager has `timer`, its timer with the suffix.
    Usable {
        wake:  ArmedWake,
        timer: String,
    },
}

impl StoredWake {
    const fn armed(&self) -> Option<&ArmedWake> {
        match self {
            Self::Absent => None,
            Self::Used(wake) | Self::Usable { wake, .. } => Some(wake),
        }
    }

    /// The timer that can start a pass.
    pub(super) fn timer(&self) -> Option<&str> {
        match self {
            Self::Absent | Self::Used(_) => None,
            Self::Usable { timer, .. } => Some(timer),
        }
    }
}

/// What the recipient of a mailbox says about its mail.
#[derive(Clone, Copy)]
enum RecipientState {
    Known {
        hold:  Hold,
        quiet: Duration,
    },
    /// No hold counts, and the pass reports the cause again.
    Unreadable,
}

/// A mailbox with work for a pass.
pub(super) struct Candidate<'a> {
    pub(super) id:   &'a MailboxId,
    /// The first time of the mail, the receipt checks, the retries and the notices.
    due:             Option<Timestamp>,
    pub(super) wake: StoredWake,
}

/// The check of the wakes at one time. It reads no message and starts no delivery.
#[derive(Clone, Copy)]
pub(super) struct WakeCheck<'a> {
    /// The folder of the mailboxes.
    pub(super) mailboxes:  &'a Path,
    pub(super) timers:     &'a Timers,
    pub(super) read_facts: &'a ReadFacts<'a>,
    pub(super) settings:   &'a Settings,
    pub(super) now:        Timestamp,
    /// The end of the time for the checks.
    pub(super) deadline:   Deadline,
}

impl WakeCheck<'_> {
    /// The budget of one step. It never ends after the time for the checks.
    pub(super) fn budget(&self) -> Budget {
        Budget {
            deadline: self.deadline.within(self.settings.delivery.timeout),
            ..pass::attempt_budget(self.settings)
        }
    }

    /// Arms a wake at the time of the work when no timer covers it.
    pub(super) fn restore(
        &self,
        id: &MailboxId,
        budget: &mut Budget,
    ) -> Result<Checked, MailboxError> {
        self.check(id, CheckReason::Restore, budget)
    }

    /// Arms a wake after the repair interval when no timer covers the work. The wake that started
    /// the pass `failed` is used, so it covers nothing.
    pub(super) fn repair(
        &self,
        id: &MailboxId,
        failed: WakeVersion,
        budget: &mut Budget,
    ) -> Result<Checked, MailboxError> {
        self.check(id, CheckReason::Repair(failed), budget)
    }

    fn check(
        &self,
        id: &MailboxId,
        reason: CheckReason,
        budget: &mut Budget,
    ) -> Result<Checked, MailboxError> {
        let Some(candidate) = self.candidate(id, reason, budget)? else {
            return Ok(Checked::Verified);
        };
        let timer = candidate
            .wake
            .timer()
            .map_or(Ok(UnitState::Absent), |unit| {
                self.timers.state(unit, budget)
            })?;
        self.cover(&candidate, timer, reason)
    }

    /// Reads the schedule of the mailbox `id`. It gives nothing when no pass has work there.
    pub(super) fn candidate<'id>(
        &self,
        id: &'id MailboxId,
        reason: CheckReason,
        budget: &mut Budget,
    ) -> Result<Option<Candidate<'id>>, MailboxError> {
        let StoredSchedule::Present(schedule) =
            schedule::stored_schedule(self.mailboxes, id, budget)?
        else {
            return Ok(None);
        };
        if schedule.earliest_deadline().is_none() {
            return Ok(None);
        }
        let due = schedule.urgent_due();
        let used_unit = reason.used_unit(id, self.settings);
        let wake = match schedule.wake {
            None => StoredWake::Absent,
            Some(wake) if used_unit.as_ref() == Some(&wake.unit) => StoredWake::Used(wake),
            Some(wake) => StoredWake::Usable {
                timer: wake.timer()?,
                wake,
            },
        };
        Ok(Some(Candidate { id, due, wake }))
    }

    /// Arms a wake for the `candidate` when its timer with the state `timer` does not cover the
    /// work. The stored times do not show what a hold keeps, so only a gap in them needs the facts
    /// about the recipient. The facts can change until the lock. The pass then reads them again.
    pub(super) fn cover(
        &self,
        candidate: &Candidate<'_>,
        timer: UnitState,
        reason: CheckReason,
    ) -> Result<Checked, MailboxError> {
        let Candidate { id, due, wake } = candidate;
        let loaded = wake.armed().filter(|_| timer == UnitState::Loaded);
        let is_covered = |work: Timestamp| loaded.is_some_and(|wake| self.covers(wake, work));
        if loaded.is_some() && due.is_none_or(is_covered) {
            return Ok(Checked::Verified);
        }
        let recipient = self.recipient(id, reason);
        let mailbox = Mailbox::at(self.mailboxes, id);
        let earliest = match reason {
            CheckReason::Restore => self.now,
            CheckReason::Repair(_) => self.now.plus(self.settings.repair_interval),
        };
        let next_wake = |lock: &MailboxLock, schedule: &Schedule, budget: &mut Budget| {
            let stored = schedule.earliest_deadline()?;
            let next = match recipient {
                RecipientState::Unreadable => Ok(Some(stored)),
                RecipientState::Known { hold, quiet } => {
                    let terms = Terms {
                        settings: self.settings,
                        now: self.now,
                        quiet,
                    };
                    agenda::read(&mailbox, lock, terms, hold, budget, |agenda| {
                        agenda.next_wake(&[])
                    })
                },
            };
            // The pass finds the same error. It repairs the index or reports the error.
            let work = next.unwrap_or(Some(stored))?;
            (!is_covered(work)).then(|| work.max(earliest))
        };
        let replacement = arming::replace_wake(
            &mailbox,
            wake.armed(),
            next_wake,
            self.timers,
            self.settings,
            // The read of the recipient can use the whole time of its own budget.
            &mut self.budget(),
        )?;
        Ok(match replacement {
            Replacement::Armed => Checked::Armed,
            Replacement::NotNeeded => Checked::Verified,
        })
    }

    /// Whether `wake` is early enough for work at `work`. A pass that no route or slot takes waits
    /// for the repair interval, so its wake must stay.
    fn covers(&self, wake: &ArmedWake, work: Timestamp) -> bool {
        wake.armed_for <= work.max(self.now).plus(self.settings.repair_interval)
    }

    /// Reads the recipient, and prints an error of the read.
    fn recipient(&self, id: &MailboxId, reason: CheckReason) -> RecipientState {
        match (self.read_facts)(id, self.settings, &mut self.budget()) {
            Ok(facts) => RecipientState::Known {
                hold:  facts.hold,
                quiet: facts.quiet.into(),
            },
            Err(error) => {
                let error = anyhow::Error::from(error).context(id.clone());
                cli::print_command_error(reason.command(), error);
                RecipientState::Unreadable
            },
        }
    }
}

/// The `ReadFacts` of the commands. It can build the staff index, so the caller holds no lock.
pub(super) fn read_facts(
    id: &MailboxId,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<RecipientFacts, RoutingError> {
    RecipientFacts::read(&Address::from(id), IndexBuild::Allowed, settings, budget)
}
