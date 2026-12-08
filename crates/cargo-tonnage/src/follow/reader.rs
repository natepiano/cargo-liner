//! The kernel reader for one filesystem.

use std::io;
use std::io::Error;
use std::os::fd::BorrowedFd;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;
use std::sync::mpsc::Sender;
use std::thread;
use std::thread::JoinHandle;
use std::time::Instant;

use nix::sys::fanotify::Fanotify;
use rustix::event;
use rustix::event::EventfdFlags;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::io::Errno;

use super::WatchFailure;
use super::WatchQueue;
use super::fanotify;
use super::lock;
use crate::drive::DriveCommand;

/// The pending changes for one root and the worker to notify.
pub(super) struct Subscription {
    pub(super) queue:    Mutex<WatchQueue>,
    pub(super) commands: Weak<Sender<DriveCommand>>,
}

impl Subscription {
    fn wake(&self) {
        if let Some(sender) = self.commands.upgrade() {
            let _ = sender.send(DriveCommand::Changed);
        }
    }
}

/// The recipients of one mark's events.
enum Distribution {
    Reading {
        group: Arc<Fanotify>,
        roots: Vec<Weak<Subscription>>,
    },
    Failed,
}

/// Closes the watch after the reader stops.
pub(super) struct KernelReader {
    feed:   Arc<Mutex<Distribution>>,
    stop:   Arc<OwnedFd>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for KernelReader {
    fn drop(&mut self) { self.join(); }
}

/// Whether the reader could accept a subscription.
pub(super) enum SubscriptionResult {
    Subscribed,
    ReaderFailed,
}

impl KernelReader {
    pub(super) fn start(
        drive: BorrowedFd<'_>,
        subscriber: &Arc<Subscription>,
    ) -> Result<Self, WatchFailure> {
        let group = Arc::new(fanotify::group()?);
        fanotify::mark(&group, drive)?;
        let stop = Arc::new(
            event::eventfd(0, EventfdFlags::CLOEXEC)
                .map_err(|error| WatchFailure::StartReader(error.into()))?,
        );
        let feed = Arc::new(Mutex::new(Distribution::Reading {
            group: Arc::clone(&group),
            roots: vec![Arc::downgrade(subscriber)],
        }));
        let thread = {
            let stop = Arc::clone(&stop);
            let feed = Arc::clone(&feed);
            thread::Builder::new()
                .name("fanotify reader".into())
                .spawn(move || read_events(&group, &stop, &feed))
                .map_err(WatchFailure::StartReader)?
        };
        Ok(Self {
            feed,
            stop,
            thread: Mutex::new(Some(thread)),
        })
    }

    pub(super) fn subscribe(&self, subscriber: &Arc<Subscription>) -> SubscriptionResult {
        match &mut *lock(&self.feed) {
            Distribution::Reading { roots, .. } => {
                roots.push(Arc::downgrade(subscriber));
                SubscriptionResult::Subscribed
            },
            Distribution::Failed => SubscriptionResult::ReaderFailed,
        }
    }

    pub(super) fn join(&self) {
        while rustix::io::write(&*self.stop, &1_u64.to_ne_bytes()) == Err(Errno::INTR) {}
        let thread = lock(&self.thread).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }

    pub(super) fn drain(&self) { lock(&self.feed).drain(&mut vec![0; fanotify::READ_BYTES]); }
}

impl Distribution {
    fn drain(&mut self, buffer: &mut [u8]) -> bool {
        let Self::Reading { group, roots } = self else {
            return false;
        };
        let active: Vec<_> = roots.iter().filter_map(Weak::upgrade).collect();
        roots.retain(|root| root.strong_count() != 0);
        let mut queues: Vec<_> = active.iter().map(|root| lock(&root.queue)).collect();
        let arrivals: Vec<_> = queues.iter().map(|queue| queue.arrival()).collect();
        let result = fanotify::drain(group, buffer, |change| {
            let now = Instant::now();
            for queue in &mut queues {
                queue.add(change.clone(), now);
            }
        });
        if let Err(error) = &result {
            for queue in &mut queues {
                *(*queue) = WatchQueue::Failed(WatchFailure::Read(copy_error(error)));
            }
        }
        for ((root, queue), before) in active.iter().zip(queues).zip(arrivals) {
            if before != queue.arrival() {
                drop(queue);
                root.wake();
            }
        }
        if result.is_err() {
            *self = Self::Failed;
        }
        result.is_ok()
    }

    fn fail(&mut self, error: Errno) {
        if let Self::Reading { roots, .. } = self {
            for root in roots.iter().filter_map(Weak::upgrade) {
                *lock(&root.queue) = WatchQueue::Failed(WatchFailure::Read(error.into()));
                root.wake();
            }
        }
        *self = Self::Failed;
    }
}

fn copy_error(error: &Error) -> Error {
    error.raw_os_error().map_or_else(
        || io::Error::other(error.to_string()),
        io::Error::from_raw_os_error,
    )
}

fn read_events(group: &Fanotify, stop: &OwnedFd, feed: &Mutex<Distribution>) {
    let mut descriptors = [
        PollFd::new(group, PollFlags::IN),
        PollFd::new(stop, PollFlags::IN),
    ];
    let mut buffer = vec![0; fanotify::READ_BYTES];
    loop {
        match event::poll(&mut descriptors, None) {
            Ok(_) if !descriptors[1].revents().is_empty() => return,
            Ok(_) => {
                if !lock(feed).drain(&mut buffer) {
                    return;
                }
            },
            Err(Errno::INTR) => (),
            Err(error) => {
                lock(feed).fail(error);
                return;
            },
        }
    }
}
