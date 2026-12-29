//! The due work of a mailbox and the time of its next pass.

use super::constants::RESERVATION_WAIT;
use crate::budget::Budget;
use crate::identity::DeliveryId;
use crate::identity::Priority;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::schedule::WriterState;
use crate::mailbox::settlement::Books;
use crate::mailbox::settlement::ClaimTime;
use crate::mailbox::settlement::ClaimWork;
use crate::mailbox::settlement::Terms;
use crate::message::Hold;
use crate::message::Timestamp;

/// One part of a pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Work {
    /// The delivery of the oldest urgent message, or of one routine batch.
    Deliver(Priority),
    Check(DeliveryId),
    /// The next check of a direct message, or its notice.
    Direct(DeliveryId),
    Retry {
        delivery: DeliveryId,
        priority: Priority,
    },
    /// The cleanup, which needs no route.
    Clean,
    /// The notices, which need no route.
    Notify,
}

/// Work that a pass did not do.
#[derive(Clone, Copy, Debug)]
pub(super) struct Undone {
    pub(super) work: Work,
    pub(super) wait: Wait,
}

/// How long `Undone` work waits. A pass at once would find the same state.
#[derive(Clone, Copy, Debug)]
pub(super) enum Wait {
    RepairInterval,
    /// The route takes the work from this time.
    Until(Timestamp),
}

/// What a mailbox waits for. A hold keeps the routine mail and its retries.
pub(super) struct Agenda<'a> {
    pub(super) books:       &'a Books<'a>,
    /// The times of the claims of `books`.
    pub(super) claim_times: &'a [ClaimTime],
    pub(super) hold:        Hold,
}

