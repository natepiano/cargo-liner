//! Follow the process that owns the account and serialize queue commands.

use std::env;
use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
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

use super::constants::SIGNAL_LOCK;
use super::waiter;
use crate::outcome;
use crate::outcome::Problem;

pub(super) enum Coverage {
    SameProcess,
    Retry,
}

pub(super) struct Session<'a> {
    pub(super) home:   PathBuf,
    pub(super) thread: &'a str,
    pub(super) limit:  Duration,
}

impl<'a> Session<'a> {
    pub(super) fn open(thread: &'a str, limit: Duration) -> Result<Self, Problem> {
        let folder = |key: &str| {
            env::var_os(key)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        };
        let home = folder("CODEX_HOME")
            .or_else(|| folder("HOME").map(|path| path.join(".codex")))
            .ok_or_else(|| Problem::refuse("waiter has no CODEX_HOME or HOME"))?;
        Ok(Self {
            home,
            thread,
            limit,
        })
    }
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
    if let [_, "wait", "codex", _, _, number, _] = args.as_slice()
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

pub(super) fn signal(
    home: &Path,
    thread: &str,
    count: usize,
    limit: Duration,
) -> Result<(), Problem> {
    let mut command = Command::new("codex");
    end_with_parent(&mut command);
    let mut child = command
        .env("CODEX_HOME", home)
        .args(["queue", "--thread", thread, "--message"])
        .arg(waiter::message(count))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| outcome::failed("start command", error))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(io::Error::other(format!("command ended with {status}")).into());
            },
            Ok(None) if start.elapsed() < limit => {
                thread::sleep(Duration::from_millis(10));
            },
            result => {
                let stopped = child.kill();
                child
                    .wait()
                    .map_err(|error| outcome::failed("collect command", error))?;
                stopped.map_err(|error| outcome::failed("stop command", error))?;
                result.map_err(|error| outcome::failed("check command", error))?;
                return Err(io::Error::other(format!(
                    "command exceeded {} seconds",
                    limit.as_secs()
                ))
                .into());
            },
        }
    }
}
