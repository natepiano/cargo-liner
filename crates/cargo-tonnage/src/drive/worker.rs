use std::io;
use std::io::Error;
use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::SendError;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use super::Drive;
use super::walk::Walk;
use super::walk::WalkError;
use super::walk::WalkProgress;
use crate::constants::BINARY_NAME;
use crate::folder_tree::FolderTree;
use crate::output::DriveIndex;
use crate::output::DriveReport;
use crate::output::DriveState;
use crate::output::FolderSizes;
use crate::output::ReportUpdate;
use crate::output::UnixSeconds;
use crate::output::WalkHistory;

/// The cause in the report of a drive that does not open.
const OPEN_FAILURE: &str = "cannot open the drive";

/// A request to the thread of a drive.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DriveCommand {
    /// Walk the complete drive again.
    Rewalk,
}

/// The settings of each drive thread.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WorkerSettings {
    /// The size from which a folder is in a report.
    pub(crate) keep_bytes: u64,
    /// The time between two reports during a walk.
    pub(crate) settle:     Duration,
}

/// The handle of the thread that measures one drive.
#[derive(Debug)]
pub(crate) struct DriveWorker {
    mount:    PathBuf,
    commands: Sender<DriveCommand>,
}

impl DriveWorker {
    /// Open the drive at `mount` and start its thread, which walks the drive.
    /// Give the worker and the first report of the drive.
    pub(crate) fn start(
        mount: PathBuf,
        index: DriveIndex,
        settings: WorkerSettings,
        reports: Sender<ReportUpdate>,
    ) -> io::Result<(Self, DriveReport)> {
        let reporter = Reporter {
            mount: mount.clone(),
            index,
            keep_bytes: settings.keep_bytes,
            reports,
        };
        let history = WalkHistory::NeverCompleted;
        let (session, state) = match OpenDrive::open(&mount) {
            Ok(opened) => (DriveSession::Open(opened), DriveState::FirstWalk),
            Err(error) => (DriveSession::Closed, open_error(&error, history)),
        };
        let first = DriveReport {
            state,
            folders: FolderSizes::unread(&mount),
        };
        let (commands, received) = mpsc::channel();
        let drive_thread = DriveThread {
            reporter,
            commands: received,
            settle: settings.settle,
            session,
            history,
        };
        thread::Builder::new()
            .name(format!("drive {}", mount.display()))
            .spawn(move || drive_thread.run())?;
        Ok((Self { mount, commands }, first))
    }

    pub(crate) fn mount(&self) -> &Path { &self.mount }

    /// Ask the thread to walk the drive again.
    pub(crate) fn rewalk(&self) -> Result<(), SendError<DriveCommand>> {
        self.commands.send(DriveCommand::Rewalk)
    }
}

/// Whether the worker has a drive to walk.
enum DriveSession {
    Closed,
    Open(OpenDrive),
}

/// The open drive and its folders.
struct OpenDrive {
    drive: Drive,
    tree:  Box<FolderTree>,
}

impl OpenDrive {
    fn open(mount: &Path) -> io::Result<Self> { Self::new(Drive::open(mount)?) }

    fn new(drive: Drive) -> io::Result<Self> {
        let tree = Box::new(drive.new_tree()?);
        Ok(Self { drive, tree })
    }

    fn measure(
        &mut self,
        reporter: &Reporter,
        history: &mut WalkHistory,
        settle: Duration,
    ) -> Result<(), Stopped> {
        reporter.send_tree(DriveState::walking(*history), &self.tree)?;
        let mut last_report = Instant::now();
        let result = walk_with_retry(|| self.walk(reporter, *history, settle, &mut last_report));
        let state = match result {
            Ok(()) => {
                // The walk has read each parent, so only removed folders remain detached.
                // FolderTree::drop_detached removes a folder on the second call.
                self.tree.drop_detached();
                self.tree.drop_detached();
                let time = UnixSeconds::now();
                *history = WalkHistory::LastCompleted(time);
                DriveState::Ready(time)
            },
            Err(InterruptedWalk::Stopped) => return Err(Stopped),
            Err(InterruptedWalk::Incomplete(error)) => DriveState::error(error, *history),
        };
        reporter.send_tree(state, &self.tree)
    }

    fn walk(
        &mut self,
        reporter: &Reporter,
        history: WalkHistory,
        settle: Duration,
        last_report: &mut Instant,
    ) -> Result<(), InterruptedWalk> {
        let mut walk = Walk::start(&mut self.tree);
        self.scan(&mut walk, reporter, history, settle, last_report)
            .map_err(|Stopped| InterruptedWalk::Stopped)?;
        walk.retry_unread();
        self.scan(&mut walk, reporter, history, settle, last_report)
            .map_err(|Stopped| InterruptedWalk::Stopped)?;
        walk.result(&self.tree, &reporter.mount)
            .map_err(InterruptedWalk::Incomplete)
    }

