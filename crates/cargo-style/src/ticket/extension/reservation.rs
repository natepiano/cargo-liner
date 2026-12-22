//! Check the saved reservations in the order of the open tickets.

use std::collections::HashMap;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::findings::HeldSelection;
use super::ledger_plan::Change;
use super::ledger_plan::PlanRequest;
use super::ledger_plan::ProposalEdits;
use super::ledger_plan::Refusal;
use super::ledger_plan::ReservationRole;
use super::ledger_plan::TicketReservation;
use super::paths::OpenTicketReservations;
use super::peers;
use super::store::WriteError;
use super::store::WriteError::Refused;

#[derive(Deserialize, PartialEq)]
struct SavedPlan {
    paths: HashSet<(String, String)>,
    roots: HashSet<String>,
}

#[derive(Deserialize, PartialEq)]
struct PublicationPlan {
    #[serde(flatten)]
    reservation: SavedPlan,
    base:        String,
    moves:       Vec<(String, String)>,
    names:       HashSet<String>,
    attributes:  bool,
}

fn missing(id: &str) -> WriteError { Refused(format!("{id}: missing saved reservation")) }

pub(super) fn saved(db: &Connection, id: &str) -> Result<String, WriteError> {
    Ok(db
        .query_row(
            "SELECT plan FROM ticket_reservations WHERE ticket=?",
            [id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| missing(id))?)
}

fn overlap(
    encoded: &str,
    paths: &HashSet<String>,
    roots: &[&str],
) -> Result<HashSet<String>, WriteError> {
    let plan: SavedPlan = serde_json::from_str(encoded)?;
    let held = OpenTicketReservations {
        paths: plan.paths.into_iter().map(|(path, _)| path).collect(),
        roots: plan.roots,
    };
    Ok(held.overlaps(paths, roots))
}

fn widen(db: &Connection, id: &str, paths: Vec<String>, reason: &str) -> Result<Value, WriteError> {
    let (kind, state, pending, unit, revision): (String, String, bool, String, i64) = db
        .query_row(
            "SELECT kind,state,EXISTS(SELECT 1 FROM ticket_publications WHERE ticket=?1),unit,
         (SELECT revision FROM ledger_revision WHERE id=1) FROM tickets WHERE id=?1",
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| Refused(format!("unknown ticket {id}")))?;
    if pending {
        return Err(Refused(format!("{id}: publication is pending")));
    }
    if kind != "proposal" {
        return Err(Refused(format!(
            "{id}: only a proposal ticket widens; this is a {kind} ticket"
        )));
    }
    if matches!(state.as_str(), "merged" | "dropped") {
        return Err(Refused(format!("{id}: cannot widen a {state} ticket")));
    }
    let mut statement = db.prepare("SELECT path,reason,widened_by,widened_at FROM ticket_widened_paths WHERE ticket=? ORDER BY path")?;
    let current = statement
        .query_map([id], |r| {
            Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?])
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let reasons: HashMap<_, _> = current.iter().map(|row| (&row[0], &row[1])).collect();
    let mut added = Vec::new();
    for path in paths {
        match reasons.get(&path) {
            Some(&old) if old != reason => {
                return Err(Refused(format!(
                    "{id}: {path} is already widened for another reason: {old}"
                )));
            },
            Some(_) => {},
            None => added.push(path),
        }
    }
    Ok(json!([revision, unit, current, added]))
}

fn approve_widening(
    db: &Connection,
    id: &str,
    added: &[String],
    allowed: &HashSet<String>,
) -> Result<Value, WriteError> {
    for path in added {
        if allowed.contains(path) {
            return Err(Refused(format!(
                "{id}: {path} is already allowed by the approved findings"
            )));
        }
    }
    let queued: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tickets WHERE state='queued' AND id<>?)",
        [id],
        |row| row.get(0),
    )?;
    let overlap = if queued {
        json!("queued")
    } else {
        conflict(db, id, "", true, &added.iter().cloned().collect(), &[])?
    };
    Ok(overlap)
}

