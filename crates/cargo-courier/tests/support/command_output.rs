//! The checks of the output of the program.

use std::process::Output;

/// The exit status of a command that cannot do its work.
pub(crate) const FAILURE_STATUS: i32 = 3;

/// The last line of the standard error. The faults of the settings come before it.
pub(crate) fn last_error_line(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.lines().last().unwrap_or_default().to_owned()
}

/// `command` could not do its work, and its last line gives the `reason`.
pub(crate) fn assert_failure(output: &Output, command: &str, reason: &str) {
    assert_eq!(output.status.code(), Some(FAILURE_STATUS), "{output:?}");
    assert_eq!(output.stdout, b"", "{output:?}");
    assert_eq!(
        last_error_line(output),
        format!("cargo-courier {command}: {reason}")
    );
}
