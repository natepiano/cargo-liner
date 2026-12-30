//! Answer judgment coverage from one read-only ledger snapshot.

mod catalog;
mod comparison;
mod completion;
mod constants;
mod judgment;
mod ledger;
mod lint;
mod membership;
mod reply;
mod summary;
mod superseding;
mod ticket;

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::collections::btree_map::Entry;
use std::ffi::OsString;
use std::io;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use catalog::CoverageCatalog;
use catalog::CoverageRule;
use catalog::Mechanism;
use catalog::RuleInputs;
use constants::CELLS_FLAG;
use constants::COVERAGE_REPLY_SCHEMA;
use constants::CRATE_FLAG;
use constants::LEDGER_FLAG;
use constants::REPO_FLAG;
use constants::RULE_FLAG;
use judgment::CellJudgmentPolicy;
use judgment::CoveredTip;
use judgment::JudgmentReader;
use judgment::RepetitionTarget;
use ledger::CoverageLedger;
use ledger::StyleBranch;
use lint::LintCoverage;
use lint::LintInputs;
use membership::CellMembership;
use membership::CoverageComponent;
use membership::CoveredPath;
use reply::CellProjection;
use reply::CoverageAnswer;
use reply::CoverageReply;
use reply::CoverageReport;
use reply::CoverageTotals;
use reply::HeldCoverage;
use reply::Observation;
use reply::RuleTally;
use rusqlite::Connection;
use serde::de::IgnoredAny;
use summary::CellSummary;
use summary::SelectionKeys;
use summary::SummaryInputs;
use summary::SummaryRequest;
pub(crate) use ticket::TicketCoverage;

pub(crate) use self::lint::LintTool;
pub(crate) use self::lint::config_digest;
pub(crate) use self::reply::Cell;
pub(crate) use self::reply::CellState;
use crate::constants::CHECKOUT_FLAG;
use crate::constants::FINDING_RULES_FLAG;
use crate::fact_store::CachedCells;
use crate::fact_store::CellSnapshot;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::TreeBlobs;
use crate::finding_source::TreeEntries;
use crate::ledger_read;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerRevision;
use crate::rule_snapshot;
use crate::rule_snapshot::PinComparison;
use crate::rule_snapshot::RuleSnapshot;
use crate::rule_snapshot::RuleSnapshotFailure;
use crate::sites::Catalog;
use crate::sites::CatalogFailure;
use crate::sites::CheckoutSource;
use crate::sites::SiteMembership;
use crate::sites::SiteProjection;
use crate::sites::SitesFailure;
use crate::sites::Tier;
use crate::stage_times;
use crate::stage_times::Miss;
use crate::stage_times::Reuse;
use crate::stage_times::Stage;

enum RuleFilter {
    All,
    Named(String),
}

enum CrateFilter {
    WholeRepository,
    Member(String),
}

impl CrateFilter {
    fn includes(&self, crate_name: &str) -> bool {
        match self {
            Self::WholeRepository => true,
            Self::Member(member) => member == crate_name,
        }
    }
}

/// The evidence that gives the state of each cell of one rule.
enum CellEvidence<'a> {
    /// A tier A rule: the saved workspace lint run for its `LintTool`.
    Lint(&'a LintCoverage),
    /// Every other tier: the judgment rows in the ledger.
    Judgment,
}

#[derive(Clone, Copy)]
enum ReplyDetail {
    CountsOnly,
    WithCells,
}

struct CoverageRequest {
    repo:     PathBuf,
    ledger:   PathBuf,
    rules:    PathBuf,
    checkout: CheckoutSource,
    filter:   CoverageFilter,
}

struct CoverageFilter {
    rule_filter:  RuleFilter,
    crate_filter: CrateFilter,
    detail:       ReplyDetail,
}

