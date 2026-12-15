//! Assertions for commands that run while the test holds the mutation lock.

use std::fs;
use std::process::Output;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;

use cargo_berth_test_support::FixtureCommand;
use tempfile::tempdir;

use crate::timing::LOCK_CONTENTION_TOLERANCE_ENVIRONMENT;

pub(super) const MUTATION_LOCK_READY_ENVIRONMENT: &str =
    "CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH";

/// Run a command that must time out after one queued lock wait.
pub(super) fn run_contended_berth(command: &mut FixtureCommand, timeout: Duration) -> Output {
    let records = tempdir().expect("lock record directory should exist");
    let wait_path = records.path().join("wait");
    command
        .env(
            LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
            timeout.as_millis().to_string(),
        )
        .env(MUTATION_LOCK_READY_ENVIRONMENT, &wait_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let started = Instant::now();
    let output = command
        .spawn()
        .expect("contending cargo-berth should start")
        .wait_with_output()
        .expect("contending cargo-berth should finish");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= timeout,
        "contention returned before {timeout:?}: {elapsed:?}"
    );
    assert_eq!(
        fs::read_to_string(&wait_path).expect("queued wait should be recorded"),
        format!("{timeout:?}\n"),
        "contention should queue one wait with the requested timeout"
    );
    assert_eq!(
        fs::read_to_string(wait_path.with_extension("acquisitions"))
            .expect("lock attempt should be recorded")
            .lines()
            .count(),
        1,
        "contention should make one lock attempt"
    );
    output
}
