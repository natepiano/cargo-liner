//! The process records of Linux in `/proc`.

use std::fs;
use std::fs::DirEntry;
use std::fs::File;
use std::fs::Metadata;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;

use rustix::fs::OFlags;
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
use super::constants::FDINFO_BYTES;
use super::constants::NAME_BYTES;
use super::constants::OPEN_FILES;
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

/// Reads the arguments in the first `ARGUMENTS_BYTES` of the command line.
/// The limit can cut the last argument. A complete command line ends with an empty part.
/// An empty command line gives `ProcessError::Empty` for a live process.
/// A process that ended gives `ProcessError::Gone`.
pub(crate) fn arguments(pid: Pid, budget: &mut Budget) -> Result<Vec<Vec<u8>>, ProcessError> {
    let text = bounded::read_start(open(pid, "cmdline")?, ARGUMENTS_BYTES, budget)
        .map_err(|error| read_failure(pid, error))?;
    if text.is_empty() {
        return Err(empty_text(pid));
    }
    Ok(text.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect())
}

/// Visits regular files that match `wanted` and that the process has open for writing.
pub(crate) fn visit_writable_files(
    pid: Pid,
    budget: &mut Budget,
    wanted: impl Fn(&Path) -> bool,
    visit: impl FnMut(&Metadata),
) -> Result<(), ProcessError> {
    let folder = format!("{PROCESSES}/{pid}/fd");
    let files = fs::read_dir(folder).map_err(|error| read_error(pid, error))?;
    visit_files(pid, budget, files, wanted, visit, OPEN_FILES)
}

