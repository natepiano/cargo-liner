//! Joins inode records, directory membership and tracked totals.

use std::io;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;

use super::DirectoryId;
use super::IndexLookup;
use super::IndexReadTime;
use super::TrackedFolderId;
use super::TrackedParent;
use super::directories::Directories;
use super::inodes::Inodes;
use super::inodes::Inserted;
use super::inodes::Location;
use super::links::Links;
use super::tracked::TrackedFolders;
use crate::constants::BYTES_PER_BLOCK;
use crate::file_handle::FileHandle;
use crate::file_handle::InodeIdentity;
use crate::measure::Allocation;
use crate::output::UnixSeconds;

#[derive(Default)]
pub(crate) struct FileIndex {
    inodes:                 Inodes,
    pub(super) directories: Directories,
    tracked:                TrackedFolders,
    pub(super) links:       Links,
}

impl FileIndex {
    #[cfg(test)]
    pub(crate) fn print_memory(&self) {
        self.inodes.print_memory();
        self.directories.print_memory();
        self.tracked.print_memory();
        self.links.print_memory();
    }

    pub(crate) fn restart(&mut self) {
        self.inodes.clear();
        self.directories.clear();
        self.links.clear();
        self.tracked.restart();
    }

    pub(crate) fn track(&mut self, parent: TrackedParent) -> io::Result<TrackedFolderId> {
        self.tracked.insert(parent)
    }

    pub(crate) fn untrack(&mut self, id: TrackedFolderId) { self.tracked.retire(id); }

    pub(crate) fn read_time(&self, id: TrackedFolderId) -> IndexReadTime {
        self.tracked.get(id).read
    }

    pub(crate) fn lookup_directory(&self, handle: FileHandle) -> IndexLookup<DirectoryId> {
        let Ok(inode) = handle.inode() else {
            return IndexLookup::Outside;
        };
        match self.inodes.lookup(inode) {
            IndexLookup::Found(record) => match record.location() {
                Location::Directory(id) => IndexLookup::Found(id),
                Location::FileIn(_) => IndexLookup::Stale,
            },
            IndexLookup::Stale => IndexLookup::Stale,
            IndexLookup::Outside => IndexLookup::Outside,
        }
    }

    pub(crate) fn directory_handle(&self, id: DirectoryId) -> FileHandle {
        self.directories.handle(id)
    }

    pub(crate) fn directory_parent(&self, id: DirectoryId) -> DirectoryId {
        self.directories.parent(id)
    }

    pub(crate) fn directory_tracked(&self, id: DirectoryId) -> TrackedFolderId {
        self.directories.tracked(id)
    }

    pub(crate) fn parent(&self, inode: InodeIdentity) -> IndexLookup<DirectoryId> {
        match self.inodes.lookup(inode) {
            IndexLookup::Found(record) => IndexLookup::Found(match record.location() {
                Location::Directory(id) => self.directory_parent(id),
                Location::FileIn(parent) => parent,
            }),
            IndexLookup::Stale => IndexLookup::Stale,
            IndexLookup::Outside => IndexLookup::Outside,
        }
    }

    pub(crate) fn directory(
        &mut self,
        handle: FileHandle,
        parent: DirectoryId,
        tracked: TrackedFolderId,
        blocks: u64,
        at: UnixSeconds,
    ) -> io::Result<DirectoryId> {
        let inode = handle.inode()?;
        let id = match self.lookup_directory(handle) {
            IndexLookup::Found(id) => {
                self.directories.reparent(id, parent, tracked);
                id
            },
            IndexLookup::Outside | IndexLookup::Stale => {
                self.directories.insert(handle, parent, tracked)?
            },
        };
        self.set(inode, blocks, tracked, Location::Directory(id), at);
        Ok(id)
    }

    pub(crate) fn finish_read(&mut self, id: DirectoryId, at: UnixSeconds) {
        self.tracked.adjust(self.directory_tracked(id), 0, 0, at);
    }

    pub(crate) fn refresh_directory(
        &mut self,
        id: DirectoryId,
        blocks: u64,
        at: UnixSeconds,
    ) -> io::Result<()> {
        self.set(
            self.directory_handle(id).inode()?,
            blocks,
            self.directory_tracked(id),
            Location::Directory(id),
            at,
        );
        Ok(())
    }

    pub(crate) fn remove(&mut self, inode: InodeIdentity, at: UnixSeconds) {
        self.links.remove(inode);
        if let IndexLookup::Found((record, blocks)) = self.inodes.remove(inode) {
            self.tracked.adjust(record.tracked, blocks, 0, at);
            self.tracked.drop_record(record.tracked);
        }
    }

    pub(super) fn set(
        &mut self,
        inode: InodeIdentity,
        blocks: u64,
        tracked: TrackedFolderId,
        location: Location,
        at: UnixSeconds,
    ) {
        if let Inserted::Replaced(old_inode, old, previous) =
            self.inodes.insert(inode, blocks, tracked, location)
        {
            if old_inode != inode {
                self.links.remove(old_inode);
            }
            if old.tracked == tracked {
                if previous != blocks {
                    self.tracked.adjust(tracked, previous, blocks, at);
                }
                return;
            }
            self.tracked.adjust(old.tracked, previous, 0, at);
            self.tracked.drop_record(old.tracked);
        }
        self.tracked.add_record(tracked);
        self.tracked.adjust(tracked, 0, blocks, at);
    }

