//! Select the next handoff action with the caller's Git evidence.

use std::collections::HashMap;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::pipeline;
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
    Plan(Plan),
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
            Self::Plan(plan) => plan.read(db),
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

#[derive(Deserialize)]
pub(super) struct MergeHistory {
    tip:         String,
    checkpoint:  String,
    merges:      Vec<String>,
    descendants: HashSet<String>,
}

impl MergeHistory {
    fn first(self) -> String {
        self.merges
            .into_iter()
            .find(|commit| *commit == self.checkpoint || self.descendants.contains(commit))
            .unwrap_or(self.tip)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Containment {
    Outside,
    Inside(MergeHistory),
}

#[derive(Deserialize, serde::Serialize, PartialEq)]
pub(super) struct OpenTicket {
    id:         String,
    unit:       String,
    state:      String,
    branch:     String,
    checkpoint: String,
}

fn open(db: &Connection) -> Result<Vec<OpenTicket>, WriteError> {
    let mut query = db.prepare(
        "SELECT id,unit,state,branch,checkpoint FROM tickets
        WHERE state IN ('assigned','checkpointed') ORDER BY state,unit,length(id),id",
    )?;
    Ok(query
        .query_map([], |row| {
            Ok(OpenTicket {
                id:         row.get(0)?,
                unit:       row.get(1)?,
                state:      row.get(2)?,
                branch:     row.get(3)?,
                checkpoint: row.get(4)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

fn candidates(
    db: &Connection,
    rows: &[OpenTicket],
    kinds: &HashMap<String, String>,
) -> Result<Value, WriteError> {
    let mut checks = Vec::new();
    for ticket in rows {
        let bulk = kinds
            .get(&ticket.unit)
            .is_some_and(|kind| kind == "showrunner");
        let args = serde_json::to_string(&(&ticket.unit, &ticket.id, &ticket.checkpoint, bulk))?;
        let peers: Vec<[String; 3]> =
            serde_json::from_value(pipeline::read(db, "decide-pipeline-merge", &args)?)?;
        for [peer, base, tip] in peers {
            // The pipeline returns the caller's key for each successful ancestry check.
            checks.push((serde_json::to_string(&[&ticket.id, &peer])?, base, tip));
        }
    }
    Ok(json!(checks))
}

fn order(
    db: &Connection,
    rows: Vec<OpenTicket>,
    matches: Vec<String>,
) -> Result<Value, WriteError> {
    if open(db)? != rows {
        return Err(Refused("tickets changed during reconciliation".into()));
    }
    let mut prior: HashMap<String, Vec<String>> = HashMap::new();
    for key in matches {
        let [id, peer]: [String; 2] = serde_json::from_str(&key)?;
        prior.entry(id).or_default().push(peer);
    }
    let mut ordered = Vec::new();
    for ticket in rows {
        let peers = prior.remove(&ticket.id).unwrap_or_default();
        let probe = if ticket.state == "assigned" {
            ("branch", ticket.branch)
        } else {
            ("ancestor", ticket.checkpoint)
        };
        ordered.push((ticket.id, peers, probe));
    }
    ordered.sort_by_key(|(_, peers, _)| peers.len());
    Ok(json!(ordered))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TicketEvidence {
    Branch(String, i32),
    Ancestor(String, Vec<String>, bool),
}

fn actions(rows: Vec<TicketEvidence>, held: &HashSet<String>) -> Value {
    let mut waiting = HashSet::new();
    let mut result = Vec::new();
    for row in rows {
        let (id, action) = match row {
            TicketEvidence::Branch(id, 1) => (id, "drop"),
            TicketEvidence::Branch(id, 0) | TicketEvidence::Ancestor(id, _, false) => (id, "wait"),
            TicketEvidence::Branch(id, _) => (id, "error"),
            TicketEvidence::Ancestor(id, peers, true) => {
                if held.contains(&id) || peers.iter().any(|peer| waiting.contains(peer)) {
                    let _ = waiting.insert(id.clone());
                    (id, "wait")
                } else {
                    (id, "merge")
                }
            },
        };
        result.push((id, action));
    }
    json!(result)
}

#[derive(Deserialize)]
pub(super) struct WaitingUnit {
    unit:    String,
    failure: String,
}

#[derive(Deserialize)]
pub(super) struct Production {
    name:      String,
    units:     HashSet<String>,
    directors: Vec<(String, String)>,
}

fn wakes(waits: Vec<WaitingUnit>, productions: &[Production]) -> Value {
    let mut addresses: HashMap<&str, Vec<&str>> = HashMap::new();
    for production in productions {
        for (unit, address) in &production.directors {
            if production.units.contains(unit) {
                addresses.entry(unit.as_str()).or_default().push(address);
            }
        }
    }
    Value::Array(
        waits
            .into_iter()
            .map(|wait| {
                if !wait.failure.is_empty() {
                    return json!(["refuse", wait.failure, ""]);
                }
                match addresses
                    .get(wait.unit.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                {
                    [] => json!(["refuse", "no live director", ""]),
                    [address] => {
                        let sender = productions
                            .iter()
                            .find(|p| p.units.contains(&wait.unit))
                            .map(|p| &p.name);
                        json!(["send", sender, address])
                    },
                    many => json!(["refuse", format!("{} directors", many.len()), ""]),
                }
            })
            .collect(),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Plan {
    Evidence {
        checkpoint: String,
        branch:     String,
        supplied:   String,
        contained:  bool,
    },
    Verify(String, String, String, bool),
    StyleTip(i32, String),
    FirstMerge(MergeHistory),
    Reconcile(Vec<(String, String, Containment)>),
    Open,
    Candidates(Vec<OpenTicket>, HashMap<String, String>),
    Order(Vec<OpenTicket>, Vec<String>),
    Actions(Vec<TicketEvidence>, HashSet<String>),
    Delivery(String, Vec<(String, String, String)>),
    Wake(Vec<WaitingUnit>, Vec<Production>),
    Own(Vec<String>),
    Changed(bool),
    SameTree(String, String),
    ClearPending(i32),
    Replay(bool),
}

impl Plan {
    fn read(self, db: &Connection) -> Result<Value, WriteError> {
        match self {
            Self::Evidence {
                checkpoint,
                branch,
                supplied,
                contained,
            } => {
                if !contained {
                    return Err(Refused(format!(
                        "{checkpoint}: hand-off is not merged into {branch}"
                    )));
                }
                Ok(json!(if supplied.is_empty() {
                    "first"
                } else {
                    "verify"
                }))
            },
            Self::StyleTip(status, tip) => match status {
                0 => Ok(Value::Null),
                1 => Ok(json!(tip)),
                _ => Err(Refused("cannot read the style branch".into())),
            },
            Self::Verify(checkpoint, branch, supplied, valid) => {
                if !valid {
                    return Err(Refused(format!(
                        "{checkpoint}: {supplied} is not merge evidence on {branch}"
                    )));
                }
                Ok(Value::Null)
            },
            Self::FirstMerge(history) => Ok(json!(history.first())),
            Self::Reconcile(rows) => Ok(Value::Array(
                rows.into_iter()
                    .map(|(id, state, evidence)| match evidence {
                        Containment::Outside => json!(["wait", id, state, ""]),
                        Containment::Inside(history) => {
                            json!(["merge", id, state, history.first()])
                        },
                    })
                    .collect(),
            )),
            Self::Open => Ok(json!(open(db)?)),
            Self::Candidates(rows, kinds) => candidates(db, &rows, &kinds),
            Self::Order(rows, matches) => order(db, rows, matches),
            Self::Actions(rows, held) => Ok(actions(rows, &held)),
            Self::Delivery(parent, rows) => Ok(Value::Array(
                rows.into_iter()
                    .map(|(id, state, to)| {
                        let action = if parent.is_empty() {
                            "root"
                        } else if state == "pending" {
                            "send"
                        } else if to != parent {
                            "reroute"
                        } else {
                            "notice"
                        };
                        json!([id, action])
                    })
                    .collect(),
            )),
            Self::Wake(waits, productions) => Ok(wakes(waits, &productions)),
            Self::Own(states) => Ok(json!(if states.iter().any(|state| state == "assigned") {
                "wait"
            } else {
                "inspect"
            })),
            Self::Changed(dirty) => Ok(json!(if dirty { "wait" } else { "merge" })),
            Self::SameTree(tip, branch) => Ok(json!(tip == branch)),
            Self::ClearPending(status) => Ok(json!(status == 0)),
            Self::Replay(direct) => Ok(json!(!direct)),
        }
    }
}
