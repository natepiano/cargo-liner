//! Run parity tests with private reader state.

#[path = "../../src/child_wait.rs"]
mod child_wait;
#[path = "fixed.rs"]
mod fixed;
#[path = "../../src/state_directory.rs"]
mod state_directory;
#[path = "../../src/test_process.rs"]
#[expect(dead_code, reason = "This test uses only part of the process runner.")]
pub(crate) mod test_process;
#[path = "test_result.rs"]
mod test_result;

use std::path::Path;
use std::process::Command;
use std::process::Output;

pub(crate) use fixed::Fixture;
pub(crate) use state_directory::STATE_DIRECTORY;
use test_process::TestProcess;
use test_process::private_directory;
pub(crate) use test_result::TestResult;

/// Keep the parity reader state in a private directory.
pub(crate) fn output_with_input(command: &mut Command, input: &[u8]) -> TestResult<Output> {
    let state = private_directory("cargo-style-parity-state-");
    Ok(TestProcess::start(command.env(STATE_DIRECTORY, state.path()))?.output_with_input(input)?)
}

pub(crate) fn restore<'a>(root: &Path, fixture: impl Into<Fixture<'a>>) -> TestResult<Output> {
    output_with_input(&mut fixed::command(root, fixture)?, &[])
}
