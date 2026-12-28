//! The time of a user prompt in the schedule.

use std::path::Path;
use std::time::Duration;

use super::Mailbox;
use super::MailboxError;
use super::claim::StoredClaim;
use super::schedule::HoldEnd;
use super::schedule::PromptHold;
use super::schedule::Schedule;
use super::schedule::StoredSchedule;
use super::schedule::TurnProof;
use super::schedule::WakeChange;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::identity::Checksum;
use crate::identity::MailboxId;
use crate::identity::NativeId;
use crate::message::Timestamp;

/// Records the time of a user prompt for the routine mail of the mailboxes `ids` in the folder
/// `root`, and gives each mailbox with an error. A mailbox that does not exist is not created.
///
/// Each mailbox gets its own deadline, so a busy mailbox does not use the time of the next one.
///
/// The stored deadline and its timer stay. The delivery compares the prompt time with the quiet
/// period when the timer ends.
pub(crate) fn record_prompt(
    root: &Path,
    ids: Vec<MailboxId>,
    at: Timestamp,
    mut new_deadline: impl FnMut() -> Deadline,
    budget: &mut Budget,
) -> Vec<(MailboxId, MailboxError)> {
    ids.into_iter()
        .filter_map(|id| {
            budget.deadline = new_deadline();
            let mailbox = Mailbox::at(root, &id);
            record(&mailbox, at, budget).err().map(|error| (id, error))
        })
        .collect()
}

fn record(mailbox: &Mailbox, at: Timestamp, budget: &mut Budget) -> Result<(), MailboxError> {
    // This read has no lock. Mail that comes after it starts its own quiet period.
    let StoredSchedule::Present(schedule) = mailbox.stored_schedule(budget)? else {
        return Ok(());
    };
    if with_prompt(*schedule, at).is_none() {
        return Ok(());
    }
    let lock = mailbox.lock(budget)?;
    let (schedule, _) = Mailbox::read(&lock, budget)?;
    let read_version = schedule.version;
    if let Some(schedule) = with_prompt(schedule, at) {
        schedule.commit(&lock, read_version, budget)?;
    }
    Ok(())
}

/// The schedule with the prompt time `at`, or `None` when `at` changes nothing for routine mail.
fn with_prompt(mut schedule: Schedule, at: Timestamp) -> Option<Schedule> {
    let before = schedule.last_user_prompt;
    schedule.record_prompt(at);
    let is_change = schedule.counts.routine.messages > 0 && schedule.last_user_prompt != before;
    is_change.then_some(schedule)
}

impl Mailbox {
    /// Stores a hold under the lock when the mailbox has routine mail.
    pub(crate) fn hold_prompt(
        &self,
        thread: &str,
        turn: &str,
        at: Timestamp,
        digest: &Checksum,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let StoredSchedule::Present(snapshot) = self.stored_schedule(budget)? else {
            return Ok(());
        };
        if snapshot.counts.routine.messages == 0 {
            return Ok(());
        }
        let lock = self.lock(budget)?;
        let (mut schedule, _) = Self::read(&lock, budget)?;
        let hold = PromptHold {
            thread: thread.to_owned(),
            turn: turn.to_owned(),
            at,
            digest: digest.clone(),
        };
        if schedule.counts.routine.messages > 0 && !schedule.prompt_holds.contains(&hold) {
            let version = schedule.version;
            schedule.add_hold(hold);
            schedule.commit(&lock, version, budget)?;
        }
        Ok(())
    }

    /// Settles one turn and reports whether the caller must arm an earlier wake.
    pub(crate) fn settle_turn(
        &self,
        snapshot: Schedule,
        thread: &str,
        turn: &str,
        quiet: Duration,
        proof: impl FnMut(&str, &str, &Checksum) -> TurnProof,
        budget: &mut Budget,
    ) -> Result<WakeChange, MailboxError> {
        self.apply_proofs(
            snapshot,
            HoldScope::Turn { thread, turn },
            quiet,
            proof,
            budget,
        )
    }

