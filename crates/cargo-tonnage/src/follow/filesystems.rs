//! Shares a fanotify group between roots of the same filesystem.

use std::os::fd::BorrowedFd;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;

use rustc_hash::FxHashMap;
use rustix::fs::Dev;

use super::WatchFailure;
use super::reader::KernelReader;
use super::reader::Subscription;
use super::reader::SubscriptionResult;

/// The live [`KernelReader`] for each open filesystem.
#[derive(Clone, Default)]
pub(crate) struct FilesystemWatches(Arc<Mutex<FxHashMap<Dev, Weak<KernelReader>>>>);

impl FilesystemWatches {
    pub(super) fn subscribe(
        &self,
        mount: BorrowedFd<'_>,
        subscriber: &Arc<Subscription>,
    ) -> Result<Arc<KernelReader>, WatchFailure> {
        let device = rustix::fs::fstat(mount)
            .map_err(|error| WatchFailure::Mark(error.into()))?
            .st_dev;
        let mut readers = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(reader) = readers.get(&device).and_then(Weak::upgrade) {
            if matches!(reader.subscribe(subscriber), SubscriptionResult::Subscribed) {
                return Ok(reader);
            }
            reader.join();
        }
        let reader = Arc::new(KernelReader::start(mount, subscriber)?);
        readers.insert(device, Arc::downgrade(&reader));
        drop(readers);
        Ok(reader)
    }
}
