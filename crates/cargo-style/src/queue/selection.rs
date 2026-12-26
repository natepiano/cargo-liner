//! Project coverage and select candidates for the requested unit.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

use rusqlite::Connection;

use super::busy::BusyFiles;
use super::held;
use super::ranking::RankAdmission;
use super::ranking::RankInputs;
use super::ranking::RankNotes;
use super::ranking::RankedWork;
use super::request::QueueError;
use super::state::QueueState;
use super::tickets;
use super::tickets::CandidateQueue;
use super::tickets::CellKeys;
use super::tickets::TicketInputs;
use crate::coverage;
use crate::coverage::BaseJudgments;
use crate::coverage::Cell;
use crate::coverage::CellState;
use crate::finding::FilingSites;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::OpenFinding;
use crate::ledger_read::SelectionRows;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites::Catalog;
use crate::sites::SiteMembership;
use crate::sites::SiteProjection;
use crate::sites::Tier;
use crate::stage_times;
use crate::stage_times::Stage;
use crate::tip_view::RepositoryTip;

pub(crate) struct Selection<'a> {
    pub(crate) state:   &'a QueueState,
    pub(crate) catalog: &'a Catalog,
    pub(crate) synced:  &'a str,
    pub(crate) unit:    &'a CommitResolution,
    pub(crate) busy:    &'a BusyFiles<'a>,
}

pub(crate) struct SelectionWork {
    pub(crate) queue:           CandidateQueue,
    /// The ranks that admit work.
    pub(crate) ranked:          Rc<RankedWork>,
    /// The ranks that `rank_notes` comes from.
    pub(crate) note_ranks:      Rc<RankedWork>,
    pub(crate) rank_notes:      RankNotes,
    pub(crate) blocked_crates:  Vec<String>,
    pub(crate) repeated:        Vec<Cell>,
    pub(crate) structure_files: HashSet<String>,
}

pub(crate) struct SelectionInputs {
    tip:             Rc<RepositoryTip>,
    sites:           SiteMembership,
    rows:            SelectionRows,
    cells:           Vec<Cell>,
    pub(crate) pins: RuleSnapshot,
}

impl SelectionInputs {
    pub(crate) fn findings(&self) -> &[OpenFinding] { &self.rows.findings }

    /// The synced tip that the selection read.
    pub(crate) fn tip(&self) -> &RepositoryTip { &self.tip }

    /// The listed sites at the synced tip.
    pub(crate) const fn sites(&self) -> &SiteMembership { &self.sites }
}

impl Selection<'_> {
    pub(super) fn candidates(
        &self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        repo: &Path,
    ) -> Result<SelectionWork, QueueError> {
        let inputs = self.read_inputs(connection, source, repo)?;
        self.select(
            connection,
            source,
            &inputs,
            inputs.findings(),
            FilingSites::Ledger,
        )
    }

    pub(crate) fn read_inputs(
        &self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        repo: &Path,
    ) -> Result<SelectionInputs, QueueError> {
        let tip = source.tip(self.synced)?;
        let sites = self.catalog.membership(
            repo,
            connection,
            self.synced,
            source,
            &tip,
            SiteProjection::Coordinates,
        )?;
        let rows = stage_times::during!(Stage::Ledger, || SelectionRows::read(connection))?;
        let pins = RuleSnapshot::from_catalog(self.catalog, &rows.historical_pins);
        let cells =
            coverage::project_cells(connection, self.synced, source, self.catalog, &pins, &sites)?;
        Ok(SelectionInputs {
            tip,
            sites,
            rows,
            cells,
            pins,
        })
    }

    pub(crate) fn select(
        &self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        inputs: &SelectionInputs,
        findings: &[OpenFinding],
        filing: FilingSites<'_>,
    ) -> Result<SelectionWork, QueueError> {
        let SelectionInputs {
            tip,
            sites,
            rows,
            cells,
            pins,
        } = inputs;
        let ranked = Rc::new(RankedWork::read(
            connection,
            source,
            cells,
            findings,
            RankInputs {
                synced_tip: self.synced,
                scopes: &self.state.family_pilot_scopes,
                native: self.catalog,
                pins,
                filing,
            },
        )?);
        let held = held::unchanged(
            source,
            self.synced,
            cells,
            rows,
            findings,
            pins,
            &self.state.proposals,
        )?;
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
                    pins,
                };
                (judgments.repeated(connection, source, stale)?, absent)
            },
        };
        let queue = CandidateQueue::read(
            source,
            cells,
            self.state,
            TicketInputs {
                tip,
                sites,
                ranked: &ranked,
                busy: self.busy,
                held: &held,
                repeated: &repeated,
                absent: &absent,
            },
        )?;
        let rank_notes = rank_notes(self.state, &ranked, cells, &held);
        let blocked_crates = blocked_crates(self.state, cells, &held);
        let structure_files = structure_files(cells, &held);
        let repeated = cells
            .iter()
            .filter(|cell| repeated.contains(&(cell.rule.as_str(), cell.path.as_str())))
            .cloned()
            .collect();
        Ok(SelectionWork {
            queue,
            note_ranks: Rc::clone(&ranked),
            ranked,
            rank_notes,
            blocked_crates,
            repeated,
            structure_files,
        })
    }
}