#[derive(Clone, Copy)]
struct CoverageInputs<'a> {
    catalog: &'a CoverageCatalog,
    native:  &'a Catalog,
    pins:    &'a RuleSnapshot,
    sites:   &'a SiteMembership,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CoverageError {
    #[error(
        "usage: cargo style coverage --repo <path> --ledger <ledger.sqlite> --rules <rules.json> [--checkout <path>] [--rule <id>] [--crate <path>] [--cells]"
    )]
    Usage,
    #[error("unknown rule {0}")]
    UnknownRule(String),
    #[error("coverage rule snapshot lacks {0}")]
    MissingRulePolicy(String),
    #[error("coverage rule snapshot does not match the native catalog for {0}")]
    InconsistentRule(String),
    #[error(transparent)]
    Catalog(#[from] CatalogFailure),
    #[error(transparent)]
    Sites(#[from] SitesFailure),
    #[error("tier A rule {0} lacks a lint mechanism")]
    MissingMechanism(String),
    #[error("cannot open the coverage rule snapshot")]
    OpenRules(#[source] io::Error),
    #[error("cannot decode the coverage rule snapshot")]
    DecodeRules(#[source] serde_json::Error),
    #[error(transparent)]
    Ledger(#[from] LedgerReadFailure),
    #[error(transparent)]
    Source(#[from] FindingSourceFailure),
    #[error(transparent)]
    Pins(#[from] RuleSnapshotFailure),
    #[error("cannot resolve the stored style branch {0}")]
    MissingBranch(String),
    #[error("cannot resolve the removal commit {0}")]
    MissingRemovalCommit(String),
    #[error("cannot resolve judgment commit {0} while checking removal history")]
    MissingHistoryAfterRemoval(String),
    #[error("invalid lint_runs.{column}")]
    LintJson {
        column: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("the lint manifest at {0} is not UTF-8")]
    UnreadableLintManifest(String),
    #[error("cannot parse the lint manifest at {path}")]
    LintManifest {
        path:   String,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("cannot read the global lint configuration at {path:?}")]
    GlobalLintConfig {
        path:   PathBuf,
        #[source]
        source: Arc<io::Error>,
    },
    #[error("cannot encode coverage data")]
    Encode(#[from] serde_json::Error),
    #[error("cannot write the coverage reply")]
    Output(#[source] io::Error),
}

impl From<rusqlite::Error> for CoverageError {
    fn from(error: rusqlite::Error) -> Self { LedgerReadFailure::from(error).into() }
}

impl CoverageRequest {
    fn parse(mut arguments: impl Iterator<Item = OsString>) -> Result<Self, CoverageError> {
        let mut repo = None;
        let mut ledger = None;
        let mut rules = None;
        let mut checkout = CheckoutSource::Repository;
        let mut rule_filter = RuleFilter::All;
        let mut crate_filter = CrateFilter::WholeRepository;
        let mut detail = ReplyDetail::CountsOnly;
        while let Some(flag) = arguments.next() {
            match flag.to_str() {
                Some(REPO_FLAG) if repo.is_none() => repo = arguments.next().map(PathBuf::from),
                Some(LEDGER_FLAG) if ledger.is_none() => {
                    ledger = arguments.next().map(PathBuf::from);
                },
                Some(FINDING_RULES_FLAG) if rules.is_none() => {
                    rules = arguments.next().map(PathBuf::from);
                },
                Some(CHECKOUT_FLAG) if matches!(checkout, CheckoutSource::Repository) => {
                    checkout = CheckoutSource::Explicit(
                        arguments.next().ok_or(CoverageError::Usage)?.into(),
                    );
                },
                Some(RULE_FLAG) if matches!(rule_filter, RuleFilter::All) => {
                    rule_filter = RuleFilter::Named(read_text_argument(arguments.next())?);
                },
                Some(CRATE_FLAG) if matches!(crate_filter, CrateFilter::WholeRepository) => {
                    crate_filter = CrateFilter::Member(read_text_argument(arguments.next())?);
                },
                Some(CELLS_FLAG) if matches!(detail, ReplyDetail::CountsOnly) => {
                    detail = ReplyDetail::WithCells;
                },
                _ => return Err(CoverageError::Usage),
            }
        }
        let (Some(repo), Some(ledger), Some(rules)) = (repo, ledger, rules) else {
            return Err(CoverageError::Usage);
        };
        Ok(Self {
            repo,
            ledger,
            rules,
            checkout,
            filter: CoverageFilter {
                rule_filter,
                crate_filter,
                detail,
            },
        })
    }

    fn answer(self) -> Result<(), CoverageError> {
        let rules = CoverageCatalog::read(&self.rules)?;
        let native = Catalog::read(self.checkout.path(&self.repo))?;
        let source = FindingSource::open(&self.repo)?;
        let json = source.read_ledger(&self.ledger, |source, connection| {
            let synced_tip = ledger_read::read_synced_tip(connection)?;
            let ledger = CoverageLedger::read(connection, &synced_tip)?;
            self.filter
                .reply(&self.repo, ledger, &rules, &native, source)
        })?;
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(&json)
            .and_then(|()| stdout.write_all(b"\n"))
            .map_err(CoverageError::Output)
    }
}

impl CoverageFilter {
    /// Serve a stored summary while its inputs hold. A fresh calculation replaces it.
    fn reply(
        &self,
        repo: &Path,
        ledger: CoverageLedger<'_>,
        rules: &RuleInputs,
        native: &Catalog,
        source: &mut FindingSource<'_>,
    ) -> Result<Vec<u8>, CoverageError> {
        let synced_tip = ledger.sync.commit.clone();
        let membership = native.membership_key(source, &synced_tip)?;
        let lint_inputs = LintInputs::default();
        let summary = CellSummary::new(
            &ledger,
            &SummaryRequest::coverage(self),
            &SummaryInputs {
                membership: &membership,
                rules:      &rules.digest,
                synced_tip: &synced_tip,
            },
            &lint_inputs,
        )?;
        if let Some(stored) = summary.cached(source)?
            && serde_json::from_slice::<IgnoredAny>(&stored).is_ok()
        {
            native.confirm_stored_tree(repo, source, &synced_tip)?;
            return Ok(stored);
        }
        let reply = self.fresh_reply(repo, ledger, rules, native, source, &lint_inputs)?;
        summary.store(source, reply.clone());
        Ok(reply)
    }

    fn fresh_reply(
        &self,
        repo: &Path,
        ledger: CoverageLedger<'_>,
        rules: &RuleInputs,
        native: &Catalog,
        source: &mut FindingSource<'_>,
        lint_inputs: &LintInputs,
    ) -> Result<Vec<u8>, CoverageError> {
        let synced_tip = ledger.sync.commit.clone();
        let tip = source.tip(&synced_tip)?;
        let sites = native.membership(
            repo,
            ledger.connection,
            &synced_tip,
            source,
            &tip,
            SiteProjection::Paths,
        )?;
        let inputs = CoverageInputs {
            catalog: &rules.catalog,
            native,
            pins: &rules.pins,
            sites: &sites,
        };
        let coverage =
            CoverageAnswer::Available(self.report(ledger, source, inputs, lint_inputs)?);
        Ok(stage_times::during!(Stage::Reply, || serde_json::to_vec(
            &CoverageReply {
                schema: COVERAGE_REPLY_SCHEMA,
                observed: Observation {
                    synced_tip:      &synced_tip,
                    ledger_revision: LedgerRevision::Absent,
                },
                coverage,
            }
        ))?)
    }
    fn selected_rules<'a>(
        &self,
        catalog: &'a CoverageCatalog,
        native: &Catalog,
    ) -> Result<Vec<(&'a str, &'a CoverageRule)>, CoverageError> {
        match &self.rule_filter {
            RuleFilter::All => {
                if let Some(rule) = native
                    .classified_rules()
                    .find(|rule| !catalog.rules.contains_key(&rule.id))
                {
                    return Err(CoverageError::MissingRulePolicy(rule.id.clone()));
                }
                let mut selected = Vec::new();
                for (identity, rule) in &catalog.rules {
                    rule.check_native(identity, native.rule(identity)?)?;
                    if rule.policy.tier != Tier::Unclassified {
                        selected.push((identity.as_str(), rule));
                    }
                }
                Ok(selected)
            },
            RuleFilter::Named(requested) => {
                let base = if native.discoveries(requested).next().is_some() {
                    requested.as_str()
                } else {
                    rule_snapshot::base_rule(requested)
                };
                let current = native.rule(base)?;
                if current.policy.tier == Tier::Unclassified && requested == base {
                    return Ok(Vec::new());
                }
                let (identity, rule) = catalog
                    .rules
                    .get_key_value(base)
                    .ok_or_else(|| CoverageError::MissingRulePolicy(base.to_owned()))?;
                rule.check_native(identity, current)?;
                if !CoverageComponent::for_rule(identity, rule).any(|part| part.id() == requested) {
                    return Err(CoverageError::UnknownRule(requested.clone()));
                }
                Ok(vec![(identity.as_str(), rule)])
            },
        }
    }

    fn report<'a>(
        &self,
        mut ledger: CoverageLedger<'_>,
        source: &mut FindingSource<'_>,
        inputs: CoverageInputs<'a>,
        lint_inputs: &LintInputs,
    ) -> Result<CoverageReport<'a>, CoverageError> {
        let CoverageInputs {
            catalog,
            native,
            pins,
            sites,
        } = inputs;
        let synced_commit = ledger.sync.commit.clone();
        let synced_tip = synced_commit.as_str();
        let tip = source.tip(synced_tip)?;
        let membership = CellMembership { tip: &tip, sites };
        let rules = self.selected_rules(catalog, native)?;
        let TreeBlobs::Listed(entries) = source.tree(synced_tip)? else {
            return Err(FindingSourceFailure::UndecodableSyncedTree(synced_tip.to_owned()).into());
        };
        let entries = Rc::clone(entries);
        let branch = ledger.sync.style_branch.clone();
        let mut judgments = JudgmentReader::new(
            CoveredTip {
                commit: synced_tip,
                tip:    &tip,
                branch: &branch,
            },
            pins,
        );
        let mut totals = CoverageTotals::new(match self.detail {
            ReplyDetail::CountsOnly => CellProjection::CountsOnly,
            ReplyDetail::WithCells => CellProjection::IncludeCells(Vec::new()),
        });
        let mut lint_coverage = BTreeMap::new();
        let tree = if rules.iter().any(|(_, rule)| rule.policy.tier == Tier::A) {
            source.tree_id(synced_tip)?.to_owned()
        } else {
            String::new()
        };
        for (identity, rule) in rules {
            let mut tally = RuleTally::new(identity, rule);
            let cell_evidence = read_cell_evidence(
                &mut lint_coverage,
                lint_inputs,
                source,
                ledger.connection,
                &entries,
                &tree,
                (identity, rule),
            )?;
            let discoveries: Vec<_> = native.discoveries(identity).collect();
            let components = CoverageComponent::for_rule(identity, rule).filter(|component| {
                match &self.rule_filter {
                    RuleFilter::All => true,
                    RuleFilter::Named(id) => id == identity || id == component.id(),
                }
            });
            for component in components {
                let paths = discoveries.iter().flat_map(|definition| {
                    membership.paths(&component, &definition.reach, rule.policy.input_scope)
                });
                for path in paths {
                    if !self.crate_filter.includes(path.member) {
                        continue;
                    }
                    let (state, held) = match cell_evidence {
                        CellEvidence::Lint(lint) => (
                            lint_cell(lint, path.path, identity, pins)?,
                            HeldCoverage::NoCurrentHold,
                        ),
                        CellEvidence::Judgment => {
                            let policy = CellJudgmentPolicy {
                                identity: component.id(),
                                scope:    path
                                    .judgment_scope(component.tier(), rule.policy.input_scope),
                                family:   rule.policy.family,
                            };
                            judgments.cell(&mut ledger, source, policy, path.path)?
                        },
                    };
                    totals.record(&mut tally, &component, path, state, held);
                }
            }
            totals.finish_rule(tally, discoveries.len());
        }
        Ok(totals.finish())
    }
}

pub(crate) fn project_cells(
    connection: &Connection,
    synced_tip: &str,
    source: &mut FindingSource<'_>,
    native: &Catalog,
    pins: &RuleSnapshot,
    sites: &SiteMembership,
) -> Result<Vec<Cell>, CoverageError> {
    let catalog = CoverageCatalog::from_native(native);
    let inputs = CoverageInputs {
        catalog: &catalog,
        native,
        pins,
        sites,
    };
    let ledger = CoverageLedger::read(connection, synced_tip)?;
    project_with_lints(ledger, source, inputs, &LintInputs::default())
}

fn project_with_lints(
    ledger: CoverageLedger<'_>,
    source: &mut FindingSource<'_>,
    inputs: CoverageInputs<'_>,
    lint_inputs: &LintInputs,
) -> Result<Vec<Cell>, CoverageError> {
    let SelectionKeys::Keyed(keys) = summary::selection_inputs(&ledger, inputs, lint_inputs)?
    else {
        if !inputs.catalog.rules.is_empty() {
            Reuse::Cells.miss(Miss::Unkeyed);
        }
        return calculate_cells(ledger, source, inputs, lint_inputs, RuleFilter::All);
    };
    let CellSnapshot::Read {
        rows: mut saved,
        removed,
    } = source.rule_cells(&keys)
    else {
        if !keys.is_empty() {
            Reuse::Cells.miss(Miss::Unavailable);
        }
        return calculate_cells(ledger, source, inputs, lint_inputs, RuleFilter::All);
    };
    source.remove_cells(removed);
    let mut miss = None;
    let mut cells = Vec::new();
    for (rule, definition) in &inputs.catalog.rules {
        if definition.policy.tier == Tier::Unclassified {
            continue;
        }
        let request = serde_json::to_string(&SummaryRequest::Cells { rule })?;
        let stored = saved
            .remove(&request)
            .unwrap_or(CachedCells::Missing(Miss::NoEntry));
        let reason = match source.validate_cells(stored)? {
            CachedCells::Missing(reason) => reason,
            CachedCells::Found(row) => {
                let components: Vec<_> = CoverageComponent::for_rule(rule, definition).collect();
                if let Ok(group) = serde_json::from_slice::<Vec<Cell>>(&row.summary)
                    && group
                        .iter()
                        .all(|cell| components.iter().any(|part| part.id() == cell.rule))
                {
                    cells.extend(group);
                    continue;
                }
                Miss::InvalidData
            },
        };
        let _ = miss.get_or_insert(reason);
        let group = calculate_cells(
            CoverageLedger::read(ledger.connection, &ledger.sync.commit)?,
            source,
            inputs,
            lint_inputs,
            RuleFilter::Named(rule.clone()),
        )?;
        source.store_cells(&request, &keys[&request], serde_json::to_vec(&group)?);
        cells.extend(group);
    }
    if let Some(reason) = miss {
        Reuse::Cells.miss(reason);
    } else if !keys.is_empty() {
        Reuse::Cells.hit();
    }
    // An uncovered component can sort after the next base rule.
    cells.sort_unstable_by(|a, b| (&a.rule, &a.path).cmp(&(&b.rule, &b.path)));
    Ok(cells)
}

fn calculate_cells(
    ledger: CoverageLedger<'_>,
    source: &mut FindingSource<'_>,
    inputs: CoverageInputs<'_>,
    lint_inputs: &LintInputs,
    rule_filter: RuleFilter,
) -> Result<Vec<Cell>, CoverageError> {
    let filter = CoverageFilter {
        rule_filter,
        crate_filter: CrateFilter::WholeRepository,
        detail: ReplyDetail::WithCells,
    };
    Ok(
        match filter.report(ledger, source, inputs, lint_inputs)?.cells {
            CellProjection::IncludeCells(cells) => cells,
            CellProjection::CountsOnly => Vec::new(),
        },
    )
}

pub(crate) struct BaseJudgments<'a> {
    pub(crate) synced:  &'a str,
    pub(crate) base:    &'a str,
    pub(crate) catalog: &'a Catalog,
    pub(crate) pins:    &'a RuleSnapshot,
}

impl BaseJudgments<'_> {
    pub(crate) fn repeated<'a>(
        &self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        stale_cells: impl Iterator<Item = &'a Cell>,
    ) -> Result<HashSet<(&'a str, &'a str)>, CoverageError> {
        self.compare(connection, source, stale_cells, RepetitionTarget::Base)
    }

    pub(crate) fn changed_at_tip(
        &self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        cells: &[Cell],
        pushed: &str,
    ) -> Result<usize, CoverageError> {
        let tip = source.tip(pushed)?;
        self.compare(
            connection,
            source,
            cells.iter(),
            RepetitionTarget::ChangedAt {
                commit: pushed,
                tip:    &tip,
            },
        )
        .map(|changed| changed.len())
    }

    fn compare<'a>(
        &self,
        connection: &Connection,
        source: &mut FindingSource<'_>,
        stale_cells: impl Iterator<Item = &'a Cell>,
        target: RepetitionTarget<'_>,
    ) -> Result<HashSet<(&'a str, &'a str)>, CoverageError> {
        let mut ledger = CoverageLedger::read(connection, self.synced)?;
        let branch = ledger.sync.style_branch.clone();
        let merged = match &branch {
            StyleBranch::Saved(branch) => judgment::branch_commit(source, branch)?,
            StyleBranch::Unspecified => self.synced.to_owned(),
        };
        let tip = source.tip(self.base)?;
        let covered = CoveredTip {
            commit: self.base,
            tip:    &tip,
            branch: &branch,
        };
        let mut reader = JudgmentReader::new(covered, self.pins);
        let mut repeated = HashSet::new();
        for cell in stale_cells {
            let rule = self.catalog.rule(rule_snapshot::base_rule(&cell.rule))?;
            let path = CoveredPath {
                path:   &cell.path,
                member: &cell.member,
            };
            let policy = CellJudgmentPolicy {
                identity: &cell.rule,
                scope:    path.judgment_scope(cell.tier, rule.policy.input_scope),
                family:   cell.family,
            };
            let rows = ledger.judgments(&cell.rule, &cell.path)?;
            if reader.repeats_at_base(&rows, source, policy, &cell.path, &merged, target)? {
                let _ = repeated.insert((cell.rule.as_str(), cell.path.as_str()));
            }
        }
        Ok(repeated)
    }
}

fn read_text_argument(argument: Option<OsString>) -> Result<String, CoverageError> {
    argument
        .and_then(|argument| argument.into_string().ok())
        .filter(|argument| !argument.is_empty() && !argument.starts_with('-'))
        .ok_or(CoverageError::Usage)
}

fn read_cell_evidence<'a>(
    lint_coverage: &'a mut BTreeMap<LintTool, LintCoverage>,
    lint_inputs: &LintInputs,
    source: &mut FindingSource<'_>,
    connection: &Connection,
    entries: &TreeEntries,
    tree: &str,
    (identity, rule): (&str, &CoverageRule),
) -> Result<CellEvidence<'a>, CoverageError> {
    if rule.policy.tier != Tier::A {
        return Ok(CellEvidence::Judgment);
    }
    let Mechanism::Lint(tool) = rule.mechanism else {
        return Err(CoverageError::MissingMechanism(identity.to_owned()));
    };
    let lint = match lint_coverage.entry(tool) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            let digest = lint::digest_with_inputs(source, entries, tool, lint_inputs)?;
            entry.insert(LintCoverage::read(connection, tool, tree, &digest)?)
        },
    };
    Ok(CellEvidence::Lint(lint))
}

