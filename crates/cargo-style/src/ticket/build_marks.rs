//! Select build marks that need only the rows on the current connection.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::error::Error;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::write_error::WriteError;
use super::write_error::WriteError::Refused;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Marks {
    MarkUnbuilt { names: Vec<String>, by: String },
    ReturnToFiled(BTreeMap<String, Option<String>>),
    RecordPersonApplied(BTreeMap<String, String>),
}

impl Marks {
    pub(super) fn effects(self, db: &Connection) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut effects = Vec::new();
        match self {
            Self::MarkUnbuilt { names, by } => {
                let ids = named(db, &names)?;
                for id in &ids {
                    merged(db, id, true)?;
                }
                effects.push(json!({"unbuilt":{"identities":ids,"person":by}}));
            },
            Self::ReturnToFiled(readings) => {
                for (id, by) in readings {
                    require_built(db, &id)?;
                    let person = by.map_or_else(|| json!("preserve"), |name| json!({"by":name}));
                    effects.push(json!({"refile":{"identity":id,"person":person}}));
                }
            },
            Self::RecordPersonApplied(readings) => {
                for (id, by) in readings {
                    require_built(db, &id)?;
                    effects.push(json!({"confirm":{"identity":id,"person":by}}));
                }
            },
        }
        Ok(effects)
    }
}

pub(super) fn named(db: &Connection, names: &[String]) -> Result<Vec<String>, WriteError> {
    let mut query = db.prepare("SELECT finding_id FROM held_findings ORDER BY finding_id")?;
    let ids = query
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut found = BTreeSet::new();
    for name in names {
        let start = ids.partition_point(|id| id < name);
        let count = ids[start..].partition_point(|id| id.starts_with(name));
        match count {
            0 => return Err(Refused(format!("no finding {name}"))),
            1 => {
                found.insert(ids[start].clone());
            },
            _ => return Err(Refused(format!("{name} matches {count} findings"))),
        }
    }
    Ok(found.into_iter().collect())
}

pub(super) fn state(db: &Connection, id: &str) -> Result<String, WriteError> {
    db.query_row(
        "SELECT state FROM held_findings WHERE finding_id=?",
        [id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| Refused(format!("unknown held finding {id}")))
}

fn require_built(db: &Connection, id: &str) -> Result<(), Box<dyn Error>> {
    if state(db, id)? != "built" {
        return Err(format!("{id}: finding is not built").into());
    }
    Ok(())
}

pub(super) fn filed(db: &Connection, id: &str, unbuilt: bool) -> Result<String, WriteError> {
    let (current, ticket, status) = db
        .query_row(
            "SELECT h.state,h.build_ticket,t.state FROM held_findings h
             LEFT JOIN tickets t ON t.id=h.build_ticket WHERE h.finding_id=?",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| Refused(format!("unknown held finding {id}")))?;
    if current != "filed" {
        let target = if unbuilt { "unbuilt" } else { "built" };
        return Err(Refused(format!(
            "{id}: cannot mark a {current} finding {target}"
        )));
    }
    if !ticket.is_empty() {
        let status = status.ok_or_else(|| Refused(format!("unknown ticket {ticket}")))?;
        if !matches!(status.as_str(), "merged" | "dropped") {
            return Err(Refused(format!(
                "{id}: build ticket {ticket} still holds the finding"
            )));
        }
    }
    Ok(ticket)
}

pub(super) fn merged(
    db: &Connection,
    id: &str,
    unbuilt: bool,
) -> Result<(String, String), WriteError> {
    let ticket = filed(db, id, unbuilt)?;
    let checkpoint = db
        .query_row(
            "SELECT checkpoint FROM tickets WHERE id=? AND state='merged'
        AND (NOT ? OR kind='proposal')",
            params![ticket, unbuilt],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| Refused(format!("{id}: no merged build ticket")))?;
    Ok((ticket, checkpoint))
}

#[derive(serde::Serialize, Deserialize)]
pub(super) struct BuildInputs {
    pub(super) revision: u64,
    pub(super) target:   String,
    pub(super) tip:      String,
    pub(super) by:       Option<String>,
    pub(super) ticket:   String,
    pub(super) edits:    Vec<BuildEdit>,
}

#[derive(serde::Serialize, Deserialize)]
pub(super) struct BuildEdit {
    pub(super) id:      String,
    pub(super) path:    String,
    pub(super) kind:    String,
    pub(super) before:  String,
    pub(super) after:   String,
    pub(super) judging: [String; 2],
    pub(super) links:   BTreeMap<String, String>,
}
