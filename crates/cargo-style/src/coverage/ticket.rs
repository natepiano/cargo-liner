//! Evaluate one ticket command against one snapshot.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use serde_json::value::RawValue;
use serde_json::value::to_raw_value;

use super::BaseJudgments;
use super::Cell;
use super::CellState;
use super::CoverageCatalog;
use super::CoverageError;
use super::CoverageFilter;
use super::CoverageLedger;
use super::CoverageRule;
use super::CoveredPath;
use super::CrateFilter;
use super::LintCoverage;
use super::LintTool;
use super::ReplyDetail;
use super::RuleFilter;
use super::RuleInputs;
use super::comparison::InputComparison;
use super::comparison::InputFingerprint;
use super::comparison::JudgmentComparison;
use super::judgment;
use super::judgment::CellJudgmentPolicy;
use super::judgment::CoveredTip;
use super::judgment::JudgmentReader;
use super::judgment::RepetitionTarget;
use super::ledger::Judgment;
use super::ledger::PriorGeneration;
use super::ledger::StyleBranch;
use super::ledger::Verdict;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::TreeBlobs;
use crate::ledger_read;
use crate::ledger_read::AnchorEvidence;
use crate::ledger_read::HeldAnchor;
use crate::ledger_read::LedgerRevision;
use crate::rule_snapshot;
use crate::rule_snapshot::PinComparison;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::RuleSnapshot;
use crate::site_ledger::InputScope;
use crate::site_ledger::ReadScope;
use crate::sites::Catalog;
use crate::sites::Rule;
use crate::sites::RuleInputScope;
use crate::sites::Tier;
use crate::stage_times;
use crate::stage_times::Stage;
use crate::tip_view::RepositoryTip;

