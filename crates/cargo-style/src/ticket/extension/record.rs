//! Select the ticket cell and its latest correction under the caller's lock.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::store::WriteError;
use super::store::WriteError::Refused;

pub(super) fn decide(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    let [ticket, rule, path]: [String; 3] = serde_json::from_str(input)?;
    match action {
        "decide-record-correction" => correction(db, &ticket, &rule, &path),
        "decide-record-lock" => {
            if yielded(db, &ticket, &path)? {
                return Err(Refused(format!("{ticket}: {path} was yielded")));
            }
            Ok(Value::Null)
        },
        "decide-record-cell" | "decide-record-removed" => {
            let removed = action == "decide-record-removed";
            let row = db
                .query_row(
                    "SELECT cells,base,kind,crate,files,rule,rules FROM tickets WHERE id=?",
                    [&ticket],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                        ))
                    },
                )
                .optional()?;
            let Some((cells, base, kind, member, files, listed, rules)) = row else {
                return if removed {
                    Err(Refused(format!("unknown ticket {ticket}")))
                } else {
                    Ok(Value::Null)
                };
            };
            let explicit: Vec<[String; 2]> = serde_json::from_str(&cells)?;
            let owned = if explicit.is_empty() {
                !removed
                    || (if kind == "structure" {
                        member == path
                    } else {
                        serde_json::from_str::<Vec<String>>(&files)?.contains(&path)
                    }) && (if kind == "listed" {
                        listed == rule
                    } else {
                        serde_json::from_str::<Vec<String>>(&rules)?.contains(&rule)
                    })
            } else {
                explicit.iter().any(|[r, p]| r == &rule && p == &path)
            };
            if !owned || (removed && yielded(db, &ticket, &path)?) {
                return Err(Refused(format!(
                    "{ticket}: {rule} {path} is outside ticket cells"
                )));
            }
            if removed && base.is_empty() {
                return Err(Refused(format!(
                    "{ticket}: no start commit, so its own commits are not known"
                )));
            }
            Ok(Value::String(base))
        },
        _ => Err(Refused("unknown record decision".into())),
    }
}

fn yielded(db: &Connection, ticket: &str, path: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ticket_yields WHERE ticket=? AND path=?)",
        [ticket, path],
        |row| row.get(0),
    )
}

fn correction(db: &Connection, ticket: &str, rule: &str, path: &str) -> Result<Value, WriteError> {
    let state = db
        .query_row("SELECT state FROM tickets WHERE id=?", [ticket], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .ok_or_else(|| Refused(format!("unknown ticket {ticket}")))?;
    if state != "merged" {
        return Err(Refused(format!(
            "{ticket}: clean-to-held correction requires a merged ticket"
        )));
    }
    let (id,verdict,event)=db.query_row("SELECT j.id,j.verdict,c.finding_ids FROM judgments j LEFT JOIN held_cell_corrections c ON c.judgment_id=j.id WHERE j.ticket=? AND j.rule=? AND j.path=? ORDER BY j.recorded_at DESC,j.id DESC LIMIT 1",[ticket,rule,path],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).optional()?.ok_or_else(||Refused(format!("{ticket}: no recorded cell for {rule} {path}")))?;
    match (verdict.as_str(), event) {
        ("held", Some(ids)) => Ok(json!([id, ids])),
        ("clean", _) => Ok(json!([id, null])),
        _ => Err(Refused(format!(
            "{ticket}: {rule} {path}: correction requires clean, found {verdict}"
        ))),
    }
}
