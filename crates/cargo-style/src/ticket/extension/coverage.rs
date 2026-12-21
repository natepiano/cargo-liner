//! Select workspace lint runs in the ledger snapshot.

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

use super::paths;
use super::store::WriteError;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Request {
    Workspace(String, Option<[PathBuf; 2]>),
    Lint(String, String, String),
    History(Vec<[String; 2]>),
    Members {
        tip:    String,
        rust:   Vec<String>,
        crates: Vec<String>,
        member: Option<String>,
        rules:  Vec<Membership>,
    },
}

impl Request {
    pub(super) fn read(self, db: &Connection) -> Result<Value, WriteError> {
        match self {
            Self::Workspace(tree, roots) => workspace(db, &tree, roots),
            Self::Members {
                tip,
                rust,
                crates,
                member,
                rules,
            } => {
                let mut listed =
                    db.prepare("SELECT DISTINCT path FROM listed_sites WHERE rule=? AND tip=?")?;
                let mut groups = Vec::new();
                for rule in rules {
                    let sites = if matches!(rule.tier.as_str(), "B" | "D") {
                        listed
                            .query_map([&rule.id, &tip], |row| row.get::<_, String>(0))?
                            .collect::<Result<Vec<_>, _>>()?
                    } else {
                        Vec::new()
                    };
                    groups.push(json!(rule.select(
                        &rust,
                        &crates,
                        &sites,
                        member.as_deref()
                    )));
                }
                Ok(json!(groups))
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
    id:       String,
    tier:     String,
    reach:    String,
    manifest: bool,
}

impl Membership {
    fn select<'a>(
        &self,
        rust: &'a [String],
        crates: &'a [String],
        sites: &'a [String],
        member: Option<&str>,
    ) -> Vec<(&'a str, &'a str)> {
        let mut selected = BTreeSet::new();
        let files = rust
            .iter()
            .filter(|file| self.tier != "B" && paths::under(file, &self.reach));
        for file in files.chain(sites) {
            let owner = crates
                .iter()
                .find(|dir| paths::under(file, dir))
                .map_or(".", String::as_str);
            if member.is_none_or(|name| name == owner) {
                let path = if self.tier == "D" && self.manifest {
                    owner
                } else {
                    file.as_str()
                };
                selected.insert((path, owner));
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
