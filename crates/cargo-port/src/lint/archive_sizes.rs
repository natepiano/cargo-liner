use std::collections::HashMap;

use super::run::LintRun;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveSizeLookup {
    UnknownRun,
    KnownBytes(u64),
}

/// `LintRuns::set_runs` indexes stored sizes so UI queries need no disk access.
#[derive(Clone, Debug, Default)]
pub(super) struct ArchiveSizes {
    bytes_by_run: HashMap<String, u64>,
}

impl ArchiveSizes {
    pub(super) fn replace(&mut self, runs: &[LintRun]) {
        self.bytes_by_run = runs
            .iter()
            .map(|run| (run.run_id.clone(), run.archive_bytes))
            .collect();
    }

    pub(super) fn lookup(&self, run_id: &str) -> ArchiveSizeLookup {
        self.bytes_by_run
            .get(run_id)
            .map_or(ArchiveSizeLookup::UnknownRun, |bytes| {
                ArchiveSizeLookup::KnownBytes(*bytes)
            })
    }

    pub(super) fn clear(&mut self) { self.bytes_by_run.clear(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lint::LintRunStatus;
    use crate::lint::run::lint_run_fixture;

    fn make_run(run_id: &str) -> LintRun {
        LintRun {
            run_id: run_id.to_string(),
            ..lint_run_fixture(LintRunStatus::Passed)
        }
    }

    #[test]
    fn set_runs_populates_archive_entry_per_run() {
        let mut archive_sizes = ArchiveSizes::default();
        archive_sizes.replace(&[make_run("a"), make_run("b")]);

        assert_eq!(archive_sizes.lookup("a"), ArchiveSizeLookup::KnownBytes(0));
        assert_eq!(archive_sizes.lookup("b"), ArchiveSizeLookup::KnownBytes(0));
        assert_eq!(archive_sizes.lookup("c"), ArchiveSizeLookup::UnknownRun);
    }

    #[test]
    fn archive_bytes_returns_unknown_for_unknown_run_id() {
        let archive_sizes = ArchiveSizes::default();
        assert_eq!(
            archive_sizes.lookup("nonexistent"),
            ArchiveSizeLookup::UnknownRun
        );
    }

    #[test]
    fn archive_bytes_returns_the_size_persisted_on_the_run() {
        let mut archive_sizes = ArchiveSizes::default();
        archive_sizes.replace(&[make_run("a")]);
        assert_eq!(archive_sizes.lookup("a"), ArchiveSizeLookup::KnownBytes(0));
        assert_eq!(
            archive_sizes.lookup("not-a-real-run"),
            ArchiveSizeLookup::UnknownRun
        );
    }

    #[test]
    fn set_runs_replaces_previous_archive_entries() {
        let mut archive_sizes = ArchiveSizes::default();
        archive_sizes.replace(&[make_run("a")]);
        archive_sizes.replace(&[make_run("b")]);

        assert_eq!(archive_sizes.lookup("a"), ArchiveSizeLookup::UnknownRun);
        assert_eq!(archive_sizes.lookup("b"), ArchiveSizeLookup::KnownBytes(0));
    }
}
