//! The process records of Linux in `/proc`.

use std::fs;
use std::fs::File;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use rustix::io::Errno;
use rustix::net::sockopt;
use rustix::process;

use super::Pid;
use super::ProcessError;
use super::ProcessRecord;
use super::ProcessStart;
use super::constants::ARGUMENTS_BYTES;
use super::constants::ENVIRONMENT_CHUNK_BYTES;
use super::constants::EXITED_STATES;
use super::constants::NAME_BYTES;
use super::constants::PARENT_FIELD;
use super::constants::PROCESSES;
use super::constants::RECORD_BYTES;
use super::constants::START_FIELD;
use super::constants::STATE_FIELD;
use super::constants::THREADS_FIELD;
use super::constants::ZOMBIE_STATE;
use super::error;
use crate::bounded;
use crate::bounded::CountedReader;
use crate::bounded::ReadError;
use crate::budget::Budget;

pub(super) fn record(pid: Pid, budget: &mut Budget) -> Result<ProcessRecord, ProcessError> {
    let bytes = bounded::read_capped(open(pid, "stat")?, RECORD_BYTES, budget)
        .map_err(|error| read_failure(pid, error))?;
    parse(pid, &bytes)
}

/// Reads the text of `/proc/<pid>/stat`.
fn parse(pid: Pid, bytes: &[u8]) -> Result<ProcessRecord, ProcessError> {
    // The kernel can cut the name inside a UTF-8 character, so only the fields are text.
    let fields: Vec<&str> = bytes
        .iter()
        .rposition(|byte| *byte == b')')
        .and_then(|name_end| str::from_utf8(&bytes[name_end + 1..]).ok())
        .map_or_default(|fields| fields.split_ascii_whitespace().collect());
    let (Some(state), Some(parent), Some(threads), Some(start)) = (
        fields.get(STATE_FIELD),
        fields.get(PARENT_FIELD).and_then(|text| text.parse().ok()),
        fields
            .get(THREADS_FIELD)
            .and_then(|text| text.parse::<u32>().ok()),
        fields
            .get(START_FIELD)
            .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit())),
    ) else {
        return Err(ProcessError::Malformed(pid));
    };
    if EXITED_STATES.contains(state) || (*state == ZOMBIE_STATE && threads <= 1) {
        return Err(ProcessError::Gone(pid));
    }
    Ok(ProcessRecord {
        start:  ProcessStart((*start).to_owned()),
        parent: Pid(parent),
    })
}

pub(super) fn executable(pid: Pid) -> Result<PathBuf, ProcessError> {
    fs::read_link(format!("{PROCESSES}/{pid}/exe")).map_err(|error| read_error(pid, error))
}

pub(super) fn peer(socket: &UnixStream) -> io::Result<Pid> {
    let credentials = sockopt::socket_peercred(socket)?;
    Ok(Pid(credentials.pid.as_raw_pid().unsigned_abs()))
}

/// The processes of this user whose program has the name `name`.
pub(crate) fn named(name: &str, budget: &mut Budget) -> Result<Vec<Pid>, ProcessError> {
    let user = process::getuid().as_raw();
    let mut pids = Vec::new();
    for entry in fs::read_dir(PROCESSES).map_err(ProcessError::List)? {
        let entry = entry.map_err(ProcessError::List)?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
            .map(Pid)
        else {
            continue;
        };
        // A process that ended has no owner.
        if entry.metadata().is_ok_and(|folder| folder.uid() == user) {
            match program_name(pid, budget) {
                Ok(found) if found == name.as_bytes() => pids.push(pid),
                Ok(_) | Err(ProcessError::Gone(_) | ProcessError::OtherUser(_)) => {},
                Err(error) => return Err(error),
            }
        }
    }
    Ok(pids)
}

