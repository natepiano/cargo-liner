//! Opens a drive and reads its folders.

mod walk;
mod worker;

use std::io;
use std::os::fd::AsFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::path::PathBuf;

use rustix::fs::CWD;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::ResolveFlags;
use rustix::fs::openat2;
use rustix::mount::OpenTreeFlags;
use rustix::mount::open_tree;

pub(crate) use self::worker::DriveWorker;
pub(crate) use self::worker::WorkerSettings;
use crate::file_handle::FileHandle;
use crate::folder_tree::FolderTree;

/// A drive, open at its root folder.
struct Drive {
    mount:  PathBuf,
    folder: OwnedFd,
}

impl Drive {
    /// Open the drive that is mounted at `mount`, without the mounts below it.
    /// This needs `CAP_SYS_ADMIN`.
    fn open(mount: &Path) -> io::Result<Self> {
        let flags = OpenTreeFlags::OPEN_TREE_CLONE | OpenTreeFlags::OPEN_TREE_CLOEXEC;
        Ok(Self {
            mount:  mount.to_path_buf(),
            folder: open_tree(CWD, mount, flags)?,
        })
    }

    /// Open a plain folder as a drive.
    #[cfg(test)]
    fn folder(path: &Path) -> io::Result<Self> {
        Ok(Self {
            mount:  path.to_path_buf(),
            folder: rustix::fs::open(path, folder_flags(), Mode::empty())?,
        })
    }

    /// A tree that has only the root folder of this drive.
    fn new_tree(&self) -> io::Result<FolderTree> {
        let handle = FileHandle::of_open(self.folder.as_fd())?;
        Ok(FolderTree::new(&self.mount, handle))
    }

    /// Open the folder at `path`, which is relative to the root. A path through
    /// a symbolic link or into another mount is an error.
    fn open_folder(&self, path: &Path) -> rustix::io::Result<OwnedFd> {
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
        openat2(&self.folder, path, folder_flags(), Mode::empty(), resolve)
    }
}

const fn folder_flags() -> OFlags {
    OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::CLOEXEC)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::os::fd::AsFd;
    use std::path::Path;

    use rustix::mount::MountFlags;
    use rustix::mount::mount;

    use super::Drive;
    use crate::folder_contents::FolderContents;

    fn mount_memory(path: &Path) {
        mount("tmpfs", path, "tmpfs", MountFlags::empty(), None).expect("mount a drive");
    }

    #[test]
    #[ignore = "needs CAP_SYS_ADMIN: run the test binary in `unshare -Urm`"]
    fn an_open_drive_has_no_mounts_below_it() {
        let folder = tempfile::tempdir().expect("make the folder");
        mount_memory(folder.path());
        let inner = folder.path().join("inner");
        fs::create_dir(&inner).expect("make the mount point");
        fs::write(inner.join("covered"), "below the mount").expect("write the covered file");
        mount_memory(&inner);

        let drive = Drive::open(folder.path()).expect("open the drive");

        let opened = drive
            .open_folder(Path::new("inner"))
            .expect("open the mount point");
        let contents = FolderContents::read(opened.as_fd()).expect("read the mount point");
        assert!(contents.own_bytes > 0, "the covered file counts");
        drive.new_tree().expect("make the tree");
    }
}
