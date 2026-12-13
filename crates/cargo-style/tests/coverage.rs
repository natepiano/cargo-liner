//! Compare coverage with the Python ledger on private Git and SQLite fixtures.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "support/cell_summary.rs"]
mod cell_summary;
#[path = "support/parity_checkout.rs"]
mod parity_checkout;
#[path = "../src/state_directory.rs"]
mod state_directory;
#[path = "support/wal.rs"]
mod wal;

use std::fs;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_git_command;
use cargo_berth_test_support::fixture_output_with_deadline;
use cargo_berth_test_support::fixture_tempdir;
use cell_summary::clear_summaries;
use cell_summary::drop_ledger_revision;
use cell_summary::set_commits;
use cell_summary::set_ledger_revision;
use cell_summary::set_summaries;
use cell_summary::stored_summaries;
use parity_checkout::ParityCheckout;
use parity_checkout::ParityPython;
use parity_checkout::parity_checkout;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use state_directory::STATE_DIRECTORY;
use wal::read_wal;

const CARGO_STYLE_CASE_DEADLINE: Duration = Duration::from_secs(30);
const ORACLE: &str = include_str!("coverage/oracle.py");

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy)]
enum CoverageGroup {
    Judgments,
    Membership,
    Refresh,
}

impl CoverageGroup {
    const fn name(self) -> &'static str {
        match self {
            Self::Judgments => "judgments",
            Self::Membership => "membership",
            Self::Refresh => "refresh",
        }
    }

    const fn snapshot(self) -> &'static [u8] {
        match self {
            Self::Judgments => include_bytes!("coverage/judgments.json.gz"),
            Self::Membership => include_bytes!("coverage/membership.json.gz"),
            Self::Refresh => include_bytes!("coverage/refresh.json.gz"),
        }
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

#[test]
fn coverage_matches_python_cells_and_rule_counts() -> TestResult<()> {
    compare_group(CoverageGroup::Judgments)
}

#[test]
fn coverage_membership_matches_python() -> TestResult<()> {
    compare_group(CoverageGroup::Membership)
}

#[test]
fn coverage_refresh_matches_python() -> TestResult<()> { compare_group(CoverageGroup::Refresh) }

fn compare_group(group: CoverageGroup) -> TestResult<()> {
    let ParityCheckout::Enabled(checkout) = parity_checkout()? else {
        return Ok(());
    };
    let fixture = fixture_tempdir("cargo-style-coverage-");
    let home = fixture.path().join("home");
    fs::create_dir(&home)?;
    let cases = oracle_cases(&checkout, fixture.path(), group)?;
    for case in cases {
        let state = fixture_tempdir("cargo-style-coverage-state-");
        compare_case(fixture.path(), state.path(), &case)?;
    }
    Ok(())
}

