//! Apply the refill order to one ledger snapshot.

use std::collections::HashSet;
use std::ffi::OsString;
use std::process::ExitCode;

use rusqlite::Connection;

use super::checkpoint;
use super::checkpoint::OpenTicketFootprints;
use super::constants::SUBCOMMAND;
use super::decision_work::DecisionProjection;
use super::decisions::DecisionFiles;
use super::reply::Effect;
use super::reply::NextOutcome;
use super::reply::Note;
use super::reply::Prerequisite;
use super::reply::Reply;
use super::state::NextState;
use super::sync;
use super::sync::MainChanges;
use super::take::TicketSelection;
use super::take::Turn;
use crate::fact_store::MemoUpdate;
use crate::finding::FilingSites;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::StoredSync;
use crate::ledger_read::decisions::DecisionFindingState;
use crate::ledger_read::decisions::DecisionRows;
use crate::ledger_read::tickets::TicketState;
use crate::ledger_read::tickets::UnitTickets;
use crate::queue;
use crate::queue::busy::BusyFiles;
use crate::queue::constants::SCHEMA;
use crate::queue::reply::Observation;
use crate::queue::reply::ObservedTip;
use crate::queue::reply::TicketKind;
use crate::queue::request::QueueError;
use crate::queue::request::UnitRequest;
use crate::queue::selection::Selection;
use crate::queue::selection::SelectionInputs;
use crate::queue::state::Board;
use crate::sites::Catalog;
use crate::sites::Tier;
use crate::stage_times;
use crate::stage_times::Reuse;
use crate::stage_times::Stage;

struct Refill<'a> {
    connection:   &'a Connection,
    state:        &'a NextState,
    catalog:      &'a Catalog,
    main:         CommitResolution,
    unit:         CommitResolution,
    synced:       CommitResolution,
    style_branch: String,
    changed:      MainChanges,
    tickets:      UnitTickets,
    dropped:      HashSet<String>,
    effects:      Vec<Effect>,
    notes:        Vec<Note>,
    decisions:    Option<DecisionProjection>,
    inputs:       Option<SelectionInputs>,
}

impl<'a> Refill<'a> {
    fn read(
        connection: &'a Connection,
        state: &'a NextState,
        catalog: &'a Catalog,
        source: &mut FindingSource<'_>,
    ) -> Result<Self, QueueError> {
        let tickets = stage_times::during!(Stage::Ledger, || {
            UnitTickets::read(connection, &state.queue.unit.staff_id)
        })?;
        let main = source
            .resolve_branch_point(&state.queue.branch_point)?
            .clone();
        let unit = source
            .resolve_unit_branch(&state.queue.unit.branch)?
            .clone();
        let (synced, style_branch) =
            match stage_times::during!(Stage::Ledger, || StoredSync::read(connection))? {
                StoredSync::Absent => (CommitResolution::Unresolved, String::new()),
                StoredSync::Present { tip, style_branch } => {
                    source.observe_tip(&tip);
                    (CommitResolution::Resolved(tip), style_branch)
                },
            };
        Ok(Self {
            connection,
            state,
            catalog,
            main,
            unit,
            synced,
            style_branch,
            tickets,
            changed: MainChanges::Unread,
            dropped: HashSet::new(),
            effects: Vec::new(),
            notes: Vec::new(),
            decisions: None,
            inputs: None,
        })
    }

    fn refill(
        &mut self,
        source: &mut FindingSource<'_>,
        request: &UnitRequest,
    ) -> Result<NextOutcome, QueueError> {
        let assigned: Vec<_> = self
            .tickets
            .open
            .iter()
            .filter(|ticket| ticket.state == TicketState::Assigned)
            .collect();
        if let Err(wait) = checkpoint::check_assigned(
            self.connection,
            source,
            &assigned,
            &self.synced,
            &self.style_branch,
            &self.state.queue.unit.staff_id,
            &self.state.worktree,
        ) {
            return Ok(wait.into());
        }
        let mut waiting = self
            .tickets
            .open
            .iter()
            .filter(|ticket| ticket.state == TicketState::Checkpointed);
        if let Some(ticket) = waiting.next()
            && waiting.next().is_some()
        {
            return Ok(NextOutcome::merge_wait(
                &ticket.id,
                &ticket.checkpoint,
                "two waiting checkpoints".to_owned(),
            ));
        }

        let peers = match OpenTicketFootprints::read(
            self.connection,
            source,
            &self.tickets.open,
            &self.unit,
            &self.synced,
            &self.state.queue.unit.branch,
        ) {
            Ok(peers) => peers,
            Err(error) => {
                let Some(ticket) = self.tickets.open.first() else {
                    return Err(error);
                };
                return Ok(NextOutcome::merge_wait(
                    &ticket.id,
                    &ticket.checkpoint,
                    format!("footprint unknown: {}", crate::error_chain(&error)),
                ));
            },
        };

        self.changed = match &self.synced {
            CommitResolution::Resolved(tip) => MainChanges::read(source, &self.main, tip),
            CommitResolution::Unresolved => MainChanges::Unknown {
                reason: "no synced tip; run set-tip first".to_owned(),
            },
        };
        if let MainChanges::Unknown { reason } = &self.changed {
            if let Some(peer) = peers.first() {
                return Ok(peer.wait(format!("footprint unknown: {reason}")));
            }
            let outcome = NextOutcome::sync_wait(0, format!("touched set unknown: {reason}"));
            self.wait_for_sync();
            return Ok(outcome);
        }

        if let Some(outcome) = sync::resume_or_wait(
            self.state,
            &self.main,
            &self.changed,
            &assigned,
            &mut self.effects,
        )? {
            return Ok(outcome);
        }
        self.select_with_board(source, request, &peers)
    }

