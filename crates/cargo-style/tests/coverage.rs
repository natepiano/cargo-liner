//! Compare coverage with the Python ledger on private Git and SQLite fixtures.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "support/cell_summary.rs"]
mod cell_summary;
#[path = "../src/child_wait.rs"]
mod child_wait;
#[path = "support/fixed.rs"]
mod fixed;
#[path = "support/search.rs"]
mod search;
#[path = "../src/state_directory.rs"]
mod state_directory;
#[path = "../src/test_process.rs"]
#[expect(dead_code, reason = "This test uses only part of the process runner.")]
mod test_process;
#[path = "support/test_result.rs"]
mod test_result;
#[path = "support/wal.rs"]
mod wal;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::process::Output;
use std::time::Duration;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use cell_summary::clear_summaries;
use cell_summary::drop_ledger_revision;
use cell_summary::set_commits;
use cell_summary::set_ledger_revision;
use cell_summary::set_summaries;
use cell_summary::stored_summaries;
use fixed::Fixture;
use rayon::ThreadBuilder;
use rayon::ThreadPoolBuilder;
use rayon::prelude::IntoParallelRefIterator as _;
use rayon::prelude::ParallelIterator as _;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use state_directory::STATE_DIRECTORY;
use test_process::git_command;
use test_process::output;
use test_process::output_within;
use test_process::private_directory;
use test_result::TestResult;
use wal::read_wal;

const CASE_WORKERS: usize = 4;
const CARGO_STYLE_CASE_DEADLINE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
enum CoverageFixture {
    Judgments,
    Membership,
    Refresh,
}

