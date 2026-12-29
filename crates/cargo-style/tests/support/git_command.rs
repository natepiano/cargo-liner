//! Run Git commands on fixture repositories.

use std::path::Path;

use super::TestResult;
use super::test_process::TestProcess;
use super::test_process::git_command;

/// Run one Git operation with fixture bytes on stdin.
pub(crate) fn git_input(repository: &Path, arguments: &[&str], input: &[u8]) -> TestResult<String> {
    let output = TestProcess::start(git_command().arg("-C").arg(repository).args(arguments))?
        .output_with_input(input)?;
    assert!(
        output.status.success(),
        "Git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
