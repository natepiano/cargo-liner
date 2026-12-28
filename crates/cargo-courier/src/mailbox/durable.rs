//! The installed program keeps writes complete when the writer or the machine stops.
//!
//! `File::sync_all` calls `fsync` on Linux and `F_FULLFSYNC` on macOS.

use std::ffi::OsStr;
use std::fs;
use std::fs::DirBuilder;
use std::fs::File;
use std::fs::Metadata;
use std::fs::OpenOptions;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::time::Duration;

use super::constants::BLOCK_BYTES;
use super::constants::NO_FOLLOW;
use super::constants::PRIVATE_FILE_MODE;
use super::constants::TEMPORARY_FOLDER;
use super::constants::TEMPORARY_SUFFIX;
#[cfg(test)]
use super::fixture;
use super::lock::MailboxLock;
#[cfg(all(debug_assertions, not(test)))]
use crate::budget::TestClock;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::message::Timestamp;

/// Why a change of the disk is not proved.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DurableError {
    #[error("`{0}` exists and is never replaced")]
    Exists(PathBuf),
    #[error("`{0}` is a link or a file in the place of a folder")]
    NoFolder(PathBuf),
    #[error("`{path}` cannot be stored")]
    Io { path: PathBuf, source: Error },
}

#[derive(Clone, Copy)]
pub(super) enum Flush {
    Required,
    Skip,
}

impl DurableError {
    pub(super) fn at(path: &Path) -> impl FnOnce(Error) -> Self {
        move |source| Self::Io {
            path: path.to_owned(),
            source,
        }
    }
}

/// Checks that `folder` and each folder between it and `base` is a real folder. A link there leads
/// a change out of `base`. An absent folder is no error, and `base` itself can be a link.
pub(crate) fn require_folders(base: &Path, folder: &Path) -> Result<(), DurableError> {
    if folder == base {
        return Ok(());
    }
    // The path of a lower folder follows a link in the place of a higher one.
    if let Some(parent) = folder.parent() {
        require_folders(base, parent)?;
    }
    match fs::symlink_metadata(folder) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(DurableError::NoFolder(folder.to_owned())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(DurableError::at(folder)(error)),
    }
}

/// The same as `require_folders` for the folder that holds the name of `path`.
fn require_parent(base: &Path, path: &Path) -> Result<(), DurableError> {
    require_folders(base, path.parent().unwrap_or(base))
}

/// Puts `bytes` in the place of the file `target` of the locked folder. A reader sees the old file
/// or the new one.
pub(crate) fn replace(lock: &MailboxLock, target: &str, bytes: &[u8]) -> Result<(), DurableError> {
    replace_with(lock, target, bytes, Flush::Required)
}

pub(super) fn replace_with(
    lock: &MailboxLock,
    target: &str,
    bytes: &[u8],
    mode: Flush,
) -> Result<(), DurableError> {
    let folder = lock.folder();
    let target = folder.join(target);
    require_parent(folder, &target)?;
    let temporary = temporary_path(folder, target.file_name().unwrap_or_default());
    write_temporary(folder, &temporary, bytes, mode)
        .and_then(|()| rename(&temporary, &target, mode))
        .inspect_err(|_| remove_temporary(folder, &temporary))
}

/// Moves the flushed file `temporary` of the locked folder to `target`, which must not exist.
pub(super) fn publish(
    lock: &MailboxLock,
    temporary: &Path,
    target: &str,
) -> Result<(), DurableError> {
    let target = lock.folder().join(target);
    require_parent(lock.folder(), temporary)?;
    require_parent(lock.folder(), &target)?;
    if target.try_exists().map_err(DurableError::at(&target))? {
        return Err(DurableError::Exists(target));
    }
    rename(temporary, &target, Flush::Required)
}

/// Gives each file `(from, to)` of the locked folder the second name `to`, with one flush. The
/// names `to` are in one folder, which must exist. A name that already belongs to the same file is
/// correct.
pub(super) fn link(lock: &MailboxLock, names: &[(PathBuf, PathBuf)]) -> Result<(), DurableError> {
    let folder = lock.folder();
    for (from, to) in names {
        require_parent(folder, from)?;
        require_parent(folder, to)?;
        match fs::hard_link(from, to) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                if !is_same_file(from, to)? {
                    return Err(DurableError::Exists(to.clone()));
                }
            },
            linked => linked.map_err(DurableError::at(to))?,
        }
    }
    // An earlier process can have stopped before its flush, so the names that exist need it also.
    names.first().map_or(Ok(()), |(_, to)| flush_parent(to))
}

pub(super) fn is_same_file(first: &Path, second: &Path) -> Result<bool, DurableError> {
    let place = |path: &Path| {
        fs::symlink_metadata(path)
            .map(|metadata| (metadata.dev(), metadata.ino()))
            .map_err(DurableError::at(path))
    };
    Ok(place(first)? == place(second)?)
}

/// Removes files of one folder in the locked folder with one flush, and gives the size of their
/// disk blocks. A file that is already gone is no error. A folder in the place of a file stays, and
/// frees nothing.
pub(super) fn remove(lock: &MailboxLock, targets: &[String]) -> Result<u64, DurableError> {
    let targets: Vec<_> = targets
        .iter()
        .map(|target| lock.folder().join(target))
        .collect();
    for target in &targets {
        require_parent(lock.folder(), target)?;
    }
    let mut freed = 0_u64;
    for target in &targets {
        match fs::symlink_metadata(target) {
            Err(error) if error.kind() == ErrorKind::NotFound => {},
            Ok(metadata) if metadata.is_dir() => {},
            metadata => {
                freed = freed.saturating_add(blocks(&metadata.map_err(DurableError::at(target))?));
                fs::remove_file(target).map_err(DurableError::at(target))?;
            },
        }
    }
    targets
        .first()
        .map_or(Ok(()), |target| flush_parent(target))?;
    Ok(freed)
}

