//! Applies a settled batch to an index root.

use std::ffi::CStr;
use std::io;
use std::io::Error;
use std::os::fd::AsFd;
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::path::PathBuf;

use rustc_hash::FxHashSet;
use rustix::fs::Dev;
use rustix::io::Errno;

use super::Drive;
use super::index_root::IndexRoot;
use super::index_walk;
use super::index_walk::DirectoryRead;
use super::index_walk::IndexWalk;
use super::index_walk::NameLookup;
use crate::file_handle::FileHandle;
use crate::file_handle::InodeIdentity;
use crate::folder_contents;
use crate::folder_contents::IndexedEntry;
use crate::follow::ChangedTargets;
use crate::follow::EventName;
use crate::follow::Operation;
use crate::follow::TargetChange;
use crate::follow::TargetEvents;
use crate::follow::TargetKind;
use crate::index::DirectoryId;
use crate::index::IndexLookup;
use crate::output::UnixSeconds;

#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateKind {
    Allocation,
    Topology,
}

enum TargetRead {
    Found(IndexedEntry),
    HandleOpenRefused(Error),
}

enum NameEvidence {
    SurvivingName(IndexedEntry),
    RemovalObserved,
    Unconfirmed(Error),
}

impl NameEvidence {
    fn from_refused_open(error: Error, indexed_links: u32, events: Option<&TargetEvents>) -> Self {
        if indexed_links == 1
            && events.is_some_and(|events| {
                let operations = events
                    .at_parent
                    .iter()
                    .map(|event| event.operation)
                    .chain(events.without_parent.iter().copied());
                let mut deleted = false;
                for operation in operations {
                    match operation {
                        Operation::Delete => deleted = true,
                        Operation::Change => (),
                        Operation::Create | Operation::MoveFrom | Operation::MoveTo => {
                            return false;
                        },
                    }
                }
                deleted
            })
        {
            Self::RemovalObserved
        } else {
            Self::Unconfirmed(error)
        }
    }
}

impl UpdateKind {
    fn of(events: &FxHashSet<TargetChange>) -> Self {
        if events
            .iter()
            .any(|event| event.operation != Operation::Change)
        {
            Self::Topology
        } else {
            Self::Allocation
        }
    }
}

pub(super) fn apply(
    index: &mut IndexRoot,
    drive: &Drive,
    walk: &mut IndexWalk,
    mut targets: ChangedTargets,
    fallback: FxHashSet<FileHandle>,
    links: FxHashSet<FileHandle>,
) -> io::Result<()> {
    let at = UnixSeconds::now();
    let mut directories = Vec::new();
    for (&target, events) in &targets {
        let events = &events.at_parent;
        if events
            .iter()
            .any(|event| event.kind == TargetKind::Directory)
        {
            directories.push((index_walk::directory_path(drive, target)?, target, events));
        }
    }
    // Read ancestors before descendants whose parents are also new.
    directories.sort_unstable_by_key(|(path, _, _)| match path {
        IndexLookup::Found(path) => path.components().count() + 1,
        IndexLookup::Stale | IndexLookup::Outside => 0,
    });
    let mut parents = FxHashSet::default();
    for (path, target, events) in directories {
        let kind = UpdateKind::of(events);
        update_directory(index, drive, walk, target, path, kind, at)?;
        if kind == UpdateKind::Topology {
            parents.extend(events.iter().map(|event| event.parent));
        }
    }
    for target in links {
        let events = targets.remove(&target);
        update_file(index, drive, target, events.as_ref(), at)?;
        if let Some(events) = events {
            parents.extend(events.at_parent.iter().filter_map(|event| {
                (event.operation != Operation::Change).then_some(event.parent)
            }));
        }
    }
    for handle in parents {
        if let IndexLookup::Found(id) = index.files.lookup_directory(handle)
            && let IndexLookup::Found(path) = index_walk::directory_path(drive, handle)?
        {
            match drive.open_folder(&path) {
                Ok(folder) => {
                    let current = IndexedEntry::open(folder.as_fd())?;
                    if current.handle == handle {
                        index.files.refresh_directory(id, current.blocks, at)?;
                    }
                },
                Err(error) => remember_error(walk, index, drive, path, id, error.into()),
            }
        }
    }
    let mut legacy = Vec::new();
    for handle in fallback {
        if let IndexLookup::Found(path) = index_walk::directory_path(drive, handle)? {
            legacy.push((path, handle));
        }
    }
    legacy.sort_unstable_by_key(|(path, _)| path.components().count());
    for (path, handle) in legacy {
        reconcile_directory(index, drive, walk, handle, &path, at)?;
    }
    walk.retry_failures();
    walk.finish(index, drive);
    Ok(())
}

