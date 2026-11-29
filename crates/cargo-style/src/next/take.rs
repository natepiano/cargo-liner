//! Choose a queued or new ticket and record its effects.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;

use rusqlite::Connection;

use super::checkpoint::OpenTicketFootprints;
use super::reply::Effect;
use super::reply::NewTicket;
use super::reply::NextOutcome;
use super::reply::Note;
use super::reply::SelectedTicket;
use super::reply::TicketOrigin;
use super::state::NextState;
use super::sync;
use super::sync::MainChanges;
use crate::constants::UNCOVERED;
use crate::coverage::BaseJudgments;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::footprint::TicketReservation;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::tickets;
use crate::ledger_read::tickets::StoredTicket;
use crate::queue::busy::BusyFiles;
use crate::queue::busy::FileAvailability;
use crate::queue::ranking;
use crate::queue::ranking::RankAdmission;
use crate::queue::reply::Ticket;
use crate::queue::reply::TicketKind;
use crate::queue::reply::TicketWithSiteRules;
use crate::queue::request::QueueError;
use crate::queue::selection::SelectionWork;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::sites::Catalog;

pub(super) struct TicketSelection<'a, 'repo> {
    pub(super) connection:   &'a Connection,
    pub(super) state:        &'a NextState,
    pub(super) catalog:      &'a Catalog,
    pub(super) source:       &'a mut FindingSource<'repo>,
    pub(super) peers:        &'a OpenTicketFootprints,
    pub(super) busy:         &'a BusyFiles<'a>,
    pub(super) work:         SelectionWork,
    pub(super) changed:      &'a MainChanges,
    pub(super) unsynced:     HashMap<String, String>,
    pub(super) synced:       &'a str,
    pub(super) unit:         &'a CommitResolution,
    pub(super) style_branch: &'a str,
    pub(super) queued:       &'a [StoredTicket],
    pub(super) dropped:      &'a mut HashSet<String>,
    pub(super) effects:      &'a mut Vec<Effect>,
    pub(super) notes:        &'a mut Vec<Note>,
    pub(super) unclassified: usize,
}

impl TicketSelection<'_, '_> {
    pub(super) fn take(&mut self) -> Result<NextOutcome, QueueError> {
        let candidates = std::mem::take(&mut self.work.queue.tickets);
        let mut queued = self
            .queued
            .iter()
            .filter(|ticket| {
                self.state.queue.families.contains(&ticket.family)
                    && !self.dropped.contains(&ticket.id)
            })
            .collect::<Vec<_>>();
        let counts = &self.work.queue.blocked_counts;
        let order =
            |ticket: &&StoredTicket| counts.order(ticket.kind, ticket.family, &ticket.member);
        queued.sort_by_key(order);
        let deferred = queued.first().map_or(0, |first| {
            let priority = candidates
                .iter()
                .filter(|candidate| {
                    candidate.family == Family::Modules
                        || (first.kind != TicketKind::Structure
                            && ranking::family_rank(candidate.family)
                                < ranking::family_rank(first.family))
                })
                .map(|ticket| counts.order(ticket.work.kind(), ticket.family, &ticket.member))
                .min();
            priority.map_or(queued.len(), |priority| {
                queued.partition_point(|ticket| order(ticket) <= priority)
            })
        });
        if let Some(outcome) = self.take_queued(&queued[..deferred])? {
            return Ok(outcome);
        }
        if self.state.queue.families.contains(&Family::Modules)
            && let Some(outcome @ NextOutcome::Selected { .. }) = self.take_reads(
                candidates
                    .iter()
                    .filter(|ticket| ticket.work.kind() == TicketKind::Structure),
            )?
        {
            return Ok(outcome);
        }
        self.notes
            .extend(
                self.work
                    .rank_notes
                    .iter()
                    .map(|(path, &higher_family)| Note::RankWait {
                        path: path.clone(),
                        higher_family,
                    }),
            );
        if let Some(outcome) = self.take_queued(&queued[deferred..])? {
            return Ok(outcome);
        }
        if !candidates.is_empty() {
            return Ok(self
                .take_reads(candidates.iter())?
                .unwrap_or(NextOutcome::NoWork {
                    families: Vec::new(),
                }));
        }
        self.idle()
    }

