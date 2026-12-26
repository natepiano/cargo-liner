//! Record a verified candidate before the caller moves the Git branch.

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::params;
use serde::Deserialize;

use super::assignment;
use super::held;
use super::held::VerdictBefore;
use super::store::Reply;
use super::write_error::WriteError;
use super::write_error::WriteError::Refused;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointInput {
    id:          String,
    branch:      String,
    candidate:   String,
    session_dir: String,
    phase:       String,
    revision:    i64,
    plan:        String,
}

#[derive(Deserialize)]
struct Preparation {
    #[serde(flatten)]
    candidate:   CheckpointInput,
    parent:      String,
    index_paths: String,
}

#[derive(Deserialize)]
struct Checkpoint {
    #[serde(flatten)]
    candidate:   CheckpointInput,
    recorded_at: String,
    restamps:    Vec<Restamp>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Restamp {
    judgment_id: i64,
    scope:       String,
    fingerprint: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finish {
    id:        String,
    candidate: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    id:          String,
    revision:    i64,
    recorded_at: String,
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "prepare-publication" => prepare(db, serde_json::from_str(input)?),
        "checkpoint" => checkpoint(db, serde_json::from_str(input)?),
        "restore-checkpoint" => restore(db, &serde_json::from_str(input)?),
        "finish-publication" => {
            let request: Finish = serde_json::from_str(input)?;
            let removed = db.execute(
                "DELETE FROM main.ticket_publications WHERE ticket=? AND candidate=?",
                [request.id, request.candidate],
            )?;
            Ok(if removed == 0 {
                Reply::Matching
            } else {
                Reply::Applied
            })
        },
        _ => Err(Refused(format!("unknown publication action {action}"))),
    }
}

pub(super) fn check_revision(db: &Connection, revision: i64) -> Result<(), WriteError> {
    let current: i64 = db.query_row("SELECT revision FROM main.ledger_revision", [], |row| {
        row.get(0)
    })?;
    if current != revision {
        return Err(Refused("ledger changed during verification".into()));
    }
    Ok(())
}

fn validate(db: &Connection, c: &CheckpointInput) -> Result<(), WriteError> {
    check_revision(db, c.revision)?;
    if c.candidate.is_empty()
        || c.branch.is_empty()
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.blocked_finding_needs n
         JOIN main.held_findings h ON h.finding_id=n.finding_id WHERE h.build_ticket=?)",
            [&c.id],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(Refused(format!("{}: invalid or blocked checkpoint", c.id)));
    }
    Ok(())
}

fn prepare(db: &Connection, request: Preparation) -> Result<Reply, WriteError> {
    let c = request.candidate;
    let _: Vec<String> = serde_json::from_str(&request.index_paths)?;
    assignment::check_publication(db, &c.id)?;
    validate(db, &c)?;
    assignment::save(db, &c.id, &c.plan)?;
    if db.execute(
        "INSERT INTO main.ticket_publications(ticket,branch,parent,candidate,index_paths,session_dir,phase)
         SELECT id,branch,?3,?4,?5,?6,?7 FROM main.tickets
         WHERE id=?1 AND branch=?2 AND state='assigned'",
        params![c.id,c.branch,request.parent,c.candidate,request.index_paths,c.session_dir,c.phase],
    )? != 1 {
        return Err(Refused(format!("{}: ticket changed during verification", c.id)));
    }
    Ok(Reply::Applied)
}

