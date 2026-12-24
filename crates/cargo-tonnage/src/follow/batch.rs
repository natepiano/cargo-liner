//! The changes that wait for one drive thread.

use std::ffi::CString;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use thiserror::Error;

use crate::file_handle::FileHandle;

/// A change from one fanotify group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// The folder needs a read.
    Folder(FileHandle),
    DirectoryEntry(FileHandle),
    /// The folders with a name of this file may need a read.
    LinkedFile(FileHandle, Operation),
    Target(FileHandle, TargetChange),
    Lost(LostChanges),
}

/// How a name or its target changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Operation {
    Create,
    Delete,
    MoveFrom,
    MoveTo,
    Change,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EventName {
    Named(CString),
    Unnamed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TargetChange {
    pub(crate) operation: Operation,
    pub(crate) parent:    FileHandle,
    pub(crate) name:      EventName,
    pub(crate) kind:      TargetKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TargetKind {
    File,
    Directory,
}

#[derive(Debug, Default)]
pub(crate) struct TargetEvents {
    pub(crate) at_parent:      FxHashSet<TargetChange>,
    pub(crate) without_parent: FxHashSet<Operation>,
}

pub(crate) type ChangedTargets = FxHashMap<FileHandle, TargetEvents>;

/// Why the drive needs another walk.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub(crate) enum LostChanges {
    #[error("fanotify directory move has no target handle")]
    MissingMoveTarget,
    #[error("fanotify queue overflow")]
    QueueOverflow,
    #[error("malformed fanotify buffer: {0}")]
    MalformedBuffer(String),
}

/// Whether a directory name may have changed.
#[derive(Debug)]
pub(crate) enum DirectoryChanges {
    Stable,
    Entries(FxHashSet<FileHandle>),
}

/// The changes since the drive thread took its last batch.
#[derive(Debug)]
pub(crate) enum ChangeBatch {
    Empty,
    Pending {
        folders:            FxHashSet<FileHandle>,
        links:              FxHashSet<FileHandle>,
        link_count_changes: FxHashSet<FileHandle>,
        directories:        DirectoryChanges,
        targets:            ChangedTargets,
        fallback:           FxHashSet<FileHandle>,
    },
    Lost(LostChanges),
}

/// A batch that has at least one handle or a loss of changes.
pub(super) enum WaitingChanges {
    Pending(ChangedHandles),
    Lost(LostChanges),
}

impl From<Change> for WaitingChanges {
    fn from(change: Change) -> Self {
        let mut batch = Self::Pending(ChangedHandles {
            folders:            FxHashSet::default(),
            links:              FxHashSet::default(),
            link_count_changes: FxHashSet::default(),
            directories:        DirectoryChanges::Stable,
            targets:            FxHashMap::default(),
            fallback:           FxHashSet::default(),
        });
        batch.add(change);
        batch
    }
}

impl WaitingChanges {
    pub(super) fn add(&mut self, change: Change) {
        let Self::Pending(handles) = self else {
            return;
        };
        match change {
            Change::Folder(handle) => {
                handles.folders.insert(handle);
                handles.fallback.insert(handle);
            },
            Change::DirectoryEntry(handle) => {
                handles.folders.insert(handle);
                handles.fallback.insert(handle);
                handles.note_directory(handle);
            },
            Change::LinkedFile(handle, operation) => {
                handles.links.insert(handle);
                if operation == Operation::Change {
                    handles.link_count_changes.insert(handle);
                } else {
                    handles
                        .targets
                        .entry(handle)
                        .or_default()
                        .without_parent
                        .insert(operation);
                }
            },
            Change::Target(target, event) => {
                handles.folders.insert(event.parent);
                if event.kind == TargetKind::File {
                    handles.links.insert(target);
                } else if event.operation != Operation::Change {
                    handles.note_directory(event.parent);
                }
                handles
                    .targets
                    .entry(target)
                    .or_default()
                    .at_parent
                    .insert(event);
            },
            Change::Lost(cause) => *self = Self::Lost(cause),
        }
    }
}

impl From<WaitingChanges> for ChangeBatch {
    fn from(changes: WaitingChanges) -> Self {
        match changes {
            WaitingChanges::Pending(handles) => Self::Pending {
                folders:            handles.folders,
                links:              handles.links,
                link_count_changes: handles.link_count_changes,
                directories:        handles.directories,
                targets:            handles.targets,
                fallback:           handles.fallback,
            },
            WaitingChanges::Lost(cause) => Self::Lost(cause),
        }
    }
}

/// The handles of a batch that has changes.
pub(super) struct ChangedHandles {
    folders:            FxHashSet<FileHandle>,
    links:              FxHashSet<FileHandle>,
    link_count_changes: FxHashSet<FileHandle>,
    directories:        DirectoryChanges,
    targets:            ChangedTargets,
    fallback:           FxHashSet<FileHandle>,
}

impl ChangedHandles {
    fn note_directory(&mut self, handle: FileHandle) {
        match &mut self.directories {
            DirectoryChanges::Stable => {
                self.directories = DirectoryChanges::Entries(FxHashSet::from_iter([handle]));
            },
            DirectoryChanges::Entries(parents) => {
                parents.insert(handle);
            },
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::iter;

    use super::Change;
    use super::ChangeBatch;
    use super::LostChanges;
    use super::Operation;
    use super::WaitingChanges;
    use crate::file_handle::FileHandle;

    #[test]
    fn a_batch_keeps_one_handle_per_kind_until_it_loses_changes() {
        let handle = FileHandle::from_event(1, &[1]).expect("read a handle");
        let other = FileHandle::from_event(1, &[2]).expect("read a different handle");
        let mut batch = WaitingChanges::from(Change::Folder(handle));
        for _ in 0..2 {
            batch.add(Change::Folder(handle));
            batch.add(Change::LinkedFile(other, Operation::Change));
        }
        assert!(matches!(
            &batch,
            WaitingChanges::Pending(handles)
                if handles.folders == iter::once(handle).collect()
                    && handles.links == iter::once(other).collect()
                    && handles.link_count_changes == iter::once(other).collect()
        ));

        batch.add(Change::Lost(LostChanges::QueueOverflow));
        batch.add(Change::Folder(other));

        assert!(matches!(
            ChangeBatch::from(batch),
            ChangeBatch::Lost(LostChanges::QueueOverflow)
        ));
    }
}
