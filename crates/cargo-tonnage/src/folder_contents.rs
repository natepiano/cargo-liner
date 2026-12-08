//! What one folder of a drive holds.

use std::ffi::CStr;
use std::ffi::OsStr;
use std::io;
use std::os::fd::BorrowedFd;
use std::os::unix::ffi::OsStrExt;

use rustix::fs::AtFlags;
use rustix::fs::FileType;
use rustix::fs::RawDir;
use rustix::fs::Statx;
use rustix::fs::StatxFlags;
use rustix::fs::statx;
use rustix::io::Errno;

use crate::constants::BYTES_PER_BLOCK;
use crate::constants::DIRECTORY_BUFFER_BYTES;
use crate::file_handle::FileHandle;

/// One name of a file that has more than one name.
#[derive(Debug)]
pub(crate) struct LinkedName {
    pub(crate) file_handle: FileHandle,
    pub(crate) inode:       u64,
    pub(crate) bytes:       u64,
    pub(crate) link_count:  u32,
}

/// A folder in the folder that was read.
#[derive(Debug)]
pub(crate) struct Subfolder {
    pub(crate) name:        Box<OsStr>,
    pub(crate) file_handle: FileHandle,
}

/// What one folder holds.
#[derive(Debug)]
pub(crate) struct FolderContents {
    /// The blocks of the folder and of each entry that has one name.
    pub(crate) own_bytes:    u64,
    pub(crate) single_names: Vec<u64>,
    pub(crate) links:        Vec<LinkedName>,
    pub(crate) subfolders:   Vec<Subfolder>,
}

/// Selects the data to read from each entry.
#[derive(Clone, Copy)]
enum ReadPolicy {
    Directories,
    Blocks(SingleNames),
}

#[derive(Clone, Copy)]
enum SingleNames {
    CountBlocks,
    RecordInode,
}

impl ReadPolicy {
    const fn selects(self, kind: FileType) -> bool {
        matches!(self, Self::Blocks(_)) || matches!(kind, FileType::Directory | FileType::Unknown)
    }

    /// Add a single-name file directly. Only other entries need a file handle.
    fn records_handle(self, measured: &Statx, contents: &mut FolderContents) -> bool {
        let Self::Blocks(names) = self else {
            return false;
        };
        if measured.stx_nlink != 1 {
            return true;
        }
        contents.own_bytes += bytes_of(measured);
        if matches!(names, SingleNames::RecordInode) {
            contents.single_names.push(measured.stx_ino);
        }
        false
    }
}

impl FolderContents {
    /// Read each entry of the open folder `folder`.
    ///
    /// An entry that goes away during the read is not in the result. A subfolder on
    /// another device is not in the result.
    pub(crate) fn read(folder: BorrowedFd<'_>) -> io::Result<Self> {
        Self::scan(folder, ReadPolicy::Blocks(SingleNames::RecordInode))
    }

    pub(crate) fn read_sizes(folder: BorrowedFd<'_>) -> io::Result<Self> {
        Self::scan(folder, ReadPolicy::Blocks(SingleNames::CountBlocks))
    }

    pub(crate) fn read_subfolders(folder: BorrowedFd<'_>) -> io::Result<Vec<Subfolder>> {
        Self::scan(folder, ReadPolicy::Directories).map(|contents| contents.subfolders)
    }

    fn scan(folder: BorrowedFd<'_>, policy: ReadPolicy) -> io::Result<Self> {
        let own = measure(folder, c"", AtFlags::EMPTY_PATH)?;
        let mut contents = Self {
            own_bytes:    bytes_of(&own),
            single_names: Vec::new(),
            links:        Vec::new(),
            subfolders:   Vec::new(),
        };
        let mut buffer = Vec::with_capacity(DIRECTORY_BUFFER_BYTES);
        let mut entries = RawDir::new(folder, buffer.spare_capacity_mut());
        while let Some(entry) = entries.next() {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            if !policy.selects(entry.file_type()) {
                continue;
            }
            let measured = match measure(folder, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(measured) => measured,
                Err(Errno::NOENT) => continue,
                Err(error) => return Err(error.into()),
            };
            let is_folder =
                FileType::from_raw_mode(measured.stx_mode.into()) == FileType::Directory;
            if is_folder {
                if device_of(&measured) != device_of(&own) {
                    continue;
                }
            } else if !policy.records_handle(&measured, &mut contents) {
                continue;
            }
            let file_handle = match FileHandle::of(folder, name) {
                Ok(file_handle) => file_handle,
                Err(error) if Errno::from_io_error(&error) == Some(Errno::NOENT) => continue,
                Err(error) => return Err(error),
            };
            if is_folder {
                contents.subfolders.push(Subfolder {
                    name: OsStr::from_bytes(name.to_bytes()).into(),
                    file_handle,
                });
            } else {
                contents.links.push(LinkedName {
                    file_handle,
                    inode: measured.stx_ino,
                    bytes: bytes_of(&measured),
                    link_count: measured.stx_nlink,
                });
            }
        }
        contents.single_names.sort_unstable();
        Ok(contents)
    }
}

fn measure(folder: BorrowedFd<'_>, name: &CStr, flags: AtFlags) -> rustix::io::Result<Statx> {
    let wanted = StatxFlags::TYPE | StatxFlags::NLINK | StatxFlags::BLOCKS | StatxFlags::INO;
    statx(folder, name, flags, wanted)
}

const fn bytes_of(measured: &Statx) -> u64 { measured.stx_blocks * BYTES_PER_BLOCK }

const fn device_of(measured: &Statx) -> (u32, u32) {
    (measured.stx_dev_major, measured.stx_dev_minor)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::fs::File;
    use std::os::fd::AsFd;
    use std::os::unix::fs::MetadataExt;

    use super::FolderContents;

    #[test]
    fn a_folder_on_another_device_is_skipped() {
        let device = |path: &str| fs::metadata(path).expect("measure a folder").dev();
        assert_ne!(device("/dev"), device("/dev/shm"));
        let folder = File::open("/dev").expect("open the folder");

        let contents = FolderContents::read(folder.as_fd()).expect("read the folder");

        let names: Vec<_> = contents
            .subfolders
            .iter()
            .map(|folder| &*folder.name)
            .collect();
        assert!(!names.contains(&OsStr::new("shm")));
        assert!(!names.contains(&OsStr::new("pts")));
        assert!(names.contains(&OsStr::new("char")));
    }
}
