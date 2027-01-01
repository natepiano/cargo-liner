//! Choose a queued or new ticket and record its effects.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use rusqlite::Connection;
use rusqlite::Row;
use toml::value::Date;
use toml::value::Datetime;
use toml::value::Offset;
use toml::value::Time;

use super::checkpoint::OpenTicketFootprints;
use super::constants::NEWER_JUDGMENTS;
use super::decision_work::DecisionBatch;
use super::decision_work::DecisionLoop;
use super::decision_work::DecisionProjection;
use super::decision_work::DecisionSelection;
use super::decision_work::DecisionWork;
use super::decision_work::QueuedEditPaths;
use super::decision_work::QueuedProposal;
use super::decision_work::QueuedRenamePlan;
use super::decision_work::RenumberAfterClose;
use super::phase_data::PhaseRequest;
use super::reply::Effect;
use super::reply::NewTicket;
use super::reply::NextOutcome;
use super::reply::Note;
use super::reply::SelectedTicket;
use super::reply::TicketOrigin;
use super::state::NextState;
use super::sync;
use super::sync::MainChanges;
use crate::coverage::BaseJudgments;
use crate::finding::FilingSites;
use crate::finding::RuleFindingReader;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::footprint::TicketReservation;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::decisions;
use crate::ledger_read::tickets;
use crate::ledger_read::tickets::StoredTicket;
use crate::queue::busy::BusyFiles;
use crate::queue::busy::FileAvailability;
use crate::queue::reply::Ticket;
use crate::queue::reply::TicketKind;
use crate::queue::reply::TicketWithSiteRules;
use crate::queue::reply::TicketWork;
use crate::queue::request::QueueError;
use crate::queue::selection::Selection;
use crate::queue::selection::SelectionInputs;
use crate::queue::selection::SelectionWork;
use crate::rename_classifiers::FileRenamePlan;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::sites::Catalog;

enum CellJudgments {
    AllNewer,
    KeepTicket,
}

/// The kind of refill this turn runs.
pub(super) enum Turn {
    /// The first wait a ticket meets ends the refill.
    Coverage,
    /// The last issued ticket was structure work: each wait is saved, and every candidate goes
    /// first.
    Build { saved: Vec<NextOutcome> },
}

impl Turn {
    /// Return the wait on a coverage turn. Save it on a build turn.
    fn hold(&mut self, wait: NextOutcome) -> Option<NextOutcome> {
        match self {
            Self::Coverage => Some(wait),
            Self::Build { saved } => {
                saved.push(wait);
                None
            },
        }
    }

    /// The first wait a build turn saved, in the order the refill met them.
    fn first_saved(&mut self) -> Option<NextOutcome> {
        match self {
            Self::Coverage => None,
            Self::Build { saved } => saved.drain(..).next(),
        }
    }
}

pub(super) struct TicketSelection<'a, 'repo> {
    pub(super) connection:   &'a Connection,
    pub(super) state:        &'a NextState,
    pub(super) catalog:      &'a Catalog,
    pub(super) source:       &'a mut FindingSource<'repo>,
    pub(super) repo:         &'a Path,
    pub(super) main:         &'a CommitResolution,
    pub(super) peers:        &'a OpenTicketFootprints,
    pub(super) busy:         &'a BusyFiles<'a>,
    pub(super) work:         SelectionWork,
    pub(super) inputs:       &'a SelectionInputs,
    pub(super) changed:      &'a MainChanges,
    pub(super) unsynced:     HashMap<String, String>,
    pub(super) synced:       &'a str,
    pub(super) unit:         &'a CommitResolution,
    pub(super) style_branch: &'a str,
    pub(super) queued:       &'a [StoredTicket],
    pub(super) dropped:      &'a mut HashSet<String>,
    pub(super) effects:      &'a mut Vec<Effect>,
    pub(super) notes:        &'a mut Vec<Note>,
    pub(super) decisions:    &'a mut DecisionProjection,
    pub(super) unclassified: usize,
    pub(super) turn:         Turn,
}

