//! Compare declaration readings, site evidence and approvals with the pinned Python ledger.

mod support;
#[path = "support/ticket_proofs.rs"]
mod ticket_proofs;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::process::Output;

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use support::TestResult;
use support::git;
use support::parity::output_with_input;
use support::parity::test_process::private_directory;

const READING_FIELDS: [&str; 3] = ["declaration", "site_evidence", "approvals"];
/// The oracle's fixtures, in the order a sorted map holds them.
const FIXTURES: [&str; 3] = ["outside", "relocation", "renames"];

#[derive(Deserialize)]
struct ReadingCase {
    name:   String,
    id:     String,
    answer: Value,
}

#[derive(Clone, Copy)]
enum FollowFormat {
    Full,
    Compact,
}

#[test]
fn outside_declaration_reading_matches_python() -> TestResult<()> {
    check_declaration_reading("outside", FollowFormat::Full)
}

#[test]
fn outside_compact_follow_matches_finding() -> TestResult<()> {
    check_declaration_reading("outside", FollowFormat::Compact)
}

#[test]
fn relocation_declaration_reading_matches_python() -> TestResult<()> {
    check_declaration_reading("relocation", FollowFormat::Full)
}

#[test]
fn relocation_compact_follow_matches_finding() -> TestResult<()> {
    check_declaration_reading("relocation", FollowFormat::Compact)
}

#[test]
fn renames_declaration_reading_matches_python() -> TestResult<()> {
    check_declaration_reading("renames", FollowFormat::Full)
}

#[test]
fn renames_compact_follow_matches_finding() -> TestResult<()> {
    check_declaration_reading("renames", FollowFormat::Compact)
}

