//! The identity of a file on its drive.

use std::ffi::CStr;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::mem;
use std::os::fd::AsRawFd;
use std::os::fd::BorrowedFd;
use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;

use libc::O_CLOEXEC;
use libc::O_DIRECTORY;
use libc::O_NOFOLLOW;
use libc::O_PATH;
use libc::c_int;
use libc::c_uint;
use rustix::io::Errno;

use crate::constants::HANDLE_BYTES;

/// The drive gives handles that a [`FileHandle`] cannot hold.
#[derive(Debug, thiserror::Error)]
#[error("a file handle of this drive has {bytes} bytes, and the limit is {HANDLE_BYTES}")]
struct HandleTooLong {
    bytes: c_uint,
}

/// The inode number and generation on one filesystem.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct InodeIdentity {
    pub(crate) number:     u64,
    pub(crate) generation: u32,
}

#[derive(Clone, Copy)]
pub(crate) enum IndexHandleFormat {
    Ext4,
    Tmpfs,
}

/// The identity of a file on its drive, from `name_to_handle_at`.
///
/// A handle holds the generation of the inode. A new file that gets the inode
/// of a deleted file has a different [`FileHandle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FileHandle {
    kind:   c_int,
    length: c_uint,
    bytes:  [u8; HANDLE_BYTES as usize],
}

impl FileHandle {
    /// The handle of the entry `name` in `folder`. A symbolic link gives its own
    /// handle.
    pub(crate) fn of(folder: BorrowedFd<'_>, name: &CStr) -> io::Result<Self> {
        read_handle(folder, name, 0)
    }

    /// Read a fanotify handle with the same padding as a handle from a name.
    pub(crate) fn from_event(kind: c_int, handle: &[u8]) -> io::Result<Self> {
        let mut bytes = [0; HANDLE_BYTES as usize];
        if handle.is_empty() {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "an empty file handle",
            ));
        }
        let destination = bytes
            .get_mut(..handle.len())
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "a file handle is too long"))?;
        destination.copy_from_slice(handle);
        let length = c_uint::try_from(handle.len()).map_err(io::Error::other)?;
        Ok(Self {
            kind,
            length,
            bytes,
        })
    }

    /// The handle of the open file `fd`.
    pub(crate) fn of_open(fd: BorrowedFd<'_>) -> io::Result<Self> {
        read_handle(fd, c"", libc::AT_EMPTY_PATH)
    }

    pub(crate) fn inode(self) -> io::Result<InodeIdentity> {
        let (words, _) = self.bytes.as_chunks::<4>();
        match (self.kind, self.length, words) {
            // ext4: inode and generation. tmpfs: generation and 64-bit inode.
            (1, 8, [inode, generation, _]) => Ok(InodeIdentity {
                number:     u64::from(u32::from_ne_bytes(*inode)),
                generation: u32::from_ne_bytes(*generation),
            }),
            (1, 12, [generation, inode_low, inode_high]) => Ok(InodeIdentity {
                number:     u64::from(u32::from_ne_bytes(*inode_low))
                    | (u64::from(u32::from_ne_bytes(*inode_high)) << 32),
                generation: u32::from_ne_bytes(*generation),
            }),
            _ => Err(unsupported_index_handle()),
        }
    }

    pub(crate) fn index_parts(
        self,
    ) -> io::Result<([u8; HANDLE_BYTES as usize], IndexHandleFormat)> {
        let format = match (self.kind, self.length) {
            (1, 8) => IndexHandleFormat::Ext4,
            (1, 12) => IndexHandleFormat::Tmpfs,
            _ => return Err(unsupported_index_handle()),
        };
        Ok((self.bytes, format))
    }

    pub(crate) const fn from_index_parts(
        bytes: [u8; HANDLE_BYTES as usize],
        format: IndexHandleFormat,
    ) -> Self {
        Self {
            kind: 1,
            length: match format {
                IndexHandleFormat::Ext4 => 8,
                IndexHandleFormat::Tmpfs => 12,
            },
            bytes,
        }
    }

    pub(crate) fn from_index_inode(inode: InodeIdentity, format: IndexHandleFormat) -> Self {
        let number = inode.number.to_le_bytes();
        let low = u32::from_le_bytes([number[0], number[1], number[2], number[3]]).to_ne_bytes();
        let high = u32::from_le_bytes([number[4], number[5], number[6], number[7]]).to_ne_bytes();
        let generation = inode.generation.to_ne_bytes();
        let [first, second, third] = match format {
            IndexHandleFormat::Ext4 => [low, generation, [0; 4]],
            IndexHandleFormat::Tmpfs => [generation, low, high],
        };
        let mut bytes = [0; HANDLE_BYTES as usize];
        bytes[..4].copy_from_slice(&first);
        bytes[4..8].copy_from_slice(&second);
        bytes[8..].copy_from_slice(&third);
        Self::from_index_parts(bytes, format)
    }

    pub(crate) fn open_directory(self, mount: BorrowedFd<'_>) -> io::Result<OwnedFd> {
        self.open(mount, O_DIRECTORY)
    }

    pub(crate) fn open_entry(self, mount: BorrowedFd<'_>) -> io::Result<OwnedFd> {
        self.open(mount, O_NOFOLLOW)
    }

    /// Open the inode on the filesystem of `mount`.
    #[allow(
        unsafe_code,
        reason = "open_by_handle_at resolves fanotify directory handles"
    )]
    fn open(self, mount: BorrowedFd<'_>, flags: c_int) -> io::Result<OwnedFd> {
        let mut handle = HandleBuffer {
            header: libc::file_handle {
                handle_bytes: self.length,
                handle_type:  self.kind,
                f_handle:     [],
            },
            bytes:  self.bytes,
        };
        // SAFETY: The mount is live, the header describes initialized bytes, and success gives one
        // new fd.
        unsafe {
            let fd = libc::open_by_handle_at(
                mount.as_raw_fd(),
                (&raw mut handle).cast(),
                O_PATH | O_CLOEXEC | flags,
            );
            if fd >= 0 {
                Ok(OwnedFd::from_raw_fd(fd))
            } else {
                Err(io::Error::last_os_error())
            }
        }
    }
}

