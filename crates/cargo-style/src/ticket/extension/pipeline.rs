//! Select the active peers on the caller connection.

use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

use super::peers;
use super::store::WriteError;
use super::store::WriteError::Refused;

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-pipeline-pairs" => {
            let [unit]: [String; 1] = serde_json::from_str(request)?;
            let mut query=db.prepare("SELECT p.predecessor,p.ticket FROM ticket_predecessors p
              JOIN tickets t ON t.id=p.ticket JOIN tickets peer ON peer.id=p.predecessor
              WHERE t.state<>'dropped' AND peer.state<>'dropped'
              AND (t.state IN ('assigned','checkpointed') OR peer.state IN ('assigned','checkpointed'))
              AND (?1='' OR t.unit=?1)")?;
            let mut checkpoints = db.prepare(peers::CHECKPOINTS)?;
            let mut pairs = Vec::new();
            for row in query.query_map([unit], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })? {
                let (a, b) = row?;
                pairs.push((
                    a.clone(),
                    b.clone(),
                    peers::checkpoints(&mut checkpoints, &a)?,
                    peers::checkpoints(&mut checkpoints, &b)?,
                ));
            }
            Ok(json!(pairs))
        },
        "decide-pipeline-merge" => {
            let [unit, id, tip]: [String; 3] = serde_json::from_str(request)?;
            let mut query=db.prepare("SELECT id,checkpoint FROM tickets WHERE unit=?1 AND id<>?2 AND state='checkpointed'
                AND (checkpoint<>?3 OR id IN (SELECT predecessor FROM ticket_predecessors WHERE ticket=?2))
                ORDER BY length(id),id")?;
            let rows = query
                .query_map([&unit, &id, &tip], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, &tip))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(rows))
        },
        "decide-pipeline-active" => {
            let (id, unit, bulk): (String, String, bool) = serde_json::from_str(request)?;
            let mut query=db.prepare("SELECT id FROM tickets WHERE unit=?1 AND state IN ('assigned','checkpointed')
             AND NOT (?2 AND EXISTS(SELECT 1 FROM ticket_batch_owners WHERE ticket=?3)) ORDER BY created_at,id")?;
            let rows = query
                .query_map(rusqlite::params![unit, bulk, id], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!(rows))
        },
        "decide-pipeline-resume" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            let state: String =
                db.query_row("SELECT state FROM tickets WHERE id=?", [&id], |row| {
                    row.get(0)
                })?;
            if matches!(state.as_str(), "merged" | "dropped") {
                return Err(Refused(format!("{id}: cannot resume or gate from {state}")));
            }
            Ok(Value::Null)
        },
        _ => Err(Refused("unknown pipeline decision".into())),
    }
}
