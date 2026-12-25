//! Compare the pending withdrawal proof with Python on the same ledger.

#[path = "support/parity.rs"]
mod support;

use std::fs;
use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;
use support::TestResult;
use support::output_with_input;

#[test]
fn finding_withdrawal_matches_python_and_keeps_builds() -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-finding-withdrawal-");
    let root = directory.path();
    let oracle = python_reply(root)?;
    let database = root.join("ledger.sqlite");
    let saved = fs::read(&database)?;
    let reply = finding_withdrawal(root)?;
    assert_eq!(fs::read(database)?, saved);
    assert_eq!(reply["withdrawn"], oracle["withdrawn"]);
    assert_eq!(reply["kept"], oracle["kept"]);
    assert_finding_ids(
        &reply["withdrawn"],
        ["body-withdrawn", "judgment-withdrawn"],
    )?;
    assert_finding_ids(&reply["kept"], ["body-kept", "judgment-kept"])?;
    assert_eq!(reply["kept"][0]["ticket"], "1");
    assert_eq!(reply["kept"][1]["ticket"], "2");
    Ok(())
}

fn finding_withdrawal(root: &Path) -> TestResult<Value> {
    json_reply(
        &output_with_input(
            FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
                .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
                .args(["finding", "--withdraw", "--repo"])
                .arg(root.join("repo"))
                .arg("--ledger")
                .arg(root.join("ledger.sqlite")),
            &[],
        )?,
        "Rust",
    )
}

#[test]
fn held_judgment_withdraws_only_when_its_ticket_has_a_finding_at_the_cell() -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-held-judgment-");
    let root = directory.path();
    let _ = python_reply(root)?;
    let db = Connection::open(root.join("ledger.sqlite"))?;
    // The later ticket records "held", but it has no finding at either cell.
    assert_eq!(
        db.execute(
            "UPDATE judgments SET verdict='held' WHERE ticket='newer'",
            []
        )?,
        4
    );
    let reply = finding_withdrawal(root)?;
    assert_finding_ids(&reply["withdrawn"], ["body-withdrawn"])?;
    assert_finding_ids(&reply["kept"], ["body-kept"])?;

    // A finding of the later ticket at a different cell does not count.
    db.execute_batch(
        "CREATE TEMP TABLE newer AS SELECT * FROM held_findings
             WHERE finding_id IN ('judgment-withdrawn','judgment-kept');
         UPDATE newer SET finding_id='newer-'||finding_id,ticket='newer',state='built',
             build_ticket='',text='fn other_name() {}',before='other_name',path='src/stale.rs';
         INSERT INTO held_findings SELECT * FROM newer;",
    )?;
    let reply = finding_withdrawal(root)?;
    assert_finding_ids(&reply["withdrawn"], ["body-withdrawn"])?;
    assert_finding_ids(&reply["kept"], ["body-kept"])?;

    // A different finding at the cell counts in any state.
    db.execute_batch(
        "UPDATE held_findings SET path='src/withdrawn.rs' WHERE finding_id='newer-judgment-withdrawn';
         UPDATE held_findings SET path='src/kept.rs' WHERE finding_id='newer-judgment-kept';",
    )?;
    let reply = finding_withdrawal(root)?;
    assert_finding_ids(
        &reply["withdrawn"],
        ["body-withdrawn", "judgment-withdrawn"],
    )?;
    assert_finding_ids(&reply["kept"], ["body-kept", "judgment-kept"])?;

    // A finding that is withdrawn into the older finding does not count.
    db.execute_batch(
        "UPDATE held_findings SET state='withdrawn',duplicate_of=substr(finding_id,length('newer-')+1)
             WHERE ticket='newer';",
    )?;
    let reply = finding_withdrawal(root)?;
    assert_finding_ids(&reply["withdrawn"], ["body-withdrawn"])?;
    assert_finding_ids(&reply["kept"], ["body-kept"])
}

fn assert_finding_ids<const N: usize>(entries: &Value, expected: [&str; N]) -> TestResult<()> {
    let ids: Vec<Option<&str>> = entries
        .as_array()
        .ok_or("expected withdrawal entries")?
        .iter()
        .map(|entry| entry["finding_id"].as_str())
        .collect();
    assert_eq!(ids, expected.map(Some));
    Ok(())
}

fn python_reply(root: &Path) -> TestResult<Value> {
    let home = root.join("home");
    fs::create_dir(&home)?;
    let output = support::restore(root, "oracle/finding_withdrawal")?;
    json_reply(&output, "Python")
}

fn json_reply(output: &Output, reader: &str) -> TestResult<Value> {
    assert!(
        output.status.success(),
        "{reader} withdrawal proof: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn withdrawal(root: &Path) -> TestResult<Value> {
    json_reply(
        &output_with_input(
            FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
                .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
                .args(["ticket", "checkpoint", "--repo"])
                .arg(root.join("repo"))
                .arg("--ledger")
                .arg(root.join("ledger.sqlite")),
            br#"{"operation":"withdrawal"}"#,
        )?,
        "ticket",
    )
}

#[test]
fn withdrawal_cancels_stale_tickets_and_preserves_fresh_judgments() -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-generation-");
    let root = directory.path();
    let oracle = python_reply(root)?;
    let db = Connection::open(root.join("ledger.sqlite"))?;
    db.execute_batch("INSERT INTO rule_generations SELECT DISTINCT rule,rule_blob,0 FROM held_findings;
        INSERT INTO rule_generations VALUES ('removed','old',4),('absent','',2);
        UPDATE tickets SET rule_blobs=(SELECT json_object(rule,rule_blob) FROM held_findings WHERE finding_id='body-kept') WHERE id='2';
        UPDATE held_findings SET build_ticket='' WHERE finding_id='body-withdrawn';")?;
    let reply = withdrawal(root)?;
    assert_eq!(reply["withdrawn"], oracle["withdrawn"]);
    assert_eq!(reply["kept"], oracle["kept"]);
    assert_eq!(reply["cancelled"], json!(["2"]));
    assert_eq!(reply["generations"][0]["rule"], "local:docs/style/body.md");
    assert_eq!(
        reply["generations"][1],
        json!({"rule":"removed","generation":4,"current_blob":"","fresh_judgments":[]})
    );
    assert_eq!(
        reply["generations"]
            .as_array()
            .ok_or("missing changes")?
            .len(),
        2
    );
    db.execute_batch(
        "UPDATE rule_generations SET rule_blob='' WHERE rule LIKE '%stable.md';
        DELETE FROM sync;
        UPDATE tickets SET rule_blobs='{}';
        UPDATE held_findings SET build_ticket='2' WHERE finding_id='body-withdrawn';",
    )?;
    let unsynced = withdrawal(root)?;
    assert_eq!(unsynced["cancelled"], json!(["2"]));
    assert_eq!(unsynced["withdrawn"], json!([oracle["withdrawn"][0]]));
    assert_eq!(unsynced["kept"], json!([oracle["kept"][0]]));
    assert_eq!(
        unsynced["generations"][1]["fresh_judgments"],
        json!([1, 2, 3, 4, 5, 6, 7, 8])
    );
    Ok(())
}