fn widened_plan(db: &Connection, id: &str, added: &[String]) -> Result<Value, WriteError> {
    let mut plan = Value::Null;
    let assigned: bool = db.query_row(
        "SELECT state IN ('assigned','checkpointed') FROM tickets WHERE id=?",
        [id],
        |row| row.get(0),
    )?;
    if assigned {
        plan = serde_json::from_str(&saved(db, id)?)?;
        let mut entries: HashSet<(String, String)> = serde_json::from_value(plan["paths"].take())?;
        let mut query = db.prepare("SELECT path FROM ticket_widened_paths WHERE ticket=?")?;
        for path in query.query_map([id], |row| row.get::<_, String>(0))? {
            entries.insert((path?, "widened path".to_owned()));
        }
        entries.extend(
            added
                .iter()
                .map(|path| (path.clone(), "widened path".to_owned())),
        );
        plan["paths"] = json!(entries);
    }
    Ok(plan)
}

pub(super) fn conflict(
    db: &Connection,
    id: &str,
    unit: &str,
    same: bool,
    paths: &HashSet<String>,
    roots: &[&str],
) -> Result<Value, WriteError> {
    let mut query = db.prepare(
        "SELECT t.id,r.plan FROM tickets t LEFT JOIN ticket_reservations r ON r.ticket=t.id
        WHERE t.state IN ('assigned','checkpointed') AND (?1='' OR t.id<>?1) AND (?2 OR t.unit<>?3)
        ORDER BY t.created_at,t.id",
    )?;
    let mut rows = query.query(rusqlite::params![id, same, unit])?;
    while let Some(row) = rows.next()? {
        let holder: String = row.get(0)?;
        let encoded = row
            .get::<_, Option<String>>(1)?
            .ok_or_else(|| missing(&holder))?;
        let overlap = overlap(&encoded, paths, roots)?;
        if !overlap.is_empty() {
            return Ok(json!([holder, overlap]));
        }
    }
    Ok(Value::Null)
}

fn need(db: &Connection, identity: &str, path: &str) -> Result<Value, WriteError> {
    let (ticket, state, unit, pending, acquired): (
        String,
        Option<String>,
        Option<String>,
        bool,
        bool,
    ) = db
        .query_row(
            "SELECT f.build_ticket,t.state,t.unit,
         EXISTS(SELECT 1 FROM ticket_publications WHERE ticket=t.id),
         EXISTS(SELECT 1 FROM finding_needs WHERE finding_id=?1 AND path=?2)
         FROM held_findings f LEFT JOIN tickets t ON t.id=f.build_ticket WHERE f.finding_id=?1",
            [identity, path],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| Refused(format!("unknown held finding {identity}")))?;
    if !ticket.is_empty() && state.is_none() {
        return Err(Refused(format!("unknown ticket {ticket}")));
    }
    if pending {
        return Err(Refused(format!("{ticket}: publication is pending")));
    }
    let blocked = !conflict(
        db,
        &ticket,
        "",
        true,
        &HashSet::from([path.to_owned()]),
        &[],
    )?
    .is_null();
    if !blocked && acquired {
        return Ok(Value::Null);
    }
    let plan = if !blocked && matches!(state.as_deref(), Some("assigned" | "checkpointed")) {
        let mut plan: Value = serde_json::from_str(&saved(db, &ticket)?)?;
        let mut entries: HashSet<(String, String)> = serde_json::from_value(plan["paths"].take())?;
        entries.insert((path.to_owned(), "recorded need".to_owned()));
        plan["paths"] = json!(entries);
        Some(plan)
    } else {
        None
    };
    Ok(json!([path, blocked, unit.filter(|_| !blocked), plan]))
}

// At the style tip the ticket has no private edits. Reuse only an exact source plan.
fn at_style_tip(db: &Connection, id: &str) -> Result<Value, WriteError> {
    let row = db
        .query_row(
            "SELECT t.base,t.files,r.plan FROM tickets t JOIN ticket_reservations r ON r.ticket=t.id
             WHERE t.id=?1 AND t.kind IN ('read','listed') AND t.base<>'' AND t.state='assigned'
             AND NOT EXISTS(SELECT 1 FROM ticket_predecessors WHERE ticket=?1 OR predecessor=?1)
             AND NOT EXISTS(SELECT 1 FROM ticket_yields WHERE ticket=?1)
             AND NOT EXISTS(SELECT 1 FROM ticket_widened_paths WHERE ticket=?1)",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
        )
        .optional()?;
    let Some((base, files, encoded)) = row else {
        return Ok(Value::Null);
    };
    let files: Vec<String> = serde_json::from_str(&files)?;
    let plan: PublicationPlan = serde_json::from_str(&encoded)?;
    if !files.is_empty()
        && plan.base == base
        && plan.moves.is_empty()
        && plan.names.is_empty()
        && !plan.attributes
        && plan.reservation.roots.is_empty()
        && plan.reservation.paths
            == files
                .into_iter()
                .map(|path| (path, "source".to_owned()))
                .collect()
    {
        return Ok(Value::String(encoded));
    }
    Ok(Value::Null)
}

