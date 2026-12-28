//! Project the declaration step and its decision effects.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use rusqlite::Connection;

use super::constants::GITHUB_HTTPS_PREFIX;
use super::constants::GITHUB_SSH_PREFIX;
use super::constants::NOTHING_LEFT;
use super::decisions::DecisionFiles;
use super::decisions::DecisionPreflight;
use super::follow_memo::FollowMemos;
use super::reply::Effect;
use super::reply::FollowNoteRefusal;
use super::reply::FollowOutcome;
use super::reply::FollowOutsideRefusal;
use super::reply::FollowResult;
use super::reply::Note;
use crate::declaration_reading::Answer;
use crate::declaration_reading::ApprovalSnapshot;
use crate::declaration_reading::DeclarationAnswer;
use crate::declaration_reading::DeclarationOutcome;
use crate::declaration_reading::OutsideEvidence;
use crate::declaration_source::StatementRefusal;
use crate::fact_store::FollowSpan;
use crate::fact_store::FollowSpool;
use crate::finding::RuleFindingReader;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::FindingSource;
use crate::git_objects;
use crate::ledger_read;
use crate::ledger_read::BuiltRow;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::HeldSite;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerSnapshot;
use crate::ledger_read::decisions::DecisionFinding;
use crate::ledger_read::decisions::DecisionFindingState;
use crate::ledger_read::decisions::DecisionRows;
use crate::ledger_read::decisions::JudgmentObservation;
use crate::ledger_read::decisions::Withdrawal;
use crate::outside_reads;
use crate::queue::request::QueueError;
use crate::relocation_ledger::LinkedBuild;
use crate::rule_snapshot;
use crate::rule_snapshot::RuleSnapshot;
use crate::site_ledger::SiteRows;
use crate::stage_times::Reuse;
use crate::tip_reads;
use crate::tokenizer;

#[derive(Default)]
pub(super) struct FollowRun {
    pub(super) observations: HashMap<String, FollowObservation>,
    pub(super) skipped:      BTreeSet<PathBuf>,
    pub(super) closed:       BTreeSet<PathBuf>,
}

pub(super) enum FollowObservation {
    Unread,
    Read,
    ApprovalLost,
    Resolved,
    Left(String),
}

pub(super) struct FollowInputs<'a> {
    pub(super) repo:    &'a Path,
    pub(super) global:  &'a Path,
    pub(super) rows:    &'a mut DecisionRows,
    pub(super) files:   &'a mut DecisionFiles,
    pub(super) held:    &'a mut HashMap<String, HeldSite>,
    pub(super) built:   &'a mut BuiltHistory,
    pub(super) closed:  &'a mut BTreeSet<PathBuf>,
    pub(super) effects: &'a mut Vec<Effect>,
    pub(super) notes:   &'a mut Vec<Note>,
}

struct RecordedFollow {
    index:    usize,
    span:     FollowSpan,
    decision: DecisionSignal,
    writes:   bool,
}

enum DecisionSignal {
    Check,
    CheckAndWait,
    Wait,
    Unchanged,
}

impl From<&DeclarationAnswer> for DecisionSignal {
    fn from(answer: &DeclarationAnswer) -> Self {
        match answer.declaration {
            DeclarationOutcome::Moved { .. } | DeclarationOutcome::Removed { .. } => Self::Check,
            DeclarationOutcome::FindingSite if answer.unchanged_site().is_some() => {
                Self::CheckAndWait
            },
            DeclarationOutcome::FindingSite => Self::Wait,
            _ => Self::Unchanged,
        }
    }
}

#[derive(Default)]
pub(super) enum BuiltHistory {
    #[default]
    Unread,
    Read(Vec<BuiltRow>),
}

impl BuiltHistory {
    pub(super) fn ordered(
        &mut self,
        connection: &Connection,
        positions: &HashMap<&str, usize>,
    ) -> Result<&[BuiltRow], QueueError> {
        if matches!(self, Self::Unread) {
            *self = Self::Read(ledger_read::read_built(connection)?);
        }
        Ok(self.projected(positions))
    }

    pub(super) fn projected(&mut self, positions: &HashMap<&str, usize>) -> &[BuiltRow] {
        match self {
            Self::Unread => &[],
            Self::Read(built) => {
                built.sort_by_key(|row| positions[row.id.as_str()]);
                built
            },
        }
    }

    /// Add one built row after the stored rows, reading them first.
    fn push(&mut self, connection: &Connection, built: BuiltRow) -> Result<(), QueueError> {
        let mut rows = match std::mem::take(self) {
            Self::Unread => ledger_read::read_built(connection)?,
            Self::Read(rows) => rows,
        };
        rows.push(built);
        *self = Self::Read(rows);
        Ok(())
    }
}

