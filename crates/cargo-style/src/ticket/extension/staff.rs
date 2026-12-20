//! Replace ledger keys after the caller publishes the corresponding file references.

use std::collections::HashMap;

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::publication;
use super::store::Reply;
use super::store::WriteError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Migration {
    revision:   i64,
    owners:     Vec<(String, String)>,
    identities: Vec<(String, String)>,
    batches:    Vec<(String, String)>,
    highest:    i64,
}

pub(super) fn migrate(db: &Connection, input: &str) -> Result<Reply, WriteError> {
    let plan: Migration = serde_json::from_str(input)?;
    publication::check_revision(db, plan.revision)?;
    let mut tables = db.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
    let mut columns = db.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
    for table in tables.query_map([], |row| row.get::<_, String>(0))? {
        let table = table?;
        for column in columns.query_map([&table], |row| row.get::<_, String>(0))? {
            let column = column?;
            let mapping = match (table.as_str(), column.as_str()) {
                ("tickets" | "sync_waits" | "rule_candidates", "unit") => &plan.owners,
                (_, "ticket" | "build_ticket" | "predecessor" | "successor")
                | ("tickets", "id")
                | ("bulk_workspace_tickets", "batch") => &plan.identities,
                _ => continue,
            };
            let quoted = table.replace('"', "\"\"");
            let mut update = db.prepare(&format!(
                r#"UPDATE "{quoted}" SET "{column}"=?1 WHERE "{column}"=?2"#
            ))?;
            for (old, new) in mapping {
                if old != new {
                    update.execute(params![new, old])?;
                }
            }
        }
    }
    for (ticket, batch) in plan.batches {
        db.execute(
            "UPDATE bulk_workspace_tickets SET batch=?1 WHERE ticket=?2 AND batch!=?1",
            params![batch, ticket],
        )?;
    }
    db.execute(
        "UPDATE ticket_counter SET value=max(value,?) WHERE id=1",
        [plan.highest],
    )?;
    for (old, new) in plan.identities {
        db.execute(
            "UPDATE held_findings SET waived_by=? WHERE waived_by=? AND waive_provenance='unit'",
            params![new, old],
        )?;
    }
    Ok(Reply::Applied)
}

fn tickets(db: &Connection) -> Result<Vec<(String, String)>, WriteError> {
    let mut statement = db.prepare("SELECT id,unit FROM tickets ORDER BY created_at,id")?;
    Ok(statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?)
}

fn references(db: &Connection) -> Result<Value, WriteError> {
    let mut statement=db.prepare("SELECT t.unit,count(*)=count(b.ticket) FROM tickets t LEFT JOIN ticket_batch_owners b ON b.ticket=t.id GROUP BY t.unit")?;
    let mut rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen = rows
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<std::collections::HashSet<_>>();
    for table in ["sync_waits", "rule_candidates"] {
        let mut query = db.prepare(&format!("SELECT DISTINCT unit FROM {table}"))?;
        for name in query.query_map([], |row| row.get::<_, String>(0))? {
            let name = name?;
            if seen.insert(name.clone()) {
                rows.push((name, false));
            }
        }
    }
    Ok(json!(rows))
}

fn plan(db: &Connection, request: &str) -> Result<Value, WriteError> {
    let (rows, owners): (Vec<(String, String)>, HashMap<String, String>) =
        serde_json::from_str(request)?;
    let mut highest: i64 =
        db.query_row("SELECT value FROM ticket_counter WHERE id=1", [], |row| {
            row.get(0)
        })?;
    let mut legacy = Vec::new();
    for (id, _) in &rows {
        if !id.is_empty() && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit()) {
            highest = highest.max(id.parse().map_err(|_| {
                WriteError::Refused("ticket number exceeds the counter range".into())
            })?);
        } else {
            legacy.push(id);
        }
    }
    let mut identities = Vec::new();
    for id in legacy {
        highest = highest
            .checked_add(1)
            .ok_or_else(|| WriteError::Refused("ticket counter overflow".into()))?;
        identities.push((id, highest.to_string()));
    }
    let replacements: HashMap<_, _> = identities
        .iter()
        .map(|(old, new)| (old.as_str(), new.as_str()))
        .collect();
    let mut statement = db.prepare("SELECT ticket,batch FROM bulk_workspace_tickets")?;
    let mut groups = Vec::<(String, Vec<String>)>::new();
    let mut indices = HashMap::new();
    for pair in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (ticket, batch) = pair?;
        let index = *indices.entry(batch.clone()).or_insert_with(|| {
            groups.push((batch, Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push(
            replacements
                .get(ticket.as_str())
                .copied()
                .unwrap_or(&ticket)
                .to_owned(),
        );
    }
    let mut changed = !identities.is_empty() || owners.iter().any(|(old, new)| old != new);
    let mut batches = Vec::new();
    for (batch, members) in &groups {
        if let Some(first) = members.iter().min() {
            changed |= batch != first;
            batches.extend(members.iter().map(|ticket| (ticket, first)));
        }
    }
    Ok(json!([changed, identities, batches, highest]))
}

pub(super) fn decide(db: &Connection, action: &str, input: &str) -> Result<Value, WriteError> {
    match action {
        "decide-staff-references" => references(db),
        "decide-staff-tickets" => Ok(json!(tickets(db)?)),
        "decide-staff-plan" => plan(db, input),
        "decide-staff-owner" => {
            let (reference, kind, id, error): (String, String, String, Option<String>) =
                serde_json::from_str(input)?;
            if let Some(reason) = error {
                return Ok(json!([reference, reason]));
            }
            if matches!(kind.as_str(), "unit" | "showrunner") {
                return Ok(json!([id, null]));
            }
            Ok(json!([
                reference,
                format!("{reference}: staff ticket ownership is unavailable")
            ]))
        },
        "decide-staff-check" => {
            let [before, after]: [Value; 2] = serde_json::from_str(input)?;
            if before != after {
                return Err(WriteError::Refused(
                    "staff ownership changed; rerun the migration".into(),
                ));
            }
            Ok(Value::Null)
        },
        "decide-staff-current" => {
            let [before]: [Vec<(String, String)>; 1] = serde_json::from_str(input)?;
            if before != tickets(db)? {
                return Err(WriteError::Refused(
                    "tickets changed; rerun the migration".into(),
                ));
            }
            Ok(Value::Null)
        },
        "decide-staff-location" => {
            let (name, machine, local, error): (
                String,
                Option<String>,
                Option<String>,
                Option<String>,
            ) = serde_json::from_str(input)?;
            if let Some(host) = machine
                && Some(&host) != local.as_ref()
            {
                return Err(WriteError::Refused(format!(
                    "{name}: migrate references on {host}"
                )));
            }
            if let Some(detail) = error {
                return Err(WriteError::Refused(format!(
                    "{name}: migration references unavailable: {detail}"
                )));
            }
            Ok(Value::Null)
        },
        "decide-staff-target" => {
            let (target, renamed, exists, same): (String, bool, bool, bool) =
                serde_json::from_str(input)?;
            if renamed && exists && !same {
                return Err(WriteError::Refused(format!(
                    "{target}: migration target has different content"
                )));
            }
            Ok(json!(!same))
        },
        _ => Err(WriteError::Refused("unknown staff decision".into())),
    }
}
