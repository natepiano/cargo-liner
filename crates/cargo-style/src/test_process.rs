//! Run test commands in separate process groups with a time limit.

use std::fs::File;
use std::fs::Permissions;
use std::io;
use std::io::ErrorKind;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::process::Child;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use nix::sys::signal::Signal;
use nix::sys::signal::killpg;
use nix::unistd::Pid;
use tempfile::TempDir;

use super::child_wait;
use super::child_wait::ChildWait;

pub(super) const LIMIT: Duration = Duration::from_secs(30);
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(2);
static SPAWN: Mutex<()> = Mutex::new(());

struct ProcessGroup {
    child: Child,
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // A normal exit reaps the leader first. A live member keeps the group ID.
        // Sequential PID allocation prevents immediate reuse of an empty group's ID.
        if let Ok(id) = i32::try_from(self.child.id()) {
            let _ = killpg(Pid::from_raw(id), Signal::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

pub(crate) struct TestProcess {
    group:   ProcessGroup,
    command: String,
    stdout:  File,
    stderr:  File,
}

impl TestProcess {
    pub(crate) fn start(command: &mut Command) -> io::Result<Self> {
        Self::start_with_stderr(command, tempfile::tempfile()?)
    }

    /// Let the caller monitor a live child through a separate reader.
    pub(crate) fn start_with_stderr(command: &mut Command, stderr: File) -> io::Result<Self> {
        let stdout = tempfile::tempfile()?;
        command
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?);
        let child = {
            let guard = SPAWN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let child = command.spawn()?;
            drop(guard);
            child
        };
        Ok(Self {
            group: ProcessGroup { child },
            command: format!("{command:?}"),
            stdout,
            stderr,
        })
    }

    pub(crate) fn id(&self) -> u32 { self.group.child.id() }

    /// A true result means the system can reuse the child ID.
    pub(crate) fn has_exited(&mut self) -> io::Result<bool> {
        Ok(self.group.child.try_wait()?.is_some())
    }

    pub(super) fn wait_with_output(self) -> io::Result<Output> { self.collect(LIMIT) }

    pub(crate) fn output_with_input(mut self, input: &[u8]) -> io::Result<Output> {
        let mut stdin = self
            .group
            .child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("Missing test child stdin"))?;
        let input = input.to_vec();
        // A descendant outside the group can hold stdin open, so joining could block forever.
        drop(thread::spawn(move || stdin.write_all(&input)));
        self.wait_with_output()
    }

    pub(super) fn collect(mut self, limit: Duration) -> io::Result<Output> {
        drop(self.group.child.stdin.take());
        let exit = child_wait::wait_for_exit(&mut self.group.child, limit, POLL_INTERVAL)?;
        drop(self.group);
        let ChildWait::Exited(status) = exit else {
            let stderr = child_wait::read_output(&mut self.stderr)?;
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                format!(
                    "{} exceeded {limit:?}: {}",
                    self.command,
                    String::from_utf8_lossy(&stderr)
                ),
            ));
        };
        Ok(Output {
            status,
            stdout: child_wait::read_output(&mut self.stdout)?,
            stderr: child_wait::read_output(&mut self.stderr)?,
        })
    }
}

pub(crate) fn output(command: &mut Command) -> io::Result<Output> { output_within(command, LIMIT) }

pub(crate) fn output_within(command: &mut Command, limit: Duration) -> io::Result<Output> {
    TestProcess::start(command)?.collect(limit)
}

pub(crate) fn git_command() -> Command {
    let mut git = Command::new("git");
    git.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "gc.auto")
        .env("GIT_CONFIG_VALUE_0", "0")
        .env("GIT_CONFIG_KEY_1", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_1", "false");
    git
}

#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) fn private_directory(prefix: &str) -> TempDir {
    let parent = std::env::temp_dir()
        .canonicalize()
        .expect("resolve the system temporary directory");
    tempfile::Builder::new()
        .prefix(prefix)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .expect("create a private test directory")
}
