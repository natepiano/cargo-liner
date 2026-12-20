//! Find the judgment that covers a cell at the synced tip.

use super::CoverageError;
use super::comparison::InputComparison;
use super::comparison::JudgmentComparison;
use super::ledger::CoverageLedger;
use super::ledger::DeclaredScope;
use super::ledger::Judgment;
use super::ledger::PriorGeneration;
use super::ledger::StyleBranch;
use super::ledger::Verdict;
use super::reply::CellState;
use super::reply::HeldCoverage;
use super::ticket::Evidence;
use super::ticket::Publication;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::rule_snapshot::PinComparison;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::RuleSnapshot;
use crate::site_ledger::InputScope;
use crate::tip_view::RepositoryTip;

enum NonCurrentCoverage {
    Open,
    Stale,
    AwaitingMerge(Verdict),
}

enum HistoricalCommit {
    Present(String),
    Absent,
}

pub(super) struct CoveredTip<'a> {
    pub(super) commit: &'a str,
    pub(super) tip:    &'a RepositoryTip,
    pub(super) branch: &'a StyleBranch,
}

pub(super) struct JudgmentReader<'a> {
    covered:     CoveredTip<'a>,
    pins:        &'a RuleSnapshot,
    publication: &'a mut Publication,
    comparison:  InputComparison,
}

#[derive(Clone, Copy)]
pub(super) enum RepetitionTarget<'a> {
    Base,
    ChangedAt {
        commit: &'a str,
        tip:    &'a RepositoryTip,
    },
}

#[derive(Clone, Copy)]
pub(super) struct CellJudgmentPolicy<'a> {
    pub(super) identity: &'a str,
    pub(super) scope:    InputScope,
    pub(super) family:   RuleFamily,
}

impl<'a> JudgmentReader<'a> {
    pub(super) fn new(
        covered: CoveredTip<'a>,
        pins: &'a RuleSnapshot,
        publication: &'a mut Publication,
    ) -> Self {
        Self {
            covered,
            pins,
            publication,
            comparison: InputComparison::default(),
        }
    }

    pub(super) fn lint(&mut self, rule: &str, run: Option<i64>) {
        self.publication.begin(rule, "");
        self.publication.record(|| Evidence::Lint(run));
    }

    pub(super) fn cell(
        &mut self,
        ledger: &mut CoverageLedger<'_>,
        source: &mut FindingSource<'_>,
        policy: CellJudgmentPolicy<'_>,
        path: &str,
    ) -> Result<(CellState, HeldCoverage), CoverageError> {
        let identity = policy.identity;
        self.publication.begin(identity, path);
        let rows = ledger.judgments(identity, path)?;
        let removals = self.removals(source, &rows)?;
        let rows = surviving_rows(source, &rows, &removals, self.publication)?;
        let mut state = if rows.is_empty()
            && matches!(
                ledger.prior_generation(identity, path)?,
                PriorGeneration::InactiveJudgment
            ) {
            NonCurrentCoverage::Stale
        } else {
            NonCurrentCoverage::Open
        };
        let declared = rows
            .iter()
            .find(|row| row.verdict != Verdict::Removed)
            .map_or(DeclaredScope::Rule, |row| row.declared);
        for row in rows {
            if row.verdict == Verdict::Removed {
                if !matches!(state, NonCurrentCoverage::AwaitingMerge(_)) {
                    self.publication.record(|| Evidence::Branch);
                }
                if !matches!(state, NonCurrentCoverage::AwaitingMerge(_))
                    && branch_removes(source, self.covered.branch, row, path, self.publication)?
                {
                    state = NonCurrentCoverage::AwaitingMerge(row.verdict);
                }
                continue;
            }
            if matches!(state, NonCurrentCoverage::Open) {
                state = NonCurrentCoverage::Stale;
            }
            if row.declared == declared {
                self.publication.record(|| Evidence::Pin(row.pin.clone()));
            }
            if row.declared != declared
                || !matches!(
                    self.pins.compares_pins(identity, "", &row.pin)?,
                    PinComparison::Matches
                )
            {
                continue;
            }
            let HistoricalCommit::Present(judged) = historical_commit(source, &row.commit)? else {
                continue;
            };
            if self.judged_state(source, row, &judged, path, policy, &mut state)? {
                self.publication.record(|| Evidence::Verdict(row.verdict));
                let held = if row.verdict == Verdict::Held {
                    HeldCoverage::Current
                } else {
                    HeldCoverage::NoCurrentHold
                };
                return Ok((CellState::Current, held));
            }
        }
        let cell = match state {
            NonCurrentCoverage::Open => CellState::Open,
            NonCurrentCoverage::Stale => CellState::Stale,
            NonCurrentCoverage::AwaitingMerge(verdict) => {
                self.publication.record(|| Evidence::Verdict(verdict));
                CellState::AwaitingMerge
            },
        };
        Ok((cell, HeldCoverage::NoCurrentHold))
    }

