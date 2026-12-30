//! Compare next outcomes and apply their effects to a copy of the initial state.

#[path = "support/ledger_revision.rs"]
mod ledger_revision;
#[path = "support/next_command.rs"]
mod next_command;
#[path = "../src/stage_times_constants.rs"]
mod stage_times_constants;
#[path = "support/parity.rs"]
mod support;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::sync::OnceLock;

use ledger_revision::observed_revision;
use rusqlite::Connection;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;
use stage_times_constants::STAGE_TIMES_ENV;
use stage_times_constants::STAGE_TIMES_SCHEMA;
use support::STATE_DIRECTORY;
use support::TestResult;
use support::test_process;
use support::test_process::TestProcess;

const ALPHA: &str = "crates/alpha";
const ALPHA_LIB: &str = "crates/alpha/src/lib.rs";
const ALPHA_OTHER: &str = "crates/alpha/src/other.rs";
const EARLIER_TIME: &str = "2026-01-01T00:00:00.000001+00:00";
const LISTED_RULE: &str = "local:docs/style/listed.md";
const NAMES_RULE: &str = "local:docs/style/names.md";
const NEWER_JUDGMENT: &str = "2026-01-01T00:00:00.000003+00:00";
const STAGE_ROUNDING_TOLERANCE_SECONDS: f64 = 1e-9;
const STRUCTURE_RULE: &str = "local:docs/style/structure.md";
const TICKET_CREATED: &str = "2026-01-01T00:00:00.000002+00:00";

#[derive(Deserialize)]
struct StageReport {
    schema:        u32,
    total_seconds: f64,
    stages:        Vec<StageTime>,
    reuse:         Value,
}

#[derive(Deserialize)]
struct StageTime {
    name:    String,
    seconds: f64,
}

#[derive(Deserialize)]
struct NextCase {
    name:           String,
    unit:           String,
    #[serde(default)]
    staff_source:   StaffSource,
    decisions_read: Option<Vec<DecisionRead>>,
    #[serde(flatten)]
    expected:       ExpectedResult,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct DecisionRead {
    path:       String,
    sha256:     String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    store:      Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    production: Option<String>,
    source:     DecisionReadSource,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum DecisionReadSource {
    Scan,
    Direct,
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
    SyncWait {
        reason_prefix: String,
    },
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
struct Projection {
    tickets:           BTreeMap<String, Map<String, Value>>,
    sync_waits:        BTreeSet<String>,
    pending_sync:      PendingSync,
    ticket_counter:    i64,
    #[serde(default)]
    findings:          BTreeMap<String, FindingRow>,
    #[serde(default)]
    judgments:         JudgmentsById,
    #[serde(default)]
    decision_commands: Vec<Vec<String>>,
    #[serde(default)]
    decision_files:    BTreeMap<PathBuf, Vec<u8>>,
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
struct FindingRow {
    path:                 String,
    line:                 usize,
    state:                String,
    build_ticket:         String,
    followed_at:          String,
    followed_from:        String,
    followed_from_line:   i64,
    followed_from_commit: String,
    declaration_gone_at:  String,
    waive_provenance:     String,
    waived_by:            String,
    updated_at:           String,
    built_at:             String,
    person_read_by:       String,
}

#[derive(Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(try_from = "BTreeMap<String, JudgmentRow>")]
struct JudgmentsById(BTreeMap<i64, JudgmentRow>);

impl TryFrom<BTreeMap<String, JudgmentRow>> for JudgmentsById {
    type Error = std::num::ParseIntError;

    fn try_from(rows: BTreeMap<String, JudgmentRow>) -> Result<Self, Self::Error> {
        rows.into_iter()
            .map(|(id, row)| Ok((id.parse()?, row)))
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
struct JudgmentRow {
    rule:           String,
    path:           String,
    verdict:        String,
    verdict_detail: String,
    recorded_at:    String,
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
    AdvanceTicketCounter {
        value: i64,
    },
    TicketAdd {
        row: Map<String, Value>,
    },
    TicketAssign {
        ticket: String,
        branch: String,
    },
    TicketDrop {
        ticket: String,
    },
    WaitForSync {
        unit: String,
    },
    ClearSyncWait {
        unit: String,
    },
    WritePendingSync {
        target: String,
    },
    DeletePendingSync,
    FollowDeclarations {
        tip:      String,
        outcomes: Vec<FollowedFinding>,
    },
    Waive {
        finding_ids: Vec<String>,
    },
    Close {
        issue:  String,
        reason: String,
    },
    Refresh {
        issue:  String,
        parent: String,
    },
    Start {
        issue: String,
    },
    Renumber,
}

#[derive(Deserialize)]
struct FollowedFinding {
    finding_id:    String,
    anchor:        Anchor,
    declaration:   FollowOutcome,
    site_evidence: SiteProof,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Anchor {
    Anchored { commit: String },
    NeedsJudgment,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum FollowOutcome {
    DeclarationMoved { path: String, line: usize },
    DeclarationRemoved,
    DeclarationRenamed { path: String, line: usize },
    FindingSite,
    DeclarationNotRead,
    DeclarationInPlace,
    DeclaredInSeveralFiles,
    DeclaredInAnotherCrate,
    DeclarationGoneFromFile,
    RenameAwaitingApproval,
    KeptForOpenBuild,
    TraitIdentityUncertain,
    OutsideRenameUnresolved,
    StatementNotFollowed,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum SiteProof {
    Unchanged {
        site: SiteCoordinate,
    },
    #[serde(other)]
    UnchangedNotProved,
}

#[derive(Deserialize)]
struct SiteCoordinate {
    path: String,
    line: usize,
}

#[derive(Debug, Eq, PartialEq)]
enum Entry {
    Directory,
    File(Vec<u8>),
    Symlink(PathBuf),
}

#[test]
fn next_selects_new_retained_and_structure_tickets() -> TestResult<()> { compare_group("selected") }

#[test]
fn next_reports_exclusive_stage_times_without_changing_the_reply() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-next-timing-");
    let root = fixture.path();
    let reports = root.join("reports");
    fs::create_dir(&reports)?;
    let unset = root.join("unset-state");
    let empty = root.join("empty-state");
    let timed = root.join("timed-state");
    let fresh_stores = [unset.as_path(), empty.as_path(), timed.as_path()];
    let mut refusal = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    refusal.current_dir(&reports).arg("next");
    check_stage_report(
        &mut refusal,
        &reports,
        fresh_stores,
        1,
        &["request", "reply"],
    )?;

    let cases = oracle_cases(root, "selected")?;
    let selected = cases
        .iter()
        .find(|case| case.name == "new-read")
        .ok_or("no new-read case")?;
    let directory = root.join(&selected.name);
    let mut command = next_command(root, &directory, &selected.unit, StaffSource::Local)?;
    let (cold_reply, cold) = check_stage_report(
        &mut command,
        &reports,
        fresh_stores,
        0,
        &["request", "ledger", "git", "cache", "selection", "reply"],
    )?;

    assert_eq!(cold.reuse["cells"]["misses"], 1);
    assert_eq!(cold.reuse["cells"]["reasons"]["unavailable"], 1);

    for store in fresh_stores {
        Connection::open(store.join("repo/selection.sqlite"))?
            .execute_batch("DELETE FROM cell_summaries")?;
    }
    let (missing_reply, missing) = check_stage_report(
        &mut command,
        &reports,
        fresh_stores,
        0,
        &["request", "ledger", "git", "cache", "selection", "reply"],
    )?;
    assert_eq!(cold_reply, missing_reply);
    assert_eq!(missing.reuse["cells"]["misses"], 1);
    assert_eq!(missing.reuse["cells"]["reasons"]["no_entry"], 1);
    let (warm_reply, warm) = check_stage_report(
        &mut command,
        &reports,
        [&timed; 3],
        0,
        &["request", "ledger", "git", "cache", "selection", "reply"],
    )?;
    assert_eq!(cold_reply, warm_reply);
    assert_eq!(warm.reuse["cells"]["hits"], 1);
    assert_eq!(warm.reuse["cells"]["misses"], 0);
    Ok(())
}

fn check_stage_report(
    command: &mut Command,
    reports: &Path,
    [unset, empty, timed_store]: [&Path; 3],
    exit_code: i32,
    active: &[&str],
) -> TestResult<(Vec<u8>, StageReport)> {
    let baseline = test_process::output(
        command
            .env_remove(STAGE_TIMES_ENV)
            .env(STATE_DIRECTORY, unset),
    )?;
    assert_eq!(fs::read_dir(reports)?.count(), 0);
    let empty = test_process::output(command.env(STAGE_TIMES_ENV, "").env(STATE_DIRECTORY, empty))?;
    assert_eq!(fs::read_dir(reports)?.count(), 0);
    assert_eq!(baseline.status, empty.status);
    assert_eq!(baseline.stdout, empty.stdout);
    assert_eq!(baseline.stderr, empty.stderr);

    let child = TestProcess::start(
        command
            .env(STAGE_TIMES_ENV, reports)
            .env(STATE_DIRECTORY, timed_store),
    )?;
    let pid = child.id();
    let timed = child.output_with_input(&[])?;
    assert_eq!(
        timed.status.code(),
        Some(exit_code),
        "{}",
        String::from_utf8_lossy(&timed.stderr)
    );
    assert_eq!(baseline.status, timed.status);
    assert_eq!(baseline.stdout, timed.stdout);
    assert_eq!(baseline.stderr, timed.stderr);

    let path = reports.join(format!("cargo-style-{pid}.json"));
    let report: StageReport = serde_json::from_slice(&fs::read(&path)?)?;
    fs::remove_file(path)?;
    assert_eq!(fs::read_dir(reports)?.count(), 0);
    assert_eq!(report.schema, STAGE_TIMES_SCHEMA);
    let names: Vec<_> = report
        .stages
        .iter()
        .map(|stage| stage.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "request",
            "ledger",
            "git",
            "cache",
            "facts",
            "selection",
            "reply"
        ]
    );
    assert!(report.total_seconds > 0.0);
    for stage in &report.stages {
        assert!(stage.seconds >= 0.0, "negative time in {}", stage.name);
        if active.contains(&stage.name.as_str()) {
            assert!(stage.seconds > 0.0, "no time in {}", stage.name);
        }
    }
    let stage_sum = report.stages.iter().map(|stage| stage.seconds).sum::<f64>();
    assert!(
        (stage_sum - report.total_seconds).abs() <= STAGE_ROUNDING_TOLERANCE_SECONDS,
        "stages sum to {stage_sum}, total is {}",
        report.total_seconds,
    );
    Ok((timed.stdout, report))
}

#[test]
fn next_reads_read_windows_and_crate_targets() -> TestResult<()> { compare_group("phase-read") }

#[test]
fn next_reads_structure_held_and_waived_findings() -> TestResult<()> {
    compare_group("phase-structure")
}

#[test]
fn next_reads_proposal_cells_scope_needs_and_widened_paths() -> TestResult<()> {
    compare_group("phase-proposal")
}

#[test]
fn next_drops_or_keeps_queued_tickets() -> TestResult<()> { compare_group("queued") }

fn waiting_reads(root: &Path) -> TestResult<NextCase> {
    oracle_cases(root, "queued")?
        .into_iter()
        .find(|case| case.name == "extra-drop")
        .ok_or_else(|| "missing the two queued reads".into())
}

fn queued_reply(root: &Path, case: &NextCase) -> TestResult<Value> {
    let output = run_next(root, &root.join(&case.name), &case.unit, StaffSource::Local)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn record_queued_cells(
    directory: &Path,
    ticket: &str,
    created: &str,
    cells: &[(&str, &str, &str)],
) -> TestResult<()> {
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    ledger.execute(
        "UPDATE tickets SET created_at=?1 WHERE id=?2",
        [created, ticket],
    )?;
    let tip: String = ledger.query_row("SELECT tip FROM sync", [], |row| row.get(0))?;
    for &(rule, path, recorded) in cells {
        let fingerprint = git(
            &directory.join("repo"),
            &["rev-parse", &format!("{tip}:{path}")],
        )?;
        let inserted = ledger.execute(
            r#"INSERT INTO judgments (rule, rule_blob, input_scope, input_fingerprint, path,
                   "commit", verdict, verdict_detail, ticket, worker, recorded_at)
               SELECT pin.key, pin.value, CASE WHEN t.crate=?2 THEN 'crate' ELSE 'file' END,
                      ?1, ?2, ?3, 'clean', '', '0', 'fixture', ?4
               FROM tickets t, json_each(t.rule_blobs) pin WHERE t.id=?5 AND pin.key=?6"#,
            [fingerprint.as_str(), path, &tip, recorded, ticket, rule],
        )?;
        assert_eq!(inserted, 1);
    }
    Ok(())
}

#[test]
fn next_drops_a_read_after_each_cell_has_a_newer_judgment() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-read-");
    let root = fixture.path();
    let case = waiting_reads(root)?;
    record_queued_cells(
        &root.join(&case.name),
        "1",
        TICKET_CREATED,
        &[(NAMES_RULE, ALPHA_LIB, NEWER_JUDGMENT)],
    )?;
    let reply = queued_reply(root, &case)?;
    assert_eq!(
        reply["effects"][0],
        json!({"kind":"ticket_drop","ticket":"1","reason":"each cell has a newer judgment"})
    );
    assert_eq!(reply["ticket"]["id"], "2");
    Ok(())
}

#[test]
fn next_takes_the_second_queued_read_after_the_first_merges() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-merge-");
    let root = fixture.path();
    let case = waiting_reads(root)?;
    let first = queued_reply(root, &case)?;
    assert_eq!(first["ticket"]["id"], "1");
    assert!(
        first["effects"]
            .as_array()
            .ok_or("no effects")?
            .iter()
            .all(|effect| effect["kind"] != "ticket_drop")
    );
    let ledger = Connection::open(root.join(&case.name).join("ledger.sqlite"))?;
    assert_eq!(
        ledger.execute("UPDATE tickets SET state='merged' WHERE id='1'", [])?,
        1
    );
    let second = queued_reply(root, &case)?;
    assert_eq!(second["ticket"]["id"], "2");
    assert_eq!(second["ticket"]["origin"], "retained");
    Ok(())
}

#[test]
fn next_takes_a_read_added_after_the_judgment() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-manual-");
    let root = fixture.path();
    let case = waiting_reads(root)?;
    record_queued_cells(
        &root.join(&case.name),
        "1",
        TICKET_CREATED,
        &[(NAMES_RULE, ALPHA_LIB, EARLIER_TIME)],
    )?;
    assert_eq!(queued_reply(root, &case)?["ticket"]["id"], "1");
    Ok(())
}

#[test]
fn next_takes_a_read_when_only_one_judgment_is_newer() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-mixed-");
    let root = fixture.path();
    let case = waiting_reads(root)?;
    let ledger = Connection::open(root.join(&case.name).join("ledger.sqlite"))?;
    ledger.execute_batch(
        "UPDATE tickets SET files=json_insert(files,'$[#]',(SELECT files->>0 FROM tickets WHERE id='2')) WHERE id='1';
         UPDATE tickets SET state='merged' WHERE id='2';",
    )?;
    record_queued_cells(
        &root.join(&case.name),
        "1",
        TICKET_CREATED,
        &[
            (NAMES_RULE, ALPHA_LIB, NEWER_JUDGMENT),
            (NAMES_RULE, ALPHA_OTHER, EARLIER_TIME),
        ],
    )?;
    assert_eq!(queued_reply(root, &case)?["ticket"]["id"], "1");
    Ok(())
}

#[test]
fn next_drops_structure_after_each_explicit_cell_has_a_newer_judgment() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-structure-");
    let root = fixture.path();
    let case = oracle_cases(root, "reserved-structure-refill-once")?
        .into_iter()
        .find(|case| case.name == "reserved-structure-replacement")
        .ok_or("missing the queued structure ticket")?;
    let directory = root.join(&case.name);
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    ledger.execute(
        "UPDATE tickets SET files=json_insert(files,'$[#]',?1) WHERE id='1'",
        [ALPHA_OTHER],
    )?;
    record_queued_cells(
        &directory,
        "1",
        TICKET_CREATED,
        &[(STRUCTURE_RULE, ALPHA_LIB, NEWER_JUDGMENT)],
    )?;
    let reply = queued_reply(root, &case)?;
    assert_eq!(
        reply["effects"][0],
        json!({"kind":"ticket_drop","ticket":"1","reason":"each cell has a newer judgment"})
    );
    assert_eq!(reply["ticket"]["id"], "2");
    Ok(())
}

#[test]
fn next_keeps_equal_times_with_and_without_fractional_seconds() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-equal-");
    let root = fixture.path();
    let case = waiting_reads(root)?;
    let directory = root.join(&case.name);
    let whole = "2026-01-01T00:00:00+00:00";
    let fractional = "2026-01-01T00:00:00.000000+00:00";
    record_queued_cells(
        &directory,
        "1",
        whole,
        &[(NAMES_RULE, ALPHA_LIB, fractional)],
    )?;
    record_queued_cells(
        &directory,
        "2",
        fractional,
        &[(NAMES_RULE, ALPHA_OTHER, whole)],
    )?;
    let reply = queued_reply(root, &case)?;
    assert_eq!(reply["ticket"]["id"], "1");
    assert!(
        reply["effects"]
            .as_array()
            .ok_or("no effects")?
            .iter()
            .all(|effect| effect["kind"] != "ticket_drop")
    );
    Ok(())
}

#[test]
fn next_checks_only_the_canonical_rule_of_a_listed_ticket() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-listed-");
    let root = fixture.path();
    let [case] = oracle_cases(root, "retained-listed")?
        .try_into()
        .map_err(|_: Vec<NextCase>| "expected one listed ticket")?;
    record_queued_cells(
        &root.join(&case.name),
        "7",
        TICKET_CREATED,
        &[(LISTED_RULE, ALPHA_LIB, NEWER_JUDGMENT)],
    )?;
    assert_eq!(
        queued_reply(root, &case)?["effects"][0],
        json!({"kind":"ticket_drop","ticket":"7","reason":"each cell has a newer judgment"})
    );
    Ok(())
}

