//! Select the next handoff action with the caller's Git evidence.

use std::collections::HashMap;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::store::WriteError;
use super::store::WriteError::Refused;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Request {
    Send(String, String),
    Reroute(String, String),
    Branch(String),
    Merge(String),
    Sync(String),
    Pending,
    Tickets(HashMap<String, Vec<String>>),
    FirstMerge {
        tip:         String,
        checkpoint:  String,
        merges:      Vec<String>,
        descendants: HashSet<String>,
    },
    Unsynced(Vec<(String, String, bool)>),
    Release,
    Proposal(String),
}

fn row(db: &Connection, id: &str) -> Result<(String, String), WriteError> {
    db.query_row(
        "SELECT state,sent_to FROM handoffs WHERE checkpoint=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?
    .ok_or_else(|| Refused(format!("unknown hand-off {id}")))
}

impl Request {
    pub(super) fn read(self, db: &Connection) -> Result<Value, WriteError> {
        match self {
            Self::Send(id, to) => {
                let (state, old) = row(db, &id)?;
                if state == "sent" && old == to {
                    return Ok(Value::Bool(false));
                }
                if state != "pending" {
                    return Err(Refused(format!(
                        "{id}: cannot send hand-off in state {state}"
                    )));
                }
                if to.is_empty() {
                    return Err(Refused("hand-off send requires --to".into()));
                }
                Ok(Value::Bool(true))
            },
            Self::Reroute(id, to) => {
                if to.is_empty() {
                    return Err(Refused("hand-off reroute requires --to".into()));
                }
                let (state, old) = row(db, &id)?;
                if state != "sent" {
                    let hint = if state == "pending" {
                        "; use handoff send"
                    } else {
                        ""
                    };
                    return Err(Refused(format!(
                        "{id}: cannot reroute hand-off in state {state}{hint}"
                    )));
                }
                Ok(Value::Bool(old != to))
            },
            Self::Branch(id) => {
                row(db, &id)?;
                db.query_row(
                    "SELECT branch_point FROM reconciliation WHERE id=1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .map(Value::String)
                .ok_or_else(|| {
                    Refused("hand-off merge requires a branch point saved by reconcile".into())
                })
            },
            Self::Merge(id) => {
                let (state, _) = row(db, &id)?;
                match state.as_str() {
                    "merged" => Ok(Value::Bool(false)),
                    "pending" | "sent" => Ok(Value::Bool(true)),
                    _ => Err(Refused(format!("{id}: cannot become merged from {state}"))),
                }
            },
            Self::Sync(branch) => Ok(json!(db.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM sync WHERE id=1 AND style_branch=?)",
                [branch],
                |r| r.get::<_, bool>(0)
            )?)),
            Self::Pending => {
                let mut q=db.prepare("SELECT checkpoint,state FROM handoffs WHERE state!='merged' ORDER BY created_at,checkpoint")?;
                Ok(json!(
                    q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?
                ))
            },
            Self::FirstMerge {
                tip,
                checkpoint,
                merges,
                descendants,
            } => Ok(Value::String(
                merges
                    .into_iter()
                    .find(|commit| *commit == checkpoint || descendants.contains(commit))
                    .unwrap_or(tip),
            )),
            Self::Tickets(predecessors) => {
                let mut q=db.prepare("SELECT id,branch,state,checkpoint FROM tickets WHERE state IN ('assigned','checkpointed') ORDER BY state,unit,length(id),id")?;
                let mut tickets = q
                    .query_map([], |r| {
                        (0..4)
                            .map(|i| r.get::<_, String>(i))
                            .collect::<Result<Vec<_>, _>>()
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                if !predecessors.is_empty() {
                    if tickets.len() != predecessors.len()
                        || tickets
                            .iter()
                            .any(|row| !predecessors.contains_key(&row[0]))
                    {
                        return Err(Refused("tickets changed during reconciliation".into()));
                    }
                    tickets.sort_by_key(|row| predecessors[&row[0]].len());
                }
                Ok(json!(tickets))
            },
            Self::Unsynced(evidence) => {
                let mut query = db.prepare("SELECT t.id FROM tickets t JOIN json_each(?) e
                    ON t.id=(e.value->>0) AND t.checkpoint=(e.value->>1) WHERE t.kind='proposal' AND t.state='merged'
                    AND NOT (e.value->>2) ORDER BY t.created_at,t.id")?;
                let ids = query
                    .query_map([serde_json::to_string(&evidence)?], |r| {
                        r.get::<_, String>(0)
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(json!(ids))
            },
            Self::Release => {
                let mut q=db.prepare("SELECT id FROM tickets WHERE state='dropped' AND reservation_session_dir!='' ORDER BY id")?;
                Ok(json!(
                    q.query_map([], |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?
                ))
            },
            Self::Proposal(path) => proposal(db, &path),
        }
    }
}

fn proposal(db: &Connection, path: &str) -> Result<Value, WriteError> {
    let tip = db
        .query_row("SELECT tip FROM sync WHERE id=1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .ok_or_else(|| Refused("no synced tip; run set-tip first".into()))?;
    let mut q=db.prepare("SELECT t.id,t.checkpoint,coalesce(p.proposal,t.proposal) FROM tickets t LEFT JOIN ticket_proposals p ON p.ticket=t.id
                    WHERE t.kind='proposal' AND t.state='merged' ORDER BY t.created_at,t.id")?;
    let mut rows = q.query([])?;
    let mut tickets = Vec::new();
    while let Some(row) = rows.next()? {
        let proposal: String = row.get(2)?;
        if !proposal.is_empty() && std::path::Path::new(&proposal) == std::path::Path::new(path) {
            let ticket = (row.get::<_, String>(0)?, row.get::<_, String>(1)?);
            if tickets.last() != Some(&ticket) {
                tickets.push(ticket);
            }
        }
    }
    Ok(json!([tip, tickets]))
}
