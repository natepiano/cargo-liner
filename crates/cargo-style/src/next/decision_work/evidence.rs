//! Check whether an approved finding still holds its source site.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::HashSet;
use std::rc::Rc;

use rusqlite::Connection;

use crate::binding;
use crate::binding::BindingScan;
use crate::binding::Pair;
use crate::coverage::NewerJudgment;
use crate::coverage::SupersedingJudgments;
use crate::declaration_reading::FilingEligibility;
use crate::finding::RuleFindingReader;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::CommitResolution;
use crate::finding_source::EntryKind;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::TreeBlobs;
use crate::ledger_read::AnchorEvidence;
use crate::ledger_read::HeldAnchor;
use crate::ledger_read::HeldSite;
use crate::ledger_read::decisions::DecisionFinding;
use crate::ledger_read::decisions::DecisionFindingState;
use crate::next::constants::NO_MAGIC_VALUES_RULE_STEM;
use crate::queue::request::QueueError;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites;
use crate::sites::Catalog;
use crate::sites::Rule;
use crate::source_lines;

pub(super) struct DecisionEvidence<'a, 'reader> {
    tip:            &'a str,
    pins:           &'a RuleSnapshot,
    judgments:      SupersedingJudgments<'a>,
    sites:          &'reader mut RuleFindingReader,
    lines:          HashMap<(String, String), Rc<HashSet<String>>>,
    deletions_only: HashMap<String, bool>,
}

pub(super) enum FindingDisposition {
    Available,
    Waive(String),
    Wait(String),
}

pub(super) struct SiteAdmission<'a> {
    pub(super) site:   SiteReading<'a>,
    pub(super) rank:   FindingRank,
    pub(super) access: FindingAccess,
}

