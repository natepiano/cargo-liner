//! Reads one folder tree and counts its allocated blocks.

use std::fmt;
use std::fmt::Formatter;
use std::io::Error;
use std::path::Path;
use std::path::PathBuf;

use rustc_hash::FxHashMap;
use rustix::io::Errno;

use super::single_names::SingleNames;
use crate::drive::Drive;
use crate::file_handle::FileHandle;
use crate::folder_contents::FolderContents;
#[cfg(test)]
use crate::index;
use crate::output::FolderSizes;
use crate::output::SizeSample;
use crate::roots;
use crate::roots::Depth;

/// A read that could not measure a folder.
#[derive(Debug, thiserror::Error)]
#[error("cannot read folder {}: {source}", .path.display())]
pub(super) struct MeasureReadError {
    path:   PathBuf,
    source: Error,
}

impl MeasureReadError {
    pub(super) const fn new(path: PathBuf, source: Error) -> Self { Self { path, source } }

    pub(super) fn path(&self) -> &Path { &self.path }

    pub(super) fn move_with_folder(&mut self, from: &Path, to: &Path) {
        if let Ok(relative) = self.path.strip_prefix(from) {
            self.path = roots::join_relative(to, relative);
        }
    }

    pub(super) fn record(&self, sizes: &mut FolderSizes) {
        sizes.refuse(self.path.clone(), self.source.to_string());
    }

    pub(super) fn disappeared(&self) -> bool {
        matches!(
            Errno::from_io_error(&self.source),
            Some(Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::XDEV | Errno::STALE),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Charge {
    Measured(u64),
    Indexed(u64),
}

impl Charge {
    const fn bytes(self) -> u64 {
        match self {
            Self::Measured(bytes) | Self::Indexed(bytes) => bytes,
        }
    }

    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Indexed(first), Self::Indexed(second)) => Self::Indexed(first.max(second)),
            (Self::Measured(first), Self::Measured(second)) => Self::Measured(first.max(second)),
            (index @ Self::Indexed(_), Self::Measured(_))
            | (Self::Measured(_), index @ Self::Indexed(_)) => index,
        }
    }
}

/// The bytes of one measured subtree and the inodes that may also have names outside it.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Allocation {
    own:    u64,
    linked: FxHashMap<FileHandle, Charge>,
}

impl Allocation {
    #[cfg(test)]
    pub(crate) fn memory_bytes(&self) -> usize { index::map_bytes(&self.linked) }

    pub(crate) fn from_bytes(own: u64) -> Self {
        Self {
            own,
            linked: FxHashMap::default(),
        }
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.own
            + self
                .linked
                .values()
                .map(|charge| charge.bytes())
                .sum::<u64>()
    }

    pub(crate) fn holds(&self, handle: FileHandle) -> bool { self.linked.contains_key(&handle) }

    /// Preserve the identity of bytes that the index has already charged.
    pub(crate) fn preserve_charge(&mut self, handle: FileHandle, bytes: u64) {
        self.own = self.own.saturating_sub(bytes);
        self.linked.insert(handle, Charge::Indexed(bytes));
    }

    pub(crate) fn include(&mut self, child: &Self) {
        self.own += child.own;
        for (&handle, &charge) in &child.linked {
            self.linked
                .entry(handle)
                .and_modify(|current| *current = current.combine(charge))
                .or_insert(charge);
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
        .map_err(|source| MeasureReadError::new(roots::join_relative(drive.path(), path), source))
}

pub(super) struct MeasuredPart {
    pub(super) sample:          SizeSample,
    pub(super) single_names:    SingleNames,
    pub(super) links_elsewhere: Vec<u64>,
}

pub(super) fn measure(
    drive: &Drive,
    path: &Path,
    depth: Depth,
) -> Result<MeasuredPart, Vec<MeasureReadError>> {
    let mut allocation = Allocation::default();
    let mut single_names = Vec::new();
    let mut names_remaining = FxHashMap::default();
    let mut refusals = Vec::new();
    let mut pending = vec![path.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let contents = match read_folder(drive, &folder) {
            Ok(contents) => contents,
            Err(error) if error.disappeared() && folder != path => continue,
            Err(error) => {
                refusals.push(error);
                continue;
            },
        };
        allocation.own += contents.own_bytes;
        single_names.extend(contents.single_names);
        for link in contents.links {
            let remaining = names_remaining.entry(link.inode).or_insert(link.names);
            *remaining = remaining.saturating_sub(1);
            allocation
                .linked
                .insert(link.file_handle, Charge::Measured(link.bytes));
        }
        if depth.tracks_children(path) {
            break;
        }
        pending.extend(
            contents
                .subfolders
                .into_iter()
                .map(|child| folder.join(&*child.name)),
        );
    }
    if !refusals.is_empty() {
        return Err(refusals);
    }
    let mut links_elsewhere: Vec<_> = names_remaining
        .into_iter()
        .filter_map(|(inode, remaining)| (remaining > 0).then_some(inode))
        .collect();
    links_elsewhere.sort_unstable();
    Ok(MeasuredPart {
        sample: SizeSample::measured(allocation),
        single_names: SingleNames::encode(single_names),
        links_elsewhere,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::io::Error;
    use std::io::ErrorKind;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::MeasureReadError;

    #[test]
    fn a_moved_refusal_keeps_the_exact_folder_path() {
        let former = Path::new("/build/former");
        let moved = Path::new(OsStr::from_bytes(b"/build/moved-\xff"));
        let mut refusal = MeasureReadError::new(
            former.to_path_buf(),
            Error::from(ErrorKind::PermissionDenied),
        );
        refusal.move_with_folder(former, moved);
        assert_eq!(refusal.path().as_os_str(), moved.as_os_str());
    }
}
