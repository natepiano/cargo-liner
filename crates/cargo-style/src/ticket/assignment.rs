//! Apply a checked assignment plan under the caller's write lock.

use std::collections::BTreeMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;

use super::store::Reply;
use super::write_error::WriteError;
use super::write_error::WriteError::Refused;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assignment {
    id:           String,
    branch:       String,
    tip:          String,
    plan:         String,
    // Only assigned peers without a base need a resolved commit.
    predecessors: BTreeMap<String, Option<String>>,
    recorded_at:  String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisionInput {
    id:          String,
    branch:      String,
    base:        String,
    recorded_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    id:          String,
    state:       String,
    batch:       Option<String>,
    recorded_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reservation {
    id:   String,
    plan: String,
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "assign" => assign(db, &serde_json::from_str(input)?),
        "base" => record_base(db, serde_json::from_str(input)?),
        "drop" | "recover" => release(db, &serde_json::from_str(input)?, action == "recover"),
        "reservation" => {
            let request: Reservation = serde_json::from_str(input)?;
            save(db, &request.id, &request.plan)?;
            Ok(Reply::Applied)
        },
        _ => Err(Refused(format!("unknown ticket operation {action}"))),
    }
}

pub(super) fn save(db: &Connection, id: &str, plan: &str) -> Result<(), WriteError> {
    let value: Value = serde_json::from_str(plan)?;
    if !value["paths"].is_array() || !value["base"].is_string() {
        return Err(Refused(format!("{id}: invalid reservation")));
    }
    let rows = db.execute(
        "INSERT INTO main.ticket_reservations(ticket,plan)
         SELECT id,?2 FROM main.tickets WHERE id=?1 AND state IN ('queued','assigned','checkpointed')
         ON CONFLICT(ticket) DO UPDATE SET plan=excluded.plan",
        [id, plan],
    )?;
    if rows != 1 {
        return Err(Refused(format!("{id}: expected an open ticket")));
    }
    Ok(())
}

fn assign(db: &Connection, request: &Assignment) -> Result<Reply, WriteError> {
    let id = &request.id;
    let (state, branch, members): (String, String, String) = db.query_row(
        "SELECT state,branch,finding_ids FROM main.tickets WHERE id=?",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if state == "assigned" && branch == request.branch {
        let _: String = db.query_row(
            "SELECT plan FROM main.ticket_reservations WHERE ticket=?",
            [id],
            |row| row.get(0),
        )?;
        return Ok(Reply::Matching);
    }
    if state != "queued"
        || !request.branch.starts_with("refs/heads/")
        || request.predecessors.is_empty() != request.tip.is_empty()
    {
        return Err(Refused(format!("{id}: invalid assignment from {state}")));
    }
    save(db, id, &request.plan)?;
    db.execute(
        "INSERT INTO main.finding_needs SELECT finding_id,path,? FROM main.blocked_finding_needs
         WHERE finding_id IN (SELECT value FROM json_each(?))",
        [&request.recorded_at, &members],
    )?;
    db.execute(
        "DELETE FROM main.blocked_finding_needs WHERE finding_id IN (SELECT value FROM json_each(?))",
        [&members],
    )?;
    for (peer, base) in &request.predecessors {
        let inserted = db.execute(
            "INSERT INTO main.ticket_predecessors(ticket,predecessor)
             SELECT ?1,id FROM main.tickets WHERE id=?2 AND state IN ('assigned','checkpointed')
             AND unit=(SELECT unit FROM main.tickets WHERE id=?1)",
            [id, peer],
        )?;
        if inserted != 1 {
            return Err(Refused(format!("{id}: stale predecessor {peer}")));
        }
        if let Some(commit) = base
            && (commit.is_empty()
                || db.execute(
                    "UPDATE main.tickets SET base=? WHERE id=? AND state='assigned' AND base=''",
                    [commit, peer],
                )? != 1)
        {
            return Err(Refused(format!("{peer}: stale base")));
        }
    }
    if !request.predecessors.is_empty() {
        db.execute(
            "UPDATE main.tickets SET base=? WHERE id=?",
            [&request.tip, id],
        )?;
    }
    db.execute(
        "UPDATE main.tickets SET state='assigned',branch=?,updated_at=? WHERE id=?",
        [&request.branch, &request.recorded_at, id],
    )?;
    Ok(Reply::Applied)
}

pub(super) fn check_publication(db: &Connection, id: &str) -> Result<(), WriteError> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.ticket_publications WHERE ticket=?)",
        [id],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(Refused(format!("{id}: pending publication")));
    }
    Ok(())
}

fn record_base(db: &Connection, request: RevisionInput) -> Result<Reply, WriteError> {
    let id = &request.id;
    let base: String = db.query_row("SELECT base FROM main.tickets WHERE id=?", [id], |row| {
        row.get(0)
    })?;
    if !base.is_empty() {
        return Ok(Reply::Base { base });
    }
    check_publication(db, id)?;
    if request.base.is_empty() || db.execute(
        "UPDATE main.tickets SET base=?,updated_at=? WHERE id=? AND branch=? AND state='assigned'",
        [&request.base, &request.recorded_at, id, &request.branch],
    )? != 1 {
        return Err(Refused(format!("{id}: stale assignment")));
    }
    Ok(Reply::Base { base: request.base })
}

fn release(db: &Connection, request: &Release, recover: bool) -> Result<Reply, WriteError> {
    let id = &request.id;
    if recover != request.batch.is_some() {
        return Err(Refused(format!("{id}: invalid batch request")));
    }
    let row: Option<(String, String, Option<String>)> = db
        .query_row(
            "SELECT t.state,t.kind,b.batch FROM main.tickets t
         LEFT JOIN main.ticket_batch_owners b ON b.ticket=t.id WHERE t.id=?",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((state, kind, owner)) = row else {
        return if recover {
            Ok(Reply::Matching)
        } else {
            Err(Refused(format!("{id}: missing ticket")))
        };
    };
    if recover && owner != request.batch {
        return Err(Refused(format!("{id}: batch owner changed")));
    }
    if state == "dropped" || (recover && state == "merged") {
        return Ok(Reply::Matching);
    }
    if state != request.state || !matches!(state.as_str(), "queued" | "assigned" | "checkpointed") {
        return Err(Refused(format!("{id}: cannot drop from {state}")));
    }
    check_publication(db, id)?;
    if kind == "proposal" {
        db.execute(
            "UPDATE main.held_findings SET build_ticket='',updated_at=? WHERE build_ticket=? AND state='filed'",
            [&request.recorded_at, id],
        )?;
    }
    db.execute(
        "UPDATE main.tickets SET state='dropped',updated_at=? WHERE id=?",
        params![request.recorded_at, id],
    )?;
    Ok(Reply::Applied)
}