    pub(crate) fn directory_inodes(&self, parent: DirectoryId) -> Vec<InodeIdentity> {
        self.inodes
            .entries()
            .filter_map(|(inode, record)| match record.location() {
                Location::FileIn(id) if id == parent => Some(inode),
                Location::FileIn(_) | Location::Directory(_) => None,
            })
            .collect()
    }

    pub(crate) fn child_directories(&self, parent: DirectoryId) -> Vec<DirectoryId> {
        self.directories.children(parent).collect()
    }

    /// Return each directory before its descendants.
    pub(crate) fn subtree(&self, root: DirectoryId) -> Vec<DirectoryId> {
        let mut found = vec![root];
        let mut next = 0;
        while let Some(&parent) = found.get(next) {
            found.extend(self.directories.children(parent));
            next += 1;
        }
        found
    }

    pub(crate) fn subtree_files(&self, dirs: &FxHashSet<DirectoryId>) -> FxHashSet<InodeIdentity> {
        self.inodes
            .entries()
            .filter_map(|(inode, record)| match record.location() {
                Location::FileIn(id) if dirs.contains(&id) => Some(inode),
                Location::FileIn(_) | Location::Directory(_) => None,
            })
            .chain(self.links.in_directories(dirs))
            .collect()
    }

    pub(crate) fn retire_directory(&mut self, id: DirectoryId, at: UnixSeconds) -> io::Result<()> {
        self.remove(self.directory_handle(id).inode()?, at);
        self.directories.remove(id);
        Ok(())
    }

    pub(crate) fn allocations(
        &self,
        folders: impl Iterator<Item = TrackedFolderId>,
    ) -> FxHashMap<TrackedFolderId, Allocation> {
        let mut totals: FxHashMap<_, _> = folders
            .map(|id| {
                (
                    id,
                    Allocation::from_bytes(self.tracked.get(id).blocks * BYTES_PER_BLOCK),
                )
            })
            .collect();
        for (inode, format) in self.links.charges() {
            if let IndexLookup::Found(record) = self.inodes.lookup(inode) {
                let handle = FileHandle::from_index_inode(inode, format);
                let blocks = self.inodes.blocks(inode, record);
                let mut id = record.tracked;
                loop {
                    if let Some(total) = totals.get_mut(&id) {
                        total.preserve_charge(handle, blocks * BYTES_PER_BLOCK);
                    }
                    match self.tracked.get(id).parent {
                        TrackedParent::Root => break,
                        TrackedParent::Folder(parent) => id = parent,
                    }
                }
            }
        }
        totals
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> usize { self.inodes.entries().count() }

    #[cfg(test)]
    pub(crate) const fn slot_counts(&self) -> (usize, usize) {
        (self.directories.slot_count(), self.tracked.slot_count())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use std::time::Instant;

    use super::DirectoryId;
    use super::FileIndex;
    use super::TrackedParent;
    use crate::file_handle::FileHandle;
    use crate::output::UnixSeconds;

    #[test]
    fn moving_a_directory_keeps_its_handle_format() -> anyhow::Result<()> {
        let mut index = FileIndex::default();
        let at = UnixSeconds::now();
        let tracked = index.track(TrackedParent::Root)?;
        let ext4 = FileHandle::from_event(1, &[1; 8])?;
        let tmpfs = FileHandle::from_event(1, &[2; 12])?;
        let root = index.directory(ext4, DirectoryId::ROOT, tracked, 0, at)?;
        let moved = index.directory(tmpfs, root, tracked, 0, at)?;
        let parent = index.directory(FileHandle::from_event(1, &[3; 8])?, root, tracked, 0, at)?;

        assert_eq!(index.directory(tmpfs, parent, tracked, 0, at)?, moved);
        assert_eq!(index.directory_parent(moved), parent);
        assert_eq!(index.directory_handle(root), ext4);
        assert_eq!(index.directory_handle(moved), tmpfs);
        Ok(())
    }

    #[test]
    fn collecting_a_moved_subtree_does_not_search_unrelated_directories() -> anyhow::Result<()> {
        const ROWS: u32 = 25_000;
        let mut index = FileIndex::default();
        let at = UnixSeconds::now();
        let tracked = index.track(TrackedParent::Root)?;
        let handle = |inode: u32| {
            let mut bytes = [0; 8];
            bytes[..4].copy_from_slice(&inode.to_ne_bytes());
            FileHandle::from_event(1, &bytes)
        };
        let root = index.directory(handle(1)?, DirectoryId::ROOT, tracked, 0, at)?;
        let moved = index.directory(handle(2)?, root, tracked, 0, at)?;
        for number in 3..3 + ROWS {
            index.directory(handle(number)?, moved, tracked, 0, at)?;
            index.directory(handle(number + ROWS)?, root, tracked, 0, at)?;
        }
        let began = Instant::now();
        let found = index.subtree(moved);
        assert_eq!(found.len(), ROWS as usize + 1);
        assert_eq!(found.first(), Some(&moved));
        assert!(
            found
                .iter()
                .all(|&id| id == moved || index.directory_parent(id) == moved)
        );
        assert!(began.elapsed() < Duration::from_millis(300));
        Ok(())
    }
}