impl<'repo> TicketSelection<'_, 'repo> {
    const fn decision_selection(&mut self) -> DecisionSelection<'_, 'repo> {
        DecisionSelection {
            connection: self.connection,
            state:      self.state,
            catalog:    self.catalog,
            source:     self.source,
            repo:       self.repo,
            main:       self.main,
            peers:      self.peers,
            busy:       self.busy,
            work:       &self.work,
            pins:       &self.inputs.pins,
            changed:    self.changed,
            unsynced:   &self.unsynced,
            synced:     self.synced,
            unit:       self.unit,
            dropped:    self.dropped,
            effects:    self.effects,
            notes:      self.notes,
            decisions:  self.decisions,
        }
    }

    fn unavailable(&self, id: &str) -> bool {
        self.dropped.contains(id) || self.decisions.holds.tickets.contains(id)
    }

    pub(super) fn take(&mut self) -> Result<NextOutcome, QueueError> {
        let candidates = std::mem::take(&mut self.work.queue.tickets);
        let before_follow = self.effects.len();
        let mut queued = self
            .queued
            .iter()
            .filter(|ticket| {
                self.state.queue.families.contains(&ticket.family)
                    && !self.unavailable(&ticket.id)
                    && (ticket.kind != TicketKind::Proposal || !ticket.finding_ids.is_empty())
            })
            .collect::<Vec<_>>();
        self.check_queued(&queued)?;
        queued.retain(|ticket| !self.unavailable(&ticket.id));
        let mut work = self.decision_selection().prepare_decisions(&queued)?;
        let has_build_work = !work.pending.is_empty()
            || queued
                .iter()
                .any(|ticket| ticket.kind == TicketKind::Proposal);
        if has_build_work
            && decisions::last_issued_structure(self.connection, &self.state.queue.unit.staff_id)?
        {
            self.turn = Turn::Build { saved: Vec::new() };
        }
        let candidates = self.coverage_since(before_follow, candidates)?;
        if has_build_work {
            work.structure
                .extend(std::mem::take(&mut self.work.structure_files));
        }
        let mut sites = self.decision_selection().stored_site_reader();
        queued.sort_by_key(|ticket| self.ticket_order(ticket));
        let (immediate, deferred) = self.defer_queued(&queued, &candidates, &work)?;
        if let Some(outcome) = self.take_queued(&immediate, &work, &mut sites)? {
            return Ok(outcome);
        }
        if !queued.is_empty() {
            self.decision_selection().reload_members(&mut work);
        }
        if matches!(self.turn, Turn::Coverage)
            && self.state.queue.families.contains(&Family::Modules)
            && let Some(outcome @ NextOutcome::Selected { .. }) = self.take_reads(
                candidates
                    .iter()
                    .filter(|ticket| ticket.work.kind() == TicketKind::Structure),
            )?
        {
            return Ok(outcome);
        }
        let before_loop = self.effects.len();
        let rank_position = self.notes.len();
        let decisions = self.decision_selection().decision_loop(&work, &mut sites)?;
        let candidates = self.coverage_since(before_loop, candidates)?;
        let mut rank_notes = std::mem::take(&mut self.work.rank_notes);
        self.decision_selection()
            .decision_rank_notes(&work, &mut rank_notes)?;
        // The rank waits come before the notes of the decision loop.
        let loop_notes = self.notes.split_off(rank_position);
        self.notes.extend(
            rank_notes
                .into_iter()
                .map(|((path, family), higher_family)| Note::RankWait {
                    family,
                    path,
                    higher_family,
                }),
        );
        self.notes.extend(loop_notes);
        if !decisions.candidates.is_empty() {
            return self.take_before_build(&deferred, &candidates, &work, &decisions, &mut sites);
        }
        if matches!(decisions.renumber, RenumberAfterClose::Required) {
            self.effects.push(Effect::Renumber);
        }
        if matches!(self.turn, Turn::Build { .. }) {
            let wait = decisions.wait.into_outcome();
            return self.finish_build_turn(deferred, candidates, wait, &work, &mut sites);
        }
        if let Some(outcome) = self.take_queued(&deferred, &work, &mut sites)? {
            return Ok(outcome);
        }
        if let Some(wait) = decisions.wait.into_outcome() {
            return Ok(wait);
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

    /// Take the rest of a build turn: queued structure, structure reads, deferred tickets, then
    /// reads.
    fn finish_build_turn(
        &mut self,
        mut deferred: Vec<&StoredTicket>,
        candidates: Vec<Ticket>,
        decision_wait: Option<NextOutcome>,
        work: &DecisionWork,
        sites: &mut RuleFindingReader,
    ) -> Result<NextOutcome, QueueError> {
        if let Some(wait) = decision_wait {
            let _ = self.turn.hold(wait);
        }
        let candidates = if self.state.queue.families.contains(&Family::Modules) {
            let structure: Vec<_>;
            (structure, deferred) = deferred
                .into_iter()
                .partition(|ticket| ticket.kind == TicketKind::Structure);
            if let Some(outcome) = self.take_queued(&structure, work, sites)? {
                return Ok(outcome);
            }
            let busy = self
                .busy
                .with_queued_structure(self.queued_structure_paths()?);
            let candidates = self.ranked(&busy)?.queue.tickets;
            if let Some(outcome) = self.take_reads(
                candidates
                    .iter()
                    .filter(|ticket| ticket.work.kind() == TicketKind::Structure),
            )? {
                return Ok(outcome);
            }
            candidates
        } else {
            candidates
        };
        if let Some(outcome) = self.take_queued(&deferred, work, sites)? {
            return Ok(outcome);
        }
        if let Some(outcome) = self.take_reads(candidates.iter())? {
            return Ok(outcome);
        }
        match self.turn.first_saved() {
            Some(wait) => Ok(wait),
            None if candidates.is_empty() => self.idle(),
            None => Ok(NextOutcome::NoWork {
                families: Vec::new(),
            }),
        }
    }

    /// The unit's queued structure paths that no drop in this refill released.
    fn queued_structure_paths(&self) -> Result<HashSet<String>, QueueError> {
        let mut paths = HashSet::new();
        for ticket in self.queued.iter().filter(|ticket| {
            ticket.kind == TicketKind::Structure && !self.dropped.contains(&ticket.id)
        }) {
            paths.extend(ticket.assignment_paths(self.connection)?);
        }
        Ok(paths)
    }

    /// Rank the coverage candidates again with the projected findings.
    fn ranked(&mut self, busy: &BusyFiles<'_>) -> Result<SelectionWork, QueueError> {
        let findings = self.decisions.open_findings();
        Selection {
            state: &self.state.queue,
            catalog: self.catalog,
            synced: self.synced,
            unit: self.unit,
            busy,
        }
        .select(
            self.connection,
            self.source,
            self.inputs,
            &findings,
            FilingSites::Projected(self.decisions.projected_sites()),
        )
    }

    fn coverage_since(
        &mut self,
        before: usize,
        candidates: Vec<Ticket>,
    ) -> Result<Vec<Ticket>, QueueError> {
        if self.effects[before..].iter().any(Effect::changes_findings) {
            let busy = self.busy;
            let work = self.ranked(busy)?;
            self.work.structure_files = work.structure_files;
            self.work.repeated = work.repeated;
            self.work.blocked_crates = work.blocked_crates;
            self.work.note_ranks = work.ranked;
            self.work.rank_notes = work.rank_notes;
            Ok(work.queue.tickets)
        } else {
            Ok(candidates)
        }
    }

    fn defer_queued<'a>(
        &mut self,
        queued: &[&'a StoredTicket],
        candidates: &[Ticket],
        work: &DecisionWork,
    ) -> Result<(Vec<&'a StoredTicket>, Vec<&'a StoredTicket>), QueueError> {
        if matches!(self.turn, Turn::Build { .. }) {
            return Ok(queued
                .iter()
                .copied()
                .partition(|ticket| ticket.kind == TicketKind::Proposal));
        }
        let Some(first) = queued.first() else {
            return Ok((Vec::new(), Vec::new()));
        };
        let approved = self.decision_selection().approved_priorities(work)?;
        let counts = &self.work.queue.blocked_counts;
        let coverage = candidates.iter().filter(|candidate| {
            candidate.family == Family::Modules
                || first.kind != TicketKind::Structure && candidate.family < first.family
        });
        let has_structure = coverage
            .clone()
            .any(|candidate| candidate.work.kind() == TicketKind::Structure);
        let priority =
            coverage
                .filter(|candidate| {
                    candidate.work.kind() == TicketKind::Structure
                        || !has_pending(&candidate.files, work)
                })
                .map(|ticket| counts.order(ticket.work.kind(), ticket.family, &ticket.member))
                .chain(approved.iter().map(|candidate| {
                    counts.order(candidate.kind, candidate.family, &candidate.member)
                }))
                .min();
        Ok(queued.iter().copied().partition(|ticket| {
            !(ticket.kind == TicketKind::Proposal && has_structure
                || (ticket.kind == TicketKind::Structure || !has_pending(&ticket.files, work))
                    && priority.is_some_and(|priority| priority < self.ticket_order(ticket)))
        }))
    }

    fn take_before_build(
        &mut self,
        deferred: &[&StoredTicket],
        candidates: &[Ticket],
        work: &DecisionWork,
        decisions: &DecisionLoop,
        sites: &mut RuleFindingReader,
    ) -> Result<NextOutcome, QueueError> {
        let counts = &self.work.queue.blocked_counts;
        let mut ordered: Vec<_> = decisions.candidates.iter().collect();
        ordered.sort_by_key(|candidate| {
            counts.order(candidate.kind, candidate.family, &candidate.member)
        });
        let primary = ordered[0];
        let priority = counts.order(primary.kind, primary.family, &primary.member);
        let coverage = matches!(self.turn, Turn::Coverage);
        let earlier: Vec<_> = deferred
            .iter()
            .copied()
            .filter(|ticket| coverage && self.ticket_order(ticket) < priority)
            .collect();
        if let Some(outcome) = self.take_queued(&earlier, work, sites)? {
            return Ok(outcome);
        }
        if coverage
            && primary.kind != TicketKind::Structure
            && let Some(outcome @ NextOutcome::Selected { .. }) =
                self.take_reads(candidates.iter().filter(|ticket| {
                    ticket.work.kind() != TicketKind::Structure && ticket.family < primary.family
                }))?
        {
            return Ok(outcome);
        }
        let family = primary.family;
        ordered.retain(|candidate| candidate.family == family);
        let batch = self.decision_selection().fill_batch(&ordered, family)?;
        self.add_proposal(batch, family, &decisions.renumber)
    }

    /// Add and assign one proposal ticket for the batch, and start each of its decisions.
    fn add_proposal(
        &mut self,
        batch: DecisionBatch,
        family: Family,
        renumber: &RenumberAfterClose,
    ) -> Result<NextOutcome, QueueError> {
        let value = tickets::next_id(self.connection)?;
        let id = value.to_string();
        let ticket = Ticket {
            family,
            member: batch.member.clone(),
            files: batch.files.clone(),
            work: TicketWork::Proposal {
                rules:     batch.rules.clone(),
                decisions: batch.proposal_decisions(),
            },
        };
        self.add_ticket(value, &ticket)?;
        self.effects.extend(
            batch
                .decisions
                .into_iter()
                .map(|issue| Effect::Start { issue }),
        );
        if matches!(renumber, RenumberAfterClose::Required) {
            self.effects.push(Effect::Renumber);
        }
        self.selected(&id, ticket, TicketOrigin::New)
    }

    /// Record a new ticket and its assignment.
    fn add_ticket(&mut self, value: i64, ticket: &Ticket) -> Result<(), QueueError> {
        let id = value.to_string();
        let mut rule_blobs = BTreeMap::new();
        for rule in ticket.work.rules() {
            let pin = &self.catalog.rule(rule_snapshot::base_rule(rule))?.pin;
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
        Ok(())
    }

    fn ticket_order(&self, ticket: &StoredTicket) -> (bool, Reverse<usize>, Family) {
        self.work
            .queue
            .blocked_counts
            .order(ticket.kind, ticket.family, &ticket.member)
    }

    /// Assign a free queued ticket, or hold its wait when the main footprint or a change blocks it.
    fn take_free_queued(
        &mut self,
        ticket: &StoredTicket,
        mut files: Vec<String>,
        main_edits: Result<QueuedEditPaths, QueueError>,
    ) -> Result<Option<NextOutcome>, QueueError> {
        match main_edits {
            Ok(main_edits) => files.extend(main_edits.files),
            Err(error) => {
                let label = sync::ticket_label(ticket.kind, &ticket.member, &ticket.rule);
                let wait = NextOutcome::sync_wait(
                    0,
                    format!(
                        "{label}: touched set unknown: cannot read selected footprint at main: {}",
                        crate::error_chain(&error)
                    ),
                );
                return Ok(self.turn.hold(wait));
            },
        }
        if let Some(wait) =
            self.changed
                .ticket_wait(ticket.kind, &ticket.member, &ticket.rule, &files)
        {
            return Ok(self.turn.hold(wait.into()));
        }
        self.assign_queued(ticket).map(Some)
    }

    fn take_queued(
        &mut self,
        queued: &[&StoredTicket],
        work: &DecisionWork,
        sites: &mut RuleFindingReader,
    ) -> Result<Option<NextOutcome>, QueueError> {
        for ticket in queued {
            if self.dropped.contains(&ticket.id) {
                continue;
            }
            let scoped = self.state.queue.in_pilot_scope(&ticket.member);
            let ids = self.decision_selection().queued_names(ticket)?;
            let mut files = ticket.files.clone();
            let (edits, plans) = if scoped && ticket.kind == TicketKind::Proposal {
                let base = self.unit;
                let edits = self.decision_selection().queued_edit_paths(&ids, base)?;
                files.extend(ticket.assignment_paths(self.connection)?);
                files.extend(edits.files.iter().cloned());
                if files.iter().any(|path| work.structure.contains(path)) {
                    continue;
                }
                let Some(plans) = self.queued_moves(ticket, &ids)? else {
                    continue;
                };
                (edits, plans)
            } else {
                (QueuedEditPaths::default(), Vec::new())
            };
            let main = self.main;
            let main_edits =
                if scoped && ticket.kind == TicketKind::Proposal && self.changed.moved() {
                    self.decision_selection().queued_edit_paths(&ids, main)
                } else {
                    Ok(QueuedEditPaths::default())
                };
            if scoped
                && matches!(self.turn, Turn::Build { .. })
                && self.peers.first().is_some()
                && !edits.uncertain.is_empty()
            {
                continue;
            }
            if scoped && let Some(wait) = self.queued_checkpoint(&files, &edits, &main_edits)? {
                if let Some(wait) = self.turn.hold(wait) {
                    return Ok(Some(wait));
                }
                continue;
            }
            let ranked = if scoped && edits.uncertain.is_empty() {
                self.decision_selection()
                    .queued_rank_reason(ticket, &ids, work, sites)?
            } else {
                None
            };
            let awaits_build = scoped
                && !matches!(ticket.kind, TicketKind::Proposal | TicketKind::Structure)
                && has_pending(&ticket.files, work);
            if scoped
                && edits.uncertain.is_empty()
                && ranked.is_none()
                && !awaits_build
                && files
                    .iter()
                    .all(|path| matches!(self.busy.availability(path), FileAvailability::Free))
            {
                if let Some(outcome) = self.take_free_queued(ticket, files, main_edits)? {
                    return Ok(Some(outcome));
                }
                continue;
            }
            if scoped && self.wait_for_destination(ticket, &plans)? {
                continue;
            }
            let reason = if !scoped {
                "outside pilot scope".to_owned()
            } else if let Some(path) = edits.uncertain.first() {
                format!("{path} has a path attribute the rename gate cannot read")
            } else {
                ranked.unwrap_or_else(|| {
                    if awaits_build {
                        "approved findings await build"
                    } else {
                        "files busy"
                    }
                    .to_owned()
                })
            };
            self.drop_ticket(ticket, reason);
        }
        Ok(None)
    }

    fn check_queued(&mut self, queued: &[&StoredTicket]) -> Result<(), QueueError> {
        if queued.is_empty() {
            return Ok(());
        }
        let mut statement = self
            .connection
            .prepare_cached("SELECT id,created_at FROM tickets WHERE unit=?1 AND state='queued'")
            .map_err(LedgerReadFailure::from)?;
        let created = statement
            .query_map([&self.state.queue.unit.staff_id], |row| {
                Ok((row.get::<_, String>(0)?, ledger_time(row, 1)?))
            })
            .map_err(LedgerReadFailure::from)?
            .collect::<Result<HashMap<_, _>, _>>()
            .map_err(LedgerReadFailure::from)?;
        for &ticket in queued {
            if ticket.kind == TicketKind::Proposal {
                match self.decision_selection().queued_proposal(ticket) {
                    QueuedProposal::Drop(reason)
                        if self.state.queue.in_pilot_scope(&ticket.member) =>
                    {
                        self.drop_ticket(ticket, reason.to_owned());
                    },
                    QueuedProposal::Assignable | QueuedProposal::Drop(_) => {},
                    QueuedProposal::Hold(path) => {
                        let _ = self.decisions.holds.tickets.insert(ticket.id.clone());
                        self.decisions.holds.decisions.extend(ticket.issues());
                        self.notes.push(Note::AssignmentWait {
                            ticket: ticket.id.clone(),
                            reason: format!("decision record missing: {}", path.display()),
                        });
                    },
                }
            } else if self.state.queue.in_pilot_scope(&ticket.member)
                && let Some(&Some(time)) = created.get(&ticket.id)
                && matches!(self.cell_judgments(ticket, time)?, CellJudgments::AllNewer)
            {
                self.drop_ticket(ticket, NEWER_JUDGMENTS.to_owned());
            }
        }
        Ok(())
    }

    fn cell_judgments(
        &self,
        ticket: &StoredTicket,
        created: (Date, Time),
    ) -> Result<CellJudgments, QueueError> {
        let selection = ticket.selection();
        let cells = coverage_cells(&selection);
        if cells.is_empty() {
            return Ok(CellJudgments::KeepTicket);
        }
        let mut judgments = self
            .connection
            .prepare_cached("SELECT recorded_at FROM active_judgments WHERE rule=?1 AND path=?2")
            .map_err(LedgerReadFailure::from)?;
        'cells: for cell in cells {
            let times = judgments
                .query_map(cell, |row| ledger_time(row, 0))
                .map_err(LedgerReadFailure::from)?;
            for time in times {
                if time
                    .map_err(LedgerReadFailure::from)?
                    .is_some_and(|time| time > created)
                {
                    continue 'cells;
                }
            }
            return Ok(CellJudgments::KeepTicket);
        }
        Ok(CellJudgments::AllNewer)
    }

    fn queued_checkpoint(
        &self,
        files: &[String],
        edits: &QueuedEditPaths,
        main_edits: &Result<QueuedEditPaths, QueueError>,
    ) -> Result<Option<NextOutcome>, QueueError> {
        let Some(peer) = self.peers.first() else {
            return Ok(None);
        };
        if !edits.uncertain.is_empty() {
            return Err(QueueError::Assignment(
                "selected footprint is uncertain".to_owned(),
            ));
        }
        let main_edits = main_edits
            .as_ref()
            .map_err(|error| QueueError::Assignment(crate::error_chain(error)))?;
        if !main_edits.uncertain.is_empty() {
            return Ok(Some(peer.wait(
                "footprint unknown: selected footprint at main is uncertain".to_owned(),
            )));
        }
        let checkpoint_files = files
            .iter()
            .chain(&main_edits.files)
            .cloned()
            .collect::<Vec<_>>();
        self.peers
            .check(&checkpoint_files)
            .map(|wait| wait.map(Into::into))
    }

    fn assign_queued(&mut self, ticket: &StoredTicket) -> Result<NextOutcome, QueueError> {
        self.check_assignment(ticket)?;
        self.assign(&ticket.id);
        for waiting in self.queued.iter().filter(|waiting| {
            waiting.family == ticket.family
                && waiting.kind == TicketKind::Proposal
                && waiting.id != ticket.id
        }) {
            if self.unavailable(&waiting.id) {
                continue;
            }
            let ids = self.decision_selection().queued_names(waiting)?;
            let _ = self.queued_moves(waiting, &ids)?;
        }
        if ticket.kind == TicketKind::Proposal {
            self.effects.extend(
                ticket
                    .issues()
                    .into_iter()
                    .map(|issue| Effect::Start { issue }),
            );
        }
        self.selected(&ticket.id, ticket.selection(), TicketOrigin::Retained)
    }

    fn take_reads<'a>(
        &mut self,
        candidates: impl Iterator<Item = &'a Ticket>,
    ) -> Result<Option<NextOutcome>, QueueError> {
        let mut overlap = None;
        for ticket in candidates {
            if let Some(wait) = self.peers.check(&ticket.files)? {
                if let Some(wait) = self.turn.hold(wait.into()) {
                    overlap = Some(wait);
                }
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
                if let Some(wait) = self.turn.hold(wait.into()) {
                    return Ok(Some(wait));
                }
                continue;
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
                    retained.selection(),
                    TicketOrigin::Retained,
                )?));
            }
            let value = tickets::next_id(self.connection)?;
            self.add_ticket(value, ticket)?;
            return Ok(Some(self.selected(
                &value.to_string(),
                ticket.clone(),
                TicketOrigin::New,
            )?));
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
                pins: &self.inputs.pins,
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
                crates:       self.work.blocked_crates.clone(),
                unclassified: self.unclassified,
                families:     Vec::new(),
            })
        }
    }

    fn queued_moves(
        &mut self,
        ticket: &StoredTicket,
        ids: &BTreeSet<String>,
    ) -> Result<Option<Vec<FileRenamePlan>>, QueueError> {
        match self.decision_selection().queued_rename_plan(ids) {
            QueuedRenamePlan::Valid(plans) => Ok(Some(plans)),
            QueuedRenamePlan::Refused { reason } => {
                self.drop_ticket(ticket, reason);
                Ok(None)
            },
            QueuedRenamePlan::ReadFailure(error) => Err(error),
        }
    }

    fn wait_for_destination(
        &mut self,
        ticket: &StoredTicket,
        plans: &[FileRenamePlan],
    ) -> Result<bool, QueueError> {
        let Some(reason) = self.assignment_overlap(ticket, plans)? else {
            return Ok(false);
        };
        self.notes.push(Note::AssignmentWait {
            ticket: ticket.id.clone(),
            reason,
        });
        Ok(true)
    }

    fn check_assignment(&self, ticket: &StoredTicket) -> Result<(), QueueError> {
        self.assignment_overlap(ticket, &[])?
            .map_or(Ok(()), |reason| Err(QueueError::Assignment(reason)))
    }

    fn assignment_overlap(
        &self,
        ticket: &StoredTicket,
        plans: &[FileRenamePlan],
    ) -> Result<Option<String>, QueueError> {
        let mut paths = ticket.assignment_paths(self.connection)?;
        let needs = self.decisions.assignment_needs(self.connection, ticket)?;
        paths.extend(needs.iter().cloned());
        paths.extend(
            plans
                .iter()
                .flat_map(FileRenamePlan::moves)
                .map(|movement| movement.new.clone()),
        );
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
        let mut statement = self
            .connection
            .prepare(
                "SELECT id,unit FROM tickets WHERE id<>?1 AND state IN ('assigned','checkpointed')
             ORDER BY unit=?2,created_at,id",
            )
            .map_err(LedgerReadFailure::from)?;
        let mut rows = statement
            .query([&ticket.id, &self.state.queue.unit.staff_id])
            .map_err(LedgerReadFailure::from)?;
        while let Some(row) = rows.next().map_err(LedgerReadFailure::from)? {
            let holder: String = row.get(0).map_err(LedgerReadFailure::from)?;
            let unit: String = row.get(1).map_err(LedgerReadFailure::from)?;
            let (paths, roots) = if unit == self.state.queue.unit.staff_id {
                if needs.is_empty() {
                    continue;
                }
                (&needs, &[][..])
            } else {
                (&paths, roots.as_slice())
            };
            let mut overlap = TicketReservation::read(self.connection, &holder)?
                .into_open_reservations()
                .overlaps(paths, roots)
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
        if ticket.kind == TicketKind::Proposal {
            self.decisions.release(&ticket.id);
        }
    }

    /// Select the ticket with the inputs of the phase that the plan writes for it.
    fn selected(
        &mut self,
        id: &str,
        ticket: Ticket,
        origin: TicketOrigin,
    ) -> Result<NextOutcome, QueueError> {
        let base = match self.unit {
            CommitResolution::Resolved(base) => base,
            CommitResolution::Unresolved => self.synced,
        };
        let phase = PhaseRequest {
            connection: self.connection,
            catalog: self.catalog,
            source: &mut *self.source,
            inputs: self.inputs,
            id,
            ticket: &ticket,
            base,
            origin,
            projection: self.decisions,
        }
        .read()?;
        Ok(NextOutcome::Selected {
            unclassified: self.unclassified,
            ticket:       Box::new(SelectedTicket {
                id: id.to_owned(),
                selection: TicketWithSiteRules(ticket),
                base: base.to_owned(),
                origin,
                phase,
            }),
        })
    }
}