fn update_directory(
    index: &mut IndexRoot,
    drive: &Drive,
    walk: &mut IndexWalk,
    target: FileHandle,
    path: IndexLookup<PathBuf>,
    kind: UpdateKind,
    at: UnixSeconds,
) -> io::Result<()> {
    let old_paths = index.paths_for(target);
    match path {
        IndexLookup::Found(path) => {
            let parent = match path.parent() {
                Some(path) => match index
                    .files
                    .lookup_directory(FileHandle::of_open(drive.open_folder(path)?.as_fd())?)
                {
                    IndexLookup::Found(parent) => parent,
                    IndexLookup::Stale | IndexLookup::Outside => return Ok(()),
                },
                None => DirectoryId::ROOT,
            };
            for old in old_paths {
                if old != path {
                    index.forget_paths(&old);
                }
            }
            if kind == UpdateKind::Topology {
                let mut subtree = IndexWalk::default();
                subtree.pending.push(DirectoryRead {
                    path,
                    handle: target,
                    parent: index.files.directory_handle(parent),
                });
                subtree.finish(index, drive);
                walk.merge_failures(subtree);
            } else if let IndexLookup::Found(id) = index.files.lookup_directory(target) {
                match drive.open_folder(&path) {
                    Ok(folder) => index.files.refresh_directory(
                        id,
                        IndexedEntry::open(folder.as_fd())?.blocks,
                        at,
                    )?,
                    Err(error) => remember_error(walk, index, drive, path, id, error.into()),
                }
            }
        },
        IndexLookup::Outside | IndexLookup::Stale => {
            if let IndexLookup::Found(id) = index.files.lookup_directory(target) {
                retire_directory(index, drive, id, &path, at)?;
            }
        },
    }
    Ok(())
}

fn entry_by_handle(drive: &Drive, handle: FileHandle) -> io::Result<TargetRead> {
    let mount = super::open_named_root(drive.path())?;
    if rustix::fs::fstat(&mount)?.st_dev != rustix::fs::fstat(&drive.folder)?.st_dev {
        return Err(io::Error::other("the index filesystem changed"));
    }
    let file = match handle.open_entry(mount.as_fd()) {
        Ok(file) => file,
        Err(error) if Errno::from_io_error(&error) == Some(Errno::PERM) => {
            return Ok(TargetRead::HandleOpenRefused(error));
        },
        Err(error) => return Err(error),
    };
    IndexedEntry::open(file.as_fd()).map(TargetRead::Found)
}

