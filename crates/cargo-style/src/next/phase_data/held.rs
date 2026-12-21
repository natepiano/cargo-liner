//! Choose the held and waived findings of a ticket, as Python `write_phase` does.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::HashSet;

use serde::Serialize;

use super::PhaseDataFailure;
use super::rule_texts::PinnedRuleText;
use crate::finding_source::FindingSource;
use crate::footprint;
use crate::ledger_read::held::HeldRow;
use crate::ledger_read::held::HeldState;
use crate::ledger_read::held::RenameDisposition;
use crate::queue::reply::Ticket;
use crate::queue::reply::TicketWork;
use crate::sites;

/// A held finding with the fields that the phase text reads.
#[derive(Serialize)]
pub(super) struct PhaseFinding {
    finding_id:   String,
    rule:         String,
    path:         String,
    line:         usize,
    text:         String,
    kind:         String,
    before:       String,
    after:        String,
    proposal:     FiledProposal,
    rename_block: RenameBlock,
}

/// The proposal that a filed finding names.
#[derive(Serialize)]
#[serde(untagged)]
enum FiledProposal {
    Filed(String),
    NotFiled,
}

/// Why an approved rename of the finding cannot be applied.
#[derive(Serialize)]
#[serde(untagged)]
enum RenameBlock {
    Blocked(String),
    Clear,
}

impl From<&HeldRow> for PhaseFinding {
    fn from(row: &HeldRow) -> Self {
        Self {
            finding_id:   row.finding_id.clone(),
            rule:         row.rule.clone(),
            path:         row.path.clone(),
            line:         row.line,
            text:         row.text.clone(),
            kind:         row.kind.clone(),
            before:       row.before.clone(),
            after:        row.after.clone(),
            proposal:     match &row.state {
                HeldState::Filed { proposal } => FiledProposal::Filed(proposal.clone()),
                HeldState::Unfiled
                | HeldState::Waived
                | HeldState::Built
                | HeldState::Withdrawn => FiledProposal::NotFiled,
            },
            rename_block: match &row.rename {
                RenameDisposition::Clear => RenameBlock::Clear,
                RenameDisposition::Blocked { name, line } => RenameBlock::Blocked(format!(
                    "rename blocked by outer binding '{name}' at line {line}"
                )),
                RenameDisposition::Unproved { reason } => RenameBlock::Blocked(reason.clone()),
            },
        }
    }
}

/// The held findings of the ticket. A structure ticket with cells takes the open findings of its
/// files and rules; a proposal ticket takes the findings that its finding ids name.
pub(super) fn ticket_held<'a>(
    rows: &'a [HeldRow],
    ticket: &Ticket,
) -> Result<Vec<&'a HeldRow>, PhaseDataFailure> {
    match &ticket.work {
        TicketWork::Structure { rules, cells, .. } if !cells.is_empty() => Ok(rows
            .iter()
            .filter(|row| {
                ticket.files.contains(&row.path)
                    && rules.contains(&row.rule)
                    && matches!(row.state, HeldState::Unfiled | HeldState::Filed { .. })
            })
            .collect()),
        TicketWork::Proposal { decisions, .. } => {
            let mut named = BTreeMap::new();
            for name in &decisions.finding_ids {
                let row = named_row(rows, name)?;
                named.insert(row.finding_id.as_str(), row);
            }
            Ok(named.into_values().collect())
        },
        TicketWork::Read { .. } | TicketWork::Listed { .. } | TicketWork::Structure { .. } => {
            Ok(Vec::new())
        },
    }
}

/// The one held finding whose id starts with name.
fn named_row<'a>(rows: &'a [HeldRow], name: &str) -> Result<&'a HeldRow, PhaseDataFailure> {
    let mut matches = rows.iter().filter(|row| row.finding_id.starts_with(name));
    match (matches.next(), matches.count()) {
        (Some(row), 0) => Ok(row),
        (Some(_), others) => Err(PhaseDataFailure::AmbiguousFinding {
            name:  name.to_owned(),
            count: others + 1,
        }),
        (None, _) => Err(PhaseDataFailure::NoFinding(name.to_owned())),
    }
}

/// The waived findings in the cells of a structure ticket. A manifest rule's cell is the crate
/// that holds the finding.
pub(super) fn ticket_waived<'a>(
    source: &mut FindingSource<'_>,
    rows: &'a [HeldRow],
    ticket: &Ticket,
    rule_texts: &[PinnedRuleText],
    base: &str,
) -> Result<Vec<&'a HeldRow>, PhaseDataFailure> {
    let TicketWork::Structure { cells, .. } = &ticket.work else {
        return Ok(Vec::new());
    };
    let manifest_rules: HashSet<&str> = rule_texts
        .iter()
        .filter(|pinned| sites::declares_manifest_scope(pinned.text()))
        .map(PinnedRuleText::rule)
        .collect();
    let mut directories: Vec<String> = if manifest_rules.is_empty() {
        Vec::new()
    } else {
        source.tip(base)?.crates().map(str::to_owned).collect()
    };
    directories.sort_by_key(|directory| Reverse(directory.len()));
    let cells: HashSet<(&str, &str)> = cells
        .iter()
        .map(|(rule, path)| (rule.as_str(), path.as_str()))
        .collect();
    Ok(rows
        .iter()
        .filter(|row| matches!(row.state, HeldState::Waived))
        .filter(|row| {
            let cell = if manifest_rules.contains(row.rule.as_str()) {
                directories
                    .iter()
                    .find(|directory| footprint::under(&row.path, directory))
                    .map_or(".", String::as_str)
            } else {
                row.path.as_str()
            };
            cells.contains(&(row.rule.as_str(), cell))
        })
        .collect())
}
