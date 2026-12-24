//! The room of a mailbox and the recount of its files.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;

use super::constants::FILE_FOLDERS;
use super::constants::PENDING_FOLDER;
use super::constants::RECORD_SUFFIX;
use super::durable;
use super::durable::DurableError;
use super::index::Index;
use super::lock::MailboxLock;
use super::schedule::Schedule;
use super::schedule::Usage;
use crate::budget::Deadline;
use crate::budget::DeadlineError;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::identity::Priority;

/// Whether a message has room. Routine and urgent mail never use the room of each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Admission {
    Fits,
    RoutineFull,
    UrgentReserveFull,
}

pub(super) const fn admission(
    schedule: &Schedule,
    priority: Priority,
    bytes: u64,
    settings: &Settings,
) -> Admission {
    let (used, room, full) = match priority {
        Priority::Routine => (
            schedule.counts.routine,
            settings.mailbox.routine,
            Admission::RoutineFull,
        ),
        Priority::Urgent => (
            schedule.counts.urgent,
            settings.mailbox.urgent,
            Admission::UrgentReserveFull,
        ),
    };
    if used.messages < room.messages && used.bytes.saturating_add(bytes) <= room.bytes {
        Admission::Fits
    } else {
        full
    }
}

/// The count of one group of files. The sum of all groups is the count of the mailbox.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct RebuildStep {
    pub(super) routine:         Usage,
    pub(super) urgent:          Usage,
    pub(super) allocated_bytes: u64,
    pub(super) next:            RebuildNext,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RebuildNext {
    /// The last file of this group. The next call starts after it.
    After(String),
    Done,
}

/// Why the files were not counted.
#[derive(Debug, thiserror::Error)]
pub(super) enum CapacityError {
    #[error("the files of the mailbox cannot be listed")]
    List(#[from] Error),
    #[error(transparent)]
    Durable(#[from] DurableError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
}

/// Counts at most `limit` files after the position `after` from their metadata.
///
/// The first group also has the reservations. A pending file that the index does not have adds only
/// its disk blocks, because its reservation has its place. The caller holds the lock for all
/// groups, so no other writer changes the files between two of them.
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the recovery"))]
pub(super) fn rebuild(
    lock: &MailboxLock,
    schedule: &Schedule,
    index: &Index,
    limit: usize,
    after: Option<&str>,
    deadline: &Deadline,
) -> Result<RebuildStep, CapacityError> {
    let mut step = RebuildStep {
        routine:         Usage::default(),
        urgent:          Usage::default(),
        allocated_bytes: 0,
        next:            RebuildNext::Done,
    };
    if after.is_none() {
        for reservation in &schedule.reservations {
            step.usage(reservation.priority).add(reservation.bytes);
        }
    }
    let priorities: BTreeMap<MessageId, Priority> = index
        .entries
        .iter()
        .map(|entry| (entry.id, entry.priority))
        .collect();
    let group = files_after(lock.folder(), limit, after, deadline)?;
    for file in &group {
        deadline.remaining()?;
        let path = lock.folder().join(file);
        let allocated = match durable::allocated_bytes(&path) {
            Ok(bytes) => bytes,
            // A writer creates its temporary file, and can remove it, with no lock.
            Err(DurableError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        };
        step.allocated_bytes = step.allocated_bytes.saturating_add(allocated);
        if let Some(priority) = message_id(file).and_then(|id| priorities.get(&id)) {
            step.usage(*priority)
                .add(fs::symlink_metadata(&path)?.len());
        }
    }
    if group.len() == limit
        && let Some(last) = group.into_iter().next_back()
    {
        step.next = RebuildNext::After(last);
    }
    Ok(step)
}

impl RebuildStep {
    const fn usage(&mut self, priority: Priority) -> &mut Usage {
        match priority {
            Priority::Routine => &mut self.routine,
            Priority::Urgent => &mut self.urgent,
        }
    }
}

/// The first `limit` files after `after`, as paths in the mailbox. It holds no more names.
fn files_after(
    folder: &Path,
    limit: usize,
    after: Option<&str>,
    deadline: &Deadline,
) -> Result<Vec<String>, CapacityError> {
    let position = after.map(|path| path.rsplit_once('/').unwrap_or(("", path)));
    let start = position
        .and_then(|(area, _)| FILE_FOLDERS.iter().position(|folder| *folder == area))
        .unwrap_or_default();
    let mut files = Vec::new();
    for area in &FILE_FOLDERS[start..] {
        let last = position
            .filter(|(position_area, _)| position_area == area)
            .map(|(_, name)| name);
        let free = limit - files.len();
        files.extend(
            first_names(&folder.join(area), free, last, deadline)?
                .into_iter()
                .map(|name| {
                    if area.is_empty() {
                        name
                    } else {
                        format!("{area}/{name}")
                    }
                }),
        );
        if files.len() == limit {
            break;
        }
    }
    Ok(files)
}

/// The first `limit` names of files after `last` in the order of the names.
fn first_names(
    folder: &Path,
    limit: usize,
    last: Option<&str>,
    deadline: &Deadline,
) -> Result<BTreeSet<String>, CapacityError> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        entries => entries?,
    };
    let mut names = BTreeSet::new();
    for entry in entries {
        deadline.remaining()?;
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if entry.file_type()?.is_file() && last.is_none_or(|last| name.as_str() > last) {
            names.insert(name);
            if names.len() > limit {
                names.pop_last();
            }
        }
    }
    Ok(names)
}

/// The message of a file in `pending/`.
fn message_id(file: &str) -> Option<MessageId> {
    let name = file.strip_prefix(PENDING_FOLDER)?.strip_prefix('/')?;
    MessageId::try_from(name.strip_suffix(RECORD_SUFFIX)?).ok()
}
