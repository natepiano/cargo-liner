//! Select the available cells and form tickets for each crate.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;

use super::busy::BusyFiles;
use super::busy::FileAvailability;
use super::constants::LISTED_SITE_LIMIT;
use super::ranking;
use super::ranking::BlockedCellCounts;
use super::ranking::RankAdmission;
use super::ranking::RankedWork;
use super::reply::Exclusion;
use super::reply::ExclusionReason;
use super::reply::RuleCoordinate;
use super::reply::Ticket;
use super::reply::TicketWork;
use super::request::QueueError;
use super::slices;
use super::slices::SliceKind;
use super::state::QueueState;
use crate::constants::UNCOVERED;
use crate::coverage::Cell;
use crate::coverage::CellState;
use crate::finding_source::FindingSource;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::sites::ListedCoordinate;
use crate::sites::SiteMembership;
use crate::sites::Tier;
use crate::tip_view::RepositoryTip;

pub(super) type CellKeys<'a> = HashSet<(&'a str, &'a str)>;

#[derive(Clone, Copy)]
pub(super) struct TicketInputs<'a> {
    pub(super) tip:      &'a RepositoryTip,
    pub(super) sites:    &'a SiteMembership,
    pub(super) ranked:   &'a RankedWork,
    pub(super) busy:     &'a BusyFiles<'a>,
    pub(super) held:     &'a CellKeys<'a>,
    pub(super) repeated: &'a CellKeys<'a>,
    pub(super) absent:   &'a HashSet<String>,
}

#[derive(Default)]
pub(crate) struct CandidateQueue {
    pub(crate) tickets:        Vec<Ticket>,
    pub(super) exclusions:     Vec<Exclusion>,
    pub(crate) blocked_counts: BlockedCellCounts,
}

#[derive(Default)]
struct PendingCrate<'a> {
    stale:     usize,
    blocked:   usize,
    structure: Vec<&'a Cell>,
    pending:   Vec<&'a Cell>,
}

enum CellAdmission {
    Include,
    Exclude(ExclusionReason),
}

impl CandidateQueue {
    pub(super) fn read(
        source: &mut FindingSource<'_>,
        cells: &[Cell],
        state: &QueueState,
        input: TicketInputs<'_>,
    ) -> Result<Self, QueueError> {
        let mut crates = BTreeMap::<&str, PendingCrate<'_>>::new();
        let mut result = Self::default();
        for cell in cells {
            if input.held.contains(&cell_key(cell)) {
                if state.families.iter().any(|&family| owns(family, cell)) {
                    result.exclude(cell, ExclusionReason::HeldUnchangedSite);
                }
                continue;
            }
            let group = crates.entry(&cell.member).or_default();
            group.stale += usize::from(cell.state == CellState::Stale);
            if cell.state.is_pending() {
                group.pending.push(cell);
                if cell.tier == Tier::D {
                    group.structure.push(cell);
                } else if let RuleFamily::Known(family) = cell.family
                    && family != Family::Modules
                    && ranking::in_scope(&state.family_pilot_scopes, family, &cell.member)
                {
                    group.blocked += 1;
                }
            }
        }
        let mut crates: Vec<_> = crates.into_iter().collect();
        for &family in &state.families {
            crates.sort_by_key(|&(member, ref group)| {
                let structure = family == Family::Modules && !group.structure.is_empty();
                let blocked = if structure { group.blocked } else { 0 };
                (!structure, Reverse(blocked), Reverse(group.stale), member)
            });
            let start = result.tickets.len();
            for &(member, ref group) in &crates {
                let structure = family == Family::Modules && !group.structure.is_empty();
                let mut available = Vec::new();
                for &cell in group.pending.iter().filter(|cell| owns(family, cell)) {
                    let file = cell_file(cell);
                    let admission = input.admit(state, group, family, cell, &file);
                    match admission {
                        CellAdmission::Include => available.push(cell),
                        CellAdmission::Exclude(reason) => result.exclude(cell, reason),
                    }
                }
                if structure {
                    result.structure(source, member, &available, &input)?;
                } else {
                    result.listed(family, member, &available, &input);
                    result.reads(
                        source,
                        family,
                        member,
                        &available,
                        &state.first_files,
                        &input,
                    )?;
                }
            }
            result.tickets[start..].sort_by_key(|ticket| {
                !ticket
                    .files
                    .iter()
                    .any(|path| state.first_files.contains(path))
            });
        }
        result.blocked_counts = BlockedCellCounts::read(cells, &state.family_pilot_scopes);
        result.blocked_counts.sort(&mut result.tickets);
        Ok(result)
    }