    fn scan(
        &mut self,
        walk: &mut Walk,
        reporter: &Reporter,
        history: WalkHistory,
        settle: Duration,
        last_report: &mut Instant,
    ) -> Result<(), Stopped> {
        while walk.step(&mut self.tree, &self.drive) == WalkProgress::Working {
            if last_report.elapsed() >= settle {
                reporter.send_tree(DriveState::walking(history), &self.tree)?;
                *last_report = Instant::now();
            }
        }
        Ok(())
    }
}

/// The drive thread cannot continue.
struct Stopped;

enum InterruptedWalk {
    Incomplete(WalkError),
    Stopped,
}

fn walk_with_retry(
    mut walk: impl FnMut() -> Result<(), InterruptedWalk>,
) -> Result<(), InterruptedWalk> {
    match walk() {
        // The destination can be in a folder that the first walk already read.
        Err(InterruptedWalk::Incomplete(WalkError::Move(_))) => walk(),
        result => result,
    }
}

/// Sends the reports of one drive to the publisher.
struct Reporter {
    mount:      PathBuf,
    index:      DriveIndex,
    keep_bytes: u64,
    reports:    Sender<ReportUpdate>,
}

impl Reporter {
    fn send(&self, state: DriveState, folders: FolderSizes) -> Result<(), Stopped> {
        let update = ReportUpdate {
            drive:  self.index,
            report: DriveReport { state, folders },
        };
        self.reports.send(update).map_err(|_| Stopped)
    }

    fn send_tree(&self, state: DriveState, tree: &FolderTree) -> Result<(), Stopped> {
        let folders = FolderSizes::from_tree(&self.mount, tree.folders_of(self.keep_bytes))
            .map_err(|error| {
                eprintln!("{BINARY_NAME}: {}: {error}", self.mount.display());
                Stopped
            })?;
        self.send(state, folders)
    }
}

/// The thread of one drive. It alone has the tree, so the tree needs no lock.
struct DriveThread {
    reporter: Reporter,
    commands: Receiver<DriveCommand>,
    settle:   Duration,
    session:  DriveSession,
    history:  WalkHistory,
}

impl DriveThread {
    /// Walk the drive once. Run one rewalk for each batch of queued commands.
    fn run(mut self) {
        if let DriveSession::Open(opened) = &mut self.session
            && opened
                .measure(&self.reporter, &mut self.history, self.settle)
                .is_err()
        {
            return;
        }
        while matches!(self.commands.recv(), Ok(DriveCommand::Rewalk)) {
            while matches!(self.commands.try_recv(), Ok(DriveCommand::Rewalk)) {}
            if self.rewalk().is_err() {
                return;
            }
        }
    }

    fn rewalk(&mut self) -> Result<(), Stopped> {
        if matches!(self.session, DriveSession::Closed) {
            self.session = match OpenDrive::open(&self.reporter.mount) {
                Ok(opened) => DriveSession::Open(opened),
                Err(error) => {
                    return self.reporter.send(
                        open_error(&error, self.history),
                        FolderSizes::unread(&self.reporter.mount),
                    );
                },
            };
        }
        if let DriveSession::Open(opened) = &mut self.session {
            opened.measure(&self.reporter, &mut self.history, self.settle)?;
        }
        Ok(())
    }
}

