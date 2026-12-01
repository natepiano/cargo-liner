//! Run Git commands on fixture repositories.

use std::path::Path;

use cargo_berth_test_support::fixture_git_command;

use super::process::TestResult;
use super::process::start;

/// Run one Git operation with fixture bytes on stdin.
pub(crate) fn git_input(repository: &Path, arguments: &[&str], input: &[u8]) -> TestResult<String> {
    let output = start(
        fixture_git_command()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("-C")
            .arg(repository)
            .args(arguments),
    )?
    .output_with_input(input)?;
    assert!(
        output.status.success(),
        "Git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