pub(super) struct FollowReader {
    memos:  FollowMemos,
    reader: RuleFindingReader,
}

impl FollowReader {
    pub(super) fn locked(
        pins: RuleSnapshot,
        approvals: ApprovalSnapshot,
        built: Vec<BuiltRow>,
    ) -> Self {
        Self {
            memos:  FollowMemos::disabled(),
            reader: RuleFindingReader::new(pins, approvals, built),
        }
    }

    pub(super) fn new(
        pins: &RuleSnapshot,
        approvals: ApprovalSnapshot,
        built: Vec<BuiltRow>,
    ) -> Self {
        Self {
            memos:  FollowMemos::load(pins, &approvals, &built),
            reader: RuleFindingReader::new(pins.clone(), approvals, built),
        }
    }

    pub(super) fn revalidate(
        &mut self,
        source: &mut FindingSource<'_>,
        site: &HeldSite,
        tip: &str,
    ) -> Result<FollowResult, QueueError> {
        let (anchor, answer, outside) = self.reader.declaration(site, tip, source)?;
        Ok(FollowResult {
            anchor,
            answer,
            outside_refusal: outside.into(),
        })
    }

    pub(super) fn prove<T>(
        &mut self,
        source: &mut FindingSource<'_>,
        id: &str,
        site: &HeldSite,
        tip: &str,
        save: impl FnOnce(&[u8]) -> Result<T, QueueError>,
    ) -> Result<(FollowResult, T), QueueError> {
        let key = self.memos.key(site);
        Ok(match self.memos.recall(source, id, &key, tip) {
            Ok(item) => {
                Reuse::FollowMemos.hit();
                let span = save(&serde_json::to_vec(&item)?)?;
                (*item, span)
            },
            Err(reason) => {
                Reuse::FollowMemos.miss(reason);
                tip_reads::start(tip);
                let read = self.revalidate(source, site, tip);
                let reads = tip_reads::finish();
                let item = read?;
                let bytes = serde_json::to_vec(&item)?;
                let span = save(&bytes)?;
                FollowMemos::keep(source, id, key, tip, reads, bytes);
                (item, span)
            },
        })
    }
}

