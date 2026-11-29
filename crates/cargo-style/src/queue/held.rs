//! Exclude unchanged sites that still have open proposals.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use super::QueueError;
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
    fn read(path: &Path) -> Self {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Self::Absent,
            Err(_) => return Self::Unreadable,
        };
        let mut lines = text.split(['\r', '\n']);
        if lines.next().is_none_or(|line| line.trim() != "---") {
            return Self::Closed;
        }
        let mut status = Vec::new();
        let mut status_list = false;
        for line in lines {
            if line.trim() == "---" {
                return if status == ["open"] {
                    Self::Open
                } else {
                    Self::Closed
                };
            }
            if !line.starts_with(char::is_whitespace) {
                if let Some((key, value)) = line.split_once(':')
                    && valid_key(key)
                {
                    status_list = key == "status";
                    if status_list {
                        status = values(value);
                    }
                }
            } else if status_list && let Some(value) = line.trim_start().strip_prefix('-') {
                status.extend(values(value));
            }
        }
        Self::Closed
    }
}

pub(super) fn unchanged<'a>(
    source: &mut FindingSource<'_>,
    synced: &str,
    cells: &'a [Cell],
    rows: &SelectionRows,
    pins: &RuleSnapshot,
) -> Result<HashSet<(&'a str, &'a str)>, QueueError> {
    let mut by_cell = HashMap::<(&str, &str), Vec<&OpenFinding>>::new();
    for finding in &rows.findings {
        by_cell
            .entry((&finding.rule, &finding.path))
            .or_default()
            .push(finding);
    }
    let mut proposals = HashMap::new();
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
            || !all_proposed(findings, pins, &mut proposals)?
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
    proposals: &mut HashMap<&'a Path, ProposalStatus>,
) -> Result<bool, QueueError> {
    for finding in findings {
        let OpenFindingState::Filed(proposal) = &finding.state else {
            return Ok(false);
        };
        if !pins.current_text_matches(&finding.rule, &finding.pin)? {
            return Ok(false);
        }
        if *proposals
            .entry(proposal)
            .or_insert_with_key(|path| ProposalStatus::read(path))
            != ProposalStatus::Open
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn valid_key(key: &str) -> bool {
    key.starts_with(|character: char| character.is_ascii_alphabetic() || character == '_')
        && key
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '-' | '_'))
}

fn values(raw: &str) -> Vec<&str> {
    let text = raw.trim();
    if text.starts_with('[') && !text.starts_with("[[") {
        text.trim_matches(['[', ']'])
            .split(',')
            .map(plain)
            .filter(|item| !item.is_empty())
            .collect()
    } else {
        let item = plain(text);
        if item.is_empty() {
            Vec::new()
        } else {
            vec![item]
        }
    }
}

fn plain(raw: &str) -> &str {
    let mut text = raw.trim();
    if text.len() >= 2
        && text.starts_with(['"', '\''])
        && text.as_bytes().first() == text.as_bytes().last()
    {
        text = text[1..text.len() - 1].trim();
    }
    if let Some(link) = text
        .strip_prefix("[[")
        .and_then(|link| link.strip_suffix("]]"))
    {
        let (target, alias) = link.split_once('|').unwrap_or((link, ""));
        if !target.contains(']') && !alias.contains(']') {
            return if alias.is_empty() {
                target.trim()
            } else {
                alias.trim()
            };
        }
    }
    text
}
