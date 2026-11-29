//! Select candidate tickets for one style unit.

mod busy;
mod constants;
mod held;
mod ranking;
mod reply;
mod selection;
mod slices;
mod state;
mod tickets;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use busy::BusyFiles;
use reply::Observation;
use reply::ObservedTip;
use reply::Outcome;
use reply::Prerequisite;
use reply::Reply;
use rusqlite::Connection;
use selection::Selection;
use state::Board;
use state::QueueState;
use state::Reservation;
use tickets::CandidateQueue;

use crate::coverage::CoverageError;
use crate::finding::FindingFailure;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::rule_snapshot::RuleSnapshotFailure;
use crate::sites::Catalog;
use crate::sites::CatalogFailure;
use crate::sites::SitesFailure;

pub(crate) const SUBCOMMAND: &str = "queue";
const SCHEMA: u32 = 1;

struct QueueRequest {
    repo:   PathBuf,
    ledger: PathBuf,
    unit:   String,
    state:  PathBuf,
}

#[derive(Debug, thiserror::Error)]
enum QueueError {
    #[error(
        "usage: cargo style queue --repo <path> --ledger <ledger.sqlite> --unit <staff id> --state <state.json>"
    )]
    Usage,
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
    #[error("cannot encode the queue reply")]
    Encode(#[from] serde_json::Error),
    #[error("cannot write the queue reply")]
    Output(#[from] io::Error),
}

impl QueueRequest {
    fn parse(mut arguments: impl Iterator<Item = OsString>) -> Result<Self, QueueError> {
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
                _ => return Err(QueueError::Usage),
            };
            if slot.is_some() {
                return Err(QueueError::Usage);
            }
            let value = arguments.next().ok_or(QueueError::Usage)?;
            if value.is_empty() {
                return Err(QueueError::Usage);
            }
            *slot = Some(value);
        }
        Ok(Self {
            repo:   repo.ok_or(QueueError::Usage)?.into(),
            ledger: ledger.ok_or(QueueError::Usage)?.into(),
            unit:   unit
                .and_then(|text| text.into_string().ok())
                .ok_or(QueueError::Usage)?,
            state:  state.ok_or(QueueError::Usage)?.into(),
        })
    }

    fn answer(self) -> Result<ExitCode, QueueError> {
        let state = QueueState::read(&self.state, &self.unit)?;
        let board = match &state.board {
            Board::Available { reservations } => reservations,
            Board::Unavailable { reason } => {
                write_reply(&Reply {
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
                })?;
                return Ok(ExitCode::from(4));
            },
        };
        let catalog = Catalog::read(&self.repo)?;
        let result = LedgerSnapshot::read(&self.ledger, |connection, tip| {
            self.observe(connection, &state, board, &catalog, tip)
        })?;
        write_line(&result)?;
        Ok(ExitCode::SUCCESS)
    }

    fn observe(
        &self,
        connection: &Connection,
        state: &QueueState,
        board: &[Reservation],
        catalog: &Catalog,
        synced: &str,
    ) -> Result<Vec<u8>, QueueError> {
        let mut source = FindingSource::open(&self.repo)?;
        let main = source.resolve_branch_point(&state.branch_point)?.clone();
        let branch = state
            .unit
            .branch
            .strip_prefix("refs/heads/")
            .unwrap_or(&state.unit.branch);
        let unit = source
            .resolve_commit(&format!("refs/heads/{branch}"))?
            .clone();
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
            .candidates(connection, &mut source, &self.repo)?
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

pub(crate) fn run(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match QueueRequest::parse(arguments).and_then(QueueRequest::answer) {
        Ok(code) => code,
        Err(error) => {
            eprintln!(
                "cargo-style: {}",
                crate::error_chain(&error).replace(['\r', '\n'], " ")
            );
            ExitCode::FAILURE
        },
    }
}

fn write_reply(reply: &Reply<'_>) -> Result<(), QueueError> {
    write_line(&serde_json::to_vec(reply)?)
}

fn write_line(line: &[u8]) -> Result<(), QueueError> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(line)?;
    stdout.write_all(b"\n")?;
    Ok(())
}
