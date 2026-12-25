//! Write held findings under the ledger transaction that checked the site.

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;

use super::publication;
use super::store::Reply;
use super::write_error::WriteError;
use super::write_error::WriteError::Refused;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hold {
    revision:    i64,
    identity:    String,
    ticket:      String,
    anchor:      String,
    path:        String,
    line:        i64,
    text:        String,
    recorded_at: String,
    change:      Judgment,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Judgment {
    TakeOver,
    New {
        rule:      String,
        rule_blob: String,
        kind:      String,
        before:    String,
        after:     String,
    },
}

pub(super) fn hold(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let request: Hold = serde_json::from_str(input)?;
    publication::check_revision(db, request.revision)?;
    let id = &request.identity;
    let ticket = &request.ticket;
    let now = &request.recorded_at;
    if matches!(request.change, Judgment::TakeOver) {
        reopen(db, id)?;
    }
    match request.change {
        Judgment::New {
            rule,
            rule_blob,
            kind,
            before,
            after,
        } => {
            db.execute(
                "INSERT INTO main.held_findings(finding_id,rule,path,line,text,kind,before,after,
                 rule_blob,ticket,state,proposal,created_at,updated_at,anchor_commit)
                 VALUES (?,?,?,?,?,?,?,?,?,?,'unfiled','',?,?,?)",
                params![
                    id,
                    rule,
                    request.path,
                    request.line,
                    request.text,
                    kind,
                    before,
                    after,
                    rule_blob,
                    ticket,
                    now,
                    now,
                    request.anchor
                ],
            )?;
        },
        Judgment::TakeOver if request.anchor.is_empty() => {
            db.execute(
                "UPDATE main.held_findings SET ticket=?,updated_at=?
                 WHERE finding_id=? AND state IN ('unfiled','filed') AND ticket!=?",
                [ticket, now, id, ticket],
            )?;
        },
        Judgment::TakeOver => {
            db.execute(
                "UPDATE main.held_findings SET ticket=?,anchor_commit=?,path=?,line=?,text=?,
                 followed_from='',followed_from_line=0,followed_at='',followed_from_commit='',updated_at=?
                 WHERE finding_id=? AND state IN ('unfiled','filed') AND ticket!=?",
                params![
                    ticket,
                    request.anchor,
                    request.path,
                    request.line,
                    request.text,
                    now,
                    id,
                    ticket
                ],
            )?;
        },
    }
    Ok(Reply::Applied)
}

