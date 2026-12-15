//! Compare the pending withdrawal proof with Python on the same ledger.

#[path = "support/parity.rs"]
mod support;

use std::fs;
use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use serde_json::Value;
use support::ParityCheckout;
use support::ParityPython;
use support::TestResult;
use support::output_with_input;
use support::parity_checkout;

const ORACLE: &[u8] = include_bytes!("oracle/finding_withdrawal.py");

#[test]
fn finding_withdrawal_matches_python_and_keeps_builds() -> TestResult<()> {
    let ParityCheckout::Enabled(checkout) = parity_checkout()? else {
        return Ok(());
    };
    let directory = fixture_tempdir("cargo-style-finding-withdrawal-");
    let root = directory.path();
    let oracle = python_reply(&checkout, root)?;
    let database = root.join("ledger.sqlite");
    let saved = fs::read(&database)?;
    let reply = json_reply(
        &output_with_input(
            FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
                .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
                .args(["finding", "--withdraw", "--repo"])
                .arg(root.join("repo"))
                .arg("--ledger")
                .arg(&database),
            &[],
        )?,
        "Rust",
    )?;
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

fn assert_finding_ids(entries: &Value, expected: [&str; 2]) -> TestResult<()> {
    let ids: Vec<Option<&str>> = entries
        .as_array()
        .ok_or("expected withdrawal entries")?
        .iter()
        .map(|entry| entry["finding_id"].as_str())
        .collect();
    assert_eq!(ids, expected.map(Some));
    Ok(())
}

fn python_reply(checkout: &ParityPython, root: &Path) -> TestResult<Value> {
    let home = root.join("home");
    fs::create_dir(&home)?;
    let helpers = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
    let output = output_with_input(
        checkout
            .command()
            .env("HOME", home)
            .env("CONF_DIR", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("PYTHONPATH", helpers)
            .arg("-")
            .arg(root),
        ORACLE,
    )?;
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
