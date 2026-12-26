//! Apply the caller's withdrawal and overlap checks at the observed ledger revision.

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;

use super::assignment;
use super::publication;
use super::store::Reply;
use super::write_error::WriteError;
use super::write_error::WriteError::Refused;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Withdrawal {
    revision:    i64,
    recorded_at: String,
    cancelled:   Vec<String>,
    generations: Vec<GenerationInput>,
    withdrawn:   Vec<Finding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerationInput {
    rule:            String,
    generation:      i64,
    current_blob:    String,
    fresh_judgments: Vec<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finding {
    identity: String,
    reason:   Reason,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    RuleBodyChanged(String),
    SupersedingJudgment(i64),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Need {
    revision:    i64,
    identity:    String,
    path:        String,
    recorded_at: String,
    blocked:     bool,
    plan:        Option<String>,
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "withdraw-superseded" => withdraw(db, serde_json::from_str(input)?),
        "finding-need" => need(db, serde_json::from_str(input)?),
        "handoff" => handoff(db, serde_json::from_str(input)?),
        _ => Err(Refused(format!("unknown maintenance action {action}"))),
    }
}

fn withdraw(db: &Connection, request: Withdrawal) -> Result<Reply, WriteError> {
    publication::check_revision(db, request.revision)?;
    let now = &request.recorded_at;
    for id in &request.cancelled {
        assignment::check_publication(db, id)?;
        if db.execute(
            "UPDATE main.tickets SET state='dropped',updated_at=? WHERE id=? AND state IN ('queued','assigned')",
            [now,id],
        )? != 1 {
            return Err(Refused(format!("{id}: cannot cancel this ticket")));
        }
    }
    for id in &request.cancelled {
        db.execute(
            "UPDATE main.held_findings SET build_ticket='',updated_at=? WHERE build_ticket=? AND state='filed'",
            [now,id],
        )?;
    }
    for change in request.generations {
        advance(db, change)?;
    }
    for finding in request.withdrawn {
        let id = &finding.identity;
        let judgment = match &finding.reason {
            Reason::RuleBodyChanged(blob) if !blob.is_empty() => {
                // The ledger accepts the withdrawal only after its record.
                db.execute(
                    "INSERT INTO main.rule_body_withdrawals
                     SELECT finding_id,?2 FROM main.held_findings WHERE finding_id=?1
                     ON CONFLICT(finding_id) DO UPDATE SET rule_blob=excluded.rule_blob",
                    [id, blob],
                )?;
                0
            },
            Reason::SupersedingJudgment(key) if *key > 0 => *key,
            _ => return Err(Refused(format!("{id}: invalid withdrawal evidence"))),
        };
        if db.execute(
            "UPDATE main.held_findings SET state='withdrawn',withdrawn_by=?,build_ticket='',updated_at=?
             WHERE finding_id=? AND state IN ('unfiled','filed') AND (build_ticket='' OR
             EXISTS(SELECT 1 FROM main.tickets WHERE id=build_ticket AND state='dropped'))",
            params![judgment,now,id],
        )? != 1 {
            return Err(Refused(format!("{id}: cannot withdraw this finding")));
        }
    }
    Ok(Reply::Applied)
}

fn advance(db: &Connection, change: GenerationInput) -> Result<(), WriteError> {
    let rule = &change.rule;
    if db.execute(
        "UPDATE main.rule_generations SET generation=generation+1,rule_blob=? WHERE rule=? AND generation=?",
        params![change.current_blob,rule,change.generation],
    )? != 1 {
        return Err(Refused(format!("{rule}: rule generation changed")));
    }
    for key in change.fresh_judgments {
        if db.execute(
            "UPDATE main.judgments SET generation=?1+1 WHERE id=?2 AND rule IN (?3,?3||'#uncovered')
             AND verdict!='removed'",
            params![change.generation,key,rule],
        )? != 1 {
            return Err(Refused(format!("{rule}: invalid fresh judgment {key}")));
        }
    }
    Ok(())
}

fn need(db: &Connection, request: Need) -> Result<Reply, WriteError> {
    publication::check_revision(db, request.revision)?;
    let id = &request.identity;
    let path = &request.path;
    let (ticket, state): (String, Option<String>) = db.query_row(
        "SELECT f.build_ticket,t.state FROM main.held_findings f
         LEFT JOIN main.tickets t ON t.id=f.build_ticket WHERE f.finding_id=?",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if !ticket.is_empty() {
        assignment::check_publication(db, &ticket)?;
    }
    if request.blocked {
        db.execute(
            "DELETE FROM main.finding_needs WHERE finding_id=? AND path=?",
            [id, path],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO main.blocked_finding_needs VALUES (?,?)",
            [id, path],
        )?;
        return Ok(Reply::Applied);
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.finding_needs WHERE finding_id=? AND path=?)",
        [id, path],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(Reply::Matching);
    }
    if matches!(state.as_deref(), Some("assigned" | "checkpointed")) {
        let plan = request
            .plan
            .ok_or_else(|| Refused(format!("{ticket}: missing reservation")))?;
        let value: Value = serde_json::from_str(&plan)?;
        let entry = serde_json::json!([path, "recorded need"]);
        if !value["paths"]
            .as_array()
            .is_some_and(|paths| paths.contains(&entry))
        {
            return Err(Refused(format!("{ticket}: missing need for {path}")));
        }
        assignment::save(db, &ticket, &plan)?;
    }
    db.execute(
        "DELETE FROM main.blocked_finding_needs WHERE finding_id=? AND path=?",
        [id, path],
    )?;
    db.execute(
        "INSERT INTO main.finding_needs VALUES (?,?,?)",
        [id, path, &request.recorded_at],
    )?;
    Ok(Reply::Applied)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Handoff {
    revision:    i64,
    recorded_at: String,
    change:      HandoffChange,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum HandoffChange {
    Add(String),
    Send(String, String),
    Reroute(String, String),
    Merge(String, String),
    BranchPoint(String),
}

fn handoff(db: &Connection, request: Handoff) -> Result<Reply, WriteError> {
    publication::check_revision(db, request.revision)?;
    let now = request.recorded_at;
    let changed = match request.change {
        HandoffChange::Add(checkpoint) => {
            db.execute(
                "INSERT INTO main.handoffs VALUES (?1,'pending','','',?2,?2)
                 ON CONFLICT(checkpoint) DO NOTHING",
                params![checkpoint, now],
            )?;
            return Ok(Reply::Applied);
        },
        HandoffChange::Send(checkpoint, to) => db.execute(
            "UPDATE main.handoffs SET state='sent',sent_to=?1,updated_at=?2
             WHERE checkpoint=?3 AND state='pending' AND ?1<>''",
            params![to, now, checkpoint],
        )?,
        HandoffChange::Reroute(checkpoint, to) => db.execute(
            "UPDATE main.handoffs SET sent_to=?1,updated_at=?2
             WHERE checkpoint=?3 AND state='sent' AND ?1<>''",
            params![to, now, checkpoint],
        )?,
        HandoffChange::Merge(checkpoint, commit) => db.execute(
            "UPDATE main.handoffs SET state='merged',merge_commit=?1,updated_at=?2
             WHERE checkpoint=?3 AND state IN ('pending','sent') AND ?1<>''",
            params![commit, now, checkpoint],
        )?,
        HandoffChange::BranchPoint(branch) => db.execute(
            "INSERT INTO main.reconciliation VALUES (1,?1)
             ON CONFLICT(id) DO UPDATE SET branch_point=excluded.branch_point",
            [branch],
        )?,
    };
    if changed != 1 {
        return Err(Refused("hand-off changed before the write".into()));
    }
    Ok(Reply::Applied)
}
