//! Make a fixture ledger, call a ticket writer and read its reply.

use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use rusqlite::Connection;
use serde_json::Value;

use super::process;
use super::process::TestResult;

/// Make a fixture ledger with this SQL.
/// A test needs no ledger after a crash, so this connection does not wait for the disk.
pub(super) fn fixture_ledger(database: &Path, sql: &str) -> rusqlite::Result<Connection> {
    let db = Connection::open(database)?;
    db.execute_batch("PRAGMA synchronous=OFF; PRAGMA journal_mode=MEMORY; BEGIN")?;
    db.execute_batch(sql)?;
    db.execute_batch("COMMIT")?;
    Ok(db)
}

pub(super) fn call(database: &Path, action: &str, request: &Value) -> TestResult<Output> {
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .args(["ticket", action, "--repo", ".", "--ledger"])
        .arg(database);
    Ok(process::start(&mut command)?.output_with_input(&serde_json::to_vec(request)?)?)
}

pub(super) fn successful(output: &Output) -> TestResult<Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}
