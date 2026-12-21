//! Read and publish refill facts on the ledger connection that owns the snapshot.

use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;

use super::candidates;
use super::cells;
use super::facts;
use super::footprints;
use super::store::WriteError;

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    let answer = match action {
        "lookup-membership" => return candidates::compare(request),
        "lookup-fact" => {
            let (store, object, version, kind, key): (String, String, i64, String, String) =
                serde_json::from_str(request)?;
            json!(
                db.query_row(
                    "SELECT fact_text FROM refill_objects WHERE object_store=? AND object_id=?
                 AND reader_version=? AND fact_kind=? AND fact_key=?",
                    params![store, object, version, kind, key],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            )
        },
        "lookup-input" => {
            let (store, kind, key, version): (String, String, String, i64) =
                serde_json::from_str(request)?;
            json!(
                db.query_row(
                    "SELECT result FROM refill_inputs WHERE object_store=? AND input_kind=?
                 AND input_identity=? AND comparator_version=?",
                    params![store, kind, key, version],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            )
        },
        "lookup-tree" | "lookup-traits" => {
            let (store, object, version): (String, String, i64) = serde_json::from_str(request)?;
            let tree = action == "lookup-tree";
            let marker = if tree { "tree" } else { "trait_declarations" };
            let complete: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM refill_objects WHERE object_store=? AND object_id=?
                 AND reader_version=? AND fact_kind=? AND fact_key='')",
                params![store, object, version, marker],
                |row| row.get(0),
            )?;
            if !complete {
                Value::Null
            } else {
                let sql = if tree {
                    "SELECT fact_key,entry_mode,entry_kind,entry_object FROM refill_objects
                     WHERE object_store=? AND object_id=? AND reader_version=?
                     AND fact_kind='tree_entry' ORDER BY fact_key"
                } else {
                    "SELECT declaration_name,source_line FROM refill_objects
                     WHERE object_store=? AND object_id=? AND reader_version=?
                     AND fact_kind='trait_declaration' ORDER BY source_line"
                };
                let mut query = db.prepare(sql)?;
                let rows = query.query_map(params![store, object, version], |row| {
                    let name: String = row.get(0)?;
                    if tree {
                        Ok(json!([
                            name,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?
                        ]))
                    } else {
                        Ok(json!([name, row.get::<_, i64>(1)?]))
                    }
                })?;
                Value::Array(rows.collect::<Result<_, _>>()?)
            }
        },
        "lookup-sources" => {
            let (store, version, objects): (String, i64, Vec<String>) =
                serde_json::from_str(request)?;
            let mut query = db.prepare(
                "SELECT EXISTS(SELECT 1 FROM refill_objects WHERE object_store=?
                AND object_id=? AND reader_version=? AND fact_kind='source_text' AND fact_key='')",
            )?;
            let mut missing = Vec::new();
            for object in objects {
                if !query.query_row(params![store, object, version], |row| row.get::<_, bool>(0))? {
                    missing.push(object);
                }
            }
            json!(missing)
        },
        "lookup-partition" => {
            let (catalog, rule, partition, identity, version): (
                String,
                String,
                String,
                String,
                i64,
            ) = serde_json::from_str(request)?;
            json!(
                db.query_row(
                    "SELECT sites FROM refill_candidates WHERE catalog=? AND rule=? AND partition=?
                 AND input_identity=? AND generator_version=?",
                    params![catalog, rule, partition, identity, version],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            )
        },
        "lookup-partitions" => {
            let key: [String; 2] = serde_json::from_str(request)?;
            let mut query = db.prepare(
                "SELECT partition,input_identity FROM refill_candidates WHERE catalog=? AND rule=?",
            )?;
            let rows = query.query_map(key, |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            json!(rows.collect::<Result<Vec<_>, _>>()?)
        },
        name if name.starts_with("lookup-footprint") => return footprints::read(db, name, request),
        _ => return cells::read(db, action, request),
    };
    Ok(answer)
}

