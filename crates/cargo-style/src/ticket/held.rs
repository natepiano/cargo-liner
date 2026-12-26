//! Write held findings under the ledger transaction that checked the site.

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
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
        check_open(db, id)?;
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

/// Refuse a hold on a finding that stays withdrawn, and name the recorded reason.
fn check_open(db: &Connection, id: &str) -> Result<(), WriteError> {
    let refusal: String = db
        .query_row(
            "SELECT CASE WHEN state!='withdrawn' THEN ''
              WHEN EXISTS(SELECT 1 FROM main.rule_body_withdrawals WHERE finding_id=h.finding_id)
                THEN 'the finding stays withdrawn: its rule text changed'
              WHEN EXISTS(SELECT 1 FROM main.fold_withdrawals WHERE finding_id=h.finding_id)
                THEN 'the finding stays withdrawn: its members are separate again'
              WHEN duplicate_of!=''
                THEN 'the finding stays withdrawn: it is equal to finding '||duplicate_of
              WHEN withdrawn_by>0
                THEN 'the finding stays withdrawn: judgment '||withdrawn_by||' closed its decision'
                  ||coalesce('; after the ticket merges, correct-clean-to-held --ticket '||j.ticket
                    ||' --rule '||j.rule||' --path '||j.path||' can open it','')
              ELSE 'the finding stays withdrawn: the ledger has no reason for it' END
             FROM main.held_findings h
             LEFT JOIN main.judgments j ON j.id=h.withdrawn_by AND j.verdict='clean'
                 AND j.ticket!=?2
             WHERE finding_id=?1",
            [id, NO_TICKET],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_else(|| "unknown held finding".into());
    if !refusal.is_empty() {
        return Err(Refused(format!("{id}: {refusal}")));
    }
    Ok(())
}

/// The withdrawn finding `h` has a recorded reason that is not a judgment.
const SECOND_REASON: &str = "(h.duplicate_of!='' OR h.declaration_gone_at!=''
    OR EXISTS(SELECT 1 FROM main.rule_body_withdrawals WHERE finding_id=h.finding_id)
    OR EXISTS(SELECT 1 FROM main.fold_withdrawals WHERE finding_id=h.finding_id))";

/// The ticket name of a judgment without a ticket. Unrelated judgments share it.
const NO_TICKET: &str = "outside";

/// What a judgment said before the write that says held.
#[derive(Clone, Copy)]
pub(super) enum VerdictBefore {
    /// The judgment said held already, so its old findings stay withdrawn.
    Held,
    /// The judgment had another verdict or did not exist, so the write changes it to held.
    Other,
}

impl VerdictBefore {
    pub(super) fn of(stored: Option<&str>) -> Self {
        match stored {
            Some("held") => Self::Held,
            _ => Self::Other,
        }
    }
}

/// Select the judgments whose findings open when this judgment says held for its cell.
/// These are the judgment itself and each clean or waived judgment of its ticket for the cell.
/// A fixed or exception judgment stays correct. A judgment that said held before the write,
/// also this one, keeps its old findings withdrawn.
fn answered_by_held(
    db: &Connection,
    judgment: i64,
    before: VerdictBefore,
) -> Result<Vec<i64>, WriteError> {
    let judgments = db
        .prepare(
            "SELECT e.id FROM main.judgments j CROSS JOIN main.judgments e
             ON e.ticket=j.ticket AND e.rule=j.rule AND e.path=j.path
             WHERE j.id=?1
             AND ((e.id=j.id AND ?2) OR (e.verdict IN ('clean','waived') AND j.ticket!=?3))",
        )?
        .query_map(
            params![judgment, matches!(before, VerdictBefore::Other), NO_TICKET],
            |row| row.get(0),
        )?
        .collect::<Result<_, _>>()?;
    Ok(judgments)
}

/// Select each finding that opens when this judgment says held for its cell.
/// A finding with a second recorded reason stays withdrawn.
pub(super) fn opened_by_held(
    db: &Connection,
    judgment: i64,
    before: VerdictBefore,
) -> Result<Vec<String>, WriteError> {
    let mut select = db.prepare(&format!(
        "SELECT h.finding_id FROM main.held_findings h WHERE h.withdrawn_by=?
         AND h.withdrawn_by>0 AND h.state='withdrawn' AND NOT {SECOND_REASON}"
    ))?;
    let mut findings: Vec<String> = Vec::new();
    for answered in answered_by_held(db, judgment, before)? {
        for finding in select.query_map([answered], |row| row.get(0))? {
            findings.push(finding?);
        }
    }
    findings.sort_unstable();
    Ok(findings)
}

/// Open the findings of a judgment that changed to held, and return the findings that opened.
pub(super) fn open_held_cell(
    db: &Connection,
    judgment: i64,
    before: VerdictBefore,
    now: &str,
) -> Result<Vec<String>, WriteError> {
    let opened = opened_by_held(db, judgment, before)?;
    for answered in answered_by_held(db, judgment, before)? {
        open_withdrawn_by(db, answered, now)?;
    }
    Ok(opened)
}

/// Open each finding that this judgment withdrew.
/// A finding with a second recorded reason stays withdrawn for that reason.
pub(super) fn open_withdrawn_by(
    db: &Connection,
    judgment: i64,
    now: &str,
) -> Result<(), WriteError> {
    db.execute(
        &format!(
            "UPDATE main.held_findings AS h SET withdrawn_by=0,updated_at=?2,state=CASE
                 WHEN {SECOND_REASON} THEN state
                 WHEN proposal='' THEN 'unfiled' ELSE 'filed' END
             WHERE withdrawn_by=?1 AND withdrawn_by>0 AND state='withdrawn'"
        ),
        params![judgment, now],
    )?;
    Ok(())
}

/// Open the findings for which the new verdict of this judgment is no reason for a withdrawal.
pub(super) fn follow_verdict(
    db: &Connection,
    judgment: i64,
    verdict: &str,
    before: VerdictBefore,
    now: &str,
) -> Result<(), WriteError> {
    match verdict {
        "held" => open_held_cell(db, judgment, before, now).map(drop),
        "removed" => open_withdrawn_by(db, judgment, now),
        _ => Ok(()),
    }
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
            let changed = db
                .query_row(
                    "UPDATE main.judgments SET verdict='held',verdict_detail=?,recorded_at=?
                     WHERE verdict='waived' AND id=(SELECT id FROM main.active_judgments
                     WHERE rule=? AND path=? ORDER BY recorded_at DESC,id DESC LIMIT 1)
                     RETURNING id",
                    [&self.detail, &self.recorded_at, rule, path],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(judgment) = changed {
                open_held_cell(db, judgment, VerdictBefore::Other, &self.recorded_at)?;
            }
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
