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
