//! Decide ledger operations on the connection that owns the transaction.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::pins;
use super::staff;
use super::store::WriteError;

pub(super) fn decide(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        name if name.starts_with("decide-staff-") => staff::decide(db, name, request),
        "decide-rule" | "decide-texts" | "decide-pin" | "decide-body" => {
            pins::read(db, action, request)
        },
        "decide-revision" => {
            let [selection]: [bool; 1] = serde_json::from_str(request)?;
            if selection && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ledger_revision')",
                [], |row| row.get::<_, bool>(0))? {
                return Ok(Value::Null);
            }
            let revision = db
                .query_row(
                    "SELECT revision FROM ledger_revision WHERE id=1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            let missing = if selection {
                "ledger_revision: missing row 1"
            } else {
                "the ledger has no revision"
            };
            revision
                .map(Value::from)
                .ok_or_else(|| WriteError::Refused(missing.into()))
        },
        "decide-version" => {
            let [derived]: [i64; 1] = serde_json::from_str(request)?;
            let version: i64 = db.query_row("PRAGMA data_version", [], |row| row.get(0))?;
            let changes: i64 = db.query_row("SELECT total_changes()", [], |row| row.get(0))?;
            Ok(json!([version, changes - derived, !db.is_autocommit()]))
        },
        "decide-transaction" => {
            let [publishing, immediate, effect]: [bool; 3] = serde_json::from_str(request)?;
            Ok(json!(if publishing {
                "savepoint"
            } else if effect {
                "outside"
            } else if immediate {
                "immediate"
            } else {
                "deferred"
            }))
        },
        "decide-git-error" => {
            let (depth, context, mut operations, detail): (usize, String, Vec<String>, String) =
                serde_json::from_str(request)?;
            if depth > 1 {
                operations.insert(0, context);
                return Ok(json!(operations));
            }
            let names: Vec<_> = operations
                .iter()
                .map(|name| name.rsplit(' ').next().unwrap_or_default())
                .collect();
            let nested = if names.is_empty() {
                String::new()
            } else {
                format!(" ({})", names.join(", "))
            };
            Err(WriteError::Refused(format!("{context}{nested}: {detail}")))
        },
        "decide-sync" => {
            let (tip, branch, ensure): (String, Option<String>, bool) =
                serde_json::from_str(request)?;
            let Some(name) = branch else {
                return Ok(Value::Null);
            };
            let normalized = format!(
                "refs/heads/{}",
                name.strip_prefix("refs/heads/").unwrap_or(&name)
            );
            if ensure
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sync WHERE id=1 AND tip=? AND style_branch=?)",
                    [&tip, &normalized],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(Value::Null);
            }
            Ok(json!(normalized))
        },
        "decide-split" => {
            let (remaining, limit, minutes): (f64, f64, String) = serde_json::from_str(request)?;
            if remaining <= 0.0 {
                return Err(WriteError::Refused(format!(
                    "time limit of {minutes} min reached"
                )));
            }
            Ok(json!([
                (1000.0 * remaining.min(limit)).trunc(),
                remaining <= limit
            ]))
        },
        _ => Err(WriteError::Refused("unknown ledger decision".into())),
    }
}
