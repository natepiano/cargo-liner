//! The end of the Courier process, as a part of a wait for sockets.

use std::io::Error;
use std::io::ErrorKind;
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;

use rustix::event::PollFd;
#[cfg(target_os = "linux")]
use rustix::event::PollFlags;
#[cfg(target_os = "linux")]
use rustix::io::Errno;
#[cfg(target_os = "linux")]
use rustix::process;
#[cfg(target_os = "linux")]
use rustix::process::PidfdFlags;

#[cfg(target_os = "macos")]
use super::constants::COURIER_CHECK_INTERVAL;
use super::endpoint::Endpoint;
use super::peer::PeerError;
use crate::budget::Budget;
#[cfg(target_os = "linux")]
use crate::process::Pid;
use crate::process::ProcessError;
use crate::stream;

/// A descriptor that is ready to read when the Courier process ends.
#[cfg(target_os = "linux")]
pub(super) struct CourierEnd(OwnedFd);

#[cfg(target_os = "linux")]
impl CourierEnd {
    /// Requires that the Courier process runs. The check comes after the open, so the descriptor
    /// is not for a later process with the same `Pid`.
    pub(super) fn watch(courier: &Endpoint, budget: &mut Budget) -> Result<Self, PeerError> {
        let descriptor = open(courier.pid).map_err(|error| {
            if error.raw_os_error() == Some(Errno::SRCH.raw_os_error()) {
                PeerError::NoCourier
            } else {
                PeerError::Watch(error)
            }
        })?;
        courier.require_live(budget)?;
        Ok(Self(descriptor))
    }

    /// Waits until one of `sockets` is ready. The end of the Courier is an error.
    pub(super) fn wait<'socket>(
        &'socket self,
        sockets: &mut Vec<PollFd<'socket>>,
        budget: &Budget,
    ) -> Result<(), WaitError> {
        sockets.push(PollFd::new(&self.0, PollFlags::IN));
        let result = stream::wait(sockets, &budget.deadline);
        let end = sockets.pop();
        result?;
        if end.is_some_and(|end| !end.revents().is_empty()) {
            return Err(PeerError::NoCourier.into());
        }
        Ok(())
    }
}

/// The Courier process. A check after each short part of a wait shows its end, because no safe call
/// gives a descriptor for it.
#[cfg(target_os = "macos")]
pub(super) struct CourierEnd(Endpoint);

#[cfg(target_os = "macos")]
impl CourierEnd {
    /// Requires that the Courier process runs.
    pub(super) fn watch(courier: &Endpoint, budget: &mut Budget) -> Result<Self, PeerError> {
        courier.require_live(budget)?;
        Ok(Self(courier.clone()))
    }

    /// Waits until one of `sockets` is ready or `COURIER_CHECK_INTERVAL` passes. The end of the
    /// Courier is an error.
    pub(super) fn wait(
        &self,
        sockets: &mut [PollFd<'_>],
        budget: &mut Budget,
    ) -> Result<(), WaitError> {
        // At the end of the budget nothing is known about the Courier, so this check comes first.
        budget
            .deadline
            .remaining()
            .map_err(|error| Error::new(ErrorKind::TimedOut, error))?;
        self.0.require_live(budget)?;
        let part = budget.deadline.within(COURIER_CHECK_INTERVAL);
        Ok(stream::wait(sockets, &part)?)
    }
}

/// Why the wait for the Courier gives no request.
#[derive(Debug, thiserror::Error)]
pub(super) enum WaitError {
    #[error(transparent)]
    Courier(PeerError),
    #[error("the Courier made no request")]
    Io(#[from] Error),
}

impl From<PeerError> for WaitError {
    /// A budget that is used up says nothing about the Courier.
    fn from(error: PeerError) -> Self {
        match error {
            PeerError::Process(ProcessError::Budget { source, .. }) => {
                Self::Io(Error::other(source))
            },
            error => Self::Courier(error),
        }
    }
}

#[cfg(target_os = "linux")]
fn open(pid: Pid) -> Result<OwnedFd, Error> {
    let number = pid
        .to_string()
        .parse::<i32>()
        .map_err(|error| Error::new(ErrorKind::InvalidInput, error))?;
    let pid = process::Pid::from_raw(number).ok_or(Errno::SRCH)?;
    Ok(process::pidfd_open(pid, PidfdFlags::empty())?)
}
