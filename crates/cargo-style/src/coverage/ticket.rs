//! Evaluate one ticket command against one snapshot. Return the reads for refill publication.

use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::BaseJudgments;
use super::Cell;
use super::CellState;
use super::CoverageCatalog;
use super::CoverageError;
use super::CoverageFilter;
use super::CoverageInputs;
use super::CoverageLedger;
use super::CrateFilter;
use super::ReplyDetail;
use super::RuleFilter;
use super::ledger::Verdict;
use crate::finding_source::FindingSource;
use crate::ledger_read;
use crate::ledger_read::LedgerRevision;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites::Catalog;
use crate::sites::Rule;
use crate::sites::SiteProjection;

#[derive(Deserialize)]
pub(crate) struct TicketCoverage {
    repo:        PathBuf,
    ledger:      PathBuf,
    checkout:    PathBuf,
    global_root: PathBuf,
    selection:   Selection,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Selection {
    Coverage {
        rule:   Option<String>,
        member: Option<String>,
    },
    Repeated {
        base:  String,
        cells: Vec<Cell>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Evidence {
    Lint(Option<i64>),
    Pin(String),
    Synced(String, bool),
    Ancestor(String, String, bool),
    Branch,
    Compare(i64, String, bool, bool, Vec<String>),
    Verdict(Verdict),
}

#[derive(Default)]
pub(super) enum Publication {
    #[default]
    None,
    Refill(Vec<(String, String, Vec<Evidence>)>),
}

impl Publication {
    pub(super) fn begin(&mut self, rule: &str, path: &str) {
        if let Self::Refill(rows) = self {
            rows.push((rule.to_owned(), path.to_owned(), Vec::new()));
        }
    }

    pub(super) fn record(&mut self, event: impl FnOnce() -> Evidence) {
        if let Self::Refill(rows) = self
            && let Some((_, _, events)) = rows.last_mut()
        {
            events.push(event());
        }
    }

    fn rows(self) -> Vec<(String, String, Vec<Evidence>)> {
        match self {
            Self::None => Vec::new(),
            Self::Refill(rows) => rows,
        }
    }
}

impl TicketCoverage {
    pub(crate) fn read(&self) -> Value {
        self.evaluate()
            .unwrap_or_else(|error| json!({"error":error.to_string()}))
    }

    fn evaluate(&self) -> Result<Value, CoverageError> {
        let native = Catalog::read_at(&self.global_root, Some(&self.checkout))?;
        let mut source = FindingSource::open(&self.repo)?;
        source.read_ledger(&self.ledger, |source, connection| {
            let synced = ledger_read::read_synced_tip(connection)?;
            let pins =
                RuleSnapshot::from_catalog(&native, &ledger_read::historical_pins(connection)?);
            let revision = LedgerRevision::read(connection)?;
            let mut publication = Publication::Refill(Vec::new());
            let result = match &self.selection {
                Selection::Coverage { rule, member } => {
                    let filter = CoverageFilter {
                        rule_filter:  rule.clone().map_or(RuleFilter::All, RuleFilter::Named),
                        crate_filter: member
                            .clone()
                            .map_or(CrateFilter::WholeRepository, CrateFilter::Member),
                        detail:       ReplyDetail::WithCells,
                    };
                    let catalog = CoverageCatalog::from_native(&native);
                    let tip = source.tip(&synced)?;
                    let sites = native.membership(
                        &self.repo,
                        connection,
                        &synced,
                        source,
                        &tip,
                        SiteProjection::Paths,
                    )?;
                    let inputs = CoverageInputs {
                        catalog: &catalog,
                        native:  &native,
                        pins:    &pins,
                        sites:   &sites,
                    };
                    serde_json::to_value(filter.report(
                        CoverageLedger::read(connection, &synced)?,
                        source,
                        inputs,
                        &mut publication,
                    )?)?
                },
                Selection::Repeated { base, cells } => {
                    let judgments = BaseJudgments {
                        synced: &synced,
                        base,
                        catalog: &native,
                        pins: &pins,
                    };
                    let repeated = judgments.compare(
                        connection,
                        source,
                        cells.iter().filter(|cell| cell.state == CellState::Stale),
                        super::RepetitionTarget::Base,
                        &mut publication,
                    )?;
                    let indices: Vec<_> = cells
                        .iter()
                        .enumerate()
                        .filter(|(_, cell)| {
                            cell.state == CellState::Stale
                                && repeated.contains(&(cell.rule.as_str(), cell.path.as_str()))
                        })
                        .map(|(i, _)| i)
                        .collect();
                    json!({"repeated":indices})
                },
            };
            Ok(
                json!({"ledger_revision":revision,"result":result,"reads":publication.rows(),
                "rules":native.rules().map(Rule::catalog_entry).collect::<Vec<_>>()}),
            )
        })
    }
}
