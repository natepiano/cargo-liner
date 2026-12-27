//! Write held findings under the ledger transaction that checked the site.

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Map;
use serde_json::Value;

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
    fn reopen(&self, db: &Connection, id: &str) -> Result<(), WriteError> {
        if db.execute(
            "UPDATE main.held_findings SET state='unfiled',proposal='',build_ticket='',
             moved_from='',built_at='',updated_at=? WHERE finding_id=? AND state='waived'",
            [self.recorded_at.as_str(), id],
        )? != 1
        {
            return Err(Refused(format!("{id}: expected a waived finding")));
        }
        Ok(())
    }

    fn record_correction(
        &self,
        db: &Connection,
        id: &str,
        rule: &str,
        cell: &str,
        waived: bool,
        note: &str,
    ) -> Result<(), WriteError> {
        let action = if waived {
            newest_waive(db, rule, cell)?
        } else {
            CellRestoration::KeepVerdict
        };
        let judgment = match action {
            CellRestoration::ReturnToHeld(key) => key,
            CellRestoration::KeepVerdict => history_judgment(db, id, cell)?,
        };
        if !waived {
            let owner = db
                .query_row(
                    "SELECT t.id FROM main.judgments j JOIN main.tickets t ON t.id=j.ticket
                     WHERE j.id=? AND t.state NOT IN ('merged','dropped')",
                    [judgment],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(ticket) = owner {
                return Err(Refused(format!(
                    "{id}: ticket {ticket} can still change the judgment"
                )));
            }
        }
        let mut detail = judgment_detail(db, judgment)?;
        if waived {
            self.reopen(db, id)?;
        }
        if matches!(action, CellRestoration::ReturnToHeld(_)) {
            append_line(&mut detail, &self.detail);
            append_line(&mut detail, note);
            self.restore_cell(db, judgment, &detail)?;
        } else {
            append_line(&mut detail, note);
            db.execute(
                "UPDATE main.judgments SET verdict_detail=? WHERE id=?",
                params![detail, judgment],
            )?;
        }
        Ok(())
    }

    fn restore_cell(&self, db: &Connection, judgment: i64, detail: &str) -> Result<(), WriteError> {
        db.execute(
            "UPDATE main.judgments SET verdict='held',verdict_detail=?,recorded_at=? WHERE id=?",
            params![detail, self.recorded_at, judgment],
        )?;
        open_held_cell(db, judgment, VerdictBefore::Other, &self.recorded_at)?;
        Ok(())
    }
}

const CORRECTION_PREFIX: &str = "corrected finding ";

fn is_correction(line: &str) -> bool {
    let rest = line.strip_prefix(CORRECTION_PREFIX).unwrap_or_default();
    let mut parts = rest.splitn(4, ' ');
    let (Some(id), Some("at"), Some(time), Some(json)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let Ok(fields) = serde_json::from_str::<Map<String, Value>>(json) else {
        return false;
    };
    !id.is_empty()
        && !time.is_empty()
        && !fields.is_empty()
        && fields.iter().all(|(key, value)| {
            matches!(key.as_str(), "text" | "before" | "after") && value.is_string()
        })
}

fn judgment_detail(db: &Connection, judgment: i64) -> Result<String, WriteError> {
    let query = "SELECT verdict_detail FROM main.judgments WHERE id=?";
    db.query_row(query, [judgment], |row| row.get(0))
        .optional()?
        .ok_or_else(|| Refused(format!("{judgment}: expected a held judgment")))
}

pub(super) fn with_corrections(detail: &str, previous: &str) -> String {
    let mut result = detail.to_owned();
    for line in previous.lines().filter(|line| is_correction(line)) {
        append_line(&mut result, line);
    }
    result
}

fn append_line(detail: &mut String, line: &str) {
    if !detail.is_empty() && !detail.ends_with('\n') {
        detail.push('\n');
    }
    detail.push_str(line);
}

enum CellRestoration {
    ReturnToHeld(i64),
    KeepVerdict,
}

/// Only the newest active judgment can return to held.
fn newest_waive(db: &Connection, rule: &str, path: &str) -> rusqlite::Result<CellRestoration> {
    db.query_row(
        "SELECT id FROM main.judgments WHERE verdict='waived' AND id=(
         SELECT id FROM main.active_judgments WHERE rule=? AND path=?
         ORDER BY recorded_at DESC,id DESC LIMIT 1)",
        [rule, path],
        |row| row.get(0).map(CellRestoration::ReturnToHeld),
    )
    .optional()
    .map(|result| result.unwrap_or(CellRestoration::KeepVerdict))
}

