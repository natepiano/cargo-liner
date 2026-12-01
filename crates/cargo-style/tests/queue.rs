//! Compare queue tickets with pinned Python and check each exclusion reason.

#[path = "support/parity.rs"]
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use serde::Deserialize;
use serde_json::Value;
use support::ParityCheckout;
use support::TestResult;
use support::output_with_input;
use support::parity_checkout;

const ORACLE: &[u8] = include_bytes!("queue/oracle.py");
const UNIT: &str = "101";

#[derive(Deserialize)]
struct QueueCase {
    name:       String,
    exit_code:  i32,
    #[serde(default)]
    reply:      Value,
    #[serde(default)]
    diagnostic: String,
}

#[derive(Debug, Eq, PartialEq)]
enum FixtureEntry {
    Directory,
    File(Vec<u8>),
}

#[test]
fn queue_orders_structure_read_and_listed_tickets() -> TestResult<()> { compare_group("ordering") }

#[test]
fn queue_preserves_slices_and_checks_the_unit_base() -> TestResult<()> { compare_group("slices") }

#[test]
fn queue_explains_each_excluded_cell() -> TestResult<()> { compare_group("exclusions") }

#[test]
fn queue_respects_busy_holders_and_empty_states() -> TestResult<()> {
    compare_group("busy-and-empty")
}

#[test]
fn queue_opens_the_relative_proposal_path_from_the_ledger() -> TestResult<()> {
    compare_group("relative-proposal")
}

#[test]
fn queue_keeps_a_site_held_when_status_uses_a_compact_list() -> TestResult<()> {
    compare_group("compact-status-list")
}

#[test]
fn queue_observes_the_pushed_production_branch_point() -> TestResult<()> {
    compare_group("branch-point")
}

#[test]
fn queue_refuses_a_missing_pushed_branch_point() -> TestResult<()> {
    compare_group("missing-pushed-branch")
}

fn compare_group(group: &str) -> TestResult<()> {
    let ParityCheckout::Enabled(checkout) = parity_checkout() else {
        return Ok(());
    };
    let fixture = fixture_tempdir("cargo-style-queue-");
    let root = fixture.path();
    fs::create_dir(root.join("home"))?;
    let output = output_with_input(
        FixtureCommand::new(checkout.join("scripts/lib/py"))
            .current_dir(&checkout)
            .env("HOME", root.join("home"))
            .env("XDG_CACHE_HOME", root.join("python-cache"))
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("CONF_DIR", root.join("config"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("STYLE_TEST_READER_SOURCE", "python")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("-")
            .arg(root)
            .arg(group),
        ORACLE,
    )?;
    assert!(
        output.status.success(),
        "Python queue oracle ({group}): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: Vec<QueueCase> = serde_json::from_slice(&output.stdout)?;
    assert!(
        !cases.is_empty(),
        "Python returned no queue cases for {group}"
    );
    for case in cases {
        compare_case(root, case)?;
    }
    Ok(())
}

fn compare_case(root: &Path, case: QueueCase) -> TestResult<()> {
    let QueueCase {
        name,
        exit_code,
        mut reply,
        diagnostic: expected_diagnostic,
    } = case;
    let directory = root.join(&name);
    let repo = directory.join("repo");
    let mut before = BTreeMap::new();
    read_entries(&directory, &mut before)?;
    let output = output_with_input(
        FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
            .current_dir(&directory)
            .env("HOME", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["queue", "--repo"])
            .arg(repo)
            .arg("--ledger")
            .arg(directory.join("ledger.sqlite"))
            .args(["--unit", UNIT, "--state"])
            .arg(directory.join("state.json")),
        &[],
    )?;
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(exit_code),
        "{name}: {diagnostic}"
    );
    if expected_diagnostic.is_empty() {
        assert!(diagnostic.is_empty(), "{name}: {diagnostic}");
        let mut actual: Value = serde_json::from_slice(&output.stdout)?;
        sort_exclusions(&mut actual);
        sort_exclusions(&mut reply);
        assert_eq!(actual, reply, "{name}");
    } else {
        assert!(
            diagnostic.contains(&expected_diagnostic),
            "{name}: {diagnostic}"
        );
        assert!(output.stdout.is_empty(), "{name} returned a reply");
    }
    let mut after = BTreeMap::new();
    read_entries(&directory, &mut after)?;
    assert!(
        before.keys().eq(after.keys()),
        "{name} changed fixture paths"
    );
    for (path, entry) in before {
        assert!(
            after.get(&path) == Some(&entry),
            "{name} changed {}",
            path.display()
        );
    }
    Ok(())
}

fn sort_exclusions(reply: &mut Value) {
    if let Some(exclusions) = reply.get_mut("exclusions").and_then(Value::as_array_mut) {
        exclusions.sort_by_cached_key(Value::to_string);
    }
}

fn read_entries(directory: &Path, entries: &mut BTreeMap<PathBuf, FixtureEntry>) -> TestResult<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let value = if entry.file_type()?.is_dir() {
            read_entries(&path, entries)?;
            FixtureEntry::Directory
        } else {
            FixtureEntry::File(fs::read(&path)?)
        };
        let _ = entries.insert(path, value);
    }
    Ok(())
}
