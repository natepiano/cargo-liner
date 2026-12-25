//! The cleanup of a mailbox. It removes what expired, and at the end the files of an empty mailbox.
//!
//! A call can stop after each entry. The entries that it removed are absent for the next call.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use super::Mailbox;
use super::MailboxError;
use super::capacity;
use super::claim;
use super::claim::ClaimContent;
use super::claim::StoredClaim;
use super::constants::CLEANUP_RECEIPTS;
use super::constants::CLEANUP_RESERVATIONS;
use super::constants::DAMAGED_FOLDER;
use super::constants::DELIVERY_FOLDER;
use super::constants::FIRST_GENERATION;
use super::constants::INDEX_FILE;
use super::constants::LOCK_FILE;
use super::constants::PENDING_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::constants::TEMPORARY_FOLDER;
use super::constants::TEMPORARY_SUFFIX;
use super::damaged::ItemPlace;
use super::durable;
use super::durable::DurableError;
use super::lock::MailboxLock;
use super::log;
use super::log::LogCommand;
use super::log::LogEvent;
use super::log::LogOutcome;
use super::log::LogSubject;
use super::pending;
use super::receipts;
use super::receipts::PageNumber;
use super::receipts::ReceiptError;
use super::repeat;
use super::schedule;
use super::schedule::CleanupPosition;
use super::schedule::NoticeState;
use super::schedule::Reservation;
use super::settlement::Books;
use super::settlement::Terms;
use super::support;
use crate::budget::Budget;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Timestamp;
use crate::process;
use crate::process::Liveness;
use crate::process::Pid;
use crate::process::ProcessError;

/// What one call of the cleanup left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CleanupStep {
    /// It inspected each entry. The deadline is the first expiry.
    Done,
    /// The call reached its limit. The next call continues.
    More,
    /// The mailbox was empty. Only its lock file stays.
    Emptied,
}

/// Why the cleanup stopped before its end.
#[derive(Debug, thiserror::Error)]
#[error("the cleanup of mailbox {mailbox} stopped")]
pub(crate) struct CleanupError {
    mailbox: MailboxId,
    source:  MailboxError,
}

/// The kinds of entries in the order of the cleanup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Area {
    Temporary,
    Reservations,
    Receipts,
}

impl Area {
    const ALL: [Self; 3] = [Self::Temporary, Self::Reservations, Self::Receipts];

    /// The first part of a position in this area.
    const fn word(self) -> &'static str {
        match self {
            Self::Temporary => TEMPORARY_FOLDER,
            Self::Reservations => CLEANUP_RESERVATIONS,
            Self::Receipts => CLEANUP_RECEIPTS,
        }
    }

    /// The area of the position `text`, and the last entry that a call inspected there.
    fn of_position(text: &str) -> Option<(Self, &str)> {
        let (word, entry) = text.split_once('/')?;
        let area = Self::ALL.into_iter().find(|area| area.word() == word)?;
        Some((area, entry))
    }

    /// The position of the entry `name` of this area.
    fn position_of(self, name: &str) -> String { format!("{}/{name}", self.word()) }
}

/// How the cleanup of one area ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AreaStep {
    Complete,
    /// The next entry would pass the limit of the call.
    Full,
}

/// What a mailbox still holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Contents {
    Nothing,
    /// Only the record of repeated texts. The last text leaves its window at this time.
    Repeats(Timestamp),
    Mail,
}

/// The entries that one call can still inspect, with the records that it changes.
struct Sweep<'a> {
    books:  Books<'a>,
    /// The entries that one call can inspect.
    limit:  usize,
    left:   usize,
    /// The first expiry that this cleanup saw, also in its earlier calls.
    expiry: Option<Timestamp>,
    /// The error of the first damaged receipt page. The call gives it after its other work.
    damage: Result<(), ReceiptError>,
}