fn split_span(text: &str) -> Vec<&str> {
    text.split_terminator([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
    .collect()
}

pub(super) fn check_change(
    rule: &str,
    line: i64,
    kind: &str,
    before: &str,
    after: &str,
) -> Result<(), WriteError> {
    if !matches!(kind, "rename" | "type" | "restructure") || line < 1 {
        return Err(Refused(
            "held finding requires a valid kind and positive line".into(),
        ));
    }
    let before = before.replace("\r\n", "\n");
    let after = after.replace("\r\n", "\n");
    let span = split_span(&before);
    let proposed = split_span(&after);
    if !span.is_empty()
        && proposed.len() > span.len()
        && proposed.windows(span.len()).any(|window| window == span)
    {
        return Err(Refused(format!(
            "{rule}: after text must replace the whole before span, not keep it with added lines"
        )));
    }
    Ok(())
}

pub(super) fn live_build(db: &Connection, ticket: &str) -> Result<bool, WriteError> {
    if ticket.is_empty() {
        return Ok(false);
    }
    db.query_row(
        "SELECT state NOT IN ('merged','dropped') FROM tickets WHERE id=?",
        [ticket],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Refused(format!("unknown ticket {ticket}")))
}

pub(super) fn refuse_build(db: &Connection, id: &str, ticket: &str) -> Result<(), WriteError> {
    if live_build(db, ticket)? {
        return Err(Refused(format!(
            "{id}: build ticket {ticket} still holds the finding"
        )));
    }
    Ok(())
}

pub(super) fn check_open_replacement(
    db: &Connection,
    id: &str,
    state: &str,
    build: &str,
    has_person: bool,
) -> Result<(), WriteError> {
    if !matches!(state, "unfiled" | "filed") {
        return Err(Refused(format!("{id}: cannot replace a {state} finding")));
    }
    if has_person {
        return Err(Refused(format!(
            "{id}: cannot replace an open finding with --person"
        )));
    }
    refuse_build(db, id, build)
}

#[derive(Default, Deserialize)]
#[serde(from = "String")]
enum FieldChange {
    #[default]
    Keep,
    Set(String),
}

impl From<String> for FieldChange {
    fn from(value: String) -> Self { Self::Set(value) }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    restore:  Restoration,
    identity: String,
    #[serde(default)]
    text:     FieldChange,
    #[serde(default)]
    before:   FieldChange,
    #[serde(default)]
    after:    FieldChange,
    person:   String,
}

/// Prefer the judging ticket even if the finding moved or the rule generation changed.
fn history_judgment(db: &Connection, id: &str, cell: &str) -> Result<i64, WriteError> {
    db.query_row(
        "SELECT coalesce(
             (SELECT j.id FROM main.judgments j WHERE j.ticket=h.ticket AND j.rule=h.rule
              AND j.path IN (h.path, nullif(h.followed_from,''))
              ORDER BY j.recorded_at DESC,j.id DESC LIMIT 1),
             (SELECT j.id FROM main.judgments j WHERE j.ticket=h.ticket AND j.rule=h.rule
              AND h.ticket!=?3 ORDER BY j.recorded_at DESC,j.id DESC LIMIT 1),
             (SELECT j.id FROM main.active_judgments j WHERE j.rule=h.rule AND j.path=?2
              ORDER BY j.recorded_at DESC,j.id DESC LIMIT 1))
         FROM main.held_findings h WHERE h.finding_id=?1",
        [id, cell, NO_TICKET],
        |row| row.get::<_, Option<i64>>(0),
    )?
    .ok_or_else(|| Refused(format!("{id}: no judgment for the correction")))
}

pub(super) fn is_fold(text: &str) -> bool { text.starts_with("Move the whole file ") }

fn check_duplicate(db: &Connection, id: &str) -> Result<(), WriteError> {
    let duplicate = db
        .query_row(
            "SELECT finding_id FROM main.held_findings WHERE duplicate_of=?1
             AND finding_id!=?1 AND state='withdrawn' ORDER BY finding_id LIMIT 1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if let Some(other) = duplicate {
        return Err(Refused(format!(
            "{id}: finding {other} is withdrawn as its duplicate"
        )));
    }
    Ok(())
}

fn changed_fields(
    id: &str,
    fields: [(&str, FieldChange, &mut String); 3],
) -> Result<Map<String, Value>, WriteError> {
    let mut old = serde_json::Map::new();
    let mut supplied = false;
    for (name, change, current) in fields {
        if let FieldChange::Set(value) = change {
            supplied = true;
            if *current != value {
                let previous = std::mem::replace(current, value);
                let _ = old.insert(name.to_owned(), Value::String(previous));
            }
        }
    }
    if !supplied {
        return Err(Refused(format!("{id}: expected text, before or after")));
    }
    if old.is_empty() {
        return Err(Refused(format!("{id}: the finding already has this text")));
    }
    Ok(old)
}

pub(super) fn replace(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let request: Replacement = serde_json::from_str(input)?;
    let id = &request.identity;
    let restore = &request.restore;
    let (state, build, provenance, rule, line, kind, mut text, mut before, mut after) = db
        .query_row(
            "SELECT state,build_ticket,waive_provenance,rule,line,kind,text,before,after
             FROM main.held_findings WHERE finding_id=?",
            [id],
            |row| {
                let field = |i: usize| row.get::<_, String>(i);
                Ok((
                    field(0)?,
                    field(1)?,
                    field(2)?,
                    field(3)?,
                    row.get(4)?,
                    field(5)?,
                    field(6)?,
                    field(7)?,
                    field(8)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| Refused(format!("unknown held finding {id}")))?;
    let waived = state == "waived";
    if waived {
        if matches!(provenance.as_str(), "ledger" | "person")
            || (provenance != "unit" && request.person.trim().is_empty())
        {
            return Err(Refused(format!("{id}: cannot replace this waive")));
        }
    } else {
        check_open_replacement(db, id, &state, &build, !request.person.is_empty())?;
    }
    publication::check_revision(db, restore.revision)?;
    let [(cell_rule, cell)] = restore.cells.as_slice() else {
        return Err(Refused(format!("{id}: expected one finding cell")));
    };
    if cell_rule != &rule {
        return Err(Refused(format!("{id}: expected rule {rule}")));
    }
    let folded = is_fold(&text);
    let old = changed_fields(
        id,
        [
            ("text", request.text, &mut text),
            ("before", request.before, &mut before),
            ("after", request.after, &mut after),
        ],
    )?;
    check_change(&rule, line, &kind, &before, &after)?;
    if folded && old.contains_key("text") {
        return Err(Refused(format!("{id}: the text names the folded findings")));
    }
    if !folded && is_fold(&text) {
        return Err(Refused(format!("{id}: a correction cannot make a fold")));
    }
    let names_changed = old.contains_key("before") || old.contains_key("after");
    if names_changed && !folded {
        check_duplicate(db, id)?;
    }
    let note = format!(
        "{CORRECTION_PREFIX}{id} at {} {}",
        restore.recorded_at,
        serde_json::to_string(&old)?
    );
    restore.record_correction(db, id, &rule, cell, waived, &note)?;
    if names_changed {
        db.execute(
            "DELETE FROM main.rename_dispositions WHERE finding_id=?",
            [id],
        )?;
    }
    db.execute(
        "UPDATE main.held_findings SET text=?,before=?,after=?,person_read_by=''
         WHERE finding_id=?",
        params![text, before, after, id],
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
        let detail = with_corrections(&request.detail, &judgment_detail(db, key)?);
        if db.execute(
            "UPDATE main.judgments SET verdict='waived',verdict_detail=?,recorded_at=?
             WHERE id=? AND verdict='held'",
            params![detail, time, key],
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
    let restore = &request.restore;
    publication::check_revision(db, restore.revision)?;
    for id in &request.identities {
        restore.reopen(db, id)?;
    }
    for (rule, path) in &restore.cells {
        if let CellRestoration::ReturnToHeld(judgment) = newest_waive(db, rule, path)? {
            let detail = with_corrections(&restore.detail, &judgment_detail(db, judgment)?);
            restore.restore_cell(db, judgment, &detail)?;
        }
    }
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
