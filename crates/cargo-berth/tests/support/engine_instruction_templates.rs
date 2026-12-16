//! Prepare repository state before the rendered instruction tests run.

#![allow(
    clippy::expect_used,
    reason = "fixture setup must stop when a command or file operation fails"
)]

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FIRST_RUN;
use cargo_berth_test_support::GitDriver;
use cargo_berth_test_support::LedgerFixture;
use cargo_berth_test_support::LedgerTemplate;
use cargo_berth_test_support::OptionalLocks;
use cargo_berth_test_support::RepositoryTemplate;
use cargo_berth_test_support::TemplateBuildTiming;
use cargo_berth_test_support::assert_success;
use cargo_berth_test_support::berth_command;
use serde_json::Value;

pub(super) const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");
pub(super) const REQUESTER_PATH: &str = ".git/fixture-worktrees/requester";
pub(super) const POST_TOOL_USE_SESSION: &str = "engine-instructions-post-tool-use";

const CONFIGURATION_PATH: &str = ".claude/config/berth.toml";
const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";
const SESSION_MAPPING_PATH: &str = ".git/cargo-berth/session-identities.json";
const STALE_CLAIM_TIME: &str = "2020-01-01T00:00:00.000Z";
const GIT: GitDriver = GitDriver {
    executable:          BERTH_EXECUTABLE,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &[],
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

pub(super) const INITIALIZED_REPOSITORY: RepositoryTemplate = RepositoryTemplate {
    target_directory: env!("CARGO_TARGET_TMPDIR"),
    executable:       BERTH_EXECUTABLE,
    name:             "engine-instructions-initialized",
    build:            build_initialized_repository,
};

pub(super) const OVERLAPPING_HOLDER: LedgerTemplate =
    template("engine-instructions-overlapping-holder", |root| {
        build_overlapping_holder(root).expect("overlapping holder should build");
    });
pub(super) const AMBIGUOUS_FIRST_TOUCH: LedgerTemplate =
    template("engine-instructions-ambiguous-first-touch", |root| {
        build_ambiguous_first_touch(root).expect("ambiguous first touch should build");
    });
pub(super) const REPLAY_SEED: LedgerTemplate =
    template("engine-instructions-replay-seed", |root| {
        INITIALIZED_REPOSITORY.restore_into(root);
        assert_success(
            &run_berth(
                root,
                &["claim", "file:seed.rs", "--run", FIRST_RUN, "--json"],
                "engine-instructions-replay",
            )
            .expect("replay seed claim should run"),
        );
    });
pub(super) const POST_TOOL_USE: LedgerTemplate =
    template("engine-instructions-post-tool-use", |root| {
        build_post_tool_use(root).expect("post-tool-use repository should build");
    });
pub(super) const STALE_HOLDER: LedgerTemplate =
    template("engine-instructions-stale-holder", |root| {
        INITIALIZED_REPOSITORY.restore_into(root);
        assert_success(
            &run_berth(
                root,
                &["claim", "file:stale.rs", "--run", FIRST_RUN, "--json"],
                "engine-instructions-session-start",
            )
            .expect("session-start claim should run"),
        );
        age_only_journal_event(root).expect("session-start claim should age");
    });

const fn template(name: &'static str, build: fn(&Path)) -> LedgerTemplate {
    LedgerTemplate {
        repository:   RepositoryTemplate {
            name,
            build,
            ..INITIALIZED_REPOSITORY
        },
        ledger:       LedgerFixture::Recorded,
        build_timing: TemplateBuildTiming::BeforeRun,
    }
}

fn build_initialized_repository(root: &Path) {
    GIT.run(root, ["init", "-b", "main"]);
    GIT.run(
        root,
        [
            "config",
            "user.email",
            "engine-instructions@example.invalid",
        ],
    );
    GIT.run(root, ["config", "user.name", "Engine Instructions Test"]);
    fs::write(root.join("README.md"), "scratch repository\n").expect("README should write");
    GIT.run(root, ["add", "README.md"]);
    GIT.run(
        root,
        ["-c", "commit.gpgsign=false", "commit", "-m", "initial"],
    );
    assert_success(
        &run_berth(root, &["init", "--json"], "engine-instructions-init")
            .expect("cargo-berth init should run"),
    );
}

fn build_overlapping_holder(root: &Path) -> TestResult {
    INITIALIZED_REPOSITORY.restore_into(root);
    fs::create_dir_all(root.join("crates/cargo-berth/src"))?;
    fs::write(
        root.join("crates/cargo-berth/src/main.rs"),
        "uncommitted holder work\n",
    )?;
    assert_success(&run_berth(
        root,
        &[
            "claim",
            "tree:crates/cargo-berth",
            "--run",
            FIRST_RUN,
            "--plan",
            "docs/holder-plan.md",
            "--phase",
            "holder-phase",
            "--why",
            "protect the holder implementation",
            "--json",
        ],
        "engine-instructions-holder",
    )?);
    age_only_journal_event(root)?;

    let requester = root.join(REQUESTER_PATH);
    fs::create_dir_all(root.join(".git/fixture-worktrees"))?;
    GIT.add_worktree_without_hooks(root, &requester, "requester", "HEAD");
    fs::create_dir_all(requester.join(".claude/config"))?;
    fs::copy(
        root.join(CONFIGURATION_PATH),
        requester.join(CONFIGURATION_PATH),
    )?;
    Ok(())
}

fn age_only_journal_event(root: &Path) -> TestResult {
    let journal_path = root.join(JOURNAL_PATH);
    let journal = fs::read_to_string(&journal_path)?;
    let mut events = journal
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let [event] = events.as_mut_slice() else {
        return Err(std::io::Error::other(format!(
            "expected one holder claim event, found {}",
            events.len()
        ))
        .into());
    };
    event["at"] = Value::String(STALE_CLAIM_TIME.to_owned());
    let mut serialized = serde_json::to_vec(event)?;
    serialized.push(b'\n');
    fs::write(journal_path, serialized)?;
    Ok(())
}

fn build_ambiguous_first_touch(root: &Path) -> TestResult {
    INITIALIZED_REPOSITORY.restore_into(root);
    for scope in ["tree:shared", "file:shared/child.rs"] {
        assert_success(&run_berth(
            root,
            &["claim", scope, "--run", FIRST_RUN, "--json"],
            "engine-instructions-selection",
        )?);
    }
    fs::remove_file(root.join(SESSION_MAPPING_PATH))?;
    Ok(())
}

fn build_post_tool_use(root: &Path) -> TestResult {
    INITIALIZED_REPOSITORY.restore_into(root);
    fs::create_dir_all(root.join("shared"))?;
    fs::write(root.join("shared/child.rs"), "// shared work\n")?;
    fs::write(root.join("other.rs"), "// other phase work\n")?;
    for scope in ["tree:shared", "file:other.rs"] {
        assert_success(&run_berth(
            root,
            &["claim", scope, "--json"],
            POST_TOOL_USE_SESSION,
        )?);
    }
    fs::remove_file(root.join(SESSION_MAPPING_PATH))?;
    fs::write(root.join("outside.rs"), "// unclaimed work\n")?;
    Ok(())
}

pub(super) fn run_berth(
    repository: &Path,
    arguments: &[&str],
    session_id: &str,
) -> TestResult<Output> {
    Ok(berth_command(BERTH_EXECUTABLE)
        .args(arguments)
        .current_dir(repository)
        .env("CARGO_BERTH_SESSION_ID", session_id)
        .output()?)
}
