//! The merge commits whose repeated merge failed, saved beside the ledger for the next call.
//!
//! A failed merge gives no answer to save, and a late one waits until the Git limit. This record
//! lets a caller that can do without the answer leave out the same wait.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::Deserialize;
use serde::Serialize;

use super::constants::FAILED_MERGE_LIFETIME;
use super::constants::FAILED_MERGES_FILE;
use super::merge_settings::MergeSettings;
use super::reachability::MergeComparison;
use crate::ledger::publication;

#[derive(Deserialize, Serialize)]
struct FailedMerge {
    #[serde(rename = "comparison")]
    merge_comparison: MergeComparison,
    failed_at:        SystemTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    warning:          Option<(MergeSettings, String)>,
}

impl FailedMerge {
    /// A time after the present one comes from a changed clock and proves nothing.
    fn is_recent(&self) -> bool {
        SystemTime::now()
            .duration_since(self.failed_at)
            .is_ok_and(|age| age <= FAILED_MERGE_LIFETIME)
    }
}

/// The failed merges of one repository.
pub(super) struct FailedMerges {
    file: PathBuf,
}

impl FailedMerges {
    pub(super) fn new(ledger_directory: &Path) -> Self {
        Self {
            file: ledger_directory.join(FAILED_MERGES_FILE),
        }
    }

    /// Whether this merge failed within [`FAILED_MERGE_LIFETIME`].
    pub(super) fn contains(&self, merge_comparison: &MergeComparison) -> bool {
        self.recent()
            .iter()
            .any(|failed| failed.merge_comparison == *merge_comparison)
    }

    /// Add a merge that failed now. When two writers replace the file at one moment, the entry of
    /// the first is absent, and its merge starts one more time.
    pub(super) fn add(&self, merge_comparison: MergeComparison) {
        self.record(merge_comparison, None);
    }

    pub(super) fn diagnostic(
        &self,
        comparison: &MergeComparison,
        settings: MergeSettings,
    ) -> Option<String> {
        self.recent()
            .into_iter()
            .find(|failed| failed.merge_comparison == *comparison)?
            .warning
            .filter(|(saved, _)| *saved == settings)
            .map(|(_, error)| error)
    }

    pub(super) fn record(
        &self,
        merge_comparison: MergeComparison,
        warning: Option<(MergeSettings, String)>,
    ) {
        let mut merges = self.recent();
        merges.retain(|failed| failed.merge_comparison != merge_comparison);
        merges.push(FailedMerge {
            merge_comparison,
            failed_at: SystemTime::now(),
            warning,
        });
        publication::publish_record(&self.file, &merges);
    }

    /// A file that is not readable or not valid has no entries.
    fn recent(&self) -> Vec<FailedMerge> {
        fs::read(&self.file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<FailedMerge>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(FailedMerge::is_recent)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::time::Duration;
    use std::time::SystemTime;

    use super::FAILED_MERGE_LIFETIME;
    use super::FailedMerge;
    use super::FailedMerges;
    use super::MergeComparison;

    #[test]
    fn a_failure_ends_after_its_lifetime() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let failed_merges = FailedMerges::new(directory.path());
        let [old, new, future] = ["1", "2", "3"].map(|digit| digit.repeat(40).parse());
        let [old, new, future] = [old?, new?, future?]
            .map(|commit| MergeComparison::of_merge_commit(&commit, [&commit, &commit]));
        let minute = Duration::from_secs(60);
        let now = SystemTime::now();
        let merges = [
            (&old, now - FAILED_MERGE_LIFETIME - minute),
            (&future, now + minute),
        ]
        .map(|(merge_comparison, failed_at)| FailedMerge {
            merge_comparison: merge_comparison.clone(),
            failed_at,
            warning: None,
        });
        fs::write(&failed_merges.file, serde_json::to_vec(&merges)?)?;
        assert!(!failed_merges.contains(&old));
        assert!(!failed_merges.contains(&future));

        failed_merges.add(new.clone());
        assert!(failed_merges.contains(&new));
        assert_eq!(
            failed_merges.recent().len(),
            1,
            "the old entries leave the file"
        );
        Ok(())
    }
}
