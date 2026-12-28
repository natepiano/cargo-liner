//! Count direct mail under the same lock as stored mail. Delivery never holds this lock.

use std::path::Path;

use crate::budget::Budget;
use crate::budget::Deadline;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::mailbox;
use crate::mailbox::AdmitRefusal;
use crate::mailbox::AdmitRequest;
use crate::mailbox::FirstCleanup;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::constants::BEST_EFFORT_WAIT;
use crate::mailbox::constants::SCHEDULE_FILE;
use crate::mailbox::durable::DurableError;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::log;
use crate::mailbox::record::RecordError;
use crate::mailbox::repeat;
use crate::mailbox::repeat::CopyChange;
use crate::mailbox::repeat::RepeatDecision;
use crate::mailbox::schedule;
use crate::mailbox::schedule::Schedule;
use crate::mailbox::schedule::ScheduleError;
use crate::mailbox::schedule::WriterState;
use crate::mailbox::settlement;
use crate::message::Protection;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::wake::timer::TimerError;
use crate::wake::timer::Timers;

#[derive(Debug)]
pub(crate) enum DirectCount {
    /// A protected message or an ID that already passed.
    Unchanged,
    Added(Mailbox),
    Held {
        copy: u64,
    },
}

/// The mailbox and the result of one direct repeat check.
struct CountedMessage {
    mailbox:  Mailbox,
    decision: RepeatDecision,
    change:   CopyChange,
}

pub(crate) fn count(
    request: &AdmitRequest,
    now: Timestamp,
    deadline: Deadline,
    settings: &Settings,
) -> Result<DirectCount, MailboxError> {
    if request.protection == Protection::Protected {
        return Ok(DirectCount::Unchanged);
    }
    let deadline = deadline.within(BEST_EFFORT_WAIT);
    let root = mailbox::root()?;
    let CountedMessage {
        mailbox,
        decision,
        change,
    } = count_in(&root, &request.message, now, deadline, settings, || {
        Timers::from_path(settings.machines.timer_place()).map(drop)
    })?;
    match decision {
        RepeatDecision::Hold { copy } => {
            let held = Err(AdmitRefusal::RepeatHeld { copy });
            log::append_admission(mailbox.state_root(), request, &held, now, settings);
            Ok(DirectCount::Held { copy })
        },
        RepeatDecision::Pass => match change {
            CopyChange::Added => Ok(DirectCount::Added(mailbox)),
            CopyChange::Unchanged => Ok(DirectCount::Unchanged),
        },
    }
}

fn count_in(
    root: &Path,
    message: &StoredMessage,
    now: Timestamp,
    deadline: Deadline,
    settings: &Settings,
    timers: impl Fn() -> Result<(), TimerError>,
) -> Result<CountedMessage, MailboxError> {
    let mut budget = settlement::budget_after(deadline, settings);
    // The read allowance belongs to settlement. The time belongs to the message.
    budget.deadline = deadline.within(BEST_EFFORT_WAIT);
    let id = message.mailbox();
    let end = now.plus(settings.repeats.window);
    let mut attempt = || {
        budget.deadline.remaining()?;
        let mut mailbox = Mailbox::at(root, &id);
        let path = mailbox.folder.join(SCHEDULE_FILE);
        if !path.try_exists().map_err(DurableError::at(&path))? {
            timers()?;
            mailbox = Mailbox::open_with_cleanup(
                root,
                &id,
                settings,
                &mut budget,
                FirstCleanup::RepeatWindowEnd(end),
            )?;
        }
        let lock = mailbox.lock(&budget)?;
        let mut schedule = writable(&lock, &mut budget)?;
        let before = schedule.cleanup_due();
        schedule::keep_earliest(&mut schedule.deadlines.cleanup, end);
        if schedule.cleanup_due() != before {
            let version = schedule.version;
            budget.deadline.remaining()?;
            schedule.commit(&lock, version, &mut budget)?;
        }
        let counted = repeat::count(
            &lock,
            message,
            Protection::Normal,
            now,
            settings,
            &mut budget,
        )
        .map_err(MailboxError::Repeat)?;
        Ok(CountedMessage {
            mailbox,
            decision: counted.decision,
            change: counted.change?,
        })
    };
    match attempt() {
        // Cleanup can remove the schedule between the open and the lock.
        Err(MailboxError::Schedule(ScheduleError::Record(RecordError::Missing))) => attempt(),
        result => result,
    }
}

fn writable(lock: &MailboxLock, budget: &mut Budget) -> Result<Schedule, MailboxError> {
    budget.deadline.remaining()?;
    let schedule = Schedule::read(lock.folder(), budget)?;
    if schedule.writer_state() == WriterState::Stopped {
        return Err(MailboxError::Stopped);
    }
    Ok(schedule)
}

