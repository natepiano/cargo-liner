//! Finds where each configured root belongs in the other roots.

use std::io;
use std::io::Error;
use std::os::fd::AsFd;
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::RwLock;

use rustix::fs;
use rustix::fs::AtFlags;
use rustix::fs::Dev;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::ResolveFlags;
use rustix::fs::StatxFlags;

use super::RootConfig;
use crate::drive;
use crate::file_handle::FileHandle;

/// The active layout, shared by the control thread and the publisher.
pub(crate) type SharedLayout = Arc<RwLock<RootLayout>>;

/// Which root owns the folder at its location on the filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Placement {
    Unavailable,
    Independent,
    Inside { outer: usize, relative: PathBuf },
}

/// Why the service cannot determine root ownership.
#[derive(Debug, thiserror::Error)]
#[error("{operation}: {source}")]
pub(crate) struct LayoutError {
    operation: String,
    source:    Error,
}

/// The positions of the configured roots on their filesystems.
#[derive(Debug, Default)]
pub(crate) struct RootLayout {
    placements: Vec<Placement>,
}

impl RootLayout {
    pub(crate) fn read(roots: &[RootConfig]) -> Result<Self, LayoutError> {
        let opened = roots
            .iter()
            .map(|root| RootProbe::read(&root.path))
            .collect::<Result<Vec<_>, _>>()?;
        let mut placements = Vec::with_capacity(roots.len());
        for (inner_index, inner) in opened.iter().enumerate() {
            let mut placement = Placement::Unavailable;
            if let RootProbe::Open(inner) = inner {
                placement = Placement::Independent;
                for (index, outer) in opened.iter().enumerate() {
                    let RootProbe::Open(outer) = outer else {
                        continue;
                    };
                    if index == inner_index || outer.device != inner.device {
                        continue;
                    }
                    match outer.contains(inner) {
                        Containment::Outside => (),
                        Containment::Inside(relative) => {
                            if !matches!(&placement, Placement::Inside { relative: closest, .. }
                                if closest.components().count() <= relative.components().count())
                            {
                                placement = Placement::Inside {
                                    outer: index,
                                    relative,
                                };
                            }
                        },
                        Containment::ProbeFailed(source) => {
                            return Err(LayoutError {
                                operation: format!(
                                    "cannot determine if {} is inside {}",
                                    inner.path.display(),
                                    outer.path.display()
                                ),
                                source,
                            });
                        },
                    }
                }
            }
            // Two configured paths can name the same folder. Add its size once.
            placements.push(
                if matches!(placement, Placement::Inside { .. }) && placements.contains(&placement)
                {
                    Placement::Independent
                } else {
                    placement
                },
            );
        }
        Ok(Self { placements })
    }

    pub(crate) fn children(&self, parent: usize) -> impl Iterator<Item = (usize, &Path)> {
        self.placements
            .iter()
            .enumerate()
            .filter_map(move |(index, place)| match place {
                Placement::Inside { outer, relative } if *outer == parent => {
                    Some((index, relative.as_path()))
                },
                _ => None,
            })
    }

    pub(crate) fn exclusions(&self, parent: usize) -> Vec<PathBuf> {
        self.children(parent)
            .map(|(_, path)| path.to_path_buf())
            .collect()
    }
}

/// Whether a configured path can open for an ownership probe.
enum RootProbe<'a> {
    Unavailable,
    Open(OpenRoot<'a>),
}

/// What the containment probe finds.
enum Containment {
    Outside,
    Inside(PathBuf),
    ProbeFailed(Error),
}

/// An open root and the device that contains it.
struct OpenRoot<'a> {
    path:   &'a Path,
    folder: OwnedFd,
    device: Dev,
}

impl<'a> RootProbe<'a> {
    fn read(path: &'a Path) -> Result<Self, LayoutError> {
        let Ok(folder) = drive::open_named_root(path) else {
            // The root worker reports the open error for this path.
            return Ok(Self::Unavailable);
        };
        OpenRoot::new(path, folder)
            .map(Self::Open)
            .map_err(|source| LayoutError {
                operation: format!("cannot identify root {}", path.display()),
                source,
            })
    }
}

impl<'a> OpenRoot<'a> {
    fn new(path: &'a Path, folder: OwnedFd) -> io::Result<Self> {
        let device = fs::fstat(&folder)?.st_dev;
        Ok(Self {
            path,
            folder,
            device,
        })
    }

    fn mount_id(&self) -> io::Result<u64> {
        let info = fs::statx(&self.folder, c"", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
        if info.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
            return Err(io::Error::other("the kernel did not report a mount ID"));
        }
        Ok(info.stx_mnt_id)
    }

    fn contains(&self, inner: &Self) -> Containment {
        self.probe(inner).unwrap_or_else(Containment::ProbeFailed)
    }

    fn probe(&self, inner: &Self) -> io::Result<Containment> {
        let resolved;
        let same_mount = self.mount_id()? == inner.mount_id()?;
        let handle;
        let path = if same_mount {
            if !inner.path.starts_with(self.path) {
                return Ok(Containment::Outside);
            }
            handle = FileHandle::of_open(inner.folder.as_fd())?;
            inner.path
        } else {
            handle = FileHandle::of_open(inner.folder.as_fd())?;
            if handle == FileHandle::of_open(self.folder.as_fd())? {
                return Ok(Containment::Outside);
            }
            resolved = self.resolve(handle)?;
            &resolved
        };
        let Ok(relative) = path.strip_prefix(self.path) else {
            return Ok(Containment::Outside);
        };
        if relative.as_os_str().is_empty() {
            return Ok(Containment::Outside);
        }
        self.verify(relative, handle)?;
        Ok(Containment::Inside(relative.to_path_buf()))
    }

    fn resolve(&self, handle: FileHandle) -> io::Result<PathBuf> {
        let opened = handle.open_directory(self.folder.as_fd())?;
        std::fs::read_link(format!("/proc/self/fd/{}", opened.as_raw_fd()))
    }

    fn verify(&self, relative: &Path, handle: FileHandle) -> io::Result<()> {
        let flags = OFlags::PATH | OFlags::CLOEXEC | OFlags::DIRECTORY;
        let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
        let folder = fs::openat2(&self.folder, relative, flags, Mode::empty(), resolve)?;
        if FileHandle::of_open(folder.as_fd())? != handle {
            return Err(io::Error::other(
                "the directory handle changed during the probe",
            ));
        }
        Ok(())
    }
}
