use std::path::Path;

use super::RootItem;
use crate::ci::CiStatus;

pub(crate) enum RootCiPathStatus {
    NoDisplayStatus,
    Status(CiStatus),
}

pub(crate) enum RootCiDisplayStatus {
    NoDisplayStatus,
    Status(CiStatus),
}

impl RootItem {
    /// Aggregate the CI status of the paths in `unique_paths`.
    ///
    /// `status_for_path` resolves the status of one path. The caller applies the
    /// display mode there and hides the status of an unpublished branch.
    /// For one path, `ci_status` returns that status unchanged.
    /// For more paths, it ignores `RootCiPathStatus::NoDisplayStatus`:
    /// - Any `CiStatus::Failed` gives `CiStatus::Failed`.
    /// - Only `CiStatus::Passed` gives `CiStatus::Passed`.
    /// - Each other result, for example `Passed` with `Cancelled`, or no status, gives
    ///   `RootCiDisplayStatus::NoDisplayStatus`.
    pub(crate) fn ci_status<F>(&self, status_for_path: F) -> RootCiDisplayStatus
    where
        F: Fn(&Path) -> RootCiPathStatus,
    {
        let paths = self.unique_paths();
        if paths.len() == 1 {
            return match status_for_path(&paths[0]) {
                RootCiPathStatus::NoDisplayStatus => RootCiDisplayStatus::NoDisplayStatus,
                RootCiPathStatus::Status(status) => RootCiDisplayStatus::Status(status),
            };
        }
        let mut any_failure = false;
        let mut all_success = true;
        let mut any_data = false;
        for path in &paths {
            if let RootCiPathStatus::Status(status) = status_for_path(path) {
                any_data = true;
                if status.is_failure() {
                    any_failure = true;
                    all_success = false;
                } else if !status.is_success() {
                    all_success = false;
                }
            }
        }
        if !any_data {
            RootCiDisplayStatus::NoDisplayStatus
        } else if any_failure {
            RootCiDisplayStatus::Status(CiStatus::Failed)
        } else if all_success {
            RootCiDisplayStatus::Status(CiStatus::Passed)
        } else {
            RootCiDisplayStatus::NoDisplayStatus
        }
    }
}
