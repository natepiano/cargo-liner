//! Installed-reader checks over an unchanged journal containing merge extent evidence.
//!
//! Set `CARGO_BERTH_EXECUTABLE` to the reader under inspection. Each test restores its
//! own repository, so an incompatible reader cannot damage another test's ledger.

mod support;

use support::fixtures;
use support::git;

#[path = "support/reader_compat_hooks.rs"]
#[expect(
    dead_code,
    reason = "SessionStart states nothing for this fixture, so no SessionStart response is read"
)]
mod reader_compat_hooks;

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::fs::File;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;

use reader_compat_hooks::HookResponseEvent;
use reader_compat_hooks::begin_bash_with;
use reader_compat_hooks::expected_hook_feedback;
use reader_compat_hooks::hook_feedback;
use serde_json::Value;
use tempfile::TempDir;

use crate::fixtures::AmbientHarnessSession;
use crate::fixtures::EXECUTABLE_ENVIRONMENT;
use crate::fixtures::FixtureCommand;
use crate::fixtures::GitDriver;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::OptionalLocks;
use crate::fixtures::berth_command;
use crate::fixtures::git_command;
use crate::fixtures::journal_events;
use crate::fixtures::last_journal_event;
use crate::fixtures::read_journal;
use crate::fixtures::spawn_hook_verb;

/// The current writer renews the fixture and publishes runs before rollback.
const BUILT_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");
/// The fixture's historical records must be present before any reader is invoked.
const JOURNAL: &str = include_str!("fixtures/reader_compat/journal.ndjson");
/// Every journal access is relative to the newly restored temporary repository.
const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";
/// The records that hold only facts which the program read from Git and from the journal.
const DERIVED_OPERATIONS: [&str; 7] = [
    "merge_extent_observed",
    "holder_merge_extent_observed",
    "evidence_revalidated",
    "scoped_patch_equivalence_checked",
    "scoped_patch_comparison_attempted",
    "successor_scoped_patch_equivalence_checked",
    "successor_scoped_patch_comparison_attempted",
];
/// The session payload deliberately overrides any ambient harness identity.
const SESSION: &str = "reader-compat";

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[test]
fn board_reads_merge_extent_fixture() -> TestResult {
    assert_command(
        &["board", "--json"],
        include_str!("fixtures/reader_compat/board.json"),
    )
}

#[test]
fn check_reads_merge_extent_fixture() -> TestResult {
    assert_command(
        &["check", "file:claimed.txt", "--json"],
        include_str!("fixtures/reader_compat/check.json"),
    )
}

#[test]
fn drift_reads_merge_extent_fixture() -> TestResult {
    assert_command(
        &["drift", "--full", "--json"],
        include_str!("fixtures/reader_compat/drift.json"),
    )
}

#[test]
fn session_start_reads_merge_extent_fixture() -> TestResult {
    assert_session_start(fixture_repository()?.path())
}

#[test]
fn post_tool_use_reads_merge_extent_fixture() -> TestResult {
    assert_post_tool_use(fixture_repository()?.path())
}

/// Check the files that the current program leaves for an older reader.
struct RollbackMarkers {
    git:   PathBuf,
    entry: PathBuf,
}

impl RollbackMarkers {
    fn main(root: &Path) -> TestResult<Self> { Self::published(&root.join(".git")) }

    fn published(admin: &Path) -> TestResult<Self> {
        let files = fixtures::checkout_files(admin)?;
        assert!(!files.legacy_identity.try_exists()?);
        let markers = Self {
            entry: files.marker()?,
            git:   files.legacy_marker,
        };
        assert!(!markers.git.try_exists()?);
        assert!(markers.entry.is_file());
        Ok(markers)
    }

    /// Keep the original run in the entry and the second run in Git.
    fn two_open_runs(root: &Path) -> TestResult<Self> {
        git(root, &["checkout", "--quiet", "-b", "work"])?;
        let markers = Self::main(root)?;
        let original = fs::read(&markers.entry)?;
        fs::remove_file(&markers.entry)?;
        let second = run_reader(
            Path::new(BUILT_EXECUTABLE),
            root,
            &["claim", "--path", "file:other.txt", "--json"],
        )?;
        require_readable(&second, "start another run without a marker")?;
        let claims = fixtures::journal_events(root, "claim");
        assert_eq!(claims.len(), 2);
        assert_eq!(
            claims[0]["actor"]["worktree"],
            claims[1]["actor"]["worktree"]
        );
        assert_ne!(claims[0]["actor"]["run"], claims[1]["actor"]["run"]);
        fs::rename(&markers.entry, &markers.git)?;
        assert_ne!(fs::read(&markers.git)?, original);
        fs::write(&markers.entry, original)?;
        Ok(markers)
    }
}

#[test]
fn board_keeps_the_active_git_marker_with_a_damaged_entry() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let files = fixtures::checkout_files(&root.join(".git"))?;
    let git_marker = &files.legacy_marker;
    let original = fs::read(files.marker()?)?;
    fs::write(git_marker, &original)?;
    let id = include_str!("fixtures/reader_compat/worktree-id").trim();
    assert_eq!(files.entry_id()?, id);
    assert!(!files.legacy_identity.try_exists()?);
    assert_eq!(
        original,
        include_bytes!("fixtures/reader_compat/run-id").as_slice()
    );
    // Renewal migrated the identity. Restore the Git file to simulate a rollback.
    fs::write(&files.legacy_identity, id)?;
    let entry = files.identity.parent().ok_or("missing checkout entry")?;
    fs::remove_dir_all(entry)?;
    fs::write(entry, "damaged")?;

    let board = run_reader(Path::new(BUILT_EXECUTABLE), root, &["board", "--json"])?;
    require_readable(&board, "read the board with a damaged checkout entry")?;
    assert_eq!(fs::read_to_string(&files.legacy_identity)?, id);
    assert_eq!(fs::read_to_string(entry)?, "damaged");
    assert_eq!(fs::read(git_marker)?, original);
    Ok(())
}

fn require_claim_publication(output: &Output, context: &str) -> TestResult {
    require_readable(output, context)?;
    let answer: Value = serde_json::from_slice(&output.stdout)?;
    let data = &answer["payload"]["data"];
    let acquisition = data.get("acquisition").unwrap_or(data);
    assert_eq!(
        acquisition["marker_publication"]["status"], "published",
        "{answer}"
    );
    Ok(())
}

/// The first reader command must use the run before any board call can repair it.
fn continue_published_run(
    root: &Path,
    checkout: &Path,
    admin: &Path,
    original: &Value,
) -> TestResult {
    continue_run(root, checkout, original, RollbackMarkers::published(admin)?)
}

