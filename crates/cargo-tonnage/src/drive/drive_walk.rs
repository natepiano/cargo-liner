//! Reads a full drive and applies watch changes before the ready report.

use std::time::Duration;
use std::time::Instant;

use rustc_hash::FxHashSet;

use super::Drive;
use super::index_samples::IndexRead;
use super::index_samples::IndexSamples;
use super::walk::Walk;
use super::walk::WalkProgress;
use super::worker::Reporter;
use super::worker::Stopped;
use crate::folder_tree::FolderTree;
use crate::follow;
use crate::follow::ChangeBatch;
use crate::follow::DriveWatch;
use crate::follow::LostChanges;
use crate::follow::WatchArrival;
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
#[path = "../../tests/support/namespace.rs"]
mod support;

pub(super) enum WalkInterrupted {
    Lost(LostChanges),
    ReaderFailed(WatchFailure),
    Stopped,
}

/// One full walk, with a batch drain before it can report completion.
pub(super) struct DriveWalk<'a> {
    pub(super) drive:    &'a Drive,
    pub(super) tree:     &'a mut FolderTree,
    pub(super) watch:    &'a DriveWatch,
    pub(super) reporter: &'a Reporter,
    pub(super) samples:  &'a mut IndexSamples,
    pub(super) history:  WalkHistory,
    pub(super) settle:   Duration,
}

impl DriveWalk<'_> {
    pub(super) fn run(&mut self) -> Result<Walk, WalkInterrupted> {
        let mut walk = Walk::start(self.tree);
        let mut last_report = Instant::now();
        #[cfg(test)]
        rewalk_test::pause(self.history, |pauses| &pauses.before_root);
        self.scan(&mut walk, &mut last_report)?;
        walk.retry_refused();
        self.scan(&mut walk, &mut last_report)?;
        self.apply(&mut walk, self.watch.drain())?;
        // Each parent has had a read. Remove the folders that remain detached.
        walk.sweep(self.tree);
        walk.sweep(self.tree);
        Ok(walk)
    }

    fn scan(&mut self, walk: &mut Walk, last_report: &mut Instant) -> Result<(), WalkInterrupted> {
        while walk.step(self.tree, self.drive) == WalkProgress::Working {
            let now = Instant::now();
            if follow::settle_remaining(*last_report, now, self.settle).is_zero() {
                let folders = self
                    .samples
                    .report(self.reporter, self.tree, IndexRead::Walking);
                self.reporter
                    .send(DriveState::walking(self.history), folders)
                    .map_err(|Stopped| WalkInterrupted::Stopped)?;
                #[cfg(test)]
                rewalk_test::pause(self.history, |pauses| &pauses.after_root_report);
                *last_report = now;
            }
            let due = match self.watch.arrival() {
                WatchArrival::Idle => false,
                WatchArrival::ChangedAt(first) => {
                    follow::settle_remaining(first, now, self.settle).is_zero()
                },
                WatchArrival::ReaderFailed => true,
            };
            if due {
                self.apply(walk, self.watch.take())?;
            }
        }
        Ok(())
    }

    fn apply(
        &mut self,
        walk: &mut Walk,
        batch: Result<ChangeBatch, WatchFailure>,
    ) -> Result<(), WalkInterrupted> {
        match batch.map_err(WalkInterrupted::ReaderFailed)? {
            ChangeBatch::Empty => {
                walk.scan_batch(
                    self.tree,
                    self.drive,
                    FxHashSet::default(),
                    FxHashSet::default(),
                );
            },
            ChangeBatch::Pending { folders, links, .. } => {
                walk.scan_batch(self.tree, self.drive, folders, links);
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
    use crate::folder_tree::FolderLookup;
    use crate::follow::DriveWatch;
    use crate::follow::TestChange;

    #[test]
    fn the_first_ready_report_after_the_completion_drain_gives_du_sizes() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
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
        let known = worker.opened().tree.find(moved);
        assert!(matches!(known, FolderLookup::Known(_)));

        worker.complete_walk();

        assert_eq!(worker.opened().tree.find(moved), known);
        assert!(
            worker.reports.try_recv().is_err(),
            "one rewalk must complete the move"
        );
        Ok(())
    }
}
