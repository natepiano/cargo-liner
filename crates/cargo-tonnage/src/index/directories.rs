//! Stores directory identities and their child lists.

use std::io;
use std::num::NonZeroU32;

use super::TrackedFolderId;
use crate::constants::HANDLE_BYTES;
use crate::file_handle::FileHandle;
use crate::file_handle::IndexHandleFormat;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct DirectoryId(NonZeroU32);

impl DirectoryId {
    pub(crate) const ROOT: Self = Self(NonZeroU32::MIN);
    pub(super) const LIMIT: u32 = 1 << 31;

    // Use zero as the empty value for optional child and sibling links.
    pub(super) const fn from_slot(slot: u32) -> Self { Self(NonZeroU32::MIN.saturating_add(slot)) }

    pub(super) const fn slot(self) -> u32 { self.0.get() - 1 }

    const fn row(self) -> usize { self.slot() as usize }
}

/// The parent slot and the format of this directory's handle.
#[derive(Clone, Copy)]
struct ParentSlot(u32);

impl ParentSlot {
    const fn new(parent: DirectoryId, format: IndexHandleFormat) -> Self {
        match format {
            IndexHandleFormat::Ext4 => Self(parent.slot()),
            IndexHandleFormat::Tmpfs => Self(parent.slot() | DirectoryId::LIMIT),
        }
    }

    const fn parent(self) -> DirectoryId { DirectoryId::from_slot(self.0 & !DirectoryId::LIMIT) }

    const fn format(self) -> IndexHandleFormat {
        if self.0 & DirectoryId::LIMIT == 0 {
            IndexHandleFormat::Ext4
        } else {
            IndexHandleFormat::Tmpfs
        }
    }
}

struct Directory {
    handle:   [u8; HANDLE_BYTES as usize],
    tracked:  TrackedFolderId,
    parent:   ParentSlot,
    first:    Option<DirectoryId>,
    previous: Option<DirectoryId>,
    next:     Option<DirectoryId>,
}

const _: () = assert!(size_of::<Directory>() <= 32);

#[derive(Default)]
pub(super) struct Directories {
    slots: Vec<Directory>,
    free:  Vec<DirectoryId>,
}

impl Directories {
    #[cfg(test)]
    pub(super) fn print_memory(&self) {
        let table = self.slots.capacity() * size_of::<Directory>();
        let children = self.slots.capacity() * 3 * size_of::<Option<DirectoryId>>();
        let free = self.free.capacity() * size_of::<DirectoryId>();
        println!(
            "directory_table_bytes={table} child_lists_in_table_bytes={children} free_directory_ids_bytes={free}"
        );
    }

    pub(super) fn clear(&mut self) {
        self.slots.clear();
        self.free.clear();
    }

    pub(super) fn insert(
        &mut self,
        handle: FileHandle,
        parent: DirectoryId,
        tracked: TrackedFolderId,
    ) -> io::Result<DirectoryId> {
        let (handle, format) = handle.index_parts()?;
        let directory = Directory {
            handle,
            tracked,
            parent: ParentSlot::new(parent, format),
            first: None,
            previous: None,
            next: None,
        };
        let id = if let Some(id) = self.free.pop() {
            self.slots[id.row()] = directory;
            id
        } else {
            let number = u32::try_from(self.slots.len()).map_err(io::Error::other)?;
            if number >= DirectoryId::LIMIT {
                return Err(io::Error::other("too many directories in an index root"));
            }
            self.slots.push(directory);
            DirectoryId::from_slot(number)
        };
        self.attach(id, parent);
        Ok(id)
    }

    pub(super) fn reparent(
        &mut self,
        id: DirectoryId,
        parent: DirectoryId,
        tracked: TrackedFolderId,
    ) {
        self.live_mut(id).tracked = tracked;
        if self.parent(id) != parent {
            self.detach(id);
            self.attach(id, parent);
        }
    }

    /// Remove a directory after its children have been removed.
    pub(super) fn remove(&mut self, id: DirectoryId) {
        self.detach(id);
        self.free.push(id);
    }

    pub(super) fn handle(&self, id: DirectoryId) -> FileHandle {
        let directory = self.live(id);
        FileHandle::from_index_parts(directory.handle, directory.parent.format())
    }

    pub(super) fn parent(&self, id: DirectoryId) -> DirectoryId { self.live(id).parent.parent() }

    pub(super) fn tracked(&self, id: DirectoryId) -> TrackedFolderId { self.live(id).tracked }

    pub(super) fn children(&self, parent: DirectoryId) -> impl Iterator<Item = DirectoryId> + '_ {
        std::iter::successors(self.live(parent).first, |&child| self.live(child).next)
    }

    fn attach(&mut self, id: DirectoryId, parent: DirectoryId) {
        let directory = self.live_mut(id);
        directory.parent = ParentSlot::new(parent, directory.parent.format());
        directory.previous = None;
        directory.next = None;
        if id != parent {
            let next = self.live(parent).first;
            self.live_mut(id).next = next;
            self.live_mut(parent).first = Some(id);
            if let Some(next) = next {
                self.live_mut(next).previous = Some(id);
            }
        }
    }

    fn detach(&mut self, id: DirectoryId) {
        let directory = self.live(id);
        let Directory {
            parent,
            previous,
            next,
            ..
        } = *directory;
        let parent = parent.parent();
        if id == parent {
            return;
        }
        if let Some(previous) = previous {
            self.live_mut(previous).next = next;
        } else {
            self.live_mut(parent).first = next;
        }
        if let Some(next) = next {
            self.live_mut(next).previous = previous;
        }
    }

    fn live(&self, id: DirectoryId) -> &Directory { &self.slots[id.row()] }

    fn live_mut(&mut self, id: DirectoryId) -> &mut Directory { &mut self.slots[id.row()] }

    #[cfg(test)]
    pub(super) const fn slot_count(&self) -> usize { self.slots.len() }
}
