//! Child process operations for reader tests.

use std::error::Error;
use std::io;
use std::process::Stdio;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::TestProcessGroup;

/// A fixture result with its original error.
pub(crate) type TestResult<T> = Result<T, Box<dyn Error>>;

/// Start a child with pipes for the request and reply.
pub(crate) fn start(command: &mut FixtureCommand) -> io::Result<TestProcessGroup> {
    TestProcessGroup::spawn(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
}
