//! Fill one proposal ticket from buildable decisions, as Python `fill_decision_batch`.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::path::PathBuf;

use super::evidence;
use super::selection::DecisionCandidate;
use super::selection::DecisionSelection;
use crate::ledger_read::decisions::FindingKind;
use crate::queue::reply::ProposalDecisions;
use crate::queue::request::QueueError;
use crate::queue::slices::Limits;
use crate::queue::slices::SliceKind;
use crate::rule_snapshot::Family;
use crate::sites::ProposalMode;
use crate::sites::Tier;

/// One crate's approved findings, selected under the file and line caps.
pub(in crate::next) struct DecisionBatch {
    pub(in crate::next) member:    String,
    pub(in crate::next) files:     Vec<String>,
    pub(in crate::next) rules:     Vec<String>,
    /// The decisions in selection order; the first is the primary decision.
    pub(in crate::next) decisions: Vec<PathBuf>,
    finding_ids:                   Vec<String>,
}

/// One finding that the batch admitted, with the decision that holds it.
struct Admitted {
    issue:       PathBuf,
    id:          String,
    path:        String,
    restructure: StructureLimit,
}

/// Whether an admitted finding puts the batch under the structure caps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StructureLimit {
    Applies,
    DoesNotApply,
}

impl DecisionBatch {
    /// The decision columns of the proposal ticket that builds this batch.
    pub(in crate::next) fn proposal_decisions(&self) -> ProposalDecisions {
        ProposalDecisions {
            proposal:    self.decisions[0].clone(),
            proposals:   self
                .decisions
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            finding_ids: self
                .finding_ids
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        }
    }
}

impl DecisionSelection<'_, '_> {
    /// Fill one rule and crate, then add same-family findings on its selected files.
    ///
    /// `candidates` are in work order and share `family`; the first is the primary decision.
    pub(in crate::next) fn fill_batch(
        &mut self,
        candidates: &[&DecisionCandidate],
        family: Family,
    ) -> Result<DecisionBatch, QueueError> {
        let first = candidates[0];
        let primary: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|candidate| candidate.member == first.member && candidate.rule == first.rule)
            .collect();
        let primary_files: BTreeSet<String> = primary
            .iter()
            .flat_map(|candidate| &candidate.findings)
            .map(|id| self.decisions.finding(id).map(|row| row.path.clone()))
            .collect::<Result<_, QueueError>>()?;
        let lengths = self.line_counts(&primary_files)?;
        let mut selected = Vec::new();
        for path in &primary_files {
            for candidate in &primary {
                for id in &candidate.findings {
                    if &self.decisions.finding(id)?.path == path {
                        let finding = self.admission(candidate, id)?;
                        admit(&mut selected, finding, &lengths);
                    }
                }
            }
        }
        let files: BTreeSet<String> = selected
            .iter()
            .map(|finding| finding.path.clone())
            .collect();
        for candidate in candidates {
            if candidate.member == first.member
                && candidate.family == family
                && candidate.rule != first.rule
            {
                for id in &candidate.findings {
                    if files.contains(&self.decisions.finding(id)?.path) {
                        let finding = self.admission(candidate, id)?;
                        admit(&mut selected, finding, &lengths);
                    }
                }
            }
        }
        let mut finding_ids = Vec::new();
        let mut decisions = Vec::new();
        for finding in selected {
            if !finding_ids.contains(&finding.id) {
                finding_ids.push(finding.id);
            }
            if !decisions.contains(&finding.issue) {
                decisions.push(finding.issue);
            }
        }
        let rules = finding_ids
            .iter()
            .map(|id| self.decisions.finding(id).map(|row| row.rule.clone()))
            .collect::<Result<BTreeSet<_>, QueueError>>()?;
        let files = finding_ids
            .iter()
            .map(|id| self.decisions.finding(id).map(|row| row.path.clone()))
            .collect::<Result<BTreeSet<_>, QueueError>>()?;
        Ok(DecisionBatch {
            member: first.member.clone(),
            files: files.into_iter().collect(),
            rules: rules.into_iter().collect(),
            decisions,
            finding_ids,
        })
    }

    fn admission(&self, candidate: &DecisionCandidate, id: &str) -> Result<Admitted, QueueError> {
        let rule = self.catalog.rule(&candidate.rule)?;
        let finding = self.decisions.finding(id)?;
        let kind = if rule.policy.tier == Tier::D || rule.mode == ProposalMode::Restructure {
            FindingKind::Restructure
        } else {
            finding.kind
        };
        let restructure = if kind == FindingKind::Restructure
            && !self
                .state
                .mechanical_rules
                .contains(evidence::rule_stem(&candidate.rule))
        {
            StructureLimit::Applies
        } else {
            StructureLimit::DoesNotApply
        };
        Ok(Admitted {
            issue: candidate.issue.clone(),
            id: id.to_owned(),
            path: finding.path.clone(),
            restructure,
        })
    }

    /// Source lengths at the synced tip, as Python `source_line_counts`.
    fn line_counts(
        &mut self,
        paths: &BTreeSet<String>,
    ) -> Result<HashMap<String, usize>, QueueError> {
        let tip = self.source.tip(self.synced)?;
        let mut lengths = HashMap::new();
        for path in paths {
            let blob = tip.blob(path).ok_or_else(|| {
                QueueError::Assignment(format!("{path} is not in synced commit {}", self.synced))
            })?;
            let _ = lengths.insert(path.clone(), self.source.line_count(blob)?);
        }
        Ok(lengths)
    }
}

/// Admit a finding when it keeps the batch to one file or under the caps.
fn admit(selected: &mut Vec<Admitted>, finding: Admitted, lengths: &HashMap<String, usize>) {
    let paths: BTreeSet<&str> = selected
        .iter()
        .map(|admitted| admitted.path.as_str())
        .chain(std::iter::once(finding.path.as_str()))
        .collect();
    let kind = if selected
        .iter()
        .chain(std::iter::once(&finding))
        .any(|admitted| admitted.restructure == StructureLimit::Applies)
    {
        SliceKind::Structure
    } else {
        SliceKind::Read
    };
    let limits = Limits::from(kind);
    // The oversized-first-file exception never permits a second file.
    if paths.len() == 1
        || paths.len() <= limits.files
            && paths.iter().map(|path| lengths[*path]).sum::<usize>() <= limits.lines
    {
        selected.push(finding);
    }
}