fn continue_run(
    root: &Path,
    checkout: &Path,
    original: &Value,
    markers: RollbackMarkers,
) -> TestResult {
    let run = original["actor"]["run"].as_str().ok_or("missing run")?;
    assert_eq!(fs::read_to_string(&markers.entry)?.trim(), run);
    let reader = reader_executable()?;
    let before = journal_events(root, "claim").len();
    let next = run_reader(&reader, checkout, &["claim", "file:next.txt", "--json"])?;
    require_readable(&next, "continue the published run")?;
    let claims = journal_events(root, "claim");
    assert_eq!(claims.len(), before + 1);
    let claim = &claims[before];
    assert_eq!(claim["scopes"][0]["path"], "next.txt");
    assert_eq!(claim["actor"]["run"], run);
    assert_eq!(claim["actor"]["worktree"], original["actor"]["worktree"]);
    if reader != fs::canonicalize(BUILT_EXECUTABLE)? {
        assert_eq!(fs::read_to_string(&markers.git)?.trim(), run);
    }
    let board = run_reader(Path::new(BUILT_EXECUTABLE), root, &["board", "--json"])?;
    require_readable(&board, "return to the current writer")?;
    assert!(!markers.git.try_exists()?);
    assert_eq!(fs::read_to_string(markers.entry)?.trim(), run);
    Ok(())
}

#[test]
fn install_27_keeps_open_run_after_real_row_b_publication() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let (claim, id) = fixture_claim()?;
    git(root, &["checkout", "--quiet", "-b", "work"])?;
    let publication = run_reader(
        Path::new(BUILT_EXECUTABLE),
        root,
        &["claim", "--reservation", &id, "file:writer.txt", "--json"],
    )?;
    require_claim_publication(&publication, "publish the main checkout run")?;
    continue_published_run(root, root, &root.join(".git"), &claim)
}

#[test]
fn install_27_keeps_linked_run_after_real_publication() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let parent = tempfile::tempdir()?;
    let claim = linked_claim(root, parent.path(), "linked", "work", "held.txt")?;
    continue_published_run(root, &claim.linked, &claim.admin, &claim.original)
}

#[test]
fn install_27_joins_the_first_locked_edit_before_a_pass() -> TestResult {
    let repository = tempfile::tempdir()?;
    let root = repository.path();
    IntegrationRepository::build_main_template(root, BUILT_EXECUTABLE);
    let parent = tempfile::tempdir()?;
    let linked = parent.path().join("linked");
    let driver = GitDriver {
        executable:          BUILT_EXECUTABLE,
        optional_locks:      OptionalLocks::Taken,
        cleared_environment: &[],
    };
    driver.add_worktree_without_hooks(root, &linked, "work", "HEAD");
    let admin = root.join(".git/worktrees/linked");
    File::open(admin.join("commondir"))?
        .set_modified(std::time::UNIX_EPOCH + Duration::from_millis(123))?;
    let files = fixtures::checkout_files(&admin)?;
    let old = files.prepare_install_27(root)?;
    let check = run_reader(
        Path::new(BUILT_EXECUTABLE),
        &linked,
        &["check", "file:first.txt", "--json"],
    )?;
    require_claim_publication(&check, "first locked edit")?;
    let original = journal_events(root, "claim")
        .pop()
        .ok_or("missing first claim")?;
    let markers = RollbackMarkers {
        entry: files.marker()?,
        git:   files.legacy_marker,
    };
    assert_eq!(fs::read(&markers.git)?, fs::read(&markers.entry)?);
    assert!(old.symlink_metadata()?.is_dir());
    continue_run(root, &linked, &original, markers)?;
    assert!(old.is_symlink());
    assert_eq!(
        old.canonicalize()?,
        files
            .identity
            .parent()
            .ok_or("missing entry")?
            .canonicalize()?
    );
    assert!(!files.legacy_identity.try_exists()?);
    let claims = journal_events(root, "claim");
    assert_eq!(claims.len(), 2);
    assert!(
        claims
            .iter()
            .all(|claim| claim["actor"]["run"] == original["actor"]["run"])
    );
    Ok(())
}

#[test]
fn interrupted_marker_migration_keeps_the_selected_run() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    git(root, &["checkout", "--quiet", "-b", "work"])?;
    let files = fixtures::checkout_files(&root.join(".git"))?;
    let markers = RollbackMarkers {
        entry: files.marker()?,
        git:   files.legacy_marker,
    };
    let run = include_str!("fixtures/reader_compat/run-id").trim();
    fs::write(&markers.entry, run)?;
    fs::write(&markers.git, run)?;
    let reader = reader_executable()?;
    let before = journal_events(root, "claim").len();
    let next = run_reader(&reader, root, &["claim", "file:next.txt", "--json"])?;
    require_readable(&next, "claim after the interrupted copy")?;
    let claims = journal_events(root, "claim");
    assert_eq!(claims.len(), before + 1);
    let claim = &claims[before];
    assert_eq!(claim["scopes"][0]["path"], "next.txt");
    assert_eq!(claim["actor"]["run"], run);
    let board = run_reader(Path::new(BUILT_EXECUTABLE), root, &["board", "--json"])?;
    require_readable(&board, "finish the interrupted migration")?;
    assert!(!markers.git.try_exists()?);
    assert_eq!(fs::read_to_string(markers.entry)?.trim(), run);
    Ok(())
}

#[test]
fn rollback_keeps_the_run() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let reader = Path::new(BUILT_EXECUTABLE);
    let (claim, id) = fixture_claim()?;
    let markers = RollbackMarkers::main(root)?;
    let drift = run_reader(reader, root, &["drift", "--full", "--json"])?;
    require_readable(&drift, "drift after rollback")?;
    let report: Value = serde_json::from_slice(&drift.stdout)?;
    assert_eq!(
        report["payload"]["data"]["results"][0]["reservation_id"],
        id
    );
    assert!(markers.entry.try_exists()?);
    assert!(!markers.git.try_exists()?);

    let check = run_reader(reader, root, &["check", "file:claimed.txt", "--json"])?;
    require_readable(&check, "check the original file")?;
    let answer: Value = serde_json::from_slice(&check.stdout)?;
    let acquisition = &answer["payload"]["data"]["acquisition"];
    assert_eq!(acquisition["kind"], "already_held");
    assert_eq!(acquisition["reservation_id"], id);
    assert_eq!(acquisition["coordination_run_id"], claim["actor"]["run"]);

    assert!(!markers.git.try_exists()?);
    git(root, &["checkout", "--quiet", "-b", "work"])?;
    let next = run_reader(
        reader,
        root,
        &[
            "claim",
            "--path",
            "file:next.txt",
            "--reservation",
            &id,
            "--json",
        ],
    )?;
    require_readable(&next, "extend the original reservation")?;
    let events = fixtures::journal_events(root, "widen");
    let widen = events.last().ok_or("the next file needs a widen record")?;
    assert_eq!(widen["reservation_id"], id);
    assert_eq!(widen["actor"]["run"], claim["actor"]["run"]);
    assert_eq!(widen["added_scopes"][0]["path"], "next.txt");
    Ok(())
}

