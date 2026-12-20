//! Save reservation progress. The caller runs Berth and checks phase ownership.

use rusqlite::Connection;
use rusqlite::params_from_iter;

use super::store::Reply;
use super::store::WriteError;

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    let sql = match action {
        "berth-drops-table" => {
            "CREATE TABLE IF NOT EXISTS pending_ticket_drops (ticket TEXT PRIMARY KEY REFERENCES \
             tickets(id), run TEXT NOT NULL, phase_run TEXT NOT NULL DEFAULT '', phase TEXT NOT \
             NULL DEFAULT '')"
        },
        "berth-queue-drop" => {
            "INSERT OR IGNORE INTO pending_ticket_drops(ticket,run) VALUES (?,?)"
        },
        "berth-pending-phase" => {
            "UPDATE pending_ticket_drops SET phase_run=?,phase=? WHERE ticket=?"
        },
        "berth-drop-claim" => {
            "UPDATE ticket_berth_claims SET released=1 WHERE reservation=? AND ticket=?"
        },
        "berth-finish-drop" => {
            "DELETE FROM pending_ticket_drops WHERE ticket=?"
        },
        "berth-finish-phase" => {
            "UPDATE pending_ticket_drops SET phase_run='',phase='' WHERE ticket=?"
        },
        "berth-claims-table" => {
            "CREATE TABLE IF NOT EXISTS ticket_berth_claims (reservation TEXT PRIMARY KEY, \
             ticket TEXT NOT NULL REFERENCES tickets(id), worktree TEXT NOT NULL, released \
             INTEGER NOT NULL DEFAULT 0 CHECK(released IN (0,1)))"
        },
        "berth-claims-index" => {
            "CREATE INDEX IF NOT EXISTS pending_ticket_berth_claims ON \
             ticket_berth_claims(ticket) WHERE released=0"
        },
        "berth-save-claim" => {
            "INSERT INTO ticket_berth_claims(reservation,ticket,worktree) VALUES (?,?,?)"
        },
        "berth-work-table" => {
            "CREATE TABLE IF NOT EXISTS ticket_berth_claim_work (reservation TEXT PRIMARY KEY \
             REFERENCES ticket_berth_claims(reservation), directory TEXT NOT NULL, work_name \
             TEXT NOT NULL)"
        },
        "berth-save-work" => {
            "INSERT OR IGNORE INTO ticket_berth_claim_work VALUES (?,?,?)"
        },
        "berth-worktrees-table" => {
            "CREATE TABLE IF NOT EXISTS ticket_berth_worktrees (ticket TEXT PRIMARY KEY \
             REFERENCES tickets(id), worktree TEXT NOT NULL)"
        },
        "berth-save-worktree" => {
            "INSERT INTO ticket_berth_worktrees VALUES (?,?) ON CONFLICT(ticket) DO NOTHING"
        },
        "berth-releases-table" => {
            "CREATE TABLE IF NOT EXISTS ticket_berth_releases (reservation TEXT PRIMARY KEY, \
             ticket TEXT NOT NULL REFERENCES tickets(id), worktree TEXT NOT NULL)"
        },
        "berth-save-release" => {
            "INSERT OR IGNORE INTO ticket_berth_releases VALUES (?,?,?)"
        },
        "berth-release-claim" => {
            "UPDATE ticket_berth_claims SET released=1 WHERE reservation=?"
        },
        "berth-clear-phase" => {
            "UPDATE tickets SET reservation_session_dir='',reservation_phase='' WHERE id=? AND \
             reservation_session_dir=? AND reservation_phase=?"
        },
        "berth-finish-release" => {
            "DELETE FROM ticket_berth_releases WHERE reservation=?"
        },
        _ => return Err(WriteError::Refused("unknown reservation operation".into())),
    };
    let values: Vec<String> = serde_json::from_str(input)?;
    db.execute(sql, params_from_iter(values))?;
    Ok(Reply::Applied)
}
