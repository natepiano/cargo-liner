//! Choose a finding from the rows visible to the ticket writer.

use std::collections::HashMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::build_marks::Marks;
use super::store::WriteError;
use super::store::WriteError::Refused;

pub(super) fn decide(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        "decide-finding-recheck" => {
            let mut query = db.prepare(
                "SELECT h.finding_id FROM main.held_findings h JOIN main.tickets t ON t.id=h.build_ticket
                 WHERE h.state='filed' AND t.state='merged' AND t.kind='proposal' ORDER BY h.finding_id",
            )?;
            let ids = query
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(ids))
        },
        "decide-finding-marks" => {
            let [marks]: [Marks; 1] = serde_json::from_str(input)?;
            let effects = marks
                .effects(db)
                .map_err(|error| Refused(error.to_string()))?;
            Ok(json!({"effects":effects}))
        },
        "decide-finding-open-build" => {
            let [id, ticket]: [String; 2] = serde_json::from_str(input)?;
            refuse_build(db, &id, &ticket)?;
            Ok(Value::Null)
        },
        "decide-finding-links" => {
            let [id, ticket]: [String; 2] = serde_json::from_str(input)?;
            let mut query = db.prepare("SELECT id,state,checkpoint FROM main.tickets
                WHERE id=? OR EXISTS(SELECT 1 FROM json_each(finding_ids) WHERE value=?) ORDER BY id")?;
            let links = query
                .query_map([ticket, id], |row| {
                    Ok([row.get::<_, String>(0)?, row.get(1)?, row.get(2)?])
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(links))
        },
        "decide-finding-origin" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            let origin = db
                .query_row(
                    "SELECT checkpoint,base FROM main.tickets WHERE id=?",
                    [id],
                    |row| Ok([row.get::<_, String>(0)?, row.get(1)?]),
                )
                .optional()?;
            Ok(json!(origin))
        },
        "decide-finding-build" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            held_rows(db, HeldSelection::Build(id))
        },
        "decide-finding-row" => {
            let [id]: [String; 1] = serde_json::from_str(input)?;
            held_rows(db, HeldSelection::Identity(id))
        },
        "decide-finding-hold" => hold(db, input),
        "decide-finding-decline-cells" => decline_cells(db, input),
        "decide-finding-newest" => newest(db, input),
        "decide-finding-decline" => decline(db, input),
        "decide-finding-replace"
        | "decide-finding-waive"
        | "decide-finding-unwaive"
        | "decide-finding-release" => waiver(db, action, input),
        "decide-finding-inputs" => holding_inputs(db, input),
        "decide-finding-cell" => cell(db, input),
        "decide-finding-paths" | "decide-finding-builds" | "decide-finding-proposal" => {
            proposals(db, action, input)
        },
        "decide-finding-file"
        | "decide-finding-retained"
        | "decide-finding-move"
        | "decide-finding-duplicate" => filing(db, action, input),
        "decide-finding-unfold" => {
            super::unfold::plan(db).map_err(|error| Refused(error.to_string()))
        },
        _ => Err(Refused("unknown finding decision".into())),
    }
}

fn hold(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (ids, rule, path, line, text, blob, change): (
        [String; 2],
        String,
        String,
        i64,
        String,
        String,
        [String; 3],
    ) = serde_json::from_str(input)?;
    let [kind, before, after] = change;
    let mut free = Vec::new();
    let mut query = db.prepare(
        "SELECT kind=? AND before=? AND after=?,state='withdrawn' AND EXISTS(
 SELECT 1 FROM rule_body_withdrawals w WHERE w.finding_id=h.finding_id)
 FROM held_findings h WHERE finding_id=?",
    )?;
    for id in &ids {
        match query
            .query_row([&kind, &before, &after, id], |r| {
                Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?))
            })
            .optional()?
        {
            Some((true, true)) => return Ok(json!(["replacement", id])),
            Some((true, false)) => return Ok(json!(["take_over", id])),
            Some((false, _)) => {},
            None => free.push(id),
        }
    }
    let followed=db.query_row("SELECT finding_id FROM held_findings WHERE rule=? AND path=? AND text=? AND kind=? AND before=? AND after=? AND rule_blob=? AND followed_at!='' AND state IN ('unfiled','filed') ORDER BY abs(line-?),finding_id LIMIT 1",params![rule,path,text,kind,before,after,blob,line],|r|r.get::<_,String>(0)).optional()?;
    if let Some(id) = followed {
        return Ok(json!(["take_over", id]));
    }
    let first = free.first().ok_or_else(|| {
        Refused(format!(
            "{rule}: other changes hold both finding ids of {path}:{line}"
        ))
    })?;
    Ok(json!(["new", first]))
}

