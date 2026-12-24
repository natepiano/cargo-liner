//! The lock of one mailbox.

use std::fs::File;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io;
use std::io::Error;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use super::constants::LOCK_FILE;
use super::constants::LOCK_RETRY;
use super::constants::PRIVATE_FILE_MODE;

/// The one writer of a mailbox. Each function that changes a mailbox file takes it.
///
/// The lock is on a file that is never replaced. A lock on a replaced file admits a second writer.
#[derive(Debug)]
pub(crate) struct MailboxLock {
    folder: PathBuf,
    file:   File,
}

/// Why the lock was not taken.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LockError {
    #[error("another writer holds the mailbox")]
    Busy,
    #[error("the lock of the mailbox cannot be used")]
    Io(#[from] Error),
}

impl MailboxLock {
    /// Takes the lock of the mailbox in `folder`, or gives `LockError::Busy` after `wait`.
    pub(crate) fn acquire(folder: &Path, wait: Duration) -> Result<Self, LockError> {
        let file = open_lock_file(&folder.join(LOCK_FILE))?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => {
                    return Ok(Self {
                        folder: folder.to_owned(),
                        file,
                    });
                },
                Err(TryLockError::Error(error)) => return Err(error.into()),
                Err(TryLockError::WouldBlock) => {},
            }
            let left = wait.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(LockError::Busy);
            }
            thread::sleep(left.min(LOCK_RETRY));
        }
    }

    /// The folder of the mailbox.
    pub(super) fn folder(&self) -> &Path { &self.folder }
}

/// Opens a private file that is only locked, and creates it when it is absent.
pub(crate) fn open_lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(PRIVATE_FILE_MODE)
        .open(path)
}

impl Drop for MailboxLock {
    fn drop(&mut self) {
        // A child process that starts now can have a copy of the file, and the unlock covers it.
        // After a failed unlock, the close of the file releases the lock.
        let _ = self.file.unlock();
    }
}
