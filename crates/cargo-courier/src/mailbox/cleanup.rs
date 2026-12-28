//! The cleanup of a mailbox. It removes what expired, and at the end the files of an empty mailbox.
//!
//! A call can stop after each entry. The entries that it removed are absent for the next call.

use std::fs;
use std::fs::FileType;
use std::io::ErrorKind;
use std::iter;
use std::path::Path;
use std::path::PathBuf;

use super::Mailbox;
use super::MailboxError;
use super::capacity;
use super::claim;
use super::claim::ClaimContent;
use super::claim::StoredClaim;
use super::constants::CLEANUP_RESERVATIONS;
use super::constants::DAMAGED_FOLDER;
use super::constants::DELIVERY_FOLDER;
use super::constants::FIRST_GENERATION;
use super::constants::INDEX_FILE;
use super::constants::LOCK_FILE;
use super::constants::MOVED_FOLDER;
use super::constants::PENDING_FOLDER;
use super::constants::RECEIPT_FOLDERS;
use super::constants::RECEIPTS_FOLDER;
use super::constants::REPEAT_FILE;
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
use super::repeat;
use super::schedule;
use super::schedule::CleanupPosition;
use super::schedule::MailboxCondition;
use super::schedule::NoticeCondition;
use super::schedule::Reservation;
use super::schedule::WriterState;
use super::settlement::Books;
use super::settlement::Terms;
use super::support;
use super::transfer::FindService;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::identity::DeliveryId;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Timestamp;
use crate::process;
use crate::process::Liveness;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::routing;
use crate::routing::IndexBuild;
use crate::routing::MailService;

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
            Self::Receipts => RECEIPTS_FOLDER,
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

/// A folder that holds nothing in a mailbox with no mail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MailFolder {
    Damaged,
    Delivery,
    Moved,
    Pending,
    Temporary,
}

/// An item in `damaged/` ends the search for mail before an unknown entry in another folder.
const _: () = assert!(matches!(MailFolder::ALL[0], MailFolder::Damaged));

impl MailFolder {
    /// The folders in the order of the search for mail.
    const ALL: [Self; 5] = [
        Self::Damaged,
        Self::Moved,
        Self::Delivery,
        Self::Pending,
        Self::Temporary,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Damaged => DAMAGED_FOLDER,
            Self::Moved => MOVED_FOLDER,
            Self::Delivery => DELIVERY_FOLDER,
            Self::Pending => PENDING_FOLDER,
            Self::Temporary => TEMPORARY_FOLDER,
        }
    }

    /// `Contents::Mail` when this folder of the folder `mailbox` holds mail. An absent folder holds
    /// nothing, and a path that is no folder holds nothing too. An entry that is no mail is an
    /// error.
    fn contents(self, mailbox: &Path) -> Result<Contents, MailboxError> {
        let path = mailbox.join(self.name());
        let mut entries = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Contents::Nothing),
            Ok(metadata) if !metadata.is_dir() => return Ok(Contents::Nothing),
            metadata => metadata
                .and_then(|_| fs::read_dir(&path))
                .map_err(DurableError::at(&path))?,
        };
        // Whether a mailbox gives a name to a file of this folder.
        let is_mail_name: fn(&str) -> bool = match self {
            // Each entry is an item that a person must see, so the first one is sufficient.
            Self::Damaged | Self::Moved => {
                let item = entries
                    .next()
                    .transpose()
                    .map_err(DurableError::at(&path))?;
                return Ok(item.map_or(Contents::Nothing, |_| Contents::Mail));
            },
            Self::Delivery => |name| capacity::record_id::<DeliveryId>(name).is_some(),
            Self::Pending => |name| capacity::record_id::<MessageId>(name).is_some(),
            Self::Temporary => |name| writer_of(name).is_some(),
        };
        let mut contents = Contents::Nothing;
        for entry in entries {
            let entry = entry.map_err(DurableError::at(&path))?;
            let file_type = entry.file_type().map_err(DurableError::at(&path))?;
            let is_mail = EntryType::from(file_type) == EntryType::Usual(EntryKind::File)
                && entry.file_name().to_str().is_some_and(is_mail_name);
            if !is_mail {
                return Err(MailboxError::UnknownEntry(entry.path()));
            }
            contents = Contents::Mail;
        }
        Ok(contents)
    }
}

