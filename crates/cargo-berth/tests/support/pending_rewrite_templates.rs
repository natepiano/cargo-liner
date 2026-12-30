//! Hook-generated pending rewrites, recorded before the gate test clocks start.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

use super::gate_fixtures;
use super::gate_templates;
use crate::fixtures;
use crate::fixtures::GitDriver;
use crate::fixtures::LedgerFixture;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::OptionalLocks;
use crate::fixtures::PENDING_PREFIX;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::TemplateBuildTiming;
use crate::fixtures::berth_command;
use crate::git::CommandDeadlineExt as _;

const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");
const GIT: GitDriver = GitDriver {
    executable:          BERTH_EXECUTABLE,
    optional_locks:      OptionalLocks::Refused,
    cleared_environment: &["CARGO_BERTH_BYPASS"],
};
const THIRD_RUN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d";
const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";

/// An ordered checkpoint whose real rebase hook left a pending marker.
pub const PENDING_ORDERED_REWRITE: LedgerTemplate = LedgerTemplate {
    repository:   RepositoryTemplate {
        executable: BERTH_EXECUTABLE,
        name:       "pending-ordered-rewrite",
        build:      build_pending_ordered_rewrite,
    },
    ledger:       LedgerFixture::Recorded,
    build_timing: TemplateBuildTiming::BeforeRun,
};

/// Two real hook markers, with the ordered checkpoint second in importer order.
pub const TWO_PENDING_ORDERED_REWRITES: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "two-pending-ordered-rewrites",
        build: build_two_pending_ordered_rewrites,
        ..PENDING_ORDERED_REWRITE.repository
    },
    ..PENDING_ORDERED_REWRITE
};

fn build_pending_ordered_rewrite(root: &Path) {
    gate_fixtures::DEFERRED_PAIR.restore_into(root);
    let fixture = gate_fixtures::pair_ids(root);
    let blocked_root = root.join(".git/fixture-worktrees/pair-blocked");
    let sequenced = run_berth(
        root,
        &[
            "sequence",
            &fixture.holder_id,
            &fixture.blocked_id,
            "--why",
            "predecessor must integrate before the rebased checkpoint",
            "--json",
        ],
    );
    assert!(sequenced.status.success(), "{}", json_output(&sequenced));
    let old_tip = commit_work(
        &blocked_root,
        "src/lib.rs",
        "pub fn rebased_successor() {}\n",
        "checkpoint successor before rebase",
    );
    let checkpoint = run_berth(&blocked_root, &["release", &fixture.blocked_id, "--json"]);
    fixtures::assert_reservation_open(&checkpoint);
    assert_eq!(
        json_output(&checkpoint)["payload"]["data"]["status"],
        "checkpointed"
    );
    commit_work(root, "upstream.txt", "upstream advance\n", "advance trunk");
    set_gate_mode(root, "enforce");
    git(&blocked_root, &["rebase", "main"]);
    set_gate_mode(&blocked_root, "enforce");
    let rebased_tip = git_stdout(&blocked_root, &["rev-parse", "HEAD"]);
    assert_ne!(rebased_tip, old_tip);
    assert_eq!(pending_bypass_count(root), 1);
    let marker = pending_bypass_marker(root);
    assert_eq!(marker["kind"], "branch_rewrite");
    assert_eq!(
        marker["pairs"],
        serde_json::json!([{"old": old_tip, "new": rebased_tip}])
    );
}

