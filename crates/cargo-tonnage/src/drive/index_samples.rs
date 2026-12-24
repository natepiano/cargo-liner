//! Keeps complete index samples until the new subtree is ready.

use std::path::PathBuf;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use rustix::fs::Dev;

use super::Drive;
use super::index_root::IndexRoot;
use super::index_walk::IndexWalk;
use super::worker::Reporter;
use super::worker::Stopped;
use crate::file_handle::FileHandle;
#[cfg(test)]
use crate::index;
use crate::index::IndexReadTime;
use crate::output;
use crate::output::DriveState;
use crate::output::FolderSizes;
use crate::output::IndexFolder;
use crate::output::IndexProgress;
use crate::output::SizeSample;
use crate::roots;

#[derive(Clone, Copy)]
pub(super) enum IndexRead<'a> {
    Walking,
    Drained { incomplete: &'a FxHashSet<PathBuf> },
}

struct CompleteSize {
    size:     SizeSample,
    excluded: Arc<[PathBuf]>,
}

enum LastDrainedSamples {
    NotDrainedYet,
    Drained {
        folders:  FolderSizes,
        excluded: Arc<[PathBuf]>,
    },
}

pub(super) struct IndexSamples {
    device:   Dev,
    complete: FxHashMap<FileHandle, CompleteSize>,
    drained:  LastDrainedSamples,
}

impl IndexSamples {
    pub(super) fn new(device: Dev) -> Self {
        Self {
            device,
            complete: FxHashMap::default(),
            drained: LastDrainedSamples::NotDrainedYet,
        }
    }

    #[cfg(test)]
    pub(super) fn print_memory(&self) {
        let complete = index::map_bytes(&self.complete);
        if let LastDrainedSamples::Drained { folders, excluded } = &self.drained {
            let exclusions = size_of_val(excluded.as_ref())
                + excluded.iter().map(PathBuf::capacity).sum::<usize>();
            let (paths, charges) = folders.memory_bytes();
            println!(
                "complete_sample_table_bytes={complete} reporting_paths_min_bytes={paths} sample_link_tables_bytes={charges} sample_exclusions_bytes={exclusions}"
            );
        }
    }

    pub(super) fn report_failed_drain(
        &self,
        reporter: &Reporter,
        state: DriveState,
        drive: &Drive,
        walk: &IndexWalk,
    ) -> Result<(), Stopped> {
        match &self.drained {
            LastDrainedSamples::NotDrainedYet => {
                let mut folders = FolderSizes::unread_index(&reporter.mount);
                walk.record_refusals(drive, &mut folders);
                reporter.send(state, folders)
            },
            LastDrainedSamples::Drained { folders, excluded } => {
                let mut folders = folders.clone();
                walk.record_refusals(drive, &mut folders);
                reporter.send_with_exclusions(state, folders, excluded)
            },
        }
    }

    pub(super) fn report(
        &mut self,
        reporter: &Reporter,
        index: &IndexRoot,
        read: IndexRead<'_>,
    ) -> FolderSizes {
        let mut folders = FolderSizes::unread_index(&reporter.mount);
        let mut previous = std::mem::take(&mut self.complete);
        let excluded = reporter.excluded.as_slice();
        let boundaries: Arc<[PathBuf]> = Arc::from(excluded);
        for entry in index.tracked_sizes() {
            let relative = entry.path;
            if excluded.iter().any(|child| relative.starts_with(child)) {
                continue;
            }
            let path = roots::join_relative(&reporter.mount, relative);
            let folder = IndexFolder {
                device: self.device,
                handle: entry.handle,
            };
            if let IndexRead::Drained { incomplete } = read
                && let IndexReadTime::ReadAt(at) = entry.read
                && !incomplete.contains(relative)
            {
                let size = SizeSample::with_time(entry.allocation, at);
                self.complete.insert(
                    folder.handle,
                    CompleteSize {
                        size:     size.clone(),
                        excluded: Arc::clone(&boundaries),
                    },
                );
                folders.set_index(path, size, folder, IndexProgress::Complete);
                continue;
            }
            let mut size = SizeSample::Unread;
            if let Some(last) = previous.remove(&entry.handle) {
                if output::same_boundaries(relative, &last.excluded, excluded) {
                    size = last.size.clone();
                }
                self.complete.insert(entry.handle, last);
            }
            folders.set_index(path, size, folder, IndexProgress::AwaitingCompletion);
        }
        if matches!(read, IndexRead::Drained { .. }) {
            self.drained = LastDrainedSamples::Drained {
                folders:  folders.clone(),
                excluded: boundaries,
            };
        }
        folders
    }
}
