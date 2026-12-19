//! Run parity tests with private reader state.

#[path = "fixed.rs"]
pub(crate) mod fixed;
#[path = "process.rs"]
pub(crate) mod process;
#[path = "../../src/state_directory.rs"]
mod state_directory;

use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
pub(crate) use process::TestResult;
pub(crate) use state_directory::STATE_DIRECTORY;

/// Keep the parity reader state in a private directory.
pub(crate) fn output_with_input(command: &mut FixtureCommand, input: &[u8]) -> TestResult<Output> {
    let state = fixture_tempdir("cargo-style-parity-state-");
    Ok(process::start(command.env(STATE_DIRECTORY, state.path()))?.output_with_input(input)?)
}

pub(crate) fn restore(root: &Path, group: &str) -> TestResult<Output> {
    output_with_input(&mut fixed::command(root, group)?, &[])
}
