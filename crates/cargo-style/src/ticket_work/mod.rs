//! Prepare operations on a ticket from inputs supplied by the ticket owner.

mod admin;
mod checkpoint;
mod dispatch;
mod formatting;
mod gate;
mod lint_cleanup;
mod lint_records;
mod lint_supervision;
mod migration;
mod paths;
mod phase;
mod pipeline;
mod proofs;
mod proposals;
mod renames;
mod setup;
mod verify;

use std::ffi::OsString;
use std::io;
use std::process::ExitCode;

use serde::Deserialize;
use serde::Serialize;

use self::admin::RuleChange;
use self::checkpoint::Checkpoint;
use self::checkpoint::Recovery;
use self::dispatch::Dispatch;
use self::dispatch::Widen;
use self::formatting::FormatCheck;
use self::gate::GateInput;
use self::migration::Duplicates;
use self::migration::Migration;
use self::paths::TicketPaths;
use self::phase::Phase;
use self::pipeline::Pipeline;
use self::proposals::Candidates;
use self::proposals::Completion;
use self::proposals::Decisions;
use self::proposals::Destinations;
use self::proposals::Filing;
use self::proposals::Follow;
use self::proposals::Priority;
use self::proposals::ProposalSites;
use self::proposals::Ranking;
use self::proposals::Reopen;
use self::setup::LineCounts;
use self::verify::VerifyInput;
use self::verify::VerifyPlan;
use crate::coverage::TicketCoverage;
use crate::error_chain;
use crate::finding_source::FindingSourceFailure;
use crate::ledger_read::LedgerReadFailure;
use crate::queue::request::QueueError;
use crate::rename_admission::AdmissionError;
use crate::rename_applied::AppliedError;
use crate::rule_snapshot::RuleCatalog;
use crate::sites::Evaluation;
use crate::stage_times;
use crate::stage_times::Stage;
use crate::ticket::ReaderRefusal;
use crate::ticket::ReaderRequirements;

pub(crate) const SUBCOMMAND: &str = "ticket-work";

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request {
    Candidates(Candidates),
    Checkpoint(Checkpoint),
    Completion(Completion),
    Decisions(Decisions),
    Dispatch(Dispatch),
    Destinations(Destinations),
    Duplicates(Duplicates),
    Filing(Filing),
    Follow(Follow),
    Format(FormatCheck),
    GatePlan(Box<GateInput>),
    Migration(Box<Migration>),
    Phase(Box<Phase>),
    Pipeline(Pipeline),
    ProposalSites(ProposalSites),
    Priority(Priority),
    Ranking(Box<Ranking>),
    Recover(Recovery),
    Reopen(Reopen),
    RepositorySetup,
    CheckedSetup { requirements: ReaderRequirements },
    RuleChange(Box<RuleChange>),
    TicketCoverage(Box<TicketCoverage>),
    TicketPaths(TicketPaths),
    LineCounts(LineCounts),
    RuleCatalog(RuleCatalog),
    RuleEvaluation(Box<Evaluation>),
    VerifyPlan(VerifyInput),
    Widen(Widen),
}

#[derive(Debug, thiserror::Error)]
enum RequestError {
    #[error("ticket-work takes one JSON request on stdin")]
    Arguments,
    #[error(transparent)]
    Ranking(Box<QueueError>),
    #[error(transparent)]
    Ledger(#[from] LedgerReadFailure),
    #[error(transparent)]
    Applied(#[from] AppliedError),
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("unknown finding {0}")]
    MissingFinding(String),
    #[error("git status returned an incomplete path record")]
    Status,
    #[error(transparent)]
    Reader(#[from] ReaderRefusal),
    #[error("{0}")]
    Format(String),
    #[error("cannot read formatting inputs")]
    Read(#[from] io::Error),
    #[error("cannot decode the ticket-work request")]
    Decode(#[source] serde_json::Error),
    #[error("cannot write the ticket-work reply")]
    Encode(#[source] serde_json::Error),
    #[error(transparent)]
    Source(#[from] FindingSourceFailure),
    #[error("cannot read manifest {path}")]
    Manifest {
        path:   String,
        #[source]
        source: Box<toml::de::Error>,
    },
}

pub(crate) fn run(mut arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match stage_times::record(|| answer(arguments.next().as_ref())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cargo-style: {}", error_chain(&error));
            ExitCode::from(2)
        },
    }
}

fn answer(argument: Option<&OsString>) -> Result<(), RequestError> {
    if argument.is_some() {
        return Err(RequestError::Arguments);
    }
    let mut input = io::stdin().lock();
    let request = Request::deserialize(&mut serde_json::Deserializer::from_reader(&mut input))
        .map_err(RequestError::Decode)?;
    if !matches!(
        request,
        Request::RepositorySetup | Request::CheckedSetup { .. }
    ) {
        serde_json::Deserializer::from_reader(&mut input)
            .end()
            .map_err(RequestError::Decode)?;
    }
    match request {
        Request::Candidates(input) => reply(&input.read()?),
        Request::Checkpoint(input) => reply(&input.next()?),
        Request::Completion(input) => reply(&input.read()?),
        Request::Decisions(input) => reply(&input.approved()),
        Request::Dispatch(input) => reply(&input.paths()),
        Request::Destinations(input) => reply(&input.locate()?),
        Request::Duplicates(input) => reply(&input.matches()),
        Request::Filing(input) => reply(&input.decisions()),
        Request::Follow(input) => reply(&input.plan()),
        Request::Format(input) => reply(&input.next()?),
        Request::GatePlan(input) => reply(&input.plan()?),
        Request::Migration(input) => reply(&input.plan()),
        Request::Phase(input) => reply(&input.prepare()),
        Request::Pipeline(input) => reply(&input.check()?),
        Request::ProposalSites(input) => reply(&input.read()?),
        Request::Priority(input) => reply(&input.line()),
        Request::Ranking(input) => reply(
            &input
                .read()
                .map_err(|error| RequestError::Ranking(Box::new(error)))?,
        ),
        Request::Recover(input) => reply(&input.plan()),
        Request::RepositorySetup => setup::serve(input),
        Request::CheckedSetup { requirements } => {
            requirements.check()?;
            println!("ready");
            setup::serve(input)
        },
        Request::RuleEvaluation(input) => reply(&input.evaluate()),
        Request::RuleChange(input) => reply(&input.plan()),
        Request::TicketCoverage(input) => reply(&input.read()),
        Request::TicketPaths(input) => reply(&input.read()),
        Request::LineCounts(input) => reply(&input.read()),
        Request::RuleCatalog(input) => reply(&input.read()),
        Request::Reopen(input) => reply(&input.plan()),
        Request::VerifyPlan(input) => reply(&VerifyPlan::read(&input)?),
        Request::Widen(input) => reply(&input.plan()),
    }
}

fn reply(value: &impl Serialize) -> Result<(), RequestError> {
    stage_times::during!(Stage::Reply, || serde_json::to_writer(
        io::stdout().lock(),
        value
    )
    .map_err(RequestError::Encode))
}
