//! Opens a drive and reads its folders.

mod drive_walk;
mod index_changes;
mod index_root;
mod index_samples;
mod index_walk;
mod open_drive;
mod worker;

use std::fs;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::os::fd::AsFd;
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::path::PathBuf;
#[cfg(test)]
use std::process::Command;
#[cfg(test)]
use std::process::ExitStatus;
use std::sync::Weak;
use std::sync::mpsc::Sender;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use rustix::fs::CWD;
use rustix::fs::Dev;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::ResolveFlags;
use rustix::fs::openat2;
use rustix::io::Errno;
use rustix::mount::OpenTreeFlags;
use rustix::mount::open_tree;

#[cfg(test)]
use self::index_root::IndexRoot;
#[cfg(test)]
use self::index_walk::IndexWalk;
pub(crate) use self::open_drive::DriveWake;
pub(crate) use self::worker::DriveCommand;
pub(crate) use self::worker::DriveWork;
pub(crate) use self::worker::DriveWorker;
pub(crate) use self::worker::Reporter;
pub(crate) use self::worker::RewalkDecision;
pub(crate) use self::worker::Stopped;
pub(crate) use self::worker::WorkerSettings;
use crate::file_handle::FileHandle;
use crate::folder_contents::FolderContents;
use crate::folder_contents::Subfolder;
use crate::follow::DriveWatch;
use crate::follow::FilesystemWatches;
use crate::follow::WatchFailure;
#[cfg(test)]
use crate::output::FolderSizes;
#[cfg(test)]
use crate::roots::Depth;

/// A drive, open at its root folder.
pub(crate) struct Drive {
    mount:       PathBuf,
    folder:      OwnedFd,
    excluded:    Vec<PathBuf>,
    #[cfg(test)]
    path_source: PathSource,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum PathSource {
    Kernel,
    Fixture,
}

impl Drive {
    /// Open the drive that is mounted at `mount`, without the mounts below it.
    /// This needs `CAP_SYS_ADMIN`.
    fn open(mount: &Path) -> io::Result<Self> {
        let source = open_named_root(mount)?;
        let flags = OpenTreeFlags::OPEN_TREE_CLONE
            | OpenTreeFlags::OPEN_TREE_CLOEXEC
            | OpenTreeFlags::AT_EMPTY_PATH;
        Ok(Self {
            mount:                    mount.to_path_buf(),
            folder:                   open_tree(source, c"", flags)?,
            excluded:                 Vec::new(),
            #[cfg(test)]
            path_source:              PathSource::Kernel,
        })
    }

    pub(crate) fn open_root(mount: &Path, excluded: Vec<PathBuf>) -> io::Result<Self> {
        let mut drive = Self::open(mount)?;
        drive.excluded = excluded;
        Ok(drive)
    }

    pub(crate) fn path(&self) -> &Path { &self.mount }

    /// Open a plain folder as a drive.
    pub(crate) fn folder(path: &Path) -> io::Result<Self> {
        Ok(Self {
            mount:                    path.to_path_buf(),
            folder:                   rustix::fs::open(path, folder_flags(), Mode::empty())?,
            excluded:                 Vec::new(),
            #[cfg(test)]
            path_source:              PathSource::Kernel,
        })
    }

    #[cfg(test)]
    fn folder_fixture(path: &Path) -> io::Result<Self> {
        let mut drive = Self::folder(path)?;
        drive.path_source = PathSource::Fixture;
        Ok(drive)
    }

    #[cfg(test)]
    pub(crate) fn folder_with_report_path(folder: &Path, root: &Path) -> io::Result<Self> {
        let mut drive = Self::folder(folder)?;
        drive.mount = root.to_path_buf();
        Ok(drive)
    }

    #[cfg(test)]
    const fn uses_fixture_paths(&self) -> bool { matches!(self.path_source, PathSource::Fixture) }

    /// Mark this drive's filesystem and start its reader.
    pub(crate) fn watch_filesystem(
        &self,
        watches: &FilesystemWatches,
        commands: Weak<Sender<DriveCommand>>,
    ) -> Result<DriveWatch, WatchFailure> {
        DriveWatch::install(self.folder.as_fd(), watches, commands)
    }

    pub(crate) fn read_size(&self, path: &Path) -> io::Result<FolderContents> {
        let folder = self.open_folder(path)?;
        let contents = FolderContents::read_sizes(folder.as_fd())?;
        Ok(self.owned_contents(path, contents))
    }

    pub(crate) fn root_handle(&self) -> io::Result<FileHandle> {
        FileHandle::of_open(self.folder.as_fd())
    }

    fn same_root(&self, other: &Self) -> io::Result<bool> {
        Ok(
            rustix::fs::fstat(&self.folder)?.st_dev == rustix::fs::fstat(&other.folder)?.st_dev
                && self.root_handle()? == other.root_handle()?,
        )
    }

    pub(crate) fn read_children(&self, path: &Path) -> io::Result<Vec<Subfolder>> {
        let folder = self.open_folder(path)?;
        let mut children = FolderContents::read_subfolders(folder.as_fd())?;
        self.retain_owned_children(path, &mut children);
        Ok(children)
    }