#[test]
fn next_checks_the_crate_when_a_structure_ticket_has_no_explicit_cells() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-crate-");
    let root = fixture.path();
    let case = oracle_cases(root, "reserved-structure-refill-once")?
        .into_iter()
        .find(|case| case.name == "reserved-structure-replacement")
        .ok_or("missing the queued structure ticket")?;
    let directory = root.join(&case.name);
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    ledger.execute("UPDATE tickets SET cells='[]' WHERE id='1'", [])?;
    record_queued_cells(
        &directory,
        "1",
        TICKET_CREATED,
        &[(STRUCTURE_RULE, ALPHA, NEWER_JUDGMENT)],
    )?;
    assert_eq!(
        queued_reply(root, &case)?["effects"][0],
        json!({"kind":"ticket_drop","ticket":"1","reason":"each cell has a newer judgment"})
    );
    Ok(())
}

#[test]
fn next_checks_the_second_ticket_before_assigning_the_first_with_two_places() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-two-");
    let root = fixture.path();
    let case = oracle_cases(root, "queued")?
        .into_iter()
        .find(|case| case.name == "extra-kept")
        .ok_or("missing the two-place case")?;
    let ledger = Connection::open(root.join(&case.name).join("ledger.sqlite"))?;
    ledger.execute(
        "UPDATE tickets SET created_at=?1 WHERE id='1'",
        [EARLIER_TIME],
    )?;
    record_queued_cells(
        &root.join(&case.name),
        "2",
        TICKET_CREATED,
        &[(NAMES_RULE, ALPHA_OTHER, NEWER_JUDGMENT)],
    )?;
    let reply = queued_reply(root, &case)?;
    assert_eq!(
        reply["effects"][0],
        json!({"kind":"ticket_drop","ticket":"2","reason":"each cell has a newer judgment"})
    );
    assert_eq!(reply["ticket"]["id"], "1");
    Ok(())
}

fn queued_proposal_reply(status: Option<&str>) -> TestResult<Value> {
    let fixture = test_process::private_directory("cargo-style-queued-decision-");
    let root = fixture.path();
    let [case] = oracle_cases(root, "queued-proposal-drops-extras")?
        .try_into()
        .map_err(|_: Vec<NextCase>| "expected one queued proposal")?;
    let directory = root.join(&case.name);
    let path = directory.join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let issue = directory.join("proposals/decision.md");
    state["proposals"] = json!({});
    if let Some(status) = status {
        let saved = fs::read_to_string(&issue)?;
        let (_, body) = saved.split_once("\n---\n").ok_or("missing proposal body")?;
        let ledger = Connection::open(directory.join("ledger.sqlite"))?;
        let (rule, blob): (String, String) = ledger.query_row(
            "SELECT rule,rule_blob FROM held_findings WHERE build_ticket='7'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        state["proposals"][issue.to_str().ok_or("invalid proposal path")?] = json!({
            "fields": {
                "status": [status], "tags": ["proposal", "style"], "plan": ["approved"],
                "unit": [case.unit], "production_id": [state["production_id"]],
                "style_rule": [rule], "style_crate": [ALPHA], "style_rule_blob": [blob]
            },
            "body": body
        });
        if status == "open" {
            fs::write(&issue, saved.replace("status: open", "status: closed"))?;
        }
    }
    fs::write(path, serde_json::to_vec(&state)?)?;
    queued_reply(root, &case)
}

#[test]
fn next_drops_a_proposal_when_the_supplied_decision_is_closed() -> TestResult<()> {
    let reply = queued_proposal_reply(Some("closed"))?;
    assert_eq!(
        reply["effects"][0],
        json!({"kind":"ticket_drop","ticket":"7","reason":"a decision is closed"})
    );
    assert_eq!(reply["ticket"]["id"], "8");
    Ok(())
}

#[test]
fn next_takes_an_open_supplied_decision_when_the_saved_file_says_closed() -> TestResult<()> {
    assert_eq!(queued_proposal_reply(Some("open"))?["ticket"]["id"], "7");
    Ok(())
}

#[test]
fn next_keeps_a_queued_proposal_without_a_supplied_record() -> TestResult<()> {
    assert_eq!(queued_proposal_reply(None)?["ticket"]["id"], "7");
    Ok(())
}

#[test]
fn next_resumes_assigned_tickets_at_capacity() -> TestResult<()> {
    compare_groups(["resume-capacity", "resume-pending-sync"])
}

#[test]
fn next_waits_for_checkpoint_footprints() -> TestResult<()> { compare_group("merge") }

#[test]
fn next_records_sync_waits_and_rechecks_the_board() -> TestResult<()> {
    compare_groups([
        "sync-tip-state",
        "sync-main-changes",
        "sync-unit-file",
        "sync-second-board",
    ])
}

#[test]
fn next_does_not_register_the_same_wait_after_the_board_read() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-board-");
    let root = fixture.path();
    let case = oracle_cases(root, "sync-second-board")?
        .pop()
        .ok_or("missing board case")?;
    let directory = root.join(case.name);
    let path = directory.join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path)?)?;
    state["board"] = state["board_pass"]["first"].take();
    state["board_pass"] = json!("after_wait");
    fs::write(path, serde_json::to_vec(&state)?)?;
    let output = run_next(root, &directory, &case.unit, case.staff_source)?;
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reply["status"], "selected");
    assert_eq!(reply["effects"][0]["kind"], "advance_ticket_counter");
    Ok(())
}

#[test]
fn next_reports_structure_style_branch_and_family_waits() -> TestResult<()> {
    compare_groups([
        "idle-structure",
        "idle-style-branch",
        "idle-family-and-board",
    ])
}

#[test]
fn next_assigns_stale_structure_after_the_modules_unit_merges_style() -> TestResult<()> {
    compare_group("modules-style-merge")
}

#[test]
fn next_skips_decisions_with_paths_held_by_peer_tickets() -> TestResult<()> {
    compare_group("decision-peer-reservation-paths")
}

#[test]
fn next_assigns_stale_names_after_the_unit_merges_style_and_syncs() -> TestResult<()> {
    compare_group("names-style-merge-then-sync")
}

#[test]
fn next_fault_wait_for_style_and_unit_sync() -> TestResult<()> {
    compare_group("names-wait-for-style-and-unit-sync")
}

#[test]
fn next_fault_require_synced_tip_when_branches_diverge() -> TestResult<()> {
    compare_group("names-synced-tip-with-diverged-branches")
}

#[test]
fn next_fault_reissue_after_crate_inputs_change_at_the_unit_tip() -> TestResult<()> {
    compare_group("names-reissue-after-unit-crate-inputs-change")
}

#[test]
fn next_fault_reissue_judgment_outside_unit_tip() -> TestResult<()> {
    compare_group("names-reissue-judgment-outside-unit")
}

#[test]
fn next_fault_reissue_judgment_outside_style_tip() -> TestResult<()> {
    compare_group("names-reissue-judgment-outside-style")
}

#[test]
fn next_fault_unreadable_candidate_keeps_checkpoint_wait() -> TestResult<()> {
    compare_group("unreadable-candidate-checkpoint")
}

#[test]
fn next_fault_build_turn_reads_after_a_sync_wait() -> TestResult<()> {
    compare_group("build-turn-read-after-sync")
}

#[test]
fn next_fault_structure_ignores_unsynced_source_changes() -> TestResult<()> {
    compare_group("blocking-structure-unsynced")
}

#[test]
fn next_fault_reserved_structure_refills_once() -> TestResult<()> {
    compare_group("reserved-structure-refill-once")
}

#[test]
fn next_fault_fills_one_rule_across_decisions() -> TestResult<()> {
    compare_group("same-rule-batch-exclusions")
}

#[test]
fn next_fault_queued_proposal_waits_for_unreadable_main() -> TestResult<()> {
    compare_group("queued-proposal-unreadable-main")
}

#[test]
fn next_fault_uncertain_queued_proposal_allows_structure() -> TestResult<()> {
    compare_group("structure-after-uncertain-queued-proposal")
}

#[test]
fn next_waits_for_sync_without_a_stored_style_branch() -> TestResult<()> {
    compare_group("names-sync-without-style-branch")
}

#[test]
fn next_builds_approved_decisions() -> TestResult<()> {
    compare_groups([
        "approved-decision-build",
        "queued-proposal-build",
        "build-turn-structure-wait",
        "queued-reads-with-decisions",
    ])
}

#[test]
fn next_fills_decision_batches_to_their_limits() -> TestResult<()> {
    compare_groups([
        "decision-batch-files",
        "decision-batch-lines",
        "decision-batch-secondary-rule",
    ])
}

#[test]
fn next_keeps_a_queued_read_after_assigning_a_proposal() -> TestResult<()> {
    compare_group("queued-proposal-drops-extras")
}

#[test]
fn next_keeps_waits_and_queued_structure_on_a_build_turn() -> TestResult<()> {
    compare_groups(["build-turn-saved-waits", "build-turn-queued-structure"])
}

/// The merged read is the newest ticket row, but its assigned structure successor was issued last.
/// A coverage turn would take the free types read before the approved names decision.
#[test]
fn next_keeps_a_build_turn_after_a_late_predecessor_merge() -> TestResult<()> {
    compare_group("build-turn-merged-predecessor")
}

#[test]
fn next_selects_only_eligible_decisions() -> TestResult<()> {
    compare_groups([
        "decision-owner-and-family",
        "decision-former-store",
        "decision-approval-and-pin",
    ])
}

#[test]
fn next_reports_and_applies_declaration_follow_effects() -> TestResult<()> {
    compare_groups([
        "follow-moved-declaration",
        "follow-withdrawals",
        "follow-missing-body",
        "follow-unapproved-rename",
    ])
}

#[test]
fn next_keeps_unresolved_declarations_filed() -> TestResult<()> {
    compare_groups([
        "left-several-files",
        "left-another-crate",
        "left-missing-declaration",
    ])
}

#[test]
fn next_waives_only_settled_decision_findings() -> TestResult<()> {
    compare_groups([
        "decision-waive-absent-sites",
        "decision-waive-later-judgment",
        "decision-waive-held-judgment",
    ])
}

