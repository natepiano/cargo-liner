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
use crate::ledger::publication;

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
    pub(crate) fn modified_paths(&self) -> HashSet<&ReservationScopePath> {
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

    pub(super) fn remove_paths(&mut self, removed: &HashSet<ReservationScopePath>) {
        self.tracked_paths.retain(|path| !removed.contains(path));
        self.untracked_paths.retain(|path| !removed.contains(path));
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

/// Remove `rewritten` from the stored `WorkingTreeFingerprint`. The next comparison then reports
/// these paths again if the first claim or a widening fails.
pub(super) fn remove_rewrites(path: &Path, rewritten: &HashSet<ReservationScopePath>) {
    let without_rewrites = |mut baseline: WorkingTreeFingerprint| {
        baseline.remove_paths(rewritten);
        baseline
    };
    match read_fingerprint(path) {
        StoredWorkingTreeFingerprint::Available(current) => {
            publish_fingerprint(path, &without_rewrites(current));
        },
        StoredWorkingTreeFingerprint::HistoryUnchecked(current) => {
            publish_unchecked_history(path, without_rewrites(current));
        },
        StoredWorkingTreeFingerprint::Unavailable => {},
    }
}

fn publish_unchecked_history(path: &Path, baseline: WorkingTreeFingerprint) {
    publication::publish_record(path, &UncheckedHistory { baseline });
}

pub(super) fn mark_unchecked_history(path: &Path) {
    match read_fingerprint(path) {
        StoredWorkingTreeFingerprint::HistoryUnchecked(_) => return,
        StoredWorkingTreeFingerprint::Available(baseline) => {
            publish_unchecked_history(path, baseline);
            // A failed publication can leave the previous file without a mark.
            if matches!(
                read_fingerprint(path),
                StoredWorkingTreeFingerprint::HistoryUnchecked(_)
            ) {
                return;
            }
        },
        StoredWorkingTreeFingerprint::Unavailable => {},
    }
    invalidate_fingerprint(path);
}

pub(super) fn publish_fingerprint(path: &Path, working_tree_fingerprint: &WorkingTreeFingerprint) {
    publication::publish_record(path, working_tree_fingerprint);
}

/// Force a full comparison after a blocking report or a failed attempt to mark the history.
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

    /// The longest file name that the file systems of the tests accept.
    const MAX_FILE_NAME_BYTES: usize = 255;

    #[test]
    fn failed_publication_keeps_a_complete_baseline_until_a_mark_is_required()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        // The destination fits, but the temporary name from publish_record exceeds the limit.
        let path = directory.path().join("f".repeat(MAX_FILE_NAME_BYTES));
        let original = br#"{"tracked_paths":["taken.rs"],"untracked_paths":[]}"#;
        fs::write(&path, original)?;
        super::publish_fingerprint(
            &path,
            &WorkingTreeFingerprint {
                tracked_paths:   Vec::new(),
                untracked_paths: Vec::new(),
            },
        );
        assert_eq!(fs::read(&path)?.as_slice(), original);
        super::mark_unchecked_history(&path);
        assert!(!path.try_exists()?);
        Ok(())
    }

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
