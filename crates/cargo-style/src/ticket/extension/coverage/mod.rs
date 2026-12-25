//! Select workspace lint runs in the ledger snapshot.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::completion;
use super::paths;
use super::schema;
use super::schema::RuleCatalog;
use super::write_error::WriteError;

mod split;

pub(super) fn plan(input: &str) -> Result<Value, WriteError> {
    Ok(serde_json::from_str::<split::Decision>(input)?.read())
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Request {
    Workspace(String, Option<[PathBuf; 2]>),
    Lint(String, String, String),
    History(Vec<[String; 2]>),
    Counts(Vec<(String, String, String)>, Vec<[String; 3]>),
    Tools(Vec<Vec<String>>),
    Members {
        requested: Option<String>,
        tip:       String,
        rust:      Vec<String>,
        crates:    Vec<String>,
        member:    Option<String>,
        rules:     Vec<Membership>,
    },
}

impl Request {
    pub(super) fn read(self, db: &Connection) -> Result<Value, WriteError> {
        match self {
            Self::Workspace(tree, roots) => workspace(db, &tree, roots),
            Self::Counts(rules, cells) => counts(rules, cells),
            Self::Tools(mechanisms) => {
                let tools = mechanisms
                    .into_iter()
                    .map(|values| {
                        values
                            .into_iter()
                            .next()
                            .ok_or_else(|| WriteError::Refused("missing lint mechanism".into()))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(json!(tools))
            },
            Self::Members {
                tip,
                rust,
                crates,
                member,
                rules,
                requested,
            } => {
                let catalog: RuleCatalog = serde_json::from_value(json!(
                    rules
                        .iter()
                        .map(|rule| (&rule.id, &rule.tier, &rule.surface))
                        .collect::<Vec<_>>()
                ))?;
                if let Some(id) = &requested {
                    if id.ends_with("#uncovered") {
                        catalog.select(id, true)?;
                    } else if !rules.iter().any(|rule| rule.id == *id) {
                        return Err(WriteError::Refused(format!("unknown rule {id}")));
                    }
                }
                let mut listed =
                    db.prepare("SELECT DISTINCT path FROM listed_sites WHERE rule=? AND tip=?")?;
                let mut groups = Vec::new();
                for (index, rule) in rules.iter().enumerate() {
                    if matches!(rule.tier.as_str(), "E" | "unclassified")
                        || requested.as_deref().is_some_and(|id| base(id) != rule.id)
                    {
                        continue;
                    }
                    if requested.as_deref().is_none_or(|id| id == rule.id) {
                        let sites = if matches!(rule.tier.as_str(), "B" | "D") {
                            listed
                                .query_map([&rule.id, &tip], |row| row.get::<_, String>(0))?
                                .collect::<Result<Vec<_>, _>>()?
                        } else {
                            Vec::new()
                        };
                        let paths =
                            rule.select(&rule.tier, &rust, &crates, &sites, member.as_deref());
                        groups.push(json!([index, rule.id, rule.tier, rule.tier == "A", paths]));
                    }
                    if rule.tier == "B" && rule.surface == "partial" {
                        let paths = rule.select("C", &rust, &crates, &[], member.as_deref());
                        groups.push(json!([
                            index,
                            format!("{}#uncovered", rule.id),
                            "C",
                            false,
                            paths
                        ]));
                    }
                }
                Ok(Value::Array(groups))
            },
            Self::History(keys) => history(db, keys),
            Self::Lint(tool, tree, config) => {
                let run = db.query_row("SELECT id,passed,diagnostics_json,rule_blobs_json FROM lint_runs
                    WHERE tool=? AND scope='workspace' AND tree=? AND config_hash=? ORDER BY id DESC LIMIT 1",
                    [&tool,&tree,&config], |row| Ok((row.get::<_,i64>(0)?,row.get::<_,bool>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?))).optional()?;
                if let Some((id, passed, diagnostics, pins)) = run {
                    return Ok(json!([
                        true,
                        passed,
                        serde_json::from_str::<Value>(&diagnostics)?,
                        serde_json::from_str::<Value>(&pins)?,
                        id
                    ]));
                }
                let stale = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM lint_runs WHERE tool=? AND scope='workspace')",
                    [tool],
                    |r| r.get::<_, bool>(0),
                )?;
                Ok(json!([stale, false, {}, {}, null]))
            },
        }
    }
}

// Read the active generation and its dependencies before the caller releases the lock.
fn history(db: &Connection, keys: Vec<[String; 2]>) -> Result<Value, WriteError> {
    let (tip, branch) =
        db.query_row("SELECT tip,style_branch FROM sync WHERE id=1", [], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
    let mut query = db.prepare(
        r#"SELECT j.id,j.ticket,j.recorded_at,j.rule_blob,j."commit",
        j.input_fingerprint,j.input_scope,j.declared_scope,j.read_files,j.verdict,a.id IS NOT NULL
        FROM judgments j LEFT JOIN active_judgments a ON a.id=j.id
        WHERE j.rule=? AND j.path=? ORDER BY j.recorded_at DESC,j.id DESC"#,
    )?;
    let mut cells = Vec::new();
    for [rule, path] in keys {
        let mut rows = query.query([&rule, &path])?;
        let mut active = Vec::new();
        let mut inactive = false;
        let mut ids = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            ids.push(id);
            let verdict: String = row.get(9)?;
            if !row.get::<_, bool>(10)? {
                inactive |= verdict != "removed";
                continue;
            }
            let text = |index: usize| row.get::<_, String>(index);
            active.push(
                json!({"id":id,"ticket":text(1)?,"recorded_at":text(2)?,"pin":text(3)?,
                "commit":text(4)?,"fingerprint":text(5)?,"scope":text(6)?,"declared":text(7)?,
                "reads":serde_json::from_str::<Value>(&text(8)?)?,"verdict":verdict}),
            );
        }
        cells.push(json!({"rule":rule,"path":path,"rows":active,"inactive":inactive,"ids":ids}));
    }
    Ok(json!({"tip":tip,"branch":branch,"cells":cells}))
}

#[derive(Deserialize)]
pub(super) struct Membership {
    id:      String,
    tier:    String,
    reach:   String,
    scope:   String,
    surface: String,
}

impl Membership {
    fn select<'a>(
        &self,
        tier: &str,
        rust: &'a [String],
        crates: &'a [String],
        sites: &'a [String],
        member: Option<&str>,
    ) -> Vec<(&'a str, &'a str, String)> {
        let mut selected = BTreeSet::new();
        let files = rust
            .iter()
            .filter(|file| tier != "B" && paths::under(file, &self.reach));
        for file in files.chain(sites) {
            let owner = crates
                .iter()
                .find(|dir| paths::under(file, dir))
                .map_or(".", String::as_str);
            if member.is_none_or(|name| name == owner) {
                let path = if tier == "D" && self.scope == "manifest" {
                    owner
                } else {
                    file.as_str()
                };
                let scope = if tier == "B" && !path.as_bytes().ends_with(b".rs") {
                    "file"
                } else {
                    schema::cell_scope(tier, &self.scope, path, owner)
                };
                selected.insert((path, owner, scope.to_owned()));
            }
        }
        selected.into_iter().collect()
    }
}