fn build_two_pending_ordered_rewrites(root: &Path) {
    PENDING_ORDERED_REWRITE.restore_into(root);
    let worktrees = root.join(".git/fixture-worktrees");
    let blocked_marker = pending_bypass_marker(root);
    let blocked_old_tip = blocked_marker["pairs"][0]["old"]
        .as_str()
        .expect("blocked rewrite should identify its old tip")
        .to_owned();
    assert_rewritten_tip_enters_without_old_tip(&worktrees.join("pair-blocked"), &blocked_old_tip);
    let marker_path = fs::read_dir(root.join(".git"))
        .expect("common Git directory should read")
        .map(|entry| entry.expect("marker entry should read").path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(PENDING_PREFIX))
        })
        .expect("blocked marker should exist");
    let held_marker = worktrees.join("blocked-marker.json");
    fs::rename(&marker_path, &held_marker)
        .expect("hold the second marker while preparing the first");
    let first_root = add_worktree(root, &worktrees, "budget-first");
    let claimed = claim(
        &first_root,
        "file:tests/base.rs",
        THIRD_RUN,
        "docs/budget-first.md",
        "consume the first rewrite comparison",
    );
    assert!(claimed.status.success(), "{}", json_output(&claimed));
    let first_id = reservation_id(&claimed);
    commit_work(
        &first_root,
        "tests/base.rs",
        "// first protected phase\n",
        "first checkpoint",
    );
    let checkpoint = run_berth(&first_root, &["release", &first_id, "--json"]);
    fixtures::assert_reservation_open(&checkpoint);
    assert_eq!(json_output(&checkpoint)["status"], "outstanding");
    let journal = root.join(JOURNAL_PATH);
    let permissions = fs::metadata(&journal)
        .expect("journal metadata should read")
        .permissions();
    fs::set_permissions(
        &journal,
        fs::Permissions::from_mode(permissions.mode() & !0o222),
    )
    .expect("journal should reject amend reconciliation");
    let amended = GIT.output(
        &first_root,
        [
            "commit",
            "--amend",
            "--quiet",
            "-m",
            "rewritten first checkpoint",
        ],
    );
    fs::set_permissions(&journal, permissions).expect("journal permissions should restore");
    assert!(
        amended.status.success(),
        "{}",
        String::from_utf8_lossy(&amended.stderr)
    );
    assert_eq!(pending_bypass_count(root), 1);
    let first_marker = pending_bypass_marker(root);
    assert_eq!(first_marker["kind"], "branch_rewrite");
    let first_path = root
        .join(".git")
        .join(format!("{PENDING_PREFIX}000-budget-first.json"));
    // Preserve the real hook payload while arranging deterministic importer order.
    for entry in fs::read_dir(root.join(".git")).expect("common Git directory should read") {
        let entry = entry.expect("marker entry should read");
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(PENDING_PREFIX)
        {
            fs::rename(entry.path(), &first_path)
                .expect("first marker should sort before the blocked marker");
        }
    }
    fs::rename(held_marker, marker_path).expect("restore the untouched blocked marker");
    assert_eq!(pending_bypass_count(root), 2);
    fs::write(
        root.join(".git/pending-rewrite-budget.json"),
        serde_json::to_vec(
            &serde_json::json!({"first_id":first_id,"blocked_old_tip":blocked_old_tip}),
        )
        .expect("rewrite budget should encode"),
    )
    .expect("rewrite budget should write");
}

fn assert_rewritten_tip_enters_without_old_tip(blocked_root: &Path, old_tip: &str) {
    for target in ["main", "HEAD"] {
        let contains_old = GIT.output(
            blocked_root,
            ["merge-base", "--is-ancestor", old_tip, target],
        );
        assert_eq!(
            contains_old.status.code(),
            Some(1),
            "old protected tip must be absent from {target}: {}",
            String::from_utf8_lossy(&contains_old.stderr)
        );
    }
    let already_on_trunk = GIT.output(
        blocked_root,
        ["merge-base", "--is-ancestor", "HEAD", "main"],
    );
    assert_eq!(already_on_trunk.status.code(), Some(1));
    git(
        blocked_root,
        &["merge-base", "--is-ancestor", "main", "HEAD"],
    );
}

fn claim(repository_root: &Path, scope: &str, run: &str, plan: &str, phase: &str) -> Output {
    run_berth(
        repository_root,
        &[
            "claim",
            scope,
            "--run",
            run,
            "--plan",
            plan,
            "--phase",
            phase,
            "--why",
            "protect test work",
            "--json",
        ],
    )
}

fn add_worktree(repository_root: &Path, parent: &Path, branch: &str) -> PathBuf {
    let worktree_root = parent.join(branch);
    GIT.add_worktree_without_hooks(repository_root, &worktree_root, branch, "HEAD");
    worktree_root
}

fn commit_work(repository_root: &Path, path: &str, contents: &str, message: &str) -> String {
    fs::write(repository_root.join(path), contents).expect("work source should write");
    git(repository_root, &["add", path]);
    git(repository_root, &["commit", "--quiet", "-m", message]);
    git_stdout(repository_root, &["rev-parse", "HEAD"])
}

fn pending_bypass_count(repository_root: &Path) -> usize {
    fs::read_dir(repository_root.join(".git"))
        .expect("common git directory should read")
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(PENDING_PREFIX))
        .count()
}

fn pending_bypass_marker(repository_root: &Path) -> serde_json::Value {
    let marker_path = fs::read_dir(repository_root.join(".git"))
        .expect("common git directory should read")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(PENDING_PREFIX))
        })
        .expect("pending bypass marker should exist");
    let marker = fs::read(marker_path).expect("pending bypass marker should read");
    serde_json::from_slice(&marker).expect("pending bypass marker should contain valid JSON")
}

fn reservation_id(output: &Output) -> String {
    json_output(output)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("claim should report a reservation id")
        .to_owned()
}

fn json_output(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).expect("command should print JSON")
}
fn set_gate_mode(root: &Path, mode: &str) { gate_templates::set_gate_mode(root, mode); }
fn git(root: &Path, args: &[&str]) { GIT.run(root, args); }
fn git_stdout(root: &Path, args: &[&str]) -> String { GIT.stdout(root, args) }
fn run_berth(root: &Path, args: &[&str]) -> Output {
    berth_command(BERTH_EXECUTABLE)
        .args(args)
        .current_dir(root)
        .env_remove("CARGO_BERTH_BYPASS")
        .env_remove("CARGO_BERTH_RUN")
        .env_remove("CARGO_BERTH_SESSION_ID")
        .bounded_output()
        .expect("pending rewrite setup should run")
}