fn lint_cell(
    coverage: &LintCoverage,
    path: &str,
    identity: &str,
    rules: &RuleSnapshot,
) -> Result<CellState, CoverageError> {
    Ok(match coverage {
        LintCoverage::NeverRun => CellState::Open,
        LintCoverage::Passed { diagnostics, pins }
            if diagnostics.get(path).copied().unwrap_or_default() == 0 =>
        {
            if let Some(pin) = pins.get(identity).filter(|pin| !pin.is_empty())
                && matches!(
                    rules.compares_pins(identity, "", pin)?,
                    PinComparison::Matches
                )
            {
                CellState::Current
            } else {
                CellState::Stale
            }
        },
        LintCoverage::Passed { .. } | LintCoverage::Stale => CellState::Stale,
    })
}

pub(crate) fn run(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match CoverageRequest::parse(arguments).and_then(CoverageRequest::answer) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "cargo-style: {}",
                crate::error_chain(&error).replace(['\r', '\n'], " ")
            );
            ExitCode::FAILURE
        },
    }
}
pub(crate) use self::superseding::NewerJudgment;
pub(crate) use self::superseding::SupersedingJudgment;
pub(crate) use self::superseding::SupersedingJudgments;

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;

    use super::Catalog;
    use super::CoverageCatalog;
    use super::CoverageFilter;
    use super::CrateFilter;
    use super::ReplyDetail;
    use super::RuleFilter;
    use crate::test_process;

    #[test]
    fn a_named_rule_without_a_tier_selects_nothing() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-coverage-filter-");
        let checkout = directory.path();
        let global = checkout.join("global");
        fs::create_dir_all(checkout.join("docs/style"))?;
        fs::create_dir_all(global.join("rust"))?;
        fs::write(global.join("rust/names.md"), "# Names\n")?;
        let native = Catalog::read_at(&global, Some(checkout))?;
        let catalog = CoverageCatalog::from_native(&native);
        let filter = |rule: &str| CoverageFilter {
            rule_filter:  RuleFilter::Named(rule.to_owned()),
            crate_filter: CrateFilter::WholeRepository,
            detail:       ReplyDetail::CountsOnly,
        };
        let rule = "global:rust/names.md";
        assert!(filter(rule).selected_rules(&catalog, &native)?.is_empty());
        let part = filter(&format!("{rule}#uncovered"));
        assert!(part.selected_rules(&catalog, &native).is_err());
        Ok(())
    }
}
