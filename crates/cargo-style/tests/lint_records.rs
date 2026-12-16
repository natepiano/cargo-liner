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
use support::ParityCheckout;
use support::ParityPython;
use support::TestResult;
use support::output_with_input;
use support::parity_checkout;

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

    let output = output_with_input(
        FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", &global)
            .env("XDG_CONFIG_HOME", &config)
            .args(["lint-records", "--checkout"])
            .arg(&checkout)
            .arg("--repo")
            .arg(&repo)
            .args(["--tip", "HEAD", "--rewritten"]),
        LINT_OUTPUT,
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
    if let ParityCheckout::Enabled(python) = parity_checkout()? {
        assert_python_records(&python, directory.path(), &reply)?;
    }
    Ok(())
}

fn assert_python_records(python: &ParityPython, root: &Path, reply: &Value) -> TestResult<()> {
    let home = root.join("home");
    fs::create_dir(&home)?;
    let output = output_with_input(
        python
            .command()
            .env("HOME", home)
            .env("CONF_DIR", root.join("config"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("-c")
            .arg(include_str!("oracle/lint_records.py"))
            .arg(root),
        LINT_OUTPUT,
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(reply, &serde_json::from_slice::<Value>(&output.stdout)?);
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
