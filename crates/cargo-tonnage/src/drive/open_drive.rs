//! Owns an open drive index and its watch.

use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Weak;
use std::sync::mpsc::Sender;
use std::time::Duration;
use std::time::Instant;

use super::Drive;
use super::drive_walk::DriveWalk;
use super::drive_walk::WalkInterrupted;
use super::index_changes;
use super::index_root::IndexRoot;
use super::index_samples::IndexRead;
use super::index_samples::IndexSamples;
use super::index_walk::IndexWalk;
use super::worker::DriveCommand;
use super::worker::Reporter;
use super::worker::Stopped;
use crate::follow;
use crate::follow::BatchDue;
use crate::follow::ChangeBatch;
use crate::follow::DriveWatch;
use crate::follow::FilesystemWatches;
use crate::follow::WatchArrival;
use crate::follow::WatchFailure;
use crate::output::DriveState;
use crate::output::UnixSeconds;
use crate::output::WalkHistory;
use crate::roots::Depth;

enum WalkNeed {
    Due,
    NotDue,
}

/// The open drive, its folders and the watch over its filesystem.
pub(super) struct OpenDrive {
    drive:            Drive,
    pub(super) index: IndexRoot,
    pub(super) watch: WatchState,
    samples:          IndexSamples,
    walk:             IndexWalk,
    walk_need:        WalkNeed,
}

impl OpenDrive {
    pub(super) fn open(
        mount: &Path,
        excluded: Vec<PathBuf>,
        depth: Depth,
        installer: &mut WatchInstaller,
    ) -> io::Result<Box<Self>> {
        Self::new(Drive::open_root(mount, excluded)?, depth, installer)
    }

    pub(super) fn new(
        drive: Drive,
        depth: Depth,
        installer: &mut WatchInstaller,
    ) -> io::Result<Box<Self>> {
        let index = IndexRoot::new(drive.root_handle()?, depth)?;
        let device = rustix::fs::fstat(&drive.folder)?.st_dev;
        let watch = installer.install(&drive);
        Ok(Box::new(Self {
            drive,
            index,
            watch,
            samples: IndexSamples::new(device),
            walk: IndexWalk::default(),
            walk_need: WalkNeed::Due,
        }))
    }

    pub(super) fn reopen(
        mut self: Box<Self>,
        drive: Drive,
        depth: Depth,
        installer: &mut WatchInstaller,
    ) -> io::Result<Box<Self>> {
        if !self.drive.same_root(&drive)? {
            return Self::new(drive, depth, installer);
        }
        self.drive = drive;
        if matches!(self.watch, WatchState::Failed(_)) {
            self.watch = installer.install(&self.drive);
        }
        Ok(self)
    }

    pub(super) fn measure(
        &mut self,
        reporter: &mut Reporter,
        history: &mut WalkHistory,
        settle: Duration,
        installer: &mut WatchInstaller,
    ) -> Result<(), Stopped> {
        loop {
            let watch = match &self.watch {
                WatchState::Following(watch) => watch,
                WatchState::Failed(error) => {
                    let mut folders =
                        self.samples
                            .report(reporter, &self.index, IndexRead::Walking);
                    self.walk.record_refusals(&self.drive, &mut folders);
                    return reporter.send(DriveState::error(error, *history), folders);
                },
            };
            let mut folders = self
                .samples
                .report(reporter, &self.index, IndexRead::Walking);
            self.walk.record_refusals(&self.drive, &mut folders);
            reporter.send(DriveState::walking(*history), folders)?;
            let mut walk = DriveWalk {
                drive: &self.drive,
                index: &mut self.index,
                watch,
                reporter,
                samples: &mut self.samples,
                history: *history,
                settle,
            };
            match walk.run(&mut self.walk) {
                Ok(()) => {
                    let state = if let Err(error) = self.walk.result(&self.drive) {
                        DriveState::error(error, *history)
                    } else {
                        let time = UnixSeconds::now();
                        *history = WalkHistory::LastCompleted(time);
                        DriveState::Ready(time)
                    };
                    self.walk_need = WalkNeed::NotDue;
                    return self.report_drained(reporter, state);
                },
                Err(WalkInterrupted::Read(cause)) => {
                    self.walk_need = WalkNeed::Due;
                    return self.samples.report_failed_drain(
                        reporter,
                        DriveState::error(cause, *history),
                        &self.drive,
                        &self.walk,
                    );
                },
                Err(WalkInterrupted::Lost(cause)) => {
                    reporter.diagnostic(&cause);
                    reporter.start_attempt()?;
                },
                Err(WalkInterrupted::ReaderFailed(cause)) => {
                    reporter.start_attempt()?;
                    self.replace_watch(cause, reporter, installer);
                },
                Err(WalkInterrupted::Stopped) => return Err(Stopped),
            }
        }
    }

