//! Read refill tickets and their saved inputs.

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::path::PathBuf;

use rusqlite::Connection;
use rusqlite::Row;
use serde::Deserialize;
use serde::Serialize;

use super::LedgerReadFailure;
use super::constants::TICKET_COLUMNS;
use super::invalid_row;
use crate::queue::reply::ProposalDecisions;
use crate::queue::reply::RuleCoordinate;
use crate::queue::reply::Ticket;
use crate::queue::reply::TicketKind;
use crate::queue::reply::TicketWork;
use crate::rule_snapshot::Family;

pub(crate) struct UnitTickets {
    pub(crate) open:   Vec<StoredTicket>,
    pub(crate) queued: Vec<StoredTicket>,
}

pub(crate) struct StoredTicket {
    pub(crate) id:          String,
    pub(crate) kind:        TicketKind,
    pub(crate) family:      Family,
    pub(crate) member:      String,
    pub(crate) files:       Vec<String>,
    pub(crate) rules:       Vec<String>,
    pub(crate) rule:        String,
    pub(crate) state:       TicketState,
    pub(crate) base:        String,
    pub(crate) checkpoint:  String,
    pub(crate) branch:      String,
    pub(crate) finding_ids: Vec<String>,
    sites:                  Vec<RuleCoordinate>,
    cells:                  Vec<(String, String)>,
    proposal:               String,
    proposals:              Vec<PathBuf>,
}

/// The lifecycle state stored in the ledger.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TicketState {
    Queued,
    Assigned,
    Checkpointed,
    Merged,
    Dropped,
}

impl TicketState {
    pub(crate) fn read(connection: &Connection, id: &str) -> Result<Self, LedgerReadFailure> {
        let mut statement = connection.prepare_cached("SELECT state FROM tickets WHERE id=?1")?;
        let mut rows = statement.query([id])?;
        let row = rows
            .next()?
            .ok_or_else(|| invalid_row("tickets", id, "id", &"unknown ticket"))?;
        text_field(row, "state", id)
    }
}

impl UnitTickets {
    pub(crate) fn read(connection: &Connection, unit: &str) -> Result<Self, LedgerReadFailure> {
        let mut statement = connection.prepare(&format!(
            "SELECT {TICKET_COLUMNS} FROM tickets
             WHERE unit=?1 AND state IN ('queued','assigned','checkpointed') ORDER BY created_at,id"
        ))?;
        let mut rows = statement.query([unit])?;
        let mut tickets = Self {
            open:   Vec::new(),
            queued: Vec::new(),
        };
        while let Some(row) = rows.next()? {
            let ticket = StoredTicket::read(connection, row)?;
            if ticket.state == TicketState::Queued {
                tickets.queued.push(ticket);
            } else {
                tickets.open.push(ticket);
            }
        }
        Ok(tickets)
    }
}

impl StoredTicket {
    pub(crate) fn by_id(connection: &Connection, id: &str) -> Result<Self, LedgerReadFailure> {
        let mut statement = connection
            .prepare_cached(&format!("SELECT {TICKET_COLUMNS} FROM tickets WHERE id=?1"))?;
        let mut rows = statement.query([id])?;
        let Some(row) = rows.next()? else {
            return Err(invalid_row("tickets", id, "id", &"unknown ticket"));
        };
        Self::read(connection, row)
    }

