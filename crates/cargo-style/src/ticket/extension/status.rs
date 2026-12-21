//! Keep the first processing result and the latest complete split.

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;

use super::store::Reply;
use super::store::WriteError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Split {
    unit:        String,
    measured_at: String,
    ready:       i64,
    changed:     i64,
    structure:   i64,
    other:       i64,
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "tip-done" => {
            let tip: [String; 3] = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO processed_tips(tip,processed_at,reason) VALUES (?,?,?)
                 ON CONFLICT(tip) DO NOTHING",
                tip,
            )?;
        },
        "split" => {
            let row: Split = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO refill_results(unit,at,outcome,split_at,ready,changed,structure,other)
                 VALUES (?,'','',?,?,?,?,?) ON CONFLICT(unit) DO UPDATE SET
                 split_at=excluded.split_at,ready=excluded.ready,changed=excluded.changed,
                 structure=excluded.structure,other=excluded.other",
                params![
                    row.unit,
                    row.measured_at,
                    row.ready,
                    row.changed,
                    row.structure,
                    row.other
                ],
            )?;
        },
        _ => return Err(WriteError::Refused("unknown status operation".into())),
    }
    Ok(Reply::Applied)
}
