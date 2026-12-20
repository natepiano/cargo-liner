//! Plan proposal batches and locate moved sites in committed files.

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::RequestError;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::FindingSource;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::ledger_read::RenameProofTarget;
use crate::rule_snapshot;
use crate::source_lines;
use crate::tip_view;

#[derive(Deserialize)]
pub(super) struct Filing {
    directories: Vec<String>,
    waiting:     HashSet<String>,
    findings:    Vec<Candidate>,
}

#[derive(Deserialize)]
struct Candidate {
    id:               String,
    path:             String,
    rule:             String,
    blob:             String,
    judged_identity:  String,
    current_identity: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum FilingDecision<'a> {
    OpenTicket,
    ChangedRule,
    Batch {
        rule:   &'a str,
        member: &'a str,
        blob:   &'a str,
    },
}

impl Filing {
    pub(super) fn decisions(&self) -> BTreeMap<&str, FilingDecision<'_>> {
        self.findings
            .iter()
            .map(|row| {
                let decision = if self.waiting.contains(&row.id) {
                    FilingDecision::OpenTicket
                } else if row.judged_identity.is_empty()
                    || row.judged_identity != row.current_identity
                {
                    FilingDecision::ChangedRule
                } else {
                    FilingDecision::Batch {
                        rule:   rule_snapshot::base_rule(&row.rule),
                        member: member(&self.directories, &row.path),
                        blob:   &row.blob,
                    }
                };
                (row.id.as_str(), decision)
            })
            .collect()
    }
}

fn member<'a>(directories: &'a [String], path: &str) -> &'a str {
    directories
        .iter()
        .filter(|directory| tip_view::under(path, directory))
        .max_by_key(|directory| directory.len())
        .map_or(".", String::as_str)
}

#[derive(Deserialize)]
pub(super) struct Destinations {
    repo:   PathBuf,
    ledger: PathBuf,
    tip:    String,
    ids:    Vec<String>,
}

#[derive(Serialize)]
pub(super) struct Moves {
    ledger_revision: LedgerRevision,
    moved:           BTreeMap<String, String>,
}

impl Destinations {
    pub(super) fn locate(&self) -> Result<Moves, RequestError> {
        let target = RenameProofTarget::Commit(self.tip.clone());
        let rows = LedgerSnapshot::read_renames(&self.ledger, &self.ids, &target)?;
        let mut source = FindingSource::open(&self.repo)?;
        let mut moved = BTreeMap::new();
        for (id, row) in self.ids.iter().zip(rows.findings) {
            let FindingLookup::Held(held) = row else {
                return Err(RequestError::MissingFinding(id.clone()));
            };
            let site = &held.anchor;
            let text = site.text.trim();
            if source_lines::split_lines(text).count() != 1 {
                continue;
            }
            let original = source.candidate_blob(&self.tip, &site.path)?;
            if source_lines::split_lines(source.text(&original)?).any(|line| line.contains(text)) {
                continue;
            }
            let FindingAnchor::Anchored(anchor) = FindingAnchor::prove(site, &mut source)? else {
                continue;
            };
            let changes = source.changed_paths(&anchor.commit, &self.tip)?;
            let mut gained = changes
                .iter()
                .filter(|path| **path != site.path)
                .filter_map(|path| {
                    match gained_line(&mut source, &anchor.commit, &self.tip, path, text) {
                        Ok(true) => Some(Ok(path)),
                        Ok(false) => None,
                        Err(error) => Some(Err(error)),
                    }
                });
            if let Some(path) = gained.next().transpose()?
                && gained.next().transpose()?.is_none()
            {
                let _ = moved.insert(id.clone(), path.clone());
            }
        }
        Ok(Moves {
            ledger_revision: rows.ledger_revision,
            moved,
        })
    }
}

fn gained_line(
    source: &mut FindingSource<'_>,
    base: &str,
    tip: &str,
    path: &str,
    text: &str,
) -> Result<bool, RequestError> {
    let mut contains = |commit: &str| -> Result<bool, RequestError> {
        let Some(blob) = source.blob(commit, path)?.map(str::to_owned) else {
            return Ok(false);
        };
        Ok(source_lines::split_lines(source.text(&blob)?).any(|line| line.trim() == text))
    };
    Ok(contains(tip)? && !contains(base)?)
}
