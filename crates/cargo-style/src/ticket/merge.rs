//! Apply the caller's Git proofs to the ledger revision that supplied their inputs.

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;

use super::assignment;
use super::edits;
use super::edits::Disposition;
use super::publication;
use super::publication::Restamp;
use super::store::Reply;
use super::write_error::WriteError;
use super::write_error::WriteError::Refused;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Merge {
    id:          String,
    checkpoint:  String,
    revision:    i64,
    recorded_at: String,
    restamps:    Vec<Restamp>,
    moves:       Vec<Move>,
    checks:      Vec<Check>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Move {
    identity:    String,
    path:        String,
    old_line:    i64,
    from_commit: String,
    line:        i64,
    text:        String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    identity: String,
    outcome:  Outcome,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Applied,
    NotApplied,
    Blocked(Disposition),
    Unchecked,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    id:          String,
    session_dir: String,
    phase:       String,
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "build-change" => change_build(db, serde_json::from_str(input)?),
        "merge" => merge(db, serde_json::from_str(input)?),
        "share-checkpoint" => share(db, serde_json::from_str(input)?),
        "release-berth" => release(db, serde_json::from_str(input)?),
        _ => Err(Refused(format!("unknown merge action {action}"))),
    }
}

fn merge(db: &Connection, request: Merge) -> Result<Reply, WriteError> {
    let id = &request.id;
    let now = &request.recorded_at;
    assignment::check_publication(db, id)?;
    let (state, kind): (String, String) = db.query_row(
        "SELECT state,kind FROM main.tickets WHERE id=? AND checkpoint=? AND checkpoint!=''",
        [id, &request.checkpoint],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if state == "merged" {
        return Ok(Reply::Matching);
    }
    publication::check_revision(db, request.revision)?;
    if state != "checkpointed"
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.ticket_predecessors p JOIN main.tickets t
         ON t.id=p.predecessor WHERE p.ticket=? AND t.state='checkpointed' AND t.checkpoint=?)",
            [id, &request.checkpoint],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(Refused(format!(
            "{id}: cannot merge before its checkpoint and predecessors"
        )));
    }
    let mut statement = db.prepare(
        "SELECT finding_id FROM main.held_findings
        WHERE build_ticket=? AND state='filed' ORDER BY finding_id",
    )?;
    let filed = statement
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if filed
        .iter()
        .ne(request.checks.iter().map(|check| &check.identity))
        || (kind != "proposal" && (!filed.is_empty() || !request.moves.is_empty()))
    {
        return Err(Refused(format!(
            "{id}: build evidence does not match the filed findings"
        )));
    }
    publication::restamp(db, &request.restamps, &request.checkpoint, now)?;
    for item in request.moves {
        if db.execute("UPDATE main.held_findings SET line=?1,text=?2,followed_from=path,
            followed_from_line=line,followed_from_commit=?3,followed_at=?4,updated_at=?5
            WHERE finding_id=?6 AND state IN ('unfiled','filed') AND path=?7 AND line=?8
            AND path IN (SELECT value FROM json_each((SELECT files FROM main.tickets WHERE id=?9)))",
            params![item.line,item.text,item.from_commit,request.checkpoint,now,item.identity,item.path,item.old_line,id])? != 1 {
            return Err(Refused(format!("{}: finding changed before merge",item.identity)));
        }
    }
    for check in request.checks {
        record(db, check, now)?;
    }
    db.execute(
        "UPDATE main.tickets SET state='merged',updated_at=? WHERE id=?",
        [now, id],
    )?;
    Ok(Reply::Applied)
}

fn record(db: &Connection, check: Check, now: &str) -> Result<(), WriteError> {
    let identity = check.identity.as_str();
    match check.outcome {
        Outcome::Applied => mark_built(db, identity, "", now)?,
        Outcome::Unchecked => (),
        outcome => {
            if let Outcome::Blocked(disposition) = outcome {
                edits::save_disposition(db, identity, &disposition)?;
            }
            db.execute(
                "UPDATE main.held_findings SET build_ticket='',updated_at=? WHERE finding_id=?",
                [now, identity],
            )?;
        },
    }
    Ok(())
}

fn share(db: &Connection, mut ids: Vec<String>) -> Result<Reply, WriteError> {
    ids.sort();
    ids.dedup();
    let Some(batch) = ids.first() else {
        return Ok(Reply::Matching);
    };
    let members = serde_json::to_string(&ids)?;
    if shared(
        db,
        batch,
        &members,
        ids.len(),
        "workspace proof requires matching tickets",
    )? {
        return Ok(Reply::Matching);
    }
    db.execute(
        "INSERT INTO main.bulk_workspace_tickets(ticket,batch) SELECT value,? FROM json_each(?)",
        [batch, &members],
    )?;
    Ok(Reply::Applied)
}

