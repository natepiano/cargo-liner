//! Follow the process that owns the account and serialize queue commands.

use std::fs;
use std::fs::File;
use std::io;
use std::io::BufReader;
use std::io::ErrorKind;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use rustix::io::Errno;
use rustix::process;
use rustix::process::Pid;
use rustix::process::Signal;
use serde::Deserialize;

use super::constants::SIGNAL_LOCK;
use super::mail::StaffWatch;
use super::waiter;
use crate::constants;
use crate::identity::StaffId;
use crate::outcome;
use crate::outcome::Problem;
use crate::routing::CodexAccount;
use crate::routing::StaffRow;
use crate::support::regular_file;

pub(super) enum Coverage {
    SameProcess,
    Retry,
}

#[derive(Deserialize)]
struct StaffRecord {
    schema: u64,
    rows:   Vec<StaffRow>,
}

pub(super) enum SignalTarget {
    Ready {
        home:   PathBuf,
        thread: String,
        name:   String,
    },
    Unavailable,
}

fn target(path: &Path, id: &str) -> SignalTarget {
    let (Ok(file), Ok(id)) = (regular_file::open(path), StaffId::try_from(id)) else {
        return SignalTarget::Unavailable;
    };
    let Ok(record) = serde_json::from_reader::<_, StaffRecord>(BufReader::new(file)) else {
        return SignalTarget::Unavailable;
    };
    let mut matches = record.rows.iter().filter(|row| row.id == id);
    if record.schema == 2
        && let (Some(row), None) = (matches.next(), matches.next())
        && let CodexAccount::Ready { home, thread } = row.codex_account()
    {
        return SignalTarget::Ready {
            home:   home.to_owned(),
            thread: thread.to_owned(),
            name:   row.name.clone(),
        };
    }
    SignalTarget::Unavailable
}

pub(super) fn current_target(
    id: &str,
    events: &OwnedFd,
    staff: &mut StaffWatch,
) -> Result<SignalTarget, Problem> {
    let path = constants::staff_record().map_err(Problem::refuse)?;
    let current = target(&path, id);
    if matches!(current, SignalTarget::Unavailable) && matches!(staff, StaffWatch::Inactive) {
        staff.start(events, &path)?;
        // A rename during the first read must not leave the waiter asleep.
        return Ok(target(&path, id));
    }
    Ok(current)
}

pub(super) fn coverage(pid: Pid, holder: Pid) -> Result<Coverage, Problem> {
    let id = holder.as_raw_nonzero();
    let path = PathBuf::from(format!("/proc/{id}/cmdline"));
    let command = match fs::read(&path) {
        Ok(command) => command,
        // The holder can exit after the kernel reports its lock.
        Err(error)
            if error.kind() == ErrorKind::NotFound
                || error.raw_os_error() == Some(Errno::SRCH.raw_os_error()) =>
        {
            return Ok(Coverage::Retry);
        },
        Err(error) => outcome::at("read waiter command line", &path, Err(error))?,
    };
    let command = String::from_utf8_lossy(&command);
    let args: Vec<_> = command.split_terminator('\0').collect();
    if let [_, "wait", "codex", _, number, _, _] = args.as_slice()
        && number.parse::<i32>() == Ok(pid.as_raw_nonzero().get())
    {
        return Ok(Coverage::SameProcess);
    }
    Ok(Coverage::Retry)
}

pub(super) fn lock(root: &Path) -> Result<File, Problem> {
    let path = root.join(SIGNAL_LOCK);
    let lock = waiter::lock_file(&path)?;
    outcome::at("lock Codex signals", &path, lock.lock())?;
    Ok(lock)
}

#[allow(unsafe_code, reason = "the child must request SIGKILL before exec")]
fn end_with_parent(command: &mut Command) {
    let parent = process::getpid();
    // SAFETY: The waiter has one thread. The child uses only async-signal-safe system calls
    // without allocation. The parent check covers a death before the signal request.
    unsafe {
        command.pre_exec(move || {
            process::set_parent_process_death_signal(Some(Signal::KILL))?;
            if process::getppid() != Some(parent) {
                return Err(Errno::SRCH.into());
            }
            Ok(())
        });
    }
}

pub(super) enum QueueResult {
    Queued,
    Failed(Problem),
    TimedOut(Problem),
}

pub(super) fn signal(home: &Path, thread: &str, count: usize, limit: Duration) -> QueueResult {
    let mut command = Command::new("codex");
    end_with_parent(&mut command);
    let mut child = match command
        .env("CODEX_HOME", home)
        .args(["queue", "--thread", thread, "--message"])
        .arg(waiter::message(count))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return QueueResult::Failed(outcome::failed("start command", error).into()),
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return QueueResult::Queued;
                }
                let error = io::Error::other(format!("command ended with {status}"));
                return QueueResult::Failed(error.into());
            },
            Ok(None) if start.elapsed() < limit => {
                thread::sleep(Duration::from_millis(10));
            },
            result => {
                let stopped = child.kill();
                let collected = child.wait();
                if let Err(error) = result {
                    return QueueResult::Failed(outcome::failed("check command", error).into());
                }
                // The queue may have accepted the signal even if cleanup fails.
                let error = if let Err(error) = collected {
                    outcome::failed("collect command", error)
                } else if let Err(error) = stopped {
                    outcome::failed("stop command", error)
                } else if limit.subsec_nanos() == 0 {
                    io::Error::other(format!("command exceeded {} seconds", limit.as_secs()))
                } else {
                    io::Error::other(format!(
                        "command exceeded {} milliseconds",
                        limit.as_millis()
                    ))
                };
                return QueueResult::TimedOut(error.into());
            },
        }
    }
}
