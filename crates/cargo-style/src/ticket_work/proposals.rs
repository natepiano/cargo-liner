//! Plan proposal batches and locate moved sites in committed files.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::RequestError;
use crate::coverage::Cell;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::FindingSource;
use crate::ledger_read;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::ledger_read::RenameProofTarget;
use crate::queue::ranking::ProposalRanks;
use crate::queue::request::QueueError;
use crate::queue::state::PilotScope;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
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

pub(super) fn member<'a>(directories: &'a [String], path: &str) -> &'a str {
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

#[derive(Deserialize)]
pub(super) struct Ranking {
    repo:   PathBuf,
    ledger: PathBuf,
    cells:  Vec<Cell>,
    scopes: HashMap<Family, PilotScope>,
    ranked: Vec<Family>,
}

impl Ranking {
    pub(super) fn read(&self) -> Result<ProposalRanks, QueueError> {
        ProposalRanks::read(
            &self.repo,
            &self.ledger,
            &self.cells,
            &self.scopes,
            &self.ranked,
        )
    }
}

#[derive(Deserialize)]
pub(super) struct Priority {
    rename: bool,
    count:  usize,
    goal:   String,
    star:   String,
}

#[derive(Serialize)]
pub(super) struct RankingLine {
    ranking: String,
}

impl Priority {
    pub(super) fn line(&self) -> RankingLine {
        let effort = match self.count {
            0..=3 => 1,
            4..=15 => 2,
            _ => 3,
        };
        let impact = if self.rename { 1 } else { 2 };
        RankingLine {
            ranking: format!(
                "goal {} · alignment {} · impact {} · urgency {} · effort {}",
                self.goal,
                self.star.repeat(2),
                self.star.repeat(impact),
                self.star,
                self.star.repeat(effort)
            ),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ProposalSites {
    ledger: PathBuf,
    issue:  String,
}

#[derive(Serialize)]
pub(super) struct SiteReport {
    ledger_revision: LedgerRevision,
    sites:           Vec<String>,
}

impl ProposalSites {
    pub(super) fn read(&self) -> Result<SiteReport, LedgerReadFailure> {
        LedgerSnapshot::read_projection(&self.ledger, |connection| {
            let mut statement = connection.prepare(
                "SELECT finding_id,state,path,line,before,after FROM held_findings
                 WHERE proposal=? ORDER BY created_at,finding_id",
            )?;
            let mut rows = statement.query([&self.issue])?;
            let mut sites = Vec::new();
            while let Some(row) = rows.next()? {
                let id: String = row.get("finding_id")?;
                let state: String = row.get("state")?;
                let path: String = row.get("path")?;
                let line = ledger_read::read_finding_line(row, &id)?;
                let before: String = row.get("before")?;
                let after: String = row.get("after")?;
                sites.push(format!(
                    "{id} {state} {path}:{line}\nBefore: {before}\nAfter: {after}"
                ));
            }
            Ok(SiteReport {
                ledger_revision: LedgerRevision::read(connection)?,
                sites,
            })
        })
    }
}

#[derive(Deserialize)]
pub(super) struct Follow {
    outcomes: Vec<Declaration>,
}

#[derive(Deserialize)]
struct Declaration {
    id:     String,
    issue:  String,
    change: DeclarationChange,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DeclarationChange {
    Moved,
    Renamed,
    Removed,
    UnchangedSite,
    NoWrite,
}

#[derive(Default, Serialize)]
pub(super) struct FollowPlan<'a> {
    inspect: BTreeSet<&'a str>,
    writes:  Vec<&'a str>,
    removed: BTreeMap<&'a str, &'a str>,
}

impl Follow {
    pub(super) fn plan(&self) -> FollowPlan<'_> {
        let mut plan = FollowPlan::default();
        for row in &self.outcomes {
            match row.change {
                DeclarationChange::NoWrite => continue,
                DeclarationChange::Renamed => {},
                DeclarationChange::Moved
                | DeclarationChange::Removed
                | DeclarationChange::UnchangedSite => {
                    if !row.issue.is_empty() {
                        plan.inspect.insert(&row.issue);
                        if matches!(row.change, DeclarationChange::Removed) {
                            plan.removed.insert(&row.id, &row.issue);
                        }
                    }
                },
            }
            plan.writes.push(&row.id);
        }
        plan
    }
}

#[derive(Deserialize)]
pub(super) struct Completion {
    ledger: PathBuf,
}

#[derive(Serialize)]
pub(super) struct CompletionPlan {
    ledger_revision: LedgerRevision,
    issues:          Vec<String>,
    merged:          bool,
}

impl Completion {
    pub(super) fn read(&self) -> Result<CompletionPlan, LedgerReadFailure> {
        LedgerSnapshot::read_projection(&self.ledger, |connection| {
            let mut statement = connection.prepare(
                "SELECT proposal FROM held_findings WHERE proposal<>'' AND state<>'withdrawn'
                 GROUP BY proposal HAVING MIN(state IN ('built','waived')) ORDER BY proposal",
            )?;
            let issues = statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let merged = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM tickets WHERE kind='proposal' AND state='merged')",
                [],
                |row| row.get(0),
            )?;
            Ok(CompletionPlan {
                ledger_revision: LedgerRevision::read(connection)?,
                issues,
                merged,
            })
        })
    }
}

