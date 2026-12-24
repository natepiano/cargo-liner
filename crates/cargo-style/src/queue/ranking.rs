//! Rank work by structure cells, blocked cells and family.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;

use super::reply::Ticket;
use super::reply::TicketKind;
use super::request::QueueError;
use super::state::PilotScope;
use crate::coverage::Cell;
use crate::coverage::CellState;
use crate::finding;
use crate::finding::FilingSites;
use crate::finding_source::FindingSource;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::ledger_read::OpenFinding;
use crate::ledger_read::OpenFindingState;
use crate::ledger_read::SelectionRows;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites::Catalog;
use crate::sites::Tier;

#[derive(Default)]
pub(crate) struct RankedWork(HashMap<String, Family>);

pub(crate) enum RankAdmission {
    Ready,
    WaitFor(Family),
}

#[derive(Clone, Copy)]
pub(super) struct RankInputs<'a> {
    pub(super) synced_tip: &'a str,
    pub(super) scopes:     &'a HashMap<Family, PilotScope>,
    pub(super) native:     &'a Catalog,
    pub(super) pins:       &'a RuleSnapshot,
    pub(super) filing:     FilingSites<'a>,
}

impl RankedWork {
    pub(super) fn read(
        connection: &Connection,
        source: &mut FindingSource<'_>,
        cells: &[Cell],
        findings: &[OpenFinding],
        input: RankInputs<'_>,
    ) -> Result<Self, QueueError> {
        let mut work = Self(HashMap::new());
        Self::visit(
            connection,
            source,
            cells,
            findings,
            input,
            |path, family| work.record(path, family),
        )?;
        Ok(work)
    }

    fn visit(
        connection: &Connection,
        source: &mut FindingSource<'_>,
        cells: &[Cell],
        findings: &[OpenFinding],
        input: RankInputs<'_>,
        mut record: impl FnMut(&str, Family),
    ) -> Result<(), QueueError> {
        for cell in cells {
            if let RuleFamily::Known(family) = cell.family
                && (cell.state.is_pending() || cell.state == CellState::AwaitingMerge)
                && in_scope(input.scopes, family, &cell.member)
            {
                record(&cell.path, family);
            }
        }
        if findings.is_empty() {
            return Ok(());
        }
        let tip = source.tip(input.synced_tip)?;
        let eligible: Vec<_> = findings
            .iter()
            .filter_map(|finding| {
                let id = rule_snapshot::base_rule(&finding.rule);
                let rule = input.native.rule(id).ok()?;
                let RuleFamily::Known(family) = rule.policy.family else {
                    return None;
                };
                in_scope(input.scopes, family, tip.crate_of(&finding.path))
                    .then_some((finding, family))
            })
            .collect();
        let unfiled: Vec<_> = eligible
            .iter()
            .filter(|&(finding, _)| matches!(finding.state, OpenFindingState::Unfiled))
            .map(|(finding, _)| finding.id.clone())
            .collect();
        let filing = finding::eligible_filing_sites(
            connection,
            source,
            input.synced_tip,
            &unfiled,
            input.pins,
            input.filing,
        )?;
        for (finding, family) in eligible {
            if matches!(finding.state, OpenFindingState::Filed(_)) || filing.contains(&finding.id) {
                record(&finding.path, family);
            }
        }
        Ok(())
    }

    pub(crate) fn admits(&self, family: Family, path: &str) -> RankAdmission {
        if family != Family::Modules
            && let Some(&higher) = self.0.get(path)
            && family_rank(higher) < family_rank(family)
        {
            return RankAdmission::WaitFor(higher);
        }
        RankAdmission::Ready
    }

    fn record(&mut self, path: &str, family: Family) {
        let current = self.0.entry(path.to_owned()).or_insert(family);
        if family_rank(family) < family_rank(*current) {
            *current = family;
        }
    }
}

/// The proposal reader needs all open families and each family's highest blocker.
#[derive(Serialize)]
pub(crate) struct ProposalRanks {
    ledger_revision: LedgerRevision,
    families:        HashMap<String, Vec<Family>>,
    waits:           HashMap<Family, HashMap<String, Family>>,
}

impl ProposalRanks {
    pub(crate) fn read(
        repo: &Path,
        ledger: &Path,
        cells: &[Cell],
        scopes: &HashMap<Family, PilotScope>,
        ranked: &[Family],
    ) -> Result<Self, QueueError> {
        let native = Catalog::read(repo)?;
        let mut source = FindingSource::open(repo)?;
        LedgerSnapshot::read(ledger, |connection, synced_tip| {
            let rows = SelectionRows::read(connection)?;
            let pins = RuleSnapshot::from_catalog(&native, &rows.historical_pins);
            let input = RankInputs {
                synced_tip,
                scopes,
                native: &native,
                pins: &pins,
                filing: FilingSites::Ledger,
            };
            let mut families = HashMap::<String, Vec<Family>>::new();
            let mut work = RankedWork::default();
            RankedWork::visit(
                connection,
                &mut source,
                cells,
                &rows.findings,
                input,
                |path, family| {
                    let open = families.entry(path.to_owned()).or_default();
                    if !open.contains(&family) {
                        open.push(family);
                        work.record(path, family);
                    }
                },
            )?;
            let waits = ranked
                .iter()
                .map(|&family| {
                    let blocked = families
                        .keys()
                        .filter_map(|path| match work.admits(family, path) {
                            RankAdmission::Ready => None,
                            RankAdmission::WaitFor(higher) => Some((path.clone(), higher)),
                        })
                        .collect();
                    (family, blocked)
                })
                .collect();
            Ok(Self {
                ledger_revision: LedgerRevision::read(connection)?,
                families,
                waits,
            })
        })
    }
}

pub(super) fn in_scope(scopes: &HashMap<Family, PilotScope>, family: Family, member: &str) -> bool {
    scopes
        .get(&family)
        .is_some_and(|scope| scope.includes(member))
}

pub(crate) const fn family_rank(family: Family) -> u8 {
    match family {
        Family::Types => 0,
        Family::Values => 1,
        Family::Names => 2,
        Family::Modules => 3,
    }
}

#[derive(Default)]
pub(crate) struct BlockedCellCounts(HashMap<String, usize>);

impl BlockedCellCounts {
    pub(super) fn read(cells: &[Cell], scopes: &HashMap<Family, PilotScope>) -> Self {
        let mut blocked = HashMap::<String, usize>::new();
        for cell in cells {
            if cell.state.is_pending()
                && cell.tier != Tier::D
                && let RuleFamily::Known(family) = cell.family
                && in_scope(scopes, family, &cell.member)
            {
                *blocked.entry(cell.member.clone()).or_default() += 1;
            }
        }
        Self(blocked)
    }

    pub(crate) fn order(
        &self,
        kind: TicketKind,
        family: Family,
        member: &str,
    ) -> (bool, Reverse<usize>, u8) {
        let structure = kind == TicketKind::Structure;
        let blocked = if structure {
            self.0.get(member).copied().unwrap_or_default()
        } else {
            0
        };
        (!structure, Reverse(blocked), family_rank(family))
    }

    pub(super) fn sort(&self, tickets: &mut [Ticket]) {
        tickets.sort_by_key(|ticket| self.order(ticket.work.kind(), ticket.family, &ticket.member));
    }
}
