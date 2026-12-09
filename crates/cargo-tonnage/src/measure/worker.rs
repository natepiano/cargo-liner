//! Runs the measures of one configured root.

use std::path::PathBuf;
use std::sync::Weak;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;

use super::MeasureLimits;
use super::tracked::MeasurePass;
use super::tracked::TrackedFolders;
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
        let mut result = self.rewalk();
        loop {
            let (wake, pass) = match result {
                Err(Stopped) => return,
                Ok(MeasureStep::Reopen) => {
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
        folders.invalidate_boundaries(&self.reporter.excluded, &excluded);
        self.reporter.excluded = excluded;
    }

    fn open(&self) -> anyhow::Result<(Drive, DriveWatch)> {
        let drive = Drive::open_root(&self.reporter.mount, self.reporter.excluded.clone())
            .context("cannot open the drive")?;
        let watch = drive.watch_filesystem(&self.watches, self.commands.clone())?;
        Ok((drive, watch))
    }

    fn rewalk(&mut self) -> Result<MeasureStep, Stopped> {
        // Subscribe the new view before dropping the old subscription.
        let opened = self.open();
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
                        return publish_failure(
                            &self.reporter,
                            &root.folders,
                            progress.history(),
                            &error,
                        );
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
        if !matches!(progress, MeasureProgress::Following(_))
            && matches!(root.folders.next_wake(Instant::now()), DriveWake::OnCommand)
        {
            let batch = match root.watch.drain() {
                Ok(batch) => batch,
                Err(error) => return Ok(reader_failed(&self.reporter, &error)),
            };
            match root.note_changes(&self.reporter, self.depth, batch) {
                Ok(Changes::Applied) => (),
                Ok(Changes::Lost) => return Ok(MeasureStep::Reopen),
                Err(error) => {
                    return publish_failure(
                        &self.reporter,
                        &root.folders,
                        progress.history(),
                        &error,
                    );
                },
            }
            if matches!(root.folders.next_wake(Instant::now()), DriveWake::OnCommand) {
                if root.folders.refusal().is_none() {
                    *progress = MeasureProgress::Following(UnixSeconds::now());
                }
            } else if let MeasureProgress::FirstWalk { completion_passes } = progress
                && *completion_passes > 0
            {
                *completion_passes -= 1;
                return Ok(MeasureStep::CompleteFirstWalk);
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
                directories,
                ..
            } => {
                if let DirectoryChanges::Entries(parents) = directories {
                    self.folders.note_topology(&self.drive, depth, parents)?;
                }
                self.folders.dirty_directories(&self.drive, folders)?;
                self.folders.dirty_link_holders(&links);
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
