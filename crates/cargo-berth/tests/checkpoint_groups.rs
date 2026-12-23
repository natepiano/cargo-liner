#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Release tests for claims that share a checkpoint start.

use std::fs;
use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::CommandDeadlineExt as _;
use cargo_berth_test_support::FIRST_RUN;
use cargo_berth_test_support::GitDriver;
use cargo_berth_test_support::IntegrationRepository;
use cargo_berth_test_support::OptionalLocks;
use cargo_berth_test_support::assert_reservation_open;
use cargo_berth_test_support::assert_success;
use cargo_berth_test_support::berth_command;
use cargo_berth_test_support::json;
use serde_json::Value;
use tempfile::TempDir;
use tempfile::tempdir;

const BERTH: &str = env!("CARGO_BIN_EXE_cargo-berth");
const CLAIM_SESSION: &str = "widget.2026-12-14.12:13:07";
const GIT: GitDriver = GitDriver {
    executable:          BERTH,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &["CARGO_BERTH_RUN", "CARGO_BERTH_SESSION_ID"],
};

#[test]
fn later_selection_preserves_checkpoint_group_from_claims() {
    let (repository, [first, second]) = shared_checkpoint_start(CLAIM_SESSION);
    let root = repository.path();
    let selector = "handoff.2026-12-14.12:13:08";
    let selected = berth(
        root,
        &["check", "--reservation", &first, "file:a.rs", "--json"],
        selector,
    );
    assert_success(&selected);
    assert!(events(root).iter().any(|event| {
        event["op"] == "select_session_reservation"
            && event["reservation_id"] == first
            && event["session_id"] == selector
    }));

    for id in [&first, &second] {
        let checkpoint = berth(root, &["release", id, "--json"], selector);
        assert_reservation_open(&checkpoint);
        assert_eq!(
            json(&checkpoint)["payload"]["data"]["status"],
            "checkpointed"
        );
    }

    GIT.run_without_hooks(root, ["branch", "--force", "main", "HEAD"]);
    for id in [&first, &second] {
        let release = berth(root, &["release", id, "--json"], selector);
        assert_success(&release);
        assert_eq!(json(&release)["status"], "integrated");
    }
    let journal = events(root);
    for id in [&first, &second] {
        assert!(
            journal
                .iter()
                .any(|event| { event["op"] == "release" && event["reservation_id"] == *id })
        );
    }
}

#[test]
fn checkpoint_groups_keep_unrelated_units_separate() {
    let (repository, [first, second]) = shared_checkpoint_start("builder.2026-12-14.12:13:08");
    let root = repository.path();

    let commit = GIT.stdout(root, ["rev-parse", "HEAD"]);
    for (id, owner, path) in [(&first, &second, "b.rs"), (&second, &first, "a.rs")] {
        let release = berth(root, &["release", id, "--json"], CLAIM_SESSION);
        let response = json(&release);
        assert_eq!(release.status.code(), Some(5), "{response:#}");
        assert_eq!(
            response["message"],
            format!(
                "Cannot prove a separate checkpoint for reservation {id}. The reservation remains active. Cannot prove ownership of path {path:?} in commit {commit}. Reservation {owner} protects this path. The target is `main`. Separate the changes in {commit} in claim order. Run the commands in this worktree. It must have no uncommitted changes. Replace <new-branch> with an unused branch name. Stop if any command fails. Exit code 8 from the last command is the correct result: the checkpoint is saved, and the reservation stays open. Check for changes with `git status --short`. The `git restore` steps overwrite uncommitted changes, even in files that this commit does not change.\n1. `git switch -c <new-branch> {base}`\n2. `git restore --source={commit} --staged --worktree -- ':(top,literal)a.rs'`\n3. `git commit -C {commit}`\n4. `git restore --source={commit} --staged --worktree -- :/`\n5. `git commit -C {commit}`\n6. `cargo-berth release {id}`",
                base = GIT.stdout(root, ["rev-parse", "HEAD^"]),
            )
        );
    }
    assert!(
        events(root)
            .iter()
            .all(|event| { !matches!(event["op"].as_str(), Some("checkpoint" | "release")) })
    );
}

#[test]
fn an_older_plain_session_of_one_run_does_not_stop_the_release() {
    let older = "9ee6e5e4-3643-40d6-a006-ad72b92068ab";
    let newer = "f08da3d7-5a71-4344-823a-2a748df480be";
    let (repository, [first, second]) = shared_start([older, newer]);
    let root = repository.path();

    for id in [&second, &first] {
        let release = berth(root, &["release", id, "--json"], newer);
        assert_reservation_open(&release);
        assert_eq!(json(&release)["payload"]["data"]["status"], "checkpointed");
    }
}

fn shared_checkpoint_start(second_session: &str) -> (TempDir, [String; 2]) {
    shared_start([CLAIM_SESSION, second_session])
}

fn shared_start(sessions: [&str; 2]) -> (TempDir, [String; 2]) {
    let repository = tempdir().expect("create the repository folder");
    let root = repository.path();
    IntegrationRepository::build_main_template(root, BERTH);
    GIT.run_without_hooks(root, ["switch", "--quiet", "-c", "phase"]);
    let ids = [("file:a.rs", sessions[0]), ("file:b.rs", sessions[1])].map(|(scope, session)| {
        let claim = berth(root, &["claim", scope, "--json"], session);
        assert_success(&claim);
        json(&claim)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("read the reservation ID")
            .to_owned()
    });
    assert_ne!(ids[0], ids[1]);

    fs::write(root.join("a.rs"), "// First claim.\n").expect("write a.rs");
    fs::write(root.join("b.rs"), "// Second claim.\n").expect("write b.rs");
    GIT.run(root, ["add", "a.rs", "b.rs"]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "Commit both paths"]);
    (repository, ids)
}

fn berth(root: &Path, arguments: &[&str], session: &str) -> Output {
    berth_command(BERTH)
        .args(arguments)
        .current_dir(root)
        .env("CARGO_BERTH_RUN", FIRST_RUN)
        .env("CARGO_BERTH_SESSION_ID", session)
        .bounded_output()
        .expect("run cargo-berth")
}

fn events(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join(".git/cargo-berth/journal.ndjson"))
        .expect("read the journal")
        .lines()
        .map(|line| serde_json::from_str(line).expect("decode the journal event"))
        .collect()
}
