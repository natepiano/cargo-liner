//! The store of the record of a direct message, with the wake for its first later check.

use std::num::NonZeroU32;
use std::path::Path;
use std::time::Duration;

use super::DirectClaim;
use super::DirectFacts;
use super::DirectMail;
use super::DirectStage;
use super::QueueRow;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::Priority;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::arming::PreparedWake;
use crate::mailbox::claim;
use crate::mailbox::claim::ClaimContent;
use crate::mailbox::claim::ClaimFacts;
use crate::mailbox::claim::Sent;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::constants::DIRECT_CLAIMS;
use crate::mailbox::record::RecordError;
use crate::mailbox::schedule;
use crate::mailbox::schedule::ScheduleError;
use crate::mailbox::settlement;
use crate::mailbox::settlement::Books;
use crate::mailbox::settlement::Terms;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::process::ProcessIdentity;
use crate::transport::Destination;
use crate::transport::ProvenRoute;
use crate::transport::Submission;
use crate::wake::timer::Timers;

/// Why the record of a direct message has no wake.
#[derive(Debug, thiserror::Error)]
pub(crate) enum KeepError {
    /// The mailbox has no record, so no later check follows.
    #[error(transparent)]
    NoRecord(#[from] MailboxError),
    /// The record could not be removed again, so a later pass of the mailbox can check it.
    #[error(transparent)]
    RecordStays(MailboxError),
}

impl KeepError {
    /// The error of a store that failed with `error` and then removed its record with the result
    /// `removal`.
    const fn after_removal<E>(error: MailboxError, removal: &Result<(), E>) -> Self {
        match removal {
            Ok(()) => Self::NoRecord(error),
            Err(_) => Self::RecordStays(error),
        }
    }
}

/// A direct message that went out with no proof of its arrival.
pub(crate) struct UnprovenMail<'a> {
    pub(crate) message:         &'a StoredMessage,
    pub(crate) destination:     &'a Destination,
    pub(crate) submission:      &'a Submission,
    /// It has the position where the next check starts.
    pub(crate) route:           ProvenRoute,
    pub(crate) queue_row:       QueueRow,
    pub(crate) submitted_at:    Timestamp,
    /// The bytes that the later checks can read.
    pub(crate) read_bytes_left: u64,
}

impl UnprovenMail<'_> {
    fn claim(
        &self,
        now: Timestamp,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<DirectClaim, MailboxError> {
        let Self {
            message,
            destination,
            submission,
            route,
            queue_row,
            submitted_at,
            read_bytes_left,
        } = self;
        let elapsed = now.since(*submitted_at);
        let offsets = settings.receipts.check_offsets.iter();
        Ok(DirectClaim {
            facts:  ClaimFacts {
                delivery:    submission.delivery,
                messages:    vec![message.id],
                priority:    Priority::Urgent,
                destination: Destination::clone(destination),
                attempt:     NonZeroU32::MIN,
                owner:       ProcessIdentity::current(budget)?,
            },
            sent:   Sent {
                text_checksum:   submission.checksum.clone(),
                route:           route.clone(),
                submitted_at:    *submitted_at,
                // The command did the first check.
                checks_done:     offsets.filter(|offset| **offset <= elapsed).count().max(1),
                read_bytes_left: *read_bytes_left,
            },
            direct: DirectFacts {
                mail:          DirectMail {
                    sender:      message.from.clone(),
                    to:          message.to.clone(),
                    reply_route: message.reply_route.clone(),
                },
                expected_text: route.expected_text(&submission.text),
                queue_row:     *queue_row,
                stage:         DirectStage::Checking,
            },
        })
    }
}

/// Stores the record of `mail` in the folder `root` of the mailboxes, with the wake for its next
/// check. The delivery can have used all of its time up to `deadline`, so the store has a budget of
/// its own.
pub(crate) fn keep(
    root: &Path,
    mail: &UnprovenMail<'_>,
    now: Timestamp,
    timers: &Timers,
    deadline: Deadline,
    settings: &Settings,
) -> Result<(), KeepError> {
    let id = mail.message.mailbox();
    let open = |budget: &mut Budget| Mailbox::open_in(root, &id, settings, budget);
    keep_in(open, mail, now, timers, deadline, settings)
}

/// Stores the record of `mail` in the mailbox that `open` gives.
pub(crate) fn keep_in(
    mut open: impl FnMut(&mut Budget) -> Result<Mailbox, MailboxError>,
    mail: &UnprovenMail<'_>,
    now: Timestamp,
    timers: &Timers,
    deadline: Deadline,
    settings: &Settings,
) -> Result<(), KeepError> {
    let budget = &mut settlement::budget_after(deadline, settings);
    let mut store = || {
        let mailbox = open(budget)?;
        store_in(&mailbox, mail, now, timers, settings, budget)
    };
    match store() {
        // A cleanup removed the files of the empty mailbox before the lock of the store.
        Err(KeepError::NoRecord(MailboxError::Schedule(ScheduleError::Record(
            RecordError::Missing,
        )))) => store(),
        stored => stored,
    }
}

fn store_in(
    mailbox: &Mailbox,
    mail: &UnprovenMail<'_>,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<(), KeepError> {
    let terms = Terms {
        settings,
        now,
        quiet: Duration::ZERO,
    };
    let lock = mailbox.lock(budget)?;
    let mut books = Books::open(mailbox, &lock, terms, budget)?;
    if direct_claims(mailbox, budget.deadline)? >= DIRECT_CLAIMS {
        return Err(MailboxError::DirectClaimsFull.into());
    }
    let claim = mail.claim(now, settings, budget)?;
    let delivery = claim.facts.delivery;
    let at = claim.sent.next_check(settings);
    let version = schedule::next_version(books.schedule.version).map_err(MailboxError::from)?;
    let wake = if books.schedule.has_wake_for(version, at, now) {
        books.keep_wake()?;
        None
    } else {
        let schedule = &mut books.schedule;
        Some(PreparedWake::store_in(schedule, mailbox, at, settings)?)
    };
    books
        .save(claim)
        .and_then(|()| books.commit_schedule(budget))
        .map_err(|error| KeepError::after_removal(error, &claim::remove(&lock, &[delivery])))?;
    drop(lock);
    wake.map_or(Ok(()), |wake| {
        wake.start(mailbox, timers, settings, budget)
            .map_err(|error| {
                let withdrawn = withdraw(mailbox, delivery, terms, budget.deadline);
                KeepError::after_removal(error, &withdrawn)
            })
    })
}

/// The number of the readable records of direct mail.
fn direct_claims(mailbox: &Mailbox, deadline: Deadline) -> Result<usize, MailboxError> {
    let mut count = 0;
    for delivery in claim::list(&mailbox.folder)? {
        let content = StoredClaim::read_content(mailbox, delivery, deadline)?;
        if let ClaimContent::Readable(claim) = content
            && matches!(*claim, StoredClaim::Direct(_))
        {
            count += 1;
        }
    }
    Ok(count)
}

/// Removes a stored record whose wake did not start.
fn withdraw(
    mailbox: &Mailbox,
    delivery: DeliveryId,
    terms: Terms<'_>,
    deadline: Deadline,
) -> Result<(), MailboxError> {
    let budget = &mut settlement::budget_after(deadline, terms.settings);
    let lock = mailbox.lock(budget)?;
    Books::open(mailbox, &lock, terms, budget)?.end_direct(delivery, budget)
}
