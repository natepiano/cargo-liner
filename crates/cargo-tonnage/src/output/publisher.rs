use std::fs;
use std::fs::OpenOptions;
use std::fs::Permissions;
use std::io;
use std::io::BufWriter;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;
use std::time::Instant;

use super::DriveReport;
use super::ReportUpdate;
use super::UnixSeconds;
use super::sizes_file::SizesFile;
use crate::config::Config;
use crate::constants::BINARY_NAME;
use crate::constants::SIZES_FILE_MODE;
use crate::constants::SIZES_FILE_NAME;
use crate::constants::SIZES_TEMPORARY_FILE_NAME;

/// Keeps the newest report of each drive and writes them to the sizes file.
#[derive(Debug)]
pub(crate) struct Publisher {
    writer:  SizesWriter,
    drives:  Vec<DriveReport>,
    settle:  Duration,
    refresh: Duration,
}

impl Publisher {
    /// A publisher that starts with the report `drives` of each drive, in the
    /// order of the settings file.
    pub(crate) fn new(config: &Config, host: String, drives: Vec<DriveReport>) -> Self {
        Self {
            writer: SizesWriter {
                directory: config.runtime_directory().to_path_buf(),
                host,
                keep_bytes: config.keep_bytes(),
            },
            drives,
            settle: config.settle(),
            refresh: config.refresh(),
        }
    }

    /// Write the sizes file now, then each time it is due, until each drive
    /// thread stops. A failed write is tried again after the settle time.
    pub(crate) fn run(mut self, updates: &Receiver<ReportUpdate>) {
        let mut schedule = WriteSchedule::new(self.settle, self.refresh, Instant::now());
        self.write(&mut schedule);
        loop {
            let wait = schedule.remaining(Instant::now());
            match updates.recv_timeout(wait) {
                Ok(update) => schedule.note(self.keep(update)),
                Err(RecvTimeoutError::Timeout) => {},
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if schedule.remaining(Instant::now()).is_zero() {
                self.write(&mut schedule);
            }
        }
    }

    fn keep(&mut self, update: ReportUpdate) -> ReportChange {
        match self.drives.get_mut(update.drive.0) {
            Some(report) if *report != update.report => {
                *report = update.report;
                ReportChange::Changed
            },
            Some(_) | None => ReportChange::Same,
        }
    }

    fn write(&self, schedule: &mut WriteSchedule) {
        match self.writer.write(&self.drives) {
            Ok(()) => schedule.wrote(Instant::now()),
            Err(error) => {
                eprintln!("{BINARY_NAME}: cannot write the sizes file: {error}");
                schedule.failed(Instant::now());
            },
        }
    }
}

/// Whether the incoming [`ReportUpdate`] differs from the stored [`DriveReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReportChange {
    Same,
    Changed,
}

/// When the next write of the sizes file is due.
#[derive(Debug)]
struct WriteSchedule {
    settle:     Duration,
    refresh:    Duration,
    last_write: Instant,
    pending:    ReportChange,
}

impl WriteSchedule {
    const fn new(settle: Duration, refresh: Duration, last_write: Instant) -> Self {
        Self {
            settle,
            refresh,
            last_write,
            pending: ReportChange::Same,
        }
    }

    /// The time left before a write is due.
    fn remaining(&self, now: Instant) -> Duration {
        let interval = match self.pending {
            ReportChange::Changed => self.settle,
            ReportChange::Same => self.refresh,
        };
        interval.saturating_sub(now.saturating_duration_since(self.last_write))
    }

    const fn note(&mut self, change: ReportChange) {
        if matches!(change, ReportChange::Changed) {
            self.pending = ReportChange::Changed;
        }
    }

    const fn wrote(&mut self, at: Instant) {
        self.last_write = at;
        self.pending = ReportChange::Same;
    }

