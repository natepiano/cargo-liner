//! Runs the measures of one configured root.

use std::path::PathBuf;
use std::sync::Weak;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;

#[cfg(test)]
pub(super) use self::tests::du_bytes;
use super::MeasureLimits;
use super::tracked::MeasurePass;
use super::tracked::TrackedFolders;
use super::tracked::WalkWork;
use crate::drive::Drive;
use crate::drive::DriveCommand;
use crate::drive::DriveWake;
use crate::drive::DriveWork;
use crate::drive::Reporter;
use crate::drive::Stopped;
use crate::follow;
use crate::follow::BatchDue;
use crate::follow::ChangeBatch;
use crate::follow::DirectoryChanges;
use crate::follow::DriveWatch;
use crate::follow::FilesystemWatches;
use crate::follow::WatchArrival;
use crate::follow::WatchFailure;
use crate::output::DriveState;
use crate::output::UnixSeconds;
use crate::output::WalkHistory;
use crate::roots::Depth;

/// Whether the root has finished a walk and which work it can do.
enum MeasureSession {
    Closed {
        history: WalkHistory,
        folders: TrackedFolders,
    },
    Open {
        root:     OpenMeasure,
        progress: MeasureProgress,
    },
}

/// The view and the samples of an open root.
struct OpenMeasure {
    drive:   Drive,
    watch:   DriveWatch,
    folders: TrackedFolders,
}

#[derive(Clone, Copy)]
enum MeasureProgress {
    FirstWalk { completion_passes: u8 },
    Rewalking(UnixSeconds),
    Following(UnixSeconds),
}

impl MeasureProgress {
    const fn history(self) -> WalkHistory {
        match self {
            Self::FirstWalk { .. } => WalkHistory::NeverCompleted,
            Self::Rewalking(time) | Self::Following(time) => WalkHistory::LastCompleted(time),
        }
    }

    const fn state(self) -> DriveState {
        match self {
            Self::Following(time) => DriveState::Ready(time),
            _ => DriveState::walking(self.history()),
        }
    }
}

/// The worker of a root with measure mode.
pub(crate) struct MeasureWorker {
    reporter: Reporter,
    limits:   MeasureLimits,
    settle:   Duration,
    depth:    Depth,
    watches:  FilesystemWatches,
    commands: Weak<Sender<DriveCommand>>,
    session:  MeasureSession,
}

enum MeasureStep {
    Continue,
    CompleteFirstWalk,
    Reopen,
    RetryBatch,
}

impl MeasureWorker {
    pub(crate) fn new(
        reporter: Reporter,
        limits: MeasureLimits,
        settle: Duration,
        depth: Depth,
        watches: FilesystemWatches,
        commands: Weak<Sender<DriveCommand>>,
    ) -> Self {
        Self {
            reporter,
            limits,
            settle,
            depth,
            watches,
            commands,
            session: MeasureSession::Closed {
                history: WalkHistory::NeverCompleted,
                folders: TrackedFolders::default(),
            },
        }
    }

    pub(crate) fn run(mut self, received: &Receiver<DriveCommand>) {
        let mut result = self.walk();
        loop {
            let (wake, pass) = match result {
                Err(Stopped) => return,
                Ok(MeasureStep::Reopen) => {
                    result = self.rewalk();
                    continue;
                },
                Ok(MeasureStep::RetryBatch) => {
                    let failed = Instant::now();
                    loop {
                        let remaining = self.settle.saturating_sub(failed.elapsed());
                        if remaining.is_zero() {
                            break;
                        }
                        match DriveWork::receive(received, &DriveWake::After(remaining)) {
                            DriveWork::Closed => return,
                            DriveWork::Rewalk { excluded } => {
                                self.set_exclusions(excluded);
                                break;
                            },
                            // The rewalk covers changes during the delay.
                            DriveWork::CheckChanges => (),
                        }
                    }
                    result = self.rewalk();
                    continue;
                },
                Ok(MeasureStep::Continue) => {
                    let wake = match &self.session {
                        MeasureSession::Closed { .. } => DriveWake::OnCommand,
                        MeasureSession::Open { root, .. } => {
                            root.next_wake(self.settle, Instant::now())
                        },
                    };
                    (wake, MeasurePass::Scheduled)
                },
                Ok(MeasureStep::CompleteFirstWalk) => (
                    DriveWake::After(Duration::ZERO),
                    MeasurePass::FirstWalkCompletion,
                ),
            };
            result = match DriveWork::receive(received, &wake) {
                DriveWork::Closed => return,
                DriveWork::Rewalk { excluded } => {
                    self.set_exclusions(excluded);
                    self.rewalk()
                },
                DriveWork::CheckChanges => self.step(pass),
            };
        }
    }

