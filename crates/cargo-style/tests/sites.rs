//! Compare the sites command with the Python ledger and ripgrep.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "support/search.rs"]
mod search;

use std::path::Path;
use std::process::Output;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

mod support;

use support::TestResult;
use support::git;
use support::git_input;
use support::parity::STATE_DIRECTORY;
use support::parity::process;

const RIPGREP_CONFIG: &str = "RIPGREP_CONFIG_PATH";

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

fn oracle_cases(root: &Path) -> TestResult<Vec<SitesCase>> {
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
    let output = support::restore(root, "sites/oracle")?;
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
            .env("PATH", search::path()?)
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

#[test]
fn regex_sites_match_the_python_ledger() -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-sites-");
    let root = directory.path();
    let state = root.join("state");
    let cases = oracle_cases(root)?;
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

fn candidate_output(root: &Path, case: &SitesCase, decision: &Value) -> TestResult<Output> {
    let database = root.join(&case.ledger);
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .env("PATH", search::path()?)
        .env("HOME", root.join("home"))
        .env(STATE_DIRECTORY, root.join("state"))
        .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("style"))
        .env_remove(RIPGREP_CONFIG)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["ticket", "checkpoint", "--repo"])
        .arg(root.join("repo"))
        .arg("--ledger")
        .arg(database);
    let request = json!({"operation":"candidates","decision":decision});
    Ok(process::start(&mut command)?.output_with_input(&serde_json::to_vec(&request)?)?)
}

#[test]
fn candidate_decisions_reject_unavailable_and_changed_inputs() -> TestResult<()> {
    let directory = fixture_tempdir("candidate-mismatch-");
    let root = directory.path();
    let cases = oracle_cases(root)?;
    let (case, tip) = cases
        .iter()
        .find_map(|case| {
            if case.rule == "--all"
                && matches!(case.settings, RegexSettings::Default)
                && let ExpectedSites::Reply { value } = &case.expected
                && !value["observed"]["rule_pins"].as_object()?.is_empty()
            {
                return Some((case, value["observed"]["tip"].as_str()?));
            }
            None
        })
        .ok_or("missing listing")?;
    for (commit, reason) in [
        (
            "missing-commit",
            "commit missing-commit is unavailable".to_owned(),
        ),
        (
            &tip[..12],
            format!(
                "cargo style sites listed tip {tip}, but the refill reads {}",
                &tip[..12]
            ),
        ),
        (tip, "cargo style sites listed rules [".to_owned()),
    ] {
        let current = json!({"commit":commit,"catalog":"catalog","pins":[["wrong","pin"]],"regex_tool":"new"});
        let decision = json!({"refresh_candidate_sites":{"checkout":root.join(&case.checkout),"current":current,"previous":null}});
        let output = candidate_output(root, case, &decision)?;
        assert!(!output.status.success());
        let message = String::from_utf8(output.stderr)?;
        assert!(message.starts_with(&reason), "{message}");
        if commit == tip {
            assert!(
                message
                    .trim()
                    .ends_with("but the refill reads [('wrong', 'pin')]")
            );
        }
    }
    Ok(())
}

#[test]
fn candidate_decisions_match_the_python_listing() -> TestResult<()> {
    let directory = fixture_tempdir("candidate-sites-");
    let root = directory.path();
    let cases = oracle_cases(root)?;
    let (case, value) = cases
        .iter()
        .find_map(|case| {
            if case.rule == "--all"
                && matches!(case.settings, RegexSettings::Default)
                && let ExpectedSites::Reply { value } = &case.expected
                && value["rules"]
                    .as_object()?
                    .values()
                    .any(|sites| sites.as_array().is_some_and(|rows| !rows.is_empty()))
            {
                return Some((case, value));
            }
            None
        })
        .ok_or("missing full listing")?;
    let database = root.join(&case.ledger);
    let db = Connection::open(&database)?;
    let tip = &value["observed"]["tip"];
    let pins = value["observed"]["rule_pins"]
        .as_object()
        .ok_or("missing rule pins")?;
    let current = json!({"commit":tip,"catalog":"catalog","pins":pins.iter().collect::<Vec<_>>(),"regex_tool":"new"});
    let mut previous = current.clone();
    previous["regex_tool"] = json!("old");
    let run = |decision: Value| -> TestResult<Value> {
        let output = candidate_output(root, case, &decision)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let reply = run(
        json!({"refresh_candidate_sites":{"checkout":root.join(&case.checkout),"current":current,"previous":previous}}),
    )?;
    let mut expected = Vec::new();
    for (rule, pin) in pins {
        for row in value["rules"][rule]
            .as_array()
            .ok_or("missing coordinates")?
        {
            expected.push(json!([rule, pin, row["file"], row["line"], row["text"]]));
        }
    }
    assert_eq!(reply["listing"]["sites"], json!(expected));
    let commit = tip.as_str().ok_or("missing tip")?;
    db.execute("DELETE FROM listed_rules WHERE tip=?", [commit])?;
    for (rule, pin) in pins {
        db.execute(
            "INSERT INTO listed_rules(rule,rule_blob,tip) VALUES(?,?,?)",
            params![rule, pin.as_str(), commit],
        )?;
    }
    for row in &expected {
        db.execute(
            "INSERT INTO listed_sites(rule,rule_blob,tip,path,line,text) VALUES(?,?,?,?,?,?)",
            params![
                row[0].as_str(),
                row[1].as_str(),
                commit,
                row[2].as_str(),
                row[3].as_i64(),
                row[4].as_str()
            ],
        )?;
    }
    let stored = run(json!({"listed_sites":{"tip":tip,"rules":pins.keys().collect::<Vec<_>>()}}))?;
    let rows = stored["sites"].as_array().ok_or("missing stored sites")?;
    assert_eq!(rows.len(), expected.len());
    for (row, site) in rows.iter().zip(expected) {
        assert_eq!(row[0], site[0]);
        assert_eq!(row[1], site[2]);
        assert!(row[2].is_string());
        assert_eq!(row[3], site[3]);
        assert_eq!(row[4], site[4]);
    }
    Ok(())
}