#[test]
fn rollback_hooks_keep_the_owner() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let reader = Path::new(BUILT_EXECUTABLE);
    let (claim, id) = fixture_claim()?;
    let markers = RollbackMarkers::two_open_runs(root)?;
    fs::remove_file(&markers.git)?;
    let bash = reader_compat_hooks::begin_bash_with(reader, root, SESSION)?;
    fs::write(root.join("additional.txt"), "Bash work")?;
    let post = fixtures::spawn_hook_verb(
        reader,
        root,
        "post-tool-use",
        &serde_json::to_vec(&bash)?,
        &AmbientHarnessSession::Absent,
    )?;
    require_readable(&post, "observe the Bash write")?;
    assert_eq!(fixtures::journal_events(root, "claim").len(), 2);
    let events = fixtures::journal_events(root, "widen");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["actor"]["run"], claim["actor"]["run"]);
    assert_eq!(events[0]["reservation_id"], id);
    assert_eq!(events[0]["added_scopes"][0]["path"], "additional.txt");
    assert!(!markers.git.try_exists()?);
    let edit = serde_json::json!({
        "tool_name": "Edit",
        "cwd": root,
        "session_id": "rollback-edit",
        "tool_input": {"file_path": root.join("edit.txt")},
    });
    let pre = fixtures::spawn_hook_verb(
        reader,
        root,
        "pre-tool-use",
        &serde_json::to_vec(&edit)?,
        &AmbientHarnessSession::Absent,
    )?;
    require_readable(&pre, "authorize the edit")?;
    assert_eq!(fixtures::journal_events(root, "claim").len(), 2);
    let events = fixtures::journal_events(root, "widen");
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["actor"]["run"], claim["actor"]["run"]);
    assert_eq!(events[1]["reservation_id"], id);
    assert_eq!(events[1]["added_scopes"][0]["path"], "edit.txt");
    Ok(())
}

#[test]
fn rollback_retirement_does_not_revive_a_run() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let executable = reader_executable()?;
    let reader = executable.as_path();
    let (_, id) = fixture_claim()?;
    let markers = RollbackMarkers::main(root)?;
    let run = fs::read(&markers.entry)?;
    git(root, &["checkout", "--quiet", "-b", "work"])?;
    let selected = run_reader(
        Path::new(BUILT_EXECUTABLE),
        root,
        &["claim", "--reservation", &id, "file:writer.txt", "--json"],
    )?;
    require_claim_publication(&selected, "publish the run before rollback")?;
    assert_eq!(fs::read(&markers.entry)?, run);
    assert!(!markers.git.try_exists()?);
    git(root, &["add", "claimed.txt"])?;
    git(root, &["commit", "--quiet", "-m", "checkpoint the work"])?;
    let release = ["release", id.as_str(), "--json"];
    let checkpoint = run_reader(reader, root, &release)?;
    fixtures::assert_reservation_open(&checkpoint);
    let answer: Value = serde_json::from_slice(&checkpoint.stdout)?;
    assert_eq!(answer["status"], "outstanding");
    let data = &answer["payload"]["data"];
    assert_eq!(data["status"], "checkpointed");
    assert_eq!(data["reservation_id"], id);
    assert_eq!(data["marker"]["status"], "removed");
    assert!(!markers.git.try_exists()?);
    assert!(!markers.entry.try_exists()?);

    git(root, &["remote", "remove", "origin"])?;
    git(root, &["update-ref", "refs/heads/main", "HEAD"])?;
    // Simulate a stale copy before the final release.
    fs::write(&markers.entry, &run)?;
    let released = run_reader(reader, root, &release)?;
    require_readable(&released, "release the integrated work")?;
    assert!(!markers.git.try_exists()?);
    assert!(!markers.entry.try_exists()?);
    fs::write(&markers.git, run)?;
    let board = run_reader(Path::new(BUILT_EXECUTABLE), root, &["board", "--json"])?;
    require_readable(&board, "sweep the ended run")?;
    assert_eq!(
        board_reservation(root, &id)?["lifecycle"]["status"],
        "released_after_checkpoint"
    );
    assert!(!markers.git.try_exists()?);
    assert!(!markers.entry.try_exists()?);
    Ok(())
}

#[test]
fn publication_selects_the_git_run_after_a_pass_preserves_two_open_runs() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let markers = RollbackMarkers::two_open_runs(root)?;
    let run = fs::read(&markers.git)?;
    let original = fs::read(&markers.entry)?;
    let board = run_reader(Path::new(BUILT_EXECUTABLE), root, &["board", "--json"])?;
    require_readable(&board, "keep two open runs")?;
    let answer: Value = serde_json::from_slice(&board.stdout)?;
    let alerts = answer["payload"]["data"]["alerts"]["entries"]
        .as_array()
        .ok_or("missing alerts")?;
    let path = markers.git.canonicalize()?.display().to_string();
    assert!(
        alerts
            .iter()
            .any(|alert| { alert["kind"] == "checkout_repair_failed" && alert["path"] == path })
    );
    assert_eq!(fs::read(&markers.git)?, run);
    assert_eq!(fs::read(&markers.entry)?, original);
    let claim = run_reader(
        Path::new(BUILT_EXECUTABLE),
        root,
        &["claim", "--path", "file:next.txt", "--json"],
    )?;
    require_readable(&claim, "publish the next claim")?;
    assert!(!markers.git.try_exists()?);
    assert_eq!(fs::read(markers.entry)?, run);
    let last = journal_events(root, "claim").pop().ok_or("missing claim")?;
    assert_eq!(last["actor"]["run"], std::str::from_utf8(&run)?.trim());
    Ok(())
}

struct LinkedClaim {
    linked:   PathBuf,
    admin:    PathBuf,
    original: Value,
}

fn add_linked_checkout(
    root: &Path,
    parent: &Path,
    name: &str,
    branch: &str,
) -> TestResult<(PathBuf, PathBuf)> {
    let linked = parent.join(name);
    let path = linked.to_str().ok_or("the checkout path must be UTF-8")?;
    git(
        root,
        &["worktree", "add", "--quiet", "-b", branch, path, "HEAD"],
    )?;
    let admin = root.join(".git/worktrees").join(name);
    // Install 27 needs a fractional modification time to read a linked identity.
    File::open(admin.join("commondir"))?
        .set_modified(std::time::UNIX_EPOCH + Duration::from_millis(123))?;
    Ok((linked, admin))
}