fn update_file(
    index: &mut IndexRoot,
    drive: &Drive,
    target: FileHandle,
    events: Option<&TargetEvents>,
    at: UnixSeconds,
) -> io::Result<()> {
    let inode = target.inode()?;
    let mut holders = index.files.holders(inode);
    let old = holders.clone();
    let mut named = FxHashSet::default();
    let mut entry = None;
    let mut kind = events.map_or(UpdateKind::Allocation, |events| {
        UpdateKind::of(&events.at_parent)
    });
    if let Some(events) = events {
        for event in &events.at_parent {
            if let EventName::Named(name) = &event.name
                && let IndexLookup::Found(parent) = index.files.lookup_directory(event.parent)
            {
                let candidate = named_entry(drive, event.parent, name, target)?;
                if let IndexLookup::Found(found) = candidate {
                    named.insert(parent);
                    entry = Some(found);
                }
            }
        }
    }
    if old.is_empty() && named.is_empty() {
        return Ok(());
    }
    if entry.is_none() {
        #[cfg(test)]
        if drive.uses_fixture_paths() {
            return keep_names(
                index,
                drive,
                inode,
                holders,
                NameEvidence::RemovalObserved,
                at,
            );
        }
        match resolve_target(drive, target, events) {
            Ok(TargetRead::Found(found)) if found.links == 0 => {
                index.files.remove(inode, at);
                return Ok(());
            },
            Ok(TargetRead::Found(found)) => {
                if index.files.link_count(inode) != found.links {
                    kind = UpdateKind::Topology;
                }
                entry = Some(found);
            },
            Ok(TargetRead::HandleOpenRefused(error)) => {
                let evidence =
                    NameEvidence::from_refused_open(error, index.files.link_count(inode), events);
                return keep_names(index, drive, inode, holders, evidence, at);
            },
            Err(error) if index_walk::disappeared(&error) => {
                index.files.remove(inode, at);
                return Ok(());
            },
            Err(error) => return Err(error),
        }
    }
    if kind == UpdateKind::Topology {
        holders.clear();
        for parent in old.difference(&named).copied() {
            match index_walk::find_name(drive, index, parent, inode) {
                Ok(NameLookup::Found(found)) => {
                    holders.insert(parent);
                    entry = Some(found);
                },
                Ok(
                    NameLookup::StaleParent | NameLookup::OutsideParent | NameLookup::NotPresent,
                ) => (),
                Err(error) if index_walk::disappeared(&error) => (),
                Err(error) => return Err(error),
            }
        }
    }
    holders.extend(named);
    if let Some(found) = entry {
        index
            .files
            .reconcile_names(target, found.blocks, found.links, holders, at)?;
    } else {
        index.files.remove(inode, at);
    }
    Ok(())
}

/// A named event can give access to a known inode when the kernel refuses
/// opening the inode handle without a name.
fn resolve_target(
    drive: &Drive,
    target: FileHandle,
    events: Option<&TargetEvents>,
) -> io::Result<TargetRead> {
    let refused = match entry_by_handle(drive, target)? {
        found @ TargetRead::Found(_) => return Ok(found),
        TargetRead::HandleOpenRefused(error) => error,
    };
    let device = rustix::fs::fstat(&drive.folder)?.st_dev;
    for event in events.into_iter().flat_map(|events| &events.at_parent) {
        if let EventName::Named(name) = &event.name {
            match external_name(drive, event.parent, name, target, device) {
                Ok(IndexLookup::Found(entry)) => return Ok(TargetRead::Found(entry)),
                Ok(IndexLookup::Stale | IndexLookup::Outside) => (),
                Err(error) if index_walk::disappeared(&error) => (),
                Err(error) => return Err(error),
            }
        }
    }
    Ok(TargetRead::HandleOpenRefused(refused))
}

fn external_name(
    drive: &Drive,
    parent: FileHandle,
    name: &CStr,
    target: FileHandle,
    device: Dev,
) -> io::Result<IndexLookup<IndexedEntry>> {
    let path = drive.live_path(device, parent)?;
    let folder = super::open_named_root(&path)?;
    if rustix::fs::fstat(&folder)?.st_dev != device {
        return Ok(IndexLookup::Outside);
    }
    read_named_target(folder.as_fd(), parent, name, target)
}

