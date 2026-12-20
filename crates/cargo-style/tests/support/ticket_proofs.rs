//! Read one ordered batch through the ticket command.

use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use serde_json::Value;

use super::support::TestResult;
use super::support::parity;

pub(super) fn read(root: &Path, request: &Value) -> TestResult<Output> {
    parity::output_with_input(
        FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
            .env("HOME", root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["ticket", "checkpoint", "--repo"])
            .arg(root.join("repo"))
            .arg("--ledger")
            .arg(root.join("ledger.sqlite")),
        &serde_json::to_vec(request)?,
    )
}
