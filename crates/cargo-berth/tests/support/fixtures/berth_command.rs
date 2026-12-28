//! Run fixture commands with their own Berth coordination state.

use std::ffi::OsStr;

use crate::fixtures::FixtureCommand as Command;
use crate::fixtures::constants::CLAUDE_CODE_SESSION_ENVIRONMENT;
use crate::fixtures::git_driver;

/// Start the `cargo-berth` under test with the fixture's coordination state.
///
/// Its git children inherit disabled auto maintenance, so they leave no background process in a
/// test repository.
///
/// `executable` is the test crate's own `env!("CARGO_BIN_EXE_cargo-berth")`, which
/// only that crate can expand.
#[must_use]
pub fn berth_command(executable: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(executable);
    command.env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT);
    for name in git_driver::BERTH_COORDINATION_ENVIRONMENT {
        command.env_remove(name);
    }
    git_driver::disable_git_auto_maintenance(&mut command);
    command
}

/// Keep a Git fault or concurrency fixture on the subprocess read route.
/// The benign monitor override makes command configuration explicit without changing status.
pub fn use_git_read_subprocess(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", "false")
}