    fn replace_watch(
        &mut self,
        cause: WatchFailure,
        reporter: &Reporter,
        installer: &mut WatchInstaller,
    ) {
        reporter.diagnostic(&cause);
        // Close the old group before installing a new mark.
        self.watch = WatchState::Failed(cause);
        self.watch = installer.install(&self.drive);
    }

    pub(super) fn next_wake(&self, settle: Duration, now: Instant) -> DriveWake {
        match &self.watch {
            WatchState::Following(watch) => match watch.arrival() {
                WatchArrival::Idle => DriveWake::OnCommand,
                WatchArrival::ChangedAt(first) => {
                    DriveWake::After(follow::settle_remaining(first, now, settle))
                },
                WatchArrival::ReaderFailed => DriveWake::After(Duration::ZERO),
            },
            WatchState::Failed(_) => DriveWake::OnCommand,
        }
    }

    pub(super) fn scan_changes(
        &mut self,
        reporter: &mut Reporter,
        history: &mut WalkHistory,
        settle: Duration,
        now: Instant,
        installer: &mut WatchInstaller,
    ) -> Result<(), Stopped> {
        let WatchState::Following(watch) = &self.watch else {
            return Ok(());
        };
        if matches!(self.walk_need, WalkNeed::Due) {
            reporter.start_attempt()?;
            return self.measure(reporter, history, settle, installer);
        }
        match watch.take_due(now, settle) {
            Ok(BatchDue::Ready(ChangeBatch::Pending {
                targets,
                fallback,
                links,
                ..
            })) => {
                if let Err(error) = index_changes::apply(
                    &mut self.index,
                    &self.drive,
                    &mut self.walk,
                    targets,
                    fallback,
                    links,
                ) {
                    reporter.diagnostic(&error);
                    reporter.start_attempt()?;
                    return self.measure(reporter, history, settle, installer);
                }
            },
            Ok(BatchDue::Ready(ChangeBatch::Empty) | BatchDue::AwaitingSettle) => return Ok(()),
            Ok(BatchDue::Ready(ChangeBatch::Lost(cause))) => {
                reporter.diagnostic(&cause);
                reporter.start_attempt()?;
                return self.measure(reporter, history, settle, installer);
            },
            Err(cause) => {
                reporter.start_attempt()?;
                self.replace_watch(cause, reporter, installer);
                return self.measure(reporter, history, settle, installer);
            },
        }
        let state = match self.walk.result(&self.drive) {
            Err(error) => DriveState::error(error, *history),
            Ok(()) => match *history {
                WalkHistory::LastCompleted(time) => DriveState::Ready(time),
                WalkHistory::NeverCompleted => {
                    reporter.start_attempt()?;
                    return self.measure(reporter, history, settle, installer);
                },
            },
        };
        self.report_drained(reporter, state)
    }

    fn report_drained(&mut self, reporter: &Reporter, state: DriveState) -> Result<(), Stopped> {
        let incomplete = self.walk.incomplete();
        let mut folders = self.samples.report(
            reporter,
            &self.index,
            IndexRead::Drained {
                incomplete: &incomplete,
            },
        );
        self.walk.record_refusals(&self.drive, &mut folders);
        reporter.send(state, folders)
    }
}

/// How long the thread can wait for its next command.
pub(crate) enum DriveWake {
    OnCommand,
    After(Duration),
}

impl DriveWake {
    pub(crate) fn earlier(self, delay: Duration) -> Self {
        match self {
            Self::OnCommand => Self::After(delay),
            Self::After(remaining) => Self::After(remaining.min(delay)),
        }
    }

    pub(super) const fn is_due(&self) -> bool {
        matches!(self, Self::After(remaining) if remaining.is_zero())
    }
}

/// How to install a watch for this drive.
pub(super) enum WatchInstaller {
    Kernel {
        watches:  FilesystemWatches,
        commands: Weak<Sender<DriveCommand>>,
    },
    #[cfg(test)]
    Test(Box<TestWatchInstaller>),
}

#[cfg(test)]
type TestWatchInstaller = dyn FnMut() -> Result<DriveWatch, WatchFailure> + Send;

impl WatchInstaller {
    pub(super) fn open_root(&self, reporter: &Reporter) -> io::Result<Drive> {
        match self {
            Self::Kernel { .. } => Drive::open_root(&reporter.mount, reporter.excluded.clone()),
            #[cfg(test)]
            Self::Test(_) => {
                let mut drive = Drive::folder_fixture(&reporter.mount)?;
                drive.excluded.clone_from(&reporter.excluded);
                Ok(drive)
            },
        }
    }

