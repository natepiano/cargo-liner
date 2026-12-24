//! Read ticket membership and batch companions in the finding snapshot.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::btree_map::Entry;
use std::collections::hash_map;
use std::error::Error;
use std::rc::Rc;

use rusqlite::CachedStatement;
use rusqlite::Connection;
use rusqlite::Error as SqliteError;
use rusqlite::Row;
use rusqlite::params;
use serde_json::Error as JsonError;

use crate::binding;
use crate::binding::Pair;
use crate::facts;
use crate::ledger_read;
use crate::ledger_read::LedgerReadFailure;
use crate::rename_admission::BindingRename;
use crate::rename_admission::OwnedRename;

#[derive(Hash)]
pub(crate) enum BuildComparison {
    NotBinding,
    NoBase,
    MissingTicket(String),
    Ticket {
        ticket: Rc<TicketComparison>,
        rename: OwnedRename,
    },
}

#[derive(Hash)]
pub(crate) struct TicketComparison {
    pub(crate) id:      String,
    pub(crate) base:    String,
    pub(crate) members: Vec<TicketRename>,
}

#[derive(Hash)]
pub(crate) struct TicketRename {
    pub(crate) kind:   String,
    pub(crate) before: String,
    pub(crate) after:  String,
    pub(crate) line:   usize,
    pub(crate) text:   String,
}

pub(crate) struct AppliedTickets<'a> {
    connection:  &'a Connection,
    target:      &'a str,
    linked:      LinkedTickets,
    comparisons: BTreeMap<(String, String), Rc<TicketComparison>>,
}

/// The merged tickets at the target checkpoint, by each finding they hold.
///
/// One read replaces a scan of every ticket for each finding without a build ticket.
enum LinkedTickets {
    Unread,
    Read(HashMap<String, Rc<EligibleTicket>>),
}

struct EligibleTicket {
    id:         String,
    base:       String,
    branch:     String,
    checkpoint: String,
    rules:      String,
}

enum Projection {
    DirectTicket,
    LinkedTickets,
    Members,
}

impl Projection {
    fn prepare<'connection>(
        &self,
        connection: &'connection Connection,
    ) -> Result<CachedStatement<'connection>, LedgerReadFailure> {
        let sql = match self {
            Self::DirectTicket => {
                "SELECT id, base, branch, checkpoint, rules FROM tickets WHERE id = ?1"
            },
            // A text value is the only kind equal to a bound finding id.
            Self::LinkedTickets => {
                "SELECT f.value AS finding, t.id AS id, t.base AS base, t.branch AS branch, \
                        t.checkpoint AS checkpoint, t.rules AS rules \
                 FROM tickets t JOIN json_each(t.finding_ids) f \
                 WHERE t.state = 'merged' AND t.checkpoint = ?1 AND t.base <> '' \
                   AND f.type = 'text' \
                 ORDER BY t.id"
            },
            Self::Members => {
                "SELECT h.finding_id, h.kind, h.before, h.after, h.line, h.text \
                 FROM tickets t JOIN json_each(t.finding_ids) f \
                 JOIN held_findings h ON h.finding_id = f.value \
                 WHERE h.path = ?1 AND (t.id = ?2 OR (\
                     ?3 AND t.id IN (SELECT ticket FROM bulk_workspace_tickets WHERE batch = \
                         (SELECT batch FROM bulk_workspace_tickets WHERE ticket = ?2)) \
                     AND t.state IN ('checkpointed', 'merged') AND t.base = ?4 \
                     AND t.branch = ?5 AND t.checkpoint = ?6 AND t.rules = ?7)) \
                 ORDER BY t.id, h.finding_id"
            },
        };
        connection
            .prepare_cached(sql)
            .map_err(|source| self.failure(source))
    }

    const fn failure(&self, source: SqliteError) -> LedgerReadFailure {
        let projection = match self {
            Self::DirectTicket => "direct build ticket",
            Self::LinkedTickets => "linked build ticket",
            Self::Members => "build ticket members",
        };
        LedgerReadFailure::TicketProjection { projection, source }
    }
}

