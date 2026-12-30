//! Compare rename results at the synced tip with the Python ledger.

#[path = "support/ledger_revision.rs"]
mod ledger_revision;
#[path = "support/rename_proofs.rs"]
mod rename_proofs;
mod support;
#[path = "support/ticket_proofs.rs"]
mod ticket_proofs;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::process::Output;

use ledger_revision::observed_revision;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use support::TestResult;
use support::git;
use support::parity::output_with_input;
use support::parity::test_process::private_directory;

#[derive(Deserialize)]
struct AppliedCase {
    name:   String,
    id:     String,
    result: Value,
}

#[derive(Deserialize)]
struct FailureCase {
    name:        String,
    id:          String,
    diagnostics: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RenamePolicy {
    Supplied,
    Omitted,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LedgerFixture {
    Main,
    BeforeSync,
    MissingSyncedCommit,
    MalformedRules,
    MalformedFindingIds,
}

impl LedgerFixture {
    const fn filename(&self) -> &'static str {
        match self {
            Self::Main => "ledger.sqlite",
            Self::BeforeSync => "before_sync.sqlite",
            Self::MissingSyncedCommit => "missing_synced_commit.sqlite",
            Self::MalformedRules => "malformed_rules.sqlite",
            Self::MalformedFindingIds => "malformed_finding_ids.sqlite",
        }
    }
}

#[derive(Deserialize)]
struct AppliedRequest {
    ledger: LedgerFixture,
    policy: RenamePolicy,
    cases:  Vec<AppliedCase>,
}

#[derive(Deserialize)]
struct OracleAnswers {
    synced_tip:            String,
    requests:              Vec<AppliedRequest>,
    failures:              Vec<FailureCase>,
    proof_target:          ProofTargetCase,
    companion_admissions:  BTreeMap<String, Value>,
    missing_synced_commit: RenameWithoutSyncedCommit,
}

#[derive(Deserialize)]
struct RenameWithoutSyncedCommit {
    id:         String,
    checkpoint: String,
    synced_tip: String,
    applied:    Value,
}

#[derive(Deserialize)]
struct ProofTargetCase {
    commit:             String,
    targeted:           Vec<Value>,
    reverted:           Vec<AppliedCase>,
    target_fingerprint: String,
    tip_fingerprint:    String,
}

#[test]
fn rename_applied_matches_python_without_a_policy() -> TestResult<()> {
    let directory = private_directory("cargo-style-rename-applied-");
    let root = directory.path();
    let oracle = restore_oracle(root)?;
    assert_requests(root, &oracle, |policy| {
        matches!(policy, RenamePolicy::Omitted)
    })
}

#[test]
fn rename_applied_matches_python_with_policy_and_proof_targets() -> TestResult<()> {
    let directory = private_directory("cargo-style-rename-applied-");
    let root = directory.path();
    let oracle = restore_oracle(root)?;
    assert_requests(root, &oracle, |policy| {
        !matches!(policy, RenamePolicy::Omitted)
    })?;
    let first = oracle
        .requests
        .iter()
        .flat_map(|request| &request.cases)
        .next()
        .ok_or("Python did not provide a finding")?;
    for failure in &oracle.failures {
        assert_failed_request(root, &first.id, failure)?;
    }
    assert_proof_target(root, &oracle.proof_target, &oracle.synced_tip)?;
    assert_proofs_before_sync(root, &oracle.proof_target)?;
    assert_rename_without_synced_commit(root, &oracle.missing_synced_commit)?;
    assert_companion_admissions(root, &oracle.companion_admissions, &oracle.synced_tip)
}

fn restore_oracle(root: &Path) -> TestResult<OracleAnswers> {
    let repository = root.join("repo");
    std::fs::create_dir(&repository)?;
    git(
        &repository,
        &[
            "init",
            "-q",
            "--object-format=sha1",
            "--initial-branch=main",
        ],
    )?;
    read_oracle(root)
}

fn assert_requests(
    root: &Path,
    oracle: &OracleAnswers,
    selects: impl Fn(&RenamePolicy) -> bool,
) -> TestResult<()> {
    let mut requests = oracle
        .requests
        .iter()
        .filter(|request| selects(&request.policy))
        .peekable();
    assert!(requests.peek().is_some(), "no saved requests");
    requests.try_for_each(|request| assert_answers(root, request, &oracle.synced_tip))
}

fn assert_rename_without_synced_commit(
    root: &Path,
    case: &RenameWithoutSyncedCommit,
) -> TestResult<()> {
    let output = finding(
        root,
        &LedgerFixture::MissingSyncedCommit,
        &RenamePolicy::Supplied,
        &[&case.id],
        &["--rename-only", "--rename-target", &case.checkpoint],
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reply["observed"]["synced_tip"], case.synced_tip);
    let finding = &reply["findings"][0];
    assert_eq!(finding["id"], case.id);
    assert_eq!(finding["rename_applied"], case.applied);
    assert_eq!(
        finding["rename_admission"]["status"],
        "non_local_reference_companion"
    );
    assert!(finding.get("footprint").is_none());
    Ok(())
}

fn assert_proofs_before_sync(root: &Path, case: &ProofTargetCase) -> TestResult<()> {
    let ids = case
        .reverted
        .iter()
        .map(|case| case.id.as_str())
        .collect::<Vec<_>>();
    let output = finding(
        root,
        &LedgerFixture::BeforeSync,
        &RenamePolicy::Supplied,
        &ids,
        &["--rename-target", &case.commit],
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reply["observed"].get("synced_tip"), Some(&Value::Null));
    let rows = reply["findings"]
        .as_array()
        .ok_or("missing finding replies")?;
    assert_eq!(rows.len(), ids.len());
    for (row, expected) in rows.iter().zip(&case.targeted) {
        assert_eq!(&row["rename_applied"], expected);
        assert_eq!(
            row["rename_admission"]["source_fingerprint"],
            case.target_fingerprint
        );
    }
    let without_target = finding(
        root,
        &LedgerFixture::BeforeSync,
        &RenamePolicy::Supplied,
        &ids,
        &[],
    )?;
    assert!(!without_target.status.success());
    let diagnostic = String::from_utf8(without_target.stderr)?;
    assert!(diagnostic.contains("no synced tip"), "{diagnostic}");
    Ok(())
}

fn assert_companion_admissions(
    root: &Path,
    expected: &BTreeMap<String, Value>,
    target: &str,
) -> TestResult<()> {
    let ids = expected.keys().map(String::as_str).collect::<Vec<_>>();
    let output = finding(
        root,
        &LedgerFixture::Main,
        &RenamePolicy::Supplied,
        &ids,
        &["--rename-target", target],
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    let findings = reply["findings"]
        .as_array()
        .ok_or("missing finding replies")?;
    assert_eq!(findings.len(), 2);
    for (finding, (id, admission)) in findings.iter().zip(expected) {
        assert_eq!(finding["id"], id.as_str());
        assert_eq!(finding["rename_applied"]["status"], "applied_in_code");
        assert_eq!(&finding["rename_admission"], admission, "{id}");
    }
    Ok(())
}

fn read_oracle(root: &Path) -> TestResult<OracleAnswers> {
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let output = support::restore(root, "oracle/rename_applied")?;
    assert!(
        output.status.success(),
        "Python rename applied oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn finding(
    root: &Path,
    fixture: &LedgerFixture,
    policy: &RenamePolicy,
    ids: &[&str],
    flags: &[&str],
) -> TestResult<Output> {
    let ledger = root.join(fixture.filename());
    let before = std::fs::read(&ledger)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .env("HOME", root.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("finding")
        .arg("--repo")
        .arg(root.join("repo"))
        .arg("--ledger")
        .arg(&ledger);
    if matches!(policy, RenamePolicy::Supplied) {
        command
            .arg("--rename-policy")
            .arg(root.join("rename_policy.toml"));
    }
    let output = output_with_input(command.args(flags).args(ids), &[])?;
    let commit = flags
        .windows(2)
        .find(|pair| pair[0] == "--rename-target")
        .map(|pair| pair[1]);
    let path = matches!(policy, RenamePolicy::Supplied).then(|| root.join("rename_policy.toml"));
    let request = json!({"operation":"rename_proofs","policy":path,"commit":commit,"ids":ids});
    rename_proofs::compare(root, &ledger, &request, &output)?;
    assert_eq!(std::fs::read(ledger)?, before, "the ledger bytes changed");
    Ok(output)
}

fn assert_answers(root: &Path, request: &AppliedRequest, tip: &str) -> TestResult<()> {
    let ids = request
        .cases
        .iter()
        .map(|case| case.id.as_str())
        .collect::<Vec<_>>();
    let output = finding(root, &request.ledger, &request.policy, &ids, &[])?;
    assert!(
        output.status.success(),
        "cargo style finding: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr.as_slice(), b"");
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    let findings = reply["findings"]
        .as_array()
        .ok_or("missing finding replies")?;
    assert_eq!(findings.len(), request.cases.len());
    for (actual, expected) in findings.iter().zip(&request.cases) {
        assert_eq!(actual["id"], expected.id, "{}", expected.name);
        if expected.result["status"] == "unknown_finding" {
            assert_eq!(
                actual,
                &json!({"id": expected.id, "status": "unknown_finding"})
            );
        } else {
            let applied = actual
                .get("rename_applied")
                .ok_or_else(|| format!("{}: missing rename_applied", expected.name))?;
            assert_eq!(applied, &expected.result, "{}", expected.name);
        }
    }
    assert_eq!(reply["schema"], 5);
    assert_eq!(
        reply["observed"],
        json!({"synced_tip": tip, "ledger_revision": observed_revision(&root.join(request.ledger.filename()))?})
    );
    Ok(())
}

fn assert_failed_request(root: &Path, first: &str, failure: &FailureCase) -> TestResult<()> {
    let output = finding(
        root,
        &LedgerFixture::Main,
        &RenamePolicy::Supplied,
        &[first, &failure.id],
        &[],
    )?;
    assert!(!output.status.success(), "{}", failure.name);
    assert_eq!(output.stdout.as_slice(), b"", "{}", failure.name);
    let diagnostic = String::from_utf8(output.stderr)?;
    assert_eq!(
        diagnostic.lines().count(),
        1,
        "{}: {diagnostic}",
        failure.name
    );
    for expected in &failure.diagnostics {
        assert!(
            diagnostic.contains(expected.as_str()),
            "{}: expected {expected:?} in {diagnostic}",
            failure.name
        );
    }
    Ok(())
}

fn assert_proof_target(root: &Path, case: &ProofTargetCase, tip: &str) -> TestResult<()> {
    let ids = case
        .reverted
        .iter()
        .map(|case| case.id.as_str())
        .collect::<Vec<_>>();
    let default = finding(
        root,
        &LedgerFixture::Main,
        &RenamePolicy::Supplied,
        &ids,
        &[],
    )?;
    let target = finding(
        root,
        &LedgerFixture::Main,
        &RenamePolicy::Supplied,
        &ids,
        &["--base", tip, "--rename-target", &case.commit],
    )?;
    for output in [&default, &target] {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let default: Value = serde_json::from_slice(&default.stdout)?;
    let target: Value = serde_json::from_slice(&target.stdout)?;
    assert_eq!(target["observed"], default["observed"]);
    assert_eq!(target["observed"]["synced_tip"], tip);
    assert_eq!(target["findings"].as_array().map(Vec::len), Some(ids.len()));
    for (index, expected) in case.reverted.iter().enumerate() {
        let current = &default["findings"][index];
        let historical = &target["findings"][index];
        assert_eq!(
            current["rename_applied"], expected.result,
            "{}",
            expected.name
        );
        assert_eq!(
            historical["rename_applied"], case.targeted[index],
            "{}",
            expected.name
        );
        assert_eq!(historical["id"], expected.id);
        assert_eq!(
            historical["rename_admission"]["source_fingerprint"],
            case.target_fingerprint
        );
        assert_eq!(
            current["rename_admission"]["source_fingerprint"],
            case.tip_fingerprint
        );
        assert_eq!(historical["footprint"], current["footprint"]);
    }
    Ok(())
}

#[test]
fn gate_uses_the_ledger_rename_proofs_at_the_selected_snapshot() -> TestResult<()> {
    let directory = private_directory("cargo-style-gate-renames-");
    let root = directory.path();
    let repo = root.join("repo");
    std::fs::create_dir(&repo)?;
    git(
        &repo,
        &[
            "init",
            "-q",
            "--object-format=sha1",
            "--initial-branch=main",
        ],
    )?;
    let oracle = read_oracle(root)?;
    let ids: Vec<_> = oracle.companion_admissions.keys().collect();
    assert_eq!(ids.len(), 2);
    let request = json!({"operation":"gate_plan","origin":"renames","repo":repo,
        "ledger":root.join("ledger.sqlite"),"policy":root.join("rename_policy.toml"),
        "snapshot":oracle.synced_tip,"ids":ids,"moves":{}});
    let output = output_with_input(
        Command::new(env!("CARGO_BIN_EXE_cargo-style")).arg("ticket-work"),
        &serde_json::to_vec(&request)?,
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reply["next"], "rename_proofs");
    for (id, admission) in oracle.companion_admissions {
        assert_eq!(reply["findings"][&id]["admission"], admission);
        assert_eq!(
            reply["findings"][&id]["applied"]["status"],
            "applied_in_code"
        );
    }
    Ok(())
}
