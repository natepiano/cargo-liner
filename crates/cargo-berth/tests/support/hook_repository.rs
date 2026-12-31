//! Repository preparation shared by hook tests and recorded templates.

#[path = "reader_compat_hooks.rs"]
#[allow(dead_code, reason = "The template builder only uses the Bash helpers.")]
mod reader_compat_hooks;

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Output;

#[allow(unused_imports, reason = "Only hooks.rs reads the hook responses.")]
pub(super) use reader_compat_hooks::HookFeedback;
#[allow(unused_imports, reason = "Only hooks.rs reads the hook responses.")]
pub(super) use reader_compat_hooks::HookResponseEvent;
#[allow(unused_imports, reason = "Only hooks.rs reads the hook responses.")]
pub(super) use reader_compat_hooks::bash_payload;
use reader_compat_hooks::begin_bash_with;
#[allow(unused_imports, reason = "Only hooks.rs reads the hook responses.")]
pub(super) use reader_compat_hooks::expected_hook_feedback;
#[allow(unused_imports, reason = "Only hooks.rs reads the hook responses.")]
pub(super) use reader_compat_hooks::hook_feedback;
use serde_json::Value;

use super::git_configuration;
use super::prepared_lock_tests::HOOK_WORKTREE;
use crate::fixtures;
use crate::fixtures::AmbientHarnessSession;
use crate::fixtures::CLAUDE_CODE_SESSION_ENVIRONMENT;
use crate::fixtures::GitDriver;
use crate::fixtures::LedgerFixture;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::OptionalLocks;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::berth_command;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");
const GIT: GitDriver = GitDriver {
    executable:          BERTH_EXECUTABLE,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &[],
};
/// The trunk branch every fixture repository configures.
pub(super) const TRUNK_BRANCH: &str = "main";
pub(super) const CONFIGURATION_PATH: &str = ".claude/config/berth.toml";

/// A Git repository with one commit and no cargo-berth state.
const GIT_ONLY: RepositoryTemplate = RepositoryTemplate {
    executable: BERTH_EXECUTABLE,
    name:       "hook-git-only",
    build:      |root| {
        let built = build_git_repository(root);
        assert!(built.is_ok(), "git repository template failed: {built:?}");
    },
};

/// `GIT_ONLY` after `cargo-berth init`.
const INITIALIZED: RepositoryTemplate = RepositoryTemplate {
    name: "hook-initialized",
    build: |root| {
        let built = build_initialized_repository(root);
        assert!(
            built.is_ok(),
            "initialized hook repository template failed: {built:?}"
        );
    },
    ..GIT_ONLY
};

/// `INITIALIZED` with its berth configuration committed.
const CONFIGURED: RepositoryTemplate = RepositoryTemplate {
    name: "hook-configured",
    build: |root| {
        INITIALIZED_REPOSITORY.restore_into(root);
        let built = (|| {
            run_git(root, &["add", "--force", CONFIGURATION_PATH])?;
            run_git(
                root,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                    "commit",
                    "--quiet",
                    "-m",
                    "configure cargo-berth",
                ],
            )
        })();
        assert!(
            built.is_ok(),
            "configured hook repository template failed: {built:?}"
        );
    },
    ..GIT_ONLY
};

/// Hook tests start from copies that setup builds before the run.
pub(super) const GIT_REPOSITORY: LedgerTemplate = GIT_ONLY.before_run();
pub(super) const INITIALIZED_REPOSITORY: LedgerTemplate = INITIALIZED.before_run();
pub(super) const CONFIGURED_REPOSITORY: LedgerTemplate = CONFIGURED.before_run();

/// An initialized repository with an unborn trunk.
pub(super) const UNBORN_REPOSITORY: LedgerTemplate = RepositoryTemplate {
    name: "hook-unborn",
    build: |root| {
        let built = (|| {
            run_git(root, &["init", "--quiet", "--initial-branch", "main"])?;
            require_success(&run_berth(root, &["init", "--json"])?, "cargo-berth init")
        })();
        assert!(built.is_ok(), "unborn hook repository failed: {built:?}");
    },
    ..GIT_ONLY
}
.before_run();

pub(super) const HELD_EDIT_SESSION: &str = "locked-edit-session";