fn structure_files(cells: &[Cell], held: &CellKeys<'_>) -> HashSet<String> {
    cells
        .iter()
        .filter(|cell| {
            cell.tier == Tier::D
                && cell.state != CellState::Current
                && !held.contains(&(cell.rule.as_str(), cell.path.as_str()))
        })
        .map(|cell| {
            if cell.path == cell.member {
                if cell.member == "." {
                    "Cargo.toml".to_owned()
                } else {
                    format!("{}/Cargo.toml", cell.member)
                }
            } else {
                cell.path.clone()
            }
        })
        .collect()
}

fn rank_notes(
    state: &QueueState,
    ranked: &RankedWork,
    cells: &[Cell],
    held: &CellKeys<'_>,
) -> RankNotes {
    let mut notes = RankNotes::new();
    for cell in cells {
        if cell.state.is_pending()
            && state.in_pilot_scope(&cell.member)
            && !held.contains(&(cell.rule.as_str(), cell.path.as_str()))
            && let RuleFamily::Known(family) = cell.family
            && state.families.contains(&family)
            && let RankAdmission::WaitFor(higher) = ranked.admits(family, &cell.path)
        {
            let _ = notes.insert((cell.path.clone(), family), higher);
        }
    }
    notes
}

#[derive(PartialEq, Eq)]
enum StructureAdmission {
    AllBlocked,
    HasAvailableCell,
}

