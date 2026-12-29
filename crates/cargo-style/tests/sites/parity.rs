//! Run a sites oracle and compare its results with cargo-style.

#[path = "../support/search.rs"]
mod search;
#[path = "../support/wal.rs"]
mod wal;

use std::path::Path;
use std::process::Command;
use std::process::Output;

use serde::Deserialize;
use serde_json::Value;
use wal::read_wal;

use crate::support;
use crate::support::TestResult;
use crate::support::parity::Fixture;
use crate::support::parity::STATE_DIRECTORY;
use crate::support::parity::test_process;
use crate::support::parity::test_process::TestProcess;

#[derive(Deserialize)]
pub(super) struct SitesParityCase {
    pub(super) name:     String,
    pub(super) rule:     String,
    pub(super) ledger:   String,
    pub(super) expected: ExpectedSites,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum ExpectedSites {
    Refusal { refusal: Vec<String> },
    Reply(Value),
}

impl SitesParityCase {
    fn run(&self, root: &Path, reader: &mut Command) -> TestResult<Output> {
        let ledger = root.join(&self.ledger);
        let before = std::fs::read(&ledger)?;
        let wal_before = read_wal(&ledger)?;
        let output = TestProcess::start(
            reader
                .env("PATH", search::path()?)
                .env("HOME", root.join("home"))
                .env_remove("CONF_DIR")
                .env("TMPDIR", root.join("temp"))
                .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("style"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["sites", "--repo"])
                .arg(root.join("repo"))
                .arg("--ledger")
                .arg(&ledger)
                .arg(&self.rule),
        )?
        .output_with_input(b"")?;
        assert_eq!(
            std::fs::read(&ledger)?,
            before,
            "{} changed the ledger",
            self.name
        );
        assert_eq!(
            read_wal(&ledger)?,
            wal_before,
            "{} changed the WAL",
            self.name
        );
        Ok(output)
    }

    /// Run the case with a new `reader` command. Return the name, the expected reply and the
    /// actual reply if the replies differ. Panic if the exit status, the stderr text or the
    /// refusal is wrong.
    pub(super) fn difference(
        &self,
        root: &Path,
        reader: &mut Command,
    ) -> TestResult<Option<(String, Value, Value)>> {
        let output = self.run(root, reader)?;
        let name = &self.name;
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        match &self.expected {
            ExpectedSites::Reply(expected) => {
                assert!(
                    output.status.success(),
                    "{name}: cargo style sites: {diagnostic}"
                );
                assert_eq!(output.stderr.as_slice(), b"", "{name}");
                let actual: Value = serde_json::from_slice(&output.stdout)?;
                Ok((actual != *expected).then(|| (name.clone(), expected.clone(), actual)))
            },
            ExpectedSites::Refusal { refusal } => {
                assert!(!output.status.success(), "{name}");
                assert_eq!(output.stdout.as_slice(), b"", "{name}");
                assert_eq!(diagnostic.lines().count(), 1, "{name}: {diagnostic}");
                for fragment in refusal {
                    assert!(diagnostic.contains(fragment), "{name}: {diagnostic}");
                }
                Ok(None)
            },
        }
    }
}

/// Create a reader command that keeps its state in `state`. A later command with the same folder
/// reads what an earlier command stored.
pub(super) fn reader(state: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command.env(STATE_DIRECTORY, state);
    command
}

pub(super) fn oracle_cases(
    root: &Path,
    oracle: &str,
    select: impl Fn(&SitesParityCase) -> bool,
) -> TestResult<Vec<SitesParityCase>> {
    let saved = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixed/{oracle}.json"));
    let cases: Vec<SitesParityCase> = serde_json::from_slice(&std::fs::read(saved)?)?;
    let names: Vec<_> = cases
        .iter()
        .filter(|case| select(case))
        .map(|case| case.name.as_str())
        .collect();
    assert!(!names.is_empty(), "no saved cases for {oracle}");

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
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let output = support::restore(
        root,
        Fixture {
            group: oracle,
            names: &names,
        },
    )?;
    assert!(
        output.status.success(),
        "Python sites oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: Vec<SitesParityCase> = serde_json::from_slice(&output.stdout)?;
    assert!(!cases.is_empty(), "empty group {oracle}");
    // fixed.py selects by name. Cases with the same name must stay in one group.
    assert_eq!(cases.len(), names.len(), "case count for {oracle}");
    Ok(cases)
}

pub(super) fn run_sites_parity(
    oracle: &str,
    directory_prefix: &str,
    select: impl Fn(&SitesParityCase) -> bool,
) -> TestResult<()> {
    let directory = test_process::private_directory(directory_prefix);
    let root = directory.path();
    let mut mismatches = Vec::new();
    let cases = oracle_cases(root, oracle, select)?;
    for case in cases {
        let state = test_process::private_directory("cargo-style-sites-state-");
        mismatches.extend(case.difference(root, &mut reader(state.path()))?);
    }
    assert!(
        mismatches.is_empty(),
        "Python sites differences: {mismatches:#?}"
    );
    Ok(())
}