impl FollowInputs<'_> {
    pub(super) fn run(
        &mut self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        pins: &RuleSnapshot,
        tip: &str,
        ids: Vec<String>,
    ) -> Result<FollowRun, QueueError> {
        let spool = Rc::new(FollowSpool::open()?);
        let mut followed = self.read(connection, source, pins, tip, ids, &spool)?;
        let mut run = FollowRun::default();
        self.check_decisions(&followed, &mut run);
        followed.retain(|item| {
            !run.skipped
                .contains(&self.rows.findings[item.index].proposal)
        });
        let writes = followed.iter().any(|item| item.writes);
        let mut sites = writes.then(|| SiteRows::prepare(connection)).transpose()?;
        let mut outcomes = Vec::new();
        for RecordedFollow { index, span, .. } in followed {
            let row = &mut self.rows.findings[index];
            let item: FollowResult = serde_json::from_slice(&spool.read(span)?)?;
            if !matches!(
                item.answer.declaration,
                DeclarationOutcome::NotRead
                    | DeclarationOutcome::InPlace
                    | DeclarationOutcome::RenameAwaitingApproval
            ) {
                self.notes.push(Note::Follow {
                    finding_id:      row.id.clone(),
                    rule:            row.rule.clone(),
                    path:            row.path.clone(),
                    line:            row.line,
                    tip:             tip.to_owned(),
                    outcome:         Box::new(item.answer.clone()),
                    outside_refusal: match item.outside_refusal {
                        FollowOutsideRefusal::None => FollowNoteRefusal::None,
                        FollowOutsideRefusal::Refused { .. } => FollowNoteRefusal::Staged {
                            spool: Rc::clone(&spool),
                            span,
                        },
                    },
                });
            }
            if let Some(sites) = &mut sites {
                let held = self.held.get_mut(&row.id);
                if let Some(built) = apply_follow(row, held, &item, tip, sites)? {
                    self.built.push(connection, built)?;
                }
            }
            let observation = match item.answer.declaration {
                DeclarationOutcome::GoneFromFile { .. }
                    if source.blob(tip, &row.path)?.is_none() =>
                {
                    FollowObservation::Left(missing_file_reason(&row.path))
                },
                _ => FollowObservation::from(&item),
            };
            let _ = run.observations.insert(row.id.clone(), observation);
            if writes {
                outcomes.push(FollowOutcome {
                    finding_id: row.id.clone(),
                    anchor:     item.anchor,
                    answer:     item.answer,
                });
            }
        }
        if writes {
            self.effects.push(Effect::FollowDeclarations {
                finding_ids: outcomes
                    .iter()
                    .map(|item| item.finding_id.clone())
                    .collect(),
                tip: tip.to_owned(),
                outcomes,
            });
        }
        self.finish(&mut run);
        Ok(run)
    }

    fn read(
        &mut self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        pins: &RuleSnapshot,
        tip: &str,
        ids: Vec<String>,
        spool: &FollowSpool,
    ) -> Result<Vec<RecordedFollow>, QueueError> {
        let missing: Vec<_> = ids
            .iter()
            .filter(|id| !self.held.contains_key(*id))
            .cloned()
            .collect();
        let positions = self.rows.positions();
        if !missing.is_empty() {
            let read = LedgerSnapshot::read_site_rows_in(connection, tip, &missing)?;
            for (id, row) in missing.into_iter().zip(read) {
                if let FindingLookup::Held(mut site) = row {
                    if self.rows.findings[positions[id.as_str()]]
                        .build_ticket
                        .is_empty()
                    {
                        site.relocation.build = LinkedBuild::NoOpenBuild;
                    }
                    let _ = self.held.insert(id, site);
                }
            }
        }
        let approvals = ApprovalSnapshot::from_observed(
            self.rows
                .findings
                .iter()
                .filter(|row| !row.proposal.as_os_str().is_empty())
                .map(|row| {
                    (
                        row.proposal.to_string_lossy().into_owned(),
                        self.files.document(&row.proposal).map_or(
                            Answer::Unanswered,
                            super::decisions::DecisionDocument::observed_answer,
                        ),
                    )
                }),
        );
        let built = self.built.ordered(connection, &positions)?.to_vec();
        let mut reader = FollowReader::new(pins, approvals, built);
        let mut followed = Vec::new();
        for id in ids {
            let (Some(&index), Some(site)) = (positions.get(id.as_str()), self.held.get(&id))
            else {
                continue;
            };
            let (item, span) =
                reader.prove(source, &id, site, tip, |bytes| Ok(spool.append(bytes)?))?;
            followed.push(RecordedFollow {
                index,
                span,
                decision: DecisionSignal::from(&item.answer),
                writes: changes_finding(&item.answer),
            });
        }
        Ok(followed)
    }

    fn check_decisions(&mut self, followed: &[RecordedFollow], run: &mut FollowRun) {
        let issues: BTreeSet<_> = followed
            .iter()
            .filter_map(|item| {
                let row = &self.rows.findings[item.index];
                (row.state == DecisionFindingState::Filed
                    && matches!(
                        item.decision,
                        DecisionSignal::Check | DecisionSignal::CheckAndWait
                    ))
                .then_some(&row.proposal)
            })
            .collect();
        for issue in issues {
            if self.closed.contains(issue) {
                continue;
            }
            let Some(doc) = self.files.document(issue).filter(|doc| doc.open_decision()) else {
                continue;
            };
            let preflight = doc.preflight();
            if matches!(preflight, DecisionPreflight::Ready(_)) {
                continue;
            }
            let reason = preflight.follow_refusal();
            skip(
                self.notes,
                run,
                issue,
                format!("{}: {reason}", issue.display()),
            );
            let mut waits = BTreeMap::new();
            for item in followed {
                let row = &self.rows.findings[item.index];
                if row.proposal == *issue
                    && row.state == DecisionFindingState::Filed
                    && matches!(
                        item.decision,
                        DecisionSignal::Wait | DecisionSignal::CheckAndWait
                    )
                {
                    *waits.entry(row.path.clone()).or_insert(0) += 1;
                }
            }
            for (path, count) in waits {
                self.notes.push(Note::FindingWait {
                    issue: issue.clone(),
                    path,
                    count,
                    reason:
                        "changed since it was judged; source follow could not refresh the decision"
                            .to_owned(),
                });
            }
        }
    }

    fn finish(&mut self, run: &mut FollowRun) {
        let mut refreshes = BTreeSet::new();
        let mut withdrawals = BTreeSet::new();
        for row in &self.rows.findings {
            if !row.proposal.as_os_str().is_empty()
                && matches!(&row.state, DecisionFindingState::Withdrawn(reason) if reason.triggers_follow())
            {
                let _ = withdrawals.insert(row.proposal.clone());
            }
            if row.state == DecisionFindingState::Filed && !row.followed_at.is_empty() {
                let _ = refreshes.insert(row.proposal.clone());
            }
        }
        for issue in withdrawals {
            if self.closed.contains(&issue) {
                continue;
            }
            let Some(doc) = self.files.document(&issue).filter(|doc| doc.open()) else {
                continue;
            };
            let rows = self
                .rows
                .findings
                .iter()
                .filter(|row| row.proposal == issue);
            if rows
                .clone()
                .any(|row| !matches!(row.state, DecisionFindingState::Withdrawn(_)))
            {
                if doc.open_decision() {
                    let _ = refreshes.insert(issue);
                }
                continue;
            }
            let reasons: BTreeMap<_, _> = rows
                .filter_map(|row| match &row.state {
                    DecisionFindingState::Withdrawn(reason) => Some((&row.id, reason.reason())),
                    _ => None,
                })
                .collect();
            let reasons = reasons
                .into_iter()
                .map(|(id, reason)| format!("{id} ({reason})"))
                .collect::<Vec<_>>()
                .join(", ");
            let reason = format!("{NOTHING_LEFT}withdrawn: {reasons}");
            close(self.effects, self.notes, &issue, reason);
            let _ = self.closed.insert(issue.clone());
            let _ = run.closed.insert(issue);
        }
        self.refresh(run, refreshes);
        if !run.closed.is_empty() {
            self.effects.push(Effect::Renumber);
        }
    }

    fn refresh(&mut self, run: &mut FollowRun, refreshes: BTreeSet<PathBuf>) {
        let mut linked_roots = BTreeSet::new();
        for issue in refreshes {
            if self.closed.contains(&issue) || run.skipped.contains(&issue) {
                continue;
            }
            let Some(doc) = self
                .files
                .document(&issue)
                .filter(|doc| doc.open_decision())
            else {
                continue;
            };
            let reason = match doc.preflight() {
                DecisionPreflight::Ready(parent) => {
                    match validate_rule_link(doc.rule(), self.repo, self.global, &mut linked_roots)
                    {
                        Ok(()) => {
                            self.effects.push(Effect::Refresh {
                                issue,
                                parent: parent.to_owned(),
                            });
                            continue;
                        },
                        Err(reason) => reason,
                    }
                },
                refused => refused.refresh_refusal().to_owned(),
            };
            skip(
                self.notes,
                run,
                &issue,
                format!("{}: {reason}", issue.display()),
            );
        }
    }
}

