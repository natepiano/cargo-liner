//! Matches tracked paths in the report to the index totals.

use std::io;
use std::path::Path;
use std::path::PathBuf;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;

use crate::file_handle::FileHandle;
#[cfg(test)]
use crate::index;
use crate::index::DirectoryId;
use crate::index::FileIndex;
use crate::index::IndexReadTime;
use crate::index::TrackedFolderId;
use crate::index::TrackedParent;
use crate::measure::Allocation;
use crate::output::UnixSeconds;
use crate::roots::Depth;

enum ReportDepth {
    Configured(Depth),
    #[cfg(test)]
    AllFolders,
}

struct TrackedPath {
    id:     TrackedFolderId,
    handle: FileHandle,
}

pub(super) struct TrackedSize<'a> {
    pub(super) path:       &'a Path,
    pub(super) handle:     FileHandle,
    pub(super) allocation: Allocation,
    pub(super) read:       IndexReadTime,
}

pub(super) struct IndexRoot {
    pub(super) files: FileIndex,
    paths:            FxHashMap<PathBuf, TrackedPath>,
    depth:            ReportDepth,
    root:             TrackedFolderId,
}

impl IndexRoot {
    pub(super) fn new(handle: FileHandle, depth: Depth) -> io::Result<Self> {
        let mut files = FileIndex::default();
        let root = files.track(TrackedParent::Root)?;
        handle.inode()?;
        Ok(Self {
            files,
            paths: FxHashMap::from_iter([(PathBuf::new(), TrackedPath { id: root, handle })]),
            depth: ReportDepth::Configured(depth),
            root,
        })
    }

    #[cfg(test)]
    pub(super) fn print_memory(&self) {
        self.files.print_memory();
        let rows = index::map_bytes(&self.paths);
        let paths: usize = self.paths.keys().map(PathBuf::capacity).sum();
        println!("tracked_path_table_bytes={rows} tracked_path_names_bytes={paths}");
    }

    pub(super) fn restart(&mut self, handle: FileHandle, at: UnixSeconds) -> io::Result<()> {
        self.files.restart();
        self.files
            .directory(handle, DirectoryId::ROOT, self.root, 0, at)?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) const fn track_all_folders(&mut self) { self.depth = ReportDepth::AllFolders; }

    fn tracks(&self, path: &Path) -> bool {
        match self.depth {
            ReportDepth::Configured(depth) => depth.tracks(path),
            #[cfg(test)]
            ReportDepth::AllFolders => true,
        }
    }

    pub(super) fn directory(
        &mut self,
        handle: FileHandle,
        path: &Path,
        parent: DirectoryId,
        blocks: u64,
        at: UnixSeconds,
    ) -> io::Result<DirectoryId> {
        let tracked = self.tracked_owner(handle, path, parent)?;
        self.files.directory(handle, parent, tracked, blocks, at)
    }

    pub(super) fn discover(
        &mut self,
        handle: FileHandle,
        path: &Path,
        parent: DirectoryId,
    ) -> io::Result<()> {
        self.tracked_owner(handle, path, parent)?;
        Ok(())
    }

    fn tracked_owner(
        &mut self,
        handle: FileHandle,
        path: &Path,
        parent: DirectoryId,
    ) -> io::Result<TrackedFolderId> {
        if path.as_os_str().is_empty() {
            return Ok(self.root);
        }
        let parent = self.files.directory_tracked(parent);
        if !self.tracks(path) {
            return Ok(parent);
        }
        if let Some(entry) = self.paths.get(path) {
            if entry.handle == handle {
                return Ok(entry.id);
            }
            self.forget_paths(path);
        }
        let id = self.files.track(TrackedParent::Folder(parent))?;
        self.paths
            .insert(path.to_path_buf(), TrackedPath { id, handle });
        Ok(id)
    }

    pub(super) fn paths_for(&self, handle: FileHandle) -> Vec<PathBuf> {
        self.paths
            .iter()
            .filter(|(_, entry)| entry.handle == handle)
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub(super) fn reconcile_paths(&mut self, folder: &Path, children: &FxHashSet<PathBuf>) {
        if self.tracks(folder) {
            self.paths.retain(|path, entry| {
                if let Ok(relative) = path.strip_prefix(folder)
                    && let Some(first) = relative.iter().next()
                    && !children.contains(Path::new(first))
                {
                    self.files.untrack(entry.id);
                    return false;
                }
                true
            });
        }
    }

    pub(super) fn forget_paths(&mut self, path: &Path) {
        self.paths.retain(|relative, entry| {
            if !relative.as_os_str().is_empty() && relative.starts_with(path) {
                self.files.untrack(entry.id);
                return false;
            }
            true
        });
    }

    pub(super) fn forget_unread(&mut self, path: &Path, handle: FileHandle) {
        if self
            .paths
            .get(path)
            .is_some_and(|entry| entry.handle == handle)
        {
            self.forget_paths(path);
        }
    }

    pub(super) fn retire_paths(&mut self, handles: &FxHashSet<FileHandle>) {
        self.paths.retain(|_, entry| {
            if handles.contains(&entry.handle) {
                self.files.untrack(entry.id);
                return false;
            }
            true
        });
    }

    pub(super) fn tracked_sizes(&self) -> Vec<TrackedSize<'_>> {
        let mut totals = self
            .files
            .allocations(self.paths.values().map(|entry| entry.id));
        self.paths
            .iter()
            .filter_map(|(path, entry)| {
                Some(TrackedSize {
                    path,
                    handle: entry.handle,
                    allocation: totals.remove(&entry.id)?,
                    read: self.files.read_time(entry.id),
                })
            })
            .collect()
    }
}
