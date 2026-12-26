//! The `move` command. It stops a mailbox and lists its mail for another sender, or it starts the
//! mailbox again.
//!
//! Each step can run again after a stop of the process, and each text stays in at least one place.

mod command;
mod list;
mod transition;

pub(crate) use command::run;
pub(super) use transition::FindService;
#[cfg(test)]
pub(super) use transition::Started;
#[cfg(test)]
pub(super) use transition::Stopped;
#[cfg(test)]
pub(super) use transition::Transfer;
pub(super) use transition::is_moved;
