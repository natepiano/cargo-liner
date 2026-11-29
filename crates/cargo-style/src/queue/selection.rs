//! Project coverage and select candidates for the requested unit.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::Connection;

use super::QueueError;
use super::busy::BusyFiles;
use super::held;
use super::ranking::RankInputs;
use super::ranking::RankedWork;
use super::state::QueueState;
use super::tickets;
use super::tickets::CandidateQueue;
use super::tickets::TicketInputs;
use crate::coverage;
use crate::coverage::BaseJudgments;
use crate::coverage::CellState;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::SelectionRows;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites::Catalog;
use crate::sites::SiteProjection;

pub(super) struct Selection<'a> {
    pub(super) state:   &'a QueueState,
    pub(super) catalog: &'a Catalog,
    pub(super) synced:  &'a str,
    pub(super) unit:    &'a CommitResolution,
    pub(super) busy:    &'a BusyFiles<'a>,
}

impl Selection<'_> {
    pub(super) fn candidates(
        &self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        repo: &Path,
    ) -> Result<CandidateQueue, QueueError> {
        let tip = source.tip(self.synced)?;
        let sites = self.catalog.membership(
            repo,
            connection,
            self.synced,
            source,
            &tip,
            SiteProjection::Coordinates,
        )?;
        let rows = SelectionRows::read(connection)?;
        let pins = RuleSnapshot::from_catalog(self.catalog, &rows.historical_pins);
        let cells =
            coverage::project_cells(connection, self.synced, source, self.catalog, &pins, &sites)?;
        let ranked = RankedWork::read(
            connection,
            source,
            &cells,
            &rows.findings,
            RankInputs {
                synced_tip: self.synced,
                scopes:     &self.state.family_pilot_scopes,
                native:     self.catalog,
                pins:       &pins,
            },
        )?;
        let held = held::unchanged(source, self.synced, &cells, &rows, &pins)?;
        let (repeated, absent) = match self.unit {
            CommitResolution::Unresolved => (HashSet::new(), HashSet::new()),
            CommitResolution::Resolved(base) => {
                let absent = source.paths_deleted_since(self.synced, base)?;
                let stale = cells.iter().filter(|cell| {
                    cell.state == CellState::Stale
                        && self.state.in_pilot_scope(&cell.member)
                        && self
                            .state
                            .families
                            .iter()
                            .any(|&family| tickets::owns(family, cell))
                        && !held.contains(&(cell.rule.as_str(), cell.path.as_str()))
                });
                let judgments = BaseJudgments {
                    synced: self.synced,
                    base,
                    catalog: self.catalog,
                    pins: &pins,
                };
                (judgments.repeated(connection, source, stale)?, absent)
            },
        };
        CandidateQueue::read(
            source,
            &cells,
            self.state,
            TicketInputs {
                tip:      &tip,
                sites:    &sites,
                ranked:   &ranked,
                busy:     self.busy,
                held:     &held,
                repeated: &repeated,
                absent:   &absent,
            },
        )
    }
}