fn linked_claim(
    root: &Path,
    parent: &Path,
    name: &str,
    branch: &str,
    file: &str,
) -> TestResult<LinkedClaim> {
    let (linked, admin) = add_linked_checkout(root, parent, name, branch)?;
    let first = run_reader(
        Path::new(BUILT_EXECUTABLE),
        &linked,
        &["claim", "--path", &format!("file:{file}"), "--json"],
    )?;
    require_claim_publication(&first, "claim the file in the linked checkout")?;
    let original = fixtures::journal_events(root, "claim")
        .pop()
        .ok_or("missing linked claim")?;
    Ok(LinkedClaim {
        linked,
        admin,
        original,
    })
}

#[test]
fn rollback_keeps_the_linked_run_for_a_plain_claim() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let parent = tempfile::tempdir()?;
    let LinkedClaim {
        linked,
        admin,
        original,
    } = linked_claim(root, parent.path(), "linked", "work", "held.txt")?;
    assert_eq!(original["scopes"][0]["path"], "held.txt");
    let run = original["actor"]["run"]
        .as_str()
        .ok_or("missing linked run")?;
    let markers = RollbackMarkers::published(&admin)?;

    let reader = Path::new(BUILT_EXECUTABLE);
    let check = run_reader(reader, &linked, &["check", "file:held.txt", "--json"])?;
    require_readable(&check, "check the held file in the linked checkout")?;
    let answer: Value = serde_json::from_slice(&check.stdout)?;
    let acquisition = &answer["payload"]["data"]["acquisition"];
    assert_eq!(acquisition["kind"], "already_held");
    assert_eq!(acquisition["reservation_id"], original["reservation_id"]);
    assert_eq!(acquisition["coordination_run_id"], run);
    assert!(!markers.git.try_exists()?);
    assert_eq!(fs::read_to_string(&markers.entry)?.trim(), run);

    let next = run_reader(
        reader,
        &linked,
        &["claim", "--path", "file:next.txt", "--json"],
    )?;
    require_readable(&next, "continue the linked run with a plain claim")?;
    let events = fixtures::journal_events(root, "claim");
    let claim = events.last().ok_or("missing next claim")?;
    assert_eq!(claim["scopes"][0]["path"], "next.txt");
    assert_eq!(claim["actor"]["run"], run);
    Ok(())
}

#[test]
fn rollback_recovers_the_binding_after_registration_rename() -> TestResult {
    with_migrated_claim(|claim, markers| {
        let renamed = claim.admin.with_file_name("renamed");
        fs::rename(&claim.admin, &renamed)?;
        fs::write(
            claim.linked.join(".git"),
            format!("gitdir: {}\n", renamed.display()),
        )?;
        assert!(markers.entry.try_exists()?);
        let git = renamed.join(markers.git.file_name().ok_or("missing marker name")?);
        let check = run_reader(
            Path::new(BUILT_EXECUTABLE),
            &claim.linked,
            &["check", "file:held.txt", "--json"],
        )?;
        require_readable(&check, "use the original run after the rename")?;
        assert!(!git.try_exists()?);
        assert_eq!(
            fs::read_to_string(&markers.entry)?.trim(),
            claim.original["actor"]["run"]
                .as_str()
                .ok_or("missing run")?
        );
        // Lose the published marker to exercise the explicit recovery command.
        fs::remove_file(&markers.entry)?;
        Ok(markers.entry)
    })
}

#[test]
fn rollback_recovers_the_binding_with_a_git_identity_after_entry_read_failure() -> TestResult {
    with_migrated_claim(|claim, markers| {
        // This reader needs the Git identity when the entire entry becomes unreadable.
        let files = fixtures::checkout_files(&claim.admin)?;
        fs::write(&files.legacy_identity, files.entry_id()?)?;
        let entry = files.identity.parent().ok_or("missing entry")?;
        fs::rename(entry, entry.with_file_name("saved"))?;
        fs::write(entry, "damaged")?;
        Ok(markers.entry)
    })
}

fn with_migrated_claim(
    damage: impl FnOnce(&LinkedClaim, RollbackMarkers) -> TestResult<PathBuf>,
) -> TestResult {
    let repository = fixture_repository()?;
    let parent = tempfile::tempdir()?;
    let claim = linked_claim(
        repository.path(),
        parent.path(),
        "linked",
        "work",
        "held.txt",
    )?;
    let board = run_reader(
        Path::new(BUILT_EXECUTABLE),
        repository.path(),
        &["board", "--json"],
    )?;
    require_readable(&board, "complete the migration")?;
    assert!(
        !fixtures::checkout_files(&claim.admin)?
            .legacy_identity
            .try_exists()?
    );
    let markers = RollbackMarkers::published(&claim.admin)?;
    let marker = damage(&claim, markers)?;
    claim.recover_binding(repository.path(), &marker)
}

impl LinkedClaim {
    fn recover_binding(&self, root: &Path, marker: &Path) -> TestResult {
        let reader = Path::new(BUILT_EXECUTABLE);
        let run = self.original["actor"]["run"]
            .as_str()
            .ok_or("missing run")?;
        let id = self.original["reservation_id"]
            .as_str()
            .ok_or("missing reservation")?;
        let entry = marker.parent().ok_or("missing entry directory")?;
        if entry.is_file() {
            let failed = run_reader(reader, &self.linked, &["check", "file:held.txt", "--json"])?;
            let refusal: Value = serde_json::from_slice(&failed.stdout)?;
            assert_eq!(refusal["status"], "ledger_unreadable", "{refusal}");
            assert!(
                !fixtures::checkout_files(&self.admin)?
                    .legacy_marker
                    .try_exists()?
            );
            assert_eq!(fs::read_to_string(entry)?, "damaged");
            fs::remove_file(entry)?;
            fs::rename(entry.with_file_name("saved"), entry)?;
            fs::remove_file(marker)?;
        }
        let lost = run_reader(reader, &self.linked, &["check", "file:held.txt", "--json"])?;
        let refusal: Value = serde_json::from_slice(&lost.stdout)?;
        assert_eq!(refusal["status"], "blocked_by_overlap", "{refusal}");
        assert_eq!(refusal["blocked_by"], serde_json::json!([id]));
        assert!(!marker.try_exists()?);

        let restored = reader_command(reader, &self.linked)
            .args(["check", "--reservation", id, "file:held.txt", "--json"])
            .env("CARGO_BERTH_RUN", run)
            .output()?;
        require_readable(&restored, "restore the original run marker")?;
        let answer: Value = serde_json::from_slice(&restored.stdout)?;
        let acquisition = &answer["payload"]["data"]["acquisition"];
        assert_eq!(acquisition["kind"], "already_held");
        assert_eq!(acquisition["reservation_id"], id);
        assert_eq!(acquisition["coordination_run_id"], run);
        assert_eq!(acquisition["marker_publication"]["status"], "published");
        assert_eq!(fs::read_to_string(marker)?.trim(), run);

        let next = run_reader(
            reader,
            &self.linked,
            &["claim", "--path", "file:next.txt", "--json"],
        )?;
        require_readable(&next, "continue the restored run")?;
        let claim = journal_events(root, "claim").pop().ok_or("missing claim")?;
        assert_eq!(claim["scopes"][0]["path"], "next.txt");
        assert_eq!(
            claim["actor"]["worktree"],
            self.original["actor"]["worktree"]
        );
        assert_eq!(claim["actor"]["run"], run);
        Ok(())
    }
}