fn open_error(error: &Error, history: WalkHistory) -> DriveState {
    DriveState::error(format_args!("{OPEN_FAILURE}: {error}"), history)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::mpsc;
    use std::sync::mpsc::Receiver;
    use std::time::Duration;

    use rustix::io::Errno;

    use super::Drive;
    use super::DriveCommand;
    use super::DriveSession;
    use super::DriveThread;
    use super::InterruptedWalk;
    use super::OpenDrive;
    use super::Reporter;
    use super::WalkError;
    use super::walk_with_retry;
    use crate::output::DriveIndex;
    use crate::output::DriveState;
    use crate::output::ReportUpdate;
    use crate::output::WalkHistory;

    fn du_bytes(path: &Path) -> u64 {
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

    fn check_ready(
        opened: &mut OpenDrive,
        reporter: &Reporter,
        history: &mut WalkHistory,
        updates: &Receiver<ReportUpdate>,
    ) {
        let expected_walking = DriveState::walking(*history);
        assert!(
            opened
                .measure(reporter, history, Duration::from_secs(2))
                .is_ok()
        );
        let walking = updates.try_recv().expect("read the walking report").report;
        assert_eq!(walking.state, expected_walking);
        let ready = updates.try_recv().expect("read the ready report").report;
        let time = match ready.state {
            DriveState::Ready(time) => Some(time),
            _ => None,
        }
        .expect("a ready drive has a completion time");
        assert_eq!(*history, WalkHistory::LastCompleted(time));
        let record = serde_json::to_value(ready).expect("serialize the ready report");
        let mount = &reporter.mount;
        assert_eq!(
            record["folders"][mount.to_string_lossy().as_ref()],
            du_bytes(mount)
        );
        assert_eq!(
            record["walked_at"],
            serde_json::to_value(time).expect("serialize the time")
        );
    }

    #[test]
    fn a_successful_walk_reports_the_du_total_and_records_its_time() {
        let folder = tempfile::tempdir().expect("make the drive folder");
        let mount = folder.path();
        let drive = Drive::folder(mount).expect("open the drive folder");
        let mut opened = OpenDrive::new(drive).expect("make the drive tree");
        let (reports, updates) = mpsc::channel();
        let reporter = Reporter {
            mount: mount.to_path_buf(),
            index: DriveIndex(0),
            keep_bytes: 0,
            reports,
        };
        let mut history = WalkHistory::NeverCompleted;

        let removed = mount.join("removed");
        let kept = mount.join("kept");
        fs::create_dir(&removed).expect("make a folder to remove");
        fs::create_dir(&kept).expect("make a folder to keep");
        fs::write(removed.join("file"), vec![1; 8192]).expect("write a file");
        fs::hard_link(removed.join("file"), kept.join("file")).expect("add a link");

        check_ready(&mut opened, &reporter, &mut history, &updates);

        fs::remove_dir_all(&removed).expect("remove the folder");
        check_ready(&mut opened, &reporter, &mut history, &updates);
    }

    #[test]
    fn a_refused_folder_reports_its_path_and_preserves_walk_history() {
        let folder = tempfile::tempdir().expect("make the drive folder");
        let mount = folder.path();
        let refused = mount.join("refused");
        fs::create_dir(&refused).expect("make the folder");
        let drive = Drive::folder(mount).expect("open the drive folder");
        let mut opened = OpenDrive::new(drive).expect("make the drive tree");
        let (reports, updates) = mpsc::channel();
        let reporter = Reporter {
            mount: mount.to_path_buf(),
            index: DriveIndex(0),
            keep_bytes: 0,
            reports,
        };
        let mut history = WalkHistory::NeverCompleted;
        check_ready(&mut opened, &reporter, &mut history, &updates);
        let completed = history;

        fs::set_permissions(&refused, fs::Permissions::from_mode(0o000)).expect("deny access");
        if opened.drive.open_folder(Path::new("refused")).is_ok() {
            fs::set_permissions(&refused, fs::Permissions::from_mode(0o700))
                .expect("restore access");
            eprintln!("Skip the refused folder check. The test user can read the folder.");
            return;
        }
        let measured = opened.measure(&reporter, &mut history, Duration::from_secs(2));
        fs::set_permissions(&refused, fs::Permissions::from_mode(0o700)).expect("restore access");

        assert!(measured.is_ok());
        let walking = updates.try_recv().expect("read the walking report").report;
        assert_eq!(walking.state, DriveState::walking(completed));
        let report = updates.try_recv().expect("read the error report").report;
        let message = format!(
            "cannot read folder {}: {}",
            refused.display(),
            io::Error::from(Errno::ACCESS)
        );
        assert_eq!(
            report.state,
            DriveState::Error {
                message,
                history: completed
            }
        );
        assert_eq!(history, completed);
    }

    #[test]
    fn a_move_retries_once_and_uses_the_retry_result() {
        let moved = |path| {
            Err(InterruptedWalk::Incomplete(WalkError::Move(PathBuf::from(
                path,
            ))))
        };
        for retry in [Ok(()), moved("/moved-again")] {
            let expected_success = retry.is_ok();
            let mut outcomes = [moved("/moved"), retry].into_iter();
            let result = walk_with_retry(|| outcomes.next().expect("at most two walks"));
            assert!(outcomes.next().is_none(), "the walk must retry");
            if expected_success {
                assert!(result.is_ok());
            } else {
                assert!(matches!(
                    result,
                    Err(InterruptedWalk::Incomplete(WalkError::Move(path))) if path == Path::new("/moved-again")
                ));
            }
        }
    }

    #[test]
    fn queued_commands_give_one_rewalk() {
        let folder = tempfile::tempdir().expect("make the drive folder");
        let drive = Drive::folder(folder.path()).expect("open the drive folder");
        let opened = OpenDrive::new(drive).expect("make the drive tree");
        let (commands, received) = mpsc::channel();
        let (reports, updates) = mpsc::channel();
        let drive_thread = DriveThread {
            reporter: Reporter {
                mount: folder.path().to_path_buf(),
                index: DriveIndex(0),
                keep_bytes: 0,
                reports,
            },
            commands: received,
            settle:   Duration::from_secs(2),
            session:  DriveSession::Open(opened),
            history:  WalkHistory::NeverCompleted,
        };
        for _ in 0..5 {
            commands.send(DriveCommand::Rewalk).expect("queue a rewalk");
        }
        drop(commands);

        drive_thread.run();

        let states: Vec<_> = updates
            .into_iter()
            .map(|update| update.report.state)
            .collect();
        assert!(
            matches!(
                states.as_slice(),
                [DriveState::FirstWalk, DriveState::Ready(first), DriveState::Rewalking(previous), DriveState::Ready(_)] if first == previous
            ),
            "{states:?}"
        );
    }
}
