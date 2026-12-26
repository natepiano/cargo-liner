//! The mark of an open condition: an empty file whose name says how far the alert is.

use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;

use super::constants::OPEN_SUFFIX;
use super::constants::SENT_SUFFIX;
use crate::identity::MailboxId;
use crate::mailbox::durable;
use crate::mailbox::durable::DurableError;

/// The mark of one condition.
pub(super) struct Mark<'a> {
    pub(super) state_root: &'a Path,
    pub(super) folder:     PathBuf,
    pub(super) name:       String,
}

impl Mark<'_> {
    fn path(&self, state: MarkState) -> PathBuf {
        self.folder.join(format!("{}{}", self.name, state.suffix()))
    }

    /// Opens the mark. At the same time, one process wins at most. An open mark that is not
    /// younger than `time_limit` is from a process that stopped, so one process takes it.
    pub(super) fn claim(&self, time_limit: Duration) -> Result<Claim, MarkError> {
        // The mark itself has no flush, so a flush of its folder would keep nothing more. After the
        // loss of a mark, a second alert is possible.
        durable::create_unflushed_folder_below(self.state_root, &self.folder)?;
        let (open, sent) = (self.path(MarkState::Open), self.path(MarkState::Sent));
        if MarkFile::at(&sent)? == MarkFile::Present {
            return Ok(Claim::Covered);
        }
        match File::create_new(&open) {
            Ok(_) => {},
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                return match MarkFile::at(&open)? {
                    MarkFile::Present => {
                        take_abandoned(&open, time_limit).map_err(mark_error(&open))
                    },
                    // The other process ended its work.
                    MarkFile::Absent => Ok(Claim::Covered),
                };
            },
            Err(error) => return Err(mark_error(&open)(error)),
        }
        // Another process can end its alert between the first look and the new mark.
        if MarkFile::at(&sent)? == MarkFile::Present {
            remove_file(&open)?;
            return Ok(Claim::Covered);
        }
        Ok(Claim::Won)
    }

    /// Records that the owner has the alert. The mark is absent when the condition ended during
    /// the store.
    pub(super) fn set_sent(&self) -> Result<(), MarkError> {
        let open = self.path(MarkState::Open);
        absent_is_done(fs::rename(&open, self.path(MarkState::Sent))).map_err(mark_error(&open))
    }

    /// Ends the condition, which can have no mark.
    pub(super) fn remove(&self) -> Result<(), MarkError> {
        durable::require_folders(self.state_root, &self.folder)?;
        // The open mark is first, because it can become the sent one.
        MarkState::ALL
            .into_iter()
            .try_for_each(|state| remove_file(&self.path(state)))
    }
}

/// Why a mark cannot be used.
#[derive(Debug, thiserror::Error)]
pub(crate) enum MarkError {
    #[error("the mark `{path}` of an alert cannot be used")]
    Unusable { path: PathBuf, source: Error },
    #[error(transparent)]
    Folder(#[from] DurableError),
}

/// Which process stores the alert of a condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Claim {
    Won,
    /// The alert is stored, or another process stores it now.
    Covered,
}

/// How far the alert of an open condition is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkState {
    /// A process stores the alert now, or it stopped before the end of that.
    Open,
    /// The mailbox of the owner has the alert.
    Sent,
}

impl MarkState {
    const ALL: [Self; 2] = [Self::Open, Self::Sent];

    const fn suffix(self) -> &'static str {
        match self {
            Self::Open => OPEN_SUFFIX,
            Self::Sent => SENT_SUFFIX,
        }
    }
}

/// Whether the file of a mark is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkFile {
    Present,
    Absent,
}

impl MarkFile {
    /// Looks for the mark at `path`. A link or a folder in its place is an error, because nobody
    /// could see from it that the alert is absent.
    fn at(path: &Path) -> Result<Self, MarkError> {
        match fs::symlink_metadata(path) {
            Ok(entry) if entry.is_file() => Ok(Self::Present),
            Ok(_) => Err(mark_error(path)(Error::other("the mark is not a file"))),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::Absent),
            Err(error) => Err(mark_error(path)(error)),
        }
    }
}

/// Takes the open mark at `path` when its process stopped. The lock gives one winner, and the new
/// time of the mark keeps each later process away.
fn take_abandoned(path: &Path, time_limit: Duration) -> io::Result<Claim> {
    let mark = match OpenOptions::new().write(true).open(path) {
        Ok(mark) => mark,
        // The other process ended its work.
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Claim::Covered),
        Err(error) => return Err(error),
    };
    match mark.try_lock() {
        Ok(()) => {},
        Err(TryLockError::WouldBlock) => return Ok(Claim::Covered),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    // A mark from a later time than now has a wrong time, so nothing shows that its process runs.
    let is_current = mark
        .metadata()?
        .modified()?
        .elapsed()
        .is_ok_and(|age| age < time_limit);
    if is_current {
        return Ok(Claim::Covered);
    }
    mark.set_modified(SystemTime::now())?;
    Ok(Claim::Won)
}

fn remove_file(path: &Path) -> Result<(), MarkError> {
    absent_is_done(fs::remove_file(path)).map_err(mark_error(path))
}

fn absent_is_done(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) fn mark_error(path: &Path) -> impl FnOnce(Error) -> MarkError {
    move |source| MarkError::Unusable {
        path: path.to_owned(),
        source,
    }
}

/// The mailbox of the mark with this file name. Another file has none.
pub(super) fn marked_mailbox(name: &str) -> Option<MailboxId> {
    MarkState::ALL
        .into_iter()
        .find_map(|state| name.strip_suffix(state.suffix()))
        .and_then(|mailbox| MailboxId::try_from(mailbox).ok())
}