#[test]
fn next_never_waives_at_a_later_held_judgment() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-next-");
    let root = fixture.path();
    let case = oracle_cases(root, "decision-waive-later-judgment")?
        .into_iter()
        .find(|case| case.name == "judged-again")
        .ok_or("missing the judged-again case")?;
    let ExpectedResult::Parity {
        effects: expected, ..
    } = case.expected
    else {
        return Err("the judged-again case has no expected effects".into());
    };
    let directory = root.join(&case.name);
    let reply = || -> TestResult<Value> {
        let output = run_next(root, &directory, &case.unit, StaffSource::Local)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    // The later judgment of ticket 2 settles the approved finding.
    assert_eq!(reply()?["effects"][0], expected[0]);
    // Ticket 2 records "held", but it has no finding at the cell.
    assert_eq!(
        ledger.execute("UPDATE judgments SET verdict='held' WHERE ticket='2'", [])?,
        1
    );
    let assert_waiting = || -> TestResult<()> {
        let waiting = reply()?;
        let effects = waiting["effects"].as_array().ok_or("missing effects")?;
        assert!(
            effects.iter().all(|effect| effect["kind"] != "waive"),
            "{effects:?}"
        );
        let notes = waiting["notes"].as_array().ok_or("missing notes")?;
        assert!(
            notes.iter().any(|note| note["kind"] == "finding_wait"
                && note["path"] == "crates/alpha/src/lib.rs"
                && note["reason"] == "changed since it was judged"),
            "{notes:?}"
        );
        Ok(())
    };
    assert_waiting()?;

    // A different finding of ticket 2 at the cell is a second fault.
    ledger.execute_batch(
        "CREATE TEMP TABLE newer AS SELECT * FROM held_findings;
         UPDATE newer SET finding_id='0000000000000002',ticket='2',state='waived',proposal='',
             after='u16';
         INSERT INTO held_findings SELECT * FROM newer;",
    )?;
    assert_waiting()
}

#[test]
fn next_checks_decision_scope_rank_structure_and_busy_files() -> TestResult<()> {
    compare_groups(["decision-scope-and-rank", "decision-structure-and-busy"])
}

#[test]
fn next_checks_decision_rank_exemptions() -> TestResult<()> {
    compare_group("decision-rank-exemption")
}

#[test]
fn next_checks_decision_sync_and_footprint() -> TestResult<()> {
    compare_group("decision-unsynced-and-footprint")
}

#[test]
fn next_returns_decision_checkpoint_and_sync_waits() -> TestResult<()> {
    compare_group("decision-wait")
}

#[test]
fn next_checks_queued_structure_with_an_approved_finding() -> TestResult<()> {
    compare_group("queued-structure-decision")
}

#[test]
fn next_waits_for_a_queued_proposal_reference_added_on_main() -> TestResult<()> {
    compare_group("queued-proposal-main-reference")
}

#[test]
fn refused_queued_renames_do_not_block_on_checkpoint_or_sync() -> TestResult<()> {
    compare_group("refused-queued-renames")
}

#[test]
fn next_refuses_invalid_rename_plans_during_selection_and_cleanup() -> TestResult<()> {
    compare_groups(["queued-rename-reused-path", "queued-rename-cleanup"])
}

#[test]
fn next_skips_an_unparsed_rename_when_it_forms_new_work() -> TestResult<()> {
    compare_group("new-proposal-skips-unparsed-rename")
}

/// Write a child commit without changing the fixture's checkout or index.
fn proposal_commit(repo: &Path, parent: &str, files: &[(&str, &str)]) -> TestResult<String> {
    let repository = gix::open(repo)?;
    let parent = repository.find_commit(gix::ObjectId::from_hex(parent.as_bytes())?)?;
    let mut commit = parent.decode()?.into_owned()?;
    let mut tree = repository.edit_tree(commit.tree)?;
    for &(path, text) in files {
        tree.upsert(
            path,
            gix::objs::tree::EntryKind::Blob,
            repository.write_blob(text)?,
        )?;
    }
    commit.tree = tree.write()?.detach();
    commit.parents.clear();
    commit.parents.push(parent.id);
    commit.message = "Prepare proposal files\n".into();
    Ok(repository.write_object(commit)?.to_string())
}

#[test]
fn next_separates_conflicting_file_moves() -> TestResult<()> {
    with_next_fixture("new-proposal-skips-unparsed-rename", |fixture| {
        let db = Connection::open(fixture.directory.join("ledger.sqlite"))?;
        db.execute_batch("PRAGMA synchronous=OFF; PRAGMA journal_mode=MEMORY")?;
        let parent: String = db.query_row("SELECT tip FROM sync", [], |row| row.get(0))?;
        let tip = proposal_commit(
            &fixture.directory.join("repo"),
            &parent,
            &[
                ("crates/alpha/src/third.rs", "fn sample() {}"),
                ("crates/alpha/src/fourth.rs", "fn sample() {}"),
                ("crates/alpha/src/fifth.rs", "fn sample() {}"),
            ],
        )?;
        fixture.sync_to(&tip)?;
        let head = proposal_commit(
            &fixture.directory.join("repo"),
            &tip,
            &[("crates/alpha/src/local.rs/child", "occupied")],
        )?;
        let repo = gix::open(fixture.directory.join("repo"))?;
        repo.reference(
            repo.head_name()?.ok_or("missing unit branch")?,
            gix::ObjectId::from_hex(head.as_bytes())?,
            gix::refs::transaction::PreviousValue::Any,
            "Occupy the rename destination",
        )?;
        let setup = db.unchecked_transaction()?;
        setup.execute_batch(
            "UPDATE held_findings SET after='Rename probe.rs to frame.rs.' WHERE finding_id='63f69650d779282e';
             CREATE TEMP TABLE extra AS SELECT * FROM held_findings WHERE finding_id='ebca579d8012485b';",
        )?;
        for (id, file, kind, after) in [
            ("0000000000000001", "fifth", "type", "u16"),
            (
                "0000000000000006",
                "fifth",
                "rename",
                "Rename fifth.rs to typed.rs.",
            ),
            (
                "0000000000000002",
                "gauge",
                "restructure",
                "Move sample into sample.rs.",
            ),
            (
                "0000000000000003",
                "gauge",
                "restructure",
                "Split gauge.rs into parts.rs.",
            ),
            (
                "0000000000000004",
                "third",
                "rename",
                "Rename third.rs to frame.rs.",
            ),
            (
                "0000000000000005",
                "fourth",
                "rename",
                "Rename fourth.rs to local.rs.",
            ),
        ] {
            setup.execute(
                "UPDATE extra SET finding_id=?,path=?,kind=?,after=?,created_at='2026-12-24'",
                (id, format!("{ALPHA}/src/{file}.rs"), kind, after),
            )?;
            setup.execute("INSERT INTO held_findings SELECT * FROM extra", [])?;
        }
        setup.commit()?;
        let output = fixture.next_without_store()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let reply: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(
            reply["ticket"]["finding_ids"],
            json!([
                "0000000000000001",
                "0000000000000002",
                "0000000000000003",
                "63f69650d779282e"
            ]),
            "{reply}"
        );
        Ok(())
    })
}

#[test]
fn next_ticket_yields_only_independent_module_edits() -> TestResult<()> {
    let directory = test_process::private_directory("cargo-style-yield-");
    let repo = directory.path();
    let repository = gix::init(repo)?;
    let author = gix::actor::SignatureRef {
        name:  "Next Test".into(),
        email: "next@example.invalid".into(),
        time:  "1 +0000",
    };
    let parent = repository
        .commit_as(
            author,
            author,
            "HEAD",
            "base",
            repository.empty_tree().id,
            None::<gix::ObjectId>,
        )?
        .to_string();
    let ledger = repo.join("ledger.sqlite");
    let db = Connection::open(&ledger)?;
    db.execute_batch(
        r#"PRAGMA synchronous=OFF;
           PRAGMA journal_mode=MEMORY;
           BEGIN;
           CREATE TABLE ledger_revision(revision);
           INSERT INTO ledger_revision VALUES(1);
           CREATE TABLE ticket_publications(ticket);
           CREATE TABLE ticket_finding_yields(ticket,finding_id);
           CREATE TABLE finding_needs(finding_id,path);
           CREATE TABLE blocked_finding_needs(finding_id,path);
           CREATE TABLE sync(id,tip);
           INSERT INTO sync VALUES(1,'');
           CREATE TABLE held_findings(finding_id,path,kind,before,after);
           INSERT INTO held_findings VALUES
             ('63f69650d779282e','crates/alpha/src/group/probe.rs','restructure','','Split the file.'),
             ('ebca579d8012485b','crates/alpha/src/group/gauge.rs','restructure','','Split the file.');
           CREATE TABLE tickets(id,state,kind,base,files,finding_ids);
           INSERT INTO tickets VALUES('1','assigned','proposal','','[]','["63f69650d779282e","ebca579d8012485b"]');
           COMMIT;"#,
    )?;
    let request = json!({"operation":"yield_findings","id":"1","named":["63f69650d779282e"]});
    for (visibility, extra, base) in [
        ("", "fn helper() {}", "tip"),
        ("", "mod inline {}", "tip"),
        ("", "", "tip"),
        ("pub(in crate::group) ", "", "tip"),
        ("", "", ""),
    ] {
        let owner = format!("{visibility}mod gauge;\npub mod probe;\n{extra}\n");
        let tip = proposal_commit(
            repo,
            &parent,
            &[
                ("crates/alpha/src/group/mod.rs", &owner),
                ("crates/alpha/src/group/probe.rs", "fn sample() {}"),
                ("crates/alpha/src/group/gauge.rs", "fn sample() {}"),
            ],
        )?;
        let setup = db.unchecked_transaction()?;
        setup.execute("UPDATE sync SET tip=?", [&tip])?;
        setup.execute(
            "UPDATE tickets SET base=?",
            [if base.is_empty() { base } else { &tip }],
        )?;
        setup.commit()?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
        command
            .args(["ticket", "yield-findings", "--repo"])
            .arg(repo)
            .arg("--ledger")
            .arg(&ledger);
        let output =
            TestProcess::start(&mut command)?.output_with_input(&serde_json::to_vec(&request)?)?;
        if extra.is_empty() && !base.is_empty() {
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let plan: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(plan["kept"], json!(["ebca579d8012485b"]));
            assert_eq!(plan["freed"][0]["finding_id"], "63f69650d779282e");
        } else {
            assert!(String::from_utf8_lossy(&output.stderr).contains("frees every finding"));
        }
    }
    Ok(())
}

#[test]
fn next_selects_a_read_after_a_waiver_releases_rank() -> TestResult<()> {
    compare_group("waiver-releases-rank")
}

#[test]
fn next_waits_for_a_reserved_split_destination_named_in_the_finding() -> TestResult<()> {
    compare_group("reserved-split-destination")
}

#[test]
fn next_waits_for_structure_at_crate_source_relative_split_destinations() -> TestResult<()> {
    compare_group("split-destinations-structure")
}

#[test]
fn next_keeps_a_followed_finding_after_its_queued_proposal_drops() -> TestResult<()> {
    compare_group("drop-keeps-followed-finding")
}

#[test]
fn next_follows_a_released_finding_on_the_second_board_read() -> TestResult<()> {
    compare_group("follow-after-queue-drop")
}

#[test]
fn next_rechecks_site_evidence_after_dropping_a_lower_rank_ticket() -> TestResult<()> {
    compare_group("site-after-queue-drop")
}

#[test]
fn next_checks_the_followed_site_before_taking_a_queued_proposal() -> TestResult<()> {
    compare_group("queued-rank-after-follow")
}

#[test]
fn next_keeps_a_queued_proposal_when_another_unit_holds_its_need() -> TestResult<()> {
    compare_group("queued-proposal-blocked-need")
}

#[test]
fn next_keeps_a_queued_rename_when_another_unit_holds_its_destination() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-queued-rename-");
    let root = fixture.path();
    let [case] = oracle_cases(root, "queued-proposal-blocked-need")?
        .try_into()
        .map_err(|_: Vec<NextCase>| "expected one queued proposal")?;
    // Replace the explicit need with a move to the same path. The peer still holds that path.
    let ledger = Connection::open(root.join(&case.name).join("ledger.sqlite"))?;
    assert_eq!(ledger.execute("DELETE FROM blocked_finding_needs", [])?, 1);
    let changed = ledger.execute(
        "UPDATE held_findings SET before='module',after='Rename keep.rs to other.rs.',kind='rename'
         WHERE build_ticket='7'",
        [],
    )?;
    assert_eq!(changed, 1);
    drop(ledger);
    compare_case(root, case)
}

#[test]
fn next_reports_rank_waits_at_a_followed_path() -> TestResult<()> {
    compare_group("rank-notes-after-follow")
}

#[test]
fn next_selects_coverage_on_a_path_released_by_follow() -> TestResult<()> {
    compare_group("coverage-after-follow")
}

#[test]
fn next_selects_a_decision_candidate_at_a_free_followed_path() -> TestResult<()> {
    compare_group("candidates-after-follow")
}

#[test]
fn next_admits_a_decision_when_follow_holds_the_stale_structure_cell() -> TestResult<()> {
    compare_group("stale-structure-after-follow")
}

#[test]
fn next_checks_removal_history_at_a_followed_destination() -> TestResult<()> {
    compare_group("followed-site-removals")
}

#[test]
fn next_checks_a_stored_finding_against_its_commit_history() -> TestResult<()> {
    compare_groups([
        "stored-site-divergent-history",
        "stored-site-removal-and-legacy-history",
    ])
}

#[test]
fn next_checks_the_rule_pin_fingerprint_and_file_scope_of_a_holding_judgment() -> TestResult<()> {
    compare_groups([
        "stored-site-holder-pin-and-fingerprint",
        "stored-site-file-scope",
    ])
}

#[test]
fn next_checks_the_history_of_a_holding_judgment() -> TestResult<()> {
    compare_groups(["stored-site-holder-ancestry", "stored-site-holder-removal"])
}

#[test]
fn next_checks_manifest_and_explicit_inputs_of_a_holding_judgment() -> TestResult<()> {
    compare_groups(["stored-site-manifest-inputs", "stored-site-explicit-inputs"])
}

#[test]
fn next_checks_rule_pins_and_generations_for_a_stored_finding() -> TestResult<()> {
    compare_group("stored-site-pins")
}

