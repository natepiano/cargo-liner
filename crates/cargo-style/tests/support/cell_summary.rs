//! Read and change the stored cell summaries and the ledger revision of a fixture.

use std::path::Path;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;

use super::TestResult;

/// One stored cell summary row, without its program version.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StoredSummary {
    pub(crate) request: String,
    pub(crate) key:     String,
    pub(crate) commits: String,
    pub(crate) summary: Vec<u8>,
}

/// Skip disk syncs because each test restores its own database.
fn fixture_writer(database: &Path) -> TestResult<Connection> {
    let connection = Connection::open(database)?;
    connection.execute_batch("PRAGMA synchronous=OFF")?;
    Ok(connection)
}

/// Give a fixture ledger the `ledger_revision` table of schema 52, with `revision`.
pub(crate) fn set_ledger_revision(ledger: &Path, revision: i64) -> TestResult<()> {
    let connection = fixture_writer(ledger)?;
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS ledger_revision (
            id INTEGER PRIMARY KEY CHECK (id = 1), revision INTEGER NOT NULL
        )",
    )?;
    let _ = connection.execute(
        "INSERT OR REPLACE INTO ledger_revision VALUES (1, ?1)",
        [revision],
    )?;
    Ok(())
}

/// Remove the `ledger_revision` table, as in a ledger before schema 52.
pub(crate) fn drop_ledger_revision(ledger: &Path) -> TestResult<()> {
    fixture_writer(ledger)?.execute_batch("DROP TABLE IF EXISTS ledger_revision")?;
    Ok(())
}

/// Every stored cell summary, by request. A missing database or table holds none.
pub(crate) fn stored_summaries(database: &Path) -> TestResult<Vec<StoredSummary>> {
    if !database.exists() {
        return Ok(Vec::new());
    }
    let connection = Connection::open(database)?;
    let table: Option<String> = connection
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'cell_summaries'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if table.is_none() {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(
        "SELECT request, summary_key, commits, summary FROM cell_summaries ORDER BY request",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(StoredSummary {
            request: row.get(0)?,
            key:     row.get(1)?,
            commits: row.get(2)?,
            summary: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Replace the bytes of every stored cell summary.
pub(crate) fn set_summaries(database: &Path, summary: &[u8]) -> TestResult<()> {
    let _ =
        fixture_writer(database)?.execute("UPDATE cell_summaries SET summary = ?1", [summary])?;
    Ok(())
}

/// Replace the commit resolutions and keep the comparison blobs of each summary.
pub(crate) fn set_commits(database: &Path, commits: &str) -> TestResult<()> {
    let _ = fixture_writer(database)?.execute(
        "UPDATE cell_summaries SET commits = json_set(commits, '$.commits', json(?1))",
        [commits],
    )?;
    Ok(())
}

/// Remove every stored cell summary, so the next run starts cold.
pub(crate) fn clear_summaries(database: &Path) -> TestResult<()> {
    if !stored_summaries(database)?.is_empty() {
        fixture_writer(database)?.execute_batch("DELETE FROM cell_summaries")?;
    }
    Ok(())
}
