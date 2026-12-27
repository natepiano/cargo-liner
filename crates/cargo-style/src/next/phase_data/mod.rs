//! Read the inputs that Python `write_phase` gives `phase_text` for a selected ticket.

mod base_tree;
mod cells;
mod constants;
mod held;
mod read_windows;
mod review_scope;
mod rule_texts;
mod targets;
mod test_file;

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use rusqlite::Connection;
use serde::Serialize;

use self::base_tree::BaseTree;
use self::cells::ProposalCell;
use self::held::PhaseFinding;
use self::read_windows::ReadWindow;
use self::review_scope::ReviewScope;
use self::rule_texts::PinnedRuleText;
use self::targets::CrateTargets;
use super::decision_work::DecisionProjection;
use super::reply::TicketOrigin;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::ledger_read;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::held::read_held;
use crate::ledger_read::tickets;
use crate::ledger_read::tickets::WidenedPath;
use crate::queue::reply::Ticket;
use crate::queue::reply::TicketWork;
use crate::queue::selection::SelectionInputs;
use crate::sites::Catalog;
use crate::sites::CatalogFailure;

/// The inputs of the phase that the plan writes for the ticket.
#[derive(Serialize)]
pub(super) struct PhaseData {
    rule_texts:      Vec<PinnedRuleText>,
    crate_targets:   CrateTargets,
    read_windows:    BTreeMap<String, Vec<ReadWindow>>,
    held_findings:   Vec<PhaseFinding>,
    waived_findings: Vec<PhaseFinding>,
    proposal_cells:  Vec<ProposalCell>,
    review_scope:    ReviewScope,
    finding_needs:   BTreeMap<String, Vec<String>>,
    widened:         Vec<WidenedPath>,
}

/// What the phase inputs read for one selected ticket.
pub(super) struct PhaseRequest<'a, 'repo> {
    pub(super) connection: &'a Connection,
    pub(super) catalog:    &'a Catalog,
    pub(super) source:     &'a mut FindingSource<'repo>,
    pub(super) inputs:     &'a SelectionInputs,
    pub(super) id:         &'a str,
    pub(super) ticket:     &'a Ticket,
    pub(super) base:       &'a str,
    pub(super) origin:     TicketOrigin,
    pub(super) projection: &'a DecisionProjection,
}

/// Why the phase inputs of a ticket cannot be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PhaseDataFailure {
    #[error(transparent)]
    Source(#[from] FindingSourceFailure),
    #[error(transparent)]
    Ledger(#[from] LedgerReadFailure),
    #[error(transparent)]
    Catalog(#[from] CatalogFailure),
    #[error("cannot decode the tree of {0}")]
    UndecodableTree(String),
    #[error("{path} is not a file at {commit}")]
    MissingFile { commit: String, path: String },
    #[error("cannot read {path}")]
    Manifest {
        path:  String,
        #[source]
        error: toml::de::Error,
    },
    #[error("{ticket}: no pin for rule {rule}")]
    MissingPin { ticket: String, rule: String },
    #[error("{ticket}: the ledger stores no text for rule blob {blob}")]
    MissingText { ticket: String, blob: String },
    #[error("cannot read rule file {path}")]
    RuleFile {
        path:  PathBuf,
        #[source]
        error: io::Error,
    },
    #[error("no finding {0}")]
    NoFinding(String),
    #[error("{name} matches {count} findings")]
    AmbiguousFinding { name: String, count: usize },
}

impl PhaseRequest<'_, '_> {
    pub(super) fn read(self) -> Result<PhaseData, PhaseDataFailure> {
        let Self {
            connection,
            catalog,
            source,
            inputs,
            id,
            ticket,
            base,
            origin,
            projection,
        } = self;
        let rules = ticket.work.rules();
        let rule_texts = PinnedRuleText::read(
            connection,
            catalog,
            id,
            rules,
            origin,
            &mut source.observations.borrow_mut(),
        )?;
        let tree = BaseTree::read(source, base)?;
        let crate_targets = CrateTargets::read(source, &tree, &ticket.member)?;
        let mut windows = BTreeMap::new();
        if matches!(ticket.work, TicketWork::Read { .. }) {
            for path in &ticket.files {
                windows.insert(
                    path.clone(),
                    read_windows::read_windows(&tree.text(source, path)?),
                );
            }
        }
        let mut held_rows = read_held(connection)?;
        projection.project_held(&mut held_rows);
        let held = held::ticket_held(&held_rows, ticket)?;
        let waived = held::ticket_waived(source, &held_rows, ticket, &rule_texts, base)?;
        let widened = match origin {
            TicketOrigin::New => Vec::new(),
            TicketOrigin::Retained => tickets::widened_paths(connection, id)?,
        };
        let (proposal_cells, review_scope, finding_ids) = match &ticket.work {
            TicketWork::Proposal { decisions, .. } => (
                cells::proposal_cells(connection, catalog, inputs, id, ticket)?,
                review_scope::review_scope(source, &tree, &held, &widened)?,
                decisions.finding_ids.as_slice(),
            ),
            TicketWork::Read { .. } | TicketWork::Listed { .. } | TicketWork::Structure { .. } => {
                (Vec::new(), ReviewScope::Production, [].as_slice())
            },
        };
        let finding_needs = finding_ids
            .iter()
            .map(|finding| {
                Ok((
                    finding.clone(),
                    ledger_read::read_needs(connection, finding)?,
                ))
            })
            .collect::<Result<_, LedgerReadFailure>>()?;
        Ok(PhaseData {
            rule_texts,
            crate_targets,
            read_windows: windows,
            held_findings: held.iter().copied().map(PhaseFinding::from).collect(),
            waived_findings: waived.into_iter().map(PhaseFinding::from).collect(),
            proposal_cells,
            review_scope,
            finding_needs,
            widened,
        })
    }
}
