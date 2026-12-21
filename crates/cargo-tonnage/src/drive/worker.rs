use std::fmt::Display;
use std::io;
use std::io::Error;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::SendError;
use std::sync::mpsc::Sender;
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

#[cfg(test)]
pub(super) use self::tests::SETTLE;
#[cfg(test)]
pub(super) use self::tests::Worker;
#[cfg(test)]
pub(super) use self::tests::du_bytes;
#[cfg(test)]
pub(super) use self::tests::handle;
use super::open_drive::DriveWake;
use super::open_drive::OpenDrive;
use super::open_drive::WatchInstaller;
use super::open_drive::WatchState;
use crate::constants::BINARY_NAME;
use crate::follow::FilesystemWatches;
use crate::measure::MeasureLimits;
use crate::measure::MeasureWorker;
use crate::output::DriveIndex;
use crate::output::DriveReport;
use crate::output::DriveState;
use crate::output::FolderSizes;
use crate::output::ReportUpdate;
use crate::output::WalkHistory;
use crate::roots::Depth;
use crate::roots::FollowMode;
use crate::roots::RootConfig;
use crate::text;

/// A request to the thread of a drive.
#[derive(Debug)]
pub(crate) enum DriveCommand {
    /// Walk the complete drive again.
    Rewalk {
        decision: Arc<Mutex<RewalkDecision>>,
        excluded: Vec<PathBuf>,
    },
    /// The watch has changes or a reader failure.
    Changed,
}

/// Whether every worker received its part of the request.
#[derive(Debug)]
pub(crate) enum RewalkDecision {
    Refused,
    Accepted,
}

/// The settings of each drive thread.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WorkerSettings {
    pub(crate) measure_limits: MeasureLimits,
    /// The time to collect changes before a scan.
    pub(crate) settle:         Duration,
}

/// The handle of the thread that measures one drive.
#[derive(Debug)]
pub(crate) struct DriveWorker {
    mount:    PathBuf,
    commands: Arc<Sender<DriveCommand>>,
}

pub(crate) struct StartedDrive {
    pub(crate) worker: DriveWorker,
    pub(crate) first:  DriveReport,
    pub(crate) thread: JoinHandle<()>,
}

impl DriveWorker {
    #[cfg(test)]
    pub(crate) fn from_channel(mount: PathBuf, commands: Sender<DriveCommand>) -> Self {
        Self {
            mount,
            commands: Arc::new(commands),
        }
    }

    /// Open the drive at `mount` and start its thread, which walks the drive.
    /// Give the worker and the first report of the drive.
    pub(crate) fn start(
        root: &RootConfig,
        index: DriveIndex,
        settings: WorkerSettings,
        reports: Sender<ReportUpdate>,
        watches: FilesystemWatches,
        excluded: Vec<PathBuf>,
    ) -> io::Result<StartedDrive> {
        let mount = root.path.clone();
        let reporter = Reporter {
            attempt_id: 1,
            mount: mount.clone(),
            index,
            depth: root.depth,
            follow: root.follow,
            reports,
            excluded,
            #[cfg(test)]
            diagnostics: mpsc::channel().0,
        };
        let (commands, received) = mpsc::channel();
        let commands = Arc::new(commands);
        let weak_commands = Arc::downgrade(&commands);
        let thread = thread::Builder::new().name(format!("root {}", mount.display()));
        let (first, thread) = match root.follow {
            FollowMode::Index => {
                let mut installer = WatchInstaller::Kernel {
                    watches,
                    commands: weak_commands,
                };
                let history = WalkHistory::NeverCompleted;
                let (session, state) = match OpenDrive::open(
                    &mount,
                    reporter.excluded.clone(),
                    reporter.depth,
                    &mut installer,
                ) {
                    Ok(opened) => {
                        let state = match &opened.watch {
                            WatchState::Following(_) => DriveState::FirstWalk,
                            WatchState::Failed(error) => DriveState::error(error, history),
                        };
                        (DriveSession::Open(opened), state)
                    },
                    Err(error) => (DriveSession::Closed, open_error(&error, history)),
                };
                let first = reporter.report(state, FolderSizes::unread_index(&mount));
                let drive = DriveThread {
                    reporter,
                    commands: received,
                    installer,
                    settle: settings.settle,
                    session,
                    history,
                };
                (first, thread.spawn(move || drive.run())?)
            },
            FollowMode::Measure => {
                let first = reporter.report(DriveState::FirstWalk, FolderSizes::unread(&mount));
                let worker = MeasureWorker::new(
                    reporter,
                    settings.measure_limits,
                    settings.settle,
                    root.depth,
                    watches,
                    weak_commands,
                );
                (first, thread.spawn(move || worker.run(&received))?)
            },
        };
        Ok(StartedDrive {
            worker: Self { mount, commands },
            first,
            thread,
        })
    }

