//! Size samples for the tracked folders of a root.

use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use rustix::fs::Dev;
use serde::Serialize;
use serde::Serializer;

use super::UnixSeconds;
use crate::file_handle::FileHandle;
use crate::measure::Allocation;
use crate::roots;

/// An allocated size and the time of its measure.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SizeSample {
    #[default]
    Unread,
    Measured {
        allocation: Arc<Allocation>,
        at:         UnixSeconds,
    },
}

impl SizeSample {
    pub(crate) fn measured(allocation: Allocation) -> Self {
        Self::with_time(allocation, UnixSeconds::now())
    }

    #[cfg(test)]
    pub(crate) fn indexed(bytes: u64, at: UnixSeconds) -> Self {
        Self::with_time(Allocation::from_bytes(bytes), at)
    }

    pub(crate) fn with_time(allocation: Allocation, at: UnixSeconds) -> Self {
        Self::Measured {
            allocation: Arc::new(allocation),
            at,
        }
    }

    pub(crate) fn bytes(&self) -> u64 {
        match self {
            Self::Unread => 0,
            Self::Measured { allocation, .. } => allocation.bytes(),
        }
    }

    pub(crate) fn include(&mut self, child: &Self) {
        if let Self::Measured {
            allocation: added,
            at: child_time,
        } = child
        {
            match self {
                Self::Unread => *self = child.clone(),
                Self::Measured { allocation, at } => {
                    Arc::make_mut(allocation).include(added);
                    *at = (*at).max(*child_time);
                },
            }
        }
    }
}

impl Serialize for SizeSample {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct FolderRecord {
            bytes:       u64,
            measured_at: Option<UnixSeconds>,
        }
        let measured_at = match self {
            Self::Unread => None,
            Self::Measured { at, .. } => Some(*at),
        };
        FolderRecord {
            bytes: self.bytes(),
            measured_at,
        }
        .serialize(serializer)
    }
}

/// The root folder and the sizes of its tracked descendants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FolderSizes {
    root:    PathBuf,
    samples: BTreeMap<PathBuf, FolderSample>,
}