#[test]
fn next_reports_rank_for_a_released_finding_without_a_pending_cell() -> TestResult<()> {
    compare_group("rank-after-queue-drop")
}

#[test]
fn next_keeps_the_values_exemption_in_a_spaced_test_attribute() -> TestResult<()> {
    compare_group("spaced-test-attribute")
}

#[test]
fn next_uses_rank_order_for_decision_rank_notes() -> TestResult<()> {
    compare_group("decision-rank-order")
}

#[test]
fn next_reports_each_owned_family_that_waits() -> TestResult<()> {
    // Values and names cells wait for types at one path. No decision member is open.
    with_next_fixture("decision-rank-order", |answers| {
        let ledger = Connection::open(answers.directory.join("ledger.sqlite"))?;
        let waived = ledger.execute("UPDATE held_findings SET state = 'waived'", [])?;
        assert_eq!(waived, 1);
        answers.add_types_rule("docs/alpha/style/types.md")?;
        answers.check_rank_waits(
            &["names", "values"],
            &json!([
                {"kind": "rank_wait", "family": "values", "path": "crates/alpha/src/lib.rs",
                    "higher_family": "types"},
                {"kind": "rank_wait", "family": "names", "path": "crates/alpha/src/lib.rs",
                    "higher_family": "types"},
            ]),
        )
    })?;
    // Only a names decision member waits. Types is the owned family with the highest rank.
    with_next_fixture("rank-notes-after-follow", |answers| {
        answers.check_rank_waits(
            &["names", "types"],
            &json!([
                {"kind": "rank_wait", "family": "names", "path": "crates/alpha/src/other.rs",
                    "higher_family": "values"},
            ]),
        )
    })?;
    // The missing file keeps its names finding. Both paths wait for types.
    with_next_fixture("follow-withdrawals", |answers| {
        answers.add_types_rule("docs/style/types.md")?;
        let ledger = Connection::open(answers.directory.join("ledger.sqlite"))?;
        let inserted = ledger.execute(
            "INSERT INTO held_findings (finding_id, rule, path, line, text, kind, before, after,
             rule_blob, ticket, state, proposal, created_at, updated_at, anchor_commit)
             SELECT 'types-at-old-path', 'local:docs/style/types.md', path, line, text, kind, before,
                    after, rule_blob, ticket, state, '', created_at, updated_at, anchor_commit
             FROM held_findings",
            [],
        )?;
        assert_eq!(inserted, 1);
        answers.check_rank_waits(
            &["names", "types"],
            &json!([
                {"kind": "rank_wait", "family": "names", "path": "crates/alpha/src/lib.rs",
                    "higher_family": "types"},
                {"kind": "rank_wait", "family": "names", "path": "crates/alpha/src/other.rs",
                    "higher_family": "types"},
            ]),
        )
    })
}

#[test]
fn next_skips_a_decision_when_the_rule_link_cannot_be_read() -> TestResult<()> {
    compare_group("refresh-without-origin")
}

#[test]
fn next_uses_the_original_finding_path_for_rank_when_the_queue_is_empty() -> TestResult<()> {
    compare_group("rank-before-unqueued-follow")
}

#[test]
fn next_replays_build_fields_for_a_renamed_declaration() -> TestResult<()> {
    compare_groups([
        "followed-rename-new-build-time",
        "followed-rename-saved-build-time",
    ])
}

#[test]
fn next_refuses_a_missing_pushed_branch_point() -> TestResult<()> {
    compare_group("missing-branch")
}

#[test]
fn next_checks_decision_store_ownership() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-decision-stores-");
    let root = fixture.path();
    for case in oracle_cases(root, "decision-stores")? {
        if case.name == "decision-in-former-store" {
            check_document_history_without_temp(root, &root.join(&case.name), &case.unit)?;
        }
        compare_case(root, case)?;
    }
    Ok(())
}

fn check_document_history_without_temp(
    root: &Path,
    directory: &Path,
    unit: &str,
) -> TestResult<()> {
    let registered = run_next(root, directory, unit, StaffSource::Local)?;
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let _ = git(root, &["init", "-qb", "main"])?;
    let doc = root.join("production.md");
    let current = fs::read_to_string(&doc)?;
    let former = directory.join("former-proposals");
    fs::write(
        &doc,
        format!("{current}\n- **Proposals:** `{}`\n", former.display()),
    )?;
    let _ = git(root, &["add", "--", "production.md"])?;
    let _ = git(root, &["commit", "-qm", "Record the former proposal store"])?;
    fs::write(&doc, current)?;
    let _ = git(
        root,
        &["commit", "-qam", "Remove the former proposal store"],
    )?;
    fs::remove_dir_all(directory.join("showrunners/review-folders"))?;

    let fallback = test_process::output(
        next_command(root, directory, unit, StaffSource::Local)?
            .env("TMPDIR", root.join("missing-temp"))
            .env(STATE_DIRECTORY, root.join("fallback-state")),
    )?;
    assert_eq!(fallback.stderr, registered.stderr);
    assert_eq!(fallback.status, registered.status);
    assert_eq!(fallback.stdout, registered.stdout);
    Ok(())
}

#[test]
fn next_checks_legacy_decision_store_ownership() -> TestResult<()> {
    compare_group("legacy-decision-stores")
}

#[test]
fn next_reads_former_decision_store_without_production_document() -> TestResult<()> {
    compare_group("former-decision-store-without-document")
}

#[test]
fn next_reads_queued_decision_outside_the_stores() -> TestResult<()> {
    compare_group("queued-decision-outside-stores")
}

#[test]
fn next_scans_queued_decision_named_dot_md() -> TestResult<()> {
    compare_group("queued-decision-named-dot-md")
}

#[test]
fn next_skips_symlinked_archive_subdirectories() -> TestResult<()> {
    compare_group("linked-decision-archive")
}

#[test]
fn next_resolves_relative_decision_stores_from_the_checkout() -> TestResult<()> {
    compare_group("relative-decision-store")
}

#[test]
fn next_resolves_relative_decision_stores_with_git_work_tree() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-decision-work-tree-");
    let root = fixture.path();
    for case in oracle_cases(root, "relative-decision-store")? {
        let work_tree = root.join(&case.name).join("repo");
        let store = tempfile::tempdir_in(root)?;
        let _ = compare_case_with_environment(
            root,
            case,
            [
                (STATE_DIRECTORY, store.path()),
                ("GIT_WORK_TREE", &work_tree),
            ],
        )?;
    }
    Ok(())
}

#[test]
fn next_keeps_legacy_decisions_when_staff_has_a_visitor() -> TestResult<()> {
    compare_group("visitor-staff")
}

// Keep the connection open until next finishes so SQLite retains the WAL files.
fn open_wal(directory: &Path) -> TestResult<Connection> {
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    ledger.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE wal_probe (id INTEGER);")?;
    assert!(directory.join("ledger.sqlite-wal").is_file());
    Ok(ledger)
}

#[test]
fn next_reads_wal_with_remote_staff() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-remote-wal-");
    let root = fixture.path();
    let case = oracle_cases(root, "remote-staff")?
        .into_iter()
        .find(|case| case.name == "staff-authority-unreachable")
        .ok_or("missing remote staff case")?;
    let _ledger = open_wal(&root.join(&case.name))?;
    compare_case(root, case)
}

#[test]
fn next_reads_wal_with_an_alternate_home() -> TestResult<()> {
    with_next_fixture("relative-decision-store", |answers| {
        let home = answers.root.join("another-home");
        fs::create_dir(&home)?;
        let _ledger = open_wal(answers.directory)?;
        let output = answers.next_under(&home, &answers.root.join("fresh-state"))?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    })
}

#[test]
fn next_reads_staff_from_the_remote_authority() -> TestResult<()> {
    let fixture = test_process::private_directory("style-remote-change-");
    let root = fixture.path();
    let mut cases = oracle_cases(root, "remote-staff")?;
    let index = cases
        .iter()
        .position(|case| case.name == "legacy-decision-from-natedev")
        .ok_or("missing remote case")?;
    let case = cases.remove(index);
    for other in cases {
        compare_case(root, other)?;
    }
    let directory = root.join(&case.name);
    let unit = case.unit.clone();
    let store = root.join("store");
    let first = compare_case_with_environment(root, case, [(STATE_DIRECTORY, store.as_path())])?;
    assert!(first.status.success());
    let database = Connection::open(store.join("repo/selection.sqlite"))?;
    check_stored_workspace(&database)?;
    fs::remove_file(directory.join("bin/staff-snapshot.json"))?;
    let mut command = next_command(root, &directory, &unit, StaffSource::Remote)?;
    let changed = test_process::output(command.env(STATE_DIRECTORY, &store))?;
    assert!(!changed.status.success());
    assert_eq!(
        changed,
        run_next(root, &directory, &unit, StaffSource::Remote)?
    );
    Ok(())
}

fn check_stored_workspace(database: &Connection) -> TestResult<()> {
    let members: Vec<u8> = database.query_row(
        "SELECT value FROM observed_input WHERE kind='committed_workspace' AND length(stamp)=32",
        [],
        |row| row.get(0),
    )?;
    assert_ne!(
        serde_json::from_slice::<Vec<Value>>(&members)?,
        [] as [serde_json::Value; 0]
    );
    Ok(())
}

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

#[test]
fn next_preserves_the_reply_when_it_removes_the_old_table() -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-next-");
    let root = fixture.path();
    let case = oracle_cases(root, "selected")?
        .into_iter()
        .find(|case| {
            matches!(case.staff_source, StaffSource::Local)
                && matches!(case.expected, ExpectedResult::Parity { .. })
        })
        .ok_or("the selected group has no parity case with local staff")?;
    let answers = NextFixture {
        root,
        directory: &root.join(&case.name),
        unit: &case.unit,
        store: &root.join("store"),
        sync_refs: OnceLock::new(),
    };

    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| answers.next(&case.unit).map_err(|error| error.to_string()));
        let second = scope.spawn(|| answers.next(&case.unit).map_err(|error| error.to_string()));
        (first.join(), second.join())
    });
    let first = first.map_err(|_| "the first cold request panicked")??;
    let second = second.map_err(|_| "the second cold request panicked")??;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(first.stdout, second.stdout, "two cold requests at once");
    let database = answers.database()?;
    database.execute_batch("CREATE TABLE next_answers (unit TEXT PRIMARY KEY, reply BLOB)")?;
    let repeated = answers.next(&case.unit)?;
    assert_eq!(first.status, repeated.status);
    assert_eq!(first.stdout, repeated.stdout);
    assert_eq!(first.stderr, repeated.stderr);
    let remains: bool = database.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='next_answers')",
        [],
        |row| row.get(0),
    )?;
    assert!(!remains);
    Ok(())
}

#[derive(Clone, Copy)]
enum FollowMemoResult {
    Reused,
    Replaced,
    Bypassed,
    Deleted,
}

#[test]
fn a_damaged_follow_memo_result_is_calculated_again() -> TestResult<()> {
    check_damaged_follow_memo("UPDATE follow_memos SET result = CAST('invalid' AS BLOB)")
}

#[test]
fn damaged_follow_memo_reads_are_calculated_again() -> TestResult<()> {
    check_damaged_follow_memo("UPDATE follow_memos SET reads = 'invalid'")
}

fn check_damaged_follow_memo(damage: &str) -> TestResult<()> {
    with_next_fixture("followed-rename-new-build-time", |answers| {
        let fresh = answers.next(answers.unit)?;
        assert!(
            fresh.status.success(),
            "{}",
            String::from_utf8_lossy(&fresh.stderr)
        );
        let original = answers.memo_contents()?;
        let changed = answers.database()?.execute(damage, [])?;
        assert_eq!(changed, 1);
        let reply = answers.next(answers.unit)?;
        assert_eq!(reply.status, fresh.status);
        assert_eq!(reply.stdout, fresh.stdout);
        assert_eq!(reply.stderr, fresh.stderr);
        assert_eq!(answers.memo_contents()?, original);
        Ok(())
    })
}

#[test]
fn follow_memo_reuses_unaffected_synced_tip_reads() -> TestResult<()> {
    with_follow_memo(|answers| {
        let old_tip = answers.memo_tip()?;
        let tip = answers.commit_after(
            &old_tip,
            "Add an unrelated file",
            &[(
                "README.md",
                "note
",
            )],
        )?;
        answers.sync_to(&tip)?;
        answers.check_follow_memo(FollowMemoResult::Reused)?;
        assert_eq!(answers.memo_tip()?, tip);

        let database = Connection::open(answers.directory.join("ledger.sqlite"))?;
        let removed = database.execute("UPDATE held_findings SET state = 'waived'", [])?;
        assert!(removed > 0, "the ledger had no finding to remove");
        answers.check_follow_memo(FollowMemoResult::Deleted)
    })
}

#[test]
fn follow_memo_rejects_a_changed_recorded_source() -> TestResult<()> {
    with_follow_memo(|answers| {
        let path = answers.memo_path()?;
        let source = answers.directory.join("repo").join(&path);
        let text = fs::read_to_string(source)? + "\n// Change a recorded source.\n";
        answers.check_changed_tip_read(&path, &text, Some(json!({"read": "path", "path": path})))
    })
}

#[test]
fn follow_memo_rejects_a_new_file_in_the_crate_folder() -> TestResult<()> {
    with_follow_memo(|answers| {
        answers.check_changed_tip_read(
            "crates/alpha/src/extra.md",
            "New crate file.\n",
            Some(json!({"read": "folder", "folder": "crates/alpha/src"})),
        )
    })
}

#[test]
fn follow_memo_rejects_a_new_occurrence_of_the_recorded_name() -> TestResult<()> {
    with_follow_memo(|answers| {
        answers.check_changed_tip_read(
            "new-probe.rs",
            "struct Parent;\n",
            Some(json!({"read": "name", "name": "Parent", "files": "rust"})),
        )
    })
}

#[test]
fn follow_memo_rejects_a_new_file_at_a_recorded_path() -> TestResult<()> {
    with_follow_memo(|answers| {
        let path = "crates/alpha/src/dependency.rs";
        answers.check_changed_tip_read(
            path,
            "fn dependency() {}\n",
            Some(json!({"read": "path", "path": path})),
        )
    })
}

