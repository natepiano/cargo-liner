//! Exercise ticket work requests with committed Git fixtures.

#[path = "support/git_command.rs"]
mod git_command;
#[path = "support/process.rs"]
mod process;

use std::fs;
use std::path::Path;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use serde_json::Value;
use serde_json::json;

use crate::process::TestResult;

#[test]
fn verifies_packages_in_stage_order_from_the_snapshot() -> TestResult<()> {
    let repository = fixture_tempdir("cargo-style-ticket-verify-");
    let repo = repository.path();
    git(repo, &["init", "--quiet"])?;
    fs::write(repo.join("Cargo.toml"), "[workspace]\n")?;
    write_package(repo, "lib", "zulu")?;
    write_package(repo, "lib/tools", "alpha")?;
    write_package(repo, "extra", "zulu")?;
    git(repo, &["add", "."])?;
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "Record manifests",
        ],
    )?;
    let snapshot = git(repo, &["rev-parse", "HEAD"])?;
    let tree = git(repo, &["rev-parse", concat!("HEAD^{", "tree}")])?;
    fs::write(
        repo.join("lib/tools/Cargo.toml"),
        "[package]\nname = 'dirty'\n",
    )?;

    let plan = verify_plan(
        repo,
        &snapshot,
        &["lib/tools/src/lib.rs", "extra/Cargo.lock", "README.md"],
    )?;
    assert_eq!(plan["tree"], tree);
    assert_eq!(
        plan["steps"],
        json!([
            {"stage": "check", "package": "alpha"},
            {"stage": "check", "package": "zulu"},
            {"stage": "lint", "package": "alpha"},
            {"stage": "lint", "package": "zulu"},
            {"stage": "test", "package": "alpha"},
            {"stage": "test", "package": "zulu"}
        ])
    );

    let workspace = verify_plan(repo, &snapshot, &["Cargo.lock", "lib/tools/Cargo.toml"])?;
    assert_eq!(
        workspace["steps"],
        json!([
            {"stage": "check", "package": ""},
            {"stage": "lint", "package": ""},
            {"stage": "test", "package": ""}
        ])
    );
    Ok(())
}

fn verify_plan(repo: &Path, snapshot: &str, changed: &[&str]) -> TestResult<Value> {
    let request = json!({
        "operation": "verify_plan",
        "repo": repo,
        "snapshot": snapshot,
        "crate": "lib",
        "changed": changed
    });
    let output =
        process::start(FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style")).arg("ticket-work"))?
            .output_with_input(&serde_json::to_vec(&request)?)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn write_package(repo: &Path, folder: &str, name: &str) -> TestResult<()> {
    let directory = repo.join(folder);
    fs::create_dir_all(&directory)?;
    fs::write(
        directory.join("Cargo.toml"),
        format!("[package]\nname = {name:?}\n"),
    )?;
    Ok(())
}

fn git(repo: &Path, arguments: &[&str]) -> TestResult<String> {
    git_command::git_input(repo, arguments, &[])
}