fn checkpoint(db: &Connection, request: Checkpoint) -> Result<Reply, WriteError> {
    let c = request.candidate;
    let id = &c.id;
    let pending: Option<bool> = db
        .query_row(
            "SELECT candidate=? AND session_dir=? AND phase=? AND branch=?
         FROM main.ticket_publications WHERE ticket=?",
            [&c.candidate, &c.session_dir, &c.phase, &c.branch, id],
            |r| r.get(0),
        )
        .optional()?;
    if pending == Some(false) {
        return Err(Refused(format!("{id}: publication is pending")));
    }
    let (state, previous, session, phase): (String, String, String, String) = db.query_row(
        "SELECT state,checkpoint,reservation_session_dir,reservation_phase
         FROM main.tickets WHERE id=? AND branch=?",
        [id, &c.branch],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if state == "checkpointed" {
        let same = session == c.session_dir && phase == c.phase;
        if !c.session_dir.is_empty() && !session.is_empty() && !same {
            return Err(Refused(format!(
                "{id}: another phase holds the reservation"
            )));
        }
        if previous == c.candidate && (same || c.session_dir.is_empty()) {
            return Ok(Reply::Matching);
        }
    } else if state != "assigned" {
        return Err(Refused(format!("{id}: cannot checkpoint from {state}")));
    }
    validate(db, &c)?;
    restamp(db, &request.restamps, &c.candidate, &request.recorded_at)?;
    db.execute(
        "UPDATE main.tickets SET state='checkpointed',checkpoint=?,updated_at=? WHERE id=?",
        [&c.candidate, &request.recorded_at, id],
    )?;
    assignment::save(db, id, &c.plan)?;
    if !c.session_dir.is_empty() {
        db.execute(
            "UPDATE main.tickets SET reservation_session_dir=?,reservation_phase=? WHERE id=?",
            [&c.session_dir, &c.phase, id],
        )?;
    }
    Ok(Reply::Applied)
}

pub(super) fn restamp(
    db: &Connection,
    rows: &[Restamp],
    commit: &str,
    now: &str,
) -> Result<(), WriteError> {
    for row in rows {
        let before: Option<String> = db
            .query_row(
                r#"SELECT t.verdict FROM main.active_judgments s JOIN main.judgments t
                   ON t.rule=s.rule AND t.path=s.path AND t.rule_blob=s.rule_blob
                   AND t.ticket=s.ticket AND t.worker=s.worker
                   WHERE s.id=? AND t.input_scope=? AND t.input_fingerprint=? AND t."commit"=?"#,
                params![row.judgment_id, row.scope, row.fingerprint, commit],
                |row| row.get(0),
            )
            .optional()?;
        let stored = db
            .query_row(
                r#"INSERT INTO main.judgments(rule,rule_blob,input_scope,input_fingerprint,path,"commit",
                   verdict,verdict_detail,ticket,worker,recorded_at,declared_scope,read_files,generation)
                   SELECT rule,rule_blob,?,?,path,?,verdict,verdict_detail,ticket,worker,?,declared_scope,
                   read_files,generation FROM main.active_judgments WHERE id=?
                   ON CONFLICT(rule,path,"commit",rule_blob,input_scope,input_fingerprint,ticket,worker)
                   DO UPDATE SET verdict=excluded.verdict,verdict_detail=excluded.verdict_detail,
                   recorded_at=excluded.recorded_at,declared_scope=excluded.declared_scope,
                   read_files=excluded.read_files,generation=excluded.generation
                   WHERE judgments.generation!=excluded.generation
                   RETURNING id,verdict"#,
                params![row.scope, row.fingerprint, commit, now, row.judgment_id],
                |row| Ok((row.get(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((judgment, verdict)) = stored {
            held::follow_verdict(
                db,
                judgment,
                &verdict,
                VerdictBefore::of(before.as_deref()),
                now,
            )?;
        }
    }
    Ok(())
}

pub(super) fn restorable(db: &Connection, id: &str) -> Result<Vec<String>, WriteError> {
    let (ids, refusal, busy): (String, String, bool) = db.query_row(
        "SELECT finding_ids, CASE
          WHEN state IS NOT 'dropped' THEN 'restore requires a dropped ticket'
          WHEN coalesce(checkpoint,'')='' THEN 'no recorded checkpoint to restore'
          WHEN kind IS NOT 'proposal' OR json_array_length(finding_ids)=0 THEN 'restore requires proposal findings'
          ELSE '' END,
          EXISTS(SELECT 1 FROM main.tickets WHERE unit=t.unit AND state IN ('queued','assigned','checkpointed'))
         FROM main.tickets t WHERE id=?",
        [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if !refusal.is_empty() {
        return Err(Refused(format!("{id}: {refusal}")));
    }
    let ids = serde_json::from_str::<Vec<String>>(&ids)?;
    let mut check = db.prepare(
        "SELECT h.state, CASE
          WHEN h.rule IS NULL OR h.path IS NULL OR h.rule NOT IN (SELECT value FROM json_each(t.rules))
            OR h.path NOT IN (SELECT value FROM json_each(t.files))
            THEN 'not in the ticket''s recorded files and rules'
          WHEN h.state IS NULL OR h.state NOT IN ('filed','withdrawn') OR h.build_ticket IS NOT ''
            THEN 'not released by the ticket''s withdrawal'
          WHEN h.proposal IS NULL OR NOT (h.proposal IN (SELECT proposal FROM main.ticket_proposals WHERE ticket=t.id)
                  OR (h.proposal=t.proposal AND t.proposal IS NOT '' AND NOT EXISTS
                      (SELECT 1 FROM main.ticket_proposals WHERE ticket=t.id)))
            THEN 'not in the ticket''s recorded decisions'
          WHEN h.updated_at IS NULL OR h.updated_at IS NOT t.updated_at OR h.withdrawn_by IS NOT 0 OR h.duplicate_of IS NOT ''
            OR h.declaration_gone_at IS NOT '' OR h.built_at IS NOT ''
            THEN 'withdrawal does not match the ticket''s cancellation'
          WHEN h.state='withdrawn' AND NOT EXISTS
            (SELECT 1 FROM main.rule_body_withdrawals WHERE finding_id=h.finding_id)
            THEN 'no rule-body withdrawal proof'
          ELSE '' END
         FROM main.held_findings h JOIN main.tickets t ON t.id=?1 WHERE h.finding_id=?2",
    )?;
    let mut withdrawn = false;
    for identity in &ids {
        let (state, reason): (String, String) = check
            .query_row([id, identity.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?
            .ok_or_else(|| Refused(format!("unknown held finding {identity}")))?;
        if !reason.is_empty() {
            return Err(Refused(format!("{identity}: {reason}")));
        }
        withdrawn |= state == "withdrawn";
    }
    if !withdrawn {
        return Err(Refused(format!(
            "{id}: no findings prove rule-body withdrawal"
        )));
    }
    if busy {
        return Err(Refused(format!(
            "{id}: cannot restore while its unit has open tickets"
        )));
    }
    Ok(ids)
}

fn restore(db: &Connection, request: &Restore) -> Result<Reply, WriteError> {
    let id = &request.id;
    check_revision(db, request.revision)?;
    for identity in restorable(db, id)? {
        db.execute(
            "UPDATE main.held_findings SET state='filed',build_ticket=?,updated_at=? WHERE finding_id=?",
            [id,&request.recorded_at,&identity],
        )?;
        db.execute(
            "DELETE FROM main.rule_body_withdrawals WHERE finding_id=?",
            [&identity],
        )?;
    }
    db.execute(
        "UPDATE main.tickets SET state='checkpointed',updated_at=? WHERE id=?",
        [&request.recorded_at, id],
    )?;
    Ok(Reply::Applied)
}
