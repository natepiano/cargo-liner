//! Evaluate one ticket command against one snapshot.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::btree_map::Entry;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use serde_json::value;
use serde_json::value::RawValue;

use super::BaseJudgments;
use super::Cell;
use super::CellPresentation;
use super::CellProjection;
use super::CellState;
use super::CoverageCatalog;
use super::CoverageComponent;
use super::CoverageError;
use super::CoverageFilter;
use super::CoverageInputs;
use super::CoverageLedger;
use super::CoverageReport;
use super::CoverageRule;
use super::CoverageTotals;
use super::CoveredPath;
use super::CrateFilter;
use super::HeldCoverage;
use super::LintCoverage;
use super::LintTool;
use super::Mechanism;
use super::ReplyDetail;
use super::RuleFilter;
use super::RuleTally;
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
use crate::binding::BindingProof;
use crate::binding::ComparisonSource;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::TreeBlobs;
use crate::ledger_read;
use crate::ledger_read::AnchorEvidence;
use crate::ledger_read::HeldAnchor;
use crate::ledger_read::LedgerRevision;
use crate::rename_admission::BindingRename;
use crate::rename_admission::MissingPolicyFlag;
use crate::rename_admission::PolicyInput;
use crate::rule_snapshot;
use crate::rule_snapshot::PinComparison;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::RuleSnapshot;
use crate::site_ledger::InputScope;
use crate::site_ledger::ReadScope;
use crate::sites::Catalog;
use crate::sites::Rule;
use crate::sites::RuleInputScope;
use crate::sites::SiteProjection;
use crate::sites::Tier;
use crate::source_lines;
use crate::stage_times;
use crate::stage_times::Stage;
use crate::tip_view::RepositoryTip;
use crate::tokenizer;

