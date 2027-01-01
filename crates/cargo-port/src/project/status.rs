use std::path::Path;

// `GitRepo` stores `github_info` and `ci_data` for each `ProjectEntry` or `Submodule`.
// This keeps repository data separate from `ProjectInfo`.

/// Visibility state for projects and worktree groups.
/// Progression: `Visible -> Deleted -> Dismissed`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Visibility {
    #[default]
    Visible,
    Deleted,
    Dismissed,
}

/// A single language entry in the language statistics breakdown.
#[derive(Clone, Debug)]
pub(crate) struct LangEntry {
    /// Tokei language name (e.g., "Rust", "C++", "Python").
    pub language: String,
    pub files:    usize,
    pub code:     usize,
    pub comments: usize,
    pub blanks:   usize,
    /// Optional child rows rendered underneath this language.
    pub children: Vec<Self>,
}

/// Per-project language statistics collected by tokei.
///
/// `ProjectInfo::language_stats` stays at `ProjectLanguageScan::AwaitingResult` until a result
/// arrives.
#[derive(Clone, Debug, Default)]
pub(crate) struct LanguageStats {
    /// The scan sorts entries by descending `LangEntry::code` so the dominant language appears
    /// first.
    pub entries: Vec<LangEntry>,
}

impl LanguageStats {
    /// The table rows: one for each language and one for each child row.
    pub(crate) fn row_count(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| 1 + entry.children.len())
            .sum()
    }
}

/// Per-project test counts collected by a source scan, bucketed by the
/// directory and kind of test each one represents.
///
/// `ProjectTestCountScan::AwaitingResult` means the scan has no result yet.
/// `scan::test_counts` matches a fixed set of `#[test]`-family attributes for `unit` and
/// `integration`. It counts rustdoc code fences for `doc`.
/// Neither count uses the item boundaries that rustdoc detects.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TestCounts {
    /// `#[test]`-family functions under `src/` (unit tests).
    pub unit:        usize,
    /// `#[test]`-family functions under `tests/` (integration tests).
    pub integration: usize,
    /// Runnable rustdoc doctests — code fences in doc comments under
    /// `src/` that rustdoc would compile and run.
    pub doc:         usize,
    /// Doctests rustdoc registers but skips: `ignore`-tagged fences under
    /// `src/`. Surfaced as an annotation, not folded into the total.
    pub doc_ignored: usize,
}

impl TestCounts {
    /// Sum two count snapshots — used to fold a workspace's members into
    /// the workspace-level total.
    pub(crate) const fn merged(self, other: Self) -> Self {
        Self {
            unit:        self.unit + other.unit,
            integration: self.integration + other.integration,
            doc:         self.doc + other.doc,
            doc_ignored: self.doc_ignored + other.doc_ignored,
        }
    }
}

/// Whether a project has a result from the test count scan.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum ProjectTestCountScan {
    #[default]
    AwaitingResult,
    Counted(TestCounts),
}

impl ProjectTestCountScan {
    pub(crate) const fn store(&mut self, counts: TestCounts) { *self = Self::Counted(counts); }

    pub(crate) fn counts_or_default(self) -> TestCounts {
        match self {
            Self::AwaitingResult => TestCounts::default(),
            Self::Counted(counts) => counts,
        }
    }
}

/// The measurement state of a project's disk total and parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DiskMeasurement {
    /// No disk measurement has arrived.
    #[default]
    NotMeasured,
    /// The total is known, but its parts have not arrived.
    TotalOnly(u64),
    /// The total and both parts come from one measurement.
    Measured {
        total:  u64,
        target: u64,
        other:  u64,
    },
}

impl DiskMeasurement {
    pub(crate) fn update_total(&mut self, path: &Path, total: u64) {
        if !matches!(self, Self::Measured { .. }) || (total == 0 && !path.exists()) {
            *self = Self::TotalOnly(total);
        }
    }

    pub(crate) const fn update_breakdown(&mut self, total: u64, target: u64, other: u64) {
        *self = Self::Measured {
            total,
            target,
            other,
        };
    }

    pub(crate) const fn total(self) -> Option<u64> {
        match self {
            Self::NotMeasured => None,
            Self::TotalOnly(total) | Self::Measured { total, .. } => Some(total),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DiskMeasurement;
    use super::ProjectTestCountScan;
    use super::TestCounts;

    #[test]
    fn store_replaces_all_four_test_counts() {
        let mut scan = ProjectTestCountScan::default();
        for (unit, integration, doc, doc_ignored) in [(1, 2, 3, 4), (5, 6, 7, 8)] {
            scan.store(TestCounts {
                unit,
                integration,
                doc,
                doc_ignored,
            });
            let counts = scan.counts_or_default();
            assert_eq!(counts.unit, unit);
            assert_eq!(counts.integration, integration);
            assert_eq!(counts.doc, doc);
            assert_eq!(counts.doc_ignored, doc_ignored);
        }
    }

    #[test]
    fn zero_total_clears_the_breakdown_only_for_a_missing_path() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let measured = DiskMeasurement::Measured {
            total:  7,
            target: 5,
            other:  2,
        };
        let mut disk = measured;
        disk.update_total(directory.path(), 0);
        assert_eq!(disk, measured);
        disk.update_total(&directory.path().join("missing"), 0);
        assert_eq!(disk, DiskMeasurement::TotalOnly(0));
        Ok(())
    }

    #[test]
    fn zero_breakdown_is_a_complete_measurement() {
        let mut disk = DiskMeasurement::TotalOnly(0);
        disk.update_breakdown(0, 0, 0);
        assert_eq!(
            disk,
            DiskMeasurement::Measured {
                total:  0,
                target: 0,
                other:  0,
            }
        );
    }
}