    fn judged_state(
        &mut self,
        source: &mut FindingSource<'_>,
        row: &Judgment,
        judged: &str,
        path: &str,
        policy: CellJudgmentPolicy<'_>,
        state: &mut NonCurrentCoverage,
    ) -> Result<bool, CoverageError> {
        let ancestor = source.is_ancestor(judged, self.covered.commit)?;
        self.publication
            .record(|| Evidence::Synced(judged.to_owned(), ancestor));
        let comparison = JudgmentComparison {
            judgment:          row,
            historical_commit: judged,
            covered_commit:    self.covered.commit,
            tip:               self.covered.tip,
            scope:             policy.scope,
            family:            policy.family,
        };
        if ancestor {
            return self.matches(source, path, comparison);
        }
        self.publication.record(|| Evidence::Branch);
        if let StyleBranch::Saved(branch) = self.covered.branch {
            let branch = branch_commit(source, branch)?;
            let tip = source.tip(&branch)?;
            if self.ancestor(source, judged, &branch)?
                && self.matches(
                    source,
                    path,
                    JudgmentComparison {
                        covered_commit: &branch,
                        tip: &tip,
                        ..comparison
                    },
                )?
                && !matches!(state, NonCurrentCoverage::AwaitingMerge(_))
            {
                *state = NonCurrentCoverage::AwaitingMerge(row.verdict);
            }
        }
        Ok(false)
    }

    pub(super) fn repeats_at_base(
        &mut self,
        ledger: &mut CoverageLedger<'_>,
        source: &mut FindingSource<'_>,
        policy: CellJudgmentPolicy<'_>,
        path: &str,
        merged: &str,
        target: RepetitionTarget<'_>,
    ) -> Result<bool, CoverageError> {
        self.publication.begin(policy.identity, path);
        let rows = ledger.judgments(policy.identity, path)?;
        let removals = self.removals(source, &rows)?;
        let rows = surviving_rows(source, &rows, &removals, self.publication)?;
        let Some(first) = rows.first() else {
            return Ok(false);
        };
        for row in &rows {
            if row.verdict == Verdict::Removed {
                break;
            }
            if row.declared != first.declared
                || !self.pins.current_text_matches(policy.identity, &row.pin)?
            {
                continue;
            }
            let HistoricalCommit::Present(judged) = historical_commit(source, &row.commit)? else {
                return Ok(false);
            };
            if !self.ancestor(source, &judged, self.covered.commit)?
                || !self.ancestor(source, &judged, merged)?
            {
                return Ok(false);
            }
            let comparison = JudgmentComparison {
                judgment:          row,
                historical_commit: &judged,
                covered_commit:    self.covered.commit,
                tip:               self.covered.tip,
                scope:             policy.scope,
                family:            policy.family,
            };
            if !self.matches(source, path, comparison)? {
                return Ok(false);
            }
            return match target {
                RepetitionTarget::Base => Ok(true),
                RepetitionTarget::ChangedAt { commit, tip } => {
                    let changed = JudgmentComparison {
                        judgment: row,
                        historical_commit: &judged,
                        covered_commit: commit,
                        tip,
                        scope: policy.scope,
                        family: policy.family,
                    };
                    Ok(!self.comparison.matches(source, path, changed)?)
                },
            };
        }
        Ok(false)
    }

