//! Reads one folder tree and counts its allocated blocks.

use std::fmt;
use std::fmt::Formatter;
use std::io::Error;
use std::path::Path;
use std::path::PathBuf;

use rustc_hash::FxHashMap;
use rustix::io::Errno;

use crate::drive::Drive;
use crate::file_handle::FileHandle;
use crate::folder_contents::FolderContents;
use crate::output::SizeSample;

/// A read that could not measure a folder.
#[derive(Debug, thiserror::Error)]
#[error("cannot read folder {}: {source}", .path.display())]
pub(super) struct MeasureReadError {
    path:   PathBuf,
    source: Error,
}

impl MeasureReadError {
    pub(super) const fn new(path: PathBuf, source: Error) -> Self { Self { path, source } }

    pub(super) fn disappeared(&self) -> bool {
        matches!(
            Errno::from_io_error(&self.source),
            Some(Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::XDEV | Errno::STALE),
        )
    }
}

/// The bytes of one measured subtree and the inodes that may also have names outside it.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Allocation {
    own:    u64,
    linked: FxHashMap<FileHandle, u64>,
}

impl Allocation {
    pub(crate) fn from_bytes(own: u64) -> Self {
        Self {
            own,
            linked: FxHashMap::default(),
        }
    }

    pub(crate) fn bytes(&self) -> u64 { self.own + self.linked.values().sum::<u64>() }

    pub(crate) fn holds(&self, handle: FileHandle) -> bool { self.linked.contains_key(&handle) }

    /// Preserve the identity of bytes that the index has already charged.
    pub(crate) fn preserve_charge(&mut self, handle: FileHandle, bytes: u64) {
        self.own = self.own.saturating_sub(bytes);
        self.linked.insert(handle, bytes);
    }

    pub(crate) fn include(&mut self, child: &Self) {
        self.own += child.own;
        for (&handle, &bytes) in &child.linked {
            self.linked
                .entry(handle)
                .and_modify(|current| *current = (*current).max(bytes))
                .or_insert(bytes);
        }
    }
}

impl fmt::Debug for Allocation {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Allocation")
            .field("bytes", &self.bytes())
            .field("linked_inodes", &self.linked.len())
            .finish_non_exhaustive()
    }
}

fn read_folder(drive: &Drive, path: &Path) -> Result<FolderContents, MeasureReadError> {
    drive
        .read_size(path)
        .map_err(|source| MeasureReadError::new(drive.path().join(path), source))
}

pub(super) fn measure(drive: &Drive, path: &Path) -> Result<SizeSample, MeasureReadError> {
    let mut allocation = Allocation::default();
    let mut pending = vec![path.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let contents = match read_folder(drive, &folder) {
            Ok(contents) => contents,
            Err(error) if error.disappeared() && folder != path => continue,
            Err(error) => return Err(error),
        };
        allocation.own += contents.own_bytes;
        allocation.linked.extend(
            contents
                .links
                .into_iter()
                .map(|link| (link.file_handle, link.bytes)),
        );
        pending.extend(
            contents
                .subfolders
                .into_iter()
                .map(|child| folder.join(&*child.name)),
        );
    }
    Ok(SizeSample::measured(allocation))
}
