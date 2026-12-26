//! Save a refill row and its dependency edges in the caller's transaction.

use std::collections::BTreeMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;
use serde::Deserialize;
use serde_json::Value;

use super::write_error::WriteError;

#[derive(Deserialize)]
pub(super) struct Publication {
    pub(super) versions: Vec<(String, i64)>,
    pub(super) values:   BTreeMap<String, Value>,
    pub(super) edges:    Vec<[String; 3]>,
}

/// How a saved row takes the place of the stored row with the same key.
enum RowWrite {
    /// Replace the whole row, so that no UPDATE trigger runs.
    ReplaceRow,
    /// Keep the stored row and update only the columns that changed.
    UpdateChanged,
}

/// The columns of a refill table and the way to save one of its rows.
struct RowFormat {
    columns: &'static [&'static str],
    write:   RowWrite,
}

impl RowFormat {
    fn select(table: &str, view: Option<&Value>) -> Result<Self, WriteError> {
        match table {
            "refill_cells" => Ok(Self {
                columns: &[
                    "consumer_key",
                    "catalog",
                    "rule",
                    "path",
                    "view",
                    "input_identity",
                    "state",
                    "verdict",
                    "dirty_version",
                    "objects",
                    "crate",
                    "family",
                    "tier",
                    "tip_reads",
                ],
                write:   RowWrite::UpdateChanged,
            }),
            "refill_findings" => Ok(Self {
                columns: &[
                    "consumer_key",
                    "catalog",
                    "finding_id",
                    "view",
                    "input_identity",
                    "dirty_version",
                    "result",
                    "objects",
                    "approvals",
                    "crate",
                    "old_name",
                    "new_name",
                    "owner",
                    "footprint",
                ],
                // An UPDATE of dirty_version fires refill_built_endpoint_dirty and marks other
                // views dirty.
                write:   if view.is_some_and(|view| view == "built") {
                    RowWrite::ReplaceRow
                } else {
                    RowWrite::UpdateChanged
                },
            }),
            _ => Err(WriteError::Refused("unknown refill table".into())),
        }
    }
}

pub(super) fn versions(db: &Connection) -> Result<Vec<(String, i64)>, WriteError> {
    let mut query =
        db.prepare("SELECT source_table,version FROM refill_tables ORDER BY source_table")?;
    Ok(query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

pub(super) fn replace(
    db: &Connection,
    table: &str,
    publication: &Publication,
) -> Result<(), WriteError> {
    let RowFormat { columns, write } = RowFormat::select(table, publication.values.get("view"))?;
    let mut values = Vec::new();
    for &column in columns {
        values.push(match publication.values.get(column) {
            Some(Value::String(text)) => SqlValue::Text(text.clone()),
            Some(Value::Null) if column == "family" => SqlValue::Null,
            Some(value) if column == "dirty_version" && value.as_i64() == Some(0) => {
                SqlValue::Integer(0)
            },
            _ => {
                return Err(WriteError::Refused(format!(
                    "invalid refill cell column {column}"
                )));
            },
        });
    }
    let key = &values[0];
    let names = columns.join(",");
    let (insert, old) = match write {
        RowWrite::ReplaceRow => ("INSERT OR REPLACE", None),
        RowWrite::UpdateChanged => (
            "INSERT",
            db.query_row(
                &format!("SELECT {names} FROM {table} WHERE consumer_key=?"),
                [key],
                |row| {
                    (0..columns.len())
                        .map(|index| row.get::<_, SqlValue>(index))
                        .collect::<Result<Vec<_>, _>>()
                },
            )
            .optional()?,
        ),
    };
    if let Some(previous) = old {
        let mut changes = Vec::new();
        let mut arguments = Vec::new();
        for ((column, value), stored) in columns.iter().zip(&values).zip(previous) {
            if *value != stored {
                changes.push(format!("{column}=?"));
                arguments.push(value);
            }
        }
        if !changes.is_empty() {
            arguments.push(key);
            db.execute(
                &format!(
                    "UPDATE {table} SET {} WHERE consumer_key=?",
                    changes.join(",")
                ),
                params_from_iter(arguments),
            )?;
        }
    } else {
        db.execute(
            &format!("{insert} INTO {table} ({names}) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)"),
            params_from_iter(&values),
        )?;
    }
    replace_dependencies(db, table, key, publication)
}

fn replace_dependencies(
    db: &Connection,
    table: &str,
    key: &SqlValue,
    publication: &Publication,
) -> Result<(), WriteError> {
    let mut query = db.prepare(
        "SELECT source_kind,source_key,source_identity FROM refill_dependencies
        WHERE consumer_table=? AND consumer_key=?",
    )?;
    let stored = query
        .query_map(params![table, key], |row| {
            Ok((
                (row.get::<_, String>(0)?, row.get::<_, String>(1)?),
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let edges = publication
        .edges
        .iter()
        .filter(|edge| edge[0] != "git_object");
    let wanted = edges
        .clone()
        .map(|[kind, source, identity]| ((kind.clone(), source.clone()), identity.clone()))
        .collect::<BTreeMap<_, _>>();
    if wanted != stored {
        db.execute(
            "DELETE FROM refill_dependencies WHERE consumer_table=? AND consumer_key=?",
            params![table, key],
        )?;
        for [kind, source, identity] in edges {
            db.execute(
                "INSERT OR REPLACE INTO refill_dependencies VALUES (?,?,?,?,?)",
                params![table, key, kind, source, identity],
            )?;
        }
    }
    Ok(())
}
