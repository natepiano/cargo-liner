//! Keep approved findings open when the old file disappears without proof of removal.

#[path = "support/search.rs"]
mod search;
#[path = "support/parity.rs"]
mod support;

use std::fs;
use std::path::Path;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;
use support::TestResult;

const PATH: &str = "crates/alpha/src/lib.rs";
const TARGET: &str = "fn find_in_group() {\n    inspect_members();\n}\n";
const OTHER: &str = "fn other_group() {}\n";

#[derive(Debug)]
enum Change {
    Module,
    Split,
    Rename,
    Include,
    PartialMove,
    NoOldFile,
    MissingCommit,
    OtherBranch,
    Removal,
}

#[test]
fn next_requires_proof_before_it_waives_a_missing_file() -> TestResult<()> {
    for change in [
        Change::Module,
        Change::Split,
        Change::Rename,
        Change::Include,
        Change::PartialMove,
        Change::NoOldFile,
        Change::MissingCommit,
        Change::OtherBranch,
        Change::Removal,
    ] {
        check_change(&change).map_err(|error| format!("{change:?}: {error}"))?;
    }
    Ok(())
}

fn check_change(change: &Change) -> TestResult<()> {
    let fixture = fixture_tempdir("cargo-style-moved-finding-");
    let root = fixture.path();
    let restored = support::restore(root, "next/decision-waive-absent-sites")?;
    assert!(
        restored.status.success(),
        "{change:?}: {}",
        String::from_utf8_lossy(&restored.stderr)
    );
    let directory = root.join("site-moved");
    let repo = directory.join("repo");
    let src = repo.join("crates/alpha/src");
    let original = format!("{TARGET}{OTHER}");
    fs::write(repo.join(PATH), &original)?;
    let judged = commit(&repo, "Read the declaration")?;
    let anchor = match change {
        Change::MissingCommit => "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        Change::OtherBranch => {
            git(&repo, &["switch", "-c", "other"])?;
            fs::write(repo.join(PATH), TARGET)?;
            let branch = commit(&repo, "Read the declaration on another branch")?;
            git(&repo, &["switch", "style-unit"])?;
            branch
        },
        _ => String::new(),
    };
    fs::remove_file(repo.join(PATH))?;
    match change {
        Change::Module => {
            fs::create_dir(src.join("lib"))?;
            fs::write(src.join("lib/mod.rs"), original)?;
        },
        Change::Split => {
            fs::write(src.join("group.rs"), "fn find_in_group() {}\n")?;
            fs::write(src.join("other.rs"), OTHER)?;
        },
        Change::Rename => {
            fs::write(src.join("group.rs"), "fn locate() { inspect_members(); }\n")?;
        },
        Change::Include => {
            fs::write(src.join("group.inc"), TARGET)?;
            fs::write(src.join("other.rs"), "include!(\"group.inc\");\n")?;
        },
        Change::PartialMove => {
            fs::write(src.join("other.rs"), "fn other() {\n    inspect_members();\n}\n")?;
        },
        Change::NoOldFile | Change::MissingCommit | Change::OtherBranch | Change::Removal => {},
    }
    let tip = commit(&repo, "Remove the old path")?;
    for branch in ["main", "style/main"] {
        git(&repo, &["update-ref", &format!("refs/heads/{branch}"), &tip])?;
    }
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    let revision = if matches!(change, Change::NoOldFile) {
        &tip
    } else {
        &judged
    };
    ledger.execute("UPDATE sync SET tip = ?1", [&tip])?;
    ledger.execute("UPDATE tickets SET base = ?1, checkpoint = ?1", [revision])?;
    ledger.execute(
        "UPDATE held_findings SET anchor_commit = ?1, text = 'fn find_in_group in lib.rs'",
        [anchor],
    )?;
    let unit: String = ledger.query_row("SELECT unit FROM tickets", [], |row| row.get(0))?;
    let id: String = ledger.query_row(
        "SELECT finding_id FROM held_findings WHERE state = 'filed'",
        [],
        |row| row.get(0),
    )?;
    let state = tempfile::tempdir_in(root)?;
    let first = next(root, &directory, &unit, state.path())?;
    let second = next(root, &directory, &unit, state.path())?;
    assert_eq!(first["notes"], second["notes"], "{change:?}");
    assert_eq!(first["effects"], second["effects"], "{change:?}");
    let effects = first["effects"].as_array().ok_or("missing effects")?;
    let notes = first["notes"].as_array().ok_or("missing notes")?;
    if matches!(change, Change::Removal) {
        let reason = format!("{PATH} is not in synced commit {tip}");
        assert!(
            effects.iter().any(|effect| {
                effect["kind"] == "waive"
                    && effect["finding_ids"] == json!([id])
                    && effect["reason"] == reason
            }),
            "{change:?}: {first}"
        );
        assert!(
            notes.iter().any(|note| note["kind"] == "decision_waive" && note["reason"] == reason),
            "{change:?}: {first}"
        );
    } else {
        assert!(
            effects.iter().all(|effect| !matches!(
                effect["kind"].as_str(),
                Some("waive" | "follow_declarations" | "close")
            )),
            "{change:?}: {first}"
        );
        assert!(
            notes.iter().any(|note| {
                note["kind"] == "finding_wait"
                    && note["path"] == PATH
                    && note["reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("new reading"))
            }),
            "{change:?}: {first}"
        );
    }
    Ok(())
}

fn commit(repo: &Path, message: &str) -> TestResult<String> {
    git(repo, &["add", "-A"])?;
    git(repo, &["commit", "-m", message])?;
    git(repo, &["rev-parse", "HEAD"])
}

fn git(repo: &Path, arguments: &[&str]) -> TestResult<String> {
    let output = FixtureCommand::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(arguments)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8(output.stderr)?.into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn next(root: &Path, directory: &Path, unit: &str, state: &Path) -> TestResult<Value> {
    let output = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
        .current_dir(directory)
        .env("PATH", search::path()?)
        .env("HOME", root.join("home"))
        .env("CONF_DIR", root.join("home/.claude/config"))
        .env("TMPDIR", root.join("temp"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("SHOWRUNNER_STATE_DIR", directory.join("showrunners"))
        .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
        .env("STAFF_FILE", root.join("staff.json"))
        .env(support::STATE_DIRECTORY, state)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["next", "--repo"])
        .arg(directory.join("repo"))
        .arg("--ledger")
        .arg(directory.join("ledger.sqlite"))
        .args(["--unit", unit, "--state"])
        .arg(directory.join("state.json"))
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8(output.stderr)?.into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}
