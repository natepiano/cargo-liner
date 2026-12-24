//! Compare structure sites with the pinned Python ledger.
//! Cover workspace member patterns, absolute paths, and TOML 1.0 parsing.
//! Compare the type and structure sites at two tips that share one state folder.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "sites/parity.rs"]
mod parity;
mod support;

use std::collections::BTreeSet;
use std::path::Path;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use parity::run_sites_parity;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use support::TestResult;
use support::parity::STATE_DIRECTORY;
use support::parity::process;

#[derive(Deserialize)]
struct ListingCase {
    name:     String,
    rule:     String,
    ledger:   String,
    expected: Value,
}

impl ListingCase {
    /// Run the case with the reader state in `state`, so later runs read what earlier runs
    /// stored.
    fn compare(&self, root: &Path, state: &Path) -> TestResult<()> {
        // These rules do not run ripgrep, so the recorded searches are not on the path.
        let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
        command
            .env("HOME", root.join("home"))
            .env_remove("CONF_DIR")
            .env("TMPDIR", root.join("temp"))
            .env(STATE_DIRECTORY, state)
            .env_remove(PARSE_COUNT_ENV)
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("style"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["sites", "--repo"])
            .arg(root.join("repo"))
            .arg("--ledger")
            .arg(root.join(&self.ledger))
            .arg(&self.rule);
        let output = process::start(&mut command)?.output_with_input(b"")?;
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{}: cargo style sites: {diagnostic}",
            self.name
        );
        assert_eq!(output.stderr.as_slice(), b"", "{}", self.name);
        let reply: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(reply, self.expected, "{}", self.name);
        Ok(())
    }
}

#[test]
fn structure_sites_match_the_python_ledger() -> TestResult<()> {
    run_sites_parity("sites/structure_oracle", "cargo-style-structure-sites-")
}

#[test]
fn structure_sites_follow_a_changed_tip() -> TestResult<()> {
    compare_changed_tip("sites/structure_oracle", "cargo-style-structure-tips-")
}

#[test]
fn type_and_trait_sites_follow_a_changed_tip() -> TestResult<()> {
    compare_changed_tip("sites/types_oracle", "cargo-style-type-tips-")
}

/// List every rule at each tip of the group with one state folder. The second pass reads the
/// stored summaries.
fn compare_changed_tip(group: &str, directory_prefix: &str) -> TestResult<()> {
    let directory = fixture_tempdir(directory_prefix);
    let root = directory.path();
    let state = root.join("state");
    let cases = listing_cases(root, group)?;
    let tips: BTreeSet<_> = cases
        .iter()
        .filter_map(|case| case.expected["observed"]["tip"].as_str())
        .collect();
    assert_eq!(tips.len(), 2, "{group}: the cases do not compare two tips");
    for _ in 0..2 {
        for case in &cases {
            case.compare(root, &state)?;
        }
    }
    let database = state.join("repo").join(FACT_DATABASE_NAME);
    let stored: u32 = Connection::open(database)?.query_row(
        "SELECT count(*) FROM membership_summaries",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(stored, 2, "{group}: each tip stores one membership summary");
    Ok(())
}

fn listing_cases(root: &Path, group: &str) -> TestResult<Vec<ListingCase>> {
    let repo = root.join("repo");
    std::fs::create_dir(&repo)?;
    let _ = support::git(
        &repo,
        &[
            "init",
            "-q",
            "--initial-branch=main",
            "--object-format=sha1",
        ],
    )?;
    let output = support::restore(root, group)?;
    assert!(
        output.status.success(),
        "Python sites oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut cases: Vec<ListingCase> = serde_json::from_slice(&output.stdout)?;
    cases.retain(|case| case.rule == "--all");
    Ok(cases)
}