/// A stored reply is served on a hit and replaced when it is damaged or an input changes. A
/// ledger without `ledger_revision` stores no reply.
#[test]
fn coverage_summaries_serve_and_replace_stored_replies() -> TestResult<()> {
    let ParityCheckout::Enabled(checkout) = parity_checkout()? else {
        return Ok(());
    };
    let fixture = fixture_tempdir("cargo-style-coverage-summary-");
    let root = fixture.path();
    fs::create_dir(root.join("home"))?;
    let state = root.join("state");
    let database = state.join("repo").join(FACT_DATABASE_NAME);
    let cases = oracle_cases(&checkout, root, CoverageGroup::Judgments)?;
    let replies: Vec<&CoverageCase> = cases
        .iter()
        .filter(|case| matches!(case.result, ExpectedCoverage::Reply { .. }))
        .collect();
    assert!(!replies.is_empty(), "the oracle returned no coverage reply");
    for case in &replies {
        drop_ledger_revision(&root.join(&case.ledger))?;
    }
    for case in &replies {
        compare_case(root, &state, case)?;
    }
    assert!(
        stored_summaries(&database)?.is_empty(),
        "a ledger without ledger_revision stored a summary"
    );

    for case in &replies {
        let ledger = root.join(&case.ledger);
        set_ledger_revision(&ledger, 1)?;
        clear_summaries(&database)?;
        compare_case(root, &state, case)?;
        let filled = stored_summaries(&database)?;
        assert!(
            !filled.is_empty(),
            "{}: the cold run stored no summary",
            case.name
        );
        compare_case(root, &state, case)?;
        assert_eq!(
            stored_summaries(&database)?,
            filled,
            "{}: a hit changed the stored summary",
            case.name
        );

        // A planted reply is served as stored, so a hit computes nothing.
        set_summaries(&database, br#"{"planted":true}"#)?;
        let output = run_case(root, &state, case)?;
        assert!(output.status.success(), "{}: planted reply", case.name);
        let served: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(
            served,
            json!({"planted": true}),
            "{}: the planted reply was not served",
            case.name
        );

        // A revision that resolves now and did not at the store makes the reply stale.
        set_commits(&database, r#"{"HEAD":"Unresolved"}"#)?;
        compare_case(root, &state, case)?;
        assert_eq!(
            stored_summaries(&database)?,
            filled,
            "{}: a stale reply was not replaced",
            case.name
        );

        // A damaged reply is computed fresh and replaced.
        set_summaries(&database, b"not a reply")?;
        compare_case(root, &state, case)?;
        assert_eq!(
            stored_summaries(&database)?,
            filled,
            "{}: a damaged reply was not replaced",
            case.name
        );

        // A ledger write changes the revision, so the stored key no longer matches.
        set_ledger_revision(&ledger, 2)?;
        compare_case(root, &state, case)?;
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
        set_ledger_revision(&ledger, 1)?;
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
    let ParityCheckout::Enabled(checkout) = parity_checkout()? else {
        return Ok(());
    };
    let fixture = fixture_tempdir("cargo-style-identity-availability-");
    let root = fixture.path();
    fs::create_dir(root.join("home"))?;
    let case = repository_coverage_case(&checkout, root)?;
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
    let warm = run_case(root, &state, &case)?;
    let fresh_store = fixture_tempdir("cargo-style-fresh-coverage-");
    let fresh = run_case(root, fresh_store.path(), &case)?;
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
    let judged = coverage_git(repo, &["rev-parse", "HEAD"])?;
    let blob = coverage_git(repo, &["rev-parse", &format!("HEAD:{relative}")])?;
    fs::write(path, format!("// At the synced tip.\n{text}"))?;
    let _ = coverage_git(repo, &["commit", "-qam", "Change only the comment"])?;
    let tip = coverage_git(repo, &["rev-parse", "HEAD"])?;
    Ok((judged, blob, tip))
}

#[test]
fn cell_summary_tracks_only_its_commit_reads() -> TestResult<()> {
    let ParityCheckout::Enabled(checkout) = parity_checkout()? else {
        return Ok(());
    };
    let fixture = fixture_tempdir("cargo-style-cell-commits-");
    let root = fixture.path();
    fs::create_dir(root.join("home"))?;
    let case = repository_coverage_case(&checkout, root)?;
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
    let fresh_store = fixture_tempdir("cargo-style-fresh-coverage-");
    let warm = run_case(root, &state, &case)?;
    let fresh = run_case(root, fresh_store.path(), &case)?;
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
    let fresh_store = fixture_tempdir("cargo-style-fresh-coverage-");
    let warm = run_case(root, &state, &case)?;
    let fresh = run_case(root, fresh_store.path(), &case)?;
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

fn repository_coverage_case(checkout: &ParityPython, root: &Path) -> TestResult<CoverageCase> {
    oracle_cases(checkout, root, CoverageGroup::Judgments)?
        .into_iter()
        .find(|case| case.name == "repository coverage")
        .ok_or_else(|| "no repository coverage case".into())
}

fn coverage_git(repo: &Path, arguments: &[&str]) -> TestResult<String> {
    let output = fixture_git_command()
        .arg("-C")
        .arg(repo)
        .args(arguments)
        .output()?;
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn oracle_cases(
    checkout: &ParityPython,
    root: &Path,
    group: CoverageGroup,
) -> TestResult<Vec<CoverageCase>> {
    // Use the same deadline as the Python oracle and snapshot refresh.
    let python_oracle_deadline = ORACLE
        .lines()
        .find_map(|line| line.strip_prefix("LIVE_GROUP_DEADLINE = "))
        .and_then(|seconds| seconds.trim().parse().ok())
        .map(Duration::from_secs)
        .ok_or("invalid or missing LIVE_GROUP_DEADLINE in coverage/oracle.py")?;
    let oracle = root.join("oracle.py");
    let snapshot = root.join("oracle.json.gz");
    fs::write(&oracle, ORACLE)?;
    fs::write(&snapshot, group.snapshot())?;
    let name = group.name();
    let mut python = checkout.command();
    let output = fixture_output_with_deadline(
        checkout
            .pin_interpreter(python.env_clear())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", root.join("home"))
            .env(STATE_DIRECTORY, root.join("python-state"))
            .env("XDG_CACHE_HOME", root.join("python-cache"))
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("CONF_DIR", root.join("config"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("STYLE_TEST_READER_SOURCE", "python")
            .env("PYTHONHASHSEED", "0")
            .env("PYTHONUTF8", "1")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-B", "-s"])
            .arg(oracle)
            .arg(root)
            .arg(name)
            .arg(snapshot),
        python_oracle_deadline,
    )?;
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
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .env("HOME", root.join("home"))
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
    let output =
        fixture_output_with_deadline(command.args(&case.flags), CARGO_STYLE_CASE_DEADLINE)?;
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