/// A delivery error proves that this attempt sent nothing.
pub(crate) fn take_back(
    mailbox: &Mailbox,
    id: MessageId,
    deadline: Deadline,
    settings: &Settings,
) -> Result<(), MailboxError> {
    let mut budget = settlement::budget_after(deadline, settings);
    let lock = mailbox.lock(&budget)?;
    writable(&lock, &mut budget)?;
    repeat::take_back(&lock, id, settings, deadline)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use anyhow::Context;
    use anyhow::Result;
    use anyhow::anyhow;
    use serde_json::Value;

    use super::count_in;
    use super::take_back;
    use crate::budget::Clock;
    use crate::budget::Deadline;
    use crate::budget::tests;
    use crate::constants::SHUTDOWN_HEADROOM;
    use crate::mailbox::Mailbox;
    use crate::mailbox::MailboxError;
    use crate::mailbox::cleanup::CleanupStep;
    use crate::mailbox::cleanup_tests;
    use crate::mailbox::constants::BEST_EFFORT_WAIT;
    use crate::mailbox::constants::REPEAT_FILE;
    use crate::mailbox::constants::SETTLEMENT_TIME;
    use crate::mailbox::delivery_tests;
    use crate::mailbox::delivery_tests::Scene;
    use crate::mailbox::durable;
    use crate::mailbox::fixture;
    use crate::mailbox::fixture::Fixture;
    use crate::mailbox::lock::LockError;
    use crate::mailbox::repeat::RepeatDecision;
    use crate::mailbox::schedule::Schedule;
    use crate::message::Timestamp;

    fn direct_copy(
        fixture: &Fixture,
        now: Timestamp,
        deadline: Deadline,
    ) -> Result<RepeatDecision, MailboxError> {
        count_in(
            fixture.root(),
            &fixture::message("text"),
            now,
            deadline,
            &fixture.settings,
            || Ok(()),
        )
        .map(|counted| counted.decision)
    }

    #[test]
    fn a_busy_mailbox_uses_only_the_time_of_the_direct_count() -> Result<()> {
        let mut fixture = Fixture::new();
        let mailbox = fixture.open()?;
        let lock = mailbox.lock(&fixture.budget)?;
        for limit in [
            BEST_EFFORT_WAIT * 2,
            (BEST_EFFORT_WAIT + SHUTDOWN_HEADROOM) / 2,
        ] {
            let deadline = tests::controlled(limit);
            let part = limit.min(BEST_EFFORT_WAIT);
            let wait = part
                .checked_sub(SHUTDOWN_HEADROOM)
                .context("no time for the lock")?;
            let result = tests::after_wait(deadline, wait, || {
                direct_copy(&fixture, delivery_tests::arrival(), deadline)
            });
            assert!(
                matches!(result, Err(MailboxError::Lock(LockError::Busy))),
                "{result:?}"
            );
        }
        assert!(!lock.folder().join(REPEAT_FILE).try_exists()?);
        Ok(())
    }

    #[test]
    fn two_direct_sends_share_the_lock_and_get_different_copy_numbers() -> Result<()> {
        let fixture = Fixture::new();
        for _ in 0..2 {
            assert_eq!(
                direct_copy(&fixture, delivery_tests::arrival(), fixture.budget.deadline)?,
                RepeatDecision::Pass
            );
        }
        let mailbox = Mailbox::at(fixture.root(), &fixture::message("text").mailbox());
        let lock = mailbox.lock(&fixture.budget)?;
        let send = |deadline| direct_copy(&fixture, delivery_tests::arrival(), deadline);
        let deadlines = [(); 2].map(|()| tests::controlled(BEST_EFFORT_WAIT));
        let results = thread::scope(|scope| {
            let sends = deadlines.map(|deadline| scope.spawn(move || send(deadline)));
            for (deadline, sender) in deadlines.iter().zip(&sends) {
                while !matches!(deadline.clock, Clock::Controlled { waiting, .. } if waiting.load(Ordering::Acquire))
                {
                    assert!(
                        !sender.is_finished(),
                        "the sender never waited for the lock"
                    );
                    thread::yield_now();
                }
            }
            drop(lock);
            sends.map(thread::ScopedJoinHandle::join)
        });
        let mut numbers = [0; 2];
        for (number, result) in numbers.iter_mut().zip(results) {
            let decision = result.map_err(|_| anyhow!("the sender stopped"))??;
            if let RepeatDecision::Hold { copy } = decision {
                *number = copy;
            }
        }
        numbers.sort_unstable();
        assert_eq!(numbers, [3, 4]);
        Ok(())
    }

    #[test]
    fn a_direct_count_starts_again_after_damage_or_the_window_end() -> Result<()> {
        let mut fixture = Fixture::new();
        let mailbox = fixture.open()?;
        let record = mailbox.folder.join(REPEAT_FILE);
        let send_copy = |now| direct_copy(&fixture, now, fixture.budget.deadline);
        for _ in 0..2 {
            assert_eq!(send_copy(delivery_tests::arrival())?, RepeatDecision::Pass);
        }
        fs::write(&record, "{")?;
        let end = delivery_tests::arrival().plus(fixture.settings.repeats.window);
        for now in [delivery_tests::arrival(), end] {
            assert_eq!(send_copy(now)?, RepeatDecision::Pass);
            assert_eq!(
                fixture::stored(&mailbox.folder, REPEAT_FILE)["entries"][0]["count"],
                1
            );
            assert_eq!(send_copy(now)?, RepeatDecision::Pass);
            assert_eq!(send_copy(now)?, RepeatDecision::Hold { copy: 3 });
        }
        Ok(())
    }

    #[test]
    fn the_first_direct_copy_sets_cleanup_without_starting_a_timer() -> Result<()> {
        for expire in [false, true] {
            let fixture = Fixture::new();
            let deadline = tests::controlled(BEST_EFFORT_WAIT);
            let message = fixture::message(cleanup_tests::BODY);
            let mailbox = Mailbox::at(fixture.root(), &message.mailbox());
            if expire {
                // The second read follows the first schedule write.
                let file = fixture::schedule_file(&mailbox.folder);
                fixture::at_read_of(file.clone(), move || {
                    fixture::at_read_of(file, move || deadline.clock.advance(BEST_EFFORT_WAIT));
                });
            }
            let result = count_in(
                fixture.root(),
                &message,
                delivery_tests::arrival(),
                deadline,
                &fixture.settings,
                || Ok(()),
            );
            if expire {
                assert!(result.is_err());
                assert!(!mailbox.folder.join(REPEAT_FILE).try_exists()?);
            } else {
                assert_eq!(result?.decision, RepeatDecision::Pass);
            }
            let end = delivery_tests::arrival().plus(fixture.settings.repeats.window);
            let schedule = Schedule::read(&mailbox.folder, &mut fixture::budget())?;
            assert_eq!(schedule.cleanup_due(), Some(end));
            assert!(schedule.wake.is_none());
            let scene = Scene::open(fixture.root());
            assert_eq!(cleanup_tests::clean(&scene, end), CleanupStep::Emptied);
            let files = fs::read_dir(&mailbox.folder)?
                .map(|entry| entry.map(|file| file.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            assert_eq!(files, [fixture::lock_file(&mailbox.folder)]);
        }
        Ok(())
    }

    #[test]
    fn a_direct_removal_can_use_the_settlement_time_after_the_count_limit() -> Result<()> {
        let fixture = Fixture::new();
        let message = fixture::message("text");
        let settings = &fixture.settings;
        let counted = count_in(
            fixture.root(),
            &message,
            delivery_tests::arrival(),
            fixture.budget.deadline,
            settings,
            || Ok(()),
        )?;
        assert_eq!(counted.decision, RepeatDecision::Pass);
        let mailbox = counted.mailbox;
        let deadline = tests::controlled(Duration::ZERO).settled_within(SETTLEMENT_TIME);
        fixture::at_read_of(mailbox.folder.join(REPEAT_FILE), move || {
            deadline.clock.advance(SETTLEMENT_TIME / 2);
        });
        take_back(&mailbox, message.id, deadline, settings)?;
        let record = fixture::stored(&mailbox.folder, REPEAT_FILE);
        assert_eq!(record["entries"], Value::Array(Vec::new()));
        Ok(())
    }

    #[test]
    fn a_direct_removal_reports_record_errors() -> Result<()> {
        for read_error in [true, false] {
            let fixture = Fixture::new();
            let message = fixture::message("text");
            let deadline = fixture.budget.deadline;
            let counted = count_in(
                fixture.root(),
                &message,
                delivery_tests::arrival(),
                deadline,
                &fixture.settings,
                || Ok(()),
            )?;
            let mailbox = counted.mailbox;
            if read_error {
                fs::write(mailbox.folder.join(REPEAT_FILE), "{")?;
            } else {
                fs::create_dir(durable::temporary_path(
                    &mailbox.folder,
                    OsStr::new(REPEAT_FILE),
                ))?;
            }
            let Err(error) = take_back(&mailbox, message.id, deadline, &fixture.settings) else {
                return Err(anyhow!("the removal did not report the record error"));
            };
            if read_error {
                assert!(matches!(error, MailboxError::Repeat(_)), "{error}");
            } else {
                assert!(matches!(error, MailboxError::Durable(_)), "{error}");
            }
        }
        Ok(())
    }
}
