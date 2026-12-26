//! A folder of sockets that one process holds.

use std::fs;
use std::fs::File;
use std::fs::TryLockError;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use rustix::fs as system_fs;
use rustix::fs::Mode;
use rustix::fs::OFlags;

use super::constants::HOLD_RETRY;
use super::constants::REMOVAL_LIMIT;
use crate::stream;
use crate::support::file_place;

/// The lock on a folder permits one process. The drop removes the files and the folder before it
/// releases the lock.
pub(super) struct HeldFolder {
    path:  PathBuf,
    /// The names of the files that the process can make in the folder.
    files: &'static [&'static str],
    lock:  File,
}

impl HeldFolder {
    /// Creates and locks the folder `path` below `base`, and removes the `files` of a process that
    /// ended. A link below `base` is an error.
    ///
    /// Another process can hold the folder for a short time: `remove_left`, `is_held` and the drop
    /// of an earlier holder do so. This takes the folder again until `REMOVAL_LIMIT` passes.
    pub(super) fn take(
        base: &Path,
        path: &Path,
        files: &'static [&'static str],
    ) -> Result<Self, HoldError> {
        retry(REMOVAL_LIMIT, || {
            Self::try_take(base, path.to_owned(), files)
        })
    }

    fn try_take(
        base: &Path,
        path: PathBuf,
        files: &'static [&'static str],
    ) -> Result<Self, HoldError> {
        stream::create_folder(base, &path)?;
        let lock = open(&path)?;
        Self::hold(path, files, lock)
    }

    /// Whether a process holds the folder `path` now.
    pub(super) fn is_held(path: &Path) -> Result<bool, Error> {
        let folder = match open(path) {
            Ok(folder) => folder,
            // The folder does not exist.
            Err(HoldError::Held) => return Ok(false),
            Err(HoldError::Io(error)) => return Err(error),
        };
        match folder.try_lock_shared() {
            Ok(()) => {
                folder.unlock()?;
                Ok(false)
            },
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Removes the folder `path` and its `files` when no process holds it.
    pub(super) fn remove_left(
        path: PathBuf,
        files: &'static [&'static str],
    ) -> Result<(), HoldError> {
        let lock = open(&path)?;
        Self::hold(path, files, lock).map(drop)
    }

    /// Locks the open folder `lock` when it is still at `path`.
    fn hold(path: PathBuf, files: &'static [&'static str], lock: File) -> Result<Self, HoldError> {
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => HoldError::Held,
            TryLockError::Error(error) => error.into(),
        })?;
        if !file_place::is_at(&lock, &path)? {
            return Err(HoldError::Held);
        }
        let folder = Self { path, files, lock };
        folder.remove_files();
        Ok(folder)
    }

    pub(super) fn path(&self) -> &Path { &self.path }

    fn remove_files(&self) {
        for name in self.files {
            // An absent file is the usual case, and the next use of the path shows another error.
            let _ = fs::remove_file(self.path.join(name));
        }
    }
}

impl Drop for HeldFolder {
    fn drop(&mut self) {
        // Another folder can be at the path now, also behind a link in the place of a parent.
        if file_place::is_at(&self.lock, &self.path).unwrap_or(false) {
            self.remove_files();
            // The folder stays when it holds a file of another program.
            let _ = fs::remove_dir(&self.path);
        }
        let _ = self.lock.unlock();
    }
}

