//! Choose a finding from the rows visible to the ticket writer.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;

use super::store::WriteError;
use super::store::WriteError::Refused;

pub(super) fn decide(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        "decide-finding-hold" => hold(db, input),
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
                .find(|&dir| {
                    dir == "."
                        || site == dir
                        || site
                            .strip_prefix(dir.trim_end_matches('/'))
                            .is_some_and(|s| s.starts_with('/'))
                })
                .unwrap_or(".")
        });
        if owner == path {
            selected.push([row.get::<_, String>(0)?, row.get::<_, String>(2)?]);
        }
    }
    Ok(json!(selected))
}

fn proposals(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    if action == "decide-finding-proposal" {
        let [path]: [String; 1] = serde_json::from_str(input)?;
        let mut q=db.prepare("SELECT json_array(h.finding_id,h.rule,h.path,h.line,h.text,h.kind,h.before,h.after,h.rule_blob,h.ticket,h.state,h.proposal,
 h.build_ticket,h.withdrawn_by,h.person_read_by,h.duplicate_of,h.unwaived_by,h.followed_from,h.followed_from_line,h.followed_at,h.declaration_gone_at,h.waive_provenance,h.waived_by,
 coalesce(w.rule_blob,''),coalesce(r.name,''),coalesce(r.line,0),coalesce(r.text,''),coalesce(r.kind,''),coalesce(r.reason,''),coalesce(t.state,''),w.finding_id IS NOT NULL,coalesce(u.unfolded_at,''))
 FROM held_findings h LEFT JOIN rule_body_withdrawals w ON w.finding_id=h.finding_id LEFT JOIN fold_withdrawals u ON u.finding_id=h.finding_id
 LEFT JOIN rename_dispositions r ON r.finding_id=h.finding_id LEFT JOIN tickets t ON t.id=h.ticket WHERE h.proposal=? ORDER BY h.created_at,h.finding_id")?;
        let mut rows = q.query([path])?;
        let mut findings = Vec::new();
        while let Some(row) = rows.next()? {
            findings.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
        }
        return Ok(Value::Array(findings));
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