#[test]
fn follow_memo_rejects_a_changed_rustfmt_toml() -> TestResult<()> {
    with_follow_memo(|answers| {
        answers.check_changed_tip_read(
            "rustfmt.toml",
            "max_width = 95\n",
            Some(json!({"read": "path", "path": "unrelated.md"})),
        )
    })
}

#[test]
fn follow_memo_rejects_a_changed_manifest() -> TestResult<()> {
    with_follow_memo(|answers| {
        let manifest = answers.directory.join("repo/Cargo.toml");
        let text = fs::read_to_string(manifest)? + "\n# Change the manifest.\n";
        let baseline = answers.memo_tip()?;
        answers.check_changed_tip_read("Cargo.toml", &text, None)?;

        // After sync_to returns to the older tip, next leaves one memo and a populated workspace.
        answers.sync_to(&baseline)?;
        answers.run_next_and_mark_follow_memo()?;
        check_stored_workspace(&answers.database()?)
    })
}

#[test]
fn follow_memos_record_the_dependency_for_both_replayed_renames() -> TestResult<()> {
    with_follow_memo(check_replayed_rename_reads)
}

fn check_replayed_rename_reads(answers: &NextFixture<'_>) -> TestResult<()> {
    let path = answers.memo_path()?;
    let dependency = "crates/alpha/src/dependency.rs";
    let tip = answers.commit_after(
        &answers.memo_tip()?,
        "Remove the filed declaration",
        &[
            (&path, "// Declaration removed.\n"),
            (dependency, "struct Renamed;\n"),
        ],
    )?;
    answers.sync_to(&tip)?;
    let ledger = Connection::open(answers.directory.join("ledger.sqlite"))?;
    let inserted = ledger.execute(
        "INSERT INTO tickets (id, unit, kind, family, rule, crate, files, sites, rules,
                              rule_blobs, state, branch, checkpoint, created_at, updated_at)
         SELECT '9991', t.unit, t.kind, t.family, t.rule, t.crate, t.files, t.sites, t.rules,
                t.rule_blobs, 'merged', '', ?1, t.created_at, t.updated_at
         FROM tickets t JOIN held_findings h ON h.ticket = t.id WHERE h.state = 'filed'",
        [&tip],
    )?;
    assert_eq!(inserted, 1);
    let columns = "finding_id, rule, path, line, text, kind, before, after,
                   rule_blob, ticket, state, proposal, created_at, updated_at, anchor_commit";
    let inserted = ledger.execute(
        &format!(
            "INSERT INTO held_findings ({columns})
             SELECT 'memo-built-rename', rule, ?1, 1, 'struct Renamed;', 'rename', 'Old', 'Renamed',
                    rule_blob, '9991', 'built', '', created_at, updated_at, ?2
             FROM held_findings WHERE state = 'filed'"
        ),
        [dependency, &tip],
    )?;
    assert_eq!(inserted, 1);
    let inserted = ledger.execute(
        &format!(
            "INSERT INTO held_findings ({columns})
             SELECT 'memo-replayed-rename', rule, path, line, text, kind, before, after,
                    rule_blob, ticket, state, proposal, created_at, updated_at, anchor_commit
             FROM held_findings WHERE state = 'filed'"
        ),
        [],
    )?;
    assert_eq!(inserted, 1);
    let database = answers.database()?;
    database.execute_batch("DELETE FROM follow_memos")?;
    let output = answers.next(answers.unit)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut statement = database.prepare("SELECT reads FROM follow_memos ORDER BY finding_id")?;
    let reads = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(reads.len(), 2);
    let expected = json!({"read": "path", "path": dependency});
    for record in reads {
        let record: Value = serde_json::from_str(&record)?;
        assert!(
            record["tip"]
                .as_array()
                .ok_or("no tip reads")?
                .contains(&expected),
            "{record}"
        );
    }
    Ok(())
}

#[test]
fn follow_memo_rejects_reverted_path_change() -> TestResult<()> {
    with_follow_memo(|answers| {
        let baseline = answers.memo_tip()?;
        let path = answers.memo_path()?;
        let changed = answers.commit_after(
            &baseline,
            "Change a recorded path",
            &[(&path, "// A transient change.\n")],
        )?;
        let reverted =
            answers.commit_baseline_tree(&baseline, &["-p", &changed, "-m", "Revert"])?;
        answers.check_unproved_history(&baseline, &baseline, &reverted)
    })
}

#[test]
fn follow_memo_rejects_rewritten_history() -> TestResult<()> {
    with_follow_memo(|answers| {
        let baseline = answers.memo_tip()?;
        let rewritten =
            answers.commit_baseline_tree(&baseline, &["-m", "Rewrite without a parent"])?;
        answers.check_unproved_history(&baseline, &rewritten, &baseline)
    })
}

#[test]
fn follow_memo_rejects_invalid_commit() -> TestResult<()> {
    with_follow_memo(|answers| {
        let baseline = answers.memo_tip()?;
        answers.check_unproved_history(&baseline, "invalid commit", &baseline)
    })
}

#[test]
fn follow_memo_rejects_pruned_commit() -> TestResult<()> {
    with_follow_memo(|answers| {
        let baseline = answers.memo_tip()?;
        let pruned = answers.commit_baseline_tree(&baseline, &["-p", &baseline, "-m", "Prune"])?;
        let (prefix, suffix) = pruned.split_at(2);
        fs::remove_file(
            answers
                .directory
                .join("repo/.git/objects")
                .join(prefix)
                .join(suffix),
        )?;
        answers.check_unproved_history(&baseline, &pruned, &baseline)
    })
}

impl NextFixture<'_> {
    fn commit_baseline_tree(&self, baseline: &str, arguments: &[&str]) -> TestResult<String> {
        let tree = format!("{baseline}^{{tree}}");
        let mut args = vec!["commit-tree", &tree];
        args.extend_from_slice(arguments);
        git(&self.directory.join("repo"), &args)
    }

    fn check_unproved_history(&self, baseline: &str, stored: &str, tip: &str) -> TestResult<()> {
        self.sync_to(baseline)?;
        let _ = self.next(self.unit)?;
        self.mark_follow_memo()?;
        self.add_memo_read(json!({"read": "path", "path": self.memo_path()?}))?;
        let changed = self
            .database()?
            .execute("UPDATE follow_memos SET tip = ?1", [stored])?;
        assert_eq!(changed, 1);
        self.sync_to(tip)?;
        self.check_follow_memo(FollowMemoResult::Replaced)
    }
}

#[test]
fn follow_memo_checks_fixed_inputs() -> TestResult<()> {
    with_follow_memo(|answers| {
        let tip = answers.memo_tip()?;
        let repo = answers.directory.join("repo");
        let tree = git(&repo, &["rev-parse", &format!("{tip}^{{tree}}")])?;
        let anchor = git(
            &repo,
            &["commit-tree", &tree, "-p", &tip, "-m", "Fixed anchor"],
        )?;
        let recorded = answers.memo_reads()?;
        let ledger = Connection::open(answers.directory.join("ledger.sqlite"))?;
        let anchor_commit: String =
            ledger.query_row("SELECT anchor_commit FROM held_findings", [], |row| {
                row.get(0)
            })?;
        assert_eq!(
            recorded["fixed"][&anchor_commit],
            json!({"Resolved": anchor_commit})
        );
        let mut extended = recorded.clone();
        extended["fixed"][&anchor] = json!({"Resolved": anchor});
        let changed = answers
            .database()?
            .execute("UPDATE follow_memos SET reads = ?1", [extended.to_string()])?;
        assert_eq!(changed, 1);
        answers.check_follow_memo(FollowMemoResult::Reused)?;
        let (prefix, suffix) = anchor.split_at(2);
        fs::remove_file(repo.join(".git/objects").join(prefix).join(suffix))?;
        answers.check_follow_memo(FollowMemoResult::Replaced)?;
        assert_eq!(answers.memo_reads()?, recorded);

        answers.mark_follow_memo()?;
        let changed = answers
            .database()?
            .execute("UPDATE follow_memos SET program_version = 'old'", [])?;
        assert_eq!(changed, 1);
        answers.check_follow_memo(FollowMemoResult::Replaced)?;

        answers.mark_follow_memo()?;
        let changed = ledger.execute("UPDATE held_findings SET line = line + 1", [])?;
        assert_eq!(changed, 1);
        answers.check_follow_memo(FollowMemoResult::Replaced)?;
        let _ = ledger.execute("UPDATE held_findings SET line = line - 1", [])?;
        let _ = answers.next(answers.unit)?;

        answers.check_built_and_approval_inputs(&ledger)?;
        answers.mark_follow_memo()?;
        let tip = answers.commit_after(
            &tip,
            "Add an independent rule pin",
            &[(
                "docs/style/memo-review.md",
                "---\ntier: E\n---\n# Review the fixture.\n",
            )],
        )?;
        answers.sync_to(&tip)?;
        answers.check_follow_memo(FollowMemoResult::Replaced)
    })
}

#[test]
fn follow_memo_checks_same_tip_ancestry() -> TestResult<()> {
    with_follow_memo(|answers| {
        let repo = answers.directory.join("repo");
        let tip = answers.memo_tip()?;
        let shallow = repo.join(".git/shallow");
        check_stored_workspace(&answers.database()?)?;
        fs::write(
            &shallow,
            format!(
                "{tip}
"
            ),
        )?;
        answers.check_follow_memo(FollowMemoResult::Bypassed)?;
        assert_eq!(answers.memo_tip()?, tip);
        fs::remove_file(shallow)?;
        answers.check_follow_memo(FollowMemoResult::Reused)
    })
}

#[test]
fn follow_memo_rechecks_a_pruned_removal_at_the_same_tip() -> TestResult<()> {
    with_follow_memo(|answers| {
        let repo = answers.directory.join("repo");
        let tip = answers.memo_tip()?;
        let tree = format!("{tip}^{{tree}}");
        let removal = git(&repo, &["commit-tree", &tree, "-p", &tip, "-m", "Removal"])?;
        let ledger = Connection::open(answers.directory.join("ledger.sqlite"))?;
        let inserted = ledger.execute(
            r#"INSERT INTO judgments (rule, rule_blob, input_scope, input_fingerprint, path,
                    "commit", verdict, verdict_detail, ticket, worker, recorded_at)
               SELECT rule, rule_blob, 'file', '', path, ?1, 'removed', '', ticket,
                    'fixture', '2024-01-01' FROM held_findings"#,
            [&removal],
        )?;
        assert_eq!(inserted, 1);
        let filled = answers.next(answers.unit)?;
        assert!(
            filled.status.success(),
            "{}",
            String::from_utf8_lossy(&filled.stderr)
        );
        let reads = answers.memo_reads()?;
        let ancestry = json!({"read": "ancestor", "commit": removal, "ancestor": false});
        assert!(
            reads["tip"]
                .as_array()
                .ok_or("no tip reads")?
                .contains(&ancestry),
            "{reads}"
        );
        answers.mark_follow_memo()?;
        answers.check_follow_memo(FollowMemoResult::Reused)?;

        let (prefix, suffix) = removal.split_at(2);
        fs::remove_file(repo.join(".git/objects").join(prefix).join(suffix))?;
        let warm = answers.next(answers.unit)?;
        let fresh = answers.next_without_store()?;
        assert!(!fresh.status.success());
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stdout, fresh.stdout);
        assert_eq!(warm.stderr, fresh.stderr);
        Ok(())
    })
}

#[test]
fn a_damaged_document_history_is_calculated_again() -> TestResult<()> {
    with_document_history(|answers| {
        answers.record_former_store()?;
        let fresh = answers.next_without_store()?;
        assert!(
            fresh.status.success(),
            "{}",
            String::from_utf8_lossy(&fresh.stderr)
        );
        let changed = answers.database()?.execute(
            "UPDATE document_histories SET folders = 'invalid' WHERE document = ?1",
            [answers.root.join("production.md").to_string_lossy()],
        )?;
        assert_eq!(changed, 1);
        let reply = answers.next(answers.unit)?;
        assert_eq!(reply.status, fresh.status);
        assert_eq!(reply.stdout, fresh.stdout);
        assert_eq!(reply.stderr, fresh.stderr);
        assert_eq!(
            answers.document_history_paths()?,
            BTreeSet::from(["~/historic".to_owned()])
        );
        Ok(())
    })
}

#[test]
fn document_history_rechecks_its_inputs() -> TestResult<()> {
    with_document_history(|answers| {
        let home = answers.root.join("home");
        let alternate = answers.root.join("another-home");
        let first_target = answers.root.join("first-store");
        let second_target = answers.root.join("second-store");
        for folder in [&home, &alternate, &first_target, &second_target] {
            fs::create_dir_all(folder)?;
        }
        symlink(&first_target, home.join("historic"))?;
        symlink(&second_target, alternate.join("historic"))?;
        answers.record_former_store()?;
        let warm = answers.next_under(&alternate, answers.store)?;
        let fresh_store = tempfile::tempdir_in(answers.root)?;
        let fresh = answers.next_under(&alternate, fresh_store.path())?;
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stdout, fresh.stdout);
        assert_eq!(warm.stderr, fresh.stderr);

        fs::remove_file(alternate.join("historic"))?;
        symlink(&first_target, alternate.join("historic"))?;
        let warm = answers.next_under(&alternate, answers.store)?;
        let fresh_store = tempfile::tempdir_in(answers.root)?;
        let fresh = answers.next_under(&alternate, fresh_store.path())?;
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stdout, fresh.stdout);
        assert_eq!(warm.stderr, fresh.stderr);

        Ok(())
    })
}

#[test]
fn document_history_rechecks_shallow_and_ref_inputs() -> TestResult<()> {
    with_document_history(|answers| {
        answers.record_former_store()?;
        let current_tip = git(answers.root, &["rev-parse", "HEAD"])?;
        let shallow = answers.root.join(".git/shallow");
        fs::write(&shallow, format!("{current_tip}\n"))?;
        let warm = answers.next(answers.unit)?;
        let fresh = answers.next_without_store()?;
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stdout, fresh.stdout);
        assert_eq!(warm.stderr, fresh.stderr);
        fs::remove_file(shallow)?;

        answers.check_document_history_ref_change(&current_tip)
    })
}

