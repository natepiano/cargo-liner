//! Compare next outcomes and apply their effects to a copy of the initial state.

#[path = "support/parity.rs"]
mod support;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use serde::Deserialize;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;
use support::ParityCheckout;
use support::TestResult;
use support::output_with_input;
use support::parity_checkout;

const ORACLE: &[u8] = include_bytes!("next/oracle.py");

#[derive(Deserialize)]
struct NextCase {
    name:         String,
    unit:         String,
    #[serde(default)]
    staff_source: StaffSource,
    #[serde(flatten)]
    expected:     ExpectedResult,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StaffSource {
    #[default]
    Local,
    CaseFile,
    Remote,
    RemoteNamedHome(PathBuf),
    RemoteEmptyHome(PathBuf),
}

#[derive(Deserialize)]
#[serde(tag = "expectation", rename_all = "snake_case")]
enum ExpectedResult {
    Parity {
        outcome:  Value,
        observed: Value,
        before:   Box<Projection>,
        after:    Box<Projection>,
        effects:  Vec<Value>,
        notes:    Vec<Value>,
    },
    Refusal {
        exit_code:  i32,
        diagnostic: Vec<String>,
    },
    OutcomeOnly {
        outcome: Value,
    },
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
struct Projection {
    tickets:        BTreeMap<String, Map<String, Value>>,
    sync_waits:     BTreeSet<String>,
    pending_sync:   PendingSync,
    ticket_counter: i64,
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(untagged)]
enum PendingSync {
    Present(String),
    Absent,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Effect {
    AdvanceTicketCounter { value: i64 },
    TicketAdd { row: Map<String, Value> },
    TicketAssign { ticket: String, branch: String },
    TicketDrop { ticket: String },
    WaitForSync { unit: String },
    ClearSyncWait { unit: String },
    WritePendingSync { target: String },
    DeletePendingSync,
}

#[derive(Debug, Eq, PartialEq)]
enum Entry {
    Directory,
    File(Vec<u8>),
}

#[test]
fn next_selects_new_retained_and_structure_tickets() -> TestResult<()> { compare_group("selected") }

#[test]
fn next_drops_or_keeps_queued_tickets() -> TestResult<()> { compare_group("queued") }

#[test]
fn next_resumes_assigned_tickets_at_capacity() -> TestResult<()> { compare_group("resume") }

#[test]
fn next_waits_for_checkpoint_footprints() -> TestResult<()> { compare_group("merge") }

#[test]
fn next_records_sync_waits_and_rechecks_the_board() -> TestResult<()> { compare_group("sync") }

#[test]
fn next_reports_structure_style_branch_and_family_waits() -> TestResult<()> {
    compare_group("idle")
}

#[test]
fn next_reports_decisions_not_ported() -> TestResult<()> { compare_group("decisions") }

#[test]
fn next_refuses_a_missing_pushed_branch_point() -> TestResult<()> {
    compare_group("missing-branch")
}

#[test]
fn next_checks_decision_store_ownership() -> TestResult<()> { compare_group("decision-stores") }

#[test]
fn next_checks_legacy_decision_store_ownership() -> TestResult<()> {
    compare_group("legacy-decision-stores")
}

#[test]
fn next_keeps_legacy_decisions_when_staff_has_a_visitor() -> TestResult<()> {
    compare_group("visitor-staff")
}

#[test]
fn next_reads_staff_from_the_remote_authority() -> TestResult<()> { compare_group("remote-staff") }

#[test]
fn next_refuses_an_unsupported_staff_schema() -> TestResult<()> {
    compare_group("unsupported-staff-schema")
}

#[test]
fn next_checks_the_merged_predecessors_footprint() -> TestResult<()> {
    compare_group("merged-predecessor")
}

#[test]
fn next_expands_a_merged_predecessors_reference_paths() -> TestResult<()> {
    compare_group("merged-predecessor-reference")
}

#[test]
fn next_checks_the_reservation_for_an_empty_structure_ticket() -> TestResult<()> {
    compare_group("crate-reservation")
}

#[test]
fn next_preserves_all_rules_of_a_retained_listed_ticket() -> TestResult<()> {
    compare_group("retained-listed")
}

#[test]
fn next_advances_the_ticket_counter_and_refuses_legacy_ids() -> TestResult<()> {
    compare_group("ticket-counter")
}

fn compare_group(group: &str) -> TestResult<()> {
    let ParityCheckout::Enabled(checkout) = parity_checkout() else {
        return Ok(());
    };
    let fixture = fixture_tempdir("cargo-style-next-");
    let root = fixture.path();
    fs::create_dir(root.join("home"))?;
    let helpers = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/queue");
    let output = output_with_input(
        FixtureCommand::new(checkout.join("scripts/lib/py"))
            .current_dir(checkout)
            .env("HOME", root.join("home"))
            .env("XDG_CACHE_HOME", root.join("python-cache"))
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("CONF_DIR", root.join("config"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("STYLE_TEST_READER_SOURCE", "python")
            .env("PYTHONPATH", helpers)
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
        "Python next oracle ({group}): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: Vec<NextCase> = serde_json::from_slice(&output.stdout)?;
    assert!(
        !cases.is_empty(),
        "Python returned no next cases for {group}"
    );
    for case in cases {
        compare_case(root, case)?;
    }
    Ok(())
}

fn compare_case(root: &Path, case: NextCase) -> TestResult<()> {
    let NextCase {
        name,
        unit,
        staff_source,
        expected,
    } = case;
    let directory = root.join(&name);
    let mut before = BTreeMap::new();
    read_entries(&directory, &mut before)?;
    let output = run_next(root, &directory, &unit, staff_source)?;
    let mut after = BTreeMap::new();
    read_entries(&directory, &mut after)?;
    assert!(after == before, "{name}: next changed its input files");

    let diagnostic = String::from_utf8_lossy(&output.stderr);
    if let ExpectedResult::Refusal {
        exit_code,
        diagnostic: expected,
    } = expected
    {
        assert_eq!(
            output.status.code(),
            Some(exit_code),
            "{name}: {diagnostic}"
        );
        assert!(output.stdout.is_empty(), "{name} returned a reply");
        assert!(
            !expected.is_empty()
                && expected
                    .iter()
                    .all(|fragment| diagnostic.contains(fragment)),
            "{name}: expected {expected:?} in {diagnostic}"
        );
        return Ok(());
    }
    let mut reply: Map<String, Value> =
        serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "{name}: {error}; status {}; diagnostic {diagnostic}",
                output.status
            )
        })?;
    let expected_code = if reply.get("status") == Some(&json!("unavailable")) {
        4
    } else {
        0
    };
    assert_eq!(
        output.status.code(),
        Some(expected_code),
        "{name}: {diagnostic}"
    );
    assert!(diagnostic.is_empty(), "{name}: {diagnostic}");
    assert_eq!(reply.remove("schema"), Some(json!(1)), "{name}");
    let observed = reply
        .remove("observed")
        .ok_or_else(|| format!("{name}: missing observed data"))?;
    let _ = reply.remove("changed");
    let effects = reply
        .remove("effects")
        .ok_or_else(|| format!("{name}: missing effects"))?;
    let notes = reply
        .remove("notes")
        .ok_or_else(|| format!("{name}: missing notes"))?;
    match expected {
        ExpectedResult::Parity {
            outcome,
            observed: expected_observed,
            before,
            after,
            effects: expected,
            notes: expected_notes,
        } => {
            assert_eq!(Value::Object(reply), outcome, "{name} outcome");
            assert_eq!(observed, expected_observed, "{name} observed data");
            assert_eq!(effects, Value::Array(expected), "{name} effects");
            assert_eq!(notes, Value::Array(expected_notes), "{name} notes");
            let effects = serde_json::from_value::<Vec<Effect>>(effects)?;
            assert_eq!(before.apply(effects)?, *after, "{name} final state");
        },
        ExpectedResult::OutcomeOnly { outcome } => {
            assert_eq!(Value::Object(reply), outcome, "{name} outcome");
            assert_eq!(effects, json!([]), "{name} effects");
        },
        ExpectedResult::Refusal { .. } => return Err("a refusal cannot return a reply".into()),
    }
    Ok(())
}

fn run_next(
    root: &Path,
    directory: &Path,
    unit: &str,
    staff_source: StaffSource,
) -> TestResult<Output> {
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .current_dir(directory)
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("SHOWRUNNER_STATE_DIR", directory.join("showrunners"))
        .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["next", "--repo"])
        .arg(directory.join("repo"))
        .arg("--ledger")
        .arg(directory.join("ledger.sqlite"))
        .args(["--unit", unit, "--state"])
        .arg(directory.join("state.json"));
    configure_staff(&mut command, root, directory, staff_source)?;
    output_with_input(&mut command, &[])
}

fn configure_staff(
    command: &mut FixtureCommand,
    root: &Path,
    directory: &Path,
    source: StaffSource,
) -> TestResult<()> {
    let (home, config_directory) = match source {
        StaffSource::Local => {
            command.env("STAFF_FILE", root.join("staff.json"));
            return Ok(());
        },
        StaffSource::CaseFile => {
            command.env("STAFF_FILE", directory.join("staff.json"));
            return Ok(());
        },
        StaffSource::Remote => (directory.join("home"), directory.join("config")),
        StaffSource::RemoteNamedHome(config_directory) => {
            (directory.join("home"), config_directory)
        },
        StaffSource::RemoteEmptyHome(config_directory) => (PathBuf::new(), config_directory),
    };
    let paths = env::var_os("PATH").ok_or("PATH is missing")?;
    let path =
        env::join_paths(std::iter::once(directory.join("bin")).chain(env::split_paths(&paths)))?;
    command
        .env_remove("STAFF_FILE")
        .env_remove("STAFF_CONFIG")
        .env("HOME", home)
        .env("CONF_DIR", config_directory)
        .env("PATH", path);
    Ok(())
}

impl Projection {
    fn apply(mut self, effects: Vec<Effect>) -> TestResult<Self> {
        for effect in effects {
            match effect {
                Effect::AdvanceTicketCounter { value } => {
                    assert!(
                        value > self.ticket_counter,
                        "ticket counter did not increase"
                    );
                    self.ticket_counter = value;
                },
                Effect::TicketAdd { mut row } => {
                    let id = row
                        .get("id")
                        .and_then(Value::as_str)
                        .ok_or("ticket_add has no id")?
                        .to_owned();
                    assert_eq!(
                        id.parse::<i64>()?,
                        self.ticket_counter,
                        "ticket_add counter"
                    );
                    row.extend([
                        ("state".into(), json!("queued")),
                        ("branch".into(), json!("")),
                        ("checkpoint".into(), json!("")),
                        ("proposal".into(), json!("")),
                        ("finding_ids".into(), json!([])),
                    ]);
                    assert!(
                        self.tickets.insert(id, row).is_none(),
                        "ticket_add repeated an id"
                    );
                },
                Effect::TicketAssign { ticket, branch } => {
                    let row = self.queued_ticket(&ticket)?;
                    let branch = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
                    row["state"] = json!("assigned");
                    row["branch"] = json!(format!("refs/heads/{branch}"));
                },
                Effect::TicketDrop { ticket } => {
                    self.queued_ticket(&ticket)?["state"] = json!("dropped");
                },
                Effect::WaitForSync { unit } => {
                    let _ = self.sync_waits.insert(unit);
                },
                Effect::ClearSyncWait { unit } => {
                    let _ = self.sync_waits.remove(&unit);
                },
                Effect::WritePendingSync { target } => {
                    self.pending_sync = PendingSync::Present(format!("{target}\n"));
                },
                Effect::DeletePendingSync => {
                    assert!(
                        matches!(self.pending_sync, PendingSync::Present(_)),
                        "pending-sync file is absent"
                    );
                    self.pending_sync = PendingSync::Absent;
                },
            }
        }
        Ok(self)
    }

    fn queued_ticket(&mut self, id: &str) -> TestResult<&mut Map<String, Value>> {
        let row = self
            .tickets
            .get_mut(id)
            .ok_or_else(|| format!("missing ticket {id}"))?;
        assert_eq!(row.get("state"), Some(&json!("queued")), "ticket {id}");
        Ok(row)
    }
}

fn read_entries(directory: &Path, entries: &mut BTreeMap<PathBuf, Entry>) -> TestResult<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let value = if entry.file_type()?.is_dir() {
            read_entries(&path, entries)?;
            Entry::Directory
        } else {
            Entry::File(fs::read(&path)?)
        };
        let _ = entries.insert(path, value);
    }
    Ok(())
}
