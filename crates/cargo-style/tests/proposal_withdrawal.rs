//! Compare the proposal withdrawal plans for the same ledger and issues.

#[path = "support/parity.rs"]
mod support;

use std::fs;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use serde_json::Value;
use serde_json::json;
use support::TestResult;
use support::output_with_input;

#[test]
fn pending_and_stored_proposal_withdrawals_match_python() -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-proposal-withdrawal-parity-");
    let root = directory.path();
    fs::create_dir(root.join("home"))?;
    let oracle = json_reply(&support::restore(root, "oracle/proposal_withdrawal")?)?;
    for (name, pending) in [("pending", &oracle["request"]), ("stored", &json!({}))] {
        let ledger = root.join(format!("{name}.sqlite"));
        let original = fs::read(&ledger)?;
        let reply = json_reply(&output_with_input(
            FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
                .args(["proposal-withdrawal", "--ledger"])
                .arg(&ledger),
            &serde_json::to_vec(pending)?,
        )?)?;
        assert_eq!(reply["closes"], oracle[name]["closes"]);
        assert_eq!(reply["refreshes"], oracle[name]["refreshes"]);
        assert_eq!(fs::read(&ledger)?, original);
    }
    Ok(())
}

fn json_reply(output: &Output) -> TestResult<Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}
