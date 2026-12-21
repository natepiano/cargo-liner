//! Reads a full drive and applies watch changes before the ready report.

use std::io::Error;
use std::time::Duration;
use std::time::Instant;

use super::Drive;
use super::index_changes;
use super::index_root::IndexRoot;
use super::index_samples::IndexRead;
use super::index_samples::IndexSamples;
use super::index_walk::IndexWalk;
use super::worker::Reporter;
use super::worker::Stopped;
use crate::follow;
use crate::follow::ChangeBatch;
use crate::follow::DriveWatch;
use crate::follow::LostChanges;
use crate::follow::WatchFailure;
use crate::output::DriveState;
use crate::output::WalkHistory;

#[cfg(test)]
#[path = "../../tests/support/namespace_test.rs"]
mod namespace_test;
#[cfg(test)]
#[path = "../../tests/follow/index_rewalk.rs"]
mod rewalk_test;
#[cfg(test)]
pub(super) use self::rewalk_test::pause_after_read;
#[cfg(test)]
#[path = "../../tests/support/namespace.rs"]
mod support;

pub(super) enum WalkInterrupted {
    Lost(LostChanges),
    Read(Error),
    ReaderFailed(WatchFailure),
    Stopped,
}

/// One full walk, with a batch drain before it can report completion.
pub(super) struct DriveWalk<'a> {
    pub(super) drive:    &'a Drive,
    pub(super) index:    &'a mut IndexRoot,
    pub(super) watch:    &'a DriveWatch,
    pub(super) reporter: &'a Reporter,
    pub(super) samples:  &'a mut IndexSamples,
    pub(super) history:  WalkHistory,
    pub(super) settle:   Duration,
}

impl DriveWalk<'_> {
    pub(super) fn run(&mut self, walk: &mut IndexWalk) -> Result<(), WalkInterrupted> {
        let root = self.drive.root_handle().map_err(WalkInterrupted::Read)?;
        walk.restart(self.index, root)
            .map_err(WalkInterrupted::Read)?;
        let mut last_report = Instant::now();
        #[cfg(test)]
        rewalk_test::pause(self.history, |pauses| &pauses.before_root);
        self.scan(walk, &mut last_report)?;
        walk.retry_failures();
        self.scan(walk, &mut last_report)?;
        self.apply(walk, self.watch.drain())
    }

    fn scan(
        &mut self,
        walk: &mut IndexWalk,
        last_report: &mut Instant,
    ) -> Result<(), WalkInterrupted> {
        while walk.step(self.index, self.drive) {
            let now = Instant::now();
            if follow::settle_remaining(*last_report, now, self.settle).is_zero() {
                let mut folders =
                    self.samples
                        .report(self.reporter, self.index, IndexRead::Walking);
                walk.record_refusals(self.drive, &mut folders);
                self.reporter
                    .send(DriveState::walking(self.history), folders)
                    .map_err(|Stopped| WalkInterrupted::Stopped)?;
                #[cfg(test)]
                rewalk_test::pause(self.history, |pauses| &pauses.after_root_report);
                *last_report = now;
            }
        }
        Ok(())
    }

    fn apply(
        &mut self,
        walk: &mut IndexWalk,
        batch: Result<ChangeBatch, WatchFailure>,
    ) -> Result<(), WalkInterrupted> {
        match batch.map_err(WalkInterrupted::ReaderFailed)? {
            ChangeBatch::Empty => (),
            ChangeBatch::Pending {
                targets,
                fallback,
                links,
                ..
            } => {
                index_changes::apply(self.index, self.drive, walk, targets, fallback, links)
                    .map_err(WalkInterrupted::Read)?;
            },
            ChangeBatch::Lost(cause) => return Err(WalkInterrupted::Lost(cause)),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;

    use crate::drive::worker;
    use crate::drive::worker::Worker;
    use crate::file_handle::FileHandle;
    use crate::follow::DriveWatch;
    use crate::follow::Operation;
    use crate::follow::TestChange;
    use crate::index::IndexLookup;

    #[test]
    fn a_failed_completion_drain_keeps_the_last_complete_samples() -> anyhow::Result<()> {
        let folder = crate::fixture::tempdir()?;
        let file = folder.path().join("file");
        fs::write(&file, [1; 8192])?;
        let invalid = FileHandle::from_event(1, &[1])?;
        let mut drains = 0;
        let watch = DriveWatch::test_with_drain(move || {
            drains += 1;
            if drains == 2 {
                vec![TestChange::LinkedFile(invalid, Operation::Change)]
            } else {
                Vec::new()
            }
        });
        let mut worker = Worker::with_watch(folder, watch);
        worker.rewalk();
        let _walking = worker.next_report();
        let before = worker.check_du(worker.next_report());
        fs::write(file, [1; 16_384])?;

        worker.rewalk();
        let _walking = worker.next_report();
        let failed = serde_json::to_value(worker.next_report())?;
        assert_eq!(failed["state"], "error");
        assert_eq!(failed["walked_at"], before["walked_at"]);
        assert_eq!(failed["folders"], before["folders"]);

        worker.complete_walk();
        Ok(())
    }

    #[test]
    fn the_first_ready_report_after_the_completion_drain_gives_du_sizes() -> io::Result<()> {
        let folder = crate::fixture::tempdir()?;
        let root = folder.path().to_path_buf();
        for name in ["source", "target", "deleted"] {
            fs::create_dir(root.join(name))?;
            fs::write(root.join(name).join("file"), vec![1; 8192])?;
        }
        let moved = worker::handle(&root.join("source"));
        let mut drains = 0;
        let drain = move || {
            drains += 1;
            if drains != 2 {
                return Vec::new();
            }
            let destination = root.join("target");
            let change = fs::rename(root.join("source"), destination.join("moved"))
                .and_then(|()| fs::remove_dir_all(root.join("deleted")))
                .and_then(|()| fs::write(destination.join("moved/file"), vec![1; 32_768]));
            assert!(change.is_ok(), "{change:?}");
            [&root, &destination]
                .into_iter()
                .map(|path| TestChange::Folder(worker::handle(path)))
                .chain([TestChange::Folder(moved)])
                .collect()
        };
        let mut worker = Worker::with_watch(folder, DriveWatch::test_with_drain(drain));
        worker.complete_walk();
        let known = worker.opened().index.files.lookup_directory(moved);
        assert!(matches!(known, IndexLookup::Found(_)));

        worker.complete_walk();

        assert_eq!(worker.opened().index.files.lookup_directory(moved), known);
        assert!(
            worker.reports.try_recv().is_err(),
            "one rewalk must complete the move"
        );
        Ok(())
    }
}