    fn set_exclusions(&mut self, excluded: Vec<PathBuf>) {
        let folders = match &mut self.session {
            MeasureSession::Closed { folders, .. }
            | MeasureSession::Open {
                root: OpenMeasure { folders, .. },
                ..
            } => folders,
        };
        folders.invalidate_boundaries(&self.reporter.mount, &self.reporter.excluded, &excluded);
        self.reporter.excluded = excluded;
    }

    fn open(&self) -> anyhow::Result<(Drive, DriveWatch)> {
        let drive = Drive::open_root(&self.reporter.mount, self.reporter.excluded.clone())
            .context("cannot open the drive")?;
        let watch = drive.watch_filesystem(&self.watches, self.commands.clone())?;
        Ok((drive, watch))
    }

    fn rewalk(&mut self) -> Result<MeasureStep, Stopped> {
        self.reporter.start_attempt()?;
        self.walk()
    }

    fn walk(&mut self) -> Result<MeasureStep, Stopped> {
        // Subscribe the new view before dropping the old subscription.
        self.walk_opened(self.open())
    }

    fn walk_opened(
        &mut self,
        opened: anyhow::Result<(Drive, DriveWatch)>,
    ) -> Result<MeasureStep, Stopped> {
        let old = std::mem::replace(
            &mut self.session,
            MeasureSession::Closed {
                history: WalkHistory::NeverCompleted,
                folders: TrackedFolders::default(),
            },
        );
        let (history, mut folders) = match old {
            MeasureSession::Closed { history, folders } => (history, folders),
            MeasureSession::Open { root, progress } => (progress.history(), root.folders),
        };
        match opened.and_then(|(drive, watch)| {
            folders.discover(&drive, self.depth)?;
            Ok((drive, watch))
        }) {
            Ok((drive, watch)) => {
                folders.dirty_all();
                let progress = match history {
                    // Allow bounded catch-up for changes during the initial reads.
                    WalkHistory::NeverCompleted => MeasureProgress::FirstWalk {
                        completion_passes: 2,
                    },
                    WalkHistory::LastCompleted(time) => MeasureProgress::Rewalking(time),
                };
                self.reporter
                    .send(progress.state(), folders.sizes(&self.reporter.mount))?;
                self.session = MeasureSession::Open {
                    root: OpenMeasure {
                        drive,
                        watch,
                        folders,
                    },
                    progress,
                };
                self.step(MeasurePass::Scheduled)
            },
            Err(error) => {
                self.reporter.send(
                    DriveState::error(format_args!("{error:#}"), history),
                    folders.sizes(&self.reporter.mount),
                )?;
                self.session = MeasureSession::Closed { history, folders };
                Ok(MeasureStep::Continue)
            },
        }
    }

