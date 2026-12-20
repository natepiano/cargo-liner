//! Decide which findings leave a ticket before the writer takes its lock.

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::error::Error;
use std::path::Path;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde_json::Value;
use serde_json::json;

use super::edits;
use super::yield_couplings;
use crate::finding_source;
use crate::finding_source::FindingSource;
use crate::footprint::FootprintBase;
use crate::footprint::FootprintReader;
use crate::ledger_read;
use crate::ledger_read::FindingEdit;
use crate::tip_view;

pub(super) struct Ticket {
    pub(super) state:    String,
    pub(super) kind:     String,
    base:                String,
    files:               String,
    pub(super) ids:      Vec<String>,
    pub(super) revision: i64,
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
        revision: row.get(5)?,
    })
}

fn synced(db: &Connection) -> Result<String, Box<dyn Error>> {
    db.query_row("SELECT tip FROM sync WHERE id=1", [], |row| row.get(0))
        .optional()?
        .ok_or_else(|| "no synced tip; run set-tip first".into())
}

pub(super) fn path(
    db: &Connection,
    repo: &Path,
    id: &str,
    path: &str,
) -> Result<Value, Box<dyn Error>> {
    if path.starts_with('/') || tip_view::path_parts(path).any(|part| part == "..") {
        return Err(format!("path must be relative to the repository: {path}").into());
    }
    let mut path = tip_view::path_parts(path).collect::<Vec<_>>().join("/");
    if path.is_empty() {
        path.push('.');
    }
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
        return Ok(json!({"status":"matching","freed":[],"kept":ticket.ids}));
    }
    if ticket.kind != "proposal" {
        if !serde_json::from_str::<Vec<String>>(&ticket.files)?.contains(&path) {
            return Err(format!("{id}: {path} is not in ticket files").into());
        }
        return Ok(
            json!({"status":"ready","revision":ticket.revision,"path":path,"freed":[],"kept":ticket.ids}),
        );
    }
    let mut query = db.prepare("SELECT path FROM held_findings WHERE finding_id=?")?;
    let mut freed = Vec::new();
    let mut kept = Vec::new();
    for identity in ticket.ids {
        let file: String = query
            .query_row([&identity], |row| row.get(0))
            .optional()?
            .ok_or_else(|| format!("unknown held finding {identity}"))?;
        if file == path {
            freed.push(identity);
        } else {
            kept.push(identity);
        }
    }
    if freed.is_empty() {
        return Err(format!("{id}: no finding of the ticket is at {path}").into());
    }
    if kept.is_empty() {
        return Err(format!("{id}: {path} holds every finding the ticket has left; drop the ticket with style_ledger.py ticket drop").into());
    }
    let commit = if ticket.base.is_empty() {
        synced(db)?
    } else {
        ticket.base
    };
    let reasons = yield_couplings::read(db, repo, &commit, &freed, &kept)?;
    if !reasons.is_empty() {
        return Err(format!("{id}: a kept finding can need a finding at {path}, so the ticket cannot yield it; drop the ticket instead: {}",reasons.join(" | ")).into());
    }
    Ok(
        json!({"status":"ready","revision":ticket.revision,"path":path,"freed":freed,"kept":kept,"commit":commit}),
    )
}

pub(super) fn findings(
    db: &Connection,
    repo: &Path,
    id: &str,
    identities: &[String],
) -> Result<Value, Box<dyn Error>> {
    if identities.is_empty() {
        return Err(format!("{id}: name at least one finding to yield").into());
    }
    let ticket = ticket(db, id)?;
    let mut query = db.prepare("SELECT finding_id FROM ticket_finding_yields WHERE ticket=?")?;
    let mut recorded = query
        .query_map([id], |row| row.get::<_, String>(0))?
        .collect::<Result<HashSet<_>, _>>()?;
    let named = identities
        .iter()
        .filter(|name| recorded.insert((*name).clone()))
        .cloned()
        .collect::<Vec<_>>();
    if named.is_empty() {
        return Ok(json!({"status":"matching","freed":[],"kept":ticket.ids}));
    }
    if ticket.state != "assigned" || ticket.kind != "proposal" {
        return Err(format!("{id}: yielding findings requires an assigned proposal ticket").into());
    }
    let members = ticket.ids.iter().collect::<HashSet<_>>();
    for identity in &named {
        if !members.contains(identity) {
            return Err(format!("{identity}: finding does not belong to ticket {id}").into());
        }
    }
    let tip = synced(db)?;
    let tree = format!("{tip}^{{tree}}");
    let status = finding_source::git(repo, "cat-file", &["-e", &tree])?.status;
    if !status.success() {
        return Err(format!(
            "git cat-file failed (exit {}) ('-e', '{tree}')",
            status.code().unwrap_or(-1)
        )
        .into());
    }
    let paths = edit_paths(db, repo, &ticket, &tip)?;
    let released = edits::closure(ticket.ids.iter().map(String::as_str), named.clone(), &paths)?;
    if released.len() == ticket.ids.len() {
        return Err(format!(
            "{id}: the yield frees every finding; drop the ticket with style_ledger.py ticket drop"
        )
        .into());
    }
    let ids = released
        .iter()
        .map(|(identity, _)| identity)
        .collect::<HashSet<_>>();
    let kept = ticket
        .ids
        .iter()
        .filter(|identity| !ids.contains(identity))
        .collect::<Vec<_>>();
    let freed = released
        .iter()
        .map(|(identity, reason)| json!({"finding_id":identity,"reason":reason}))
        .collect::<Vec<_>>();
    Ok(
        json!({"status":"ready","revision":ticket.revision,"tip":tip,"base":ticket.base,"named":named,"paths":paths,"freed":freed,"kept":kept}),
    )
}

fn edit_paths(
    db: &Connection,
    repo: &Path,
    ticket: &Ticket,
    tip: &str,
) -> Result<BTreeMap<String, Vec<String>>, Box<dyn Error>> {
    let mut query =
        db.prepare("SELECT path,kind,before,after FROM held_findings WHERE finding_id=?")?;
    let mut edits = Vec::new();
    for identity in &ticket.ids {
        let row = query
            .query_row([identity], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    FindingEdit {
                        kind:   row.get::<_, String>(1)?.into(),
                        before: row.get(2)?,
                        after:  row.get(3)?,
                    },
                ))
            })
            .optional()?
            .ok_or_else(|| format!("unknown held finding {identity}"))?;
        edits.push(row);
    }
    let base = if ticket.base.is_empty() {
        FootprintBase::SyncedOnly
    } else {
        FootprintBase::WithBase(ticket.base.clone())
    };
    let mut source = FindingSource::open(repo)?;
    let mut reader = FootprintReader::new(repo, tip.to_owned(), base)?;
    reader.prepare_edits(
        edits.iter().map(|(path, edit)| (path.as_str(), edit)),
        &mut source,
    )?;
    let mut paths = BTreeMap::new();
    for (identity, (path, edit)) in ticket.ids.iter().zip(edits) {
        let needs = ledger_read::read_needs(db, identity)?;
        let footprint = reader.edit_paths(&path, &edit, &needs, &mut source)?;
        paths.insert(identity.clone(), footprint.files().to_vec());
    }
    Ok(paths)
}