    fn select_with_board(
        &mut self,
        source: &mut FindingSource<'_>,
        request: &UnitRequest,
        peers: &OpenTicketFootprints,
    ) -> Result<NextOutcome, QueueError> {
        let state = self.state;
        for (index, board) in state.boards() {
            let reservations = match board {
                Board::Available { reservations } => reservations,
                Board::Unavailable { reason } => {
                    return Ok(NextOutcome::Unavailable {
                        prerequisite: Prerequisite::Board {
                            reason: reason.clone(),
                        },
                    });
                },
            };
            let busy = stage_times::during!(Stage::Ledger, || {
                BusyFiles::read(self.connection, &state.queue, reservations)
            })?;
            let selected = self.select(source, request, peers, &busy);
            let mut outcome = match selected {
                Ok(outcome) => outcome.with_family_reasons(&state.queue.families),
                Err(error) => {
                    let Some(peer) = peers.first() else {
                        return Err(error);
                    };
                    return Ok(
                        peer.wait(format!("footprint unknown: {}", crate::error_chain(&error)))
                    );
                },
            };

            match outcome {
                NextOutcome::MergeWait { .. } => {
                    return Ok(outcome);
                },
                NextOutcome::Selected { .. } => {
                    self.clear_sync_wait();
                    return Ok(outcome);
                },
                _ => {},
            }
            if let Some(peer) = peers.first() {
                let mut wait = peer.wait("no disjoint ticket available".to_owned());
                if let NextOutcome::MergeWait { families, .. } = &mut wait {
                    *families = outcome.take_family_reasons();
                }
                return Ok(wait);
            }

            match outcome {
                NextOutcome::MergeStyleBranchFirst { .. }
                | NextOutcome::UnitNeedsSyncedTip { .. } => {
                    self.clear_sync_wait();
                    return Ok(outcome);
                },
                NextOutcome::SyncWait { .. } => {
                    if index == 0 {
                        self.wait_for_sync();
                    }
                    return Ok(outcome);
                },
                NextOutcome::StructureWait { .. } if index == 1 => return Ok(outcome),
                NextOutcome::NoWork { families } if index == 1 => {
                    return Ok(NextOutcome::SyncWait {
                        unclassified: self.unclassified(),
                        reason: String::new(),
                        families,
                    });
                },
                NextOutcome::NoWork { .. } | NextOutcome::StructureWait { .. } => {
                    // The next board can be unavailable.
                    source.observations.borrow_mut().begin_selection();
                    self.wait_for_sync();
                },
                _ => return Ok(outcome),
            }
        }
        Ok(NextOutcome::NoWork {
            families: Vec::new(),
        })
    }

