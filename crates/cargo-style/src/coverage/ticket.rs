//! Evaluate one ticket command against one snapshot.

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::BaseJudgments;
use super::Cell;
use super::CellState;
use super::CoverageCatalog;
use super::CoverageError;
use super::CoverageFilter;
use super::CoverageLedger;
use super::CrateFilter;
use super::ReplyDetail;
use super::RuleFilter;
use super::RuleInputs;
use crate::finding_source::FindingSource;
use crate::ledger_read;
use crate::ledger_read::LedgerRevision;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites::Catalog;
use crate::sites::Rule;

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
        cells:  bool,
    },
    Repeated {
        base:  String,
        cells: Vec<Cell>,
    },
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
            let result = match &self.selection {
                Selection::Coverage {
                    rule,
                    member,
                    cells,
                } => {
                    let filter = CoverageFilter {
                        rule_filter:  rule.clone().map_or(RuleFilter::All, RuleFilter::Named),
                        crate_filter: member
                            .clone()
                            .map_or(CrateFilter::WholeRepository, CrateFilter::Member),
                        detail:       if *cells {
                            ReplyDetail::WithCells
                        } else {
                            ReplyDetail::CountsOnly
                        },
                    };
                    let rules = RuleInputs {
                        catalog: CoverageCatalog::from_native(&native),
                        digest: pins.digest()?,
                        pins,
                    };
                    let reply = filter.reply(
                        &self.repo,
                        CoverageLedger::read(connection, &synced)?,
                        &rules,
                        &native,
                        source,
                    )?;
                    serde_json::from_slice::<Value>(&reply)?["coverage"].take()
                },
                Selection::Repeated { base, cells } => {
                    let judgments = BaseJudgments {
                        synced: &synced,
                        base,
                        catalog: &native,
                        pins: &pins,
                    };
                    let repeated = judgments.repeated(
                        connection,
                        source,
                        cells.iter().filter(|cell| cell.state == CellState::Stale),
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
            Ok(json!({"ledger_revision":revision,"result":result,
                "rules":native.rules().map(Rule::catalog_entry).collect::<Vec<_>>()}))
        })
    }
}