fn validate_rule_link(
    raw_rule: &str,
    repo: &Path,
    global: &Path,
    linked_roots: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    let rule = rule_snapshot::base_rule(raw_rule);
    let (root, path) = match rule.split_once(':') {
        Some(("local", path)) if !path.is_empty() => (repo, Path::new(path)),
        Some(("global", path)) if !path.is_empty() => (global, Path::new(path)),
        _ => return Err(format!("invalid rule {raw_rule}")),
    };
    if path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(format!("invalid rule path {raw_rule}"));
    }
    if linked_roots.contains(root) {
        return Ok(());
    }
    let resolved = outside_reads::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let remote = git_objects::read_recorded(&resolved, &["remote", "get-url", "origin"])
        .map_err(|error| format!("{}: cannot read origin: {error}", resolved.display()))?;
    let origin = String::from_utf8_lossy(&remote);
    let origin = origin.trim_matches(tokenizer::python_space);
    let name = origin
        .strip_prefix(GITHUB_SSH_PREFIX)
        .or_else(|| origin.strip_prefix(GITHUB_HTTPS_PREFIX));
    if !name
        .and_then(|name| name.split_once('/'))
        .is_some_and(|(owner, repository)| {
            !owner.is_empty()
                && !repository.is_empty()
                && !repository.contains('/')
                && !origin.chars().any(tokenizer::python_space)
        })
    {
        return Err(format!(
            "{}: non-GitHub origin {origin}",
            resolved.display()
        ));
    }
    let _ = linked_roots.insert(root.to_owned());
    Ok(())
}

const fn changes_finding(answer: &DeclarationAnswer) -> bool {
    matches!(
        answer.declaration,
        DeclarationOutcome::Moved { .. }
            | DeclarationOutcome::Renamed { .. }
            | DeclarationOutcome::Removed { .. }
    ) || answer.unchanged_site().is_some()
}

