//! Exclude unchanged sites that still have open proposals.

use std::collections::HashMap;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;

use super::proposals::ProposalSource;
use super::request::QueueError;
use crate::coverage::Cell;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::ledger_read::OpenFinding;
use crate::ledger_read::OpenFindingState;
use crate::ledger_read::SelectionRows;
use crate::rule_snapshot::RuleSnapshot;

#[derive(PartialEq, Eq)]
enum ProposalStatus {
    Open,
    Closed,
    Absent,
    Unreadable,
}

impl ProposalStatus {
    fn read(source: &ProposalSource, path: &Path) -> Self {
        let proposal = match source.read(path) {
            Ok(proposal) => proposal,
            Err(error) if error.kind() == ErrorKind::NotFound => return Self::Absent,
            Err(_) => return Self::Unreadable,
        };
        if proposal.header().values("status") == ["open"] {
            Self::Open
        } else {
            Self::Closed
        }
    }
}

pub(super) fn unchanged<'a>(
    source: &mut FindingSource<'_>,
    synced: &str,
    cells: &'a [Cell],
    rows: &SelectionRows,
    findings: &[OpenFinding],
    pins: &RuleSnapshot,
    proposals: &ProposalSource,
) -> Result<HashSet<(&'a str, &'a str)>, QueueError> {
    let mut by_cell = HashMap::<(&str, &str), Vec<&OpenFinding>>::new();
    for finding in findings {
        by_cell
            .entry((&finding.rule, &finding.path))
            .or_default()
            .push(finding);
    }
    let mut statuses = HashMap::new();
    let mut held = HashSet::new();
    for cell in cells.iter().filter(|cell| cell.state.is_pending()) {
        let key = (cell.rule.as_str(), cell.path.as_str());
        let Some(findings) = by_cell.get(&key) else {
            continue;
        };
        let Some(judgment) = rows
            .latest_holds
            .get(&(cell.rule.clone(), cell.path.clone()))
        else {
            continue;
        };
        if !pins.current_text_matches(&cell.rule, &judgment.pin)?
            || !all_proposed(findings, pins, proposals, &mut statuses)?
        {
            continue;
        }
        let CommitResolution::Resolved(previous) = source.resolve_commit(&judgment.commit)? else {
            continue;
        };
        let previous = previous.clone();
        if let Some(blob) = source.blob(&previous, &cell.path)?.map(str::to_owned)
            && source.blob(synced, &cell.path)? == Some(blob.as_str())
        {
            let _ = held.insert(key);
        }
    }
    Ok(held)
}

fn all_proposed<'a>(
    findings: &[&'a OpenFinding],
    pins: &RuleSnapshot,
    source: &ProposalSource,
    statuses: &mut HashMap<&'a Path, ProposalStatus>,
) -> Result<bool, QueueError> {
    for finding in findings {
        let OpenFindingState::Filed(proposal) = &finding.state else {
            return Ok(false);
        };
        if !pins.current_text_matches(&finding.rule, &finding.pin)? {
            return Ok(false);
        }
        if *statuses
            .entry(proposal)
            .or_insert_with_key(|path| ProposalStatus::read(source, path))
            != ProposalStatus::Open
        {
            return Ok(false);
        }
    }
    Ok(true)
}