fn permissions(plan: &TicketReservation) -> Vec<&str> {
    plan.paths
        .iter()
        .filter_map(|entry| {
            (!matches!(
                entry.1,
                ReservationRole::ReferenceUpdate | ReservationRole::CheckpointEdit
            ))
            .then_some(entry.0.as_str())
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
#[error("proposal requires a repository search")]
struct RepositorySearch(Value);

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-reservation-plan" => {
            let [plan]: [PlanRequest<()>; 1] = serde_json::from_str(request)?;
            let revision = db.query_row(
                "SELECT revision FROM ledger_revision WHERE id=1",
                [],
                |row| row.get::<_, i64>(0),
            )?;
            let result = plan.report(
                db,
                json!({"revision":revision}),
                |partial, id, row, base, commits, freed, ()| {
                    let edits = ProposalEdits::read(db, id, row, &freed)?;
                    Err(RepositorySearch(json!([partial, edits, base, commits])).into())
                },
            );
            match result {
                Ok(mut reply) => {
                    if let Some(value) = reply.get_mut("plan") {
                        let plan = serde_json::from_value::<TicketReservation>(value.clone())?;
                        value["editable"] = json!(permissions(&plan));
                    }
                    Ok(reply)
                },
                Err(error) => match error.downcast::<RepositorySearch>() {
                    Ok(search) => Ok(json!({"search":search.0,"revision":{"revision":revision}})),
                    Err(error) => Err(Refused(error.to_string())),
                },
            }
        },
        "decide-reservation-finish" => {
            let (id, unit, change, mut plan): (String, String, Change, TicketReservation) =
                serde_json::from_str(request)?;
            match plan.validate(db, &id, &unit, change) {
                Ok(()) => {
                    let mut value = json!(plan);
                    value["editable"] = json!(permissions(&plan));
                    Ok(json!({"plan":value}))
                },
                Err(error) => match error.downcast_ref::<Refusal>() {
                    Some(Refusal::Overlap { paths, holder }) => {
                        Ok(json!({"overlap":paths,"holder":holder}))
                    },
                    _ => Err(Refused(error.to_string())),
                },
            }
        },
        "decide-reservation-at-tip" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            at_style_tip(db, &id)
        },
        "decide-reservation-authorize" => {
            let (id, paths, reason, by): (String, Vec<String>, String, String) =
                serde_json::from_str(request)?;
            if reason.is_empty() {
                return Err(Refused(format!("{id}: widen requires a reason")));
            }
            if by.is_empty() {
                return Err(Refused(format!("{id}: widen requires --by")));
            }
            let mut seen = HashSet::new();
            let mut normalized = Vec::new();
            for path in paths {
                let path = TicketReservation::relative(&path).map_err(Refused)?;
                if seen.insert(path.clone()) {
                    normalized.push(path);
                }
            }
            Ok(json!(normalized))
        },
        "decide-reservation-widen" => {
            let (id, paths, reason, root): (String, Vec<[String; 3]>, String, String) =
                serde_json::from_str(request)?;
            let mut valid = Vec::new();
            for [path, resolved, display] in paths {
                if path.contains(['\n', '\r'])
                    || !std::path::Path::new(&resolved).starts_with(&root)
                {
                    return Err(Refused(format!("{id}: invalid authorized path: {display}")));
                }
                valid.push(path);
            }
            widen(db, &id, valid, &reason)
        },
        "decide-reservation-widened-plan" => {
            let (id, added): (String, Vec<String>) = serde_json::from_str(request)?;
            widened_plan(db, &id, &added)
        },
        "decide-reservation-approved" => {
            let (id, added, allowed): (String, Vec<String>, HashSet<String>) =
                serde_json::from_str(request)?;
            approve_widening(db, &id, &added, &allowed)
        },
        "decide-reservation-need" => {
            let [identity, path]: [String; 2] = serde_json::from_str(request)?;
            need(
                db,
                &identity,
                &TicketReservation::relative(&path).map_err(Refused)?,
            )
        },
        "decide-reservation-finding-paths" => {
            let (id, acquired, computed): (String, bool, Vec<String>) =
                serde_json::from_str(request)?;
            let mut files = super::paths::FootprintPaths::default();
            for path in computed {
                files.add(&path);
            }
            let mut query = db.prepare(
                "SELECT path FROM finding_needs WHERE finding_id=?1
                 UNION SELECT path FROM blocked_finding_needs WHERE finding_id=?1 AND NOT ?2 ORDER BY path",
            )?;
            for path in query.query_map((id, acquired), |row| row.get::<_, String>(0))? {
                files.add(&path?);
            }
            Ok(json!(files.paths))
        },
        "decide-reservation-blocked" => {
            let (id, ids): (String, Vec<String>) = serde_json::from_str(request)?;
            let mut query = db.prepare(
                "SELECT DISTINCT path FROM blocked_finding_needs
                WHERE finding_id IN (SELECT value FROM json_each(?)) ORDER BY path",
            )?;
            let paths = query
                .query_map([serde_json::to_string(&ids)?], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if !paths.is_empty() {
                return Err(Refused(format!("{id}: blocked need: {}", paths.join(", "))));
            }
            Ok(Value::Null)
        },
        "decide-reservation-overlap" => {
            let (id, unit, same, paths, roots): (
                String,
                String,
                bool,
                HashSet<String>,
                Vec<String>,
            ) = serde_json::from_str(request)?;
            conflict(
                db,
                &id,
                &unit,
                same,
                &paths,
                &roots.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        },
        "decide-reservation-peers" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            let mut statement = db.prepare(peers::CHECKPOINTS)?;
            Ok(json!(peers::checkpoints(&mut statement, &id)?))
        },
        "decide-reservation-base" => {
            let [base, branch, saved]: [String; 3] = serde_json::from_str(request)?;
            if !base.is_empty() {
                return Ok(json!({"commit":base}));
            }
            let branch = if branch.is_empty() { saved } else { branch };
            let candidates = [branch]
                .into_iter()
                .filter(|name| !name.is_empty())
                .collect::<Vec<_>>();
            Ok(json!({"candidates":candidates,"required":"HEAD"}))
        },
        "decide-reservation-commits" => {
            let [base, checkpoint]: [String; 2] = serde_json::from_str(request)?;
            let tip = db
                .query_row("SELECT tip FROM sync WHERE id=1", [], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?
                .unwrap_or_default();
            Ok(json!(
                [base, checkpoint, tip]
                    .into_iter()
                    .filter(|id| !id.is_empty())
                    .collect::<HashSet<_>>()
            ))
        },
        "decide-reservation-publication" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            match super::assignment::check_publication(db, &id) {
                Ok(()) => Ok(Value::Null),
                Err(Refused(_)) => Err(Refused(format!("{id}: publication is pending"))),
                Err(error) => Err(error),
            }
        },
        "decide-reservation-prepare" => {
            let [id, branch, plan]: [String; 3] = serde_json::from_str(request)?;
            let assigned = db.query_row(
                "SELECT state='assigned' AND branch=? FROM tickets WHERE id=?",
                [&branch, &id],
                |row| row.get::<_, bool>(0),
            )?;
            Ok(json!(
                assigned
                    && serde_json::from_str::<PublicationPlan>(&saved(db, &id)?)?
                        == serde_json::from_str::<PublicationPlan>(&plan)?
            ))
        },
        "decide-reservation-open" => {
            let (id, state, base, commits): (String, String, String, Vec<String>) =
                serde_json::from_str(request)?;
            if state == "queued" {
                return Ok(if base.is_empty() {
                    json!({"resolve":true})
                } else {
                    json!({"queued":base})
                });
            }
            let plan: TicketReservation = serde_json::from_str(&saved(db, &id)?)?;
            let mut value = json!(plan);
            value["editable"] = json!(permissions(&plan));
            let search =
                !commits.is_empty() && (!plan.names.is_empty() || bool::from(plan.attributes));
            Ok(json!({"plan":value,"search":search}))
        },
        "decide-reservation-findings" => {
            let [ids]: [Vec<String>; 1] = serde_json::from_str(request)?;
            super::findings::held_rows(db, HeldSelection::Reservation(ids))
        },
        _ => Err(Refused("unknown reservation decision".into())),
    }
}