#[derive(Deserialize)]
pub(crate) struct TicketCoverage {
    repo:        PathBuf,
    ledger:      PathBuf,
    checkout:    PathBuf,
    global_root: PathBuf,
    selection:   Selection,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Selection {
    LintStates {
        rule:        String,
        paths:       Vec<String>,
        has_runs:    bool,
        passed:      bool,
        diagnostics: BTreeMap<String, usize>,
        pins:        BTreeMap<String, String>,
    },
    Lint {
        commit:      String,
        tool:        LintTool,
        diagnostics: BTreeMap<String, i64>,
    },
    Holdings(Holdings),
    History {
        history: LockedHistory,
        query:   HistoryQuery,
    },
    Checkpoint {
        commit:    String,
        family:    String,
        judgments: Vec<CheckpointInput>,
    },
    #[serde(untagged)]
    Ledger(LedgerSelection),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LedgerSelection {
    Decline {
        commit:  String,
        current: CurrentFindings,
    },
    Coverage {
        rule:   Option<String>,
        member: Option<String>,
        cells:  bool,
    },
    Repeated {
        base:  String,
        cells: Vec<Cell>,
    },
}

#[derive(Deserialize)]
struct CheckpointInput {
    id:    i64,
    rule:  String,
    path:  String,
    file:  bool,
    reads: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct CurrentFindings {
    findings:  Vec<[String; 4]>,
    judgments: Vec<Value>,
    remaining: Vec<[String; 2]>,
}

struct DeclineCell {
    ids:     Vec<String>,
    rule:    String,
    path:    String,
    scope:   InputScope,
    members: Vec<String>,
    shared:  bool,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Missing,
    Changed,
    Held,
    Waived,
}

// Keep the encoded report intact when the ticket reader adds its catalog.
#[derive(Deserialize)]
struct StoredReport {
    coverage: Box<RawValue>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum TicketResult {
    LintStates {
        lint_states: Vec<CellState>,
    },
    Lint {
        config_hash: String,
        rule_blobs:  BTreeMap<String, String>,
    },
    Conflicts {
        conflicts: Vec<String>,
    },
    LockedBase {
        repeated: Vec<usize>,
        ancestry: Vec<((String, String), bool)>,
    },
    History {
        states:    Vec<(CellState, Option<Verdict>)>,
        ancestors: Vec<String>,
    },
    Checkpoint {
        carried: Vec<(i64, InputScope, String)>,
    },
    Coverage(Box<RawValue>),
    Decline {
        decisions: Vec<Value>,
        unknown:   Vec<String>,
    },
    Repeated {
        repeated: Vec<usize>,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum TicketReply {
    Inputs {
        result: TicketResult,
        rules:  Vec<Value>,
    },
    Read {
        ledger_revision: LedgerRevision,
        result:          TicketResult,
        rules:           Vec<Value>,
    },
    Failure(Value),
}

impl TicketCoverage {
    pub(crate) fn read(&self) -> impl Serialize {
        self.evaluate().unwrap_or_else(|error| {
            TicketReply::Failure(match &error {
                CoverageError::Source(FindingSourceFailure::GitExit {
                    command,
                    status,
                    detail,
                }) => {
                    json!({"git_failure":[command,status.code().unwrap_or(-1),detail]})
                },
                _ => json!({"error":error.to_string()}),
            })
        })
    }

    fn evaluate(&self) -> Result<TicketReply, CoverageError> {
        let native = stage_times::during!(Stage::Selection, || Catalog::read_at(
            &self.global_root,
            Some(&self.checkout)
        ))?;
        let mut source = stage_times::during!(Stage::Git, || FindingSource::open(&self.repo))?;
        let selection = match &self.selection {
            Selection::Holdings(holdings) => {
                return stage_times::during!(Stage::Selection, || Ok(TicketReply::Inputs {
                    result: holdings.evaluate(&mut source, &native)?,
                    rules:  native.rules().map(Rule::catalog_entry).collect(),
                }));
            },
            Selection::Ledger(selection) => selection,
            Selection::LintStates {
                rule,
                paths,
                has_runs,
                passed,
                diagnostics,
                pins,
            } => {
                let history =
                    HashMap::from([(rule.clone(), pins.get(rule).cloned().into_iter().collect())]);
                let rules = RuleSnapshot::from_catalog(&native, &history);
                let coverage = if !has_runs {
                    LintCoverage::NeverRun
                } else if *passed {
                    LintCoverage::Passed {
                        diagnostics: diagnostics.clone(),
                        pins:        pins.clone(),
                    }
                } else {
                    LintCoverage::Stale
                };
                let lint_states = paths
                    .iter()
                    .map(|path| super::lint_cell(&coverage, path, rule, &rules))
                    .collect::<Result<_, _>>()?;
                return Ok(TicketReply::Inputs {
                    result: TicketResult::LintStates { lint_states },
                    rules:  native.rules().map(Rule::catalog_entry).collect(),
                });
            },
            Selection::Lint {
                commit,
                tool,
                diagnostics,
            } => {
                if diagnostics.values().any(|count| *count < 0) {
                    return Ok(TicketReply::Failure(
                        json!({"error":"diagnostic counts must be nonnegative"}),
                    ));
                }
                let TreeBlobs::Listed(entries) = source.tree(commit)? else {
                    return Err(FindingSourceFailure::UnreadableTip(commit.clone()).into());
                };
                let entries = Rc::clone(entries);
                let config_hash = super::config_digest(&mut source, &entries, *tool)?;
                let rule_blobs = native
                    .rules()
                    .filter(|rule| rule.policy.tier == Tier::A && rule.mechanism == tool.name())
                    .map(|rule| (rule.id.clone(), rule.pin.clone()))
                    .collect();
                return Ok(TicketReply::Inputs {
                    result: TicketResult::Lint {
                        config_hash,
                        rule_blobs,
                    },
                    rules:  native.rules().map(Rule::catalog_entry).collect(),
                });
            },
            Selection::History { history, query } => {
                return stage_times::during!(Stage::Selection, || {
                    Ok(TicketReply::Inputs {
                        result: history.evaluate(&mut source, &native, query)?,
                        rules:  native.rules().map(Rule::catalog_entry).collect(),
                    })
                });
            },
            Selection::Checkpoint {
                commit,
                family,
                judgments,
            } => {
                return stage_times::during!(Stage::Selection, || {
                    Ok(TicketReply::Inputs {
                        result: checkpoint(&mut source, &native, commit, family, judgments)?,
                        rules:  native.rules().map(Rule::catalog_entry).collect(),
                    })
                });
            },
        };
        if let LedgerSelection::Decline { commit, current } = selection {
            let tip = stage_times::during!(Stage::Git, || source.tip(commit))?;
            if let Some(result) =
                stage_times::during!(Stage::Selection, || current.decide(&native, commit, &tip))
            {
                return Ok(TicketReply::Inputs {
                    result,
                    rules: native.rules().map(Rule::catalog_entry).collect(),
                });
            }
        }
        self.read_snapshot(&mut source, &native, selection)
    }

    fn read_snapshot(
        &self,
        source: &mut FindingSource<'_>,
        native: &Catalog,
        selection: &LedgerSelection,
    ) -> Result<TicketReply, CoverageError> {
        source.read_ledger(&self.ledger, |source, connection| {
            stage_times::during!(Stage::Selection, || {
                let revision = LedgerRevision::read(connection)?;
                let result = match selection {
                    LedgerSelection::Decline { current, .. } => decline(
                        connection,
                        source,
                        native,
                        &ledger_read::read_synced_tip(connection)?,
                        current,
                    )?,
                    LedgerSelection::Coverage {
                        rule,
                        member,
                        cells,
                    } => {
                        let synced = ledger_read::read_synced_tip(connection)?;
                        let pins = RuleSnapshot::from_catalog(
                            native,
                            &ledger_read::historical_pins(connection)?,
                        );
                        let filter = CoverageFilter {
                            rule_filter:  rule.clone().map_or(RuleFilter::All, RuleFilter::Named),
                            crate_filter: member
                                .clone()
                                .map_or(CrateFilter::WholeRepository, CrateFilter::Member),
                            detail:       if *cells {
                                ReplyDetail::WithCells
                            } else {
                                ReplyDetail::CountsOnly
                            },
                        };
                        let rules = RuleInputs {
                            catalog: CoverageCatalog::from_native(native),
                            digest: pins.digest()?,
                            pins,
                        };
                        let reply = filter.reply(
                            &self.repo,
                            CoverageLedger::read(connection, &synced)?,
                            &rules,
                            native,
                            source,
                        )?;
                        let report: StoredReport =
                            stage_times::during!(Stage::Reply, || serde_json::from_slice(&reply))?;
                        TicketResult::Coverage(ordered_report(&report.coverage, native)?)
                    },
                    LedgerSelection::Repeated { base, cells } => {
                        let synced = ledger_read::read_synced_tip(connection)?;
                        let pins = RuleSnapshot::from_catalog(
                            native,
                            &ledger_read::historical_pins(connection)?,
                        );
                        let judgments = BaseJudgments {
                            synced: &synced,
                            base,
                            catalog: native,
                            pins: &pins,
                        };
                        let repeated = judgments.repeated(
                            connection,
                            source,
                            cells.iter().filter(|cell| cell.state == CellState::Stale),
                        )?;
                        let indices: Vec<_> = cells
                            .iter()
                            .enumerate()
                            .filter(|(_, cell)| {
                                cell.state == CellState::Stale
                                    && repeated.contains(&(cell.rule.as_str(), cell.path.as_str()))
                            })
                            .map(|(i, _)| i)
                            .collect();
                        TicketResult::Repeated { repeated: indices }
                    },
                };
                Ok(TicketReply::Read {
                    ledger_revision: revision,
                    result,
                    rules: native.rules().map(Rule::catalog_entry).collect(),
                })
            })
        })
    }
}

impl CurrentFindings {
    // The writer supplies the newest held judgment for each file. Other inputs need history.
    fn decide(&self, catalog: &Catalog, commit: &str, tip: &RepositoryTip) -> Option<TicketResult> {
        let mut decisions = Vec::new();
        let mut positions = HashMap::new();
        let mut groups = Vec::<(&String, &String, Vec<&String>, Outcome)>::new();
        let remaining: HashSet<_> = self
            .remaining
            .iter()
            .map(|[rule, path]| (rule, path))
            .collect();
        for ([id, name, path, pin], row) in self.findings.iter().zip(&self.judgments) {
            let rule = component(catalog, name)?;
            let definition = catalog.discoveries(rule_snapshot::base_rule(name)).next()?;
            if cell_scope(&rule, path, tip) != InputScope::File
                || definition.identity.is_empty()
                || definition.pin != *pin
                || (!row.is_null()
                    && (row[3] != commit
                        || row[6] != *pin
                        || row[7] != "file"
                        || row[10] != "null"
                        || row[8] != tip.blob(path)?))
            {
                return None;
            }
            let answer = if row.is_null() {
                Outcome::Missing
            } else if row[0] != row[11] {
                Outcome::Changed
            } else if remaining.contains(&(name, path)) {
                Outcome::Held
            } else {
                Outcome::Waived
            };
            let index = *positions.entry((name, path)).or_insert_with(|| {
                groups.push((name, path, Vec::new(), answer));
                groups.len() - 1
            });
            groups[index].2.push(id);
        }
        for group in groups {
            decisions.push(json!(group));
        }
        Some(TicketResult::Decline {
            decisions,
            unknown: Vec::new(),
        })
    }
}

impl DeclineCell {
    fn outcome(
        &self,
        ledger: &mut CoverageLedger<'_>,
        source: &mut FindingSource<'_>,
        pins: &RuleSnapshot,
        comparison: &mut InputComparison,
    ) -> Result<Outcome, CoverageError> {
        let rows = ledger.judgments(&self.rule, &self.path)?;
        let Some(judgment) = rows.iter().find(|row| row.verdict == Verdict::Held) else {
            return Ok(Outcome::Missing);
        };
        let commit = &ledger.sync.commit;
        let tip = source.tip(commit)?;
        let family = pins.current_family(&self.rule, &judgment.pin)?;
        let input = JudgmentComparison {
            judgment,
            historical_commit: &judgment.commit,
            covered_commit: commit,
            tip: &tip,
            scope: self.scope,
            family,
        };
        match comparison.matches(source, &self.path, input) {
            Ok(true) => {},
            Err(CoverageError::Source(error)) => {
                if matches!(
                    source.resolve_commit(&judgment.commit)?,
                    CommitResolution::Unresolved
                ) {
                    return Ok(Outcome::Changed);
                }
                return Err(error.into());
            },
            Ok(false) | Err(_) => return Ok(Outcome::Changed),
        }
        if !source.is_ancestor(&judgment.commit, commit)?
            || rows[0].id != judgment.id
            || !pins.current_text_matches(&self.rule, &judgment.pin)?
        {
            return Ok(Outcome::Changed);
        }
        for pin in &self.members {
            if !pins.current_text_matches(&self.rule, pin)? {
                return Ok(Outcome::Changed);
            }
        }
        Ok(if self.shared {
            Outcome::Held
        } else {
            Outcome::Waived
        })
    }
}

fn component(catalog: &Catalog, id: &str) -> Option<CoverageRule> {
    let base = rule_snapshot::base_rule(id);
    let mut rule = CoverageRule::from_native(catalog.discoveries(base).next()?);
    if id != base {
        if !rule.has_uncovered() {
            return None;
        }
        rule.policy.tier = Tier::C;
    }
    (rule.policy.tier != Tier::Unclassified).then_some(rule)
}

fn cell_scope(rule: &CoverageRule, path: &str, tip: &RepositoryTip) -> InputScope {
    if rule.policy.tier != Tier::D {
        return rule.policy.input_scope.into();
    }
    CoveredPath {
        path,
        member: tip.crate_of(path),
    }
    .judgment_scope(Tier::D, rule.policy.input_scope)
}

fn decline(
    db: &Connection,
    source: &mut FindingSource<'_>,
    catalog: &Catalog,
    commit: &str,
    current: &CurrentFindings,
) -> Result<TicketResult, CoverageError> {
    let tip = source.tip(commit)?;
    let mut cells = Vec::<DeclineCell>::new();
    let mut index = HashMap::new();
    let mut unknown = Vec::new();
    let mut history = ledger_read::historical_pins(db)?;
    let chosen = current
        .findings
        .iter()
        .map(|[id, rule, path, pin]| (rule, path, Some((id, pin))));
    let others = current
        .remaining
        .iter()
        .map(|[rule, path]| (rule, path, None));
    for (name, path, selected) in chosen.chain(others) {
        let Some(rule) = component(catalog, name) else {
            if let Some((id, _)) = selected {
                unknown.push(id.clone());
            }
            continue;
        };
        let path =
            if rule.policy.tier == Tier::D && rule.policy.input_scope == RuleInputScope::Manifest {
                tip.crate_of(path).to_owned()
            } else {
                path.clone()
            };
        let key = (name.clone(), path.clone());
        if let Some((id, pin)) = selected {
            history
                .entry(rule_snapshot::base_rule(name).to_owned())
                .or_default()
                .push(pin.clone());
            let i = *index.entry(key).or_insert_with(|| {
                let scope = cell_scope(&rule, &path, &tip);
                cells.push(DeclineCell {
                    rule: name.clone(),
                    path,
                    scope,
                    ids: Vec::new(),
                    members: Vec::new(),
                    shared: false,
                });
                cells.len() - 1
            });
            cells[i].ids.push(id.clone());
            cells[i].members.push(pin.clone());
        } else if let Some(&i) = index.get(&key) {
            cells[i].shared = true;
        }
    }
    let pins = RuleSnapshot::from_catalog(catalog, &history);
    let mut ledger = CoverageLedger::read(db, commit)?;
    let mut comparison = InputComparison::default();
    let mut decisions = Vec::new();
    for cell in cells {
        let outcome = cell.outcome(&mut ledger, source, &pins, &mut comparison)?;
        decisions.push(json!([cell.rule, cell.path, cell.ids, outcome]));
    }
    Ok(TicketResult::Decline { decisions, unknown })
}

fn checkpoint(
    source: &mut FindingSource<'_>,
    catalog: &Catalog,
    commit: &str,
    family: &str,
    judgments: &[CheckpointInput],
) -> Result<TicketResult, CoverageError> {
    let tip = source.tip(commit)?;
    let mut comparison = InputComparison::default();
    let mut carried = Vec::new();
    for row in judgments {
        let Some(rule) = component(catalog, &row.rule) else {
            continue;
        };
        if rule.family_name() != Some(family) {
            continue;
        }
        let scope = if row.file {
            InputScope::File
        } else {
            cell_scope(&rule, &row.path, &tip)
        };
        let reads = row
            .reads
            .clone()
            .map_or(ReadScope::Inferred, ReadScope::Explicit);
        if let InputFingerprint::Read(value) =
            comparison.checkpoint(commit, &tip, &row.path, scope, &reads)?
        {
            carried.push((row.id, scope, value));
        }
    }
    Ok(TicketResult::Checkpoint { carried })
}

#[derive(Deserialize)]
struct LockedHistory {
    tip:    String,
    branch: String,
    cells:  Vec<CellHistory>,
}

#[derive(Deserialize)]
struct CellHistory {
    rule:     String,
    path:     String,
    rows:     Vec<Judgment>,
    inactive: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum HistoryQuery {
    States,
    Repeated(String),
}

impl LockedHistory {
    fn evaluate(
        &self,
        source: &mut FindingSource<'_>,
        catalog: &Catalog,
        query: &HistoryQuery,
    ) -> Result<TicketResult, CoverageError> {
        let mut history = HashMap::<String, Vec<String>>::new();
        for cell in &self.cells {
            let pins = history
                .entry(rule_snapshot::base_rule(&cell.rule).to_owned())
                .or_default();
            pins.extend(cell.rows.iter().map(|row| row.pin.clone()));
        }
        for pins in history.values_mut() {
            pins.sort_unstable();
            pins.dedup();
        }
        let pins = RuleSnapshot::from_catalog(catalog, &history);
        let branch = if self.branch.is_empty() {
            StyleBranch::Unspecified
        } else {
            StyleBranch::Saved(self.branch.clone())
        };
        let synced = source.tip(&self.tip)?;
        let (commit, merged) = match query {
            HistoryQuery::States => (&self.tip, String::new()),
            HistoryQuery::Repeated(base) => (
                base,
                match &branch {
                    StyleBranch::Saved(name) => judgment::branch_commit(source, name)?,
                    StyleBranch::Unspecified => self.tip.clone(),
                },
            ),
        };
        let tip = source.tip(commit)?;
        let mut reader = JudgmentReader::new(
            CoveredTip {
                commit,
                tip: &tip,
                branch: &branch,
            },
            &pins,
        );
        let mut states = Vec::new();
        let mut repeated = Vec::new();
        for (index, cell) in self.cells.iter().enumerate() {
            let rule = component(catalog, &cell.rule)
                .ok_or_else(|| CoverageError::UnknownRule(cell.rule.clone()))?;
            let path = CoveredPath {
                path:   &cell.path,
                member: synced.crate_of(&cell.path),
            };
            let policy = CellJudgmentPolicy {
                identity: &cell.rule,
                scope:    path.judgment_scope(rule.policy.tier, rule.policy.input_scope),
                family:   rule.policy.family,
            };
            match query {
                HistoryQuery::States => {
                    states.push(reader.evaluate(source, policy, &cell.path, &cell.rows, || {
                        Ok(if cell.inactive {
                            PriorGeneration::InactiveJudgment
                        } else {
                            PriorGeneration::NoInactiveJudgment
                        })
                    })?);
                },
                HistoryQuery::Repeated(_) => {
                    if reader.repeats_at_base(
                        &cell.rows,
                        source,
                        policy,
                        &cell.path,
                        &merged,
                        RepetitionTarget::LockedBase,
                    )? {
                        repeated.push(index);
                    }
                },
            }
        }
        Ok(match query {
            HistoryQuery::States => {
                let mut ancestors = Vec::new();
                let mut seen = HashSet::new();
                for row in self.cells.iter().flat_map(|cell| &cell.rows) {
                    if seen.insert(&row.commit)
                        && source.is_ancestor(&row.commit, commit).unwrap_or(false)
                    {
                        ancestors.push(row.commit.clone());
                    }
                }
                TicketResult::History { states, ancestors }
            },
            HistoryQuery::Repeated(_) => TicketResult::LockedBase {
                repeated,
                ancestry: reader.ancestry.into_iter().collect(),
            },
        })
    }
}

#[derive(Deserialize)]
struct Holdings {
    commit:   String,
    rule:     String,
    path:     String,
    pin:      String,
    findings: Vec<LiveFinding>,
}

#[derive(Deserialize)]
struct LiveFinding {
    id:         String,
    path:       String,
    line:       usize,
    text:       String,
    pin:        String,
    followed:   String,
    anchor:     String,
    checkpoint: String,
    base:       String,
    rows:       Vec<Judgment>,
}

impl LiveFinding {
    fn coordinate(&self) -> HeldAnchor {
        let evidence = if !self.followed.is_empty() {
            AnchorEvidence::Followed(self.followed.clone())
        } else if !self.anchor.is_empty() {
            AnchorEvidence::Recorded(self.anchor.clone())
        } else {
            AnchorEvidence::judging(self.checkpoint.clone(), self.base.clone())
        };
        HeldAnchor {
            path: self.path.clone(),
            line: self.line,
            text: self.text.clone(),
            evidence,
        }
    }
}

impl Holdings {
    fn evaluate(
        &self,
        source: &mut FindingSource<'_>,
        catalog: &Catalog,
    ) -> Result<TicketResult, CoverageError> {
        let rule = component(catalog, &self.rule)
            .ok_or_else(|| CoverageError::UnknownRule(self.rule.clone()))?;
        let mut history = HashSet::from([self.pin.clone()]);
        for finding in &self.findings {
            history.insert(finding.pin.clone());
            history.extend(finding.rows.iter().map(|row| row.pin.clone()));
        }
        let pins = RuleSnapshot::from_catalog(
            catalog,
            &HashMap::from([(
                rule_snapshot::base_rule(&self.rule).to_owned(),
                history.into_iter().collect(),
            )]),
        );
        let tip = source.tip(&self.commit)?;
        let scope = cell_scope(&rule, &self.path, &tip);
        let mut comparison = InputComparison::default();
        let mut conflicts = Vec::new();
        for finding in &self.findings {
            if !matches!(
                pins.compares_pins(&self.rule, &self.pin, &finding.pin)?,
                PinComparison::Matches
            ) {
                continue;
            }
            let mut selected = None;
            for row in &finding.rows {
                if matches!(
                    pins.compares_pins(&self.rule, &finding.pin, &row.pin)?,
                    PinComparison::Matches
                ) {
                    selected = Some(row);
                    break;
                }
            }
            let same = if let Some(row) = selected {
                let input = JudgmentComparison {
                    judgment: row,
                    historical_commit: &row.commit,
                    covered_commit: &self.commit,
                    tip: &tip,
                    scope,
                    family: RuleFamily::Unspecified,
                };
                match comparison.matches(source, &self.path, input) {
                    Ok(value) => value,
                    Err(CoverageError::Source(error)) => {
                        if matches!(
                            source.resolve_commit(&row.commit)?,
                            CommitResolution::Resolved(_)
                        ) {
                            return Err(error.into());
                        }
                        false
                    },
                    Err(_) => false,
                }
            } else {
                let FindingAnchor::Anchored(anchor) =
                    FindingAnchor::prove(&finding.coordinate(), source)?
                else {
                    continue;
                };
                let original = source.tip(&anchor.commit)?;
                let owner = if rule.policy.tier == Tier::D
                    && rule.policy.input_scope == RuleInputScope::Manifest
                {
                    original.crate_of(&anchor.path)
                } else {
                    &anchor.path
                };
                if owner != self.path {
                    continue;
                }
                let before = comparison.checkpoint(
                    &anchor.commit,
                    &original,
                    &self.path,
                    scope,
                    &ReadScope::Inferred,
                )?;
                let now = comparison.checkpoint(
                    &self.commit,
                    &tip,
                    &self.path,
                    scope,
                    &ReadScope::Inferred,
                )?;
                matches!((before,now),(InputFingerprint::Read(a),InputFingerprint::Read(b)) if a==b)
            };
            if same {
                conflicts.push(finding.id.clone());
            }
        }
        Ok(TicketResult::Conflicts { conflicts })
    }
}

// Preserve the stored CLI report. Ticket callers need the catalog discovery order.
#[derive(Deserialize, Serialize)]
struct TicketReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cells:    Option<Vec<Box<RawValue>>>,
    rules:    Vec<Box<RawValue>>,
    families: Box<RawValue>,
}

#[derive(Deserialize)]
struct ReportKey {
    #[serde(alias = "rule_id")]
    rule: String,
}

fn ordered_report(raw: &RawValue, catalog: &Catalog) -> Result<Box<RawValue>, CoverageError> {
    let mut report: TicketReport = serde_json::from_str(raw.get())?;
    let mut counts = HashMap::new();
    for row in &report.rules {
        let key: ReportKey = serde_json::from_str(row.get())?;
        counts.insert(key.rule, row);
    }
    let mut groups = HashMap::new();
    for row in report.cells.iter().flatten() {
        let key: ReportKey = serde_json::from_str(row.get())?;
        groups.entry(key.rule).or_insert_with(Vec::new).push(row);
    }
    let mut ordered = Vec::new();
    let mut cells = Vec::new();
    for rule in catalog.classified_rules() {
        if let Some(row) = counts.get(rule.id.as_str()) {
            ordered.push((*row).clone());
        }
        if report.cells.is_some() {
            for id in [&rule.id, &format!("{}#uncovered", rule.id)] {
                if let Some(rows) = groups.get(id.as_str()) {
                    cells.extend(rows.iter().map(|row| (*row).clone()));
                }
            }
        }
    }
    report.rules = ordered;
    report.cells = report.cells.map(|_| cells);
    Ok(to_raw_value(&report)?)
}