    /// A write at `at` failed: try again `settle` after it.
    const fn failed(&mut self, at: Instant) {
        self.last_write = at;
        self.pending = ReportChange::Changed;
    }
}

/// Writes the sizes file in one step, so a reader sees the old file or the new
/// one.
#[derive(Debug)]
struct SizesWriter {
    directory:  PathBuf,
    host:       String,
    keep_bytes: u64,
}

impl SizesWriter {
    fn write(&self, drives: &[DriveReport]) -> io::Result<()> {
        let file = SizesFile::new(&self.host, UnixSeconds::now(), self.keep_bytes, drives);
        let temporary_path = self.directory.join(SIZES_TEMPORARY_FILE_NAME);
        let temporary = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary_path)?;
        let mut writer = BufWriter::new(&temporary);
        serde_json::to_writer(&mut writer, &file)?;
        writer.flush()?;
        drop(writer);
        temporary.set_permissions(Permissions::from_mode(SIZES_FILE_MODE))?;
        fs::rename(temporary_path, self.directory.join(SIZES_FILE_NAME))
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
    use std::io::ErrorKind;
    use std::iter;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::sync::mpsc::TryRecvError;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;

    use serde_json::Value;

    use super::Publisher;
    use super::ReportChange;
    use super::SizesWriter;
    use super::WriteSchedule;
    use crate::constants::SIZES_FILE_MODE;
    use crate::constants::SIZES_FILE_NAME;
    use crate::constants::SIZES_TEMPORARY_FILE_NAME;
    use crate::output::DriveIndex;
    use crate::output::DriveReport;
    use crate::output::DriveState;
    use crate::output::FolderSizes;
    use crate::output::ReportUpdate;

    const SETTLE: Duration = Duration::from_secs(2);
    const REFRESH: Duration = Duration::from_secs(60);

    #[test]
    fn a_change_is_written_one_settle_time_after_the_last_write() {
        let start = Instant::now();
        let mut schedule = WriteSchedule::new(SETTLE, REFRESH, start);
        schedule.note(ReportChange::Changed);
        assert_eq!(schedule.remaining(start), SETTLE);

        let later = start + REFRESH;
        schedule.wrote(later);
        schedule.note(ReportChange::Changed);
        assert_eq!(schedule.remaining(later), SETTLE);
        assert!(schedule.remaining(later + SETTLE).is_zero());
    }

    #[test]
    fn with_no_change_the_file_is_written_at_the_refresh_time() {
        let start = Instant::now();
        let mut schedule = WriteSchedule::new(SETTLE, REFRESH, start);
        schedule.note(ReportChange::Same);
        assert_eq!(schedule.remaining(start), REFRESH);

        schedule.note(ReportChange::Changed);
        schedule.wrote(start + SETTLE);
        assert_eq!(schedule.remaining(start + SETTLE), REFRESH);
        assert!(schedule.remaining(start + SETTLE + REFRESH).is_zero());
    }

    #[test]
    fn a_failed_write_is_tried_again_after_the_settle_time() {
        let start = Instant::now();
        let mut schedule = WriteSchedule::new(SETTLE, REFRESH, start);
        schedule.failed(start);
        assert_eq!(schedule.remaining(start), SETTLE);
    }

    fn reports(folders: usize) -> Vec<DriveReport> {
        let mount = PathBuf::from("/build");
        let descendants =
            (0..folders).map(|index| (mount.join(format!("folder-{index}")), 1 << 30));
        let sizes = iter::once((mount.clone(), (folders as u64) << 30))
            .chain(descendants)
            .collect();
        vec![DriveReport {
            state:   DriveState::FirstWalk,
            folders: FolderSizes::from_tree(&mount, sizes).expect("the mount is first"),
        }]
    }

    /// The sizes file, when the first write is done.
    fn read_whole(path: &Path) -> Option<Value> {
        let text = match fs::read(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            read => read.expect("the file is read"),
        };
        Some(serde_json::from_slice(&text).expect("each read is a whole file"))
    }