    /// Settles the holds of a pass and removes expired holds in the same commit.
    pub(crate) fn settle_holds(
        &self,
        now: Timestamp,
        quiet: Duration,
        proof: impl FnMut(&str, &str, &Checksum) -> TurnProof,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let StoredSchedule::Present(snapshot) = self.stored_schedule(budget)? else {
            return Ok(());
        };
        self.apply_proofs(*snapshot, HoldScope::Pass(now), quiet, proof, budget)?;
        Ok(())
    }

    fn apply_proofs(
        &self,
        mut snapshot: Schedule,
        scope: HoldScope<'_>,
        quiet: Duration,
        mut proof_for: impl FnMut(&str, &str, &Checksum) -> TurnProof,
        budget: &mut Budget,
    ) -> Result<WakeChange, MailboxError> {
        let count = snapshot.prompt_holds.len();
        if let HoldScope::Pass(now) = scope {
            snapshot.remove_expired_holds(now, quiet);
        }
        let expired = count != snapshot.prompt_holds.len();
        let mut proofs = Vec::new();
        for hold in snapshot.prompt_holds {
            if budget.deadline.remaining().is_err() {
                break;
            }
            if let HoldScope::Turn { thread, turn } = scope
                && (hold.thread != thread || hold.turn != turn)
            {
                continue;
            }
            let proof = proof_for(&hold.thread, &hold.turn, &hold.digest);
            if !matches!(proof, TurnProof::Unknown) {
                proofs.push((hold, proof));
            }
        }
        if proofs.is_empty() && !expired {
            return Ok(WakeChange::Keep);
        }

        // A concurrent writer can change both the holds and the claims during the history read.
        let lock = self.lock(budget)?;
        let (mut schedule, index) = Self::read(&lock, budget)?;
        let before = schedule.delivery_due(quiet);
        let count = schedule.prompt_holds.len();
        if let HoldScope::Pass(now) = scope {
            schedule.remove_expired_holds(now, quiet);
        }
        for (hold, proof) in proofs {
            let end = match proof {
                TurnProof::User => HoldEnd::UserPrompt,
                TurnProof::Queue(deliveries)
                    if deliveries.iter().any(|delivery| {
                        StoredClaim::read(self, *delivery, budget).is_ok_and(|claim| {
                            let native = claim.facts().destination.native_id();
                            matches!(native, NativeId::Codex(id) if id == &hold.thread)
                        })
                    }) =>
                {
                    HoldEnd::QueueTurn
                },
                TurnProof::Queue(_) | TurnProof::Unknown => HoldEnd::NotProved,
            };
            schedule.end_hold(&hold, end);
        }
        if schedule.prompt_holds.len() == count {
            return Ok(WakeChange::Keep);
        }
        schedule.restore_delivery(&index, quiet);
        let after = schedule.delivery_due(quiet);
        let version = schedule.version;
        let stored = schedule.commit(&lock, version, budget)?.wake;
        Ok(match (before, after, stored) {
            (Some(old), Some(due), Some(wake)) if due < old && due < wake.armed_for => {
                WakeChange::ArmEarlier(wake)
            },
            _ => WakeChange::Keep,
        })
    }
}

