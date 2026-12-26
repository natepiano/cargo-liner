//! Check a proposed rule on the caller's ledger connection.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::create;
use super::line_count;
use super::write_error::WriteError;

pub(super) fn owner(db: &Connection, ticket: &str) -> Result<String, WriteError> {
    db.query_row("SELECT unit FROM tickets WHERE id=?", [ticket], |row| {
        row.get(0)
    })
    .optional()?
    .ok_or_else(|| WriteError::Refused(format!("unknown ticket {ticket}")))
}

pub(super) fn record(
    db: &Connection,
    ticket: &str,
    path: &str,
    line: i64,
    idea: &str,
) -> Result<Value, WriteError> {
    create::check_path(path)?;
    if line < 1
        || idea
            .chars()
            .all(|c| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
        || line_count(&idea.chars().collect::<Vec<_>>()) != 1
    {
        return Err(WriteError::Refused(
            "candidate requires a positive line and one line of text".into(),
        ));
    }
    let unit = owner(db, ticket)?;
    let normalized = path
        .split('/')
        .filter(|part| !matches!(*part, "" | "."))
        .collect::<Vec<_>>()
        .join("/");
    let path = if normalized.is_empty() {
        "."
    } else {
        &normalized
    };
    Ok(json!({"candidate":{"ticket":ticket,"unit":unit,"path":path,"line":line,"idea":idea}}))
}
