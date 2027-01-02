use super::status::TestCounts;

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

#[cfg(test)]
mod tests {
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
}
