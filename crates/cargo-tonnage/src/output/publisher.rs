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

/// Measure schedule times from the start of the run. Only the file needs Unix time.
trait PublisherClock {
    fn now(&self) -> Duration;
    fn timestamp(&self) -> UnixSeconds;
}

impl PublisherClock for Instant {
    fn now(&self) -> Duration { Self::now().saturating_duration_since(*self) }

    fn timestamp(&self) -> UnixSeconds { UnixSeconds::now() }
}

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
        let clock = Instant::now();
        let mut schedule = WriteSchedule::new(self.settle, self.refresh, Duration::ZERO);
        self.write(&mut schedule, &clock);
        while self.receive_and_publish(&mut schedule, updates, &clock)
            != ReceiveOutcome::ChannelClosed
        {}
    }

    fn receive_and_publish(
        &mut self,
        schedule: &mut WriteSchedule,
        updates: &Receiver<ReportUpdate>,
        clock: &impl PublisherClock,
    ) -> ReceiveOutcome {
        let wait = schedule.remaining(clock.now());
        match updates.recv_timeout(wait) {
            Ok(update) => schedule.note(self.keep(update)),
            Err(RecvTimeoutError::Timeout) => {},
            Err(RecvTimeoutError::Disconnected) => return ReceiveOutcome::ChannelClosed,
        }
        if schedule.remaining(clock.now()).is_zero() {
            // Include index sizes already in the queue when a measure or refresh is due.
            for update in updates.try_iter().take(MAX_QUEUED_REPORTS) {
                self.keep(update);
            }
            self.write(schedule, clock);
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

    fn write(&mut self, schedule: &mut WriteSchedule, clock: &impl PublisherClock) {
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
        match self.writer.write(&roots, clock.timestamp()) {
            Ok(()) => {
                self.published = roots.into_iter().map(|root| root.folders).collect();
                schedule.wrote(clock.now());
            },
            Err(error) => {
                eprintln!("{BINARY_NAME}: cannot write the sizes file: {error}");
                schedule.failed(clock.now());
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
    last_write: Duration,
    pending:    ReportChange,
}

impl WriteSchedule {
    const fn new(settle: Duration, refresh: Duration, last_write: Duration) -> Self {
        Self {
            settle,
            refresh,
            last_write,
            pending: ReportChange::Same,
        }
    }

    /// The time left before a write is due.
    const fn remaining(&self, now: Duration) -> Duration {
        let interval = match self.pending {
            ReportChange::Changed => self.settle,
            ReportChange::Same => self.refresh,
        };
        interval.saturating_sub(now.saturating_sub(self.last_write))
    }

    const fn note(&mut self, change: ReportChange) {
        if matches!(change, ReportChange::Changed) {
            self.pending = ReportChange::Changed;
        }
    }

    const fn wrote(&mut self, at: Duration) {
        self.last_write = at;
        self.pending = ReportChange::Same;
    }

    /// A write at `at` failed: try again `settle` after it.
    const fn failed(&mut self, at: Duration) {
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
    fn write(&self, drives: &[DriveReport], at: UnixSeconds) -> io::Result<()> {
        let file = SizesFile::new(&self.host, at, drives);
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
    use std::thread;
    use std::time::Duration;
    use std::time::UNIX_EPOCH;

    use serde_json::Value;

    use super::Publisher;
    use super::PublisherClock;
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

    struct FixedTime(Duration);

    impl PublisherClock for FixedTime {
        fn now(&self) -> Duration { self.0 }

        fn timestamp(&self) -> UnixSeconds { UnixSeconds::from(UNIX_EPOCH + self.0) }
    }

    const SETTLE: Duration = Duration::from_secs(2);
    const REFRESH: Duration = Duration::from_secs(60);

    #[test]
    fn an_outer_root_waits_for_its_nested_sample_and_reports_a_nested_error() -> anyhow::Result<()>
    {
        let folder = crate::fixture::tempdir()?;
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
        let at = UnixSeconds::from(UNIX_EPOCH);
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

    enum PublicationWake {
        Index,
        Measure,
        Refresh,
    }

    fn measure_report(folders: usize) -> DriveReport {
        let mut report = reports(folders).remove(0);
        report.follow = FollowMode::Measure;
        report
    }

    #[test]
    fn a_due_measure_or_refresh_includes_a_queued_index_size() -> anyhow::Result<()> {
        let directory = crate::fixture::tempdir()?;
        let path = directory.path().join(SIZES_FILE_NAME);
        let settle = Duration::from_secs(3);
        let allowance = Duration::from_secs(1);
        for reason in [
            PublicationWake::Index,
            PublicationWake::Measure,
            PublicationWake::Refresh,
        ] {
            let refresh = match reason {
                PublicationWake::Refresh => settle + allowance,
                PublicationWake::Index | PublicationWake::Measure => REFRESH,
            };
            let mut publisher = Publisher {
                writer: SizesWriter {
                    directory: directory.path().to_path_buf(),
                    host:      "natedev".to_owned(),
                },
                drives: vec![measure_report(1), reports(1).remove(0)],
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
            let mut schedule = WriteSchedule::new(settle, refresh, Duration::ZERO);
            let start = settle;
            let batch_end = start + settle;
            let first_update = FixedTime(start + Duration::from_millis(250));
            queue(0, measure_report(2));
            assert_eq!(
                publisher.receive_and_publish(&mut schedule, &updates, &first_update),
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
                    .contains(&batch_end.saturating_sub(first_write))
            );
            let deadline = batch_end + settle + allowance;
            let wake = match reason {
                PublicationWake::Index => {
                    // At `batch_end`, `WriteSchedule` still limits writes after the measure report.
                    queue(1, reports(2).remove(0));
                    let end = FixedTime(batch_end);
                    assert_eq!(
                        publisher.receive_and_publish(&mut schedule, &updates, &end),
                        ReceiveOutcome::Continue
                    );
                    assert_eq!(schedule.last_write, first_write);
                    let due = batch_end + schedule.remaining(batch_end);
                    assert_eq!(due, first_write + settle);
                    assert!(due <= batch_end + settle);
                    due
                },
                PublicationWake::Measure | PublicationWake::Refresh => {
                    // Queue both reports before `FixedTime` advances to the next wake.
                    let later = first_write + settle + allowance;
                    assert!(later <= deadline && later + settle > deadline);
                    let folders = if matches!(reason, PublicationWake::Measure) {
                        3
                    } else {
                        2
                    };
                    queue(0, measure_report(folders));
                    queue(1, reports(2).remove(0));
                    later
                },
            };
            assert_eq!(
                publisher.receive_and_publish(&mut schedule, &updates, &FixedTime(wake)),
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
        Ok(())
    }

    #[test]
    fn a_change_is_written_one_settle_time_after_the_last_write() {
        let start = Duration::ZERO;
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
        let start = Duration::ZERO;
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
        let start = Duration::ZERO;
        let mut schedule = WriteSchedule::new(SETTLE, REFRESH, start);
        schedule.failed(start);
        assert_eq!(schedule.remaining(start), SETTLE);
    }

    fn reports(folders: usize) -> Vec<DriveReport> {
        reports_at(folders, UnixSeconds::from(UNIX_EPOCH))
    }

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
        let directory = crate::fixture::tempdir().expect("make the folder");
        let writer = SizesWriter {
            directory: directory.path().to_path_buf(),
            host:      "natedev".to_owned(),
        };
        let path = directory.path().join(SIZES_FILE_NAME);
        let (small, large) = (reports(10), reports(512));
        let at = UnixSeconds::from(UNIX_EPOCH);
        let temporary_path = directory.path().join(SIZES_TEMPORARY_FILE_NAME);
        fs::write(&temporary_path, vec![b'x'; 4096]).expect("leave a partial write");
        let leftover = File::open(temporary_path).expect("open the partial write");
        writer.write(&small, at).expect("replace the partial write");
        let published = read_whole(&path).expect("read the published file");
        let replaced: Value = serde_json::from_reader(leftover).expect("read the replaced file");
        assert_eq!(replaced, published);

        thread::scope(|scope| {
            let (opened, ready) = mpsc::sync_channel(0);
            let (renamed, written) = mpsc::sync_channel(0);
            let reader_path = &path;
            scope.spawn(move || {
                for (previous, current) in [(10_u64, 512_u64), (512, 10)] {
                    let old = File::open(reader_path).expect("open the current report");
                    opened.send(()).expect("signal the open file");
                    written.recv().expect("wait for the rename");
                    let before: Value =
                        serde_json::from_reader(old).expect("read the previous report");
                    let after = read_whole(reader_path).expect("read the new report");
                    assert_eq!(
                        before["roots"][0]["folders"]["/build"]["bytes"],
                        previous << 30
                    );
                    assert_eq!(
                        after["roots"][0]["folders"]["/build"]["bytes"],
                        current << 30
                    );
                }
            });
            for drives in [&large, &small] {
                ready.recv().expect("wait for the open file");
                writer.write(drives, at).expect("write the next report");
                renamed.send(()).expect("signal the rename");
            }
        });
        let mode = fs::metadata(&path)
            .expect("the file is there")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, SIZES_FILE_MODE);
    }

    #[test]
    fn the_publisher_writes_a_change_then_refreshes_the_same_report() -> anyhow::Result<()> {
        let directory = crate::fixture::tempdir().expect("make the folder");
        let path = directory.path().join(SIZES_FILE_NAME);
        let refresh = Duration::from_millis(200);
        let mut publisher = Publisher {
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
        let (sender, updates) = mpsc::channel();
        let settle = publisher.settle;
        let mut schedule = WriteSchedule::new(settle, refresh, Duration::ZERO);
        publisher.write(&mut schedule, &FixedTime(Duration::ZERO));
        let initial_file = File::open(&path)?;
        let initial: Value = serde_json::from_reader(&initial_file)?;
        assert_eq!(initial["roots"][0]["attempt_id"], 1);
        assert_eq!(
            initial["roots"][0]["folders"]["/build"]["bytes"],
            1_u64 << 30
        );

        let send_report = || {
            sender
                .send(ReportUpdate {
                    drive:    DriveIndex(0),
                    excluded: Vec::new(),
                    report:   reports(2).remove(0),
                })
                .expect("send the report");
        };
        let mut publish = |at| {
            assert_eq!(
                publisher.receive_and_publish(&mut schedule, &updates, &FixedTime(at)),
                ReceiveOutcome::Continue
            );
            schedule.last_write
        };
        send_report();
        assert_eq!(publish(Duration::ZERO), Duration::ZERO);
        assert_eq!(initial_file.metadata()?.ino(), fs::metadata(&path)?.ino());
        assert_eq!(publish(settle), settle);
        let changed_file = File::open(&path)?;
        let changed_inode = changed_file.metadata()?.ino();
        assert_ne!(initial_file.metadata()?.ino(), changed_inode);
        let changed: Value = serde_json::from_reader(&changed_file)?;
        assert_eq!(changed["roots"][0]["attempt_id"], 1);
        assert_eq!(
            changed["roots"][0]["folders"]["/build"]["bytes"],
            2_u64 << 30
        );

        send_report();
        assert_eq!(publish(settle + settle), settle);
        assert_eq!(fs::metadata(&path)?.ino(), changed_inode);
        assert_eq!(publish(settle + refresh), settle + refresh);
        assert_ne!(fs::metadata(&path)?.ino(), changed_inode);
        let refreshed = read_whole(&path).expect("read the refreshed report");
        assert_eq!(refreshed["roots"], changed["roots"]);
        assert_eq!(refreshed["roots"][0]["attempt_id"], 1);
        Ok(())
    }
}