// Keep the most recent run for each configuration of the requested tree.
// Use the catalog reader for any possible rule, member directory or read error.
fn empty_directory(path: &Path) -> bool {
    match fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_none(),
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

fn workspace(
    db: &Connection,
    tree: &str,
    roots: Option<[PathBuf; 2]>,
) -> Result<Value, WriteError> {
    let (tip, revision): (String, i64) = db.query_row(
        "SELECT tip,revision FROM sync,ledger_revision WHERE sync.id=1 AND ledger_revision.id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if let Some([global, checkout]) = roots
        && empty_directory(&global.join("rust"))
        && empty_directory(&checkout.join("docs"))
    {
        return Ok(json!({"report": {
            "ledger_revision": {"revision": revision},
            "rules": [],
            "result": {"rules": [], "cells": []}
        }}));
    }
    let mut tools = db.prepare("SELECT DISTINCT tool FROM lint_runs WHERE scope='workspace'")?;
    let seen = tools
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut query = db.prepare(
        "SELECT tool,config_hash,passed,diagnostics_json,rule_blobs_json
         FROM lint_runs WHERE scope='workspace' AND tree=? ORDER BY id DESC LIMIT 17",
    )?;
    let mut rows = query.query([tree])?;
    let mut runs = Vec::new();
    while let Some(row) = rows.next()? {
        if runs.len() == 16 {
            return Ok(Value::Null);
        }
        let text = |index: usize| row.get::<_, String>(index);
        runs.push(
            json!({"tool":text(0)?,"config":text(1)?,"passed":row.get::<_,bool>(2)?,
            "diagnostics":text(3)?,"pins":text(4)?}),
        );
    }
    Ok(json!({"revision":revision,"commit":tip,"tree":tree,"seen":seen,"runs":runs}))
}

fn base(id: &str) -> &str { id.strip_suffix("#uncovered").unwrap_or(id) }

fn counts(
    rules: Vec<(String, String, String)>,
    cells: Vec<[String; 3]>,
) -> Result<Value, WriteError> {
    let mut totals = BTreeMap::<String, [usize; 5]>::new();
    for [rule, state, verdict] in cells {
        let row = totals.entry(base(&rule).to_owned()).or_default();
        match state.as_str() {
            "current" => {
                row[0] += 1;
                row[4] += usize::from(verdict == "held");
            },
            "stale" => row[1] += 1,
            "open" => row[2] += 1,
            "awaiting merge" => row[3] += 1,
            _ => return Err(WriteError::Refused(format!("unknown cell state {state}"))),
        }
    }
    let mut rows = Vec::new();
    for (id, tier, scope) in rules {
        if tier != "unclassified" {
            let [current, stale, open, awaiting, held] = totals.remove(&id).unwrap_or_default();
            let complete = completion::complete(stale, open, awaiting);
            rows.push(json!([
                id, tier, current, stale, open, awaiting, held, scope, complete
            ]));
        }
    }
    Ok(Value::Array(rows))
}
