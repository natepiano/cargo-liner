//! Keep approved findings open when code moves or the old file disappears.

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
    Removal,
}

#[test]
fn next_keeps_a_finding_open_when_its_file_disappears() -> TestResult<()> {
    for change in [
        Change::Module,
        Change::Split,
        Change::Rename,
        Change::Include,
        Change::Removal,
    ] {
        check_change(&change).map_err(|error| format!("{change:?}: {error}"))?;
    }
    Ok(())
}

fn check_change(change: &Change) -> TestResult<()> {
    let fixture = fixture_tempdir("cargo-style-moved-finding-");
    let root = fixture.path();
    restore(root, "next/decision-waive-absent-sites")?;
    let directory = root.join("site-moved");
    let repo = directory.join("repo");
    let src = repo.join("crates/alpha/src");
    let original = format!("{TARGET}{OTHER}");
    fs::write(repo.join(PATH), &original)?;
    let judged = commit(&repo, "Read the declaration")?;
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
        Change::Removal => {},
    }
    let ledger = sync_change(&directory, "Remove the old path")?;
    ledger.execute("UPDATE tickets SET base = ?1, checkpoint = ?1", [judged])?;
    ledger.execute(
        "UPDATE held_findings SET anchor_commit = '', text = 'fn find_in_group in lib.rs'",
        [],
    )?;
    assert_wait_on_unchanged_ledger(
        root,
        &directory,
        &ledger,
        &format!("{PATH} is gone. Its code may have moved and needs a new reading."),
    )
}

#[test]
fn a_clean_judgment_of_the_old_file_cannot_waive_a_move_to_two_files() -> TestResult<()> {
    check_two_destinations("stays_here!(2);\n")
}

#[test]
fn a_comment_in_the_old_file_cannot_hide_a_move_to_two_files() -> TestResult<()> {
    check_two_destinations("// moved_away!(1);\nstays_here!(2);\n")
}

fn check_two_destinations(old_file: &str) -> TestResult<()> {
    let fixture = fixture_tempdir("cargo-style-two-destinations-");
    let root = fixture.path();
    restore(root, "next/waiver-releases-rank")?;
    let directory = root.join("waiver-releases-rank");
    let repo = directory.join("repo");
    let src = repo.join("crates/alpha/src");
    fs::write(repo.join(PATH), old_file)?;
    fs::copy(src.join("other.rs"), src.join("third.rs"))?;
    let ledger = sync_change(&directory, "Copy the moved line to a second file")?;
    let fingerprint = git(&repo, &["rev-parse", &format!("HEAD:{PATH}")])?;
    let judgment = ledger.execute(
        r#"UPDATE judgments SET "commit" = (SELECT tip FROM sync), input_fingerprint = ?1
           WHERE id = 4 AND verdict = 'clean' AND path = ?2"#,
        [fingerprint.as_str(), PATH],
    )?;
    assert_eq!(judgment, 1);
    ledger.execute("UPDATE held_findings SET text = 'moved_away!(1);'", [])?;
    assert_wait_on_unchanged_ledger(
        root,
        &directory,
        &ledger,
        "Code from crates/alpha/src/lib.rs moved to crates/alpha/src/other.rs or \
         crates/alpha/src/third.rs. It needs a new reading.",
    )
}

fn restore(root: &Path, group: &str) -> TestResult<()> {
    let restored = support::restore(root, group)?;
    assert!(
        restored.status.success(),
        "{group}: {}",
        String::from_utf8_lossy(&restored.stderr)
    );
    Ok(())
}

fn sync_change(directory: &Path, message: &str) -> TestResult<Connection> {
    let repo = directory.join("repo");
    let tip = commit(&repo, message)?;
    for branch in ["main", "style/main"] {
        git(
            &repo,
            &["update-ref", &format!("refs/heads/{branch}"), &tip],
        )?;
    }
    let ledger = Connection::open(directory.join("ledger.sqlite"))?;
    ledger.execute("UPDATE sync SET tip = ?1", [&tip])?;
    Ok(ledger)
}

fn assert_wait_on_unchanged_ledger(
    root: &Path,
    directory: &Path,
    ledger: &Connection,
    reason: &str,
) -> TestResult<()> {
    let unit: String = ledger.query_row("SELECT unit FROM tickets", [], |row| row.get(0))?;
    let state = tempfile::tempdir_in(root)?;
    let first = next(root, directory, &unit, state.path())?;
    let repeated = next(root, directory, &unit, state.path())?;
    assert_eq!(first["notes"], repeated["notes"]);
    assert_eq!(first["effects"], repeated["effects"]);
    let effects = first["effects"].as_array().ok_or("missing effects")?;
    let notes = first["notes"].as_array().ok_or("missing notes")?;
    assert!(
        effects.iter().all(|effect| !matches!(
            effect["kind"].as_str(),
            Some("waive" | "follow_declarations" | "close")
        )),
        "{first}"
    );
    assert!(
        notes.iter().any(|note| {
            note["kind"] == "finding_wait" && note["path"] == PATH && note["reason"] == reason
        }),
        "{first}"
    );
    Ok(())
}

fn commit(repo: &Path, message: &str) -> TestResult<String> {
    git(repo, &["add", "-A", "--", "crates/alpha/src"])?;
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