#[test]
fn reused_checkout_name_does_not_inherit_the_run() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let parent = tempfile::tempdir()?;
    let LinkedClaim {
        linked,
        admin,
        original,
    } = linked_claim(root, parent.path(), "reused", "original", "original.txt")?;
    assert_eq!(original["scopes"][0]["path"], "original.txt");
    let markers = RollbackMarkers::published(&admin)?;
    assert_eq!(
        original["actor"]["run"],
        fs::read_to_string(&markers.entry)?.trim()
    );
    let path = linked.to_str().ok_or("the checkout path must be UTF-8")?;
    git(root, &["worktree", "remove", path])?;
    git(
        root,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "replacement",
            path,
            "HEAD",
        ],
    )?;
    assert!(admin.is_dir());
    assert!(markers.entry.try_exists()?);
    let next = run_reader(
        Path::new(BUILT_EXECUTABLE),
        &linked,
        &["claim", "--path", "file:next.txt", "--json"],
    )?;
    require_readable(&next, "claim in the replacement checkout")?;
    let events = fixtures::journal_events(root, "claim");
    let replacement = events.last().ok_or("missing replacement claim")?;
    assert_eq!(replacement["scopes"][0]["path"], "next.txt");
    let actor = &replacement["actor"];
    assert_ne!(actor["worktree"], original["actor"]["worktree"]);
    assert_ne!(actor["run"], original["actor"]["run"]);
    Ok(())
}

#[test]
fn init_pins_legacy_claim_target_once_and_keeps_it_after_trunk_edit() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let before = fs::read(root.join(JOURNAL_PATH))?;
    let first = run_reader(Path::new(BUILT_EXECUTABLE), root, &["init", "--json"])?;
    require_readable(&first, "first migration init")?;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stdout)
    );
    let response: Value = serde_json::from_slice(&first.stdout)?;
    let pinned = &response["payload"]["data"]["targets_pinned"];
    assert_eq!(pinned["target"], "refs/heads/main");
    assert_eq!(pinned["reservations"].as_array().map(Vec::len), Some(1));
    let after_first = fs::read(root.join(JOURNAL_PATH))?;
    assert!(
        after_first.starts_with(&before),
        "migration preserves the fixture prefix"
    );
    let pin_events = || journal_events(root, "unrecorded_targets_pinned");
    let pins = pin_events();
    assert_eq!(pins.len(), 1);
    assert_eq!(pins[0]["target"], "refs/heads/main");

    let second = run_reader(Path::new(BUILT_EXECUTABLE), root, &["init", "--json"])?;
    require_readable(&second, "second migration init")?;
    assert!(second.status.success());
    assert!(
        serde_json::from_slice::<Value>(&second.stdout)?["payload"]["data"]["targets_pinned"]
            .is_null()
    );
    assert_eq!(pin_events().len(), 1);

    let branch = git_command(BUILT_EXECUTABLE)
        .args(["branch", "replacement-trunk"])
        .current_dir(root)
        .output()?;
    require_readable(&branch, "create replacement trunk")?;
    assert!(branch.status.success());
    let config_path = root.join(".claude/config/berth.toml");
    let config = fs::read_to_string(&config_path)?;
    let edited = config.replacen("trunk = \"main\"", "trunk = \"replacement-trunk\"", 1);
    assert_ne!(edited, config, "fixture has a main trunk setting");
    fs::write(config_path, edited)?;
    let third = run_reader(Path::new(BUILT_EXECUTABLE), root, &["init", "--json"])?;
    require_readable(&third, "init after trunk edit")?;
    assert!(third.status.success());
    assert_eq!(pin_events(), pins);
    Ok(())
}

#[test]
fn reader_replays_live_holder_integration_after_a_dirty_observation() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    fs::remove_file(root.join("claimed.txt"))?;
    let (claim, reservation_id) = fixture_claim()?;
    let head = &claim["head_snapshot"]["head"];
    append_operations(
        root,
        &[serde_json::json!({
            "op": "integrate_absent_holder",
            "reservation_id": reservation_id,
            "evidence": {
                "work_head": head,
                "target": head,
                "reason": "holder_head_integrated",
            },
        })],
    )?;

    let reader = Path::new(BUILT_EXECUTABLE);
    let repaired = run_reader(reader, root, &["init", "--repair-projection", "--json"])?;
    require_readable(&repaired, "replay live holder integration")?;
    let board = run_reader(
        reader,
        root,
        &["board", "--reservation", &reservation_id, "--json"],
    )?;
    require_readable(&board, "read the released reservation")?;
    let response: Value = serde_json::from_slice(&board.stdout)?;
    assert_eq!(
        response["payload"]["data"]["lifecycle"]["status"],
        "released_without_checkpoint"
    );
    Ok(())
}