/// The size of the disk blocks of a file, which is not its length.
pub(super) fn allocated_bytes(path: &Path) -> Result<u64, DurableError> {
    fs::symlink_metadata(path)
        .map(|metadata| blocks(&metadata))
        .map_err(DurableError::at(path))
}

pub(crate) fn blocks(metadata: &Metadata) -> u64 { metadata.blocks().saturating_mul(BLOCK_BYTES) }

/// The time when the age of the file `path` is `keep`. An absent file has none.
pub(super) fn expiry(path: &Path, keep: Duration) -> Result<Option<Timestamp>, DurableError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        metadata => metadata
            .and_then(|metadata| metadata.modified())
            .and_then(|modified| jiff::Timestamp::try_from(modified).map_err(Error::other))
            .map(|modified| Some(Timestamp::from(modified).plus(keep)))
            .map_err(DurableError::at(path)),
    }
}

/// Creates `folder` below `base` with the folder of its temporary files, so that `replace` can
/// write in it. `folder` can be `base` itself. A link below `base` is an error.
pub(crate) fn create_record_folder_below(base: &Path, folder: &Path) -> Result<(), DurableError> {
    create_folder_below(base, &folder.join(TEMPORARY_FOLDER))
}

/// Creates `folder` below `base` as `create_folder` does. A link between the two is an error.
pub(super) fn create_folder_below(base: &Path, folder: &Path) -> Result<(), DurableError> {
    require_folders(base, folder)?;
    create_folder(folder)
}

/// Creates `folder` below `base` with no flush of the new names below `base`, so a stop of the
/// machine can remove them. The caller flushes their parents before it depends on them, or a loss
/// is no error for it. Each folder that this creates in the path of `base` is flushed. A link
/// between the two is an error.
pub(crate) fn create_unflushed_folder_below(
    base: &Path,
    folder: &Path,
) -> Result<(), DurableError> {
    create_folder(base)?;
    require_folders(base, folder)?;
    create_private_folders(folder)
}

/// Creates `folder` and each missing parent for this user only.
fn create_folder(folder: &Path) -> Result<(), DurableError> {
    if folder.is_dir() {
        return Ok(());
    }
    // The flush of each parent keeps the whole path after a stop of the machine.
    if let Some(parent) = folder.parent() {
        create_folder(parent)?;
    }
    create_private_folders(folder)?;
    flush_parent(folder)
}

/// Creates `folder` and each missing parent for this user only, with no flush.
fn create_private_folders(folder: &Path) -> Result<(), DurableError> {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_FOLDER_MODE)
        .create(folder)
        .map_err(DurableError::at(folder))
}

/// The path of the file `name` of this process before its publication.
pub(super) fn temporary_path(folder: &Path, name: &OsStr) -> PathBuf {
    let mut name = name.to_owned();
    name.push(format!(".{}{TEMPORARY_SUFFIX}", process::id()));
    folder.join(TEMPORARY_FOLDER).join(name)
}

/// Writes the private temporary file `path` of `folder` and flushes it. It replaces a file that an
/// earlier process left there, and a link there is an error.
pub(super) fn write_flushed(folder: &Path, path: &Path, bytes: &[u8]) -> Result<(), DurableError> {
    write_temporary(folder, path, bytes, Flush::Required)
}

fn write_temporary(
    folder: &Path,
    path: &Path,
    bytes: &[u8],
    mode: Flush,
) -> Result<(), DurableError> {
    require_parent(folder, path)?;
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(PRIVATE_FILE_MODE)
        .custom_flags(NO_FOLLOW)
        .open(path)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            match mode {
                Flush::Required => flush(&file),
                Flush::Skip => Ok(()),
            }
        })
        .map_err(DurableError::at(path))
}

/// Removes the temporary file `path` of `folder`, or the link in its place. The next write replaces
/// a file that stays, and the cleanup removes it later.
pub(super) fn remove_temporary(folder: &Path, path: &Path) {
    if require_parent(folder, path).is_ok() {
        // The caller has the first error, which is the cause.
        let _ = fs::remove_file(path);
    }
}

fn rename(from: &Path, to: &Path, mode: Flush) -> Result<(), DurableError> {
    fs::rename(from, to).map_err(DurableError::at(to))?;
    match mode {
        Flush::Required => flush_parent(to),
        Flush::Skip => Ok(()),
    }
}

#[cfg(not(test))]
fn flush(file: &File) -> io::Result<()> {
    // A busy disk can make tests miss deadlines. The installed program always flushes.
    #[cfg(debug_assertions)]
    if matches!(TestClock::selected(), TestClock::StillWithoutFlush) {
        return Ok(());
    }
    file.sync_all()
}

#[cfg(test)]
fn flush(file: &File) -> io::Result<()> { fixture::flush(file) }

/// Flushes the folder that holds the name of `path`.
pub(super) fn flush_parent(path: &Path) -> Result<(), DurableError> {
    let parent = path.parent().unwrap_or(path);
    File::open(parent)
        .and_then(|folder| flush(&folder))
        .map_err(DurableError::at(parent))
}