fn cell(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (rule, path, crates, open): (String, String, Option<Vec<String>>, bool) =
        serde_json::from_str(input)?;
    let mut q=db.prepare("SELECT finding_id,path,state FROM held_findings WHERE rule=? AND (NOT ? OR state IN ('unfiled','filed')) ORDER BY created_at,finding_id")?;
    let mut rows = q.query(params![rule, open])?;
    let mut selected = Vec::new();
    while let Some(row) = rows.next()? {
        let site: String = row.get(1)?;
        if owner(&site, crates.as_deref()) == path {
            selected.push([row.get::<_, String>(0)?, row.get::<_, String>(2)?]);
        }
    }
    Ok(json!(selected))
}

pub(super) enum HeldSelection {
    Identity(String),
    Build(String),
    Proposal(String),
    Reservation(Vec<String>),
}

// Keep the projection in HeldFindingRow order.
pub(super) fn held_rows(db: &Connection, selection: HeldSelection) -> Result<Value, WriteError> {
    let (filter, key) = match selection {
        HeldSelection::Build(id) => (
            "WHERE h.build_ticket=? AND h.state='filed' ORDER BY h.finding_id",
            id,
        ),
        HeldSelection::Identity(id) => ("WHERE h.finding_id=?", id),
        HeldSelection::Proposal(path) => (
            "WHERE h.proposal=? ORDER BY h.created_at,h.finding_id",
            path,
        ),
        HeldSelection::Reservation(ids) => (
            "JOIN json_each(?) j ON h.finding_id=j.value ORDER BY j.key",
            serde_json::to_string(&ids)?,
        ),
    };
    let mut query = db.prepare(&format!("SELECT json_array(h.finding_id,h.rule,h.path,h.line,h.text,h.kind,h.before,h.after,h.rule_blob,h.ticket,h.state,h.proposal,
 h.build_ticket,h.withdrawn_by,h.person_read_by,h.duplicate_of,h.unwaived_by,h.followed_from,h.followed_from_line,h.followed_at,h.declaration_gone_at,h.waive_provenance,h.waived_by,
 coalesce(w.rule_blob,''),coalesce(r.name,''),coalesce(r.line,0),coalesce(r.text,''),coalesce(r.kind,''),coalesce(r.reason,''),coalesce(t.state,''),w.finding_id IS NOT NULL,coalesce(u.unfolded_at,''))
 FROM held_findings h LEFT JOIN rule_body_withdrawals w ON w.finding_id=h.finding_id LEFT JOIN fold_withdrawals u ON u.finding_id=h.finding_id
 LEFT JOIN rename_dispositions r ON r.finding_id=h.finding_id LEFT JOIN tickets t ON t.id=h.ticket {filter}"))?;
    let mut rows = query.query([key])?;
    let mut findings = Vec::new();
    while let Some(row) = rows.next()? {
        findings.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
    }
    Ok(Value::Array(findings))
}

fn proposals(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    if action == "decide-finding-proposal" {
        let [path]: [String; 1] = serde_json::from_str(input)?;
        return held_rows(db, HeldSelection::Proposal(path));
    }
    let sql = if action == "decide-finding-paths" {
        "SELECT DISTINCT proposal FROM held_findings WHERE proposal<>'' ORDER BY proposal"
    } else {
        "SELECT h.finding_id FROM held_findings h JOIN tickets t ON t.id=h.build_ticket WHERE h.state='filed' AND t.state NOT IN ('merged','dropped')"
    };
    let mut q = db.prepare(sql)?;
    Ok(json!(
        q.query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    ))
}

fn filing(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    let args: Vec<String> = serde_json::from_str(input)?;
    let Some(id) = args.first() else {
        return Err(Refused("missing finding".into()));
    };
    let (state,proposal,from,duplicate,build)=db.query_row("SELECT state,proposal,moved_from,
 CASE WHEN NOT EXISTS(SELECT 1 FROM rule_body_withdrawals WHERE finding_id=h.finding_id)
 AND NOT EXISTS(SELECT 1 FROM fold_withdrawals WHERE finding_id=h.finding_id AND unfolded_at!='') THEN duplicate_of ELSE '' END,build_ticket
 FROM held_findings h WHERE finding_id=?",[id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).optional()?.ok_or_else(||Refused(format!("unknown held finding {id}")))?;
    match (action, args.as_slice()) {
        ("decide-finding-retained", [_]) => {
            if state == "withdrawn" && !duplicate.is_empty() {
                let text = db
                    .query_row(
                        "SELECT text FROM held_findings WHERE finding_id=?",
                        [&duplicate],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .ok_or_else(|| Refused(format!("unknown held finding {duplicate}")))?;
                if text.starts_with("Move the whole file ") {
                    return Ok(Value::String(duplicate));
                }
            }
            Ok(Value::String(id.clone()))
        },
        ("decide-finding-file", [_, target]) => match state.as_str() {
            "filed" if &proposal == target => Ok(Value::Bool(false)),
            "unfiled" => Ok(Value::Bool(true)),
            _ => Err(Refused(format!(
                "{id}: cannot file finding in state {state}"
            ))),
        },
        ("decide-finding-move", [_, source, target]) => {
            if &from == source {
                if &proposal != target {
                    return Err(Refused(format!(
                        "{id}: moved from {source} to {proposal}, not {target}"
                    )));
                }
                return Ok(Value::Bool(false));
            }
            if state != "filed" || &proposal != source {
                return Err(Refused(format!("{id}: finding is not filed to {source}")));
            }
            if live_build(db, &build)? {
                return Err(Refused(format!("{id}: live build ticket {build}")));
            }
            Ok(Value::Bool(true))
        },
        ("decide-finding-duplicate", [_, target, qualified]) => {
            if state == "withdrawn"
                && &proposal == target
                && !duplicate.is_empty()
                && &duplicate == qualified
            {
                return Ok(Value::Null);
            }
            if !matches!(state.as_str(), "filed" | "built") {
                return Err(Refused(format!(
                    "{id}: cannot withdraw a {state} finding as a duplicate"
                )));
            }
            refuse_build(db, id, &build)?;
            Ok(Value::String(proposal))
        },
        _ => Err(Refused("invalid filing request".into())),
    }
}

fn live_build(db: &Connection, ticket: &str) -> Result<bool, WriteError> {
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
fn refuse_build(db: &Connection, id: &str, ticket: &str) -> Result<(), WriteError> {
    if live_build(db, ticket)? {
        return Err(Refused(format!(
            "{id}: build ticket {ticket} still holds the finding"
        )));
    }
    Ok(())
}

const NEWEST: &str = r#"SELECT json_array(id,rule,path,"commit",ticket,worker,rule_blob,input_scope,input_fingerprint,declared_scope,read_files,
 (SELECT id FROM active_judgments WHERE rule=?1 AND path=?2 ORDER BY recorded_at DESC,id DESC LIMIT 1))
 FROM active_judgments WHERE rule=?1 AND path=?2 AND verdict='held' ORDER BY recorded_at DESC,id DESC LIMIT 1"#;

fn newest(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let cell: [String; 2] = serde_json::from_str(input)?;
    let row = db
        .query_row(NEWEST, cell, |r| r.get::<_, String>(0))
        .optional()?;
    Ok(serde_json::from_str(row.as_deref().unwrap_or("null"))?)
}

fn decline_cells(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let [cells]: [Vec<[String; 2]>; 1] = serde_json::from_str(input)?;
    let mut query = db.prepare(NEWEST)?;
    let mut answers = Vec::with_capacity(cells.len());
    for cell in cells {
        let row = query
            .query_row(cell, |r| r.get::<_, String>(0))
            .optional()?;
        answers.push(serde_json::from_str(row.as_deref().unwrap_or("null"))?);
    }
    Ok(Value::Array(answers))
}

fn decline(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let [ids]: [Vec<String>; 1] = serde_json::from_str(input)?;
    let mut query = db.prepare(
        "WITH chosen AS (SELECT value AS id,key AS position FROM json_each(?1))
         SELECT finding_id,rule,path,rule_blob,state,position FROM held_findings
         JOIN chosen ON finding_id=chosen.id ORDER BY position",
    )?;
    let encoded = serde_json::to_string(&ids)?;
    let mut rows = query.query([&encoded])?;
    let mut newest = db.prepare(NEWEST)?;
    let mut findings = Vec::new();
    let mut judgments = Vec::new();
    let mut cells = HashMap::<_, usize>::new();
    while let Some(row) = rows.next()? {
        let rule: String = row.get(1)?;
        let path: String = row.get(2)?;
        let id: String = row.get(0)?;
        let state: String = row.get(4)?;
        if matches!(state.as_str(), "built" | "withdrawn") {
            return Err(Refused(format!("{id}: finding already {state}")));
        }
        let pin: String = row.get(3)?;
        let key = (rule.clone(), path.clone());
        if let Some(index) = cells.get(&key) {
            judgments.push(Value::clone(&judgments[*index]));
        } else {
            let data = newest
                .query_row([&rule, &path], |r| r.get::<_, String>(0))
                .optional()?;
            let _ = cells.insert(key, judgments.len());
            judgments.push(serde_json::from_str::<Value>(
                data.as_deref().unwrap_or("null"),
            )?);
        }
        findings.push([id, rule, path, pin]);
    }
    let mut other = db.prepare(
        "WITH chosen AS (SELECT value AS id FROM json_each(?1))
         SELECT DISTINCT rule,path FROM held_findings
         WHERE state NOT IN ('waived','built','withdrawn')
         AND finding_id NOT IN (SELECT id FROM chosen)
         AND rule IN (SELECT rule FROM held_findings JOIN chosen ON finding_id=chosen.id)",
    )?;
    let remaining = other
        .query_map([&encoded], |r| Ok([r.get::<_, String>(0)?, r.get(1)?]))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"findings": findings, "judgments": judgments, "remaining": remaining}))
}

