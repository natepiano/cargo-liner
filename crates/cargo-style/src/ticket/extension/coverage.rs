//! Select workspace lint runs, rule paths and counts in the ledger snapshot.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::store::WriteError;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Request {
    Diagnostics(BTreeMap<String, i64>),
    LintStates(
        bool,
        bool,
        String,
        String,
        Vec<String>,
        BTreeMap<String, i64>,
    ),
    Lint(String, String, String),
    Pins(String, Vec<(String, String, String, String)>),
    Counts(Vec<(String, String)>, Vec<(String, State, String)>),
    Paths {
        tier:      String,
        manifest:  bool,
        directory: String,
        files:     Vec<(String, String)>,
        sites:     Vec<(String, String)>,
    },
    Rules(Option<String>, Vec<(String, String)>),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Current,
    Stale,
    Open,
    #[serde(rename = "awaiting merge")]
    Pending,
}

#[derive(Default)]
struct Counts {
    current: usize,
    stale:   usize,
    open:    usize,
    pending: usize,
    held:    usize,
}

impl Request {
    pub(super) fn read(self, db: &Connection) -> Result<Value, WriteError> {
        match self {
            Self::Diagnostics(counts) => {
                if counts.values().any(|count| *count < 0) {
                    return Err(WriteError::Refused(
                        "diagnostic counts must be nonnegative".into(),
                    ));
                }
                Ok(Value::Null)
            },
            Self::LintStates(has_runs, passed, old, new, paths, counts) => {
                let valid = passed && super::history::same_identity(&old, &new);
                Ok(json!(
                    paths
                        .iter()
                        .map(|path| if !has_runs {
                            "open"
                        } else if valid && counts.get(path).copied().unwrap_or_default() == 0 {
                            "current"
                        } else {
                            "stale"
                        })
                        .collect::<Vec<_>>()
                ))
            },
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
            Self::Pins(tool, rules) => Ok(json!(
                rules
                    .into_iter()
                    .filter(|(_, tier, mechanism, _)| tier == "A" && *mechanism == tool)
                    .map(|(rule, _, _, pin)| (rule, pin))
                    .collect::<BTreeMap<_, _>>()
            )),
            Self::Rules(rule, catalog) => {
                if let Some(id) = &rule
                    && !catalog.iter().any(|(name, _)| name == id)
                {
                    return Err(WriteError::Refused(format!("unknown rule {id}")));
                }
                Ok(json!(
                    catalog
                        .into_iter()
                        .enumerate()
                        .filter_map(|(index, (id, tier))| (tier != "E"
                            && tier != "unclassified"
                            && rule.as_ref().is_none_or(|r| r == &id))
                        .then_some(index))
                        .collect::<Vec<_>>()
                ))
            },
            Self::Paths {
                tier,
                manifest,
                directory,
                files,
                sites,
            } => {
                let files: Vec<_> = files
                    .into_iter()
                    .filter(|(path, _)| {
                        directory == "."
                            || path == &directory
                            || path
                                .strip_prefix(directory.trim_end_matches('/'))
                                .is_some_and(|suffix| suffix.starts_with('/'))
                    })
                    .collect();
                let paths: Vec<_> = match tier.as_str() {
                    "B" => sites
                        .into_iter()
                        .map(|(path, _)| path)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                    "D" => files
                        .iter()
                        .chain(&sites)
                        .map(|(path, member)| {
                            if manifest {
                                member.clone()
                            } else {
                                path.clone()
                            }
                        })
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                    _ => files.iter().map(|(path, _)| path.clone()).collect(),
                };
                Ok(json!([
                    files.into_iter().map(|(path, _)| path).collect::<Vec<_>>(),
                    paths
                ]))
            },
            Self::Counts(catalog, cells) => {
                let mut totals = HashMap::<String, Counts>::new();
                for (rule, state, verdict) in cells {
                    let count = totals
                        .entry(rule.strip_suffix("#uncovered").unwrap_or(&rule).to_owned())
                        .or_default();
                    match state {
                        State::Current => {
                            count.current += 1;
                            count.held += usize::from(verdict == "held");
                        },
                        State::Open => count.open += 1,
                        State::Stale => count.stale += 1,
                        State::Pending => count.pending += 1,
                    }
                }
                Ok(json!(
                    catalog
                        .into_iter()
                        .enumerate()
                        .filter(|(_, (_, tier))| tier != "unclassified")
                        .map(|(index, (id, _))| {
                            let c = totals.remove(&id).unwrap_or_default();
                            [index, c.current, c.stale, c.open, c.pending, c.held]
                        })
                        .collect::<Vec<_>>()
                ))
            },
        }
    }
}
