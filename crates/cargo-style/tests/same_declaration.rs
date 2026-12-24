//! Compare same-declaration replies with the Python ledger.

#[path = "support/ledger_revision.rs"]
mod ledger_revision;
mod support;
#[path = "support/ticket_proofs.rs"]
mod ticket_proofs;

use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use ledger_revision::observed_revision;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use support::TestResult;
use support::git;
use support::parity::output_with_input;

#[derive(Deserialize)]
struct FindingCase {
    name:   String,
    answer: Value,
}

#[derive(Deserialize)]
struct MissingBuildRequest {
    id:         String,
    diagnostic: String,
}

#[derive(Deserialize)]
struct MissingCandidateRequest {
    id:   String,
    blob: String,
}

#[derive(Deserialize)]
struct OracleReplies {
    synced_tip:        String,
    cases:             Vec<FindingCase>,
    missing_build:     MissingBuildRequest,
    missing_candidate: MissingCandidateRequest,
}

#[test]
fn same_declaration_matches_python_in_request_order() -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-same-declaration-");
    let root = directory.path();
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
    let oracle = oracle_replies(root)?;
    let ledger = root.join("ledger.sqlite");
    let before = std::fs::read(&ledger)?;
    assert_relocation_reply(root, &oracle)?;
    assert_read_failure(
        root,
        &oracle,
        &oracle.missing_build.id,
        &[&oracle.missing_build.diagnostic],
    )?;
    let (directory, file) = oracle
        .missing_candidate
        .blob
        .split_at_checked(2)
        .ok_or("invalid blob id")?;
    std::fs::remove_file(repository.join(".git/objects").join(directory).join(file))?;
    assert_read_failure(
        root,
        &oracle,
        &oracle.missing_candidate.id,
        &[&oracle.missing_candidate.blob, "relocat"],
    )?;
    assert_eq!(std::fs::read(ledger)?, before, "the ledger bytes changed");
    Ok(())
}

fn oracle_replies(root: &Path) -> TestResult<OracleReplies> {
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let output = support::restore(root, "oracle/same_declaration")?;
    assert!(
        output.status.success(),
        "Python relocation oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn finding(root: &Path, ids: &[&str]) -> TestResult<Output> {
    output_with_input(
        FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
            .env("HOME", root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("finding")
            .arg("--repo")
            .arg(root.join("repo"))
            .arg("--ledger")
            .arg(root.join("ledger.sqlite"))
            .arg("--rules")
            .arg(root.join("rules.json"))
            .args(ids),
        &[],
    )
}

fn assert_relocation_reply(root: &Path, oracle: &OracleReplies) -> TestResult<()> {
    let ids = oracle
        .cases
        .iter()
        .map(|case| {
            case.answer["id"]
                .as_str()
                .ok_or("missing oracle finding id")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let output = finding(root, &ids)?;
    assert!(
        output.status.success(),
        "The finding request did not return same_declaration: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr.as_slice(), b"");
    let mut reply: Value = serde_json::from_slice(&output.stdout)?;
    let batch = ticket_proofs::read(
        root,
        &root.join("ledger.sqlite"),
        &json!({"operation":"outside_rename","rules":root.join("rules.json"),"ids":ids}),
    )?;
    assert!(
        batch.status.success(),
        "{}",
        String::from_utf8_lossy(&batch.stderr)
    );
    let ticket: Value = serde_json::from_slice(&batch.stdout)?;
    assert_eq!(ticket["observed"], reply["observed"]);
    let rows = ticket["findings"]
        .as_array()
        .ok_or("missing ticket proofs")?;
    assert_eq!(rows.len(), oracle.cases.len());
    for (row, case) in rows.iter().zip(&oracle.cases) {
        for (key, value) in case.answer.as_object().ok_or("missing oracle fields")? {
            assert_eq!(&row[key], value, "{} {key}", case.name);
        }
    }
    let findings = reply["findings"]
        .as_array_mut()
        .ok_or("missing finding replies")?;
    assert_eq!(findings.len(), ids.len());
    for (actual, expected) in findings.iter_mut().zip(&oracle.cases) {
        if expected.answer["status"] != "unknown_finding" {
            let fields = actual.as_object_mut().ok_or("expected a finding object")?;
            for field in [
                "outside_rename",
                "rename_admission",
                "rename_applied",
                "footprint",
                "declaration",
                "site_evidence",
                "approvals",
            ] {
                let _ = fields
                    .remove(field)
                    .ok_or_else(|| format!("{}: missing {field}", expected.name))?;
            }
        }
        assert_eq!(&*actual, &expected.answer, "{}", expected.name);
    }
    assert_eq!(reply["schema"], 7);
    assert_eq!(
        reply["observed"],
        json!({"synced_tip":oracle.synced_tip, "ledger_revision":observed_revision(&root.join("ledger.sqlite"))?})
    );
    Ok(())
}

fn assert_read_failure(
    root: &Path,
    oracle: &OracleReplies,
    failed_id: &str,
    expected_diagnostics: &[&str],
) -> TestResult<()> {
    let earlier = oracle
        .cases
        .first()
        .ok_or("missing successful oracle case")?;
    let earlier_id = earlier.answer["id"]
        .as_str()
        .ok_or("missing oracle finding id")?;
    let output = finding(root, &[earlier_id, failed_id])?;
    assert!(!output.status.success(), "finding {failed_id} gave a reply");
    assert_eq!(
        output.stdout.as_slice(),
        b"",
        "the failed request wrote a reply"
    );
    let diagnostic = String::from_utf8(output.stderr)?;
    assert_eq!(diagnostic.lines().count(), 1, "{diagnostic}");
    for &expected in expected_diagnostics {
        assert!(diagnostic.contains(expected), "{diagnostic}");
    }
    Ok(())
}
