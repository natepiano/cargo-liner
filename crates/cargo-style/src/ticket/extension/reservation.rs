//! Check the saved reservations in the order of the open tickets.

use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::paths::OpenTicketReservations;
use super::store::WriteError;
use super::store::WriteError::Refused;

#[derive(Deserialize)]
struct SavedPlan {
    paths: Vec<(String, String)>,
    roots: HashSet<String>,
}

fn missing(id: &str) -> WriteError { Refused(format!("{id}: missing saved reservation")) }

pub(super) fn saved(db: &Connection, id: &str) -> Result<String, WriteError> {
    Ok(db
        .query_row(
            "SELECT plan FROM ticket_reservations WHERE ticket=?",
            [id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| missing(id))?)
}

pub(super) fn conflict(
    db: &Connection,
    id: &str,
    unit: &str,
    same: bool,
    paths: &HashSet<String>,
    roots: &[&str],
) -> Result<Value, WriteError> {
    let mut query = db.prepare(
        "SELECT t.id,r.plan FROM tickets t LEFT JOIN ticket_reservations r ON r.ticket=t.id
        WHERE t.state IN ('assigned','checkpointed') AND (?1='' OR t.id<>?1) AND (?2 OR t.unit<>?3)
        ORDER BY t.created_at,t.id",
    )?;
    let mut rows = query.query(rusqlite::params![id, same, unit])?;
    while let Some(row) = rows.next()? {
        let holder: String = row.get(0)?;
        let encoded = row
            .get::<_, Option<String>>(1)?
            .ok_or_else(|| missing(&holder))?;
        let plan: SavedPlan = serde_json::from_str(&encoded)?;
        let held = OpenTicketReservations {
            paths: plan.paths.into_iter().map(|(path, _)| path).collect(),
            roots: plan.roots,
        };
        let overlap = held.overlaps(paths, roots);
        if !overlap.is_empty() {
            return Ok(json!([holder, overlap]));
        }
    }
    Ok(Value::Null)
}

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-reservation-overlap" => {
            let (id, unit, same, paths, roots): (
                String,
                String,
                bool,
                HashSet<String>,
                Vec<String>,
            ) = serde_json::from_str(request)?;
            conflict(
                db,
                &id,
                &unit,
                same,
                &paths,
                &roots.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        },
        "decide-reservation-peers" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            Ok(json!(super::peers::checkpoints(db, &id)?))
        },
        "decide-reservation-commits" => {
            let [base, checkpoint]: [String; 2] = serde_json::from_str(request)?;
            let tip = db
                .query_row("SELECT tip FROM sync WHERE id=1", [], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?
                .unwrap_or_default();
            Ok(json!(
                [base, checkpoint, tip]
                    .into_iter()
                    .filter(|id| !id.is_empty())
                    .collect::<HashSet<_>>()
            ))
        },
        "decide-reservation-saved" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            Ok(Value::String(saved(db, &id)?))
        },
        "decide-reservation-findings" => {
            let [ids]: [Vec<String>; 1] = serde_json::from_str(request)?;
            let mut query=db.prepare("SELECT json_array(h.finding_id,h.rule,h.path,h.line,h.text,h.kind,h.before,h.after,h.rule_blob,h.ticket,h.state,h.proposal,
            h.build_ticket,h.withdrawn_by,h.person_read_by,h.duplicate_of,h.unwaived_by,h.followed_from,h.followed_from_line,h.followed_at,h.declaration_gone_at,h.waive_provenance,h.waived_by,
            coalesce(w.rule_blob,''),coalesce(r.name,''),coalesce(r.line,0),coalesce(r.text,''),coalesce(r.kind,''),coalesce(r.reason,''),coalesce(t.state,''),w.finding_id IS NOT NULL,coalesce(u.unfolded_at,''))
            FROM json_each(?) j JOIN held_findings h ON h.finding_id=j.value LEFT JOIN rule_body_withdrawals w ON w.finding_id=h.finding_id
            LEFT JOIN fold_withdrawals u ON u.finding_id=h.finding_id LEFT JOIN rename_dispositions r ON r.finding_id=h.finding_id
            LEFT JOIN tickets t ON t.id=h.ticket ORDER BY j.key")?;
            let mut found = Vec::new();
            for row in query.query_map([serde_json::to_string(&ids)?], |row| {
                row.get::<_, String>(0)
            })? {
                found.push(serde_json::from_str(&row?)?);
            }
            Ok(Value::Array(found))
        },
        "decide-reservation-needs" => {
            let (ids, queued): (Vec<String>, bool) = serde_json::from_str(request)?;
            let mut query=db.prepare("SELECT finding_id,path FROM finding_needs WHERE finding_id IN (SELECT value FROM json_each(?1))
                UNION SELECT finding_id,path FROM blocked_finding_needs WHERE ?2 AND finding_id IN (SELECT value FROM json_each(?1))")?;
            let rows = query
                .query_map(
                    rusqlite::params![serde_json::to_string(&ids)?, queued],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(rows))
        },
        _ => Err(Refused("unknown reservation decision".into())),
    }
}
