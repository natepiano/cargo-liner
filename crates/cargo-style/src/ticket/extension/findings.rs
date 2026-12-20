//! Choose a finding from the rows visible to the ticket writer.

use std::collections::HashMap;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::store::WriteError;
use super::store::WriteError::Refused;

pub(super) fn decide(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        "decide-finding-hold" => hold(db, input),
        "decide-finding-decline-cells" => decline_cells(db, input),
        "decide-finding-newest" => newest(db, input),
        "decide-finding-remaining" | "decide-finding-decline" => decline(db, action, input),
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
        "decide-finding-anchor" => {
            let [ticket]: [String; 1] = serde_json::from_str(input)?;
            let row = db
                .query_row(
                    "SELECT checkpoint,base FROM tickets WHERE id=?",
                    [ticket],
                    |r| Ok([r.get::<_, String>(0)?, r.get::<_, String>(1)?]),
                )
                .optional()?;
            Ok(json!(row.as_slice()))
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
        let owner = crates.as_ref().map_or(site.as_str(), |dirs| {
            dirs.iter()
                .map(String::as_str)
                .find(|dir| super::paths::under(&site, dir))
                .unwrap_or(".")
        });
        if owner == path {
            selected.push([row.get::<_, String>(0)?, row.get::<_, String>(2)?]);
        }
    }
    Ok(json!(selected))
}

pub(super) enum HeldSelection {
    Proposal(String),
    Reservation(Vec<String>),
}

// Keep the projection in HeldFindingRow order.
pub(super) fn held_rows(db: &Connection, selection: HeldSelection) -> Result<Value, WriteError> {
    let (filter, key) = match selection {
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
    let row = db.query_row(NEWEST, cell, |r| r.get::<_, String>(0)).optional()?;
    Ok(serde_json::from_str(row.as_deref().unwrap_or("null"))?)
}

#[derive(Deserialize)]
struct DeclineCell {
    rule:    String,
    path:    String,
    scope:   String,
    pin:     String,
    blob:    String,
    members: Vec<String>,
    shared:  bool,
}

fn decline_cells(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (tip, cells): (String, Vec<DeclineCell>) = serde_json::from_str(input)?;
    let mut query = db.prepare(NEWEST)?;
    let mut answers = Vec::with_capacity(cells.len());
    for cell in cells {
        let row = query
            .query_row([&cell.rule, &cell.path], |r| r.get::<_, String>(0))
            .optional()?;
        let Some(data) = row else {
            answers.push(json!([null, "missing"]));
            continue;
        };
        let row: Value = serde_json::from_str(&data)?;
        // Only exact pins and file inputs at this tip need no historical comparison.
        let decision = if row[3] != tip
            || cell.pin.is_empty()
            || row[6] != cell.pin
            || cell.members.iter().any(|pin| pin != &cell.pin)
            || row[7] != "file"
            || (row[9] != "file" && cell.scope != "file")
            || row[10] != "null"
            || cell.blob.is_empty()
            || row[8] != cell.blob
        {
            "compare"
        } else if row[0] != row[11] {
            "changed"
        } else if cell.shared {
            "held"
        } else {
            "waived"
        };
        answers.push(json!([row, decision]));
    }
    Ok(Value::Array(answers))
}

fn decline(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    let [ids]: [Vec<String>; 1] = serde_json::from_str(input)?;
    if action == "decide-finding-remaining" {
        let mut query=db.prepare("SELECT rule,path FROM held_findings WHERE state NOT IN ('waived','built','withdrawn') AND finding_id NOT IN (SELECT value FROM json_each(?))")?;
        return Ok(json!(
            query
                .query_map([serde_json::to_string(&ids)?], |r| Ok([
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                ]))?
                .collect::<Result<Vec<_>, _>>()?
        ));
    }
    let resolved=db.query_row("SELECT finding_id,state FROM json_each(?) i JOIN held_findings h ON h.finding_id=i.value WHERE state IN ('built','withdrawn') ORDER BY i.key LIMIT 1",[serde_json::to_string(&ids)?],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
    if let Some((id, state)) = resolved {
        return Err(Refused(format!("{id}: finding already {state}")));
    }
    Ok(Value::Null)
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

// Select the most specific holding judgment. Keep the newest row for equal paths.
fn holding_inputs(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (rule, ids, identities, compared): (String, Vec<String>, HashMap<String, String>, String) =
        serde_json::from_str(input)?;
    let same = |left: &str, right: &str| {
        identities
            .get(left)
            .is_some_and(|text| !text.is_empty() && Some(text) == identities.get(right))
    };
    let mut findings=db.prepare("SELECT h.finding_id,h.rule_blob,h.ticket,CASE WHEN h.followed_at='' THEN h.path ELSE h.followed_from END
        FROM json_each(?) i JOIN held_findings h ON h.finding_id=i.value WHERE h.rule=? AND h.state IN ('unfiled','filed') ORDER BY i.key")?;
    let mut rows = findings.query([&serde_json::to_string(&ids)?, &rule])?;
    let mut judgments=db.prepare(r#"SELECT path,rule_blob,input_fingerprint,"commit",input_scope,declared_scope,read_files
        FROM active_judgments WHERE rule=? AND ticket=? ORDER BY length(path) DESC,recorded_at DESC,id DESC"#)?;
    let mut selected = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let pin: String = row.get(1)?;
        if !same(&pin, &compared) {
            continue;
        }
        let site: String = row.get(3)?;
        let mut evidence = judgments.query([&rule, &row.get::<_, String>(2)?])?;
        let mut held = Value::Null;
        while let Some(entry) = evidence.next()? {
            if super::paths::under(&site, &entry.get::<_, String>(0)?)
                && same(&entry.get::<_, String>(1)?, &pin)
            {
                held = json!([
                    entry.get::<_, String>(2)?,
                    entry.get::<_, String>(3)?,
                    entry.get::<_, String>(4)?,
                    entry.get::<_, String>(5)?,
                    entry.get::<_, String>(6)?
                ]);
                break;
            }
        }
        selected.push(json!([id, held]));
    }
    Ok(Value::Array(selected))
}
