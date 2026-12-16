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
    ticket_work(&request)
}

fn ticket_work(request: &Value) -> TestResult<Value> {
    let output =
        process::start(FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style")).arg("ticket-work"))?
            .output_with_input(&serde_json::to_vec(request)?)?;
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

#[test]
fn gate_checks_coverage_ancestry_and_limits_reference_edits() -> TestResult<()> {
    let repository = fixture_tempdir("cargo-style-ticket-gate-");
    let repo = repository.path();
    git(repo, &["init", "--quiet"])?;
    git(repo, &["config", "user.name", "Fixture"])?;
    git(repo, &["config", "user.email", "fixture@example.invalid"])?;
    fs::write(repo.join("lib.rs"), "mod old;\n")?;
    git(repo, &["add", "."])?;
    git(repo, &["commit", "-qm", "Record the base"])?;
    let base = git(repo, &["rev-parse", "HEAD"])?;
    git(
        repo,
        &["commit", "--allow-empty", "-qm", "Import style work"],
    )?;
    let imported = git(repo, &["rev-parse", "HEAD"])?;
    let mut coverage = json!({
        "operation": "gate_plan", "origin": "coverage", "repo": repo,
        "recorded_base": base, "style_branch": imported, "source_base": "", "unjudged": []
    });
    assert_eq!(ticket_work(&coverage)?["base"], imported);
    coverage["style_branch"] = json!(base);
    coverage["recorded_base"] = json!(imported);
    assert_eq!(ticket_work(&coverage)?["base"], imported);
    coverage["source_base"] = json!(base);
    assert_eq!(ticket_work(&coverage)?["base"], base);
    coverage["unjudged"] = json!([["rule", "lib.rs"]]);
    assert_eq!(
        ticket_work(&coverage)?,
        json!({"next":"review", "messages":["unjudged: rule lib.rs"]})
    );

    fs::write(repo.join("lib.rs"), "mod new;\n")?;
    fs::create_dir(repo.join("old"))?;
    fs::write(repo.join("old/child.rs"), "")?;
    fs::write(repo.join("allowed.rs"), "")?;
    fs::write(repo.join("mechanical.rs"), "")?;
    let mut proposal = json!({
        "operation":"gate_plan", "origin":"proposal", "repo":repo,
        "allowed":["allowed.rs"], "widened":[], "mechanical":["mechanical.rs"],
        "references":["lib.rs", "old/child.rs"], "moves":[["old.rs","new.rs"]]
    });
    assert_eq!(
        ticket_work(&proposal)?["messages"],
        json!([
            "files outside approved findings: old/child.rs (in old/, the folder of a renamed module: a person moves it)"
        ])
    );
    proposal["widened"] = json!(["old/child.rs"]);
    let plan = ticket_work(&proposal)?;
    assert_eq!(plan["next"], "check_renames");
    assert_eq!(
        plan["changed"],
        json!(["allowed.rs", "lib.rs", "mechanical.rs", "old/child.rs"])
    );
    Ok(())
}
