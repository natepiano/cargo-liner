//! Ownership of a test command and the descendants its pausing shims start.

use std::io;
use std::process::Output;

use super::child::ChildProcess;
use super::constants::GIT_COMMAND_DEADLINE;
use super::spawn_observation;
use crate::fixtures::FixtureCommand as Command;

/// A test command whose entire process group is terminated when its owner unwinds.
/// Keep this guard before the temporary directories used by a pausing shim are removed.
pub(crate) struct TestProcessGroup {
    pub(super) process: ChildProcess,
}

impl TestProcessGroup {
    /// Start a command in its own group, preserving its configured streams.
    ///
    /// # Errors
    /// Returns the operating system error if the command cannot start.
    pub(crate) fn spawn(command: &mut Command) -> io::Result<Self> {
        Ok(Self {
            process: spawn_observation::with_spawn_lock(|| {
                ChildProcess::spawn(command.command_mut())
            })??,
        })
    }

    /// Supply input while draining output, ending the group on exit or timeout.
    ///
    /// # Errors
    /// Returns a named timeout or a pipe, worker, or wait error.
    pub(crate) fn output_with_input(self, input: &[u8]) -> io::Result<Output> {
        self.process
            .output(input.to_vec(), GIT_COMMAND_DEADLINE, ChildProcess::stop)
    }
}
