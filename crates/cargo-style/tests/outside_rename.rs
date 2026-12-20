//! Compare outside rename replies with the pinned Python ledger.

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

const REPAIR_CASES: &[&str] = &[
    "nested_trait_crate",
    "raw_cfg_argument",
    "field_python_whitespace",
];

#[derive(Deserialize)]
struct OutsideCase {
    name:   String,
    answer: Value,
}

#[derive(Deserialize)]
struct MissingCandidateSource {
    id:   String,
    blob: String,
    path: String,
    read: String,
}

#[derive(Deserialize)]
struct OracleReplies {
    synced_tip:     String,
    cases:          Vec<OutsideCase>,
    missing_source: MissingCandidateSource,
}

#[test]
fn outside_rename_matches_python_in_request_order() -> TestResult<()> {
    let temporary = fixture_tempdir("cargo-style-outside-rename-");
    let root = temporary.path();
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

    let oracle = oracle_replies(root)?;
    for name in REPAIR_CASES {
        assert!(
            oracle.cases.iter().any(|case| case.name == *name),
            "Missing finding {name}"
        );
    }
    let ledger = root.join("ledger.sqlite");
    let saved = std::fs::read(&ledger)?;
    let ids = assert_outside_reply(root, &oracle)?;
    let first_id = ids.first().ok_or("missing successful finding")?;
    assert_missing_candidate_source(root, first_id, &oracle)?;
    assert_eq!(std::fs::read(ledger)?, saved, "The ledger bytes changed");
    Ok(())
}

fn oracle_replies(root: &Path) -> TestResult<OracleReplies> {
    let home = root.join("home");
    std::fs::create_dir(&home)?;
    let output = support::restore(root, "oracle/outside_rename")?;
    assert!(
        output.status.success(),
        "The Python outside rename oracle failed: {}",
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

fn assert_outside_reply<'a>(root: &Path, oracle: &'a OracleReplies) -> TestResult<Vec<&'a str>> {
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
        "The finding request failed: {}",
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
    let mut mismatches = Vec::new();
    for (actual, expected) in findings.iter_mut().zip(&oracle.cases) {
        if expected.answer["status"] != "unknown_finding" {
            let fields = actual.as_object_mut().ok_or("expected a finding object")?;
            for field in [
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
        if *actual != expected.answer {
            mismatches.push(format!(
                "Finding {}\n  Rust: {actual}\nPython: {}",
                expected.name, expected.answer
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    assert_eq!(reply["schema"], 7);
    assert_eq!(
        reply["observed"],
        json!({"synced_tip": oracle.synced_tip, "ledger_revision": observed_revision(&root.join("ledger.sqlite"))?})
    );
    Ok(ids)
}

fn assert_missing_candidate_source(
    root: &Path,
    first_id: &str,
    oracle: &OracleReplies,
) -> TestResult<()> {
    let missing = &oracle.missing_source;
    let (directory, file) = missing.blob.split_at_checked(2).ok_or("invalid blob id")?;
    std::fs::remove_file(root.join("repo/.git/objects").join(directory).join(file))?;
    let failed = ticket_proofs::read(
        root,
        &root.join("ledger.sqlite"),
        &json!({"operation":"outside_rename","rules":root.join("rules.json"),"ids":[first_id,missing.id]}),
    )?;
    assert!(!failed.status.success());
    assert_eq!(failed.stdout.as_slice(), b"");
    let ticket_error = String::from_utf8(failed.stderr)?;
    assert!(ticket_error.contains(&missing.blob), "{ticket_error}");
    let output = finding(root, &[first_id, &missing.id])?;
    assert!(
        !output.status.success(),
        "The request accepted a missing candidate blob"
    );
    assert_eq!(
        output.stdout.as_slice(),
        b"",
        "The failed request wrote a reply"
    );
    let diagnostic = String::from_utf8(output.stderr)?;
    assert_eq!(diagnostic.lines().count(), 1, "{diagnostic}");
    let context = format!(
        "cannot prove outside rename for {} from {} to {}",
        missing.path, missing.read, oracle.synced_tip
    );
    for expected in [
        context.as_str(),
        "read prior candidate declarations",
        missing.blob.as_str(),
    ] {
        assert!(diagnostic.contains(expected), "{diagnostic}");
        assert!(ticket_error.contains(expected), "{ticket_error}");
    }
    Ok(())
}