fn apply_follow(
    row: &mut DecisionFinding,
    held: Option<&mut HeldSite>,
    item: &FollowResult,
    tip: &str,
    sites: &mut SiteRows<'_>,
) -> Result<Option<BuiltRow>, LedgerReadFailure> {
    let answer = &item.answer;
    let (path, line) = match &answer.declaration {
        DeclarationOutcome::Removed { .. } => {
            row.state =
                DecisionFindingState::Withdrawn(Withdrawal::DeclarationGone(tip.to_owned()));
            if let Some(held) = held {
                held.resolve();
            }
            return Ok(None);
        },
        DeclarationOutcome::Renamed { path, line, .. } => {
            row.state = DecisionFindingState::Built;
            (path.as_str(), *line)
        },
        DeclarationOutcome::Moved { path, line, .. } => (path.as_str(), *line),
        _ => {
            let Some(site) = answer.unchanged_site() else {
                return Ok(None);
            };
            (site.path(), site.line())
        },
    };
    path.clone_into(&mut row.path);
    row.line = line;
    tip.clone_into(&mut row.followed_at);
    row.observation = JudgmentObservation::UpdatedInRefill;
    let Some(held) = held else {
        return Ok(None);
    };
    let read = match &item.anchor {
        FindingAnchor::Anchored(anchor) => anchor.commit.as_str(),
        FindingAnchor::NeedsJudgment { .. } => "",
    };
    if held.finding.anchor.path != path {
        sites.rebind(&mut held.site, &held.finding.ticket, path)?;
    }
    held.follow_to(path, line, tip, read);
    if row.state == DecisionFindingState::Built {
        held.resolve();
        return Ok(Some(BuiltRow {
            id: row.id.clone(),
            path: row.path.clone(),
            line,
            edit: held.finding.edit.clone(),
            proposal: row.proposal.to_string_lossy().into_owned(),
            follow: held.finding.follow.clone(),
            history: held.finding.history.clone(),
        }));
    }
    Ok(None)
}

pub(super) fn close(
    effects: &mut Vec<Effect>,
    notes: &mut Vec<Note>,
    issue: &Path,
    reason: String,
) {
    notes.push(Note::DecisionClose {
        issue:  issue.to_owned(),
        reason: reason.clone(),
    });
    effects.push(Effect::Close {
        issue: issue.to_owned(),
        reason,
    });
}

fn skip(notes: &mut Vec<Note>, run: &mut FollowRun, issue: &Path, reason: String) {
    let _ = run.skipped.insert(issue.to_owned());
    notes.push(Note::DecisionSkip {
        issue: issue.to_owned(),
        reason,
    });
}

impl From<&FollowResult> for FollowObservation {
    fn from(item: &FollowResult) -> Self {
        match item.answer.declaration {
            DeclarationOutcome::NotRead => Self::Unread,
            DeclarationOutcome::RenameAwaitingApproval => Self::ApprovalLost,
            DeclarationOutcome::Removed { .. } | DeclarationOutcome::Renamed { .. } => {
                Self::Resolved
            },
            _ => left_reason(item).map_or(Self::Read, Self::Left),
        }
    }
}

pub(super) fn missing_file_reason(path: &str) -> String {
    format!("{path} is gone. Its code may have moved and needs a new reading.")
}

fn left_reason(item: &FollowResult) -> Option<String> {
    let (mut reason, outside) = match &item.answer.declaration {
        DeclarationOutcome::SeveralFiles {
            paths, evidence, ..
        } => {
            let mut paths = paths.clone();
            paths.sort_unstable();
            (
                format!("declared in {} files: {}", paths.len(), paths.join(", ")),
                *evidence,
            )
        },
        DeclarationOutcome::AnotherCrate { path, evidence, .. } => {
            (format!("declared in another crate: {path}"), *evidence)
        },
        DeclarationOutcome::GoneFromFile { evidence, .. } => {
            ("declaration gone".to_owned(), *evidence)
        },
        DeclarationOutcome::TraitIdentityUncertain { .. } => {
            ("trait identity uncertain".to_owned(), OutsideEvidence::None)
        },
        DeclarationOutcome::StatementNotFollowed { path, reason, .. } => {
            let reason = match reason {
                StatementRefusal::TextNotFound => {
                    "text not on a statement line of the moved function"
                },
                StatementRefusal::TextRepeated => {
                    "text on more than one line of the moved function's body"
                },
            };
            (
                format!("its function moved to {path}; {reason}"),
                OutsideEvidence::None,
            )
        },
        DeclarationOutcome::OutsideRenameUnresolved { .. } => {
            return item.outside_refusal.summary();
        },
        _ => return None,
    };
    if matches!(outside, OutsideEvidence::OutsideRenameNotProven)
        && let Some(refusal) = item.outside_refusal.summary()
    {
        reason.push_str("; ");
        reason.push_str(&refusal);
    }
    Some(reason)
}
