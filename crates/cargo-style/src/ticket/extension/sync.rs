//! Record a sync and the units that need its result.

use rusqlite::Connection;
use rusqlite::params;

use super::store::Reply;
use super::store::WriteError;

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "set-tip" => {
            let [commit, branch, now]: [String; 3] = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO sync(id,tip,style_branch,synced_at) VALUES (1,?,?,?)
                 ON CONFLICT(id) DO UPDATE SET tip=excluded.tip,
                 style_branch=COALESCE(NULLIF(excluded.style_branch,''),sync.style_branch),
                 synced_at=excluded.synced_at",
                params![commit, branch, now],
            )?;
        },
        "wait-sync" => {
            let wait: [String; 3] = serde_json::from_str(input)?;
            db.execute("INSERT INTO sync_waits VALUES (?,?,?) ON CONFLICT(unit) DO NOTHING", wait)?;
        },
        "clear-sync" => {
            let unit: [String; 1] = serde_json::from_str(input)?;
            db.execute("DELETE FROM sync_waits WHERE unit=?", unit)?;
        },
        "ack-sync" => {
            let wait: [String; 2] = serde_json::from_str(input)?;
            db.execute("DELETE FROM sync_waits WHERE unit=? AND token=?", wait)?;
        },
        _ => return Err(WriteError::Refused("unknown sync operation".into())),
    }
    Ok(Reply::Applied)
}
