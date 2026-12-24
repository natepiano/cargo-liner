//! The process records of Linux in `/proc`.

use std::fs;
use std::fs::File;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use rustix::io::Errno;
use rustix::net::sockopt;

use super::Pid;
use super::ProcessError;
use super::ProcessRecord;
use super::ProcessStart;
use super::constants::EXITED_STATES;
use super::constants::PARENT_FIELD;
use super::constants::RECORD_BYTES;
use super::constants::START_FIELD;
use super::constants::STATE_FIELD;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;

pub(super) fn record(pid: Pid, budget: &mut Budget) -> Result<ProcessRecord, ProcessError> {
    let file = File::open(format!("/proc/{pid}/stat")).map_err(|error| unreadable(pid, error))?;
    let bytes = bounded::read_capped(file, RECORD_BYTES, budget).map_err(|error| match error {
        ReadError::Io(error) => unreadable(pid, error),
        ReadError::TooLarge => ProcessError::Malformed(pid),
        source => ProcessError::Budget { pid, source },
    })?;
    // The kernel can cut the name inside a UTF-8 character, so only the fields are text.
    let fields: Vec<&str> = bytes
        .iter()
        .rposition(|byte| *byte == b')')
        .and_then(|name_end| str::from_utf8(&bytes[name_end + 1..]).ok())
        .map_or_default(|fields| fields.split_ascii_whitespace().collect());
    let (Some(state), Some(parent), Some(start)) = (
        fields.get(STATE_FIELD),
        fields.get(PARENT_FIELD).and_then(|text| text.parse().ok()),
        fields
            .get(START_FIELD)
            .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit())),
    ) else {
        return Err(ProcessError::Malformed(pid));
    };
    if EXITED_STATES.contains(state) {
        return Err(ProcessError::Gone(pid));
    }
    Ok(ProcessRecord {
        start:  ProcessStart((*start).to_owned()),
        parent: Pid(parent),
    })
}

pub(super) fn executable(pid: Pid) -> Result<PathBuf, ProcessError> {
    fs::read_link(format!("/proc/{pid}/exe")).map_err(|error| unreadable(pid, error))
}

pub(super) fn peer(socket: &UnixStream) -> io::Result<Pid> {
    let credentials = sockopt::socket_peercred(socket)?;
    Ok(Pid(credentials.pid.as_raw_pid().unsigned_abs()))
}

fn unreadable(pid: Pid, source: Error) -> ProcessError {
    // An exit between the open and the read gives `ESRCH`.
    if source.kind() == ErrorKind::NotFound
        || source.raw_os_error() == Some(Errno::SRCH.raw_os_error())
    {
        ProcessError::Gone(pid)
    } else {
        ProcessError::Unreadable { pid, source }
    }
}
