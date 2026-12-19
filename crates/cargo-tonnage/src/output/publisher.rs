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
use super::DriveState;
use super::FolderSizes;
use super::ReportUpdate;
use super::UnixSeconds;
use super::sizes_file::SizesFile;
use crate::config::Config;
use crate::constants::BINARY_NAME;
use crate::constants::SIZES_FILE_MODE;
use crate::constants::SIZES_FILE_NAME;
use crate::constants::SIZES_TEMPORARY_FILE_NAME;
use crate::roots::FollowMode;
use crate::roots::RootLayout;
use crate::roots::SharedLayout;

// Bound the work before a rename if workers send reports faster than the writer.
const MAX_QUEUED_REPORTS: usize = 256;

/// Keeps the newest report of each drive and writes them to the sizes file.
#[derive(Debug)]
pub(crate) struct Publisher {
    writer:    SizesWriter,
    drives:    Vec<DriveReport>,
    published: Vec<FolderSizes>,
    layout:    SharedLayout,
    excluded:  Vec<Vec<PathBuf>>,
    settle:    Duration,
    refresh:   Duration,
}

impl Publisher {
    /// A publisher that starts with the report `drives` of each drive, in the
    /// order of the settings file.
    pub(crate) fn new(
        config: &Config,
        host: String,
        drives: Vec<DriveReport>,
        layout: SharedLayout,
    ) -> Self {
        let excluded = {
            let layout = layout
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (0..drives.len())
                .map(|index| layout.exclusions(index))
                .collect()
        };
        Self {
            excluded,
            writer: SizesWriter {
                directory: config.runtime_directory().to_path_buf(),
                host,
            },
            drives,
            published: Vec::new(),
            layout,
            settle: config.settle(),
            refresh: config.refresh(),
        }
    }

    /// Write the sizes file now, then each time it is due, until each drive
    /// thread stops. A failed write is tried again after the settle time.
    pub(crate) fn run(mut self, updates: &Receiver<ReportUpdate>) {
        let mut schedule = WriteSchedule::new(self.settle, self.refresh, Instant::now());
        self.write(&mut schedule);
        while self.receive_and_publish(&mut schedule, updates) != ReceiveOutcome::ChannelClosed {}
    }

    fn receive_and_publish(
        &mut self,
        schedule: &mut WriteSchedule,
        updates: &Receiver<ReportUpdate>,
    ) -> ReceiveOutcome {
        let wait = schedule.remaining(Instant::now());
        match updates.recv_timeout(wait) {
            Ok(update) => schedule.note(self.keep(update)),
            Err(RecvTimeoutError::Timeout) => {},
            Err(RecvTimeoutError::Disconnected) => return ReceiveOutcome::ChannelClosed,
        }
        if schedule.remaining(Instant::now()).is_zero() {
            // Include index sizes already in the queue when a measure or refresh is due.
            for update in updates.try_iter().take(MAX_QUEUED_REPORTS) {
                self.keep(update);
            }
            self.write(schedule);
        }
        ReceiveOutcome::Continue
    }

    fn keep(&mut self, update: ReportUpdate) -> ReportChange {
        let index = update.drive.0;
        if self.drives[index] == update.report && self.excluded[index] == update.excluded {
            return ReportChange::Same;
        }
        self.drives[index] = update.report;
        self.excluded[index] = update.excluded;
        ReportChange::Changed
    }