fn unsupported_index_handle() -> Error {
    io::Error::new(ErrorKind::Unsupported, "unsupported index file handle")
}

/// The memory that `name_to_handle_at` fills: the header, then the handle bytes
/// in the place of the empty `f_handle` array.
#[repr(C)]
struct HandleBuffer {
    header: libc::file_handle,
    bytes:  [u8; HANDLE_BYTES as usize],
}

#[allow(
    unsafe_code,
    reason = "name_to_handle_at gives a file's identity on its drive; rustix and nix have no binding"
)]
fn read_handle(folder: BorrowedFd<'_>, name: &CStr, flags: c_int) -> io::Result<FileHandle> {
    const {
        assert!(mem::offset_of!(HandleBuffer, bytes) == mem::size_of::<libc::file_handle>());
    }
    let mut handle_buffer = HandleBuffer {
        header: libc::file_handle {
            handle_bytes: HANDLE_BYTES,
            handle_type:  0,
            f_handle:     [],
        },
        bytes:  [0; HANDLE_BYTES as usize],
    };
    let mut mount_id: c_int = 0;
    // SAFETY: `folder` and `name` outlive the call. `handle_bytes` gives the
    // kernel the length of `HandleBuffer::bytes`, which starts where the header
    // ends (asserted above), so each write stays in `handle_buffer` or `mount_id`.
    let status = unsafe {
        libc::name_to_handle_at(
            folder.as_raw_fd(),
            name.as_ptr(),
            (&raw mut handle_buffer).cast(),
            &raw mut mount_id,
            flags,
        )
    };
    if status == 0 {
        return Ok(FileHandle {
            kind:   handle_buffer.header.handle_type,
            length: handle_buffer.header.handle_bytes,
            bytes:  handle_buffer.bytes,
        });
    }
    let error = io::Error::last_os_error();
    if Errno::from_io_error(&error) == Some(Errno::OVERFLOW) {
        return Err(io::Error::other(HandleTooLong {
            bytes: handle_buffer.header.handle_bytes,
        }));
    }
    Err(error)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::fs::File;
    use std::os::fd::AsFd;

    use super::FileHandle;

    #[test]
    fn an_index_inode_can_restore_its_handle() -> anyhow::Result<()> {
        let bytes = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        for length in [8, 12] {
            let handle = FileHandle::from_event(1, &bytes[..length])?;
            let (_, format) = handle.index_parts()?;
            assert_eq!(
                FileHandle::from_index_inode(handle.inode()?, format),
                handle
            );
        }
        Ok(())
    }

    #[test]
    fn a_name_and_its_open_file_have_one_handle() {
        let folder = crate::fixture::tempdir().expect("make the folder");
        fs::create_dir(folder.path().join("child")).expect("make the child");
        let parent = File::open(folder.path()).expect("open the folder");
        let child = File::open(folder.path().join("child")).expect("open the child");

        let by_name = FileHandle::of(parent.as_fd(), c"child").expect("handle of the name");
        let by_open = FileHandle::of_open(child.as_fd()).expect("handle of the open file");

        assert_eq!(by_name, by_open);
        assert_ne!(
            by_name,
            FileHandle::of_open(parent.as_fd()).expect("handle of the folder")
        );
    }

    #[test]
    fn a_remade_folder_has_a_new_handle() {
        let folder = crate::fixture::tempdir().expect("make the folder");
        let parent = File::open(folder.path()).expect("open the folder");
        let child = folder.path().join("child");
        fs::create_dir(&child).expect("make the child");
        let first = FileHandle::of(parent.as_fd(), c"child").expect("handle of the first");
        fs::remove_dir(&child).expect("remove the child");
        fs::create_dir(&child).expect("make the child again");

        let second = FileHandle::of(parent.as_fd(), c"child").expect("handle of the second");

        assert_ne!(first, second);
    }
}
