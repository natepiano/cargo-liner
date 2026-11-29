//! Rank work by structure cells, blocked cells and family.

use std::cmp::Reverse;
use std::collections::HashMap;

use rusqlite::Connection;

use super::QueueError;
use super::reply::Ticket;
use super::reply::TicketWork;
use super::state::PilotScope;
use crate::constants::UNCOVERED;
use crate::coverage::Cell;
use crate::coverage::CellState;
use crate::finding;
use crate::finding_source::FindingSource;
use crate::ledger_read::OpenFinding;
use crate::ledger_read::OpenFindingState;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites::Catalog;
use crate::sites::Tier;

pub(super) struct RankedWork<'a>(HashMap<&'a str, Family>);

pub(super) enum RankAdmission {
    Ready,
    WaitFor(Family),
}

#[derive(Clone, Copy)]
pub(super) struct RankInputs<'a> {
    pub(super) synced_tip: &'a str,
    pub(super) scopes:     &'a HashMap<Family, PilotScope>,
    pub(super) native:     &'a Catalog,
    pub(super) pins:       &'a RuleSnapshot,
}

impl<'a> RankedWork<'a> {
    pub(super) fn read(
        connection: &Connection,
        source: &mut FindingSource<'_>,
        cells: &'a [Cell],
        findings: &'a [OpenFinding],
        input: RankInputs<'_>,
    ) -> Result<Self, QueueError> {
        let mut work = Self(HashMap::new());
        for cell in cells {
            if let RuleFamily::Known(family) = cell.family
                && (cell.state.is_pending() || cell.state == CellState::AwaitingMerge)
                && in_scope(input.scopes, family, &cell.member)
            {
                work.record(&cell.path, family);
            }
        }
        if findings.is_empty() {
            return Ok(work);
        }
        let tip = source.tip(input.synced_tip)?;
        let eligible: Vec<_> = findings
            .iter()
            .filter_map(|finding| {
                let id = finding
                    .rule
                    .strip_suffix(UNCOVERED)
                    .unwrap_or(&finding.rule);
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
        )?;
        for (finding, family) in eligible {
            if matches!(finding.state, OpenFindingState::Filed(_)) || filing.contains(&finding.id) {
                work.record(&finding.path, family);
            }
        }
        Ok(work)
    }

    pub(super) fn admits(&self, family: Family, path: &str) -> RankAdmission {
        if family != Family::Modules
            && let Some(&higher) = self.0.get(path)
            && family_rank(higher) < family_rank(family)
        {
            return RankAdmission::WaitFor(higher);
        }
        RankAdmission::Ready
    }

    fn record(&mut self, path: &'a str, family: Family) {
        let current = self.0.entry(path).or_insert(family);
        if family_rank(family) < family_rank(*current) {
            *current = family;
        }
    }
}

pub(super) fn in_scope(scopes: &HashMap<Family, PilotScope>, family: Family, member: &str) -> bool {
    scopes
        .get(&family)
        .is_some_and(|scope| scope.includes(member))
}

const fn family_rank(family: Family) -> u8 {
    match family {
        Family::Types => 0,
        Family::Values => 1,
        Family::Names => 2,
        Family::Modules => 3,
    }
}

pub(super) fn order(tickets: &mut [Ticket], cells: &[Cell], scopes: &HashMap<Family, PilotScope>) {
    let mut blocked = HashMap::<&str, usize>::new();
    for cell in cells {
        if cell.state.is_pending()
            && cell.tier != Tier::D
            && let RuleFamily::Known(family) = cell.family
            && in_scope(scopes, family, &cell.member)
        {
            *blocked.entry(&cell.member).or_default() += 1;
        }
    }
    tickets.sort_by_key(|ticket| {
        let structure = matches!(ticket.work, TicketWork::Structure { .. });
        let blocked = if structure {
            blocked
                .get(ticket.member.as_str())
                .copied()
                .unwrap_or_default()
        } else {
            0
        };
        (!structure, Reverse(blocked), family_rank(ticket.family))
    });
}