/// A Claude Code session holds `held.rs` before the hook runs.
pub(super) const HELD_EDIT_REPOSITORY: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "hook-held-edit",
        build: |root| {
            INITIALIZED_REPOSITORY.restore_into(root);
            let built = (|| {
                let claimed = run_berth_with_claude_code_session(
                    root,
                    &["check", "file:held.rs", "--json"],
                    HELD_EDIT_SESSION,
                )?;
                require_success(&claimed, "claim the edit path")
            })();
            assert!(built.is_ok(), "held edit fixture failed: {built:?}");
        },
        ..INITIALIZED
    },
    ledger: LedgerFixture::Recorded,
    ..INITIALIZED_REPOSITORY
};

pub(super) const BUSY_EDIT_SESSION: &str = "busy-edit-session";
pub(super) const BUSY_EDIT_FOREIGN_ID_PATH: &str = ".git/hook-busy-edit-foreign-id";

/// The acting session holds one path. A foreign checkout holds live work.
pub(super) const BUSY_EDIT_REPOSITORY: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "hook-busy-edit",
        build: |root| {
            let built = build_busy_edit_repository(root);
            assert!(built.is_ok(), "busy edit fixture failed: {built:?}");
        },
        ..HOOK_WORKTREE.repository
    },
    ..HOOK_WORKTREE
};

fn build_busy_edit_repository(root: &Path) -> TestResult {
    HOOK_WORKTREE.restore_into(root);
    let foreign_root = root.join(".git/fixture-worktrees/busy-ledger-holder");
    let foreign = run_berth_with_session(
        &foreign_root,
        &["claim", "file:foreign.rs", "--json"],
        "foreign-busy-session",
    )?;
    require_success(&foreign, "live foreign reservation requires reconciliation")?;
    fs::write(foreign_root.join("foreign.rs"), "live foreign work\n")?;
    fs::write(
        root.join(BUSY_EDIT_FOREIGN_ID_PATH),
        claimed_reservation_id(&foreign)?,
    )?;
    let held = run_berth_with_session(
        root,
        &["check", "file:held.rs", "--json"],
        BUSY_EDIT_SESSION,
    )?;
    require_success(&held, "claim the acting session's first path")
}

pub(super) fn checkpoint_phase(holder: &Path, acquisition: &[&str]) -> TestResult {
    let finished_path = "finished.rs";
    let completed = run_berth_with_session(holder, acquisition, "director.phase-1")?;
    require_success(&completed, "the completed phase's reservation")?;
    let reservation_id_path = if acquisition.first() == Some(&"check") {
        "/payload/data/acquisition/reservation_id"
    } else {
        "/payload/data/reservation_id"
    };
    let envelope = json_output(&completed)?;
    let completed_id = required_string(
        &envelope,
        reservation_id_path,
        "the completed phase's reservation",
    )?;
    fs::write(holder.join(finished_path), "// completed work\n")?;
    GIT.run_without_hooks(holder, ["add", finished_path]);
    GIT.run_without_hooks(holder, ["commit", "--quiet", "-m", "complete phase one"]);
    let release = run_berth_with_session(
        holder,
        &["release", completed_id, "--json"],
        "director.phase-1",
    )?;
    fixtures::assert_reservation_open(&release);
    assert_eq!(
        json_output(&release)?["payload"]["data"]["status"],
        "checkpointed"
    );
    Ok(())
}

pub(super) fn dirty_source(root: &Path, path: &str) -> TestResult {
    let file = root.join(path);
    let parent = file
        .parent()
        .ok_or_else(|| failure("dirty source needs a parent"))?;
    fs::create_dir_all(parent)?;
    fs::write(file, "// uncommitted holder work\n")?;
    Ok(())
}

pub(super) fn build_initialized_repository(root: &Path) -> TestResult {
    GIT_REPOSITORY.restore_into(root);
    let initialized = run_berth(root, &["init", "--json"])?;
    require_success(&initialized, "cargo-berth init")
}

pub(super) fn build_git_repository(root: &Path) -> TestResult {
    run_git(root, &["init", "--quiet", "--initial-branch", "main"])?;
    git_configuration::append_git_configuration(
        root,
        "\n[user]\n name = Hook Acceptance Test\n email = hooks@example.invalid\n",
    )?;
    fs::write(root.join("README.md"), "hook fixture\n")?;
    run_git(root, &["add", "README.md"])?;
    run_git(
        root,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "initial",
        ],
    )?;
    Ok(())
}

