//! Keeps complete index samples while the tree reads their replacements.

use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use rustix::fs::Dev;

use super::worker::Reporter;
use crate::file_handle::FileHandle;
use crate::folder_tree::FolderRead;
use crate::folder_tree::FolderTree;
use crate::measure::Allocation;
use crate::output;
use crate::output::FolderSizes;
use crate::output::IndexFolder;
use crate::output::IndexProgress;
use crate::output::SizeSample;
use crate::output::UnixSeconds;

#[derive(Clone, Copy)]
pub(super) enum IndexRead<'a> {
    Walking,
    Drained { incomplete: &'a FxHashSet<PathBuf> },
}

struct CompleteSize {
    size:     SizeSample,
    excluded: Arc<[PathBuf]>,
}

pub(super) struct IndexSamples {
    device:   Dev,
    complete: FxHashMap<FileHandle, CompleteSize>,
}

impl IndexSamples {
    pub(super) fn new(device: Dev) -> Self {
        Self {
            device,
            complete: FxHashMap::default(),
        }
    }

    pub(super) fn report(
        &mut self,
        reporter: &Reporter,
        tree: &FolderTree,
        read: IndexRead<'_>,
    ) -> FolderSizes {
        let tracked = tree.tracked_sizes(reporter.depth);
        let mut folders = FolderSizes::unread(&reporter.mount);
        let mut previous = std::mem::take(&mut self.complete);
        let mut totals = FxHashMap::default();
        let excluded = reporter.excluded.as_slice();
        for entry in &tracked {
            let Ok(relative) = entry.path.strip_prefix(&reporter.mount) else {
                continue;
            };
            if excluded.iter().any(|child| relative.starts_with(child)) {
                continue;
            }
            let folder = IndexFolder {
                device: self.device,
                handle: entry.handle,
            };
            if let IndexRead::Drained { incomplete } = read
                && let FolderRead::ReadAt(at) = entry.read
                && !incomplete.contains(relative)
            {
                totals.insert(
                    entry.path.as_path(),
                    (folder, Allocation::from_bytes(entry.bytes), at),
                );
                continue;
            }
            let mut size = SizeSample::Unread;
            if let Some(last) = previous.remove(&entry.handle) {
                if output::same_boundaries(relative, &last.excluded, excluded) {
                    size = last.size.clone();
                }
                self.complete.insert(entry.handle, last);
            }
            folders.set_index(
                entry.path.clone(),
                size,
                folder,
                IndexProgress::AwaitingCompletion,
            );
        }
        if !totals.is_empty() {
            let excluded: Arc<[PathBuf]> = Arc::from(excluded);
            add_outside_charges(tree, &reporter.mount, &mut totals);
            for (path, (folder, total, at)) in totals {
                let size = SizeSample::with_time(total, at);
                self.complete.insert(
                    folder.handle,
                    CompleteSize {
                        size:     size.clone(),
                        excluded: Arc::clone(&excluded),
                    },
                );
                folders.set_index(path.to_path_buf(), size, folder, IndexProgress::Complete);
            }
        }
        folders
    }
}

fn add_outside_charges(
    tree: &FolderTree,
    root: &Path,
    totals: &mut FxHashMap<&Path, (IndexFolder, Allocation, UnixSeconds)>,
) {
    for (handle, path, bytes) in tree.outside_charges() {
        for parent in root.join(path).ancestors() {
            if let Some((_, total, _)) = totals.get_mut(parent) {
                total.preserve_charge(handle, bytes);
            }
        }
    }
}
