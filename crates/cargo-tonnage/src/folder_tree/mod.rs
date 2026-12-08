//! The folders of one drive, with their sizes.

mod arena;
mod link_table;

use std::collections::hash_map::Entry;
use std::ffi::OsStr;
use std::mem;
use std::path::Path;
use std::path::PathBuf;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;

use self::arena::Arena;
use self::arena::ArenaIndex;
use self::link_table::Charge;
use self::link_table::ChargeChange;
use self::link_table::LinkId;
use self::link_table::LinkTable;
use crate::file_handle::FileHandle;
use crate::folder_contents::FolderContents;
use crate::folder_contents::LinkedName;
use crate::folder_contents::Subfolder;
use crate::output::UnixSeconds;
use crate::roots::Depth;

/// A folder of a [`FolderTree`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct FolderId(ArenaIndex);

/// The number of a walk of the drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WalkNumber(u32);

/// The number of calls of [`FolderTree::drop_detached`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sweep(u32);

#[derive(Clone, Copy, Debug)]
enum LastScan {
    Never,
    In(WalkNumber),
}

/// The most recent read that contributed to this folder's size.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FolderRead {
    Unread,
    ReadAt(UnixSeconds),
}

/// The current tree entry for a tracked folder.
pub(crate) struct TrackedSize {
    pub(crate) path:   PathBuf,
    pub(crate) handle: FileHandle,
    pub(crate) bytes:  u64,
    pub(crate) read:   FolderRead,
}

#[derive(Clone, Copy, Debug)]
enum Place {
    Root,
    Under(FolderId),
    /// Its parent does not list it. It moved, and the new parent is not scanned
    /// yet, or it is deleted.
    Detached(Sweep),
}

struct Folder {
    name:         Box<OsStr>,
    place:        Place,
    file_handle:  FileHandle,
    last_scan:    LastScan,
    size_read:    FolderRead,
    /// The blocks of the folder and of each of its files with one name.
    own_bytes:    u64,
    /// The sorted inode numbers of the files with one name.
    single_names: Box<[u64]>,
    /// [`Self::own_bytes`], the hard-linked files that the folder carries, and
    /// [`Self::total_bytes`] of each child.
    total_bytes:  u64,
    children:     Vec<FolderId>,
    /// One [`LinkId`] for each name of a hard-linked file, in order.
    links:        Box<[LinkId]>,
}

/// Where a folder of a [`FolderTree`] is on the drive.
pub(crate) enum Location {
    /// `path` is relative to the root of the drive.
    Reachable {
        path:        PathBuf,
        file_handle: FileHandle,
    },
    /// The folder is below a folder that is in no other folder now.
    Detached,
    /// The folder is not in the tree.
    Gone,
}

/// Whether the tree knows a folder with a given handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FolderLookup {
    Known(FolderId),
    UnknownToTree,
}

/// Whether a sweep must check detached folders again.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DetachedFolders {
    None,
    AwaitingSweep,
}

/// Which work caused a folder read.
#[derive(Clone, Copy)]
pub(crate) enum ScanKind {
    FullWalk,
    Change,
}

/// The folders of one drive. Each size is current after each change.
pub(crate) struct FolderTree {
    folders:     Arena<Folder>,
    by_handle:   FxHashMap<FileHandle, FolderId>,
    root:        FolderId,
    link_table:  LinkTable,
    detached:    Vec<FolderId>,
    sweep:       Sweep,
    walk_number: WalkNumber,
}

impl FolderTree {
    /// A tree of one folder, the root of the drive at `mount`.
    pub(crate) fn new(mount: &Path, file_handle: FileHandle) -> Self {
        let mut folders = Arena::new();
        let root = FolderId(folders.insert(Folder {
            name: mount.as_os_str().into(),
            place: Place::Root,
            file_handle,
            last_scan: LastScan::Never,
            size_read: FolderRead::Unread,
            own_bytes: 0,
            total_bytes: 0,
            children: Vec::new(),
            links: Box::default(),
            single_names: Box::default(),
        }));
        Self {
            folders,
            by_handle: FxHashMap::from_iter([(file_handle, root)]),
            root,
            link_table: LinkTable::new(),
            detached: Vec::new(),
            sweep: Sweep(0),
            walk_number: WalkNumber(0),
        }
    }

    pub(crate) const fn root(&self) -> FolderId { self.root }

