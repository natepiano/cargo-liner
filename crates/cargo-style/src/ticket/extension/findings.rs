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
