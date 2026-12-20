//! Read the same transaction as the writer. Request Git evidence only for eligible judgments.

use std::collections::HashMap;
use std::collections::HashSet;

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::history;
use super::history::Coverage;
use super::history::Evidence;
use super::history::Verdict;
use super::store::WriteError;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Handoff(super::handoff::Request),
    Coverage(super::coverage::Request),
    History(String, String),
    Surviving {
        rows:        Vec<(Verdict, String)>,
        removals:    Vec<String>,
        descendants: HashMap<String, HashSet<String>>,
    },
    Rule(String, String),
    Inputs(String, String, String),
    Selection {
        rule:     String,
        path:     String,
        rows:     Vec<(Verdict, String)>,
        evidence: Vec<Evidence>,
        repeat:   bool,
    },
}

pub(super) fn read(db: &Connection, request: &str) -> Result<Value, WriteError> {
    match serde_json::from_str(request)? {
        Decision::Coverage(request) => request.read(db),
        Decision::Handoff(request) => request.read(db),
        Decision::History(rule, path) => {
            let mut query = db.prepare_cached(r#"SELECT rule_blob,input_fingerprint,"commit",verdict,input_scope,declared_scope,read_files,ticket
                FROM active_judgments WHERE rule=? AND path=? ORDER BY recorded_at DESC,id DESC"#)?;
            let rows = query.query_map([rule, path], |row| {
                (0..8)
                    .map(|index| row.get::<_, String>(index))
                    .collect::<Result<Vec<_>, _>>()
            })?;
            Ok(json!(rows.collect::<Result<Vec<_>, _>>()?))
        },
        Decision::Surviving {
            rows,
            removals,
            descendants,
        } => {
            let mut retained = Vec::new();
            for (index, (verdict, commit)) in rows.iter().enumerate() {
                if history::survives(*verdict, commit, &removals, |removed| {
                    Ok::<_, WriteError>(
                        descendants
                            .get(removed)
                            .is_some_and(|set| set.contains(commit)),
                    )
                })? {
                    retained.push(index);
                }
            }
            Ok(json!(retained))
        },
        Decision::Rule(old, new) => Ok(json!(history::same_identity(&old, &new))),
        Decision::Inputs(old, new, family) => Ok(json!(if old == new {
            "equal"
        } else if family == "modules" {
            "compare_code"
        } else {
            "different"
        })),
        Decision::Selection {
            rule,
            path,
            rows,
            evidence,
            repeat,
        } => {
            let mut state = if rows.is_empty() && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM judgments j WHERE j.rule=? AND j.path=? AND j.verdict!='removed'
                 AND NOT EXISTS(SELECT 1 FROM active_judgments a WHERE a.id=j.id))",[rule,path],|r|r.get::<_,bool>(0))? {
                    Coverage::Stale
                } else {Coverage::Open};
            let declared = rows
                .iter()
                .find(|(v, _)| *v != Verdict::Removed)
                .map(|(_, scope)| scope);
            let mut proofs = evidence.into_iter();
            for (index, (verdict, scope)) in rows.iter().enumerate() {
                if *verdict == Verdict::Removed {
                    if repeat {
                        break;
                    }
                    if !state.needs_removal() {
                        continue;
                    }
                } else if Some(scope) != declared {
                    state = state.observe(*verdict, Evidence::NoMatch);
                    continue;
                }
                let Some(proof) = proofs.next() else {
                    return Ok(json!({"read":index}));
                };
                if matches!(proof, Evidence::DifferentRule) {
                    state = state.observe(*verdict, proof);
                    continue;
                }
                state = state.observe(*verdict, proof);
                if matches!(state, Coverage::Current(_)) {
                    return Ok(json!({"state":"current","index":index,"verdict":verdict}));
                }
                if repeat {
                    break;
                }
            }
            Ok(match state {
                Coverage::Open => json!({"state":"open","verdict":""}),
                Coverage::Stale => json!({"state":"stale","verdict":""}),
                Coverage::Pending(verdict) => json!({"state":"awaiting merge","verdict":verdict}),
                Coverage::Current(_) => unreachable!(),
            })
        },
    }
}
