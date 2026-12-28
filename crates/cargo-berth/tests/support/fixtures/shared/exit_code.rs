//! Exit code checks for unit and integration tests.

use std::process::Output;

/// Assert `output` reports success, showing both of its streams when it does
/// not.
///
/// # Panics
///
/// Panics when `output` reports failure.
#[track_caller]
pub fn assert_success(output: &Output) { assert_exit_code(output, 0); }

/// Assert that `output` has `exit_code`, and show both of its streams when it does not.
#[track_caller]
pub(in super::super) fn assert_exit_code(output: &Output, exit_code: i32) {
    assert_eq!(
        output.status.code(),
        Some(exit_code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
