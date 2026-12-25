//! Writes that stay complete when the writer or the machine stops.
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
use super::constants::PRIVATE_FILE_MODE;
use super::constants::TEMPORARY_FOLDER;
use super::constants::TEMPORARY_SUFFIX;
#[cfg(test)]
use super::fixture;
use super::lock::MailboxLock;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::message::Timestamp;

/// Why a change of the disk is not proved.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DurableError {
    #[error("`{0}` exists and is never replaced")]
    Exists(PathBuf),
    #[error("`{path}` cannot be stored")]
    Io { path: PathBuf, source: Error },
}

impl DurableError {
    pub(super) fn at(path: &Path) -> impl FnOnce(Error) -> Self {
        move |source| Self::Io {
            path: path.to_owned(),
            source,
        }
    }
}

/// Puts `bytes` in the place of the file `target` of the locked folder. A reader sees the old file
/// or the new one.
pub(crate) fn replace(lock: &MailboxLock, target: &str, bytes: &[u8]) -> Result<(), DurableError> {
    let target = lock.folder().join(target);
    let temporary = temporary_path(lock.folder(), target.file_name().unwrap_or_default());
    write_flushed(&temporary, bytes)
        .and_then(|()| rename(&temporary, &target))
        .inspect_err(|_| {
            // The first error is the cause. The next write of this file replaces what stays.
            let _ = fs::remove_file(&temporary);
        })
}

/// Moves the flushed file `temporary` to `target` of the locked folder, which must not exist.
pub(super) fn publish(
    lock: &MailboxLock,
    temporary: &Path,
    target: &str,
) -> Result<(), DurableError> {
    let target = lock.folder().join(target);
    if target.try_exists().map_err(DurableError::at(&target))? {
        return Err(DurableError::Exists(target));
    }
    rename(temporary, &target)
}

/// Removes files of one folder in the locked folder with one flush, and gives the size of their
/// disk blocks. A file that is already gone is no error. A folder in the place of a file stays, and
/// frees nothing.
pub(super) fn remove(lock: &MailboxLock, targets: &[String]) -> Result<u64, DurableError> {
    let targets: Vec<_> = targets
        .iter()
        .map(|target| lock.folder().join(target))
        .collect();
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

pub(super) fn blocks(metadata: &Metadata) -> u64 { metadata.blocks().saturating_mul(BLOCK_BYTES) }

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

/// Creates `folder` with the folder of its temporary files, so that `replace` can write in it.
pub(crate) fn create_record_folder(folder: &Path) -> Result<(), DurableError> {
    create_folder(&folder.join(TEMPORARY_FOLDER))
}

/// Creates `folder` and each missing parent for this user only.
pub(super) fn create_folder(folder: &Path) -> Result<(), DurableError> {
    if folder.is_dir() {
        return Ok(());
    }
    // The flush of each parent keeps the whole path after a stop of the machine.
    if let Some(parent) = folder.parent() {
        create_folder(parent)?;
    }
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_FOLDER_MODE)
        .create(folder)
        .map_err(DurableError::at(folder))?;
    flush_parent(folder)
}

/// The path of the file `name` of this process before its publication.
pub(super) fn temporary_path(folder: &Path, name: &OsStr) -> PathBuf {
    let mut name = name.to_owned();
    name.push(format!(".{}{TEMPORARY_SUFFIX}", process::id()));
    folder.join(TEMPORARY_FOLDER).join(name)
}

/// Writes a private file and flushes it. It replaces what an earlier process left at `path`.
pub(super) fn write_flushed(path: &Path, bytes: &[u8]) -> Result<(), DurableError> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(PRIVATE_FILE_MODE)
        .open(path)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            flush(&file)
        })
        .map_err(DurableError::at(path))
}

fn rename(from: &Path, to: &Path) -> Result<(), DurableError> {
    fs::rename(from, to).map_err(DurableError::at(to))?;
    flush_parent(to)
}

#[cfg(not(test))]
fn flush(file: &File) -> io::Result<()> { file.sync_all() }

#[cfg(test)]
fn flush(file: &File) -> io::Result<()> { fixture::flush(file) }

/// Flushes the folder that holds the name of `path`.
pub(super) fn flush_parent(path: &Path) -> Result<(), DurableError> {
    let parent = path.parent().unwrap_or(path);
    File::open(parent)
        .and_then(|folder| flush(&folder))
        .map_err(DurableError::at(parent))
}