pub(super) fn run_berth(repository_root: &Path, arguments: &[&str]) -> TestResult<Output> {
    Ok(berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove("CARGO_BERTH_SESSION_ID")
        .output()?)
}

pub(super) fn run_berth_with_session(
    repository_root: &Path,
    arguments: &[&str],
    session_id: &str,
) -> TestResult<Output> {
    Ok(berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove("CARGO_BERTH_RUN")
        .env("CARGO_BERTH_SESSION_ID", session_id)
        .output()?)
}

/// Run `cargo-berth` with only `CLAUDE_CODE_SESSION_ID` set for session selection.
pub(super) fn run_berth_with_claude_code_session(
    repository_root: &Path,
    arguments: &[&str],
    session_id: &str,
) -> TestResult<Output> {
    Ok(berth_command(BERTH_EXECUTABLE)
        .args(arguments)
        .current_dir(repository_root)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove("CARGO_BERTH_SESSION_ID")
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, session_id)
        .output()?)
}

pub(super) fn run_git(repository_root: &Path, arguments: &[&str]) -> TestResult {
    let output = fixtures::git_command(BERTH_EXECUTABLE)
        .args(arguments)
        .current_dir(repository_root)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(failure(format!(
            "git {arguments:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}

pub(super) fn require_success(output: &Output, operation: &str) -> TestResult {
    if output.status.success() {
        Ok(())
    } else {
        Err(failure(format!(
            "{operation} failed with {:?}: stdout={} stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}

pub(super) fn json_output(output: &Output) -> TestResult<Value> {
    serde_json::from_slice(&output.stdout).map_err(Into::into)
}

pub(super) fn required_string<'value>(
    value: &'value Value,
    pointer: &str,
    context: &str,
) -> TestResult<&'value str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| failure(format!("{context} should carry string {pointer}")))
}

pub(super) fn required_array<'value>(
    value: &'value Value,
    pointer: &str,
    context: &str,
) -> TestResult<&'value [Value]> {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| failure(format!("{context} should carry array {pointer}")))
}

pub(super) fn failure(message: impl Into<String>) -> Box<dyn Error> {
    std::io::Error::other(message.into()).into()
}

pub(super) fn claimed_reservation_id(claimed: &Output) -> TestResult<String> {
    let envelope = json_output(claimed)?;
    Ok(required_string(&envelope, "/payload/data/reservation_id", "claim")?.to_owned())
}

pub(super) fn begin_bash(root: &Path, session: &str) -> TestResult<Value> {
    begin_bash_with(Path::new(BERTH_EXECUTABLE), root, session)
}

pub(super) fn add_named_worktree(repository: &Path, branch: &str, root: &Path) -> TestResult {
    GIT.add_worktree_without_hooks(repository, root, branch, "HEAD");
    copy_configuration(repository, root)
}

pub(super) fn copy_configuration(repository: &Path, root: &Path) -> TestResult {
    let configuration_path = root.join(CONFIGURATION_PATH);
    let configuration_directory = configuration_path
        .parent()
        .ok_or_else(|| failure("worktree configuration should have a parent"))?;
    fs::create_dir_all(configuration_directory)?;
    fs::copy(repository.join(CONFIGURATION_PATH), configuration_path)?;
    Ok(())
}

pub(super) fn run_post_tool_use(working_directory: &Path, payload: &Value) -> TestResult<Output> {
    run_post_tool_use_with_ambient_session(
        working_directory,
        payload,
        &AmbientHarnessSession::Absent,
    )
}

pub(super) fn run_post_tool_use_with_ambient_session(
    working_directory: &Path,
    payload: &Value,
    ambient_session: &AmbientHarnessSession<'_>,
) -> TestResult<Output> {
    fixtures::spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        working_directory,
        "post-tool-use",
        &serde_json::to_vec(payload)?,
        ambient_session,
    )
}

pub(super) fn commit_fixture_file(root: &Path, path: &str) -> TestResult {
    fs::write(root.join(path), "new file\n")?;
    GIT.run_without_hooks(root, ["add", path]);
    GIT.run_without_hooks(root, ["commit", "-qm", path]);
    Ok(())
}

pub(super) fn claim_path(root: &Path, path: &str, session: &str) -> TestResult<String> {
    let claimed =
        run_berth_with_session(root, &["claim", &format!("file:{path}"), "--json"], session)?;
    require_success(&claimed, "claim")?;
    claimed_reservation_id(&claimed)
}