#[derive(Clone, Copy)]
enum HoldScope<'a> {
    Turn { thread: &'a str, turn: &'a str },
    Pass(Timestamp),
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::BTreeSet;
    use std::ffi::OsString;
    use std::fs;
    use std::time::Duration;

    use serde_json::Value;
    use serde_json::json;

    use super::Mailbox;
    use super::MailboxError;
    use crate::budget::Budget;
    use crate::budget::tests;
    use crate::constants::SHUTDOWN_HEADROOM;
    use crate::identity::MailboxId;
    use crate::identity::Priority;
    use crate::mailbox::constants::INDEX_FILE;
    use crate::mailbox::constants::SCHEDULE_FILE;
    use crate::mailbox::fixture;
    use crate::mailbox::fixture::Fixture;
    use crate::mailbox::fixture::MAILBOX;
    use crate::mailbox::fixture::WAIT;
    use crate::mailbox::index::Index;
    use crate::mailbox::lock::LockError;
    use crate::mailbox::prompt;
    use crate::wake::timer::ArmedWake;
    use crate::wake::timer::WakeState;

    const OTHER_MAILBOX: &str = "session-a";
    const PROMPT: &str = "2026-02-28T10:12:00.000000Z";

    /// A time limit that leaves 5 ms for the lock.
    const SHORT: Duration = SHUTDOWN_HEADROOM.saturating_add(Duration::from_millis(5));

    /// A mailbox with one routine message, its deadline and its timer.
    fn waiting(fixture: &Fixture) -> Mailbox { waiting_with_name(fixture, MAILBOX) }

    fn waiting_with_name(fixture: &Fixture, name: &str) -> Mailbox {
        let budget = &mut fixture::budget();
        let mailbox =
            fixture::open_mailbox(fixture.root(), name, &fixture.settings, budget).unwrap();
        let lock = mailbox.lock(budget).unwrap();
        let (mut schedule, _) = Mailbox::read(&lock, budget).unwrap();
        let version = schedule.version;
        let deadline = fixture::time("2026-02-28T10:15:00Z");
        schedule.counts.routine.add(4);
        schedule.batch_start = Some(fixture::time("2026-02-28T10:00:00Z"));
        schedule.deadlines.delivery = Some(deadline);
        schedule.wake = Some(ArmedWake {
            armed_for: deadline,
            unit: "timer".to_owned(),
            version,
            state: WakeState::Confirmed,
        });
        schedule.commit(&lock, version, budget).unwrap();
        mailbox
    }

    fn schedule(mailbox: &Mailbox) -> Value { fixture::stored(&mailbox.folder, SCHEDULE_FILE) }

    /// The names in the folder of the mailbox.
    fn file_names(mailbox: &Mailbox) -> BTreeSet<OsString> {
        fs::read_dir(&mailbox.folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect()
    }

    fn record_at(mailbox: &Mailbox, at: &str, budget: &mut Budget) {
        prompt::record(mailbox, fixture::time(at), budget).unwrap();
    }

    #[test]
    fn a_prompt_changes_only_its_own_time() {
        let mut fixture = Fixture::new();
        let mailbox = waiting(&fixture);
        let mut expected = schedule(&mailbox);
        expected["version"] = json!(expected["version"].as_u64().unwrap() + 1);
        expected["last_user_prompt"] = json!(PROMPT);

        record_at(&mailbox, PROMPT, &mut fixture.budget);
        assert_eq!(schedule(&mailbox), expected);
    }

    #[test]
    fn a_prompt_that_is_not_later_changes_nothing() {
        let mut fixture = Fixture::new();
        let mailbox = waiting(&fixture);
        record_at(&mailbox, PROMPT, &mut fixture.budget);
        let before = schedule(&mailbox);
        for at in ["2026-02-28T10:05:00Z", PROMPT] {
            record_at(&mailbox, at, &mut fixture.budget);
            assert_eq!(schedule(&mailbox), before, "{at}");
        }
    }

    #[test]
    fn a_mailbox_with_no_routine_mail_does_not_change() {
        let mut fixture = Fixture::new();
        let mailbox = fixture.open().unwrap();
        let before = schedule(&mailbox);
        record_at(&mailbox, PROMPT, &mut fixture.budget);
        assert_eq!(schedule(&mailbox), before);
    }

    #[test]
    fn an_absent_mailbox_stays_absent() {
        let mut fixture = Fixture::new();
        let id = MailboxId::try_from("staff-s0a1b2c3d4e5").unwrap();
        let mailbox = Mailbox::at(fixture.root(), &id);
        record_at(&mailbox, PROMPT, &mut fixture.budget);
        assert_eq!(fs::read_dir(fixture.root()).unwrap().count(), 0);
    }

    #[test]
    fn a_mailbox_with_mail_and_no_schedule_is_an_error() {
        let mut fixture = Fixture::new();
        let mailbox = fixture.open().unwrap();
        let lock = mailbox.lock(&fixture.budget).unwrap();
        let mut index = Index::read(&mailbox.folder, &mut fixture.budget).unwrap();
        let entry = fixture::publish(&lock, &fixture::message("body"), Priority::Routine);
        index.entries.push(entry);
        let bytes = serde_json::to_vec(&index).unwrap();
        fs::write(mailbox.folder.join(INDEX_FILE), bytes).unwrap();
        fs::remove_file(mailbox.folder.join(SCHEDULE_FILE)).unwrap();
        drop(lock);

        let result = prompt::record(&mailbox, fixture::time(PROMPT), &mut fixture.budget);
        assert!(
            matches!(result, Err(MailboxError::ScheduleMissing)),
            "{result:?}"
        );
        let stored = Index::read(&mailbox.folder, &mut fixture.budget).unwrap();
        assert_eq!(stored, index);
        assert!(!mailbox.folder.join(SCHEDULE_FILE).exists());
    }

    #[test]
    fn a_mailbox_with_no_mail_and_no_schedule_gets_no_file() {
        let mut fixture = Fixture::new();
        let mailbox = fixture.open().unwrap();
        fs::remove_file(mailbox.folder.join(SCHEDULE_FILE)).unwrap();
        let files = file_names(&mailbox);
        record_at(&mailbox, PROMPT, &mut fixture.budget);
        assert_eq!(file_names(&mailbox), files);

        // The creation of a mailbox can also stop before its first file.
        fs::remove_dir_all(&mailbox.folder).unwrap();
        fs::create_dir(&mailbox.folder).unwrap();
        record_at(&mailbox, PROMPT, &mut fixture.budget);
        assert_eq!(file_names(&mailbox), BTreeSet::new());
    }

    #[test]
    fn a_busy_mailbox_does_not_change() {
        let fixture = Fixture::new();
        let mailbox = waiting(&fixture);
        let before = schedule(&mailbox);
        let _lock = mailbox.lock(&fixture.budget).unwrap();
        let mut budget = Budget {
            deadline: tests::controlled(SHORT),
            ..fixture::budget()
        };
        let result = tests::after_wait(budget.deadline, SHORT, || {
            prompt::record(&mailbox, fixture::time(PROMPT), &mut budget)
        });
        assert!(matches!(result, Err(MailboxError::Lock(LockError::Busy))));
        assert_eq!(schedule(&mailbox), before);
    }

    #[test]
    fn a_busy_mailbox_does_not_use_the_time_of_the_next_one() {
        let mut fixture = Fixture::new();
        let busy = waiting(&fixture);
        let other = waiting_with_name(&fixture, OTHER_MAILBOX);
        let _lock = busy.lock(&fixture.budget).unwrap();
        let root = fixture.root().to_owned();
        let deadline = tests::controlled(SHORT);
        let mut limits = [deadline, tests::controlled(WAIT)].into_iter();
        let errors = tests::after_wait(deadline, SHORT, || {
            prompt::record_prompt(
                &root,
                vec![busy.id, other.id.clone()],
                fixture::time(PROMPT),
                || limits.next().unwrap(),
                &mut fixture.budget,
            )
        });
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].0.to_string(), MAILBOX);
        assert_eq!(schedule(&other)["last_user_prompt"], json!(PROMPT));
    }

    #[test]
    fn a_prompt_that_changes_nothing_does_not_wait_for_the_lock() {
        let mut fixture = Fixture::new();
        let mailbox = waiting(&fixture);
        record_at(&mailbox, PROMPT, &mut fixture.budget);
        // A change needs this lock and ends with an error.
        let _lock = mailbox.lock(&fixture.budget).unwrap();
        record_at(&mailbox, PROMPT, &mut fixture.budget);
    }
}
