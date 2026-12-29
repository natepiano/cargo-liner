//! Commands and shell scripts for integration tests.

use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::ExitStatus;

use super::directory_snapshot::DirectorySnapshot;
use super::directory_snapshot::ImmutableShellExecutable;
use super::fixture_command::FixtureCommand;
use crate::git::ChildDeadlineExt as _;

impl FixtureCommand {
    /// Wait for a child using its configured streams and the fixture deadline.
    ///
    /// # Errors
    /// Returns a spawn or wait error.
    pub fn status(&mut self) -> io::Result<ExitStatus> { self.spawn()?.bounded_wait() }
}

/// Keep a Git fault or concurrency fixture on the subprocess read route.
/// The benign monitor override makes command configuration explicit without changing status.
pub fn use_git_read_subprocess(command: &mut FixtureCommand) -> &mut FixtureCommand {
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", "false")
}

impl DirectorySnapshot {
    /// Install a shared shell script whose first execution is paid once per body.
    ///
    /// The script body is immutable. Replacing this path unlinks the old name;
    /// mutable arguments belong in environment variables or private data files.
    ///
    /// # Panics
    /// Panics if the executable cannot be prepared, linked or copied.
    pub(crate) fn write_shared_shell_script(path: &Path, script: &str) {
        let body = script
            .strip_prefix("#!/bin/sh\n")
            .expect("a shared shell script should name /bin/sh");
        let guarded = format!(
            "#!/bin/sh\nif [ \"${{CARGO_BERTH_TEST_EXECUTABLE_WARMUP:-}}\" = 1 ]; then exit 0; fi\n{body}"
        );
        ImmutableShellExecutable::prepare(guarded.as_bytes(), Permissions::from_mode(0o755))
            .link(path);
    }
}
