use std::error::Error;
use std::fs;
use std::path::Path;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;

use super::MainChanges;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::queue::reply::TicketKind;

const SOURCE: &str = "crates/alpha/src/lib.rs";
const OTHER: &str = "crates/alpha/src/other.rs";
const CONTENT: &str = "fn fixture() {}\n";

#[test]
fn ticket_sync_waits_for_the_copy_destination_only() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_tempdir("cargo-style-copy-sync-");
    let repo = fixture.path();
    let synced = init(repo)?;
    let copied = "crates/alpha/src/copied.rs";
    let _ = fs::copy(repo.join(SOURCE), repo.join(copied))?;
    let changes = observe_main(repo, &synced)?;

    assert_ticket_wait(&changes, SOURCE, false);
    assert_ticket_wait(&changes, OTHER, false);
    assert_ticket_wait(&changes, copied, true);
    Ok(())
}

#[test]
fn ticket_sync_waits_for_either_rename_endpoint() -> Result<(), Box<dyn Error>> {
    let fixture = fixture_tempdir("cargo-style-rename-sync-");
    let repo = fixture.path();
    let synced = init(repo)?;
    let moved = "crates/alpha/src/moved.rs";
    fs::rename(repo.join(SOURCE), repo.join(moved))?;
    let changes = observe_main(repo, &synced)?;

    assert_ticket_wait(&changes, SOURCE, true);
    assert_ticket_wait(&changes, moved, true);
    assert_ticket_wait(&changes, OTHER, false);
    Ok(())
}

#[test]
fn ticket_sync_waits_only_for_listed_build_inputs_after_copies_and_renames()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture_tempdir("cargo-style-build-input-sync-");
    let repo = fixture.path();
    let synced = init(repo)?;
    let copied = ["Cargo.lock", "crates/alpha/build.rs"];
    let renamed = [
        ("Cargo.toml", "Cargo.toml.old"),
        ("crates/alpha/Cargo.toml", "crates/alpha/Cargo.toml.old"),
    ];
    for path in copied {
        let _ = fs::copy(repo.join(SOURCE), repo.join(path))?;
    }
    for (path, destination) in renamed {
        fs::rename(repo.join(path), repo.join(destination))?;
    }
    let changes = observe_main(repo, &synced)?;

    assert_ticket_wait(&changes, SOURCE, false);
    for path in copied {
        assert_ticket_wait(&changes, path, true);
    }
    for (path, destination) in renamed {
        assert_ticket_wait(&changes, path, true);
        assert_ticket_wait(&changes, destination, true);
    }
    Ok(())
}

fn init(repo: &Path) -> Result<String, Box<dyn Error>> {
    let _ = git(repo, &["init", "-q"])?;
    fs::create_dir_all(repo.join("crates/alpha/src"))?;
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/alpha\"]\n",
    )?;
    fs::write(
        repo.join("crates/alpha/Cargo.toml"),
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
    )?;
    fs::write(repo.join(SOURCE), CONTENT)?;
    fs::write(repo.join(OTHER), "fn other() {}\n")?;
    commit(repo)
}

fn observe_main(repo: &Path, synced: &str) -> Result<MainChanges, Box<dyn Error>> {
    let pushed = CommitResolution::Resolved(commit(repo)?);
    let mut source = FindingSource::open(repo)?;
    let changes = MainChanges::read(&mut source, &pushed, synced);
    assert!(changes.moved());
    Ok(changes)
}

fn assert_ticket_wait(changes: &MainChanges, path: &str, waits: bool) {
    let wait = changes.ticket_wait(TicketKind::Read, "crates/alpha", "", &[path.to_owned()]);
    let reason = waits.then(|| format!("read crates/alpha: main touched {path}"));
    assert_eq!(wait.map(|wait| wait.reason), reason, "{path}");
}

fn commit(repo: &Path) -> Result<String, Box<dyn Error>> {
    let _ = git(repo, &["add", "--all"])?;
    let _ = git(repo, &["commit", "-qm", "Record fixture files"])?;
    git(repo, &["rev-parse", "HEAD"])
}

fn git(repo: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = FixtureCommand::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Sync Fixture",
            "-c",
            "user.email=sync@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "maintenance.auto=false",
        ])
        .args(args)
        .output()?;
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