#[derive(Deserialize)]
pub(crate) struct TicketCoverage {
    repo:        PathBuf,
    ledger:      PathBuf,
    checkout:    PathBuf,
    global_root: PathBuf,
    selection:   Selection,
    workspace:   Option<WorkspaceLint>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Selection {
    LintStates(LintStates),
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
        #[serde(default)]
        bindings:  BindingTask,
        #[serde(default)]
        branch:    String,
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

#[derive(Deserialize)]
struct LintStates {
    runs: Vec<LintRun>,
}

#[derive(Deserialize)]
struct LintRun {
    paths:       BTreeMap<String, Vec<String>>,
    has_runs:    bool,
    passed:      bool,
    diagnostics: BTreeMap<String, usize>,
    pins:        BTreeMap<String, String>,
}

impl LintStates {
    fn evaluate(&self, native: &Catalog) -> Result<TicketReply, CoverageError> {
        let history = self
            .runs
            .iter()
            .flat_map(|run| {
                run.paths.keys().filter_map(|rule| {
                    run.pins
                        .get(rule)
                        .map(|pin| (rule.clone(), vec![pin.clone()]))
                })
            })
            .collect();
        let rules = RuleSnapshot::from_catalog(native, &history);
        let mut lint_states = BTreeMap::new();
        for run in &self.runs {
            let coverage = if !run.has_runs {
                LintCoverage::NeverRun
            } else if run.passed {
                LintCoverage::Passed {
                    diagnostics: run.diagnostics.clone(),
                    pins:        run.pins.clone(),
                }
            } else {
                LintCoverage::Stale
            };
            for (rule, paths) in &run.paths {
                let states = paths
                    .iter()
                    .map(|path| super::lint_cell(&coverage, path, rule, &rules))
                    .collect::<Result<_, _>>()?;
                let _ = lint_states.insert(rule.clone(), states);
            }
        }
        Ok(TicketReply::Inputs {
            result: TicketResult::LintStates { lint_states },
            rules:  native.rules().map(Rule::catalog_entry).collect(),
        })
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum TicketResult {
    LintStates {
        lint_states: BTreeMap<String, Vec<CellState>>,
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
        carried:      Vec<(i64, InputScope, String)>,
        at_style_tip: bool,
    },
    BindingPaths {
        paths: Vec<String>,
    },
    BindingCarry {
        carried: Vec<(i64, InputScope, String)>,
        moves:   Vec<(String, usize, String, String)>,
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
    LintInputs {
        result: TicketResult,
    },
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
        if let Selection::Lint { diagnostics, .. } = &self.selection
            && diagnostics.values().any(|count| *count < 0)
        {
            return Ok(TicketReply::Failure(
                json!({"error":"diagnostic counts must be nonnegative"}),
            ));
        }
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
            Selection::LintStates(states) => return states.evaluate(&native),
            Selection::Lint { commit, tool, .. } => {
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
                return Ok(TicketReply::LintInputs {
                    result: TicketResult::Lint {
                        config_hash,
                        rule_blobs,
                    },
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
                branch,
                bindings,
            } => {
                return stage_times::during!(Stage::Selection, || {
                    Ok(TicketReply::Inputs {
                        result: match bindings {
                            BindingTask::Ordinary => {
                                checkpoint(&mut source, &native, commit, family, judgments, branch)?
                            },
                            BindingTask::Paths { base, files, edits } => {
                                let names = edits
                                    .iter()
                                    .filter_map(|(path, kind, before, after, line, text)| {
                                        matches!(
                                            crate::binding::read_pair(
                                                kind, before, after, *line, text
                                            ),
                                            crate::binding::Pair::Local(_)
                                        )
                                        .then_some(path)
                                    })
                                    .collect::<HashSet<_>>();
                                let mut paths = Vec::new();
                                if !names.is_empty()
                                    && native.rules().any(|r| {
                                        CoverageRule::from_native(r).family_name() == Some("types")
                                    })
                                {
                                    let old = source.tip(base)?;
                                    let new = source.tip(commit)?;
                                    for path in files {
                                        if names.contains(path)
                                            && old.blob(path).is_some()
                                            && new.blob(path).is_some()
                                            && old.blob(path) != new.blob(path)
                                        {
                                            paths.push(path.clone());
                                        }
                                    }
                                }
                                TicketResult::BindingPaths { paths }
                            },
                            BindingTask::Carry(batch) => {
                                batch.evaluate(&mut source, &native, commit)?
                            },
                        },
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
        if let Some(reply) = self.workspace_report(selection, &native, &mut source)? {
            return Ok(reply);
        }
        self.read_snapshot(source, &native, selection)
    }

    fn workspace_report(
        &self,
        selection: &LedgerSelection,
        native: &Catalog,
        source: &mut FindingSource<'_>,
    ) -> Result<Option<TicketReply>, CoverageError> {
        if let (
            LedgerSelection::Coverage {
                rule,
                member,
                cells,
            },
            Some(workspace),
        ) = (selection, &self.workspace)
        {
            let filter = CoverageFilter::ticket(rule.clone(), member.clone(), *cells);
            let catalog = CoverageCatalog::from_native(native);
            let selected = filter.selected_rules(&catalog, native)?;
            if selected.iter().all(|(_, rule)| rule.policy.tier == Tier::A)
                && source.tree_id(&workspace.commit)? == workspace.tree
            {
                let mut report = filter.lint_report(
                    LintEvidence::Workspace(workspace),
                    source,
                    &workspace.commit,
                    native,
                    selected,
                )?;
                report.order_for_ticket(native);
                return Ok(Some(TicketReply::Read {
                    ledger_revision: LedgerRevision::Revision(workspace.revision),
                    result:          TicketResult::Coverage(value::to_raw_value(&report)?),
                    rules:           native.rules().map(Rule::catalog_entry).collect(),
                }));
            }
        }
        Ok(None)
    }

    fn read_snapshot(
        &self,
        source: FindingSource<'_>,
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
                        let filter = CoverageFilter::ticket(rule.clone(), member.clone(), *cells);
                        filter.ticket_report(&self.repo, connection, source, &synced, native)?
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

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BindingTask {
    #[default]
    Ordinary,
    Paths {
        base:  String,
        files: Vec<String>,
        edits: Vec<(String, String, String, String, usize, String)>,
    },
    Carry(BindingBatch),
}

#[derive(Deserialize)]
struct BindingBatch {
    base:      String,
    policy:    PathBuf,
    paths:     Vec<BindingEdit>,
    judgments: Vec<(String, String, Judgment, Vec<String>)>,
    findings:  Vec<(String, LiveFinding)>,
}

#[derive(Deserialize)]
struct BindingEdit {
    path:  String,
    pairs: Vec<(usize, String, String, String)>,
}

impl BindingEdit {
    fn proof(
        &self,
        before: String,
        after: String,
        policy: &PolicyInput,
    ) -> Result<BindingProof, MissingPolicyFlag> {
        let pairs = self
            .pairs
            .iter()
            .map(|(line, text, old, new)| BindingRename {
                line: *line,
                text,
                old,
                new,
            })
            .collect::<Vec<_>>();
        BindingProof::read(
            ComparisonSource::Text(before),
            ComparisonSource::Text(after),
            &pairs,
            policy,
        )
    }
}

impl BindingBatch {
    fn evaluate(
        &self,
        source: &mut FindingSource<'_>,
        catalog: &Catalog,
        commit: &str,
    ) -> Result<TicketResult, CoverageError> {
        let policy = crate::rename_admission::PolicyInput::from(self.policy.clone());
        let before = source.tip(&self.base)?;
        let after = source.tip(commit)?;
        let mut history = HashMap::<String, Vec<String>>::new();
        for (_, rule, row, _) in &self.judgments {
            history
                .entry(rule_snapshot::base_rule(rule).to_owned())
                .or_default()
                .push(row.pin.clone());
        }
        for (rule, finding) in &self.findings {
            history
                .entry(rule_snapshot::base_rule(rule).to_owned())
                .or_default()
                .push(finding.pin.clone());
        }
        let pins = RuleSnapshot::from_catalog(catalog, &history);
        let mut carried = Vec::new();
        let mut moves = Vec::new();
        let mut comparison = InputComparison::default();
        for edit in &self.paths {
            let path = &edit.path;
            let (Some(old), Some(new)) = (before.blob(path), after.blob(path)) else {
                continue;
            };
            if edit.pairs.is_empty() {
                continue;
            }
            let original = source.text(old)?.to_owned();
            let edited = source.text(new)?.to_owned();
            let Ok(proof) = edit.proof(original, edited, &policy) else {
                continue;
            };
            if !proof.explained || !proof.has_applied_binding() {
                continue;
            }
            let mut blocked = HashSet::new();
            for (site, name, row, removals) in &self.judgments {
                if site != path {
                    continue;
                }
                let Some(rule) = component(catalog, rule_snapshot::base_rule(name)) else {
                    continue;
                };
                if rule.family_name() != Some("types") {
                    continue;
                }
                let scope = row.declared.comparison(cell_scope(&rule, path, &after));
                let fingerprint = (|| -> Result<InputFingerprint, CoverageError> {
                    if !source.is_ancestor(&row.commit, &self.base)?
                        || row.verdict == Verdict::Removed
                        || !pins.current_text_matches(name, &row.pin)?
                    {
                        return Ok(InputFingerprint::MissingInput);
                    }
                    for removal in removals {
                        if source.is_ancestor(removal, &self.base)?
                            && !source.is_ancestor(removal, &row.commit)?
                        {
                            return Ok(InputFingerprint::MissingInput);
                        }
                    }
                    let judged = source.tip(&row.commit)?;
                    let (Ok(mut old), Ok(mut new)) = (
                        judged.inputs(scope, path, &row.reads),
                        after.inputs(scope, path, &row.reads),
                    ) else {
                        return Ok(InputFingerprint::MissingInput);
                    };
                    old.remove(path.as_str());
                    new.remove(path.as_str());
                    if old != new
                        || judged.blob(path) != before.blob(path)
                        || !comparison.matches(
                            source,
                            path,
                            JudgmentComparison {
                                judgment: row,
                                historical_commit: &row.commit,
                                covered_commit: &row.commit,
                                tip: &judged,
                                scope,
                                family: RuleFamily::Unspecified,
                            },
                        )?
                    {
                        return Ok(InputFingerprint::MissingInput);
                    }
                    comparison.checkpoint(commit, &after, path, scope, &row.reads)
                })();
                match fingerprint {
                    Ok(InputFingerprint::Read(value)) => carried.push((row.id, scope, value)),
                    Err(error @ CoverageError::Source(FindingSourceFailure::GitExit { .. })) => {
                        return Err(error);
                    },
                    _ => {
                        blocked.insert(name);
                    },
                }
            }
            let mut sites = Vec::new();
            for (name, finding) in &self.findings {
                if finding.path != *path
                    || blocked.contains(name)
                    || !component(catalog, rule_snapshot::base_rule(name))
                        .is_some_and(|rule| rule.family_name() == Some("types"))
                    || !pins.current_text_matches(name, &finding.pin)?
                {
                    continue;
                }
                let FindingAnchor::Anchored(anchor) =
                    FindingAnchor::prove(&finding.coordinate(), source)?
                else {
                    continue;
                };
                if source.tip(&anchor.commit)?.blob(path) != before.blob(path) {
                    continue;
                }
                if let Some(&line) = proof.line_map.get(&finding.line) {
                    sites.push((finding, line, anchor.commit));
                }
            }
            if !sites.is_empty() {
                let lines = source_lines::split_lines(source.text(new)?).collect::<Vec<_>>();
                for (finding, line, anchor) in sites {
                    if let Some(text) = line.checked_sub(1).and_then(|index| lines.get(index)) {
                        let text = text.trim_end_matches(|c| {
                            tokenizer::in_table(crate::unicode_tables::LINE_BOUNDARIES, c)
                        });
                        moves.push((finding.id.clone(), line, text.to_owned(), anchor));
                    }
                }
            }
        }
        Ok(TicketResult::BindingCarry { carried, moves })
    }
}

fn checkpoint(
    source: &mut FindingSource<'_>,
    catalog: &Catalog,
    commit: &str,
    family: &str,
    judgments: &[CheckpointInput],
    branch: &str,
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
    Ok(TicketResult::Checkpoint {
        carried,
        at_style_tip: source.branch_at_checkpoint(branch, commit),
    })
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
    fn snapshot(&self, catalog: &Catalog) -> RuleSnapshot {
        let mut history = HashSet::from([self.pin.clone()]);
        for finding in &self.findings {
            history.insert(finding.pin.clone());
            history.extend(finding.rows.iter().map(|row| row.pin.clone()));
        }
        RuleSnapshot::from_catalog(
            catalog,
            &HashMap::from([(
                rule_snapshot::base_rule(&self.rule).to_owned(),
                history.into_iter().collect(),
            )]),
        )
    }

    fn evaluate(
        &self,
        source: &mut FindingSource<'_>,
        catalog: &Catalog,
    ) -> Result<TicketResult, CoverageError> {
        let rule = component(catalog, &self.rule)
            .ok_or_else(|| CoverageError::UnknownRule(self.rule.clone()))?;
        let pins = self.snapshot(catalog);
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

impl CoverageFilter {
    fn ticket(rule: Option<String>, member: Option<String>, cells: bool) -> Self {
        Self {
            rule_filter:  rule.map_or(RuleFilter::All, RuleFilter::Named),
            crate_filter: member.map_or(CrateFilter::WholeRepository, CrateFilter::Member),
            detail:       if cells {
                ReplyDetail::WithCells
            } else {
                ReplyDetail::CountsOnly
            },
        }
    }

    fn ticket_report(
        &self,
        repo: &Path,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        synced: &str,
        native: &Catalog,
    ) -> Result<TicketResult, CoverageError> {
        let catalog = CoverageCatalog::from_native(native);
        let selected = self.selected_rules(&catalog, native)?;

        let pins;
        let sites;
        let mut report = if selected.iter().all(|(_, rule)| rule.policy.tier == Tier::A) {
            self.lint_report(
                LintEvidence::Ledger(connection),
                source,
                synced,
                native,
                selected,
            )?
        } else {
            pins = RuleSnapshot::from_catalog(native, &ledger_read::historical_pins(connection)?);
            let tip = source.tip(synced)?;
            sites = native.membership(
                repo,
                connection,
                synced,
                source,
                &tip,
                SiteProjection::Paths,
            )?;
            self.report(
                CoverageLedger::read(connection, synced)?,
                source,
                CoverageInputs {
                    catalog: &catalog,
                    native,
                    pins: &pins,
                    sites: &sites,
                },
            )?
        };
        report.order_for_ticket(native);
        Ok(TicketResult::Coverage(stage_times::during!(
            Stage::Reply,
            || { value::to_raw_value(&report) }
        )?))
    }

    fn lint_report<'a>(
        &self,
        evidence: LintEvidence<'_>,
        source: &mut FindingSource<'_>,
        commit: &str,
        catalog: &Catalog,
        selected: Vec<(&'a str, &'a CoverageRule)>,
    ) -> Result<CoverageReport<'a>, CoverageError> {
        let tip = source.tip(commit)?;
        let tree = source.tree_id(commit)?.to_owned();
        let TreeBlobs::Listed(entries) = source.tree(commit)? else {
            return Err(FindingSourceFailure::UndecodableSyncedTree(commit.to_owned()).into());
        };
        let entries = Rc::clone(entries);
        let mut lints = BTreeMap::new();
        let mut history = HashMap::<String, Vec<String>>::new();
        let mut tools = Vec::new();
        for (id, rule) in selected {
            let Mechanism::Lint(tool) = rule.mechanism else {
                return Err(CoverageError::MissingMechanism(id.to_owned()));
            };
            if let Entry::Vacant(entry) = lints.entry(tool) {
                let digest = super::config_digest(source, &entries, tool)?;
                let lint = evidence.read(tool, &tree, &digest)?;
                if let LintCoverage::Passed { pins, .. } = &lint {
                    for (name, pin) in pins {
                        history.entry(name.clone()).or_default().push(pin.clone());
                    }
                }
                entry.insert(lint);
            }
            tools.push((id, rule, tool));
        }
        let pins = RuleSnapshot::from_catalog(catalog, &history);
        let mut totals = CoverageTotals::new(match self.detail {
            ReplyDetail::CountsOnly => CellProjection::CountsOnly,
            ReplyDetail::WithCells => CellProjection::IncludeCells(Vec::new()),
        });
        for (id, rule, tool) in tools {
            let lint = lints
                .get(&tool)
                .ok_or_else(|| CoverageError::MissingMechanism(id.to_owned()))?;
            let mut tally = RuleTally::new(id, rule);
            let component = CoverageComponent::base(id, rule);
            let mut discoveries = 0;
            for definition in catalog.discoveries(id) {
                discoveries += 1;
                for path in tip
                    .rust_paths()
                    .filter(|path| definition.reach.includes(path))
                {
                    let member = tip.crate_of(path);
                    if self.crate_filter.includes(member) {
                        let state = super::lint_cell(lint, path, id, &pins)?;
                        totals.record(
                            &mut tally,
                            &component,
                            CoveredPath { path, member },
                            state,
                            HeldCoverage::NoCurrentHold,
                            CellPresentation::Show,
                        );
                    }
                }
            }
            totals.finish_rule(tally, discoveries);
        }
        Ok(totals.finish())
    }
}

#[derive(Deserialize)]
struct WorkspaceLint {
    revision: u64,
    commit:   String,
    tree:     String,
    seen:     Vec<String>,
    runs:     Vec<WorkspaceRun>,
}

#[derive(Deserialize)]
struct WorkspaceRun {
    tool:        String,
    config:      String,
    passed:      bool,
    diagnostics: String,
    pins:        String,
}

#[derive(Clone, Copy)]
enum LintEvidence<'a> {
    Workspace(&'a WorkspaceLint),
    Ledger(&'a Connection),
}
impl LintEvidence<'_> {
    fn read(self, tool: LintTool, tree: &str, digest: &str) -> Result<LintCoverage, CoverageError> {
        match self {
            Self::Ledger(db) => LintCoverage::read(db, tool, tree, digest),
            Self::Workspace(workspace) => workspace
                .runs
                .iter()
                .find(|run| run.tool == tool.name() && run.config == digest)
                .map_or_else(
                    || {
                        if workspace.seen.iter().any(|name| name == tool.name()) {
                            Ok(LintCoverage::Stale)
                        } else {
                            Ok(LintCoverage::NeverRun)
                        }
                    },
                    |run| LintCoverage::matched(run.passed, &run.diagnostics, &run.pins),
                ),
        }
    }
}
