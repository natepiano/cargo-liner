//! Compare the sites command with the Python ledger and ripgrep.

#[path = "../src/cache_constants.rs"]
mod cache_constants;

use std::path::Path;
use std::process::Output;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;

mod support;

use support::ParityPython;
use support::TestResult;
use support::git;
use support::git_input;
use support::output_with_input;
use support::parity::STATE_DIRECTORY;
use support::parity::process;
use support::parity_checkout;

const ORACLE_SOURCE: &[u8] = include_bytes!("sites/oracle.py");
const RIPGREP_CONFIG: &str = "RIPGREP_CONFIG_PATH";
const READER_CHECK: &str = "from scripts.style import style_reader\nstyle_reader.reader_binary()\n";

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RegexSettings {
    Default,
    Configured { config: String, ignore: String },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ExpectedSites {
    Reply { value: Value },
    Failure { fragments: Vec<String> },
}

#[derive(Deserialize)]
struct SitesCase {
    name:     String,
    rule:     String,
    ledger:   String,
    checkout: String,
    #[serde(default)]
    tip:      Option<String>,
    settings: RegexSettings,
    expected: ExpectedSites,
}

fn oracle_cases(checkout: &ParityPython, root: &Path) -> TestResult<Vec<SitesCase>> {
    let repo = root.join("repo");
    std::fs::create_dir(&repo)?;
    git(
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
    let output = output_with_input(
        checkout
            .command()
            .env("HOME", home)
            .env("XDG_CACHE_HOME", root.join("python-cache"))
            .env("CONF_DIR", root.join("config"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("style"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("-")
            .arg(root),
        ORACLE_SOURCE,
    )?;
    assert!(
        output.status.success(),
        "Python sites oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

impl SitesCase {
    /// Run the case with the reader state in `state`, so later runs read what earlier runs
    /// stored.
    fn run(&self, root: &Path, state: &Path) -> TestResult<Output> {
        let ledger = root.join(&self.ledger);
        let before = std::fs::read(&ledger)?;
        let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
        command
            .env("HOME", root.join("home"))
            .env(STATE_DIRECTORY, state)
            .env_remove(PARSE_COUNT_ENV)
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("style"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["sites", "--repo"])
            .arg(root.join("repo"))
            .arg("--ledger")
            .arg(&ledger);
        if self.checkout != "repo" {
            command.arg("--checkout").arg(root.join(&self.checkout));
        }
        if let Some(tip) = &self.tip {
            command.arg("--tip").arg(tip);
        }
        command.arg(&self.rule);
        match &self.settings {
            RegexSettings::Default => {
                command.env_remove(RIPGREP_CONFIG);
            },
            RegexSettings::Configured { config, ignore } => {
                std::fs::write(root.join("rg.conf"), config)?;
                std::fs::write(root.join("rg.ignore"), ignore)?;
                command.env(RIPGREP_CONFIG, root.join("rg.conf"));
            },
        }
        let output = process::start(&mut command)?.output_with_input(b"")?;
        assert_eq!(
            std::fs::read(ledger)?,
            before,
            "{} changed the ledger",
            self.name
        );
        Ok(output)
    }

    fn compare(&self, output: &Output) -> TestResult<()> {
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        match &self.expected {
            ExpectedSites::Reply { value } => {
                assert!(
                    output.status.success(),
                    "{}: cargo style sites: {diagnostic}",
                    self.name
                );
                assert_eq!(output.stderr.as_slice(), b"", "{}", self.name);
                let reply: Value = serde_json::from_slice(&output.stdout)?;
                assert_eq!(&reply, value, "{}", self.name);
            },
            ExpectedSites::Failure { fragments } => {
                assert!(!output.status.success(), "{}", self.name);
                assert_eq!(output.stdout.as_slice(), b"", "{}", self.name);
                assert_eq!(diagnostic.lines().count(), 1, "{}: {diagnostic}", self.name);
                for fragment in fragments {
                    assert!(diagnostic.contains(fragment), "{}: {diagnostic}", self.name);
                }
            },
        }
        Ok(())
    }
}

/// Parity Python must read every answer itself. A Python read of cargo-style fails, so a parity
/// test can never compare the Rust code with itself.
#[test]
fn parity_python_cannot_read_cargo_style() -> TestResult<()> {
    let checkout = parity_checkout()?;
    let output = output_with_input(checkout.command().arg("-"), READER_CHECK.as_bytes())?;
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "parity Python found cargo-style");
    assert!(
        diagnostic.contains("parity-python-reads-no-cargo-style"),
        "{diagnostic}"
    );
    Ok(())
}

#[test]
fn parity_regex_sites_match_the_python_ledger() -> TestResult<()> {
    let checkout = parity_checkout()?;
    let directory = fixture_tempdir("cargo-style-sites-");
    let root = directory.path();
    let state = root.join("state");
    let cases = oracle_cases(&checkout, root)?;
    for case in &cases {
        case.compare(&case.run(root, &state)?)?;
    }
    let database = state.join("repo").join(FACT_DATABASE_NAME);
    let filled = memberships(&database)?;
    assert!(
        !filled.is_empty(),
        "the cold runs stored no membership summary"
    );

    for case in &cases {
        case.compare(&case.run(root, &state)?)?;
    }
    assert_eq!(
        memberships(&database)?,
        filled,
        "a hit changed a stored summary"
    );

    // A planted empty membership is served as stored, so a hit does no generator work.
    set_memberships(&database, "{}")?;
    let mut planted = 0;
    for case in cases.iter().filter(|case| case.rule == "--all") {
        let ExpectedSites::Reply { .. } = &case.expected else {
            continue;
        };
        let output = case.run(root, &state)?;
        assert!(output.status.success(), "{}: planted membership", case.name);
        let reply: Value = serde_json::from_slice(&output.stdout)?;
        let rules = reply["rules"].as_object().ok_or("the reply has no rules")?;
        assert!(
            rules
                .values()
                .all(|sites| sites.as_array().is_some_and(Vec::is_empty)),
            "{}: the planted membership was not served",
            case.name
        );
        planted += 1;
    }
    assert!(planted > 0, "no listing case read a planted membership");

    // With a replacement ref, object ids do not name their contents, so no summary is read.
    let repo = root.join("repo");
    let original = git_input(&repo, &["hash-object", "-w", "--stdin"], b"original\n")?;
    let replacement = git_input(&repo, &["hash-object", "-w", "--stdin"], b"replacement\n")?;
    let _ = git(&repo, &["replace", original.trim(), replacement.trim()])?;
    for case in &cases {
        case.compare(&case.run(root, &state)?)?;
    }
    let _ = git(&repo, &["replace", "-d", original.trim()])?;

    // A damaged membership is computed fresh and replaced.
    set_memberships(&database, "not a membership")?;
    for case in &cases {
        case.compare(&case.run(root, &state)?)?;
    }
    assert_eq!(
        memberships(&database)?,
        filled,
        "a damaged summary was not replaced"
    );

    // A database from before the summary table gets the table on the next store.
    Connection::open(&database)?.execute_batch("DROP TABLE membership_summaries")?;
    for case in &cases {
        case.compare(&case.run(root, &state)?)?;
    }
    assert_eq!(
        memberships(&database)?,
        filled,
        "an older database stored no summary"
    );
    Ok(())
}

/// Every stored membership summary, by key and program version.
fn memberships(database: &Path) -> TestResult<Vec<(String, String, String)>> {
    let connection = Connection::open(database)?;
    let mut statement = connection.prepare(
        "SELECT summary_key, program_version, membership FROM membership_summaries \
         ORDER BY summary_key, program_version",
    )?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn set_memberships(database: &Path, membership: &str) -> TestResult<()> {
    let connection = Connection::open(database)?;
    let _ = connection.execute(
        "UPDATE membership_summaries SET membership = ?1",
        [membership],
    )?;
    Ok(())
}
