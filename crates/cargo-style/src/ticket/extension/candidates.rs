//! Save proposed rules, listed sites and workspace lint results.

use std::collections::BTreeMap;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::listing::Observation;
use super::store::Reply;
use super::store::WriteError;

// Include the crate in equality even though the comparison log omits it.
type Site = (String, String, String, i64, String);

pub(super) fn listed(tier: &str, candidates: bool) -> bool {
    tier == "B" || (tier == "D" && candidates)
}

pub(super) fn plan(request: &str) -> Result<Value, WriteError> {
    let [rules]: [Vec<(String, String, String, String, bool)>; 1] = serde_json::from_str(request)?;
    let mut indices = Vec::new();
    let mut pins = Vec::new();
    let mut regex = false;
    for (index, (name, blob, tier, kind, filter)) in rules.into_iter().enumerate() {
        if listed(&tier, !kind.is_empty()) && (filter || !kind.is_empty()) {
            indices.push(index);
            pins.push((name, blob));
            regex |= kind == "regex";
        }
    }
    pins.sort();
    Ok(json!([indices, pins, regex]))
}

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-candidate-owner" => {
            let [ticket]: [String; 1] = serde_json::from_str(request)?;
            let unit: String = db
                .query_row(
                    "SELECT unit FROM main.tickets WHERE id=?",
                    [&ticket],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| WriteError::Refused(format!("unknown ticket {ticket}")))?;
            Ok(json!(unit))
        },
        "decide-listing" => {
            let (current, previous): (Observation, Option<Observation>) =
                serde_json::from_str(request)?;
            Ok(current
                .retained(db, previous.as_ref())?
                .map_or(Value::Null, |reply| reply["status"].clone()))
        },
        "decide-listed-sites" => {
            let [rule, tip]: [String; 2] = serde_json::from_str(request)?;
            let mut query = db.prepare("SELECT path,line,text FROM main.listed_sites WHERE rule=? AND tip=? ORDER BY path,line,text")?;
            let sites = query
                .query_map([rule, tip], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(sites))
        },
        _ => Err(WriteError::Refused("unknown candidate read".into())),
    }
}

pub(super) fn compare(request: &str) -> Result<Value, WriteError> {
    let [python, rust]: [HashSet<Site>; 2] = serde_json::from_str(request)?;
    Ok(json!([
        python.difference(&rust).collect::<Vec<_>>(),
        rust.difference(&python).collect::<Vec<_>>()
    ]))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    ticket: String,
    unit:   String,
    path:   String,
    line:   i64,
    idea:   String,
    now:    String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    tip:   String,
    pins:  Vec<(String, String)>,
    sites: Vec<(String, String, String, i64, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lint {
    tip:         String,
    tree:        String,
    tool:        String,
    config:      String,
    passed:      bool,
    diagnostics: BTreeMap<String, i64>,
    pins:        BTreeMap<String, String>,
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "candidate" => {
            let row: Candidate = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO rule_candidates VALUES (?,?,?,?,?,?) ON CONFLICT DO NOTHING",
                params![row.ticket, row.unit, row.path, row.line, row.idea, row.now],
            )?;
        },
        "listed-sites" => replace_sites(db, serde_json::from_str(input)?)?,
        "lint" => {
            let row: Lint = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO lint_runs(tip,tree,tool,scope,config_hash,passed,diagnostics_json,rule_blobs_json)
                 VALUES (?,?,?,'workspace',?,?,?,?)
                 ON CONFLICT(tree,tool,scope,config_hash) DO UPDATE SET tip=excluded.tip,
                 passed=excluded.passed,diagnostics_json=excluded.diagnostics_json,
                 rule_blobs_json=excluded.rule_blobs_json",
                params![row.tip, row.tree, row.tool, row.config, row.passed, super::facts::spaced_python_json(&row.diagnostics)?, super::facts::spaced_python_json(&row.pins)?],
            )?;
        },
        _ => return Err(WriteError::Refused("unknown candidate operation".into())),
    }
    Ok(Reply::Applied)
}

fn replace_sites(db: &Connection, listing: Listing) -> Result<(), WriteError> {
    db.execute("DELETE FROM listed_rules WHERE tip=?", [&listing.tip])?;
    let mut marker = db.prepare("INSERT INTO listed_rules(rule,rule_blob,tip) VALUES (?,?,?)")?;
    for (rule, blob) in listing.pins {
        marker.execute(params![rule, blob, listing.tip])?;
    }
    let mut site = db.prepare(
        "INSERT INTO listed_sites(rule,rule_blob,tip,path,line,text) VALUES (?,?,?,?,?,?)",
    )?;
    for (rule, blob, path, line, text) in listing.sites {
        site.execute(params![rule, blob, listing.tip, path, line, text])?;
    }
    Ok(())
}
