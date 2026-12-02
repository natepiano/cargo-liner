//! The kernel reader for one drive.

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

use super::WatchArrival;
use super::WatchFailure;
use super::WatchQueue;
use super::fanotify;
use super::lock;
use crate::drive::DriveCommand;

/// Closes the watch after the reader stops.
pub(super) struct KernelReader {
    group:  Arc<Fanotify>,
    stop:   Arc<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for KernelReader {
    fn drop(&mut self) {
        while rustix::io::write(&*self.stop, &1_u64.to_ne_bytes()) == Err(Errno::INTR) {}
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl KernelReader {
    pub(super) fn start(
        drive: BorrowedFd<'_>,
        queue: &Arc<Mutex<WatchQueue>>,
        commands: Weak<Sender<DriveCommand>>,
    ) -> Result<Self, WatchFailure> {
        let group = Arc::new(fanotify::group()?);
        fanotify::mark(&group, drive)?;
        let stop = Arc::new(
            event::eventfd(0, EventfdFlags::CLOEXEC)
                .map_err(|error| WatchFailure::StartReader(error.into()))?,
        );
        let thread = {
            let group = Arc::clone(&group);
            let stop = Arc::clone(&stop);
            let queue = Arc::clone(queue);
            thread::Builder::new()
                .name("fanotify reader".into())
                .spawn(move || read_events(&group, &stop, &queue, &commands))
                .map_err(WatchFailure::StartReader)?
        };
        Ok(Self {
            group,
            stop,
            thread: Some(thread),
        })
    }

    pub(super) fn drain(&self, queue: &mut WatchQueue) {
        let mut buffer = vec![0; fanotify::READ_BYTES];
        drain_into(&self.group, &mut buffer, queue);
    }
}

fn drain_into(group: &Fanotify, buffer: &mut [u8], queue: &mut WatchQueue) {
    let result = fanotify::drain(group, buffer, |change| queue.add(change, Instant::now()));
    if let Err(error) = result {
        *queue = WatchQueue::Failed(WatchFailure::Read(error));
    }
}

fn read_events(
    group: &Fanotify,
    stop: &OwnedFd,
    queue: &Mutex<WatchQueue>,
    commands: &Weak<Sender<DriveCommand>>,
) {
    let mut descriptors = [
        PollFd::new(group, PollFlags::IN),
        PollFd::new(stop, PollFlags::IN),
    ];
    let mut buffer = vec![0; fanotify::READ_BYTES];
    loop {
        let polled = event::poll(&mut descriptors, None);
        let mut batch = lock(queue);
        let before = batch.arrival();
        match polled {
            Ok(_) if !descriptors[1].revents().is_empty() => return,
            Ok(_) => drain_into(group, &mut buffer, &mut batch),
            Err(Errno::INTR) => continue,
            Err(error) => *batch = WatchQueue::Failed(WatchFailure::Read(error.into())),
        }
        let after = batch.arrival();
        drop(batch);
        if before != after
            && let Some(sender) = commands.upgrade()
        {
            let _ = sender.send(DriveCommand::Changed);
        }
        if matches!(after, WatchArrival::ReaderFailed) {
            return;
        }
    }
}