#[derive(Deserialize)]
pub(super) struct Reopen {
    decision: bool,
    findings: Vec<ReopenFinding>,
}

#[derive(Deserialize)]
struct ReopenFinding {
    id:      String,
    state:   String,
    rename:  bool,
    settled: bool,
    verdict: PersonVerdict,
    proof:   AppliedProof,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PersonVerdict {
    Applied,
    NotApplied,
    CheckOnly,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AppliedProof {
    Pending,
    NotApplied,
    Unchecked,
    Other,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) enum ReopenAction {
    Check,
    Refuse,
    FileAgain,
    RecordApplied,
    UncheckedRename,
    UnjudgedRestructure,
    Keep,
}

impl Reopen {
    pub(super) fn plan(&self) -> BTreeMap<&str, ReopenAction> {
        self.findings
            .iter()
            .map(|finding| (finding.id.as_str(), finding.action(self.decision)))
            .collect()
    }
}

impl ReopenFinding {
    fn action(&self, decision: bool) -> ReopenAction {
        match self.verdict {
            PersonVerdict::NotApplied => ReopenAction::FileAgain,
            PersonVerdict::Applied => match self.proof {
                AppliedProof::Pending => ReopenAction::Check,
                AppliedProof::NotApplied => ReopenAction::Refuse,
                _ => ReopenAction::RecordApplied,
            },
            PersonVerdict::CheckOnly => {
                let built = match self.state.as_str() {
                    "built" if !self.settled => true,
                    "filed" if !decision => false,
                    _ => return ReopenAction::Keep,
                };
                match self.proof {
                    AppliedProof::Pending => ReopenAction::Check,
                    AppliedProof::NotApplied => ReopenAction::FileAgain,
                    AppliedProof::Unchecked if built && self.rename => {
                        ReopenAction::UncheckedRename
                    },
                    AppliedProof::Unchecked if built => ReopenAction::UnjudgedRestructure,
                    _ => ReopenAction::Keep,
                }
            },
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Candidates {
    ledger: PathBuf,
}

#[derive(Serialize)]
pub(super) struct CandidateGroups {
    ledger_revision: LedgerRevision,
    groups:          BTreeMap<String, Vec<RuleSite>>,
}

#[derive(Serialize)]
struct RuleSite {
    ticket:     String,
    unit:       String,
    path:       String,
    line:       i64,
    created_at: String,
}

impl Candidates {
    pub(super) fn read(&self) -> Result<CandidateGroups, LedgerReadFailure> {
        LedgerSnapshot::read_projection(&self.ledger, |connection| {
            let mut statement = connection.prepare(
                "SELECT ticket,unit,path,line,idea,created_at FROM rule_candidates
                 ORDER BY created_at,ticket,path,line,idea",
            )?;
            let mut rows = statement.query([])?;
            let mut groups = BTreeMap::<String, Vec<RuleSite>>::new();
            while let Some(row) = rows.next()? {
                groups.entry(row.get("idea")?).or_default().push(RuleSite {
                    ticket:     row.get("ticket")?,
                    unit:       row.get("unit")?,
                    path:       row.get("path")?,
                    line:       row.get("line")?,
                    created_at: row.get("created_at")?,
                });
            }
            Ok(CandidateGroups {
                ledger_revision: LedgerRevision::read(connection)?,
                groups,
            })
        })
    }
}

#[derive(Deserialize)]
pub(super) struct Decisions {
    owned:  HashSet<String>,
    issues: Vec<StyleIssue>,
}

#[derive(Deserialize)]
struct StyleIssue {
    path:     String,
    name:     String,
    created:  String,
    rule:     String,
    approved: bool,
}

#[derive(Serialize)]
pub(super) struct ApprovedDecisions<'a> {
    paths: Vec<&'a str>,
}

impl Decisions {
    pub(super) fn approved(&self) -> ApprovedDecisions<'_> {
        let mut selected: Vec<_> = self
            .issues
            .iter()
            .filter(|issue| {
                issue.approved && self.owned.contains(rule_snapshot::base_rule(&issue.rule))
            })
            .collect();
        selected.sort_by_key(|issue| (&issue.created, &issue.name));
        ApprovedDecisions {
            paths: selected
                .into_iter()
                .map(|issue| issue.path.as_str())
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AppliedProof;
    use super::PersonVerdict;
    use super::ReopenAction;
    use super::ReopenFinding;

    #[test]
    fn reopen_actions_respect_person_verdicts_and_decision_ownership() {
        for (state, decision, settled, rename, verdict, proof, expected) in [
            (
                "built",
                true,
                false,
                true,
                PersonVerdict::CheckOnly,
                AppliedProof::Pending,
                ReopenAction::Check,
            ),
            (
                "built",
                true,
                false,
                true,
                PersonVerdict::Applied,
                AppliedProof::NotApplied,
                ReopenAction::Refuse,
            ),
            (
                "built",
                true,
                false,
                true,
                PersonVerdict::NotApplied,
                AppliedProof::Pending,
                ReopenAction::FileAgain,
            ),
            (
                "built",
                true,
                false,
                true,
                PersonVerdict::Applied,
                AppliedProof::Other,
                ReopenAction::RecordApplied,
            ),
            (
                "built",
                true,
                false,
                true,
                PersonVerdict::CheckOnly,
                AppliedProof::Unchecked,
                ReopenAction::UncheckedRename,
            ),
            (
                "built",
                true,
                false,
                false,
                PersonVerdict::CheckOnly,
                AppliedProof::Unchecked,
                ReopenAction::UnjudgedRestructure,
            ),
            (
                "built",
                true,
                true,
                true,
                PersonVerdict::CheckOnly,
                AppliedProof::Pending,
                ReopenAction::Keep,
            ),
            (
                "filed",
                true,
                false,
                true,
                PersonVerdict::CheckOnly,
                AppliedProof::Pending,
                ReopenAction::Keep,
            ),
            (
                "filed",
                false,
                false,
                true,
                PersonVerdict::CheckOnly,
                AppliedProof::Pending,
                ReopenAction::Check,
            ),
            (
                "filed",
                false,
                false,
                true,
                PersonVerdict::CheckOnly,
                AppliedProof::NotApplied,
                ReopenAction::FileAgain,
            ),
        ] {
            let finding = ReopenFinding {
                id: String::from("site"),
                state: state.into(),
                rename,
                settled,
                verdict,
                proof,
            };
            assert_eq!(
                finding.action(decision),
                expected,
                "{state} decision={decision} settled={settled}"
            );
        }
    }
}