/// Open a finding again that a later judgment withdrew, or whose declaration was gone.
/// A finding that is withdrawn into a fold or another finding opens when that finding
/// does not exist, was withdrawn for new rule text, or would open too. Every other
/// withdrawal stays, also one for the new rule text of the finding itself. The empty ticket
/// lets `hold` write the new owner and coordinate, also when the same ticket holds it again.
fn reopen(db: &Connection, id: &str) -> Result<(), WriteError> {
    db.execute(
        "UPDATE main.held_findings SET state='unfiled',ticket='',proposal='',build_ticket='',
         moved_from='',built_at='',withdrawn_by=0,declaration_gone_at='',duplicate_of=''
         WHERE finding_id=?1 AND NOT EXISTS(
             WITH RECURSIVE chain(id) AS (
                 VALUES(?1)
                 UNION SELECT h.duplicate_of FROM chain
                     CROSS JOIN main.held_findings h ON h.finding_id=chain.id WHERE h.duplicate_of!=''
             )
             SELECT 1 FROM chain CROSS JOIN main.held_findings h ON h.finding_id=chain.id
             WHERE h.state!='withdrawn'
             OR NOT (h.duplicate_of!='' OR h.declaration_gone_at!=''
                 OR (h.withdrawn_by>0 AND h.proposal='')
                 OR EXISTS(SELECT 1 FROM main.rule_body_withdrawals
                     WHERE finding_id=h.finding_id))
             OR (h.finding_id=?1 AND EXISTS(
                 SELECT 1 FROM main.rule_body_withdrawals WHERE finding_id=?1))
             OR EXISTS(SELECT 1 FROM main.fold_withdrawals
                 WHERE finding_id=h.finding_id AND unfolded_at!=''))",
        [id],
    )?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filing {
    revision:    i64,
    identity:    String,
    proposal:    String,
    recorded_at: String,
}

pub(super) fn file(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let request: Filing = serde_json::from_str(input)?;
    publication::check_revision(db, request.revision)?;
    let id = &request.identity;
    if db.execute(
        "UPDATE main.held_findings SET state='filed',proposal=?,updated_at=?
         WHERE finding_id=? AND state='unfiled'",
        [&request.proposal, &request.recorded_at, id],
    )? != 1
    {
        return Err(Refused(format!("{id}: expected an unfiled finding")));
    }
    Ok(Reply::Applied)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restoration {
    revision:    i64,
    recorded_at: String,
    cells:       Vec<(String, String)>,
    detail:      String,
}

impl Restoration {
    fn apply(&self, db: &Connection, ids: &[String]) -> Result<(), WriteError> {
        publication::check_revision(db, self.revision)?;
        for id in ids {
            if db.execute(
                "UPDATE main.held_findings SET state='unfiled',proposal='',build_ticket='',
                 moved_from='',built_at='',updated_at=? WHERE finding_id=? AND state='waived'",
                [&self.recorded_at, id],
            )? != 1
            {
                return Err(Refused(format!("{id}: expected a waived finding")));
            }
        }
        for (rule, path) in &self.cells {
            db.execute(
                "UPDATE main.judgments SET verdict='held',verdict_detail=?,recorded_at=?
                 WHERE verdict='waived' AND id=(SELECT id FROM main.active_judgments
                 WHERE rule=? AND path=? ORDER BY recorded_at DESC,id DESC LIMIT 1)",
                [&self.detail, &self.recorded_at, rule, path],
            )?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    restore:  Restoration,
    identity: String,
    after:    String,
    person:   String,
}

pub(super) fn replace(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let request: Replacement = serde_json::from_str(input)?;
    let id = &request.identity;
    let provenance: String = db.query_row(
        "SELECT waive_provenance FROM main.held_findings WHERE finding_id=?",
        [id],
        |row| row.get(0),
    )?;
    if matches!(provenance.as_str(), "ledger" | "person")
        || (provenance != "unit" && request.person.trim().is_empty())
    {
        return Err(Refused(format!("{id}: cannot replace this waive")));
    }
    request.restore.apply(db, std::slice::from_ref(id))?;
    db.execute(
        "UPDATE main.held_findings SET after=?,person_read_by='' WHERE finding_id=?",
        [&request.after, id],
    )?;
    if !request.person.is_empty() {
        db.execute(
            "UPDATE main.held_findings SET unwaived_by=? WHERE finding_id=?",
            [&request.person, id],
        )?;
    }
    Ok(Reply::Applied)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Waiver {
    revision:    i64,
    identities:  Vec<String>,
    provenance:  String,
    actor:       String,
    recorded_at: String,
    judgments:   Vec<(i64, String)>,
    detail:      String,
}

pub(super) fn waive(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let request: Waiver = serde_json::from_str(input)?;
    publication::check_revision(db, request.revision)?;
    let actor = &request.actor;
    let provenance = &request.provenance;
    if actor.trim().is_empty() || !matches!(provenance.as_str(), "unit" | "person" | "ledger") {
        return Err(Refused("invalid waive actor".to_owned()));
    }
    for id in request.identities {
        if db.execute(
            "UPDATE main.held_findings SET state='waived',built_at='',waive_provenance=?1,
             waived_by=?2,updated_at=?3 WHERE finding_id=?4 AND state!='withdrawn'
             AND (?1!='unit' OR (ticket=?2 AND state!='waived'))",
            [provenance, actor, &request.recorded_at, &id],
        )? != 1
        {
            return Err(Refused(format!("{id}: cannot waive finding")));
        }
    }
    for (key, time) in request.judgments {
        if db.execute(
            "UPDATE main.judgments SET verdict='waived',verdict_detail=?,recorded_at=?
             WHERE id=? AND verdict='held'",
            params![request.detail, time, key],
        )? != 1
        {
            return Err(Refused(format!("{key}: expected a held judgment")));
        }
    }
    Ok(Reply::Applied)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unwaive {
    restore:    Restoration,
    identities: Vec<String>,
    person:     String,
}

pub(super) fn unwaive(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let request: Unwaive = serde_json::from_str(input)?;
    request.restore.apply(db, &request.identities)?;
    for id in request.identities {
        db.execute(
            "UPDATE main.held_findings SET unwaived_by=? WHERE finding_id=?",
            [&request.person, &id],
        )?;
    }
    Ok(Reply::Applied)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Follow {
    revision:    i64,
    recorded_at: String,
    tip:         String,
    moves:       Vec<Relocation>,
    renames:     Vec<Relocation>,
    removals:    Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Relocation {
    identity:    String,
    path:        String,
    line:        i64,
    from_path:   String,
    from_line:   i64,
    from_commit: String,
}

pub(super) fn follow(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let plan: Follow = serde_json::from_str(input)?;
    publication::check_revision(db, plan.revision)?;
    let now = &plan.recorded_at;
    let tip = &plan.tip;
    for item in plan.moves {
        db.execute(
            "UPDATE main.held_findings SET path=?,line=?,followed_from=?,followed_from_line=?,
            followed_from_commit=?,followed_at=?,updated_at=? WHERE finding_id=?",
            params![
                item.path,
                item.line,
                item.from_path,
                item.from_line,
                item.from_commit,
                tip,
                now,
                item.identity
            ],
        )?;
    }
    for item in plan.renames {
        db.execute("UPDATE main.held_findings SET state='built',person_read_by='',path=?,line=?,
            followed_from=?,followed_from_line=?,followed_from_commit=?,followed_at=?,
            built_at=CASE WHEN built_at='' THEN ? ELSE built_at END,updated_at=? WHERE finding_id=?",
            params![item.path,item.line,item.from_path,item.from_line,item.from_commit,tip,now,now,item.identity])?;
    }
    for id in plan.removals {
        db.execute("UPDATE main.held_findings SET state='withdrawn',declaration_gone_at=?,updated_at=? WHERE finding_id=?", [tip,now,&id])?;
    }
    Ok(Reply::Applied)
}