    fn select(
        &mut self,
        source: &mut FindingSource<'_>,
        request: &UnitRequest,
        peers: &OpenTicketFootprints,
        busy: &BusyFiles<'_>,
    ) -> Result<NextOutcome, QueueError> {
        let CommitResolution::Resolved(synced) = &self.synced else {
            return Ok(NextOutcome::sync_wait(
                0,
                "no synced tip; run set-tip first".to_owned(),
            ));
        };
        let families = &self.state.queue.families;
        for ticket in &self.tickets.queued {
            if families.contains(&ticket.family)
                && ticket.kind == TicketKind::Proposal
                && ticket.finding_ids.is_empty()
                && !self.dropped.contains(&ticket.id)
            {
                self.notes.push(Note::MadeBeforeDecisions {
                    ticket: ticket.id.clone(),
                });
            }
        }
        if Reuse::Decisions.lookup(self.decisions.as_ref()).is_none() {
            self.decisions = Some(self.read_decisions(source)?);
        }
        if let CommitResolution::Resolved(unit) = &self.unit
            && !source.is_ancestor(synced, unit)?
        {
            if !self.style_branch.is_empty()
                && let CommitResolution::Resolved(pushed) =
                    source.resolve_branch_point(&self.style_branch)?.clone()
                && source.is_ancestor(synced, &pushed)?
            {
                return Ok(NextOutcome::UnitNeedsSyncedTip {
                    unit_tip:   unit.clone(),
                    synced_tip: synced.clone(),
                    families:   Vec::new(),
                });
            }
            return Ok(NextOutcome::sync_wait(self.unclassified(), String::new()));
        }
        if families.is_empty() {
            return Ok(NextOutcome::NoWork {
                families: Vec::new(),
            });
        }
        let selection = Selection {
            state: &self.state.queue,
            catalog: self.catalog,
            synced,
            unit: &self.unit,
            busy,
        };
        let unclassified = self.unclassified();
        let decisions = match self.decisions.take() {
            Some(decisions) => decisions,
            None => self.read_decisions(source)?,
        };
        let inputs = match Reuse::SelectionInputs.lookup(self.inputs.take()) {
            Some(inputs) => inputs,
            None => selection.read_inputs(self.connection, source, &request.repo)?,
        };
        let decisions = self.decisions.insert(decisions);
        let inputs = &*self.inputs.insert(inputs);
        let projected;
        let (findings, filing) = if self.effects.iter().any(Effect::changes_findings) {
            projected = decisions.open_findings();
            (
                projected.as_slice(),
                FilingSites::Projected(decisions.projected_sites()),
            )
        } else {
            (inputs.findings(), FilingSites::Ledger)
        };
        let work = selection.select(self.connection, source, inputs, findings, filing)?;
        let unsynced = sync::unsynced_changes(source, &self.unit, synced)?;
        let mut selection = TicketSelection {
            connection: self.connection,
            state: self.state,
            catalog: self.catalog,
            source,
            repo: &request.repo,
            main: &self.main,
            peers,
            busy,
            work,
            inputs,
            changed: &self.changed,
            unsynced,
            synced,
            unit: &self.unit,
            style_branch: &self.style_branch,
            queued: &self.tickets.queued,
            dropped: &mut self.dropped,
            effects: &mut self.effects,
            notes: &mut self.notes,
            decisions,
            unclassified,
            turn: Turn::Coverage,
        };
        let outcome = selection.take()?;
        source.observations.borrow_mut().finish_selection();
        Ok(outcome)
    }

    fn read_decisions(
        &self,
        source: &mut FindingSource<'_>,
    ) -> Result<DecisionProjection, QueueError> {
        let files = DecisionFiles::read(self.state, self.catalog, source)?;
        let needs_rows = !files.approved.is_empty()
            || self.tickets.queued.iter().any(|ticket| {
                self.state.queue.families.contains(&ticket.family) && !ticket.finding_ids.is_empty()
            });
        let rows = if needs_rows {
            stage_times::during!(Stage::Ledger, || DecisionRows::read(self.connection))?
        } else {
            DecisionRows::default()
        };
        for row in &rows.findings {
            if let Some(update) = memo_removal(&row.id, &row.state) {
                source.keep_follow_memo(update);
            }
        }
        Ok(DecisionProjection::new(files, rows))
    }

    fn unclassified(&self) -> usize {
        self.catalog
            .rules()
            .filter(|rule| rule.policy.tier == Tier::Unclassified)
            .count()
    }

    fn wait_for_sync(&mut self) {
        self.effects.push(Effect::WaitForSync {
            unit: self.state.queue.unit.staff_id.clone(),
        });
    }

    fn clear_sync_wait(&mut self) {
        self.effects.push(Effect::ClearSyncWait {
            unit: self.state.queue.unit.staff_id.clone(),
        });
    }

    fn reply(self, outcome: NextOutcome) -> Result<(Vec<u8>, ExitCode), QueueError> {
        let code = if matches!(outcome, NextOutcome::Unavailable { .. }) {
            ExitCode::from(4)
        } else {
            ExitCode::SUCCESS
        };
        let reply = Reply {
            schema: SCHEMA,
            observed: Observation {
                main_tip:        ObservedTip::from(&self.main),
                unit_tip:        ObservedTip::from(&self.unit),
                synced_tip:      ObservedTip::from(&self.synced),
                rule_pins:       self
                    .catalog
                    .rules()
                    .map(|rule| (rule.id.as_str(), rule.pin.as_str()))
                    .collect(),
                ledger_revision: stage_times::during!(Stage::Ledger, || {
                    LedgerRevision::read(self.connection)
                })?,
            },
            changed: &self.changed,
            decisions_read: self
                .decisions
                .map(DecisionProjection::into_reads)
                .transpose()?
                .unwrap_or_default(),
            outcome,
            effects: self.effects,
            notes: self.notes,
        };
        Ok((serde_json::to_vec(&reply)?, code))
    }
}

