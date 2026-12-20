//! Select the active peers on the caller connection.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::peers;
use super::store::WriteError;
use super::store::WriteError::Refused;

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-pipeline-state" => {
            let (id, target, commit, branch, (run, phase)): (
                String,
                String,
                String,
                String,
                (String, String),
            ) = serde_json::from_str(request)?;
            let (state,assigned,checkpoint,session,held):(String,String,String,String,String)=db.query_row(
                "SELECT state,branch,checkpoint,reservation_session_dir,reservation_phase FROM tickets WHERE id=?",
                [&id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))?;
            if state == target {
                if target == "assigned" && assigned != branch {
                    return Err(Refused(format!("{id}: assigned to branch {assigned}")));
                }
                if target == "checkpointed" {
                    let same = run.is_empty() || (session == run && held == phase);
                    if !same && !session.is_empty() {
                        return Err(Refused(format!(
                            "{id}: checkpointed holding the reservation of phase {held} in {session}"
                        )));
                    }
                    return Ok(json!(same && checkpoint == commit));
                }
                return Ok(json!(true));
            }
            if !matches!(
                (state.as_str(), target.as_str()),
                ("queued", "assigned") | ("assigned", "checkpointed") | ("checkpointed", "merged")
            ) && (target != "dropped" || state == "merged")
            {
                return Err(Refused(format!(
                    "{id}: cannot become {target} from {state}"
                )));
            }
            Ok(json!(false))
        },
        "decide-pipeline-base" => {
            let (id, locked): (String, bool) = serde_json::from_str(request)?;
            let (base,state,pending):(String,String,bool)=db.query_row(
                "SELECT base,state,EXISTS(SELECT 1 FROM ticket_publications WHERE ticket=?1) FROM tickets WHERE id=?1",
                [&id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            if base.is_empty() {
                if state != "assigned" {
                    return Err(Refused(format!(
                        "{id}: cannot record start commit in state {state}"
                    )));
                }
                if locked && pending {
                    return Err(Refused(format!("{id}: publication is pending")));
                }
            }
            Ok(json!(base))
        },
        "decide-pipeline-batch" => {
            let [id]: [String; 1] = serde_json::from_str(request)?;
            let ticket=db.query_row("SELECT t.state,b.batch FROM tickets t LEFT JOIN ticket_batch_owners b ON b.ticket=t.id WHERE t.id=?",
                [&id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).optional()?;
            Ok(json!(ticket))
        },
        "decide-pipeline-capacity" => {
            let (id, unit, ids, limit): (String, String, Vec<String>, usize) =
                serde_json::from_str(request)?;
            let mut query=db.prepare("SELECT t.id,t.state FROM json_each(?) j JOIN tickets t ON t.id=j.value ORDER BY j.key")?;
            let rows = query
                .query_map([serde_json::to_string(&ids)?], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let assigned = rows
                .iter()
                .filter(|(_, state)| state == "assigned")
                .collect::<Vec<_>>();
            if rows.len() - assigned.len() >= 2 || (!assigned.is_empty() && assigned.len() >= limit)
            {
                let (peer, state) = assigned.first().copied().unwrap_or(&rows[0]);
                return Err(Refused(format!(
                    "{id}: unit {unit} already has {peer} in state {state}"
                )));
            }
            Ok(Value::Null)
        },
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
