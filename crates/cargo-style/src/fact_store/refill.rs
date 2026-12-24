//! Read and publish refill facts on the ledger connection that owns the snapshot.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;

use super::cells;
use super::footprints;
use super::write_error::WriteError;

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "lookup-input" => {
            let (store, kind, key, version): (String, String, String, i64) =
                serde_json::from_str(request)?;
            Ok(json!(
                db.query_row(
                    "SELECT result FROM refill_inputs WHERE object_store=? AND input_kind=?
                 AND input_identity=? AND comparator_version=?",
                    params![store, kind, key, version],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            ))
        },
        name if name.starts_with("lookup-footprint") => footprints::read(db, name, request),
        _ => cells::read(db, action, request),
    }
}

pub(super) fn write(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "save-input" => {
            let (store, kind, key, version, result): (String, String, String, i64, String) =
                serde_json::from_str(request)?;
            db.execute(
                "INSERT OR IGNORE INTO refill_inputs VALUES (?,?,?,?,?)",
                params![store, kind, key, version, result],
            )?;
        },
        "save-footprint" => footprints::save(db, request)?,
        _ => return cells::write(db, action, request),
    }
    Ok(Value::Null)
}