fn check_declaration_reading(fixture: &str, format: FollowFormat) -> TestResult<()> {
    let temporary = private_directory("cargo-style-declaration-reading-");
    let root = temporary.path();
    let oracle = oracle_replies(root)?;
    assert_eq!(
        oracle.keys().map(String::as_str).collect::<Vec<_>>(),
        FIXTURES
    );
    let cases = &oracle[fixture];
    let fixture_root = root.join(fixture);
    let ledger = fixture_root.join("ledger.sqlite");
    let saved = std::fs::read(&ledger)?;
    let repository = repository_state(&fixture_root)?;
    let reply = check_replies(&fixture_root, cases, format)?;
    let findings = reply["findings"]
        .as_array()
        .ok_or("missing finding replies")?;
    assert_eq!(findings.len(), cases.len());
    for (actual, expected) in findings.iter().zip(cases) {
        assert_eq!(actual["id"], expected.id.as_str(), "{}", expected.name);
    }
    assert_eq!(
        std::fs::read(ledger)?,
        saved,
        "{fixture}: the ledger bytes changed"
    );
    assert_eq!(
        repository_state(&fixture_root)?,
        repository,
        "{fixture}: the repository changed"
    );
    if matches!(format, FollowFormat::Full) {
        let mismatches = reading_mismatches(findings, cases);
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
        if fixture == "renames" {
            approval_questions_without_file(&fixture_root, cases)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum RenameStage {
    BeforeMerge,
    AfterMerge,
}

#[test]
fn a_filed_file_rename_stays_in_place_before_the_merge() -> TestResult<()> {
    check_file_rename(RenameStage::BeforeMerge)
}

#[test]
fn only_an_unfiled_file_rename_withdraws_after_a_merge_into_the_parent() -> TestResult<()> {
    check_file_rename(RenameStage::AfterMerge)
}

fn check_file_rename(stage: RenameStage) -> TestResult<()> {
    const QUOTAS: &str = "src/rate_limit/quotas.rs";
    const PARENT: &str = "src/rate_limit.rs";
    const FUNCTION: &str = "pub fn check() {}";
    const FINDING: &str = "0000000000000001";
    const AFTER: &str = "Rename quotas.rs to github.rs. Update the module declaration and re-exports in rate_limit/mod.rs.";

    let fixture = private_directory("cargo-style-missing-rename-source-");
    let root = fixture.path();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("src/rate_limit"))?;
    std::fs::create_dir(root.join("home"))?;
    std::fs::write(root.join("rules.json"), r#"{"rules":{}}"#)?;
    git(&repo, &["init", "-q", "--object-format=sha1"])?;
    git(&repo, &["config", "user.name", "Fixture"])?;
    git(&repo, &["config", "user.email", "fixture@example.invalid"])?;
    std::fs::write(repo.join(QUOTAS), format!("{FUNCTION}\n"))?;
    std::fs::write(repo.join(PARENT), "mod quotas;\n")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-qm", "Add the quota module"])?;
    let judged = git(&repo, &["rev-parse", "HEAD"])?;

    let ledger = file_rename_ledger(root)?;
    ledger.execute("INSERT INTO sync VALUES (1, ?1, 'style')", [&judged])?;
    ledger.execute(
        "INSERT INTO held_findings VALUES (
            ?1, ?2, 1, ?3, '', ?4, '', 'rule', '', 'rename', 'quotas.rs', ?5,
            '', 0, '', '', 'filed', 'decision.md', '')",
        params![FINDING, QUOTAS, FUNCTION, judged, AFTER],
    )?;
    if matches!(stage, RenameStage::BeforeMerge) {
        assert_eq!(
            file_rename_answer(root, FINDING)?["declaration"]["status"],
            "declaration_in_place"
        );
        return Ok(());
    }

    std::fs::remove_file(repo.join(QUOTAS))?;
    std::fs::write(repo.join(PARENT), format!("{FUNCTION}\n"))?;
    git(&repo, &["add", "-A"])?;
    git(&repo, &["commit", "-qm", "Merge quotas into the parent"])?;
    let tip = git(&repo, &["rev-parse", "HEAD"])?;
    ledger.execute("UPDATE sync SET tip=?1", [&tip])?;
    std::fs::write(repo.join(QUOTAS), format!("{FUNCTION}\n"))?;
    let removed = serde_json::json!({
        "status": "declaration_removed",
        "declaration": QUOTAS,
        "evidence": "no_outside_evidence"
    });
    let check_missing_source = || -> TestResult<()> {
        assert_eq!(
            file_rename_answer(root, FINDING)?["declaration"]["status"],
            "declaration_not_read"
        );
        ledger.execute("UPDATE held_findings SET state='unfiled', proposal=''", [])?;
        assert_eq!(file_rename_answer(root, FINDING)?["declaration"], removed);
        ledger.execute(
            "UPDATE held_findings SET state='filed', proposal='decision.md'",
            [],
        )?;
        Ok(())
    };
    check_missing_source()?;

    ledger.execute(
        "UPDATE held_findings SET path=?1, followed_from=?2, followed_from_line=1,
         followed_at=?3, followed_from_commit=anchor_commit, before='change the file name',
         after='Rename quotas.rs to github.rs.'",
        params![PARENT, QUOTAS, tip],
    )?;
    check_missing_source()?;

    ledger.execute("INSERT INTO tickets VALUES ('1', '', '', 'assigned')", [])?;
    ledger.execute("UPDATE held_findings SET build_ticket='1'", [])?;
    assert_eq!(
        file_rename_answer(root, FINDING)?["declaration"],
        serde_json::json!({"status": "kept_for_open_build", "ticket": "1"})
    );
    Ok(())
}

fn file_rename_ledger(root: &Path) -> TestResult<Connection> {
    let ledger = Connection::open(root.join("ledger.sqlite"))?;
    ledger.execute_batch(
        "CREATE TABLE schema_version (version INTEGER NOT NULL);
         INSERT INTO schema_version VALUES (52);
         CREATE TABLE sync (id, tip, style_branch);
         CREATE TABLE held_findings (
             finding_id, path, line, text, followed_at, anchor_commit, ticket,
             rule, rule_blob, kind, before, after, followed_from, followed_from_line,
             followed_from_commit, build_ticket, state, proposal, created_at
         );
         CREATE TABLE tickets (id, checkpoint, base, state);
         CREATE TABLE finding_needs (finding_id, path);
         CREATE TABLE rule_texts (blob, text);
         CREATE TABLE judgments (
             id, path, rule, ticket, rule_blob, input_fingerprint, \"commit\",
             verdict, input_scope, declared_scope, read_files, recorded_at
         );
         CREATE VIEW active_judgments AS SELECT * FROM judgments;",
    )?;
    Ok(ledger)
}

fn file_rename_answer(root: &Path, id: &str) -> TestResult<Value> {
    let output = finding_with(root, &[id], Approvals::NoFile)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    Ok(reply["findings"][0].clone())
}

/// A request without an approvals file answers each approval question as unobserved.
fn approval_questions_without_file(root: &Path, cases: &[ReadingCase]) -> TestResult<()> {
    let case = cases
        .iter()
        .find(|case| case.name == "approved")
        .ok_or("missing the approved rename case")?;
    let output = finding_with(root, &[case.id.as_str()], Approvals::NoFile)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    let answer = &reply["findings"][0];
    assert_eq!(
        answer["declaration"],
        serde_json::json!({"status": "approval_unobserved", "path": "decisions/approved.md"})
    );
    assert_eq!(answer["approvals"], serde_json::json!([]));
    Ok(())
}

#[test]
fn approvals_reject_a_repeated_decision() -> TestResult<()> {
    for (decisions, repeated) in [
        (r#"{"a.md": "approved", "a.md": "declined"}"#, "a.md"),
        (r#"{"a.md": "approved", "./a.md": "approved"}"#, "a.md"),
    ] {
        let temporary = private_directory("cargo-style-approvals-repeated-");
        let root = temporary.path();
        std::fs::write(
            root.join("approvals.json"),
            format!(r#"{{"decisions": {decisions}}}"#),
        )?;
        let output = finding(root, &["0000000000000001"])?;
        assert!(!output.status.success(), "{decisions}: the request passed");
        assert_eq!(output.stdout.as_slice(), b"", "{decisions}");
        let diagnostic = String::from_utf8(output.stderr)?;
        assert!(
            diagnostic.contains(&format!("name decision {repeated} twice")),
            "{decisions}: {diagnostic}"
        );
    }
    Ok(())
}

#[test]
fn approvals_need_rules() -> TestResult<()> {
    let temporary = private_directory("cargo-style-approvals-usage-");
    let root = temporary.path();
    let output = output_with_input(
        Command::new(env!("CARGO_BIN_EXE_cargo-style"))
            .arg("finding")
            .arg("--repo")
            .arg(root)
            .arg("--ledger")
            .arg(root.join("ledger.sqlite"))
            .arg("--approvals")
            .arg(root.join("approvals.json"))
            .arg("0000000000000001"),
        &[],
    )?;
    assert!(
        !output.status.success(),
        "the request accepted --approvals without --rules"
    );
    assert_eq!(output.stdout.as_slice(), b"");
    let diagnostic = String::from_utf8(output.stderr)?;
    assert!(
        diagnostic.contains("[--rules <rules.json> [--approvals <approvals.json>]]"),
        "{diagnostic}"
    );
    Ok(())
}

fn oracle_replies(root: &Path) -> TestResult<BTreeMap<String, Vec<ReadingCase>>> {
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let output = support::restore(root, "oracle/declaration")?;
    assert!(
        output.status.success(),
        "The Python declaration oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// The head commit and the working tree status of a fixture repository.
fn repository_state(root: &Path) -> TestResult<[String; 2]> {
    let repository = root.join("repo");
    Ok([
        git(&repository, &["rev-parse", "HEAD"])?,
        git(&repository, &["status", "--porcelain", "--ignored"])?,
    ])
}

/// Whether a finding request names the fixture's approvals file.
#[derive(Clone, Copy)]
enum Approvals {
    File,
    NoFile,
}

fn finding(root: &Path, ids: &[&str]) -> TestResult<Output> {
    finding_with(root, ids, Approvals::File)
}

fn finding_with(root: &Path, ids: &[&str], approvals: Approvals) -> TestResult<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .env("HOME", root.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("finding")
        .arg("--repo")
        .arg(root.join("repo"))
        .arg("--ledger")
        .arg(root.join("ledger.sqlite"))
        .arg("--rules")
        .arg(root.join("rules.json"));
    if matches!(approvals, Approvals::File) {
        command.arg("--approvals").arg(root.join("approvals.json"));
    }
    output_with_input(command.args(ids), &[])
}

fn check_replies(root: &Path, cases: &[ReadingCase], format: FollowFormat) -> TestResult<Value> {
    let ids: Vec<_> = cases.iter().map(|case| case.id.as_str()).collect();
    let output = finding(root, &ids)?;
    assert!(
        output.status.success(),
        "The finding request failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr.as_slice(), b"");
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reply["schema"], 7);
    compare_follow(root, &ids, &reply, format)?;
    Ok(reply)
}

fn reading_mismatches(findings: &[Value], cases: &[ReadingCase]) -> Vec<String> {
    let mut mismatches = Vec::new();
    for (actual, expected) in findings.iter().zip(cases) {
        let reading: serde_json::Map<_, _> = READING_FIELDS
            .iter()
            .map(|field| ((*field).to_owned(), actual[*field].clone()))
            .collect();
        let reading = Value::Object(reading);
        if reading != expected.answer {
            mismatches.push(format!(
                "Finding {}\n  Rust: {reading}\nPython: {}",
                expected.name, expected.answer
            ));
        }
    }
    mismatches
}

fn compare_follow(
    root: &Path,
    ids: &[&str],
    reply: &Value,
    format: FollowFormat,
) -> TestResult<()> {
    let ledger = root.join("ledger.sqlite");
    let tip = &reply["observed"]["synced_tip"];
    let mut request = serde_json::json!({"operation":"follow","tip":tip,"ids":ids,
        "rules":root.join("rules.json"),"approvals":root.join("approvals.json")});
    request["outcomes_only"] = Value::Bool(matches!(format, FollowFormat::Compact));
    let output = ticket_proofs::read(root, &ledger, &request)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(plan["observed"], reply["observed"]);
    let rows = plan["findings"]
        .as_array()
        .ok_or("missing follow outcomes")?;
    assert_eq!(rows.len(), ids.len());
    let mut removed = Vec::new();
    let mut renamed = Vec::new();
    let mut moved = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let expected = &reply["findings"][index];
        for field in ["id", "status", "declaration", "site_evidence", "approvals"] {
            assert_eq!(row[field], expected[field], "{} {field}", ids[index]);
        }
        if matches!(format, FollowFormat::Full) && row.get("outside_rename").is_some() {
            assert_eq!(row["outside_rename"], expected["outside_rename"]);
        }
        match expected["declaration"]["status"].as_str() {
            Some("declaration_removed") => removed.push(ids[index]),
            Some("declaration_renamed") => renamed.push(ids[index]),
            Some("declaration_moved") => moved.push(ids[index]),
            _ => {},
        }
    }
    assert_eq!(plan["removals"], serde_json::json!(removed));
    assert_eq!(
        plan["renames"].as_array().map(Vec::len),
        Some(renamed.len())
    );
    for (i, id) in renamed.iter().enumerate() {
        assert_eq!(plan["renames"][i]["identity"], *id);
    }
    for (i, id) in moved.iter().enumerate() {
        assert_eq!(plan["moves"][i]["identity"], *id);
    }
    if matches!(format, FollowFormat::Full) {
        return Ok(());
    }
    request["ids"] = serde_json::json!(["unknown"]);
    let unknown = ticket_proofs::read(root, &ledger, &request)?;
    assert!(!unknown.status.success());
    assert_eq!(
        String::from_utf8(unknown.stderr)?.trim(),
        "unknown held finding unknown"
    );
    request["tip"] = Value::from("prior");
    let stale = ticket_proofs::read(root, &ledger, &request)?;
    assert!(!stale.status.success());
    assert_eq!(
        String::from_utf8(stale.stderr)?.trim(),
        "the synced tip moved from prior since the declarations were read; rerun"
    );
    Ok(())
}
