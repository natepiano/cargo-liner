//! Keep the ledger cell and its dependency edges in the caller's transaction.

use std::collections::BTreeMap;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;

use super::facts;
use super::store::WriteError;

pub(super) fn versions(db: &Connection) -> Result<Vec<(String, i64)>, WriteError> {
    let mut query =
        db.prepare("SELECT source_table,version FROM refill_tables ORDER BY source_table")?;
    Ok(query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

fn count_plan(db: &Connection, request: &str) -> Result<Value, WriteError> {
    let (store, blobs, available): (String, Vec<String>, HashSet<String>) =
        serde_json::from_str(request)?;
    let mut query = db.prepare(
        "SELECT line_count FROM refill_objects WHERE object_store=? AND object_id=?
         AND reader_version=1 AND fact_kind='line_count' AND fact_key=''",
    )?;
    let mut counts = BTreeMap::new();
    let mut required = Vec::new();
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for blob in &blobs {
        if !seen.insert(blob) {
            continue;
        }
        if let Some(count) = query
            .query_row([&store, blob], |row| row.get::<_, i64>(0))
            .optional()?
        {
            counts.insert(blob, count);
            if available.contains(blob) {
                continue;
            }
        } else {
            missing.push(blob);
        }
        required.push(blob);
    }
    Ok(json!([counts, required, missing]))
}

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "lookup-lint" => {
            let (catalog, store, version, cells): (String, String, u64, Vec<LintCell>) =
                serde_json::from_str(request)?;
            lint_misses(db, &catalog, &store, version, cells)
        },
        "lookup-versions" => Ok(json!(versions(db)?)),
        "lookup-counts" => count_plan(db, request),
        "lookup-cell" => {
            let key: [String; 1] = serde_json::from_str(request)?;
            let row = db
                .query_row(
                    "SELECT input_identity,state,verdict,objects,tip_reads FROM refill_cells
                 WHERE consumer_key=? AND dirty_version=0",
                    key,
                    |row| {
                        Ok([
                            row.get::<_, String>(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ])
                    },
                )
                .optional()?;
            Ok(json!(row))
        },
        "lookup-cells" => {
            let (catalog, view, rule, owner): (String, String, String, Option<String>) =
                serde_json::from_str(request)?;
            let mut query = db.prepare("SELECT consumer_key,input_identity,state,verdict,objects,tip_reads
                FROM refill_cells WHERE catalog=? AND view=? AND rule=? AND (? IS NULL OR crate=?) AND dirty_version=0")?;
            let rows = query.query_map(params![catalog, view, rule, owner, owner], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    [
                        row.get::<_, String>(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ],
                ))
            })?;
            Ok(json!(rows.collect::<Result<BTreeMap<_, _>, _>>()?))
        },
        _ => Err(WriteError::Refused("unknown refill lookup".into())),
    }
}

#[derive(Deserialize)]
pub(super) struct Publication {
    pub(super) versions: Vec<(String, i64)>,
    pub(super) values:   BTreeMap<String, Value>,
    pub(super) edges:    Vec<[String; 3]>,
}

fn publish(db: &Connection, publication: &Publication) -> Result<(), WriteError> {
    if versions(db)? != publication.versions {
        return Ok(());
    }
    replace(db, "refill_cells", publication)
}

