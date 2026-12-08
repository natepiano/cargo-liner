//! The changes that wait for one drive thread.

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
    LinkedFile(FileHandle),
    Lost(LostChanges),
}

/// Why the drive needs another walk.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub(crate) enum LostChanges {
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
        folders:     FxHashSet<FileHandle>,
        links:       FxHashSet<FileHandle>,
        directories: DirectoryChanges,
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
        match change {
            Change::Folder(handle) | Change::DirectoryEntry(handle) => {
                Self::Pending(ChangedHandles {
                    folders:     FxHashSet::from_iter([handle]),
                    links:       FxHashSet::default(),
                    directories: if matches!(change, Change::DirectoryEntry(_)) {
                        DirectoryChanges::Entries(FxHashSet::from_iter([handle]))
                    } else {
                        DirectoryChanges::Stable
                    },
                })
            },
            Change::LinkedFile(handle) => Self::Pending(ChangedHandles {
                folders:     FxHashSet::default(),
                links:       FxHashSet::from_iter([handle]),
                directories: DirectoryChanges::Stable,
            }),
            Change::Lost(cause) => Self::Lost(cause),
        }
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
            },
            Change::DirectoryEntry(handle) => {
                handles.folders.insert(handle);
                match &mut handles.directories {
                    DirectoryChanges::Stable => {
                        handles.directories =
                            DirectoryChanges::Entries(FxHashSet::from_iter([handle]));
                    },
                    DirectoryChanges::Entries(parents) => {
                        parents.insert(handle);
                    },
                }
            },
            Change::LinkedFile(handle) => {
                handles.links.insert(handle);
            },
            Change::Lost(cause) => *self = Self::Lost(cause),
        }
    }
}

impl From<WaitingChanges> for ChangeBatch {
    fn from(changes: WaitingChanges) -> Self {
        match changes {
            WaitingChanges::Pending(handles) => Self::Pending {
                folders:     handles.folders,
                links:       handles.links,
                directories: handles.directories,
            },
            WaitingChanges::Lost(cause) => Self::Lost(cause),
        }
    }
}

/// The handles of a batch that has changes.
pub(super) struct ChangedHandles {
    folders:     FxHashSet<FileHandle>,
    links:       FxHashSet<FileHandle>,
    directories: DirectoryChanges,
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
    use super::WaitingChanges;
    use crate::file_handle::FileHandle;

    #[test]
    fn a_batch_keeps_one_handle_per_kind_until_it_loses_changes() {
        let handle = FileHandle::from_event(1, &[1]).expect("read a handle");
        let other = FileHandle::from_event(1, &[2]).expect("read a different handle");
        let mut batch = WaitingChanges::from(Change::Folder(handle));
        for _ in 0..2 {
            batch.add(Change::Folder(handle));
            batch.add(Change::LinkedFile(other));
        }
        assert!(matches!(
            &batch,
            WaitingChanges::Pending(handles)
                if handles.folders == iter::once(handle).collect()
                    && handles.links == iter::once(other).collect()
        ));

        batch.add(Change::Lost(LostChanges::QueueOverflow));
        batch.add(Change::Folder(other));

        assert!(matches!(
            ChangeBatch::from(batch),
            ChangeBatch::Lost(LostChanges::QueueOverflow)
        ));
    }
}