impl NextFixture<'_> {
    fn record_former_store(&self) -> TestResult<()> {
        let doc = self.root.join("production.md");
        let current = fs::read_to_string(&doc)?;
        fs::write(
            &doc,
            format!(
                "{current}
- **Proposals:** `~/historic`
"
            ),
        )?;
        let _ = git(self.root, &["add", "--", "production.md"])?;
        let _ = git(
            self.root,
            &["commit", "-qm", "Record the former proposal store"],
        )?;
        fs::write(&doc, &current)?;
        let _ = git(
            self.root,
            &["commit", "-qam", "Remove the former store setting"],
        )?;

        let initial = self.next(self.unit)?;
        assert!(
            initial.status.success(),
            "{}",
            String::from_utf8_lossy(&initial.stderr)
        );
        let history: String = self.database()?.query_row(
            "SELECT folders FROM document_histories WHERE document = ?1",
            [&doc.to_string_lossy()],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<Value>(&history)?,
            json!(["~/historic"])
        );
        Ok(())
    }

    fn check_document_history_ref_change(&self, current_tip: &str) -> TestResult<()> {
        let next_tip = git(
            self.root,
            &[
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                current_tip,
                "-m",
                "Move the log input ref",
            ],
        )?;
        let raced = self.read_during_history_ref_change(&next_tip, "")?;
        let fresh = self.next_without_store()?;
        assert_eq!(raced.status, fresh.status);
        assert_eq!(raced.stdout, fresh.stdout);
        assert_eq!(raced.stderr, fresh.stderr);
        assert_eq!(git(self.root, &["rev-parse", "HEAD"])?, next_tip);
        let rows: i64 =
            self.database()?
                .query_row("SELECT count(*) FROM document_histories", [], |row| {
                    row.get(0)
                })?;
        assert_eq!(rows, 0, "a ref move during the log read stored a history");
        Ok(())
    }

    fn read_during_history_ref_change(&self, next_tip: &str, restore: &str) -> TestResult<Output> {
        self.database()?
            .execute_batch("DELETE FROM document_histories")?;
        let bin = self.root.join("git-wrapper");
        fs::create_dir(&bin)?;
        let git_script = bin.join("git");
        fs::write(
            &git_script,
            r#"#!/bin/sh
export PATH="$FIXTURE_GIT_PATH"
if [ "$1" = "-C" ] && [ "$2" = "$FIXTURE_DOC_REPO" ] &&
    { [ "$3" = "log" ] || [ "$4" = "log" ]; }; then
    git -C "$2" update-ref refs/heads/main "$FIXTURE_LOG_REF" || exit
    if [ -n "$FIXTURE_LOG_RESTORE" ]; then
        git "$@"
        status=$?
        git -C "$2" update-ref refs/heads/main "$FIXTURE_LOG_RESTORE" || exit
        printf '%s\n' "$FIXTURE_LOG_REF" > "$FIXTURE_DOC_REPO/log-race"
        exit "$status"
    fi
fi
exec git "$@"
"#,
        )?;
        fs::set_permissions(&git_script, fs::Permissions::from_mode(0o700))?;
        let path = env::var_os("PATH").ok_or("PATH is unset")?;
        let search_path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&path)))?;
        let mut command = next_command(self.root, self.directory, self.unit, StaffSource::Local)?;
        Ok(test_process::output(
            command
                .env(STATE_DIRECTORY, self.store)
                .env("PATH", search_path)
                .env("FIXTURE_GIT_PATH", path)
                .env("FIXTURE_DOC_REPO", self.root)
                .env("FIXTURE_LOG_REF", next_tip)
                .env("FIXTURE_LOG_RESTORE", restore),
        )?)
    }
}

#[test]
fn document_history_reads_the_pinned_commits_during_a_ref_race() -> TestResult<()> {
    with_document_history(|answers| {
        let head = answers.commit_document_baseline()?;
        let other = answers.commit_document_path("intervening-store")?;
        let _ = git(answers.root, &["reset", "--hard", "-q", &head])?;
        let expected = answers.next(answers.unit)?;
        assert!(
            expected.status.success(),
            "{}",
            String::from_utf8_lossy(&expected.stderr)
        );
        let raced = answers.read_during_history_ref_change(&other, &head)?;
        assert_eq!(
            fs::read_to_string(answers.root.join("log-race"))?.trim(),
            other
        );
        assert_eq!(git(answers.root, &["rev-parse", "HEAD"])?, head);
        assert_eq!(raced.status, expected.status);
        assert_eq!(raced.stdout, expected.stdout);
        assert_eq!(raced.stderr, expected.stderr);
        assert_eq!(answers.document_history_paths()?, BTreeSet::new());
        Ok(())
    })
}

#[test]
fn document_history_rechecks_patch_inputs() -> TestResult<()> {
    check_patch_inputs(".git/info/attributes")
}

#[test]
fn document_history_rechecks_global_patch_inputs() -> TestResult<()> {
    check_patch_inputs("global-attributes")
}

fn check_patch_inputs(path: &str) -> TestResult<()> {
    with_document_history(|answers| {
        let head = answers.commit_document_baseline()?;
        let former = answers.commit_document_path("historic-store")?;
        let _ = git(answers.root, &["update-ref", "refs/heads/former", &former])?;
        let _ = git(answers.root, &["reset", "--hard", "-q", &head])?;
        let attributes = answers.root.join(path);
        let global = answers.root.join("global-attributes");
        let _ = git(
            answers.root,
            &[
                "config",
                "core.attributesFile",
                global.to_str().ok_or("attribute path is not UTF-8")?,
            ],
        )?;
        let expected = BTreeSet::from(["~/historic-store".to_owned()]);
        fs::create_dir_all(attributes.parent().ok_or("no attributes folder")?)?;
        let output = answers.next(answers.unit)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(answers.document_history_paths()?, expected);
        fs::write(&attributes, "production.md -diff\n")?;
        let warm = answers.next(answers.unit)?;
        let fresh = answers.next_without_store()?;
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stdout, fresh.stdout);
        assert_eq!(warm.stderr, fresh.stderr);
        assert_eq!(answers.document_history_paths()?, BTreeSet::new());
        Ok(())
    })
}

impl NextFixture<'_> {
    fn commit_document_baseline(&self) -> TestResult<String> {
        let _ = git(self.root, &["add", "--", "production.md"])?;
        let _ = git(self.root, &["commit", "-qm", "Record the current document"])?;
        git(self.root, &["rev-parse", "HEAD"])
    }

    fn commit_document_path(&self, folder: &str) -> TestResult<String> {
        let doc = self.root.join("production.md");
        let text = fs::read_to_string(&doc)?;
        fs::write(&doc, format!("{text}\n- **Proposals:** `~/{folder}`\n"))?;
        let _ = git(self.root, &["add", "--", "production.md"])?;
        let _ = git(self.root, &["commit", "-qm", "Record a proposal store"])?;
        git(self.root, &["rev-parse", "HEAD"])
    }

    fn document_history_paths(&self) -> TestResult<BTreeSet<String>> {
        let paths: String = self.database()?.query_row(
            "SELECT folders FROM document_histories WHERE document = ?1",
            [self.root.join("production.md").to_string_lossy()],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&paths)?)
    }
}

#[test]
fn follow_memo_keeps_outside_refusal_evidence() -> TestResult<()> {
    with_follow_memo_case("left-missing-declaration", |answers| {
        let reply: Value = serde_json::from_slice(&answers.next_without_store()?.stdout)?;
        let notes = reply["notes"].as_array().ok_or("no follow notes")?;
        let note = notes
            .iter()
            .find(|note| note["kind"] == "follow")
            .ok_or("no follow note")?;
        assert_eq!(
            note["outcome"]["declaration"]["status"],
            "declaration_gone_from_file"
        );
        assert_eq!(note["outside_refusal"]["proof"]["status"], "not_proven");
        let database = answers.database()?;
        let stored: Vec<u8> =
            database.query_row("SELECT result FROM follow_memos", [], |row| row.get(0))?;
        let memo: Value = serde_json::from_slice(&stored)?;
        let refusal = &memo["outside_refusal"];
        let mut note_proof = refusal["proof"].clone();
        if let Some(items) = refusal["proof"]["candidates"]["items"].as_array() {
            let mut check_counts = BTreeMap::<&str, usize>::new();
            let mut no_checks = 0;
            for item in items {
                let checks = item["checks"].as_array().ok_or("no candidate checks")?;
                no_checks += usize::from(checks.is_empty());
                let distinct_checks = checks
                    .iter()
                    .map(|check| check.as_str().ok_or("invalid candidate check"))
                    .collect::<Result<BTreeSet<_>, _>>()?;
                for check in distinct_checks {
                    *check_counts.entry(check).or_default() += 1;
                }
            }
            note_proof["candidates"] = json!({
                "kind": "examined_candidates",
                "total": items.len(),
                "passed": no_checks,
                "check_counts": check_counts,
                "no_checks": no_checks,
            });
        } else {
            assert_eq!(note_proof["candidates"]["kind"], "no_candidates");
        }
        assert_eq!(note_proof, note["outside_refusal"]["proof"]);
        assert!(refusal.get("summary").is_none());
        database.execute(
            "UPDATE follow_memos SET result = CAST(
                 json_set(CAST(result AS TEXT), '$.outside_refusal.summary', 'stale summary')
                 AS BLOB
             )",
            [],
        )?;
        drop(database);
        answers.check_follow_memo(FollowMemoResult::Reused)
    })
}

fn with_follow_memo(check: impl FnOnce(&NextFixture<'_>) -> TestResult<()>) -> TestResult<()> {
    with_follow_memo_case("followed-rename-new-build-time", check)
}

fn with_follow_memo_case(
    group: &str,
    check: impl FnOnce(&NextFixture<'_>) -> TestResult<()>,
) -> TestResult<()> {
    with_next_fixture(group, |answers| {
        answers.run_next_and_mark_follow_memo()?;
        check(answers)
    })
}

fn with_document_history(check: impl FnOnce(&NextFixture<'_>) -> TestResult<()>) -> TestResult<()> {
    // Exercise production.md through a decision scan without a declaration rename.
    with_next_fixture("linked-decision-archive", check)
}

fn with_next_fixture(
    group: &str,
    check: impl FnOnce(&NextFixture<'_>) -> TestResult<()>,
) -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-next-");
    let root = fixture.path();
    let case = oracle_cases(root, group)?
        .into_iter()
        .next()
        .ok_or("no next fixture")?;
    let answers = NextFixture {
        root,
        directory: &root.join(&case.name),
        unit: &case.unit,
        store: &root.join("store"),
        sync_refs: OnceLock::new(),
    };
    Connection::open(answers.directory.join("ledger.sqlite"))?.execute_batch(
        "CREATE TABLE IF NOT EXISTS ledger_revision (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL);
         INSERT OR IGNORE INTO ledger_revision VALUES (1, 1);",
    )?;
    check(&answers)
}

impl NextFixture<'_> {
    fn check_built_and_approval_inputs(&self, ledger: &Connection) -> TestResult<()> {
        let proposal: String = ledger.query_row(
            "SELECT proposal FROM held_findings WHERE state = 'filed'",
            [],
            |row| row.get(0),
        )?;
        let proposal = PathBuf::from(proposal);
        let prior = proposal.with_file_name("memo-approval.md");
        let approved = fs::read_to_string(&proposal)?;
        let assignment = format!("unit: {}\n", self.unit);
        assert!(approved.contains(&assignment));
        fs::write(&prior, approved.replace(&assignment, ""))?;
        for (id, created) in [
            ("memo-built-first", "2020-01-01"),
            ("memo-built-second", "2020-01-02"),
        ] {
            let inserted = ledger.execute(
                "INSERT INTO held_findings (finding_id, rule, path, line, text, kind, before, after,
                 rule_blob, ticket, state, proposal, created_at, updated_at, anchor_commit)
                 SELECT ?1, rule, path, line, text, 'restructure', before, after, rule_blob, ticket, 'built',
                        ?2, ?3, updated_at, anchor_commit FROM held_findings WHERE state = 'filed'",
                [id, prior.to_str().ok_or("proposal path is not UTF-8")?, created],
            )?;
            assert_eq!(inserted, 1);
        }
        self.mark_follow_memo()?;
        self.check_follow_memo(FollowMemoResult::Replaced)?;

        self.mark_follow_memo()?;
        let moved = ledger.execute(
            "UPDATE held_findings SET created_at = '2020-01-03' WHERE finding_id = 'memo-built-first'", [],
        )?;
        assert_eq!(moved, 1);
        self.check_follow_memo(FollowMemoResult::Replaced)?;

        self.mark_follow_memo()?;
        fs::write(prior, approved)?;
        self.check_follow_memo(FollowMemoResult::Replaced)
    }

    fn next_under(&self, home: &Path, state: &Path) -> TestResult<Output> {
        let mut command = next_command(self.root, self.directory, self.unit, StaffSource::Local)?;
        Ok(test_process::output(
            command.env("HOME", home).env(STATE_DIRECTORY, state),
        )?)
    }

    fn memo_tip(&self) -> TestResult<String> {
        Ok(self
            .database()?
            .query_row("SELECT tip FROM follow_memos", [], |row| row.get(0))?)
    }

    fn memo_path(&self) -> TestResult<String> {
        let ledger = Connection::open(self.directory.join("ledger.sqlite"))?;
        Ok(ledger.query_row("SELECT path FROM held_findings", [], |row| row.get(0))?)
    }

    fn memo_contents(&self) -> TestResult<(Vec<u8>, String)> {
        Ok(self
            .database()?
            .query_row("SELECT result, reads FROM follow_memos", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?)
    }

    fn memo_reads(&self) -> TestResult<Value> {
        let reads: String =
            self.database()?
                .query_row("SELECT reads FROM follow_memos", [], |row| row.get(0))?;
        Ok(serde_json::from_str(&reads)?)
    }

    fn add_memo_read(&self, read: Value) -> TestResult<()> {
        let mut reads = self.memo_reads()?;
        reads["tip"]
            .as_array_mut()
            .ok_or("no tip reads")?
            .push(read);
        let changed = self
            .database()?
            .execute("UPDATE follow_memos SET reads = ?1", [reads.to_string()])?;
        assert_eq!(changed, 1);
        Ok(())
    }

    #[track_caller]
    fn run_next_and_mark_follow_memo(&self) -> TestResult<()> {
        let output = self.next(self.unit)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.mark_follow_memo()
    }

    fn mark_follow_memo(&self) -> TestResult<()> {
        let changed = self.database()?.execute(
            "UPDATE follow_memos SET result = CAST(json_set(CAST(result AS TEXT), '$.memo_probe', 1) AS BLOB)",
            [],
        )?;
        assert_eq!(changed, 1, "one memo for the followed finding");
        Ok(())
    }

    #[track_caller]
    fn check_changed_tip_read(
        &self,
        path: &str,
        text: &str,
        read: Option<Value>,
    ) -> TestResult<()> {
        let baseline = self.memo_tip()?;
        if let Some(read) = read {
            self.add_memo_read(read)?;
        }
        check_stored_workspace(&self.database()?)?;
        let tip = self.commit_after(&baseline, "Change a memo input", &[(path, text)])?;
        self.sync_to(&tip)?;
        self.check_follow_memo(FollowMemoResult::Replaced)
    }

    #[track_caller]
    fn check_follow_memo(&self, expected: FollowMemoResult) -> TestResult<()> {
        let (warm, fresh) = self.next_pair()?;
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stderr, fresh.stderr);
        assert_eq!(warm.stdout, fresh.stdout);
        let database = self.database()?;
        let (rows, marked): (i64, i64) = database.query_row(
            "SELECT count(*), count(json_extract(CAST(result AS TEXT), '$.memo_probe')) FROM follow_memos",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        match expected {
            FollowMemoResult::Reused | FollowMemoResult::Bypassed => {
                assert_eq!((rows, marked), (1, 1));
            },
            FollowMemoResult::Replaced => assert_eq!(
                (rows, marked),
                (1, 0),
                "{}",
                String::from_utf8_lossy(&warm.stderr)
            ),
            FollowMemoResult::Deleted => assert_eq!((rows, marked), (0, 0)),
        }
        Ok(())
    }

    fn sync_to(&self, tip: &str) -> TestResult<()> {
        let repo = self.directory.join("repo");

        if self.sync_refs.get().is_none() {
            let branches = ["refs/heads/main", "refs/heads/style/main"];
            let remotes = ["refs/remotes/origin/main", "refs/remotes/origin/style/main"];
            let listed = git(
                &repo,
                &[
                    "for-each-ref",
                    "--format=%(HEAD)%(refname)",
                    "refs/heads",
                    "refs/remotes/origin",
                ],
            )?;
            let mut names = branches.map(String::from).to_vec();
            // Git rejects two updates to the same branch through HEAD and its full name.
            if !listed.lines().any(|line| {
                line.strip_prefix('*')
                    .is_some_and(|name| branches.contains(&name))
            }) {
                names.push("HEAD".to_owned());
            }
            for name in remotes {
                if listed.lines().any(|line| line.trim() == name) {
                    names.push(name.to_owned());
                }
            }
            let _ = self.sync_refs.set(names);
        }
        let mut input = String::new();
        for name in self.sync_refs.get().ok_or("missing sync refs")? {
            writeln!(input, "update {name} {tip}")?;
        }
        let output = TestProcess::start(
            test_process::git_command()
                .arg("-C")
                .arg(&repo)
                .args(["update-ref", "--stdin"]),
        )?
        .output_with_input(input.as_bytes())?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }
        let _ = git(&repo, &["reset", "--hard", "-q", tip])?;
        let ledger = Connection::open(self.directory.join("ledger.sqlite"))?;
        let updated = ledger.execute("UPDATE sync SET tip = ?1", [tip])?;
        assert_eq!(updated, 1);
        Ok(())
    }

    fn commit_after(
        &self,
        parent: &str,
        message: &str,
        files: &[(&str, &str)],
    ) -> TestResult<String> {
        let repo = self.directory.join("repo");
        let _ = git(&repo, &["reset", "--hard", "-q", parent])?;
        for &(path, text) in files {
            let file = repo.join(path);
            if let Some(directory) = file.parent() {
                fs::create_dir_all(directory)?;
            }
            fs::write(&file, text)?;
            let _ = git(&repo, &["add", "--", path])?;
        }
        let tree = git(&repo, &["write-tree"])?;
        git(&repo, &["commit-tree", &tree, "-p", parent, "-m", message])
    }
}

struct NextFixture<'a> {
    root:      &'a Path,
    directory: &'a Path,
    unit:      &'a str,
    store:     &'a Path,
    sync_refs: OnceLock<Vec<String>>,
}

