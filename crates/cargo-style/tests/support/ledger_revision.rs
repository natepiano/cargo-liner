//! Read the ledger revision of a fixture as the `observed` part of a reply shows it.
//! The connection is read-only, so the ledger bytes stay unchanged.

use std::path::Path;

use rusqlite::Connection;
use rusqlite::OpenFlags;
use rusqlite::OptionalExtension as _;
use serde_json::Value;
use serde_json::json;

use super::TestResult;

/// `"absent"` for a ledger before schema 52, else `{"revision": <value>}`.
pub(crate) fn observed_revision(ledger: &Path) -> TestResult<Value> {
    let connection = Connection::open_with_flags(ledger, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let table: Option<String> = connection
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'ledger_revision'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if table.is_none() {
        return Ok(json!("absent"));
    }
    let revision: i64 =
        connection.query_row("SELECT revision FROM ledger_revision", [], |row| row.get(0))?;
    Ok(json!({ "revision": revision }))
}