    fn step(&mut self, pass: MeasurePass) -> Result<MeasureStep, Stopped> {
        let MeasureSession::Open { root, progress } = &mut self.session else {
            return Ok(MeasureStep::Continue);
        };
        match root.watch.take_due(Instant::now(), self.settle) {
            Ok(BatchDue::AwaitingSettle) => (),
            Ok(BatchDue::Ready(batch)) => {
                match root.note_changes(&self.reporter, self.depth, batch) {
                    Ok(Changes::Applied) => (),
                    Ok(Changes::Lost) => return Ok(MeasureStep::Reopen),
                    Err(error) => {
                        self.reporter.diagnostic(&error);
                        publish_failure(&self.reporter, &root.folders, progress.history(), &error)?;
                        return Ok(MeasureStep::RetryBatch);
                    },
                }
            },
            Err(error) => return Ok(reader_failed(&self.reporter, &error)),
        }
        if let Err(error) = root
            .folders
            .scan_due(&root.drive, self.depth, self.limits, pass)
        {
            return publish_failure(&self.reporter, &root.folders, progress.history(), &error);
        }
        if !matches!(progress, MeasureProgress::Following(_)) {
            let mut work = root.folders.walk_work();
            // A later part can reveal a new link to a part that we already read.
            if matches!(work, WalkWork::AllCurrent)
                || (matches!(work, WalkWork::PendingUpdates)
                    && matches!(
                        progress,
                        MeasureProgress::FirstWalk {
                            completion_passes: 1..,
                        }
                    ))
            {
                let batch = match root.watch.drain() {
                    Ok(batch) => batch,
                    Err(error) => return Ok(reader_failed(&self.reporter, &error)),
                };
                match root.note_changes(&self.reporter, self.depth, batch) {
                    Ok(Changes::Applied) => (),
                    Ok(Changes::Lost) => return Ok(MeasureStep::Reopen),
                    Err(error) => {
                        self.reporter.diagnostic(&error);
                        publish_failure(&self.reporter, &root.folders, progress.history(), &error)?;
                        return Ok(MeasureStep::RetryBatch);
                    },
                }
                // After scan_due, note_changes can process a directory creation
                // and add a tracked folder in the UnreadThisWalk state.
                work = root.folders.walk_work();
                if let MeasureProgress::FirstWalk { completion_passes } = progress
                    && *completion_passes > 0
                    && !matches!(work, WalkWork::AllCurrent)
                {
                    *completion_passes -= 1;
                    return Ok(MeasureStep::CompleteFirstWalk);
                }
            }
            if !matches!(work, WalkWork::UnreadThisWalk) && root.folders.refusal().is_none() {
                *progress = MeasureProgress::Following(UnixSeconds::now());
            }
        }
        let state = root.folders.refusal().map_or_else(
            || progress.state(),
            |error| DriveState::error(error, progress.history()),
        );
        self.reporter
            .send(state, root.folders.sizes(&self.reporter.mount))?;
        Ok(MeasureStep::Continue)
    }
}

enum Changes {
    Applied,
    Lost,
}

fn reader_failed(reporter: &Reporter, error: &WatchFailure) -> MeasureStep {
    reporter.diagnostic(error);
    MeasureStep::Reopen
}

fn publish_failure(
    reporter: &Reporter,
    folders: &TrackedFolders,
    history: WalkHistory,
    error: &impl std::fmt::Display,
) -> Result<MeasureStep, Stopped> {
    reporter.send(
        DriveState::error(error, history),
        folders.sizes(&reporter.mount),
    )?;
    Ok(MeasureStep::Continue)
}

impl OpenMeasure {
    fn next_wake(&self, settle: Duration, now: Instant) -> DriveWake {
        let measure = self.folders.next_wake(now);
        match self.watch.arrival() {
            WatchArrival::Idle => measure,
            WatchArrival::ChangedAt(first) => {
                measure.earlier(follow::settle_remaining(first, now, settle))
            },
            WatchArrival::ReaderFailed => DriveWake::After(Duration::ZERO),
        }
    }