/// A later program writes a `narrow` record, and it writes a `widen` record for a declared file
/// that drift added before. This program reads both, and the reservation then takes each next step.
#[test]
fn reader_replays_narrow_records_and_continues_the_reservation() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let reader = Path::new(BUILT_EXECUTABLE);
    let (_, reservation_id) = fixture_claim()?;
    let file = |path: &str| serde_json::json!({"path": path, "kind": "file"});
    let widen = |paths: &[&str], cause: Value| {
        serde_json::json!({
            "op": "widen",
            "reservation_id": reservation_id,
            "added_scopes": paths.iter().map(|path| file(path)).collect::<Vec<_>>(),
            "cause": cause,
            "authorization": {"kind": "no_conflict"},
            "edit_blocking_status": "blocking",
        })
    };
    append_operations(
        root,
        &[
            widen(
                &["restored.txt", "declared.txt"],
                serde_json::json!({"kind": "drift"}),
            ),
            widen(
                &["declared.txt"],
                serde_json::json!({"kind": "explicit", "reason": "the unit declares the file"}),
            ),
            serde_json::json!({
                "op": "narrow",
                "reservation_id": reservation_id,
                "removed_scopes": [file("restored.txt")],
            }),
        ],
    )?;

    let lifecycle = || board_reservation(root, &reservation_id);
    assert_eq!(
        lifecycle()?["race_extent"]["scopes"],
        serde_json::json!([file("claimed.txt"), file("declared.txt")])
    );

    git(root, &["checkout", "--quiet", "-b", "work"])?;
    let claim = run_reader(
        reader,
        root,
        &[
            "claim",
            "--path",
            "file:next.txt",
            "--reservation",
            &reservation_id,
            "--json",
        ],
    )?;
    require_readable(&claim, "claim a file after the narrow record")?;
    assert_eq!(
        lifecycle()?["race_extent"]["scopes"],
        serde_json::json!([file("claimed.txt"), file("declared.txt"), file("next.txt")])
    );

    fs::write(root.join("next.txt"), "work after the narrow record\n")?;
    git(root, &["add", "claimed.txt", "next.txt"])?;
    git(
        root,
        &["commit", "--quiet", "-m", "work of the reservation"],
    )?;
    run_reader(reader, root, &["release", &reservation_id, "--json"])?;
    assert_eq!(lifecycle()?["lifecycle"]["status"], "outstanding");

    // The clone reads `main` from a bundle, which cannot get the merge.
    git(root, &["remote", "remove", "origin"])?;
    git(root, &["update-ref", "refs/heads/main", "HEAD"])?;
    let released = run_reader(reader, root, &["release", &reservation_id, "--json"])?;
    require_readable(&released, "release the integrated reservation")?;
    assert_eq!(
        lifecycle()?["lifecycle"]["status"],
        "released_after_checkpoint"
    );
    Ok(())
}

/// A removal is no activity. A session claims a second reservation, and a removal then reaches
/// its earlier one. The first release of the second reservation still takes a commit that changes
/// files of both, because the session did not go back to the earlier reservation.
#[test]
fn a_removal_does_not_resume_an_earlier_reservation_of_the_session() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let reader = Path::new(BUILT_EXECUTABLE);
    let (_, fixture_id) = fixture_claim()?;
    let claim = |path: &str| -> TestResult<String> {
        let claimed = berth_command(reader)
            .args(["claim", "--path", path, "--json"])
            .current_dir(root)
            .env("CARGO_BERTH_SESSION_ID", SESSION)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove("CARGO_BERTH_BYPASS")
            .output()?;
        require_readable(&claimed, "claim a file for the session")?;
        journal_events(root, "claim")
            .last()
            .and_then(|event| event["reservation_id"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| "the claim needs a record".into())
    };
    git(root, &["checkout", "--quiet", "-b", "work"])?;
    let restored = serde_json::json!([{"path": "restored.txt", "kind": "file"}]);
    let earlier = claim("file:earlier.txt")?;
    append_operations(
        root,
        &[serde_json::json!({
            "op": "widen",
            "reservation_id": earlier,
            "added_scopes": restored,
            "cause": {"kind": "drift"},
            "authorization": {"kind": "no_conflict"},
            "edit_blocking_status": "blocking",
        })],
    )?;
    let later = claim("file:later.txt")?;
    assert_ne!(later, earlier);
    // The narrow record takes the time of this renewal, which is later than the second claim.
    let renewed = run_reader(reader, root, &["renew", &fixture_id, "--json"])?;
    require_readable(&renewed, "advance the journal time")?;
    append_operations(
        root,
        &[serde_json::json!({
            "op": "narrow",
            "reservation_id": earlier,
            "removed_scopes": restored,
        })],
    )?;

    for path in ["earlier.txt", "later.txt"] {
        fs::write(root.join(path), "work of the session\n")?;
    }
    git(root, &["add", "earlier.txt", "later.txt"])?;
    git(root, &["commit", "--quiet", "-m", "work of the session"])?;
    run_reader(reader, root, &["release", &later, "--json"])?;
    let status = |id: &str| -> TestResult<Value> {
        Ok(board_reservation(root, id)?["lifecycle"]["status"].clone())
    };
    assert_eq!(status(&later)?, "outstanding");
    assert_eq!(status(&earlier)?, "active");
    Ok(())
}

/// This program writes a derived record without the caller data that an older program wrote in it.
/// The selected reader gives the same answers for both forms of one journal.
#[test]
fn reader_answers_are_the_same_without_caller_data_in_derived_records() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let (claim, reservation_id) = fixture_claim()?;
    record_derived_observations(root, &reservation_id)?;

    let written = fs::read_to_string(root.join(JOURNAL_PATH))?;
    let mut with_caller_data = String::new();
    let mut without_caller_data = Vec::new();
    for (index, mut record) in read_journal(root).into_iter().enumerate() {
        // The two frozen records come from an older program.
        if index >= JOURNAL.lines().count() {
            let operation = record["op"]
                .as_str()
                .ok_or("a record names its operation")?;
            let derived = DERIVED_OPERATIONS.contains(&operation);
            assert_eq!(
                record.get("identity_inputs").is_none(),
                derived,
                "{operation}"
            );
            if derived {
                without_caller_data.push(operation.to_owned());
                record["identity_inputs"] = claim["identity_inputs"].clone();
            }
        }
        writeln!(with_caller_data, "{record}")?;
    }
    for operation in ["holder_merge_extent_observed", "evidence_revalidated"] {
        assert!(
            without_caller_data
                .iter()
                .any(|written| written == operation),
            "{operation}: {without_caller_data:?}"
        );
    }

    for arguments in [
        &["board", "--json"][..],
        &["check", "file:claimed.txt", "--json"][..],
        &["check", "file:next.txt", "--json"][..],
        &["drift", "--full", "--json"][..],
    ] {
        assert_eq!(
            answer_for_journal(root, &written, arguments)?,
            answer_for_journal(root, &with_caller_data, arguments)?,
            "{arguments:?}"
        );
    }
    Ok(())
}

#[test]
fn compact_journal_leaves_the_frozen_fixture_unchanged() -> TestResult {
    let repository = fixture_repository()?;
    let root = repository.path();
    let before = fs::read(root.join(JOURNAL_PATH))?;
    // The frozen journal holds one observation, which nothing supersedes.
    let compaction = run_reader(
        Path::new(BUILT_EXECUTABLE),
        root,
        &["init", "--compact-journal", "--json"],
    )?;
    require_readable(&compaction, "compact the frozen journal")?;
    let response: Value = serde_json::from_slice(&compaction.stdout)?;
    assert_eq!(response["status"], "journal_compacted");
    assert_eq!(
        response["payload"]["data"],
        serde_json::json!({"status": "nothing_to_compact"})
    );
    assert_eq!(fs::read(root.join(JOURNAL_PATH))?, before);
    for (arguments, expected) in [
        (
            &["board", "--json"][..],
            include_str!("fixtures/reader_compat/board.json"),
        ),
        (
            &["check", "file:claimed.txt", "--json"][..],
            include_str!("fixtures/reader_compat/check.json"),
        ),
        (
            &["drift", "--full", "--json"][..],
            include_str!("fixtures/reader_compat/drift.json"),
        ),
    ] {
        assert_command_in(root, arguments, expected)?;
    }
    assert_session_start(root)?;
    assert_post_tool_use(root)
}

