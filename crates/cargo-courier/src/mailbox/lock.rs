//! The lock of one mailbox, and the files that are only locked.

use std::fs::File;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io::Error;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use super::constants::LOCK_FILE;
use super::constants::LOCK_RETRY;
use super::constants::NO_FOLLOW;
use super::constants::PRIVATE_FILE_MODE;
use crate::budget::Clock;

/// A locked file of a folder. The lock ends with this value or with its process.
#[derive(Debug)]
#[must_use = "the lock ends when this value ends"]
pub(crate) struct LockedFile {
    folder: PathBuf,
    file:   File,
}

/// The one writer of a mailbox. Each function that changes a mailbox file takes it.
///
/// The lock is on a file that is never replaced. A lock on a replaced file admits a second writer.
#[derive(Debug)]
pub(crate) struct MailboxLock(LockedFile);

/// Why the lock was not taken.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LockError {
    #[error("another process holds the lock")]
    Busy,
    #[error("the lock cannot be used")]
    Io(#[from] Error),
}

impl LockedFile {
    /// Locks the file `name` of `folder`, or gives `LockError::Busy` after `wait`. It creates an
    /// absent file, and a link in the place of the file is an error. With no wait it tries one
    /// time.
    pub(crate) fn acquire(folder: &Path, name: &str, wait: Duration) -> Result<Self, LockError> {
        Self::with_clock(folder, name, wait, Clock::current())
    }

    fn with_clock(
        folder: &Path,
        name: &str,
        wait: Duration,
        clock: Clock,
    ) -> Result<Self, LockError> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(PRIVATE_FILE_MODE)
            .custom_flags(NO_FOLLOW)
            .open(folder.join(name))?;
        let start = clock.now();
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
            #[cfg(test)]
            clock.signal_wait();
            let left = wait.saturating_sub(clock.now().duration_since(start));
            if left.is_zero() {
                return Err(LockError::Busy);
            }
            thread::sleep(left.min(LOCK_RETRY));
        }
    }
}

impl MailboxLock {
    /// Takes the lock of the mailbox in `folder`, or gives `LockError::Busy` after `wait`.
    #[cfg(test)]
    pub(crate) fn acquire(folder: &Path, wait: Duration) -> Result<Self, LockError> {
        LockedFile::acquire(folder, LOCK_FILE, wait).map(Self)
    }

    pub(crate) fn with_clock(
        folder: &Path,
        wait: Duration,
        clock: Clock,
    ) -> Result<Self, LockError> {
        LockedFile::with_clock(folder, LOCK_FILE, wait, clock).map(Self)
    }

    /// The folder of the mailbox.
    pub(super) fn folder(&self) -> &Path { &self.0.folder }
}

impl Drop for LockedFile {
    fn drop(&mut self) {
        // A child process that starts now can have a copy of the file, and the unlock covers it.
        // After a failed unlock, the close of the file releases the lock.
        let _ = self.file.unlock();
    }
}