    fn exclude(&mut self, cell: &Cell, reason: ExclusionReason) {
        self.exclusions.push(Exclusion {
            rule: cell.rule.clone(),
            path: cell.path.clone(),
            reason,
        });
    }

    fn structure(
        &mut self,
        source: &mut FindingSource<'_>,
        member: &str,
        available: &[&Cell],
        input: &TicketInputs<'_>,
    ) -> Result<(), QueueError> {
        let paths: BTreeSet<_> = available.iter().map(|cell| cell_file(cell)).collect();
        let mut slices = slices::read_slices(
            source,
            input.tip,
            paths.iter().map(String::as_str),
            SliceKind::Structure,
        )?;
        slices.sort_unstable();
        for files in slices {
            let mut cells: Vec<_> = available
                .iter()
                .filter(|cell| files.contains(&cell_file(cell)))
                .map(|cell| (cell.rule.clone(), cell.path.clone()))
                .collect();
            cells.sort_unstable();
            let rules = cells
                .iter()
                .map(|(rule, _)| rule.clone())
                .collect::<BTreeSet<_>>();
            let sites = rules
                .iter()
                .flat_map(|rule| input.sites.coordinates(rule).map(move |site| (rule, site)))
                .filter(|(_, site)| {
                    files.contains(&site.path) && input.tip.crate_of(&site.path) == member
                })
                .map(|(rule, site)| RuleCoordinate {
                    rule:       rule.clone(),
                    coordinate: site.clone(),
                })
                .collect();
            self.tickets.push(Ticket {
                family: Family::Modules,
                member: member.to_owned(),
                files,
                work: TicketWork::Structure {
                    rules: rules.into_iter().collect(),
                    sites,
                    cells,
                },
            });
        }
        Ok(())
    }

    fn listed(
        &mut self,
        family: Family,
        member: &str,
        available: &[&Cell],
        input: &TicketInputs<'_>,
    ) {
        let mut rules = BTreeMap::<&str, HashSet<&str>>::new();
        for cell in available {
            if cell.tier == Tier::B {
                let _ = rules.entry(&cell.rule).or_default().insert(&cell.path);
            }
        }
        for (rule, paths) in rules {
            let mut files = Vec::new();
            let mut sites = Vec::new();
            let mut by_file = BTreeMap::<&str, Vec<&ListedCoordinate>>::new();
            for site in input.sites.coordinates(rule) {
                if paths.contains(site.path.as_str()) && input.tip.crate_of(&site.path) == member {
                    by_file.entry(&site.path).or_default().push(site);
                }
            }
            for (file, group) in by_file {
                if !sites.is_empty() && sites.len() + group.len() > LISTED_SITE_LIMIT {
                    self.tickets.push(listed_ticket(
                        family,
                        member,
                        rule,
                        std::mem::take(&mut files),
                        std::mem::take(&mut sites),
                    ));
                }
                files.push(file.to_owned());
                sites.extend(group.into_iter().cloned());
            }
            if !sites.is_empty() {
                self.tickets
                    .push(listed_ticket(family, member, rule, files, sites));
            }
        }
    }

