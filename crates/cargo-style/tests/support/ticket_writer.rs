//! Make a fixture ledger, call a ticket writer and read its reply.

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

use rusqlite::Connection;
use serde_json::Value;

use super::TestResult;
use super::test_process::TestProcess;

/// nextest sets this variable to the path of the checked ticket library.
const TICKET_LIBRARY_ENV: &str = "CARGO_STYLE_TICKET_LIBRARY";

pub(super) fn checked_extension() -> TestResult<PathBuf> {
    let library =
        PathBuf::from(std::env::var_os(TICKET_LIBRARY_ENV).ok_or_else(|| {
            format!("setup-ticket-extension.sh did not set {TICKET_LIBRARY_ENV}")
        })?);
    let bytes = std::fs::read(&library).map_err(|error| {
        format!(
            "Cannot read {} from setup-ticket-extension.sh. {error}",
            library.display()
        )
    })?;
    let build = env!("CARGO_STYLE_PROGRAM_VERSION");
    let pattern = regex::bytes::Regex::new(&regex::escape(build))?;
    assert!(
        pattern.is_match(&bytes),
        "{} lacks the cargo-style build ID {build}",
        library.display()
    );
    Ok(library)
}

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
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .args(["ticket", action, "--repo", ".", "--ledger"])
        .arg(database);
    Ok(TestProcess::start(&mut command)?.output_with_input(&serde_json::to_vec(request)?)?)
}

pub(super) fn successful(output: &Output) -> TestResult<Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}