/// Release integrated work of the fixture's reservation, then observe the work of a second one.
fn record_derived_observations(root: &Path, reservation_id: &str) -> TestResult {
    let built = Path::new(BUILT_EXECUTABLE);
    git(root, &["checkout", "--quiet", "-b", "work"])?;
    git(root, &["add", "claimed.txt"])?;
    git(
        root,
        &["commit", "--quiet", "-m", "work of the reservation"],
    )?;
    run_reader(built, root, &["release", reservation_id, "--json"])?;
    // The clone reads `main` from a bundle, which cannot get the merge.
    git(root, &["remote", "remove", "origin"])?;
    git(root, &["update-ref", "refs/heads/main", "HEAD"])?;
    let released = run_reader(built, root, &["release", reservation_id, "--json"])?;
    require_readable(&released, "release the integrated reservation")?;
    let claimed = run_reader(built, root, &["claim", "--path", "file:next.txt", "--json"])?;
    require_readable(&claimed, "claim a second file")?;
    fs::write(root.join("next.txt"), "work of the second reservation\n")?;
    let board = run_reader(built, root, &["board", "--json"])?;
    require_readable(&board, "observe the second reservation")
}

/// The selected reader's answer when the ledger holds `journal` and no cache of it.
fn answer_for_journal(root: &Path, journal: &str, arguments: &[&str]) -> TestResult<Value> {
    let executable = reader_executable()?;
    fs::write(root.join(JOURNAL_PATH), journal)?;
    for cache in ["reservations.json", "replay-checkpoint.json"] {
        let cache = root.join(".git/cargo-berth").join(cache);
        if cache.exists() {
            fs::remove_file(cache)?;
        }
    }
    let output = run_reader(&executable, root, arguments)?;
    let context = format!("{} {}", executable.display(), arguments.join(" "));
    require_readable(&output, &context)?;
    let mut answer: Value = serde_json::from_slice(&output.stdout)?;
    normalize(&mut answer, root)?;
    Ok(answer)
}

/// Read the frozen claim record and its reservation ID.
fn fixture_claim() -> TestResult<(Value, String)> {
    let claim: Value =
        serde_json::from_str(JOURNAL.lines().next().ok_or("fixture needs a claim")?)?;
    let reservation_id = claim["reservation_id"]
        .as_str()
        .ok_or("fixture claim needs a reservation ID")?
        .to_owned();
    Ok((claim, reservation_id))
}

/// Each record of `journal`, in append order.
fn journal_records(journal: &str) -> TestResult<Vec<Value>> {
    Ok(journal
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?)
}

/// Append one record for each operation, with the envelope of the last record.
fn append_operations(root: &Path, operations: &[Value]) -> TestResult {
    let path = root.join(JOURNAL_PATH);
    let mut journal = fs::read_to_string(&path)?;
    let previous = last_journal_event(root);
    let mut generation = previous["projection_generation"]
        .as_u64()
        .ok_or("fixture needs a projection generation")?;
    for operation in operations {
        generation += 1;
        let mut event = serde_json::json!({
            "schema_version": previous["schema_version"],
            "event_id": uuid::Uuid::now_v7().to_string(),
            "actor": previous["actor"],
            "identity_inputs": previous["identity_inputs"],
            "at": previous["at"],
            "projection_generation": generation,
        });
        event
            .as_object_mut()
            .ok_or("a record is an object")?
            .extend(
                operation
                    .as_object()
                    .ok_or("an operation is an object")?
                    .clone(),
            );
        writeln!(journal, "{event}")?;
    }
    fs::write(path, journal)?;
    Ok(())
}

/// Read one reservation from the board.
fn board_reservation(root: &Path, reservation_id: &str) -> TestResult<Value> {
    let board = run_reader(
        Path::new(BUILT_EXECUTABLE),
        root,
        &["board", "--reservation", reservation_id, "--json"],
    )?;
    require_readable(&board, "read one reservation")?;
    let response: Value = serde_json::from_slice(&board.stdout)?;
    Ok(response["payload"]["data"].clone())
}

fn git(root: &Path, arguments: &[&str]) -> TestResult {
    let output = git_command(BUILT_EXECUTABLE)
        .args([
            "-c",
            "user.name=Reader",
            "-c",
            "user.email=reader@example.com",
        ])
        .args(arguments)
        .current_dir(root)
        .output()?;
    require_success(&output, &arguments.join(" "))
}

fn reader_executable() -> TestResult<PathBuf> {
    let executable = std::env::var_os(EXECUTABLE_ENVIRONMENT)
        .map_or_else(|| PathBuf::from(BUILT_EXECUTABLE), PathBuf::from);
    // Resolve relative overrides before a child changes into the fixture repository.
    Ok(fs::canonicalize(executable)?)
}

