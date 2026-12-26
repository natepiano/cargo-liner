//! Keep the old process support for tests/next.rs until a second commit moves it to the runner.

#[path = "parity.rs"]
mod parity;
#[path = "process.rs"]
pub(crate) mod process;

use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
pub(crate) use parity::STATE_DIRECTORY;
pub(crate) use parity::TestResult;
pub(crate) use parity::restore;

/// Git needs no private state directory.
pub(crate) fn output_with_input(command: &mut FixtureCommand, input: &[u8]) -> TestResult<Output> {
    Ok(process::start(command)?.output_with_input(input)?)
}
