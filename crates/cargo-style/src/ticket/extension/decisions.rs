//! Decide ledger operations on the connection that owns the transaction.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::Value;
use serde_json::json;

use super::create::TicketDraft;
use super::pins;
use super::reservation;
use super::staff;
use super::store::WriteError;

pub(super) fn decide(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-publication" => super::publication_check::read(db, request),
        "decide-history" => super::history::decide(db, request),
        "decide-checkpoint" => {
            let [request]: [super::checkpoint::Request; 1] = serde_json::from_str(request)?;
            request.read(db)
        },
        name if name.starts_with("decide-finding-") => super::findings::decide(db, name, request),
        name if name.starts_with("decide-record-") => super::record::decide(db, name, request),
        "decide-handoff" => {
            let [request]: [super::handoff::Request; 1] = serde_json::from_str(request)?;
            request.read(db)
        },
        "decide-coverage" => {
            let [request]: [super::coverage::Request; 1] = serde_json::from_str(request)?;
            request.read(db)
        },
        name if name.starts_with("decide-reservation-") => reservation::read(db, name, request),
        "decide-add" => {
            let (draft, extra): (TicketDraft, bool) = serde_json::from_str(request)?;
            Ok(json!(draft.admit(
                db,
                &serde_json::from_str::<Vec<String>>(&draft.rules)?,
                &serde_json::from_str::<Vec<String>>(&draft.finding_ids)?,
                extra
            )?))
        },
        name if name.starts_with("decide-staff-") => staff::decide(db, name, request),
        "decide-texts" | "decide-pin" => pins::read(db, action, request),
        "decide-revision" => {
            let [selection]: [bool; 1] = serde_json::from_str(request)?;
            if selection && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ledger_revision')",
                [], |row| row.get::<_, bool>(0))? {
                return Ok(Value::Null);
            }
            let revision = db
                .query_row(
                    "SELECT revision FROM ledger_revision WHERE id=1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            let missing = if selection {
                "ledger_revision: missing row 1"
            } else {
                "the ledger has no revision"
            };
            revision
                .map(Value::from)
                .ok_or_else(|| WriteError::Refused(missing.into()))
        },

        "decide-sync" => {
            let (tip, branch, ensure): (String, Option<String>, bool) =
                serde_json::from_str(request)?;
            let Some(name) = branch else {
                return Ok(Value::Null);
            };
            let normalized = format!(
                "refs/heads/{}",
                name.strip_prefix("refs/heads/").unwrap_or(&name)
            );
            if ensure
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sync WHERE id=1 AND tip=? AND style_branch=?)",
                    [&tip, &normalized],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(Value::Null);
            }
            Ok(json!(normalized))
        },

        _ => Err(WriteError::Refused("unknown ledger decision".into())),
    }
}