fn program_name(pid: Pid, budget: &mut Budget) -> Result<Vec<u8>, ProcessError> {
    let mut name = bounded::read_capped(open(pid, "comm")?, NAME_BYTES, budget)
        .map_err(|error| read_failure(pid, error))?;
    name.pop_if(|byte| *byte == b'\n');
    Ok(name)
}

/// The arguments in the first `ARGUMENTS_BYTES` of the command line. The last one can be cut, and
/// it is empty after a complete command line.
pub(crate) fn arguments(pid: Pid, budget: &mut Budget) -> Result<Vec<Vec<u8>>, ProcessError> {
    let text = bounded::read_start(open(pid, "cmdline")?, ARGUMENTS_BYTES, budget)
        .map_err(|error| read_failure(pid, error))?;
    Ok(text.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect())
}

/// Gives each variable with its value to `visit`, until it stops the read. An environment can be
/// larger than the other facts of a process.
pub(crate) fn visit_environment(
    pid: Pid,
    budget: &mut Budget,
    mut visit: impl FnMut(&[u8]) -> ControlFlow<()>,
) -> Result<(), ProcessError> {
    let mut reader = CountedReader::new(open(pid, "environ")?, budget);
    let mut chunk = [0; ENVIRONMENT_CHUNK_BYTES];
    let mut variable = Vec::new();
    loop {
        let count = reader
            .read(&mut chunk)
            .map_err(|error| read_failure(pid, error.into()))?;
        if count == 0 {
            return Ok(());
        }
        for part in chunk[..count].split_inclusive(|byte| *byte == 0) {
            variable.extend_from_slice(part);
            if variable.pop_if(|byte| *byte == 0).is_some() {
                if visit(&variable).is_break() {
                    return Ok(());
                }
                variable.clear();
            }
        }
    }
}

fn open(pid: Pid, name: &str) -> Result<File, ProcessError> {
    File::open(format!("{PROCESSES}/{pid}/{name}")).map_err(|error| read_error(pid, error))
}

fn read_failure(pid: Pid, error: ReadError) -> ProcessError {
    match error {
        ReadError::Io(error) => read_error(pid, error),
        ReadError::TooLarge => ProcessError::Malformed(pid),
        source => ProcessError::Budget { pid, source },
    }
}

fn read_error(pid: Pid, source: Error) -> ProcessError {
    // An exit between the open and the read gives `ESRCH`.
    if source.kind() == ErrorKind::NotFound
        || source.raw_os_error() == Some(Errno::SRCH.raw_os_error())
    {
        ProcessError::Gone(pid)
    } else {
        error::unreadable(pid, source)
    }
}

#[cfg(test)]
mod tests {
    use super::Pid;
    use super::ProcessError;
    use super::ProcessRecord;
    use super::ProcessStart;
    use super::parse;

    const PID: Pid = Pid(7);

    fn record(state: &str, threads: &str) -> Result<ProcessRecord, ProcessError> {
        let text =
            format!("7 (a) b) {state} 3 7 7 0 -1 0 0 0 0 0 0 0 0 0 20 0 {threads} 0 500 0 0\n");
        parse(PID, text.as_bytes())
    }

    #[test]
    fn a_process_runs_until_its_last_thread_exits() {
        for (state, threads) in [("S", "1"), ("Z", "2")] {
            assert!(
                matches!(
                    record(state, threads),
                    Ok(ProcessRecord { start, parent })
                        if start == ProcessStart("500".to_owned()) && parent == Pid(3)
                ),
                "{state} {threads}"
            );
        }
        for (state, threads) in [("Z", "1"), ("Z", "0"), ("X", "2"), ("x", "2")] {
            assert!(
                matches!(record(state, threads), Err(ProcessError::Gone(PID))),
                "{state} {threads}"
            );
        }
    }

    #[test]
    fn a_record_with_no_thread_count_is_malformed() {
        assert!(matches!(
            record("Z", "-"),
            Err(ProcessError::Malformed(PID))
        ));
    }
}
