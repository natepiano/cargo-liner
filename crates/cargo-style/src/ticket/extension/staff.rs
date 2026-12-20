//! Replace ledger keys after the caller publishes the corresponding file references.

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;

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