    fn take_queued(&mut self, queued: &[&StoredTicket]) -> Result<Option<NextOutcome>, QueueError> {
        for ticket in queued {
            if self.dropped.contains(&ticket.id) {
                continue;
            }
            let scoped = self.state.queue.in_pilot_scope(&ticket.member);
            if scoped && let Some(wait) = self.peers.check(&ticket.files)? {
                return Ok(Some(wait));
            }
            let ranked = self.rank_reason(ticket);
            if scoped
                && ranked.is_empty()
                && ticket
                    .files
                    .iter()
                    .all(|path| matches!(self.busy.availability(path), FileAvailability::Free))
            {
                if let Some(wait) = self.changed.ticket_wait(
                    ticket.kind,
                    &ticket.member,
                    &ticket.rule,
                    &ticket.files,
                ) {
                    return Ok(Some(wait));
                }
                self.check_assignment(ticket)?;
                self.assign(&ticket.id);
                if self.state.open_tickets <= 1 {
                    for extra in self
                        .queued
                        .iter()
                        .filter(|extra| extra.id != ticket.id && extra.family == ticket.family)
                    {
                        if !self.dropped.contains(&extra.id) && !self.wait_for_destination(extra)? {
                            self.drop_ticket(extra, "files busy".to_owned());
                        }
                    }
                }
                return Ok(Some(self.selected(
                    &ticket.id,
                    ticket.selection()?,
                    TicketOrigin::Retained,
                )));
            }
            if scoped && self.wait_for_destination(ticket)? {
                continue;
            }
            let reason = if !scoped {
                "outside pilot scope".to_owned()
            } else if ranked.is_empty() {
                "files busy".to_owned()
            } else {
                ranked
            };
            self.drop_ticket(ticket, reason);
        }
        Ok(None)
    }