impl CoverageFixture {
    const fn name(self) -> &'static str {
        match self {
            Self::Judgments => "judgments",
            Self::Membership => "membership",
            Self::Refresh => "refresh",
        }
    }

    fn saved_cases(self) -> TestResult<Vec<CoverageCase>> {
        let saved = match self {
            Self::Judgments => include_str!("fixed/coverage/judgments.json"),
            Self::Membership => include_str!("fixed/coverage/membership.json"),
            Self::Refresh => include_str!("fixed/coverage/refresh.json"),
        };
        Ok(serde_json::from_str(saved)?)
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OracleCommand {
    #[default]
    Coverage,
    Sites,
}

#[derive(Deserialize)]
struct CoverageCase {
    name:    String,
    ledger:  String,
    rules:   String,
    flags:   Vec<String>,
    #[serde(default)]
    command: OracleCommand,
    result:  ExpectedCoverage,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ExpectedCoverage {
    Reply { body: Value },
    Refused { diagnostic: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoverageGroup {
    Projections,
    RuleRequests,
    LegacyRules,
    Refusals,
    WholeTierB,
    OtherMembership,
    AlphaCrate,
    PartialAndUnclassified,
    Generators,
    UnsupportedGenerators,
    Components,
    OtherRefreshInputs,
    RefreshFiles,
}

impl CoverageGroup {
    const fn fixture(self) -> CoverageFixture {
        match self {
            Self::Projections | Self::RuleRequests | Self::LegacyRules | Self::Refusals => {
                CoverageFixture::Judgments
            },
            Self::WholeTierB
            | Self::OtherMembership
            | Self::AlphaCrate
            | Self::PartialAndUnclassified => CoverageFixture::Membership,
            Self::Generators
            | Self::UnsupportedGenerators
            | Self::RefreshFiles
            | Self::Components
            | Self::OtherRefreshInputs => CoverageFixture::Refresh,
        }
    }
}

impl CoverageCase {
    fn group(&self, fixture: CoverageFixture) -> TestResult<CoverageGroup> {
        let group = match self.name.as_str() {
            "repository coverage"
            | "schema 47 coverage"
            | "crate coverage"
            | "counts without the cell projection" => CoverageGroup::Projections,
            "tier A rule request" | "tier C rule request" => CoverageGroup::RuleRequests,
            "complete empty legacy markers yield zero B cells"
            | "legacy WAL supplies an ignored Rust path"
            | "legacy D path that equals its crate uses crate scope"
            | "stale marker pin refreshes membership"
            | "candidate cache forces refresh" => CoverageGroup::LegacyRules,
            "malformed judgment history"
            | "failed Git read after a resolved commit"
            | "removal row at a missing commit"
            | "unknown rule" => CoverageGroup::Refusals,
            "whole tier B deduplicates multiple sites in one file"
            | "whole tier B has zero cells outside its membership"
            | "whole tier B includes a site at the earlier tip"
            | "fresh symlinked B rule repeats the listed rule key"
            | "symlinked B rule repeats the cell and count row" => CoverageGroup::WholeTierB,
            "tier D joins Rust and Markdown paths and compares their scopes"
            | "tier D without candidates covers Rust paths"
            | "manifest tier D includes the root and a crate without Rust files"
            | "all five tiers with a nested crate filter"
            | "old candidate cache without generators or markers does not read the missing blob" => {
                CoverageGroup::OtherMembership
            },
            "member prefilter uses the non-Rust paths of sibling generators"
            | "member generator excludes ignored and outside paths"
            | "explicit uncovered projects and counts only C cells"
            | "the separate checkout controls membership and pin" => CoverageGroup::AlphaCrate,
            "partial B projects both components and folds counts"
            | "known unclassified rule has no cells or count row"
            | "unclassified field_affixes has empty coverage"
            | "partial B counts without the cell projection" => {
                CoverageGroup::PartialAndUnclassified
            },
            "unsupported generator refuses local:docs/style/names.md"
            | "unsupported generator refuses whole coverage"
            | "direct sites lists the requested generator despite an unsupported sibling"
            | "direct sites keeps a typed unsupported generator" => {
                CoverageGroup::UnsupportedGenerators
            },
            "invalid regex generator refuses local:docs/style/names.md"
            | "invalid regex generator refuses whole coverage"
            | "invalid sibling prefilter refuses local:docs/style/names.md"
            | "invalid sibling prefilter refuses whole coverage" => CoverageGroup::Generators,
            "TOML 1.1 root manifest fails before selected coverage"
            | "TOML 1.1 member manifest fails before selected coverage"
            | "TOML 1.1 ignore file fails before selected coverage"
            | "coverage refuses a non-UTF-8 comment in rustfmt.toml"
            | "sites refuses a non-UTF-8 comment in rustfmt.toml"
            | "unreadable source refuses local:docs/style/names.md"
            | "unreadable source refuses whole coverage" => CoverageGroup::RefreshFiles,
            "TOML 1.1 member manifest in the rule checkout fails with a valid synced manifest"
            | "coverage ignore class matches a literal hyphen after a removed range"
            | "sites follows a replace ref and removes the changed affix site"
            | "coverage follows a replace ref and removes the changed affix cell"
            | "coverage reports no synced tip when the sync row is missing" => {
                CoverageGroup::OtherRefreshInputs
            },
            "invalid component sites-b#uncovered"
            | "invalid component alpha/prefilter#uncovered"
            | "invalid component sites-d#uncovered"
            | "invalid component absent#uncovered" => CoverageGroup::Components,
            _ => return Err(format!("ungrouped coverage case: {}", self.name).into()),
        };
        if group.fixture() != fixture {
            return Err(format!("wrong fixture for coverage case: {}", self.name).into());
        }
        Ok(group)
    }
}

#[test]
fn coverage_matches_python_for_judgment_projections() -> TestResult<()> {
    check_group(CoverageGroup::Projections)
}

#[test]
fn coverage_matches_python_for_legacy_rule_judgments() -> TestResult<()> {
    check_group(CoverageGroup::LegacyRules)
}

#[test]
fn coverage_matches_python_for_tier_a_and_c_judgments() -> TestResult<()> {
    check_group(CoverageGroup::RuleRequests)
}

#[test]
fn coverage_matches_python_for_judgment_refusals() -> TestResult<()> {
    check_group(CoverageGroup::Refusals)
}

#[test]
fn coverage_whole_tier_b_membership_matches_python() -> TestResult<()> {
    check_group(CoverageGroup::WholeTierB)
}

#[test]
fn coverage_other_membership_matches_python() -> TestResult<()> {
    check_group(CoverageGroup::OtherMembership)
}

#[test]
fn coverage_membership_for_the_alpha_crate_matches_python() -> TestResult<()> {
    check_group(CoverageGroup::AlphaCrate)
}

#[test]
fn coverage_partial_and_unclassified_membership_matches_python() -> TestResult<()> {
    check_group(CoverageGroup::PartialAndUnclassified)
}

#[test]
fn coverage_and_sites_match_python_for_unsupported_generators() -> TestResult<()> {
    check_group(CoverageGroup::UnsupportedGenerators)
}

#[test]
fn coverage_refresh_with_invalid_generators_matches_python() -> TestResult<()> {
    check_group(CoverageGroup::Generators)
}

#[test]
fn coverage_refresh_with_invalid_components_matches_python() -> TestResult<()> {
    check_group(CoverageGroup::Components)
}

#[test]
fn coverage_and_sites_match_python_for_invalid_synced_files() -> TestResult<()> {
    check_group(CoverageGroup::RefreshFiles)
}

#[test]
fn coverage_other_refresh_inputs_matches_python() -> TestResult<()> {
    check_group(CoverageGroup::OtherRefreshInputs)
}

fn check_group(group: CoverageGroup) -> TestResult<()> {
    let directory = private_directory("cargo-style-coverage-");
    let fixture = group.fixture();
    let saved = fixture.saved_cases()?;
    let mut names = Vec::new();
    for case in &saved {
        if case.group(fixture)? == group {
            names.push(case.name.as_str());
        }
    }
    if names.is_empty() {
        return Err(format!("no saved cases for {group:?}").into());
    }
    let cases = oracle_cases(directory.path(), fixture, &names)?;
    assert_eq!(cases.len(), names.len(), "case count for {group:?}");
    check_cases(&cases, |case| {
        let state = private_directory("cargo-style-coverage-state-");
        compare_case(directory.path(), state.path(), case)
    })
}

fn check_cases(
    cases: &[CoverageCase],
    check: impl Fn(&CoverageCase) -> TestResult<()> + Sync,
) -> TestResult<()> {
    ThreadPoolBuilder::new()
        .num_threads(CASE_WORKERS)
        .build_scoped(ThreadBuilder::run, |workers| {
            workers.install(|| {
                cases.par_iter().try_for_each(|case| {
                    check(case).map_err(|error| format!("{}: {error}", case.name))
                })
            })
        })??;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SummaryGroup {
    LegacyMarkers,
    SchemaAndRules,
    OtherRequests,
}

impl CoverageCase {
    // Each group starts with a projection that fills membership_summaries.
    fn summary_group(&self) -> SummaryGroup {
        match self.name.as_str() {
            "repository coverage"
            | "complete empty legacy markers yield zero B cells"
            | "legacy WAL supplies an ignored Rust path"
            | "legacy D path that equals its crate uses crate scope" => SummaryGroup::LegacyMarkers,
            "schema 47 coverage" | "tier A rule request" | "tier C rule request" => {
                SummaryGroup::SchemaAndRules
            },
            _ => SummaryGroup::OtherRequests,
        }
    }
}

#[test]
fn coverage_summaries_for_legacy_markers() -> TestResult<()> {
    check_stored_replies(SummaryGroup::LegacyMarkers)
}

#[test]
fn coverage_summaries_for_schema_and_rule_requests() -> TestResult<()> {
    check_stored_replies(SummaryGroup::SchemaAndRules)
}

#[test]
fn coverage_summaries_for_other_requests() -> TestResult<()> {
    check_stored_replies(SummaryGroup::OtherRequests)
}

/// Coverage serves a stored reply on a hit and replaces it after damage or an input change.
/// A ledger without `ledger_revision` stores no reply.
fn check_stored_replies(group: SummaryGroup) -> TestResult<()> {
    let fixture = private_directory("cargo-style-coverage-summary-");
    let root = fixture.path();
    fs::create_dir(root.join("home"))?;
    let cases = CoverageFixture::Judgments.saved_cases()?;
    let names: Vec<_> = cases
        .iter()
        .filter(|case| matches!(case.result, ExpectedCoverage::Reply { .. }))
        .filter(|case| case.summary_group() == group)
        .map(|case| case.name.as_str())
        .collect();
    if names.is_empty() {
        return Err(format!("no saved coverage replies for {group:?}").into());
    }
    let mut replies = oracle_cases(root, CoverageFixture::Judgments, &names)?;
    assert!(!replies.is_empty(), "the oracle returned no coverage reply");
    assert_eq!(replies.len(), names.len());
    // SQLite applies the legacy WAL when drop_ledger_revision closes the last connection.
    let ledgers: BTreeSet<_> = replies.iter().map(|case| root.join(&case.ledger)).collect();
    for ledger in ledgers {
        drop_ledger_revision(&ledger)?;
    }
    for (index, case) in replies.iter_mut().enumerate() {
        let ledger = root.join(&case.ledger);
        case.ledger = format!("summary-{index}.sqlite");
        let _ = fs::copy(ledger, root.join(&case.ledger))?;
    }

    // The first request fills the fact database without a cell summary.
    let first = &replies[0];
    let seed = root.join("seed");
    check_without_revision(root, &seed, first)?;
    let database = seed.join("repo").join(FACT_DATABASE_NAME);
    let seed_memberships = memberships(&database)?;
    assert!(
        !seed_memberships.is_empty(),
        "the seed stored no membership"
    );
    let facts = fs::read(database)?;
    check_cases(&replies, |case| {
        let state = private_directory("cargo-style-coverage-summary-state-");
        let repo = state.path().join("repo");
        fs::create_dir(&repo)?;
        let database = repo.join(FACT_DATABASE_NAME);
        fs::write(&database, &facts)?;
        if case.ledger != first.ledger {
            check_without_revision(root, state.path(), case)?;
        }
        check_summary(root, state.path(), case)?;
        assert!(
            seed_memberships.is_subset(&memberships(&database)?),
            "{}: the case changed or removed seed membership",
            case.name
        );
        Ok(())
    })
}

fn memberships(database: &Path) -> TestResult<BTreeSet<(String, String, String)>> {
    let connection = Connection::open(database)?;
    let mut statement = connection
        .prepare("SELECT summary_key, program_version, membership FROM membership_summaries")?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn check_without_revision(root: &Path, state: &Path, case: &CoverageCase) -> TestResult<()> {
    compare_case(root, state, case)?;
    let database = state.join("repo").join(FACT_DATABASE_NAME);
    assert!(
        stored_summaries(&database)?.is_empty(),
        "{}: a ledger without ledger_revision stored a summary",
        case.name
    );
    Ok(())
}

fn check_summary(root: &Path, state: &Path, case: &CoverageCase) -> TestResult<()> {
    let ledger = root.join(&case.ledger);
    let database = state.join("repo").join(FACT_DATABASE_NAME);
    set_ledger_revision(&ledger, 1)?;
    clear_summaries(&database)?;
    compare_case(root, state, case)?;
    let filled = stored_summaries(&database)?;
    assert!(
        !filled.is_empty(),
        "{}: the cold run stored no summary",
        case.name
    );
    compare_case(root, state, case)?;
    assert_eq!(
        stored_summaries(&database)?,
        filled,
        "{}: a hit changed the stored summary",
        case.name
    );

    // The planted reply proves that a hit skips the computation.
    set_summaries(&database, br#"{"planted":true}"#)?;
    let output = run_case(root, state, case)?;
    assert!(output.status.success(), "{}: planted reply", case.name);
    let served: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        served,
        json!({"planted": true}),
        "{}: the planted reply was not served",
        case.name
    );

    // HEAD resolves now, so an unresolved HEAD in the stored commits makes the reply stale.
    set_commits(&database, r#"{"HEAD":"Unresolved"}"#)?;
    compare_case(root, state, case)?;
    assert_eq!(
        stored_summaries(&database)?,
        filled,
        "{}: a stale reply was not replaced",
        case.name
    );

    // Coverage must compute and store a new reply after damage.
    set_summaries(&database, b"not a reply")?;
    compare_case(root, state, case)?;
    assert_eq!(
        stored_summaries(&database)?,
        filled,
        "{}: a damaged reply was not replaced",
        case.name
    );

    // A ledger write changes the revision, so the stored key no longer matches.
    set_ledger_revision(&ledger, 2)?;
    compare_case(root, state, case)?;
    let rekeyed = stored_summaries(&database)?;
    assert_eq!(rekeyed.len(), filled.len(), "{}", case.name);
    for (after, before) in rekeyed.iter().zip(&filled) {
        assert_eq!(after.request, before.request, "{}", case.name);
        assert_ne!(
            after.key, before.key,
            "{}: the revision is not in the key",
            case.name
        );
        assert_eq!(after.summary, before.summary, "{}", case.name);
    }
    Ok(())
}

#[test]
fn code_identity_checks_blob_availability() -> TestResult<()> {
    check_comparison_blob_availability(ComparisonCache::CodeIdentity)
}

#[test]
fn cell_summary_checks_historical_blob_availability() -> TestResult<()> {
    check_comparison_blob_availability(ComparisonCache::CellSummary)
}

#[derive(Clone, Copy)]
enum ComparisonCache {
    CodeIdentity,
    CellSummary,
}

fn check_comparison_blob_availability(cache: ComparisonCache) -> TestResult<()> {
    let fixture = private_directory("cargo-style-identity-availability-");
    let root = fixture.path();
    fs::create_dir(root.join("home"))?;
    let case = repository_coverage_case(root)?;
    let ledger = root.join(&case.ledger);
    let state = root.join("state");
    compare_case(root, &state, &case)?;

    let repo = root.join("repo");
    let (judged, blob, tip) = comparison_history(&repo)?;
    let path = "crates/alpha/src/comment.rs";
    {
        let connection = Connection::open(&ledger)?;
        let synced = connection.execute("UPDATE sync SET tip = ?1", [&tip])?;
        assert_eq!(synced, 1);
        let judgment = connection.execute(
            r#"UPDATE judgments SET "commit" = ?1, input_fingerprint = ?2
               WHERE rule = 'local:docs/style/modules.md' AND path = ?3"#,
            [judged.as_str(), blob.as_str(), path],
        )?;
        assert_eq!(judgment, 1);
    }
    match cache {
        ComparisonCache::CodeIdentity => drop_ledger_revision(&ledger)?,
        ComparisonCache::CellSummary => set_ledger_revision(&ledger, 1)?,
    }
    let seeded = run_case(root, &state, &case)?;
    assert!(
        seeded.status.success(),
        "{}",
        String::from_utf8_lossy(&seeded.stderr)
    );
    let database = state.join("repo").join(FACT_DATABASE_NAME);
    if matches!(cache, ComparisonCache::CellSummary) {
        let summaries = stored_summaries(&database)?;
        assert_eq!(summaries.len(), 1);
        let reads: Value = serde_json::from_str(&summaries[0].commits)?;
        let blobs = reads["comparison_blobs"]
            .as_array()
            .ok_or("no comparison blobs")?;
        assert!(blobs.contains(&json!(blob)), "{reads}");
    }
    let stored: String = Connection::open(&database)?.query_row(
        "SELECT identity FROM blob_code_identities WHERE blob_id = ?1",
        [&blob],
        |row| row.get(0),
    )?;
    let (prefix, suffix) = blob.split_at(2);
    fs::remove_file(repo.join(".git/objects").join(prefix).join(suffix))?;
    let (warm, fresh) = warm_and_fresh(root, &state, &case)?;
    assert!(!fresh.status.success());
    let diagnostic = String::from_utf8(fresh.stderr)?;
    assert_eq!(
        diagnostic,
        format!("cargo-style: cannot find source blob {blob}\n")
    );
    assert_eq!(warm.status, fresh.status);
    assert_eq!(warm.stdout, fresh.stdout);
    assert_eq!(warm.stderr, diagnostic.as_bytes());
    let retained: String = Connection::open(database)?.query_row(
        "SELECT identity FROM blob_code_identities WHERE blob_id = ?1",
        [&blob],
        |row| row.get(0),
    )?;
    assert_eq!(retained, stored);
    Ok(())
}

/// Give the judgment a blob that the current tree no longer contains.
fn comparison_history(repo: &Path) -> TestResult<(String, String, String)> {
    let relative = "crates/alpha/src/comment.rs";
    let path = repo.join(relative);
    let text = fs::read_to_string(&path)?;
    fs::write(&path, format!("// At the judgment.\n{text}"))?;
    let _ = coverage_git(repo, &["add", "--", relative])?;
    let _ = coverage_git(repo, &["commit", "-qm", "Add the historical comment"])?;
    fs::write(path, format!("// At the synced tip.\n{text}"))?;
    let _ = coverage_git(repo, &["commit", "-qam", "Change only the comment"])?;
    // The second commit has one parent. Resolve all three objects in one Git process.
    let objects = coverage_git(
        repo,
        &["rev-parse", "HEAD^", &format!("HEAD^:{relative}"), "HEAD"],
    )?;
    let ids: Vec<_> = objects.lines().collect();
    let [judged, blob, tip] = ids.as_slice() else {
        return Err(format!("unexpected rev-parse output: {objects}").into());
    };
    Ok(((*judged).to_owned(), (*blob).to_owned(), (*tip).to_owned()))
}

#[test]
fn cell_summary_tracks_only_its_commit_reads() -> TestResult<()> {
    let fixture = private_directory("cargo-style-cell-commits-");
    let root = fixture.path();
    fs::create_dir(root.join("home"))?;
    let case = repository_coverage_case(root)?;
    set_ledger_revision(&root.join(&case.ledger), 1)?;
    let state = root.join("state");
    compare_case(root, &state, &case)?;

    let database_path = state.join("repo").join(FACT_DATABASE_NAME);
    let before = stored_summaries(&database_path)?;
    assert_eq!(before.len(), 1);
    let reads: Value = serde_json::from_str(&before[0].commits)?;
    let reference = "refs/heads/style/main";
    let (revision, resolved) = reads["commits"]
        .as_object()
        .ok_or("no recorded commits")?
        .iter()
        .find(|(name, _)| name.as_str() == reference || name.as_str() == "style/main")
        .ok_or("coverage did not read the style branch")?;
    let old = resolved["Resolved"]
        .as_str()
        .ok_or("the style branch did not resolve")?;
    let repo = root.join("repo");
    let moved = coverage_git(
        &repo,
        &[
            "commit-tree",
            &format!("{old}^{{tree}}"),
            "-p",
            old,
            "-m",
            "Move a fixture branch",
        ],
    )?;
    let _ = coverage_git(&repo, &["update-ref", "refs/heads/unrelated", old])?;
    let _ = coverage_git(&repo, &["update-ref", "refs/heads/unrelated", &moved])?;
    Connection::open(&database_path)?.execute_batch(
        "CREATE TABLE summary_replacements (request TEXT);
         CREATE TRIGGER count_cell_replacements AFTER INSERT ON cell_summaries
         BEGIN INSERT INTO summary_replacements VALUES (NEW.request); END;",
    )?;
    let (warm, fresh) = warm_and_fresh(root, &state, &case)?;
    assert_eq!(warm.status, fresh.status);
    assert_eq!(warm.stdout, fresh.stdout);
    assert_eq!(warm.stderr, fresh.stderr);
    assert_eq!(stored_summaries(&database_path)?, before);
    let writes: i64 = Connection::open(&database_path)?.query_row(
        "SELECT count(*) FROM summary_replacements",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(writes, 0);

    let _ = coverage_git(&repo, &["update-ref", reference, &moved])?;
    let (warm, fresh) = warm_and_fresh(root, &state, &case)?;
    assert_eq!(warm.status, fresh.status);
    assert_eq!(warm.stdout, fresh.stdout);
    assert_eq!(warm.stderr, fresh.stderr);
    let after = stored_summaries(&database_path)?;
    assert_eq!(after.len(), 1);
    let reads: Value = serde_json::from_str(&after[0].commits)?;
    assert_eq!(reads["commits"][revision], json!({"Resolved": moved}));
    let writes: i64 = Connection::open(&database_path)?.query_row(
        "SELECT count(*) FROM summary_replacements",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(writes, 1);
    Ok(())
}

fn warm_and_fresh(root: &Path, state: &Path, case: &CoverageCase) -> TestResult<(Output, Output)> {
    let fresh_store = private_directory("cargo-style-fresh-coverage-");
    let (fresh, warm) = std::thread::scope(|scope| {
        let fresh = scope
            .spawn(|| run_case(root, fresh_store.path(), case).map_err(|error| error.to_string()));
        let warm = run_case(root, state, case);
        (fresh.join(), warm)
    });
    let fresh = fresh.unwrap_or_else(|_| Err("thread failed".into()));
    match (warm, fresh) {
        (Ok(warm), Ok(fresh)) => Ok((warm, fresh)),
        (Err(warm), Err(fresh)) => {
            Err(format!("warm coverage: {warm}\nfresh coverage: {fresh}").into())
        },
        (Err(error), _) => Err(format!("warm coverage: {error}").into()),
        (_, Err(error)) => Err(format!("fresh coverage: {error}").into()),
    }
}

fn repository_coverage_case(root: &Path) -> TestResult<CoverageCase> {
    let name = "repository coverage";
    oracle_cases(root, CoverageFixture::Judgments, &[name])?
        .into_iter()
        .find(|case| case.name == name)
        .ok_or_else(|| "no repository coverage case".into())
}

fn coverage_git(repo: &Path, arguments: &[&str]) -> TestResult<String> {
    let output = output(git_command().arg("-C").arg(repo).args(arguments))?;
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn oracle_cases(
    root: &Path,
    fixture: CoverageFixture,
    names: &[&str],
) -> TestResult<Vec<CoverageCase>> {
    let name = fixture.name();
    let selection = Fixture {
        group: &format!("coverage/{name}"),
        names,
    };
    let output = output(&mut fixed::command(root, selection)?)?;
    assert!(
        output.status.success(),
        "Python coverage oracle ({name}): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn compare_case(root: &Path, state: &Path, case: &CoverageCase) -> TestResult<()> {
    let output = run_case(root, state, case)?;
    let diagnostic = String::from_utf8(output.stderr)?;
    match &case.result {
        ExpectedCoverage::Reply { body } => {
            assert!(
                output.status.success(),
                "{}: the command did not return an answer: {diagnostic}",
                case.name
            );
            assert!(diagnostic.is_empty(), "{}: {diagnostic}", case.name);
            let reply: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(&reply, body, "{}", case.name);
        },
        ExpectedCoverage::Refused {
            diagnostic: expected,
        } => {
            assert!(!output.status.success(), "{} gave a reply", case.name);
            assert!(output.stdout.is_empty(), "{}", case.name);
            assert!(diagnostic.contains(expected), "{}: {diagnostic}", case.name);
        },
    }
    Ok(())
}

/// Run one case with the reader state in `state`, and prove that the ledger did not change.
fn run_case(root: &Path, state: &Path, case: &CoverageCase) -> TestResult<Output> {
    let ledger = root.join(&case.ledger);
    let before = fs::read(&ledger)?;
    let wal_before = read_wal(&ledger)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .env("PATH", search::path()?)
        .env("HOME", root.join("home"))
        .env_remove("CONF_DIR")
        .env("TMPDIR", root.join("temp"))
        .env(STATE_DIRECTORY, state)
        .env_remove(PARSE_COUNT_ENV)
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("RIPGREP_CONFIG_PATH", "/dev/null")
        .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg(match case.command {
            OracleCommand::Coverage => "coverage",
            OracleCommand::Sites => "sites",
        })
        .arg("--repo")
        .arg(root.join("repo"))
        .arg("--ledger")
        .arg(&ledger);
    if matches!(case.command, OracleCommand::Coverage) {
        command.arg("--rules").arg(root.join(&case.rules));
    }
    let output = output_within(command.args(&case.flags), CARGO_STYLE_CASE_DEADLINE)?;
    assert_eq!(
        fs::read(&ledger)?,
        before,
        "{} changed the ledger",
        case.name
    );
    assert_eq!(
        read_wal(&ledger)?,
        wal_before,
        "{} changed the WAL",
        case.name
    );
    Ok(output)
}