fn blocked_crates(state: &QueueState, cells: &[Cell], held: &CellKeys<'_>) -> Vec<String> {
    let eligible = cells.iter().filter(|cell| {
        cell.state.is_pending()
            && state.in_pilot_scope(&cell.member)
            && !held.contains(&(cell.rule.as_str(), cell.path.as_str()))
    });
    let families = &state.families;
    let mut own = BTreeMap::<(&str, Family), StructureAdmission>::new();
    let mut structure = BTreeMap::<&str, HashSet<&str>>::new();
    for cell in eligible.clone().filter(|cell| cell.tier == Tier::D) {
        let _ = structure
            .entry(&cell.member)
            .or_default()
            .insert(&cell.path);
    }
    for cell in eligible {
        if let RuleFamily::Known(family) = cell.family
            && families.contains(&family)
        {
            let blocked = structure.get(cell.member.as_str()).is_some_and(|paths| {
                cell.path == cell.member || paths.contains(cell.path.as_str())
            });
            let all_blocked = own
                .entry((&cell.member, family))
                .or_insert(StructureAdmission::AllBlocked);
            if !blocked {
                *all_blocked = StructureAdmission::HasAvailableCell;
            }
        }
    }
    own.into_iter()
        .filter(|(_, admission)| *admission == StructureAdmission::AllBlocked)
        .map(|((member, _), _)| member.to_owned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::error::Error;

    use cargo_berth_test_support::fixture_tempdir;
    use rusqlite::Connection;
    use serde_json::json;

    use super::BusyFiles;
    use super::CandidateQueue;
    use super::Catalog;
    use super::Cell;
    use super::CellKeys;
    use super::FindingSource;
    use super::QueueState;
    use super::RankedWork;
    use super::SiteProjection;
    use super::TicketInputs;
    use super::blocked_crates;

    fn names_state() -> serde_json::Result<QueueState> {
        serde_json::from_value(json!({
            "schema": 1,
            "unit": {"staff_id": "101", "branch": "names"},
            "branch_point": "",
            "families": ["names"],
            "family_pilot_scopes": {"names": {"kind": "all_crates"}},
            "first_files": [],
            "board": {"status": "available", "reservations": []},
            "unit_file_holders": {},
        }))
    }

    /// One names cell for each whole crate, and one structure cell for a file of `crates/alpha`.
    fn crate_cells() -> serde_json::Result<Vec<Cell>> {
        serde_json::from_value(json!([
            {
                "rule": "names", "path": "crates/alpha", "crate": "crates/alpha",
                "tier": "B", "family": "names", "state": "open",
            },
            {
                "rule": "names", "path": "crates/beta", "crate": "crates/beta",
                "tier": "B", "family": "names", "state": "open",
            },
            {
                "rule": "structure", "path": "crates/alpha/src/other.rs", "crate": "crates/alpha",
                "tier": "D", "family": "modules", "state": "open",
            },
        ]))
    }

    #[test]
    fn a_crate_cell_waits_only_for_structure_in_its_crate() -> Result<(), Box<dyn Error>> {
        let directory = fixture_tempdir("cargo-style-crate-cell-wait-");
        let repository = gix::init(directory.path())?;
        let synced = gix::ObjectId::empty_tree(repository.object_hash()).to_string();
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE tickets (id TEXT, unit TEXT, state TEXT, created_at TEXT);
             CREATE TABLE ticket_reservations (ticket TEXT, plan TEXT);
             CREATE TABLE listed_rules (rule TEXT, rule_blob TEXT, tip TEXT);
             CREATE TABLE listed_sites (rule TEXT, path TEXT, line INTEGER, text TEXT, tip TEXT);",
        )?;
        let state = names_state()?;
        let cells = crate_cells()?;
        let mut source = FindingSource::open(directory.path())?;
        let tip = source.tip(&synced)?;
        // The fixture has no rule files, so the catalog and the site membership are empty.
        let sites = Catalog::read_at(directory.path(), None)?.membership(
            directory.path(),
            &connection,
            &synced,
            &mut source,
            &tip,
            SiteProjection::Coordinates,
        )?;
        let queue = CandidateQueue::read(
            &mut source,
            &cells,
            &state,
            TicketInputs {
                tip:      &tip,
                sites:    &sites,
                ranked:   &RankedWork::default(),
                busy:     &BusyFiles::read(&connection, &state, &[])?,
                held:     &CellKeys::new(),
                repeated: &CellKeys::new(),
                absent:   &HashSet::new(),
            },
        )?;
        assert_eq!(
            serde_json::to_value(&queue.exclusions)?,
            json!([{
                "rule": "names",
                "path": "crates/alpha",
                "reason": {"kind": "blocked_by_structure"},
            }])
        );
        Ok(())
    }

    #[test]
    fn a_crate_cell_blocks_only_the_crate_with_structure() -> Result<(), Box<dyn Error>> {
        assert_eq!(
            blocked_crates(&names_state()?, &crate_cells()?, &CellKeys::new()),
            ["crates/alpha"]
        );
        Ok(())
    }
}