fn fixture_repository() -> TestResult<TempDir> {
    let repository = tempfile::tempdir()?;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reader_compat");
    let output = git_command(BUILT_EXECUTABLE)
        .args(["-c", "core.hooksPath=/dev/null", "clone", "--quiet"])
        .arg(fixture.join("repository.bundle"))
        .arg(repository.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()?;
    require_readable(&output, "restore fixture repository")?;
    fs::create_dir(repository.path().join(".git/cargo-berth"))?;
    for (source, destination) in [
        ("journal.ndjson", JOURNAL_PATH),
        ("repo-instance-id", ".git/cargo-berth/repo-instance-id"),
        ("worktree-id", ".git/cargo-berth-worktree-id"),
    ] {
        fs::copy(fixture.join(source), repository.path().join(destination))?;
    }
    let files = fixtures::checkout_files(&repository.path().join(".git"))?;
    fs::copy(fixture.join("run-id"), files.legacy_marker)?;
    let records = journal_records(JOURNAL)?;
    assert_eq!(
        records.len(),
        2,
        "the fixture freezes a claim and its first merge observation"
    );
    assert_eq!(records[1]["op"], "merge_extent_observed");
    assert_eq!(records[1]["extent"]["status"], "protected");
    let reservation_id = records[0]["reservation_id"]
        .as_str()
        .ok_or("fixture claim needs a reservation ID")?;
    fs::write(
        repository.path().join("claimed.txt"),
        "uncommitted fixture work\n",
    )?;
    // Renew with the built reader so stale-reservation notices do not change with the date.
    // The selected reader still has to decode every original record on its first call.
    let renewed = run_reader(
        Path::new(BUILT_EXECUTABLE),
        repository.path(),
        &["renew", reservation_id, "--json"],
    )?;
    require_readable(&renewed, "renew fixture activity")?;
    assert!(fs::read(repository.path().join(JOURNAL_PATH))?.starts_with(JOURNAL.as_bytes()));
    Ok(repository)
}

fn run_reader(executable: &Path, repository: &Path, arguments: &[&str]) -> TestResult<Output> {
    Ok(reader_command(executable, repository)
        .args(arguments)
        .output()?)
}

fn reader_command(executable: &Path, repository: &Path) -> FixtureCommand {
    let mut command = berth_command(executable);
    command
        .env(EXECUTABLE_ENVIRONMENT, executable)
        .current_dir(repository)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove("CARGO_BERTH_SESSION_ID")
        .env_remove("CARGO_BERTH_BYPASS")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE");
    command
}

fn assert_command(arguments: &[&str], expected: &str) -> TestResult {
    let repository = fixture_repository()?;
    assert_command_in(repository.path(), arguments, expected)
}

fn assert_command_in(repository: &Path, arguments: &[&str], expected: &str) -> TestResult {
    let executable = reader_executable()?;
    let output = run_reader(&executable, repository, arguments)?;
    let context = format!("{} {}", executable.display(), arguments.join(" "));
    require_readable(&output, &context)?;
    let response: Value = serde_json::from_slice(&output.stdout)?;
    let mut observed =
        serde_json::json!({"status": response["status"], "payload": response["payload"]});
    let mut expected: Value = serde_json::from_str(expected)?;
    normalize(&mut observed, repository)?;
    normalize(&mut expected, repository)?;
    assert_eq!(observed, expected, "{context}");
    Ok(())
}

/// The fixture's one reservation is on no integration order and raises no notice, so a reader
/// that decoded every record states nothing. A ledger error at `SessionStart` is stated, and
/// `require_readable` refuses it, so silence cannot come from one.
fn assert_session_start(repository: &Path) -> TestResult {
    let payload = serde_json::json!({
        "hook_event_name": "SessionStart",
        "cwd": repository,
        "source": "startup",
        "session_id": SESSION,
    });
    let output = spawn_hook_verb(
        &reader_executable()?,
        repository,
        "session-start",
        &serde_json::to_vec(&payload)?,
        &AmbientHarnessSession::Present("ignored-ambient-session"),
    )?;
    require_readable(&output, "reader session start")?;
    if output.stdout.is_empty() {
        return Ok(());
    }
    Err(format!(
        "SessionStart should state nothing for this fixture: {}",
        String::from_utf8_lossy(&output.stdout)
    )
    .into())
}

/// Write an unclaimed file during the Bash call.
fn assert_post_tool_use(repository: &Path) -> TestResult {
    let executable = reader_executable()?;
    let payload = begin_bash_with(&executable, repository, SESSION)?;
    fs::write(repository.join("additional.txt"), "new work after Bash\n")?;
    let output = spawn_hook_verb(
        &executable,
        repository,
        "post-tool-use",
        &serde_json::to_vec(&payload)?,
        &AmbientHarnessSession::Absent,
    )?;
    assert_hook_response(
        &output,
        HookResponseEvent::PostToolUse,
        repository,
        include_str!("fixtures/reader_compat/post-tool-use.json"),
    )
}

fn assert_hook_response(
    output: &Output,
    event: HookResponseEvent,
    repository: &Path,
    expected: &str,
) -> TestResult {
    require_readable(output, "reader hook response")?;
    // Keep the existing hook protocol checks, including each event's continuation rule.
    let mut feedback = hook_feedback(output, event, "reader compatibility")?;
    let mut context = Value::String(feedback.additional_context);
    normalize(&mut context, repository)?;
    let Value::String(additional_context) = context else {
        return Err("hook context must remain text".into());
    };
    feedback.additional_context = additional_context;
    let mut expected: Value = serde_json::from_str(expected)?;
    normalize(&mut expected, repository)?;
    assert_eq!(
        feedback,
        expected_hook_feedback(&expected, "reader compatibility fixture")?
    );
    let mut response: Value = serde_json::from_slice(&output.stdout)?;
    normalize(&mut response, repository)?;
    assert_eq!(response, expected, "the complete hook response must match");
    Ok(())
}

/// Hooks exit zero on ledger failures, so inspect both output streams before exit status.
fn require_readable(output: &Output, context: &str) -> TestResult {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for diagnostic in [
        "ledger_unreadable",
        "journal record",
        "unknown variant",
        "could not read the reservation ledger",
        "could not establish edit safety",
        "ledger-lock deadline",
    ] {
        if stdout.contains(diagnostic) || stderr.contains(diagnostic) {
            return Err(std::io::Error::other(format!(
                "{context}: ledger error: stdout={stdout} stderr={stderr}"
            ))
            .into());
        }
    }
    require_success(output, context)
}

fn require_success(output: &Output, context: &str) -> TestResult {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || !output.stderr.is_empty() {
        return Err(std::io::Error::other(format!(
            "{context}: status={} stdout={stdout} stderr={stderr}",
            output.status
        ))
        .into());
    }
    Ok(())
}

/// Restate only run-dependent paths, append sizes, and renewed activity timestamps.
///
/// The reader reports canonical worktree roots, while a temporary directory can be
/// reached through a symlink or a `..` component — `$TMPDIR` under macOS `/var` is
/// the common one. Resolve the fixture root once, so the replacement matches the
/// path the reader actually prints rather than leaving the resolved prefix behind.
fn normalize(value: &mut Value, repository: &Path) -> TestResult {
    let repository = fs::canonicalize(repository)?;
    normalize_under_canonical_root(value, &repository)
}

fn normalize_under_canonical_root(value: &mut Value, repository: &Path) -> TestResult {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                match name.as_str() {
                    "journal_byte_offset" => *value = Value::from("{JOURNAL_BYTE_OFFSET}"),
                    "last_activity_at" => *value = Value::from("{LAST_ACTIVITY_AT}"),
                    _ => normalize_under_canonical_root(value, repository)?,
                }
            }
        },
        Value::Array(values) => {
            for value in values {
                normalize_under_canonical_root(value, repository)?;
            }
        },
        Value::String(text) => {
            *text = text.replace(
                repository.to_str().ok_or("fixture path must be UTF-8")?,
                "{WORKTREE_ROOT}",
            );
        },
        Value::Null | Value::Bool(_) | Value::Number(_) => {},
    }
    Ok(())
}