    fn install(&mut self, drive: &Drive) -> WatchState {
        let result = match self {
            Self::Kernel { watches, commands } => drive.watch_filesystem(watches, commands.clone()),
            #[cfg(test)]
            Self::Test(install) => install(),
        };
        match result {
            Ok(watch) => WatchState::Following(watch),
            Err(error) => WatchState::Failed(error),
        }
    }
}

pub(super) enum WatchState {
    Following(DriveWatch),
    Failed(WatchFailure),
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::Instant;

    use anyhow::Context;
    use rustix::io::Errno;

    use super::DriveWake;
    use super::WatchInstaller;
    use crate::drive::worker;
    use crate::drive::worker::SETTLE;
    use crate::drive::worker::Worker;
    use crate::follow::DriveWatch;
    use crate::follow::LostChanges;
    use crate::follow::TestChange;
    use crate::follow::WatchFailure;
    use crate::index::IndexLookup;
    use crate::output::DriveState;
    use crate::output::WalkHistory;

    #[test]
    fn a_successful_walk_reports_the_du_total_and_records_its_time() -> anyhow::Result<()> {
        let mut worker = Worker::new();
        let removed = worker.folder.path().join("removed");
        let kept = worker.folder.path().join("kept");
        fs::create_dir(&removed)?;
        fs::create_dir(&kept)?;
        fs::write(removed.join("file"), vec![1; 8192])?;
        fs::hard_link(removed.join("file"), kept.join("file"))?;

        worker.complete_walk();

        fs::remove_dir_all(&removed)?;
        worker.complete_walk();
        Ok(())
    }