/// The identity of an index folder across walks of one root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IndexFolder {
    pub(crate) device: Dev,
    pub(crate) handle: FileHandle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexProgress {
    AwaitingCompletion,
    Complete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleOrigin {
    Measure,
    UnreadIndex,
    Index {
        folder:   IndexFolder,
        progress: IndexProgress,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FolderSample {
    size:   SizeSample,
    origin: SampleOrigin,
}

/// Whether a path has a sample in this root.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FolderSampleLookup<'a> {
    Present(&'a SizeSample),
    OutsideReport,
}

impl FolderSizes {
    pub(crate) fn unread(root: &Path) -> Self { Self::first(root, SampleOrigin::Measure) }

    #[cfg(test)]
    pub(crate) fn memory_bytes(&self) -> (usize, usize) {
        // The BTreeMap does not expose its capacity.
        let paths = self.root.capacity()
            + self
                .samples
                .keys()
                .map(|path| size_of::<(PathBuf, FolderSample)>() + path.capacity())
                .sum::<usize>();
        let charges = self
            .samples
            .values()
            .map(|sample| match &sample.size {
                SizeSample::Unread => 0,
                SizeSample::Measured { allocation, .. } => allocation.memory_bytes(),
            })
            .sum();
        (paths, charges)
    }

    pub(crate) fn unread_index(root: &Path) -> Self { Self::first(root, SampleOrigin::UnreadIndex) }

    fn first(root: &Path, origin: SampleOrigin) -> Self {
        Self {
            root:    root.to_path_buf(),
            samples: BTreeMap::from([(
                root.to_path_buf(),
                FolderSample {
                    size: SizeSample::Unread,
                    origin,
                },
            )]),
        }
    }

    /// Set a sample if its path belongs to this root.
    pub(crate) fn set(&mut self, path: PathBuf, sample: SizeSample) {
        if roots::absolute_root(&path) && path.starts_with(&self.root) {
            self.samples.insert(
                path,
                FolderSample {
                    size:   sample,
                    origin: SampleOrigin::Measure,
                },
            );
        }
    }

    pub(crate) fn set_index(
        &mut self,
        path: PathBuf,
        size: SizeSample,
        folder: IndexFolder,
        progress: IndexProgress,
    ) {
        self.samples.insert(
            path,
            FolderSample {
                size,
                origin: SampleOrigin::Index { folder, progress },
            },
        );
    }

    pub(super) fn path(&self) -> &Path { &self.root }

    pub(crate) fn get(&self, path: &Path) -> FolderSampleLookup<'_> {
        self.samples
            .get(path)
            .map_or(FolderSampleLookup::OutsideReport, |record| {
                FolderSampleLookup::Present(&record.size)
            })
    }

    pub(super) fn root_is_unread(&self) -> bool {
        matches!(
            self.get(&self.root),
            FolderSampleLookup::Present(SizeSample::Unread)
        )
    }

    pub(super) fn retain_unread(&mut self, previous: &Self) {
        for (path, sample) in &mut self.samples {
            if matches!(sample.size, SizeSample::Unread)
                && let FolderSampleLookup::Present(previous) = previous.get(path)
            {
                sample.size = previous.clone();
            }
        }
    }

    /// Keep samples that the new walk still owns until it reads them.
    pub(super) fn retain_measure_samples(&mut self, previous: &Self, excluded: &[PathBuf]) {
        self.retain_unread(previous);
        for (path, sample) in &previous.samples {
            if let Ok(relative) = path.strip_prefix(&self.root)
                && !excluded.iter().any(|child| relative.starts_with(child))
            {
                self.samples
                    .entry(path.clone())
                    .or_insert_with(|| sample.clone());
            }
        }
    }

    /// A layout commit can precede a report from the index worker.
    pub(super) fn apply_index_layout(&mut self, before: &[PathBuf], after: &[PathBuf]) {
        self.samples.retain(|path, record| {
            let Ok(relative) = path.strip_prefix(&self.root) else {
                return false;
            };
            if after.iter().any(|child| relative.starts_with(child)) {
                return false;
            }
            if !same_boundaries(relative, before, after) {
                record.size = SizeSample::Unread;
            }
            true
        });
    }

    /// Use the last combined total only for a folder the index worker still reports.
    pub(super) fn retain_index_totals(&mut self, previous: &Self, excluded: &[PathBuf]) {
        for (path, record) in &mut self.samples {
            let SampleOrigin::Index { folder, progress } = record.origin else {
                continue;
            };
            let awaits_nested_total = progress == IndexProgress::AwaitingCompletion
                && path
                    .strip_prefix(&self.root)
                    .is_ok_and(|relative| excluded.iter().any(|child| child.starts_with(relative)));
            if !(matches!(record.size, SizeSample::Unread) || awaits_nested_total) {
                continue;
            }
            if let Some(old) = previous.samples.get(path)
                && matches!(old.origin, SampleOrigin::Index { folder: identity, .. } if folder == identity)
            {
                record.size = old.size.clone();
            }
        }
    }

    pub(crate) fn with_child(&mut self, relative: &Path, child: &Self) {
        if let FolderSampleLookup::Present(sample) = child.get(&child.root) {
            for path in relative.ancestors().skip(1) {
                if let Some(record) = self.samples.get_mut(&self.root.join(path))
                    && let parent @ SizeSample::Measured { .. } = &mut record.size
                {
                    match sample {
                        SizeSample::Unread => *parent = SizeSample::Unread,
                        SizeSample::Measured { .. } => parent.include(sample),
                    }
                }
            }
        }
    }
}

impl Serialize for FolderSizes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.samples
                .iter()
                .map(|(path, record)| (path.to_string_lossy(), &record.size)),
        )
    }
}

/// Whether the same nested roots contribute to a folder in two layouts.
pub(crate) fn same_boundaries(path: &Path, before: &[PathBuf], after: &[PathBuf]) -> bool {
    before
        .iter()
        .filter(|child| child.starts_with(path))
        .eq(after.iter().filter(|child| child.starts_with(path)))
}
