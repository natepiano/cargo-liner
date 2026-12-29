//! `FixtureCommand::spawn` and `FixtureCommand::output` use the shared spawn lock.

use std::ffi::OsStr;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::Child;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

use crate::git;

/// A fixture command whose launches share Git's pipe-creation lock.
///
/// The builder calls do not give out the standard command. `command_mut` gives it to the helpers
/// that take the lock themselves. A test must not use it to start a process.
#[derive(Debug)]
pub struct FixtureCommand {
    command: Command,
}

impl FixtureCommand {
    /// Configure a fixture executable without starting it.
    #[must_use]
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            command: Command::new(program),
        }
    }

    /// Append one literal argument.
    pub fn arg(&mut self, argument: impl AsRef<OsStr>) -> &mut Self {
        self.command.arg(argument);
        self
    }

    /// Append literal arguments.
    pub fn args<I, S>(&mut self, arguments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(arguments);
        self
    }

    /// Set the child's working directory.
    pub fn current_dir(&mut self, directory: impl AsRef<Path>) -> &mut Self {
        self.command.current_dir(directory);
        self
    }

    /// Set one child environment variable.
    pub fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.command.env(name, value);
        self
    }

    /// Remove one child environment variable.
    pub fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self {
        self.command.env_remove(name);
        self
    }

    /// Configure the child's input stream.
    pub fn stdin(&mut self, stream: impl Into<Stdio>) -> &mut Self {
        self.command.stdin(stream);
        self
    }

    /// Configure the child's output stream for a spawned child.
    pub fn stdout(&mut self, stream: impl Into<Stdio>) -> &mut Self {
        self.command.stdout(stream);
        self
    }

    /// Configure the child's error stream for a spawned child.
    pub fn stderr(&mut self, stream: impl Into<Stdio>) -> &mut Self {
        self.command.stderr(stream);
        self
    }

    /// Choose a process group for a directly spawned child.
    pub fn process_group(&mut self, group: i32) -> &mut Self {
        self.command.process_group(group);
        self
    }

    /// Launch with configured streams, serialized against every fixture pipe setup.
    ///
    /// # Errors
    /// Returns a spawn error or a poisoned spawn-lock error.
    pub fn spawn(&mut self) -> io::Result<Child> { git::with_spawn_lock(|| self.command.spawn())? }

    /// Capture both output streams with the shared exit and cleanup deadlines.
    ///
    /// # Errors
    /// Returns a spawn, timeout, or pipe error.
    pub fn output(&mut self) -> io::Result<Output> { git::command_output(&mut self.command) }

    pub(crate) const fn command_mut(&mut self) -> &mut Command { &mut self.command }
}