    fn reads(
        &mut self,
        source: &mut FindingSource<'_>,
        family: Family,
        member: &str,
        available: &[&Cell],
        first_files: &HashSet<String>,
        input: &TicketInputs<'_>,
    ) -> Result<(), QueueError> {
        let mut by_path = BTreeMap::<&str, BTreeSet<&str>>::new();
        for cell in available {
            if cell.tier == Tier::C {
                let _ = by_path.entry(&cell.path).or_default().insert(&cell.rule);
            }
        }
        let mut by_rules = BTreeMap::<Vec<&str>, Vec<&str>>::new();
        for (path, rules) in by_path {
            let groups: (Vec<_>, Vec<_>) = rules.into_iter().partition(|rule| name_bindings(rule));
            for group in <[Vec<_>; 2]>::from(groups)
                .into_iter()
                .filter(|group| !group.is_empty())
            {
                by_rules.entry(group).or_default().push(path);
            }
        }
        for (rules, paths) in by_rules {
            let groups: (Vec<_>, Vec<_>) = paths
                .into_iter()
                .partition(|path| first_files.contains(*path));
            for group in <[Vec<_>; 2]>::from(groups) {
                for files in slices::read_slices(source, input.tip, group, SliceKind::Read)? {
                    self.tickets.push(Ticket {
                        family,
                        member: member.to_owned(),
                        files,
                        work: TicketWork::Read {
                            rules: rules.iter().map(|rule| (*rule).to_owned()).collect(),
                        },
                    });
                }
            }
        }
        Ok(())
    }
}

impl TicketInputs<'_> {
    fn admit(
        &self,
        state: &QueueState,
        group: &PendingCrate<'_>,
        family: Family,
        cell: &Cell,
        file: &str,
    ) -> CellAdmission {
        let structure = family == Family::Modules && !group.structure.is_empty();
        let reason = if !state.in_pilot_scope(&cell.member) {
            ExclusionReason::CrateOutOfScope
        } else if self.repeated.contains(&cell_key(cell)) {
            ExclusionReason::JudgedAtBase
        } else if self.absent.contains(&cell.path) {
            ExclusionReason::AbsentAtBase
        } else if structure && cell.tier != Tier::D {
            ExclusionReason::BlockedByStructure
        } else if let RankAdmission::WaitFor(higher_family) = self.ranked.admits(family, &cell.path)
        {
            ExclusionReason::RankWait { higher_family }
        } else if let FileAvailability::Held(holder) = self.busy.availability(file) {
            ExclusionReason::Busy { holder }
        } else if !structure
            && group
                .structure
                .iter()
                .any(|blocker| cell.path == cell.member || cell.path == blocker.path)
        {
            ExclusionReason::BlockedByStructure
        } else if matches!(cell.tier, Tier::C | Tier::D) && self.tip.blob(file).is_none() {
            ExclusionReason::AbsentAtSyncedTip
        } else {
            return CellAdmission::Include;
        };
        CellAdmission::Exclude(reason)
    }
}

pub(super) fn owns(family: Family, cell: &Cell) -> bool {
    cell.family == RuleFamily::Known(family) || (family == Family::Modules && cell.tier == Tier::D)
}

fn cell_key(cell: &Cell) -> (&str, &str) { (&cell.rule, &cell.path) }

fn cell_file(cell: &Cell) -> String {
    if cell.tier == Tier::D && cell.path == cell.member {
        if cell.member == "." {
            "Cargo.toml".to_owned()
        } else {
            format!("{}/Cargo.toml", cell.member)
        }
    } else {
        cell.path.clone()
    }
}

fn name_bindings(rule: &str) -> bool {
    let base = rule.strip_suffix(UNCOVERED).unwrap_or(rule);
    base.rsplit('/').next() == Some("name-bindings-to-match-parameters.md")
}

fn listed_ticket(
    family: Family,
    member: &str,
    rule: &str,
    files: Vec<String>,
    sites: Vec<ListedCoordinate>,
) -> Ticket {
    Ticket {
        family,
        member: member.to_owned(),
        files,
        work: TicketWork::Listed {
            rule: rule.to_owned(),
            rules: vec![rule.to_owned()],
            sites,
        },
    }
}