impl Agenda<'_> {
    /// The due work in the order of the pass.
    pub(super) fn due(&self) -> Vec<Work> {
        let now = self.books.terms.now;
        let mail_is_due = |priority| self.mail_time(priority).is_some_and(|at| at <= now);
        let claim_work: Vec<_> = self
            .claim_times
            .iter()
            .filter(|claim| self.claim_due(claim) <= now)
            .filter_map(|claim| self.claim_work(claim))
            .collect();
        let retries = |first: Priority| {
            claim_work.iter().copied().filter(
                move |work| matches!(work, Work::Retry { priority, .. } if *priority == first),
            )
        };

        let mut due = Vec::new();
        due.extend(mail_is_due(Priority::Urgent).then_some(Work::Deliver(Priority::Urgent)));
        due.extend(
            claim_work
                .iter()
                .copied()
                .filter(|work| matches!(work, Work::Check(_))),
        );
        due.extend(retries(Priority::Urgent));
        due.extend(retries(Priority::Routine));
        due.extend(mail_is_due(Priority::Routine).then_some(Work::Deliver(Priority::Routine)));
        // A message that went out already does not keep the mail that waits.
        due.extend(
            claim_work
                .iter()
                .copied()
                .filter(|work| matches!(work, Work::Direct(_))),
        );
        let cleanup_is_due = self.cleanup_time().is_some_and(|at| at <= now);
        due.extend(cleanup_is_due.then_some(Work::Clean));
        due.extend(self.notices_are_due().then_some(Work::Notify));
        due
    }

    /// The time of the next pass. Only the work in `undone` waits longer than its own time. The
    /// notice about a delay needs no time here, because the mail that waits gives a later pass.
    pub(super) fn next_wake(&self, undone: &[Undone]) -> Option<Timestamp> {
        let now = self.books.terms.now;
        let next_time = |work: Work, at: Timestamp| {
            let start = match undone.iter().find(|undone| undone.work == work) {
                None => now,
                Some(Undone {
                    wait: Wait::RepairInterval,
                    ..
                }) => self.books.repair_time(),
                Some(Undone {
                    wait: Wait::Until(free),
                    ..
                }) => now.max(*free),
            };
            at.max(start)
        };
        let mail = [Priority::Urgent, Priority::Routine]
            .into_iter()
            .filter_map(|priority| {
                Some(next_time(
                    Work::Deliver(priority),
                    self.mail_time(priority)?,
                ))
            });
        let claims = self
            .claim_times
            .iter()
            .filter_map(|claim| match claim.work {
                ClaimWork::Attempt | ClaimWork::End => Some(claim.at),
                ClaimWork::Check | ClaimWork::Direct | ClaimWork::Retry(_) => {
                    Some(next_time(self.claim_work(claim)?, self.claim_due(claim)))
                },
            });
        // The writer of a reservation has a little time before its mail is due.
        let reservations = self
            .books
            .schedule
            .open_reservations()
            .filter(|held| self.can_go(held.priority))
            .map(|held| self.due_time(held.priority).max(now.plus(RESERVATION_WAIT)));
        let cleanup = self.cleanup_time().map(|at| next_time(Work::Clean, at));
        let notices = self
            .books
            .schedule
            .notice_due()
            .map(|at| next_time(Work::Notify, at));
        mail.chain(claims)
            .chain(reservations)
            .chain(cleanup)
            .chain(notices)
            .min()
    }

    /// Whether a condition has a due notice, or due mail waits too long. No hold keeps the notice
    /// of a condition.
    fn notices_are_due(&self) -> bool {
        self.books.condition_notices_are_due()
            || (self.hold == Hold::Active && !self.books.delayed_mail(self.claim_times).is_empty())
    }

    /// The time of the cleanup. No hold keeps it.
    const fn cleanup_time(&self) -> Option<Timestamp> { self.books.schedule.cleanup_due() }

    fn can_go(&self, priority: Priority) -> bool {
        self.books.schedule.writer_state() == WriterState::Taking
            && (priority == Priority::Urgent || self.hold == Hold::Active)
    }

    /// The time of the mail that no delivery has.
    fn mail_time(&self, priority: Priority) -> Option<Timestamp> {
        self.books.index.oldest_unclaimed(priority)?;
        self.can_go(priority).then(|| self.due_time(priority))
    }

    fn due_time(&self, priority: Priority) -> Timestamp {
        let Terms { now, quiet, .. } = self.books.terms;
        let due = match priority {
            Priority::Urgent => now,
            Priority::Routine => self.books.schedule.delivery_due(quiet).unwrap_or(now),
        };
        self.after_pause(due)
    }

    fn claim_due(&self, claim: &ClaimTime) -> Timestamp {
        match claim.work {
            ClaimWork::Retry(_) => self.after_pause(claim.at),
            _ => claim.at,
        }
    }

    fn after_pause(&self, due: Timestamp) -> Timestamp {
        self.books
            .terms
            .refusal_pause(&self.books.schedule)
            .map_or(due, |until| due.max(until))
    }

    /// The work of a claim that waits for a pass.
    fn claim_work(&self, claim: &ClaimTime) -> Option<Work> {
        let ClaimTime { delivery, work, .. } = *claim;
        match work {
            ClaimWork::Check => Some(Work::Check(delivery)),
            ClaimWork::Direct => Some(Work::Direct(delivery)),
            ClaimWork::Retry(priority) => self
                .can_go(priority)
                .then_some(Work::Retry { delivery, priority }),
            ClaimWork::Attempt | ClaimWork::End => None,
        }
    }
}

/// Reads the agenda of the locked `mailbox`, whose recipient has the hold `hold`, and gives it to
/// `answer`. It changes nothing.
pub(super) fn read<T>(
    mailbox: &Mailbox,
    lock: &MailboxLock,
    terms: Terms<'_>,
    hold: Hold,
    budget: &mut Budget,
    answer: impl FnOnce(&Agenda<'_>) -> T,
) -> Result<T, MailboxError> {
    let books = Books::open(mailbox, lock, terms, budget)?;
    let claim_times = books.claim_times(budget.deadline)?;
    Ok(answer(&Agenda {
        books: &books,
        claim_times: &claim_times,
        hold,
    }))
}