    fn matches(
        &mut self,
        source: &mut FindingSource<'_>,
        path: &str,
        comparison: JudgmentComparison<'_>,
    ) -> Result<bool, CoverageError> {
        let matched = self.comparison.matches(source, path, comparison)?;
        self.publication.record(|| {
            Evidence::Compare(
                comparison.judgment.id,
                comparison.covered_commit.to_owned(),
                matched,
                self.comparison.read_history,
                self.comparison.read_blobs.clone(),
            )
        });
        Ok(matched)
    }

    fn ancestor(
        &mut self,
        source: &mut FindingSource<'_>,
        commit: &str,
        tip: &str,
    ) -> Result<bool, CoverageError> {
        let answer = source.is_ancestor(commit, tip)?;
        self.publication
            .record(|| Evidence::Ancestor(commit.to_owned(), tip.to_owned(), answer));
        Ok(answer)
    }

    fn removals(
        &mut self,
        source: &mut FindingSource<'_>,
        rows: &[Judgment],
    ) -> Result<Vec<String>, CoverageError> {
        let mut commits = Vec::new();
        for row in rows.iter().filter(|row| row.verdict == Verdict::Removed) {
            let HistoricalCommit::Present(commit) = historical_commit(source, &row.commit)? else {
                return Err(CoverageError::MissingRemovalCommit(row.commit.clone()));
            };
            let ancestor = source.is_ancestor(&commit, self.covered.commit)?;
            self.publication
                .record(|| Evidence::Synced(commit.clone(), ancestor));
            if ancestor && !commits.contains(&commit) {
                commits.push(commit);
            }
        }
        Ok(commits)
    }
}

fn surviving_rows<'a>(
    source: &mut FindingSource<'_>,
    rows: &'a [Judgment],
    removals: &[String],
    publication: &mut Publication,
) -> Result<Vec<&'a Judgment>, CoverageError> {
    if removals.is_empty() {
        return Ok(rows.iter().collect());
    }
    let mut retained = Vec::new();
    'row: for row in rows {
        let HistoricalCommit::Present(commit) = historical_commit(source, &row.commit)? else {
            return Err(CoverageError::MissingHistoryAfterRemoval(
                row.commit.clone(),
            ));
        };
        if row.verdict == Verdict::Removed && removals.contains(&commit) {
            continue;
        }
        for removal in removals {
            let ancestor = source.is_ancestor(removal, &commit)?;
            publication.record(|| Evidence::Ancestor(removal.clone(), commit.clone(), ancestor));
            if !ancestor {
                continue 'row;
            }
        }
        retained.push(row);
    }
    Ok(retained)
}

fn branch_removes(
    source: &mut FindingSource<'_>,
    branch: &StyleBranch,
    row: &Judgment,
    path: &str,
    publication: &mut Publication,
) -> Result<bool, CoverageError> {
    let StyleBranch::Saved(branch) = branch else {
        return Ok(false);
    };
    let HistoricalCommit::Present(judged) = historical_commit(source, &row.commit)? else {
        return Ok(false);
    };
    let branch = branch_commit(source, branch)?;
    let ancestor = source.is_ancestor(&judged, &branch)?;
    publication.record(|| Evidence::Ancestor(judged.clone(), branch.clone(), ancestor));
    if !ancestor {
        return Ok(false);
    }
    Ok(source.tip(&branch)?.entry(path).is_none())
}

pub(super) fn branch_commit(
    source: &mut FindingSource<'_>,
    branch: &str,
) -> Result<String, CoverageError> {
    let CommitResolution::Resolved(commit) = source.resolve_commit(branch)? else {
        return Err(CoverageError::MissingBranch(branch.to_owned()));
    };
    Ok(commit.clone())
}

fn historical_commit(
    source: &mut FindingSource<'_>,
    commit: &str,
) -> Result<HistoricalCommit, CoverageError> {
    Ok(match source.resolve_commit(commit)? {
        CommitResolution::Resolved(commit) => HistoricalCommit::Present(commit.clone()),
        CommitResolution::Unresolved => HistoricalCommit::Absent,
    })
}
