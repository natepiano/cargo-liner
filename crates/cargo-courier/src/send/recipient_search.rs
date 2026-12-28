//! Refuse only after a complete search for a new local conversation.

use std::thread;
use std::time::Duration;

use super::options::IdSource;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::config::WaitFault;
use crate::identity::NativeId;
use crate::mailbox;
use crate::mailbox::IdTrace;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::message::BoundRecipient;
use crate::message::StoredMessage;
use crate::transport::claude::Conversation;

#[derive(PartialEq, Eq)]
pub(super) enum SearchDecision {
    Proceed,
    Refuse,
}

pub(super) fn decide(
    message: &StoredMessage,
    source: IdSource,
    settings: &Settings,
    budget: &Budget,
) -> Result<SearchDecision, WaitFault> {
    let BoundRecipient::Conversation {
        native_id: NativeId::Claude(session),
    } = &message.recipient
    else {
        return Ok(SearchDecision::Proceed);
    };
    let trace = |deadline| {
        if source == IdSource::New {
            return Ok(IdTrace::Absent);
        }
        let mut lookup = Budget {
            reads: ReadAllowance::new(budget.reads.remaining()),
            deadline,
        };
        let mailbox = Mailbox::at(&mailbox::root()?, &message.mailbox());
        mailbox::id_trace(&mailbox, message.id, &mut lookup)
    };
    Ok(
        match search(
            settings,
            budget.deadline,
            |deadline| Conversation::look(session, deadline),
            trace,
            thread::sleep,
        )? {
            Conversation::Absent => SearchDecision::Refuse,
            Conversation::Exists | Conversation::Incomplete => SearchDecision::Proceed,
        },
    )
}

