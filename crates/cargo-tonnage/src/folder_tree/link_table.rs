use std::collections::hash_map::Entry;

use rustc_hash::FxHashMap;

use super::FolderId;
use super::arena::Arena;
use super::arena::ArenaIndex;
use crate::file_handle::FileHandle;
use crate::folder_contents::LinkedName;

/// A file of a [`LinkTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct LinkId(ArenaIndex);

/// The folder that carries the bytes of a hard-linked file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Charge {
    /// The tree has no name for the file.
    Nobody,
    Folder {
        folder: FolderId,
        bytes:  u64,
    },
}

/// How a change moved the bytes of one hard-linked file.
#[derive(Debug)]
pub(super) struct ChargeChange {
    pub(super) before: Charge,
    pub(super) after:  Charge,
}

struct LinkedFile {
    file_handle: FileHandle,
    bytes:       u64,
    link_count:  u32,
    /// One folder for each known name.
    holders:     Vec<FolderId>,
}

impl LinkedFile {
    fn charge(&self) -> Charge {
        match self.holders.first() {
            Some(&folder) => Charge::Folder {
                folder,
                bytes: self.bytes,
            },
            None => Charge::Nobody,
        }
    }
}

/// The hard-linked files of a drive. Each file counts one time.
pub(super) struct LinkTable {
    files:     Arena<LinkedFile>,
    by_handle: FxHashMap<FileHandle, LinkId>,
}

impl LinkTable {
    pub(super) fn new() -> Self {
        Self {
            files:     Arena::new(),
            by_handle: FxHashMap::default(),
        }
    }

    /// The file of `name`, with the size and link count that `name` gives.
    pub(super) fn read(&mut self, name: &LinkedName) -> (LinkId, ChargeChange) {
        let link = match self.by_handle.entry(name.file_handle) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => *entry.insert(LinkId(self.files.insert(LinkedFile {
                file_handle: name.file_handle,
                bytes:       name.bytes,
                link_count:  name.link_count,
                holders:     Vec::new(),
            }))),
        };
        let change = self.change(link, |file| {
            file.bytes = name.bytes;
            file.link_count = name.link_count;
        });
        (link, change)
    }

    /// One folder for each known name of the file `file_handle`.
    pub(super) fn holders(&self, file_handle: FileHandle) -> &[FolderId] {
        self.by_handle
            .get(&file_handle)
            .and_then(|link| self.files.get(link.0))
            .map_or(&[], |file| &file.holders)
    }

    /// Check for names outside the table after a folder scan.
    pub(super) fn has_unlisted_names(&self, handle: FileHandle) -> bool {
        self.by_handle
            .get(&handle)
            .and_then(|link| self.files.get(link.0))
            .is_some_and(|file| file.holders.len() < file.link_count as usize)
    }

    pub(super) fn outside_charges(&self) -> impl Iterator<Item = (FileHandle, FolderId, u64)> + '_ {
        self.files.iter().filter_map(|(_, file)| {
            if file.holders.len() >= file.link_count as usize {
                return None;
            }
            match file.charge() {
                Charge::Folder { folder, bytes } => Some((file.file_handle, folder, bytes)),
                Charge::Nobody => None,
            }
        })
    }

    /// Record one more name of `link` in `folder`.
    pub(super) fn hold(&mut self, link: LinkId, folder: FolderId) -> ChargeChange {
        self.change(link, |file| file.holders.push(folder))
    }

    /// Remove one name of `link` in `folder`. A file without a name leaves the
    /// table.
    pub(super) fn release(&mut self, link: LinkId, folder: FolderId) -> ChargeChange {
        let change = self.change(link, |file| {
            if let Some(name) = file.holders.iter().position(|&holder| holder == folder) {
                file.holders.remove(name);
            }
        });
        if self
            .files
            .get(link.0)
            .is_some_and(|file| file.holders.is_empty())
            && let Some(file) = self.files.remove(link.0)
        {
            self.by_handle.remove(&file.file_handle);
        }
        change
    }

    fn change(&mut self, link: LinkId, apply: impl FnOnce(&mut LinkedFile)) -> ChargeChange {
        let Some(file) = self.files.get_mut(link.0) else {
            return ChargeChange {
                before: Charge::Nobody,
                after:  Charge::Nobody,
            };
        };
        let before = file.charge();
        apply(file);
        ChargeChange {
            before,
            after: file.charge(),
        }
    }
}