    fn note_changes(
        &mut self,
        reporter: &Reporter,
        depth: Depth,
        batch: ChangeBatch,
    ) -> std::io::Result<Changes> {
        match batch {
            ChangeBatch::Pending {
                folders,
                links,
                link_count_changes,
                directories,
                targets,
                ..
            } => {
                if let DirectoryChanges::Entries(parents) = directories {
                    self.folders.note_topology(&self.drive, depth, parents)?;
                    self.folders.dirty_moved_folders(&targets);
                }
                self.folders.dirty_directories(&self.drive, folders)?;
                self.folders.dirty_link_holders(&links);
                self.folders.note_link_count_changes(&link_count_changes)?;
            },
            ChangeBatch::Lost(cause) => {
                reporter.diagnostic(&cause);
                return Ok(Changes::Lost);
            },
            ChangeBatch::Empty => (),
        }
        Ok(Changes::Applied)
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::fs::File;
    use std::os::fd::AsFd;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Weak;
    use std::time::Duration;
    use std::time::Instant;
    use std::time::SystemTime;

    use serde_json::Value;

    use super::MeasureProgress;
    use super::MeasureSession;
    use super::MeasureStep;
    use super::MeasureWorker;
    use super::OpenMeasure;
    use crate::drive::Drive;
    use crate::drive::Reporter;
    use crate::file_handle::FileHandle;
    use crate::follow::BatchDue;
    use crate::follow::ChangeBatch;
    use crate::follow::DriveWatch;
    use crate::follow::EventName;
    use crate::follow::FilesystemWatches;
    use crate::follow::Operation;
    use crate::follow::TargetChange;
    use crate::follow::TargetKind;
    use crate::follow::TestChange;
    use crate::measure::MeasureLimits;
    use crate::measure::scan;
    use crate::measure::tracked::MeasurePass;
    use crate::measure::tracked::TrackedFolders;
    use crate::output::DriveState;
    use crate::output::FolderSampleLookup;
    use crate::output::FolderSizes;
    use crate::output::UnixSeconds;
    use crate::roots::Depth;

    #[test]
    fn a_refusal_keeps_the_settle_time_while_a_sibling_waits() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let parent = directory.path();
        let refused = parent.join("refused");
        let sibling = Path::new("sibling");
        fs::create_dir(&refused)?;
        fs::create_dir(parent.join(sibling))?;
        let drive = Drive::folder(parent)?;
        let depth = Depth::Children;
        let limits = MeasureLimits::new(Duration::from_secs(60), 1.0)?;
        let settle = Duration::from_secs(10);
        let mut folders = TrackedFolders::default();
        folders.discover(&drive, depth)?;
        fs::set_permissions(&refused, fs::Permissions::from_mode(0o000))?;
        folders.scan_due(&drive, depth, limits, MeasurePass::Scheduled)?;
        assert!(folders.retry_folder(sibling));

        let (reporter, reports) = Reporter::measure_fixture(parent.to_path_buf(), depth);
        let mut worker = MeasureWorker::new(
            reporter,
            limits,
            settle,
            depth,
            FilesystemWatches::default(),
            Weak::new(),
        );
        let watch = DriveWatch::test();
        let handle = drive.root_handle()?;
        let arrival = Instant::now();
        watch.inject(TestChange::Folder(handle), arrival);
        worker.session = MeasureSession::Open {
            root:     OpenMeasure {
                drive,
                watch,
                folders,
            },
            progress: MeasureProgress::Rewalking(UnixSeconds::from(SystemTime::UNIX_EPOCH)),
        };
        let result = worker.step(MeasurePass::Scheduled);
        fs::set_permissions(&refused, fs::Permissions::from_mode(0o700))?;
        assert!(result.is_ok());
        let report = serde_json::to_value(reports.try_recv()?.report)?;
        assert_eq!(report["state"], "error");
        let MeasureSession::Open { root, .. } = &worker.session else {
            anyhow::bail!("the measure root closed");
        };
        assert!(matches!(
            root.watch.take_due(arrival + settle, settle)?,
            BatchDue::Ready(ChangeBatch::Pending { folders, .. }) if folders.contains(&handle)
        ));
        Ok(())
    }

    fn reported_bytes(sizes: &FolderSizes, path: &Path) -> anyhow::Result<u64> {
        let FolderSampleLookup::Present(sample) = sizes.get(path) else {
            anyhow::bail!("the report omitted {}", path.display());
        };
        Ok(sample.bytes())
    }