fn search(
    settings: &Settings,
    deadline: Deadline,
    mut look: impl FnMut(Deadline) -> Conversation,
    trace: impl FnOnce(Deadline) -> Result<IdTrace, MailboxError>,
    mut wait: impl FnMut(Duration),
) -> Result<Conversation, WaitFault> {
    let Ok(deadline) = deadline.first_half() else {
        return Ok(Conversation::Incomplete);
    };
    let start = deadline.clock.now();
    if deadline.remaining().is_err() {
        return Ok(Conversation::Incomplete);
    }
    let first = look(deadline);
    if first != Conversation::Absent {
        return Ok(first);
    }
    if !matches!(trace(deadline), Ok(IdTrace::Absent)) {
        return Ok(Conversation::Incomplete);
    }
    let time = settings.waits.fast.clone()?;
    if !deadline.remaining().is_ok_and(|left| left >= time) {
        return Ok(Conversation::Incomplete);
    }
    // The last wait completes the search time even when the clock stands still.
    let end = start + time;
    let interval = settings.recipient_search.interval;
    let waits = time.as_nanos().div_ceil(interval.as_nanos());
    for _ in 0..waits {
        let until_end = end.saturating_duration_since(deadline.clock.now());
        if !until_end.is_zero() {
            wait(interval.min(until_end));
        }
        if deadline.remaining().is_err() {
            return Ok(Conversation::Incomplete);
        }
        // A look that starts before the end can miss a new record during the read.
        let last = deadline.clock.now() >= end;
        let result = look(deadline);
        if result != Conversation::Absent || last {
            return Ok(result);
        }
    }
    Ok(Conversation::Absent)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::iter;
    use std::time::Duration;

    use tempfile::TempDir;

    use self::ClockMotion::Jump;
    use self::ClockMotion::Normal;
    use self::ClockMotion::Still;
    use super::Conversation;
    use super::Deadline;
    use super::IdTrace;
    use super::search;
    use crate::budget::tests;
    use crate::config::Settings;
    use crate::constants::SHUTDOWN_HEADROOM;
    use crate::shared_fixture::VERSION_4;

    #[test]
    fn only_two_misses_need_the_search_time() -> io::Result<()> {
        let settings = Settings::load(TempDir::new()?.path());
        for (first, trace, expected) in [
            (
                Conversation::Exists,
                IdTrace::Absent,
                Ok(Conversation::Exists),
            ),
            (
                Conversation::Absent,
                IdTrace::Present,
                Ok(Conversation::Incomplete),
            ),
            (
                Conversation::Absent,
                IdTrace::Absent,
                settings.waits.fast.clone().map(|_| Conversation::Absent),
            ),
        ] {
            let mut looks = iter::once(first);
            let mut waits = 0;
            let result = search(
                &settings,
                tests::controlled(Duration::from_secs(1)),
                |_| looks.next().unwrap_or(Conversation::Incomplete),
                |_| Ok(trace),
                |_| waits += 1,
            );
            assert_eq!(result, expected);
            assert_eq!(looks.len(), 0);
            assert_eq!(waits, 0);
        }
        Ok(())
    }

    enum ClockMotion {
        Normal,
        Jump(u64),
        Still,
    }

    #[test]
    fn only_a_complete_final_look_can_prove_absence() -> io::Result<()> {
        let mut settings = Settings::load(TempDir::new()?.path());
        let time_limit = Duration::from_millis(25);
        let interval = Duration::from_millis(10);
        settings.waits.fast = Ok(time_limit);
        settings.recipient_search.interval = interval;
        for (available, arrival, motion, expected, starts) in [
            (100, 0, Normal, Conversation::Exists, &[0_u128][..]),
            (100, 15, Normal, Conversation::Exists, &[0, 10, 20]),
            (100, 24, Normal, Conversation::Exists, &[0, 10, 20, 25]),
            (100, 24, Jump(20), Conversation::Exists, &[0, 30]),
            (100, 60, Normal, Conversation::Absent, &[0, 10, 20, 25]),
            (40, 60, Normal, Conversation::Incomplete, &[0]),
            (100, 60, Jump(45), Conversation::Incomplete, &[0]),
            (100, 60, Still, Conversation::Absent, &[0, 0, 0, 0]),
        ] {
            let root = TempDir::new()?;
            let sessions = root.path().join("sessions");
            let projects = root.path().join("projects");
            let project = projects.join("project");
            fs::create_dir(&sessions)?;
            fs::create_dir_all(&project)?;
            let transcript = project.join(format!("{VERSION_4}.jsonl"));
            let time = Duration::from_millis(available);
            let limit = time + SHUTDOWN_HEADROOM;
            let (deadline, extra) = match motion {
                Still => (Deadline::after(limit), Duration::ZERO),
                Normal => (tests::controlled(limit), Duration::ZERO),
                Jump(extra_ms) => (tests::controlled(limit), Duration::from_millis(extra_ms)),
            };
            let clock = deadline.clock;
            let start = clock.now();
            let arrival = Duration::from_millis(arrival);
            if arrival.is_zero() {
                fs::write(&transcript, "")?;
            }
            let mut looks = Vec::new();
            let look = |limit| {
                looks.push(clock.now().duration_since(start).as_millis());
                Conversation::in_folders(&sessions, &projects, VERSION_4, limit)
            };
            let mut waited = Duration::ZERO;
            let wait = |duration: Duration| {
                waited += duration;
                let step = duration + extra;
                let until_arrival = arrival.saturating_sub(clock.now().duration_since(start));
                if until_arrival <= step {
                    clock.advance(until_arrival);
                    assert!(fs::write(&transcript, "").is_ok());
                    clock.advance(step.saturating_sub(until_arrival));
                } else {
                    clock.advance(step);
                }
            };
            let result = search(&settings, deadline, look, |_| Ok(IdTrace::Absent), wait);
            assert_eq!(result.as_ref(), Ok(&expected));
            assert_eq!(looks, starts);
            if interval + extra > time / 2 {
                assert_eq!(waited, interval);
                assert!(clock.now().duration_since(start) > time / 2);
            } else {
                assert!(deadline.remaining().is_ok_and(|left| left >= time / 2));
                if time / 2 < time_limit {
                    assert_eq!(waited, Duration::ZERO);
                } else if expected == Conversation::Absent {
                    assert!(waited >= time_limit);
                }
            }
        }
        Ok(())
    }
}