    /// The folder with `file_handle`, when the tree has it.
    pub(crate) fn find(&self, file_handle: FileHandle) -> FolderLookup {
        self.by_handle
            .get(&file_handle)
            .map_or(FolderLookup::UnknownToTree, |&id| FolderLookup::Known(id))
    }

    pub(crate) fn location(&self, id: FolderId) -> Location {
        let Some(folder) = self.folders.get(id.0) else {
            return Location::Gone;
        };
        let file_handle = folder.file_handle;
        let mut names = Vec::new();
        let mut current = folder;
        loop {
            match current.place {
                Place::Root => break,
                Place::Detached(_) => return Location::Detached,
                Place::Under(parent) => {
                    names.push(&*current.name);
                    let Some(parent) = self.folders.get(parent.0) else {
                        return Location::Gone;
                    };
                    current = parent;
                },
            }
        }
        Location::Reachable {
            path: names.iter().rev().collect(),
            file_handle,
        }
    }

    /// Make a scan of each folder due again.
    pub(crate) const fn start_walk(&mut self) { self.walk_number.0 += 1; }

    /// Make the folder `id` equal to `contents`, and give the folders whose scan
    /// is due.
    pub(crate) fn apply(
        &mut self,
        id: FolderId,
        contents: FolderContents,
        kind: ScanKind,
        at: UnixSeconds,
    ) -> Vec<FolderId> {
        let Some(folder) = self.folders.get_mut(id.0) else {
            return Vec::new();
        };
        folder.last_scan = LastScan::In(self.walk_number);
        folder.single_names = contents.single_names.into_boxed_slice();
        let before = mem::replace(&mut folder.own_bytes, contents.own_bytes);
        if before < contents.own_bytes {
            self.grow(id, contents.own_bytes - before);
        } else {
            self.shrink(id, before - contents.own_bytes);
        }
        self.apply_links(id, &contents.links, at);
        let mut due = self.apply_subfolders(id, contents.subfolders);
        if matches!(kind, ScanKind::Change) {
            due.extend(contents.links.iter().filter_map(|link| {
                if self.link_table.has_unlisted_names(link.file_handle) {
                    self.single_name_folder(link.inode)
                } else {
                    None
                }
            }));
        }
        self.note_size_read(id, at);
        due
    }

    fn note_size_read(&mut self, id: FolderId, at: UnixSeconds) {
        let mut next = id;
        while let Some(folder) = self.folders.get_mut(next.0) {
            folder.size_read = FolderRead::ReadAt(at);
            if let Place::Under(parent) = folder.place {
                next = parent;
            } else {
                break;
            }
        }
    }

    fn single_name_folder(&self, inode: u64) -> Option<FolderId> {
        self.folders.iter().find_map(|(index, folder)| {
            let id = FolderId(index);
            if folder.single_names.binary_search(&inode).is_ok()
                && matches!(self.location(id), Location::Reachable { .. })
            {
                Some(id)
            } else {
                None
            }
        })
    }

    /// The folders with a name of the hard-linked file `file_handle`, the one with
    /// the fewest hard-link names first.
    pub(crate) fn holders_of(&self, file_handle: FileHandle) -> Vec<FolderId> {
        let mut holders = self.link_table.holders(file_handle).to_vec();
        holders.sort_by_key(|&id| {
            let names = self
                .folders
                .get(id.0)
                .map_or(0, |folder| folder.links.len());
            (names, id)
        });
        holders.dedup();
        holders
    }

    /// Remove each folder that was detached before the previous call and is
    /// still detached.
    ///
    /// The two halves of a move can be in different batches of changes, so a
    /// detached folder lives through one complete batch.
    pub(crate) fn drop_detached(&mut self) -> DetachedFolders {
        self.sweep.0 += 1;
        for id in mem::take(&mut self.detached) {
            let Some(folder) = self.folders.get(id.0) else {
                continue;
            };
            let Place::Detached(sweep) = folder.place else {
                continue;
            };
            if sweep.0 + 1 < self.sweep.0 {
                self.remove(id);
            } else {
                self.detached.push(id);
            }
        }
        if self.detached.is_empty() {
            DetachedFolders::None
        } else {
            DetachedFolders::AwaitingSweep
        }
    }

    /// Read the current sizes to the configured depth without visiting deeper folders.
    pub(crate) fn tracked_sizes(&self, depth: Depth) -> Vec<TrackedSize> {
        self.selected_sizes(|path, _| depth.tracks(path))
    }