fn named_entry(
    drive: &Drive,
    parent: FileHandle,
    name: &CStr,
    target: FileHandle,
) -> io::Result<IndexLookup<IndexedEntry>> {
    let path = match index_walk::directory_path(drive, parent)? {
        IndexLookup::Found(path) => path,
        IndexLookup::Stale => return Ok(IndexLookup::Stale),
        IndexLookup::Outside => return Ok(IndexLookup::Outside),
    };
    let lookup = (|| {
        let folder = drive.open_folder(&path)?;
        read_named_target(folder.as_fd(), parent, name, target)
    })();
    match lookup {
        Err(error) if index_walk::disappeared(&error) => Ok(IndexLookup::Stale),
        other => other,
    }
}

fn read_named_target(
    folder: BorrowedFd<'_>,
    parent: FileHandle,
    name: &CStr,
    target: FileHandle,
) -> io::Result<IndexLookup<IndexedEntry>> {
    if FileHandle::of_open(folder)? != parent {
        return Ok(IndexLookup::Stale);
    }
    let entry = folder_contents::index_name(folder, name)?;
    if entry.handle == target {
        Ok(IndexLookup::Found(entry))
    } else {
        Ok(IndexLookup::Stale)
    }
}

fn reconcile_directory(
    index: &mut IndexRoot,
    drive: &Drive,
    walk: &mut IndexWalk,
    handle: FileHandle,
    path: &Path,
    at: UnixSeconds,
) -> io::Result<()> {
    let IndexLookup::Found(directory) = index.files.lookup_directory(handle) else {
        return Ok(());
    };
    let existing = index.files.directory_inodes(directory);
    let children = index.files.child_directories(directory);
    let folder = match drive.open_folder(path) {
        Ok(folder) => folder,
        Err(error) => {
            remember_error(
                walk,
                index,
                drive,
                path.to_path_buf(),
                directory,
                error.into(),
            );
            return Ok(());
        },
    };
    let own = IndexedEntry::open(folder.as_fd())?;
    if own.handle != handle {
        return Ok(());
    }
    index.files.refresh_directory(directory, own.blocks, at)?;
    let mut current = FxHashSet::default();
    let next = folder_contents::index_entries(folder.as_fd(), |file| {
        current.insert(file.handle.inode()?);
        index
            .files
            .record_name(file.handle, file.blocks, file.links, directory, at)
    })?;
    drop(folder);
    for inode in existing {
        if !current.contains(&inode) {
            remove_name(index, drive, inode, directory, at)?;
        }
    }
    let mut tracked = FxHashSet::default();
    let mut found = FxHashSet::default();
    for child in next {
        let path = path.join(&*child.name);
        if drive.owns(&path) {
            tracked.insert(PathBuf::from(&*child.name));
            found.insert(child.file_handle);
            let seen = index.paths_for(child.file_handle);
            match index.files.lookup_directory(child.file_handle) {
                IndexLookup::Found(id)
                    if index.files.directory_parent(id) == directory
                        && (seen.is_empty() || seen.contains(&path)) => {},
                _ => {
                    update_directory(
                        index,
                        drive,
                        walk,
                        child.file_handle,
                        IndexLookup::Found(path),
                        UpdateKind::Topology,
                        at,
                    )?;
                },
            }
        }
    }
    for id in children {
        let child = index.files.directory_handle(id);
        if !found.contains(&child) {
            let path = index_walk::directory_path(drive, child)?;
            if matches!(path, IndexLookup::Found(_)) {
                update_directory(index, drive, walk, child, path, UpdateKind::Topology, at)?;
            } else {
                // The new entry can reuse the inode number. Retire the old slot by ID.
                retire_directory(index, drive, id, &path, at)?;
            }
        }
    }
    index.reconcile_paths(path, &tracked);
    index.files.finish_read(directory, at);
    Ok(())
}

fn remember_error(
    walk: &mut IndexWalk,
    index: &IndexRoot,
    drive: &Drive,
    path: PathBuf,
    directory: DirectoryId,
    error: Error,
) {
    let handle = index.files.directory_handle(directory);
    let parent = index
        .files
        .directory_handle(index.files.directory_parent(directory));
    walk.remember_error(
        drive,
        DirectoryRead {
            path,
            handle,
            parent,
        },
        error,
    );
}

