//! Parity and Git helpers for tests that create Git fixtures.

mod git_command;
pub(crate) mod parity;

use std::path::Path;

pub(crate) use git_command::git_input;
pub(crate) use parity::ParityCheckout;
pub(crate) use parity::ParityPython;
pub(crate) use parity::TestResult;
pub(crate) use parity::output_with_input;
pub(crate) use parity::parity_checkout;
use parity::process;

/// Run one Git operation and return its text output.
pub(crate) fn git(repository: &Path, arguments: &[&str]) -> TestResult<String> {
    git_input(repository, arguments, &[])
}