    #[test]
    fn a_reader_sees_only_whole_files() {
        let directory = tempfile::tempdir().expect("make the folder");
        let writer = SizesWriter {
            directory:  directory.path().to_path_buf(),
            host:       "natedev".to_owned(),
            keep_bytes: 1 << 30,
        };
        let path = directory.path().join(SIZES_FILE_NAME);
        let (small, large) = (reports(10), reports(2_000));
        let temporary_path = directory.path().join(SIZES_TEMPORARY_FILE_NAME);
        fs::write(&temporary_path, vec![b'x'; 4096]).expect("leave a partial write");
        let leftover = File::open(temporary_path).expect("open the partial write");
        writer.write(&small).expect("replace the partial write");
        let published = read_whole(&path).expect("read the published file");
        let replaced: Value = serde_json::from_reader(leftover).expect("read the replaced file");
        assert_eq!(replaced, published);

        let reads = thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel::<()>();
            let reader_path = &path;
            let reader = scope.spawn(move || {
                let mut reads = 0_u32;
                while matches!(stopped.try_recv(), Err(TryRecvError::Empty)) {
                    reads += u32::from(read_whole(reader_path).is_some());
                }
                reads
            });
            for round in 0..200 {
                let drives = if round % 2 == 0 { &small } else { &large };
                writer.write(drives).expect("the file is written");
            }
            stop.send(()).expect("the reader stops");
            reader.join().expect("the reader ends")
        });
        assert!(reads > 0, "the reader read the file");
        let mode = fs::metadata(&path)
            .expect("the file is there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, SIZES_FILE_MODE);
    }

    fn read_publication(
        path: &Path,
        within: Duration,
        accepts: impl Fn(&File, &Value) -> bool,
    ) -> (File, Value) {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < within, "the publication is due");
            match File::open(path) {
                Ok(file) => {
                    let value = serde_json::from_reader(&file).expect("read a whole publication");
                    if accepts(&file, &value) {
                        return (file, value);
                    }
                },
                Err(error) => assert_eq!(error.kind(), ErrorKind::NotFound),
            }
            thread::sleep(Duration::from_millis(3));
        }
    }

    #[test]
    fn the_publisher_writes_a_change_then_refreshes_the_same_report() {
        let directory = tempfile::tempdir().expect("make the folder");
        let path = directory.path().join(SIZES_FILE_NAME);
        let refresh = Duration::from_millis(200);
        let publisher = Publisher {
            writer: SizesWriter {
                directory:  directory.path().to_path_buf(),
                host:       "natedev".to_owned(),
                keep_bytes: 1 << 30,
            },
            drives: reports(1),
            settle: Duration::from_millis(10),
            refresh,
        };
        thread::scope(|scope| {
            let (sender, updates) = mpsc::channel();
            scope.spawn(move || publisher.run(&updates));
            let (_, initial) = read_publication(&path, refresh, |_, _| true);
            assert_eq!(initial["drives"][0]["folders"]["/build"], 1_u64 << 30);

            let send_report = || {
                sender
                    .send(ReportUpdate {
                        drive:  DriveIndex(0),
                        report: reports(2).remove(0),
                    })
                    .expect("send the report");
            };
            let sent = Instant::now();
            send_report();
            let (changed_file, changed) =
                read_publication(&path, Duration::from_millis(150), |_, value| {
                    value["drives"][0]["folders"]["/build"] == 2_u64 << 30
                });
            send_report();
            let changed_inode = changed_file
                .metadata()
                .expect("read the file metadata")
                .ino();
            let (_, refreshed) = read_publication(&path, refresh * 2, |file, _| {
                file.metadata().expect("read the file metadata").ino() != changed_inode
            });
            assert!(sent.elapsed() >= refresh);
            assert_eq!(refreshed["drives"], changed["drives"]);
            drop(sender);
            drop(changed_file);
        });
    }
}
