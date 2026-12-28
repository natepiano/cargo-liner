//! Bounded standard-library command and child waits for fixtures.

#[path = "spawn_observation.rs"]
mod spawn_observation;
#[path = "test_process_group.rs"]
mod test_process_group;

use std::io;
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::time::Duration;

pub(crate) use spawn_observation::SpawnContention;
pub(crate) use spawn_observation::observe_spawn_contention;
pub(crate) use spawn_observation::with_spawn_lock;
pub(crate) use test_process_group::TestProcessGroup;

use super::child as child_process;
use super::child::ChildProcess;
use super::child::DescendantCleanup;
use super::constants::GIT_COMMAND_DEADLINE;
use super::constants::PIPE_EOF_DEADLINE;
use crate::fixtures::FixtureCommand;

/// Fixture command execution with the shared child-process deadline.
pub(crate) trait CommandDeadlineExt {
    /// Collect output with a named timeout and process-group cleanup.
    ///
    /// # Errors
    /// Returns a spawn error, named timeout or pipe error.
    fn bounded_output(&mut self) -> io::Result<Output>;

    /// Wait for command exit with a named timeout.
    ///
    /// # Errors
    /// Returns a spawn error, named timeout or pipe error.
    fn bounded_status(&mut self) -> io::Result<ExitStatus>;
}

impl CommandDeadlineExt for Command {
    fn bounded_output(&mut self) -> io::Result<Output> { command_output(self) }

    fn bounded_status(&mut self) -> io::Result<ExitStatus> {
        let mut process = with_spawn_lock(|| ChildProcess::spawn(self))??;
        process.wait(GIT_COMMAND_DEADLINE)
    }
}

/// Bounded waits for fixtures that already own a standard-library child.
pub(crate) trait ChildDeadlineExt {
    /// Drain and collect the child with a deadline, without owning its parent's group.
    ///
    /// # Errors
    /// Returns a named timeout, wait error, or pipe error.
    fn bounded_wait_with_output(self) -> io::Result<Output>;

    /// Reap a child without waiting forever after an unsuccessful termination.
    ///
    /// # Errors
    /// Returns a named timeout or a wait error.
    fn bounded_wait(&mut self) -> io::Result<ExitStatus>;
}

impl ChildDeadlineExt for Child {
    fn bounded_wait_with_output(self) -> io::Result<Output> {
        let command = format!("child {}", self.id());
        ChildProcess::from_child(self, command, DirectChildOnly).output(
            Vec::new(),
            GIT_COMMAND_DEADLINE,
            |_| {},
        )
    }

    fn bounded_wait(&mut self) -> io::Result<ExitStatus> {
        let command = format!("child {}", self.id());
        let result = child_process::wait_for_exit(self, &command, GIT_COMMAND_DEADLINE);
        if result.is_err() {
            let _ = self.kill();
            let _ = child_process::wait_for_exit(self, &command, PIPE_EOF_DEADLINE);
        }
        result
    }
}

/// A standard-library child whose parent's process group is never ours to stop.
struct DirectChildOnly;

impl DescendantCleanup for DirectChildOnly {
    fn stop_descendants(&self, _: u32) {}
}

impl CommandDeadlineExt for FixtureCommand {
    fn bounded_output(&mut self) -> io::Result<Output> { self.output() }

    fn bounded_status(&mut self) -> io::Result<ExitStatus> { self.command_mut().bounded_status() }
}

/// Capture a fixture command with bounded exit and pipe waits.
///
/// # Errors
/// Returns a named timeout, spawn error, or pipe error.
pub(crate) fn command_output(command: &mut Command) -> std::io::Result<Output> {
    child_process::command_output(command, GIT_COMMAND_DEADLINE)
}

/// Capture a fixture whose full setup needs a caller-selected deadline.
///
/// # Errors
/// Returns a spawn error, a named timeout, or a pipe error.
pub fn fixture_output_with_deadline(
    command: &mut FixtureCommand,
    deadline: Duration,
) -> std::io::Result<Output> {
    child_process::command_output(command.command_mut(), deadline)
}