fn visit_files(
    pid: Pid,
    budget: &mut Budget,
    files: impl Iterator<Item = io::Result<DirEntry>>,
    wanted: impl Fn(&Path) -> bool,
    mut visit: impl FnMut(&Metadata),
    limit: usize,
) -> Result<(), ProcessError> {
    for (index, entry) in files.enumerate() {
        if index >= limit {
            return Err(ProcessError::Unreadable {
                pid,
                source: Error::other("the process has too many open files"),
            });
        }
        budget
            .deadline
            .remaining()
            .map_err(|error| read_failure(pid, error.into()))?;
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(read_error(pid, error)),
        };
        // The process can close a descriptor at any time during this visit.
        match writable_file(pid, &entry, &wanted, budget) {
            Ok(Some(metadata)) => visit(&metadata),
            Ok(None) | Err(ProcessError::Gone(_)) => {},
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn writable_file(
    pid: Pid,
    entry: &DirEntry,
    wanted: &impl Fn(&Path) -> bool,
    budget: &mut Budget,
) -> Result<Option<Metadata>, ProcessError> {
    let path = entry.path();
    let target = fs::read_link(&path).map_err(|error| read_error(pid, error))?;
    if !wanted(&target) {
        return Ok(None);
    }
    let metadata = fs::metadata(&path).map_err(|error| read_error(pid, error))?;
    if !metadata.is_file() {
        return Ok(None);
    }
    let info = PathBuf::from(format!("{PROCESSES}/{pid}/fdinfo")).join(entry.file_name());
    let file = File::open(info).map_err(|error| read_error(pid, error))?;
    let bytes = bounded::read_start(file, FDINFO_BYTES, budget)
        .map_err(|error| read_failure(pid, error))?;
    let Some(value) = bytes
        .split(|byte| *byte == b'\n')
        .find_map(|line| line.strip_prefix(b"flags:"))
    else {
        return Ok(None);
    };
    let flags = str::from_utf8(value.trim_ascii())
        .ok()
        .and_then(|value| u32::from_str_radix(value, 8).ok())
        .ok_or(ProcessError::Malformed(pid))?;
    let mode = OFlags::from_bits_retain(flags) & OFlags::ACCMODE;
    // A new file can have the same descriptor.
    let same = fs::read_link(path).map_err(|error| read_error(pid, error))? == target;
    Ok((same && (mode == OFlags::WRONLY || mode == OFlags::RDWR)).then_some(metadata))
}

/// Gives each variable and its value to `visit` until `visit` stops the read.
/// An environment can be larger than the other facts of a process.
/// An empty environment gives `ProcessError::Empty` for a live process.
/// A process that ended gives `ProcessError::Gone`.
pub(crate) fn visit_environment(
    pid: Pid,
    budget: &mut Budget,
    mut visit: impl FnMut(&[u8]) -> ControlFlow<()>,
) -> Result<(), ProcessError> {
    let mut reader = CountedReader::new(open(pid, "environ")?, budget);
    let mut read = |buffer: &mut [u8]| {
        reader
            .read(buffer)
            .map_err(|error| read_failure(pid, error.into()))
    };
    let mut chunk = [0; ENVIRONMENT_CHUNK_BYTES];
    let mut count = read(&mut chunk)?;
    if count == 0 {
        return Err(empty_text(pid));
    }
    let mut variable = Vec::new();
    while count > 0 {
        for part in chunk[..count].split_inclusive(|byte| *byte == 0) {
            variable.extend_from_slice(part);
            if variable.pop_if(|byte| *byte == 0).is_some() {
                if visit(&variable).is_break() {
                    return Ok(());
                }
                variable.clear();
            }
        }
        count = read(&mut chunk)?;
    }
    Ok(())
}

fn empty_text(pid: Pid) -> ProcessError {
    executable(pid).err().unwrap_or(ProcessError::Empty(pid))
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
    let gone = |error: &Error| {
        error.kind() == ErrorKind::NotFound
            || error.raw_os_error() == Some(Errno::SRCH.raw_os_error())
    };
    // During exit, the kernel can restrict access to fd after it removes the exe link.
    if gone(&source)
        || (source.kind() == ErrorKind::PermissionDenied
            && fs::read_link(format!("{PROCESSES}/{pid}/exe")).is_err_and(|error| gone(&error)))
    {
        ProcessError::Gone(pid)
    } else {
        error::unreadable(pid, source)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::io::ErrorKind;
    use std::process::Command;

    use rustix::process;
    use rustix::process::WaitId;
    use rustix::process::WaitIdOptions;

    use super::Pid;
    use super::ProcessError;
    use super::ProcessRecord;
    use super::ProcessStart;
    use super::parse;
    use super::visit_files;
    use crate::budget::tests;

    const PID: Pid = Pid(7);

    fn record(state: &str, threads: &str) -> Result<ProcessRecord, ProcessError> {
        let text =
            format!("7 (a) b) {state} 3 7 7 0 -1 0 0 0 0 0 0 0 0 0 20 0 {threads} 0 500 0 0\n");
        parse(PID, text.as_bytes())
    }

    #[test]
    fn permission_denied_means_gone_only_after_exit() -> io::Result<()> {
        let denied = |pid| super::read_error(pid, ErrorKind::PermissionDenied.into());
        let own = Pid::from(std::process::id());
        assert!(matches!(denied(own), ProcessError::Unreadable { pid, .. } if pid == own));

        let mut child = Command::new("true").spawn()?;
        let exited = Pid::from(child.id());
        process::waitid(
            WaitId::Pid(process::Pid::from_child(&child)),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        )?;
        let error = denied(exited);
        child.wait()?;
        assert!(matches!(error, ProcessError::Gone(pid) if pid == exited));
        Ok(())
    }

    #[test]
    fn one_descriptor_above_the_limit_stops_the_visit() -> io::Result<()> {
        let pid = Pid::from(std::process::id());
        let visit = |limit| {
            let files = fs::read_dir("/proc/self/fd")?.take(2);
            io::Result::Ok(visit_files(
                pid,
                &mut tests::ample(),
                files,
                |_| false,
                |_| {},
                limit,
            ))
        };
        assert!(visit(2)?.is_ok());
        assert!(matches!(visit(1)?, Err(ProcessError::Unreadable { .. })));
        Ok(())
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