    pub(crate) fn predecessor_commits(
        &self,
        connection: &Connection,
    ) -> Result<Vec<String>, LedgerReadFailure> {
        let mut statement = connection.prepare_cached(
            "SELECT peer.checkpoint FROM ticket_predecessors p JOIN tickets peer
             ON peer.id=CASE WHEN p.ticket=?1 THEN p.predecessor ELSE p.ticket END
             WHERE (p.ticket=?1 OR p.predecessor=?1) AND peer.checkpoint<>''",
        )?;
        let commits = statement
            .query_map([&self.id], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(commits)
    }

    fn read(connection: &Connection, row: &Row<'_>) -> Result<Self, LedgerReadFailure> {
        let id: String = row.get("id")?;
        let proposal: String = row.get("proposal")?;
        let mut statement = connection.prepare_cached(
            "SELECT proposal FROM ticket_proposals WHERE ticket=?1 ORDER BY proposal",
        )?;
        let mut proposals = statement
            .query_map([&id], |row| row.get::<_, String>(0).map(PathBuf::from))?
            .collect::<Result<Vec<_>, _>>()?;
        if proposals.is_empty() && !proposal.is_empty() {
            proposals.push(PathBuf::from(&proposal));
        }
        Ok(Self {
            kind: text_field(row, "kind", &id)?,
            family: text_field(row, "family", &id)?,
            member: row.get("crate")?,
            files: json_field(row, "files", &id)?,
            rules: json_field(row, "rules", &id)?,
            rule: row.get("rule")?,
            state: text_field(row, "state", &id)?,
            base: row.get("base")?,
            checkpoint: row.get("checkpoint")?,
            branch: row.get("branch")?,
            finding_ids: json_field(row, "finding_ids", &id)?,
            sites: json_field(row, "sites", &id)?,
            cells: json_field(row, "cells", &id)?,
            proposal,
            proposals,
            id,
        })
    }

    pub(crate) fn selection(&self) -> Ticket {
        let work = match self.kind {
            TicketKind::Read => TicketWork::Read {
                rules: self.rules.clone(),
            },
            TicketKind::Listed => TicketWork::Listed {
                rule:  self.rule.clone(),
                rules: self.rules.clone(),
                sites: self
                    .sites
                    .iter()
                    .map(|site| site.coordinate.clone())
                    .collect(),
            },
            TicketKind::Structure => TicketWork::Structure {
                rules: self.rules.clone(),
                sites: self.sites.clone(),
                cells: self.cells.clone(),
            },
            TicketKind::Proposal => TicketWork::Proposal {
                rules:     self.rules.clone(),
                decisions: ProposalDecisions {
                    proposal:    PathBuf::from(&self.proposal),
                    proposals:   self.proposals.clone(),
                    finding_ids: self.finding_ids.clone(),
                },
            },
        };
        Ticket {
            family: self.family,
            member: self.member.clone(),
            files: self.files.clone(),
            work,
        }
    }

    /// Every decision the ticket builds, the primary decision first, as `ticket_origin` issues.
    pub(crate) fn issues(&self) -> Vec<PathBuf> {
        std::iter::once(PathBuf::from(&self.proposal))
            .chain(
                self.proposals
                    .iter()
                    .filter(|issue| issue.as_os_str() != self.proposal.as_str())
                    .cloned(),
            )
            .collect()
    }

    pub(crate) fn assignment_paths(
        &self,
        connection: &Connection,
    ) -> Result<HashSet<String>, LedgerReadFailure> {
        let yielded = yielded_paths(connection, &self.id)?;
        Ok(widened_paths(connection, &self.id)?
            .into_iter()
            .map(|widened| widened.path)
            .chain(
                self.files
                    .iter()
                    .filter(|path| !yielded.contains(*path))
                    .cloned(),
            )
            .collect())
    }
}

/// One `ticket_widened_paths` row: a path outside the findings that a proposal ticket edits.
#[derive(Serialize)]
pub(crate) struct WidenedPath {
    path:       String,
    reason:     String,
    widened_by: String,
    widened_at: String,
}

/// The ticket's widened paths, in path order.
pub(crate) fn widened_paths(
    connection: &Connection,
    id: &str,
) -> Result<Vec<WidenedPath>, LedgerReadFailure> {
    let mut statement = connection.prepare_cached(
        "SELECT path, reason, widened_by, widened_at FROM ticket_widened_paths
         WHERE ticket=?1 ORDER BY path",
    )?;
    let widened = statement
        .query_map([id], |row| {
            Ok(WidenedPath {
                path:       row.get(0)?,
                reason:     row.get(1)?,
                widened_by: row.get(2)?,
                widened_at: row.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(widened)
}

/// The paths that the ticket yielded to another ticket.
pub(crate) fn yielded_paths(
    connection: &Connection,
    id: &str,
) -> Result<HashSet<String>, LedgerReadFailure> {
    let mut statement =
        connection.prepare_cached("SELECT path FROM ticket_yields WHERE ticket=?1")?;
    let yielded = statement
        .query_map([id], |row| row.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    Ok(yielded)
}

/// The rule pins that the ticket row stores, by rule.
pub(crate) fn rule_blobs(
    connection: &Connection,
    id: &str,
) -> Result<BTreeMap<String, String>, LedgerReadFailure> {
    let mut statement = connection.prepare_cached("SELECT rule_blobs FROM tickets WHERE id=?1")?;
    let mut rows = statement.query([id])?;
    let Some(row) = rows.next()? else {
        return Err(invalid_row("tickets", id, "id", &"unknown ticket"));
    };
    json_field(row, "rule_blobs", id)
}

/// The pinned rule text that the ledger stores for the blob.
pub(crate) fn rule_text(
    connection: &Connection,
    blob: &str,
) -> Result<PinnedText, LedgerReadFailure> {
    let mut statement = connection.prepare_cached("SELECT text FROM rule_texts WHERE blob=?1")?;
    let mut rows = statement.query([blob])?;
    Ok(match rows.next()? {
        Some(row) => PinnedText::Stored(row.get(0)?),
        None => PinnedText::Missing,
    })
}

/// Whether the ledger stores a pinned rule text.
pub(crate) enum PinnedText {
    Stored(Vec<u8>),
    Missing,
}

pub(crate) fn next_id(connection: &Connection) -> Result<i64, LedgerReadFailure> {
    let legacy: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM tickets WHERE id GLOB '*[^0-9]*')",
        [],
        |row| row.get(0),
    )?;
    if legacy {
        return Err(invalid_row(
            "tickets",
            "id",
            "id",
            &"legacy ticket ids remain; run migrate-staff-ids before creating tickets",
        ));
    }
    let id: i64 = connection.query_row(
        "SELECT max(value,coalesce((SELECT max(CAST(id AS INTEGER)) FROM tickets WHERE id!=''),0))+1
         FROM ticket_counter WHERE id=1", [], |row| row.get(0),
    )?;
    Ok(id)
}

fn json_field<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    column: &'static str,
    id: &str,
) -> Result<T, LedgerReadFailure> {
    let text: String = row.get(column)?;
    serde_json::from_str(&text).map_err(|error| invalid_row("tickets", id, column, &error))
}

fn text_field<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    column: &'static str,
    id: &str,
) -> Result<T, LedgerReadFailure> {
    let text: String = row.get(column)?;
    T::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(&text))
        .map_err(|error| invalid_row("tickets", id, column, &error))
}