impl Sweep<'_> {
    /// Inspects the entries after the stored position.
    fn run(&mut self, budget: &mut Budget) -> Result<AreaStep, MailboxError> {
        let position = self.books.schedule.cleanup_position.clone();
        let stored = match &position {
            CleanupPosition::Complete => None,
            CleanupPosition::After { entry, expiry } => {
                self.expiry = *expiry;
                Area::of_position(entry)
            },
        };
        for area in Area::ALL {
            let after = match stored {
                Some((first, _)) if area < first => continue,
                Some((first, entry)) if area == first => Some(entry),
                _ => None,
            };
            let step = match area {
                Area::Temporary => self.clean_temporary(after, budget)?,
                Area::Reservations => self.clean_reservations(after, budget)?,
                Area::Receipts => self.clean_receipts(after, budget)?,
            };
            if step == AreaStep::Full {
                return Ok(AreaStep::Full);
            }
        }
        Ok(AreaStep::Complete)
    }

    /// Removes each old temporary file whose writer stopped.
    fn clean_temporary(
        &mut self,
        after: Option<&str>,
        budget: &mut Budget,
    ) -> Result<AreaStep, MailboxError> {
        let Terms { settings, now, .. } = self.books.terms;
        let lock = self.books.lock;
        let folder = lock.folder().join(TEMPORARY_FOLDER);
        // One more name shows whether the area has an entry for the next call.
        let limit = self.left.saturating_add(1);
        let names = capacity::names_after(&folder, limit, after, &budget.deadline)?;
        let mut expired = Vec::new();
        let mut step = AreaStep::Complete;
        for name in names {
            if self.count_entry() == AreaStep::Full {
                step = AreaStep::Full;
                break;
            }
            // Without a time, the writer gave the file its final name after the read of the folder.
            if let Some(expires) = durable::expiry(&folder.join(&name), settings.temporary_expiry)?
            {
                if now < expires {
                    self.keep_until(expires);
                } else if self.is_abandoned(&name, budget)? {
                    expired.push(format!("{TEMPORARY_FOLDER}/{name}"));
                } else {
                    self.keep_until(self.books.repair_time());
                }
            }
            self.move_after(Area::Temporary.position_of(&name));
        }
        durable::remove(lock, &expired)?;
        Ok(step)
    }

    /// Whether the writer of the temporary file `name` stopped. The name has only the `Pid` of the
    /// writer, and a reservation also has its start. A name with no `Pid` proves nothing.
    fn is_abandoned(&self, name: &str, budget: &mut Budget) -> Result<bool, MailboxError> {
        let Some(pid) = name
            .strip_suffix(TEMPORARY_SUFFIX)
            .and_then(|name| name.rsplit_once('.'))
            .and_then(|(_, pid)| pid.parse::<u32>().ok())
            .map(Pid::from)
        else {
            return Ok(false);
        };
        let mut writers = self
            .books
            .schedule
            .reservations
            .iter()
            .map(|held| &held.writer)
            .filter(|writer| writer.pid == pid)
            .peekable();
        if writers.peek().is_none() {
            return match process::process_start(pid, budget) {
                Err(ProcessError::Gone(_)) => Ok(true),
                Err(error @ ProcessError::Budget { .. }) => Err(error.into()),
                Ok(_) | Err(_) => Ok(false),
            };
        }
        for writer in writers {
            if writer.liveness(budget)? == Liveness::Alive {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Releases each expired reservation whose writer stopped and whose message has no file.
    fn clean_reservations(
        &mut self,
        after: Option<&str>,
        budget: &mut Budget,
    ) -> Result<AreaStep, MailboxError> {
        let Terms {
            settings,
            now,
            quiet,
        } = self.books.terms;
        let after = after.and_then(|id| MessageId::try_from(id).ok());
        let mut reservations: Vec<_> = self
            .books
            .schedule
            .open_reservations()
            .filter(|held| after.is_none_or(|after| held.id > after))
            .cloned()
            .collect();
        reservations.sort_unstable_by_key(|held| held.id);
        for reservation in reservations {
            if self.count_entry() == AreaStep::Full {
                return Ok(AreaStep::Full);
            }
            let id = reservation.id;
            if now < reservation.expires {
                self.keep_until(reservation.expires);
            } else if self.has_no_owner(&reservation, budget)? {
                let Books {
                    schedule,
                    index,
                    lock,
                    ..
                } = &mut self.books;
                schedule.release_reservation(id, index, quiet);
                // The message did not enter, so it is no copy of its text.
                repeat::take_back(lock, id, settings);
            } else {
                self.keep_until(self.books.repair_time());
            }
            self.move_after(Area::Reservations.position_of(&id.to_string()));
        }
        Ok(AreaStep::Complete)
    }

    /// Whether the writer of `reservation` stopped and left no file of the message. A repair ends
    /// the reservation of a message with a file.
    fn has_no_owner(
        &self,
        reservation: &Reservation,
        budget: &mut Budget,
    ) -> Result<bool, MailboxError> {
        let folder = self.books.lock.folder();
        Ok(reservation.writer.liveness(budget)? != Liveness::Alive
            && !pending::is_published(folder, reservation.id)?
            && !ItemPlace::Damaged.has_item(folder, reservation.id)?)
    }

    /// Removes the expired receipts that nothing names. It handles a page as a whole, and an absent
    /// or empty page counts no entry. A page above the limit is permitted only when the call
    /// inspected no entry before it, so it stops no cleanup.
    fn clean_receipts(
        &mut self,
        after: Option<&str>,
        budget: &mut Budget,
    ) -> Result<AreaStep, MailboxError> {
        let Terms { settings, now, .. } = self.books.terms;
        let lock = self.books.lock;
        let referenced = self.referenced(budget)?;
        let pages: Vec<_> = self
            .pages()
            .map(|(page, priority)| (page, priority, receipts::file_name(page, priority)))
            .collect();
        let start = after
            .and_then(|after| pages.iter().position(|(_, _, file)| file.ends_with(after)))
            .map_or(0, |last| last + 1);
        for (page, priority, file) in pages.into_iter().skip(start) {
            let entries = match receipts::expiries(lock.folder(), page, priority, budget) {
                Err(error) if error.is_damaged() => {
                    if self.damage.is_ok() {
                        self.damage = Err(error);
                    }
                    Vec::new()
                },
                entries => entries?,
            };
            if entries.len() > self.left && self.left < self.limit {
                return Ok(AreaStep::Full);
            }
            self.left = self.left.saturating_sub(entries.len());
            let mut removable = 0;
            for (id, expires) in entries {
                if now < expires {
                    self.keep_until(expires);
                } else if referenced.contains(&id) {
                    // The end of the claim writes a new receipt and sets the deadline for it.
                    self.keep_until(now.plus(settings.receipts.keep));
                } else {
                    removable += 1;
                }
            }
            if removable > 0 {
                let removed = receipts::expire(lock, page, priority, now, &referenced, budget)?;
                let stored = &mut self.books.schedule.counts.receipts.entries;
                *stored = stored.saturating_sub(removed as u64);
            }
            self.move_after(file);
        }
        Ok(AreaStep::Complete)
    }

    /// Each receipt page of the mailbox. The schedule has their number, because a changed setting
    /// changes no page.
    fn pages(&self) -> impl Iterator<Item = (PageNumber, Priority)> + use<> {
        let pages = self.books.schedule.receipt_pages;
        [Priority::Routine, Priority::Urgent]
            .into_iter()
            .flat_map(move |priority| receipts::pages(pages).map(move |page| (page, priority)))
    }

    /// The messages that the index or a claim names.
    fn referenced(&self, budget: &mut Budget) -> Result<Vec<MessageId>, MailboxError> {
        let mailbox = self.books.mailbox;
        let mut messages: Vec<_> = self
            .books
            .index
            .entries
            .iter()
            .map(|entry| entry.id)
            .collect();
        for delivery in claim::list(&mailbox.folder)? {
            // The index still names the messages of a claim with damaged content.
            if let ClaimContent::Readable(claim) =
                StoredClaim::read_content(mailbox, delivery, budget)?
            {
                messages.extend(&claim.facts().messages);
            }
        }
        Ok(messages)
    }

    /// Counts one more entry, or gives `AreaStep::Full` at the limit.
    const fn count_entry(&mut self) -> AreaStep {
        if self.left == 0 {
            return AreaStep::Full;
        }
        self.left -= 1;
        AreaStep::Complete
    }

    /// Notes that an entry stays, and that the cleanup looks at it again at `at`.
    fn keep_until(&mut self, at: Timestamp) { schedule::keep_earliest(&mut self.expiry, at); }

    /// Notes that the next call continues after `entry`. Call `keep_until` for that entry before
    /// this.
    fn move_after(&mut self, entry: String) {
        self.books.schedule.cleanup_position = CleanupPosition::After {
            entry,
            expiry: self.expiry,
        };
    }

    /// Ends the cleanup after its last entry. An empty mailbox loses its files. The schedule of a
    /// mailbox that moved to another writer keeps the generation that refuses the earlier writer,
    /// so the files of that mailbox stay.
    fn finish(mut self, budget: &mut Budget) -> Result<CleanupStep, MailboxError> {
        let Terms { settings, now, .. } = self.books.terms;
        let contents = self.contents(budget)?;
        if contents == Contents::Nothing
            && self.books.schedule.writer_generation == FIRST_GENERATION
        {
            remove_files(self.books.lock)?;
            return Ok(CleanupStep::Emptied);
        }
        let schedule = &mut self.books.schedule;
        schedule.cleanup_position = CleanupPosition::Complete;
        schedule.deadlines.cleanup = match contents {
            Contents::Nothing => None,
            Contents::Repeats(until) => Some(until),
            // What stays can have no expiry, and an entry can come between two calls into an area
            // that the first call inspected.
            Contents::Mail => Some(
                self.expiry
                    .unwrap_or_else(|| now.plus(settings.receipts.keep)),
            ),
        };
        self.books.commit_schedule(budget)?;
        self.damage?;
        Ok(CleanupStep::Done)
    }

    /// Looks at the files, because the counts can differ from them after a stop.
    fn contents(&self, budget: &mut Budget) -> Result<Contents, MailboxError> {
        let Books {
            schedule,
            index,
            lock,
            terms,
            ..
        } = &self.books;
        if !index.entries.is_empty()
            || !schedule.reservations.is_empty()
            || schedule
                .notices
                .iter()
                .any(|notice| notice.state == NoticeState::Open)
        {
            return Ok(Contents::Mail);
        }
        for name in [
            DAMAGED_FOLDER,
            DELIVERY_FOLDER,
            PENDING_FOLDER,
            TEMPORARY_FOLDER,
        ] {
            if has_entry(&lock.folder().join(name))? {
                return Ok(Contents::Mail);
            }
        }
        for (page, priority) in self.pages() {
            let entries = match receipts::expiries(lock.folder(), page, priority, budget) {
                Err(error) if error.is_damaged() => return Ok(Contents::Mail),
                entries => entries?,
            };
            if !entries.is_empty() {
                return Ok(Contents::Mail);
            }
        }
        let window_end = repeat::window_end(lock, terms.now, terms.settings, budget)
            .map_err(MailboxError::Repeat)?;
        Ok(window_end.map_or(Contents::Nothing, Contents::Repeats))
    }
}

/// Removes expired entries of the mailbox and inspects at most `limit` entries. It looks only at
/// file metadata, at the records and at the receipt pages. It never removes a pending message, an
/// item in `damaged/`, a claim or a damaged receipt page. Such a page stops no other work, and its
/// error is the result.
pub(crate) fn clean(
    mailbox: &Mailbox,
    terms: Terms<'_>,
    limit: usize,
    budget: &mut Budget,
) -> Result<CleanupStep, CleanupError> {
    let cleaned = clean_files(mailbox, terms, limit, budget);
    let Terms { settings, now, .. } = terms;
    let event = LogEvent {
        at:      now,
        command: LogCommand::Cleanup,
        mailbox: mailbox.id.clone(),
        subject: LogSubject::Mailbox,
        outcome: LogOutcome::from(&cleaned),
    };
    log::expire_and_append(mailbox.state_root(), &event, settings);
    cleaned.map_err(|source| CleanupError {
        mailbox: mailbox.id.clone(),
        source,
    })
}

fn clean_files(
    mailbox: &Mailbox,
    terms: Terms<'_>,
    limit: usize,
    budget: &mut Budget,
) -> Result<CleanupStep, MailboxError> {
    let lock = mailbox.lock(budget)?;
    let mut sweep = Sweep {
        books: Books::open(mailbox, &lock, terms, budget)?,
        limit,
        left: limit,
        expiry: None,
        damage: Ok(()),
    };
    match sweep.run(budget)? {
        AreaStep::Complete => sweep.finish(budget),
        AreaStep::Full => {
            sweep.books.schedule.deadlines.cleanup = Some(terms.now);
            sweep.books.commit_schedule(budget)?;
            sweep.damage?;
            Ok(CleanupStep::More)
        },
    }
}

/// Whether `folder` holds anything. An absent folder holds nothing.
fn has_entry(folder: &Path) -> Result<bool, DurableError> {
    match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        entries => Ok(entries.map_err(DurableError::at(folder))?.next().is_some()),
    }
}

/// Removes each file of an empty mailbox except the lock. The schedule goes first, so a stop after
/// it leaves a mailbox with no work. An error after that changes no result, because the next
/// admission makes the files again.
fn remove_files(lock: &MailboxLock) -> Result<(), DurableError> {
    let schedule = lock.folder().join(SCHEDULE_FILE);
    match durable::remove(lock, &[SCHEDULE_FILE.to_owned()]) {
        // Without a proof that the schedule is gone, the mailbox still has it.
        Err(error) if schedule.try_exists().unwrap_or(true) => Err(error),
        removed => {
            support::print_failure(removed.and_then(|_| remove_other_files(lock)));
            Ok(())
        },
    }
}

/// Removes what `remove_files` left after the schedule.
fn remove_other_files(lock: &MailboxLock) -> Result<(), DurableError> {
    durable::remove(lock, &[INDEX_FILE.to_owned()])?;
    let folder = lock.folder();
    for entry in fs::read_dir(folder).map_err(DurableError::at(folder))? {
        let entry = entry.map_err(DurableError::at(folder))?;
        if entry.file_name() == LOCK_FILE {
            continue;
        }
        let path = entry.path();
        entry
            .file_type()
            .and_then(|kind| {
                if kind.is_dir() {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                }
            })
            .map_err(DurableError::at(&path))?;
    }
    durable::flush_parent(&folder.join(LOCK_FILE))
}
