//! Reads changes from one filesystem and batches them for its drive thread.

mod batch;
mod fanotify;
mod filesystems;
mod reader;

use std::io;
use std::mem;
use std::os::fd::BorrowedFd;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::Weak;
use std::sync::mpsc::Sender;
use std::time::Duration;
use std::time::Instant;

use thiserror::Error;

use self::batch::Change;
pub(crate) use self::batch::ChangeBatch;
pub(crate) use self::batch::ChangedTargets;
pub(crate) use self::batch::DirectoryChanges;
pub(crate) use self::batch::EventName;
pub(crate) use self::batch::LostChanges;
pub(crate) use self::batch::Operation;
pub(crate) use self::batch::TargetChange;
pub(crate) use self::batch::TargetEvents;
pub(crate) use self::batch::TargetKind;
use self::batch::WaitingChanges;
#[cfg(test)]
pub(crate) use self::fanotify::read_test_changes;
#[cfg(test)]
pub(crate) use self::fanotify::test_inode_watch;
pub(crate) use self::filesystems::FilesystemWatches;
use self::reader::KernelReader;
use self::reader::Subscription;
use crate::drive::DriveCommand;

/// Why the watcher failed to start or stopped reading.
#[derive(Debug, Error)]
pub(crate) enum WatchFailure {
    #[error("cannot initialize fanotify: {0}")]
    Init(io::Error),
    #[error("cannot mark the filesystem with fanotify: {0}")]
    Mark(io::Error),
    #[error("cannot start the fanotify reader: {0}")]
    StartReader(io::Error),
    #[error("cannot read fanotify: {0}")]
    Read(io::Error),
}

/// The first change in the batch, or a reader failure that needs attention now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WatchArrival {
    Idle,
    ChangedAt(Instant),
    ReaderFailed,
}

/// Whether this batch is ready to scan.
pub(crate) enum BatchDue {
    AwaitingSettle,
    Ready(ChangeBatch),
}

/// The time left since the first change or since a sweep became necessary.
pub(crate) fn settle_remaining(start: Instant, now: Instant, settle: Duration) -> Duration {
    settle.saturating_sub(now.saturating_duration_since(start))
}

/// The watch and reader for one drive.
pub(crate) struct DriveWatch {
    subscription: Arc<Subscription>,
    source:       WatchSource,
}

enum WatchSource {
    Kernel(Arc<KernelReader>),
    #[cfg(test)]
    Test(Mutex<Box<TestDrain>>),
}

#[cfg(test)]
type TestDrain = dyn FnMut() -> Vec<Change> + Send;

impl DriveWatch {
    pub(crate) fn install(
        drive: BorrowedFd<'_>,
        watches: &FilesystemWatches,
        commands: Weak<Sender<DriveCommand>>,
    ) -> Result<Self, WatchFailure> {
        let subscription = Arc::new(Subscription {
            queue: Mutex::new(WatchQueue::Empty),
            commands,
        });
        let reader = watches.subscribe(drive, &subscription)?;
        Ok(Self {
            subscription,
            source: WatchSource::Kernel(reader),
        })
    }

    pub(crate) fn arrival(&self) -> WatchArrival { lock(&self.subscription.queue).arrival() }

    /// Take the buffered changes. The reader can start a new batch at once.
    pub(crate) fn take(&self) -> Result<ChangeBatch, WatchFailure> {
        lock(&self.subscription.queue).take()
    }

    /// Check the time and take the batch under the same lock.
    pub(crate) fn take_due(
        &self,
        now: Instant,
        settle: Duration,
    ) -> Result<BatchDue, WatchFailure> {
        let mut queue = lock(&self.subscription.queue);
        match queue.arrival() {
            WatchArrival::ChangedAt(first) if !settle_remaining(first, now, settle).is_zero() => {
                Ok(BatchDue::AwaitingSettle)
            },
            _ => queue.take().map(BatchDue::Ready),
        }
    }

    /// Read up to the same boundary as the reader before taking the changes.
    pub(crate) fn drain(&self) -> Result<ChangeBatch, WatchFailure> {
        match &self.source {
            WatchSource::Kernel(reader) => {
                reader.drain();
            },
            #[cfg(test)]
            WatchSource::Test(drain) => {
                let mut drain = drain
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut queue = lock(&self.subscription.queue);
                for change in drain() {
                    queue.add(change, Instant::now());
                }
            },
        }
        self.take()
    }

    #[cfg(test)]
    pub(crate) fn test() -> Self { Self::test_with_drain(Vec::new) }

    #[cfg(test)]
    pub(crate) fn test_with_drain(drain: impl FnMut() -> Vec<Change> + Send + 'static) -> Self {
        Self {
            subscription: Arc::new(Subscription {
                queue:    Mutex::new(WatchQueue::Empty),
                commands: Weak::new(),
            }),
            source:       WatchSource::Test(Mutex::new(Box::new(drain))),
        }
    }

    #[cfg(test)]
    pub(crate) fn inject(&self, change: Change, at: Instant) {
        lock(&self.subscription.queue).add(change, at);
    }

    #[cfg(test)]
    pub(crate) fn inject_buffer(&self, buffer: &[u8], at: Instant) {
        let mut queue = lock(&self.subscription.queue);
        fanotify::changes(buffer, |change| queue.add(change, at));
    }

    #[cfg(test)]
    pub(crate) fn fail_reader(&self, error: io::Error) {
        *lock(&self.subscription.queue) = WatchQueue::Failed(WatchFailure::Read(error));
    }
}

#[derive(Default)]
enum WatchQueue {
    #[default]
    Empty,
    Waiting {
        first: Instant,
        batch: WaitingChanges,
    },
    Failed(WatchFailure),
}

impl WatchQueue {
    const fn arrival(&self) -> WatchArrival {
        match self {
            Self::Empty => WatchArrival::Idle,
            Self::Waiting { first, .. } => WatchArrival::ChangedAt(*first),
            Self::Failed(_) => WatchArrival::ReaderFailed,
        }
    }

    fn add(&mut self, change: Change, at: Instant) {
        match self {
            Self::Empty => {
                *self = Self::Waiting {
                    first: at,
                    batch: change.into(),
                };
            },
            Self::Waiting { batch, .. } => batch.add(change),
            Self::Failed(_) => {},
        }
    }

    fn take(&mut self) -> Result<ChangeBatch, WatchFailure> {
        match mem::take(self) {
            Self::Empty => Ok(ChangeBatch::Empty),
            Self::Waiting { batch, .. } => Ok(batch.into()),
            Self::Failed(error) => Err(error),
        }
    }
}

fn lock<T>(queue: &Mutex<T>) -> MutexGuard<'_, T> {
    queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) use self::batch::Change as TestChange;
