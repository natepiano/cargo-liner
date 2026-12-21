//! Run a ticket operation on the connection that owns the write lock.

use rusqlite::Connection;
use serde::Serialize;

use super::assignment;
use super::create::TicketDraft;
use super::edits;
use super::fold;
use super::held;
use super::maintenance;
use super::merge;
use super::publication;

pub(super) const PROTOCOL: i64 = 1;
const LEDGER_SCHEMA: i64 = 54;
const LEGACY_IDS: &str = "legacy ticket ids remain; run migrate-staff-ids before creating tickets";

#[derive(Debug, thiserror::Error)]
pub(super) enum WriteError {
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Reply {
    Reserved { id: String },
    Queued,
    Matching,
    Applied,
    Base { base: String },
}

pub(super) fn write(
    connection: &Connection,
    action: &str,
    input: &str,
) -> Result<Reply, WriteError> {
    let (count, version): (i64, Option<i64>) = connection.query_row(
        "SELECT count(*), min(version) FROM main.schema_version",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count != 1 || version != Some(LEDGER_SCHEMA) {
        return Err(WriteError::Refused(format!(
            "ticket writes require ledger schema {LEDGER_SCHEMA}"
        )));
    }
    match action {
        "fold" | "unfold" | "move-issue" | "duplicate" => fold::write(connection, action, input),
        "hold" => held::hold(connection, input),
        "follow" => held::follow(connection, input),
        "file-held" => held::file(connection, input),
        "replace-held" => held::replace(connection, input),
        "waive-held" => held::waive(connection, input),
        "unwaive-held" => held::unwaive(connection, input),
        "withdraw-superseded" | "finding-need" | "handoff" => {
            maintenance::write(connection, action, input)
        },
        "build-change" | "merge" | "share-checkpoint" | "release-berth" => {
            merge::write(connection, action, input)
        },
        "reserve-id" => reserve_id(connection),
        "prepare-publication" | "finish-publication" | "checkpoint" | "restore-checkpoint" => {
            publication::write(connection, action, input)
        },
        "yield-path" | "yield-findings" | "refuse" | "widen" => {
            edits::write(connection, action, input)
        },
        "add" => serde_json::from_str::<TicketDraft>(input)?.insert(connection),
        "assign" | "base" | "drop" | "recover" | "reservation" => {
            assignment::write(connection, action, input)
        },
        _ => Err(WriteError::Refused(format!(
            "unknown ticket operation {action}"
        ))),
    }
}

pub(super) fn check_ids(connection: &Connection) -> Result<(), WriteError> {
    if connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.tickets WHERE id GLOB '*[^0-9]*')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(WriteError::Refused(LEGACY_IDS.to_owned()));
    }
    Ok(())
}

fn reserve_id(connection: &Connection) -> Result<Reply, WriteError> {
    check_ids(connection)?;
    let number: i64 = connection.query_row(
        "UPDATE main.ticket_counter SET value=max(value,coalesce(
            (SELECT max(cast(id AS INTEGER)) FROM main.tickets
             WHERE id NOT GLOB '*[^0-9]*' AND id!=''),0))+1 WHERE id=1 RETURNING value",
        [],
        |row| row.get(0),
    )?;
    Ok(Reply::Reserved {
        id: number.to_string(),
    })
}