    fn owned_contents(&self, path: &Path, mut contents: FolderContents) -> FolderContents {
        self.retain_owned_children(path, &mut contents.subfolders);
        contents
    }

    fn retain_owned_children(&self, path: &Path, children: &mut Vec<Subfolder>) {
        children.retain(|child| self.owns(&path.join(&*child.name)));
    }

    fn owns(&self, relative: &Path) -> bool {
        !self
            .excluded
            .iter()
            .any(|nested| relative.starts_with(nested))
    }

    /// Resolve event handles through the live mount and check the owned drive view.
    pub(crate) fn find_directories(
        &self,
        missing: FxHashSet<FileHandle>,
    ) -> io::Result<FxHashMap<FileHandle, PathBuf>> {
        if missing.is_empty() {
            return Ok(FxHashMap::default());
        }
        let device = rustix::fs::fstat(&self.folder)?.st_dev;
        let mut found = FxHashMap::default();
        for handle in missing {
            match self.event_path(device, handle) {
                Ok(Some(path)) => {
                    found.insert(handle, path);
                },
                Ok(None) => (),
                Err(error) if stale_directory(&error) => (),
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "cannot resolve a directory handle for {}: {error}",
                        self.mount.display(),
                    )));
                },
            }
        }
        Ok(found)
    }

    fn live_path(&self, device: Dev, handle: FileHandle) -> io::Result<PathBuf> {
        let mount = open_named_root(&self.mount)?;
        if rustix::fs::fstat(&mount)?.st_dev != device {
            return Err(io::Error::other(format!(
                "the filesystem at {} changed",
                self.mount.display()
            )));
        }
        let opened = handle.open_directory(mount.as_fd())?;
        let path = fs::read_link(format!("/proc/self/fd/{}", opened.as_raw_fd()))?;
        Ok(path)
    }

    fn event_path(&self, device: Dev, handle: FileHandle) -> io::Result<Option<PathBuf>> {
        let path = self.live_path(device, handle)?;
        let Ok(relative) = path.strip_prefix(&self.mount) else {
            return Ok(None);
        };
        if !self.owns(relative) {
            return Ok(None);
        }
        let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let folder = openat2(
            &self.folder,
            relative_or_root(relative),
            flags,
            Mode::empty(),
            resolve,
        )?;
        if FileHandle::of_open(folder.as_fd())? != handle {
            return Err(Errno::STALE.into());
        }
        Ok(Some(relative.to_path_buf()))
    }

    /// Open the folder at `path`, which is relative to the root. A path through
    /// a symbolic link or into another mount is an error.
    fn open_folder(&self, path: &Path) -> rustix::io::Result<OwnedFd> {
        let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
        openat2(
            &self.folder,
            relative_or_root(path),
            folder_flags(),
            Mode::empty(),
            resolve,
        )
    }
}

#[cfg(test)]
pub(crate) fn read_refused_root(drive: &Drive, depth: Depth) -> io::Result<(FolderSizes, String)> {
    let mut folders = FolderSizes::unread_index(drive.path());
    let handle = drive.root_handle()?;
    let mut index = IndexRoot::new(handle, depth)?;
    let mut walk = IndexWalk::start(&mut index, handle)?;
    walk.finish(&mut index, drive);
    let error = walk
        .result(drive)
        .err()
        .ok_or_else(|| Error::other("the index read did not fail"))?;
    walk.record_refusals(drive, &mut folders);
    Ok((folders, error.to_string()))
}

/// Open the configured directory without following symbolic links.
pub(crate) fn open_named_root(path: &Path) -> io::Result<OwnedFd> {
    openat2(
        CWD,
        path,
        folder_flags(),
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|error| {
        if error == Errno::LOOP {
            io::Error::new(
                ErrorKind::InvalidInput,
                "a root path must not contain a symbolic link",
            )
        } else {
            error.into()
        }
    })
}

fn relative_or_root(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
}

fn stale_directory(error: &Error) -> bool {
    matches!(
        Errno::from_io_error(error),
        Some(
            Errno::STALE | Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::XDEV | Errno::ACCESS
        )
    )
}

const fn folder_flags() -> OFlags {
    OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::CLOEXEC)
}

#[cfg(test)]
pub(crate) fn write_shared_mapping(path: &Path) -> io::Result<ExitStatus> {
    Command::new("python3")
        .args([
            "-c",
            concat!(
                "import mmap, sys
",
                "with open(sys.argv[1], 'r+b') as file:
",
                "    with mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_WRITE) as mapped:
",
                "        mapped[:8192] = b'x' * 8192
",
            ),
        ])
        .arg(path)
        .status()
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
        let folder = crate::fixture::tempdir().expect("make the folder");
        mount_memory(folder.path());
        let inner = folder.path().join("inner");
        fs::create_dir(&inner).expect("make the mount point");
        fs::write(inner.join("covered"), "below the mount").expect("write the covered file");
        mount_memory(&inner);

        let drive = Drive::open(folder.path()).expect("open the drive");

        let opened = drive
            .open_folder(Path::new("inner"))
            .expect("open the mount point");
        let contents = FolderContents::read_sizes(opened.as_fd()).expect("read the mount point");
        assert!(contents.own_bytes > 0, "the covered file counts");
        drive.root_handle().expect("read the root handle");
    }
}