    pub(crate) fn mount(&self) -> &Path { &self.mount }

    /// Ask the thread to walk the drive again.
    pub(crate) fn rewalk(&self, command: DriveCommand) -> Result<(), SendError<DriveCommand>> {
        self.commands.send(command)
    }
}

/// Whether the worker has a drive to walk.
enum DriveSession {
    Closed,
    Open(Box<OpenDrive>),
}

/// The drive thread cannot continue.
pub(crate) struct Stopped;

/// Sends the reports of one drive to the publisher.
pub(crate) struct Reporter {
    attempt_id:          u64,
    pub(crate) mount:    PathBuf,
    index:               DriveIndex,
    pub(super) depth:    Depth,
    follow:              FollowMode,
    reports:             Sender<ReportUpdate>,
    pub(crate) excluded: Vec<PathBuf>,
    #[cfg(test)]
    diagnostics:         Sender<String>,
}

impl Reporter {
    #[cfg(test)]
    pub(crate) fn measure_fixture(mount: PathBuf, depth: Depth) -> (Self, Receiver<ReportUpdate>) {
        let (reports, received) = mpsc::channel();
        let reporter = Self {
            attempt_id: 1,
            mount,
            index: DriveIndex(0),
            depth,
            follow: FollowMode::Measure,
            reports,
            excluded: Vec::new(),
            diagnostics: mpsc::channel().0,
        };
        (reporter, received)
    }

    pub(crate) const fn start_attempt(&mut self) -> Result<(), Stopped> {
        let Some(next) = self.attempt_id.checked_add(1) else {
            return Err(Stopped);
        };
        self.attempt_id = next;
        Ok(())
    }

    const fn report(&self, state: DriveState, folders: FolderSizes) -> DriveReport {
        DriveReport {
            attempt_id: self.attempt_id,
            depth: self.depth,
            follow: self.follow,
            state,
            folders,
        }
    }

    pub(crate) fn send(&self, state: DriveState, folders: FolderSizes) -> Result<(), Stopped> {
        self.send_with_exclusions(state, folders, &self.excluded)
    }

    pub(super) fn send_with_exclusions(
        &self,
        state: DriveState,
        folders: FolderSizes,
        excluded: &[PathBuf],
    ) -> Result<(), Stopped> {
        let update = ReportUpdate {
            drive:    self.index,
            excluded: excluded.to_vec(),
            report:   self.report(state, folders),
        };
        self.reports.send(update).map_err(|_| Stopped)
    }

    pub(crate) fn diagnostic(&self, cause: &impl Display) {
        let line = text::one_line(&format_args!(
            "{BINARY_NAME}: {}: {cause}",
            self.mount.display()
        ));
        eprintln!("{line}");
        #[cfg(test)]
        let _ = self.diagnostics.send(line);
    }
}

/// The thread that owns one root index.
struct DriveThread {
    reporter:  Reporter,
    commands:  Receiver<DriveCommand>,
    installer: WatchInstaller,
    settle:    Duration,
    session:   DriveSession,
    history:   WalkHistory,
}

impl DriveThread {
    fn run(mut self) {
        if self.first_walk().is_ok() {
            while self.step().is_ok() {}
        }
    }

    fn first_walk(&mut self) -> Result<(), Stopped> {
        if let DriveSession::Open(opened) = &self.session
            && matches!(opened.watch, WatchState::Following(_))
        {
            self.measure()?;
        }
        Ok(())
    }

