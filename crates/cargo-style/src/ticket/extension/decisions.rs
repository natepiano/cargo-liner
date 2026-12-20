//! Decide ledger operations on the connection that owns the transaction.

use std::collections::HashMap;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::berth;
use super::create::TicketDraft;
use super::fold;
use super::history;
use super::history::Coverage;
use super::history::Evidence;
use super::history::Verdict;
use super::pins;
use super::pipeline;
use super::publication;
use super::reservation;
use super::staff;
use super::store::WriteError;

pub(super) fn decide(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-checkpoint" => {
            let [request]: [super::checkpoint::Request; 1] = serde_json::from_str(request)?;
            request.read(db)
        },
        name if name.starts_with("decide-finding-") => super::findings::decide(db, name, request),
        name if name.starts_with("decide-record-") => super::record::decide(db, name, request),
        "decide-handoff" => {
            let [request]: [super::handoff::Request; 1] = serde_json::from_str(request)?;
            request.read(db)
        },
        "decide-coverage" => {
            let [request]: [super::coverage::Request; 1] = serde_json::from_str(request)?;
            request.read(db)
        },
        name if name.starts_with("decide-claim-") => berth::decide(db, name, request),
        name if name.starts_with("decide-pipeline-") => pipeline::read(db, name, request),
        name if name.starts_with("decide-reservation-") => reservation::read(db, name, request),
        "decide-restore" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            publication::restorable(db, &id)?;
            Ok(Value::Null)
        },
        "decide-style-branch" => {
            let branch: Option<String> = db
                .query_row("SELECT style_branch FROM main.sync WHERE id=1", [], |row| {
                    row.get(0)
                })
                .optional()?;
            Ok(json!(branch.unwrap_or_default()))
        },
        "decide-merge-pending" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            let mut query = db.prepare("SELECT finding_id,kind FROM main.held_findings WHERE build_ticket=? AND state='filed' ORDER BY finding_id")?;
            let pending = query
                .query_map([id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(pending))
        },
        "decide-summary" => {
            let summary: (i64, i64, Option<String>, String, String) = db.query_row(
                "SELECT (SELECT COUNT(DISTINCT proposal) FROM main.held_findings WHERE state='filed'),
                 pending.total, pending.oldest, sync.synced_at, sync.tip
                 FROM main.sync CROSS JOIN (SELECT COUNT(*) AS total, MIN(created_at) AS oldest
                     FROM main.handoffs WHERE state!='merged') AS pending WHERE sync.id=1", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))
                .optional()?.ok_or_else(|| WriteError::Refused("no synced tip; run set-tip first".to_owned()))?;
            Ok(json!(summary))
        },
        "decide-fold-members" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            Ok(json!(fold::members(db, Some(&id))?))
        },
        "decide-fold-available" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            Ok(json!(fold::available(db, &id)?))
        },
        "decide-add" => {
            let (draft, extra): (TicketDraft, bool) = serde_json::from_str(request)?;
            Ok(json!(draft.admit(
                db,
                &serde_json::from_str::<Vec<String>>(&draft.rules)?,
                &serde_json::from_str::<Vec<String>>(&draft.finding_ids)?,
                extra
            )?))
        },
        name if name.starts_with("decide-staff-") => staff::decide(db, name, request),
        "decide-texts" | "decide-pin" => pins::read(db, action, request),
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

        _ => Err(WriteError::Refused("unknown ledger decision".into())),
    }
}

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
            let mut query = db.prepare(r#"SELECT rule_blob,input_fingerprint,"commit",verdict,input_scope,declared_scope,read_files,ticket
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