    fn take_reads<'a>(
        &mut self,
        candidates: impl Iterator<Item = &'a Ticket>,
    ) -> Result<Option<NextOutcome>, QueueError> {
        let mut overlap = None;
        for ticket in candidates {
            if let Some(wait) = self.peers.check(&ticket.files)? {
                overlap = Some(wait);
                continue;
            }
            let kind = ticket.work.kind();
            let rule = ticket.work.listed_rule();
            if kind != TicketKind::Structure
                && let Some((path, commit)) = ticket
                    .files
                    .iter()
                    .find_map(|path| self.unsynced.get(path).map(|commit| (path, commit)))
            {
                self.notes.push(Note::UnsyncedChange {
                    ticket:     sync::ticket_label(kind, &ticket.member, rule),
                    path:       path.clone(),
                    commit:     commit.clone(),
                    synced_tip: self.synced.to_owned(),
                });
                continue;
            }
            if let Some(wait) = self
                .changed
                .ticket_wait(kind, &ticket.member, rule, &ticket.files)
            {
                return Ok(Some(wait));
            }
            if let Some(retained) = self.queued.iter().find(|queued| {
                !self.dropped.contains(&queued.id)
                    && queued.kind == kind
                    && queued.family == ticket.family
                    && queued.member == ticket.member
                    && queued.files == ticket.files
                    && queued.rules == ticket.work.rules()
            }) {
                self.check_assignment(retained)?;
                self.assign(&retained.id);
                return Ok(Some(self.selected(
                    &retained.id,
                    retained.selection()?,
                    TicketOrigin::Retained,
                )));
            }
            let value = tickets::next_id(self.connection)?;
            let id = value.to_string();
            let mut rule_blobs = BTreeMap::new();
            for rule in ticket.work.rules() {
                let canonical = rule.strip_suffix(UNCOVERED).unwrap_or(rule);
                let pin = &self.catalog.rule(canonical)?.pin;
                let _ = rule_blobs.insert(rule.clone(), pin.clone());
            }
            self.effects.push(Effect::AdvanceTicketCounter { value });
            self.effects.push(Effect::TicketAdd {
                row: NewTicket {
                    id: id.clone(),
                    unit: self.state.queue.unit.staff_id.clone(),
                    selection: TicketWithSiteRules(ticket.clone()),
                    rule_blobs,
                },
            });
            self.assign(&id);
            return Ok(Some(self.selected(&id, ticket.clone(), TicketOrigin::New)));
        }
        Ok(overlap)
    }

    fn idle(&mut self) -> Result<NextOutcome, QueueError> {
        if !self.style_branch.is_empty()
            && !self.work.repeated.is_empty()
            && let CommitResolution::Resolved(base) = self.unit
            && let CommitResolution::Resolved(pushed) =
                self.source.resolve_branch_point(self.style_branch)?.clone()
            && self.source.is_ancestor(base, &pushed)?
        {
            let judgments = BaseJudgments {
                synced: self.synced,
                base,
                catalog: self.catalog,
                pins: &self.work.pins,
            };
            for &family in &self.state.queue.families {
                let own = self
                    .work
                    .repeated
                    .iter()
                    .filter(|cell| {
                        cell.family == RuleFamily::Known(family)
                            || family == Family::Modules && cell.tier == crate::sites::Tier::D
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                let count =
                    judgments.changed_at_tip(self.connection, self.source, &own, &pushed)?;
                if count > 0 {
                    return Ok(NextOutcome::MergeStyleBranchFirst {
                        cell_count:   count,
                        unit_tip:     base.clone(),
                        style_branch: self.style_branch.to_owned(),
                        families:     Vec::new(),
                    });
                }
            }
        }
        if self.work.blocked_crates.is_empty() {
            Ok(NextOutcome::NoWork {
                families: Vec::new(),
            })
        } else {
            Ok(NextOutcome::StructureWait {
                crates:   self.work.blocked_crates.clone(),
                count:    self.unclassified,
                families: Vec::new(),
            })
        }
    }

    fn rank_reason(&self, ticket: &StoredTicket) -> String {
        ticket
            .files
            .iter()
            .find_map(|path| match self.work.ranked.admits(ticket.family, path) {
                RankAdmission::WaitFor(higher) => {
                    Some(format!("{path} has open {} work", family_name(higher)))
                },
                RankAdmission::Ready => None,
            })
            .unwrap_or_default()
    }

    fn wait_for_destination(&mut self, ticket: &StoredTicket) -> Result<bool, QueueError> {
        let Some(reason) = self.assignment_overlap(ticket)? else {
            return Ok(false);
        };
        self.notes.push(Note::AssignmentWait {
            ticket: ticket.id.clone(),
            reason,
        });
        Ok(true)
    }

    fn check_assignment(&self, ticket: &StoredTicket) -> Result<(), QueueError> {
        self.assignment_overlap(ticket)?
            .map_or(Ok(()), |reason| Err(QueueError::Assignment(reason)))
    }

    fn assignment_overlap(&self, ticket: &StoredTicket) -> Result<Option<String>, QueueError> {
        let paths = ticket.assignment_paths(self.connection)?;
        let roots = if ticket.kind == TicketKind::Structure && ticket.files.is_empty() {
            vec![ticket.member.as_str()]
        } else {
            Vec::new()
        };
        if paths.is_empty() && roots.is_empty() && ticket.files.is_empty() {
            return Err(QueueError::Assignment(format!(
                "{}: empty pipeline footprint",
                ticket.id
            )));
        }
        let mut statement = self.connection.prepare(
            "SELECT id FROM tickets WHERE unit<>?1 AND state IN ('assigned','checkpointed') ORDER BY created_at,id",
        ).map_err(LedgerReadFailure::from)?;
        let mut rows = statement
            .query([&self.state.queue.unit.staff_id])
            .map_err(LedgerReadFailure::from)?;
        while let Some(row) = rows.next().map_err(LedgerReadFailure::from)? {
            let holder: String = row.get(0).map_err(LedgerReadFailure::from)?;
            let mut overlap = TicketReservation::read(self.connection, &holder)?
                .reserved
                .overlaps(&paths, &roots)
                .into_iter()
                .collect::<Vec<_>>();
            if !overlap.is_empty() {
                overlap.sort_unstable();
                let reason = format!("overlap: {} held by ticket {holder}", overlap.join(", "));
                return Ok(Some(reason));
            }
        }
        Ok(None)
    }

    fn assign(&mut self, id: &str) {
        let branch = &self.state.queue.unit.branch;
        let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        self.effects.push(Effect::TicketAssign {
            ticket: id.to_owned(),
            branch: format!("refs/heads/{branch}"),
        });
    }

    fn drop_ticket(&mut self, ticket: &StoredTicket, reason: String) {
        self.effects.push(Effect::TicketDrop {
            ticket: ticket.id.clone(),
            reason,
        });
        let _ = self.dropped.insert(ticket.id.clone());
    }

    fn selected(&self, id: &str, ticket: Ticket, origin: TicketOrigin) -> NextOutcome {
        let base = match self.unit {
            CommitResolution::Resolved(base) => base,
            CommitResolution::Unresolved => self.synced,
        };
        NextOutcome::Selected {
            ticket: SelectedTicket {
                id: id.to_owned(),
                selection: TicketWithSiteRules(ticket),
                base: base.to_owned(),
                origin,
            },
        }
    }
}

const fn family_name(family: Family) -> &'static str {
    match family {
        Family::Names => "names",
        Family::Values => "values",
        Family::Types => "types",
        Family::Modules => "modules",
    }
}