pub(super) fn write(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "save-fact" => {
            let (store, object, version, kind, key, text): (
                String,
                String,
                i64,
                String,
                String,
                String,
            ) = serde_json::from_str(request)?;
            db.execute(
                "INSERT OR IGNORE INTO refill_objects
                (object_store,object_id,reader_version,fact_kind,fact_key,line_count,fact_text)
                VALUES (?,?,?,?,?,0,?)",
                params![store, object, version, kind, key, text],
            )?;
        },
        "save-input" => {
            let (store, kind, key, version, result): (String, String, String, i64, String) =
                serde_json::from_str(request)?;
            db.execute(
                "INSERT OR IGNORE INTO refill_inputs VALUES (?,?,?,?,?)",
                params![store, kind, key, version, result],
            )?;
        },
        "save-tree" => {
            let (store, object, version, entries): (String, String, i64, Vec<[String; 4]>) =
                serde_json::from_str(request)?;
            let mut insert = db.prepare("INSERT OR IGNORE INTO refill_objects
                (object_store,object_id,reader_version,fact_kind,fact_key,line_count,entry_mode,entry_kind,entry_object)
                VALUES (?,?,?,'tree_entry',?,0,?,?,?)")?;
            for [name, mode, kind, target] in entries {
                insert.execute(params![store, object, version, name, mode, kind, target])?;
            }
            db.execute("INSERT OR IGNORE INTO refill_objects
                (object_store,object_id,reader_version,fact_kind,fact_key,line_count) VALUES (?,?,?,'tree','',0)",
                params![store, object, version])?;
        },
        "save-traits" => {
            let (store, object, version, entries): (String, String, i64, Vec<(String, i64)>) =
                serde_json::from_str(request)?;
            for (name, line) in entries {
                db.execute("INSERT OR IGNORE INTO refill_objects
                    (object_store,object_id,reader_version,fact_kind,fact_key,line_count,declaration_name,source_line)
                    VALUES (?,?,?,'trait_declaration',?,0,?,?)",
                    params![store, object, version, line.to_string(), name, line])?;
            }
            db.execute("INSERT OR IGNORE INTO refill_objects
                (object_store,object_id,reader_version,fact_kind,fact_key,line_count) VALUES (?,?,?,'trait_declarations','',0)",
                params![store, object, version])?;
        },
        "save-partition" => {
            let (catalog, rule, partition, identity, version, sites, edges): (
                String,
                String,
                String,
                String,
                i64,
                String,
                Vec<[String; 3]>,
            ) = serde_json::from_str(request)?;
            db.execute(
                "INSERT OR REPLACE INTO refill_candidates VALUES (?,?,?,?,?,?)",
                params![catalog, rule, partition, identity, version, sites],
            )?;
            let key =
                facts::python_ascii_json(&serde_json::to_string(&[catalog, rule, partition])?)?;
            db.execute("DELETE FROM refill_dependencies WHERE consumer_table='refill_candidates' AND consumer_key=?", [&key])?;
            for [kind, source, value] in edges {
                db.execute(
                    "INSERT INTO refill_dependencies VALUES ('refill_candidates',?,?,?,?)",
                    params![key, kind, source, value],
                )?;
            }
        },
        "save-membership" => {
            let (catalog, used): (String, HashSet<[String; 2]>) = serde_json::from_str(request)?;
            let mut query =
                db.prepare("SELECT rule,partition FROM refill_candidates WHERE catalog=?")?;
            let rows = query
                .query_map([&catalog], |row| {
                    Ok([row.get::<_, String>(0)?, row.get::<_, String>(1)?])
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for pair in rows {
                if !used.contains(&pair) {
                    let [rule, partition] = pair;
                    db.execute(
                        "DELETE FROM refill_candidates WHERE catalog=? AND rule=? AND partition=?",
                        params![catalog, rule, partition],
                    )?;
                    let key = facts::python_ascii_json(&serde_json::to_string(&[
                        &catalog, &rule, &partition,
                    ])?)?;
                    db.execute("DELETE FROM refill_dependencies WHERE consumer_table='refill_candidates' AND consumer_key=?", [key])?;
                }
            }
        },
        "save-footprint" => footprints::save(db, request)?,
        _ => return cells::write(db, action, request),
    }
    Ok(Value::Null)
}
