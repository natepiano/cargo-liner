//! The cached working-tree path fingerprint the cheap comparison comes from.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::constants::DRIFT_CACHE_FILE_PREFIX;
use super::constants::DRIFT_CACHE_FILE_SUFFIX;
use super::ordering;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;

/// The modified path sets shared by drift comparison and merge-extent cache keys.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct WorkingTreeFingerprint {
    /// Staged and unstaged tracked paths, normalized together.
    #[schemars(with = "Vec<String>")]
    pub(crate) tracked_paths:   Vec<ReservationScopePath>,
    /// Untracked files also belong to the branch's uncommitted surface.
    #[schemars(with = "Vec<String>")]
    pub(crate) untracked_paths: Vec<ReservationScopePath>,
}

impl WorkingTreeFingerprint {
    /// The tracked paths and then the untracked paths, each in its recorded order.
    pub(crate) fn uncommitted_paths(&self) -> impl Iterator<Item = &ReservationScopePath> {
        self.tracked_paths.iter().chain(&self.untracked_paths)
    }

    /// Every path this fingerprint reports as modified in the working tree.
    pub(super) fn modified_paths(&self) -> HashSet<&ReservationScopePath> {
        self.uncommitted_paths().collect()
    }

    /// Whether each of `files` has the same state in both fingerprints.
    pub(crate) fn agrees_on(&self, other: &Self, files: &[ReservationScopePath]) -> bool {
        let files = files.iter().collect::<HashSet<_>>();
        let select = |paths: &[ReservationScopePath]| {
            paths
                .iter()
                .filter(|path| files.contains(path))
                .cloned()
                .collect::<HashSet<_>>()
        };
        select(&self.tracked_paths) == select(&other.tracked_paths)
            && select(&self.untracked_paths) == select(&other.untracked_paths)
    }

    pub(super) fn normalized(mut self) -> Self {
        ordering::normalize_paths(&mut self.tracked_paths);
        ordering::normalize_paths(&mut self.untracked_paths);
        self
    }
}

// Older readers require both path lists at the top level. They reject this wrapper.
#[derive(Deserialize, Serialize)]
struct UncheckedHistory {
    baseline: WorkingTreeFingerprint,
}

pub(crate) enum StoredWorkingTreeFingerprint {
    Available(WorkingTreeFingerprint),
    /// A reporting reservation needs full history. A first claim can use this baseline.
    HistoryUnchecked(WorkingTreeFingerprint),
    Unavailable,
}

impl StoredWorkingTreeFingerprint {
    pub(crate) fn decode(bytes: &[u8]) -> Self {
        if let Ok(previous) = serde_json::from_slice(bytes) {
            return Self::Available(previous);
        }
        serde_json::from_slice::<UncheckedHistory>(bytes).map_or(Self::Unavailable, |history| {
            Self::HistoryUnchecked(history.baseline)
        })
    }
}

pub(super) fn read_fingerprint(path: &Path) -> StoredWorkingTreeFingerprint {
    fs::read(path).map_or(StoredWorkingTreeFingerprint::Unavailable, |bytes| {
        StoredWorkingTreeFingerprint::decode(&bytes)
    })
}

pub(super) fn mark_unchecked_history(path: &Path) {
    match read_fingerprint(path) {
        StoredWorkingTreeFingerprint::HistoryUnchecked(_) => return,
        StoredWorkingTreeFingerprint::Available(baseline) => {
            if let Ok(bytes) = serde_json::to_vec(&UncheckedHistory { baseline })
                && fs::write(path, bytes).is_ok()
            {
                return;
            }
        },
        StoredWorkingTreeFingerprint::Unavailable => {},
    }
    invalidate_fingerprint(path);
}

pub(super) fn publish_fingerprint(path: &Path, working_tree_fingerprint: &WorkingTreeFingerprint) {
    if let Ok(serialized) = serde_json::to_vec(working_tree_fingerprint) {
        std::mem::drop(fs::write(path, serialized));
    }
}

/// A refused acquisition must be compared in full again, even if its path sets stay empty.
pub(super) fn invalidate_fingerprint(path: &Path) { std::mem::drop(fs::remove_file(path)); }

pub(crate) fn fingerprint_cache_path(
    common_git_directory: &Path,
    worktree_id: WorktreeId,
) -> PathBuf {
    common_git_directory.join("cargo-berth").join(format!(
        "{DRIFT_CACHE_FILE_PREFIX}{worktree_id}{DRIFT_CACHE_FILE_SUFFIX}"
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::StoredWorkingTreeFingerprint;
    use super::WorkingTreeFingerprint;

    #[test]
    fn older_readers_reject_unchecked_history() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("fingerprint");
        let baseline = WorkingTreeFingerprint {
            tracked_paths:   vec!["taken.rs".parse()?],
            untracked_paths: Vec::new(),
        };
        super::publish_fingerprint(&path, &baseline);
        super::mark_unchecked_history(&path);
        assert!(serde_json::from_slice::<WorkingTreeFingerprint>(&fs::read(&path)?).is_err());
        assert!(matches!(
            super::read_fingerprint(&path),
            StoredWorkingTreeFingerprint::HistoryUnchecked(saved) if saved == baseline
        ));
        super::publish_fingerprint(&path, &baseline);
        assert_eq!(
            serde_json::from_slice::<WorkingTreeFingerprint>(&fs::read(path)?)?,
            baseline
        );
        Ok(())
    }
}
