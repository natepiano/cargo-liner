//! Find the rule and file cells of a proposal ticket, as Python `proposal_cells` does.

use rusqlite::Connection;
use serde::Serialize;

use super::PhaseDataFailure;
use crate::constants::UNCOVERED;
use crate::ledger_read::tickets;
use crate::queue::reply::Ticket;
use crate::queue::selection::SelectionInputs;
use crate::rule_snapshot::CandidateSurface;
use crate::rule_snapshot::Surface;
use crate::sites::Catalog;
use crate::sites::Rule;
use crate::sites::Tier;

/// One rule and file that a proposal ticket's judgment covers at the synced tip.
#[derive(Serialize)]
pub(super) struct ProposalCell {
    rule: String,
    path: String,
}

/// The cells of a proposal ticket: each rule with each file it judges there, by rule and then path.
/// A rule outside the catalog, an unclassified rule and a yielded file have no cells.
pub(super) fn proposal_cells(
    connection: &Connection,
    catalog: &Catalog,
    inputs: &SelectionInputs,
    id: &str,
    ticket: &Ticket,
) -> Result<Vec<ProposalCell>, PhaseDataFailure> {
    let yielded = tickets::yielded_paths(connection, id)?;
    let mut cells = Vec::new();
    for rule in ticket.work.rules() {
        let Some((definition, tier)) = component_rule(catalog, rule) else {
            continue;
        };
        for path in ticket.files.iter().filter(|path| !yielded.contains(*path)) {
            if judges(inputs, definition, tier, path) {
                cells.push(ProposalCell {
                    rule: rule.clone(),
                    path: path.clone(),
                });
            }
        }
    }
    cells.sort_by(|left, right| (&left.rule, &left.path).cmp(&(&right.rule, &right.path)));
    Ok(cells)
}

/// The catalog rule of a ticket rule and the tier that judges it. An `#uncovered` rule is the
/// part of a partial tier B rule that its generator misses, and a tier C read judges it.
fn component_rule<'a>(catalog: &'a Catalog, rule: &str) -> Option<(&'a Rule, Tier)> {
    let canonical = rule.strip_suffix(UNCOVERED);
    let definition = catalog.rule(canonical.unwrap_or(rule)).ok()?;
    let tier = definition.policy.tier;
    match canonical {
        _ if tier == Tier::Unclassified => None,
        Some(_)
            if tier == Tier::B
                && definition.has_candidates()
                && definition.policy.surface == CandidateSurface::Declared(Surface::Partial) =>
        {
            Some((definition, Tier::C))
        },
        Some(_) => None,
        None => Some((definition, tier)),
    }
}

/// Whether the ledger records a judgment of the rule at the path.
fn judges(inputs: &SelectionInputs, definition: &Rule, tier: Tier, path: &str) -> bool {
    let tip = inputs.tip();
    if !definition.reach.includes(path) {
        return false;
    }
    match tier {
        Tier::A | Tier::E | Tier::Unclassified => false,
        Tier::B => {
            inputs
                .sites()
                .paths(&definition.id)
                .any(|site| site == path)
                && tip.blob(path).is_some()
        },
        Tier::D => {
            tip.has_rust_path(path)
                || tip.rust_paths().any(|file| tip.crate_of(file) == path)
                || (definition.has_candidates()
                    && inputs
                        .sites()
                        .paths(&definition.id)
                        .any(|site| site == path || tip.crate_of(site) == path))
        },
        Tier::C => tip.has_rust_path(path),
    }
}