pub(super) fn shared(
    db: &Connection,
    batch: &str,
    members: &str,
    size: usize,
    invalid: &str,
) -> Result<bool, WriteError> {
    let count:i64=db.query_row("SELECT count(*) FROM main.tickets t JOIN main.tickets first ON first.id=?1
        WHERE t.id IN (SELECT value FROM json_each(?2)) AND t.kind='proposal' AND t.crate='.'
        AND t.family IN ('names','values') AND t.family=first.family AND t.state IN ('checkpointed','merged')
        AND t.base!='' AND t.branch!='' AND t.checkpoint!='' AND t.base=first.base AND t.branch=first.branch
        AND t.checkpoint=first.checkpoint AND json_array_length(t.rules)=1 AND json_extract(t.rules,'$[0]')=json_extract(first.rules,'$[0]')",
        [batch,members], |r| r.get(0))?;
    if usize::try_from(count) != Ok(size) {
        return Err(Refused(invalid.into()));
    }
    let (existing, matching): (i64, i64) = db.query_row(
        "WITH members AS (SELECT value FROM json_each(?2))
        SELECT count(*),count(*) FILTER (WHERE batch=?1 AND ticket IN members)
        FROM main.bulk_workspace_tickets WHERE batch=?1 OR batch IN
        (SELECT batch FROM main.bulk_workspace_tickets WHERE ticket IN members)",
        [batch, members],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if existing != 0 {
        if existing == count && matching == count {
            return Ok(true);
        }
        return Err(Refused(
            "workspace ticket already belongs to another proof group".into(),
        ));
    }
    Ok(false)
}

fn release(db: &Connection, request: Release) -> Result<Reply, WriteError> {
    let (session,phase):(String,String)=db.query_row(
        "SELECT reservation_session_dir,reservation_phase FROM main.tickets WHERE id=? AND state IN ('merged','dropped')",
        [&request.id], |r| Ok((r.get(0)?,r.get(1)?)))?;
    if session.is_empty() {
        return Ok(Reply::Matching);
    }
    if session != request.session_dir || phase != request.phase {
        return Err(Refused("reservation changed before release".into()));
    }
    db.execute(
        "UPDATE main.tickets SET reservation_session_dir='',reservation_phase='' WHERE id=?",
        [request.id],
    )?;
    Ok(Reply::Applied)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildChange {
    revision:    i64,
    recorded_at: String,
    effect:      BuildEffect,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum BuildEffect {
    Recheck(Vec<Check>),
    Block {
        identity:    String,
        disposition: Disposition,
    },
    Gate {
        ticket:   String,
        refusals: Vec<(String, String)>,
    },
    Built {
        identity: String,
        person:   String,
    },
    Unbuilt {
        identities: Vec<String>,
        person:     String,
    },
    Refile {
        identity: String,
        person:   Reading,
    },
    Confirm {
        identity: String,
        person:   String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reading {
    Preserve,
    By(String),
}

fn change_build(db: &Connection, request: BuildChange) -> Result<Reply, WriteError> {
    publication::check_revision(db, request.revision)?;
    let now = &request.recorded_at;
    match request.effect {
        BuildEffect::Recheck(checks) => {
            for check in checks {
                record(db, check, now)?;
            }
        },
        BuildEffect::Block {
            identity,
            disposition,
        } => edits::save_disposition(db, &identity, &disposition)?,
        BuildEffect::Gate { ticket, refusals } => {
            let ids: Vec<_> = refusals.iter().map(|(id, _)| id).collect();
            db.execute("DELETE FROM main.rename_gate_refusals WHERE ticket=? AND finding_id NOT IN (SELECT value FROM json_each(?))", [&ticket,&serde_json::to_string(&ids)?])?;
            for (id, reason) in refusals {
                db.execute("INSERT INTO main.rename_gate_refusals VALUES (?,?,?) ON CONFLICT(ticket,finding_id)
                    DO UPDATE SET reason=excluded.reason WHERE reason!=excluded.reason", [&ticket,&id,&reason])?;
            }
        },
        BuildEffect::Built { identity, person } => mark_built(db, &identity, &person, now)?,
        BuildEffect::Unbuilt { identities, person } => {
            for id in identities {
                db.execute("UPDATE main.held_findings SET build_ticket='',person_read_by=?,updated_at=? WHERE finding_id=?", [&person,now,&id])?;
            }
        },
        BuildEffect::Refile { identity, person } => {
            db.execute("UPDATE main.held_findings SET state='filed',build_ticket='',built_at='',updated_at=? WHERE finding_id=?", [now,&identity])?;
            if let Reading::By(by) = person {
                db.execute(
                    "UPDATE main.held_findings SET person_read_by=? WHERE finding_id=?",
                    [by, identity],
                )?;
            }
        },
        BuildEffect::Confirm { identity, person } => {
            db.execute(
                "UPDATE main.held_findings SET person_read_by=?,updated_at=? WHERE finding_id=?",
                [&person, now, &identity],
            )?;
        },
    }
    Ok(Reply::Applied)
}

fn mark_built(db: &Connection, id: &str, person: &str, now: &str) -> Result<(), WriteError> {
    db.execute(
        "DELETE FROM main.rename_dispositions WHERE finding_id=?",
        [id],
    )?;
    db.execute(
        "UPDATE main.held_findings SET state='built',person_read_by=?,
        built_at=CASE WHEN built_at='' THEN ? ELSE built_at END,updated_at=? WHERE finding_id=?",
        [person, now, now, id],
    )?;
    Ok(())
}