    /// The charged path of each linked inode that has a name outside this tree.
    pub(crate) fn outside_charges(&self) -> impl Iterator<Item = (FileHandle, PathBuf, u64)> + '_ {
        self.link_table
            .outside_charges()
            .filter_map(|(handle, holder, bytes)| match self.location(holder) {
                Location::Reachable { path, .. } => Some((handle, path, bytes)),
                Location::Detached | Location::Gone => None,
            })
    }

    #[cfg(test)]
    /// Each folder of `keep_bytes` or more with its size, and always the root.
    pub(crate) fn folders_of(&self, keep_bytes: u64) -> Vec<(PathBuf, u64)> {
        self.selected_sizes(|_, bytes| bytes >= keep_bytes)
            .into_iter()
            .map(|entry| (entry.path, entry.bytes))
            .collect()
    }

    fn selected_sizes(&self, keep: impl Fn(&Path, u64) -> bool) -> Vec<TrackedSize> {
        let mut kept = Vec::new();
        let mut pending = vec![(self.root, PathBuf::new())];
        while let Some((id, parent)) = pending.pop() {
            let Some(folder) = self.folders.get(id.0) else {
                continue;
            };
            let path = parent.join(&*folder.name);
            if id != self.root {
                let root = self
                    .folders
                    .get(self.root.0)
                    .map(|folder| Path::new(&folder.name));
                if let Some(root) = root
                    && let Ok(relative) = path.strip_prefix(root)
                    && !keep(relative, folder.total_bytes)
                {
                    continue;
                }
            }
            for &child in &folder.children {
                pending.push((child, path.clone()));
            }
            kept.push(TrackedSize {
                path,
                handle: folder.file_handle,
                bytes: folder.total_bytes,
                read: folder.size_read,
            });
        }
        kept
    }

    fn apply_links(&mut self, id: FolderId, names: &[LinkedName], at: UnixSeconds) {
        let mut links = Vec::with_capacity(names.len());
        for name in names {
            let (link, change) = self.link_table.read(name);
            self.settle(&change, at);
            links.push(link);
        }
        links.sort_unstable();
        let links = links.into_boxed_slice();
        let Some(folder) = self.folders.get_mut(id.0) else {
            return;
        };
        let before = mem::replace(&mut folder.links, links.clone());
        for link in missing_from(&before, &links) {
            let change = self.link_table.hold(link, id);
            self.settle(&change, at);
        }
        for link in missing_from(&links, &before) {
            let change = self.link_table.release(link, id);
            self.settle(&change, at);
        }
    }

    fn apply_subfolders(&mut self, id: FolderId, subfolders: Vec<Subfolder>) -> Vec<FolderId> {
        let Some(folder) = self.folders.get_mut(id.0) else {
            return Vec::new();
        };
        let mut unlisted: FxHashSet<FolderId> =
            mem::take(&mut folder.children).into_iter().collect();
        let mut due = Vec::new();
        for subfolder in subfolders {
            let child = self.find_or_insert(&subfolder);
            if unlisted.remove(&child) {
                self.push_child(id, child);
            } else {
                due.extend(self.move_under(child, id));
            }
            let Some(folder) = self.folders.get_mut(child.0) else {
                continue;
            };
            if folder.name != subfolder.name {
                folder.name = subfolder.name;
            }
            match folder.last_scan {
                LastScan::In(walk_number) if walk_number == self.walk_number => {},
                LastScan::In(_) | LastScan::Never => due.push(child),
            }
        }
        for child in unlisted {
            self.detach(child);
        }
        due
    }

    /// The folder of `subfolder`. A folder that the tree did not have is in no
    /// other folder yet.
    fn find_or_insert(&mut self, subfolder: &Subfolder) -> FolderId {
        match self.by_handle.entry(subfolder.file_handle) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                let id = FolderId(self.folders.insert(Folder {
                    name:         subfolder.name.clone(),
                    place:        Place::Detached(self.sweep),
                    file_handle:  subfolder.file_handle,
                    last_scan:    LastScan::Never,
                    size_read:    FolderRead::Unread,
                    own_bytes:    0,
                    total_bytes:  0,
                    children:     Vec::new(),
                    links:        Box::default(),
                    single_names: Box::default(),
                }));
                *entry.insert(id)
            },
        }
    }

    /// Put `child` with its subtree in `parent`, and give the folders whose scan
    /// becomes due.
    fn move_under(&mut self, child: FolderId, parent: FolderId) -> Vec<FolderId> {
        match self.folders.get(child.0).map(|folder| folder.place) {
            Some(Place::Under(current)) if current == parent => return Vec::new(),
            Some(Place::Under(_) | Place::Detached(_)) if child != parent => {},
            Some(Place::Root | Place::Under(_) | Place::Detached(_)) | None => return Vec::new(),
        }
        let due = self.break_cycle(child, parent);
        let bytes = self.leave_parent(child);
        if let Some(folder) = self.folders.get_mut(child.0) {
            folder.place = Place::Under(parent);
        }
        self.push_child(parent, child);
        self.grow(parent, bytes);
        due
    }

    /// When the tree has `lower` below `upper`, cut the two apart, because the
    /// drive has `upper` in `lower` now. One folder between them moved, and its
    /// scan is not done yet, so the scan of each of them is due.
    fn break_cycle(&mut self, upper: FolderId, lower: FolderId) -> Vec<FolderId> {
        let mut between = Vec::new();
        let mut current = lower;
        loop {
            match self.folders.get(current.0).map(|folder| folder.place) {
                Some(Place::Under(parent)) => {
                    between.push(parent);
                    if parent == upper {
                        break;
                    }
                    current = parent;
                },
                Some(Place::Root | Place::Detached(_)) | None => return Vec::new(),
            }
        }
        self.detach(current);
        for id in &between {
            if let Some(folder) = self.folders.get_mut(id.0) {
                folder.last_scan = LastScan::Never;
            }
        }
        between
    }

    fn detach(&mut self, id: FolderId) {
        self.leave_parent(id);
        if let Some(folder) = self.folders.get_mut(id.0) {
            folder.place = Place::Detached(self.sweep);
            self.detached.push(id);
        }
    }

    /// Take the folder `id` and its bytes out of its parent, and give the bytes.
    fn leave_parent(&mut self, id: FolderId) -> u64 {
        let Some(folder) = self.folders.get(id.0) else {
            return 0;
        };
        let bytes = folder.total_bytes;
        if let Place::Under(parent) = folder.place {
            if let Some(parent) = self.folders.get_mut(parent.0)
                && let Some(child) = parent.children.iter().position(|&child| child == id)
            {
                parent.children.swap_remove(child);
            }
            self.shrink(parent, bytes);
        }
        bytes
    }

    fn push_child(&mut self, parent: FolderId, child: FolderId) {
        if let Some(folder) = self.folders.get_mut(parent.0) {
            folder.children.push(child);
        }
    }

    /// Remove the folder `id` with its subtree and its hard-link names.
    fn remove(&mut self, id: FolderId) {
        let at = UnixSeconds::now();
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            let Some(folder) = self.folders.remove(id.0) else {
                continue;
            };
            self.by_handle.remove(&folder.file_handle);
            for &link in &folder.links {
                let change = self.link_table.release(link, id);
                self.settle(&change, at);
            }
            pending.extend(folder.children);
        }
    }

    fn settle(&mut self, change: &ChargeChange, at: UnixSeconds) {
        if change.before == change.after {
            return;
        }
        if let Charge::Folder { folder, bytes } = change.before {
            self.shrink(folder, bytes);
            if bytes != 0 {
                self.note_size_read(folder, at);
            }
        }
        if let Charge::Folder { folder, bytes } = change.after {
            self.grow(folder, bytes);
            if bytes != 0 {
                self.note_size_read(folder, at);
            }
        }
    }

    fn grow(&mut self, id: FolderId, bytes: u64) {
        self.for_each_ancestor(id, bytes, |total, bytes| *total += bytes);
    }

    fn shrink(&mut self, id: FolderId, bytes: u64) {
        self.for_each_ancestor(id, bytes, |total, bytes| *total -= bytes);
    }

    fn for_each_ancestor(&mut self, id: FolderId, bytes: u64, change: fn(&mut u64, u64)) {
        if bytes == 0 {
            return;
        }
        let mut current = id;
        while let Some(folder) = self.folders.get_mut(current.0) {
            change(&mut folder.total_bytes, bytes);
            match folder.place {
                Place::Under(parent) => current = parent,
                Place::Root | Place::Detached(_) => return,
            }
        }
    }
}

/// The links of `wanted` that are not in `known`. Both are in order.
fn missing_from(known: &[LinkId], wanted: &[LinkId]) -> Vec<LinkId> {
    let mut known = known.iter().peekable();
    wanted
        .iter()
        .filter(|&link| {
            while known.next_if(|&other| other < link).is_some() {}
            known.next_if_eq(&link).is_none()
        })
        .copied()
        .collect()
}
