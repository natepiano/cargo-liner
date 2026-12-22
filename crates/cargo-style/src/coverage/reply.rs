//! Count coverage and write the selected cell projection.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::Serialize;

use super::catalog::CoverageRule;
use super::completion;
use super::membership::CoverageComponent;
use super::membership::CoveredPath;
use crate::ledger_read::LedgerRevision;
use crate::rule_snapshot;
use crate::rule_snapshot::RuleFamily;
use crate::sites::Catalog;
use crate::sites::RuleInputScope;
use crate::sites::Tier;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CellState {
    Open,
    Stale,
    Current,
    #[serde(rename = "awaiting merge")]
    AwaitingMerge,
}

impl CellState {
    pub(crate) const fn is_pending(self) -> bool { matches!(self, Self::Open | Self::Stale) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HeldCoverage {
    Current,
    NoCurrentHold,
}

#[derive(Clone, Default, Serialize)]
struct StateCounts {
    current:        usize,
    stale:          usize,
    open:           usize,
    awaiting_merge: usize,
    held:           usize,
}

impl StateCounts {
    fn record(&mut self, state: CellState, held: HeldCoverage) {
        match state {
            CellState::Open => self.open += 1,
            CellState::Stale => self.stale += 1,
            CellState::Current => self.current += 1,
            CellState::AwaitingMerge => self.awaiting_merge += 1,
        }
        if held == HeldCoverage::Current {
            self.held += 1;
        }
    }

    const fn add(&mut self, other: &Self) {
        self.current += other.current;
        self.stale += other.stale;
        self.open += other.open;
        self.awaiting_merge += other.awaiting_merge;
        self.held += other.held;
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Cell {
    pub(crate) rule:   String,
    pub(crate) path:   String,
    #[serde(rename = "crate")]
    pub(crate) member: String,
    pub(crate) tier:   Tier,
    pub(crate) family: RuleFamily,
    pub(crate) state:  CellState,
}

#[derive(Clone, Serialize)]
struct RuleCounts<'a> {
    rule_id:     &'a str,
    tier:        Tier,
    input_scope: RuleInputScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    complete:    Option<bool>,
    #[serde(flatten)]
    counts:      StateCounts,
}

#[derive(Serialize)]
struct FamilyCounts {
    family: Option<&'static str>,
    #[serde(flatten)]
    counts: StateCounts,
}

pub(super) enum CellProjection {
    CountsOnly,
    IncludeCells(Vec<Cell>),
}

impl CellProjection {
    const fn is_counts_only(&self) -> bool { matches!(self, Self::CountsOnly) }
}

impl Serialize for CellProjection {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::IncludeCells(cells) => cells.serialize(serializer),
            Self::CountsOnly => serializer.serialize_none(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct CoverageReport<'a> {
    #[serde(skip_serializing_if = "CellProjection::is_counts_only")]
    pub(super) cells: CellProjection,
    rules:            Vec<RuleCounts<'a>>,
    families:         Vec<FamilyCounts>,
}

#[derive(Clone, Copy)]
pub(super) enum CellPresentation {
    Show,
    CountOnly,
}

pub(super) struct CoverageTotals<'a> {
    cells:    CellProjection,
    rules:    Vec<RuleCounts<'a>>,
    families: BTreeMap<Option<&'static str>, StateCounts>,
}

pub(super) struct RuleTally<'a> {
    identity: &'a str,
    rule:     &'a CoverageRule,
    counts:   StateCounts,
}

impl<'a> RuleTally<'a> {
    pub(super) fn new(identity: &'a str, rule: &'a CoverageRule) -> Self {
        Self {
            identity,
            rule,
            counts: StateCounts::default(),
        }
    }
}

impl<'a> CoverageTotals<'a> {
    pub(super) const fn new(cells: CellProjection) -> Self {
        Self {
            cells,
            rules: Vec::new(),
            families: BTreeMap::new(),
        }
    }

    pub(super) fn record(
        &mut self,
        tally: &mut RuleTally<'a>,
        component: &CoverageComponent<'_>,
        path: CoveredPath<'_>,
        state: CellState,
        held: HeldCoverage,
        presentation: CellPresentation,
    ) {
        tally.counts.record(state, held);
        if let (CellPresentation::Show, CellProjection::IncludeCells(cells)) =
            (presentation, &mut self.cells)
        {
            cells.push(Cell {
                rule: component.id().to_owned(),
                path: path.path.to_owned(),
                member: path.member.to_owned(),
                tier: component.tier(),
                family: tally.rule.policy.family,
                state,
            });
        }
    }

    pub(super) fn finish_rule(&mut self, tally: RuleTally<'a>, discoveries: usize) {
        let family = self.families.entry(tally.rule.family_name()).or_default();
        for _ in 0..discoveries {
            family.add(&tally.counts);
        }
        let row = RuleCounts {
            rule_id:     tally.identity,
            tier:        tally.rule.policy.tier,
            input_scope: tally.rule.policy.input_scope,
            complete:    None,
            counts:      tally.counts,
        };
        self.rules.extend(std::iter::repeat_n(row, discoveries));
    }

    pub(super) fn finish(mut self) -> CoverageReport<'a> {
        if let CellProjection::IncludeCells(cells) = &mut self.cells {
            cells.sort_unstable_by(|left, right| {
                (&left.rule, &left.path).cmp(&(&right.rule, &right.path))
            });
        }
        CoverageReport {
            cells:    self.cells,
            rules:    self.rules,
            families: self
                .families
                .into_iter()
                .map(|(family, counts)| FamilyCounts { family, counts })
                .collect(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Observation<'a> {
    pub(super) synced_tip:      &'a str,
    pub(super) ledger_revision: LedgerRevision,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum CoverageAnswer<'a> {
    Available(CoverageReport<'a>),
}

#[derive(Serialize)]
pub(super) struct CoverageReply<'a> {
    pub(super) schema:   u32,
    pub(super) observed: Observation<'a>,
    pub(super) coverage: CoverageAnswer<'a>,
}

impl CoverageReport<'_> {
    pub(super) fn order_for_ticket(&mut self, catalog: &Catalog) {
        for row in &mut self.rules {
            let counts = &row.counts;
            row.complete = Some(completion::complete(
                counts.stale,
                counts.open,
                counts.awaiting_merge,
            ));
        }
        let mut order = BTreeMap::new();
        for (index, rule) in catalog.classified_rules().enumerate() {
            order.entry(rule.id.as_str()).or_insert(index);
        }
        self.rules
            .sort_by_key(|row| order.get(row.rule_id).copied());
        if let CellProjection::IncludeCells(cells) = &mut self.cells {
            cells.sort_by_key(|cell| order.get(rule_snapshot::base_rule(&cell.rule)).copied());
        }
    }
}