impl NextFixture<'_> {
    fn next(&self, unit: &str) -> TestResult<Output> {
        let mut command = next_command(self.root, self.directory, unit, StaffSource::Local)?;
        Ok(test_process::output(
            command.env(STATE_DIRECTORY, self.store),
        )?)
    }

    fn next_pair(&self) -> TestResult<(Output, Output)> {
        let mut command = next_command(self.root, self.directory, self.unit, StaffSource::Local)?;
        let warm = TestProcess::start(command.env(STATE_DIRECTORY, self.store))?;
        let fresh = self.next_without_store()?;
        Ok((warm.output_with_input(&[])?, fresh))
    }

    fn next_without_store(&self) -> TestResult<Output> {
        run_next(self.root, self.directory, self.unit, StaffSource::Local)
    }

    /// Commit a types rule at `path` and move each branch and the synced tip to the commit.
    fn add_types_rule(&self, path: &str) -> TestResult<()> {
        let ledger = Connection::open(self.directory.join("ledger.sqlite"))?;
        let synced: String = ledger.query_row("SELECT tip FROM sync", [], |row| row.get(0))?;
        let tip = self.commit_after(
            &synced,
            "Add a types rule",
            &[(
                path,
                "---\ntier: C\nfamily: types\ninput_scope: file\n---\n\nUse the fixture rule types.\n",
            )],
        )?;
        self.sync_to(&tip)
    }

    /// Give the unit these families in all crates, then compare the rank waits in the reply.
    #[track_caller]
    fn check_rank_waits(&self, families: &[&str], expected: &Value) -> TestResult<()> {
        let path = self.directory.join("state.json");
        let mut state: Value = serde_json::from_slice(&fs::read(&path)?)?;
        state["families"] = json!(families);
        for &family in families {
            state["family_pilot_scopes"][family] = json!({"kind": "all_crates"});
        }
        fs::write(&path, serde_json::to_vec(&state)?)?;
        let output = self.next_without_store()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut reply: Value = serde_json::from_slice(&output.stdout)?;
        let notes = reply["notes"].as_array_mut().ok_or("missing notes")?;
        notes.retain(|note| note["kind"] == "rank_wait");
        assert_eq!(reply["notes"], *expected);
        Ok(())
    }

    fn database(&self) -> TestResult<Connection> {
        Ok(Connection::open(self.store.join("repo/selection.sqlite"))?)
    }
}

fn git(repository: &Path, arguments: &[&str]) -> TestResult<String> {
    let output = test_process::output(
        test_process::git_command()
            .arg("-C")
            .arg(repository)
            .args(arguments)
            .env("GIT_AUTHOR_NAME", "Next Test")
            .env("GIT_AUTHOR_EMAIL", "next@example.invalid")
            .env("GIT_COMMITTER_NAME", "Next Test")
            .env("GIT_COMMITTER_EMAIL", "next@example.invalid"),
    )?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn compare_groups<const N: usize>(groups: [&str; N]) -> TestResult<()> {
    groups.into_iter().try_for_each(compare_group)
}

fn compare_group(group: &str) -> TestResult<()> {
    let fixture = test_process::private_directory("cargo-style-next-");
    let root = fixture.path();
    for case in oracle_cases(root, group)? {
        compare_case(root, case)?;
    }
    Ok(())
}

/// Build the fixtures of one oracle group under `root` and return its cases.
fn oracle_cases(root: &Path, group: &str) -> TestResult<Vec<NextCase>> {
    fs::create_dir(root.join("home"))?;
    let output = support::restore(root, &format!("next/{group}"))?;
    assert!(
        output.status.success(),
        "Python next oracle ({group}): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: Vec<NextCase> = serde_json::from_slice(&output.stdout)?;
    // Prepare remote settings before the read-only check records the case files.
    for case in &cases {
        if matches!(
            case.staff_source,
            StaffSource::Remote | StaffSource::RemoteNamedHome(_) | StaffSource::RemoteEmptyHome(_)
        ) {
            fs::copy(
                root.join("home/.claude/config/build_folders.conf"),
                root.join(&case.name).join("config/build_folders.conf"),
            )?;
        }
    }
    assert!(
        !cases.is_empty(),
        "Python returned no next cases for {group}"
    );
    Ok(cases)
}

fn compare_case(root: &Path, case: NextCase) -> TestResult<()> {
    let store = tempfile::tempdir_in(root)?;
    let _ = compare_case_with_environment(root, case, [(STATE_DIRECTORY, store.path())])?;
    Ok(())
}

// Some saved rank waits omit the waiting family. Fill it from the unit's ordered ranks.
fn add_waiting_family(directory: &Path, notes: &mut [Value]) -> TestResult<()> {
    let omits_family = |note: &Value| note["kind"] == "rank_wait" && note.get("family").is_none();
    if !notes.iter().any(omits_family) {
        return Ok(());
    }
    let state: Value = serde_json::from_slice(&fs::read(directory.join("state.json"))?)?;
    let families = state["families"].as_array().ok_or("missing families")?;
    let family = ["types", "values", "names", "modules"]
        .into_iter()
        .find(|name| families.contains(&json!(name)))
        .ok_or("missing waiting family")?;
    for note in notes.iter_mut().filter(|note| omits_family(note)) {
        note["family"] = json!(family);
    }
    Ok(())
}

fn compare_case_with_environment<'a>(
    root: &Path,
    case: NextCase,
    environment: impl IntoIterator<Item = (&'a str, &'a Path)>,
) -> TestResult<Output> {
    let NextCase {
        name,
        unit,
        staff_source,
        decisions_read,
        expected,
    } = case;
    let directory = root.join(&name);
    let mut command = next_command(root, &directory, &unit, staff_source)?;
    let output = run_read_only_next(command.envs(environment), &directory, &name)?;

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
        return Ok(output);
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
    check_decisions_read(&name, &mut reply, decisions_read)?;
    // The saved selection cases contain only classified rules.
    if reply.get("status") == Some(&json!("selected")) {
        assert_eq!(reply.remove("unclassified"), Some(json!(0)), "{name}");
    }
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
            observed: mut expected_observed,
            before,
            after,
            effects: expected,
            notes: mut expected_notes,
        } => {
            assert_eq!(Value::Object(reply), outcome, "{name} outcome");
            expected_observed["ledger_revision"] =
                observed_revision(&directory.join("ledger.sqlite"))?;
            assert_eq!(observed, expected_observed, "{name} observed data");
            assert_eq!(effects, Value::Array(expected), "{name} effects");
            add_waiting_family(&directory, &mut expected_notes)?;
            assert_eq!(notes, Value::Array(expected_notes), "{name} notes");
            before.assert_decision_files()?;
            let effects = serde_json::from_value::<Vec<Effect>>(effects)?;
            assert_eq!(
                before.apply(effects, &directory)?,
                *after,
                "{name} final state"
            );
        },
        ExpectedResult::OutcomeOnly { outcome } => {
            assert_eq!(Value::Object(reply), outcome, "{name} outcome");
            assert_eq!(effects, json!([]), "{name} effects");
        },
        ExpectedResult::SyncWait { reason_prefix } => {
            check_sync_wait(&name, &unit, &reply, &effects, &reason_prefix)?;
        },
        ExpectedResult::Refusal { .. } => return Err("a refusal cannot return a reply".into()),
    }
    Ok(output)
}

fn check_sync_wait(
    name: &str,
    unit: &str,
    reply: &Map<String, Value>,
    effects: &Value,
    reason_prefix: &str,
) -> TestResult<()> {
    assert_eq!(reply["status"], "sync_wait", "{name}: {reply:?}");
    let reason = reply["reason"]
        .as_str()
        .ok_or("expected a sync wait reason")?;
    assert!(reason.starts_with(reason_prefix), "{name}: {reason}");
    assert_eq!(
        effects,
        &json!([{"kind": "wait_for_sync", "unit": unit}]),
        "{name}"
    );
    Ok(())
}

fn check_decisions_read(
    name: &str,
    reply: &mut Map<String, Value>,
    expected: Option<Vec<DecisionRead>>,
) -> TestResult<()> {
    let reads: Vec<DecisionRead> = serde_json::from_value(
        reply
            .remove("decisions_read")
            .ok_or("missing decisions_read")?,
    )?;
    assert!(
        reads.windows(2).all(|pair| pair[0].path < pair[1].path),
        "{name}"
    );
    if let Some(expected) = expected {
        assert_eq!(reads, expected, "{name} decisions read");
    }
    Ok(())
}

fn run_read_only_next(command: &mut Command, directory: &Path, name: &str) -> TestResult<Output> {
    let mut before = BTreeMap::new();
    read_entries(directory, &mut before)?;
    let output = test_process::output(command)?;
    let mut after = BTreeMap::new();
    read_entries(directory, &mut after)?;
    assert!(after == before, "{name}: next changed its input files");
    Ok(output)
}

fn run_next(
    root: &Path,
    directory: &Path,
    unit: &str,
    staff_source: StaffSource,
) -> TestResult<Output> {
    next_with_fresh_state(
        root,
        &mut next_command(root, directory, unit, staff_source)?,
    )
}

fn next_with_fresh_state(root: &Path, command: &mut Command) -> TestResult<Output> {
    let state = tempfile::tempdir_in(root)?;
    Ok(test_process::output(
        command.env(STATE_DIRECTORY, state.path()),
    )?)
}

fn next_command(
    root: &Path,
    directory: &Path,
    unit: &str,
    staff_source: StaffSource,
) -> TestResult<Command> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    next_command::prepare(&mut command, root, directory, unit)?;
    configure_staff(&mut command, directory, staff_source)?;
    Ok(command)
}