impl<'a> AppliedTickets<'a> {
    pub(crate) const fn new(connection: &'a Connection, target: &'a str) -> Self {
        Self {
            connection,
            target,
            linked: LinkedTickets::Unread,
            comparisons: BTreeMap::new(),
        }
    }

    pub(crate) fn binding_renames(
        &self,
        id: &str,
        paths: &[String],
    ) -> Result<BTreeMap<String, Vec<OwnedRename>>, Box<dyn Error>> {
        let projection = Projection::DirectTicket;
        let mut statement = projection.prepare(self.connection)?;
        let mut rows = statement.query([id])?;
        let ticket = EligibleTicket::read(
            rows.next()?.ok_or_else(|| format!("unknown ticket {id}"))?,
            &projection,
        )?;
        let mut groups = BTreeMap::new();
        for path in paths {
            if groups.contains_key(path) {
                continue;
            }
            let mut renames = Vec::new();
            for member in ticket.members(self.connection, self.target, path)? {
                if let Pair::Local(rename) = binding::read_pair(
                    &member.kind,
                    &member.before,
                    &member.after,
                    member.line,
                    &member.text,
                ) {
                    renames.push(OwnedRename::from(&rename));
                }
            }
            groups.insert(path.clone(), renames);
        }
        Ok(groups)
    }

    /// The lowest merged ticket at the target checkpoint that holds `finding`.
    fn linked_ticket(
        &mut self,
        finding: &str,
    ) -> Result<Option<Rc<EligibleTicket>>, LedgerReadFailure> {
        let tickets = match &self.linked {
            LinkedTickets::Read(tickets) => return Ok(tickets.get(finding).map(Rc::clone)),
            LinkedTickets::Unread => self.read_linked_tickets()?,
        };
        let ticket = tickets.get(finding).map(Rc::clone);
        self.linked = LinkedTickets::Read(tickets);
        Ok(ticket)
    }

    fn read_linked_tickets(
        &self,
    ) -> Result<HashMap<String, Rc<EligibleTicket>>, LedgerReadFailure> {
        let projection = Projection::LinkedTickets;
        let mut statement = projection.prepare(self.connection)?;
        let mut rows = statement
            .query([self.target])
            .map_err(|source| projection.failure(source))?;
        let mut tickets = HashMap::new();
        while let Some(row) = rows.next().map_err(|source| projection.failure(source))? {
            let finding: String = row
                .get("finding")
                .map_err(|source| projection.failure(source))?;
            // Rows come in ticket order, so the first ticket for a finding is the lowest.
            if let hash_map::Entry::Vacant(entry) = tickets.entry(finding) {
                let _ = entry.insert(Rc::new(EligibleTicket::read(row, &projection)?));
            }
        }
        Ok(tickets)
    }

    pub(crate) fn read(
        &mut self,
        finding: &str,
        path: &str,
        build_ticket: &str,
        rename: &BindingRename<'_>,
    ) -> Result<BuildComparison, LedgerReadFailure> {
        let ticket = if build_ticket.is_empty() {
            let Some(ticket) = self.linked_ticket(finding)? else {
                return Ok(BuildComparison::NoBase);
            };
            ticket
        } else {
            if let Some(ticket) = self
                .comparisons
                .get(&(build_ticket.to_owned(), path.to_owned()))
            {
                return Ok(BuildComparison::Ticket {
                    ticket: Rc::clone(ticket),
                    rename: OwnedRename::from(rename),
                });
            }
            let projection = Projection::DirectTicket;
            let mut statement = projection.prepare(self.connection)?;
            let mut rows = statement
                .query([build_ticket])
                .map_err(|source| projection.failure(source))?;
            let Some(row) = rows.next().map_err(|source| projection.failure(source))? else {
                return Ok(BuildComparison::MissingTicket(build_ticket.to_owned()));
            };
            Rc::new(EligibleTicket::read(row, &projection)?)
        };
        if ticket.base.is_empty() {
            return Ok(BuildComparison::NoBase);
        }
        let key = (ticket.id.clone(), path.to_owned());
        let comparison = match self.comparisons.entry(key) {
            Entry::Occupied(entry) => Rc::clone(entry.get()),
            Entry::Vacant(entry) => {
                let members = ticket.members(self.connection, self.target, path)?;
                let comparison = Rc::new(TicketComparison {
                    id: ticket.id.clone(),
                    base: ticket.base.clone(),
                    members,
                });
                Rc::clone(entry.insert(comparison))
            },
        };
        Ok(BuildComparison::Ticket {
            ticket: comparison,
            rename: OwnedRename::from(rename),
        })
    }
}

