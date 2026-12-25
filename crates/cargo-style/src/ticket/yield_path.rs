//! Select the ticket members before a path yield needs Git.

use std::error::Error;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

pub(super) struct Ticket {
    pub(super) state:    String,
    pub(super) kind:     String,
    pub(super) base:     String,
    files:               String,
    pub(super) ids:      Vec<String>,
    pub(super) revision: u64,
}

pub(super) fn ticket(db: &Connection, id: &str) -> Result<Ticket, Box<dyn Error>> {
    let mut query = db.prepare(
        "SELECT state,kind,base,files,finding_ids,(SELECT revision FROM ledger_revision),
        EXISTS(SELECT 1 FROM ticket_publications WHERE ticket=?1) FROM tickets WHERE id=?1",
    )?;
    let mut rows = query.query([id])?;
    let row = rows.next()?.ok_or_else(|| format!("unknown ticket {id}"))?;
    if row.get::<_, bool>(6)? {
        return Err(format!("{id}: publication is pending").into());
    }
    Ok(Ticket {
        state:    row.get(0)?,
        kind:     row.get(1)?,
        base:     row.get(2)?,
        files:    row.get(3)?,
        ids:      serde_json::from_str(&row.get::<_, String>(4)?)?,
        revision: row.get::<_, i64>(5)?.try_into()?,
    })
}

pub(super) fn synced(db: &Connection) -> Result<String, Box<dyn Error>> {
    db.query_row("SELECT tip FROM sync WHERE id=1", [], |row| row.get(0))
        .optional()?
        .ok_or_else(|| "no synced tip; run set-tip first".into())
}

pub(super) enum PathYield {
    Local(Value),
    Proposal(ProposalYield),
}

#[derive(Deserialize, Serialize)]
pub(super) struct ProposalYield {
    pub(super) path:     String,
    pub(super) freed:    Vec<String>,
    pub(super) kept:     Vec<String>,
    pub(super) commit:   String,
    pub(super) revision: u64,
}

pub(super) fn select(db: &Connection, id: &str, path: String) -> Result<PathYield, Box<dyn Error>> {
    let ticket = ticket(db, id)?;
    if ticket.state != "assigned" {
        return Err(format!("{id}: cannot yield from {}", ticket.state).into());
    }
    if ticket.kind == "structure" {
        return Err(format!("{id}: cannot yield a structure ticket").into());
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ticket_yields WHERE ticket=? AND path=?)",
        [id, &path],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(PathYield::Local(
            json!({"status":"matching","freed":[],"kept":ticket.ids}),
        ));
    }
    if ticket.kind != "proposal" {
        if !serde_json::from_str::<Vec<String>>(&ticket.files)?.contains(&path) {
            return Err(format!("{id}: {path} is not in ticket files").into());
        }
        return Ok(PathYield::Local(
            json!({"status":"ready","revision":ticket.revision,"path":path,"freed":[],"kept":ticket.ids}),
        ));
    }
    let mut query = db.prepare("SELECT path,state FROM held_findings WHERE finding_id=?")?;
    let mut freed = Vec::new();
    let mut kept = Vec::new();
    let mut keeps_filed = false;
    for identity in ticket.ids {
        let (location, state): (String, String) = query
            .query_row([&identity], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?
            .ok_or_else(|| format!("unknown held finding {identity}"))?;
        if location == path {
            freed.push(identity);
        } else {
            keeps_filed |= state == "filed";
            kept.push(identity);
        }
    }
    if freed.is_empty() {
        return Err(format!("{id}: no finding of the ticket is at {path}").into());
    }
    // Only a filed finding gives the ticket a decision to apply.
    if !keeps_filed {
        return Err(format!("{id}: {path} holds every finding the ticket has left; drop the ticket with style_ledger.py ticket drop").into());
    }
    let commit = if ticket.base.is_empty() {
        synced(db)?
    } else {
        ticket.base
    };
    Ok(PathYield::Proposal(ProposalYield {
        path,
        freed,
        kept,
        commit,
        revision: ticket.revision,
    }))
}
