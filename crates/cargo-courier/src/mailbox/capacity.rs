//! The room of a mailbox and the recount of its message files.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::fs::ReadDir;
use std::io::Error;
use std::io::Result as IoResult;
use std::num::NonZeroUsize;
use std::path::Path;

use super::constants::MAILBOX_MESSAGES;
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

/// Whether a message has room. Each priority has the room of its own setting. The fixed limit of
/// the files applies to the sum of the two, and routine mail leaves the room of urgent mail free
/// below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Admission {
    Fits,
    RoutineFull,
    UrgentReserveFull,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RebuildNext {
    /// The name of the last file of this group. The next call starts after it.
    After(String),
    Done,
}

/// The count of one group of message files. The sum of all groups is the count of the mailbox.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct RebuildStep {
    pub(super) routine:         Usage,
    pub(super) urgent:          Usage,
    pub(super) allocated_bytes: u64,
    pub(super) next:            RebuildNext,
}

impl RebuildStep {
    const fn usage(&mut self, priority: Priority) -> &mut Usage {
        match priority {
            Priority::Routine => &mut self.routine,
            Priority::Urgent => &mut self.urgent,
        }
    }
}

/// Why the files were not counted.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CapacityError {
    #[error("the files of the mailbox cannot be listed")]
    List(#[from] Error),
    #[error(transparent)]
    Durable(#[from] DurableError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
}

pub(super) fn admission(
    schedule: &Schedule,
    priority: Priority,
    bytes: u64,
    settings: &Settings,
) -> Admission {
    let (routine, urgent) = (schedule.counts.routine, schedule.counts.urgent);
    let rooms = &settings.mailbox;
    // `other` is the number of places that belong to the other priority.
    let (used, room, other, full) = match priority {
        Priority::Routine => (
            routine,
            rooms.routine,
            urgent.messages.max(rooms.urgent.messages),
            Admission::RoutineFull,
        ),
        Priority::Urgent => (
            urgent,
            rooms.urgent,
            routine.messages,
            Admission::UrgentReserveFull,
        ),
    };
    if used.messages.saturating_add(other) < MAILBOX_MESSAGES as u64
        && used.messages < room.messages
        && used.bytes.saturating_add(bytes) <= room.bytes
    {
        Admission::Fits
    } else {
        full
    }
}

/// Counts at most `limit` files of `pending/` after the file `after` from their metadata.
///
/// The first group also has the reservations. A pending file that the index does not have adds only
/// its disk blocks, because its reservation has its place. The caller holds the lock for all
/// groups, so no other writer changes the files between two of them.
pub(super) fn rebuild(
    lock: &MailboxLock,
    schedule: &Schedule,
    index: &Index,
    limit: NonZeroUsize,
    after: Option<&str>,
    deadline: &Deadline,
) -> Result<RebuildStep, CapacityError> {
    deadline.remaining()?;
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
    let folder = lock.folder().join(PENDING_FOLDER);
    let mut group = names_after(&folder, limit.get(), after, deadline)?;
    for name in &group {
        deadline.remaining()?;
        let path = folder.join(name);
        let metadata = fs::symlink_metadata(&path).map_err(DurableError::at(&path))?;
        step.allocated_bytes = step
            .allocated_bytes
            .saturating_add(durable::blocks(&metadata));
        if let Some(priority) = record_id::<MessageId>(name).and_then(|id| priorities.get(&id)) {
            step.usage(*priority).add(metadata.len());
        }
    }
    if group.len() == limit.get()
        && let Some(last) = group.pop_last()
    {
        step.next = RebuildNext::After(last);
    }
    Ok(step)
}

/// The first `limit` names of files in `folder` after `after`, in the order of the names. It holds
/// no more names.
pub(super) fn names_after(
    folder: &Path,
    limit: usize,
    after: Option<&str>,
    deadline: &Deadline,
) -> Result<BTreeSet<String>, CapacityError> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(folder)? {
        deadline.remaining()?;
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if entry.file_type()?.is_file() && after.is_none_or(|after| name.as_str() > after) {
            names.insert(name);
            if names.len() > limit {
                names.pop_last();
            }
        }
    }
    Ok(names)
}

/// The ID in the name `name` of the file of a message or of a claim. Another name gives nothing.
pub(super) fn record_id<Id>(name: &str) -> Option<Id>
where
    Id: for<'name> TryFrom<&'name str>,
{
    Id::try_from(name.strip_suffix(RECORD_SUFFIX)?).ok()
}

/// The IDs in the names of `files`, in their order.
pub(super) fn record_ids<Id>(files: ReadDir) -> IoResult<Vec<Id>>
where
    Id: Ord + for<'name> TryFrom<&'name str>,
{
    let mut ids = Vec::new();
    for file in files {
        ids.extend(file?.file_name().to_str().and_then(record_id::<Id>));
    }
    ids.sort_unstable();
    Ok(ids)
}