impl EligibleTicket {
    fn read(row: &Row<'_>, projection: &Projection) -> Result<Self, LedgerReadFailure> {
        let id: String = row.get("id").map_err(|source| projection.failure(source))?;
        let field = |name| ledger_read::read_column(row, "tickets", &id, name);
        let base = field("base")?;
        let branch = field("branch")?;
        let checkpoint = field("checkpoint")?;
        let rules = field("rules")?;
        Ok(Self {
            id,
            base,
            branch,
            checkpoint,
            rules,
        })
    }

    fn members(
        &self,
        connection: &Connection,
        target: &str,
        path: &str,
    ) -> Result<Vec<TicketRename>, LedgerReadFailure> {
        let ticket = self;
        let at_checkpoint = ticket.checkpoint == target;
        let rules = if at_checkpoint {
            ticket.serialized_rules()?
        } else {
            String::new()
        };
        let mut statement = Projection::Members.prepare(connection)?;
        let mut rows = statement
            .query(params![
                path,
                ticket.id,
                at_checkpoint,
                ticket.base,
                ticket.branch,
                target,
                rules
            ])
            .map_err(|source| Projection::Members.failure(source))?;
        let mut members = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|source| Projection::Members.failure(source))?
        {
            members.push(TicketRename::read(row)?);
        }
        Ok(members)
    }

    fn serialized_rules(&self) -> Result<String, LedgerReadFailure> {
        let invalid =
            |error: JsonError| ledger_read::invalid_row("tickets", &self.id, "rules", &error);
        let rules: Vec<String> = serde_json::from_str(&self.rules).map_err(invalid)?;
        let parts = rules
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        facts::python_ascii_json(&format!("[{}]", parts.join(", "))).map_err(invalid)
    }
}

impl TicketRename {
    fn read(row: &Row<'_>) -> Result<Self, LedgerReadFailure> {
        let id: String = row
            .get("finding_id")
            .map_err(|source| Projection::Members.failure(source))?;
        let field = |name| ledger_read::read_column(row, "held_findings", &id, name);
        Ok(Self {
            kind:   field("kind")?,
            before: field("before")?,
            after:  field("after")?,
            line:   ledger_read::read_finding_line(row, &id)?,
            text:   field("text")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use rusqlite::Connection;

    use super::AppliedTickets;

    #[test]
    fn a_released_finding_takes_the_lowest_merged_ticket_at_the_target()
    -> Result<(), Box<dyn Error>> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE tickets (id TEXT PRIMARY KEY, base TEXT, branch TEXT, checkpoint TEXT,
                                   rules TEXT, state TEXT, finding_ids TEXT);
             INSERT INTO tickets VALUES
               ('20', 'base', 'side', 'tip', '[]', 'merged', '[\"f\", \"g\"]'),
               ('10', 'base', 'side', 'tip', '[]', 'merged', '[\"f\"]'),
               ('05', 'base', 'side', 'older', '[]', 'merged', '[\"f\", \"g\"]'),
               ('07', '', 'side', 'tip', '[]', 'merged', '[\"g\"]'),
               ('08', 'base', 'side', 'tip', '[]', 'checkpointed', '[\"g\"]'),
               ('09', 'base', 'side', 'tip', '[]', 'merged', '[3]');",
        )?;
        let mut tickets = AppliedTickets::new(&connection, "tip");

        for (finding, expected) in [("f", Some("10")), ("g", Some("20")), ("3", None)] {
            let ticket = tickets.linked_ticket(finding)?;
            assert_eq!(
                ticket.as_deref().map(|ticket| ticket.id.as_str()),
                expected,
                "{finding}"
            );
        }
        Ok(())
    }
}
