//! Read and publish the coverage cells in the caller's transaction.

use std::collections::BTreeMap;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;

use super::digest_encoding;
use super::facts;
use super::refill_rows;
use super::refill_rows::Publication;
use super::write_error::WriteError;

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "lookup-lint" => {
            let (catalog, store, version, cells): (String, String, u64, Vec<LintCell>) =
                serde_json::from_str(request)?;
            lint_misses(db, &catalog, &store, version, cells)
        },
        "lookup-versions" => Ok(json!(refill_rows::versions(db)?)),
        _ => Err(WriteError::Refused("unknown refill lookup".into())),
    }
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
        refill_rows::replace(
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
            if refill_rows::versions(db)? == observed {
                for mut values in misses {
                    let tool = values
                        .remove("tool")
                        .ok_or_else(|| WriteError::Refused("missing lint tool".into()))?;
                    let tool = serde_json::from_value::<String>(tool)?;
                    refill_rows::replace(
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

// The version is JUDGMENT_READER_VERSION in refill_cells.py.
fn identity(version: u64, inputs: Value) -> Result<String, WriteError> {
    let encoded = facts::python_ascii_json(&serde_json::to_string(&(version, inputs))?)?;
    Ok(digest_encoding::hexadecimal(&Sha256::digest(
        encoded.as_bytes(),
    )))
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