pub(super) const fn family_name(family: Family) -> &'static str {
    match family {
        Family::Names => "names",
        Family::Values => "values",
        Family::Types => "types",
        Family::Modules => "modules",
    }
}

/// Compare UTC dates and times without rounding the fractional seconds.
fn ledger_time(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<(Date, Time)>> {
    let Some(stamp) = row
        .get_ref(column)?
        .as_str()
        .ok()
        .and_then(|text| text.parse::<Datetime>().ok())
    else {
        return Ok(None);
    };
    Ok(match stamp.offset {
        Some(Offset::Z | Offset::Custom { minutes: 0 }) => {
            stamp.date.zip(stamp.time).map(|(date, mut time)| {
                time.nanosecond = Some(time.nanosecond.unwrap_or_default());
                (date, time)
            })
        },
        _ => None,
    })
}

/// Use the same rule and path pairs as the ticket writer.
fn coverage_cells(ticket: &Ticket) -> BTreeSet<(&str, &str)> {
    match &ticket.work {
        TicketWork::Read { rules } => rules
            .iter()
            .flat_map(|rule| {
                ticket
                    .files
                    .iter()
                    .map(move |path| (rule.as_str(), path.as_str()))
            })
            .collect(),
        TicketWork::Listed { rule, .. } => ticket
            .files
            .iter()
            .map(|path| (rule.as_str(), path.as_str()))
            .collect(),
        TicketWork::Structure { rules, cells, .. } if cells.is_empty() => rules
            .iter()
            .map(|rule| (rule.as_str(), ticket.member.as_str()))
            .collect(),
        TicketWork::Structure { cells, .. } => cells
            .iter()
            .map(|(rule, path)| (rule.as_str(), path.as_str()))
            .collect(),
        TicketWork::Proposal { .. } => BTreeSet::new(),
    }
}

fn has_pending(files: &[String], work: &DecisionWork) -> bool {
    files.iter().any(|path| work.pending.contains(path))
}