    fn step(&mut self) -> Result<(), Stopped> {
        match self.receive() {
            DriveWork::Closed => Err(Stopped),
            DriveWork::Rewalk { excluded } => {
                self.reporter.excluded = excluded;
                self.rewalk()
            },
            DriveWork::CheckChanges => self.check_changes(Instant::now()),
        }
    }

    fn receive(&self) -> DriveWork {
        DriveWork::receive(&self.commands, &self.next_wake(Instant::now()))
    }

    fn next_wake(&self, now: Instant) -> DriveWake {
        match &self.session {
            DriveSession::Closed => DriveWake::OnCommand,
            DriveSession::Open(opened) => opened.next_wake(self.settle, now),
        }
    }

    fn check_changes(&mut self, now: Instant) -> Result<(), Stopped> {
        if self.next_wake(now).is_due()
            && let DriveSession::Open(opened) = &mut self.session
        {
            opened.scan_changes(
                &mut self.reporter,
                &mut self.history,
                self.settle,
                now,
                &mut self.installer,
            )?;
        }
        Ok(())
    }

    fn rewalk(&mut self) -> Result<(), Stopped> {
        self.reporter.start_attempt()?;
        let opened = self.installer.open_root(&self.reporter);
        let old = std::mem::replace(&mut self.session, DriveSession::Closed);
        let reopened = opened.and_then(|drive| match old {
            DriveSession::Open(opened) => {
                opened.reopen(drive, self.reporter.depth, &mut self.installer)
            },
            DriveSession::Closed => OpenDrive::new(drive, self.reporter.depth, &mut self.installer),
        });
        match reopened {
            Ok(opened) => self.session = DriveSession::Open(opened),
            Err(error) => {
                return self.reporter.send(
                    open_error(&error, self.history),
                    FolderSizes::unread_index(&self.reporter.mount),
                );
            },
        }
        self.measure()
    }

    fn measure(&mut self) -> Result<(), Stopped> {
        if let DriveSession::Open(opened) = &mut self.session {
            opened.measure(
                &mut self.reporter,
                &mut self.history,
                self.settle,
                &mut self.installer,
            )?;
        }
        Ok(())
    }
}

pub(crate) enum DriveWork {
    Closed,
    Rewalk { excluded: Vec<PathBuf> },
    CheckChanges,
}

impl DriveWork {
    pub(crate) fn receive(commands: &Receiver<DriveCommand>, wake: &DriveWake) -> Self {
        let received = match wake {
            DriveWake::OnCommand => commands.recv().map_err(|_| RecvTimeoutError::Disconnected),
            DriveWake::After(remaining) => commands.recv_timeout(*remaining),
        };
        let first = match received {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Self::Closed,
        };
        let mut work = Self::CheckChanges;
        for command in first.into_iter().chain(commands.try_iter()) {
            if let DriveCommand::Rewalk { decision, excluded } = command
                && matches!(
                    *decision
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                    RewalkDecision::Accepted
                )
            {
                work = Self::Rewalk { excluded };
            }
        }
        work
    }
}