pub(super) fn replace(
    db: &Connection,
    table: &str,
    publication: &Publication,
) -> Result<(), WriteError> {
    let columns = match table {
        "refill_cells" => &[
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
        ][..],
        "refill_findings" => &[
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
        ][..],
        _ => return Err(WriteError::Refused("unknown refill table".into())),
    };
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
    // An UPDATE of dirty_version fires refill_built_endpoint_dirty and marks other views dirty.
    if table == "refill_findings" && publication.values["view"] == "built" {
        db.execute(
            &format!("INSERT OR REPLACE INTO refill_findings ({names}) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)"),
            params_from_iter(&values),
        )?;
        return replace_dependencies(db, table, key, publication);
    }
    let old = db
        .query_row(
            &format!("SELECT {names} FROM {table} WHERE consumer_key=?"),
            [key],
            |row| {
                (0..columns.len())
                    .map(|index| row.get::<_, SqlValue>(index))
                    .collect::<Result<Vec<_>, _>>()
            },
        )
        .optional()?;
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
            &format!("INSERT INTO {table} ({names}) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)"),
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

#[derive(Deserialize)]
struct Domain {
    catalog:   String,
    view:      String,
    rules:     HashSet<String>,
    all_rules: bool,
    owner:     Option<String>,
    used:      HashSet<[String; 2]>,
}

fn finish(db: &Connection, domain: &Domain) -> Result<(), WriteError> {
    let mut query = db.prepare(
        "SELECT consumer_key,rule,path FROM refill_cells WHERE catalog=? AND view=?
        AND (? IS NULL OR crate=?)",
    )?;
    let rows = query
        .query_map(
            params![domain.catalog, domain.view, domain.owner, domain.owner],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for (key, rule, path) in rows {
        if (domain.all_rules || domain.rules.contains(&rule))
            && !domain.used.contains(&[rule, path])
        {
            db.execute("DELETE FROM refill_cells WHERE consumer_key=?", [&key])?;
            db.execute("DELETE FROM refill_dependencies WHERE consumer_table='refill_cells' AND consumer_key=?", [&key])?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Cell {
    rule:   String,
    path:   String,
    tier:   String,
    family: Value,
    #[serde(rename = "crate")]
    owner:  String,
    state:  String,
}

impl Cell {
    fn values(self) -> BTreeMap<String, Value> {
        BTreeMap::from([
            ("rule".into(), Value::String(self.rule)),
            ("path".into(), Value::String(self.path)),
            ("tier".into(), Value::String(self.tier)),
            ("family".into(), self.family),
            ("crate".into(), Value::String(self.owner)),
            ("state".into(), Value::String(self.state)),
        ])
    }
}

#[derive(Deserialize)]
struct LockedCell {
    scope:    String,
    blob:     Value,
    pin:      String,
    judgment: String,
    cell:     Cell,
    ids:      Vec<i64>,
    verdict:  String,
}

impl LockedCell {
    fn publish(
        self,
        db: &Connection,
        catalog: &str,
        tip: &str,
        store: &str,
        version: u64,
    ) -> Result<(), WriteError> {
        let cell = self.cell;
        let key = facts::python_ascii_json(&serde_json::to_string(&(
            catalog, &cell.rule, &cell.path, "synced",
        ))?)?;
        // Cells without judgments have no other inputs. History needs a separate proof.
        let identity = if self.ids.is_empty() {
            identity(
                version,
                json!([
                    store,
                    cell.rule,
                    self.pin,
                    self.judgment,
                    cell.tier,
                    cell.family,
                    self.scope,
                    cell.path,
                    cell.owner,
                    self.blob
                ]),
            )?
        } else {
            format!("locked:{tip}")
        };
        let mut values = cell.values();
        values.insert("consumer_key".into(), json!(key));
        values.insert("catalog".into(), json!(catalog));
        values.insert("view".into(), json!("synced"));
        values.insert("input_identity".into(), json!(identity));
        values.insert("objects".into(), json!("[]"));
        values.insert("tip_reads".into(), json!(""));
        values.insert("dirty_version".into(), json!(0));
        values.insert("verdict".into(), json!(self.verdict));
        let edges = self
            .ids
            .into_iter()
            .map(|id| ["judgments".into(), id.to_string(), String::new()])
            .collect();
        replace(
            db,
            "refill_cells",
            &Publication {
                versions: Vec::new(),
                values,
                edges,
            },
        )
    }
}

type LintMisses = Vec<BTreeMap<String, Value>>;
pub(super) fn write(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "save-lint" => {
            let (observed, misses): (Vec<(String, i64)>, LintMisses) =
                serde_json::from_str(request)?;
            if versions(db)? == observed {
                for mut values in misses {
                    let tool = values
                        .remove("tool")
                        .ok_or_else(|| WriteError::Refused("missing lint tool".into()))?;
                    let tool = serde_json::from_value::<String>(tool)?;
                    replace(
                        db,
                        "refill_cells",
                        &Publication {
                            versions: Vec::new(),
                            values,
                            edges: vec![["lint_tool".into(), tool, String::new()]],
                        },
                    )?;
                }
            }
        },
        "save-history" => {
            let (store, tip, ancestors, catalog, version, cells): (
                String,
                String,
                Vec<String>,
                String,
                u64,
                Vec<LockedCell>,
            ) = serde_json::from_str(request)?;
            let mut insert = db.prepare(
                "INSERT INTO refill_cell_ancestors VALUES (?,?,?)
                 ON CONFLICT(object_store,judgment_commit) DO UPDATE SET witness=excluded.witness
                 WHERE witness<>excluded.witness",
            )?;
            for commit in ancestors {
                insert.execute([&store, &commit, &tip])?;
            }
            for cell in cells {
                cell.publish(db, &catalog, &tip, &store, version)?;
            }
        },
        "save-cell" => {
            let [publication]: [Publication; 1] = serde_json::from_str(request)?;
            publish(db, &publication)?;
        },
        "save-domain" => {
            let [domain]: [Domain; 1] = serde_json::from_str(request)?;
            finish(db, &domain)?;
        },
        "save-versions" => {
            db.execute(
                "UPDATE refill_tables SET applied_version=version WHERE applied_version<>version",
                [],
            )?;
        },
        "save-counts" => {
            let (store, counts): (String, Vec<(String, i64)>) = serde_json::from_str(request)?;
            let mut insert = db.prepare("INSERT OR IGNORE INTO refill_objects
                (object_store,object_id,reader_version,fact_kind,fact_key,line_count) VALUES (?,?,1,'line_count','',?)")?;
            for (blob, count) in counts {
                insert.execute(params![store, blob, count])?;
            }
        },
        "save-result" => {
            if !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='refill_results')",
                [],
                |row| row.get::<_, bool>(0),
            )? {
                return Ok(Value::Null);
            }
            let values: [String; 3] = serde_json::from_str(request)?;
            db.execute(
                "INSERT INTO refill_results(unit,at,outcome) VALUES (?,?,?)
                 ON CONFLICT(unit) DO UPDATE SET at=excluded.at,outcome=excluded.outcome",
                values,
            )?;
        },
        _ => return Err(WriteError::Refused("unknown refill operation".into())),
    }
    Ok(Value::Null)
}

// Match cell_identity and JUDGMENT_READER_VERSION in refill_cells.py.
fn identity(version: u64, inputs: Value) -> Result<String, WriteError> {
    let encoded = facts::python_ascii_json(&serde_json::to_string(&(version, inputs))?)?;
    Ok(facts::hexadecimal(&Sha256::digest(encoded.as_bytes())))
}

#[derive(Deserialize)]
struct LintCell {
    tool:     String,
    run:      Value,
    pin:      String,
    judgment: String,
    blob:     Value,
    cell:     Cell,
}

fn lint_misses(
    db: &Connection,
    catalog: &str,
    store: &str,
    version: u64,
    cells: Vec<LintCell>,
) -> Result<Value, WriteError> {
    let mut lookup = db.prepare(
        "SELECT 1 FROM refill_cells WHERE consumer_key=? AND input_identity=? AND dirty_version=0
         AND objects='[]' AND tip_reads='' AND state=? AND verdict=''",
    )?;
    let mut misses = Vec::new();
    for entry in cells {
        let cell = entry.cell;
        let key = facts::python_ascii_json(&serde_json::to_string(&(
            catalog, &cell.rule, &cell.path, "synced",
        ))?)?;
        let digest = identity(
            version,
            json!([
                entry.tool,
                entry.run,
                cell.state,
                entry.pin,
                entry.judgment,
                store,
                entry.blob,
                cell.owner,
                cell.family
            ]),
        )?;
        if lookup.exists(params![key, digest, cell.state.as_str()])? {
            continue;
        }
        let mut values = cell.values();
        values.insert("tool".into(), json!(entry.tool));
        values.insert("consumer_key".into(), json!(key));
        values.insert("catalog".into(), json!(catalog));
        values.insert("view".into(), json!("synced"));
        values.insert("input_identity".into(), json!(digest));
        values.insert("objects".into(), json!("[]"));
        values.insert("tip_reads".into(), json!(""));
        values.insert("dirty_version".into(), json!(0));
        values.insert("verdict".into(), json!(""));
        misses.push(values);
    }
    Ok(json!(misses))
}
