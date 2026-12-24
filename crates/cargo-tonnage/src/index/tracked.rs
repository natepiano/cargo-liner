//! Owns the allocation totals of the tracked folders.

use std::io;

use crate::output::UnixSeconds;

/// The tracked folder that receives an inode's blocks.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct TrackedFolderId(u32);

impl TrackedFolderId {
    const fn row(self) -> usize { self.0 as usize }
}

#[derive(Clone, Copy)]
pub(crate) enum TrackedParent {
    Root,
    Folder(TrackedFolderId),
}

#[derive(Clone, Copy)]
pub(crate) enum IndexReadTime {
    Unread,
    ReadAt(UnixSeconds),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Membership {
    Reported,
    Retired,
    Vacant,
}

pub(super) struct TrackedFolder {
    pub(super) blocks: u64,
    pub(super) parent: TrackedParent,
    pub(super) read:   IndexReadTime,
    membership:        Membership,
    records:           usize,
    children:          usize,
}

#[derive(Default)]
pub(super) struct TrackedFolders {
    slots: Vec<TrackedFolder>,
    free:  Vec<TrackedFolderId>,
}

impl TrackedFolders {
    #[cfg(test)]
    pub(super) fn print_memory(&self) {
        let table = self.slots.capacity() * size_of::<TrackedFolder>();
        let free = self.free.capacity() * size_of::<TrackedFolderId>();
        println!("tracked_folders_bytes={table} free_tracked_ids_bytes={free}");
    }

    pub(super) fn restart(&mut self) {
        for folder in &mut self.slots {
            folder.blocks = 0;
            folder.read = IndexReadTime::Unread;
            folder.records = 0;
        }
        for row in 0..self.slots.len() {
            if let Ok(row) = u32::try_from(row) {
                self.reclaim(TrackedFolderId(row));
            }
        }
    }

    pub(super) fn insert(&mut self, parent: TrackedParent) -> io::Result<TrackedFolderId> {
        let folder = TrackedFolder {
            blocks: 0,
            parent,
            read: IndexReadTime::Unread,
            membership: Membership::Reported,
            records: 0,
            children: 0,
        };
        let id = if let Some(id) = self.free.pop() {
            self.slots[id.row()] = folder;
            id
        } else {
            let id = TrackedFolderId(u32::try_from(self.slots.len()).map_err(io::Error::other)?);
            self.slots.push(folder);
            id
        };
        if let TrackedParent::Folder(parent) = parent {
            self.get_mut(parent).children += 1;
        }
        Ok(id)
    }

    pub(super) fn retire(&mut self, id: TrackedFolderId) {
        self.get_mut(id).membership = Membership::Retired;
        self.reclaim(id);
    }

    pub(super) fn add_record(&mut self, id: TrackedFolderId) { self.get_mut(id).records += 1; }

    pub(super) fn drop_record(&mut self, id: TrackedFolderId) {
        self.get_mut(id).records -= 1;
        self.reclaim(id);
    }

    fn reclaim(&mut self, mut id: TrackedFolderId) {
        loop {
            let folder = self.get_mut(id);
            if folder.membership != Membership::Retired
                || folder.records != 0
                || folder.children != 0
            {
                break;
            }
            let parent = folder.parent;
            folder.membership = Membership::Vacant;
            self.free.push(id);
            match parent {
                TrackedParent::Root => break,
                TrackedParent::Folder(parent) => {
                    self.get_mut(parent).children -= 1;
                    id = parent;
                },
            }
        }
    }

    pub(super) fn adjust(
        &mut self,
        mut id: TrackedFolderId,
        before: u64,
        after: u64,
        at: UnixSeconds,
    ) {
        loop {
            let folder = self.get_mut(id);
            folder.blocks = folder.blocks.saturating_sub(before) + after;
            folder.read = IndexReadTime::ReadAt(at);
            match folder.parent {
                TrackedParent::Root => break,
                TrackedParent::Folder(parent) => id = parent,
            }
        }
    }

    pub(super) fn get(&self, id: TrackedFolderId) -> &TrackedFolder { &self.slots[id.row()] }

    fn get_mut(&mut self, id: TrackedFolderId) -> &mut TrackedFolder { &mut self.slots[id.row()] }

    #[cfg(test)]
    pub(super) const fn slot_count(&self) -> usize { self.slots.len() }
}