fn open_error(error: &Error, history: WalkHistory) -> DriveState {
    DriveState::error(format_args!("cannot open the drive: {error}"), history)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::fs::File;
    use std::io;
    use std::os::fd::AsFd;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::sync::mpsc::Receiver;
    use std::sync::mpsc::RecvTimeoutError;
    use std::sync::mpsc::Sender;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;
    use std::time::SystemTime;

    use rustc_hash::FxHashSet;
    use serde_json::Value;
    use tempfile::TempDir;

    use super::DriveCommand;
    use super::DriveSession;
    use super::DriveThread;
    use super::DriveWake;
    use super::OpenDrive;
    use super::Reporter;
    use super::RewalkDecision;
    use super::WatchInstaller;
    use super::WatchState;
    use crate::drive::Drive;
    use crate::drive::index_root::IndexRoot;
    use crate::drive::index_samples::IndexRead;
    use crate::drive::index_samples::IndexSamples;
    use crate::drive::index_walk::DirectoryRead;
    use crate::drive::index_walk::IndexWalk;
    use crate::file_handle::FileHandle;
    use crate::follow::DriveWatch;
    use crate::follow::TestChange;
    use crate::output::DriveIndex;
    use crate::output::DriveReport;
    use crate::output::DriveState;
    use crate::output::ReportUpdate;
    use crate::output::UnixSeconds;
    use crate::output::WalkHistory;
    use crate::roots::Depth;
    use crate::roots::FollowMode;

    pub(in crate::drive) const SETTLE: Duration = Duration::from_millis(30);

    pub(in crate::drive) struct Worker {
        pub(in crate::drive) folder:      TempDir,
        thread:                           DriveThread,
        send:                             Sender<DriveCommand>,
        pub(in crate::drive) reports:     Receiver<ReportUpdate>,
        pub(in crate::drive) diagnostics: Receiver<String>,
    }

    impl Worker {
        pub(in crate::drive) fn new() -> Self {
            Self::with_installer(
                crate::fixture::tempdir().expect("make a drive folder"),
                WatchInstaller::Test(Box::new(|| Ok(DriveWatch::test()))),
            )
        }

        pub(in crate::drive) fn with_watch(folder: TempDir, watch: DriveWatch) -> Self {
            let mut watch = Some(watch);
            Self::with_installer(
                folder,
                WatchInstaller::Test(Box::new(move || Ok(watch.take().expect("install once")))),
            )
        }

        pub(in crate::drive) const fn history(&self) -> WalkHistory { self.thread.history }

        pub(in crate::drive) fn next_wake(&self, now: Instant) -> DriveWake {
            self.thread.next_wake(now)
        }

        pub(in crate::drive) fn with_installer(folder: TempDir, installer: WatchInstaller) -> Self {
            let drive = Drive::folder_fixture(folder.path()).expect("open the drive folder");
            Self::with_drive(folder, drive, installer)
        }

        pub(in crate::drive) fn with_kernel_paths(folder: TempDir) -> Self {
            let drive = Drive::open_root(folder.path(), Vec::new()).expect("open the indexed root");
            Self::with_drive(
                folder,
                drive,
                WatchInstaller::Test(Box::new(|| Ok(DriveWatch::test()))),
            )
        }

        fn with_drive(folder: TempDir, drive: Drive, mut installer: WatchInstaller) -> Self {
            let opened = OpenDrive::new(drive, Depth::Grandchildren, &mut installer)
                .expect("make the root index");
            let (send, commands) = mpsc::channel();
            let (updates, reports) = mpsc::channel();
            let (diagnostic, diagnostics) = mpsc::channel();
            let thread = DriveThread {
                reporter: Reporter {
                    attempt_id:  1,
                    mount:       folder.path().to_path_buf(),
                    index:       DriveIndex(0),
                    depth:       Depth::Grandchildren,
                    follow:      FollowMode::Index,
                    reports:     updates,
                    diagnostics: diagnostic,
                    excluded:    Vec::new(),
                },
                commands,
                installer,
                settle: SETTLE,
                session: DriveSession::Open(opened),
                history: WalkHistory::NeverCompleted,
            };
            Self {
                folder,
                thread,
                send,
                reports,
                diagnostics,
            }
        }

        pub(in crate::drive) fn opened(&self) -> &OpenDrive {
            match &self.thread.session {
                DriveSession::Open(opened) => Some(opened),
                DriveSession::Closed => None,
            }
            .expect("the test drive is open")
        }

        pub(in crate::drive) fn watch(&self) -> &DriveWatch {
            match &self.opened().watch {
                WatchState::Following(watch) => Some(watch),
                WatchState::Failed(_) => None,
            }
            .expect("the test drive has a watch")
        }

        pub(in crate::drive) fn note_folder(&self, path: &Path, at: Instant) {
            self.watch().inject(TestChange::Folder(handle(path)), at);
        }

        pub(in crate::drive) fn check(&mut self, now: Instant) {
            assert!(self.thread.check_changes(now).is_ok());
        }

        pub(in crate::drive) fn first_walk(&mut self) {
            assert!(self.thread.first_walk().is_ok());
        }

        pub(in crate::drive) fn rewalk(&mut self) {
            assert!(self.thread.rewalk().is_ok());
        }

        pub(in crate::drive) fn rewalk_excluding(&mut self, excluded: Vec<PathBuf>) {
            self.thread.reporter.excluded = excluded;
            self.rewalk();
        }

        pub(in crate::drive) fn complete_walk(&mut self) -> UnixSeconds {
            let expected = DriveState::walking(self.thread.history);
            self.rewalk();
            assert_eq!(self.next_report().state, expected);
            let time = self.check_ready(self.next_report());
            assert_eq!(self.thread.history, WalkHistory::LastCompleted(time));
            time
        }

        pub(in crate::drive) fn next_report(&self) -> DriveReport {
            self.reports.try_recv().expect("read the report").report
        }

        pub(in crate::drive) fn check_ready(&self, report: DriveReport) -> UnixSeconds {
            let time = match report.state {
                DriveState::Ready(time) => Some(time),
                _ => None,
            }
            .expect("a ready drive has a completion time");
            let record = self.check_du(report);
            assert_eq!(
                record["walked_at"],
                serde_json::to_value(time).expect("serialize the time")
            );
            time
        }

        pub(in crate::drive) fn check_du(&self, report: DriveReport) -> Value {
            let record = serde_json::to_value(report).expect("serialize the report");
            let mount = self.folder.path();
            assert_eq!(
                record["folders"][mount.to_string_lossy().as_ref()]["bytes"],
                du_bytes(mount)
            );
            record
        }

        pub(in crate::drive) fn diagnostic(&self, cause: &str) -> String {
            let line = self.diagnostics.try_recv().expect("read the diagnostic");
            assert!(
                line.contains(self.folder.path().to_string_lossy().as_ref()),
                "{line}"
            );
            assert!(line.contains(cause), "{line}");
            assert_eq!(line.lines().count(), 1);
            line
        }

        pub(in crate::drive) fn verify_follow(&mut self, name: &str, at: Instant) {
            fs::write(self.folder.path().join(name), vec![1; 8192]).expect("write a file");
            self.note_folder(self.folder.path(), at);
            self.check(at + SETTLE);
            self.check_ready(self.next_report());
        }
    }

    pub(in crate::drive) fn du_bytes(path: &Path) -> u64 {
        let output = Command::new("du")
            .args(["-sx", "-B1"])
            .arg(path)
            .output()
            .expect("run du");
        assert!(output.status.success());
        let line = String::from_utf8_lossy(&output.stdout);
        let (bytes, _) = line.split_once('\t').expect("read the du record");
        bytes.parse().expect("read the du size")
    }

    pub(in crate::drive) fn handle(path: &Path) -> FileHandle {
        let file = File::open(path).expect("open a folder");
        FileHandle::of_open(file.as_fd()).expect("read the folder handle")
    }

    #[test]
    fn equal_index_reads_get_their_own_sample_times() -> anyhow::Result<()> {
        let worker = Worker::new();
        let root = worker.folder.path();
        fs::write(root.join("file"), vec![1; 4096])?;
        let drive = Drive::folder(root)?;
        let root_handle = drive.root_handle()?;
        let mut index = IndexRoot::new(root_handle, Depth::Grandchildren)?;
        let mut walk = IndexWalk::default();
        let reporter = &worker.thread.reporter;
        let path = root.to_string_lossy();
        let mut samples = IndexSamples::new(rustix::fs::stat(root)?.st_dev);
        let incomplete = FxHashSet::default();
        let mut report = |index: &IndexRoot| {
            let folders = samples.report(
                reporter,
                index,
                IndexRead::Drained {
                    incomplete: &incomplete,
                },
            );
            assert!(reporter.send(DriveState::FirstWalk, folders).is_ok());
            let value = serde_json::to_value(worker.next_report()).expect("serialize the report");
            value["folders"].clone()
        };
        assert!(report(&index)[path.as_ref()]["measured_at"].is_null());

        for time in [
            SystemTime::UNIX_EPOCH,
            SystemTime::UNIX_EPOCH + Duration::from_secs(1),
        ] {
            let at = UnixSeconds::from(time);
            let read = DirectoryRead {
                path:   Path::new("").into(),
                handle: root_handle,
                parent: root_handle,
            };
            walk.read(&mut index, &drive, &read, at)?;
            assert!(walk.pending.is_empty());
            let sample = &report(&index)[path.as_ref()];
            assert_eq!(sample["measured_at"], serde_json::to_value(at)?);
            assert_eq!(sample["bytes"], du_bytes(root));
        }

        let charged = root.join("charged");
        let sibling = root.join("sibling");
        fs::create_dir(&charged)?;
        fs::create_dir(&sibling)?;
        fs::write(charged.join("file"), vec![1; 4096])?;
        fs::hard_link(charged.join("file"), sibling.join("file"))?;
        let mut index = IndexRoot::new(root_handle, Depth::Grandchildren)?;
        let before = UnixSeconds::from(SystemTime::UNIX_EPOCH + Duration::from_secs(10));
        let after = UnixSeconds::from(SystemTime::UNIX_EPOCH + Duration::from_secs(20));
        let mut walk = IndexWalk::default();
        let read_root = DirectoryRead {
            path:   Path::new("").into(),
            handle: root_handle,
            parent: root_handle,
        };
        walk.read(&mut index, &drive, &read_root, before)?;
        walk.pending.sort_by(|one, two| one.path.cmp(&two.path));
        let [charged_read, sibling_read] = walk.pending.as_slice() else {
            anyhow::bail!("expected the two hard-link directories");
        };
        let charged_read = charged_read.clone();
        let sibling_read = sibling_read.clone();
        walk.pending.clear();
        walk.read(&mut index, &drive, &charged_read, before)?;
        walk.read(&mut index, &drive, &sibling_read, before)?;
        let charged_path = charged.to_string_lossy();
        let before_growth = report(&index);
        fs::write(sibling.join("file"), vec![1; 8192])?;
        walk.read(&mut index, &drive, &sibling_read, after)?;
        let after_growth = report(&index);
        assert_eq!(after_growth[path.as_ref()]["bytes"], du_bytes(root));
        let sample = &after_growth[charged_path.as_ref()];
        assert_ne!(
            sample["bytes"],
            before_growth[charged_path.as_ref()]["bytes"]
        );
        assert_eq!(sample["bytes"], du_bytes(&charged));
        assert_eq!(sample["measured_at"], serde_json::to_value(after)?);
        Ok(())
    }

    #[test]
    #[ignore = "walks the complete /build filesystem on natedev"]
    fn the_build_index_fits_in_200_mb() -> anyhow::Result<()> {
        fn memory(field: &str) -> io::Result<u64> {
            let status = fs::read_to_string("/proc/self/status")?;
            let value = status
                .lines()
                .find_map(|line| {
                    let (name, size) = line.split_once(':')?;
                    (name == field)
                        .then(|| size.split_ascii_whitespace().next())
                        .flatten()
                })
                .ok_or_else(|| io::Error::other(format!("missing {field}")))?;
            let kibibytes = value.parse::<u64>().map_err(io::Error::other)?;
            Ok(kibibytes * 1024)
        }

        const MEMORY_LIMIT_BYTES: u64 = 200_000_000;

        let root = Path::new("/build");
        let drive = Drive::folder(root)?;
        let handle = drive.root_handle()?;
        let reporter = Reporter {
            attempt_id:  1,
            mount:       root.to_path_buf(),
            index:       DriveIndex(0),
            depth:       Depth::Grandchildren,
            follow:      FollowMode::Index,
            reports:     mpsc::channel().0,
            diagnostics: mpsc::channel().0,
            excluded:    Vec::new(),
        };
        let before = memory("VmRSS")?;
        let mut index = IndexRoot::new(handle, reporter.depth)?;
        let mut samples = IndexSamples::new(rustix::fs::stat(root)?.st_dev);
        for pass in ["walk", "rewalk"] {
            let mut walk = IndexWalk::start(&mut index, handle)?;
            walk.finish(&mut index, &drive);
            let incomplete = walk.incomplete();
            let report = samples.report(
                &reporter,
                &index,
                IndexRead::Drained {
                    incomplete: &incomplete,
                },
            );
            index.print_memory();
            walk.print_memory();
            samples.print_memory();
            let incomplete_bytes = crate::index::table_bytes::<PathBuf>(incomplete.capacity())
                + incomplete.iter().map(PathBuf::capacity).sum::<usize>();
            println!("incomplete_path_bytes={incomplete_bytes}");
            let records = index.files.count();
            let refused = walk.refused_count();
            let steady = memory("VmRSS")?.saturating_sub(before);
            let peak = memory("VmHWM")?;
            let load = fs::read_to_string("/proc/loadavg")?;
            println!(
                "{pass} records={records} refused={refused} steady_bytes={steady} peak_bytes={peak} load={}",
                load.trim()
            );
            assert!(steady < MEMORY_LIMIT_BYTES, "{pass} steady bytes: {steady}");
            assert!(peak < MEMORY_LIMIT_BYTES, "{pass} peak bytes: {peak}");
            let _ = std::hint::black_box(&report);
        }
        Ok(())
    }

    #[test]
    fn queued_commands_give_one_rewalk() {
        let mut worker = Worker::new();
        assert!(worker.thread.first_walk().is_ok());
        assert_eq!(worker.next_report().state, DriveState::FirstWalk);
        let first = worker.check_ready(worker.next_report());

        let mount = worker.folder.path();
        fs::write(mount.join("file"), vec![1; 8192]).expect("write a file");
        worker.note_folder(mount, Instant::now());
        let rewalk = || DriveCommand::Rewalk {
            decision: Arc::new(Mutex::new(RewalkDecision::Accepted)),
            excluded: Vec::new(),
        };
        for command in [
            DriveCommand::Changed,
            rewalk(),
            DriveCommand::Changed,
            rewalk(),
        ] {
            worker.send.send(command).expect("queue a command");
        }

        assert!(worker.thread.step().is_ok());
        assert_eq!(worker.next_report().state, DriveState::Rewalking(first));
        let last = worker.next_report();
        let rewalked = worker.check_ready(last.clone());
        assert!(worker.reports.try_recv().is_err(), "queue only one rewalk");
        assert!(worker.thread.commands.try_recv().is_err());

        // This change arrives after the completion drain and has no new command.
        fs::write(mount.join("late"), vec![1; 32_768]).expect("write a late file");
        let arrival = Instant::now();
        worker.note_folder(mount, arrival);
        assert!(matches!(worker.next_wake(arrival), DriveWake::After(delay) if delay == SETTLE));

        let report = thread::scope(|scope| {
            // Drop commands on a timeout so the drive can leave its receive call.
            let commands = worker.send;
            let drive = &mut worker.thread;
            let step = scope.spawn(move || drive.step());
            let report = crate::fixture::progress(
                "receive the report after settle",
                || &last,
                |retry| match worker.reports.recv_timeout(retry) {
                    Ok(update) => Some(Ok(update)),
                    Err(RecvTimeoutError::Timeout) if !step.is_finished() => None,
                    Err(_) => Some(worker.reports.try_recv()),
                },
            );
            drop(commands);
            assert!(step.join().expect("join the drive thread").is_ok());
            report
                .expect("the drive must send the report after settle")
                .report
        });
        assert_eq!(report.state, DriveState::Ready(rewalked));
        let record = serde_json::to_value(report).expect("serialize the report");
        assert_eq!(
            record["folders"][mount.to_string_lossy().as_ref()]["bytes"],
            du_bytes(mount)
        );
    }

    #[test]
    fn a_large_settle_keeps_the_drive_waiting_for_a_change() {
        let mut worker = Worker::new();
        worker.complete_walk();
        let settle = Duration::from_secs(u64::MAX - 1);
        worker.thread.settle = settle;
        let arrival = Instant::now();

        worker.note_folder(worker.folder.path(), arrival);
        assert!(matches!(worker.next_wake(arrival), DriveWake::After(delay) if delay == settle));
        worker
            .send
            .send(DriveCommand::Changed)
            .expect("queue a change notification");

        assert!(worker.thread.step().is_ok());
        assert!(
            worker.reports.try_recv().is_err(),
            "the batch must still wait"
        );
    }
}