/// Why a process does not get a folder.
#[derive(Debug, thiserror::Error)]
pub(super) enum HoldError {
    #[error("another process holds the folder")]
    Held,
    #[error(transparent)]
    Io(#[from] Error),
}

/// Calls `take` again while another process holds the folder, until `limit` passes.
fn retry(
    limit: Duration,
    mut take: impl FnMut() -> Result<HeldFolder, HoldError>,
) -> Result<HeldFolder, HoldError> {
    let start = Instant::now();
    loop {
        match take() {
            Err(HoldError::Held) if start.elapsed() < limit => thread::sleep(HOLD_RETRY),
            result => return result,
        }
    }
}

/// Opens the folder `path` itself, and not the target of a link.
fn open(path: &Path) -> Result<File, HoldError> {
    let flags = OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY;
    match system_fs::open(path, flags, Mode::empty()).map_err(Error::from) {
        Ok(folder) => Ok(folder.into()),
        // The holder can remove the folder before this.
        Err(error) if error.kind() == ErrorKind::NotFound => Err(HoldError::Held),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::os::unix::fs as unix_fs;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::HeldFolder;
    use super::HoldError;

    const FILE: &str = "a.sock";
    const FOLDER: &str = "held";
    /// The longest wait for the folder. A test that passes does not wait so long.
    const WAIT_LIMIT: Duration = Duration::from_secs(30);

    #[test]
    fn one_process_holds_the_folder_until_the_drop() {
        let parent = TempDir::new().unwrap();
        let path = parent.path().join(FOLDER);
        let take = || HeldFolder::try_take(parent.path(), path.clone(), &[FILE]);
        assert!(!HeldFolder::is_held(&path).unwrap());
        let first = take().unwrap();
        fs::write(path.join(FILE), "").unwrap();
        assert!(matches!(take(), Err(HoldError::Held)));
        assert!(HeldFolder::is_held(&path).unwrap());
        assert!(path.join(FILE).exists());
        drop(first);
        assert!(!path.exists());
        // A holder that a signal ended leaves its folder with no lock.
        fs::create_dir(&path).unwrap();
        assert!(!HeldFolder::is_held(&path).unwrap());
        assert!(take().is_ok());
    }

    #[test]
    fn a_folder_removed_before_the_lock_is_not_held() {
        let parent = TempDir::new().unwrap();
        let path = parent.path().join(FOLDER);
        fs::create_dir(&path).unwrap();
        let open = super::open(&path).unwrap();
        HeldFolder::remove_left(path.clone(), &[FILE]).unwrap();
        assert!(!path.exists());
        assert!(matches!(
            HeldFolder::hold(path.clone(), &[FILE], open),
            Err(HoldError::Held)
        ));
        assert!(matches!(super::open(&path), Err(HoldError::Held)));
    }

    #[test]
    fn a_link_in_the_place_of_a_parent_changes_nothing_behind_it() {
        let base = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let parent = base.path().join("parent");
        let path = parent.join(FOLDER);
        let file = outside.path().join(FOLDER).join(FILE);
        fs::create_dir(outside.path().join(FOLDER)).unwrap();
        fs::write(&file, "").unwrap();
        let take = || HeldFolder::try_take(base.path(), path.clone(), &[FILE]);
        let held = take().unwrap();
        fs::rename(&parent, base.path().join("moved")).unwrap();
        unix_fs::symlink(outside.path(), &parent).unwrap();
        assert!(matches!(take(), Err(HoldError::Io(_))));
        drop(held);
        assert!(file.exists());
    }

    #[test]
    fn a_process_waits_for_the_removal_of_its_folder() {
        let parent = TempDir::new().unwrap();
        let path = parent.path().join(FOLDER);
        let mut earlier = Some(HeldFolder::take(parent.path(), &path, &[FILE]).unwrap());
        for (limit, tries) in [(Duration::ZERO, 1), (WAIT_LIMIT, 2)] {
            let mut count = 0;
            let result = super::retry(limit, || {
                count += 1;
                let result = HeldFolder::try_take(parent.path(), path.clone(), &[FILE]);
                // The earlier holder removes its folder after the first try of the long wait.
                if limit == WAIT_LIMIT {
                    drop(earlier.take());
                }
                result
            });
            assert_eq!(count, tries);
            assert_eq!(result.is_ok(), limit == WAIT_LIMIT);
        }
        assert!(!path.exists());
    }
}