    pub(in crate::measure) fn du_bytes(path: &Path) -> anyhow::Result<u64> {
        let output = Command::new("du").args(["-sx", "-B1"]).arg(path).output()?;
        assert!(output.status.success(), "{output:?}");
        let line = String::from_utf8(output.stdout)?;
        Ok(line.split_once('\t').expect("read the du size").0.parse()?)
    }

    fn inject_move(watch: &DriveWatch, parent: FileHandle, target: FileHandle, destination: &str) {
        let inject = |operation, name| {
            watch.inject(
                TestChange::Target(
                    target,
                    TargetChange {
                        operation,
                        parent,
                        name: EventName::Named(name),
                        kind: TargetKind::Directory,
                    },
                ),
                Instant::now(),
            );
        };
        inject(Operation::MoveFrom, c"a".to_owned());
        inject(Operation::MoveTo, c"b".to_owned());
        if destination == "a" {
            inject(Operation::MoveFrom, c"b".to_owned());
            inject(Operation::MoveTo, c"a".to_owned());
        }
    }

    #[test]
    fn a_move_between_discovery_and_read_repairs_each_replaced_part() -> anyhow::Result<()> {
        for (depth, destination, part) in [
            (Depth::Children, "b", "b"),
            (Depth::Children, "a", "a"),
            (Depth::Grandchildren, "b", "b/x"),
        ] {
            let directory = tempfile::tempdir()?;
            let root = directory.path();
            let original = root.join("a");
            let moved = root.join("b");
            let child = if depth == Depth::Grandchildren {
                "x"
            } else {
                ""
            };
            fs::create_dir_all(original.join(child))?;
            fs::write(original.join(child).join("file"), [1; 8192])?;
            let drive = Drive::folder(root)?;
            let parent = drive.root_handle()?;
            let target = FileHandle::of_open(File::open(&original)?.as_fd())?;
            let mut folders = TrackedFolders::default();
            folders.discover(&drive, depth)?;
            fs::rename(&original, &moved)?;
            fs::create_dir_all(original.join(child))?;
            let limits = MeasureLimits::new(Duration::from_nanos(1), 1.0)?;
            let pass = MeasurePass::Scheduled;
            folders.scan_due(&drive, depth, limits, pass)?;
            if destination == "a" {
                fs::remove_dir(&original)?;
                fs::rename(&moved, &original)?;
            }
            let (reporter, reports) = Reporter::measure_fixture(root.to_path_buf(), depth);
            let mut worker = MeasureWorker::new(
                reporter,
                limits,
                Duration::ZERO,
                depth,
                FilesystemWatches::default(),
                Weak::new(),
            );
            let watch = DriveWatch::test();
            // First deliver only the parent change. This leaves the replacement size in the report.
            watch.inject(TestChange::DirectoryEntry(parent), Instant::now());
            worker.session = MeasureSession::Open {
                root:     OpenMeasure {
                    drive,
                    watch,
                    folders,
                },
                progress: MeasureProgress::Following(UnixSeconds::now()),
            };
            assert!(matches!(worker.step(pass), Ok(MeasureStep::Continue)));
            let stale = reports.try_recv()?.report.folders;
            let affected = root.join(part);
            assert_ne!(
                reported_bytes(&stale, &affected)?,
                du_bytes(&affected)?,
                "{part}"
            );

            let MeasureSession::Open { root: opened, .. } = &worker.session else {
                anyhow::bail!("the root closed");
            };
            inject_move(&opened.watch, parent, target, destination);
            assert!(matches!(worker.step(pass), Ok(MeasureStep::Continue)));
            let updated = reports.try_recv()?.report.folders;
            for path in affected
                .ancestors()
                .take_while(|path| path.starts_with(root))
            {
                assert_eq!(
                    reported_bytes(&updated, path)?,
                    du_bytes(path)?,
                    "{}",
                    path.display()
                );
            }
            if destination == "b" {
                for path in [original.clone(), original.join(child)] {
                    assert_eq!(reported_bytes(&updated, &path)?, du_bytes(&path)?);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn a_failed_batch_requires_a_rewalk_that_recovers_the_changed_size() -> anyhow::Result<()> {
        enum Delivery {
            Settled,
            Drain,
        }
        for delivery in [Delivery::Settled, Delivery::Drain] {
            let directory = tempfile::tempdir()?;
            let root = directory.path();
            // The live mount and the open folder have different devices.
            let drive = Drive::folder_with_report_path(root, Path::new("/proc"))?;
            let handle = drive.root_handle()?;
            let depth = Depth::Root;
            let limits = MeasureLimits::new(Duration::from_nanos(1), 1.0)?;
            let mut folders = TrackedFolders::default();
            folders.discover(&drive, depth)?;
            let pass = MeasurePass::Scheduled;
            folders.scan_due(&drive, depth, limits, pass)?;
            fs::write(root.join("file"), [1; 8192])?;
            let watch = match delivery {
                Delivery::Settled => {
                    let watch = DriveWatch::test();
                    watch.inject(TestChange::Folder(handle), Instant::now());
                    watch
                },
                Delivery::Drain => {
                    DriveWatch::test_with_drain(move || vec![TestChange::Folder(handle)])
                },
            };
            let (reporter, reports) = Reporter::measure_fixture(root.to_path_buf(), depth);
            let mut worker = MeasureWorker::new(
                reporter,
                limits,
                Duration::ZERO,
                depth,
                FilesystemWatches::default(),
                Weak::new(),
            );
            worker.session = MeasureSession::Open {
                root:     OpenMeasure {
                    drive,
                    watch,
                    folders,
                },
                progress: MeasureProgress::Rewalking(UnixSeconds::now()),
            };
            assert!(matches!(worker.step(pass), Ok(MeasureStep::RetryBatch)));
            assert!(matches!(
                reports.try_recv()?.report.state,
                DriveState::Error { .. }
            ));
            let reopened = (Drive::folder(root)?, DriveWatch::test());
            assert!(matches!(
                worker.walk_opened(Ok(reopened)),
                Ok(MeasureStep::Continue)
            ));
            let walking = reports.try_recv()?.report;
            let ready = reports.try_recv()?.report;
            assert!(matches!(ready.state, DriveState::Ready(_)));
            let total = du_bytes(root)?;
            assert_ne!(reported_bytes(&walking.folders, root)?, total);
            assert_eq!(reported_bytes(&ready.folders, root)?, total);
        }
        Ok(())
    }

    fn du_total_for_both_roots(root: &Path, outside: &Path) -> anyhow::Result<u64> {
        let output = Command::new("du")
            .args(["-scx", "-B1"])
            .arg(root)
            .arg(outside)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let totals = String::from_utf8(output.stdout)?;
        let total = totals
            .lines()
            .next_back()
            .expect("read the du total")
            .split_once('\t')
            .expect("read the du size")
            .0;
        Ok(total.parse()?)
    }

    #[test]
    fn a_link_count_change_finds_the_first_name_without_a_create_in_its_batch() -> anyhow::Result<()>
    {
        enum LinkEvent {
            ChangeOnly,
            ChangeAfterCreate,
            UnsupportedHandle,
        }
        for event in [
            LinkEvent::ChangeOnly,
            LinkEvent::ChangeAfterCreate,
            LinkEvent::UnsupportedHandle,
        ] {
            let directory = tempfile::tempdir()?;
            let root = directory.path().join("root");
            let outside = directory.path().join("outside");
            let quiet = root.join("quiet");
            fs::create_dir_all(&quiet)?;
            fs::create_dir(&outside)?;
            let file = quiet.join("original");
            fs::write(&file, [1; 8192])?;
            let target = match event {
                LinkEvent::UnsupportedHandle => FileHandle::from_event(2, &[1; 8])?,
                LinkEvent::ChangeOnly | LinkEvent::ChangeAfterCreate => {
                    FileHandle::of_open(File::open(&file)?.as_fd())?
                },
            };
            let drive = Drive::folder(&root)?;
            let other = Drive::folder(&outside)?;
            let parent = other.root_handle()?;
            let depth = Depth::Children;
            let mut folders = TrackedFolders::default();
            folders.discover(&drive, depth)?;
            // Cache the outside parent so this test needs no privileged handle open.
            folders.cache_outside_directory(parent);
            let (reporter, reports) = Reporter::measure_fixture(root.clone(), depth);
            let mut worker = MeasureWorker::new(
                reporter,
                MeasureLimits::new(Duration::from_nanos(1), 1.0)?,
                Duration::ZERO,
                depth,
                FilesystemWatches::default(),
                Weak::new(),
            );
            worker.session = MeasureSession::Open {
                root:     OpenMeasure {
                    drive,
                    watch: DriveWatch::test(),
                    folders,
                },
                progress: MeasureProgress::FirstWalk {
                    completion_passes: 2,
                },
            };
            let pass = MeasurePass::Scheduled;
            assert!(matches!(worker.step(pass), Ok(MeasureStep::Continue)));
            assert!(matches!(
                reports.try_recv()?.report.state,
                DriveState::Ready(_)
            ));

            fs::hard_link(&file, outside.join("second"))?;
            let total = du_total_for_both_roots(&root, &outside)?;
            let mut combined = scan::measure(&other, Path::new(""), Depth::Root)
                .expect("measure the other root")
                .sample;
            let mut deliver = |change| -> anyhow::Result<_> {
                let MeasureSession::Open { root, .. } = &worker.session else {
                    anyhow::bail!("the measure root closed");
                };
                root.watch.inject(change, Instant::now());
                assert!(matches!(worker.step(pass), Ok(MeasureStep::Continue)));
                let report = reports.try_recv()?.report;
                assert!(matches!(report.state, DriveState::Ready(_)));
                Ok(report.folders)
            };
            if matches!(event, LinkEvent::ChangeAfterCreate) {
                deliver(TestChange::Target(
                    target,
                    TargetChange {
                        operation: Operation::Create,
                        parent,
                        name: EventName::Named(c"second".to_owned()),
                        kind: TargetKind::File,
                    },
                ))?;
            }
            let updated = deliver(TestChange::LinkedFile(target, Operation::Change))?;
            let FolderSampleLookup::Present(sample) = updated.get(&root) else {
                anyhow::bail!("the report omitted the root");
            };
            combined.include(sample);
            assert_eq!(combined.bytes(), total);
        }
        Ok(())
    }

    #[test]
    fn the_first_ready_sum_counts_a_link_from_a_later_part_once() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let parent = directory.path();
        let first = parent.join("first");
        let later = parent.join("later");
        fs::create_dir(&first)?;
        fs::create_dir(&later)?;
        fs::write(first.join("file"), [1; 8192])?;
        let drive = Drive::folder(parent)?;
        let depth = Depth::Children;
        let limits = MeasureLimits::new(Duration::from_secs(60), 1.0)?;
        let mut folders = TrackedFolders::default();
        folders.discover(&drive, depth)?;
        folders.scan_due(&drive, depth, limits, MeasurePass::Scheduled)?;

        // Only the later part can reveal the new link during this pass.
        fs::hard_link(first.join("file"), later.join("link"))?;
        assert!(folders.retry_folder(Path::new("later")));
        let (reporter, reports) = Reporter::measure_fixture(parent.to_path_buf(), depth);
        let mut worker = MeasureWorker::new(
            reporter,
            limits,
            Duration::ZERO,
            depth,
            FilesystemWatches::default(),
            Weak::new(),
        );
        worker.session = MeasureSession::Open {
            root:     OpenMeasure {
                drive,
                watch: DriveWatch::test(),
                folders,
            },
            progress: MeasureProgress::FirstWalk {
                completion_passes: 1,
            },
        };
        let pass = MeasurePass::FirstWalkCompletion;
        assert!(matches!(
            worker.step(pass),
            Ok(MeasureStep::CompleteFirstWalk)
        ));
        assert!(matches!(worker.step(pass), Ok(MeasureStep::Continue)));
        let report = serde_json::to_value(reports.try_recv()?.report)?;
        assert_eq!(report["state"], "ready");
        let output = Command::new("du")
            .args(["-sx", "-B1"])
            .arg(parent)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let size = String::from_utf8(output.stdout)?;
        let bytes: u64 = size.split_once('\t').expect("read the du size").0.parse()?;
        assert_eq!(
            report["folders"][parent.to_string_lossy().as_ref()]["bytes"],
            bytes
        );
        Ok(())
    }

    #[test]
    fn a_child_retry_clears_the_refusal_and_updates_the_parent_sum() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let parent = directory.path();
        let child = parent.join("child");
        let depth = Depth::Children;
        let limits = MeasureLimits::new(Duration::from_nanos(1), 1.0)?;
        let pass = MeasurePass::FirstWalkCompletion;
        fs::create_dir(&child)?;
        let drive = Drive::folder(parent)?;
        let mut folders = TrackedFolders::default();
        folders.discover(&drive, depth)?;
        folders.scan_due(&drive, depth, limits, pass)?;
        let last_walk = UnixSeconds::from(SystemTime::UNIX_EPOCH);
        let (reporter, reports) = Reporter::measure_fixture(parent.to_path_buf(), depth);
        let mut worker = MeasureWorker::new(
            reporter,
            limits,
            Duration::ZERO,
            depth,
            FilesystemWatches::default(),
            Weak::new(),
        );
        let (parent_name, child_name) = (parent.to_string_lossy(), child.to_string_lossy());
        let next_report =
            || -> anyhow::Result<Value> { Ok(serde_json::to_value(reports.try_recv()?.report)?) };
        let initial = serde_json::to_value(folders.sizes(parent))?;

        fs::write(child.join("file"), [1; 8192])?;
        fs::set_permissions(&child, fs::Permissions::from_mode(0o000))?;
        folders.dirty_all();
        worker.session = MeasureSession::Open {
            root:     OpenMeasure {
                drive,
                watch: DriveWatch::test(),
                folders,
            },
            progress: MeasureProgress::Rewalking(last_walk),
        };
        let result = worker.step(pass);
        fs::set_permissions(&child, fs::Permissions::from_mode(0o700))?;
        assert!(result.is_ok());
        let refused = next_report()?;
        assert_eq!(refused["state"], "error");
        assert_eq!(refused["walked_at"], serde_json::to_value(last_walk)?);
        let refusals = refused["refusals"].as_array().expect("read the refusals");
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0]["path"], child_name.as_ref());

        assert_eq!(
            refused["folders"][parent_name.as_ref()],
            initial[parent_name.as_ref()]
        );
        retry(&mut worker, Path::new("child"), pass);
        let child_recovered = next_report()?;
        assert_eq!(child_recovered["state"], "ready");
        assert_ne!(child_recovered["walked_at"], refused["walked_at"]);
        assert!(
            child_recovered["refusals"]
                .as_array()
                .is_some_and(Vec::is_empty)
        );
        let new_parent = &child_recovered["folders"][parent_name.as_ref()]["bytes"];
        let old_parent = initial[parent_name.as_ref()]["bytes"]
            .as_u64()
            .expect("read the initial parent size");
        let old_child = initial[child_name.as_ref()]["bytes"]
            .as_u64()
            .expect("read the initial child size");
        let new_child = child_recovered["folders"][child_name.as_ref()]["bytes"]
            .as_u64()
            .expect("read the new child size");
        assert!(new_child > old_child);
        assert_eq!(new_child, du_bytes(&child)?);
        assert_eq!(*new_parent, du_bytes(parent)?);
        assert_eq!(*new_parent, old_parent + new_child - old_child);
        Ok(())
    }

    fn retry(worker: &mut MeasureWorker, path: &Path, pass: MeasurePass) {
        let folders = match &mut worker.session {
            MeasureSession::Open { root, .. } => Some(&mut root.folders),
            MeasureSession::Closed { .. } => None,
        }
        .expect("the measure root is open");
        assert!(folders.retry_folder(path));
        assert!(worker.step(pass).is_ok());
    }
}
