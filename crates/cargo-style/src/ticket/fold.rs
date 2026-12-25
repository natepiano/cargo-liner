//! Keep the original findings when the decision changes.

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde::Serialize;

use super::publication;
use super::store::Reply;
use super::write_error::WriteError;
use super::write_error::WriteError::Refused;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fold {
    revision:    i64,
    recorded_at: String,
    first:       String,
    identity:    String,
    text:        String,
    before:      String,
    after:       String,
    anchor:      String,
    members:     Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unfold {
    revision:    i64,
    recorded_at: String,
    restored:    Vec<String>,
    withdrawn:   Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    revision:    i64,
    recorded_at: String,
    identity:    String,
    source:      String,
    proposal:    String,
    #[serde(default)]
    qualified:   String,
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "fold" => fold(db, serde_json::from_str(input)?)?,
        "unfold" => unfold(db, serde_json::from_str(input)?)?,
        "move-issue" | "duplicate" => {
            let row: Decision = serde_json::from_str(input)?;
            publication::check_revision(db, row.revision)?;
            let count = if action == "move-issue" {
                db.execute(
                    "UPDATE main.held_findings SET proposal=?1,moved_from=?2,updated_at=?3
                    WHERE finding_id=?4 AND state='filed' AND proposal=?2",
                    [&row.proposal, &row.source, &row.recorded_at, &row.identity],
                )?
            } else {
                db.execute("UPDATE main.held_findings SET state='withdrawn',built_at='',duplicate_of=?1,
                    withdrawn_by=0,proposal=?2,moved_from=CASE WHEN ?2=proposal THEN moved_from ELSE ?3 END,
                    updated_at=?4 WHERE finding_id=?5 AND state IN ('filed','built') AND proposal=?3",
                    [&row.qualified,&row.proposal,&row.source,&row.recorded_at,&row.identity])?
            };
            if count != 1 {
                return Err(Refused(format!("{}: decision changed", row.identity)));
            }
        },
        _ => return Err(Refused(format!("unknown fold action {action}"))),
    }
    Ok(Reply::Applied)
}

fn fold(db: &Connection, plan: Fold) -> Result<(), WriteError> {
    publication::check_revision(db, plan.revision)?;
    db.execute("INSERT INTO main.held_findings(finding_id,rule,path,line,text,kind,before,after,rule_blob,ticket,state,
        proposal,created_at,updated_at,anchor_commit)
        SELECT ?1,rule,path,1,?2,'restructure',?3,?4,rule_blob,ticket,state,
        CASE WHEN state='filed' THEN proposal ELSE '' END,?5,?5,?6
        FROM main.held_findings WHERE finding_id=?7 ON CONFLICT(finding_id) DO NOTHING",
        params![plan.identity,plan.text,plan.before,plan.after,plan.recorded_at,plan.anchor,plan.first])?;
    for member in plan.members {
        if member != plan.identity {
            db.execute("UPDATE main.held_findings SET state='withdrawn',duplicate_of=?,built_at='',updated_at=?
                WHERE finding_id=?", [&plan.identity,&plan.recorded_at,&member])?;
        }
    }
    Ok(())
}

fn unfold(db: &Connection, plan: Unfold) -> Result<(), WriteError> {
    publication::check_revision(db, plan.revision)?;
    for id in &plan.restored {
        restore(db, id, &plan.recorded_at)?;
    }
    for id in &plan.withdrawn {
        db.execute(
            "UPDATE main.held_findings SET state='withdrawn',updated_at=? WHERE finding_id=?",
            [&plan.recorded_at, id],
        )?;
    }
    for id in plan.withdrawn {
        db.execute(
            "INSERT OR REPLACE INTO main.fold_withdrawals VALUES (?,?)",
            [&id, &plan.recorded_at],
        )?;
    }
    Ok(())
}

/// Make one member of a fold live again. A filed finding returns to its decision.
pub(super) fn restore(db: &Connection, id: &str, now: &str) -> Result<(), WriteError> {
    db.execute(
        "UPDATE main.held_findings SET state=CASE WHEN proposal='' THEN 'unfiled' ELSE 'filed' END,
         duplicate_of='',updated_at=? WHERE finding_id=?",
        [now, id],
    )?;
    Ok(())
}

/// Read the whole group on the writer connection so it includes a new hold.
#[derive(Deserialize, Serialize)]
pub(super) struct Member {
    pub(super) rule:        String,
    pub(super) path:        String,
    pub(super) id:          String,
    pub(super) description: String,
    pub(super) filed:       bool,
    pub(super) pin:         String,
    pub(super) anchor:      String,
}

pub(super) fn members(db: &Connection, id: Option<&str>) -> rusqlite::Result<Vec<Member>> {
    let mut statement = db.prepare(
        "SELECT rule,path,finding_id,text||char(10)||after,state,rule_blob,anchor_commit
        FROM held_findings WHERE state IN ('unfiled','filed') AND build_ticket='' AND path LIKE '%_tests.rs'
        AND (?1 IS NULL OR (rule,path) IN (SELECT rule,path FROM held_findings WHERE finding_id=?1 AND build_ticket='' AND substr(path,-9)='_tests.rs'))
        ORDER BY created_at,finding_id")?;
    statement
        .query_map([id], |row| {
            Ok(Member {
                rule:        row.get(0)?,
                path:        row.get(1)?,
                id:          row.get(2)?,
                description: row.get(3)?,
                filed:       row.get::<_, String>(4)? == "filed",
                pin:         row.get(5)?,
                anchor:      row.get(6)?,
            })
        })?
        .collect()
}

pub(super) fn available(db: &Connection, identity: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT NOT EXISTS(SELECT 1 FROM held_findings WHERE finding_id=? AND state NOT IN ('unfiled','filed'))",
                 [identity], |row| row.get(0))
}