fn remove_name(
    index: &mut IndexRoot,
    drive: &Drive,
    inode: InodeIdentity,
    removed: DirectoryId,
    at: UnixSeconds,
) -> io::Result<()> {
    let mut remaining = index.files.holders(inode);
    remaining.remove(&removed);
    keep_names(
        index,
        drive,
        inode,
        remaining,
        NameEvidence::RemovalObserved,
        at,
    )
}

fn keep_names(
    index: &mut IndexRoot,
    drive: &Drive,
    inode: InodeIdentity,
    remaining: FxHashSet<DirectoryId>,
    mut evidence: NameEvidence,
    at: UnixSeconds,
) -> io::Result<()> {
    let mut checked = FxHashSet::default();
    for parent in remaining {
        match index_walk::find_name(drive, index, parent, inode) {
            Ok(NameLookup::Found(found)) => {
                evidence = NameEvidence::SurvivingName(found);
                checked.insert(parent);
            },
            Ok(NameLookup::StaleParent | NameLookup::OutsideParent | NameLookup::NotPresent) => (),
            Err(error) if index_walk::disappeared(&error) => (),
            Err(error) => {
                return Err(match evidence {
                    NameEvidence::Unconfirmed(refused) => refused,
                    _ => error,
                });
            },
        }
    }
    match evidence {
        NameEvidence::SurvivingName(found) => {
            index
                .files
                .reconcile_names(found.handle, found.blocks, found.links, checked, at)?;
        },
        NameEvidence::RemovalObserved => index.files.remove(inode, at),
        NameEvidence::Unconfirmed(error) => return Err(error),
    }
    Ok(())
}

fn retire_directory(
    index: &mut IndexRoot,
    drive: &Drive,
    id: DirectoryId,
    path: &IndexLookup<PathBuf>,
    at: UnixSeconds,
) -> io::Result<()> {
    if id == DirectoryId::ROOT {
        return Ok(());
    }
    let target = index.files.directory_handle(id);
    if matches!(path, IndexLookup::Outside) {
        let device = rustix::fs::fstat(&drive.folder)?.st_dev;
        let path = drive.live_path(device, target)?;
        remove_moved_names(index, &path, target, at)?;
    }
    remove_subtree(index, drive, id, at)?;
    Ok(())
}

fn remove_subtree(
    index: &mut IndexRoot,
    drive: &Drive,
    root: DirectoryId,
    at: UnixSeconds,
) -> io::Result<()> {
    let dirs = index.files.subtree(root);
    let retired: FxHashSet<_> = dirs.iter().copied().collect();
    for inode in index.files.subtree_files(&retired) {
        let mut remaining = index.files.holders(inode);
        remaining.retain(|id| !retired.contains(id));
        keep_names(
            index,
            drive,
            inode,
            remaining,
            NameEvidence::RemovalObserved,
            at,
        )?;
    }
    let handles = dirs
        .iter()
        .map(|&id| index.files.directory_handle(id))
        .collect();
    index.retire_paths(&handles);
    for directory in dirs.into_iter().rev() {
        index.files.retire_directory(directory, at)?;
    }
    Ok(())
}

fn remove_moved_names(
    index: &mut IndexRoot,
    path: &Path,
    target: FileHandle,
    at: UnixSeconds,
) -> io::Result<()> {
    let drive = Drive::folder(path)?;
    if drive.root_handle()? != target {
        return Ok(());
    }
    let mut pending = vec![PathBuf::new()];
    while let Some(path) = pending.pop() {
        let folder = drive.open_folder(&path)?;
        let children = folder_contents::index_entries(folder.as_fd(), |entry| {
            if entry.links == 1 {
                index.files.remove(entry.handle.inode()?, at);
            }
            Ok(())
        })?;
        pending.extend(children.into_iter().map(|child| path.join(&*child.name)));
    }
    Ok(())
}
