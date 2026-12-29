//! Follow the process that owns the account and serialize queue commands.

use std::ffi::OsStr;
use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::io::Errno;
use rustix::process;
use rustix::process::Pid;
use rustix::process::PidfdFlags;
use rustix::process::Signal;

use super::constants::SIGNAL_LOCK;
use super::mail::Deadline;
use super::waiter;

pub(super) enum Owner<'a> {
    Live(Session<'a>),
    Ended,
}

pub(super) enum Coverage {
    SameProcess,
    Retry,
}

pub(super) struct Session<'a> {
    pid:               Pid,
    pub(super) pidfd:  OwnedFd,
    pub(super) home:   PathBuf,
    pub(super) thread: &'a str,
    pub(super) limit:  Duration,
}

impl<'a> Session<'a> {
    pub(super) fn open(thread: &'a str, number: &str, seconds: &str) -> Result<Owner<'a>> {
        let limit = Duration::from_secs(seconds.parse().context("invalid time limit in seconds")?);
        ensure!(!limit.is_zero(), "time limit must be positive");
        let raw = number.parse::<i32>().context("invalid process ID")?;
        ensure!(raw > 0, "expected a positive process ID");
        let pid = Pid::from_raw(raw).context("invalid process ID")?;
        let pidfd = match process::pidfd_open(pid, PidfdFlags::empty()) {
            Err(Errno::SRCH) => return Ok(Owner::Ended),
            result => result.context("watch Codex process")?,
        };
        let environment = fs::read(format!("/proc/{raw}/environ"));
        if ended(&pidfd)? {
            return Ok(Owner::Ended);
        }
        let environment = environment.context("read Codex environment")?;
        let variable = |prefix: &[u8]| {
            environment
                .split(|&byte| byte == 0)
                .find_map(|entry| entry.strip_prefix(prefix))
                .filter(|value| !value.is_empty())
                .map(|value| PathBuf::from(OsStr::from_bytes(value)))
        };
        let home = variable(b"CODEX_HOME=")
            .or_else(|| variable(b"HOME=").map(|path| path.join(".codex")))
            .context("Codex process has no CODEX_HOME or HOME")?;
        Ok(Owner::Live(Self {
            pid,
            pidfd,
            home,
            thread,
            limit,
        }))
    }

    pub(super) fn coverage(&self, holder: Pid) -> Result<Coverage> {
        let id = holder.as_raw_nonzero();
        let command = match fs::read(format!("/proc/{id}/cmdline")) {
            Ok(command) => command,
            // The holder can exit after the kernel reports its lock.
            Err(error)
                if error.kind() == ErrorKind::NotFound
                    || error.raw_os_error() == Some(Errno::SRCH.raw_os_error()) =>
            {
                return Ok(Coverage::Retry);
            },
            Err(error) => return Err(error).context("read waiter command line"),
        };
        let command = String::from_utf8_lossy(&command);
        let args: Vec<_> = command.split_terminator('\0').collect();
        if let [_, "wait", "codex", _, _, number, _] = args.as_slice()
            && number.parse::<i32>() == Ok(self.pid.as_raw_nonzero().get())
        {
            return Ok(Coverage::SameProcess);
        }
        Ok(Coverage::Retry)
    }
}

pub(super) fn ended(pidfd: &OwnedFd) -> Result<bool> {
    let mut process = [PollFd::new(pidfd, PollFlags::IN)];
    Ok(waiter::poll(&mut process, Deadline::At(Duration::ZERO))? != 0)
}

pub(super) fn lock(root: &Path) -> Result<File> {
    let lock = waiter::lock_file(&root.join(SIGNAL_LOCK))?;
    lock.lock().context("lock Codex signals")?;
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

pub(super) fn signal(home: &Path, thread: &str, count: usize, limit: Duration) -> Result<()> {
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
        .context("start command")?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                ensure!(status.success(), "command ended with {status}");
                return Ok(());
            },
            Ok(None) if start.elapsed() < limit => {
                thread::sleep(Duration::from_millis(10));
            },
            result => {
                let stopped = child.kill();
                child.wait().context("collect command")?;
                stopped.context("stop command")?;
                result.context("check command")?;
                bail!("command exceeded {} seconds", limit.as_secs());
            },
        }
    }
}
