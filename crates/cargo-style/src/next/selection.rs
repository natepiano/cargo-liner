//! Apply the refill order to one ledger snapshot.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::process::ExitCode;

use rusqlite::Connection;
use sha2::Digest as _;
use sha2::Sha256;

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
use super::state;
use super::state::NextState;
use super::sync;
use super::sync::MainChanges;
use super::take::TicketSelection;
use super::take::Turn;
use crate::fact_store::MemoUpdate;
use crate::facts;
use crate::finding::FilingSites;
use crate::finding_source::AnswerRecall;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::StoredSync;
use crate::ledger_read::decisions::DecisionFindingState;
use crate::ledger_read::decisions::DecisionRows;
use crate::ledger_read::tickets::TicketState;
use crate::ledger_read::tickets::UnitTickets;
use crate::outside_reads;
use crate::outside_reads::RecordedReads;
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
        for (index, board) in [&state.queue.board, state.refreshed_board()]
            .into_iter()
            .enumerate()
        {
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
                        count: self.unclassified(),
                        reason: String::new(),
                        families,
                    });
                },
                NextOutcome::NoWork { .. } | NextOutcome::StructureWait { .. } => {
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
        if self.decisions.is_none() {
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
        let inputs = match self.inputs.take() {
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
        selection.take()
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

/// Answer one `next` request. A stored answer for the same request at the same ledger revision
/// is the reply when its commit resolutions, ancestry and outside reads still give the
/// same result; otherwise the refill runs and stores its reply.
pub(super) fn answer(request: &UnitRequest) -> Result<ExitCode, QueueError> {
    let mut source = FindingSource::open(&request.repo)?;
    let revision = source.read_ledger(&request.ledger, |_, connection| {
        Ok::<_, QueueError>(LedgerRevision::read(connection)?)
    })?;
    let state_bytes = StateBytes::read(request);
    if let AnswerKey::Keyed(key) = AnswerKey::new(request, &state_bytes, &revision)
        && let AnswerRecall::Hit(reply) =
            stage_times::during!(Stage::Cache, || source.cached_answer(&request.unit, &key))
    {
        stage_times::during!(Stage::Reply, || queue::reply::write_line(&reply))?;
        return Ok(ExitCode::SUCCESS);
    }
    // The key covers the state, so read it before recording outside reads.
    // The adapter removes the temporary state file after each call.
    let state = stage_times::during!(Stage::Request, || {
        NextState::read(&request.state, &request.unit)
    })?;
    outside_reads::start();
    source.start_follow_memos(&request.unit);
    let catalog = stage_times::during!(Stage::Request, || Catalog::read(&request.repo))?;
    let (reply, code, revision) = source.read_ledger(&request.ledger, |source, connection| {
        stage_times::during!(Stage::Selection, || {
            let mut refill = Refill::read(connection, &state, &catalog, source)?;
            let outcome = refill.refill(source, request)?;
            let revision =
                stage_times::during!(Stage::Ledger, || LedgerRevision::read(connection))?;
            let (reply, code) = stage_times::during!(Stage::Reply, || refill.reply(outcome))?;
            Ok::<_, QueueError>((reply, code, revision))
        })
    })?;
    if code == ExitCode::SUCCESS
        && let RecordedReads::Checkable(reads) = outside_reads::finish()
        && let AnswerKey::Keyed(key) = AnswerKey::new(request, &state_bytes, &revision)
    {
        stage_times::during!(Stage::Cache, || {
            source.store_answer(&request.unit, &key, reads, &reply);
        });
    }
    stage_times::during!(Stage::Reply, || queue::reply::write_line(&reply))?;
    Ok(code)
}

/// The key covers the repository and ledger paths, the selection state, the unit, and the ledger
/// revision. The state file path changes on each call. A missing revision or an unreadable state
/// prevents recall.
enum AnswerKey {
    Keyed(String),
    Unkeyed,
}

/// The digest of the state file, read once per request so that the recall key and the stored key
/// name the same bytes.
enum StateBytes {
    /// The digest of the selection state, or none when the file does not exist.
    Read(Option<[u8; 32]>),
    Unreadable,
}

impl StateBytes {
    fn read(request: &UnitRequest) -> Self {
        match std::fs::read(&request.state) {
            Ok(bytes) => state::answer_digest(&bytes)
                .map_or(Self::Unreadable, |digest| Self::Read(Some(digest))),
            Err(error) if error.kind() == ErrorKind::NotFound => Self::Read(None),
            Err(_) => Self::Unreadable,
        }
    }
}

impl AnswerKey {
    fn new(request: &UnitRequest, state: &StateBytes, revision: &LedgerRevision) -> Self {
        let LedgerRevision::Revision(revision) = revision else {
            return Self::Unkeyed;
        };
        let StateBytes::Read(state) = state else {
            return Self::Unkeyed;
        };
        let mut digest = Sha256::new();
        digest.update(b"next reply keyed by state bytes\0");
        for part in [
            request.repo.as_os_str(),
            request.ledger.as_os_str(),
            OsStr::new(&request.unit),
        ] {
            digest.update(part.as_encoded_bytes());
            digest.update([0]);
        }
        match state {
            Some(state) => {
                digest.update([1]);
                digest.update(state);
            },
            None => digest.update([0]),
        }
        digest.update(revision.to_le_bytes());
        Self::Keyed(facts::hexadecimal(&digest.finalize()))
    }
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
    use std::fs;

    use cargo_berth_test_support::fixture_tempdir;
    use serde_json::Value;
    use serde_json::json;

    use super::AnswerKey;
    use super::LedgerRevision;
    use super::StateBytes;
    use super::UnitRequest;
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
        cache.store_memos("names", &initial);
        let mut pending = PendingMemos::default();
        for (id, state) in findings {
            assert!(cache.lookup_memo("names", id).is_some());
            if let Some(update) = memo_removal(id, &state) {
                pending.keep(update)?;
            }
        }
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

    fn answer_key(
        first: &[(&str, &str)],
        second: &[(&str, &str)],
    ) -> Result<String, Box<dyn Error>> {
        let folder = fixture_tempdir("cargo-style-answer-key-");
        let request = UnitRequest {
            repo:   "repo".into(),
            ledger: "ledger.sqlite".into(),
            unit:   "style".to_owned(),
            state:  folder.path().join("state.json"),
        };
        let state = json!({
            "schema": super::SCHEMA,
            "unit": {"staff_id": "style", "name": "style", "branch": "style/main"},
            "branch_point": "main",
            "families": [],
            "first_files": [],
            "family_pilot_scopes": {},
            "board": board(first),
            "second_board": board(second),
            "unit_file_holders": {},
            "open_tickets": 1,
            "worktree": "worktree",
            "mechanical_rules": [],
        });
        fs::write(&request.state, serde_json::to_vec(&state)?)?;
        match AnswerKey::new(
            &request,
            &StateBytes::read(&request),
            &LedgerRevision::Revision(1),
        ) {
            AnswerKey::Keyed(key) => Ok(key),
            AnswerKey::Unkeyed => Err("the refill state has no answer key".into()),
        }
    }

    fn board(reservations: &[(&str, &str)]) -> Value {
        let reservations: Vec<_> = reservations
            .iter()
            .map(|(path, status)| json!({"scopes": [path], "edit_blocking_status": status}))
            .collect();
        json!({"status": "available", "reservations": reservations})
    }

    #[test]
    fn answer_key_ignores_clear_board_reservations() -> Result<(), Box<dyn Error>> {
        let blocked = [("src/held.rs", "blocking")];
        let with_clear = [("src/held.rs", "blocking"), ("src/released.rs", "clear")];

        let original = answer_key(&blocked, &blocked)?;
        assert_eq!(
            original,
            answer_key(&with_clear, &blocked)?,
            "a clear reservation on the first board keeps the answer key"
        );
        assert_eq!(
            original,
            answer_key(&blocked, &with_clear)?,
            "a clear reservation on the refreshed board keeps the answer key"
        );
        Ok(())
    }

    #[test]
    fn answer_key_changes_with_blocking_board_reservations() -> Result<(), Box<dyn Error>> {
        let clear = [("src/held.rs", "clear")];
        let blocked = [("src/held.rs", "blocking")];
        let moved = [("src/other.rs", "blocking")];

        let original = answer_key(&blocked, &blocked)?;
        assert_ne!(
            original,
            answer_key(&clear, &blocked)?,
            "releasing a blocked path changes the answer key"
        );
        assert_ne!(
            original,
            answer_key(&blocked, &moved)?,
            "moving a blocked path on the refreshed board changes the answer key"
        );
        Ok(())
    }
}
