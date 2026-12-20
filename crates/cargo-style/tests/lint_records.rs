//! Check the records prepared from one verifier run.

#[path = "support/parity.rs"]
mod support;

use std::fs;
use std::path::Path;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_git_command;
use cargo_berth_test_support::fixture_tempdir;
use serde_json::Value;
use serde_json::json;
use support::TestResult;
use support::output_with_input;
use support::restore;

const LINT_OUTPUT: &[u8] = b"style-lint: clippy start\n  --> src/lib.rs:1:1\n\
    style-lint: clippy passed\nstyle-lint: rustfmt start\nstyle-lint: rustfmt passed\n";
const CLIPPY_CONFIG: &str = "# Recorded clippy configuration\n";
const RULE: &str = "---\ntier: A\nmechanism: clippy\n---\n# Lint rule\n";

#[test]
fn prepares_records_for_the_checked_commit() -> TestResult<()> {
    let directory = fixture_tempdir("cargo-style-lint-records-");
    let repo = directory.path().join("repo");
    let checkout = directory.path().join("lint-checkout");
    let global = directory.path().join("global-rules");
    let config = directory.path().join("xdg-config");
    fs::create_dir_all(repo.join("src"))?;
    fs::create_dir_all(repo.join("docs/style"))?;
    fs::create_dir_all(global.join("rust"))?;
    fs::create_dir_all(config.join("cargo-mend"))?;
    fs::write(
        config.join("cargo-mend/config.toml"),
        "# Global mend configuration\n",
    )?;
    fs::write(repo.join("docs/style/lint.md"), RULE)?;
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = 'fixture'\nversion = '0.1.0'\n",
    )?;
    fs::write(repo.join("src/lib.rs"), "pub fn fixture() {}\n")?;
    fs::write(repo.join("clippy.toml"), CLIPPY_CONFIG)?;
    let _ = git(&repo, &["init", "-q", "--object-format=sha1"])?;
    let _ = git(&repo, &["add", "--all"])?;
    let _ = git(&repo, &["commit", "-qm", "Record lint inputs"])?;
    let tip = git(&repo, &["rev-parse", "HEAD"])?;
    let tree = git(&repo, &["rev-parse", concat!("HEAD^{", "tree}")])?;
    let pin = git(&repo, &["rev-parse", "HEAD:docs/style/lint.md"])?;
    fs::write(repo.join("clippy.toml"), "# Later clippy configuration\n")?;

    let request = json!({"operation":"lint_records","scope":"workspace","checkout":checkout,
        "repo":repo,"tip":"HEAD","rewritten":true,"status":0,"output":std::str::from_utf8(LINT_OUTPUT)?});
    let setup = json!({"operation":"repository_setup"});
    let output = output_with_input(
        FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", &global)
            .env("XDG_CONFIG_HOME", &config)
            .arg("ticket-work"),
        format!("{setup}\n{request}\n").as_bytes(),
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        reply["target"],
        json!({"tip": tip, "tree": tree, "scope": "workspace"})
    );
    let records = reply["records"].as_array().ok_or("missing lint records")?;
    assert_eq!(records.len(), 3);
    assert!(
        records
            .iter()
            .all(|record| record["passed"].as_bool() == Some(false))
    );
    assert_eq!(records[0]["diagnostics"], json!({"src/lib.rs": 1}));
    assert_eq!(
        records[0]["inputs"]["rule_blobs"],
        json!({"local:docs/style/lint.md": pin})
    );
    assert_eq!(records[1]["inputs"]["rule_blobs"], json!({}));
    assert_eq!(records[2]["inputs"]["rule_blobs"], json!({}));
    let hashes = [
        "2d92b38685c6e5759132472f7d4493e93caf6588b420defa6060173edf618746",
        "b539f19020c0d5765d6e7f6cb5d73769b11e74129adfe88e6177288c4d258832",
        "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945",
    ];
    for (record, hash) in records.iter().zip(hashes) {
        assert_eq!(record["inputs"]["config_hash"], hash);
    }
    assert_python_records(&tip, directory.path(), &reply)
}

fn assert_python_records(tip: &str, root: &Path, reply: &Value) -> TestResult<()> {
    let output = restore(root, "lint_records")?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The commit time varies. The tree and rule pins stay fixed.
    let recorded = String::from_utf8(output.stdout)?.replace("@TIP@", tip);
    assert_eq!(reply, &serde_json::from_str::<Value>(&recorded)?);
    Ok(())
}

fn git(repo: &Path, arguments: &[&str]) -> TestResult<String> {
    let output = fixture_git_command()
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Lint Fixture",
            "-c",
            "user.email=lint@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(arguments)
        .output()?;
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