fn waiver(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    let args: Vec<String> = serde_json::from_str(input)?;
    let Some(id) = args.first() else {
        return Err(Refused("missing finding".into()));
    };
    let (state,ticket,build,provenance)=db.query_row("SELECT state,ticket,build_ticket,waive_provenance FROM held_findings WHERE finding_id=?",[id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).optional()?.ok_or_else(||Refused(format!("unknown held finding {id}")))?;
    match (action, args.as_slice()) {
        ("decide-finding-waive", [_, actor, by]) => {
            if actor == "unit" && by != &ticket {
                return Err(Refused(format!(
                    "{id}: ticket {by} did not judge this finding; expected {ticket}"
                )));
            }
            Ok(Value::Bool(
                state != "withdrawn" && !(state == "waived" && actor == "unit"),
            ))
        },
        ("decide-finding-replace", [_, person @ ..]) => {
            if state != "waived" {
                return Err(Refused(format!("{id}: cannot replace a {state} finding")));
            }
            match provenance.as_str() {
                "ledger" => return Err(Refused(format!("{id}: cannot replace a ledger waive"))),
                "person" => {
                    return Err(Refused(format!(
                        "{id}: cannot replace a person's waived finding; use the person-attributed unwaive path"
                    )));
                },
                "unrecorded" if person.is_empty() => {
                    return Err(Refused(format!(
                        "{id}: unrecorded waive requires held replace --person <name>"
                    )));
                },
                _ => {},
            }
            let mut detail = format!("replaced waived finding {id}");
            if let [by] = person {
                if by
                    .trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}'))
                    .is_empty()
                {
                    return Err(Refused(format!(
                        "{id}: held replace --person requires a name"
                    )));
                }
                detail.push_str("; unwaived by ");
                detail.push_str(by);
            }
            Ok(Value::String(detail))
        },
        ("decide-finding-unwaive", [_]) => {
            if state != "waived" {
                return Err(Refused(format!("{id}: cannot unwaive a {state} finding")));
            }
            Ok(Value::Null)
        },
        ("decide-finding-release", [_]) => {
            refuse_build(db, id, &build)?;
            let judging = db
                .query_row(
                    "SELECT state FROM tickets WHERE id=? AND state IN ('assigned','checkpointed')",
                    [&ticket],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            if let Some(status) = judging {
                return Err(Refused(format!(
                    "{id}: {status} ticket {ticket} still holds the finding"
                )));
            }
            Ok(Value::Null)
        },
        _ => Err(Refused("invalid waiver request".into())),
    }
}

#[derive(Deserialize)]
struct HoldingCell {
    rule:    String,
    path:    String,
    crates:  Option<Vec<String>>,
    pin:     String,
    current: String,
    valid:   bool,
    scope:   String,
    tier:    String,
    blob:    Option<String>,
}

// Read all candidate judgments in order of specificity on the caller connection.
fn holding_inputs(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let HoldingCell {
        rule,
        path,
        crates,
        pin,
        current,
        valid,
        scope,
        tier,
        blob,
    } = serde_json::from_str(input)?;
    let mut findings=db.prepare("SELECT h.finding_id,h.path,h.line,h.text,h.rule_blob,h.ticket,h.followed_at,h.followed_from,h.anchor_commit,
        coalesce(t.checkpoint,''),coalesce(t.base,'') FROM held_findings h LEFT JOIN tickets t ON t.id=h.ticket
        WHERE h.rule=? AND h.state IN ('unfiled','filed') ORDER BY h.created_at,h.finding_id")?;
    let mut rows = findings.query([&rule])?;
    let mut judgments = None;
    let mut selected = Vec::new();
    while let Some(row) = rows.next()? {
        let text = |i: usize| row.get::<_, String>(i);
        let site = text(1)?;
        if path != owner(&site, crates.as_deref()) {
            continue;
        }
        let followed = text(6)?;
        let judged = if followed.is_empty() {
            site.clone()
        } else {
            text(7)?
        };
        let query = match &mut judgments {
            Some(statement) => statement,
            None => judgments.insert(db.prepare(r#"SELECT path,id,ticket,recorded_at,rule_blob,"commit",input_fingerprint,input_scope,declared_scope,read_files,verdict
        FROM active_judgments WHERE rule=? AND ticket=? ORDER BY length(path) DESC,recorded_at DESC,id DESC"#)?),
        };
        let mut entries = query.query([&rule, &text(5)?])?;
        let mut evidence = Vec::new();
        while let Some(entry) = entries.next()? {
            let field = |i: usize| entry.get::<_, String>(i);
            if super::paths::under(&judged, &field(0)?) {
                evidence.push(json!({"id":entry.get::<_,i64>(1)?,"ticket":field(2)?,"recorded_at":field(3)?,"pin":field(4)?,
                    "commit":field(5)?,"fingerprint":field(6)?,"scope":field(7)?,"declared":field(8)?,
                    "reads":serde_json::from_str::<Value>(&field(9)?)?,"verdict":field(10)?}));
            }
        }
        selected.push(json!({"id":text(0)?,"path":site,"line":row.get::<_,i64>(2)?,"text":text(3)?,
          "pin":text(4)?,"followed":followed,"anchor":text(8)?,"checkpoint":text(9)?,"base":text(10)?,"rows":evidence}));
    }
    if selected.is_empty() {
        return Ok(json!({"conflicts":[]}));
    }
    if pin == current
        && valid
        && scope == "file"
        && tier != "D"
        && let Some(blob) = blob
    {
        let mut conflicts = Vec::new();
        for finding in &selected {
            let row = &finding["rows"][0];
            if finding["pin"] != pin
                || row["pin"] != pin
                || row["scope"] != "file"
                || !row["reads"].is_null()
            {
                return Ok(Value::Array(selected));
            }
            if row["fingerprint"] == blob {
                conflicts.push(finding["id"].clone());
            }
        }
        return Ok(json!({"conflicts":conflicts}));
    }
    Ok(Value::Array(selected))
}

fn owner<'a>(site: &'a str, crates: Option<&'a [String]>) -> &'a str {
    crates.map_or(site, |dirs| {
        dirs.iter()
            .map(String::as_str)
            .find(|dir| super::paths::under(site, dir))
            .unwrap_or(".")
    })
}