pub(super) enum SiteReading<'a> {
    Unobserved,
    UnreadDeclaration(&'a HeldSite),
    ReadDeclaration(&'a HeldSite),
}

pub(super) enum FindingRank {
    Lower,
    Unopposed,
}

pub(super) enum FindingAccess {
    Blocked,
    Free,
}

impl<'a, 'reader> DecisionEvidence<'a, 'reader> {
    pub(super) fn new(
        connection: &'a Connection,
        tip: &'a str,
        pins: &'a RuleSnapshot,
        sites: &'reader mut RuleFindingReader,
    ) -> Result<Self, QueueError> {
        Ok(Self {
            tip,
            pins,
            judgments: SupersedingJudgments::read(connection, tip)?,
            sites,
            lines: HashMap::new(),
            deletions_only: HashMap::new(),
        })
    }

    pub(super) fn disposition(
        &mut self,
        source: &mut FindingSource<'_>,
        row: &DecisionFinding,
        admission: &SiteAdmission<'_>,
        rule: &Rule,
    ) -> Result<FindingDisposition, QueueError> {
        let tip = self.tip;
        let path = &row.path;
        if source.blob(tip, path)?.is_none() {
            if let SiteReading::UnreadDeclaration(held) | SiteReading::ReadDeclaration(held) =
                admission.site
                && self.removed(source, &held.finding.anchor)?
            {
                return Ok(FindingDisposition::Waive(format!(
                    "{path} is not in synced commit {tip}"
                )));
            }
            return Ok(FindingDisposition::Wait(format!(
                "{path} is gone. Its code may have moved and needs a new reading."
            )));
        }
        let held = match admission.site {
            SiteReading::Unobserved => return Ok(FindingDisposition::Available),
            SiteReading::UnreadDeclaration(held) => {
                if let FindingAnchor::Anchored(anchor) =
                    RuleFindingReader::prove_anchor(&held.finding.anchor, source)?
                    && let Some(destination) = self.destination(source, tip, row, &anchor.commit)?
                {
                    return Ok(FindingDisposition::Waive(format!(
                        "{path} site moved to {destination} in synced commit {tip}"
                    )));
                }
                held
            },
            SiteReading::ReadDeclaration(held) => held,
        };
        if matches!(admission.rank, FindingRank::Unopposed) {
            return Ok(FindingDisposition::Available);
        }
        let judgment = match admission.access {
            FindingAccess::Free
                if matches!(
                    self.site_eligibility(source, held)?,
                    FilingEligibility::Eligible
                ) =>
            {
                return Ok(FindingDisposition::Available);
            },
            FindingAccess::Free => self.judgments.judge(source, self.pins, row, rule)?,
            FindingAccess::Blocked => {
                let judgment = self.judgments.judge(source, self.pins, row, rule)?;
                if matches!(judgment, NewerJudgment::NotJudgedAgain)
                    || matches!(
                        self.site_eligibility(source, held)?,
                        FilingEligibility::Eligible
                    )
                {
                    return Ok(FindingDisposition::Available);
                }
                judgment
            },
        };
        Ok(match judgment {
            NewerJudgment::Settled(judgment) => FindingDisposition::Waive(format!(
                "{path} judged again in judgment {} without it",
                judgment.judgment_id
            )),
            NewerJudgment::NotJudgedAgain => {
                FindingDisposition::Wait("changed since it was judged".to_owned())
            },
        })
    }

    // If only files disappeared, no surviving file could have gained the code.
    fn removed(
        &mut self,
        source: &mut FindingSource<'_>,
        anchor: &HeldAnchor,
    ) -> Result<bool, FindingSourceFailure> {
        let revisions = match &anchor.evidence {
            AnchorEvidence::Followed(commit) | AnchorEvidence::Recorded(commit) => {
                std::slice::from_ref(commit)
            },
            AnchorEvidence::Judging(judging) => judging.candidates(),
            AnchorEvidence::NoJudgingTicket => return Ok(false),
        };
        for revision in revisions {
            let CommitResolution::Resolved(commit) = source.resolve_commit(revision)?.clone() else {
                return Ok(false);
            };
            if !source.is_ancestor(&commit, self.tip)?
                || source.blob(&commit, &anchor.path)?.is_none()
                || !self.only_deletions(source, &commit)?
            {
                return Ok(false);
            }
        }
        Ok(!revisions.is_empty())
    }

    // Git diff can hide submodule changes. Compare every surviving entry against the old tree.
    fn only_deletions(
        &mut self,
        source: &mut FindingSource<'_>,
        commit: &str,
    ) -> Result<bool, FindingSourceFailure> {
        if let Some(&answer) = self.deletions_only.get(commit) {
            return Ok(answer);
        }
        let TreeBlobs::Listed(old) = source.tree(commit)? else {
            return Ok(false);
        };
        let old = Rc::clone(old);
        let TreeBlobs::Listed(current) = source.tree(self.tip)? else {
            return Ok(false);
        };
        let answer = current.iter().all(|(path, entry)| {
            entry.kind == EntryKind::Directory || old.get(path) == Some(entry)
        });
        let _ = self.deletions_only.insert(commit.to_owned(), answer);
        Ok(answer)
    }

    fn site_eligibility(
        &mut self,
        source: &mut FindingSource<'_>,
        held: &HeldSite,
    ) -> Result<FilingEligibility, QueueError> {
        Ok(self.sites.filing_eligibility(held, self.tip, source)?)
    }

    fn destination(
        &mut self,
        source: &mut FindingSource<'_>,
        tip: &str,
        row: &DecisionFinding,
        read: &str,
    ) -> Result<Option<String>, QueueError> {
        let text = row.text.trim();
        if text.is_empty()
            || source_lines::split_lines(text).count() != 1
            || self
                .lines(source, tip, &row.path)?
                .iter()
                .any(|line| line.contains(text))
        {
            return Ok(None);
        }
        let changed = source.changed_paths(read, tip)?;
        let mut found = None;
        for path in changed.iter().filter(|path| *path != &row.path) {
            if self.lines(source, tip, path)?.contains(text)
                && !self.lines(source, read, path)?.contains(text)
            {
                if found.is_some() {
                    return Ok(None);
                }
                found = Some(path.clone());
            }
        }
        Ok(found)
    }

    fn lines(
        &mut self,
        source: &mut FindingSource<'_>,
        commit: &str,
        path: &str,
    ) -> Result<Rc<HashSet<String>>, QueueError> {
        let key = (commit.to_owned(), path.to_owned());
        if let Some(lines) = self.lines.get(&key) {
            return Ok(Rc::clone(lines));
        }
        let lines = Rc::new(
            source_lines::split_lines(file_text(source, commit, path)?)
                .map(|line| line.trim().to_owned())
                .collect(),
        );
        let _ = self.lines.insert(key, Rc::clone(&lines));
        Ok(lines)
    }
}

pub(super) fn rank_exempts(
    source: &mut FindingSource<'_>,
    tip: &str,
    catalog: &Catalog,
    family: Family,
    row: &DecisionFinding,
    held: &HeldSite,
    findings: &[DecisionFinding],
) -> Result<bool, QueueError> {
    let text = file_text(source, tip, &row.path)?;
    match family {
        Family::Names => {
            let edit = &held.finding.edit;
            let Pair::Local(rename) = binding::read_pair(
                edit.kind.as_str(),
                &edit.before,
                &edit.after,
                row.line,
                &row.text,
            ) else {
                return Ok(false);
            };
            Ok(BindingScan::read(text.to_owned())
                .is_ok_and(|scan| scan.proves_local_binding(&rename)))
        },
        Family::Values if rule_stem(&row.rule) == NO_MAGIC_VALUES_RULE_STEM => {
            let lines: Vec<_> = source_lines::split_lines(text).map(str::trim).collect();
            let line = located_line(row, &lines);
            let occupied: Vec<_> = findings
                .iter()
                .filter(|other| {
                    other.path == row.path
                        && matches!(
                            other.state,
                            DecisionFindingState::Filed | DecisionFindingState::Unfiled
                        )
                        && catalog
                            .rule(rule_snapshot::base_rule(&other.rule))
                            .is_ok_and(|rule| {
                                rule.policy.family == RuleFamily::Known(Family::Types)
                            })
                })
                .map(|other| located_line(other, &lines))
                .collect();
            Ok(sites::unoccupied_test_region(
                &row.path, text, line, &occupied,
            ))
        },
        _ => Ok(false),
    }
}

fn located_line(row: &DecisionFinding, lines: &[&str]) -> usize {
    let mut line = 0;
    let mut distance = usize::MAX;
    for (index, text) in lines.iter().enumerate() {
        if *text != row.text.trim() {
            continue;
        }
        let candidate = index + 1;
        match candidate.abs_diff(row.line).cmp(&distance) {
            Ordering::Less => {
                line = candidate;
                distance = candidate.abs_diff(row.line);
            },
            Ordering::Equal => line = 0,
            Ordering::Greater => {},
        }
    }
    line
}

pub(super) fn rule_stem(rule: &str) -> &str {
    let path = rule.split_once(':').map_or("", |(_, path)| path);
    std::path::Path::new(path)
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
}

fn file_text<'a>(
    source: &'a mut FindingSource<'_>,
    tip: &str,
    path: &str,
) -> Result<&'a str, QueueError> {
    let Some(blob) = source.blob(tip, path)?.map(str::to_owned) else {
        return Ok("");
    };
    Ok(source.text(&blob)?)
}