    fn aggregate(&self, layout: &RootLayout, index: usize) -> DriveReport {
        let mut report = self.drives[index].clone();
        let history = report.state.history();
        let excluded = layout.exclusions(index);
        if self.excluded[index] != excluded {
            match report.follow {
                FollowMode::Index => {
                    report
                        .folders
                        .apply_index_layout(&self.excluded[index], &excluded);
                },
                FollowMode::Measure => {
                    report.folders.clear_samples();
                },
            }
            if !matches!(report.state, DriveState::Error { .. }) {
                report.state = DriveState::walking(history);
            }
        }
        report.folders.retain_owned_refusals(&excluded);
        for (child, relative) in layout.children(index) {
            let child = self.aggregate(layout, child);
            if let DriveState::Error { message, .. } = child.state
                && !matches!(report.state, DriveState::Error { .. })
            {
                report.state = DriveState::error(
                    format_args!("nested root {}: {message}", child.folders.path().display()),
                    history,
                );
            }
            report.folders.with_child(relative, &child.folders);
        }
        if report.folders.root_is_unread() && matches!(report.state, DriveState::Ready(_)) {
            report.state = DriveState::walking(history);
        }
        report
    }

    fn write(&mut self, schedule: &mut WriteSchedule) {
        let roots: Vec<_> = {
            let layout = self
                .layout
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (0..self.drives.len())
                .map(|index| {
                    let mut report = self.aggregate(&layout, index);
                    if let Some(previous) = self.published.get(index) {
                        let excluded = layout.exclusions(index);
                        match report.follow {
                            FollowMode::Index => {
                                report.folders.retain_index_totals(previous, &excluded);
                            },
                            FollowMode::Measure if self.excluded[index] != excluded => {
                                report.folders.retain_measure_samples(previous, &excluded);
                            },
                            FollowMode::Measure => report.folders.retain_unread(previous),
                        }
                    }
                    report
                })
                .collect()
        };
        match self.writer.write(&roots) {
            Ok(()) => {
                self.published = roots.into_iter().map(|root| root.folders).collect();
                schedule.wrote(Instant::now());
            },
            Err(error) => {
                eprintln!("{BINARY_NAME}: cannot write the sizes file: {error}");
                schedule.failed(Instant::now());
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ReceiveOutcome {
    Continue,
    ChannelClosed,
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
    directory: PathBuf,
    host:      String,
}

impl SizesWriter {
    fn write(&self, drives: &[DriveReport]) -> io::Result<()> {
        let file = SizesFile::new(&self.host, UnixSeconds::now(), drives);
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
    use std::sync::Arc;
    use std::sync::RwLock;
    use std::sync::mpsc;
    use std::sync::mpsc::TryRecvError;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;

    use serde_json::Value;

    use super::Publisher;
    use super::ReceiveOutcome;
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
    use crate::output::SizeSample;
    use crate::output::UnixSeconds;
    use crate::output::WalkHistory;
    use crate::roots::Depth;
    use crate::roots::FollowMode;
    use crate::roots::RootConfig;
    use crate::roots::RootLayout;

    const SETTLE: Duration = Duration::from_secs(2);
    const REFRESH: Duration = Duration::from_secs(60);

    #[test]
    fn an_outer_root_waits_for_its_nested_sample_and_reports_a_nested_error() -> anyhow::Result<()>
    {
        let folder = tempfile::tempdir()?;
        let outer = folder.path().to_path_buf();
        let inner = outer.join("inner");
        fs::create_dir(&inner)?;
        let roots: Vec<_> = [&outer, &inner]
            .into_iter()
            .map(|path| RootConfig {
                path:   path.clone(),
                depth:  Depth::Root,
                follow: FollowMode::Measure,
            })
            .collect();
        let layout = RootLayout::read(&roots)?;
        let at = UnixSeconds::now();
        let report = |path: &Path, state, sample| {
            let mut folders = FolderSizes::unread(path);
            folders.set(path.to_path_buf(), sample);
            DriveReport {
                attempt_id: 1,
                depth: Depth::Root,
                follow: FollowMode::Measure,
                state,
                folders,
            }
        };
        let mut publisher = Publisher {
            writer:    SizesWriter {
                directory: outer.clone(),
                host:      "natedev".to_owned(),
            },
            layout:    Arc::new(RwLock::new(RootLayout::read(&roots)?)),
            excluded:  vec![layout.exclusions(0), layout.exclusions(1)],
            published: Vec::new(),
            drives:    vec![
                report(&outer, DriveState::Ready(at), SizeSample::indexed(4096, at)),
                report(&inner, DriveState::FirstWalk, SizeSample::Unread),
            ],
            settle:    SETTLE,
            refresh:   REFRESH,
        };
        assert_eq!(
            publisher.aggregate(&layout, 0).state,
            DriveState::Rewalking(at)
        );
        publisher.drives[1].state = DriveState::error("read refused", WalkHistory::NeverCompleted);
        publisher.drives[1]
            .folders
            .refuse(inner.join("denied"), "Permission denied".to_owned());
        let aggregate = publisher.aggregate(&layout, 0);
        assert!(matches!(aggregate.state, DriveState::Error { message, .. }
            if message.contains(&inner.display().to_string()) && message.contains("read refused")));
        let parent = serde_json::to_value(publisher.aggregate(&layout, 0))?;
        let child = serde_json::to_value(publisher.aggregate(&layout, 1))?;
        assert!(parent["refusals"].as_array().is_some_and(Vec::is_empty));
        assert_eq!(
            child["refusals"][0]["path"],
            inner.join("denied").to_string_lossy().as_ref()
        );
        publisher.drives[1] = report(&inner, DriveState::Ready(at), SizeSample::indexed(8192, at));
        let aggregate = publisher.aggregate(&layout, 0);
        assert_eq!(aggregate.state, DriveState::Ready(at));
        assert_eq!(
            match aggregate.folders.get(&outer) {
                crate::output::folder_sizes::FolderSampleLookup::Present(sample) =>
                    Some(sample.bytes()),
                crate::output::folder_sizes::FolderSampleLookup::OutsideReport => None,
            },
            Some(4096 + 8192)
        );
        Ok(())
    }

    #[test]
    fn a_due_measure_or_refresh_includes_a_queued_index_size() -> anyhow::Result<()> {
        let started = Instant::now();
        let directory = tempfile::tempdir()?;
        let path = directory.path().join(SIZES_FILE_NAME);
        // Scale the deployment times by 1/20.
        let settle = Duration::from_millis(150);
        let allowance = Duration::from_millis(50);
        for reason in [ReportChange::Changed, ReportChange::Same] {
            let refresh = if reason == ReportChange::Changed {
                REFRESH
            } else {
                settle + allowance
            };
            let at = UnixSeconds::now();
            let measure = |folders| {
                let mut report = reports_at(folders, at).remove(0);
                report.follow = FollowMode::Measure;
                report
            };
            let mut publisher = Publisher {
                writer: SizesWriter {
                    directory: directory.path().to_path_buf(),
                    host:      "natedev".to_owned(),
                },
                drives: vec![measure(1), reports_at(1, at).remove(0)],
                published: Vec::new(),
                layout: Arc::new(RwLock::new(RootLayout::default())),
                excluded: vec![Vec::new(); 2],
                settle,
                refresh,
            };
            let (send, updates) = mpsc::channel();
            let queue = |drive, report| {
                send.send(ReportUpdate {
                    drive: DriveIndex(drive),
                    excluded: Vec::new(),
                    report,
                })
                .expect("queue the report");
            };
            let start = Instant::now();
            let last_write = start
                .checked_sub(settle)
                .expect("set the previous write time");
            let mut schedule = WriteSchedule::new(settle, refresh, last_write);
            let batch_end = start + settle;
            thread::sleep(Duration::from_micros(12_500));
            queue(0, measure(2));
            assert_eq!(
                publisher.receive_and_publish(&mut schedule, &updates),
                ReceiveOutcome::Continue
            );
            let first_write = schedule.last_write;
            let first = File::open(&path)?;
            let report: Value = serde_json::from_reader(&first)?;
            assert_eq!(
                report["roots"][0]["folders"]["/build"]["bytes"],
                2_u64 << 30
            );

            assert!(
                (settle.saturating_sub(allowance)..settle)
                    .contains(&batch_end.saturating_duration_since(first_write))
            );
            let deadline = batch_end + settle + allowance;
            let wake = first_write + settle + allowance;
            assert!(wake <= deadline && wake + settle > deadline);
            let measure_folders = if reason == ReportChange::Changed {
                3
            } else {
                2
            };
            thread::sleep(batch_end.saturating_duration_since(Instant::now()));
            queue(0, measure(measure_folders));
            queue(1, reports_at(2, at).remove(0));
            // Let both reports reach the queue before the publisher wakes.
            thread::sleep(wake.saturating_duration_since(Instant::now()));
            assert_eq!(
                publisher.receive_and_publish(&mut schedule, &updates),
                ReceiveOutcome::Continue
            );

            assert!((wake..=deadline).contains(&schedule.last_write));
            assert_ne!(first.metadata()?.ino(), fs::metadata(&path)?.ino());
            let report = read_whole(&path).expect("read the rename before the deadline");
            assert_eq!(
                report["roots"][1]["folders"]["/build"]["bytes"],
                2_u64 << 30
            );
        }
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        Ok(())
    }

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

    fn reports(folders: usize) -> Vec<DriveReport> { reports_at(folders, UnixSeconds::now()) }

    fn reports_at(folders: usize, at: UnixSeconds) -> Vec<DriveReport> {
        let mount = PathBuf::from("/build");
        let descendants =
            (0..folders).map(|index| (mount.join(format!("folder-{index}")), 1 << 30));
        let sizes = iter::once((mount.clone(), (folders as u64) << 30)).chain(descendants);
        let mut samples = FolderSizes::unread(&mount);
        for (path, bytes) in sizes {
            samples.set(path, SizeSample::indexed(bytes, at));
        }
        vec![DriveReport {
            attempt_id: 1,
            depth:      Depth::Children,
            follow:     FollowMode::Index,
            state:      DriveState::FirstWalk,
            folders:    samples,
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
            directory: directory.path().to_path_buf(),
            host:      "natedev".to_owned(),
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
                directory: directory.path().to_path_buf(),
                host:      "natedev".to_owned(),
            },
            layout: Arc::new(RwLock::new(RootLayout::default())),
            excluded: vec![Vec::new()],
            drives: reports(1),
            published: Vec::new(),
            settle: Duration::from_millis(10),
            refresh,
        };
        thread::scope(|scope| {
            let (sender, updates) = mpsc::channel();
            scope.spawn(move || publisher.run(&updates));
            let (_, initial) = read_publication(&path, refresh, |_, _| true);
            assert_eq!(initial["roots"][0]["attempt_id"], 1);
            assert_eq!(
                initial["roots"][0]["folders"]["/build"]["bytes"],
                1_u64 << 30
            );

            let at = UnixSeconds::now();
            let send_report = || {
                sender
                    .send(ReportUpdate {
                        drive:    DriveIndex(0),
                        excluded: Vec::new(),
                        report:   reports_at(2, at).remove(0),
                    })
                    .expect("send the report");
            };
            let sent = Instant::now();
            send_report();
            let (changed_file, changed) =
                read_publication(&path, Duration::from_millis(150), |_, value| {
                    value["roots"][0]["folders"]["/build"]["bytes"] == 2_u64 << 30
                });
            assert_eq!(changed["roots"][0]["attempt_id"], 1);
            send_report();
            let changed_inode = changed_file
                .metadata()
                .expect("read the file metadata")
                .ino();
            let (_, refreshed) = read_publication(&path, refresh * 2, |file, _| {
                file.metadata().expect("read the file metadata").ino() != changed_inode
            });
            assert!(sent.elapsed() >= refresh);
            assert_eq!(refreshed["roots"], changed["roots"]);
            assert_eq!(refreshed["roots"][0]["attempt_id"], 1);
            drop(sender);
            drop(changed_file);
        });
    }
}
