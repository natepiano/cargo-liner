//! Collect relocation effects in request order for fresh and stored readings.

use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

pub(super) enum Change {
    Move(Value),
    Follow(Value),
    Rename(Value),
    Remove(String),
}

pub(super) fn effects(db: &Connection, changes: Vec<(usize, Change)>) -> rusqlite::Result<Value> {
    let mut moves = Vec::new();
    let mut follows = Vec::new();
    let mut renames = Vec::new();
    let mut removals = Vec::new();
    let mut indices = Vec::new();
    let mut rename_indices = Vec::new();
    for (index, change) in changes {
        indices.push(index);
        match change {
            Change::Move(row) => moves.push(row),
            Change::Follow(row) => follows.push(row),
            Change::Rename(row) => {
                rename_indices.push(index);
                renames.push(row);
            },
            Change::Remove(id) => removals.push(id),
        }
    }
    moves.extend(follows);
    let mut reservations = Vec::new();
    if !moves.is_empty() {
        let mut statement = db.prepare(
            "SELECT DISTINCT h.build_ticket FROM json_each(?) m
             JOIN held_findings h ON h.finding_id=json_extract(m.value,'$.identity')
             LEFT JOIN tickets t ON t.id=h.build_ticket
             WHERE h.build_ticket!='' AND (t.state IN ('assigned','checkpointed') OR t.id IS NULL)
             ORDER BY h.build_ticket",
        )?;
        let mut affected = statement.query([json!(moves).to_string()])?;
        while let Some(row) = affected.next()? {
            reservations.push(row.get::<_, String>(0)?);
        }
    }
    Ok(
        json!({"changed":indices,"renamed":rename_indices,"reservations":reservations,
              "moves":moves,"renames":renames,"removals":removals}),
    )
}