/// The kinds of entries that the folder of a mailbox can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryKind {
    File,
    Folder,
}

impl EntryKind {
    /// Whether an empty mailbox can have an entry of this kind at `path` in its folder.
    fn is_known_at(self, path: &Path) -> bool {
        let is_one_of = |names: &[&str]| names.iter().any(|name| path == Path::new(name));
        match self {
            Self::File => {
                is_one_of(&[INDEX_FILE, LOCK_FILE, REPEAT_FILE, SCHEDULE_FILE])
                    || receipts::is_page(path)
            },
            Self::Folder => {
                is_one_of(&MailFolder::ALL.map(MailFolder::name)) || is_one_of(&RECEIPT_FOLDERS)
            },
        }
    }
}

/// The type of an entry on the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryType {
    Usual(EntryKind),
    /// A symbolic link, a pipe, a socket or a device. No mailbox has one.
    Special,
}

impl From<FileType> for EntryType {
    fn from(file_type: FileType) -> Self {
        if file_type.is_file() {
            Self::Usual(EntryKind::File)
        } else if file_type.is_dir() {
            Self::Usual(EntryKind::Folder)
        } else {
            Self::Special
        }
    }
}

/// The entries that one call can still inspect, with the records that it changes.
struct Sweep<'a> {
    find_service: &'a FindService<'a>,
    books:        Books<'a>,
    /// The entries that one call can inspect.
    limit:        usize,
    left:         usize,
    /// The first expiry that this cleanup saw, also in its earlier calls.
    expiry:       Option<Timestamp>,
    /// The first damaged receipt page that this call read.
    damage:       Option<(PageNumber, Priority)>,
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
            // No cleanup removes a file with another name, so that file sets no time. Without a
            // time, the writer gave the file its final name after the read of the folder.
            if let Some(writer) = writer_of(&name)
                && let Some(expires) =
                    durable::expiry(&folder.join(&name), settings.temporary_expiry)?
            {
                if now < expires {
                    self.keep_until(expires);
                } else if self.is_abandoned(writer, budget)? {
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

    /// Whether the writer `pid` of a temporary file stopped. The name of the file has only the
    /// `Pid`, and a reservation also has the start of the writer.
    fn is_abandoned(&self, pid: Pid, budget: &mut Budget) -> Result<bool, MailboxError> {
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
                // A stopped writer leaves no record of who added the count.
                let _ = repeat::take_back(lock, id, settings, budget.deadline);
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
        let referenced = self.referenced(budget.deadline)?;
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
                    // A file in the place of a folder damages each page of this folder.
                    if self.damage.is_none() {
                        support::print_with_causes(error);
                        self.damage = Some((page, priority));
                    }
                    Vec::new()
                },
                entries => {
                    let entries = entries?;
                    self.books
                        .schedule
                        .clear_notice(MailboxCondition::DamagedReceiptPage { page, priority });
                    entries
                },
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
    fn referenced(&self, deadline: Deadline) -> Result<Vec<MessageId>, MailboxError> {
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
                StoredClaim::read_content(mailbox, delivery, deadline)?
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

    /// Asks for the notice about the first damaged receipt page. A mailbox has at most one such
    /// notice at a time.
    fn request_page_notice(&mut self) {
        let schedule = &mut self.books.schedule;
        let has_page_notice = schedule.requested_notices().any(|notice| {
            matches!(
                notice.condition(),
                NoticeCondition::Mailbox(MailboxCondition::DamagedReceiptPage { .. })
            )
        });
        if let Some((page, priority)) = self.damage
            && !has_page_notice
        {
            let condition = MailboxCondition::DamagedReceiptPage { page, priority };
            schedule.request_notice(condition, self.books.terms.now);
        }
    }

    /// Notes that the next call continues after `entry`. Call `keep_until` for that entry before
    /// this.
    fn move_after(&mut self, entry: String) {
        self.books.schedule.cleanup_position = CleanupPosition::After {
            entry,
            expiry: self.expiry,
        };
    }

    /// Ends the cleanup after its last entry. An empty mailbox loses its files, but one with an
    /// unknown entry keeps them all. The schedule of a mailbox that moved to another writer keeps
    /// the generation that refuses the earlier writer, so the files of that mailbox stay too.
    fn finish(mut self, budget: &mut Budget) -> Result<CleanupStep, MailboxError> {
        let Terms { settings, now, .. } = self.books.terms;
        let later = now.plus(settings.receipts.keep);
        self.request_page_notice();
        let mut unknown_entry = Ok(());
        let next = match self.contents(budget) {
            // What stays can have no expiry, and an entry can come between two calls into an area
            // that the first call inspected.
            Ok(Contents::Mail) => Some(self.expiry.unwrap_or(later)),
            Err(error @ MailboxError::UnknownEntry(_)) => {
                unknown_entry = Err(error);
                Some(self.expiry.unwrap_or(later))
            },
            Err(error) => return Err(error),
            Ok(Contents::Repeats(until)) => Some(until),
            Ok(Contents::Nothing) if self.keep_generation(budget) => {
                let schedule = &self.books.schedule;
                if schedule.writer_state() == WriterState::Stopped {
                    schedule.cleanup_due().map(|_| self.books.repair_time())
                } else {
                    None
                }
            },
            Ok(Contents::Nothing) => match self.list_entries() {
                Ok(entries) => {
                    remove_files(self.books.lock, &entries)?;
                    return Ok(CleanupStep::Emptied);
                },
                Err(error) => {
                    unknown_entry = Err(error);
                    Some(later)
                },
            },
        };
        let schedule = &mut self.books.schedule;
        schedule.cleanup_position = CleanupPosition::Complete;
        schedule.deadlines.cleanup = next;
        self.books.commit_schedule(budget)?;
        unknown_entry.map(|()| CleanupStep::Done)
    }

    /// Keep the stop until a current staff index shows that new mail goes elsewhere.
    fn keep_generation(&self, budget: &mut Budget) -> bool {
        let schedule = &self.books.schedule;
        if schedule.writer_state() == WriterState::Taking || schedule.cleanup_due().is_none() {
            return schedule.writer_generation != FIRST_GENERATION;
        }
        let service =
            (self.find_service)(self.books.mailbox.id(), self.books.terms.settings, budget);
        !matches!(service, Ok(MailService::Old | MailService::NotRecorded))
    }

    /// Each entry of an empty mailbox. A folder comes after the entries that it holds. An entry
    /// that no mailbox has, or that has another kind, is an error.
    fn list_entries(&self) -> Result<Vec<(PathBuf, EntryKind)>, MailboxError> {
        let mailbox = self.books.lock.folder();
        let mut found = Vec::new();
        // The empty name is the folder of the mailbox.
        for folder in iter::once("").chain(RECEIPT_FOLDERS).map(Path::new) {
            let path = mailbox.join(folder);
            let entries = match fs::read_dir(&path) {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                entries => entries.map_err(DurableError::at(&path))?,
            };
            for entry in entries {
                let entry = entry.map_err(DurableError::at(&path))?;
                let path = entry.path();
                let file_type = entry.file_type().map_err(DurableError::at(&path))?;
                let name = folder.join(entry.file_name());
                match EntryType::from(file_type) {
                    EntryType::Usual(kind) if kind.is_known_at(&name) => found.push((path, kind)),
                    EntryType::Usual(_) | EntryType::Special => {
                        return Err(MailboxError::UnknownEntry(path));
                    },
                }
            }
        }
        found.reverse();
        Ok(found)
    }

    /// Looks at the files, because the counts can differ from them after a stop. An unknown entry
    /// in a folder of the mail is an error.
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
            || schedule.open_notices().next().is_some()
        {
            return Ok(Contents::Mail);
        }
        let mut found = Contents::Nothing;
        // An item in `damaged/` ends the search. This reads each other folder to its end, so mail
        // there hides no unknown entry.
        for folder in MailFolder::ALL {
            if folder.contents(lock.folder())? == Contents::Mail {
                found = Contents::Mail;
                if matches!(folder, MailFolder::Damaged | MailFolder::Moved) {
                    break;
                }
            }
        }
        if found == Contents::Mail {
            return Ok(found);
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
/// item in `damaged/`, a claim, a damaged receipt page or an entry that no mailbox has. Such a page
/// gives a notice and no error. The error about such an entry is the result after the other work.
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
    clean_with_service(mailbox, terms, limit, budget, &|id, settings, budget| {
        routing::mail_service(id, IndexBuild::Forbidden, settings, budget)
    })
}

pub(super) fn clean_with_service(
    mailbox: &Mailbox,
    terms: Terms<'_>,
    limit: usize,
    budget: &mut Budget,
    find_service: &FindService<'_>,
) -> Result<CleanupStep, MailboxError> {
    let lock = mailbox.lock(budget)?;
    let mut sweep = Sweep {
        find_service,
        books: Books::open(mailbox, &lock, terms, budget)?,
        limit,
        left: limit,
        expiry: None,
        damage: None,
    };
    match sweep.run(budget)? {
        AreaStep::Complete => sweep.finish(budget),
        AreaStep::Full => {
            sweep.request_page_notice();
            sweep.books.schedule.deadlines.cleanup = Some(terms.now);
            sweep.books.commit_schedule(budget)?;
            Ok(CleanupStep::More)
        },
    }
}

/// The process that wrote the temporary file `name`. Another name gives nothing.
fn writer_of(name: &str) -> Option<Pid> {
    let (_, pid) = name.strip_suffix(TEMPORARY_SUFFIX)?.rsplit_once('.')?;
    pid.parse::<u32>().ok().map(Pid::from)
}

/// Removes `entries` of an empty mailbox except the lock. The schedule goes first, so a stop after
/// it leaves a mailbox with no work. An error after that changes no result, because the next
/// admission makes the files again.
fn remove_files(lock: &MailboxLock, entries: &[(PathBuf, EntryKind)]) -> Result<(), DurableError> {
    let schedule = lock.folder().join(SCHEDULE_FILE);
    match durable::remove(lock, &[SCHEDULE_FILE.to_owned()]) {
        // Without a proof that the schedule is gone, the mailbox still has it.
        Err(error) if schedule.try_exists().unwrap_or(true) => Err(error),
        removed => {
            support::print_failure(removed.and_then(|_| remove_other_files(lock, entries)));
            Ok(())
        },
    }
}

/// Removes what `remove_files` left after the schedule. It continues after an error and gives the
/// first one. A folder that is not empty stays.
fn remove_other_files(
    lock: &MailboxLock,
    entries: &[(PathBuf, EntryKind)],
) -> Result<(), DurableError> {
    let lock_file = lock.folder().join(LOCK_FILE);
    let schedule = lock.folder().join(SCHEDULE_FILE);
    let mut result = Ok(());
    for (path, kind) in entries {
        if *path == lock_file || *path == schedule || *path == lock.folder().join(MOVED_FOLDER) {
            continue;
        }
        let removed = match kind {
            EntryKind::File => fs::remove_file(path),
            EntryKind::Folder => fs::remove_dir(path),
        };
        result = result.and_then(|()| removed.map_err(DurableError::at(path)));
    }
    let flushed = durable::flush_parent(&lock_file);
    result.and(flushed)
}
