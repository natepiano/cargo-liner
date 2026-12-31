//! The mailbox lock orders turn changes and checks after publication.

#[cfg(target_os = "linux")]
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Result as IoResult;
#[cfg(target_os = "linux")]
use std::io::Write;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
use rustix::event;
#[cfg(target_os = "linux")]
use rustix::event::PollFd;
#[cfg(target_os = "linux")]
use rustix::event::PollFlags;
#[cfg(target_os = "linux")]
use rustix::event::Timespec;
use rustix::io::Errno;
use rustix::process;
use rustix::process::Pid;
#[cfg(target_os = "linux")]
use rustix::process::PidfdFlags;

use super::LockMode;
use super::Mailbox;
use super::lock;
use crate::constants::LOCK;
use crate::outcome;
use crate::support::regular_file;

const TURN: &str = "turn";

impl Mailbox {
    pub(crate) fn unread_notices(&self) -> PathBuf { self.root.join("unread-notices") }

    #[cfg(target_os = "linux")]
    pub(crate) fn begin_turn(&self, pid: i32) -> IoResult<()> {
        let _guard = lock::lock(&self.root.join(LOCK), LockMode::Create)?;
        let path = self.root.join(TURN);
        let mut file = lock::lock(&path, LockMode::Create)?;
        outcome::at("empty", &path, file.set_len(0))?;
        outcome::at("write", &path, writeln!(file, "{pid}"))
    }

    // Keep the mailbox lock until the hook publishes the new signal time.
    #[cfg(target_os = "linux")]
    pub(crate) fn end_turn(&self) -> IoResult<File> {
        let guard = lock::lock(&self.root.join(LOCK), LockMode::Create)?;
        let path = self.root.join(TURN);
        match lock::lock(&path, LockMode::Existing) {
            Ok(file) => outcome::at("empty", &path, file.set_len(0)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }?;
        Ok(guard)
    }

    pub(crate) fn in_turn(&self) -> IoResult<bool> {
        let _guard = lock::lock(&self.root.join(LOCK), LockMode::Create)?;
        let path = self.root.join(TURN);
        let file = match regular_file::open(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            result => result?,
        };
        let text = outcome::at("read", &path, io::read_to_string(file))?;
        let Ok(pid) = text.trim().parse::<i32>() else {
            return Ok(false);
        };
        if pid <= 0 {
            return Ok(false);
        }
        alive(pid)
    }
}

#[cfg(target_os = "linux")]
fn alive(pid: i32) -> IoResult<bool> {
    let Some(pid) = Pid::from_raw(pid) else {
        return Ok(false);
    };
    let fd = match process::pidfd_open(pid, PidfdFlags::empty()) {
        Err(Errno::SRCH) => return Ok(false),
        result => result?,
    };
    let mut agent = [PollFd::new(&fd, PollFlags::IN)];
    Ok(event::poll(&mut agent, Some(&Timespec::default()))? == 0)
}

#[cfg(not(target_os = "linux"))]
fn alive(pid: i32) -> IoResult<bool> {
    let Some(pid) = Pid::from_raw(pid) else {
        return Ok(false);
    };
    match process::test_kill_process(pid) {
        Ok(()) | Err(Errno::PERM) => Ok(true),
        Err(Errno::SRCH) => Ok(false),
        Err(error) => Err(error.into()),
    }
}