    #[test]
    fn a_refused_folder_reports_its_path_and_preserves_walk_history() -> anyhow::Result<()> {
        let mut worker = Worker::new();
        let refused = worker.folder.path().join("refused");
        fs::create_dir(&refused)?;
        let folder = worker::handle(&refused);
        let completed = WalkHistory::LastCompleted(worker.complete_walk());
        let message = format!(
            "cannot read folder {}: {}",
            refused.display(),
            io::Error::from(Errno::ACCESS)
        );

        fs::set_permissions(&refused, fs::Permissions::from_mode(0o000))?;
        if worker
            .opened()
            .drive
            .open_folder(Path::new("refused"))
            .is_ok()
        {
            fs::set_permissions(&refused, fs::Permissions::from_mode(0o700))?;
            eprintln!("Skip the refused folder check. The test user can read the folder.");
            return Ok(());
        }
        let now = Instant::now();
        worker.watch().inject(TestChange::Folder(folder), now);
        worker.check(now + SETTLE);
        let reported = worker.next_report();
        let record = serde_json::to_value(&reported)?;
        assert_eq!(
            record["refusals"][0]["path"],
            refused.to_string_lossy().as_ref()
        );
        assert_eq!(
            reported.state,
            DriveState::Error {
                message: message.clone(),
                history: completed,
            }
        );

        worker.rewalk();
        fs::set_permissions(&refused, fs::Permissions::from_mode(0o700))?;
        assert_eq!(worker.next_report().state, DriveState::walking(completed));
        assert_eq!(
            worker.next_report().state,
            DriveState::Error {
                message,
                history: completed
            }
        );
        assert_eq!(worker.history(), completed);
        worker.rewalk();
        let walking = worker.next_report();
        assert_eq!(walking.state, DriveState::walking(completed));
        assert_eq!(
            serde_json::to_value(walking)?["refusals"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
        let recovered = worker.next_report();
        let time = worker.check_ready(recovered.clone());
        assert_eq!(worker.history(), WalkHistory::LastCompleted(time));
        assert!(
            serde_json::to_value(recovered)?["refusals"]
                .as_array()
                .is_some_and(Vec::is_empty)
        );
        Ok(())
    }

    #[test]
    fn steady_changes_keep_the_first_deadline_and_remove_deleted_folders() -> anyhow::Result<()> {
        let mut worker = Worker::new();
        let one = worker.folder.path().join("one");
        let two = worker.folder.path().join("two");
        fs::create_dir(&one)?;
        fs::create_dir(&two)?;
        fs::write(one.join("file"), vec![1; 8192])?;
        fs::hard_link(one.join("file"), two.join("file"))?;
        worker.rewalk();
        assert_eq!(worker.next_report().state, DriveState::FirstWalk);
        let report = worker.next_report();
        let initial = serde_json::to_value(&report)?;
        worker.check_ready(report);
        let bytes = |path: &Path| {
            initial["folders"][path.to_string_lossy().as_ref()]["bytes"]
                .as_u64()
                .context("read the folder size")
        };
        let removed = if bytes(&one)? > bytes(&two)? {
            one
        } else {
            two
        };
        let folder = worker::handle(&removed);
        let known = worker.opened().index.files.lookup_directory(folder);
        assert!(matches!(known, IndexLookup::Found(_)));

        let now = Instant::now();
        let renamed = worker.folder.path().join("renamed");
        fs::rename(&removed, &renamed)?;
        worker.note_folder(worker.folder.path(), now);
        fs::remove_dir_all(&renamed)?;
        let later = now + SETTLE / 2;
        worker.note_folder(worker.folder.path(), later);
        worker.check(later);
        assert!(worker.reports.try_recv().is_err());
        assert!(matches!(worker.next_wake(later), DriveWake::After(delay) if delay == SETTLE / 2));

        worker.check(now + SETTLE);
        worker.check_ready(worker.next_report());
        assert_eq!(
            worker.opened().index.files.lookup_directory(folder),
            IndexLookup::Outside
        );
        assert!(matches!(
            worker.next_wake(now + SETTLE),
            DriveWake::OnCommand
        ));

        let arrival = now + SETTLE * 2;
        worker.note_folder(worker.folder.path(), arrival);
        assert!(matches!(worker.next_wake(arrival), DriveWake::After(delay) if delay == SETTLE));
        worker.check(arrival + SETTLE);
        worker.check_ready(worker.next_report());
        assert!(matches!(
            worker.next_wake(arrival + SETTLE),
            DriveWake::OnCommand
        ));
        Ok(())
    }

    #[test]
    fn overflow_and_malformed_input_restart_only_the_affected_drive() -> anyhow::Result<()> {
        let mut drains = 0;
        let drain = move || {
            drains += 1;
            if drains == 2 {
                vec![TestChange::Lost(LostChanges::QueueOverflow)]
            } else {
                Vec::new()
            }
        };
        let folder = crate::fixture::tempdir()?;
        let mut worker = Worker::with_watch(folder, DriveWatch::test_with_drain(drain));
        let first = worker.complete_walk();
        let mut other = Worker::new();
        other.complete_walk();

        let now = Instant::now();
        fs::write(worker.folder.path().join("file"), vec![1; 8192])?;
        worker.note_folder(worker.folder.path(), now);
        worker
            .watch()
            .inject(TestChange::Lost(LostChanges::QueueOverflow), now);
        worker.check(now + SETTLE);
        for _ in 0..2 {
            let walking = worker.next_report();
            assert_eq!(walking.state, DriveState::Rewalking(first));
            let record = serde_json::to_value(walking)?;
            assert!(
                record["folders"]
                    .get(worker.folder.path().to_string_lossy().as_ref())
                    .is_some()
            );
            worker.diagnostic("fanotify queue overflow");
        }
        worker.check_ready(worker.next_report());
        assert!(worker.diagnostics.try_recv().is_err());
        other.verify_follow("overflow", now);

        let later = now + SETTLE * 2;
        worker.watch().inject_buffer(&[1], later);
        worker.check(later + SETTLE);
        assert!(matches!(
            worker.next_report().state,
            DriveState::Rewalking(_)
        ));
        worker.check_ready(worker.next_report());
        worker.diagnostic("malformed fanotify buffer: short event metadata");
        assert!(worker.diagnostics.try_recv().is_err());
        other.verify_follow("malformed", later);
        Ok(())
    }

    #[test]
    fn a_reader_failure_replaces_only_its_watch_and_can_recover_from_an_install_failure()
    -> anyhow::Result<()> {
        for install_fails in [false, true] {
            let mut attempts = 0;
            let install = move || {
                attempts += 1;
                if install_fails && attempts == 2 {
                    return Err(WatchFailure::Mark(Errno::PERM.into()));
                }
                Ok(DriveWatch::test())
            };
            let folder = crate::fixture::tempdir()?;
            let mut worker =
                Worker::with_installer(folder, WatchInstaller::Test(Box::new(install)));
            let first = worker.complete_walk();
            let mut other = Worker::new();
            other.complete_walk();
            let now = Instant::now();

            worker.watch().fail_reader(Errno::IO.into());
            worker.check(now);
            worker.diagnostic("cannot read fanotify");
            assert!(worker.diagnostics.try_recv().is_err());
            let report = worker.next_report();
            if install_fails {
                assert!(matches!(
                    &report.state,
                    DriveState::Error { message, history: WalkHistory::LastCompleted(time) }
                        if *time == first && message.starts_with("cannot mark the filesystem with fanotify:")
                ));
                let record = worker.check_du(report);
                assert_eq!(record["state"], "error");
                assert!(record["error"].as_str().is_some_and(|message| {
                    message.starts_with("cannot mark the filesystem with fanotify:")
                }));
                assert_eq!(record["walked_at"], serde_json::to_value(first)?);
                worker.complete_walk();
            } else {
                assert_eq!(report.state, DriveState::Rewalking(first));
                worker.check_ready(worker.next_report());
            }
            worker.verify_follow("new watch", now);
            other.verify_follow("reader", now);
        }
        Ok(())
    }
}