/// Compute one reply from a consistent ledger snapshot.
pub(super) fn answer(request: &UnitRequest) -> Result<ExitCode, QueueError> {
    let mut source = FindingSource::open(&request.repo)?;
    let state = stage_times::during!(Stage::Request, || {
        NextState::read(&request.state, &request.unit)
    })?;
    source.start_follow_memos(&request.unit);
    source.start_observations(&request.unit);
    let catalog = stage_times::during!(Stage::Request, || {
        Catalog::observed(&request.repo, &mut source.observations.borrow_mut())
    })?;
    let (reply, code) = source.read_ledger(&request.ledger, |source, connection| {
        // A new ledger snapshot can change a selection to a resume.
        source.observations.borrow_mut().begin_selection();
        stage_times::during!(Stage::Selection, || {
            let mut refill = Refill::read(connection, &state, &catalog, source)?;
            let outcome = refill.refill(source, request)?;
            stage_times::during!(Stage::Reply, || refill.reply(outcome))
        })
    })?;
    stage_times::during!(Stage::Reply, || queue::reply::write_line(&reply))?;
    Ok(code)
}

pub(crate) fn run(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    let request = UnitRequest::parse(arguments, SUBCOMMAND);
    match request.and_then(|request| stage_times::during!(Stage::Selection, || answer(&request))) {
        Ok(code) => code,
        Err(error) => stage_times::during!(Stage::Reply, || {
            eprintln!(
                "cargo-style: {}",
                crate::error_chain(&error).replace(['\r', '\n'], " ")
            );
            ExitCode::FAILURE
        }),
    }
}

fn memo_removal(id: &str, state: &DecisionFindingState) -> Option<MemoUpdate> {
    match state {
        DecisionFindingState::Filed | DecisionFindingState::Unfiled => None,
        DecisionFindingState::Built
        | DecisionFindingState::Withdrawn(_)
        | DecisionFindingState::Waived => Some(MemoUpdate::Remove(id.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::memo_removal;
    use crate::fact_store::FactCache;
    use crate::fact_store::FollowMemo;
    use crate::fact_store::MemoUpdate;
    use crate::fact_store::PendingMemos;
    use crate::ledger_read::decisions::DecisionFindingState;
    use crate::ledger_read::decisions::Withdrawal;

    #[test]
    fn closed_findings_lose_memos_but_skipped_open_findings_keep_them() -> Result<(), Box<dyn Error>>
    {
        let mut cache = FactCache::memo_fixture()?;
        let findings = [
            ("built", DecisionFindingState::Built),
            ("filed", DecisionFindingState::Filed),
            ("unfiled", DecisionFindingState::Unfiled),
            ("waived", DecisionFindingState::Waived),
            (
                "withdrawn",
                DecisionFindingState::Withdrawn(Withdrawal::JudgedAgain(1)),
            ),
        ];
        let mut initial = PendingMemos::default();
        for &(id, _) in &findings {
            initial.keep(MemoUpdate::Store(FollowMemo {
                finding_id: id.to_owned(),
                key:        id.to_owned(),
                tip:        "tip".to_owned(),
                reads:      "[]".to_owned(),
                result:     id.as_bytes().to_vec(),
            }))?;
        }
        let removals = || -> Result<_, Box<dyn Error>> {
            let mut pending = PendingMemos::default();
            for (id, state) in &findings {
                if let Some(update) = memo_removal(id, state) {
                    pending.keep(update)?;
                }
            }
            Ok(pending)
        };
        assert!(!removals()?.needs_writer(&mut cache, "names"));
        // Another request inserts memos after the check. The next request retries the removals.
        cache.store_memos("names", &initial);
        for &(id, _) in &findings {
            assert!(cache.lookup_memo("names", id).is_some());
        }
        let mut removed = PendingMemos::default();
        removed.keep(MemoUpdate::Remove("built".to_owned()))?;
        cache.store_memos("names", &removed);
        assert!(cache.lookup_memo("names", "built").is_none());
        let pending = removals()?;
        assert!(pending.needs_writer(&mut cache, "names"));
        cache.store_memos("names", &initial);
        assert!(cache.lookup_memo("names", "built").is_some());
        cache.store_memos("names", &pending);
        for id in ["built", "withdrawn", "waived"] {
            assert!(
                cache.lookup_memo("names", id).is_none(),
                "{id} memo remains"
            );
        }
        for id in ["filed", "unfiled"] {
            assert!(
                cache.lookup_memo("names", id).is_some(),
                "{id} memo missing"
            );
        }
        Ok(())
    }
}
