//! Read the build and its linked checkpoints before the repository proof.

use std::collections::BTreeMap;

use rusqlite::Connection;
use rusqlite::Error;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::build_marks;
use super::build_marks::BuildEdit;
use super::build_marks::BuildInputs;
use super::findings;
use super::findings::HeldSelection;
use super::store;
use super::store::Reply;
use super::write_error::WriteError;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Build {
    Named(Vec<String>),
    MarkBuilt {
        id: String,
    },
    MarkBuiltAtMerge {
        names: Vec<String>,
        merge: String,
        by:    Option<String>,
    },
}

pub(super) fn read(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let [request]: [Build; 1] = serde_json::from_str(input)?;
    let merge = matches!(request, Build::MarkBuiltAtMerge { .. });
    match request.read(db) {
        Ok(reply) => Ok(reply),
        // The full reader resolves the merge before it checks the finding names and states.
        Err(WriteError::Refused(_)) if merge => Ok(json!({"status":"full_proof"})),
        Err(error) => Err(error),
    }
}

impl Build {
    fn read(self, db: &Connection) -> Result<Value, WriteError> {
        let revision =
            db.query_row("SELECT revision FROM ledger_revision WHERE id=1", [], |r| {
                r.get::<_, i64>(0)
            })?;
        let revision =
            u64::try_from(revision).map_err(|_| Error::IntegralValueOutOfRange(0, revision))?;
        let (ids, ticket, target, tip, by) = match self {
            Self::Named(names) => {
                let ids = build_marks::named(db, &names)?;
                return findings::held_rows(db, HeldSelection::Reservation(ids));
            },
            Self::MarkBuilt { id } => {
                if build_marks::state(db, &id)? == "built" {
                    return Ok(json!({"revision":revision,"effects":[]}));
                }
                let (ticket, target) = build_marks::merged(db, &id, false)?;
                (vec![id], ticket, target, String::new(), Some(String::new()))
            },
            Self::MarkBuiltAtMerge { names, merge, by } => {
                let tip = db
                    .query_row("SELECT tip FROM sync WHERE id=1", [], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?
                    .ok_or_else(|| {
                        WriteError::Refused("no synced tip; run set-tip first".into())
                    })?;
                let ids = build_marks::named(db, &names)?;
                for id in &ids {
                    build_marks::filed(db, id, false)?;
                }
                (ids, String::new(), merge, tip, by)
            },
        };
        let mut query = db.prepare(
            "SELECT h.path,h.kind,h.before,h.after,coalesce(j.checkpoint,''),coalesce(j.base,'')
            FROM held_findings h LEFT JOIN tickets j ON j.id=h.ticket WHERE h.finding_id=?",
        )?;
        let mut edits = Vec::with_capacity(ids.len());
        for id in &ids {
            edits.push(query.query_row([id], |r| {
                Ok(BuildEdit {
                    id:      id.clone(),
                    path:    r.get(0)?,
                    kind:    r.get(1)?,
                    before:  r.get(2)?,
                    after:   r.get(3)?,
                    judging: [r.get(4)?, r.get(5)?],
                    links:   BTreeMap::default(),
                })
            })?);
        }
        if ticket.is_empty() {
            let mut links=db.prepare("SELECT h.finding_id,t.id,t.checkpoint FROM tickets t JOIN held_findings h ON h.build_ticket=t.id
                WHERE t.state!='dropped' AND t.checkpoint!='' AND h.finding_id IN (SELECT value FROM json_each(?))
                UNION SELECT f.value,t.id,t.checkpoint FROM tickets t,json_each(t.finding_ids) f WHERE t.state!='dropped' AND t.checkpoint!=''")?;
            let mut rows = links.query([serde_json::to_string(&ids)?])?;
            while let Some(row) = rows.next()? {
                if let Ok(i) = ids.binary_search(&row.get::<_, String>(0)?) {
                    edits[i].links.insert(row.get(1)?, row.get(2)?);
                }
            }
        }
        Ok(serde_json::to_value(BuildInputs {
            revision,
            target,
            tip,
            by,
            ticket,
            edits,
        })?)
    }
}

// Keep the write protocol for a single mark. All marks share the caller's transaction.
pub(super) fn write(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let mut request: Value = serde_json::from_str(input)?;
    let Some(effects) = request
        .as_object_mut()
        .and_then(|row| row.remove("effects"))
    else {
        return store::write(db, "build-change", input);
    };
    let effects: Vec<Value> = serde_json::from_value(effects)?;
    if effects.is_empty() {
        // An empty recheck validates the schema and revision without changing a row.
        request["effect"] = json!({"recheck":[]});
        return store::write(db, "build-change", &serde_json::to_string(&request)?);
    }
    for (index, effect) in effects.into_iter().enumerate() {
        if index > 0 {
            request["revision"] = json!(db.query_row(
                "SELECT revision FROM main.ledger_revision WHERE id=1",
                [],
                |row| row.get::<_, i64>(0)
            )?);
        }
        request["effect"] = effect;
        let _ = store::write(db, "build-change", &serde_json::to_string(&request)?)?;
    }
    Ok(Reply::Applied)
}
