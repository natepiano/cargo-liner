//! Read the arguments and answer a queue request.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use rusqlite::Connection;
use serde_json::Value;

use super::busy::BusyFiles;
use super::constants::SCHEMA;
use super::reply;
use super::reply::Observation;
use super::reply::ObservedTip;
use super::reply::Outcome;
use super::reply::Prerequisite;
use super::reply::Reply;
use super::selection::Selection;
use super::state::Board;
use super::state::QueueState;
use super::state::Reservation;
use super::tickets::CandidateQueue;
use crate::coverage::CoverageError;
use crate::fact_store::FollowSpoolFailure;
use crate::finding::FindingFailure;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::ledger_read;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerRevision;
use crate::next::PhaseDataFailure;
use crate::rule_snapshot::RuleSnapshotFailure;
use crate::sites::Catalog;
use crate::sites::CatalogFailure;
use crate::sites::SitesFailure;

pub(crate) struct UnitRequest {
    pub(crate) repo:   PathBuf,
    pub(crate) ledger: PathBuf,
    pub(crate) unit:   String,
    pub(crate) state:  PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum QueueError {
    #[error(
        "usage: cargo style {0} --repo <path> --ledger <ledger.sqlite> --unit <staff id> --state <state.json>"
    )]
    Usage(&'static str),
    #[error("cannot open the queue state")]
    OpenState(#[source] io::Error),
    #[error("cannot decode the queue state")]
    DecodeState(#[source] serde_json::Error),
    #[error("unsupported queue state schema {0}")]
    StateSchema(u32),
    #[error("queue state names unit {0:?}, but the request names {1:?}")]
    WrongUnit(String, String),
    #[error(transparent)]
    Source(#[from] FindingSourceFailure),
    #[error(transparent)]
    Catalog(#[from] CatalogFailure),
    #[error(transparent)]
    Ledger(#[from] LedgerReadFailure),
    #[error(transparent)]
    Coverage(#[from] CoverageError),
    #[error(transparent)]
    Sites(#[from] SitesFailure),
    #[error(transparent)]
    Finding(#[from] FindingFailure),
    #[error(transparent)]
    Rules(#[from] RuleSnapshotFailure),
    #[error(transparent)]
    Phase(#[from] PhaseDataFailure),
    #[error("{0}")]
    Assignment(String),
    #[error("decision finding {0} is missing from the projection")]
    MissingDecisionFinding(String),
    #[error("cannot read staff record {path}")]
    StaffRecord { path: PathBuf, source: io::Error },
    #[error("invalid staff JSON")]
    StaffDecode(#[source] serde_json::Error),
    #[error("unsupported staff schema: {0}")]
    StaffSchema(Value),
    #[error("cannot read staff configuration {path}")]
    StaffConfig { path: PathBuf, source: io::Error },
    #[error("invalid remote_seconds in staff configuration {0}")]
    StaffRemoteSeconds(PathBuf),
    #[error("natedev not reached")]
    StaffAuthorityUnavailable,
    #[error("{0}")]
    StaffAuthority(String),
    #[error("cannot read workstation configuration {path}")]
    WorkstationConfig { path: PathBuf, source: io::Error },
    #[error("workstation configuration does not name the other machine: {0}")]
    UnknownWorkstation(PathBuf),
    #[error("cannot read the host name")]
    HostName(#[source] io::Error),
    #[error("cannot find the home directory for the staff record")]
    StaffHome,
    #[error("decision path is not UTF-8: {0}")]
    DecisionPathEncoding(PathBuf),
    #[error("decision path has different reads: {0}")]
    DecisionReadConflict(String),
    #[error("decision path has no production store owner: {0}")]
    DecisionReadOwner(String),
    #[error(transparent)]
    FollowSpool(#[from] FollowSpoolFailure),
    #[error("cannot encode the queue reply")]
    Encode(#[from] serde_json::Error),
    #[error("cannot write the queue reply")]
    Output(#[from] io::Error),
}

impl UnitRequest {
    pub(crate) fn parse(
        mut arguments: impl Iterator<Item = OsString>,
        command: &'static str,
    ) -> Result<Self, QueueError> {
        let mut repo = None;
        let mut ledger = None;
        let mut unit = None;
        let mut state = None;
        while let Some(flag) = arguments.next() {
            let slot = match flag.to_str() {
                Some("--repo") => &mut repo,
                Some("--ledger") => &mut ledger,
                Some("--unit") => &mut unit,
                Some("--state") => &mut state,
                _ => return Err(QueueError::Usage(command)),
            };
            if slot.is_some() {
                return Err(QueueError::Usage(command));
            }
            let value = arguments.next().ok_or(QueueError::Usage(command))?;
            if value.is_empty() {
                return Err(QueueError::Usage(command));
            }
            *slot = Some(value);
        }
        Ok(Self {
            repo:   repo.ok_or(QueueError::Usage(command))?.into(),
            ledger: ledger.ok_or(QueueError::Usage(command))?.into(),
            unit:   unit
                .and_then(|text| text.into_string().ok())
                .ok_or(QueueError::Usage(command))?,
            state:  state.ok_or(QueueError::Usage(command))?.into(),
        })
    }

    pub(super) fn answer_queue(self) -> Result<ExitCode, QueueError> {
        let state = QueueState::read(&self.state, &self.unit)?;
        let board = match &state.board {
            Board::Available { reservations } => reservations,
            Board::Unavailable { reason } => {
                let reply = Reply {
                    schema:   SCHEMA,
                    observed: Observation {
                        main_tip:        ObservedTip::Unavailable,
                        synced_tip:      ObservedTip::Unavailable,
                        unit_tip:        ObservedTip::Unavailable,
                        rule_pins:       BTreeMap::new(),
                        ledger_revision: LedgerRevision::Absent,
                    },
                    outcome:  Outcome::Unavailable {
                        prerequisite: Prerequisite::Board { reason },
                    },
                };
                reply::write_line(&serde_json::to_vec(&reply)?)?;
                return Ok(ExitCode::from(4));
            },
        };
        let catalog = Catalog::read(&self.repo)?;
        let mut source = FindingSource::open(&self.repo)?;
        let result = source.read_ledger(&self.ledger, |source, connection| {
            let tip = ledger_read::read_synced_tip(connection)?;
            self.observe(connection, source, &state, board, &catalog, &tip)
        })?;
        reply::write_line(&result)?;
        Ok(ExitCode::SUCCESS)
    }

    fn observe(
        &self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        state: &QueueState,
        board: &[Reservation],
        catalog: &Catalog,
        synced: &str,
    ) -> Result<Vec<u8>, QueueError> {
        let main = source.resolve_branch_point(&state.branch_point)?.clone();
        let unit = source.resolve_unit_branch(&state.unit.branch)?.clone();
        let busy = BusyFiles::read(connection, state, board)?;
        let candidates = if state.families.is_empty() {
            CandidateQueue::default()
        } else {
            Selection {
                state,
                catalog,
                synced,
                unit: &unit,
                busy: &busy,
            }
            .candidates(connection, source, &self.repo)?
            .queue
        };
        let reply = Reply {
            schema:   SCHEMA,
            observed: Observation {
                main_tip:        ObservedTip::from(&main),
                synced_tip:      ObservedTip::Commit(synced),
                unit_tip:        ObservedTip::from(&unit),
                rule_pins:       catalog
                    .rules()
                    .map(|rule| (rule.id.as_str(), rule.pin.as_str()))
                    .collect(),
                ledger_revision: LedgerRevision::read(connection)?,
            },
            outcome:  Outcome::Queue {
                tickets:    candidates.tickets,
                exclusions: candidates.exclusions,
            },
        };
        Ok(serde_json::to_vec(&reply)?)
    }
}
