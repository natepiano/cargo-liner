//! Compare the sites command with the Python ledger and ripgrep.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "support/search.rs"]
mod search;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;
use std::process::Output;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

#[path = "support/parity.rs"]
mod support;

use support::Fixture;
use support::STATE_DIRECTORY;
use support::TestResult;
use support::test_process::TestProcess;
use support::test_process::private_directory;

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

fn saved_cases() -> TestResult<Vec<SitesCase>> {
    Ok(serde_json::from_str(include_str!(
        "fixed/sites/oracle.json"
    ))?)
}

fn oracle_cases(root: &Path, names: &[&str]) -> TestResult<Vec<SitesCase>> {
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let output = support::restore(
        root,
        Fixture {
            group: "sites/oracle",
            names,
        },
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
        self.run_with_python(root, state, None)
    }

    fn run_with_python(
        &self,
        root: &Path,
        state: &Path,
        python: Option<&Path>,
    ) -> TestResult<Output> {
        let ledger = root.join(&self.ledger);
        let before = std::fs::read(&ledger)?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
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
        if let Some(program) = python {
            command
                .env(
                    "PROBE_PYTHON",
                    std::env::var_os("CLAUDE_PYTHON")
                        .filter(|path| !path.is_empty())
                        .unwrap_or_else(|| "python3".into()),
                )
                .env("CLAUDE_PYTHON", program);
        }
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
        let output = TestProcess::start(&mut command)?.output_with_input(b"")?;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SitesGroup {
    SyncedListing,
    NamedListing,
    CaseSensitiveSearchesWithExternalIgnores,
    OtherConfigurations,
    FreshMarker,
    LegacyMarker,
    SchemaAndIgnoreChanges,
    CatalogMembers,
    Prefilter,
    OtherRules,
    RepositoryFailures,
    CheckoutFailures,
}

impl SitesCase {
    fn group(&self) -> SitesGroup {
        // An unresolved tip makes --all fail before listed_rules runs.
        match (&self.expected, self.rule.as_str(), &self.settings) {
            (ExpectedSites::Failure { .. }, _, _) => match self.checkout.as_str() {
                "repo" => SitesGroup::RepositoryFailures,
                _ => SitesGroup::CheckoutFailures,
            },
            (_, "--all", _) => match self.tip {
                Some(_) => SitesGroup::NamedListing,
                None => SitesGroup::SyncedListing,
            },
            (_, _, RegexSettings::Configured { config, .. }) => {
                if config.lines().any(|line| line == "--ignore-file")
                    && !config.lines().any(|line| line == "--ignore-case")
                {
                    SitesGroup::CaseSensitiveSearchesWithExternalIgnores
                } else {
                    SitesGroup::OtherConfigurations
                }
            },
            (_, "global:rust/marker.md", _) => match self.ledger.as_str() {
                "fresh ledger.sqlite" => SitesGroup::FreshMarker,
                ledger if ledger.contains("legacy") || ledger == "incomplete markers.sqlite" => {
                    SitesGroup::LegacyMarker
                },
                _ => SitesGroup::SchemaAndIgnoreChanges,
            },
            (_, "local:docs/focus/style/marker.md", _) => SitesGroup::CatalogMembers,
            (_, "global:rust/filter.md", _) => SitesGroup::Prefilter,
            _ => SitesGroup::OtherRules,
        }
    }
}

#[test]
fn sites_selects_python_once_for_multiple_searches() -> TestResult<()> {
    let directory = private_directory("cargo-style-sites-python-");
    let root = directory.path();
    let case = candidate_listing(root, |_| true)?;
    let program = root.join("python-probe");
    std::fs::write(
        &program,
        r#"#!/bin/sh
printf '%s %s\n' "$1" "$2" >> "$0.log"
exec "$PROBE_PYTHON" "$@"
"#,
    )?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;
    let output = case.run_with_python(root, &root.join("state"), Some(&program))?;

    let starts = std::fs::read_to_string(program.with_extension("log"))?;
    let checks = starts.lines().filter(|line| *line == "-I -c").count();
    let searches = starts.lines().filter(|line| *line == "-I -S").count();
    assert_eq!(checks, 1, "{starts}");
    assert!(searches >= 2, "{starts}");
    case.compare(&output)
}

#[test]
fn regex_sites_match_the_python_ledger_at_the_synced_tip() -> TestResult<()> {
    check_group(SitesGroup::SyncedListing)
}

#[test]
fn regex_sites_match_the_python_ledger_at_named_tips() -> TestResult<()> {
    check_group(SitesGroup::NamedListing)
}

#[test]
fn regex_sites_match_the_python_ledger_for_case_sensitive_searches() -> TestResult<()> {
    check_group(SitesGroup::CaseSensitiveSearchesWithExternalIgnores)
}

#[test]
fn regex_sites_match_the_python_ledger_with_other_configurations() -> TestResult<()> {
    check_group(SitesGroup::OtherConfigurations)
}

#[test]
fn regex_sites_match_the_python_ledger_for_fresh_marker() -> TestResult<()> {
    check_group(SitesGroup::FreshMarker)
}

#[test]
fn regex_sites_match_the_python_ledger_for_legacy_markers() -> TestResult<()> {
    check_group(SitesGroup::LegacyMarker)
}

#[test]
fn regex_sites_match_the_python_ledger_for_schema_and_ignore_changes() -> TestResult<()> {
    check_group(SitesGroup::SchemaAndIgnoreChanges)
}

#[test]
fn regex_sites_match_the_python_ledger_for_catalog_members() -> TestResult<()> {
    check_group(SitesGroup::CatalogMembers)
}

#[test]
fn regex_sites_match_the_python_ledger_for_prefilter() -> TestResult<()> {
    check_group(SitesGroup::Prefilter)
}

#[test]
fn regex_sites_match_the_python_ledger_for_other_rules() -> TestResult<()> {
    check_group(SitesGroup::OtherRules)
}

#[test]
fn regex_sites_match_the_python_ledger_for_repository_failures() -> TestResult<()> {
    check_group(SitesGroup::RepositoryFailures)
}

#[test]
fn regex_sites_match_the_python_ledger_for_checkout_failures() -> TestResult<()> {
    check_group(SitesGroup::CheckoutFailures)
}

fn check_group(group: SitesGroup) -> TestResult<()> {
    let directory = private_directory("cargo-style-sites-");
    let root = directory.path();
    let state = root.join("state");
    let saved = saved_cases()?;
    let names: Vec<_> = saved
        .iter()
        .filter(|case| case.group() == group)
        .map(|case| case.name.as_str())
        .collect();
    if names.is_empty() {
        return Err(format!("no saved cases for {group:?}").into());
    }
    let cases = oracle_cases(root, &names)?;
    assert!(!cases.is_empty(), "no oracle cases for {group:?}");
    assert_eq!(cases.len(), names.len(), "case count for {group:?}");
    for case in &cases {
        case.compare(&case.run(root, &state)?)?;
    }

    // Only all_reply calls listed_rules and reads membership_summaries.
    // A replacement ref also changes how single-rule requests read Git trees.
    if !matches!(group, SitesGroup::NamedListing | SitesGroup::SyncedListing) {
        return check_replacement(root, &state, &cases);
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
    for case in &cases {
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
    }

    // With a replacement ref, object ids no longer identify their contents.
    // listed_rules must skip the planted entries in membership_summaries.
    check_replacement(root, &state, &cases)?;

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

fn check_replacement(root: &Path, state: &Path, cases: &[SitesCase]) -> TestResult<()> {
    let repo = gix::open(root.join("repo"))?;
    let original = repo.write_blob(b"original\n")?;
    let replacement = repo.write_blob(b"replacement\n")?;
    let refs = repo.path().join("refs/replace");
    std::fs::create_dir_all(&refs)?;
    let reference = refs.join(original.to_string());
    std::fs::write(&reference, format!("{replacement}\n"))?;
    for case in cases {
        case.compare(&case.run(root, state)?)?;
    }
    std::fs::remove_file(reference)?;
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
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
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
    Ok(TestProcess::start(&mut command)?.output_with_input(&serde_json::to_vec(&request)?)?)
}

fn candidate_listing(root: &Path, select: impl Fn(&Value) -> bool) -> TestResult<SitesCase> {
    let saved = saved_cases()?;
    let listing = saved
        .iter()
        .find(|case| {
            case.rule == "--all"
                && matches!(case.settings, RegexSettings::Default)
                && matches!(&case.expected, ExpectedSites::Reply { value } if select(value))
        })
        .ok_or("missing listing")?;
    oracle_cases(root, &[&listing.name])?
        .pop()
        .ok_or_else(|| "missing restored listing".into())
}

#[test]
fn candidate_decisions_reject_unavailable_and_changed_inputs() -> TestResult<()> {
    let directory = private_directory("candidate-mismatch-");
    let root = directory.path();
    let case = candidate_listing(root, |value| {
        value["observed"]["rule_pins"]
            .as_object()
            .is_some_and(|pins| !pins.is_empty())
            && value["observed"]["tip"].is_string()
    })?;
    let ExpectedSites::Reply { value } = &case.expected else {
        return Err("missing listing".into());
    };
    let tip = value["observed"]["tip"].as_str().ok_or("missing tip")?;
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
        let output = candidate_output(root, &case, &decision)?;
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
    let directory = private_directory("candidate-sites-");
    let root = directory.path();
    let case = candidate_listing(root, |value| {
        value["rules"].as_object().is_some_and(|rules| {
            rules
                .values()
                .any(|sites| sites.as_array().is_some_and(|rows| !rows.is_empty()))
        })
    })?;
    let ExpectedSites::Reply { value } = &case.expected else {
        return Err("missing full listing".into());
    };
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
        let output = candidate_output(root, &case, &decision)?;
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