fn configure_staff(command: &mut Command, directory: &Path, source: StaffSource) -> TestResult<()> {
    let (home, config_directory) = match source {
        StaffSource::Local => return Ok(()),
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
    fn assert_decision_files(&self) -> TestResult<()> {
        for (path, bytes) in &self.decision_files {
            assert_eq!(
                &fs::read(path)?,
                bytes,
                "{} before selection",
                path.display()
            );
        }
        Ok(())
    }

    fn apply(mut self, effects: Vec<Effect>, directory: &Path) -> TestResult<Self> {
        for (index, effect) in effects.into_iter().enumerate() {
            // Match the replay clock in next/oracle.py.
            let updated_at = format!("2100-01-01T00:00:00.{index:06}+00:00");
            match effect {
                Effect::AdvanceTicketCounter { value } => {
                    assert!(
                        value > self.ticket_counter,
                        "ticket counter did not increase"
                    );
                    self.ticket_counter = value;
                },
                Effect::TicketAdd { row } => self.add_ticket(row, &updated_at)?,
                Effect::TicketAssign { ticket, branch } => {
                    let row = self.queued_ticket(&ticket)?;
                    let branch = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
                    row["state"] = json!("assigned");
                    row["branch"] = json!(format!("refs/heads/{branch}"));
                },
                Effect::TicketDrop { ticket } => {
                    self.drop_ticket(&ticket, &updated_at)?;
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
                Effect::FollowDeclarations { tip, outcomes } => {
                    for reading in outcomes {
                        let row = self.finding(&reading.finding_id)?;
                        row.follow(&tip, reading, &updated_at)?;
                    }
                },
                Effect::Waive { finding_ids, .. } => {
                    self.waive(directory, index, &finding_ids, &updated_at)?;
                },
                Effect::Close { issue, reason } => {
                    self.decision_commands.push(vec![
                        "close".into(),
                        issue,
                        "--reason".into(),
                        reason,
                    ]);
                },
                Effect::Refresh { issue, parent } => {
                    let saved = self
                        .decision_files
                        .get_mut(Path::new(&issue))
                        .ok_or_else(|| format!("missing decision {issue}"))?;
                    *saved = recorded_result(directory, index)?;
                    self.decision_commands.push(vec![
                        "refresh".into(),
                        issue,
                        "--parent".into(),
                        parent,
                    ]);
                },
                Effect::Start { issue } => self.decision_commands.push(vec!["start".into(), issue]),
                Effect::Renumber => self.decision_commands.push(vec!["renumber".into()]),
            }
        }
        Ok(self)
    }

    fn drop_ticket(&mut self, ticket: &str, updated_at: &str) -> TestResult<()> {
        let row = self.queued_ticket(ticket)?;
        row["state"] = json!("dropped");
        if row["kind"] == "proposal" {
            for finding in self.findings.values_mut() {
                if finding.state == "filed" && finding.build_ticket == ticket {
                    finding.build_ticket.clear();
                    finding.updated_at = updated_at.into();
                }
            }
        }
        Ok(())
    }

    fn waive(
        &mut self,
        directory: &Path,
        index: usize,
        finding_ids: &[String],
        updated_at: &str,
    ) -> TestResult<()> {
        self.judgments = recorded_result(directory, index)?;
        for id in finding_ids {
            let row = self.finding(id)?;
            row.state = "waived".into();
            row.waive_provenance = "ledger".into();
            row.waived_by = "ledger".into();
            row.updated_at = updated_at.into();
            row.built_at.clear();
        }
        Ok(())
    }

    fn add_ticket(&mut self, mut row: Map<String, Value>, updated_at: &str) -> TestResult<()> {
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
        let _ = row.remove("proposals");
        let finding_ids: Vec<String> = match row.get("finding_ids") {
            Some(ids) => serde_json::from_value(ids.clone())?,
            None => Vec::new(),
        };
        for finding_id in &finding_ids {
            let finding = self.finding(finding_id)?;
            finding.build_ticket.clone_from(&id);
            finding.updated_at = updated_at.into();
        }
        let proposal = row.remove("proposal").unwrap_or_else(|| json!(""));
        row.extend([
            ("state".into(), json!("queued")),
            ("branch".into(), json!("")),
            ("checkpoint".into(), json!("")),
            ("proposal".into(), proposal),
            ("finding_ids".into(), json!(finding_ids)),
        ]);
        assert!(
            self.tickets.insert(id, row).is_none(),
            "ticket_add repeated an id"
        );
        Ok(())
    }

    fn finding(&mut self, id: &str) -> TestResult<&mut FindingRow> {
        self.findings
            .get_mut(id)
            .ok_or_else(|| format!("missing finding {id}").into())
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

// The test compares the full ordered effect list before it uses these Python results.
fn recorded_result<T: DeserializeOwned>(directory: &Path, index: usize) -> TestResult<T> {
    let mut results: BTreeMap<usize, Value> =
        serde_json::from_slice(&fs::read(directory.join("replay.json"))?)?;
    let value = results
        .remove(&index)
        .ok_or_else(|| format!("missing result for effect {index}"))?;
    Ok(serde_json::from_value(value)?)
}

impl FindingRow {
    fn follow(&mut self, tip: &str, reading: FollowedFinding, updated_at: &str) -> TestResult<()> {
        let (path, line) = match reading.declaration {
            FollowOutcome::DeclarationMoved { path, line } => (path, line),
            FollowOutcome::DeclarationRenamed { path, line } => {
                self.state = "built".into();
                if self.built_at.is_empty() {
                    self.built_at = updated_at.into();
                }
                self.person_read_by.clear();
                (path, line)
            },
            FollowOutcome::FindingSite => match reading.site_evidence {
                SiteProof::Unchanged { site } => (site.path, site.line),
                SiteProof::UnchangedNotProved => return Ok(()),
            },
            FollowOutcome::DeclarationRemoved => {
                self.state = "withdrawn".into();
                self.declaration_gone_at = tip.into();
                self.updated_at = updated_at.into();
                return Ok(());
            },
            FollowOutcome::DeclarationNotRead
            | FollowOutcome::DeclarationInPlace
            | FollowOutcome::DeclaredInSeveralFiles
            | FollowOutcome::DeclaredInAnotherCrate
            | FollowOutcome::DeclarationGoneFromFile
            | FollowOutcome::RenameAwaitingApproval
            | FollowOutcome::KeptForOpenBuild
            | FollowOutcome::TraitIdentityUncertain
            | FollowOutcome::OutsideRenameUnresolved
            | FollowOutcome::StatementNotFollowed => return Ok(()),
        };
        let Anchor::Anchored { commit } = reading.anchor else {
            return Err("cannot project a follow without an anchor".into());
        };
        self.followed_from = std::mem::replace(&mut self.path, path);
        self.followed_from_line = i64::try_from(self.line)?;
        self.followed_from_commit = commit;
        self.line = line;
        self.followed_at = tip.into();
        self.updated_at = updated_at.into();
        Ok(())
    }
}

fn read_entries(directory: &Path, entries: &mut BTreeMap<PathBuf, Entry>) -> TestResult<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        let value = if kind.is_dir() {
            read_entries(&path, entries)?;
            Entry::Directory
        } else if kind.is_symlink() && path.is_dir() {
            Entry::Symlink(fs::read_link(&path)?)
        } else {
            Entry::File(fs::read(&path)?)
        };
        let _ = entries.insert(path, value);
    }
    Ok(())
}

fn with_decision_store(check: impl FnOnce(&NextFixture<'_>) -> TestResult<()>) -> TestResult<()> {
    let fixture = test_process::private_directory("style-decision-observations-");
    let root = fixture.path();
    let case = oracle_cases(root, "decision-stores")?
        .into_iter()
        .find(|case| case.name == "decision-in-former-store")
        .ok_or("missing former store")?;
    let directory = root.join(case.name);
    let answers = NextFixture {
        root,
        directory: &directory,
        unit: &case.unit,
        store: &root.join("store"),
        sync_refs: OnceLock::new(),
    };
    check(&answers)
}

#[test]
fn decision_file_changes_match_a_fresh_scan() -> TestResult<()> {
    with_decision_store(|answers| {
        let directory = answers.directory;
        let folder = directory.join("former-proposals");
        let decision = folder.join("decision.md");
        let text = fs::read_to_string(&decision)?;
        answers.check_decision_scan()?;
        answers.check_observation_store()?;

        fs::write(&decision, text.replace("status: open", "status: shut"))?;
        answers.check_decision_scan()?;
        let replacement = folder.join("replacement");
        fs::write(&replacement, &text)?;
        fs::rename(&replacement, &decision)?;
        answers.check_decision_scan()?;
        let added = folder.join("added.md");
        fs::write(&added, "ordinary text")?;
        answers.check_decision_scan()?;
        fs::write(&added, &text)?;
        answers.check_decision_scan()?;
        let nested = folder.join("archive/2026/12");
        fs::create_dir_all(&nested)?;
        let moved = nested.join("moved.md");
        fs::rename(&added, &moved)?;
        answers.check_decision_scan()?;
        fs::remove_file(&moved)?;
        answers.check_decision_scan()?;
        Ok(())
    })
}

#[test]
fn decision_links_registration_and_damaged_inputs_match_a_fresh_scan() -> TestResult<()> {
    with_decision_store(|answers| {
        let directory = answers.directory;
        let folder = directory.join("former-proposals");
        let text = fs::read_to_string(folder.join("decision.md"))?;
        let added = folder.join("added.md");
        // The seed request reads the empty archive before the link exists. added.md is absent.
        fs::create_dir_all(folder.join("archive/2026/12"))?;
        let seed = answers.next(answers.unit)?;
        assert!(
            seed.status.success(),
            "{}",
            String::from_utf8_lossy(&seed.stderr)
        );
        let registry = directory.join("showrunners/review-folders");
        let owner = fs::read_dir(&registry)?
            .next()
            .ok_or("missing owner")??
            .path();
        let registration = owner.join("proposal.json");
        let original = fs::read(&registration)?;
        let target = directory.join("target");
        fs::write(&target, "before")?;
        symlink(&target, &added)?;
        answers.check_decision_scan()?;
        fs::write(&target, "after!")?;
        answers.check_decision_scan()?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o0))?;
        answers.check_decision_scan()?;
        fs::remove_file(&target)?;
        answers.check_decision_scan()?;
        fs::write(&registration, "[]")?;
        answers.check_decision_scan()?;
        fs::write(&registration, original)?;
        answers.check_decision_scan()?;
        let extra = directory.join("extra");
        fs::create_dir(&extra)?;
        fs::write(extra.join("extra.md"), text)?;
        fs::write(
            answers.root.join("production.md"),
            format!("- **Proposals:** `{}`", extra.display()),
        )?;
        let fresh = answers.check_decision_scan()?;
        // Only observed_input changes. The three repairs have the same fresh answer.
        let database = answers.database()?;
        for sql in [
            "UPDATE observed_input SET value = X'ff'",
            "UPDATE observed_input SET digest = zeroblob(32)",
            "UPDATE observed_input SET program_version = 'old'",
        ] {
            assert!(database.execute(sql, [])? > 0);
            assert_decision_scan(&answers.next(answers.unit)?, &fresh);
        }
        check_missing_and_damaged_manifest(answers, &database)
    })
}

fn assert_decision_scan(warm: &Output, fresh: &Output) {
    assert!(
        fresh.status.success(),
        "{}",
        String::from_utf8_lossy(&fresh.stderr)
    );
    assert_eq!(warm, fresh);
}

fn check_missing_and_damaged_manifest(
    answers: &NextFixture<'_>,
    database: &Connection,
) -> TestResult<()> {
    let repo = answers.directory.join("repo");
    let manifest = git(&repo, &["rev-parse", "HEAD:Cargo.toml"])?;
    let (prefix, suffix) = manifest.split_at(2);
    let object = repo.join(".git/objects").join(prefix).join(suffix);
    check_stored_workspace(database)?;
    fs::remove_file(&object)?;
    let (missing, fresh) = answers.next_pair()?;
    assert!(!missing.status.success());
    assert_eq!(missing, fresh);
    check_stored_workspace(database)?;
    fs::write(object, b"damaged")?;
    let (damaged, fresh) = answers.next_pair()?;
    assert!(!damaged.status.success());
    assert_eq!(damaged, fresh);
    Ok(())
}

impl NextFixture<'_> {
    fn check_decision_scan(&self) -> TestResult<Output> {
        let (warm, fresh) = self.next_pair()?;
        assert_decision_scan(&warm, &fresh);
        Ok(fresh)
    }

    fn check_observation_store(&self) -> TestResult<()> {
        let database = self.database()?;
        let count = |table: &str| {
            database.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
        };
        assert!(count("observed_input")? > 0);
        let cells = count("cell_summaries")?;
        database.execute_batch(
            "CREATE TABLE observation_writes (kind TEXT);
             CREATE TRIGGER added AFTER INSERT ON observed_input BEGIN INSERT INTO observation_writes VALUES ('insert'); END;
             CREATE TRIGGER changed AFTER UPDATE ON observed_input BEGIN INSERT INTO observation_writes VALUES ('update'); END;
             CREATE TRIGGER removed AFTER DELETE ON observed_input BEGIN INSERT INTO observation_writes VALUES ('delete'); END;"
        )?;
        // More files can pass the stamp margin between requests. Only new rows may appear.
        let (warm, fresh) = self.next_pair()?;
        assert_eq!(warm, fresh);
        assert_eq!(count("observation_writes WHERE kind != 'insert'")?, 0);
        let removed = database.execute("DELETE FROM observed_input", [])?;
        database.execute_batch("DELETE FROM observation_writes;")?;
        let mut command = next_command(self.root, self.directory, self.unit, StaffSource::Local)?;
        let first = TestProcess::start(command.env(STATE_DIRECTORY, self.store))?;
        let second = TestProcess::start(&mut command)?;
        let fresh = self.next_without_store()?;
        assert_eq!(first.output_with_input(&[])?, fresh);
        assert_eq!(second.output_with_input(&[])?, fresh);
        assert_eq!(count("observation_writes")?, count("observed_input")?);
        assert!(count("observed_input")? >= i64::try_from(removed)?);
        assert!(count("observed_input")? > 0);
        assert_eq!(count("cell_summaries")?, cells);
        assert_eq!(self.next(self.unit)?, fresh);
        Ok(())
    }
}
