//! Built-binary acceptance tests for the public Claude hook verbs.
//!
//! These tests exercise `cargo-berth hook <event>` with raw harness payloads.
//! The frozen front-end corpus supplies expected response text.

mod support;

use support::fixtures;
use support::git;

#[path = "fixtures/prepared_lock_tests.rs"]
mod prepared_lock_tests;

use hook_evidence_templates::ACTIVE_LANE;
use hook_evidence_templates::ACTIVE_READER;
use hook_evidence_templates::BUSY_SPARE;
use hook_evidence_templates::CLAIM_ID;
use hook_evidence_templates::HELD_BASELINE;
use hook_evidence_templates::HELD_BASH;
use hook_evidence_templates::HELD_BEFORE_CHECKPOINT;
use hook_evidence_templates::HELD_FINGERPRINT;
use hook_evidence_templates::INCURSION_ANSWERED_LOST_EVIDENCE;
use hook_evidence_templates::INCURSION_BESIDE_STOP_TEXT_FILES;
use hook_evidence_templates::LANDED_ACTIVE;
use hook_evidence_templates::RESET_HOLDER;
use hook_evidence_templates::REWRITTEN_TRUNK_LOST_EVIDENCE;
use hook_evidence_templates::SAVED_FILE;
use hook_evidence_templates::SAVED_FOLDER;
use hook_evidence_templates::SAVED_LANE;
use hook_evidence_templates::SAVED_LANE_WITH_HELD_FILE;
use hook_evidence_templates::SAVED_WITH_SPARE;
use hook_evidence_templates::STATE as HOOK_EVIDENCE_STATE;
use hook_evidence_templates::STOP_TEXT_FILES;
use hook_evidence_templates::STRAYING_CHECKOUT;
use hook_evidence_templates::TRANSFERRED_PLAN_HOLD;
use hook_evidence_templates::TRANSFERRED_PLAN_HOLD_CHECKOUT;
use hook_evidence_templates::TRANSFERRED_PLAN_HOLD_PHASE;
use hook_evidence_templates::TWO_SAVED_RESERVATIONS;
pub use prepared_lock_tests::ANCESTOR_CHECKPOINT;
pub use prepared_lock_tests::AncestorProofCommits;
pub use prepared_lock_tests::CONTENT_CHECKPOINT;
pub use prepared_lock_tests::ContentProofCommits;
pub use prepared_lock_tests::HOOK_WORKTREE;
pub use prepared_lock_tests::LIVE_FOREIGN_HOLDER;
pub use prepared_lock_tests::LIVE_FOREIGN_HOLDER_CHECKOUT;
pub use prepared_lock_tests::PACKED_SUCCESSOR;
pub use prepared_lock_tests::PREPARED_LOCK_REPOSITORIES;
pub use prepared_lock_tests::ReleasedProofHistory;
pub use prepared_lock_tests::RetainedPredecessorHistory;
pub use prepared_lock_tests::read_history;

use crate::fixtures::FIRST_RUN;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::SESSION_ENVIRONMENT;
use crate::fixtures::USAGE_ERROR_EXIT_CODE;
use crate::fixtures::assert_reservation_open;
use crate::fixtures::reservation_row;
use crate::fixtures::use_git_read_subprocess;

#[path = "support/covered_branch_template.rs"]
mod covered_branch_template;

#[path = "support/hook_evidence_templates.rs"]
mod hook_evidence_templates;

#[path = "support/git_configuration.rs"]
mod git_configuration;

#[path = "support/timing.rs"]
mod timing;

#[path = "support/edit_notice.rs"]
mod edit_notice;

#[path = "support/hook_repository.rs"]
mod hook_repository;

#[path = "support/pause_pipe.rs"]
mod pause_pipe;

#[path = "support/stale_session_index.rs"]
mod stale_session_index;

use edit_notice::edit_context;
use hook_evidence_templates::EVIDENCE_SESSION;
use hook_evidence_templates::HOLDER_SESSION;
use hook_evidence_templates::INCURSION_SESSION;
use hook_evidence_templates::observed_incursions;
use hook_repository::BUSY_EDIT_FOREIGN_ID_PATH;
use hook_repository::BUSY_EDIT_REPOSITORY;
use hook_repository::BUSY_EDIT_SESSION;
use hook_repository::CONFIGURATION_PATH;
use hook_repository::CONFIGURED_REPOSITORY;
use hook_repository::GIT_REPOSITORY;
use hook_repository::HELD_EDIT_REPOSITORY;
use hook_repository::HELD_EDIT_SESSION;
use hook_repository::HookFeedback;
use hook_repository::HookResponseEvent;
use hook_repository::INITIALIZED_REPOSITORY;
use hook_repository::TRUNK_BRANCH;
use hook_repository::UNBORN_REPOSITORY;
use hook_repository::bash_payload;
use hook_repository::begin_bash;
use hook_repository::checkpoint_phase;
use hook_repository::claimed_reservation_id;
use hook_repository::dirty_source;
use hook_repository::expected_hook_feedback;
use hook_repository::failure;
use hook_repository::hook_feedback;
use hook_repository::json_output;
use hook_repository::require_success;
use hook_repository::required_array;
use hook_repository::required_string;
use hook_repository::run_berth;
use hook_repository::run_berth_with_claude_code_session;
use hook_repository::run_berth_with_session;
use hook_repository::run_git;
use hook_repository::run_post_tool_use;
use hook_repository::run_post_tool_use_with_ambient_session;

use crate::fixtures::AmbientHarnessSession;
use crate::fixtures::CLAUDE_CODE_SESSION_ENVIRONMENT;
use crate::fixtures::DirectorySnapshot;
use crate::fixtures::GitDriver;
use crate::fixtures::ObservedIncursion;
use crate::fixtures::OptionalLocks;
use crate::fixtures::PENDING_PREFIX;
use crate::fixtures::ReleasedWorkEvidence;
use crate::fixtures::UNKNOWN_RESERVATION_ID;
use crate::fixtures::berth_command;
use crate::fixtures::capture_git_trace;
use crate::fixtures::git_command;
use crate::fixtures::journal_events;
use crate::fixtures::last_journal_event;
use crate::fixtures::lock_reference;
use crate::fixtures::read_journal;
use crate::fixtures::spawn_hook_verb;
use crate::fixtures::spawn_hook_verb_with_ceiling;
use crate::git::TestProcessGroup;

/// The `cargo-berth` a managed hook must run, in place of any installed copy.
const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");

/// How this file adds a fixture worktree: optional locks taken, nothing held back from git.
const GIT: GitDriver = GitDriver {
    executable:          BERTH_EXECUTABLE,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &[],
};

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Error as IoError;
use std::io::Write;
use std::net::UdpSocket;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;

use pause_pipe::PausePipe;
use serde_json::Value;
use serde_json::from_slice;
use serde_json::from_str;
use serde_json::json;
use serde_json::to_vec;
use tempfile::TempDir;
use timing::LOCK_CONTENTION_TOLERANCE_ENVIRONMENT;
use timing::POLL_INTERVAL;
use timing::SCHEDULING_ALLOWANCE;
use uuid::Uuid;

use crate::fixtures::FixtureCommand as Command;

const MUTATION_LOCK_READY_ENVIRONMENT: &str = "CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH";
const MUTATION_LOCK_READY_SOCKET_ENVIRONMENT: &str = "CARGO_BERTH_TEST_MUTATION_LOCK_READY_SOCKET";

/// The worktree of the first holder whose reservation a stray write enters.
const FIRST_HOLDER_WORKTREE: &str = ".git/fixture-worktrees/holder-0";
/// The Git configuration that makes Git compare paths with their case.
const IGNORE_CASE_OFF_CONFIGURATION: &str = "[core]\n\tignoreCase = false\n";
/// The Git configuration that makes Git compare paths without their case.
const IGNORE_CASE_ON_CONFIGURATION: &str = "[core]\n\tignoreCase = true\n";
/// The start of the line that states one outstanding incursion.
const INCURSION_STATEMENT: &str = "INCURSION: reservation";

const AMBIENT_SESSION: &str = "ambient-session";
const AMBIENT_STALE_SESSION: &str = "ambient-stale-session";
const BOARD_SESSION: &str = "board-session";
const CLAUDE_CODE_SESSION: &str = "claude-code-session";
const DEFERRING_SESSION: &str = "deferring-session";
/// The text of an incident that an earlier check recorded and did not state.
const EARLIER_INCIDENT: &str = "An earlier check recorded it.";
/// More open incidents than one answer names.
const EARLIER_INCIDENT_COUNT: usize = 7;
const MERGING_SESSION: &str = "session-merging";
const ORPHAN_SESSION_START_ENTRY: &str = "test_session_start_renders_real_orphan_recovery_actions";
/// The name that a unit gives to the work of one phase. It names no Claude Code session.
const PHASE_WORK_NAME: &str = "startup.2026-12-24.08:52:45";
const POST_TOOL_USE_LOST_EVIDENCE_UNRESOLVABLE_ENTRY: &str =
    "test_hooks_render_both_lost_evidence_recoveries#3";
const POST_TOOL_USE_RECORDED_INCURSION_SILENT_ENTRY: &str =
    "test_recorded_incursion_emits_no_stop_text";
const POST_TOOL_USE_RECORDED_INCURSION_WIDENED_ENTRY: &str =
    "test_recorded_incursion_preserves_concurrent_widening_feedback";
const POST_TOOL_USE_EVERY_INCURSION_ENTRY: &str = "test_incursion_board_read_cost_is_constant#2";
const POST_TOOL_USE_INCURSION_ENTRY: &str = "test_incursion_board_read_cost_is_constant";
const POST_TOOL_USE_OUTSTANDING_INCURSION_ENTRY: &str =
    "test_outstanding_incursion_emits_stop_text";
const POST_TOOL_USE_REPLAY_ENTRY: &str =
    "test_typed_replay_failure_routes_without_message_in_every_consumer#2";
const POST_TOOL_USE_SILENT_CLEAR_ENTRY: &str =
    "test_a_named_widening_with_nothing_to_report_still_says_nothing";
const POST_TOOL_USE_SILENT_INCURSION_FREE_ENTRY: &str =
    "test_incursion_board_read_cost_is_constant#3";
const POST_TOOL_USE_STALE_MARKER_ENTRY: &str =
    "test_hooks_render_coordination_identity_recovery_actions_without_message#4";
const POST_TOOL_USE_STALE_SESSION_ENTRY: &str =
    "test_hooks_render_coordination_identity_recovery_actions_without_message#2";
const POST_TOOL_USE_WIDENED_ENTRY: &str = "test_incursion_board_read_cost_is_constant#4";
const QUIET_DRIFT_SESSION: &str = "quiet-drift-session";
const REPLAY_DRIFT_SESSION: &str = "replay-drift-session";
const SESSION_START_CONTENTION_DETAIL: &str = "The engine already spent its single 60-second retry budget; the hook did not invoke board \
     again. Run `cargo-berth board --json` when the ledger is free.";
const SESSION_START_CONTENTION_SUMMARY: &str =
    "cargo-berth exhausted its ledger-lock deadline at SessionStart.";
const SESSION_START_LEDGER_UNREADABLE_DETAIL: &str =
    "Run `cargo-berth board --json` again after repairing the ledger.";
const SESSION_START_LEDGER_UNREADABLE_SUMMARY: &str =
    "cargo-berth could not read the reservation ledger at SessionStart.";
const SESSION_START_LOST_EVIDENCE_UNRESOLVABLE_ENTRY: &str =
    "test_hooks_render_both_lost_evidence_recoveries#4";
const SESSION_START_UNAVAILABLE_ORPHAN_ENTRY: &str =
    "test_session_start_renders_real_orphan_recovery_actions#2";
const SESSION_START_REPLAY_ENTRY: &str =
    "test_typed_replay_failure_routes_without_message_in_every_consumer#3";
const STALE_DRIFT_SESSION: &str = "stale-drift-session";
const UNCONFIGURED_DRIFT_SESSION: &str = "unconfigured-drift-session";
const UNMAPPED_DRIFT_SESSION: &str = "unmapped-drift-session";
const UNREADABLE_DRIFT_SESSION: &str = "unreadable-drift-session";
const WARNING_COMMIT_CHARACTERS: usize = 12;
const WIDENING_SESSION: &str = "widening-session";
/// The session the frozen corpus payload carried.
const AMBIGUITY_SESSION: &str = "fixture-session";
/// The recovery command an ambiguity prints when no `CARGO_BERTH_SESSION_ID` named its session.
const PLAIN_AMBIGUITY_RECOVERY_COMMAND: &str =
    "cargo-berth check --reservation <reservation-id> --path <path>";
const COORDINATION_IDENTITY_EDIT_SUMMARY: &str =
    "cargo-berth rejected this edit under the current coordination identity.";
/// The rejection kind a reservation whose session mapping outlived it is refused under.
const STALE_SESSION_REJECTION_KIND: &str = "stale_session_mapping";
/// The rejection kind a second run in an occupied worktree is refused under.
const WORKTREE_OCCUPANCY_REJECTION_KIND: &str = "worktree_held_by_another_run";
const CORRUPT_JOURNAL_RECORD: &[u8] = b"this journal record is not JSON\n";
const ENGINE_VERSION_PATH: &str = ".git/cargo-berth/engine-version";
const FAILED_MERGES_PATH: &str = ".git/cargo-berth/merge-failures.json";
const FAIL_OPEN_SENTENCE: &str = "cargo-berth could not establish edit safety; editing is allowed because ledger loss fails open.";
const FRONT_END_CORPUS_JSON: &str = include_str!("fixtures/front_end_corpus.json");
const GIT_BINARY: &str = "git";
const JOURNAL_BYPASS_AUDIT: &str = "The journal records the bypass.";
const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";
/// More journal bytes than the ledger replays without a saved state.
const LARGE_JOURNAL_BYTES: usize = 300 * 1_024;
const LOCK_CONTENTION_SUMMARY: &str = "cargo-berth rejected this edit because another cargo-berth operation still holds the ledger lock.";
const MUTATION_LOCK_PATH: &str = ".git/cargo-berth/mutation.lock";
/// The warning lasts one day. `NOTE_LIFETIME` makes the quiet note expire earlier.
const ONE_DAY_SECONDS: i64 = 24 * 60 * 60;
const PAUSED_GIT_TIMEOUT: Duration = Duration::from_secs(30);
const PROJECTION_PATH: &str = ".git/cargo-berth/reservations.json";
/// The summary `hook post-tool-use` states for a payload it cannot read.
const POST_TOOL_USE_INVALID_PAYLOAD_SUMMARY: &str =
    "cargo-berth rejected an invalid PostToolUse payload.";
/// The detail `hook post-tool-use` states for a payload it cannot read.
const POST_TOOL_USE_INVALID_PAYLOAD_DETAIL: &str = "STOP: `cargo-berth hook post-tool-use` requires valid JSON, tool_name Bash, a session_id of 1 to 256 characters with no control characters, and a cwd that is a string when it is present. Run `cargo-berth drift --reservation <id> --json` by hand.";
/// The summary `hook post-tool-use` states for a working directory it cannot enter.
const POST_TOOL_USE_UNAVAILABLE_WORKING_DIRECTORY_SUMMARY: &str =
    "cargo-berth could not enter the working directory for this Bash call.";
const RECHECK_NOTICE: &str =
    "The next check compares them again. Do not release a reservation before that check.";
const REPLAY_CHECKPOINT_PATH: &str = ".git/cargo-berth/replay-checkpoint.json";
const REPOSITORY_FIXTURE_ROOT: &str = "{FIXTURE_ROOT}/repository";
const REPOSITORY_TOLD_RECORD_PATH: &str = ".git/cargo-berth/hook-told-repository.json";
const RESERVATION_LIMIT_SUMMARY: &str =
    "cargo-berth rejected this edit because it could not accept the request.";
const RETIRED_MISSING_PRESENTATION_DIAGNOSTIC: &str =
    "the engine returned a blocking check answer without a presentation";
const RUN_MARKER_PATH: &str = ".git/cargo-berth-run-id";
const SAVED_MERGES_PATH: &str = ".git/cargo-berth/merge-answers-v2.json";
const SAVED_STATE_HOOK_WAIT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_SAVED_STATE_HOOK_WAIT_MS";
/// The refusal `hook pre-tool-use` states while another process rebuilds the saved state.
const SAVED_STATE_PREPARATION_REFUSAL: &[u8] = b"cargo-berth prepares its saved state after an update. This edit was not made. Try the edit again.\n";
const EARLIER_CLAIMS_LOCK_PATH: &str = ".git/cargo-berth/earlier-claims.lock";
const MAPPING_SUMMARY: &str =
    "cargo-berth protected this edit, but later commands cannot reuse its session mapping.";
const SAVED_WORK_SUMMARY: &str = "cargo-berth found a possible conflict with saved work.";
const MAPPING_FAILURE: &str = "The harness session mapping could not be published";
const SESSION_MAPPING_PATH: &str = ".git/cargo-berth/session-identities.json";
const STALE_SESSION_RECOVERY_ENTRY: &str =
    "test_hooks_render_coordination_identity_recovery_actions_without_message";
const STALE_MARKER_RECOVERY_ENTRY: &str =
    "test_hooks_render_coordination_identity_recovery_actions_without_message#3";
const TWO_ACTION_RECOVERY_ENTRY: &str =
    "test_hooks_render_coordination_identity_recovery_actions_without_message#5";
/// The word that a hook answer states when the session must stop.
const STOP_MARKER: &str = "STOP";
/// The source that another unit holds and starts to change while the hook runs.
const TAKEN_DURING_CHECK_SOURCE: &str = "taken.rs";
/// The summary of a Bash hook that appended a record and then stopped at a lock.
const UNFINISHED_CHECK_SUMMARY: &str =
    "cargo-berth changed the ledger, but it did not finish the check of this Bash call.";
const UNKNOWN_PERMIT_ID: &str = "01991f4d-77d8-7f5f-9a1f-000000000002";
/// The unclaimed source a straying worktree widens onto after its incursion is answered.
const WIDENED_AFTER_INCURSION_SOURCE: &str = "widened.rs";
/// The reservation identifier the corpus froze for every lost-evidence entry.
const FROZEN_LOST_EVIDENCE_RESERVATION: &str = "reservation-lost-evidence";
/// The protected tip the corpus froze for every lost-evidence entry.
const FROZEN_LOST_EVIDENCE_PROTECTED_TIP: &str = "1111111111111111111111111111111111111111";
/// The summary a `PostToolUse` response states over a lost-evidence notice.
const LOST_EVIDENCE_POST_TOOL_USE_SUMMARY: &str =
    "cargo-berth detected lost integration evidence for released work.";
/// The summary a `SessionStart` response states over a board carrying one lost-evidence notice.
const LOST_EVIDENCE_SESSION_START_SUMMARY: &str =
    "cargo-berth found 1 actionable coordination notice(s).";
/// A well-formed object identifier no repository in this suite ever writes an object for.
const ABSENT_TRUNK_OBJECT_ID: &str = "3333333333333333333333333333333333333333";
/// The loose reference file the trunk branch is published at.
const TRUNK_REFERENCE_PATH: &str = ".git/refs/heads/main";

/// How completely one produced response has to account for its frozen corpus text.
enum FrozenTextCoverage {
    /// The produced lines are exactly the frozen lines and carry nothing else.
    ExactlyTheFrozenLines,
    /// The produced lines carry the frozen lines among other lines the engine states.
    TheFrozenLinesAmongOtherLines,
}

/// One token of a recovery argv frozen by the front-end corpus.
enum FrozenArgvToken<'token> {
    /// Shell syntax the corpus left unquoted, such as `cd` and `&&`.
    Literal(&'token str),
    /// One argv word the corpus quoted.
    Quoted(&'token str),
}

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn git_edit(root: &Path, path: &str) -> TestResult<Output> {
    run_pre_tool_use(root, &edit_payload(root, path, Some("git-edit")))
}

fn ledger_listing(root: &Path) -> TestResult<Vec<PathBuf>> {
    let mut paths = fs::read_dir(root.join(".git/cargo-berth"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    paths.sort();
    Ok(paths)
}

#[test]
fn git_folder_enrolled() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let seed = run_berth(
        root,
        &["claim", "file:seed.rs", "--run", FIRST_RUN, "--json"],
    )?;
    require_success(&seed, "seed the journal")?;
    let journal = fs::read(root.join(JOURNAL_PATH))?;
    let listing = ledger_listing(root)?;
    let output = git_edit(root, ".git/info/exclude")?;
    assert_eq!(fs::read(root.join(JOURNAL_PATH))?, journal);
    assert_eq!(ledger_listing(root)?, listing);
    assert_hook_output(&output, 0, b"", b"")
}

#[test]
fn git_folder_unenrolled() -> TestResult {
    let repository = GIT_REPOSITORY.instantiate();
    let root = repository.path();
    let output = git_edit(root, ".git/info/exclude")?;
    assert!(!root.join(".git/cargo-berth").try_exists()?);
    assert_hook_output(&output, 0, b"", b"")
}

#[test]
fn git_folder_ledger() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    symlink(".git", root.join("metadata"))?;
    for path in [JOURNAL_PATH, "metadata/info/../cargo-berth/journal.ndjson"] {
        let refusal = format!(
            "cargo-berth refused the edit to {JOURNAL_PATH}. cargo-berth writes these files itself. Use cargo-berth commands.\n"
        );
        assert_hook_output(&git_edit(root, path)?, 2, b"", refusal.as_bytes())?;
    }
    Ok(())
}

#[test]
fn git_folder_sibling() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    assert_hook_output(
        &git_edit(repository.path(), ".git/cargo-berth-notes")?,
        0,
        b"",
        b"",
    )
}

#[test]
fn git_folder_inbound_link() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    symlink(".git/refs", root.join("alias"))?;
    assert_hook_output(&git_edit(root, "alias/../info/new-file")?, 0, b"", b"")
}

#[test]
fn git_folder_outbound_link() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    symlink("../README.md", root.join(".git/readme"))?;
    assert_hook_output(&git_edit(root, ".git/readme")?, 0, b"", b"")?;
    assert!(fs::read_to_string(root.join(JOURNAL_PATH))?.contains("README.md"));
    Ok(())
}

#[test]
fn git_folder_case() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let output = git_edit(root, ".GIT/info/exclude")?;
    if root.join(".GIT").is_dir() {
        assert_hook_output(&output, 0, b"", b"")
    } else {
        assert_refusal_states(
            &output,
            "invalid repository-relative reservation scope path",
            ".GIT",
        )
    }
}

#[test]
fn git_folder_linked_worktree() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let (_directory, linked) = add_worktree(&repository, "git-edit")?;
    assert_refusal_states(
        &git_edit(&linked, ".git")?,
        "invalid repository-relative reservation scope path: .git",
        "linked worktree file",
    )?;
    for path in [".git/worktrees/git-edit/HEAD", JOURNAL_PATH] {
        let mut payload = edit_payload(&linked, ".git", Some("git-edit"));
        payload["tool_input"]["file_path"] = serde_json::json!(repository.path().join(path));
        assert_hook_output(&run_pre_tool_use(&linked, &payload)?, 0, b"", b"")?;
    }
    Ok(())
}

#[test]
fn git_folder_nested() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    run_git(root, &["init", "--quiet", "vendor"])?;
    assert_hook_output(&git_edit(root, "vendor/.git/info/exclude")?, 0, b"", b"")
}

#[test]
fn silent_allow_emits_nothing() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let output = run_pre_tool_use(
        repository.path(),
        &edit_payload(repository.path(), "silent.rs", Some("silent-session")),
    )?;

    assert_hook_output(&output, 0, b"", b"")
}

#[test]
fn pre_tool_use_allows_a_held_claude_edit_while_the_mutation_lock_is_held() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let journal = read_journal(root);
    let mappings = fs::read(root.join(SESSION_MAPPING_PATH))?;
    let lock = File::options()
        .read(true)
        .write(true)
        .open(root.join(MUTATION_LOCK_PATH))?;
    lock.try_lock()?;
    let payload = edit_payload(root, "held.rs", Some(HELD_EDIT_SESSION));
    let signals = TempDir::new()?;
    let ready_path = signals.path().join("ready");
    let mut child = berth_command(BERTH_EXECUTABLE)
        .args(["hook", "pre-tool-use"])
        .current_dir(root)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove(SESSION_ENVIRONMENT)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .env(LOCK_CONTENTION_TOLERANCE_ENVIRONMENT, "50")
        .env(MUTATION_LOCK_READY_ENVIRONMENT, &ready_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or_else(|| failure("hook stdin"))?
        .write_all(&serde_json::to_vec(&payload)?)?;
    let output = child.wait_with_output()?;
    assert_hook_output(&output, 0, b"", b"")?;
    assert!(
        !ready_path.with_extension("acquisitions").try_exists()?,
        "the held edit attempted to acquire the mutation lock"
    );
    assert_eq!(read_journal(root), journal);
    assert_eq!(fs::read(root.join(SESSION_MAPPING_PATH))?, mappings);
    Ok(())
}

#[test]
fn pre_tool_use_under_an_unmapped_session_joins_the_only_active_reservation() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let claimed = run_berth_with_session(root, &["claim", "file:seed.rs", "--json"], "phase-15")?;
    require_success(&claimed, "the sole reservation")?;
    let reservation_id = claimed_reservation_id(&claimed)?;
    let before = read_journal(root);

    let output = run_pre_tool_use(
        root,
        &edit_payload(root, "next.rs", Some("fresh-edit-session")),
    )?;

    assert_hook_output(&output, 0, b"", b"")?;
    let events = read_journal(root);
    let appended = &events[before.len()..];
    assert_eq!(
        appended.len(),
        1,
        "the edit must reuse the sole reservation"
    );
    assert_eq!(appended[0]["op"], "widen");
    assert_eq!(appended[0]["reservation_id"], reservation_id);
    assert_eq!(
        appended[0]["added_scopes"],
        serde_json::json!([{"kind": "file", "path": "next.rs"}])
    );
    let mappings: Value = serde_json::from_slice(&fs::read(root.join(SESSION_MAPPING_PATH))?)?;
    assert_eq!(
        mappings["identities"]["fresh-edit-session"]["reservation_id"],
        reservation_id
    );
    Ok(())
}

#[test]
fn allow_with_notice_emits_the_engine_presentation_object() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    fs::create_dir(repository.path().join(SESSION_MAPPING_PATH))?;
    let output = run_pre_tool_use(
        repository.path(),
        &edit_payload(repository.path(), "degraded.rs", Some("degraded-session")),
    )?;

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stderr, [] as [u8; 0]);
    let notice: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(notice["systemMessage"], MAPPING_SUMMARY);
    let context = edit_context(&notice)?;
    assert!(context.starts_with(MAPPING_SUMMARY));
    assert!(context.contains(MAPPING_FAILURE));
    assert!(context.contains("Name the coordination run and reservation explicitly"));
    Ok(())
}

/// Claude reads `additionalContext`, but it does not get the reason of an "allow" decision.
#[test]
fn an_unread_holder_alert_reaches_the_agent_one_time() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let holder_directory = TempDir::new()?;
    let holder = holder_directory.path().join("two\nlines/unread-holder");
    add_named_worktree(&repository, "unread-holder", &holder)?;
    let claimed = run_berth(
        &holder,
        &["claim", "file:held.rs", "--run", FIRST_RUN, "--json"],
    )?;
    require_success(&claimed, "holder claim")?;
    require_success(
        &run_berth(repository.path(), &["board", "--json"])?,
        "board pass",
    )?;
    fs::write(
        repository.path().join(".git/worktrees/unread-holder/index"),
        "not an index",
    )?;
    let edit = |path: &str| {
        run_pre_tool_use(
            repository.path(),
            &edit_payload(repository.path(), path, Some("unread-holder-session")),
        )
    };

    let first = edit("first.rs")?;
    assert_eq!(first.status.code(), Some(0));
    let notice: Value = serde_json::from_slice(&first.stdout)?;
    let context = edit_context(&notice)?;
    let summary = format!(
        "cargo-berth could not read the work of the worktree {}",
        holder.canonicalize()?.display()
    );
    assert_eq!(notice["systemMessage"], summary.replace('\n', " "));
    assert!(context.starts_with(&summary), "{context}");
    assert!(
        context.contains("cargo-berth cannot read the work of the worktree")
            && context.contains("Send this alert to your showrunner."),
        "{context}"
    );

    let second = edit("second.rs")?;
    assert_eq!(second.status.code(), Some(0));
    assert_eq!(second.stdout, [] as [u8; 0]);

    let refused = edit("held.rs")?;
    assert_eq!(refused.status.code(), Some(2));
    let refusal = String::from_utf8(refused.stderr)?;
    assert!(
        refusal.contains("cargo-berth did not permit this change"),
        "{refusal}"
    );
    Ok(())
}

#[test]
fn blocked_edit_emits_the_engine_refusal() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let holder = run_berth(
        repository.path(),
        &["claim", "tree:src", "--run", FIRST_RUN, "--json"],
    )?;
    require_success(&holder, "holder claim")?;
    let holder_id = json_output(&holder)?["payload"]["data"]["reservation_id"]
        .as_str()
        .ok_or_else(|| failure("the holder claim should return a reservation id"))?
        .to_owned();
    dirty_source(repository.path(), "src/lib.rs")?;
    let (_requester_directory, requester_root) = add_worktree(&repository, "requester")?;
    let output = run_pre_tool_use(
        &requester_root,
        &edit_payload(&requester_root, "src/lib.rs", Some("blocked-session")),
    )?;

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let refusal = String::from_utf8(output.stderr)?;
    let refusal_detail = refusal
        .strip_prefix(
            "cargo-berth refused this edit because another reservation holds the requested paths.\n\n",
        )
        .ok_or_else(|| failure("blocking presentation should separate its summary and detail"))?;
    assert!(refusal_detail.ends_with('\n'));
    assert!(refusal_detail.contains(
        "Answers 1, 2 and 3 name every holder by repeating their flag once per holder, and one claim may mix answers 1 and 2, one flag per holder; answer 4 settles one named holder."
    ));
    assert!(refusal_detail.contains("cargo-berth claim --path '<path>' --before"));
    assert!(
        refusal_detail.contains("No approver is configured, so this session chooses the answer.")
    );
    // One line names the holder by id, branch and activity. Its shared scopes are the requested
    // scopes the line above names, so the holder line does not repeat them.
    let holder_line = refusal_detail
        .lines()
        .find(|line| line.starts_with(&format!("- Holder `{holder_id}` (`")))
        .ok_or_else(|| {
            failure(format!(
                "the refusal named no holder line: {refusal_detail}"
            ))
        })?;
    assert!(
        holder_line.contains("(`refs/heads/main`): active; last activity at ")
            && holder_line.ends_with('.')
            && !holder_line.contains("shares"),
        "{holder_line}"
    );
    assert!(!refusal_detail.contains("- coordination run id:"));
    Ok(())
}

#[test]
fn pre_tool_use_names_only_the_outstanding_phases_pending_path_after_a_sibling_merges() -> TestResult
{
    let repository = hook_evidence_templates::PENDING_SIBLING.instantiate();
    let hook_evidence_templates::PendingSibling {
        first_id,
        second_id,
    } = serde_json::from_slice(&fs::read(
        repository
            .path()
            .join(hook_evidence_templates::PENDING_SIBLING_STATE),
    )?)?;
    let requester_root = repository
        .path()
        .join(hook_evidence_templates::PENDING_SIBLING_REQUESTER);

    let refused = run_pre_tool_use(
        &requester_root,
        &edit_payload(&requester_root, "b.rs", Some("pending-phase-observer")),
    )?;

    assert_refused_for_scope(&refused, "file:b.rs", "outstanding phase's pending path")?;
    let refusal = String::from_utf8(refused.stderr)?;
    assert!(refusal.contains(&second_id), "{refusal}");
    assert!(!refusal.contains(&first_id), "{refusal}");
    assert!(!refusal.contains("file:a.rs"), "{refusal}");
    let board = run_berth(
        repository.path(),
        &["board", "--reservation", &second_id, "--json"],
    )?;
    require_success(&board, "pending phase board report")?;
    assert_eq!(
        json_output(&board)?["payload"]["data"]["lifecycle"]["status"],
        "outstanding"
    );
    let allowed = run_pre_tool_use(
        &requester_root,
        &edit_payload(&requester_root, "a.rs", Some("pending-phase-observer")),
    )?;
    require_success(&allowed, "integrated sibling's path is editable")?;
    Ok(())
}

/// A second run reaches the incumbent's paths as a writer, and the pre-edit hook refuses it.
///
/// The occupancy rule refuses this run a reservation of its own before any overlap is
/// evaluated, so the refusal is a coordination-identity rejection rather than the generic
/// overlap text. Recording an overlap answer would need a claim this same rule refuses, so
/// the remedy the refusal names is the one that works: release the incumbent, and the paths
/// become editable.
#[test]
fn a_second_coordination_run_is_refused_the_incumbents_paths() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let incumbent = run_berth(
        repository.path(),
        &["claim", "tree:src", "--run", FIRST_RUN, "--json"],
    )?;
    require_success(&incumbent, "incumbent claim")?;
    let incumbent_id = json_output(&incumbent)?["payload"]["data"]["reservation_id"]
        .as_str()
        .ok_or_else(|| failure("the incumbent claim should return a reservation id"))?
        .to_owned();
    let remedy = format!("cargo-berth release {incumbent_id} --json");

    let output = spawn_pre_tool_use_with_run(
        repository.path(),
        &edit_payload(repository.path(), "src/lib.rs", None),
        SECOND_RUN,
    )?;

    assert_engine_authored_refusal(
        &output,
        COORDINATION_IDENTITY_EDIT_SUMMARY,
        &remedy,
        "second coordination run pre-edit refusal",
    )?;
    let refusal = String::from_utf8(output.stderr)?;
    assert!(
        refusal.contains(WORKTREE_OCCUPANCY_REJECTION_KIND),
        "the refusal should name the rule that refused it: {refusal:?}"
    );
    assert!(
        !refusal.contains("--override"),
        "the refusal must not name a remedy this rule refuses first: {refusal:?}"
    );

    let released = run_berth(repository.path(), &["release", &incumbent_id, "--json"])?;
    fixtures::assert_integrated(&released);
    let permitted = spawn_pre_tool_use_with_run(
        repository.path(),
        &edit_payload(repository.path(), "src/lib.rs", None),
        SECOND_RUN,
    )?;

    require_success(&permitted, "the edit the named remedy should unblock")?;
    Ok(())
}

#[test]
fn linked_claim_and_first_edit_use_the_main_reservation_limit() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let main_file = root.join(CONFIGURATION_PATH);
    let low_limit = format!("trunk = \"{TRUNK_BRANCH}\"\nmaximum_reservations = 1\n");
    fs::write(&main_file, &low_limit)?;
    let (_directory, linked) = add_worktree(&repository, "linked")?;
    fs::write(
        main_file,
        format!("trunk = \"{TRUNK_BRANCH}\"\nmaximum_reservations = 4\n"),
    )?;
    assert_eq!(
        fs::read_to_string(linked.join(CONFIGURATION_PATH))?,
        low_limit
    );

    claim_path(root, "first.rs", "first")?;
    claim_path(root, "second.rs", "second")?;
    assert_eq!(journal_events(root, "claim").len(), 2);

    // A claim before the edit would give the edit a reservation to widen, without a limit check.
    let edit = run_pre_tool_use(&linked, &edit_payload(&linked, "third.rs", Some("third")))?;
    require_success(&edit, "first edit in the linked worktree")?;
    assert_only_new_claim(root, 2, "third.rs");
    claim_path(&linked, "fourth.rs", "fourth")?;
    assert_only_new_claim(root, 3, "fourth.rs");
    Ok(())
}

#[test]
fn a_rejected_request_states_the_engine_message() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    fs::write(
        repository.path().join(CONFIGURATION_PATH),
        "maximum_reservations = 0\n",
    )?;
    let output = run_pre_tool_use(
        repository.path(),
        &edit_payload(
            repository.path(),
            "unpresented.rs",
            Some("unpresented-session"),
        ),
    )?;

    let journal = repository.path().canonicalize()?.join(JOURNAL_PATH);
    assert_engine_authored_refusal(
        &output,
        RESERVATION_LIMIT_SUMMARY,
        &format!(
            "Cannot reserve paths during check. The journal at {} has reached the limit of 0 live reservations. Run `cargo-berth board --json` to inspect the reservations and their order.",
            journal.display()
        ),
        "reservation limit refusal",
    )
}

fn prepare_hook_writers(
    repository: &TempDir,
    writers: usize,
    paths_per_writer: usize,
) -> TestResult<Vec<(TempDir, PathBuf)>> {
    let mut worktrees = Vec::new();
    for index in 0..writers {
        let worktree = add_worktree(repository, &format!("parallel-hook-{index}"))?;
        begin_bash(&worktree.1, &format!("parallel-hook-session-{index}"))?;
        for path in 0..paths_per_writer {
            fs::write(
                worktree.1.join(format!("writer-{index}-{path}.rs")),
                "actual hook write\n",
            )?;
        }
        worktrees.push(worktree);
    }
    Ok(worktrees)
}

#[test]
fn hook_writers_and_reconciliation_use_a_bounded_number_of_lock_acquisitions() -> TestResult {
    const WRITERS: usize = 2;
    const PATHS_PER_WRITER: usize = 16;

    let repository = INITIALIZED_REPOSITORY.instantiate();
    let worktrees = prepare_hook_writers(&repository, WRITERS, PATHS_PER_WRITER)?;
    let holder = File::options()
        .read(true)
        .write(true)
        .open(repository.path().join(MUTATION_LOCK_PATH))?;
    holder.lock()?;
    let signals = TempDir::new()?;
    let ready = UdpSocket::bind("127.0.0.1:0")?;
    let ready_address = ready.local_addr()?.to_string();
    ready.set_read_timeout(Some(SCHEDULING_ALLOWANCE))?;
    let mut writers = Vec::new();
    for (index, (_, root)) in worktrees.iter().enumerate() {
        let payload = bash_payload(root, &format!("parallel-hook-session-{index}"));
        let mut child = berth_command(BERTH_EXECUTABLE)
            .args(["hook", "post-tool-use"])
            .current_dir(root)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove(SESSION_ENVIRONMENT)
            .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
            .env(
                MUTATION_LOCK_READY_ENVIRONMENT,
                signals.path().join(index.to_string()),
            )
            .env(MUTATION_LOCK_READY_SOCKET_ENVIRONMENT, &ready_address)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or_else(|| failure("hook stdin should be piped"))?
            .write_all(&serde_json::to_vec(&payload)?)?;
        writers.push(child);
    }
    let reconcile = berth_command(BERTH_EXECUTABLE)
        .args(["board", "--json"])
        .current_dir(repository.path())
        .env_remove("CARGO_BERTH_RUN")
        .env_remove(SESSION_ENVIRONMENT)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .env(
            MUTATION_LOCK_READY_ENVIRONMENT,
            signals.path().join("reconcile"),
        )
        .env(MUTATION_LOCK_READY_SOCKET_ENVIRONMENT, &ready_address)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Receive one notification per process while the same ledger lock is still held.
    // This timeout is a deadlock watchdog, never a performance assertion.
    let queued = (0..=WRITERS).try_for_each(|_| ready.recv(&mut [0; 6]).map(|_| ()));
    let all_queued = (0..WRITERS).all(|index| signals.path().join(index.to_string()).is_file())
        && signals.path().join("reconcile").is_file();
    holder.unlock()?;
    let mut writer_answers = Vec::new();
    for writer in writers {
        let output = writer.wait_with_output()?;
        require_success(&output, "concurrent hook writer")?;
        writer_answers.push(String::from_utf8(output.stdout)?);
    }
    let output = reconcile.wait_with_output()?;
    require_success(&output, "concurrent reconciliation")?;
    queued?;
    assert!(
        all_queued,
        "every hook and reconciliation must enter the same held ledger queue"
    );
    let events = read_journal(repository.path());
    for index in 0..WRITERS {
        assert_hook_writer_acquisitions_are_bounded(signals.path(), index)?;
        for path in 0..PATHS_PER_WRITER {
            let path = format!("writer-{index}-{path}.rs");
            assert!(
                events.iter().any(|event| event["op"] == "claim"
                    && event["scopes"]
                        .as_array()
                        .is_some_and(|scopes| scopes.iter().any(|scope| scope["path"] == path))),
                "hook writer {index} must acquire its actual changed path; answers: {writer_answers:?}"
            );
        }
    }
    Ok(())
}

/// Marker sweeping, reconciliation and the batched claim each prepare one mutation. Each may
/// acquire at most nine times: eight optimistic attempts and one serialized fallback.
/// Sixteen changed paths must share these batches instead of building a per-path queue.
fn assert_hook_writer_acquisitions_are_bounded(signals: &Path, index: usize) -> TestResult {
    const MAXIMUM_ACQUISITIONS_PER_HOOK: usize = 3 * 9;
    let acquisitions = fs::read_to_string(
        signals
            .join(index.to_string())
            .with_extension("acquisitions"),
    )?;
    let count = acquisitions.lines().count();
    assert!(
        count > 0,
        "writer {index} must report its lock acquisitions"
    );
    assert!(
        count <= MAXIMUM_ACQUISITIONS_PER_HOOK,
        "writer {index} attempted to acquire the ledger lock {count} times; at most {MAXIMUM_ACQUISITIONS_PER_HOOK} are needed for three mutation batches"
    );
    Ok(())
}

#[test]
fn a_contended_ledger_states_the_engine_message() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let competing_lock = hold_mutation_lock(repository.path())?;
    let output = run_contended_hook(
        repository.path(),
        "pre-tool-use",
        &edit_payload(repository.path(), "contended.rs", Some("contended-session")),
    )?;
    drop(competing_lock);

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let lock = repository.path().canonicalize()?.join(MUTATION_LOCK_PATH);
    assert_eq!(
        String::from_utf8(output.stderr)?,
        format!(
            "{LOCK_CONTENTION_SUMMARY}\n\nTimed out waiting for the ledger lock at {}. Another cargo-berth operation is still running. Please wait for it to finish, then retry. After the lock clears, run `cargo-berth board --json` to check the ledger.\n",
            lock.display()
        )
    );
    Ok(())
}

#[test]
fn pre_tool_use_reports_reconcile_contention_as_busy_without_naming_a_holder() -> TestResult {
    const TOLERANCE: Duration = Duration::from_millis(5);

    let repository = BUSY_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let foreign_id = fs::read_to_string(root.join(BUSY_EDIT_FOREIGN_ID_PATH))?;
    let journal = read_journal(root);
    let mappings = fs::read(root.join(SESSION_MAPPING_PATH))?;
    let lock = File::options()
        .read(true)
        .write(true)
        .open(root.join(MUTATION_LOCK_PATH))?;
    lock.try_lock()?;
    let signals = TempDir::new()?;
    let check_ready = signals.path().join("check");
    let hook_ready = signals.path().join("hook");
    let checked_child = TestProcessGroup::spawn(
        berth_command(BERTH_EXECUTABLE)
            .args(["check", "file:unheld.rs", "--json"])
            .current_dir(root)
            .env_remove("CARGO_BERTH_RUN")
            .env(SESSION_ENVIRONMENT, BUSY_EDIT_SESSION)
            .env(
                LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
                TOLERANCE.as_millis().to_string(),
            )
            .env(MUTATION_LOCK_READY_ENVIRONMENT, &check_ready)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    let payload = edit_payload(root, "unheld.rs", Some(BUSY_EDIT_SESSION));
    let mut child = TestProcessGroup::spawn(
        berth_command(BERTH_EXECUTABLE)
            .args(["hook", "pre-tool-use"])
            .current_dir(root)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove(SESSION_ENVIRONMENT)
            .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
            .env(
                LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
                TOLERANCE.as_millis().to_string(),
            )
            .env(MUTATION_LOCK_READY_ENVIRONMENT, &hook_ready)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    child
        .child_mut()
        .stdin
        .take()
        .ok_or_else(|| failure("hook stdin"))?
        .write_all(&serde_json::to_vec(&payload)?)?;
    let checked = checked_child.wait_with_output()?;
    let envelope = json_output(&checked)?;
    assert_eq!(checked.status.code(), Some(6), "{envelope}");
    assert_eq!(envelope["status"], "contention");
    assert_eq!(envelope["blocked_by"], serde_json::json!([]));
    assert_eq!(envelope["reservations"], serde_json::json!([]));
    let output = child.wait_with_output()?;
    let expected_wait = format!("{TOLERANCE:?}\n");
    assert_eq!(
        fs::read_to_string(check_ready)?,
        expected_wait,
        "check wait"
    );
    assert_eq!(fs::read_to_string(hook_ready)?, expected_wait, "hook wait");
    assert_engine_authored_refusal(
        &output,
        LOCK_CONTENTION_SUMMARY,
        required_string(&envelope, "/message", "busy check")?,
        "reconciliation contention refusal",
    )?;
    let diagnostic = String::from_utf8(output.stderr)?;
    assert!(!diagnostic.contains(&foreign_id), "{diagnostic}");
    assert!(!diagnostic.contains("Holder"), "{diagnostic}");
    assert!(!diagnostic.contains("overlap"), "{diagnostic}");
    assert_eq!(read_journal(root), journal);
    assert_eq!(fs::read(root.join(SESSION_MAPPING_PATH))?, mappings);
    Ok(())
}

#[test]
fn fail_open_notices_state_their_sentence_once() -> TestResult {
    let replay_repository = typed_replay_failure_repository()?;
    let replay = run_pre_tool_use(
        replay_repository.path(),
        &edit_payload(
            replay_repository.path(),
            "replay.rs",
            Some("replay-sentence-session"),
        ),
    )?;
    assert_fail_open_sentence_stated_once(&replay, "replay failure fail-open notice")?;

    let unreadable_repository = unreadable_ledger_repository()?;
    let unreadable = run_pre_tool_use(
        unreadable_repository.path(),
        &edit_payload(
            unreadable_repository.path(),
            "unreadable.rs",
            Some("unreadable-sentence-session"),
        ),
    )?;
    assert_fail_open_sentence_stated_once(&unreadable, "unreadable ledger fail-open notice")
}

#[test]
fn a_payload_without_session_identity_ignores_the_ambient_variable() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let older = run_berth_with_session(
        repository.path(),
        &["claim", "tree:shared", "--json"],
        AMBIENT_SESSION,
    )?;
    require_success(&older, "older ambient-session candidate")?;
    let newer = run_berth_with_session(
        repository.path(),
        &["claim", "file:shared/child.rs", "--json"],
        AMBIENT_SESSION,
    )?;
    require_success(&newer, "newer ambient-session candidate")?;

    let output = spawn_pre_tool_use(
        repository.path(),
        &edit_payload(repository.path(), "shared/child.rs", None),
        &AmbientHarnessSession::Present(AMBIENT_SESSION),
    )?;

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let refusal = String::from_utf8(output.stderr)?;
    assert!(
        refusal.contains("could not select one active reservation for this edit"),
        "a payload naming no harness session adopted the ambient one: {refusal}"
    );
    Ok(())
}

/// A `cargo-berth claim` a Claude Code session runs directly binds to that session.
///
/// The Bash tool sets `CLAUDE_CODE_SESSION_ID` and not `CARGO_BERTH_SESSION_ID`, so the
/// claim maps under the id the pre-edit hook reads from its payload's `session_id`.
/// Without that mapping, two active reservations in one run leave the hook no single
/// reservation to select, and it refuses the edit the claim was made for.
#[test]
fn a_claim_under_only_the_claude_code_session_binds_that_session() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let unmapped = run_berth(repository.path(), &["claim", "tree:shared", "--json"])?;
    require_success(&unmapped, "reservation claimed under no harness session")?;
    let claimed = run_berth_with_claude_code_session(
        repository.path(),
        &["claim", "file:shared/child.rs", "--json"],
        CLAUDE_CODE_SESSION,
    )?;
    require_success(&claimed, "claim under only the Claude Code session")?;

    let output = run_pre_tool_use(
        repository.path(),
        &edit_payload(
            repository.path(),
            "shared/child.rs",
            Some(CLAUDE_CODE_SESSION),
        ),
    )?;

    require_success(
        &output,
        "the edit the Claude Code session's claim was made for",
    )
}

/// The Claude Code session can select a reservation with the printed check command.
#[test]
fn a_pre_edit_ambiguity_prints_a_plain_command_its_claude_code_session_runs() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let older = run_berth_with_claude_code_session(
        repository.path(),
        &["claim", "tree:shared", "--json"],
        CLAUDE_CODE_SESSION,
    )?;
    require_success(&older, "older first-touch candidate")?;
    let newer = run_berth_with_claude_code_session(
        repository.path(),
        &["claim", "file:shared/child.rs", "--json"],
        CLAUDE_CODE_SESSION,
    )?;
    require_success(&newer, "newer first-touch candidate")?;
    fs::remove_file(repository.path().join(SESSION_MAPPING_PATH))?;
    let payload = edit_payload(
        repository.path(),
        "shared/child.rs",
        Some(CLAUDE_CODE_SESSION),
    );

    let refused = run_pre_tool_use(repository.path(), &payload)?;
    assert_eq!(refused.status.code(), Some(2));
    let refusal = String::from_utf8(refused.stderr)?;
    let printed_command = refusal
        .split("To select a candidate for this edit, run `")
        .nth(1)
        .and_then(|rest| rest.split('`').next())
        .ok_or_else(|| {
            failure(format!(
                "the refusal printed no recovery command: {refusal}"
            ))
        })?;
    assert_eq!(printed_command, PLAIN_AMBIGUITY_RECOVERY_COMMAND);

    let older_id = claimed_reservation_id(&older)?;
    let selected = run_berth_with_claude_code_session(
        repository.path(),
        &[
            "check",
            "--reservation",
            &older_id,
            "file:shared/child.rs",
            "--json",
        ],
        CLAUDE_CODE_SESSION,
    )?;
    require_success(&selected, "the printed recovery command")?;

    let allowed = run_pre_tool_use(repository.path(), &payload)?;
    require_success(
        &allowed,
        "the edit once the recovery command selected a reservation",
    )
}

/// A `--defer` claim a Claude Code session runs directly authorizes its edit.
///
/// The session's pre-edit hook has already first-touched two files into one reservation
/// when another session's reservation refuses it a third. The session answers with a
/// `--defer` claim under only `CLAUDE_CODE_SESSION_ID`, and that one claim appends an
/// `answer` record that acquires no reservation. The hook then widens the first-touch
/// reservation under the worktree's recorded answer instead of refusing the same edit
/// again. The files the first-touch reservation holds must stay editable after the claim.
#[test]
fn a_defer_claim_under_the_claude_code_session_authorizes_its_edit() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let holder = run_berth_with_session(
        repository.path(),
        &["claim", "file:shared.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&holder, "the other session's claim")?;
    let holder_id = claimed_reservation_id(&holder)?;
    dirty_source(repository.path(), "shared.rs")?;
    let (_requester_directory, requester_root) = add_worktree(&repository, "deferring-requester")?;
    for first_touched in ["first.rs", "second.rs"] {
        let touched = run_pre_tool_use(
            &requester_root,
            &edit_payload(&requester_root, first_touched, Some(DEFERRING_SESSION)),
        )?;
        require_success(&touched, "the session's first-touch edit")?;
    }
    let mapping: Value =
        serde_json::from_slice(&fs::read(repository.path().join(SESSION_MAPPING_PATH))?)?;
    required_string(
        &mapping,
        &format!("/identities/{DEFERRING_SESSION}/reservation_id"),
        "the mapping of the session's first-touch reservation",
    )?;
    let refused = run_pre_tool_use(
        &requester_root,
        &edit_payload(&requester_root, "shared.rs", Some(DEFERRING_SESSION)),
    )?;
    assert_refused_for_scope(&refused, "file:shared.rs", "the edit the holder refuses")?;

    let deferred = defer_claim_with_claude_code_session(
        &requester_root,
        "shared.rs",
        &holder_id,
        DEFERRING_SESSION,
    )?;
    require_success(&deferred, "the defer claim")?;

    for edited in ["shared.rs", "first.rs", "second.rs"] {
        let output = run_pre_tool_use(
            &requester_root,
            &edit_payload(&requester_root, edited, Some(DEFERRING_SESSION)),
        )?;
        require_success(
            &output,
            &format!("the session's edit to {edited} after its defer claim"),
        )?;
    }
    Ok(())
}

/// A `--defer` answer keeps authorizing its file after the holder widens elsewhere.
///
/// The session's first action is the `--defer` claim, which acquires no reservation and
/// publishes no session mapping, so the hook cannot identify the session's run: the answer
/// still binds the worktree, so the session's edit of the shared file passes.
/// The holder dirties a second file after the answer, and the reconcile each edit check runs
/// records the holder's wider merge extent. The answer names the shared file, not the holder's
/// whole extent, so the session's edit of that file still passes, while the holder's new file
/// is shared work the answer never covered and the hook refuses it.
#[test]
fn a_defer_claim_keeps_its_edit_after_the_holder_dirties_another_file() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let holder = run_berth_with_session(
        repository.path(),
        &["claim", "file:shared.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&holder, "the other session's claim")?;
    let holder_id = claimed_reservation_id(&holder)?;
    dirty_source(repository.path(), "shared.rs")?;
    let (_requester_directory, requester_root) = add_worktree(&repository, "deferring-requester")?;
    let deferred = defer_claim_with_claude_code_session(
        &requester_root,
        "shared.rs",
        &holder_id,
        DEFERRING_SESSION,
    )?;
    require_success(&deferred, "the defer claim")?;

    dirty_source(repository.path(), "widened.rs")?;

    let shared = run_pre_tool_use(
        &requester_root,
        &edit_payload(&requester_root, "shared.rs", Some(DEFERRING_SESSION)),
    )?;
    require_success(
        &shared,
        "the session's edit to the shared file after the holder dirtied another file",
    )?;
    let widened = run_pre_tool_use(
        &requester_root,
        &edit_payload(&requester_root, "widened.rs", Some(DEFERRING_SESSION)),
    )?;
    assert_refused_for_scope(
        &widened,
        "file:widened.rs",
        "the edit to the file the holder dirtied after the answer",
    )
}

enum NormalizedEdit {
    Held(&'static str),
    Outside,
    Unresolvable,
}

const NORMALIZED_EDITS: [(&str, &str, &str, NormalizedEdit); 10] = [
    (
        "",
        "real-alias/held.rs",
        "symlink-session",
        NormalizedEdit::Held("file:real/held.rs"),
    ),
    (
        "",
        "linked/held.rs",
        "escape-session",
        NormalizedEdit::Held("file:linked/held.rs"),
    ),
    (
        "",
        "real/../held.rs",
        "real-parent-session",
        NormalizedEdit::Held("file:held.rs"),
    ),
    (
        "",
        "alias/../held.rs",
        "escaping-parent-session",
        NormalizedEdit::Outside,
    ),
    (
        "",
        "absent/../held.rs",
        "absent-parent-session",
        NormalizedEdit::Unresolvable,
    ),
    (
        "sub",
        "held.rs",
        "nested-plain-session",
        NormalizedEdit::Held("file:sub/held.rs"),
    ),
    (
        "sub",
        "alias/held.rs",
        "nested-symlink-session",
        NormalizedEdit::Held("file:sub/alias/held.rs"),
    ),
    (
        "sub",
        "alias/../held.rs",
        "nested-parent-session",
        NormalizedEdit::Outside,
    ),
    (
        "",
        "src/./../src/held.rs",
        "traversed-session",
        NormalizedEdit::Held("file:src/held.rs"),
    ),
    (
        "",
        "absent/deep/held.rs",
        "partly-existing-session",
        NormalizedEdit::Held("file:absent/deep/held.rs"),
    ),
];

#[test]
fn path_normalization_preserves_scope_and_filesystem_parent_semantics() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let paths = [
        "real/held.rs",
        "linked/held.rs",
        "held.rs",
        "sub/held.rs",
        "sub/alias/held.rs",
        "src/held.rs",
        "absent/deep/held.rs",
    ];
    let scopes = paths.map(|path| format!("file:{path}"));
    let mut arguments = vec!["claim", "--run", FIRST_RUN, "--json"];
    arguments.extend(scopes.iter().map(String::as_str));
    let holder = run_berth(repository.path(), &arguments)?;
    require_success(&holder, "path normalization holder")?;
    for path in paths {
        dirty_source(repository.path(), path)?;
    }
    let (_requester_directory, requester_root) =
        add_worktree(&repository, "normalization-requester")?;
    for directory in ["real", "sub", "src"] {
        fs::create_dir(requester_root.join(directory))?;
    }
    let outside = TempDir::new()?;
    let escaped_child = outside.path().join("nested");
    fs::create_dir(&escaped_child)?;
    std::os::unix::fs::symlink("real", requester_root.join("real-alias"))?;
    std::os::unix::fs::symlink(outside.path(), requester_root.join("linked"))?;
    std::os::unix::fs::symlink(&escaped_child, requester_root.join("alias"))?;
    std::os::unix::fs::symlink(&escaped_child, requester_root.join("sub/alias"))?;

    for (directory, path, session, outcome) in NORMALIZED_EDITS {
        let working_directory = requester_root.join(directory);
        let output = run_pre_tool_use(
            &working_directory,
            &edit_payload(&working_directory, path, Some(session)),
        )?;
        assert_no_parent_component_was_claimed(&output)?;
        match outcome {
            NormalizedEdit::Held(scope) => assert_refused_for_scope(&output, scope, session)?,
            NormalizedEdit::Outside => {
                assert_no_scope_was_claimed(&output, "file:held.rs", session)?;
                assert_hook_output(&output, 0, b"", b"")?;
            },
            NormalizedEdit::Unresolvable => assert_refusal_states(
                &output,
                &format!(
                    "cannot find an existing ancestor of edit target {:?}: {}",
                    working_directory.join(path).as_os_str(),
                    IoError::from_raw_os_error(libc::ENOENT),
                ),
                session,
            )?,
        }
    }
    let outside_edit = run_pre_tool_use(
        &requester_root,
        &serde_json::json!({
            "tool_name": "Edit", "cwd": requester_root,
            "tool_input": {"file_path": outside.path().join("outside.rs")},
            "session_id": "outside-session",
        }),
    )?;
    assert_hook_output(&outside_edit, 0, b"", b"")
}

#[test]
fn pre_tool_use_names_the_edit_when_the_process_directory_disappears() -> TestResult {
    let directory = TempDir::new()?;
    let removed = directory.path().join("removed");
    fs::create_dir(&removed)?;
    let edit = directory.path().join("target.rs");
    let payload = serde_json::json!({
        "tool_name": "Edit",
        "tool_input": {"file_path": edit},
        "session_id": "missing-directory-session",
    });
    let child = TestProcessGroup::spawn(
        berth_command("sh")
            .args([
                "-c",
                r#"rmdir "$2" && exec "$1" hook pre-tool-use"#,
                "sh",
                BERTH_EXECUTABLE,
            ])
            .arg(&removed)
            .current_dir(&removed)
            .env_remove("CARGO_BERTH_BYPASS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    let output = child.output_with_input(&serde_json::to_vec(&payload)?)?;

    assert_refusal_states(
        &output,
        &format!(
            "cannot read the hook process working directory for {:?}: {}",
            edit.as_os_str(),
            IoError::from_raw_os_error(libc::ENOENT),
        ),
        "a removed process directory",
    )
}

#[test]
fn refusal_recovery_a_relative_edit_target_is_refused_for_not_being_absolute() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let output = run_pre_tool_use(
        repository.path(),
        &serde_json::json!({
            "tool_name": "Edit",
            "cwd": repository.path(),
            "tool_input": {"file_path": "relative/target.rs"},
            "session_id": "relative-session",
        }),
    )?;

    assert_eq!(
        String::from_utf8(output.stderr.clone())?,
        "cargo-berth refused this edit hook request: the edit target \"relative/target.rs\" must be an absolute path. Correct the hook request. Run `cargo-berth hook pre-tool-use` with the corrected JSON on standard input.\n"
    );
    assert_refusal_states(
        &output,
        "the edit target \"relative/target.rs\" must be an absolute path",
        "a relative edit target",
    )
}

#[test]
fn replay_failure_emits_a_fail_open_object() -> TestResult {
    let repository = typed_replay_failure_repository()?;
    let output = run_pre_tool_use(
        repository.path(),
        &edit_payload(repository.path(), "replay.rs", Some("replay-session")),
    )?;

    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stderr, [] as [u8; 0]);
    let notice: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        notice["systemMessage"],
        "cargo-berth could not establish edit safety."
    );
    let context = edit_context(&notice)?;
    let corpus_detail = corpus_expected_permission_reason(
        "test_typed_replay_failure_routes_without_message_in_every_consumer",
    )?;
    let journal = replay_journal(&repository)?;
    assert!(context.contains(&corpus_detail.replace(&journal.frozen, &journal.observed)));
    Ok(())
}

#[test]
fn coordination_identity_rejection_emits_its_recovery() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    pre_tool_use_foreign_session_recovery(&repository)
}

/// An edit without a session beside a claimed run, stopped at its first commit read. The id names
/// the claim.
fn pause_an_edit_beside_a_marker(root: &Path) -> TestResult<(String, PausedHookCall)> {
    let marker_seed = run_berth(
        root,
        &["claim", "file:marker-seed.rs", "--run", FIRST_RUN, "--json"],
    )?;
    require_success(&marker_seed, "marker seed claim")?;
    let marker_seed_envelope = json_output(&marker_seed)?;
    let marker_seed_id = required_string(
        &marker_seed_envelope,
        "/payload/data/reservation_id",
        "marker seed claim",
    )?;
    let payload = corpus_edit_payload(STALE_MARKER_RECOVERY_ENTRY, root, "marker-race.rs", None)?;
    let paused =
        PausedHookCall::spawn(root, &payload, "pre-tool-use", "cat-file")?.wait_until_paused()?;
    Ok((marker_seed_id.to_owned(), paused))
}

#[test]
fn stale_marker_recovery_preserves_the_frozen_corpus_text() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let (marker_seed_id, paused) = pause_an_edit_beside_a_marker(repository.path())?;
    let released = run_berth(repository.path(), &["release", &marker_seed_id, "--json"])?;
    fixtures::assert_integrated(&released);
    let output = paused.continue_and_wait()?;

    let repository_root = fs::canonicalize(repository.path())?;
    assert_pre_edit_corpus_recovery(
        &output,
        STALE_MARKER_RECOVERY_ENTRY,
        &[(REPOSITORY_FIXTURE_ROOT, &repository_root)],
    )?;
    Ok(())
}

#[test]
fn stale_session_recovery_preserves_the_frozen_corpus_text() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let session_id = "stale-hook-session";
    create_stale_session_mapping(&repository, session_id)?;
    let output = run_pre_tool_use(
        repository.path(),
        &edit_payload(repository.path(), "new.rs", Some(session_id)),
    )?;

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let refusal = String::from_utf8(output.stderr.clone())?;
    assert!(refusal.contains(STALE_SESSION_REJECTION_KIND));
    assert!(refusal.contains("identity"));
    assert!(refusal.contains("clear-session"));
    assert!(refusal.contains("Clear the mapping only for finished or abandoned work."));
    assert!(refusal.contains("In the same session, run"));
    assert!(!refusal.contains(SESSION_ENVIRONMENT));
    assert!(
        refusal.starts_with(COORDINATION_IDENTITY_EDIT_SUMMARY),
        "a refused edit should announce itself as a refused edit: {refusal}"
    );
    assert!(
        !refusal.contains("drift"),
        "a refused edit should not reach the user as a drift rejection: {refusal}"
    );
    let repository_root = fs::canonicalize(repository.path())?;
    assert_pre_edit_corpus_recovery(
        &output,
        STALE_SESSION_RECOVERY_ENTRY,
        &[(REPOSITORY_FIXTURE_ROOT, &repository_root)],
    )?;
    let cleared = run_berth_with_session(
        repository.path(),
        &["identity", "clear-session", "--json"],
        session_id,
    )?;
    require_success(&cleared, "clear the stale session")
}

fn pre_tool_use_foreign_session_recovery(repository: &TempDir) -> TestResult {
    let session_id = "covered-mismatch-session";
    fs::write(repository.path().join("source file.rs"), "")?;
    let holder = run_berth_with_session(
        repository.path(),
        &[
            "claim",
            "file:source file.rs",
            "--run",
            SECOND_RUN,
            "--json",
        ],
        session_id,
    )?;
    require_success(&holder, "session mismatch holder")?;
    let (_issuing_directory, issuing_root) = add_worktree(repository, "issuing")?;
    let output = run_pre_tool_use(
        &issuing_root,
        &corpus_edit_payload(
            TWO_ACTION_RECOVERY_ENTRY,
            &issuing_root,
            "source file.rs",
            Some(session_id),
        )?,
    )?;
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let refusal = String::from_utf8(output.stderr)?;
    assert!(refusal.contains("session_worktree_mismatch"), "{refusal}");
    let holding_root = fs::canonicalize(repository.path())?;
    let rerun = format!(
        "To continue the mapped work, run `cd {} && cargo-berth check --json --path 'file:source file.rs'`.",
        shell_quote(&holding_root.to_string_lossy())
    );
    assert!(refusal.contains(&rerun), "{refusal}");
    assert!(
        refusal.contains(&format!(
            "--phase <work id> --repo {}`.",
            shell_quote(&issuing_root.canonicalize()?.to_string_lossy())
        )),
        "{refusal}"
    );
    assert!(!refusal.contains(SESSION_ENVIRONMENT), "{refusal}");
    assert!(!refusal.contains("clear-session"), "{refusal}");
    Ok(())
}

#[test]
fn edit_check_uses_the_supplied_work_name() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let home = repository.path();
    let name = "director.team.2026-12-14.12:13:07";
    let claim = run_berth_with_session(home, &["claim", "file:home.rs", "--json"], name)?;
    require_success(&claim, "claim under the stored work name")?;
    let reservation = claimed_reservation_id(&claim)?;
    let (_lane_directory, lane) = add_worktree(&repository, "other-work")?;
    let other = run_berth_with_session(&lane, &["claim", "file:other.rs", "--json"], "director")?;
    require_success(&other, "claim under the harness session")?;

    let before = read_journal(home);
    let refused = run_pre_tool_use(home, &edit_payload(home, "next.rs", Some("director")))?;
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(read_journal(home).len(), before.len());

    let checked =
        run_berth_with_session(home, &["check", "--path", "file:next.rs", "--json"], name)?;
    require_success(&checked, "edit check under the stored work name")?;
    assert_one_widen_under(home, before.len(), &reservation, name);
    Ok(())
}

/// Exactly one widen follows `first_new_event`, on `reservation_id` under `session_id`.
fn assert_one_widen_under(
    root: &Path,
    first_new_event: usize,
    reservation_id: &str,
    session_id: &str,
) {
    let events = read_journal(root);
    let widened = events[first_new_event..]
        .iter()
        .filter(|event| event["op"] == "widen")
        .collect::<Vec<_>>();
    assert_eq!(widened.len(), 1, "{widened:?}");
    assert_eq!(widened[0]["reservation_id"], reservation_id);
    assert_eq!(widened[0]["resolved_session"]["session_id"], session_id);
}

#[test]
fn init_from_a_linked_worktree_writes_the_main_root_configuration() -> TestResult {
    let repository = GIT_REPOSITORY.instantiate();
    let (_invoking_directory, invoking_root) =
        add_worktree_without_configuration(&repository, "initializing-worktree")?;

    let initialized = run_berth(&invoking_root, &["init", "--json"])?;
    require_success(&initialized, "init from linked worktree")?;
    assert!(repository.path().join(CONFIGURATION_PATH).is_file());
    assert!(!invoking_root.join(CONFIGURATION_PATH).exists());

    let holder = run_berth(
        &invoking_root,
        &["claim", "tree:src", "--run", FIRST_RUN, "--json"],
    )?;
    require_success(&holder, "linked worktree holder claim")?;
    dirty_source(&invoking_root, "src/lib.rs")?;
    let (_sibling_directory, sibling_root) =
        add_worktree_without_configuration(&repository, "initialization-sibling")?;
    assert!(!sibling_root.join(CONFIGURATION_PATH).exists());
    let output = run_pre_tool_use(
        &sibling_root,
        &edit_payload(
            &sibling_root,
            "src/lib.rs",
            Some("initialization-sibling-session"),
        ),
    )?;

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let refusal = String::from_utf8(output.stderr)?;
    assert!(
        refusal.starts_with(
            "cargo-berth refused this edit because another reservation holds the requested paths."
        ),
        "the sibling should coordinate through the main-root configuration: {refusal}"
    );
    Ok(())
}

#[test]
fn init_carries_a_linked_configuration_policy_to_the_main_root() -> TestResult {
    let repository = GIT_REPOSITORY.instantiate();
    run_git(repository.path(), &["branch", "integration"])?;
    let linked_policy = "# Linked-worktree policy\ntrunk = \"integration\"\ngate_mode = \"enforce\"\nmaximum_reservations = 7\nmaximum_ordering_edges = 13\n";
    let main_configuration_path = repository.path().join(CONFIGURATION_PATH);
    fs::create_dir_all(repository.path().join(".claude/config"))?;
    fs::write(&main_configuration_path, linked_policy)?;
    let (_invoking_directory, invoking_root) = add_worktree(&repository, "policy-worktree")?;
    fs::remove_file(&main_configuration_path)?;

    let initialized = run_berth(&invoking_root, &["init", "--json"])?;
    require_success(&initialized, "init with linked-only policy")?;

    let main_policy = fs::read_to_string(&main_configuration_path)?;
    for (key, expected) in [
        ("trunk", "\"integration\""),
        ("gate_mode", "\"enforce\""),
        ("maximum_reservations", "7"),
        ("maximum_ordering_edges", "13"),
    ] {
        let carried_value = main_policy.lines().find_map(|line| {
            let (candidate, value) = line.split_once('=')?;
            (candidate.trim() == key).then(|| value.trim())
        });
        assert_eq!(
            carried_value,
            Some(expected),
            "carry linked policy key {key}"
        );
    }
    assert_eq!(
        fs::read_to_string(invoking_root.join(CONFIGURATION_PATH))?,
        linked_policy
    );
    Ok(())
}

#[test]
fn init_keeps_a_present_main_root_configuration() -> TestResult {
    let repository = GIT_REPOSITORY.instantiate();
    let main_policy = "# Keep this repository policy and its formatting.\ntrunk = \"main\"\ngate_mode = \"observe\"\nmaximum_reservations = 9\nmaximum_ordering_edges = 17\n";
    let main_configuration_path = repository.path().join(CONFIGURATION_PATH);
    fs::create_dir_all(repository.path().join(".claude/config"))?;
    fs::write(&main_configuration_path, main_policy)?;
    let (_invoking_directory, invoking_root) =
        add_worktree(&repository, "existing-policy-worktree")?;
    run_git(repository.path(), &["branch", "integration"])?;
    let linked_policy = "trunk = \"integration\"\ngate_mode = \"enforce\"\nmaximum_reservations = 7\nmaximum_ordering_edges = 13\n";
    fs::write(invoking_root.join(CONFIGURATION_PATH), linked_policy)?;

    let initialized = run_berth(&invoking_root, &["init", "--json"])?;
    require_success(&initialized, "init with existing main-root policy")?;

    assert_eq!(fs::read_to_string(main_configuration_path)?, main_policy);
    assert_eq!(
        fs::read_to_string(invoking_root.join(CONFIGURATION_PATH))?,
        linked_policy
    );
    Ok(())
}

/// A worktree added after `init` carries no configuration file, and used to answer exit 0
/// with nothing said, so its edits were uncoordinated without a word about it. It reads
/// the main worktree's configuration now and refuses like any other requester.
#[test]
fn a_worktree_added_after_init_coordinates_without_its_own_configuration() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let holder = run_berth(
        repository.path(),
        &["claim", "tree:src", "--run", FIRST_RUN, "--json"],
    )?;
    require_success(&holder, "holder claim")?;
    dirty_source(repository.path(), "src/lib.rs")?;
    let (_requester_directory, requester_root) =
        add_worktree_without_configuration(&repository, "uncopied-requester")?;
    let output = run_pre_tool_use(
        &requester_root,
        &edit_payload(&requester_root, "src/lib.rs", Some("uncopied-session")),
    )?;

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let refusal = String::from_utf8(output.stderr)?;
    assert!(
        refusal.starts_with(
            "cargo-berth refused this edit because another reservation holds the requested paths."
        ),
        "the uncopied worktree should be refused like any other requester: {refusal}"
    );
    Ok(())
}

#[test]
fn unconfigured_no_facts_allows_silently() -> TestResult {
    let repository = GIT_REPOSITORY.instantiate();
    let output = run_pre_tool_use(
        repository.path(),
        &edit_payload(
            repository.path(),
            "unconfigured.rs",
            Some("no-facts-session"),
        ),
    )?;

    assert_hook_output(&output, 0, b"", b"")
}

/// A directory under no git worktree is not a ledger this tool read and failed.
///
/// A harness runs `hook post-tool-use` after every Bash call, wherever the session
/// happens to be sitting. Stating a repair notice for a directory cargo-berth does not
/// govern repeats it once per tool call for a repair nobody can make, which is the same
/// reason an unconfigured repository stays silent. The failure is still stated to
/// someone who ran a verb and asked, so both halves are pinned here together.
#[test]
fn a_tool_call_outside_any_repository_states_nothing_to_the_hook() -> TestResult {
    let outside = TempDir::new()?;
    let ceiling = outside
        .path()
        .parent()
        .ok_or_else(|| IoError::other("temporary directory should have a parent"))?;
    let payload = bash_payload(outside.path(), "outside-any-repository-session");

    let hook = spawn_hook_verb_with_ceiling(
        Path::new(BERTH_EXECUTABLE),
        outside.path(),
        "post-tool-use",
        &serde_json::to_vec(&payload)?,
        &AmbientHarnessSession::Absent,
        ceiling,
    )?;
    assert_quiet_post_tool_use(&hook)?;
    assert_foreign_files_unavailable(&hook)?;

    let by_hand = berth_command(BERTH_EXECUTABLE)
        .args(["drift", "--json"])
        .current_dir(outside.path())
        .env_remove("CARGO_BERTH_RUN")
        .env_remove(SESSION_ENVIRONMENT)
        .env("GIT_CEILING_DIRECTORIES", ceiling)
        .output()?;
    let stated: Value = serde_json::from_slice(&by_hand.stdout)?;
    assert_eq!(
        stated["message"],
        format!(
            "cargo-berth drift failed. no containing git worktree could be found for {}. Enter the repository worktree. Run `git status`.",
            outside.path().canonicalize()?.display(),
        )
    );

    Ok(())
}

#[test]
fn overlap_refusal_from_raw_payload_lists_every_answer_command() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let holder = run_berth(
        repository.path(),
        &["claim", "file:shared.rs", "--run", FIRST_RUN, "--json"],
    )?;
    require_success(&holder, "overlap answer holder")?;
    let holder_id = json_output(&holder)?["payload"]["data"]["reservation_id"]
        .as_str()
        .ok_or_else(|| failure("the holder claim should return a reservation id"))?
        .to_owned();
    dirty_source(repository.path(), "shared.rs")?;
    let (_requester_directory, requester_root) = add_worktree(&repository, "answer-requester")?;
    let output = run_pre_tool_use(
        &requester_root,
        &edit_payload(&requester_root, "shared.rs", Some("answer-session")),
    )?;

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let refusal = String::from_utf8(output.stderr)?;
    // One holder blocks this edit, so every command names it. A refusal that asks for an answer
    // "for one named holder" and then prints `<holder-reservation-id>` four times has named
    // nobody, and none of the four lines it offers can be run as shown.
    for expected in [
        format!("cargo-berth claim --path '<path>' --before {holder_id}"),
        format!("cargo-berth claim --path '<path>' --after {holder_id}"),
        format!("cargo-berth claim --path '<path>' --defer {holder_id}"),
        format!("cargo-berth claim --path '<path>' --override {holder_id}"),
        "5. Leave it alone:".to_owned(),
    ] {
        assert!(
            refusal.contains(&expected),
            "missing answer {expected:?}: {refusal}"
        );
    }
    assert!(
        !refusal.contains("<holder-reservation-id>"),
        "the refusal left the holder placeholder unsubstituted: {refusal}"
    );
    Ok(())
}

#[test]
fn ambiguity_and_replay_preserve_the_frozen_corpus_text() -> TestResult {
    let ambiguity = ambiguous_first_touch_hook()?;
    assert_eq!(ambiguity.output.status.code(), Some(2));
    assert_eq!(ambiguity.output.stdout, [] as [u8; 0]);
    let mut ambiguity_stderr = String::from_utf8(ambiguity.output.stderr)?;
    for (actual, expected) in ambiguity
        .actual_reservation_ids
        .iter()
        .zip(ambiguity.corpus_reservation_ids.iter())
    {
        ambiguity_stderr = ambiguity_stderr.replace(actual, expected);
    }
    let folder = ambiguity.repository_root.display();
    let ambiguity_expected = corpus_expected_stderr(
        "test_pre_edit_renders_an_ambiguous_first_touch_from_the_engine_message",
    )?
    .replace(
        "Run `cargo-berth check --reservation <reservation-id> <path>...` with one candidate id to select it.",
        &format!("Start work with `~/.claude/scripts/lib/py ~/.claude/scripts/direct/phase_reservation.py claim --session-dir <unit run directory> --phase <work id> --repo {folder}`. To select a candidate for this edit, run `cargo-berth check --reservation <reservation-id> --path <path>`."),
    );
    assert!(
        ambiguity_stderr.contains(ambiguity_expected.trim_end()),
        "ambiguity output changed frozen engine text: {ambiguity_stderr}"
    );

    let replay_repository = typed_replay_failure_repository()?;
    let replay = run_pre_tool_use(
        replay_repository.path(),
        &corpus_edit_payload(
            "test_typed_replay_failure_routes_without_message_in_every_consumer",
            replay_repository.path(),
            "corpus-replay.rs",
            Some("corpus-replay"),
        )?,
    )?;
    let replay_notice: Value = serde_json::from_slice(&replay.stdout)?;
    let replay_context = edit_context(&replay_notice)?;
    let replay_expected = corpus_expected_permission_reason(
        "test_typed_replay_failure_routes_without_message_in_every_consumer",
    )?;
    let journal = replay_journal(&replay_repository)?;
    assert!(replay_context.contains(&replay_expected.replace(&journal.frozen, &journal.observed)));
    Ok(())
}

#[derive(Clone, Copy)]
enum HookRun {
    Unspecified,
    Presented(&'static str),
}

struct PausedHookCall {
    child:             TestProcessGroup,
    pause_pipe:        PausePipe,
    ready_path:        PathBuf,
    wrapper_directory: TempDir,
}

impl PausedHookCall {
    fn spawn(
        repository_root: &Path,
        payload: &Value,
        event: &str,
        observation: &str,
    ) -> TestResult<Self> {
        Self::spawn_with_signal(repository_root, payload, event, observation, None)
    }

    fn spawn_with_signal(
        repository_root: &Path,
        payload: &Value,
        event: &str,
        observation: &str,
        signal: Option<&UdpSocket>,
    ) -> TestResult<Self> {
        Self::spawn_for_run(
            repository_root,
            payload,
            event,
            observation,
            signal,
            HookRun::Unspecified,
        )
    }

    fn spawn_for_run(
        repository_root: &Path,
        payload: &Value,
        event: &str,
        observation: &str,
        signal: Option<&UdpSocket>,
        run: HookRun,
    ) -> TestResult<Self> {
        let wrapper_directory = TempDir::new()?;
        let wrapper_path = wrapper_directory.path().join(GIT_BINARY);
        fs::write(
            &wrapper_path,
            paused_git_wrapper()
                .replace("@BASELINE@", ".git/cargo-berth/main-worktree/bash-*.json"),
        )?;
        let mut permissions = fs::metadata(&wrapper_path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&wrapper_path, permissions)?;
        let ready_path = wrapper_directory.path().join("ready");
        if observation == "parallel-status" {
            fs::copy(
                support::bash_baseline(repository_root)?,
                ready_path.with_extension("before"),
            )?;
        }
        let pause_pipe = PausePipe::create(wrapper_directory.path().join("continue"))?;
        let mut command = berth_command(BERTH_EXECUTABLE);
        command.env(
            MUTATION_LOCK_READY_ENVIRONMENT,
            wrapper_directory.path().join("lock"),
        );
        if let Some(socket) = signal {
            let address = socket.local_addr()?;
            command
                .env(MUTATION_LOCK_READY_SOCKET_ENVIRONMENT, address.to_string())
                .env("CARGO_BERTH_TEST_PAUSE_PORT", address.port().to_string());
        }
        use_git_read_subprocess(&mut command);
        command
            .args(["hook", event])
            .current_dir(repository_root)
            .env("PATH", path_with_first(wrapper_directory.path())?)
            .env("CARGO_BERTH_TEST_GIT_READY", &ready_path)
            .env("CARGO_BERTH_TEST_GIT_OBSERVATION", observation)
            .env("CARGO_BERTH_TEST_GIT_CONTINUE", pause_pipe.path())
            .env("CARGO_BERTH_TEST_REAL_GIT", git_binary()?)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove(SESSION_ENVIRONMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let HookRun::Presented(id) = run {
            command.env("CARGO_BERTH_RUN", id);
        }
        let mut child = TestProcessGroup::spawn(&mut command)?;
        let mut stdin = child
            .child_mut()
            .stdin
            .take()
            .ok_or_else(|| failure("paused hook stdin should be piped"))?;
        serde_json::to_writer(&mut stdin, payload)?;
        drop(stdin);
        Ok(Self {
            child,
            pause_pipe,
            ready_path,
            wrapper_directory,
        })
    }

    fn wait_until_paused(mut self) -> TestResult<Self> {
        let deadline = Instant::now() + PAUSED_GIT_TIMEOUT;
        while !self.ready_path.exists() && Instant::now() < deadline {
            if let Some(status) = self.child.child_mut().try_wait()? {
                return self
                    .pause_failure(&format!("hook exited with {status} before the git pause"));
            }
            thread::sleep(POLL_INTERVAL);
        }
        if self.ready_path.exists() {
            return Ok(self);
        }
        self.child.child_mut().kill()?;
        self.pause_failure("hook did not reach the git pause")
    }

    fn pause_failure(self, reason: &str) -> TestResult<Self> {
        let output = self.child.wait_with_output()?;
        Err(failure(format!(
            "{reason}\nstdout\n{}\nstderr\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )))
    }

    fn continue_and_wait(self) -> TestResult<Output> {
        let Self {
            child,
            mut pause_pipe,
            ready_path: _,
            wrapper_directory,
        } = self;
        pause_pipe.resume()?;
        let output = child.wait_with_output()?;
        drop(pause_pipe);
        drop(wrapper_directory);
        Ok(output)
    }
}

/// The commands of each running program that name `directory`.
fn programs_that_name(directory: &Path) -> TestResult<Vec<String>> {
    let processes = Command::new("ps")
        .args(["-axww", "-o", "command="])
        .output()?;
    require_success(&processes, "list the running programs")?;
    let directory = directory.to_string_lossy();
    Ok(String::from_utf8_lossy(&processes.stdout)
        .lines()
        .filter(|command| command.contains(&*directory))
        .map(str::to_owned)
        .collect())
}

/// Git runs in a process group of its own, so the end of the hook group does not reach it.
#[test]
fn dropping_a_paused_hook_ends_its_git_wrapper() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let (_, paused) = pause_an_edit_beside_a_marker(repository.path())?;
    let wrapper_directory = paused.wrapper_directory.path().to_path_buf();
    assert_ne!(programs_that_name(&wrapper_directory)?, [] as [String; 0]);

    drop(paused);
    let deadline = Instant::now() + PAUSED_GIT_TIMEOUT;
    let mut remaining = programs_that_name(&wrapper_directory)?;
    while !remaining.is_empty() && Instant::now() < deadline {
        thread::sleep(POLL_INTERVAL);
        remaining = programs_that_name(&wrapper_directory)?;
    }
    assert_eq!(remaining, [] as [String; 0]);
    Ok(())
}

const fn paused_git_wrapper() -> &'static str {
    r#"#!/bin/sh
should_pause() {
    case "$CARGO_BERTH_TEST_GIT_OBSERVATION" in
        protection) return 1 ;;
        parallel-status)
            [ "$2" = status ] && [ -d .git ] &&
                ! cmp -s "$CARGO_BERTH_TEST_GIT_READY.before" @BASELINE@ ;;
        before-second-status|first-write-status)
            [ "$2" = status ] && [ -d .git ] && grep -q short.tmp @BASELINE@ ;;
        unborn) [ "$2" = status ] && grep -q incoming.rs @BASELINE@ ;;
        failed-head) [ "$2" = cat-file ] && [ "$3" = "--batch-check=%(objectname) %(objecttype)" ] ;;
        claim|failed-claim)
            [ "$2" = rev-parse ] && [ "$3" = HEAD ] &&
                [ "$(grep -c acquire "${CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH}.acquisitions" 2>/dev/null)" = 2 ] ;;
        rev-parse) [ "$2" = rev-parse ] && [ "$3" = HEAD ] && grep -q incoming.rs @BASELINE@ ;;
        diff-tree) [ "$2" = diff-tree ] ;;
        linked-status|first-baseline) [ "$2" = status ] && [ -f .git ] ;;
        recorded-incursion)
            grep -q '"op":"incursion"' \
                "$("$CARGO_BERTH_TEST_REAL_GIT" rev-parse --git-common-dir)/cargo-berth/journal.ndjson" ;;
        cat-file) [ "$2" = cat-file ] && [ "$3" = "--batch-check=%(objectname) %(objecttype)" ] ;;
    esac
}
if [ "$1" = "--no-optional-locks" ] && [ ! -e "$CARGO_BERTH_TEST_GIT_READY" ] && should_pause "$@" &&
    mkdir "$CARGO_BERTH_TEST_GIT_READY.claim" 2>/dev/null; then
    case "$CARGO_BERTH_TEST_GIT_OBSERVATION" in
        first-write-status|parallel-status|first-baseline)
            "$CARGO_BERTH_TEST_REAL_GIT" "$@" || exit $?
            bash -c 'echo pause > /dev/udp/127.0.0.1/$CARGO_BERTH_TEST_PAUSE_PORT'
            IFS= read -r continuation < "$CARGO_BERTH_TEST_GIT_CONTINUE" || exit 1
            exit 0 ;;
    esac
    case "$CARGO_BERTH_TEST_GIT_OBSERVATION" in
        claim|before-second-status)
            bash -c 'echo pause > /dev/udp/127.0.0.1/$CARGO_BERTH_TEST_PAUSE_PORT' ;;
    esac
    : > "$CARGO_BERTH_TEST_GIT_READY"
    IFS= read -r continuation < "$CARGO_BERTH_TEST_GIT_CONTINUE" || exit 1
    case "$CARGO_BERTH_TEST_GIT_OBSERVATION" in failed-*) exit 1 ;; esac
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FailedRead {
    /// Fail the upstream branch listing.
    Upstream,
    /// Fail the configuration query for upstreams.
    Configuration,
    /// Fail the batch object check.
    CatFile,
    /// Fail only the availability check for the recorded comparison commit.
    RecordedCommit,
    /// Fail the first status read in the holder worktree.
    Status,
    /// Fail every holder status read with the Git configuration override.
    AllStatus,
    /// Fail the holder status read only after drift records the incursion.
    AfterIncursion,
    /// Fail the first holder status read and restore in-process reads.
    TransientStatus,
    /// Fail every holder status read but keep the in-process reflog read.
    SplitIndexStatus,
    /// Fail the initial worktree listing.
    FirstWorktreeList,
    /// Fail the worktree listing that verifies the observed heads.
    SecondWorktreeList,
    /// Fail the reference existence check.
    ShowRef,
    /// Fail the read of the holder branch tip.
    BranchTip,
}

impl FailedRead {
    const fn wrapper_selector(self) -> &'static str {
        match self {
            Self::Upstream => "for-each-ref",
            Self::Configuration => "config",
            Self::CatFile => "cat-file",
            Self::RecordedCommit => "recorded-commit",
            Self::Status => "status",
            Self::AfterIncursion => "after-incursion",
            Self::AllStatus | Self::SplitIndexStatus => "all-status",
            Self::TransientStatus => "transient-status",
            Self::FirstWorktreeList => "first-worktree",
            Self::SecondWorktreeList => "worktree",
            Self::ShowRef => "show-ref",
            Self::BranchTip => "rev-parse",
        }
    }
}

fn fail_holder_read(
    root: &Path,
    call: FailedRead,
    args: &[&str],
    payload: &Value,
) -> TestResult<Output> {
    let mut command = berth_command(BERTH_EXECUTABLE);
    command.args(args);
    run_with_failed_holder_read(root, call, command, payload)
}

fn run_with_failed_holder_read(
    root: &Path,
    call: FailedRead,
    mut command: Command,
    payload: &Value,
) -> TestResult<Output> {
    let directory = TempDir::new()?;
    let wrapper = directory.path().join(GIT_BINARY);
    fs::write(
        &wrapper,
        r#"#!/bin/sh
selected() {
    case "$FAIL_READ" in
        recorded-commit)
            [ "$2" = cat-file ] || return 1
            case "$3" in --batch-check*) ;; *) return 1 ;; esac
            while IFS= read -r expression; do
                if [ "$expression" = "$FAIL_COMMIT^{commit}" ]; then
                    echo "fatal: injected recorded commit failure" >&2
                    exit 128
                fi
                printf '%s\n' "$expression" | "$REAL_GIT" "$@" || exit 1
            done
            exit 0 ;;
        first-worktree) [ "$2" = worktree ] && [ "$3" = list ]; return ;;
        after-incursion)
            [ "$2" = status ] && [ "${PWD##*/}" = other ] || return 1
            grep -q '"op":"incursion"' "$FAIL_JOURNAL" || return 1
            : > "$FAIL_DIR/after-incursion"
            echo "fatal: injected holder failure after incursion" >&2
            exit 128 ;;
        all-status|transient-status) [ "$2" = status ] && [ "${PWD##*/}" = other ]; return ;;
    esac
    [ "$2" = "$FAIL_READ" ] || return 1
    case "$2" in
        status) [ "${PWD##*/}" = other ] ;;
        show-ref) [ "$3" = --exists ] && [ "$4" = refs/heads/other ] ;;
        rev-parse) [ "$3" = refs/heads/other ] ;;
        worktree) [ "$3" = list ] && ! mkdir "$FAIL_DIR/first" 2>/dev/null ;;
        config) case "$*" in *--get-regexp*) return 0 ;; *) return 1 ;; esac ;;
        cat-file) case "$3" in --batch-check*) return 0 ;; *) return 1 ;; esac ;;
        for-each-ref) case "$*" in *upstream*) return 0 ;; *) return 1 ;; esac ;;
    esac
}
if selected "$@" && { [ "$FAIL_READ" = all-status ] || mkdir "$FAIL_DIR/failed" 2>/dev/null; }; then
    if [ "$FAIL_READ" = transient-status ]; then
        "$REAL_GIT" config --unset core.splitIndex || exit 1
        printf '%s' "$2" > "$FAIL_DIR/failed-command"
    fi
    echo "fatal: injected $FAIL_READ failure" >&2
    exit 128
fi
exec "$REAL_GIT" "$@"
"#,
    )?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))?;
    if matches!(
        call,
        FailedRead::TransientStatus | FailedRead::SplitIndexStatus
    ) {
        // Force status through Git without disabling the in-process HEAD reflog read.
        GIT.run_without_hooks(root, ["config", "core.splitIndex", "true"]);
    } else {
        use_git_read_subprocess(&mut command);
    }
    if call == FailedRead::RecordedCommit {
        command.env("FAIL_COMMIT", git_revision(root, "refs/test/recorded")?);
    }
    command
        .current_dir(root)
        .env("PATH", path_with_first(directory.path())?)
        .env("REAL_GIT", git_binary()?)
        .env("FAIL_READ", call.wrapper_selector())
        .env("FAIL_JOURNAL", root.join(JOURNAL_PATH))
        .env("FAIL_DIR", directory.path())
        .env_remove("CARGO_BERTH_RUN")
        .env(SESSION_ENVIRONMENT, WIDENING_SESSION)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let input = if payload.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(payload)?
    };
    let output = TestProcessGroup::spawn(&mut command)?.output_with_input(&input)?;
    if call == FailedRead::AfterIncursion {
        assert!(directory.path().join("after-incursion").is_file());
    }
    if call == FailedRead::TransientStatus {
        assert_eq!(
            fs::read_to_string(directory.path().join("failed-command"))?,
            "status"
        );
    }
    Ok(output)
}

/// Record that the holder has a clean file before either unit writes it.
fn observe_clean_holder(root: &Path) -> TestResult {
    let output = run_post_tool_use(root, &bash_payload(root, WIDENING_SESSION))?;
    assert_stop_causes(&output, &[])
}

struct UnreadPeer {
    repository: TempDir,
    worktrees:  TempDir,
    actor:      String,
    holder:     String,
}

impl UnreadPeer {
    fn new(scope: &str) -> TestResult<Self> {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let (worktrees, other) = add_worktree(&repository, "other")?;
        let actor = claim_path(repository.path(), scope, WIDENING_SESSION)?;
        let holder = claim_path(&other, "taken.rs", HOLDER_SESSION)?;
        observe_clean_holder(repository.path())?;

        Ok(Self {
            repository,
            worktrees,
            actor,
            holder,
        })
    }

    fn change_holder_file(&self) -> TestResult {
        dirty_source(&self.worktrees.path().join("other"), "taken.rs")
    }

    fn write(&self) -> TestResult<Value> {
        let root = self.repository.path();
        let payload = begin_bash(root, WIDENING_SESSION)?;
        self.change_holder_file()?;
        fs::write(root.join("taken.rs"), "// actor\n")?;
        Ok(payload)
    }

    fn assert_seed_only(&self) -> TestResult {
        assert_eq!(journal_events(self.repository.path(), "claim").len(), 2);
        let board = json_output(&run_berth(self.repository.path(), &["board", "--json"])?)?;
        assert_eq!(
            reservation_row(&board, &self.actor)["scopes"],
            serde_json::json!([{"kind":"file","path":"seed.rs"}]),
            "{board}"
        );
        Ok(())
    }

    fn notice(&self, call: FailedRead, payload: &Value) -> TestResult {
        let output = fail_holder_read(
            self.repository.path(),
            call,
            &["hook", "post-tool-use"],
            payload,
        )?;
        assert_stop_causes(&output, &[])?;
        let text = hook_feedback(&output, HookResponseEvent::PostToolUse, "unread peer")?
            .additional_context;
        let command = failed_command(call);
        assert!(!text.contains("did not permit this change"), "{text}");
        for expected in [
            command.as_str(),
            "injected",
            "taken.rs",
            "The write is complete.",
            "This call reserved no file.",
        ] {
            assert!(text.contains(expected), "{call:?} {text}");
        }
        Ok(())
    }
}

fn failed_command(call: FailedRead) -> String {
    if call == FailedRead::SecondWorktreeList {
        "git worktree list".to_owned()
    } else {
        format!("git {} at ", call.wrapper_selector())
    }
}

fn assert_recovered_collision(calls: &[FailedRead]) -> TestResult {
    for &call in calls {
        let peer = UnreadPeer::new("seed.rs")?;
        let payload = peer.write()?;
        peer.notice(call, &payload)?;
        // A board call would update the holder before the next hook.
        assert!(
            !read_journal(peer.repository.path())
                .iter()
                .any(|entry| entry["op"] == "widen"
                    && entry["reservation_id"] == peer.actor
                    && entry["added_scopes"].to_string().contains("taken.rs"))
        );
        let recovered = run_post_tool_use(peer.repository.path(), &payload)?;
        assert_stop_causes(&recovered, &["scope_overlap"])?;
        assert!(String::from_utf8_lossy(&recovered.stdout).contains("COLLISION"));
    }
    Ok(())
}

#[test]
fn bash_rechecks_after_failed_upstream_reads() -> TestResult {
    assert_recovered_collision(&[FailedRead::Upstream, FailedRead::Configuration])
}

#[test]
fn bash_rechecks_after_failed_object_or_status_reads() -> TestResult {
    assert_recovered_collision(&[FailedRead::CatFile, FailedRead::Status])
}

#[test]
fn bash_rechecks_after_failed_ref_or_worktree_reads() -> TestResult {
    assert_recovered_collision(&[FailedRead::ShowRef, FailedRead::SecondWorktreeList])
}

#[test]
fn bash_rechecks_after_a_failed_branch_tip_read() -> TestResult {
    assert_recovered_collision(&[FailedRead::BranchTip])
}

/// The actor and holder use separate branches in one configured repository.
struct CommitFixture {
    repository: TempDir,
    _worktrees: TempDir,
    other:      PathBuf,
}

impl CommitFixture {
    fn new() -> TestResult<Self> {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let (worktrees, other) = add_worktree(&repository, "other")?;
        GIT.run_without_hooks(repository.path(), ["switch", "--quiet", "-c", "actor"]);
        Ok(Self {
            repository,
            _worktrees: worktrees,
            other,
        })
    }

    fn with_seed() -> TestResult<Self> {
        let fixture = Self::new()?;
        claim_path(fixture.repository.path(), "seed.rs", WIDENING_SESSION)?;
        Ok(fixture)
    }

    fn with_claims() -> TestResult<Self> {
        let fixture = Self::with_seed()?;
        claim_path(&fixture.other, "taken.rs", HOLDER_SESSION)?;
        Ok(fixture)
    }
}

fn full_drift_with_failed_read(root: &Path, call: FailedRead) -> TestResult<Output> {
    fail_holder_read(root, call, &["drift", "--full", "--json"], &Value::Null)
}

fn assert_recheck_notice(message: &str, diagnostic: &impl std::fmt::Display) {
    for expected in ["git status at ", "taken.rs", RECHECK_NOTICE] {
        assert!(message.contains(expected), "{diagnostic}");
    }
}

#[derive(Clone, Copy)]
enum PreflightFailure {
    Configuration,
    Ledger,
    Journal,
    MarkerSweep,
    ManualAfterConfiguration,
}

impl PreflightFailure {
    fn fail_full_drift(self, root: &Path) -> TestResult {
        let mut command = berth_command(BERTH_EXECUTABLE);
        command
            .args(["drift", "--full", "--json"])
            .current_dir(root)
            .env_remove("CARGO_BERTH_RUN")
            .env(SESSION_ENVIRONMENT, WIDENING_SESSION);
        let (output, status) = match self {
            Self::Configuration | Self::ManualAfterConfiguration => {
                let path = root.join(CONFIGURATION_PATH);
                let original = fs::read(&path)?;
                fs::write(&path, "[")?;
                let output = command.output()?;
                fs::write(path, original)?;
                (output, "ledger_unreadable")
            },
            Self::Ledger => {
                let identity = root.join(".git/cargo-berth/repo-instance-id");
                let saved = identity.with_extension("saved");
                fs::rename(&identity, &saved)?;
                let output = command.output();
                fs::rename(saved, identity)?;
                (output?, "ledger_unreadable")
            },
            Self::Journal => {
                let mut journal = File::options().append(true).open(root.join(JOURNAL_PATH))?;
                let length = journal.metadata()?.len();
                journal.write_all(CORRUPT_JOURNAL_RECORD)?;
                let output = command.output();
                journal.set_len(length)?;
                (output?, "ledger_unreadable")
            },
            Self::MarkerSweep => {
                let marker = root.join(RUN_MARKER_PATH);
                fs::write(&marker, SECOND_RUN)?;
                let lock = hold_mutation_lock(root)?;
                let output = command
                    .env(LOCK_CONTENTION_TOLERANCE_ENVIRONMENT, "25")
                    .output()?;
                drop(lock);
                assert_eq!(fs::read_to_string(marker)?, SECOND_RUN);
                (output, "contention")
            },
        };
        assert_eq!(json_output(&output)?["status"], status, "{output:?}");
        if matches!(self, Self::ManualAfterConfiguration) {
            let manual = full_drift_with_failed_read(root, FailedRead::FirstWorktreeList)?;
            let answer = json_output(&manual)?;
            assert_eq!(answer["status"], "ledger_unreadable", "{answer}");
            assert!(
                required_string(&answer, "/message", "manual drift")?.contains("git worktree at "),
                "{answer}"
            );
        }
        Ok(())
    }
}

fn assert_first_claim_after_failure(failure: PreflightFailure) -> TestResult {
    let fixture = CommitFixture::new()?;
    let root = fixture.repository.path();
    let earlier = claim_path(root, "seed.rs", WIDENING_SESSION)?;
    fixtures::assert_integrated(&run_berth_with_session(
        root,
        &["release", &earlier, "--json"],
        WIDENING_SESSION,
    )?);
    existing_dirty_paths(root, &[], &[])?;
    claim_path(&fixture.other, "taken.rs", HOLDER_SESSION)?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    dirty_source(&fixture.other, "taken.rs")?;
    fs::write(root.join("seed.rs"), "// unrelated commit\n")?;
    commit_actor_write(root, "seed.rs")?;
    failure.fail_full_drift(root)?;
    dirty_source(root, "taken.rs")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_stop_causes(&output, &["incursion"])?;
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("found changed paths taken.rs inside foreign reservations"),
        "{text}"
    );
    Ok(())
}

fn committed_incursion_with_baseline() -> TestResult<(CommitFixture, Value, PathBuf)> {
    let fixture = CommitFixture::with_seed()?;
    let root = fixture.repository.path();
    // existing_dirty_paths uses the worktree of the last claim.
    let cache = existing_dirty_paths(root, &[], &[])?;
    claim_path(&fixture.other, "taken.rs", HOLDER_SESSION)?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    dirty_source(&fixture.other, "taken.rs")?;
    fs::write(root.join("taken.rs"), "// actor\n")?;
    commit_actor_write(root, "taken.rs")?;
    Ok((fixture, payload, cache))
}

fn assert_committed_incursion_after_failure(failure: PreflightFailure) -> TestResult {
    let (fixture, payload, cache) = committed_incursion_with_baseline()?;
    let root = fixture.repository.path();
    let baseline: Value = serde_json::from_slice(&fs::read(&cache)?)?;
    failure.fail_full_drift(root)?;
    let marked: Value = serde_json::from_slice(&fs::read(cache)?)?;
    assert_eq!(marked["baseline"], baseline, "{marked}");
    assert_states_an_incursion(&run_post_tool_use(root, &payload)?)
}

#[test]
fn bash_detects_a_first_claim_incursion_after_a_failed_manual_recheck() -> TestResult {
    assert_first_claim_after_failure(PreflightFailure::ManualAfterConfiguration)
}

#[test]
fn a_history_mark_cancels_a_quiet_bash_answer() -> TestResult {
    let (fixture, payload, _) = committed_incursion_with_baseline()?;
    let root = fixture.repository.path();
    assert_quiet_post_tool_use(&run_post_tool_use(root, &payload)?)?;
    assert_quiet_post_tool_use(&run_post_tool_use(root, &payload)?)?;
    let notes = quiet_note_contents(root)?;
    assert!(!notes.is_empty());
    PreflightFailure::Configuration.fail_full_drift(root)?;
    assert_eq!(quiet_note_contents(root)?, notes);
    assert_states_an_incursion(&run_post_tool_use(root, &payload)?)
}

#[test]
fn bash_detects_a_first_claim_incursion_after_a_configuration_error() -> TestResult {
    assert_first_claim_after_failure(PreflightFailure::Configuration)
}

#[test]
fn bash_detects_a_first_claim_incursion_after_a_busy_marker_sweep() -> TestResult {
    assert_first_claim_after_failure(PreflightFailure::MarkerSweep)
}

#[test]
fn bash_detects_a_committed_incursion_after_a_configuration_error() -> TestResult {
    assert_committed_incursion_after_failure(PreflightFailure::Configuration)
}

#[test]
fn bash_detects_a_committed_incursion_after_a_ledger_error() -> TestResult {
    assert_committed_incursion_after_failure(PreflightFailure::Ledger)
}

#[test]
fn bash_detects_a_committed_incursion_after_a_journal_error() -> TestResult {
    assert_committed_incursion_after_failure(PreflightFailure::Journal)
}

#[test]
fn bash_detects_a_committed_incursion_after_a_busy_marker_sweep() -> TestResult {
    assert_committed_incursion_after_failure(PreflightFailure::MarkerSweep)
}

#[test]
fn bash_detects_a_commit_deferred_during_rebase_after_a_failed_holder_read() -> TestResult {
    let fixture = CommitFixture::with_claims()?;
    let root = fixture.repository.path();
    let payload = begin_bash(root, WIDENING_SESSION)?;
    let rebase = root.join(".git/rebase-merge");
    fs::create_dir(&rebase)?;
    fs::write(root.join("taken.rs"), "// actor\n")?;
    commit_actor_write(root, "taken.rs")?;
    let deferred = run_berth_with_session(root, &["drift", "--full", "--json"], WIDENING_SESSION)?;
    require_success(&deferred, "defer drift during the rebase")?;
    dirty_source(&fixture.other, "taken.rs")?;
    fs::remove_dir(rebase)?;
    fs::write(root.join("seed.rs"), "// second commit\n")?;
    commit_actor_write(root, "seed.rs")?;
    let output = full_drift_with_failed_read(root, FailedRead::Status)?;
    require_success(&output, "report the deferred commit")?;
    let answer = json_output(&output)?;
    assert_recheck_notice(
        required_string(&answer, "/message", "deferred commit")?,
        &answer,
    );
    assert_states_an_incursion(&run_post_tool_use(root, &payload)?)
}

#[derive(Clone, Copy)]
enum CommitSequence {
    One,
    Two,
}

#[test]
fn bash_detects_a_new_write_after_a_refusal_and_release() -> TestResult {
    assert_incursion_after_release(CommitSequence::One)
}

#[test]
fn bash_detects_a_new_write_after_a_recheck_notice_and_release() -> TestResult {
    assert_incursion_after_release(CommitSequence::Two)
}

fn assert_incursion_after_release(sequence: CommitSequence) -> TestResult {
    let (fixture, payload, _) = committed_incursion_with_baseline()?;
    let root = fixture.repository.path();
    let claims = journal_events(root, "claim");
    let actor = required_string(&claims[0], "/reservation_id", "actor claim")?;
    let refusal = full_drift_with_failed_read(root, FailedRead::Status)?;
    assert_eq!(refusal.status.code(), Some(6), "{refusal:?}");
    let answer = json_output(&refusal)?;
    assert_eq!(answer["status"], "holder_unread", "{answer}");
    let message = required_string(&answer, "/message", "withheld write")?;
    if matches!(sequence, CommitSequence::Two) {
        fs::write(root.join("seed.rs"), "// second commit\n")?;
        commit_actor_write(root, "seed.rs")?;
        let notice = full_drift_with_failed_read(root, FailedRead::Status)?;
        require_success(&notice, "report the earlier write")?;
        let answer = json_output(&notice)?;
        assert_recheck_notice(
            required_string(&answer, "/message", "earlier write")?,
            &answer,
        );
    }
    let released = run_berth_with_session(root, &["release", actor, "--json"], WIDENING_SESSION)?;
    assert_reservation_open(&released);
    assert_eq!(
        json_output(&released)?["payload"]["data"]["status"],
        "checkpointed",
        "{released:?}"
    );
    fs::write(root.join("taken.rs"), "// new actor write\n")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_stop_causes(&output, &["incursion"])?;
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("found changed paths taken.rs inside foreign reservations"),
        "{text}"
    );
    assert!(
        message.contains("If you have a reservation, do not release it before the next check."),
        "{message}"
    );
    Ok(())
}

#[test]
fn bash_finds_a_committed_write_after_full_drift_withholds_it() -> TestResult {
    assert_committed_write_recovery(FailedRead::Status, CommitSequence::One)
}

#[test]
fn bash_finds_a_committed_write_after_cat_file_fails() -> TestResult {
    assert_committed_write_recovery(FailedRead::CatFile, CommitSequence::One)
}

#[test]
fn bash_finds_a_committed_write_after_the_first_worktree_list_fails() -> TestResult {
    assert_committed_write_recovery(FailedRead::FirstWorktreeList, CommitSequence::One)
}

#[test]
fn bash_finds_a_committed_write_after_two_failed_holder_reads() -> TestResult {
    assert_committed_write_recovery(FailedRead::Status, CommitSequence::Two)
}

fn assert_committed_write_recovery(call: FailedRead, sequence: CommitSequence) -> TestResult {
    let CommitFixture {
        repository,
        _worktrees,
        other,
    } = CommitFixture::with_claims()?;
    let root = repository.path();
    let payload = begin_bash(root, WIDENING_SESSION)?;
    dirty_source(&other, "taken.rs")?;
    fs::write(root.join("taken.rs"), "// actor\n")?;
    commit_actor_write(root, "taken.rs")?;
    let output = full_drift_with_failed_read(root, call)?;
    let answer = json_output(&output)?;
    if call == FailedRead::Status {
        assert_eq!(output.status.code(), Some(6), "{output:?}");
        assert_eq!(answer["status"], "holder_unread", "{answer}");
        assert!(
            answer["message"].as_str().is_some_and(
                |message| message.contains("git status at ") && message.contains("taken.rs")
            ),
            "{answer}"
        );
    } else {
        assert_eq!(output.status.code(), Some(4), "{output:?}");
        assert_eq!(answer["status"], "ledger_unreadable", "{answer}");
        let command = if call == FailedRead::CatFile {
            "cat-file"
        } else {
            "git worktree at "
        };
        assert!(
            required_string(&answer, "/message", "drift failure")?.contains(command),
            "{answer}"
        );
    }
    if matches!(sequence, CommitSequence::Two) {
        fs::write(root.join("seed.rs"), "// second commit\n")?;
        commit_actor_write(root, "seed.rs")?;
        let second = full_drift_with_failed_read(root, call)?;
        require_success(&second, "report the earlier write")?;
        let answer = json_output(&second)?;
        let message = required_string(&answer, "/message", "earlier write")?;
        assert_recheck_notice(message, &answer);
    }
    assert_states_an_incursion(&run_post_tool_use(root, &payload)?)?;
    Ok(())
}

#[derive(Clone, Copy)]
enum HolderWork {
    Changed,
    Clean,
}

#[test]
fn drift_checks_an_earlier_commit_without_withholding_a_free_file() -> TestResult {
    assert_earlier_commit_and_free_file(HolderWork::Changed)
}

#[test]
fn drift_checks_an_earlier_commit_and_caches_a_clean_holder() -> TestResult {
    assert_earlier_commit_and_free_file(HolderWork::Clean)
}

fn assert_earlier_commit_and_free_file(work: HolderWork) -> TestResult {
    let CommitFixture {
        repository,
        _worktrees,
        other,
    } = CommitFixture::with_claims()?;
    let root = repository.path();
    let payload = begin_bash(root, WIDENING_SESSION)?;
    if matches!(work, HolderWork::Changed) {
        dirty_source(&other, "taken.rs")?;
    }
    fs::write(root.join("taken.rs"), "// earlier commit\n")?;
    commit_actor_write(root, "taken.rs")?;
    dirty_source(root, "free.rs")?;
    commit_actor_write(root, "free.rs")?;
    let output = full_drift_with_failed_read(root, FailedRead::TransientStatus)?;
    require_success(&output, "widen with free.rs")?;
    let answer = json_output(&output)?;
    let message = required_string(&answer, "/message", "earlier commit")?;
    assert_eq!(
        message.contains(RECHECK_NOTICE),
        matches!(work, HolderWork::Changed),
        "{answer}"
    );
    assert_eq!(
        message.contains("git status at "),
        matches!(work, HolderWork::Changed),
        "{answer}"
    );
    assert_single_widen(root, "free.rs");
    if matches!(work, HolderWork::Clean) {
        // A saved clean fingerprint keeps the next hook from charging the earlier commit.
        dirty_source(&other, "taken.rs")?;
    }
    let hook = run_post_tool_use(root, &payload)?;
    if matches!(work, HolderWork::Changed) {
        assert_states_an_incursion(&hook)?;
    } else {
        assert_stop_causes(&hook, &[])?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum MergeMode {
    TwoParents,
    FastForward,
    ManualEdit,
}

impl MergeMode {
    const fn git_argument(self) -> &'static str {
        match self {
            Self::TwoParents => "--no-ff",
            Self::FastForward => "--ff-only",
            Self::ManualEdit => "--no-commit",
        }
    }
}

#[test]
fn drift_skips_a_received_merge_with_an_unread_holder() -> TestResult {
    assert_received_without_notice(MergeMode::TwoParents)
}

#[test]
fn drift_skips_a_fast_forward_at_head_with_an_unread_holder() -> TestResult {
    assert_received_without_notice(MergeMode::FastForward)
}

fn assert_received_without_notice(mode: MergeMode) -> TestResult {
    let (repository, output) = drift_after_holder_merge(mode)?;
    let root = repository.path();
    require_success(&output, "check the received file")?;
    let answer = json_output(&output)?;
    let message = required_string(&answer, "/message", "received file")?;
    assert!(!message.contains("git status at "), "{answer}");
    assert!(!message.contains(RECHECK_NOTICE), "{answer}");
    assert!(journal_events(root, "widen").is_empty(), "{answer}");
    Ok(())
}

#[test]
fn drift_reports_a_manual_merge_edit_with_an_unread_holder() -> TestResult {
    let (repository, output) = drift_after_holder_merge(MergeMode::ManualEdit)?;
    let answer = json_output(&output)?;
    let message = required_string(&answer, "/message", "manual merge edit")?;
    assert!(message.contains("taken.rs"), "{answer}");
    assert!(
        message.contains("git status at ") || message.contains("Incursion"),
        "{answer}"
    );
    assert!(
        journal_events(repository.path(), "widen").is_empty(),
        "{answer}"
    );
    Ok(())
}

fn drift_after_holder_merge(mode: MergeMode) -> TestResult<(TempDir, Output)> {
    let CommitFixture {
        repository,
        _worktrees,
        other,
    } = CommitFixture::with_claims()?;
    let root = repository.path();
    dirty_source(&other, "taken.rs")?;
    commit_actor_write(&other, "taken.rs")?;
    require_success(
        &run_berth(&other, &["board", "--json"])?,
        "record the commit",
    )?;
    if !matches!(mode, MergeMode::FastForward) {
        dirty_source(root, "seed.rs")?;
        commit_actor_write(root, "seed.rs")?;
    }
    GIT.run_without_hooks(root, ["merge", mode.git_argument(), "--no-edit", "other"]);
    if matches!(mode, MergeMode::ManualEdit) {
        fs::write(root.join("taken.rs"), "// manual merge edit\n")?;
        commit_actor_write(root, "taken.rs")?;
    }
    let output = full_drift_with_failed_read(root, FailedRead::SplitIndexStatus)?;
    Ok((repository, output))
}

#[test]
fn drift_checks_an_earlier_commit_after_a_fast_forward_to_an_unread_holder() -> TestResult {
    let CommitFixture {
        repository,
        _worktrees,
        other,
    } = CommitFixture::with_seed()?;
    let root = repository.path();
    let claim = run_berth_with_session(
        &other,
        &["claim", "file:taken.rs", "file:h.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "claim both files")?;
    require_success(
        &run_berth(&other, &["board", "--json"])?,
        "record the clean holder",
    )?;
    fs::write(root.join("taken.rs"), "// actor work\n")?;
    commit_actor_write(root, "taken.rs")?;
    GIT.run_without_hooks(&other, ["merge", "--ff-only", "actor"]);
    dirty_source(&other, "h.rs")?;
    commit_actor_write(&other, "h.rs")?;
    GIT.run_without_hooks(root, ["merge", "--ff-only", "other"]);
    dirty_source(&other, "taken.rs")?;
    let output = full_drift_with_failed_read(root, FailedRead::SplitIndexStatus)?;
    require_success(&output, "check the earlier write after the fast-forward")?;
    let answer = json_output(&output)?;
    let message = required_string(&answer, "/message", "earlier write")?;
    assert_recheck_notice(message, &answer);
    assert!(!message.contains("h.rs"), "{answer}");
    assert!(journal_events(root, "widen").is_empty(), "{answer}");
    Ok(())
}

#[test]
fn drift_checks_an_earlier_commit_at_a_sibling_checkpoint() -> TestResult {
    assert_earlier_commit_notice(EarlierCommitCheck::SiblingCheckpoint)
}

#[test]
fn post_commit_reports_an_earlier_write_with_an_unread_holder() -> TestResult {
    assert_earlier_commit_notice(EarlierCommitCheck::PostCommit)
}

#[test]
fn post_commit_widens_the_selected_reservation_beside_an_active_sibling_on_recheck() -> TestResult {
    assert_earlier_commit_notice(EarlierCommitCheck::ActiveSibling)
}

#[derive(Clone, Copy)]
enum EarlierCommitCheck {
    SiblingCheckpoint,
    PostCommit,
    ActiveSibling,
}

fn assert_earlier_commit_notice(check: EarlierCommitCheck) -> TestResult {
    let CommitFixture {
        repository,
        _worktrees,
        other,
    } = CommitFixture::new()?;
    let root = repository.path();
    let actor = run_berth_with_session(
        root,
        &["claim", "file:seed.rs", "--run", FIRST_RUN, "--json"],
        WIDENING_SESSION,
    )?;
    require_success(&actor, "claim seed.rs")?;
    if matches!(check, EarlierCommitCheck::ActiveSibling) {
        let sibling = run_berth(
            root,
            &["claim", "file:sibling.rs", "--run", FIRST_RUN, "--json"],
        )?;
        require_success(&sibling, "claim the sibling file")?;
        assert_ne!(
            claimed_reservation_id(&actor)?,
            claimed_reservation_id(&sibling)?
        );
        // The hook uses the session that selected the first reservation.
        fs::remove_file(root.join(RUN_MARKER_PATH))?;
    }
    claim_path(&other, "taken.rs", HOLDER_SESSION)?;
    if matches!(
        check,
        EarlierCommitCheck::PostCommit | EarlierCommitCheck::ActiveSibling
    ) {
        require_success(
            &run_berth(&other, &["board", "--json"])?,
            "record the clean holder before the first commit",
        )?;
    }
    fs::write(root.join("taken.rs"), "// earlier commit\n")?;
    commit_actor_write(root, "taken.rs")?;
    match check {
        EarlierCommitCheck::SiblingCheckpoint => {
            // Only the second commit belongs to the sibling.
            let sibling = run_berth(
                root,
                &["claim", "file:done.rs", "--run", FIRST_RUN, "--json"],
            )?;
            let id = claimed_reservation_id(&sibling)?;
            dirty_source(root, "done.rs")?;
            commit_actor_write(root, "done.rs")?;
            let release = run_berth(root, &["release", &id, "--json"])?;
            assert_eq!(
                json_output(&release)?["payload"]["data"]["status"],
                "checkpointed"
            );
        },
        EarlierCommitCheck::PostCommit => {
            dirty_source(root, "seed.rs")?;
            commit_actor_write(root, "seed.rs")?;
        },
        EarlierCommitCheck::ActiveSibling => {
            dirty_source(root, "free.rs")?;
            commit_actor_write(root, "free.rs")?;
        },
    }
    dirty_source(&other, "taken.rs")?;
    let message = match check {
        EarlierCommitCheck::SiblingCheckpoint => {
            let output = full_drift_with_failed_read(root, FailedRead::TransientStatus)?;
            require_success(&output, "check the earlier commit at the checkpoint")?;
            required_string(&json_output(&output)?, "/message", "earlier commit")?.to_owned()
        },
        EarlierCommitCheck::PostCommit | EarlierCommitCheck::ActiveSibling => {
            let mut hook = berth_command(root.join(".git/hooks/post-commit"));
            hook.env("CARGO_BERTH_EXECUTABLE", BERTH_EXECUTABLE);
            let output =
                run_with_failed_holder_read(root, FailedRead::AllStatus, hook, &Value::Null)?;
            require_success(&output, "run the installed post-commit hook")?;
            String::from_utf8(output.stderr)?
        },
    };
    assert_recheck_notice(&message, &message);
    if matches!(check, EarlierCommitCheck::ActiveSibling) {
        assert_single_widen(root, "free.rs");
        assert_eq!(
            journal_events(root, "widen")[0]["reservation_id"],
            claimed_reservation_id(&actor)?
        );
    }
    Ok(())
}

fn commit_actor_write(root: &Path, path: &str) -> TestResult {
    GIT.run_without_hooks(root, ["add", path]);
    require_success(
        &GIT.output_with_environment(
            root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "-m",
                path,
            ],
            "GIT_COMMITTER_DATE",
            "2030-01-01T00:00:00Z",
        ),
        "commit after the holder claim",
    )?;
    Ok(())
}

#[test]
fn bash_checks_a_stacked_write_after_a_failed_status() -> TestResult {
    enum FirstHookResponse {
        ScopeOverlap,
        UnreadHolderNotice,
    }

    // With `IGNORE_CASE_OFF_CONFIGURATION`, the hook reads the judged files, then the complete
    // status on failure. With `IGNORE_CASE_ON_CONFIGURATION`, it reads only the complete status.
    for (configuration, call, expected_response) in [
        (
            IGNORE_CASE_OFF_CONFIGURATION,
            FailedRead::Status,
            FirstHookResponse::ScopeOverlap,
        ),
        (
            IGNORE_CASE_ON_CONFIGURATION,
            FailedRead::Status,
            FirstHookResponse::UnreadHolderNotice,
        ),
        (
            IGNORE_CASE_OFF_CONFIGURATION,
            FailedRead::AllStatus,
            FirstHookResponse::UnreadHolderNotice,
        ),
    ] {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        git_configuration::append_git_configuration(repository.path(), configuration)?;
        let (directory, other) = add_worktree(&repository, "other")?;
        claim_path(&other, "taken.rs", HOLDER_SESSION)?;
        dirty_source(&other, "taken.rs")?;
        GIT.run_without_hooks(&other, ["add", "taken.rs"]);
        GIT.run_without_hooks(&other, ["commit", "--quiet", "-m", "holder work"]);
        dirty_source(&other, "staged.rs")?;
        let stacked = directory.path().join("stacked");
        GIT.add_worktree_without_hooks(repository.path(), &stacked, "stacked", "other");
        hook_repository::copy_configuration(repository.path(), &stacked)?;
        let actor = claim_path(&stacked, "seed.rs", WIDENING_SESSION)?;
        let payload = begin_bash(&stacked, WIDENING_SESSION)?;
        fs::write(other.join("taken.rs"), "// later holder work\n")?;
        fs::write(stacked.join("taken.rs"), "// actor\n")?;
        let first = fail_holder_read(&stacked, call, &["hook", "post-tool-use"], &payload)?;
        let text =
            hook_feedback(&first, HookResponseEvent::PostToolUse, "stacked")?.additional_context;
        match expected_response {
            FirstHookResponse::ScopeOverlap => {
                assert_stop_causes(&first, &["scope_overlap"])?;
                assert!(text.contains("taken.rs"), "{text}");
            },
            FirstHookResponse::UnreadHolderNotice => {
                assert_stop_causes(&first, &[])?;
                for expected in ["git status at ", "taken.rs", "This call reserved no file."] {
                    assert!(text.contains(expected), "{text}");
                }
            },
        }
        assert!(
            !read_journal(repository.path())
                .iter()
                .any(|entry| entry["op"] == "widen" && entry["reservation_id"] == actor)
        );
        if matches!(expected_response, FirstHookResponse::UnreadHolderNotice) {
            assert_stop_causes(&run_post_tool_use(&stacked, &payload)?, &["scope_overlap"])?;
        }
    }
    Ok(())
}

#[test]
fn bash_withholds_a_first_claim_after_a_failed_read() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, other) = add_worktree(&repository, "other")?;
    let earlier = claim_path(root, "seed.rs", WIDENING_SESSION)?;
    fixtures::assert_integrated(&run_berth_with_session(
        root,
        &["release", &earlier, "--json"],
        WIDENING_SESSION,
    )?);
    let cache = existing_dirty_paths(root, &[], &[])?;
    claim_path(&other, "taken.rs", HOLDER_SESSION)?;
    observe_clean_holder(root)?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    let before = fs::read(&cache)?;
    dirty_source(&other, "taken.rs")?;
    dirty_source(root, "taken.rs")?;
    let output = fail_holder_read(
        root,
        FailedRead::Configuration,
        &["hook", "post-tool-use"],
        &payload,
    )?;
    assert_stop_causes(&output, &[])?;
    let text =
        hook_feedback(&output, HookResponseEvent::PostToolUse, "first claim")?.additional_context;
    assert!(
        text.contains("git config at ")
            && text.contains("taken.rs")
            && text.contains("This call reserved no file."),
        "{text}"
    );
    assert_eq!(journal_events(root, "claim").len(), 2);
    assert_eq!(fs::read(cache)?, before);
    let recovered = run_post_tool_use(root, &payload)?;
    assert_stop_causes(&recovered, &["incursion"])?;
    let message = String::from_utf8_lossy(&recovered.stdout);
    assert!(
        message.contains("POST-WRITE INCURSION")
            && message.contains("changed paths taken.rs inside foreign reservations"),
        "{recovered:?}"
    );
    Ok(())
}

#[test]
fn bash_keeps_a_collision_beside_an_unread_holder() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_other_directory, other) = add_worktree(&repository, "other")?;
    let (_directory, readable) = add_worktree(&repository, "readable")?;
    claim_path(root, "seed.rs", WIDENING_SESSION)?;
    claim_path(&other, "taken.rs", HOLDER_SESSION)?;
    claim_path(&readable, "second.rs", "readable-session")?;
    observe_clean_holder(root)?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    dirty_source(&other, "taken.rs")?;
    dirty_source(root, "taken.rs")?;
    dirty_source(&readable, "second.rs")?;
    dirty_source(root, "second.rs")?;
    let output = fail_holder_read(
        root,
        FailedRead::TransientStatus,
        &["hook", "post-tool-use"],
        &payload,
    )?;
    assert_stop_causes(&output, &["scope_overlap"])?;
    let text =
        hook_feedback(&output, HookResponseEvent::PostToolUse, "mixed result")?.additional_context;
    assert!(
        text.contains("git status at ")
            && text.contains("has work in at least one of these files")
            && text.contains("second.rs")
            && text.contains("taken.rs")
            && text.contains("This call reserved no file."),
        "{text}"
    );
    Ok(())
}

#[test]
fn bash_repeats_the_unread_holder_notice() -> TestResult {
    let peer = UnreadPeer::new("seed.rs")?;
    let payload = peer.write()?;
    peer.notice(FailedRead::Status, &payload)?;
    peer.notice(FailedRead::Status, &payload)?;
    peer.assert_seed_only()
}

#[test]
fn bash_reports_a_failed_read_of_a_shared_file_without_a_stop() -> TestResult {
    let peer = UnreadPeer::new("taken.rs")?;
    let payload = peer.write()?;
    let root = peer.repository.path();
    dirty_source(root, "free.rs")?;
    let first = fail_holder_read(
        root,
        FailedRead::AllStatus,
        &["hook", "post-tool-use"],
        &payload,
    )?;
    assert_stop_causes(&first, &[])?;
    let text =
        hook_feedback(&first, HookResponseEvent::PostToolUse, "shared file")?.additional_context;
    assert!(
        text.contains("git status at ") && text.contains("taken.rs"),
        "{text}"
    );
    assert!(!text.contains("This call reserved no file."), "{text}");
    assert_single_widen(root, "free.rs");
    assert_stop_causes(&run_post_tool_use(root, &payload)?, &[])
}

#[test]
fn drift_withholds_files_after_failed_holder_reads() -> TestResult {
    for call in [FailedRead::Configuration, FailedRead::Status] {
        let peer = UnreadPeer::new("seed.rs")?;
        peer.write()?;
        let output = fail_holder_read(
            peer.repository.path(),
            call,
            &["drift", "--json"],
            &Value::Null,
        )?;
        assert_eq!(output.status.code(), Some(6), "{output:?}");
        let answer = json_output(&output)?;
        assert_eq!(answer["status"], "holder_unread");
        assert_eq!(
            answer["blocked_by"],
            serde_json::json!([peer.holder]),
            "{answer}"
        );
        assert_eq!(answer["payload"]["kind"], "drift", "{answer}");
        let message = required_string(&answer, "/message", "drift refusal")?;
        assert!(
            message.contains("taken.rs")
                && message.contains("The write is complete.")
                && !message.contains("did not permit this change"),
            "{message}"
        );
        assert!(
            answer.to_string().contains(&failed_command(call)),
            "{answer}"
        );
        let next = run_berth_with_session(
            peer.repository.path(),
            &["drift", "--json"],
            WIDENING_SESSION,
        )?;
        assert_eq!(next.status.code(), Some(1), "{next:?}");
        let recovered = json_output(&next)?;
        assert!(
            required_string(&recovered, "/message", "collision")?.contains("taken.rs"),
            "{recovered}"
        );
        peer.assert_seed_only()?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum UpstreamOperation {
    Claim,
    ClaimAfterRemoval,
    Edit,
    Drift,
}

#[derive(Clone, Copy)]
enum UpstreamTarget {
    Main,
    Feature,
    LocalFollower,
}

fn with_missing_upstream(
    verb: UpstreamOperation,
    upstream_target: UpstreamTarget,
    exercise: impl FnOnce(&Path, &Path, &str) -> TestResult,
) -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    commit_fixture_file(root, "a.rs")?;
    let branch = match upstream_target {
        UpstreamTarget::Main => "main",
        UpstreamTarget::Feature => "feature",
        UpstreamTarget::LocalFollower => "local-follower",
    };
    match upstream_target {
        UpstreamTarget::Main => {},
        UpstreamTarget::Feature | UpstreamTarget::LocalFollower => {
            run_git(root, &["branch", branch])?;
        },
    }
    let (remote, upstream, tracking) = match upstream_target {
        UpstreamTarget::LocalFollower => (
            ".",
            "refs/heads/base".to_owned(),
            "refs/heads/base".to_owned(),
        ),
        UpstreamTarget::Main | UpstreamTarget::Feature => (
            "origin",
            format!("refs/heads/{branch}"),
            format!("refs/remotes/origin/{branch}"),
        ),
    };
    for arguments in [
        ["config", &format!("branch.{branch}.remote"), remote],
        ["config", &format!("branch.{branch}.merge"), &upstream],
        [
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
        ["update-ref", &tracking, "HEAD"],
    ] {
        run_git(root, &arguments)?;
    }
    let (_directory, other) = add_worktree(&repository, "other")?;
    if matches!(verb, UpstreamOperation::ClaimAfterRemoval) {
        run_git(root, &["update-ref", "-d", &tracking])?;
    }
    if matches!(verb, UpstreamOperation::Drift) {
        claim_path(root, "seed.rs", WIDENING_SESSION)?;
    }
    let holder = match upstream_target {
        UpstreamTarget::Main => claim_path(&other, "a.rs", HOLDER_SESSION)?,
        UpstreamTarget::Feature | UpstreamTarget::LocalFollower => {
            let claim = run_berth_with_session(
                &other,
                &["claim", "file:a.rs", "--target", branch, "--json"],
                HOLDER_SESSION,
            )?;
            require_success(&claim, "claim against feature")?;
            claimed_reservation_id(&claim)?
        },
    };
    if !matches!(verb, UpstreamOperation::ClaimAfterRemoval) {
        observe_clean_holder(root)?;
        run_git(root, &["update-ref", "-d", &tracking])?;
    }
    exercise(root, &other, &holder)
}

#[test]
fn a_missing_upstream_keeps_the_previous_protection_of_an_unchanged_file() -> TestResult {
    for verb in [
        UpstreamOperation::Claim,
        UpstreamOperation::ClaimAfterRemoval,
        UpstreamOperation::Edit,
        UpstreamOperation::Drift,
    ] {
        with_missing_upstream(verb, UpstreamTarget::Main, |root, _, holder| {
            match verb {
                UpstreamOperation::ClaimAfterRemoval => {
                    assert_missing_upstream_overlap(root, holder)?;
                },
                UpstreamOperation::Claim => {
                    require_success(
                        &run_berth_with_session(
                            root,
                            &["check", "file:a.rs", "--json"],
                            WIDENING_SESSION,
                        )?,
                        "check a.rs",
                    )?;
                    claim_path(root, "a.rs", WIDENING_SESSION)?;
                },
                UpstreamOperation::Edit => {
                    require_success(
                        &run_pre_tool_use(
                            root,
                            &edit_payload(root, "a.rs", Some(WIDENING_SESSION)),
                        )?,
                        "edit a.rs",
                    )?;
                },
                UpstreamOperation::Drift => {
                    dirty_source(root, "a.rs")?;
                    require_success(
                        &run_berth_with_session(root, &["drift", "--json"], WIDENING_SESSION)?,
                        "reserve a.rs",
                    )?;
                    assert_single_widen(root, "a.rs");
                },
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn assert_missing_upstream_overlap(root: &Path, holder: &str) -> TestResult {
    for verb in ["check", "claim"] {
        let answer = blocked_file_answer(root, holder, verb, "a.rs")?;
        assert!(
            required_string(&answer, "/message", verb)?.contains(&format!("Reservation {holder}")),
            "{answer}"
        );
        assert!(
            required_array(&answer, "/presentation/blocks", verb)?
                .iter()
                .any(|block| {
                    block["detail"]
                        .as_str()
                        .is_some_and(|text| text.contains("a.rs") && text.contains(holder))
                }),
            "{answer}"
        );
    }
    Ok(())
}

fn changed_holder_without_upstream(
    verb: UpstreamOperation,
    upstream_target: UpstreamTarget,
) -> TestResult {
    for committed in [false, true] {
        with_missing_upstream(verb, upstream_target, |root, other, holder| {
            dirty_source(other, "a.rs")?;
            if committed {
                commit_actor_write(other, "a.rs")?;
            }
            match verb {
                UpstreamOperation::Claim | UpstreamOperation::ClaimAfterRemoval => {
                    assert_missing_upstream_overlap(root, holder)?;
                },
                UpstreamOperation::Edit => {
                    let output = run_pre_tool_use(
                        root,
                        &edit_payload(root, "a.rs", Some(WIDENING_SESSION)),
                    )?;
                    assert_eq!(output.status.code(), Some(2), "{output:?}");
                    assert_eq!(output.stdout, [] as [u8; 0]);
                    let refusal = String::from_utf8(output.stderr)?;
                    assert!(
                        refusal.contains("a.rs") && refusal.contains(&format!("--before {holder}")),
                        "{refusal}"
                    );
                },
                UpstreamOperation::Drift => {
                    dirty_source(root, "a.rs")?;
                    let output =
                        run_berth_with_session(root, &["drift", "--json"], WIDENING_SESSION)?;
                    assert_eq!(output.status.code(), Some(1), "{output:?}");
                    let answer = json_output(&output)?;
                    assert_eq!(answer["status"], "drift_collision", "{answer}");
                    let message = required_string(&answer, "/message", "drift")?;
                    assert!(
                        message.contains(&format!(
                            "could not widen to a.rs because foreign reservation(s) {holder} acquired an edit-blocking overlap"
                        )),
                        "{message}"
                    );
                },
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn a_missing_upstream_blocks_check_and_claim_for_a_changed_file() -> TestResult {
    changed_holder_without_upstream(UpstreamOperation::Claim, UpstreamTarget::Main)
}

#[test]
fn a_missing_upstream_blocks_edit_for_a_changed_file() -> TestResult {
    changed_holder_without_upstream(UpstreamOperation::Edit, UpstreamTarget::Main)
}

#[test]
fn a_missing_upstream_reports_drift_for_a_changed_file() -> TestResult {
    changed_holder_without_upstream(UpstreamOperation::Drift, UpstreamTarget::Main)
}

#[test]
fn a_missing_upstream_of_a_feature_branch_protects_a_changed_file() -> TestResult {
    changed_holder_without_upstream(UpstreamOperation::Claim, UpstreamTarget::Feature)?;
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::LocalFollower,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            assert_missing_upstream_overlap(root, holder)
        },
    )
}

#[test]
fn an_undo_frees_the_file_only_when_the_upstream_returns() -> TestResult {
    let upstream = "refs/remotes/origin/main";
    for committed in [false, true] {
        with_missing_upstream(
            UpstreamOperation::Claim,
            UpstreamTarget::Main,
            |root, other, holder| {
                dirty_source(other, "a.rs")?;
                if committed {
                    GIT.run_without_hooks(root, ["update-ref", upstream, "HEAD"]);
                    commit_actor_write(other, "a.rs")?;
                }
                assert_missing_upstream_overlap(root, holder)?;
                if committed {
                    GIT.run_without_hooks(root, ["update-ref", "-d", upstream]);
                    GIT.run_without_hooks(other, ["reset", "--hard", "main"]);
                } else {
                    GIT.run_without_hooks(other, ["restore", "a.rs"]);
                }
                dirty_source(other, "b.rs")?;
                assert_missing_upstream_overlap(root, holder)?;
                assert_file_blocked_by_holder(root, holder, "b.rs")?;
                GIT.run_without_hooks(root, ["update-ref", upstream, "HEAD"]);
                require_success(
                    &run_berth_with_session(
                        root,
                        &["check", "file:a.rs", "--json"],
                        WIDENING_SESSION,
                    )?,
                    "check the restored file",
                )?;
                claim_path(root, "a.rs", WIDENING_SESSION)?;
                Ok(())
            },
        )?;
    }
    Ok(())
}

#[test]
fn a_stacked_unit_can_edit_a_file_that_the_current_comparison_explains() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Main,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            commit_actor_write(other, "a.rs")?;
            assert_file_blocked_by_holder(root, holder, "a.rs")?;
            let directory = TempDir::new()?;
            let stacked = directory.path().join("stacked");
            GIT.add_worktree_without_hooks(root, &stacked, "stacked", "other");
            hook_repository::copy_configuration(root, &stacked)?;
            GIT.run_without_hooks(other, ["reset", "--hard", "main"]);
            assert_file_blocked_by_holder(&stacked, holder, "a.rs")?;
            GIT.run_without_hooks(other, ["reset", "--hard", "stacked"]);
            require_success(
                &run_berth_with_session(
                    &stacked,
                    &["check", "file:a.rs", "--json"],
                    WIDENING_SESSION,
                )?,
                "check the inherited commit after the holder returns to it",
            )
        },
    )
}

#[test]
fn a_missing_upstream_keeps_the_declaration_and_adds_later_files() -> TestResult {
    for (observe_first, return_to_start) in [(false, false), (true, false), (false, true)] {
        with_missing_upstream(
            UpstreamOperation::ClaimAfterRemoval,
            UpstreamTarget::Feature,
            |root, other, holder| {
                dirty_source(other, "a.rs")?;
                commit_actor_write(other, "a.rs")?;
                GIT.run_without_hooks(root, ["update-ref", "refs/heads/feature", "other"]);
                if observe_first {
                    assert_file_blocked_by_holder(root, holder, "a.rs")?;
                }
                if return_to_start {
                    GIT.run_without_hooks(other, ["reset", "--hard", "main"]);
                }
                dirty_source(other, "b.rs")?;
                assert_file_blocked_by_holder(root, holder, "a.rs")?;
                assert_file_blocked_by_holder(root, holder, "b.rs")
            },
        )?;
    }
    Ok(())
}

/// Give the upstream a commit outside the history of both local branches.
fn record_separate_upstream(root: &Path) -> TestResult<String> {
    let commit = GIT.output(
        root,
        ["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "upstream"],
    );
    require_success(&commit, "create the upstream commit")?;
    let commit = String::from_utf8(commit.stdout)?.trim().to_owned();
    let upstream = "refs/remotes/origin/feature";
    GIT.run_without_hooks(root, ["update-ref", upstream, &commit]);
    require_success(
        &run_berth(root, &["board", "--json"])?,
        "record the upstream commit",
    )?;
    GIT.run_without_hooks(root, ["update-ref", "-d", upstream]);
    let events = journal_events(root, "holder_merge_extent_observed");
    assert!(
        events
            .iter()
            .any(|event| event["extent"]["key"]["trunk"] == commit),
        "{events:?}"
    );
    Ok(commit)
}

#[test]
fn a_missing_recorded_commit_keeps_old_files_and_protects_new_files() -> TestResult {
    for recorded_change in [true, false] {
        with_missing_upstream(
            UpstreamOperation::Claim,
            UpstreamTarget::Feature,
            |root, other, holder| {
                if recorded_change {
                    dirty_source(other, "a.rs")?;
                    commit_actor_write(other, "a.rs")?;
                }
                let commit = record_separate_upstream(root)?;
                let (directory, object) = commit.split_at(2);
                fs::remove_file(root.join(".git/objects").join(directory).join(object))?;
                if recorded_change {
                    GIT.run_without_hooks(root, ["update-ref", "refs/heads/feature", "other"]);
                } else {
                    dirty_source(other, "a.rs")?;
                }
                assert_file_blocked_by_holder(root, holder, "a.rs")
            },
        )?;
    }
    Ok(())
}

#[test]
fn a_failed_holder_read_keeps_protection_after_an_undo() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Main,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            assert_file_blocked_by_holder(root, holder, "a.rs")?;
            GIT.run_without_hooks(other, ["restore", "a.rs"]);
            assert_file_blocked_by_holder(root, holder, "a.rs")?;
            let output = fail_holder_read(
                root,
                FailedRead::AllStatus,
                &["check", "file:a.rs", "--json"],
                &Value::Null,
            )?;
            assert_overlap_with_holder(&output, holder)?;
            Ok(())
        },
    )
}

#[test]
fn a_failed_recorded_commit_read_stops_check() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Feature,
        |root, other, _| {
            let commit = record_separate_upstream(root)?;
            GIT.run_without_hooks(root, ["update-ref", "refs/test/recorded", &commit]);
            dirty_source(other, "a.rs")?;
            let output = fail_holder_read(
                root,
                FailedRead::RecordedCommit,
                &["check", "file:a.rs", "--json"],
                &Value::Null,
            )?;
            assert_eq!(output.status.code(), Some(6), "{output:?}");
            let answer = json_output(&output)?;
            assert_eq!(answer["status"], "holder_unread", "{answer}");
            assert!(
                answer
                    .to_string()
                    .contains("injected recorded commit failure"),
                "{answer}"
            );
            Ok(())
        },
    )
}

#[test]
fn a_missing_local_and_remote_trunk_use_the_recorded_commit() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Main,
        |root, other, holder| {
            GIT.run_without_hooks(root, ["checkout", "--detach", "HEAD"]);
            GIT.run_without_hooks(root, ["update-ref", "-d", "refs/heads/main"]);
            dirty_source(other, "a.rs")?;
            assert_file_blocked_by_holder(root, holder, "a.rs")
        },
    )
}

#[test]
fn an_unresolved_target_records_one_extent_for_two_passes() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Feature,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            commit_actor_write(other, "a.rs")?;
            GIT.run_without_hooks(root, ["update-ref", "refs/heads/feature", "other"]);
            let before = operation_count(root, "holder_merge_extent_observed");
            assert_board_alert(root, "merge_extent_unavailable", holder)?;
            let output = run_berth(root, &["board", "--json"])?;
            require_success(&output, "repeat the board observation")?;
            let board = json_output(&output)?;
            let targets = required_array(&board, "/payload/data/targets", "board")?;
            let target = targets
                .iter()
                .find(|target| target["ref"] == "refs/heads/feature")
                .ok_or_else(|| failure("the board needs the feature target"))?;
            assert_eq!(target["commit"], "unresolved", "{board}");
            assert_eq!(
                target["reservations"],
                serde_json::json!([holder]),
                "{board}"
            );
            assert_eq!(operation_count(root, "release"), 0);
            assert_eq!(
                operation_count(root, "holder_merge_extent_observed"),
                before + 1
            );
            GIT.run_without_hooks(root, ["update-ref", "refs/remotes/origin/feature", "main"]);
            assert_file_blocked_by_holder(root, holder, "a.rs")
        },
    )
}

#[test]
fn a_run_without_work_stays_open_when_the_upstream_returns() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::ClaimAfterRemoval,
        UpstreamTarget::Feature,
        |root, _, holder| {
            assert_file_blocked_by_holder(root, holder, "a.rs")?;
            GIT.run_without_hooks(root, ["update-ref", "refs/remotes/origin/feature", "main"]);
            let output = run_berth(root, &["board", "--json"])?;
            require_success(&output, "observe the restored upstream")?;
            let board = json_output(&output)?;
            assert!(
                required_array(&board, "/payload/data/targets", "board")?
                    .iter()
                    .any(|target| target["ref"] == "refs/heads/feature"
                        && target["reservations"] == serde_json::json!([holder])),
                "{board}"
            );
            assert_eq!(operation_count(root, "release"), 0);
            Ok(())
        },
    )
}

#[test]
fn an_undo_during_an_upstream_outage_keeps_the_incursion_open() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Main,
        |root, other, _| {
            dirty_source(other, "a.rs")?;
            claim_path(root, "seed.rs", WIDENING_SESSION)?;
            let payload = begin_bash(root, WIDENING_SESSION)?;
            dirty_source(root, "a.rs")?;
            assert_states_an_incursion(&run_post_tool_use(root, &payload)?)?;
            assert_eq!(operation_count(root, "incursion"), 1);
            GIT.run_without_hooks(other, ["restore", "a.rs"]);
            GIT.run_without_hooks(root, ["restore", "a.rs"]);
            let output = run_berth(root, &["board", "--json"])?;
            require_success(&output, "check the open incursion")?;
            let board = json_output(&output)?;
            assert_eq!(
                required_array(
                    &board,
                    "/payload/data/outstanding_incursions/entries",
                    "board"
                )?
                .len(),
                1,
                "{board}"
            );
            assert_eq!(operation_count(root, "resolve_incursion"), 0);
            Ok(())
        },
    )
}

#[test]
fn a_missing_upstream_keeps_both_files_after_a_partial_local_merge() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Feature,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            commit_actor_write(other, "a.rs")?;
            commit_fixture_file(other, "b.rs")?;
            assert_missing_upstream_overlap(root, holder)?;
            GIT.run_without_hooks(root, ["update-ref", "refs/heads/feature", "other^"]);
            assert_missing_upstream_overlap(root, holder)?;
            assert_file_blocked_by_holder(root, holder, "b.rs")
        },
    )
}

fn blocked_file_answer(root: &Path, holder: &str, verb: &str, file: &str) -> TestResult<Value> {
    let output = run_berth_with_session(
        root,
        &[verb, &format!("file:{file}"), "--json"],
        WIDENING_SESSION,
    )?;
    assert_overlap_with_holder(&output, holder)
}

fn assert_overlap_with_holder(output: &Output, holder: &str) -> TestResult<Value> {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let answer = json_output(output)?;
    assert_eq!(answer["status"], "blocked_by_overlap", "{answer}");
    let blockers = serde_json::json!([holder]);
    assert_eq!(answer["blocked_by"], blockers, "{answer}");
    Ok(answer)
}

fn assert_file_blocked_by_holder(root: &Path, holder: &str, file: &str) -> TestResult {
    blocked_file_answer(root, holder, "check", file)?;
    Ok(())
}

#[test]
fn a_missing_upstream_keeps_protection_after_a_local_merge() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Feature,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            commit_actor_write(other, "a.rs")?;
            assert_missing_upstream_overlap(root, holder)?;
            GIT.run_without_hooks(root, ["update-ref", "refs/heads/feature", "other"]);
            assert_missing_upstream_overlap(root, holder)?;
            dirty_source(other, "b.rs")?;
            assert_file_blocked_by_holder(root, holder, "b.rs")?;
            assert_missing_upstream_overlap(root, holder)
        },
    )
}

#[test]
fn a_missing_upstream_keeps_the_cache_valid_when_the_ref_returns() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Feature,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            commit_actor_write(other, "a.rs")?;
            assert_file_blocked_by_holder(root, holder, "a.rs")?;
            GIT.run_without_hooks(other, ["checkout", "-q", "feature"]);
            commit_fixture_file(other, "c.rs")?;
            GIT.run_without_hooks(other, ["checkout", "-q", "other"]);
            GIT.run_without_hooks(other, ["merge", "--no-edit", "feature"]);
            assert_file_blocked_by_holder(root, holder, "a.rs")?;
            GIT.run_without_hooks(root, ["update-ref", "refs/remotes/origin/feature", "main"]);
            assert_file_blocked_by_holder(root, holder, "c.rs")
        },
    )
}

#[test]
fn a_missing_upstream_keeps_retained_work_after_a_failed_read() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Feature,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            commit_actor_write(other, "a.rs")?;
            assert_file_blocked_by_holder(root, holder, "a.rs")?;
            let board = fail_holder_read(
                root,
                FailedRead::AllStatus,
                &["board", "--json"],
                &Value::Null,
            )?;
            require_success(&board, "record the failed holder read")?;
            let events = journal_events(root, "holder_merge_extent_observed");
            assert!(
                events.iter().any(|event| {
                    event["extent"]["status"] == "unavailable"
                        && event["extent"]["retained_evidence"]["status"] == "protected"
                        && event["reservations"][0]["reservation_id"] == holder
                }),
                "{events:?}"
            );
            GIT.run_without_hooks(root, ["update-ref", "refs/heads/feature", "other"]);
            assert_file_blocked_by_holder(root, holder, "a.rs")
        },
    )
}

#[test]
fn a_missing_upstream_protects_a_claim_branch_the_holder_left() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Feature,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            commit_actor_write(other, "a.rs")?;
            GIT.run_without_hooks(other, ["checkout", "-q", "--detach", "main"]);
            assert_file_blocked_by_holder(root, holder, "a.rs")?;
            GIT.run_without_hooks(root, ["update-ref", "refs/heads/feature", "other"]);
            assert_file_blocked_by_holder(root, holder, "a.rs")
        },
    )
}

#[test]
fn a_missing_upstream_protects_a_commit_merged_before_the_next_pass() -> TestResult {
    with_missing_upstream(
        UpstreamOperation::Claim,
        UpstreamTarget::Feature,
        |root, other, holder| {
            dirty_source(other, "a.rs")?;
            commit_actor_write(other, "a.rs")?;
            GIT.run_without_hooks(root, ["update-ref", "refs/heads/feature", "other"]);
            assert_file_blocked_by_holder(root, holder, "a.rs")
        },
    )
}

#[test]
fn check_and_claim_refuse_an_unread_target() -> TestResult {
    for (verb, call) in [
        ("check", FailedRead::CatFile),
        ("claim", FailedRead::Configuration),
    ] {
        let peer = UnreadPeer::new("seed.rs")?;
        peer.change_holder_file()?;
        let output = fail_holder_read(
            peer.repository.path(),
            call,
            &[verb, "file:taken.rs", "--json"],
            &Value::Null,
        )?;
        assert_eq!(output.status.code(), Some(6), "{output:?}");
        let answer = json_output(&output)?;
        assert_eq!(answer["status"], "holder_unread");
        let message = required_string(&answer, "/message", "target refusal")?;
        assert!(
            message.contains("taken.rs") && message.contains("did not permit this change"),
            "{message}"
        );
        assert!(
            answer.to_string().contains(&failed_command(call)),
            "{answer}"
        );
        peer.assert_seed_only()?;
    }
    Ok(())
}

#[test]
fn edit_refuses_an_unread_target() -> TestResult {
    let peer = UnreadPeer::new("seed.rs")?;
    peer.change_holder_file()?;
    let root = peer.repository.path();
    let payload = edit_payload(root, "taken.rs", Some(WIDENING_SESSION));
    let output = fail_holder_read(
        root,
        FailedRead::Upstream,
        &["hook", "pre-tool-use"],
        &payload,
    )?;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let refusal = String::from_utf8(output.stderr)?;
    for expected in [
        "git for-each-ref at ",
        "taken.rs",
        "other",
        "injected",
        "did not permit this change",
        "If the error stays, check the target branch and the branch configuration in Git.",
    ] {
        assert!(refusal.contains(expected), "{refusal}");
    }
    peer.assert_seed_only()
}

fn test_path() -> TestResult<OsString> {
    std::env::var_os("PATH").ok_or_else(|| failure("test PATH should exist"))
}

/// The `PATH` of the test with one directory before all others.
fn path_with_first(directory: &Path) -> TestResult<OsString> {
    Ok(std::env::join_paths(
        std::iter::once(directory.to_path_buf()).chain(std::env::split_paths(&test_path()?)),
    )?)
}

fn git_binary() -> TestResult<String> {
    let git = std::env::split_paths(&test_path()?)
        .map(|directory| directory.join("git"))
        .find(|candidate| {
            candidate.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
        .ok_or_else(|| failure("executable git should exist on PATH"))?;
    Ok(git
        .to_str()
        .ok_or_else(|| failure("git path should be UTF-8"))?
        .to_owned())
}

struct AmbiguityHookOutput {
    repository_root:        PathBuf,
    output:                 Output,
    actual_reservation_ids: Vec<String>,
    corpus_reservation_ids: Vec<String>,
}

fn ambiguous_first_touch_hook() -> TestResult<AmbiguityHookOutput> {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let older = run_berth_with_session(
        repository.path(),
        &["claim", "tree:shared", "--json"],
        AMBIGUITY_SESSION,
    )?;
    require_success(&older, "older first-touch candidate")?;
    let newer = run_berth_with_session(
        repository.path(),
        &["claim", "file:shared/child.rs", "--json"],
        AMBIGUITY_SESSION,
    )?;
    require_success(&newer, "newer first-touch candidate")?;
    if repository.path().join(SESSION_MAPPING_PATH).exists() {
        fs::remove_file(repository.path().join(SESSION_MAPPING_PATH))?;
    }
    let output = run_pre_tool_use(
        repository.path(),
        &corpus_edit_payload(
            "test_pre_edit_renders_an_ambiguous_first_touch_from_the_engine_message",
            repository.path(),
            "shared/child.rs",
            Some(AMBIGUITY_SESSION),
        )?,
    )?;
    let actual_reservation_ids = [older, newer]
        .iter()
        .map(json_output)
        .collect::<TestResult<Vec<_>>>()?
        .iter()
        .map(|envelope| required_string(envelope, "/reservations/0", "first-touch candidate"))
        .map(|reservation_id| reservation_id.map(str::to_owned))
        .collect::<TestResult<Vec<_>>>()?;
    let corpus =
        corpus_entry("test_pre_edit_renders_an_ambiguous_first_touch_from_the_engine_message")?;
    let corpus_reservation_ids = required_array(
        corpus,
        "/engine_responses/check/body/reservations",
        "ambiguity corpus entry",
    )?
    .iter()
    .map(|reservation_id| {
        reservation_id
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| failure("corpus reservation id should be text"))
    })
    .collect::<TestResult<Vec<_>>>()?;
    Ok(AmbiguityHookOutput {
        repository_root: repository.path().canonicalize()?,
        output,
        actual_reservation_ids,
        corpus_reservation_ids,
    })
}

fn create_stale_session_mapping(repository: &TempDir, session_id: &str) -> TestResult {
    let mapped = run_berth_with_session(
        repository.path(),
        &["claim", "file:mapped.rs", "--run", FIRST_RUN, "--json"],
        session_id,
    )?;
    require_success(&mapped, "mapped claim")?;
    let envelope = json_output(&mapped)?;
    let reservation_id =
        required_string(&envelope, "/payload/data/reservation_id", "mapped claim")?;
    let mapping_path = repository.path().join(SESSION_MAPPING_PATH);
    let stale_mapping = fs::read(&mapping_path)?;
    let released = run_berth(repository.path(), &["release", reservation_id, "--json"])?;
    fixtures::assert_integrated(&released);
    let settled = run_berth(repository.path(), &["board", "--json"])?;
    require_success(&settled, "settle mapped reservation")?;
    let stale_mapping = stale_session_index::without_journal_position(&stale_mapping)
        .ok_or_else(|| failure("index without a journal position"))?;
    fs::write(mapping_path, stale_mapping)?;
    Ok(())
}

#[test]
fn board_names_the_journal_and_unknown_reservation() -> TestResult {
    let repository = typed_replay_failure_repository()?;
    let board = run_berth(repository.path(), &["board", "--json"])?;
    assert_eq!(board.status.code(), Some(4));
    let journal = repository.path().canonicalize()?.join(JOURNAL_PATH);
    assert_eq!(
        json_output(&board)?["message"],
        format!(
            "reservation replay failed for {}: journal operation names unknown reservation {UNKNOWN_RESERVATION_ID}. Review the journal. If the retained order is invalid and you can discard it, run `cargo-berth init --reinitialize-after-review --json`.",
            journal.display()
        )
    );
    Ok(())
}

fn replay_journal(repository: &TempDir) -> TestResult<CorpusIdentifier> {
    Ok(CorpusIdentifier {
        observed: repository
            .path()
            .canonicalize()?
            .join(JOURNAL_PATH)
            .display()
            .to_string(),
        frozen:   "/ledger/journal".to_owned(),
    })
}

fn typed_replay_failure_repository() -> TestResult<TempDir> {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let seed = run_berth(
        repository.path(),
        &["claim", "file:seed.rs", "--run", FIRST_RUN, "--json"],
    )?;
    require_success(&seed, "replay fixture seed")?;
    append_unknown_release(repository.path())?;
    let projection_path = repository.path().join(PROJECTION_PATH);
    if projection_path.exists() {
        fs::remove_file(projection_path)?;
    }
    Ok(repository)
}

fn unreadable_ledger_repository() -> TestResult<TempDir> {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let mut journal = OpenOptions::new()
        .append(true)
        .open(repository.path().join(JOURNAL_PATH))?;
    journal.write_all(CORRUPT_JOURNAL_RECORD)?;
    let projection_path = repository.path().join(PROJECTION_PATH);
    if projection_path.exists() {
        fs::remove_file(projection_path)?;
    }
    Ok(repository)
}

fn append_unknown_release(repository_root: &Path) -> TestResult {
    append_operation(
        repository_root,
        serde_json::json!({
            "op": "release",
            "reservation_id": UNKNOWN_RESERVATION_ID,
            "disposition": {"kind": "integrated"},
        }),
    )
}

/// Append one journal record with the fields of `event`.
fn append_operation(repository_root: &Path, mut event: Value) -> TestResult {
    let journal_path = repository_root.join(JOURNAL_PATH);
    let previous = last_journal_event(repository_root);
    let generation = previous["projection_generation"]
        .as_u64()
        .ok_or_else(|| failure("journal generation should be numeric"))?
        + 1;
    event["schema_version"] = previous["schema_version"].clone();
    event["event_id"] = Uuid::now_v7().to_string().into();
    event["actor"] = previous["actor"].clone();
    event["at"] = previous["at"].clone();
    event["projection_generation"] = generation.into();
    let mut journal = OpenOptions::new().append(true).open(journal_path)?;
    serde_json::to_writer(&mut journal, &event)?;
    journal.write_all(b"\n")?;
    Ok(())
}

/// Compare one pre-edit corpus entry's frozen recovery against real hook output.
///
/// Only the rejection kind and the recovery actions are a contract the corpus and
/// this engine share. The corpus also froze the retired shell front end's heading
/// sentence, which the engine now writes for itself, so the headings are
/// deliberately not compared here; `coordination_identity_rejection_emits_its_recovery`
/// covers the sentence the engine states instead.
fn assert_pre_edit_corpus_recovery(
    output: &Output,
    corpus_entry_name: &str,
    fixture_roots: &[(&str, &Path)],
) -> TestResult {
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let actual = String::from_utf8(output.stderr.clone())?;
    let frozen = corpus_expected_stderr(corpus_entry_name)?;
    let rejection_kind = frozen_rejection_kind(&frozen, corpus_entry_name)?;
    if !actual.contains(rejection_kind) {
        return Err(failure(format!(
            "{corpus_entry_name} should name rejection kind {rejection_kind:?}: {actual:?}"
        )));
    }
    let expected_actions = frozen_recovery_actions(&frozen, fixture_roots);
    if expected_actions.is_empty() {
        return Err(failure(format!(
            "{corpus_entry_name} should freeze at least one recovery action"
        )));
    }
    let expected_action_list = expected_actions
        .iter()
        .map(|action| format!("`{action}`"))
        .collect::<Vec<_>>()
        .join(" or ");
    if actual.contains(&expected_action_list) {
        return Ok(());
    }
    Err(failure(format!(
        "{corpus_entry_name} changed its frozen recovery actions:\nexpected={expected_action_list:?}\nactual={actual:?}"
    )))
}

fn frozen_rejection_kind<'frozen>(
    frozen: &'frozen str,
    corpus_entry_name: &str,
) -> TestResult<&'frozen str> {
    frozen
        .split_once("coordination identity ")
        .and_then(|(_, remainder)| remainder.split_whitespace().next())
        .ok_or_else(|| {
            failure(format!(
                "{corpus_entry_name} should freeze a coordination identity rejection kind"
            ))
        })
}

/// The commands one frozen refusal offers, restated in this crate's quoting.
fn frozen_recovery_actions(frozen: &str, fixture_roots: &[(&str, &Path)]) -> Vec<String> {
    frozen
        .split('`')
        .skip(1)
        .step_by(2)
        .map(|action| {
            requote_frozen_action(action, fixture_roots).replace(
                "cargo-berth check --json -- ",
                "cargo-berth check --json --path ",
            )
        })
        .collect()
}

/// Restate one frozen recovery argv in this crate's quoting convention.
///
/// The corpus quotes every argv token, because the retired shell front end rendered
/// them that way. This crate quotes a token only when it needs one, so the two agree
/// on the command and differ only on its spelling. Re-quoting the frozen tokens here
/// states that difference instead of discarding it: a token whose spelling the crate
/// would change is still compared, so a real quoting regression fails.
fn requote_frozen_action(action: &str, fixture_roots: &[(&str, &Path)]) -> String {
    frozen_argv_tokens(action)
        .into_iter()
        .map(|token| match token {
            FrozenArgvToken::Literal(literal) => literal.to_owned(),
            FrozenArgvToken::Quoted(quoted) => {
                shell_quote(&resolve_fixture_root(quoted, fixture_roots))
            },
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn frozen_argv_tokens(action: &str) -> Vec<FrozenArgvToken<'_>> {
    let mut tokens = Vec::new();
    let mut remainder = action;
    loop {
        remainder = remainder.trim_start();
        if remainder.is_empty() {
            return tokens;
        }
        if let Some(quoted) = remainder.strip_prefix('\'') {
            let Some((token, tail)) = quoted.split_once('\'') else {
                tokens.push(FrozenArgvToken::Literal(remainder));
                return tokens;
            };
            tokens.push(FrozenArgvToken::Quoted(token));
            remainder = tail;
        } else {
            let (token, tail) = remainder.split_once(' ').unwrap_or((remainder, ""));
            tokens.push(FrozenArgvToken::Literal(token));
            remainder = tail;
        }
    }
}

/// Replace one frozen fixture-root alias with the scratch path it stands for.
fn resolve_fixture_root(token: &str, fixture_roots: &[(&str, &Path)]) -> String {
    fixture_roots
        .iter()
        .find(|(alias, _)| *alias == token)
        .map_or_else(
            || token.to_owned(),
            |(_, root)| root.to_string_lossy().into_owned(),
        )
}

/// This crate's argv quoting rule, restated as an independent oracle.
///
/// `coordination_identity.rs::shell_quote` leaves a non-empty token bare when every
/// character is ASCII alphanumeric or one of `-_/.:=@%+`, and single-quotes it
/// otherwise, escaping any embedded quote.
fn shell_quote(argument: &str) -> String {
    if !argument.is_empty()
        && argument.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    '-' | '_' | '/' | '.' | ':' | '=' | '@' | '%' | '+'
                )
        })
    {
        argument.to_owned()
    } else {
        format!("'{}'", argument.replace('\'', "'\\''"))
    }
}

fn assert_engine_authored_refusal(
    output: &Output,
    expected_summary: &str,
    expected_detail: &str,
    context: &str,
) -> TestResult {
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    let refusal = String::from_utf8(output.stderr.clone())?;
    if refusal.contains(RETIRED_MISSING_PRESENTATION_DIAGNOSTIC) {
        return Err(failure(format!(
            "{context} reached the user as the hook's own diagnostic instead of the engine's message: {refusal:?}"
        )));
    }
    if !refusal.starts_with(expected_summary) {
        return Err(failure(format!(
            "{context} should open with the engine's own summary {expected_summary:?}: {refusal:?}"
        )));
    }
    if refusal.contains(expected_detail) {
        return Ok(());
    }
    Err(failure(format!(
        "{context} should carry the engine's own message {expected_detail:?}: {refusal:?}"
    )))
}

fn assert_fail_open_sentence_stated_once(output: &Output, context: &str) -> TestResult {
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stderr, [] as [u8; 0]);
    let notice: Value = serde_json::from_slice(&output.stdout)?;
    let system_message = required_string(&notice, "/systemMessage", context)?;
    let detail = edit_context(&notice)?;
    assert!(detail.starts_with(FAIL_OPEN_SENTENCE), "{notice}");
    assert!(
        detail.contains("cargo-berth check failed. journal replay failed:")
            || detail.contains("REPLAY HARD STOP:"),
        "{notice}"
    );
    let occurrences = system_message.matches(FAIL_OPEN_SENTENCE).count()
        + detail.matches(FAIL_OPEN_SENTENCE).count();
    if occurrences == 1 {
        return Ok(());
    }
    Err(failure(format!(
        "{context} should state the fail-open sentence once, stated it {occurrences} time(s): systemMessage={system_message:?} additionalContext={detail:?}"
    )))
}

fn assert_refused_for_scope(output: &Output, scope: &str, context: &str) -> TestResult {
    assert_eq!(output.stdout, [] as [u8; 0]);
    let refusal = String::from_utf8(output.stderr.clone())?;
    if output.status.code() != Some(2) {
        return Err(failure(format!(
            "{context} should still be checked, exited with {:?}: {refusal:?}",
            output.status.code()
        )));
    }
    if refusal.contains(scope) {
        return Ok(());
    }
    Err(failure(format!(
        "{context} should be refused for {scope:?}: {refusal:?}"
    )))
}

fn assert_refusal_states(output: &Output, reason: &str, context: &str) -> TestResult {
    let refusal = String::from_utf8(output.stderr.clone())?;
    if output.status.code() == Some(2) && refusal.contains(reason) {
        return Ok(());
    }
    Err(failure(format!(
        "{context} should refuse stating {reason:?}, exited with {:?}: {refusal:?}",
        output.status.code()
    )))
}

/// The hook never coordinated one named scope, whatever the payload spelled.
fn assert_no_scope_was_claimed(output: &Output, scope: &str, context: &str) -> TestResult {
    let answer = String::from_utf8(output.stderr.clone())?;
    if answer.contains(scope) {
        return Err(failure(format!(
            "{context} was answered as {scope:?}, a path the payload never named: {answer:?}"
        )));
    }
    Ok(())
}

/// No scope the hook forms may carry a parent component, whatever the payload named.
///
/// The refusal prose quotes `<paths...>` in its answer commands, so this reads only the
/// scope tokens the engine printed and never the sentences around them.
fn assert_no_parent_component_was_claimed(output: &Output) -> TestResult {
    let refusal = String::from_utf8(output.stderr.clone())?;
    let claimed_scope = refusal
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|token| token.starts_with("file:") || token.starts_with("tree:"))
        .find(|token| token.split('/').any(|component| component == ".."));
    claimed_scope.map_or_else(
        || Ok(()),
        |scope| {
            Err(failure(format!(
                "a hook answer named the scope {scope:?}, which carries a parent component"
            )))
        },
    )
}

fn corpus_expected_stderr(entry_name: &str) -> TestResult<String> {
    let entry = corpus_entry(entry_name)?;
    Ok(required_string(entry, "/expected/stderr", entry_name)?.to_owned())
}

fn corpus_expected_permission_reason(entry_name: &str) -> TestResult<String> {
    let entry = corpus_entry(entry_name)?;
    let stdout = required_string(entry, "/expected/stdout", entry_name)?;
    let notice: Value = serde_json::from_str(stdout)?;
    Ok(required_string(
        &notice,
        "/hookSpecificOutput/permissionDecisionReason",
        entry_name,
    )?
    .to_owned())
}

fn corpus_entry(entry_name: &str) -> TestResult<&'static Value> {
    let corpus = parsed_corpus()?;
    required_array(corpus, "/entries", "front-end corpus")?
        .iter()
        .find(|entry| entry["name"] == entry_name)
        .ok_or_else(|| failure(format!("missing corpus entry {entry_name}")))
}

fn parsed_corpus() -> TestResult<&'static Value> {
    static CORPUS: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    let corpus =
        CORPUS.get_or_init(|| serde_json::from_str(FRONT_END_CORPUS_JSON).unwrap_or(Value::Null));
    if corpus.is_object() {
        Ok(corpus)
    } else {
        Err(failure("front-end corpus should parse as an object"))
    }
}

fn edit_payload(repository_root: &Path, relative_path: &str, session_id: Option<&str>) -> Value {
    let file_path = repository_root.join(relative_path);
    let mut payload = serde_json::json!({
        "tool_name": "Edit",
        "cwd": repository_root,
        "tool_input": {"file_path": file_path},
    });
    if let Some(session_id) = session_id {
        payload["session_id"] = Value::String(session_id.to_owned());
    }
    payload
}

fn corpus_edit_payload(
    entry_name: &str,
    repository_root: &Path,
    relative_path: &str,
    session_id: Option<&str>,
) -> TestResult<Value> {
    let mut payload = corpus_entry(entry_name)?["harness_payload"].clone();
    let payload_object = payload
        .as_object_mut()
        .ok_or_else(|| failure(format!("{entry_name} harness payload should be an object")))?;
    payload_object.insert(
        "cwd".to_owned(),
        Value::String(repository_root.to_string_lossy().into_owned()),
    );
    match session_id {
        Some(session_id) => {
            payload_object.insert(
                "session_id".to_owned(),
                Value::String(session_id.to_owned()),
            );
        },
        None => {
            payload_object.remove("session_id");
        },
    }
    payload["tool_input"]["file_path"] = Value::String(
        repository_root
            .join(relative_path)
            .to_string_lossy()
            .into_owned(),
    );
    Ok(payload)
}

fn run_pre_tool_use(repository_root: &Path, payload: &Value) -> TestResult<Output> {
    spawn_pre_tool_use(repository_root, payload, &AmbientHarnessSession::Absent)
}

/// With `CARGO_BERTH_BYPASS=1`, the hook skips the check and records the bypass in the journal.
#[test]
fn pre_tool_use_honors_the_environment_bypass_and_records_it() -> TestResult<()> {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let payload = edit_payload(repository.path(), "src/lib.rs", Some("bypass-session"));
    // The bypass can exit before it reads stdin, so supply an owned input file.
    let input = repository.path().join(".git/bypass-payload.json");
    fs::write(&input, serde_json::to_vec(&payload)?)?;
    let output = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["hook", "pre-tool-use"])
        .current_dir(repository.path())
        .env("CARGO_BERTH_BYPASS", "1")
        .env_remove("CARGO_BERTH_RUN")
        .env_remove(SESSION_ENVIRONMENT)
        .stdin(Stdio::from(fs::File::open(input)?))
        .output()?;

    assert!(output.status.success(), "{output:?}");
    let notice: Value = serde_json::from_slice(&output.stdout)?;
    assert_bypass_notice(&notice, JOURNAL_BYPASS_AUDIT)?;
    let bypass = journal_events(repository.path(), "bypass")
        .into_iter()
        .next()
        .ok_or_else(|| failure("the bypass should be journalled"))?;
    assert_eq!(bypass["action"], "editing");
    assert_eq!(bypass["cause"]["kind"], "environment_override");
    Ok(())
}

fn spawn_pre_tool_use(
    repository_root: &Path,
    payload: &Value,
    ambient_session: &AmbientHarnessSession<'_>,
) -> TestResult<Output> {
    spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        repository_root,
        "pre-tool-use",
        &serde_json::to_vec(payload)?,
        ambient_session,
    )
}

/// Run the pre-edit hook under a coordination run the caller names for itself.
///
/// The harness never sets this variable; a second run inside one checkout arises only
/// when a caller presents one, which is the situation the hook is being held to here.
fn spawn_pre_tool_use_with_run(
    repository_root: &Path,
    payload: &Value,
    coordination_run_id: &str,
) -> TestResult<Output> {
    spawn_tool_use_with_run(
        repository_root,
        payload,
        coordination_run_id,
        "pre-tool-use",
    )
}

fn spawn_tool_use_with_run(
    repository_root: &Path,
    payload: &Value,
    coordination_run_id: &str,
    event: &str,
) -> TestResult<Output> {
    let mut child = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["hook", event])
        .current_dir(repository_root)
        .env("CARGO_BERTH_RUN", coordination_run_id)
        .env_remove(SESSION_ENVIRONMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut piped_stdin = child
        .stdin
        .take()
        .ok_or_else(|| failure("hook stdin should be piped"))?;
    piped_stdin.write_all(&serde_json::to_vec(payload)?)?;
    drop(piped_stdin);
    Ok(child.wait_with_output()?)
}

fn add_worktree(repository: &TempDir, name: &str) -> TestResult<(TempDir, PathBuf)> {
    let (directory, root) = add_worktree_without_configuration(repository, name)?;
    hook_repository::copy_configuration(repository.path(), &root)?;
    Ok((directory, root))
}

/// Add a linked worktree exactly as `git worktree add` leaves it: without the untracked
/// configuration file.
fn add_worktree_without_configuration(
    repository: &TempDir,
    name: &str,
) -> TestResult<(TempDir, PathBuf)> {
    let directory = TempDir::new()?;
    let root = directory.path().join(name);
    GIT.add_worktree_without_hooks(repository.path(), &root, name, "HEAD");
    Ok((directory, root))
}

/// Defer `path` behind `holder_id` under only the Claude Code session, in one claim.
fn defer_claim_with_claude_code_session(
    repository_root: &Path,
    path: &str,
    holder_id: &str,
    session_id: &str,
) -> TestResult<Output> {
    let arguments = [
        "claim",
        path,
        "--defer",
        holder_id,
        "--why",
        "apply a one-line fix",
        "--overlap-why",
        "the integration order is not known yet",
        "--json",
    ];
    run_berth_with_claude_code_session(repository_root, &arguments, session_id)
}

/// Read one reference's current commit, the way the corpus identifiers are restated from it.
fn git_revision(repository_root: &Path, reference: &str) -> TestResult<String> {
    let output = git_command(BERTH_EXECUTABLE)
        .args(["rev-parse", reference])
        .current_dir(repository_root)
        .output()?;
    require_success(&output, "git rev-parse")?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn assert_hook_output(output: &Output, exit_code: i32, stdout: &[u8], stderr: &[u8]) -> TestResult {
    if output.status.code() == Some(exit_code) && output.stdout == stdout && output.stderr == stderr
    {
        Ok(())
    } else {
        Err(failure(format!(
            "unexpected hook output: code={:?} stdout={:?} stderr={:?}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}

/// One identifier a real run produced, beside the identifier the corpus froze for it.
struct CorpusIdentifier {
    observed: String,
    frozen:   String,
}

/// One `PostToolUse` hook run that entered foreign reservations, kept readable after it.
struct IncursionAfterBash {
    output:                  Output,
    straying_reservation_id: String,
    incidents:               Vec<ObservedIncursion>,
    straying_root:           PathBuf,
    repository:              TempDir,
}

impl IncursionAfterBash {
    /// Answer every reported incident, so the board records it instead of holding it open.
    ///
    /// The corpus froze what each hook says once an incursion has been answered, which is a
    /// different state from never having entered a foreign reservation at all: the incident
    /// stays on the board under its recorded answers, and the hook stops repeating the stop
    /// instruction for it.
    fn record_every_incursion(&self) -> TestResult {
        hook_evidence_templates::record_incursions(
            &self.straying_root,
            &self.straying_reservation_id,
            &self.incidents,
        )
    }

    /// Report the next Bash call from the same worktree and session.
    fn report_another_bash_call(&self) -> TestResult<Output> {
        run_post_tool_use(
            &self.straying_root,
            &bash_payload(&self.straying_root, INCURSION_SESSION),
        )
    }

    /// Repeat the Bash call until it leaves a quiet note. The first call can state an incursion,
    /// and the call after it saves the drift fingerprint again. The note of a call does not apply
    /// after such a change.
    fn repeat_until_noted(&self) -> TestResult {
        for _ in 0..3 {
            self.report_another_bash_call()?;
        }
        assert_eq!(quiet_notes(self.repository.path())?.len(), 1);
        Ok(())
    }

    /// The next answer comes from a complete check, which reads the damaged journal.
    fn assert_checked_again(&self) -> TestResult {
        damage_journal(self.repository.path())?;
        assert_unreadable_journal_is_stated(&self.report_another_bash_call()?)
    }

    /// The corpus names the straying reservation, each foreign holder and each incident.
    fn corpus_identifiers(&self) -> Vec<CorpusIdentifier> {
        let mut identifiers = vec![CorpusIdentifier {
            observed: self.straying_reservation_id.clone(),
            frozen:   "reservation-straying".to_owned(),
        }];
        for (index, incident) in self.incidents.iter().enumerate() {
            identifiers.push(CorpusIdentifier {
                observed: incident.foreign_reservation_id.clone(),
                frozen:   format!("foreign-{index}"),
            });
            identifiers.push(CorpusIdentifier {
                observed: incident.incident_id.clone(),
                frozen:   format!("incident-{index}"),
            });
        }
        identifiers
    }
}

/// One released reservation whose worktree is gone, so the board reports it outstanding.
struct ObservedOrphan {
    reservation_id: String,
    protected_tip:  String,
}

/// Whether an orphaned reservation's commits can still be reached at all.
///
/// The board offers a different answer for each: work whose commit survives is recovered
/// into a replacement worktree, and work whose commit is gone can only be retired or
/// abandoned. The corpus froze one session-start entry for each.
#[derive(Clone, Copy)]
enum OrphanedCommitAvailability {
    /// The branch and retention reference still reach the protected tip.
    Available,
    /// Nothing in the repository reaches the protected tip any more.
    Unavailable,
}

/// A repository whose board reports orphaned outstanding reservations.
struct OrphanedReservations {
    repository: TempDir,
    orphans:    Vec<ObservedOrphan>,
    worktrees:  TempDir,
}

impl OrphanedReservations {
    fn corpus_identifiers_for(&self, entry_name: &str) -> TestResult<Vec<CorpusIdentifier>> {
        let entry = corpus_entry(entry_name)?;
        let frozen = required_array(
            entry,
            "/engine_responses/board/body/payload/data/alerts/entries",
            entry_name,
        )?;
        if frozen.len() != self.orphans.len() {
            return Err(failure(format!(
                "{entry_name} froze {} orphans, the fixture produced {}",
                frozen.len(),
                self.orphans.len()
            )));
        }
        frozen
            .iter()
            .zip(self.orphans.iter())
            .map(|(frozen, observed)| {
                Ok([
                    CorpusIdentifier {
                        observed: observed.reservation_id.clone(),
                        frozen:   required_string(frozen, "/reservation_id", "frozen orphan")?
                            .to_owned(),
                    },
                    CorpusIdentifier {
                        observed: observed.protected_tip.clone(),
                        frozen:   required_string(frozen, "/protected_tip", "frozen orphan")?
                            .to_owned(),
                    },
                ])
            })
            .collect::<TestResult<Vec<_>>>()
            .map(|identifiers| identifiers.into_iter().flatten().collect())
    }
}

/// Drive one Bash call that enters `path_count` foreign reservations.
fn incursion_after_bash(path_count: usize) -> TestResult<IncursionAfterBash> {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let hook_evidence_templates::IncursionObservation {
        output,
        straying_reservation_id,
        incidents,
        straying_root,
    } = hook_evidence_templates::prepare_incursion(repository.path(), path_count)?;
    Ok(IncursionAfterBash {
        output,
        straying_reservation_id,
        incidents,
        straying_root,
        repository,
    })
}

/// Release `count` reservations whose worktrees then disappear, orphaning each.
fn orphaned_reservations(count: usize) -> TestResult<OrphanedReservations> {
    orphaned_reservations_with(count, OrphanedCommitAvailability::Available)
}

/// Release `count` reservations whose worktrees disappear, keeping or losing their commits.
fn orphaned_reservations_with(
    count: usize,
    availability: OrphanedCommitAvailability,
) -> TestResult<OrphanedReservations> {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let worktrees = TempDir::new()?;
    let mut orphans = Vec::with_capacity(count);
    for index in 0..count {
        let branch = format!("orphan-{index}");
        let orphan_root = worktrees.path().join(&branch);
        add_named_worktree(&repository, &branch, &orphan_root)?;
        let source = format!("src/orphan-{index}.rs");
        fs::create_dir_all(orphan_root.join("src"))?;
        fs::write(orphan_root.join(&source), "// orphaned work\n")?;
        run_git(&orphan_root, &["add", &source])?;
        run_git(
            &orphan_root,
            &[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "-m",
                "orphaned work",
            ],
        )?;
        let claimed = run_berth_with_session(
            &orphan_root,
            &["claim", &format!("file:{source}"), "--json"],
            &format!("orphan-session-{index}"),
        )?;
        require_success(&claimed, "orphan claim")?;
        let reservation_id = claimed_reservation_id(&claimed)?;
        let released = run_berth(&orphan_root, &["release", &reservation_id, "--json"])?;
        assert_reservation_open(&released);
        let released_envelope = json_output(&released)?;
        let protected_tip = required_string(
            &released_envelope,
            "/payload/data/protected_tip",
            "orphan release",
        )?
        .to_owned();
        fs::remove_dir_all(&orphan_root)?;
        orphans.push(ObservedOrphan {
            reservation_id,
            protected_tip,
        });
    }
    run_git(repository.path(), &["worktree", "prune", "--expire", "now"])?;
    if matches!(availability, OrphanedCommitAvailability::Unavailable) {
        for (index, orphan) in orphans.iter().enumerate() {
            run_git(
                repository.path(),
                &["branch", "-D", &format!("orphan-{index}")],
            )?;
            let recorded_head = format!(
                "refs/cargo-berth/heads/{}/{}",
                orphan.reservation_id, orphan.protected_tip
            );
            run_git(repository.path(), &["update-ref", "-d", &recorded_head])?;
            run_git(
                repository.path(),
                &[
                    "update-ref",
                    "-d",
                    &format!("refs/cargo-berth/reservations/{}", orphan.reservation_id),
                ],
            )?;
        }
        run_git(
            repository.path(),
            &["reflog", "expire", "--expire=now", "--all"],
        )?;
        run_git(repository.path(), &["gc", "--prune=now", "--quiet"])?;
    }
    Ok(OrphanedReservations {
        repository,
        orphans,
        worktrees,
    })
}

/// Map the released reservation and its protected tip to the corpus identifiers.
fn lost_evidence_corpus_identifiers(evidence: &ReleasedWorkEvidence) -> Vec<CorpusIdentifier> {
    vec![
        CorpusIdentifier {
            observed: evidence.reservation_id.clone(),
            frozen:   FROZEN_LOST_EVIDENCE_RESERVATION.to_owned(),
        },
        CorpusIdentifier {
            observed: evidence.protected_tip.clone(),
            frozen:   FROZEN_LOST_EVIDENCE_PROTECTED_TIP.to_owned(),
        },
    ]
}

/// Format the notice for a trunk that no longer proves the protected tip.
fn rewritten_trunk_notice(
    evidence: &ReleasedWorkEvidence,
    trunk: &ObservedTrunk,
) -> TestResult<String> {
    let ObservedTrunk::Resolved(trunk_oid) = trunk else {
        return Err(failure(
            "a trunk rewritten past the tip should still resolve",
        ));
    };
    let reservation_id = &evidence.reservation_id;
    let protected_tip = &evidence.protected_tip;
    Ok(format!(
        "INTEGRATION EVIDENCE LOST: released reservation {reservation_id} remains non-blocking, but its integration target at {trunk_oid} no longer proves protected tip {protected_tip}. If an integration target commit carries the released work, run `cargo-berth resolve {reservation_id} --integrated-as <TARGET_COMMIT>` naming that commit. If the work landed where git cannot match it, such as a reworked squash or a branch other than the integration target, run `cargo-berth resolve {reservation_id} --retire-orphan --why <reason>`. Otherwise restore the work first. Inspect `cargo-berth board --reservation {reservation_id} --json`."
    ))
}

/// Whether the trunk this repository configures still names a readable commit.
enum ObservedTrunk {
    /// Trunk resolves, and the notice names it as the trunk that no longer proves the work.
    Resolved(String),
    /// Trunk names an object this repository does not hold, so no proof is possible.
    Unresolvable,
}

/// Record integrated work, then make trunk name an absent object.
fn lose_integration_evidence(
    repository: &TempDir,
    worktrees: &Path,
) -> TestResult<(ReleasedWorkEvidence, ObservedTrunk)> {
    let evidence =
        hook_evidence_templates::settle_integration_evidence(repository.path(), worktrees)?;
    fs::write(
        repository.path().join(TRUNK_REFERENCE_PATH),
        format!("{ABSENT_TRUNK_OBJECT_ID}\n"),
    )?;
    // Record the proof loss before the hook reads the board.
    let deriving = run_berth(repository.path(), &["board", "--json"])?;
    require_success(&deriving, "reconcile the lost integration proof")?;
    Ok((evidence, ObservedTrunk::Unresolvable))
}

fn add_named_worktree(repository: &TempDir, branch: &str, root: &Path) -> TestResult {
    hook_repository::add_named_worktree(repository.path(), branch, root)
}

fn session_start_payload(working_directory: &Path, session_id: Option<&str>) -> Value {
    let mut payload = serde_json::json!({
        "hook_event_name": "SessionStart",
        "cwd": working_directory,
        "source": "startup",
    });
    if let Some(session_id) = session_id {
        payload["session_id"] = Value::String(session_id.to_owned());
    }
    payload
}

fn run_post_tool_use_stdin(working_directory: &Path, stdin: &[u8]) -> TestResult<Output> {
    spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        working_directory,
        "post-tool-use",
        stdin,
        &AmbientHarnessSession::Absent,
    )
}

/// Hold the ledger lock as another cargo-berth process does, until the caller drops the file.
fn hold_mutation_lock(repository_root: &Path) -> TestResult<File> {
    let lock = File::options()
        .read(true)
        .write(true)
        .open(repository_root.join(MUTATION_LOCK_PATH))?;
    lock.try_lock()
        .map_err(|_| failure("the competing mutation lock should start free"))?;
    Ok(lock)
}

fn run_contended_hook(repository_root: &Path, event: &str, payload: &Value) -> TestResult<Output> {
    const TOLERANCE: Duration = Duration::from_millis(25);

    let ready_directory = TempDir::new()?;
    let ready_path = ready_directory.path().join("ready");
    let mut child = berth_command(BERTH_EXECUTABLE)
        .args(["hook", event])
        .current_dir(repository_root)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove(SESSION_ENVIRONMENT)
        .env(
            LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
            TOLERANCE.as_millis().to_string(),
        )
        .env(MUTATION_LOCK_READY_ENVIRONMENT, &ready_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or_else(|| failure("hook stdin should be piped"))?
        .write_all(&serde_json::to_vec(payload)?)?;
    let output = child.wait_with_output()?;
    assert_eq!(
        fs::read_to_string(ready_path)?,
        format!("{TOLERANCE:?}\n"),
        "mutation lock wait for {event}"
    );
    Ok(output)
}

fn run_session_start(
    working_directory: &Path,
    payload: &Value,
    ambient_session: &AmbientHarnessSession<'_>,
) -> TestResult<Output> {
    spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        working_directory,
        "session-start",
        &serde_json::to_vec(payload)?,
        ambient_session,
    )
}

fn run_session_start_stdin(working_directory: &Path, stdin: &[u8]) -> TestResult<Output> {
    spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        working_directory,
        "session-start",
        stdin,
        &AmbientHarnessSession::Absent,
    )
}

fn assert_post_tool_use_feedback_matches_corpus(
    output: &Output,
    corpus_entry_name: &str,
    identifiers: &[CorpusIdentifier],
) -> TestResult {
    assert_hook_feedback_matches_corpus(
        output,
        HookResponseEvent::PostToolUse,
        corpus_entry_name,
        identifiers,
        &FrozenTextCoverage::ExactlyTheFrozenLines,
        &corpus_expected_hook_feedback(corpus_entry_name)?.system_message,
    )
}

fn assert_session_start_feedback_matches_corpus(
    output: &Output,
    corpus_entry_name: &str,
    identifiers: &[CorpusIdentifier],
) -> TestResult {
    let frozen = corpus_expected_hook_feedback(corpus_entry_name)?;
    let summary = if matches!(
        corpus_entry_name,
        ORPHAN_SESSION_START_ENTRY | SESSION_START_UNAVAILABLE_ORPHAN_ENTRY
    ) {
        let feedback = hook_feedback(output, HookResponseEvent::SessionStart, corpus_entry_name)?;
        assert_eq!(
            feedback
                .additional_context
                .lines()
                .filter(|line| line.contains("retains its previous merge protection:"))
                .count(),
            2,
            "each missing worktree reports its derivation failure"
        );
        "cargo-berth found 4 actionable coordination notice(s)."
    } else {
        &frozen.system_message
    };
    assert_hook_feedback_matches_corpus(
        output,
        HookResponseEvent::SessionStart,
        corpus_entry_name,
        identifiers,
        &FrozenTextCoverage::TheFrozenLinesAmongOtherLines,
        summary,
    )
}

/// Compare one produced hook response against the text the corpus froze for it.
///
/// The identifiers differ every run, so each observed identifier is restated as the one
/// the corpus froze before the comparison, in the summary and in the context alike. `PostToolUse`
/// states exactly the notice lines, so its produced lines and its frozen lines have to be the same
/// set and a line the corpus never froze fails here. `SessionStart` publishes every rendered block,
/// so its response can carry notices and an integration-order overview the corpus never froze, and
/// only the frozen lines are required to appear.
fn assert_hook_feedback_matches_corpus(
    output: &Output,
    event: HookResponseEvent,
    corpus_entry_name: &str,
    identifiers: &[CorpusIdentifier],
    coverage: &FrozenTextCoverage,
    expected_summary: &str,
) -> TestResult {
    let feedback = hook_feedback(output, event, corpus_entry_name)?;
    let frozen = corpus_expected_hook_feedback(corpus_entry_name)?;
    let restated = identifiers.iter().fold(
        feedback.additional_context.clone(),
        |context, identifier| context.replace(&identifier.observed, &identifier.frozen),
    );
    let produced_lines = restated.lines().collect::<Vec<_>>();
    let frozen_lines = frozen.additional_context.lines().collect::<Vec<_>>();
    let unstated = frozen_lines
        .iter()
        .filter(|frozen_line| !produced_lines.contains(*frozen_line))
        .collect::<Vec<_>>();
    if !unstated.is_empty() {
        return Err(failure(format!(
            "{corpus_entry_name} no longer states its frozen text:\nmissing={unstated:#?}\nproduced={restated:?}"
        )));
    }
    if matches!(*coverage, FrozenTextCoverage::ExactlyTheFrozenLines) {
        let unfrozen = produced_lines
            .iter()
            .filter(|produced_line| !frozen_lines.contains(*produced_line))
            .collect::<Vec<_>>();
        if !unfrozen.is_empty() {
            return Err(failure(format!(
                "{corpus_entry_name} states text the corpus never froze:\nextra={unfrozen:#?}\nproduced={restated:?}"
            )));
        }
    }
    let restated_summary = identifiers
        .iter()
        .fold(feedback.system_message, |summary, identifier| {
            summary.replace(&identifier.observed, &identifier.frozen)
        });
    if restated_summary == expected_summary {
        return Ok(());
    }
    Err(failure(format!(
        "{corpus_entry_name} no longer states its frozen summary:\nfrozen={expected_summary:?}\nproduced={restated_summary:?}"
    )))
}

/// The corpus froze a silent response for this case, and the verb must stay silent too.
fn assert_hook_stayed_silent(output: &Output, corpus_entry_name: &str) -> TestResult {
    let entry = corpus_entry(corpus_entry_name)?;
    let frozen_stdout = required_string(entry, "/expected/stdout", corpus_entry_name)?;
    if !frozen_stdout.trim().is_empty() {
        return Err(failure(format!(
            "{corpus_entry_name} is not a silent corpus entry: {frozen_stdout:?}"
        )));
    }
    assert_quiet_post_tool_use(output)
}

fn assert_quiet_post_tool_use(output: &Output) -> TestResult {
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty(), "{output:?}");
    let response = json_output(output)?;
    let detail = &response["hookSpecificOutput"];
    assert_eq!(response["continue"], true);
    assert_eq!(detail["hookEventName"], "PostToolUse");
    assert_stop_causes(output, &[])?;
    assert!(response.get("systemMessage").is_none(), "{response}");
    assert!(detail.get("additionalContext").is_none(), "{response}");
    Ok(())
}

/// Check the stop verdict and its causes. A notice has no cause, so its answer omits the field.
fn assert_stop_causes(output: &Output, causes: &[&str]) -> TestResult {
    let response = json_output(output)?;
    let berth = &response["hookSpecificOutput"]["berth"];
    assert_eq!(berth["stop"], !causes.is_empty(), "{response}");
    let expected = (!causes.is_empty()).then(|| serde_json::json!(causes));
    assert_eq!(berth.get("stop_causes"), expected.as_ref(), "{response}");
    Ok(())
}

fn assert_foreign_files_unavailable(output: &Output) -> TestResult {
    let response = json_output(output)?;
    let berth = &response["hookSpecificOutput"]["berth"];
    assert!(
        berth.is_object()
            && berth.get("foreign_held_files").is_none()
            && berth.get("changed_file_holders").is_none(),
        "{response}"
    );
    Ok(())
}

fn assert_holder_report_absent(output: &Output) -> TestResult {
    let response = json_output(output)?;
    let berth = &response["hookSpecificOutput"]["berth"];
    assert!(
        berth.is_object() && berth.get("changed_file_holders").is_none(),
        "{response}"
    );
    Ok(())
}

fn changed_file_holders(output: &Output) -> TestResult<Value> {
    let response = json_output(output)?;
    let holders = &response["hookSpecificOutput"]["berth"]["changed_file_holders"];
    assert!(holders.is_object(), "{response}");
    Ok(holders.clone())
}

fn assert_file_holders(
    root: &Path,
    output: &Output,
    path: &str,
    mut ids: Vec<String>,
    held_here: bool,
) -> TestResult {
    let board = json_output(&run_berth(root, &["board", "--json"])?)?;
    ids.sort();
    let holders = ids
        .iter()
        .map(|id| {
            let holder = &reservation_row(&board, id)["holder"];
            json!({"reservation_id": id, "holder": {
                "worktree_root": holder["worktree_root"], "branch": holder["branch"]
            }})
        })
        .collect::<Vec<_>>();
    assert_eq!(
        changed_file_holders(output)?,
        json!({
            "files": [{"path": path, "reservation_ids": ids, "held_here": held_here}],
            "holders": holders, "released_here": []
        })
    );
    Ok(())
}

fn assert_no_file_holders(output: &Output) -> TestResult {
    assert_eq!(
        changed_file_holders(output)?,
        json!({"files": [], "holders": [], "released_here": []})
    );
    Ok(())
}

fn assert_foreign_files(output: &Output, paths: &[&str]) -> TestResult {
    let response = json_output(output)?;
    assert_eq!(
        response["hookSpecificOutput"]["berth"]["foreign_held_files"],
        serde_json::json!(paths)
    );
    Ok(())
}

fn corpus_expected_hook_feedback(corpus_entry_name: &str) -> TestResult<HookFeedback> {
    let entry = corpus_entry(corpus_entry_name)?;
    let stdout = required_string(entry, "/expected/stdout", corpus_entry_name)?;
    let response: Value = serde_json::from_str(stdout)?;
    expected_hook_feedback(&response, corpus_entry_name)
}

/// Compare one produced coordination-identity refusal against its frozen recovery.
///
/// Only the rejection kind and the recovery commands are a contract the corpus and this
/// engine share; the corpus also froze the retired shell front end's heading, which the
/// engine now writes for itself.
fn assert_post_tool_use_corpus_recovery(
    output: &Output,
    corpus_entry_name: &str,
    fixture_roots: &[(&str, &Path)],
) -> TestResult {
    let feedback = hook_feedback(output, HookResponseEvent::PostToolUse, corpus_entry_name)?;
    let frozen = corpus_expected_hook_feedback(corpus_entry_name)?;
    let rejection_kind = frozen
        .additional_context
        .split_once("COORDINATION IDENTITY: ")
        .and_then(|(_, remainder)| remainder.split_whitespace().next())
        .ok_or_else(|| {
            failure(format!(
                "{corpus_entry_name} should freeze a coordination identity rejection kind"
            ))
        })?;
    if !feedback.additional_context.contains(rejection_kind) {
        return Err(failure(format!(
            "{corpus_entry_name} should name rejection kind {rejection_kind:?}: {feedback:?}"
        )));
    }
    let expected_action_list = frozen_recovery_actions(&frozen.additional_context, fixture_roots)
        .iter()
        .map(|action| format!("`{action}`"))
        .collect::<Vec<_>>()
        .join(" or ");
    if expected_action_list.is_empty() {
        return Err(failure(format!(
            "{corpus_entry_name} should freeze at least one recovery action"
        )));
    }
    if feedback.additional_context.contains(&expected_action_list) {
        return Ok(());
    }
    Err(failure(format!(
        "{corpus_entry_name} changed its frozen recovery actions:\nexpected={expected_action_list:?}\nproduced={feedback:?}"
    )))
}

// ---------------------------------------------------------------------------
// `hook post-tool-use` and `hook session-start`
// ---------------------------------------------------------------------------

#[test]
fn post_tool_use_with_nothing_to_report_emits_nothing() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let claimed = run_berth_with_session(
        repository.path(),
        &["claim", "file:seed.rs", "--json"],
        QUIET_DRIFT_SESSION,
    )?;
    require_success(&claimed, "quiet drift claim")?;

    let output = run_post_tool_use(
        repository.path(),
        &begin_bash(repository.path(), QUIET_DRIFT_SESSION)?,
    )?;

    assert_foreign_files(&output, &[])?;
    assert_hook_stayed_silent(&output, POST_TOOL_USE_SILENT_CLEAR_ENTRY)?;
    assert_hook_stayed_silent(&output, POST_TOOL_USE_SILENT_INCURSION_FREE_ENTRY)
}

/// A claimed, dirty worktree whose last Bash call got a quiet answer.
struct QuietWorktree {
    repository: TempDir,
    payload:    Value,
}

impl QuietWorktree {
    fn new() -> TestResult<Self> {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let claimed = run_berth_with_session(
            repository.path(),
            &["claim", "file:seed.rs", "--json"],
            QUIET_DRIFT_SESSION,
        )?;
        require_success(&claimed, "quiet drift claim")?;
        fs::write(repository.path().join("seed.rs"), "// first\n")?;
        let payload = begin_bash(repository.path(), QUIET_DRIFT_SESSION)?;
        let worktree = Self {
            repository,
            payload,
        };
        worktree.answer_quietly()?;
        Ok(worktree)
    }

    fn answer(&self) -> TestResult<Output> {
        run_post_tool_use(self.repository.path(), &self.payload)
    }

    fn answer_quietly(&self) -> TestResult {
        let output = self.answer()?;
        assert_quiet_post_tool_use(&output)?;
        assert_foreign_files(&output, &[])
    }

    fn quiet_note(&self) -> TestResult<PathBuf> {
        let notes = quiet_notes(self.repository.path())?;
        assert_eq!(notes.len(), 1, "{notes:?}");
        notes
            .into_iter()
            .next()
            .ok_or_else(|| failure("the quiet answer should leave a note"))
    }

    /// Move the time in the note, as a clock change or a waiting reader does.
    fn move_quiet_note_time(&self, seconds: i64) -> TestResult {
        let note = self.quiet_note()?;
        let mut value: Value = serde_json::from_slice(&fs::read(&note)?)?;
        let written_at = value["written_at"]["secs_since_epoch"]
            .as_u64()
            .and_then(|written_at| written_at.checked_add_signed(seconds))
            .ok_or_else(|| failure("the note should state a time that can move"))?;
        value["written_at"]["secs_since_epoch"] = serde_json::json!(written_at);
        fs::write(&note, serde_json::to_vec(&value)?)?;
        Ok(())
    }

    fn damage_journal(&self) -> TestResult { damage_journal(self.repository.path()) }

    /// The next answer comes from a complete check, which reads the damaged journal.
    fn assert_checked_again(&self) -> TestResult {
        self.damage_journal()?;
        assert_unreadable_journal_is_stated(&self.answer()?)
    }
}

/// Damage the last journal record in place, so that only a check that reads it can fail.
///
/// The file keeps its identity and its length, the two facts a quiet note compares.
fn damage_journal(repository_root: &Path) -> TestResult {
    let path = repository_root.join(JOURNAL_PATH);
    let mut journal = fs::read(&path)?;
    let end = journal
        .len()
        .checked_sub(1)
        .ok_or_else(|| failure("the journal should hold a record"))?;
    for byte in journal
        .get_mut(end.saturating_sub(8)..end)
        .ok_or_else(|| failure("the last journal record should be long enough"))?
    {
        *byte = b'x';
    }
    File::options()
        .write(true)
        .open(&path)?
        .write_all(&journal)?;
    Ok(())
}

/// Require that `answer` tells the reader nothing new and leaves a note. The next call then gives
/// the same answer, although the journal cannot be read.
fn assert_repeats_without_a_journal_read(
    repository_root: &Path,
    foreign_files: &[&str],
    answer: impl Fn() -> TestResult<Output>,
) -> TestResult {
    let repeated = answer()?;
    assert_quiet_post_tool_use(&repeated)?;
    assert_foreign_files(&repeated, foreign_files)?;
    damage_journal(repository_root)?;

    let remembered = answer()?;

    assert_quiet_post_tool_use(&remembered)?;
    assert_eq!(
        changed_file_holders(&remembered)?,
        changed_file_holders(&repeated)?
    );
    assert_foreign_files(&remembered, foreign_files)
}

/// Each quiet note with its bytes, so that a comparison also finds a note that a hook wrote again.
fn quiet_note_contents(repository_root: &Path) -> TestResult<BTreeMap<PathBuf, Vec<u8>>> {
    Ok(quiet_notes(repository_root)?
        .into_iter()
        .map(|note| fs::read(&note).map(|bytes| (note, bytes)))
        .collect::<Result<_, _>>()?)
}

fn quiet_notes(repository_root: &Path) -> TestResult<Vec<PathBuf>> {
    let mut notes = Vec::new();
    for entry in fs::read_dir(repository_root.join(".git/cargo-berth"))? {
        let entry = entry?;
        if entry.file_name().as_bytes().starts_with(b"hook-quiet-") {
            notes.push(entry.path());
        }
    }
    Ok(notes)
}

fn assert_unreadable_journal_is_stated(output: &Output) -> TestResult {
    let feedback = hook_feedback(output, HookResponseEvent::PostToolUse, "damaged journal")?;
    assert!(
        feedback.additional_context.contains("replay failed"),
        "{feedback:?}"
    );
    Ok(())
}

#[test]
fn an_unchanged_bash_call_stays_quiet_without_a_journal_read() -> TestResult {
    let worktree = QuietWorktree::new()?;
    worktree.damage_journal()?;

    worktree.answer_quietly()
}

#[test]
fn a_same_size_change_of_a_dirty_file_ends_the_quiet_note() -> TestResult {
    let worktree = QuietWorktree::new()?;
    fs::write(worktree.repository.path().join("seed.rs"), "// other\n")?;

    worktree.assert_checked_again()
}

#[test]
fn a_new_file_ends_the_quiet_note() -> TestResult {
    let worktree = QuietWorktree::new()?;
    fs::write(worktree.repository.path().join("new.rs"), "// new\n")?;

    worktree.assert_checked_again()
}

#[test]
fn a_commit_ends_the_quiet_note() -> TestResult {
    let worktree = QuietWorktree::new()?;
    // An empty commit changes only the branch.
    GIT.run_without_hooks(
        worktree.repository.path(),
        [
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "move the branch",
        ],
    );

    worktree.assert_checked_again()
}

#[test]
fn a_foreign_claim_ends_the_quiet_note() -> TestResult {
    let worktree = QuietWorktree::new()?;
    let (_foreign_directory, foreign_root) =
        add_worktree(&worktree.repository, "quiet-note-foreign")?;
    // The new worktree already ends the note, so take a new one before the claim.
    worktree.answer_quietly()?;
    let claimed = run_berth_with_session(
        &foreign_root,
        &["claim", "file:foreign.rs", "--json"],
        "quiet-note-foreign-session",
    )?;
    require_success(&claimed, "foreign claim")?;

    worktree.assert_checked_again()
}

#[test]
fn another_session_does_not_use_the_quiet_note() -> TestResult {
    let worktree = QuietWorktree::new()?;
    let root = worktree.repository.path();
    worktree.damage_journal()?;

    assert_unreadable_journal_is_stated(&run_post_tool_use(
        root,
        &bash_payload(root, "quiet-note-other-session"),
    )?)
}

#[test]
fn a_half_written_quiet_note_leads_to_a_complete_check() -> TestResult {
    let worktree = QuietWorktree::new()?;
    let note = worktree.quiet_note()?;
    let bytes = fs::read(&note)?;
    fs::write(
        &note,
        bytes
            .get(..bytes.len() / 2)
            .ok_or_else(|| failure("the note should have two halves"))?,
    )?;

    worktree.assert_checked_again()
}

#[test]
fn a_quiet_note_without_file_holders_requires_a_complete_check() -> TestResult {
    let worktree = QuietWorktree::new()?;
    let note = worktree.quiet_note()?;
    let mut saved: Value = from_slice(&fs::read(&note)?)?;
    let fields = saved
        .as_object_mut()
        .ok_or_else(|| failure("expected a quiet note"))?;
    assert!(fields.remove("changed_file_holders").is_some());
    fs::write(note, to_vec(&saved)?)?;
    worktree.assert_checked_again()
}

#[test]
fn an_old_quiet_note_leads_to_a_complete_check() -> TestResult {
    let worktree = QuietWorktree::new()?;
    worktree.move_quiet_note_time(-ONE_DAY_SECONDS)?;

    worktree.assert_checked_again()
}

/// The clock can move back after the note, so its age is not known.
#[test]
fn a_quiet_note_with_a_later_time_leads_to_a_complete_check() -> TestResult {
    let worktree = QuietWorktree::new()?;
    worktree.move_quiet_note_time(ONE_DAY_SECONDS)?;

    worktree.assert_checked_again()
}

#[test]
fn a_policy_change_ends_the_quiet_note() -> TestResult {
    let worktree = QuietWorktree::new()?;
    fs::write(
        worktree.repository.path().join(CONFIGURATION_PATH),
        "maximum_reservations = 7\n",
    )?;

    worktree.assert_checked_again()
}

/// A subagent has its own context, so it uses only its own note.
#[test]
fn a_subagent_does_not_use_the_quiet_note_of_its_session() -> TestResult {
    let worktree = QuietWorktree::new()?;
    let mut subagent = worktree.payload.clone();
    subagent["agent_id"] = Value::String("quiet-note-subagent".to_owned());
    worktree.damage_journal()?;

    assert_unreadable_journal_is_stated(&run_post_tool_use(worktree.repository.path(), &subagent)?)
}

/// An accepted limit: this reader learns of the write from the check after the note ends.
#[test]
fn a_write_in_another_worktree_keeps_the_quiet_note() -> TestResult {
    let worktree = QuietWorktree::new()?;
    let (_other_directory, other_root) = add_worktree(&worktree.repository, "quiet-note-other")?;
    // The new worktree already ends the note, so take a new one before the write.
    worktree.answer_quietly()?;
    fs::write(other_root.join("seed.rs"), "// written elsewhere\n")?;
    worktree.damage_journal()?;

    worktree.answer_quietly()
}

#[test]
fn a_git_operation_in_progress_does_not_use_the_quiet_note() -> TestResult {
    let worktree = QuietWorktree::new()?;
    fs::write(worktree.repository.path().join(".git/index.lock"), "")?;

    let output = worktree.answer()?;

    assert_quiet_post_tool_use(&output)?;
    assert_foreign_files_unavailable(&output)
}

/// A Bash call hears nothing of the timeout. A note would keep the new file unclaimed until it
/// ends. The note of the quiet call before stays, and it does not apply to the new file.
#[test]
fn a_lock_timeout_writes_no_quiet_note() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_holder_directory, holder) = add_worktree(&repository, "lock-timeout-holder")?;
    let claimed = run_berth_with_session(
        &holder,
        &["claim", "file:foreign.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claimed, "foreign claim")?;
    let payload = begin_bash(root, QUIET_DRIFT_SESSION)?;
    fs::write(root.join("new.rs"), "// new\n")?;
    let notes = quiet_note_contents(root)?;
    let competing_lock = hold_mutation_lock(root)?;

    let output = run_contended_hook(root, "post-tool-use", &payload)?;

    drop(competing_lock);
    assert_quiet_post_tool_use(&output)?;
    assert_foreign_files_unavailable(&output)?;
    assert_eq!(quiet_note_contents(root)?, notes);
    run_post_tool_use(root, &payload)?;
    let events = read_journal(root);
    assert!(
        events.iter().any(|event| event["op"] == "claim"
            && event["scopes"] == serde_json::json!([{"kind": "file", "path": "new.rs"}])),
        "the next call should claim the new file: {events:?}"
    );
    Ok(())
}

#[test]
fn a_repeated_failure_notice_leaves_no_quiet_note() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    create_stale_session_mapping(&repository, STALE_DRIFT_SESSION)?;
    let payload = bash_payload(repository.path(), STALE_DRIFT_SESSION);
    let stated = run_post_tool_use(repository.path(), &payload)?;
    let feedback = hook_feedback(&stated, HookResponseEvent::PostToolUse, "failed check")?;
    assert!(
        feedback
            .additional_context
            .contains(STALE_SESSION_REJECTION_KIND),
        "{feedback:?}"
    );

    let repeated = run_post_tool_use(repository.path(), &payload)?;

    assert_quiet_post_tool_use(&repeated)?;
    assert_eq!(quiet_notes(repository.path())?, [] as [PathBuf; 0]);
    Ok(())
}

/// A worktree without a claim, whose session claimed only in the worktree of `holder`.
struct MismatchedWorktree {
    worktree:          QuietWorktree,
    holder:            PathBuf,
    reservation_id:    String,
    _holder_directory: TempDir,
}

impl MismatchedWorktree {
    /// The first call states the refusal, and the second call repeats it and leaves the note.
    fn new() -> TestResult<Self> {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let (holder_directory, holder) = add_worktree(&repository, "mismatch-holder")?;
        let claimed = run_berth_with_session(
            &holder,
            &["claim", "file:seed.rs", "--json"],
            QUIET_DRIFT_SESSION,
        )?;
        require_success(&claimed, "claim in the holder worktree")?;
        let payload = bash_payload(repository.path(), QUIET_DRIFT_SESSION);
        let worktree = QuietWorktree {
            repository,
            payload,
        };
        let stated = worktree.answer()?;
        let feedback = hook_feedback(&stated, HookResponseEvent::PostToolUse, "mismatch")?;
        assert!(
            feedback
                .additional_context
                .contains("session_worktree_mismatch"),
            "{feedback:?}"
        );
        assert_eq!(quiet_notes(worktree.repository.path())?, [] as [PathBuf; 0]);
        worktree.answer_quietly()?;
        worktree.quiet_note()?;
        Ok(Self {
            worktree,
            holder,
            reservation_id: claimed_reservation_id(&claimed)?,
            _holder_directory: holder_directory,
        })
    }
}

fn release_local_file(root: &Path, path: &str) -> TestResult<String> {
    let id = claim_path(root, path, WIDENING_SESSION)?;
    let release = run_berth_with_session(
        root,
        &["release", &id, "--abandon", "--why", "finished", "--json"],
        WIDENING_SESSION,
    )?;
    require_success(&release, "release the file")?;
    Ok(id)
}

#[test]
fn post_tool_use_matches_local_and_foreign_holders_with_the_repository_case_rule() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    let repository = &mismatched.worktree.repository;
    let root = repository.path();
    let (_directory, holder) = add_worktree(repository, "case-holder")?;
    let released = release_local_file(root, "src/Old.rs")?;
    claim_path(root, "src/Lib.rs", WIDENING_SESSION)?;
    let foreign = claim_path(&holder, "src/Lib.rs", HOLDER_SESSION)?;
    dirty_source(&holder, "src/Lib.rs")?;
    dirty_source(root, "src/lib.rs")?;
    dirty_source(root, "src/old.rs")?;
    commit_nothing(&mismatched.holder);
    let merge_head = git_revision(&mismatched.holder, "HEAD")?;
    for ignore_case in ["true", "false"] {
        run_git(root, &["config", "core.ignorecase", ignore_case])?;
        let output = mismatched.worktree.answer()?;
        let report = changed_file_holders(&output)?;
        if ignore_case == "false" {
            assert_foreign_files(&output, &[])?;
            assert_no_file_holders(&output)?;
        } else {
            assert_foreign_files(&output, &["src/lib.rs"])?;
            assert_eq!(
                report["files"],
                json!([{
                    "path": "src/lib.rs", "reservation_ids": [foreign], "held_here": true
                }])
            );
            let board = json_output(&run_berth(root, &["board", "--json"])?)?;
            let time = &reservation_row(&board, &released)["freshness"]["last_activity_at"];
            assert!(time.is_string());
            assert_eq!(
                report["released_here"],
                json!([{
                    "path": "src/old.rs", "last_activity_at": time
                }])
            );
        }
        GIT.run_without_hooks(root, ["merge", "--no-ff", "--no-commit", "mismatch-holder"]);
        assert_eq!(git_revision(root, "MERGE_HEAD")?, merge_head);
        let merging = mismatched.worktree.answer()?;
        assert!(
            json_output(&merging)?["hookSpecificOutput"]["berth"]
                .get("foreign_held_files")
                .is_none()
        );
        assert_eq!(changed_file_holders(&merging)?, report);
        if ignore_case == "true" {
            GIT.run_without_hooks(root, ["merge", "--quit"]);
        }
    }
    Ok(())
}

#[test]
fn post_tool_use_reports_the_release_time_after_a_later_write() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    let root = mismatched.worktree.repository.path();
    let id = release_local_file(root, "released.rs")?;
    claim_path(root, "active.rs", WIDENING_SESSION)?;
    dirty_source(root, "released.rs")?;
    dirty_source(root, "active.rs")?;
    // The mismatch keeps the hook from claiming the new write.
    let output = mismatched.worktree.answer()?;
    let board = json_output(&run_berth(root, &["board", "--json"])?)?;
    let time = &reservation_row(&board, &id)["freshness"]["last_activity_at"];
    assert!(time.is_string());
    assert_eq!(
        changed_file_holders(&output)?,
        json!({
            "files": [], "holders": [], "released_here": [{"path": "released.rs", "last_activity_at": time}]
        })
    );
    Ok(())
}

#[test]
fn a_repeated_worktree_mismatch_stays_quiet_without_a_journal_read() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    mismatched.worktree.damage_journal()?;

    mismatched.worktree.answer_quietly()
}

#[test]
fn the_old_note_of_a_worktree_mismatch_leads_to_a_complete_check() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    mismatched.worktree.move_quiet_note_time(-ONE_DAY_SECONDS)?;

    mismatched.worktree.assert_checked_again()
}

#[test]
fn a_claim_in_this_worktree_ends_the_note_of_a_mismatch() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    let claimed = run_berth_with_session(
        mismatched.worktree.repository.path(),
        &["claim", "file:here.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claimed, "claim in this worktree")?;

    mismatched.worktree.assert_checked_again()
}

/// The session selects its first reservation again, so the refusal must name another one.
#[test]
fn a_new_selection_ends_the_note_of_a_mismatch() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    let claimed = run_berth_with_session(
        &mismatched.holder,
        &["claim", "file:other.rs", "--json"],
        QUIET_DRIFT_SESSION,
    )?;
    require_success(&claimed, "second claim in the holder worktree")?;
    // The new claim already ends the note, so take a new one before the selection.
    mismatched.worktree.answer()?;
    mismatched.worktree.answer_quietly()?;
    let selected = run_berth_with_session(
        &mismatched.holder,
        &[
            "check",
            "file:seed.rs",
            "--reservation",
            &mismatched.reservation_id,
            "--json",
        ],
        QUIET_DRIFT_SESSION,
    )?;
    require_success(&selected, "selection of the first reservation")?;

    mismatched.worktree.assert_checked_again()
}

/// Git writes the new folder only in the entry of the holder worktree.
#[test]
fn a_moved_holder_ends_the_note_of_a_mismatch() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    let holder = mismatched.holder.to_string_lossy();
    run_git(
        mismatched.worktree.repository.path(),
        &["worktree", "move", &holder, &format!("{holder}-moved")],
    )?;

    mismatched.worktree.assert_checked_again()
}

/// No journal record shows this change.
#[test]
fn a_change_of_the_session_claims_ends_the_note_of_a_mismatch() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    fs::remove_file(
        mismatched
            .worktree
            .repository
            .path()
            .join(SESSION_MAPPING_PATH),
    )?;

    mismatched.worktree.assert_checked_again()
}

/// A check of a held path writes the same session claims into a new file.
#[test]
fn a_check_of_a_held_path_keeps_the_note_of_a_mismatch() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    let session_claims = mismatched
        .worktree
        .repository
        .path()
        .join(SESSION_MAPPING_PATH);
    let inode_before = fs::metadata(&session_claims)?.ino();
    let checked = run_berth_with_session(
        &mismatched.holder,
        &["check", "file:seed.rs", "--json"],
        QUIET_DRIFT_SESSION,
    )?;
    require_success(&checked, "check of a held path")?;
    assert_ne!(fs::metadata(&session_claims)?.ino(), inode_before);
    mismatched.worktree.damage_journal()?;

    mismatched.worktree.answer_quietly()
}

/// The Bash hook of [`QUIET_DRIFT_SESSION`] in a worktree with a new file. The session selects a
/// reservation in another worktree. Each named claim is of this worktree.
struct NamedClaims {
    repository:       TempDir,
    reservation_ids:  Vec<String>,
    answer:           Output,
    _other_directory: TempDir,
}

impl NamedClaims {
    /// Each claim has its path, its work name and the Claude Code session that runs it.
    fn new(claims: &[(&str, &str, &str)]) -> TestResult<Self> {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let (other_directory, other) = add_worktree(&repository, "named-claims-other")?;
        let selected = run_berth_with_session(
            &other,
            &["claim", "file:seed.rs", "--json"],
            QUIET_DRIFT_SESSION,
        )?;
        require_success(&selected, "claim in the other worktree")?;
        let reservation_ids = claims
            .iter()
            .map(|(path, work_name, claude_code_session)| {
                let claimed = berth_command(BERTH_EXECUTABLE)
                    .args(["claim", path, "--json"])
                    .current_dir(repository.path())
                    .env(SESSION_ENVIRONMENT, work_name)
                    .env(CLAUDE_CODE_SESSION_ENVIRONMENT, claude_code_session)
                    .output()?;
                require_success(&claimed, "claim under a work name")?;
                claimed_reservation_id(&claimed)
            })
            .collect::<TestResult<Vec<_>>>()?;
        fs::write(repository.path().join("added.rs"), "// new work\n")?;
        let answer = run_post_tool_use(
            repository.path(),
            &bash_payload(repository.path(), QUIET_DRIFT_SESSION),
        )?;
        Ok(Self {
            repository,
            reservation_ids,
            answer,
            _other_directory: other_directory,
        })
    }
}

#[test]
fn a_session_finds_its_own_claim_under_a_phase_name() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, QUIET_DRIFT_SESSION)])?;

    let answer = String::from_utf8(named.answer.stdout)?;
    assert!(!answer.contains("session_worktree_mismatch"), "{answer}");
    let events = read_journal(named.repository.path());
    assert!(
        events.iter().any(|event| event["op"] == "widen"
            && event["reservation_id"] == named.reservation_ids[0]
            && event.to_string().contains("added.rs")),
        "drift should add the new file to the claim of this worktree: {events:?}"
    );
    Ok(())
}

#[test]
fn a_claim_of_another_session_under_a_phase_name_keeps_the_mismatch() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, HOLDER_SESSION)])?;

    stated_mismatch(&named.answer).map(drop)
}

/// The hook cannot know which of the two phases changed the file.
#[test]
fn two_claims_of_the_session_under_phase_names_keep_the_mismatch() -> TestResult {
    let named = NamedClaims::new(&[
        ("file:first.rs", PHASE_WORK_NAME, QUIET_DRIFT_SESSION),
        (
            "file:second.rs",
            "startup.2026-12-24.09:10:00",
            QUIET_DRIFT_SESSION,
        ),
    ])?;

    assert_ne!(named.reservation_ids[0], named.reservation_ids[1]);
    stated_mismatch(&named.answer).map(drop)
}

/// The end of the claim removes it from the session index.
#[test]
fn a_released_claim_under_a_phase_name_brings_the_mismatch_back() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, QUIET_DRIFT_SESSION)])?;
    let root = named.repository.path();
    let id = &named.reservation_ids[0];
    assert!(named.index()?["renamed_claims"][QUIET_DRIFT_SESSION][id].is_string());
    fs::remove_file(root.join("added.rs"))?;
    let released = run_berth_with_session(root, &["release", id, "--json"], PHASE_WORK_NAME)?;
    require_success(&released, "release of the claim")?;
    assert!(named.index()?.get("renamed_claims").is_none());

    fs::write(root.join("added.rs"), "// later work\n")?;
    let answer = run_post_tool_use(root, &bash_payload(root, QUIET_DRIFT_SESSION))?;
    stated_mismatch(&answer).map(drop)
}

impl NamedClaims {
    /// The saved session index.
    fn index(&self) -> TestResult<Value> {
        Ok(serde_json::from_slice(&fs::read(
            self.repository.path().join(SESSION_MAPPING_PATH),
        )?)?)
    }

    /// Make the index like the index of a program that did not know the renamed claims.
    fn make_index_older(&self) -> TestResult {
        let mut index = self.index()?;
        let entries = index.as_object_mut().ok_or("the index is an object")?;
        entries.remove("renamed_claims");
        entries.remove("earlier_claims");
        fs::write(
            self.repository.path().join(SESSION_MAPPING_PATH),
            serde_json::to_vec(&index)?,
        )?;
        Ok(())
    }

    /// Run the Bash hook of the session after it writes `path`.
    fn answer_after_write(&self, path: &str) -> TestResult<Output> {
        let root = self.repository.path();
        fs::write(root.join(path), "// later work\n")?;
        run_post_tool_use(root, &bash_payload(root, QUIET_DRIFT_SESSION))
    }
}

/// A claim from before an update counts for the session that made it.
#[test]
fn a_session_finds_its_claim_in_an_older_index() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, QUIET_DRIFT_SESSION)])?;
    let id = &named.reservation_ids[0];
    named.make_index_older()?;

    let answer = String::from_utf8(named.answer_after_write("later.rs")?.stdout)?;

    assert!(!answer.contains("session_worktree_mismatch"), "{answer}");
    let index = named.index()?;
    assert!(index["renamed_claims"][QUIET_DRIFT_SESSION][id].is_string());
    assert_eq!(index["earlier_claims"], "read");
    Ok(())
}

#[test]
fn a_claim_of_another_session_in_an_older_index_keeps_the_mismatch() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, HOLDER_SESSION)])?;
    named.make_index_older()?;

    // The first answer stated the mismatch, so this one names only the files without a claim.
    let answer = String::from_utf8(named.answer_after_write("later.rs")?.stdout)?;
    assert!(answer.contains("No active claim in"), "{answer}");
    assert!(answer.contains("later.rs"), "{answer}");
    let index = named.index()?;
    assert!(index["renamed_claims"][QUIET_DRIFT_SESSION].is_null());
    assert_eq!(index["earlier_claims"], "read");
    Ok(())
}

/// Another process reads the earlier claims, so an absent claim proves nothing yet.
#[test]
fn a_check_states_no_mismatch_while_another_process_reads_the_earlier_claims() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, HOLDER_SESSION)])?;
    let root = named.repository.path();
    named.make_index_older()?;
    let older = named.index()?;
    let reader = File::create(root.join(EARLIER_CLAIMS_LOCK_PATH))?;
    reader.lock()?;

    let output = named.answer_after_write("later.rs")?;

    // This call appended a record, so the answer names the unfinished check.
    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "unfinished check")?;
    assert_eq!(feedback.system_message, UNFINISHED_CHECK_SUMMARY);
    assert!(
        !feedback.additional_context.contains("later.rs"),
        "{feedback:?}"
    );
    assert_foreign_files_unavailable(&output)?;
    let next = run_post_tool_use(root, &bash_payload(root, QUIET_DRIFT_SESSION))?;
    assert_quiet_post_tool_use(&next)?;
    assert_eq!(named.index()?["earlier_claims"], older["earlier_claims"]);
    let direct = run_berth_with_session(root, &["drift", "--json"], QUIET_DRIFT_SESSION)?;
    assert_eq!(json_output(&direct)?["status"], "contention");
    let named_claim = [
        "check",
        "--reservation",
        UNKNOWN_RESERVATION_ID,
        "--path",
        "later.rs",
        "--json",
    ];
    let named_claim = run_berth_with_session(root, &named_claim, QUIET_DRIFT_SESSION)?;
    assert_eq!(json_output(&named_claim)?["status"], "contention");
    let check = ["check", "--path", "later.rs", "--json"];
    let check = json_output(&run_berth_with_session(root, &check, QUIET_DRIFT_SESSION)?)?;
    assert_eq!(check["status"], "contention");
    let message = check["message"].as_str().ok_or("the message is a string")?;
    assert!(
        message.ends_with("Repeat the edit or the cargo-berth command."),
        "{message}"
    );
    assert!(!check.to_string().contains("session_worktree_mismatch"));
    let edit = edit_payload(root, "later.rs", Some(QUIET_DRIFT_SESSION));
    assert_refusal_states(
        &run_pre_tool_use(root, &edit)?,
        "does not have the earlier claims",
        "edit during the read",
    )?;

    drop(reader);
    let answer = run_post_tool_use(root, &bash_payload(root, QUIET_DRIFT_SESSION))?;
    let answer = String::from_utf8(answer.stdout)?;
    assert!(answer.contains("later.rs"), "{answer}");
    assert_eq!(named.index()?["earlier_claims"], "read");
    Ok(())
}

#[test]
fn no_command_states_a_mismatch_while_another_process_reads_the_earlier_claims() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, HOLDER_SESSION)])?;
    let root = named.repository.path();
    let index = named.index()?;
    let selected = index["identities"][QUIET_DRIFT_SESSION]["reservation_id"]
        .as_str()
        .ok_or("the session selects a reservation")?;
    named.make_index_older()?;
    let reader = File::create(root.join(EARLIER_CLAIMS_LOCK_PATH))?;
    reader.lock()?;

    let claim: &[&str] = &["claim", "file:later.rs", "--json"];
    let first = &named.reservation_ids[0];
    let sequence = &["sequence", first, selected, "--why", "order", "--json"];
    let integrate = &["integrate", selected, "--json"];
    for arguments in [claim, sequence, integrate] {
        let answer = json_output(&run_berth_with_session(
            root,
            arguments,
            QUIET_DRIFT_SESSION,
        )?)?;
        assert_eq!(answer["status"], "contention", "{answer}");
        assert!(!answer.to_string().contains("session_worktree_mismatch"));
    }
    Ok(())
}

/// The read cannot start, so each command that needs the earlier claims stops at the same error
/// until its cause is repaired.
#[test]
fn a_refusal_names_the_cause_that_stops_the_read_of_the_earlier_claims() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, HOLDER_SESSION)])?;
    let root = named.repository.path();
    named.make_index_older()?;
    let lock_path = root.join(EARLIER_CLAIMS_LOCK_PATH);
    fs::create_dir(&lock_path)?;
    let error = File::options()
        .write(true)
        .open(&lock_path)
        .err()
        .ok_or("a folder is not a lock file")?;
    let cause = format!(
        "{EARLIER_CLAIMS_LOCK_PATH}: {error}. Repair the cause. Repeat the edit or the cargo-berth command."
    );

    let check = ["check", "--path", "later.rs", "--json"];
    let check = json_output(&run_berth_with_session(root, &check, QUIET_DRIFT_SESSION)?)?;
    assert_eq!(check["status"], "contention");
    assert_eq!(check["exit_code"], 6);
    let message = check["message"].as_str().ok_or("the message is a string")?;
    assert!(message.ends_with(&cause), "{message}");
    let edit = edit_payload(root, "later.rs", Some(QUIET_DRIFT_SESSION));
    assert_refusal_states(
        &run_pre_tool_use(root, &edit)?,
        &cause,
        "edit without a lock file",
    )?;
    // The session of this claim needs no earlier claims.
    let id = named.reservation_ids[0].as_str();
    let own = ["check", "--reservation", id, "--path", "first.rs", "--json"];
    let own = run_berth_with_session(root, &own, PHASE_WORK_NAME)?;
    require_success(&own, "check of an own claim during the blocked read")?;
    assert!(lock_path.is_dir());
    assert_ne!(named.index()?["earlier_claims"], "read");

    fs::remove_dir(&lock_path)?;
    let check = ["check", "--path", "later.rs", "--json"];
    let check = json_output(&run_berth_with_session(root, &check, QUIET_DRIFT_SESSION)?)?;
    assert_ne!(check["status"], "contention", "{check}");
    assert_eq!(named.index()?["earlier_claims"], "read");
    Ok(())
}

/// The saved position is after the claim record, so only a read from the start can find it.
#[test]
fn a_reader_continues_at_the_saved_position() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, QUIET_DRIFT_SESSION)])?;
    named.make_index_older()?;
    let mut index = named.index()?;
    index["earlier_claims"] = serde_json::json!({"read_to": index["journal_position"]});
    fs::write(
        named.repository.path().join(SESSION_MAPPING_PATH),
        serde_json::to_vec(&index)?,
    )?;

    stated_mismatch(&named.answer_after_write("later.rs")?)?;

    let index = named.index()?;
    assert!(index.get("renamed_claims").is_none(), "{index}");
    assert_eq!(index["earlier_claims"], "read");
    Ok(())
}

/// The claim record stays in the journal after the claim ends.
#[test]
fn a_released_claim_in_an_older_index_does_not_count() -> TestResult {
    let named = NamedClaims::new(&[("file:first.rs", PHASE_WORK_NAME, QUIET_DRIFT_SESSION)])?;
    let root = named.repository.path();
    let id = &named.reservation_ids[0];
    fs::remove_file(root.join("added.rs"))?;
    let released = run_berth_with_session(root, &["release", id, "--json"], PHASE_WORK_NAME)?;
    require_success(&released, "release of the claim")?;
    named.make_index_older()?;

    stated_mismatch(&named.answer_after_write("later.rs")?)?;

    let index = named.index()?;
    assert!(index.get("renamed_claims").is_none(), "{index}");
    assert_eq!(index["earlier_claims"], "read");
    Ok(())
}

/// A linked worktree without work of its own, whose session claimed only in the main worktree.
struct WorklessMismatch {
    repository:         TempDir,
    issuing:            PathBuf,
    payload:            Value,
    _issuing_directory: TempDir,
}

impl WorklessMismatch {
    fn new() -> TestResult<Self> {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let claimed = run_berth_with_session(
            repository.path(),
            &["claim", "file:seed.rs", "--json"],
            QUIET_DRIFT_SESSION,
        )?;
        require_success(&claimed, "claim in the main worktree")?;
        let (issuing_directory, issuing) = add_worktree(&repository, "workless-issuing")?;
        let payload = bash_payload(&issuing, QUIET_DRIFT_SESSION);
        Ok(Self {
            repository,
            issuing,
            payload,
            _issuing_directory: issuing_directory,
        })
    }

    fn start_after_warning(&self, source: &str) -> TestResult {
        fs::write(self.issuing.join("first.rs"), "// first\n")?;
        let warning = self.stated_mismatch()?;
        assert!(
            warning.contains("No active claim in") && warning.contains("first.rs"),
            "{warning}"
        );
        self.start(source)
    }

    fn start(&self, source: &str) -> TestResult {
        let mut payload = session_start_payload(&self.issuing, Some(QUIET_DRIFT_SESSION));
        payload["source"] = Value::String(source.to_owned());
        let output = run_session_start(&self.issuing, &payload, &AmbientHarnessSession::Absent)?;
        require_success(&output, "session start")?;
        if !output.stdout.is_empty() {
            let feedback = hook_feedback(&output, HookResponseEvent::SessionStart, source)?;
            assert!(
                !matches!(
                    feedback.system_message.as_str(),
                    "cargo-berth rejected an invalid SessionStart payload."
                        | "cargo-berth could not reconcile this session."
                ),
                "{feedback:?}"
            );
        }
        Ok(())
    }

    fn answer_quietly(&self) -> TestResult { assert_quiet_mismatch(&self.issuing, &self.payload) }

    fn stated_mismatch(&self) -> TestResult<String> {
        stated_mismatch(&run_post_tool_use(&self.issuing, &self.payload)?)
    }

    /// The hook call after a Bash command, for a test that changes its environment. The shell opens
    /// the payload, because `Command::output` gives its program no input.
    fn hook(&self) -> TestResult<Command> {
        let payload = self.repository.path().join(".git/post-tool-use.json");
        fs::write(&payload, serde_json::to_vec(&self.payload)?)?;
        let mut hook = berth_command("/bin/sh");
        hook.args([
            "-c",
            "exec \"$1\" hook post-tool-use < \"$2\"",
            "sh",
            BERTH_EXECUTABLE,
        ])
        .arg(payload)
        .current_dir(&self.issuing)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove(SESSION_ENVIRONMENT);
        Ok(hook)
    }

    /// Another session commits `done.rs` in this worktree, and its checkpoint holds that commit.
    fn checkpoint_done_file(&self, contents: &str) -> TestResult {
        let claimed = run_berth_with_session(
            &self.issuing,
            &["claim", "file:done.rs", "--json"],
            HOLDER_SESSION,
        )?;
        require_success(&claimed, "claim of the finished work")?;
        fs::write(self.issuing.join("done.rs"), contents)?;
        GIT.run_without_hooks(&self.issuing, ["add", "done.rs"]);
        GIT.run_without_hooks(&self.issuing, ["commit", "--quiet", "-m", "done"]);
        let released = run_berth_with_session(
            &self.issuing,
            &["release", &claimed_reservation_id(&claimed)?, "--json"],
            HOLDER_SESSION,
        )?;
        assert_eq!(
            json_output(&released)?["payload"]["data"]["status"],
            "checkpointed"
        );
        Ok(())
    }
}

fn assert_quiet_mismatch(root: &Path, payload: &Value) -> TestResult {
    let output = run_post_tool_use(root, payload)?;
    assert_quiet_post_tool_use(&output)?;
    assert_foreign_files(&output, &[])
}

fn stated_mismatch(output: &Output) -> TestResult<String> {
    let context =
        hook_feedback(output, HookResponseEvent::PostToolUse, "mismatch")?.additional_context;
    assert!(context.contains("session_worktree_mismatch"), "{context}");
    Ok(context)
}

fn commit_nothing(worktree: &Path) {
    GIT.run_without_hooks(
        worktree,
        ["commit", "--quiet", "--allow-empty", "-m", "new work"],
    );
}

#[test]
fn a_mismatch_without_work_stays_quiet_without_a_journal_read() -> TestResult {
    let workless = WorklessMismatch::new()?;
    // The first check writes files of the new worktree, so the second one leaves the note.
    workless.answer_quietly()?;
    workless.answer_quietly()?;
    damage_journal(workless.repository.path())?;

    workless.answer_quietly()
}

#[test]
fn the_first_dirty_file_states_the_mismatch() -> TestResult {
    let workless = WorklessMismatch::new()?;
    workless.answer_quietly()?;
    fs::write(workless.issuing.join("loose.rs"), "// loose\n")?;

    let context = workless.stated_mismatch()?;
    assert!(context.contains("\"loose.rs\""), "{context}");
    Ok(())
}

#[test]
fn the_first_commit_states_the_mismatch() -> TestResult {
    let workless = WorklessMismatch::new()?;
    workless.answer_quietly()?;
    commit_nothing(&workless.issuing);

    let head = git_revision(&workless.issuing, "HEAD")?;
    let context = workless.stated_mismatch()?;
    assert!(
        context.contains(&format!("Berth found commit {head:.WARNING_COMMIT_CHARACTERS$} on no other integration branch, on no upstream of one and in no checkpoint of an open reservation.")),
        "{context}"
    );
    Ok(())
}

#[test]
fn a_mismatch_names_the_claim_and_work_of_a_covered_file() -> TestResult {
    let named = NamedClaims::new(&[("file:added.rs", PHASE_WORK_NAME, HOLDER_SESSION)])?;
    let context = stated_mismatch(&named.answer)?;
    let id = &named.reservation_ids[0];
    assert!(
        context.contains(&format!(
            "Reservation {id} (work {PHASE_WORK_NAME:?}) covers this changed file: \"added.rs\"."
        )),
        "{context}"
    );
    Ok(())
}

#[test]
fn a_second_selection_keeps_the_original_work_name() -> TestResult {
    let workless = WorklessMismatch::new()?;
    let id = claim_path(&workless.issuing, "local.rs", PHASE_WORK_NAME)?;
    let selected = run_berth_with_session(
        &workless.issuing,
        &["check", "file:local.rs", "--reservation", &id, "--json"],
        "another-session",
    )?;
    require_success(&selected, "select the claim under an earlier name")?;
    fs::write(workless.issuing.join("local.rs"), "// changed\n")?;
    let context = workless.stated_mismatch()?;
    assert!(
        context.contains(&format!(
            "Reservation {id} (work {PHASE_WORK_NAME:?}) covers this changed file: \"local.rs\"."
        )),
        "{context}"
    );
    Ok(())
}

#[test]
fn a_mismatch_names_both_the_commit_and_the_covered_file() -> TestResult {
    let workless = WorklessMismatch::new()?;
    let claimed = run_berth_with_session(
        &workless.issuing,
        &[
            "claim",
            "file:local.rs",
            "--plan",
            "README.md",
            "--phase",
            "repair",
            "--json",
        ],
        HOLDER_SESSION,
    )?;
    require_success(&claimed, "claim under a plan phase")?;
    let id = claimed_reservation_id(&claimed)?;
    commit_nothing(&workless.issuing);
    let head = git_revision(&workless.issuing, "HEAD")?;
    fs::write(workless.issuing.join("local.rs"), "// changed\n")?;

    let context = workless.stated_mismatch()?;
    assert!(
        context.contains(&format!("Berth found commit {head:.WARNING_COMMIT_CHARACTERS$} on no other integration branch, on no upstream of one and in no checkpoint of an open reservation.")),
        "{context}"
    );
    assert!(
        context.contains(&format!(
            "Reservation {id} (phase \"repair\") covers this changed file: \"local.rs\"."
        )),
        "{context}"
    );
    Ok(())
}

#[test]
fn the_same_mismatch_stays_quiet_after_compaction_and_resume() -> TestResult {
    let workless = WorklessMismatch::new()?;
    workless.start_after_warning("compact")?;
    workless.answer_quietly()?;
    workless.start("resume")?;
    workless.answer_quietly()
}

#[test]
fn another_unclaimed_file_after_resume_states_only_the_file_list() -> TestResult {
    let workless = WorklessMismatch::new()?;
    workless.start_after_warning("resume")?;
    fs::write(workless.issuing.join("second.rs"), "// second\n")?;
    let output = run_post_tool_use(&workless.issuing, &workless.payload)?;
    let context =
        hook_feedback(&output, HookResponseEvent::PostToolUse, "changed list")?.additional_context;
    assert_eq!(context.lines().count(), 1, "{context}");
    assert!(
        context.starts_with("No active claim in") && context.contains("second.rs"),
        "{context}"
    );
    Ok(())
}

#[test]
fn moving_to_another_wrong_folder_states_the_new_mismatch() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let (_first_directory, first) = add_worktree(&repository, "first-issuing")?;
    let (_second_directory, second) = add_worktree(&repository, "second-issuing")?;
    for folder in [first, second] {
        fs::write(folder.join("first.rs"), "// first\n")?;
        let payload = bash_payload(&folder, HELD_EDIT_SESSION);
        let warning = stated_mismatch(&run_post_tool_use(&folder, &payload)?)?;
        let root = folder.canonicalize()?;
        assert!(
            warning.contains(&format!("This command ran in {} (", root.display())),
            "{warning}"
        );
    }
    Ok(())
}

#[test]
fn returning_to_a_previous_unclaimed_file_list_stays_quiet() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let (_directory, issuing) = add_worktree_without_configuration(&repository, "issuing")?;
    let root = issuing.canonicalize()?;
    let payload = bash_payload(&root, HELD_EDIT_SESSION);
    fs::write(root.join("first.rs"), "// first\n")?;
    let first = stated_mismatch(&run_post_tool_use(&root, &payload)?)?;
    let single = format!(
        "No active claim in {} covers this changed file: \"first.rs\".",
        root.display()
    );
    assert!(first.lines().any(|line| line == single), "{first}");

    let second = root.join("second.rs");
    fs::write(&second, "// second\n")?;
    let output = run_post_tool_use(&root, &payload)?;
    let context =
        hook_feedback(&output, HookResponseEvent::PostToolUse, "changed list")?.additional_context;
    assert_eq!(
        context,
        format!(
            "No active claim in {} covers these changed files: \"first.rs\", \"second.rs\".",
            root.display()
        )
    );

    fs::remove_file(second)?;
    assert_quiet_mismatch(&root, &payload)
}

#[test]
fn selecting_another_folder_after_resume_states_the_new_mismatch() -> TestResult {
    let workless = WorklessMismatch::new()?;
    workless.start_after_warning("resume")?;
    let cleared = run_berth_with_session(
        workless.repository.path(),
        &["identity", "clear-session", "--json"],
        QUIET_DRIFT_SESSION,
    )?;
    require_success(&cleared, "clear the first selection")?;
    let (directory, other) = add_worktree(&workless.repository, "next-holder")?;
    let claimed = run_berth_with_session(
        &other,
        &["claim", "file:other.rs", "--run", SECOND_RUN, "--json"],
        QUIET_DRIFT_SESSION,
    )?;
    require_success(&claimed, "claim in another folder")?;
    let warning = workless.stated_mismatch()?;
    assert!(
        warning.contains(&claimed_reservation_id(&claimed)?),
        "{warning}"
    );
    drop(directory);
    Ok(())
}

#[test]
fn a_second_commit_does_not_repeat_the_mismatch() -> TestResult {
    let workless = WorklessMismatch::new()?;
    commit_nothing(&workless.issuing);
    workless.stated_mismatch()?;
    commit_nothing(&workless.issuing);

    workless.answer_quietly()
}

#[test]
fn a_second_covered_file_does_not_repeat_the_mismatch() -> TestResult {
    let workless = WorklessMismatch::new()?;
    let claimed = run_berth_with_session(
        &workless.issuing,
        &["claim", "file:first.rs", "file:second.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claimed, "claim of both files")?;
    fs::write(workless.issuing.join("first.rs"), "// first\n")?;
    workless.stated_mismatch()?;
    fs::write(workless.issuing.join("second.rs"), "// second\n")?;

    assert_quiet_post_tool_use(&run_post_tool_use(&workless.issuing, &workless.payload)?)
}

/// Merge `main` without a fast-forward, and return whether Git merged each file by itself.
fn merge_main(worktree: &Path, commit_argument: &str) -> TestResult<bool> {
    let merged = git_command(BERTH_EXECUTABLE)
        .args(["-c", "core.hooksPath=/dev/null", "merge", "--no-ff"])
        .args([commit_argument, "main"])
        .current_dir(worktree)
        .output()?;
    Ok(merged.status.success())
}

#[test]
fn a_clean_merge_of_the_trunk_stays_quiet_until_the_next_commit() -> TestResult {
    let workless = WorklessMismatch::new()?;
    commit_fixture_file(workless.repository.path(), "next.rs")?;
    assert!(merge_main(&workless.issuing, "--no-edit")?);
    workless.answer_quietly()?;
    commit_nothing(&workless.issuing);

    workless.stated_mismatch().map(drop)
}

#[test]
fn a_dirty_file_skips_the_clean_merge_comparison() -> TestResult {
    for staged in [false, true] {
        let workless = WorklessMismatch::new()?;
        let root = workless.repository.path();
        commit_fixture_file(root, "next.rs")?;
        assert!(merge_main(&workless.issuing, "--no-edit")?);
        let head = git_revision(&workless.issuing, "HEAD")?;
        fs::write(workless.issuing.join("local.rs"), "// changed\n")?;
        if staged {
            GIT.run_without_hooks(&workless.issuing, ["add", "local.rs"]);
        }
        assert_dirty_merge_warning(&workless, &head)?;
    }
    Ok(())
}

fn assert_dirty_merge_warning(workless: &WorklessMismatch, head: &str) -> TestResult {
    let root = workless.repository.path();
    let trace = root.join(".git/dirty-merge-trace");
    let output = capture_git_trace(&mut workless.hook()?, &trace)?;
    assert_no_file_holders(&output)?;
    let context = stated_mismatch(&output)?;
    assert!(context.contains(&format!(
        "Berth found merge {head:.WARNING_COMMIT_CHARACTERS$} on no other integration branch, on no upstream of one and in no checkpoint of an open reservation. Berth did not check the merge results because a changed file already causes this warning."
    )), "{context}");
    // The command summary omits the installation probe. Count every Git start in the raw trace.
    let mut verbs = Vec::new();
    for line in fs::read_to_string(trace.with_extension("events"))?.lines() {
        let event: Value = from_str(line)?;
        if event["event"] == "start" {
            let arguments = required_array(&event, "/argv", "Git start")?;
            let verb = arguments
                .iter()
                .skip(1)
                .filter_map(Value::as_str)
                .find(|argument| !argument.starts_with('-'))
                .ok_or_else(|| failure(format!("Git start has no verb in {line}")))?;
            verbs.push(verb.to_owned());
        }
    }
    assert_eq!(verbs, ["config", "rev-list"]);
    let commands = fs::read_to_string(trace)?;
    assert_eq!(
        commands
            .lines()
            .filter(|line| line.starts_with("diff --cached "))
            .count(),
        0,
        "{commands}"
    );
    assert_eq!(
        commands
            .lines()
            .filter(|line| line.starts_with("rev-list ")
                && line.contains("--parents")
                && line.contains("--max-count="))
            .count(),
        1,
        "{commands}"
    );
    assert!(
        !commands.lines().any(|line| line.starts_with("merge-tree ")),
        "{commands}"
    );
    assert!(!root.join(FAILED_MERGES_PATH).try_exists()?);
    Ok(())
}

#[test]
fn a_merge_with_an_added_change_states_the_mismatch() -> TestResult {
    let workless = WorklessMismatch::new()?;
    commit_fixture_file(workless.repository.path(), "next.rs")?;
    assert!(merge_main(&workless.issuing, "--no-commit")?);
    commit_fixture_file(&workless.issuing, "added.rs")?;

    let head = git_revision(&workless.issuing, "HEAD")?;
    let context = workless.stated_mismatch()?;
    assert!(
        context.contains(&format!(
            "Berth found merge {head:.WARNING_COMMIT_CHARACTERS$} on no other integration branch, on no upstream of one and in no checkpoint of an open reservation. It differs from Git's own merge of its parents or needed a conflict resolution."
        )),
        "{context}"
    );
    Ok(())
}

#[test]
fn a_merge_with_a_resolved_conflict_states_the_mismatch() -> TestResult {
    let workless = WorklessMismatch::new()?;
    workless.checkpoint_done_file("// done\n")?;
    commit_fixture_file(workless.repository.path(), "done.rs")?;
    assert!(!merge_main(&workless.issuing, "--no-edit")?);
    fs::write(workless.issuing.join("done.rs"), "// both\n")?;
    GIT.run_without_hooks(&workless.issuing, ["add", "done.rs"]);
    GIT.run_without_hooks(&workless.issuing, ["commit", "--quiet", "-m", "merge main"]);

    workless.stated_mismatch().map(drop)
}

#[test]
fn a_merge_that_git_cannot_repeat_states_the_mismatch() -> TestResult {
    let workless = WorklessMismatch::new()?;
    commit_fixture_file(workless.repository.path(), "next.rs")?;
    assert!(merge_main(&workless.issuing, "--no-edit")?);
    let root = workless.repository.path();
    let directory = TempDir::new()?;
    let starts = directory.path().join("starts");
    DirectorySnapshot::write_shared_shell_script(
        &directory.path().join(GIT_BINARY),
        &format!(
            "#!/bin/sh\ncase \" $* \" in *\" merge-tree \"*) echo start >> '{}'; exit 128 ;; esac\nexec '{}' \"$@\"\n",
            starts.display(),
            git_binary()?
        ),
    );
    let failing_hook = || -> TestResult<Output> {
        // Without its note, the hook does the complete check again.
        for note in quiet_notes(root)? {
            fs::remove_file(note)?;
        }
        let mut hook = workless.hook()?;
        hook.env("PATH", path_with_first(directory.path())?);
        Ok(hook.output()?)
    };

    stated_mismatch(&failing_hook()?)?;
    // The reader has the statement, and the failed merge does not start again.
    assert_quiet_post_tool_use(&failing_hook()?)?;
    assert_eq!(fs::read_to_string(&starts)?.lines().count(), 1);

    fs::remove_file(root.join(FAILED_MERGES_PATH))?;
    assert_quiet_post_tool_use(&failing_hook()?)?;
    assert_eq!(fs::read_to_string(&starts)?.lines().count(), 2);
    Ok(())
}

/// The hook and `drift` ask the same question about a merge commit, so one merge answers both.
#[test]
fn the_hook_and_drift_share_the_merge_of_a_merge_commit() -> TestResult {
    let workless = WorklessMismatch::new()?;
    let root = workless.repository.path();
    let commit_on_main = |contents: &str| -> TestResult {
        fs::write(root.join("done.rs"), contents)?;
        GIT.run_without_hooks(root, ["add", "done.rs"]);
        GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "main"]);
        Ok(())
    };
    // Both sides change `done.rs`, and Git merges it by itself: drift asks only about such a file.
    commit_on_main("first\n2\n3\n4\n5\n6\n7\n8\nlast\n")?;
    GIT.run_without_hooks(&workless.issuing, ["merge", "--quiet", "--ff-only", "main"]);
    workless.checkpoint_done_file("branch\n2\n3\n4\n5\n6\n7\n8\nlast\n")?;
    let claimed = run_berth_with_session(
        &workless.issuing,
        &["claim", "file:own.rs", "--json"],
        MERGING_SESSION,
    )?;
    require_success(&claimed, "claim before the merge")?;
    commit_on_main("first\n2\n3\n4\n5\n6\n7\n8\nmain\n")?;
    assert!(merge_main(&workless.issuing, "--no-edit")?);
    let merge = git_revision(&workless.issuing, "HEAD")?;
    let saved_merges = root.join(SAVED_MERGES_PATH);
    let is_answer = |answer: &Value| answer["comparison"]["compared"] == merge.as_str();
    let saved = || saved_answers(&saved_merges);
    let traces = TempDir::new()?;
    let merges = |command: &mut Command, name: &str| -> TestResult<(Output, usize)> {
        let trace = traces.path().join(name);
        let output = capture_git_trace(command, &trace)?;
        let merges = fs::read_to_string(&trace)?
            .lines()
            .filter(|command| command.starts_with("merge-tree "))
            .count();
        Ok((output, merges))
    };
    let drift = || {
        let mut drift = berth_command(BERTH_EXECUTABLE);
        drift
            .args(["drift", "--full", "--json"])
            .current_dir(&workless.issuing)
            .env(SESSION_ENVIRONMENT, MERGING_SESSION);
        drift
    };

    // The board saves the merges of the recorded extents, which are other questions.
    run_berth(&workless.issuing, &["board", "--json"])?;
    let (first, first_merges) = merges(&mut workless.hook()?, "first")?;
    assert_quiet_post_tool_use(&first)?;
    assert_eq!(first_merges, 1);
    assert!(saved()?.iter().any(is_answer));
    // Without its note, the hook does the complete check again.
    for note in quiet_notes(root)? {
        fs::remove_file(note)?;
    }
    let (second, second_merges) = merges(&mut workless.hook()?, "second")?;
    assert_quiet_post_tool_use(&second)?;
    assert_eq!(second_merges, 0);

    let (drifted, drift_merges) = merges(&mut drift(), "drift")?;
    require_success(&drifted, "drift after the merge")?;
    assert_eq!(drift_merges, 0);
    // Drift merges again without the answer of the hook, so it asks the same question.
    let mut record: Value = serde_json::from_slice(&fs::read(&saved_merges)?)?;
    record["answers"]
        .as_array_mut()
        .ok_or("missing answers")?
        .retain(|answer| !is_answer(answer));
    fs::write(&saved_merges, serde_json::to_vec(&record)?)?;
    let (_, repeated_merges) = merges(&mut drift(), "drift-again")?;
    assert_eq!(repeated_merges, 1);
    assert!(saved()?.iter().any(is_answer));
    Ok(())
}

/// Only the answer after a Bash call is quiet.
#[test]
fn the_edit_hook_refuses_a_mismatch_without_work() -> TestResult {
    let workless = WorklessMismatch::new()?;
    workless.answer_quietly()?;

    let refused = run_pre_tool_use(
        &workless.issuing,
        &edit_payload(&workless.issuing, "loose.rs", Some(QUIET_DRIFT_SESSION)),
    )?;
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    let refusal = String::from_utf8(refused.stderr)?;
    assert!(refusal.contains("session_worktree_mismatch"), "{refusal}");
    Ok(())
}

/// The checkpoint of another session holds its commit, and no reservation holds the next one.
#[test]
fn a_commit_after_a_checkpoint_states_the_mismatch() -> TestResult {
    let workless = WorklessMismatch::new()?;
    workless.checkpoint_done_file("// done\n")?;
    workless.answer_quietly()?;
    commit_nothing(&workless.issuing);

    workless.stated_mismatch().map(drop)
}

/// The trunk moves with each commit in its own checkout, so only its upstream shows a new commit.
#[test]
fn a_commit_on_the_checked_out_trunk_states_the_mismatch() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    for arguments in [
        ["config", "branch.main.remote", "origin"],
        ["config", "branch.main.merge", "refs/heads/main"],
        [
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
        ["update-ref", "refs/remotes/origin/main", "HEAD"],
    ] {
        run_git(repository.path(), &arguments)?;
    }
    let (_holder_directory, holder) = add_worktree(&repository, "trunk-mismatch-holder")?;
    let claimed = run_berth_with_session(
        &holder,
        &["claim", "file:seed.rs", "--json"],
        QUIET_DRIFT_SESSION,
    )?;
    require_success(&claimed, "claim in the holder worktree")?;
    let payload = bash_payload(repository.path(), QUIET_DRIFT_SESSION);
    assert_quiet_post_tool_use(&run_post_tool_use(repository.path(), &payload)?)?;
    commit_nothing(repository.path());

    stated_mismatch(&run_post_tool_use(repository.path(), &payload)?).map(drop)
}

#[test]
fn a_change_of_the_git_path_case_ends_the_quiet_note() -> TestResult {
    let worktree = QuietWorktree::new()?;
    let configuration = worktree.repository.path().join(".git/config");
    let mut text = fs::read_to_string(&configuration)?;
    text.push_str(if text.to_lowercase().contains("ignorecase = true") {
        IGNORE_CASE_OFF_CONFIGURATION
    } else {
        IGNORE_CASE_ON_CONFIGURATION
    });
    fs::write(&configuration, text)?;

    worktree.assert_checked_again()
}

#[test]
fn a_worktree_mismatch_with_a_foreign_held_file_stays_quiet_without_a_journal_read() -> TestResult {
    let mismatched = MismatchedWorktree::new()?;
    let repository = &mismatched.worktree.repository;
    let (_foreign_directory, foreign) = add_worktree(repository, "mismatch-foreign")?;
    let claimed = run_berth_with_session(
        &foreign,
        &["claim", "file:foreign.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claimed, "foreign claim")?;
    // A holder without work of its own protects nothing.
    fs::write(foreign.join("foreign.rs"), "// holder\n")?;
    fs::write(repository.path().join("foreign.rs"), "// foreign\n")?;
    mismatched.worktree.answer()?;

    assert_repeats_without_a_journal_read(repository.path(), &["foreign.rs"], || {
        mismatched.worktree.answer()
    })
}

/// The changed file stays the same, so only the new journal record ends the note.
#[test]
fn a_foreign_claim_of_a_changed_file_ends_the_quiet_note() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    let (_foreign_directory, foreign) = add_worktree(&incursion.repository, "late-foreign")?;
    // A holder without work of its own protects nothing.
    dirty_source(&foreign, "late.rs")?;
    fs::write(incursion.straying_root.join("late.rs"), "// caller\n")?;
    incursion.repeat_until_noted()?;
    // Drift added the file to the caller's reservation, so the other unit must answer the overlap.
    let claim = run_berth_with_session(
        &foreign,
        &[
            "claim",
            "file:late.rs",
            "--after",
            &incursion.straying_reservation_id,
            "--overlap-why",
            "later change",
            "--why",
            "foreign edit",
            "--json",
        ],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "later foreign claim")?;

    assert_foreign_files(
        &incursion.report_another_bash_call()?,
        &["late.rs", "path-0.rs"],
    )
}

/// Another run holds the worktree, so each call must ask for the scope again.
#[test]
fn a_refused_second_run_leaves_no_quiet_note() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    claim_seed(root)?;
    fs::write(root.join("new.rs"), "// second run\n")?;
    let payload = bash_payload(root, "second-run-session");
    let answer = || spawn_tool_use_with_run(root, &payload, SECOND_RUN, "post-tool-use");
    let refused = answer()?;
    assert_stop_causes(&refused, &["scope_acquisition_refused"])?;
    assert!(
        String::from_utf8_lossy(&refused.stdout).contains("cannot acquire work here"),
        "{refused:?}"
    );

    for _ in 0..2 {
        assert_quiet_post_tool_use(&answer()?)?;
        assert_eq!(quiet_notes(root)?, [] as [PathBuf; 0]);
    }
    Ok(())
}

/// The next reconciliation must try the repair of the retention ref again.
#[test]
fn a_deferred_maintenance_leaves_no_quiet_note() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_holder_directory, holder) = add_worktree(&repository, "deferred-holder")?;
    checkpoint_phase(&holder, &["check", "file:finished.rs", "--json"])?;
    let retention_ref = fs::read_dir(repository.path().join(".git/refs/cargo-berth/reservations"))?
        .next()
        .ok_or_else(|| failure("the checkpoint should have a retention ref"))??
        .path();
    fs::remove_file(&retention_ref)?;
    let lock = retention_ref.with_extension("lock");
    // The age of a lock from the future is not known, so each notice has the same text.
    File::create(&lock)?.set_modified(SystemTime::now() + Duration::from_hours(1))?;
    let payload = bash_payload(&holder, "director.phase-1");
    let stated = run_post_tool_use(&holder, &payload)?;
    assert!(
        String::from_utf8_lossy(&stated.stdout).contains("Retention-ref maintenance deferred:"),
        "{stated:?}"
    );

    for _ in 0..2 {
        assert_quiet_post_tool_use(&run_post_tool_use(&holder, &payload)?)?;
        assert_eq!(quiet_notes(repository.path())?, [] as [PathBuf; 0]);
    }

    fs::remove_file(&lock)?;
    assert_quiet_post_tool_use(&run_post_tool_use(&holder, &payload)?)?;
    assert!(retention_ref.exists());
    assert_eq!(quiet_notes(repository.path())?.len(), 1);
    Ok(())
}

#[test]
fn a_repeated_alert_stays_quiet_without_a_journal_read() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let worktrees = TempDir::new()?;
    let (holder, reservation_id) = observed_merge_holder(&repository, worktrees.path())?;
    drift_after_trunk_removal(&repository, &holder, &reservation_id)?;
    let payload = bash_payload(&holder, HOLDER_SESSION);
    let stated = run_post_tool_use(&holder, &payload)?;
    hook_feedback(&stated, HookResponseEvent::PostToolUse, "standing alert")?;

    assert_repeats_without_a_journal_read(repository.path(), &[], || {
        run_post_tool_use(&holder, &payload)
    })
}

/// A subagent has its own context, so the note of the main agent does not hide the stop from it.
#[test]
fn a_repeated_stop_stays_quiet_without_a_journal_read() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    commit_foreign_write(&incursion, "commit the foreign write")?;
    incursion.repeat_until_noted()?;
    let mut subagent = bash_payload(&incursion.straying_root, INCURSION_SESSION);
    subagent["agent_id"] = Value::String("repeated-stop-subagent".to_owned());
    let standing = run_post_tool_use(&incursion.straying_root, &subagent)?;
    assert_stop_causes(&standing, &["incursion"])?;
    incursion.repeat_until_noted()?;

    assert_repeats_without_a_journal_read(incursion.repository.path(), &[], || {
        incursion.report_another_bash_call()
    })
}

#[test]
fn a_stated_open_incursion_stays_quiet_without_a_journal_read() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    assert_states_an_incursion(&incursion.output)?;
    incursion.repeat_until_noted()?;

    assert_repeats_without_a_journal_read(incursion.repository.path(), &["path-0.rs"], || {
        incursion.report_another_bash_call()
    })
}

#[test]
fn a_resolved_incursion_ends_the_quiet_note() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    incursion.repeat_until_noted()?;
    let resolved = run_berth_with_session(
        &incursion.straying_root,
        &[
            "resolve",
            &incursion.straying_reservation_id,
            "--every-incursion",
            "--json",
        ],
        INCURSION_SESSION,
    )?;
    require_success(&resolved, "bulk incursion answer")?;

    incursion.assert_checked_again()
}

#[test]
fn an_answer_by_the_other_unit_ends_the_quiet_note() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    incursion.repeat_until_noted()?;
    let incident = incursion
        .incidents
        .first()
        .ok_or_else(|| failure("the Bash call should enter one reservation"))?;
    let resolved = run_berth_with_session(
        &incursion.repository.path().join(FIRST_HOLDER_WORKTREE),
        &[
            "resolve",
            &incursion.straying_reservation_id,
            "--incursion",
            &incident.incident_id,
            "--json",
        ],
        "incursion-holder-0",
    )?;
    require_success(&resolved, "answer by the other unit")?;

    incursion.assert_checked_again()
}

#[test]
fn a_switch_to_another_branch_and_back_ends_the_quiet_note() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    let root = &incursion.straying_root;
    run_git(root, &["branch", "other"])?;
    incursion.repeat_until_noted()?;
    run_git(root, &["switch", "--quiet", "other"])?;
    run_git(root, &["switch", "--quiet", "-"])?;

    incursion.assert_checked_again()
}

#[test]
fn a_release_by_the_other_unit_ends_the_quiet_note() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    incursion.repeat_until_noted()?;
    let incident = incursion
        .incidents
        .first()
        .ok_or_else(|| failure("the Bash call should enter one reservation"))?;
    let holder = incursion.repository.path().join(FIRST_HOLDER_WORKTREE);
    fs::remove_file(holder.join("path-0.rs"))?;
    let released = run_berth_with_session(
        &holder,
        &["release", &incident.foreign_reservation_id, "--json"],
        "incursion-holder-0",
    )?;
    require_success(&released, "release by the other unit")?;

    incursion.assert_checked_again()
}

#[test]
fn a_new_incident_ends_the_quiet_note() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    let (_second_directory, second) = add_worktree(&incursion.repository, "second-holder")?;
    dirty_source(&second, "second.rs")?;
    claim_path(&second, "second.rs", HOLDER_SESSION)?;
    incursion.repeat_until_noted()?;
    fs::write(incursion.straying_root.join("second.rs"), "// entered\n")?;

    let stated = incursion.report_another_bash_call()?;

    assert_states_an_incursion(&stated)?;
    assert!(
        String::from_utf8_lossy(&stated.stdout).contains("second.rs"),
        "{stated:?}"
    );
    assert_foreign_files(&stated, &["path-0.rs", "second.rs"])
}

/// Git refuses the ref of a commit that no record names. The first Bash call gives the notice. The
/// next call also makes a complete check, but the same lock gives no second notice.
#[test]
fn a_refused_ref_is_stated_one_time_for_its_lock() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    let root = incursion.repository.path();
    let holder = root.join(FIRST_HOLDER_WORKTREE);
    let id = &incursion.incidents[0].foreign_reservation_id;
    let file = r"bad\name.rs";
    fs::write(holder.join(file), "// later work\n")?;
    GIT.run_without_hooks(&holder, ["--literal-pathspecs", "add", file]);
    GIT.run_without_hooks(&holder, ["commit", "--quiet", "-m", "later work"]);
    let later = GIT.stdout(&holder, ["rev-parse", "HEAD"]);
    let reference = format!("refs/cargo-berth/heads/{id}/{later}");
    let lock = lock_reference(root, &reference);
    let entered = incursion.straying_root.join("path-0.rs");

    fs::write(&entered, "// first change\n")?;
    let first = incursion.report_another_bash_call()?;
    let notice = String::from_utf8_lossy(&first.stdout);
    for fact in [
        &format!("{reference}.lock"),
        &format!("Reservation {id} stays open"),
    ] {
        assert!(notice.contains(fact), "{fact} is not in: {notice}");
    }

    fs::write(&entered, "// second change\n")?;
    let second = incursion.report_another_bash_call()?;
    assert!(lock.exists(), "the same lock should still refuse the ref");
    assert_quiet_post_tool_use(&second)
}

#[test]
fn post_tool_use_states_the_auto_widen_notice() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let claimed = run_berth_with_session(
        repository.path(),
        &["claim", "file:seed.rs", "--json"],
        WIDENING_SESSION,
    )?;
    require_success(&claimed, "widening claim")?;
    let reservation_id = claimed_reservation_id(&claimed)?;
    fs::write(repository.path().join("widened.rs"), "// widened\n")?;

    let output = run_post_tool_use(
        repository.path(),
        &bash_payload(repository.path(), WIDENING_SESSION),
    )?;

    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "widening")?;
    let added_line = format!("cargo-berth added widened.rs to reservation {reservation_id}");
    assert_eq!(feedback.system_message, added_line);
    assert_eq!(feedback.additional_context, added_line);
    assert_post_tool_use_feedback_matches_corpus(
        &output,
        POST_TOOL_USE_WIDENED_ENTRY,
        &[CorpusIdentifier {
            observed: reservation_id,
            frozen:   "reservation-widened".to_owned(),
        }],
    )
}

#[test]
fn a_plan_shrink_after_checkpoint_never_makes_the_next_phases_drift_ambiguous() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let trunk = repository.path();
    let plan = "README.md";
    let (_holder_directory, holder) =
        add_worktree_without_configuration(&repository, "plan-shrink-holder")?;
    checkpoint_phase(&holder, &["check", "file:finished.rs", "--json"])?;
    assert!(
        read_journal(trunk)
            .iter()
            .all(|event| event["source"]["kind"] != "work_plan")
    );
    let next_path = "next.rs";
    let next_unclaimed = "next-unclaimed.rs";
    let before = read_journal(trunk).len();

    let edit = run_pre_tool_use(&holder, &edit_payload(&holder, plan, Some("director")))?;
    require_success(&edit, "the plan shrink edit")?;
    let foreign_edit = run_pre_tool_use(trunk, &edit_payload(trunk, plan, Some("other-worker")))?;
    assert_refused_for_scope(
        &foreign_edit,
        "file:README.md",
        "foreign plan edit during closeout",
    )?;
    fs::write(holder.join(plan), "# Phase one as built\n")?;
    GIT.run_without_hooks(&holder, ["commit", "--quiet", "-am", "shrink phase one"]);
    let next = run_berth_with_session(
        &holder,
        &["check", "file:next.rs", "--json"],
        "director.phase-2",
    )?;
    require_success(&next, "the next phase's first touch")?;
    let next_envelope = json_output(&next)?;
    let next_id = required_string(
        &next_envelope,
        "/payload/data/acquisition/reservation_id",
        "the next phase's first touch",
    )?;
    begin_bash(&holder, "director")?;
    fs::write(holder.join(next_path), "// next phase work\n")?;
    fs::write(
        holder.join(next_unclaimed),
        "// new path from the next phase\n",
    )?;

    let drift = run_post_tool_use(&holder, &bash_payload(&holder, "director"))?;
    require_success(&drift, "the director's drift after the next phase starts")?;
    let feedback = String::from_utf8(drift.stdout)?;
    let events = read_journal(trunk);
    let plan_reservations = plan_reservations_with_extents(&events[before..], plan)?;
    assert!(
        !feedback.contains("DRIFT ATTRIBUTION REQUIRED"),
        "plan reservations and merge extents: {plan_reservations:?}\ndrift feedback: {feedback}"
    );
    assert!(
        feedback.contains(&format!(
            "cargo-berth added {next_unclaimed} to reservation {next_id}"
        )),
        "{feedback}"
    );
    assert_eq!(plan_reservations.len(), 1, "{plan_reservations:?}");
    let (id, source, extent) = &plan_reservations[0];
    assert_eq!(source["kind"], "plan_shrink");
    assert_eq!(
        extent["scopes"],
        serde_json::json!([{"kind": "file", "path": plan}])
    );
    GIT.run_without_hooks(
        trunk,
        ["merge", "--quiet", "--ff-only", "plan-shrink-holder"],
    );
    let settled = run_berth(&holder, &["board", "--reservation", id, "--json"])?;
    require_success(&settled, "the integrated plan reservation board row")?;
    assert_eq!(
        json_output(&settled)?["payload"]["data"]["lifecycle"]["status"],
        "released_after_checkpoint"
    );
    let events = read_journal(trunk);
    assert!(
        events.iter().any(|event| {
            event["op"] == "release"
                && event["reservation_id"] == *id
                && event["disposition"]["kind"] == "integrated"
                && event["source"] == "reconciliation"
        }),
        "the integrated plan hold releases during reconciliation"
    );
    Ok(())
}

fn plan_reservations_with_extents<'events>(
    events: &'events [Value],
    plan: &str,
) -> TestResult<Vec<(&'events str, &'events Value, &'events Value)>> {
    let plan_scopes = serde_json::json!([{"kind": "file", "path": plan}]);
    events
        .iter()
        .filter(|event| event["op"] == "claim" && event["scopes"] == plan_scopes)
        .map(|event| {
            let id = required_string(event, "/reservation_id", "plan-only claim")?;
            let extent = events
                .iter()
                .rev()
                .filter(|event| event["op"] == "holder_merge_extent_observed")
                .find(|event| {
                    event["reservations"]
                        .as_array()
                        .is_some_and(|reservations| {
                            reservations
                                .iter()
                                .any(|reservation| reservation["reservation_id"] == id)
                        })
                })
                .ok_or_else(|| failure("the plan reservation should have a merge extent"))?;
            Ok((id, &event["source"], &extent["extent"]))
        })
        .collect()
}

#[test]
fn a_bash_write_after_checkpoint_creates_an_exact_path_hold() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let trunk = repository.path();
    let plan = "README.md";
    let (_directory, holder) = add_worktree_without_configuration(&repository, "bash-shrink")?;
    checkpoint_phase(
        &holder,
        &[
            "claim",
            "file:finished.rs",
            "--plan",
            plan,
            "--phase",
            "1",
            "--json",
        ],
    )?;
    begin_bash(&holder, "director")?;
    let before = read_journal(trunk).len();
    fs::write(
        holder.join(plan),
        "# Phase one as built
",
    )?;
    let output = run_post_tool_use(&holder, &bash_payload(&holder, "director"))?;
    require_success(&output, "the Bash write after checkpoint")?;
    let events = read_journal(trunk);
    let claims = events[before..]
        .iter()
        .filter(|event| event["op"] == "claim")
        .collect::<Vec<_>>();
    assert_eq!(claims.len(), 1, "{claims:?}");
    assert_eq!(
        claims[0]["scopes"],
        serde_json::json!([{"kind": "file", "path": plan}])
    );
    assert_eq!(claims[0]["source"]["kind"], "plan_shrink");
    let reread = run_post_tool_use(&holder, &bash_payload(&holder, "next-reader"))?;
    assert_foreign_files(&reread, &[])
}

#[test]
fn a_bash_write_after_checkpoint_creates_one_hold_per_free_path() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let trunk = repository.path();
    let (_directory, holder) = add_worktree_without_configuration(&repository, "bash-two-files")?;
    checkpoint_phase(&holder, &["check", "file:finished.rs", "--json"])?;
    let paths = ["README.md", "README-next.md"];
    begin_bash(&holder, "director")?;
    let before = read_journal(trunk).len();
    for path in paths {
        fs::write(holder.join(path), "# Phase one as built\n")?;
    }
    let output = run_post_tool_use(&holder, &bash_payload(&holder, "director"))?;
    require_success(&output, "the Bash write after checkpoint")?;
    let events = read_journal(trunk);
    let claims = events[before..]
        .iter()
        .filter(|event| event["op"] == "claim")
        .collect::<Vec<_>>();
    assert_eq!(claims.len(), paths.len(), "{claims:?}");
    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "two new holds")?;
    for path in paths {
        let scope = serde_json::json!([{"kind": "file", "path": path}]);
        let claim = claims
            .iter()
            .find(|event| event["source"]["kind"] == "plan_shrink" && event["scopes"] == scope)
            .ok_or_else(|| failure(format!("{path} needs its own hold: {claims:?}")))?;
        let id = required_string(claim, "/reservation_id", "the new hold")?;
        let line = format!("cargo-berth reserved {path} for this worktree (new reservation {id})");
        assert!(feedback.additional_context.contains(&line), "{feedback:?}");
    }
    Ok(())
}

#[test]
fn the_next_phase_check_acquires_a_path_from_a_checkpoint_gap_hold() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let trunk = repository.path();
    let (_directory, holder) = add_worktree_without_configuration(&repository, "hold-transfer")?;
    checkpoint_phase(&holder, &["check", "file:finished.rs", "--json"])?;
    let edit = run_pre_tool_use(
        &holder,
        &edit_payload(&holder, "README.md", Some("director")),
    )?;
    require_success(&edit, "the plan shrink edit")?;
    let events = read_journal(trunk);
    let hold = events
        .iter()
        .find(|event| event["source"]["kind"] == "plan_shrink")
        .ok_or_else(|| failure("the edit should create a plan shrink hold"))?;
    let hold_id = required_string(hold, "/reservation_id", "the plan shrink hold")?;
    let next = run_berth_with_session(
        &holder,
        &["check", "file:README.md", "--json"],
        "director.phase-2",
    )?;
    require_success(&next, "the next phase's check")?;
    let envelope = json_output(&next)?;
    let acquisition = &envelope["payload"]["data"]["acquisition"];
    let phase_id = required_string(acquisition, "/reservation_id", "the next phase's check")?;
    assert_ne!(phase_id, hold_id, "{acquisition}");
    assert_eq!(acquisition["kind"], "appended");
    assert_eq!(
        acquisition["session_mapping_publication"]["status"],
        "published"
    );
    let events = read_journal(trunk);
    let appended = &events[events
        .iter()
        .position(|event| event["op"] == "claim" && event["reservation_id"] == phase_id)
        .ok_or_else(|| failure("the next phase should append its reservation"))?..];
    assert_eq!(
        appended[0]["scopes"],
        serde_json::json!([{"kind": "file", "path": "README.md"}])
    );
    assert!(
        appended.iter().any(|event| {
            event["op"] == "release"
                && event["reservation_id"] == hold_id
                && event["source"] == "reconciliation"
        }),
        "{appended:?}"
    );
    let existing = run_berth_with_session(
        &holder,
        &["check", "file:README.md", "--json"],
        "director.phase-2",
    )?;
    require_success(&existing, "the mapped phase's next check")?;
    assert_eq!(
        json_output(&existing)?["payload"]["data"]["acquisition"]["reservation_id"],
        phase_id
    );
    Ok(())
}

#[test]
fn explicit_check_updates_the_session_index_when_it_releases_a_plan_hold() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree_without_configuration(&repository, "hold-selection")?;
    checkpoint_phase(&holder, &["check", "file:finished.rs", "--json"])?;
    let edit = run_pre_tool_use(
        &holder,
        &edit_payload(&holder, "README.md", Some("director")),
    )?;
    require_success(&edit, "the plan shrink edit")?;
    let events = read_journal(root);
    let hold = events
        .iter()
        .find(|event| event["source"]["kind"] == "plan_shrink")
        .ok_or_else(|| failure("the edit should create a plan shrink hold"))?;
    let hold_id = required_string(hold, "/reservation_id", "plan hold")?;
    let session = "director.phase-2";
    let first = run_berth_with_session(&holder, &["claim", "file:README.md", "--json"], session)?;
    require_success(&first, "claim the plan")?;
    let first_id = claimed_reservation_id(&first)?;
    let clear = run_berth_with_session(&holder, &["identity", "clear-session", "--json"], session)?;
    require_success(&clear, "clear the first selection")?;
    let second = run_berth_with_session(&holder, &["claim", "file:other.rs", "--json"], session)?;
    require_success(&second, "select the second reservation")?;
    let second_id = claimed_reservation_id(&second)?;
    assert_ne!(first_id, second_id);
    let index = root.join(SESSION_MAPPING_PATH);
    let before: Value = serde_json::from_slice(&fs::read(&index)?)?;
    assert_eq!(before["identities"][session]["reservation_id"], second_id);
    let count = read_journal(root).len();
    let check = run_berth_with_session(
        &holder,
        &[
            "check",
            "--reservation",
            &first_id,
            "file:README.md",
            "--json",
        ],
        session,
    )?;
    require_success(&check, "check the held plan")?;
    let response = json_output(&check)?;
    assert_eq!(
        response["payload"]["data"]["acquisition"]["kind"], "already_held",
        "{response}"
    );
    let events = read_journal(root);
    assert!(
        events[count..]
            .iter()
            .any(|event| event["op"] == "release" && event["reservation_id"] == hold_id),
        "{events:?}"
    );
    let after: Value = serde_json::from_slice(&fs::read(&index)?)?;
    assert_eq!(after["identities"][session]["reservation_id"], first_id);
    Ok(())
}

#[test]
fn a_transferred_plan_hold_does_not_block_the_next_phase_checkpoint() -> TestResult {
    assert_checkpoint_after_hold_transfer(HoldTransferJournal::Recorded)
}

#[test]
fn a_legacy_transferred_plan_hold_does_not_block_the_next_phase_checkpoint() -> TestResult {
    assert_checkpoint_after_hold_transfer(HoldTransferJournal::Legacy)
}

#[derive(Clone, Copy)]
enum HoldTransferJournal {
    Recorded,
    Legacy,
}

fn assert_checkpoint_after_hold_transfer(journal_format: HoldTransferJournal) -> TestResult {
    let repository = TRANSFERRED_PLAN_HOLD.instantiate();
    let trunk = repository.path();
    let holder = trunk.join(TRANSFERRED_PLAN_HOLD_CHECKOUT);
    let phase_id = fs::read_to_string(trunk.join(TRANSFERRED_PLAN_HOLD_PHASE))?;
    let mut events = read_journal(trunk);
    let transfer = events
        .iter_mut()
        .find(|event| {
            event["op"] == "release"
                && event["source"] == "reconciliation"
                && event["disposition"]["kind"] == "kept_on_branch"
        })
        .ok_or_else(|| failure("the next phase should transfer the hold"))?;
    if matches!(journal_format, HoldTransferJournal::Legacy) {
        transfer
            .as_object_mut()
            .ok_or_else(|| failure("the transfer must be an object"))?
            .remove("kept_work");
        let mut journal = fs::File::create(trunk.join(JOURNAL_PATH))?;
        for event in events {
            serde_json::to_writer(&mut journal, &event)?;
            journal.write_all(b"\n")?;
        }
    } else {
        assert_eq!(transfer["kept_work"]["kind"], "hold_transfer");
    }
    let release = run_berth_with_session(
        &holder,
        &["release", &phase_id, "--json"],
        "director.phase-2",
    )?;
    assert_reservation_open(&release);
    assert_eq!(
        json_output(&release)?["payload"]["data"]["status"],
        "checkpointed"
    );
    Ok(())
}

#[test]
fn an_active_phase_edit_widens_the_phase_and_releases_the_checkpoint_gap_hold() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let trunk = repository.path();
    let plan = "README.md";
    let (_directory, holder) = add_worktree_without_configuration(&repository, "hold-widen")?;
    checkpoint_phase(&holder, &["check", "file:finished.rs", "--json"])?;
    let edit = run_pre_tool_use(&holder, &edit_payload(&holder, plan, Some("director")))?;
    require_success(&edit, "the plan shrink edit")?;
    let events = read_journal(trunk);
    let hold = events
        .iter()
        .find(|event| event["source"]["kind"] == "plan_shrink")
        .ok_or_else(|| failure("the edit should create a plan shrink hold"))?;
    let hold_id = required_string(hold, "/reservation_id", "the plan shrink hold")?;
    let session = "director.phase-2";
    let next = run_berth_with_session(&holder, &["check", "file:next.rs", "--json"], session)?;
    require_success(&next, "the next phase's check")?;
    let envelope = json_output(&next)?;
    let phase_id = required_string(
        &envelope,
        "/payload/data/acquisition/reservation_id",
        "the next phase's check",
    )?;
    let before = read_journal(trunk).len();

    let edit = run_pre_tool_use(&holder, &edit_payload(&holder, plan, Some(session)))?;
    require_success(&edit, "the active phase's plan edit")?;

    let events = read_journal(trunk);
    let mutations = events[before..]
        .iter()
        .filter(|event| matches!(event["op"].as_str(), Some("claim" | "widen" | "release")))
        .collect::<Vec<_>>();
    let [widen, release] = mutations.as_slice() else {
        return Err(failure(format!(
            "the phase should widen before the hold releases: {mutations:?}"
        )));
    };
    assert_eq!(widen["op"], "widen");
    assert_eq!(widen["reservation_id"], phase_id);
    assert_eq!(
        widen["added_scopes"],
        serde_json::json!([{"kind": "file", "path": plan}])
    );
    assert_eq!(release["op"], "release");
    assert_eq!(release["reservation_id"], hold_id);
    Ok(())
}

#[test]
fn a_plan_shrink_hold_releases_after_squash_integration() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let trunk = repository.path();
    let plan = "README.md";
    let (_directory, holder) = add_worktree_without_configuration(&repository, "squash-shrink")?;
    checkpoint_phase(
        &holder,
        &[
            "claim",
            "file:finished.rs",
            "--plan",
            plan,
            "--phase",
            "1",
            "--json",
        ],
    )?;
    let edit = run_pre_tool_use(&holder, &edit_payload(&holder, plan, Some("director")))?;
    require_success(&edit, "the plan shrink edit")?;
    let events = read_journal(trunk);
    let hold = events
        .iter()
        .find(|event| event["source"]["kind"] == "plan_shrink")
        .ok_or_else(|| failure("the edit should create a plan shrink hold"))?;
    let id = required_string(hold, "/reservation_id", "the plan shrink hold")?;
    fs::write(
        holder.join(plan),
        "# Phase one as built
",
    )?;
    GIT.run_without_hooks(&holder, ["commit", "--quiet", "-am", "shrink phase one"]);
    GIT.run_without_hooks(trunk, ["merge", "--quiet", "--squash", "squash-shrink"]);
    GIT.run_without_hooks(
        trunk,
        ["commit", "--quiet", "-m", "integrate phase and plan"],
    );
    let settled = run_berth(&holder, &["board", "--reservation", id, "--json"])?;
    require_success(&settled, "the squash-integrated plan hold")?;
    assert_eq!(
        json_output(&settled)?["payload"]["data"]["lifecycle"]["status"],
        "released_after_checkpoint"
    );
    let events = read_journal(trunk);
    assert!(events.iter().any(|event| {
        event["op"] == "release"
            && event["reservation_id"] == id
            && event["disposition"]["kind"] == "rewritten_integration"
            && event["source"] == "reconciliation"
    }));
    Ok(())
}

/// Only the plan file lands. No claim holds `notes.md`, so the hold ends, and its ref is the last
/// one that keeps the commit of `notes.md`.
#[test]
fn a_plan_shrink_hold_keeps_a_commit_with_a_file_that_did_not_land() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let trunk = repository.path();
    let plan = "README.md";
    let (_directory, holder) = add_worktree_without_configuration(&repository, "partial-shrink")?;
    checkpoint_phase(
        &holder,
        &[
            "claim",
            "file:finished.rs",
            "--plan",
            plan,
            "--phase",
            "1",
            "--json",
        ],
    )?;
    let edit = run_pre_tool_use(&holder, &edit_payload(&holder, plan, Some("director")))?;
    require_success(&edit, "the plan shrink edit")?;
    let events = read_journal(trunk);
    let hold = events
        .iter()
        .find(|event| event["source"]["kind"] == "plan_shrink")
        .ok_or_else(|| failure("the edit should create a plan shrink hold"))?;
    let id = required_string(hold, "/reservation_id", "the plan shrink hold")?;
    fs::write(holder.join(plan), "# Phase one as built\n")?;
    fs::write(holder.join("notes.md"), "# Notes\n")?;
    GIT.run_without_hooks(&holder, ["add", plan, "notes.md"]);
    GIT.run_without_hooks(&holder, ["commit", "--quiet", "-m", "shrink phase one"]);
    let shrink = git_revision(&holder, "HEAD")?;
    let recorded = run_berth(trunk, &["board", "--json"])?;
    require_success(&recorded, "the board before the landing")?;
    assert_eq!(
        git_revision(trunk, &format!("refs/cargo-berth/heads/{id}/{shrink}"))?,
        shrink
    );

    GIT.run_without_hooks(
        trunk,
        ["checkout", "partial-shrink", "--", plan, "finished.rs"],
    );
    GIT.run_without_hooks(trunk, ["commit", "--quiet", "-m", "integrate the plan"]);
    GIT.run_without_hooks(&holder, ["switch", "--quiet", "--detach", TRUNK_BRANCH]);
    GIT.run_without_hooks(&holder, ["branch", "--quiet", "-D", "partial-shrink"]);
    let settled = run_berth(trunk, &["board", "--json"])?;
    require_success(&settled, "the board after the landing")?;
    assert!(
        read_journal(trunk)
            .iter()
            .any(|event| event["op"] == "release" && event["reservation_id"] == id)
    );
    assert_eq!(
        git_revision(trunk, &format!("refs/cargo-berth/kept-work/{id}/{shrink}"))?,
        shrink
    );
    Ok(())
}

/// The command that ends the reservation runs in another session. The owner session gets the
/// message at its next hook, and no later hook repeats it.
#[test]
fn the_owner_session_learns_of_a_kept_commit_one_time() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let trunk = repository.path();
    let path = "kept.rs";
    let (_directory, holder) = add_worktree_without_configuration(&repository, "kept")?;
    let id = claim_path(&holder, path, HOLDER_SESSION)?;
    commit_fixture_file(&holder, path)?;
    let replaced = git_revision(&holder, "HEAD")?;
    require_success(
        &run_berth(trunk, &["board", "--json"])?,
        "the board that records the first commit",
    )?;
    fs::write(holder.join(path), "amended file\n")?;
    GIT.run_without_hooks(
        &holder,
        ["commit", "--quiet", "--all", "--amend", "--no-edit"],
    );
    require_success(
        &run_berth(trunk, &["board", "--json"])?,
        "the board that records the amended commit",
    )?;
    GIT.run_without_hooks(trunk, ["merge", "--quiet", "--squash", "kept"]);
    GIT.run_without_hooks(trunk, ["commit", "--quiet", "-m", "integrate the file"]);
    GIT.run_without_hooks(&holder, ["switch", "--quiet", "--detach", TRUNK_BRANCH]);
    GIT.run_without_hooks(&holder, ["branch", "--quiet", "-D", "kept"]);
    let ended = run_berth_with_session(trunk, &["board", "--json"], BOARD_SESSION)?;
    require_success(&ended, "the board that ends the reservation")?;
    assert_eq!(
        git_revision(
            trunk,
            &format!("refs/cargo-berth/kept-work/{id}/{replaced}")
        )?,
        replaced
    );

    let told =
        format!("Reservation {id} ended, but {TRUNK_BRANCH} has no proof of commit {replaced}.");
    let output = run_post_tool_use(&holder, &bash_payload(&holder, HOLDER_SESSION))?;
    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "the kept commit")?;
    assert_eq!(
        feedback.additional_context.matches(&told).count(),
        1,
        "{feedback:?}"
    );
    let repeated = run_session_start(
        &holder,
        &session_start_payload(&holder, Some(HOLDER_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;
    require_success(&repeated, "the next session start")?;
    assert!(
        !String::from_utf8_lossy(&repeated.stdout).contains(&told),
        "{repeated:?}"
    );
    Ok(())
}

#[test]
fn pre_tool_use_adds_a_plan_shrink_to_the_active_markerless_worktree_reservation() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let plan = "plan.md";
    fs::write(root.join(plan), "# Work plan\n")?;
    let claimed = run_berth_with_session(
        root,
        &["check", "file:seed.rs", "--json"],
        "director.phase-2",
    )?;
    require_success(&claimed, "the running phase's check")?;
    let envelope = json_output(&claimed)?;
    let reservation_id = required_string(
        &envelope,
        "/payload/data/acquisition/reservation_id",
        "the running phase's check",
    )?;
    fs::remove_file(root.join(RUN_MARKER_PATH))?;
    let before = read_journal(root);

    let output = run_pre_tool_use(root, &edit_payload(root, plan, Some("director")))?;

    require_success(&output, "the plan shrink edit")?;
    let events = read_journal(root);
    let acquisitions = events[before.len()..]
        .iter()
        .filter(|event| matches!(event["op"].as_str(), Some("claim" | "widen")))
        .collect::<Vec<_>>();
    assert_eq!(acquisitions.len(), 1, "{acquisitions:?}");
    let event = acquisitions[0];
    assert_eq!(event["op"], "widen", "{event}");
    assert_eq!(event["reservation_id"], reservation_id);
    assert_eq!(
        event["added_scopes"],
        serde_json::json!([{"kind": "file", "path": plan}])
    );
    Ok(())
}

#[test]
fn post_tool_use_under_an_unmapped_session_widens_the_only_active_reservation() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let claimed = run_berth_with_session(root, &["claim", "file:seed.rs", "--json"], "phase-15")?;
    require_success(&claimed, "the sole reservation")?;
    let reservation_id = claimed_reservation_id(&claimed)?;
    let before = read_journal(root);
    let payload = begin_bash(root, "fresh-bash-session")?;
    fs::write(root.join("bash-write.rs"), "// written by Bash\n")?;

    let output = run_post_tool_use(root, &payload)?;

    let feedback = hook_feedback(
        &output,
        HookResponseEvent::PostToolUse,
        "sole reservation widening",
    )?;
    let added = format!("cargo-berth added bash-write.rs to reservation {reservation_id}");
    assert_eq!(feedback.system_message, added);
    assert_eq!(feedback.additional_context, added);
    let events = read_journal(root);
    let widens = events[before.len()..]
        .iter()
        .filter(|event| event["op"] == "widen")
        .collect::<Vec<_>>();
    assert_eq!(widens.len(), 1);
    assert_eq!(widens[0]["reservation_id"], reservation_id);
    assert_eq!(
        widens[0]["added_scopes"],
        serde_json::json!([{"kind": "file", "path": "bash-write.rs"}])
    );
    assert!(
        !events[before.len()..]
            .iter()
            .any(|event| event["op"] == "claim")
    );
    let mappings: Value = serde_json::from_slice(&fs::read(root.join(SESSION_MAPPING_PATH))?)?;
    assert!(mappings["identities"].get("fresh-bash-session").is_none());
    Ok(())
}

#[test]
fn post_tool_use_under_an_unmapped_session_states_parallel_attribution_once() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let older = run_berth_with_session(root, &["claim", "file:a.rs", "--json"], "phase-15")?;
    require_success(&older, "phase 15 reservation")?;
    let newer = run_berth_with_session(root, &["claim", "file:b.rs", "--json"], "phase-16")?;
    require_success(&newer, "phase 16 reservation")?;
    let mut candidates = [
        claimed_reservation_id(&older)?,
        claimed_reservation_id(&newer)?,
    ];
    candidates.sort();
    let before = read_journal(root);
    begin_bash(root, "unmapped-director")?;
    fs::write(root.join("unheld.rs"), "// unattributed Bash write\n")?;
    let payload = bash_payload(root, "unmapped-director");

    let output = run_post_tool_use(root, &payload)?;

    let feedback = hook_feedback(
        &output,
        HookResponseEvent::PostToolUse,
        "parallel attribution",
    )?;
    let expected = format!(
        "DRIFT ATTRIBUTION REQUIRED: Changed paths unheld.rs were not widened because attribution is ambiguous among reservations {}. Run `cargo-berth drift --reservation <id>` with one listed reservation.",
        candidates.join(", ")
    );
    assert_eq!(feedback.additional_context, expected);
    assert_eq!(feedback.additional_context.lines().count(), 1);
    assert_stop_causes(&output, &["attribution_required"])?;
    let events = read_journal(root);
    assert!(
        !events[before.len()..]
            .iter()
            .any(|event| event["op"] == "widen" || event["op"] == "claim")
    );
    let repeated = run_post_tool_use(root, &bash_payload(root, "another-reader"))?;
    assert_quiet_post_tool_use(&repeated)?;
    assert_eq!(read_journal(root), events);
    Ok(())
}

#[test]
fn post_tool_use_without_an_identified_run_does_not_widen_an_incumbent() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let claimed = run_berth_with_session(root, &["claim", "file:seed.rs", "--json"], "phase-15")?;
    require_success(&claimed, "the incumbent reservation")?;
    let incumbent_id = claimed_reservation_id(&claimed)?;
    fs::remove_file(root.join(RUN_MARKER_PATH))?;
    let before = read_journal(root);
    begin_bash(root, "unidentified-director")?;
    fs::write(root.join("unheld.rs"), "// unidentified Bash write\n")?;

    let output = run_post_tool_use(root, &bash_payload(root, "unidentified-director"))?;

    require_success(&output, "the unidentified director's hook")?;
    let events = read_journal(root);
    let appended = &events[before.len()..];
    assert!(
        !appended.iter().any(|event| event["op"] == "widen"),
        "an unidentified run must select no incumbent for widening"
    );
    // Widening selects nothing; the independent first-touch path still protects free work.
    let claims = appended
        .iter()
        .filter(|event| event["op"] == "claim")
        .collect::<Vec<_>>();
    assert_eq!(claims.len(), 1);
    assert_ne!(claims[0]["reservation_id"], incumbent_id);
    assert_ne!(claims[0]["actor"]["run"], before[0]["actor"]["run"]);
    assert_eq!(
        claims[0]["scopes"],
        serde_json::json!([{"kind": "file", "path": "unheld.rs"}])
    );
    Ok(())
}

/// A Bash call that writes the worktree's first file states one line naming the path and the
/// new reservation, to the user and to the session alike.
#[test]
fn post_tool_use_names_the_paths_a_first_touch_reserved() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    fs::write(repository.path().join("first-touch.rs"), "// first touch\n")?;

    let output = run_post_tool_use(
        repository.path(),
        &bash_payload(repository.path(), WIDENING_SESSION),
    )?;

    let claim = last_journal_event(repository.path());
    assert_eq!(claim["op"], "claim");
    let reservation_id = required_string(&claim, "/reservation_id", "first-touch claim")?;
    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "first touch")?;
    let reserved_line = format!(
        "cargo-berth reserved first-touch.rs for this worktree (new reservation {reservation_id})"
    );
    assert_eq!(feedback.system_message, reserved_line);
    assert_eq!(feedback.additional_context, reserved_line);
    Ok(())
}

#[derive(Clone, Copy)]
enum RemovalTime {
    BeforeSecondStatus,
    AfterSecondStatus,
    DuringLockWait,
}

#[test]
fn bash_skips_a_vanished_file_and_claims_its_next_write() -> TestResult {
    check_identical_rewrite(RemovalTime::DuringLockWait)
}

#[test]
fn bash_claims_an_identical_rewrite_after_removal_before_second_status() -> TestResult {
    check_identical_rewrite(RemovalTime::BeforeSecondStatus)
}

fn check_identical_rewrite(removal: RemovalTime) -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, WIDENING_SESSION)?;
    let start = read_journal(root).len();
    assert_quiet_post_tool_use(&remove_after_status(root, &payload, removal)?)?;
    assert_only_merge_observations(root, start);

    assert_rewrite_claim(root, &payload)
}

fn assert_rewrite_claim(root: &Path, payload: &Value) -> TestResult {
    fs::write(root.join("short.tmp"), "temporary")?;
    require_success(&run_post_tool_use(root, payload)?, "second write")?;
    assert_eq!(
        last_journal_event(root)["scopes"],
        serde_json::json!([{"kind":"file","path":"short.tmp"}])
    );
    Ok(())
}

fn remove_during_bash_check(root: &Path, payload: &Value) -> TestResult<Output> {
    remove_after_status(root, payload, RemovalTime::DuringLockWait)
}

fn remove_after_status(root: &Path, payload: &Value, removal: RemovalTime) -> TestResult<Output> {
    remove_and_change_after_status(root, payload, removal, HookRun::Unspecified, || Ok(()))
}

fn remove_and_change_after_status(
    root: &Path,
    payload: &Value,
    removal: RemovalTime,
    run: HookRun,
    change: impl FnOnce() -> TestResult,
) -> TestResult<Output> {
    fs::write(root.join("short.tmp"), "temporary")?;
    let ready = status_signal()?;
    let remove = || -> TestResult {
        assert!(bash_fingerprint(root)?["files"]["short.tmp"].is_object());
        fs::remove_file(root.join("short.tmp"))?;
        change()
    };
    let observation = match removal {
        RemovalTime::BeforeSecondStatus => "before-second-status",
        RemovalTime::AfterSecondStatus => "first-write-status",
        RemovalTime::DuringLockWait => {
            return remove_while_protection_waits(root, payload, run, &ready, remove);
        },
    };
    let call = pause_after_status(root, payload, observation, run, &ready)?;
    remove()?;
    call.continue_and_wait()
}

fn status_signal() -> TestResult<UdpSocket> {
    let ready = UdpSocket::bind("127.0.0.1:0")?;
    ready.set_read_timeout(Some(SCHEDULING_ALLOWANCE))?;
    Ok(ready)
}

fn pause_after_status(
    root: &Path,
    payload: &Value,
    observation: &str,
    run: HookRun,
    ready: &UdpSocket,
) -> TestResult<PausedHookCall> {
    let call = PausedHookCall::spawn_for_run(
        root,
        payload,
        "post-tool-use",
        observation,
        Some(ready),
        run,
    )?;
    let mut message = [0; 6];
    ready.recv(&mut message)?;
    assert_eq!(&message, b"pause\n");
    Ok(call)
}

/// Only this test and one hook use the fixture ledger. Each request opens the lock path again.
fn remove_while_protection_waits(
    root: &Path,
    payload: &Value,
    run: HookRun,
    ready: &UdpSocket,
    remove: impl FnOnce() -> TestResult,
) -> TestResult<Output> {
    let reconciliation = hold_mutation_lock(root)?;
    let call = PausedHookCall::spawn_for_run(
        root,
        payload,
        "post-tool-use",
        "protection",
        Some(ready),
        run,
    )?;
    let acquisitions = call.wrapper_directory.path().join("lock.acquisitions");
    let expect_wait = |expected: &str| -> TestResult {
        let mut message = [0; 7];
        let count = ready.recv(&mut message)?;
        assert_eq!(&message[..count], b"queued");
        assert_eq!(fs::read_to_string(&acquisitions)?, expected);
        Ok(())
    };

    // A missing or active marker needs no sweep. Reconciliation queues first.
    expect_wait("acquire\n")?;
    // Its worker already owns a descriptor for the old file. It can still be starting.
    // Install a locked file for the next request before the first worker can proceed.
    let path = root.join(MUTATION_LOCK_PATH);
    let next = path.with_extension("next");
    let protection = File::create_new(&next)?;
    protection.try_lock()?;
    fs::rename(next, path)?;
    drop(reconciliation);

    expect_wait("acquire\nacquire\n")?;
    remove()?;
    drop(protection);
    let output = call.child.wait_with_output()?;
    // The changed answer must cause a third acquisition. An early removal needs no retry.
    assert_eq!(
        fs::read_to_string(acquisitions)?,
        "acquire\nacquire\nacquire\n",
        "{output:?}"
    );
    Ok(output)
}

#[test]
fn bash_claims_only_the_file_that_stays() -> TestResult {
    check_mixed_first_write(RemovalTime::DuringLockWait)
}

#[test]
fn bash_widens_to_a_rewrite_after_removal_before_second_status() -> TestResult {
    check_mixed_first_write(RemovalTime::BeforeSecondStatus)
}

fn check_mixed_first_write(removal: RemovalTime) -> TestResult {
    check_rewrite_beside_keep("short.tmp", "temporary", |root, payload| {
        remove_after_status(root, payload, removal)
    })
}

#[test]
fn bash_widens_to_an_identical_edit_after_restore_before_second_status() -> TestResult {
    const EDIT: &str = "changed contents\n";
    check_rewrite_beside_keep("README.md", EDIT, |root, payload| {
        let readme = root.join("README.md");
        let original = fs::read(&readme)?;
        fs::write(&readme, EDIT)?;
        remove_and_change_after_status(
            root,
            payload,
            RemovalTime::BeforeSecondStatus,
            HookRun::Unspecified,
            || {
                assert!(bash_fingerprint(root)?["files"]["README.md"].is_object());
                fs::write(&readme, original)?;
                Ok(())
            },
        )
    })
}

fn check_rewrite_beside_keep(
    path: &str,
    contents: &str,
    first_write: impl FnOnce(&Path, &Value) -> TestResult<Output>,
) -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, WIDENING_SESSION)?;
    fs::write(root.join("keep.rs"), "work")?;
    let output = first_write(root, &payload)?;
    require_success(&output, "mixed first write")?;
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("short.tmp"),
        "{output:?}"
    );
    assert_eq!(
        last_journal_event(root)["scopes"],
        serde_json::json!([{"kind":"file","path":"keep.rs"}])
    );
    fs::write(root.join(path), contents)?;
    require_success(
        &run_post_tool_use(root, &payload)?,
        "rewrite beside keep.rs",
    )?;
    assert_single_widen(root, path);
    Ok(())
}

#[test]
fn bash_claims_an_identical_rewrite_after_a_locked_baseline() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, WIDENING_SESSION)?;
    let baseline = File::open(support::bash_baseline(root)?)?;
    let start = read_journal(root).len();
    let output = remove_and_change_after_status(
        root,
        &payload,
        RemovalTime::AfterSecondStatus,
        HookRun::Unspecified,
        || {
            baseline.lock()?;
            Ok(())
        },
    )?;
    drop(baseline);
    assert_quiet_post_tool_use(&output)?;
    assert_only_merge_observations(root, start);
    assert_rewrite_claim(root, &payload)
}

#[test]
fn direct_drift_discards_a_locked_baseline_before_an_identical_rewrite() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let id = claim_seed(root)?;
    fs::write(root.join("short.tmp"), "temporary")?;
    existing_dirty_paths(root, &[], &["short.tmp"])?;
    let payload = begin_bash(root, HOLDER_SESSION)?;
    assert!(bash_fingerprint(root)?["files"]["short.tmp"].is_object());
    let baseline = File::open(support::bash_baseline(root)?)?;
    baseline.lock()?;
    fs::remove_file(root.join("short.tmp"))?;
    let output = run_berth_with_session(
        root,
        &["drift", "--reservation", &id, "--json"],
        HOLDER_SESSION,
    )?;
    drop(baseline);
    require_success(&output, "direct drift after removal")?;
    assert_discarded_baseline(root)?;
    fs::write(root.join("short.tmp"), "temporary")?;
    require_success(&run_post_tool_use(root, &payload)?, "rewrite after drift")?;
    assert_single_widen(root, "short.tmp");
    Ok(())
}

#[test]
fn bash_keeps_a_second_write_visible_when_a_temporary_file_vanishes() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HOLDER_SESSION)?;
    let file = root.join("keep.rs");
    fs::write(&file, "first write")?;
    // Only a presented run occupies this worktree against SECOND_RUN.
    let output = remove_and_change_after_status(
        root,
        &payload,
        RemovalTime::DuringLockWait,
        HookRun::Presented(FIRST_RUN),
        || {
            fs::write(&file, "second write")?;
            Ok(())
        },
    )?;
    require_success(&output, "first write")?;
    let events = read_journal(root);
    assert!(
        events.iter().any(|claim| {
            claim["op"] == "claim"
                && claim["actor"]["run"] == FIRST_RUN
                && claim["coordination_identity_provenance"] == "presented"
                && claim["scopes"] == serde_json::json!([{"kind":"file","path":"keep.rs"}])
                && !events.iter().any(|event| {
                    event["op"] == "release" && event["reservation_id"] == claim["reservation_id"]
                })
        }),
        "FIRST_RUN needs an open claim on keep.rs. Output {output:?}. Journal {events:?}"
    );
    // Staging changes the path fingerprint. Only the Bash baseline can hide the second write.
    run_git(root, &["add", "keep.rs"])?;
    assert_second_run_incursion(root, "keep.rs")
}

#[test]
fn bash_claims_a_tracked_deletion() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, WIDENING_SESSION)?;
    fs::remove_file(root.join("README.md"))?;
    require_success(&run_post_tool_use(root, &payload)?, "tracked deletion")?;
    assert_eq!(
        last_journal_event(root)["scopes"],
        serde_json::json!([{"kind":"file","path":"README.md"}])
    );
    Ok(())
}

#[test]
fn bash_reports_the_holder_even_when_the_file_vanishes() -> TestResult {
    check_holder_incursion(|root, payload| {
        fs::write(root.join("short.tmp"), "temporary")?;
        run_post_tool_use(root, payload)
    })?;
    // A foreign path never enters the free file recheck.
    check_holder_incursion(|root, payload| {
        remove_after_status(root, payload, RemovalTime::AfterSecondStatus)
    })
}

#[test]
fn bash_reports_the_holder_after_removal_before_second_status() -> TestResult {
    check_holder_incursion(|root, payload| {
        remove_after_status(root, payload, RemovalTime::BeforeSecondStatus)
    })
}

fn check_holder_incursion(write: impl FnOnce(&Path, &Value) -> TestResult<Output>) -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, other) = add_worktree(&repository, "foreign")?;
    let earlier = claim_path(root, "seed.rs", WIDENING_SESSION)?;
    fixtures::assert_integrated(&run_berth_with_session(
        root,
        &["release", &earlier, "--json"],
        WIDENING_SESSION,
    )?);
    existing_dirty_paths(root, &[], &[])?;
    let holder = claim_path(&other, "short.tmp", HOLDER_SESSION)?;
    dirty_source(&other, "short.tmp")?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    let output = write(root, &payload)?;
    assert_stop_causes(&output, &["incursion"])?;
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains(&format!(
            "found changed paths short.tmp inside foreign reservations {holder}."
        )),
        "{text}"
    );
    Ok(())
}

#[test]
fn bash_claims_an_identical_rewrite_after_an_incursion() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, other) = add_worktree(&repository, "foreign")?;
    let earlier = claim_path(root, "seed.rs", WIDENING_SESSION)?;
    fixtures::assert_integrated(&run_berth_with_session(
        root,
        &["release", &earlier, "--json"],
        WIDENING_SESSION,
    )?);
    existing_dirty_paths(root, &[], &[])?;
    let holder = claim_path(&other, "held.rs", HOLDER_SESSION)?;
    dirty_source(&other, "held.rs")?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    let claims = operation_count(root, "claim");
    fs::write(root.join("held.rs"), "incursion")?;
    let output = remove_during_bash_check(root, &payload)?;
    assert_stop_causes(&output, &["incursion"])?;
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains(&format!(
            "found changed paths held.rs inside foreign reservations {holder}."
        )),
        "{text}"
    );
    assert!(!text.contains("short.tmp"), "{text}");
    assert_eq!(operation_count(root, "claim"), claims);

    fs::write(root.join("short.tmp"), "temporary")?;
    require_success(
        &run_post_tool_use(root, &payload)?,
        "rewrite after incursion",
    )?;
    let after = journal_events(root, "claim");
    assert_eq!(after.len(), claims + 1, "{after:?}");
    assert_eq!(
        after[claims]["scopes"],
        serde_json::json!([{"kind":"file","path":"short.tmp"}])
    );
    Ok(())
}

#[test]
fn bash_does_not_widen_to_a_vanished_file() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    claim_path(root, "seed.rs", WIDENING_SESSION)?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    let start = read_journal(root).len();
    assert_quiet_post_tool_use(&remove_during_bash_check(root, &payload)?)?;
    assert_only_merge_observations(root, start);
    fs::write(root.join("short.tmp"), "temporary")?;
    require_success(&run_post_tool_use(root, &payload)?, "second write")?;
    assert_single_widen(root, "short.tmp");
    Ok(())
}

#[test]
fn post_tool_use_defers_a_background_bash_launch() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    fs::write(repository.path().join("README.md"), "still being written\n")?;
    let before = read_journal(repository.path());
    let mut payload = bash_payload(repository.path(), WIDENING_SESSION);
    payload["tool_input"]["run_in_background"] = Value::Bool(true);
    let output = run_post_tool_use(repository.path(), &payload)?;
    require_success(&output, "background launch")?;
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(read_journal(repository.path()), before);

    payload["tool_input"]["run_in_background"] = Value::Bool(false);
    payload["tool_response"] = serde_json::json!({"backgroundTaskId": "bash-task"});
    let output = run_post_tool_use(repository.path(), &payload)?;
    require_success(&output, "automatically backgrounded launch")?;
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(read_journal(repository.path()), before);

    begin_bash(repository.path(), WIDENING_SESSION)?;
    fs::write(
        repository.path().join("README.md"),
        "completed foreground edit",
    )?;
    payload["tool_response"] = serde_json::json!({"backgroundTaskId": null});
    let output = run_post_tool_use(repository.path(), &payload)?;
    require_success(&output, "foreground write")?;
    assert!(
        read_journal(repository.path())[before.len()..]
            .iter()
            .any(|event| {
                event["op"] == "claim"
                    && event["scopes"] == serde_json::json!([{"kind": "file", "path": "README.md"}])
            })
    );
    Ok(())
}

#[test]
fn post_tool_use_defers_a_worktrees_index_lock() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_worktrees, holder) = add_worktree(&repository, "index-writer")?;
    assert_index_lock_defers_first_touch(repository.path(), &holder)
}

#[test]
fn post_tool_use_defers_a_main_worktrees_index_lock() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    assert_index_lock_defers_first_touch(repository.path(), repository.path())
}

/// An unrelated checkout's index lock cannot defer this linked worktree's actual write.
#[test]
fn post_tool_use_ignores_another_worktrees_index_lock() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_worktrees, holder) = add_worktree(&repository, "independent-writer")?;
    fs::write(holder.join("README.md"), "independent edit\n")?;
    fs::write(repository.path().join(".git/index.lock"), "")?;
    let before = read_journal(repository.path());
    let output = run_post_tool_use(&holder, &bash_payload(&holder, WIDENING_SESSION))?;
    require_success(&output, "independent worktree write")?;
    assert!(
        read_journal(repository.path())[before.len()..]
            .iter()
            .any(|event| {
                event["op"] == "claim"
                    && event["scopes"] == serde_json::json!([{"kind": "file", "path": "README.md"}])
            })
    );
    Ok(())
}

fn assert_index_lock_defers_first_touch(repository: &Path, holder: &Path) -> TestResult {
    begin_bash(holder, WIDENING_SESSION)?;
    fs::write(holder.join("README.md"), "still being written\n")?;
    let git_directory = git_command(BERTH_EXECUTABLE)
        .current_dir(holder)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()?;
    require_success(&git_directory, "linked worktree git directory")?;
    let index_lock =
        PathBuf::from(String::from_utf8(git_directory.stdout)?.trim()).join("index.lock");
    fs::write(&index_lock, "")?;
    let before = read_journal(repository);
    let payload = bash_payload(holder, WIDENING_SESSION);
    let output = run_post_tool_use(holder, &payload)?;
    require_success(&output, "unsettled index")?;
    assert_quiet_post_tool_use(&output)?;
    assert!(
        json_output(&output)?["hookSpecificOutput"]["berth"]
            .get("foreign_held_files")
            .is_none()
    );
    assert_eq!(read_journal(repository), before);

    fs::remove_file(index_lock)?;
    let output = run_post_tool_use(holder, &payload)?;
    require_success(&output, "settled write")?;
    assert!(
        read_journal(repository)[before.len()..]
            .iter()
            .any(|event| {
                event["op"] == "claim"
                    && event["scopes"] == serde_json::json!([{"kind": "file", "path": "README.md"}])
            })
    );
    Ok(())
}

#[test]
fn session_start_reports_an_automatic_orphan_retirement_once() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_worktrees, holder) = add_worktree(&repository, "empty-orphan")?;
    let claimed = run_berth_with_session(
        &holder,
        &["claim", "file:never-edited.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claimed, "empty holder claim")?;
    let id = claimed_reservation_id(&claimed)?;
    require_success(
        &run_berth(repository.path(), &["board", "--json"])?,
        "empty holder observation",
    )?;
    run_git(
        repository.path(),
        &["worktree", "remove", &holder.to_string_lossy()],
    )?;

    let payload = session_start_payload(repository.path(), Some(BOARD_SESSION));
    let output = run_session_start(repository.path(), &payload, &AmbientHarnessSession::Absent)?;
    let feedback = hook_feedback(
        &output,
        HookResponseEvent::SessionStart,
        "orphan retirement",
    )?;
    let notice = format!("Automatically released reservation {id}:");
    assert_eq!(
        feedback.additional_context.matches(&notice).count(),
        1,
        "{feedback:?}"
    );
    assert!(
        feedback.additional_context.contains("orphan"),
        "{feedback:?}"
    );

    let repeated = run_session_start(repository.path(), &payload, &AmbientHarnessSession::Absent)?;
    assert!(
        !String::from_utf8_lossy(&repeated.stdout).contains(&notice),
        "{repeated:?}"
    );
    Ok(())
}

#[test]
fn an_unchanged_post_tool_use_read_reports_unavailable_merge_protection() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let claimed = run_berth_with_session(
        repository.path(),
        &["claim", "file:seed.rs", "--json"],
        WIDENING_SESSION,
    )?;
    require_success(&claimed, "editing session claim")?;
    let own = claimed_reservation_id(&claimed)?;
    let primed = run_berth_with_session(
        repository.path(),
        &["drift", "--full", "--reservation", &own, "--json"],
        WIDENING_SESSION,
    )?;
    require_success(&primed, "clean fingerprint publication")?;
    let worktrees = TempDir::new()?;
    let (holder, foreign) = observed_merge_holder(&repository, worktrees.path())?;
    fs::rename(&holder, worktrees.path().join("moved-holder"))?;

    let unchanged = run_berth_with_session(
        repository.path(),
        &["drift", "--reservation", &own, "--json"],
        WIDENING_SESSION,
    )?;
    require_success(
        &unchanged,
        "unchanged drift with unavailable foreign holder",
    )?;
    let unchanged = json_output(&unchanged)?;
    assert_eq!(unchanged["payload"]["data"]["comparison"], "cheap_delta");
    assert_eq!(
        unchanged["payload"]["data"]["results"][0]["status"],
        "unchanged"
    );
    let protection_line = retained_merge_protection_line(&unchanged, &foreign)?;
    // The alert belongs to the moved holder, not to this worktree, so the Bash-call notice
    // here leaves it out.
    let output = run_post_tool_use(
        repository.path(),
        &bash_payload(repository.path(), WIDENING_SESSION),
    )?;
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains(&protection_line),
        "PostToolUse in a worktree that does not hold the reservation should omit its alert: {output:?}"
    );
    // No live worktree holds the reservation any more, so a session opening anywhere states it.
    let output = run_session_start(
        repository.path(),
        &session_start_payload(repository.path(), Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;
    let feedback = hook_feedback(
        &output,
        HookResponseEvent::SessionStart,
        "unavailable merge protection",
    )?;
    assert!(
        feedback.additional_context.contains(&protection_line),
        "SessionStart should state the alert no live holder can resolve: {feedback:?}"
    );
    Ok(())
}

/// A live holder's own Bash call states the merge protection its reservation retains.
///
/// Trunk stops resolving, so the holder's merge extent cannot be derived again and keeps the
/// protection it last observed. The alert names a reservation the invoking worktree holds, so
/// `AlertRouting` delivers it to that worktree's `PostToolUse` notice.
#[test]
fn the_holders_post_tool_use_states_its_unavailable_merge_protection() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let worktrees = TempDir::new()?;
    let (holder, reservation_id) = observed_merge_holder(&repository, worktrees.path())?;
    let unavailable = drift_after_trunk_removal(&repository, &holder, &reservation_id)?;
    let protection_line =
        retained_merge_protection_line(&json_output(&unavailable)?, &reservation_id)?;

    let output = run_post_tool_use(&holder, &bash_payload(&holder, HOLDER_SESSION))?;

    let feedback = hook_feedback(
        &output,
        HookResponseEvent::PostToolUse,
        "the holder's unavailable merge protection",
    )?;
    assert_eq!(
        feedback.additional_context.lines().collect::<Vec<_>>(),
        [protection_line.as_str()],
        "the holder's PostToolUse should state its own alert: {feedback:?}"
    );
    Ok(())
}

/// A standing notice reaches each reader once, and `SessionStart` resets only the main agent.
///
/// An unreadable ledger is the standing notice: every Bash call states the same message until the
/// journal is repaired. A subagent's payload carries its parent's `session_id` beside its own
/// `agent_id`, and it keeps a context of its own, so it is told the same line once more. Which
/// lines count as new text is covered by `told_record`'s own tests.
#[test]
fn post_tool_use_states_each_line_once_to_each_reader() -> TestResult {
    let repository = unreadable_ledger_repository()?;
    let main = bash_payload(repository.path(), UNREADABLE_DRIFT_SESSION);
    let mut subagent = main.clone();
    subagent["agent_id"] = Value::String("unreadable-subagent".to_owned());
    let stated = |payload: &Value| -> TestResult<Vec<String>> {
        let output = run_post_tool_use(repository.path(), payload)?;
        if json_output(&output)?.get("systemMessage").is_none() {
            assert_quiet_post_tool_use(&output)?;
            return Ok(Vec::new());
        }
        let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "told once")?;
        Ok(feedback
            .additional_context
            .lines()
            .map(str::to_owned)
            .collect())
    };

    let standing = stated(&main)?;
    assert!(
        standing
            .iter()
            .any(|line| line.contains("cargo-berth drift failed. journal replay failed:")),
        "the main agent should be told the standing notice: {standing:?}"
    );
    assert_eq!(stated(&main)?, Vec::<String>::new());
    assert_eq!(stated(&subagent)?, standing);
    assert_eq!(stated(&subagent)?, Vec::<String>::new());
    run_session_start(
        repository.path(),
        &session_start_payload(repository.path(), Some(UNREADABLE_DRIFT_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;
    assert_eq!(
        stated(&main)?,
        standing,
        "SessionStart should reset what the main agent was told"
    );
    assert_eq!(stated(&subagent)?, Vec::<String>::new());
    Ok(())
}

/// The hook stays silent when the ledger lock deadline expires.
///
/// The hook reaches the mutation lock in a repository with an unborn trunk.
#[test]
fn post_tool_use_stays_silent_when_the_ledger_lock_is_held() -> TestResult {
    let repository = UNBORN_REPOSITORY.instantiate();
    let competing_lock = hold_mutation_lock(repository.path())?;
    let output = run_contended_hook(
        repository.path(),
        "post-tool-use",
        &bash_payload(repository.path(), QUIET_DRIFT_SESSION),
    )?;
    drop(competing_lock);
    assert_quiet_post_tool_use(&output)?;
    assert_foreign_files_unavailable(&output)
}

/// Remove the trunk branch, then let the holder's drift keep its last merge protection.
fn drift_after_trunk_removal(
    repository: &TempDir,
    holder: &Path,
    reservation_id: &str,
) -> TestResult<Output> {
    run_git(
        repository.path(),
        &["update-ref", "-d", &format!("refs/heads/{TRUNK_BRANCH}")],
    )?;
    let unavailable = run_berth_with_session(
        holder,
        &["drift", "--reservation", reservation_id, "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&unavailable, "drift with an unavailable trunk")?;
    Ok(unavailable)
}

/// Claim uncommitted work in a new holder worktree and observe its merge extent once.
///
/// The observed extent protects the claimed path, so a later failure to derive the extent
/// leaves the reservation retaining that protection and raises `merge_extent_unavailable`.
fn observed_merge_holder(repository: &TempDir, worktrees: &Path) -> TestResult<(PathBuf, String)> {
    let holder = worktrees.join("unavailable-merge-holder");
    add_named_worktree(repository, "unavailable-merge-holder", &holder)?;
    dirty_source(&holder, "foreign.rs")?;
    let claimed = run_berth_with_session(
        &holder,
        &["claim", "file:foreign.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claimed, "merge holder claim")?;
    let reservation_id = claimed_reservation_id(&claimed)?;
    require_success(
        &run_berth(repository.path(), &["board", "--json"])?,
        "initial merge observation",
    )?;
    Ok((holder, reservation_id))
}

/// The notice line a drift envelope's `merge_extent_unavailable` alert renders for a reservation.
fn retained_merge_protection_line(drift: &Value, reservation_id: &str) -> TestResult<String> {
    let alert = drift["payload"]["alerts"]
        .as_array()
        .ok_or_else(|| failure("drift should list alerts"))?
        .iter()
        .find(|alert| {
            alert["kind"] == "merge_extent_unavailable"
                && alert["data"]["reservation_id"] == reservation_id
        })
        .ok_or_else(|| failure(format!("drift should retain derivation failure: {drift}")))?;
    let derivation_failure = required_string(alert, "/data/failure", "unavailable merge extent")?;
    Ok(format!(
        "Reservation {reservation_id} retains its previous merge protection: {derivation_failure}."
    ))
}

#[test]
fn post_tool_use_states_the_incursion_resolve_instruction() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    let feedback = hook_feedback(
        &incursion.output,
        HookResponseEvent::PostToolUse,
        "raw post-tool-use payload",
    )?;
    assert!(
        feedback.additional_context.contains(&format!(
            "`cargo-berth resolve {} --incursion {}`",
            incursion.straying_reservation_id, incursion.incidents[0].incident_id
        )),
        "an incursion should tell the reader the resolve command to run: {feedback:?}"
    );

    assert_post_tool_use_feedback_matches_corpus(
        &incursion.output,
        POST_TOOL_USE_INCURSION_ENTRY,
        &incursion.corpus_identifiers(),
    )?;
    assert_post_tool_use_feedback_matches_corpus(
        &incursion.output,
        POST_TOOL_USE_OUTSTANDING_INCURSION_ENTRY,
        &incursion.corpus_identifiers(),
    )
}

/// A front end decides whether the run stops from `berth.stop`, never from the prose, so an
/// incursion states a stop there and a widening states none.
#[test]
fn post_tool_use_states_its_stop_verdict_as_a_field() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    assert_foreign_files(&incursion.output, &["path-0.rs"])?;
    assert_stop_causes(&incursion.output, &["incursion"])?;

    let repository = CONFIGURED_REPOSITORY.instantiate();
    let claimed = run_berth_with_session(
        repository.path(),
        &["claim", "file:seed.rs", "--json"],
        WIDENING_SESSION,
    )?;
    require_success(&claimed, "verdict widening claim")?;
    begin_bash(repository.path(), WIDENING_SESSION)?;
    fs::write(repository.path().join("seed.rs"), "// own file\n")?;
    fs::write(repository.path().join("widened.rs"), "// widened\n")?;
    let widening = run_post_tool_use(
        repository.path(),
        &bash_payload(repository.path(), WIDENING_SESSION),
    )?;
    assert_foreign_files(&widening, &[])?;
    assert_stop_causes(&widening, &[])
}

/// A stop that the check finds again states its line beside a new line, so the reader finds the
/// incident in that answer. An answer without a new line is quiet.
#[test]
fn a_stop_told_before_names_its_incident_beside_a_new_line() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    let first = hook_feedback(
        &incursion.output,
        HookResponseEvent::PostToolUse,
        "first incursion answer",
    )?;
    let entered = incursion.straying_root.join("path-0.rs");
    fs::write(&entered, "// entered again\n")?;
    fs::write(incursion.straying_root.join("free.rs"), "// free path\n")?;

    let second = incursion.report_another_bash_call()?;

    let feedback = hook_feedback(&second, HookResponseEvent::PostToolUse, "new widening")?;
    assert!(
        feedback.additional_context.contains("free.rs"),
        "{feedback:?}"
    );
    for told in first.additional_context.lines() {
        assert!(
            feedback.additional_context.contains(told),
            "the stop must name its incident again: {feedback:?}"
        );
    }
    assert_stop_causes(&second, &["incursion"])?;

    fs::write(&entered, "// entered a third time\n")?;
    assert_quiet_post_tool_use(&incursion.report_another_bash_call()?)
}

/// Another unit holds the file but starts to change it only while the check runs. The reservation
/// of this session can then not widen to the file.
#[test]
fn a_file_taken_during_the_check_stops_with_scope_overlap() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let worktrees = TempDir::new()?;
    let other = worktrees.path().join("other");
    add_named_worktree(&repository, "other", &other)?;
    let claimed =
        run_berth_with_session(root, &["claim", "file:seed.rs", "--json"], WIDENING_SESSION)?;
    require_success(&claimed, "claim of the running session")?;
    let held = run_berth_with_session(
        &other,
        &[
            "claim",
            &format!("file:{TAKEN_DURING_CHECK_SOURCE}"),
            "--json",
        ],
        HOLDER_SESSION,
    )?;
    require_success(&held, "claim of the other unit")?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    fs::write(
        root.join(TAKEN_DURING_CHECK_SOURCE),
        "// written before the other unit\n",
    )?;

    let paused_hook_call = PausedHookCall::spawn(root, &payload, "post-tool-use", "linked-status")?
        .wait_until_paused()?;
    dirty_source(&other, TAKEN_DURING_CHECK_SOURCE)?;
    let output = paused_hook_call.continue_and_wait()?;

    assert_stop_causes(&output, &["scope_overlap"])
}

/// The hook reads the reservations again, but they no longer contain the incident.
#[test]
fn an_incident_that_the_reservations_do_not_contain_stops_as_unverified() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let output = incursion_after_ledger_restore(repository.path(), b"")?;

    assert_stop_causes(&output, &["incursion_unverified"])?;
    let board = run_berth(repository.path(), &["board", "--json"])?;
    require_success(&board, "board without the incident")?;
    assert_eq!(
        json_output(&board)?["payload"]["data"]["outstanding_incursions"]["entries"],
        serde_json::json!([])
    );
    Ok(())
}

/// The second reconciliation cannot read the journal, so no reservations confirm the incident.
#[test]
fn an_incursion_beside_a_failed_reconciliation_stops_as_unverified() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let output = incursion_after_ledger_restore(repository.path(), CORRUPT_JOURNAL_RECORD)?;

    assert_stop_causes(&output, &["incursion_unverified"])?;
    assert_foreign_files(&output, &["path-0.rs"])?;
    assert_holder_report_absent(&output)?;
    let board = run_berth(repository.path(), &["board", "--json"])?;
    assert!(!board.status.success(), "{board:?}");
    Ok(())
}

/// Record one incursion, then restore the ledger of the time before it, with `last_record` at the
/// end of the journal. The hook reads the reservations again after that.
fn incursion_after_ledger_restore(
    repository_root: &Path,
    last_record: &[u8],
) -> TestResult<Output> {
    let unchecked_stray = hook_evidence_templates::stray_into_held_files(repository_root, 1)?;
    let journal_path = repository_root.join(JOURNAL_PATH);
    let projection_path = repository_root.join(PROJECTION_PATH);
    let mut journal = fs::read(&journal_path)?;
    let projection = fs::read(&projection_path)?;
    let paused_hook_call = PausedHookCall::spawn(
        &unchecked_stray.straying_root,
        &unchecked_stray.payload,
        "post-tool-use",
        "recorded-incursion",
    )?
    .wait_until_paused()?;
    journal.extend_from_slice(last_record);
    fs::write(&journal_path, journal)?;
    fs::write(&projection_path, projection)?;
    paused_hook_call.continue_and_wait()
}

#[test]
fn post_tool_use_states_every_incursion_of_one_bash_call() -> TestResult {
    let incursion = incursion_after_bash(4)?;

    assert_post_tool_use_feedback_matches_corpus(
        &incursion.output,
        POST_TOOL_USE_EVERY_INCURSION_ENTRY,
        &incursion.corpus_identifiers(),
    )
}

#[test]
fn post_tool_use_states_the_replay_failure_route() -> TestResult {
    let repository = typed_replay_failure_repository()?;

    let payload = bash_payload(repository.path(), REPLAY_DRIFT_SESSION);
    let output = run_post_tool_use(repository.path(), &payload)?;

    assert_stop_causes(&output, &["history_unreadable"])?;
    assert_post_tool_use_feedback_matches_corpus(
        &output,
        POST_TOOL_USE_REPLAY_ENTRY,
        &[replay_journal(&repository)?],
    )?;
    assert_quiet_post_tool_use(&run_post_tool_use(repository.path(), &payload)?)?;

    run_session_start(
        repository.path(),
        &session_start_payload(repository.path(), Some(REPLAY_DRIFT_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;
    let repeated = run_post_tool_use(repository.path(), &payload)?;
    assert_stop_causes(&repeated, &["history_unreadable"])?;
    assert_post_tool_use_feedback_matches_corpus(
        &repeated,
        POST_TOOL_USE_REPLAY_ENTRY,
        &[replay_journal(&repository)?],
    )
}

#[test]
fn post_tool_use_states_its_coordination_identity_recovery() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    assert_post_tool_use_foreign_session_recovery(&repository)
}

/// A worktree without the claims of its session, which holds `held.rs` in the main worktree.
struct IssuingWorktree {
    root:    PathBuf,
    /// The folder as a refusal names it.
    folder:  PathBuf,
    /// A Bash call of the session in `root`.
    payload: Value,
}

fn issuing_worktree(repository: &TempDir, session: &str) -> TestResult<(TempDir, IssuingWorktree)> {
    let holder = run_berth_with_session(
        repository.path(),
        &["claim", "file:held.rs", "--run", FIRST_RUN, "--json"],
        session,
    )?;
    require_success(&holder, "claim in the other folder")?;
    let (directory, root) = add_worktree(repository, "issuing")?;
    let issuing_worktree = IssuingWorktree {
        folder: fs::canonicalize(&root)?,
        payload: bash_payload(&root, session),
        root,
    };
    Ok((directory, issuing_worktree))
}

/// The refusal stops the comparison, so the hook reads the status of the current folder itself.
#[test]
fn a_refused_bash_call_names_the_changed_files_without_a_local_claim() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_issuing_directory, issuing) = issuing_worktree(&repository, "mismatch-files-session")?;
    let (_foreign_directory, foreign_root) = add_worktree(&repository, "foreign-holder")?;
    let foreign = run_berth_with_session(
        &foreign_root,
        &["claim", "file:foreign.rs", "--run", SECOND_RUN, "--json"],
        "foreign-holder-session",
    )?;
    require_success(&foreign, "claim of a different unit")?;
    let local = run_berth_with_session(
        &issuing.root,
        &["claim", "file:local.rs", "--run", SECOND_RUN, "--json"],
        "local-holder-session",
    )?;
    require_success(&local, "claim of a different session in this folder")?;
    let notice = |output: &Output| -> TestResult<String> {
        let feedback = hook_feedback(output, HookResponseEvent::PostToolUse, "changed files")?;
        Ok(feedback.additional_context)
    };

    let clean = run_post_tool_use(&issuing.root, &issuing.payload)?;
    assert_quiet_post_tool_use(&clean)?;
    assert_foreign_files(&clean, &[])?;

    fs::write(foreign_root.join("foreign.rs"), "")?;
    for path in ["local.rs", "new.rs", "foreign.rs", "held.rs"] {
        fs::write(issuing.root.join(path), "")?;
    }
    let changed = run_post_tool_use(&issuing.root, &issuing.payload)?;
    let refusal = notice(&changed)?;
    let local_id = claimed_reservation_id(&local)?;
    let covered = format!(
        "Reservation {local_id} (work \"local-holder-session\") covers this changed file: \"local.rs\"."
    );
    assert!(refusal.contains("session_worktree_mismatch"), "{refusal}");
    assert!(
        refusal.ends_with(&format!(
            "No active claim in {} covers these changed files: \"foreign.rs\", \"held.rs\", \"new.rs\".\n{covered}",
            issuing.folder.display()
        )),
        "{refusal}"
    );
    assert_foreign_files(&changed, &["foreign.rs", "local.rs"])?;

    let repeated = run_post_tool_use(&issuing.root, &issuing.payload)?;
    assert_quiet_post_tool_use(&repeated)?;
    assert_foreign_files(&repeated, &["foreign.rs", "local.rs"])?;

    for path in ["foreign.rs", "held.rs"] {
        fs::remove_file(issuing.root.join(path))?;
    }
    assert_eq!(
        notice(&run_post_tool_use(&issuing.root, &issuing.payload)?)?,
        format!(
            "No active claim in {} covers this changed file: \"new.rs\".\n{covered}",
            issuing.folder.display()
        )
    );
    Ok(())
}

/// Without this line, the refusal looks the same as one for a folder whose claims cover all files.
#[test]
fn a_refused_bash_call_states_that_it_could_not_check_the_changed_files() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_issuing_directory, issuing) =
        issuing_worktree(&repository, "mismatch-unreadable-session")?;
    fs::write(issuing.root.join("new.rs"), "")?;
    fs::write(
        repository.path().join(".git/worktrees/issuing/index"),
        "broken index",
    )?;

    let refused = run_post_tool_use(&issuing.root, &issuing.payload)?;

    let feedback = hook_feedback(&refused, HookResponseEvent::PostToolUse, "unreadable files")?;
    assert!(
        feedback.additional_context.ends_with(&format!(
            "Berth could not check the changed files in {}. They can be files that no active claim covers.",
            issuing.folder.display()
        )),
        "{}",
        feedback.additional_context
    );
    assert_foreign_files_unavailable(&refused)
}

/// A unit test in `coordination_identity.rs` covers the number of the files that the line names.
#[test]
fn a_refused_bash_call_counts_the_changed_files_that_it_does_not_name() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_issuing_directory, issuing) =
        issuing_worktree(&repository, "mismatch-many-files-session")?;
    let (_foreign_directory, foreign_root) = add_worktree(&repository, "foreign-holder")?;
    let foreign = run_berth_with_session(
        &foreign_root,
        &["claim", "tree:many", "--run", SECOND_RUN, "--json"],
        "foreign-holder-session",
    )?;
    require_success(&foreign, "claim of a different unit")?;
    let paths = (0..100)
        .map(|index| format!("many/{index:02}.rs"))
        .collect::<Vec<_>>();
    for root in [&foreign_root, &issuing.root] {
        fs::create_dir(root.join("many"))?;
        for path in &paths {
            fs::write(root.join(path), "")?;
        }
    }

    let output = run_post_tool_use(&issuing.root, &issuing.payload)?;

    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "changed files")?;
    let context = &feedback.additional_context;
    let line = format!(
        "No active claim in {} covers these changed files: \"many/00.rs\", ",
        issuing.folder.display()
    );
    assert!(context.contains(&line), "{context}");
    assert!(context.ends_with(" more."), "{context}");
    let foreign_held_files = paths.iter().map(String::as_str).collect::<Vec<_>>();
    assert_foreign_files(&output, &foreign_held_files)
}

#[test]
fn post_tool_use_states_its_stale_session_recovery() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    create_stale_session_mapping(&repository, STALE_DRIFT_SESSION)?;

    let output = run_post_tool_use(
        repository.path(),
        &bash_payload(repository.path(), STALE_DRIFT_SESSION),
    )?;

    let repository_root = fs::canonicalize(repository.path())?;
    assert_post_tool_use_corpus_recovery(
        &output,
        POST_TOOL_USE_STALE_SESSION_ENTRY,
        &[(REPOSITORY_FIXTURE_ROOT, &repository_root)],
    )?;
    Ok(())
}

#[test]
fn post_tool_use_states_its_marker_revalidation() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let repository_root = fs::canonicalize(repository.path())?;
    let marker_seed = run_berth(
        repository.path(),
        &["claim", "file:marker.rs", "--run", SECOND_RUN, "--json"],
    )?;
    require_success(&marker_seed, "post-tool-use marker seed")?;
    dirty_source(repository.path(), "marker.rs")?;
    run_git(repository.path(), &["add", "marker.rs"])?;
    run_git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "marker observation",
        ],
    )?;
    let pending = PausedHookCall::spawn(
        repository.path(),
        &bash_payload(repository.path(), "unmapped-marker-session"),
        "post-tool-use",
        "diff-tree",
    )?
    .wait_until_paused()?;
    let released = run_berth(
        repository.path(),
        &["release", &claimed_reservation_id(&marker_seed)?, "--json"],
    )?;
    require_success(&released, "release during post-tool-use observation")?;
    let marker = pending.continue_and_wait()?;
    assert_post_tool_use_corpus_recovery(
        &marker,
        POST_TOOL_USE_STALE_MARKER_ENTRY,
        &[(REPOSITORY_FIXTURE_ROOT, &repository_root)],
    )
}

fn assert_post_tool_use_foreign_session_recovery(repository: &TempDir) -> TestResult {
    let repository_root = fs::canonicalize(repository.path())?;
    let session = "foreign-post-tool-use-session";
    fs::write(repository.path().join("source file.rs"), "")?;
    let holder = run_berth_with_session(
        repository.path(),
        &["claim", "file:source file.rs", "--run", FIRST_RUN, "--json"],
        session,
    )?;
    require_success(&holder, "post-tool-use identity holder")?;
    let (_issuing_directory, issuing_root) = add_worktree(repository, "post-tool-use-issuing")?;
    fs::write(issuing_root.join("loose.rs"), "")?;
    let mismatch = run_post_tool_use(&issuing_root, &bash_payload(&issuing_root, session))?;
    let feedback = hook_feedback(
        &mismatch,
        HookResponseEvent::PostToolUse,
        "foreign session identity",
    )?;
    assert!(
        feedback
            .additional_context
            .contains("session_worktree_mismatch"),
        "{feedback:?}"
    );
    let rerun = format!(
        "To continue the mapped work, run `cd {} && cargo-berth drift --json`.",
        shell_quote(&repository_root.to_string_lossy())
    );
    assert!(feedback.additional_context.contains(&rerun), "{feedback:?}");
    assert!(
        !feedback.additional_context.contains("clear-session"),
        "{feedback:?}"
    );
    assert!(
        feedback.additional_context.contains(&format!(
            "--phase <work id> --repo {}`.",
            shell_quote(&issuing_root.canonicalize()?.to_string_lossy())
        )),
        "{feedback:?}"
    );
    Ok(())
}

/// Where the fail-closed identity binding is pinned, because this is where it has a consumer.
///
/// `hook post-tool-use` runs drift, and drift resolves an `EditAuthorization` and validates
/// the coordination identity it selected, so the session this process is bound to reaches the
/// reader. The environment names a session whose mapping outlived its reservation, and the
/// payload names a session with no mapping at all. Deleting `select_for_current_process` from
/// `ObservedBashCall::enter_current_process` leaves nothing published, so
/// `HarnessSessionId::from_current_process` falls back to `CARGO_BERTH_SESSION_ID`, the stale
/// mapping is adopted, and the recovery this asserts is absent appears instead.
///
/// Three arms, each answering one way the assertion could pass for the wrong reason: the
/// control proves the ambient value is live in this repository, the adopted arm proves the
/// stale mapping does produce the recovery when it is the session in force, and the arm under
/// test proves the payload session wins over the ambient one.
#[test]
fn post_tool_use_runs_drift_under_the_payload_session_not_the_ambient_one() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    create_stale_session_mapping(&repository, AMBIENT_STALE_SESSION)?;

    let control = run_berth_with_session(
        repository.path(),
        &["check", "file:control.rs", "--json"],
        AMBIENT_STALE_SESSION,
    )?;
    let control_answer = String::from_utf8(control.stdout)?;
    assert!(
        control_answer.contains(STALE_SESSION_REJECTION_KIND),
        "the ambient session should be live enough to be refused when it is adopted: {control_answer}"
    );

    let adopted = run_post_tool_use_with_ambient_session(
        repository.path(),
        &bash_payload(repository.path(), AMBIENT_STALE_SESSION),
        &AmbientHarnessSession::Present(AMBIENT_STALE_SESSION),
    )?;
    let adopted_answer = String::from_utf8(adopted.stdout)?;
    assert!(
        adopted_answer.contains(STALE_SESSION_REJECTION_KIND),
        "a payload naming the stale session should reach its recovery: {adopted_answer}"
    );

    let unmapped = run_post_tool_use_with_ambient_session(
        repository.path(),
        &bash_payload(repository.path(), UNMAPPED_DRIFT_SESSION),
        &AmbientHarnessSession::Present(AMBIENT_STALE_SESSION),
    )?;
    let unmapped_answer = String::from_utf8(unmapped.stdout)?;
    assert!(
        !unmapped_answer.contains(STALE_SESSION_REJECTION_KIND),
        "post-tool-use drift adopted the ambient session identity: {unmapped_answer}"
    );
    Ok(())
}

#[test]
fn post_tool_use_states_the_unreadable_ledger_message() -> TestResult {
    let repository = unreadable_ledger_repository()?;

    let output = run_post_tool_use(
        repository.path(),
        &bash_payload(repository.path(), UNREADABLE_DRIFT_SESSION),
    )?;

    let feedback = hook_feedback(
        &output,
        HookResponseEvent::PostToolUse,
        "unreadable ledger drift",
    )?;
    assert!(
        feedback
            .additional_context
            .contains("cargo-berth drift failed. journal replay failed:"),
        "an unreadable ledger should reach the user as the engine's own message: {feedback:?}"
    );
    Ok(())
}

#[test]
fn post_tool_use_on_an_unconfigured_repository_says_nothing() -> TestResult {
    let repository = GIT_REPOSITORY.instantiate();

    let output = run_post_tool_use(
        repository.path(),
        &bash_payload(repository.path(), UNCONFIGURED_DRIFT_SESSION),
    )?;

    assert_foreign_files_unavailable(&output)?;
    assert_quiet_post_tool_use(&output)?;

    let configured = INITIALIZED_REPOSITORY.instantiate();
    let root = configured.path();
    let claim = run_berth_with_session(root, &["claim", "held.rs", "--json"], HOLDER_SESSION)?;
    require_success(&claim, "claim before removing the configuration")?;
    let config = root.join(CONFIGURATION_PATH);
    let saved = fs::read(&config)?;
    fs::remove_file(&config)?;
    let unchecked = run_post_tool_use(root, &bash_payload(root, UNCONFIGURED_DRIFT_SESSION))?;
    assert_quiet_post_tool_use(&unchecked)?;
    assert_foreign_files_unavailable(&unchecked)?;
    fs::write(config, saved)?;
    let ledger = root.join(".git/cargo-berth");
    fs::rename(&ledger, root.join(".git/saved-ledger"))?;
    let payload = bash_payload(root, UNCONFIGURED_DRIFT_SESSION);
    let absent = run_post_tool_use(root, &payload)?;
    assert_foreign_files(&absent, &[])?;
    symlink("missing-ledger", ledger)?;
    let broken = run_post_tool_use(root, &payload)?;
    require_success(&broken, "broken ledger link")?;
    assert_foreign_files_unavailable(&broken)
}

/// Check the summary and detail of each `PostToolUse` refusal.
#[test]
fn post_tool_use_rejects_a_payload_it_cannot_read() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();

    for payload in [
        b"this is not a PostToolUse payload".as_slice(),
        b"{\"tool_name\": \"Bash\"".as_slice(),
    ] {
        let malformed = run_post_tool_use_stdin(repository.path(), payload)?;
        let malformed_feedback = hook_feedback(
            &malformed,
            HookResponseEvent::PostToolUse,
            "malformed payload",
        )?;
        assert_stop_causes(&malformed, &["payload_unreadable"])?;
        assert_eq!(
            malformed_feedback.system_message, POST_TOOL_USE_INVALID_PAYLOAD_SUMMARY,
            "a payload cargo-berth cannot read should state the invalid-payload summary"
        );
        assert_eq!(
            malformed_feedback.additional_context, POST_TOOL_USE_INVALID_PAYLOAD_DETAIL,
            "a payload cargo-berth cannot read should state the invalid-payload detail, which \
         stops the reader and names the drift command to run by hand"
        );

        let absent_path = repository.path().join("no-such-working-directory");
        let absent_working_directory = run_post_tool_use(
            repository.path(),
            &serde_json::json!({
                "tool_name": "Bash",
                "cwd": absent_path,
                "tool_input": {"command": "true"},
                "session_id": UNREADABLE_DRIFT_SESSION,
            }),
        )?;
        let absent_feedback = hook_feedback(
            &absent_working_directory,
            HookResponseEvent::PostToolUse,
            "absent working directory",
        )?;
        assert_stop_causes(&absent_working_directory, &["folder_unavailable"])?;
        assert_eq!(
            absent_feedback.system_message, POST_TOOL_USE_UNAVAILABLE_WORKING_DIRECTORY_SUMMARY,
            "a working directory the hook cannot enter should state the unavailable-directory \
         summary"
        );
        assert_eq!(
            absent_feedback.additional_context,
            format!(
                "STOP: cargo-berth could not enter {}: {}.",
                absent_path.display(),
                IoError::from_raw_os_error(libc::ENOENT),
            ),
            "a working directory the hook cannot enter should state the unavailable-directory \
         detail, which stops the reader and names the working directory"
        );

        assert_ne!(
            malformed_feedback.system_message, absent_feedback.system_message,
            "a payload the verb cannot read and a working directory it cannot enter are different \
         conditions and must not share one summary"
        );
        assert_ne!(
            malformed_feedback.additional_context, absent_feedback.additional_context,
            "a payload the verb cannot read and a working directory it cannot enter are different \
         conditions and must not share one detail"
        );
    }
    Ok(())
}

/// What a session that opens in `reader` reads, or an empty text when the hook says nothing.
fn session_start_text(reader: &Path) -> TestResult<String> {
    let operation = "session start beside an open incursion";
    let output = run_session_start(
        reader,
        &session_start_payload(reader, Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;
    require_success(&output, operation)?;
    if output.stdout.is_empty() {
        return Ok(String::new());
    }
    Ok(hook_feedback(&output, HookResponseEvent::SessionStart, operation)?.additional_context)
}

#[test]
fn session_start_stops_only_the_worktree_that_entered_the_held_path() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    let incident = format!("incident {}", incursion.incidents[0].incident_id);
    let path_holder = incursion.repository.path().join(FIRST_HOLDER_WORKTREE);

    let owner = session_start_text(&incursion.straying_root)?;
    assert!(
        owner.contains(&incident) && owner.contains(STOP_MARKER),
        "the straying worktree should get the stop: {owner}"
    );
    for (reader, name) in [
        (path_holder.as_path(), "the holder of the entered path"),
        (
            incursion.repository.path(),
            "a worktree without a reservation",
        ),
    ] {
        let text = session_start_text(reader)?;
        assert!(
            !text.contains("INCURSION") && !text.contains(STOP_MARKER),
            "{name} should not read another worktree's incident: {text}"
        );
    }
    Ok(())
}

#[test]
fn session_start_states_an_incursion_without_a_live_owner_as_a_notice() -> TestResult {
    enum Owner {
        Locked,
        Moved,
        Removed,
    }
    for owner in [Owner::Locked, Owner::Moved, Owner::Removed] {
        let incursion = incursion_after_bash(1)?;
        let root = incursion.repository.path();
        let reservation_id = &incursion.straying_reservation_id;
        match owner {
            Owner::Locked => {
                run_git(&incursion.straying_root, &["worktree", "lock", "."])?;
            },
            Owner::Moved => {
                fs::rename(
                    &incursion.straying_root,
                    root.join(".git/fixture-worktrees/moved"),
                )?;
            },
            Owner::Removed => {
                fs::remove_dir_all(&incursion.straying_root)?;
                run_git(root, &["worktree", "prune", "--expire", "now"])?;
            },
        }
        let owner_state = match owner {
            Owner::Locked => {
                format!("The worktree that holds reservation {reservation_id} is locked.")
            },
            Owner::Moved | Owner::Removed => {
                format!("No live worktree holds reservation {reservation_id}")
            },
        };

        let text = session_start_text(root)?;

        let incident_id = &incursion.incidents[0].incident_id;
        assert!(
            text.contains(&format!("incident {incident_id}. {owner_state}"))
                && text.contains(&format!(
                    "`cargo-berth resolve {reservation_id} --incursion {incident_id}`"
                )),
            "an incident without a live owner should reach this session: {text}"
        );
        assert!(!text.contains(STOP_MARKER), "{text}");
    }
    Ok(())
}

#[test]
fn session_start_publishes_the_engine_board_notices() -> TestResult {
    let orphans = orphaned_reservations(2)?;
    let elsewhere = TempDir::new()?;
    for working_directory in [orphans.repository.path(), elsewhere.path()] {
        let output = run_session_start(
            working_directory,
            &session_start_payload(orphans.repository.path(), Some(BOARD_SESSION)),
            &AmbientHarnessSession::Absent,
        )?;
        let feedback = hook_feedback(
            &output,
            HookResponseEvent::SessionStart,
            "raw session-start payload",
        )?;
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(output.stderr, [] as [u8; 0]);
        assert_eq!(
            feedback.system_message,
            "cargo-berth found 4 actionable coordination notice(s)."
        );
        assert_eq!(
            feedback
                .additional_context
                .lines()
                .filter(|line| line.contains("retains its previous merge protection:"))
                .count(),
            2
        );
        let trunk = git_revision(orphans.repository.path(), TRUNK_BRANCH)?;
        for orphan in &orphans.orphans {
            let id = &orphan.reservation_id;
            let tip = &orphan.protected_tip;
            let expected = format!(
                "ORPHANED OUTSTANDING: reservation {id} at protected tip {tip} is recoverable_from_branch. Answer it with `cargo-berth resolve {id} --recovered` or `cargo-berth resolve {id} --retire-orphan --why <reason>` or `cargo-berth resolve {id} --abandon --why <reason>` after reviewing the work. The reservation's integration target at {trunk} does not contain protected tip {tip}; --integrated-as needs an integration target commit that carries this work. Use --recovered after restoring the worktree, or --retire-orphan when the work landed where git cannot match it, such as a reworked squash or a branch other than the integration target."
            );
            assert!(
                feedback
                    .additional_context
                    .lines()
                    .any(|line| line == expected),
                "the hook must name every exact recovery command: {feedback:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn session_start_on_a_quiet_board_emits_nothing() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();

    let output = run_session_start(
        repository.path(),
        &session_start_payload(repository.path(), Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;

    assert_hook_output(&output, 0, b"", b"")
}

#[test]
fn session_start_states_the_replay_failure_route() -> TestResult {
    let repository = typed_replay_failure_repository()?;

    let output = run_session_start(
        repository.path(),
        &session_start_payload(repository.path(), Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;

    assert_session_start_feedback_matches_corpus(
        &output,
        SESSION_START_REPLAY_ENTRY,
        &[replay_journal(&repository)?],
    )
}

/// The board verb states this condition itself, rather than session-start restating it.
///
/// The engine message alone is not the contract here: it opens with the same sentence
/// whether the board supplied a presentation or supplied none, so a comparison against it
/// passes under either. The summary and the instruction appended after the message are what
/// only the board presentation produces, so both are compared.
#[test]
fn session_start_states_the_unreadable_ledger_presentation() -> TestResult {
    let repository = unreadable_ledger_repository()?;

    let output = run_session_start(
        repository.path(),
        &session_start_payload(repository.path(), Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;

    let feedback = hook_feedback(
        &output,
        HookResponseEvent::SessionStart,
        "unreadable ledger board",
    )?;
    assert_eq!(
        feedback.system_message, SESSION_START_LEDGER_UNREADABLE_SUMMARY,
        "an unreadable ledger should reach the user under the board's own heading: {feedback:?}"
    );
    assert!(
        feedback
            .additional_context
            .contains("cargo-berth board failed. journal replay failed:"),
        "an unreadable ledger should reach the user as the engine's own message: {feedback:?}"
    );
    assert!(
        feedback
            .additional_context
            .contains(SESSION_START_LEDGER_UNREADABLE_DETAIL),
        "an unreadable ledger should tell the reader what to do next: {feedback:?}"
    );
    Ok(())
}

/// A ledger another operation still holds is a second board condition with its own words.
#[test]
fn session_start_states_the_ledger_contention_presentation() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let competing_lock = hold_mutation_lock(repository.path())?;

    let output = run_contended_hook(
        repository.path(),
        "session-start",
        &session_start_payload(repository.path(), Some(BOARD_SESSION)),
    )?;
    drop(competing_lock);

    let feedback = hook_feedback(&output, HookResponseEvent::SessionStart, "contended board")?;
    assert_eq!(
        feedback.system_message, SESSION_START_CONTENTION_SUMMARY,
        "a contended ledger should reach the user under the board's own heading: {feedback:?}"
    );
    assert!(
        feedback
            .additional_context
            .contains(SESSION_START_CONTENTION_DETAIL),
        "a contended ledger should state what the engine already spent and what to run: \
         {feedback:?}"
    );
    Ok(())
}

#[test]
fn session_start_on_an_unconfigured_repository_says_nothing() -> TestResult {
    let repository = GIT_REPOSITORY.instantiate();

    let output = run_session_start(
        repository.path(),
        &session_start_payload(repository.path(), Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;

    assert_hook_output(&output, 0, b"", b"")
}

#[test]
fn session_start_rejects_a_payload_it_cannot_read() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();

    let malformed =
        run_session_start_stdin(repository.path(), b"this is not a SessionStart payload")?;
    let malformed_feedback = hook_feedback(
        &malformed,
        HookResponseEvent::SessionStart,
        "malformed payload",
    )?;
    assert!(
        !malformed_feedback.additional_context.is_empty(),
        "a payload cargo-berth cannot read should still tell the reader something: {malformed_feedback:?}"
    );

    let absent = run_session_start(
        repository.path(),
        &serde_json::json!({
            "cwd": repository.path().join("no-such-working-directory"),
            "session_id": BOARD_SESSION,
        }),
        &AmbientHarnessSession::Absent,
    )?;
    let absent_feedback = hook_feedback(
        &absent,
        HookResponseEvent::SessionStart,
        "absent working directory",
    )?;
    assert!(
        !absent_feedback.additional_context.is_empty(),
        "a working directory that does not exist should still tell the reader something: {absent_feedback:?}"
    );
    Ok(())
}

/// A deliberate divergence from `berth_session_start.sh`, not parity with it.
///
/// The installed shell hook reads no `session_id` and sets no `CARGO_BERTH_SESSION_ID`, so
/// whatever the surrounding process exported stayed visible to the `board` it ran. The verb
/// publishes a no-session selection when the payload names no usable session, so an ambient
/// value cannot reach identity selection. The control below proves the ambient value is live
/// in this repository: a verb that does consult it refuses under the same environment.
///
/// What this cannot reach, stated rather than implied. The board verb does resolve a harness
/// session identity on every run — `board::execute` reconciles, and `reconcile_with_open_ledger`
/// reaches `EditAuthorization::resolve_for_worktree`, which resolves the session mapping — and
/// then throws the result away: it asks that authorization for
/// `journal_mutation_actor_for(CoordinationRunId::new())`, and that method discards the
/// authorization's own coordination run in favour of the caller's fresh one, keeping only the
/// worktree, which never depends on the session. So session-start's response is invariant under
/// the selection by construction, and no comparison of that response can fail when the binding
/// is removed. The guarantee is pinned where it has a consumer that reads the resolved identity
/// instead of discarding it, by
/// `post_tool_use_runs_drift_under_the_payload_session_not_the_ambient_one`; both verbs bind
/// through the same `select_for_current_process` helper. What this test does prove is the half
/// it can: the ambient value is live in this repository, and this response does not carry it.
#[test]
fn session_start_answers_the_same_with_and_without_an_ambient_session_identity() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    create_stale_session_mapping(&repository, AMBIENT_STALE_SESSION)?;

    let control = run_berth_with_session(
        repository.path(),
        &["check", "file:control.rs", "--json"],
        AMBIENT_STALE_SESSION,
    )?;
    let control_message = String::from_utf8(control.stdout)?;
    assert!(
        control_message.contains(STALE_SESSION_REJECTION_KIND),
        "the ambient session should be live enough to be refused when it is adopted: {control_message}"
    );

    let payload_without_a_session = session_start_payload(repository.path(), None);
    let with_ambient = run_session_start(
        repository.path(),
        &payload_without_a_session,
        &AmbientHarnessSession::Present(AMBIENT_STALE_SESSION),
    )?;
    let without_ambient = run_session_start(
        repository.path(),
        &payload_without_a_session,
        &AmbientHarnessSession::Absent,
    )?;

    assert_eq!(with_ambient.status.code(), without_ambient.status.code());
    assert_eq!(with_ambient.stdout, without_ambient.stdout);
    assert_eq!(with_ambient.stderr, without_ambient.stderr);
    let answer = String::from_utf8(with_ambient.stdout)?;
    assert!(
        !answer.contains(STALE_SESSION_REJECTION_KIND),
        "session start adopted the ambient session identity: {answer}"
    );

    let unusable_session_payload = session_start_payload(repository.path(), Some(""));
    let with_unusable_session = run_session_start(
        repository.path(),
        &unusable_session_payload,
        &AmbientHarnessSession::Present(AMBIENT_STALE_SESSION),
    )?;
    let unusable_answer = String::from_utf8(with_unusable_session.stdout)?;
    assert!(
        !unusable_answer.contains(STALE_SESSION_REJECTION_KIND),
        "an unusable payload session fell through to the ambient one: {unusable_answer}"
    );
    Ok(())
}

/// A board holding only resolved history gives an opening session nothing to read.
///
/// The complete board restates every retained reservation, so an opening session reads only
/// its notices and the integration order it may act on. A released reservation is neither.
#[test]
fn session_start_on_a_settled_board_emits_nothing() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let claimed = run_berth_with_session(
        repository.path(),
        &["claim", "file:settled.rs", "--json"],
        BOARD_SESSION,
    )?;
    require_success(&claimed, "settled claim")?;
    let released = run_berth(
        repository.path(),
        &["release", &claimed_reservation_id(&claimed)?, "--json"],
    )?;
    fixtures::assert_integrated(&released);

    let output = run_session_start(
        repository.path(),
        &session_start_payload(repository.path(), Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;

    assert_hook_output(&output, 0, b"", b"")
}

/// An opening session reads its integration order as counts and its own worktree's entries.
///
/// A defer claim leaves one unresolved overlap holding both live sides, so the board lists
/// two waiting entries and one overlap. The deferral acquires no reservation, so the
/// requester claims its own file first and the answer attaches to that reservation. Each
/// worktree holds one side: it reads the counts of both sections, its own side's waiting
/// entry with its `sequence` instruction, the overlap, and the commands that read the rest.
#[test]
fn session_start_summarizes_the_integration_order_it_may_act_on() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let holder = run_berth_with_session(
        repository.path(),
        &["claim", "file:shared.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&holder, "the holder's claim")?;
    let holder_id = claimed_reservation_id(&holder)?;
    dirty_source(repository.path(), "shared.rs")?;
    let (_requester_directory, requester_root) = add_worktree(&repository, "deferring-requester")?;
    let requester = run_berth_with_claude_code_session(
        &requester_root,
        &["claim", "file:requester.rs", "--json"],
        DEFERRING_SESSION,
    )?;
    require_success(&requester, "the requester's own claim")?;
    let deferred = defer_claim_with_claude_code_session(
        &requester_root,
        "shared.rs",
        &holder_id,
        DEFERRING_SESSION,
    )?;
    require_success(&deferred, "the defer claim")?;
    let deferred_id = claimed_reservation_id(&deferred)?;
    assert_eq!(deferred_id, claimed_reservation_id(&requester)?);
    let instruction = format!(
        "order this pair: cargo berth sequence <first> <then> --why '<reason>', naming {deferred_id} and {holder_id} in the order they must integrate"
    );

    for (worktree, held) in [
        (repository.path(), &holder_id),
        (requester_root.as_path(), &deferred_id),
    ] {
        let output = run_session_start(
            worktree,
            &session_start_payload(worktree, Some(BOARD_SESSION)),
            &AmbientHarnessSession::Absent,
        )?;
        let feedback = hook_feedback(&output, HookResponseEvent::SessionStart, "overview")?;
        assert_eq!(
            feedback.system_message,
            "cargo-berth summarized the board's integration order for this session."
        );
        assert_eq!(
            feedback.additional_context.lines().collect::<Vec<_>>(),
            [
                feedback.system_message.as_str(),
                "",
                "Waiting: 2 entries.",
                "Unresolved overlaps: 1 entry.",
                "Entries naming a reservation this worktree holds: 2.",
                &format!("Waiting: reservation {held}: {instruction}."),
                &format!(
                    "Unresolved overlap: reservation {deferred_id} deferred to {holder_id}; both integrations are held until `sequence` orders the pair."
                ),
                "Read one reservation with `cargo-berth board --reservation <id> --json`, or filter the whole board with jq, as in `cargo-berth board --json | jq '.payload.data.waiting.entries'`.",
            ],
            "{worktree:?} should read its own side of the overlap"
        );
    }
    Ok(())
}

/// Trial merge contents acquire nothing; an abort restores ordinary first-touch checks.
#[test]
fn post_tool_use_leaves_a_trial_merge_unreserved_and_its_abort_clear() -> TestResult {
    let trial = PendingPeerOperation::new(&PeerOperationSetup::Merge)?;
    // This case intentionally has no subject claim to enroll the clean checkout.
    let enrolled = run_berth(trial.repository.path(), &["init", "--json"])?;
    require_success(&enrolled, "enroll clean operation worktrees")?;
    let before = read_journal(trial.repository.path());
    begin_bash(&trial.subject_root, INCURSION_SESSION)?;
    trial.start_trial_merge()?;

    trial.assert_silent_without_edit_records(&before)?;

    begin_bash(&trial.subject_root, INCURSION_SESSION)?;
    run_git(
        &trial.subject_root,
        &["-c", "core.hooksPath=/dev/null", "merge", "--abort"],
    )?;
    trial.assert_silent_without_edit_records(&before)?;
    assert_eq!(
        git_revision(&trial.subject_root, "HEAD")?,
        trial.subject_tip
    );
    assert!(!trial.subject_root.join("peer.rs").exists());
    assert!(!trial.subject_root.join("free.rs").exists());

    // The clean abort must not leave drift deferred for this checkout forever.
    begin_bash(&trial.subject_root, INCURSION_SESSION)?;
    fs::write(trial.subject_root.join("after-abort.rs"), "// real edit\n")?;
    let resumed = trial.check()?;
    require_success(&resumed, "post-abort first touch")?;
    let events = read_journal(trial.repository.path());
    assert!(
        events[before.len()..].iter().any(|event| {
            event["op"] == "claim"
                && event["scopes"]
                    == serde_json::json!([{"kind": "file", "path": "after-abort.rs"}])
        }),
        "drift must resume first-touch acquisition after abort: {events:?}"
    );
    Ok(())
}

#[test]
fn post_tool_use_does_not_charge_a_trial_merge_to_an_active_reservation() -> TestResult {
    let trial = PendingPeerOperation::new(&PeerOperationSetup::Merge)?;
    trial.claim_subject()?;
    let before = read_journal(trial.repository.path());
    begin_bash(&trial.subject_root, INCURSION_SESSION)?;
    trial.start_trial_merge()?;

    let output = trial.assert_silent_without_edit_records(&before)?;
    let holders = changed_file_holders(&output)?;
    assert!(
        required_array(&holders, "/files", "side branch files")?
            .iter()
            .any(|file| file["path"] == "peer.rs")
    );
    assert!(holders.get("from_target").is_none());
    Ok(())
}

#[test]
fn post_tool_use_defers_a_cherry_pick_stopped_on_a_real_conflict() -> TestResult {
    let trial = PendingPeerOperation::new(&PeerOperationSetup::ConflictingCherryPick)?;
    trial.claim_subject()?;
    let before = read_journal(trial.repository.path());
    begin_bash(&trial.subject_root, INCURSION_SESSION)?;
    let picked = GIT.output(
        &trial.subject_root,
        [
            "-c",
            "core.hooksPath=/dev/null",
            "cherry-pick",
            &trial.peer_tip,
        ],
    );
    assert!(
        !picked.status.success(),
        "the peer pick must conflict: {picked:?}"
    );
    assert_eq!(
        git_revision(&trial.subject_root, "CHERRY_PICK_HEAD")?,
        trial.peer_tip
    );
    assert!(trial.subject_root.join("free.rs").exists());

    trial.assert_silent_without_edit_records(&before).map(drop)
}

#[test]
fn post_commit_reports_only_the_manual_merge_edit_after_a_cached_clean_check() -> TestResult {
    let (trial, subject_id) = PendingPeerOperation::merge_after_cached_clean_check()?;
    fs::write(
        trial.subject_root.join("peer.rs"),
        "// subject merge edit\n",
    )?;
    run_git(&trial.subject_root, &["add", "peer.rs"])?;
    let observed = trial.commit_merge()?;
    let warning = String::from_utf8_lossy(&observed.stderr);
    assert!(
        warning.contains("Incursion") && warning.contains(&subject_id),
        "{observed:?}"
    );
    let events = read_journal(trial.repository.path());
    let incident = events
        .iter()
        .find(|event| event["op"] == "incursion" && event["reservation_id"] == subject_id)
        .ok_or_else(|| failure(format!("completed peer commit must be judged: {events:?}")))?;
    let entered = required_array(incident, "/blocked_paths", "committed merge incursion")?
        .iter()
        .find(|entered| entered["path"] == "peer.rs")
        .ok_or_else(|| failure(format!("peer's held path must be entered: {incident}")))?;
    assert_eq!(
        entered["coverage"]["kind"], "known_entering_commits",
        "{incident}"
    );
    let merge_tip = git_revision(&trial.subject_root, "HEAD")?;
    assert_eq!(
        entered["coverage"]["commits"],
        serde_json::json!([merge_tip]),
        "only the manual merge edit entered peer.rs: {incident}"
    );
    Ok(())
}

#[test]
fn post_commit_accepts_unedited_peer_work_after_a_cached_clean_check() -> TestResult {
    let (trial, subject_id) = PendingPeerOperation::merge_after_cached_clean_check()?;
    let observed = trial.commit_merge()?;
    let warning = String::from_utf8_lossy(&observed.stderr);
    assert!(!warning.contains("Incursion"), "{observed:?}");
    let incursions = journal_events(trial.repository.path(), "incursion");
    assert!(
        !incursions
            .iter()
            .any(|event| event["reservation_id"] == subject_id),
        "the peer's own work must not open an incident for {subject_id}: {incursions:?}"
    );
    Ok(())
}

/// The real git operation each fixture prepares, before git writes its own markers.
enum PeerOperationSetup {
    Merge,
    ConflictingCherryPick,
}

/// An enrolled clean checkout and a peer holding committed work outside the local target.
struct PendingPeerOperation {
    repository:   TempDir,
    _worktrees:   TempDir,
    subject_root: PathBuf,
    subject_tip:  String,
    peer_tip:     String,
}

impl PendingPeerOperation {
    fn new(setup: &PeerOperationSetup) -> TestResult<Self> {
        let repository = INITIALIZED_REPOSITORY.instantiate();
        let worktrees = TempDir::new()?;
        let peer_root = repository.path().to_path_buf();
        let subject_root = worktrees.path().join("operation-subject");
        // Keep the peer on its own branch without creating another linked
        // checkout and enrolling a second worktree identity for the holder.
        run_git(
            &peer_root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "switch",
                "--quiet",
                "-c",
                "operation-peer",
            ],
        )?;
        add_named_worktree(&repository, "operation-subject", &subject_root)?;
        if matches!(setup, PeerOperationSetup::ConflictingCherryPick) {
            fs::write(subject_root.join("peer.rs"), "// subject version\n")?;
            run_git(&subject_root, &["add", "peer.rs"])?;
            run_git(
                &subject_root,
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "commit",
                    "--quiet",
                    "-m",
                    "subject version",
                ],
            )?;
        }
        let holder = run_berth_with_session(
            &peer_root,
            &["claim", "file:peer.rs", "--json"],
            HOLDER_SESSION,
        )?;
        require_success(&holder, "peer holder claim")?;
        fs::write(peer_root.join("peer.rs"), "// peer version\n")?;
        fs::write(peer_root.join("free.rs"), "// peer's unheld path\n")?;
        run_git(&peer_root, &["add", "peer.rs", "free.rs"])?;
        let committed = GIT.output_with_environment(
            &peer_root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "-m",
                "peer work",
            ],
            "GIT_COMMITTER_DATE",
            "2030-01-01T00:00:00Z",
        );
        require_success(&committed, "peer commit")?;
        // Keep the holder active even though its earlier version is committed.
        dirty_source(&peer_root, "peer.rs")?;
        let peer_tip = git_revision(&peer_root, "HEAD")?;
        let subject_tip = git_revision(&subject_root, "HEAD")?;
        Ok(Self {
            repository,
            _worktrees: worktrees,
            subject_root,
            subject_tip,
            peer_tip,
        })
    }

    fn claim_subject(&self) -> TestResult<String> {
        let claimed = run_berth_with_session(
            &self.subject_root,
            &["claim", "file:own.rs", "--json"],
            INCURSION_SESSION,
        )?;
        require_success(&claimed, "operation subject claim")?;
        claimed_reservation_id(&claimed)
    }

    fn merge_after_cached_clean_check() -> TestResult<(Self, String)> {
        let trial = Self::new(&PeerOperationSetup::Merge)?;
        let subject_id = trial.claim_subject()?;
        begin_bash(&trial.subject_root, INCURSION_SESSION)?;
        assert_quiet_post_tool_use(&trial.check()?)?;
        let before = read_journal(trial.repository.path());
        begin_bash(&trial.subject_root, INCURSION_SESSION)?;
        trial.start_trial_merge()?;
        trial.assert_silent_without_edit_records(&before)?;
        Ok((trial, subject_id))
    }

    fn commit_merge(&self) -> TestResult<Output> {
        // Git removes MERGE_HEAD before it calls the post-commit hook.
        let observed = git_command(BERTH_EXECUTABLE)
            .args(["commit", "--quiet", "-m", "complete peer merge"])
            .current_dir(&self.subject_root)
            .output()?;
        require_success(&observed, "completed merge hook")?;
        Ok(observed)
    }

    fn start_trial_merge(&self) -> TestResult {
        run_git(
            &self.subject_root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "merge",
                "--no-commit",
                "--no-ff",
                "operation-peer",
            ],
        )?;
        assert_eq!(
            git_revision(&self.subject_root, "MERGE_HEAD")?,
            self.peer_tip
        );
        assert_eq!(git_revision(&self.subject_root, "HEAD")?, self.subject_tip);
        assert!(self.subject_root.join("peer.rs").exists());
        assert!(self.subject_root.join("free.rs").exists());
        Ok(())
    }

    fn check(&self) -> TestResult<Output> {
        run_post_tool_use(
            &self.subject_root,
            &bash_payload(&self.subject_root, INCURSION_SESSION),
        )
    }

    fn assert_silent_without_edit_records(&self, before: &[Value]) -> TestResult<Output> {
        let output = self.check()?;
        assert_quiet_post_tool_use(&output)?;
        let events = read_journal(self.repository.path());
        let edit_records = events[before.len()..]
            .iter()
            .filter(|event| {
                matches!(
                    event["op"].as_str(),
                    Some("first_touch" | "claim" | "widen" | "incursion")
                )
            })
            .collect::<Vec<_>>();
        assert!(
            edit_records.is_empty(),
            "a pending operation must neither first-touch, claim, widen nor record incursions: {edit_records:?}"
        );
        Ok(output)
    }
}

/// A recorded incursion stops repeating itself, and the corpus froze that silence.
///
/// Answering an incident is not the same state as never having entered a foreign reservation:
/// the incident stays on the board under its recorded answers. What must not survive the answer
/// is the stop instruction, so the next Bash call from the same worktree prints nothing at all.
#[test]
fn post_tool_use_reports_only_new_widening_after_an_incursion_is_answered() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    post_tool_use_stops_repeating_an_answered_incursion(&incursion)?;
    post_tool_use_states_a_widening_after_the_incursion_was_answered(&incursion)
}

/// The public bulk answer suppresses the next hook's STOP for a committed entry too.
#[test]
fn post_tool_use_stays_silent_after_resolve_every_committed_incursion() -> TestResult {
    let incursion = incursion_after_bash(1)?;
    // A first commit records the working-tree write. A second is a new entering event,
    // establishing committed coverage before the public bulk answer.
    run_git(&incursion.straying_root, &["add", "path-0.rs"])?;
    let committed = git_command(BERTH_EXECUTABLE)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "entered foreign path",
        ])
        .current_dir(&incursion.straying_root)
        .env("GIT_COMMITTER_DATE", "2030-01-01T00:00:00Z")
        .output()?;
    require_success(&committed, "committed foreign entry")?;
    fs::write(
        incursion.straying_root.join("path-0.rs"),
        "// further committed entry\n",
    )?;
    commit_foreign_write(&incursion, "further committed entry")?;
    let observed = incursion.report_another_bash_call()?;
    assert!(
        String::from_utf8_lossy(&observed.stdout).contains(STOP_MARKER),
        "the committed entry must first be observable: {observed:?}"
    );
    let answered = run_berth_with_session(
        &incursion.straying_root,
        &[
            "resolve",
            &incursion.straying_reservation_id,
            "--every-incursion",
            "--json",
        ],
        INCURSION_SESSION,
    )?;
    require_success(&answered, "bulk incursion answer")?;

    let repeated = incursion.report_another_bash_call()?;

    assert_hook_stayed_silent(&repeated, POST_TOOL_USE_RECORDED_INCURSION_SILENT_ENTRY)?;
    Ok(())
}

/// Committing the write already answered in the working tree must not issue another STOP.
#[test]
fn committing_an_answered_working_tree_incursion_keeps_the_hook_silent() -> TestResult {
    let incursion = answered_working_tree_incursion()?;
    commit_foreign_write(&incursion, "record answered write")?;

    let repeated = incursion.report_another_bash_call()?;

    assert_hook_stayed_silent(&repeated, POST_TOOL_USE_RECORDED_INCURSION_SILENT_ENTRY)?;
    Ok(())
}

/// A further write committed to the answered path must issue a fresh STOP.
#[test]
fn a_second_commit_to_an_answered_working_tree_incursion_reopens_it() -> TestResult {
    let incursion = answered_working_tree_incursion()?;
    commit_foreign_write(&incursion, "record answered write")?;
    assert_hook_stayed_silent(
        &incursion.report_another_bash_call()?,
        POST_TOOL_USE_RECORDED_INCURSION_SILENT_ENTRY,
    )?;
    fs::write(
        incursion.straying_root.join("path-0.rs"),
        "// another entering write\n",
    )?;
    commit_foreign_write(&incursion, "another entering write")?;

    let reopened = incursion.report_another_bash_call()?;

    assert!(
        String::from_utf8_lossy(&reopened.stdout).contains(STOP_MARKER),
        "a second entering commit must reopen the incident: {reopened:?}"
    );
    let incidents = observed_incursions(incursion.repository.path(), 1)?;
    assert_ne!(incidents[0].incident_id, incursion.incidents[0].incident_id);
    Ok(())
}

fn answered_working_tree_incursion() -> TestResult<IncursionAfterBash> {
    let incursion = incursion_after_bash(1)?;
    assert!(String::from_utf8_lossy(&incursion.output.stdout).contains(STOP_MARKER));
    let answered = run_berth_with_session(
        &incursion.straying_root,
        &[
            "resolve",
            &incursion.straying_reservation_id,
            "--every-incursion",
            "--json",
        ],
        INCURSION_SESSION,
    )?;
    require_success(&answered, "bulk working-tree incursion answer")?;
    Ok(incursion)
}

fn commit_foreign_write(incursion: &IncursionAfterBash, subject: &str) -> TestResult {
    run_git(&incursion.straying_root, &["add", "path-0.rs"])?;
    let committed = git_command(BERTH_EXECUTABLE)
        .args(["commit", "--quiet", "-m", subject])
        .current_dir(&incursion.straying_root)
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, INCURSION_SESSION)
        .env("GIT_COMMITTER_DATE", "2030-01-01T00:00:00Z")
        .output()?;
    require_success(&committed, "commit foreign write")?;
    Ok(())
}

fn post_tool_use_stops_repeating_an_answered_incursion(
    incursion: &IncursionAfterBash,
) -> TestResult {
    incursion.record_every_incursion()?;

    let output = incursion.report_another_bash_call()?;

    assert_hook_stayed_silent(&output, POST_TOOL_USE_RECORDED_INCURSION_SILENT_ENTRY)?;
    Ok(())
}

fn post_tool_use_states_a_widening_after_the_incursion_was_answered(
    incursion: &IncursionAfterBash,
) -> TestResult {
    fs::write(
        incursion.straying_root.join(WIDENED_AFTER_INCURSION_SOURCE),
        "// widened after the answer\n",
    )?;

    let output = incursion.report_another_bash_call()?;

    assert_post_tool_use_feedback_matches_corpus(
        &output,
        POST_TOOL_USE_RECORDED_INCURSION_WIDENED_ENTRY,
        &incursion.corpus_identifiers(),
    )
}

/// An alert the recorded incursion never touched still reaches the reader after the answer.
///
/// The alert reaches the Bash call of the worktree that holds its reservation, and a board run
/// by hand from any worktree; the straying worktree's Bash call leaves it out.
#[test]
fn post_tool_use_states_lost_evidence_after_the_incursion_was_answered() -> TestResult {
    let repository = INCURSION_ANSWERED_LOST_EVIDENCE.instantiate();
    let state: hook_evidence_templates::LostEvidenceState =
        serde_json::from_slice(&fs::read(repository.path().join(HOOK_EVIDENCE_STATE))?)?;
    let worktrees = repository.path().join(".git/fixture-worktrees");
    let straying_root = worktrees.join("straying");
    let evidence = ReleasedWorkEvidence {
        reservation_id: state.reservation_id,
        protected_tip:  state.protected_tip,
        reporting_root: worktrees.join("integrated"),
    };
    let trunk = ObservedTrunk::Resolved(state.trunk);
    let notice = rewritten_trunk_notice(&evidence, &trunk)?;

    // The released reservation belongs to the live evidence worktree, so the straying
    // worktree's Bash-call notice leaves its alert out.
    let output = run_post_tool_use(
        &straying_root,
        &bash_payload(&straying_root, INCURSION_SESSION),
    )?;
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains(notice.as_str()),
        "PostToolUse in a worktree that does not hold the reservation should omit its alert: {output:?}"
    );
    assert_hand_run_board_states_the_lost_evidence(&straying_root, &evidence, &notice)?;
    let output = run_post_tool_use(
        &evidence.reporting_root,
        &bash_payload(&evidence.reporting_root, EVIDENCE_SESSION),
    )?;
    assert_hook_states_the_lost_evidence_notice(&output, HookResponseEvent::PostToolUse, &notice)
}

/// Check a board run by hand from `root` states the lost-evidence alert in its notices and data.
///
/// A verb run by hand answers for the whole repository, so `AlertRouting` delivers it every
/// alert, including one whose reservation a live worktree elsewhere holds.
fn assert_hand_run_board_states_the_lost_evidence(
    root: &Path,
    evidence: &ReleasedWorkEvidence,
    notice: &str,
) -> TestResult {
    let board = run_berth(root, &["board", "--json"])?;
    require_success(&board, "board run by hand")?;
    let envelope = json_output(&board)?;
    assert!(
        required_array(&envelope, "/presentation/blocks", "board run by hand")?
            .iter()
            .any(|block| block["detail"] == notice),
        "a board run by hand should state another worktree's alert among its notices: {envelope}"
    );
    assert!(
        required_array(
            &envelope,
            "/payload/data/alerts/entries",
            "board run by hand"
        )?
        .iter()
        .any(|alert| {
            alert["kind"] == "lost_integration_evidence"
                && alert["reservation_id"] == evidence.reservation_id
        }),
        "a board run by hand should list another worktree's alert in its data: {envelope}"
    );
    Ok(())
}

/// A trunk that resolves but has moved past the tip is named only as the trunk that lost the
/// proof: it does not carry the work, so it is never offered as the `--integrated-as` argument.
#[test]
fn hooks_state_the_rewritten_trunk_evidence_recovery() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let state: hook_evidence_templates::LostEvidenceState =
        serde_json::from_slice(&fs::read(repository.path().join(HOOK_EVIDENCE_STATE))?)?;
    let evidence = ReleasedWorkEvidence {
        reservation_id: state.reservation_id,
        protected_tip:  state.protected_tip,
        reporting_root: repository.path().join(".git/fixture-worktrees/integrated"),
    };
    let trunk = ObservedTrunk::Resolved(state.trunk);
    let notice = rewritten_trunk_notice(&evidence, &trunk)?;
    for event in [
        HookResponseEvent::PostToolUse,
        HookResponseEvent::SessionStart,
    ] {
        let output = match event {
            HookResponseEvent::PostToolUse => run_post_tool_use(
                &evidence.reporting_root,
                &bash_payload(&evidence.reporting_root, EVIDENCE_SESSION),
            )?,
            HookResponseEvent::SessionStart => run_session_start(
                &evidence.reporting_root,
                &session_start_payload(&evidence.reporting_root, Some(BOARD_SESSION)),
                &AmbientHarnessSession::Absent,
            )?,
        };
        assert_hook_states_the_lost_evidence_notice(&output, event, &notice)?;
    }
    Ok(())
}

/// Check one hook response states the lost-evidence notice the engine renders.
///
/// `PostToolUse` states exactly its notice lines, so the notice is the only line it may carry.
/// `SessionStart` publishes the notice among its other notice blocks and its session overview.
fn assert_hook_states_the_lost_evidence_notice(
    output: &Output,
    event: HookResponseEvent,
    notice: &str,
) -> TestResult {
    let feedback = hook_feedback(output, event, "lost integration evidence notice")?;
    let produced_lines = feedback.additional_context.lines().collect::<Vec<_>>();
    match event {
        HookResponseEvent::PostToolUse => {
            assert_eq!(produced_lines, [notice], "{feedback:?}");
            assert_eq!(feedback.system_message, LOST_EVIDENCE_POST_TOOL_USE_SUMMARY);
        },
        HookResponseEvent::SessionStart => {
            assert!(produced_lines.contains(&notice), "{feedback:?}");
            assert_eq!(feedback.system_message, LOST_EVIDENCE_SESSION_START_SUMMARY);
        },
    }
    Ok(())
}

/// A trunk that resolves to nothing cannot be named, so the recovery asks for trunk first.
#[test]
fn hooks_state_the_unresolvable_trunk_evidence_recovery() -> TestResult {
    let (evidence, _, _repository, _worktrees) = released_work_trunk_cannot_prove()?;
    for event in [
        HookResponseEvent::PostToolUse,
        HookResponseEvent::SessionStart,
    ] {
        match event {
            HookResponseEvent::PostToolUse => {
                post_tool_use_states_the_unresolvable_trunk_evidence_recovery(&evidence)?;
            },
            HookResponseEvent::SessionStart => {
                session_start_states_the_unresolvable_trunk_evidence_recovery(&evidence)?;
            },
        }
    }
    Ok(())
}

fn post_tool_use_states_the_unresolvable_trunk_evidence_recovery(
    evidence: &ReleasedWorkEvidence,
) -> TestResult {
    let output = run_post_tool_use(
        &evidence.reporting_root,
        &bash_payload(&evidence.reporting_root, EVIDENCE_SESSION),
    )?;
    assert_post_tool_use_feedback_matches_corpus(
        &output,
        POST_TOOL_USE_LOST_EVIDENCE_UNRESOLVABLE_ENTRY,
        &lost_evidence_corpus_identifiers(evidence),
    )
}

fn session_start_states_the_unresolvable_trunk_evidence_recovery(
    evidence: &ReleasedWorkEvidence,
) -> TestResult {
    let output = run_session_start(
        &evidence.reporting_root,
        &session_start_payload(&evidence.reporting_root, Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;
    assert_session_start_feedback_matches_corpus(
        &output,
        SESSION_START_LOST_EVIDENCE_UNRESOLVABLE_ENTRY,
        &lost_evidence_corpus_identifiers(evidence),
    )
}

#[test]
fn session_start_reports_the_complete_missing_commit_answer() -> TestResult {
    let orphans = orphaned_reservations_with(1, OrphanedCommitAvailability::Unavailable)?;
    let root = orphans.repository.path();
    let output = run_session_start(
        root,
        &session_start_payload(root, Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;
    let [orphan] = orphans.orphans.as_slice() else {
        return Err(failure("expected one orphan"));
    };
    let id = &orphan.reservation_id;
    let tip = &orphan.protected_tip;
    let holder = orphans.worktrees.path().canonicalize()?.join("orphan-0");
    let summary = "cargo-berth found 2 actionable coordination notice(s).";
    let detail = format!(
        "{summary}\n\nReservation {id} retains its previous merge protection: cannot derive merge extent: holder worktree {} is unavailable.\n\
         ORPHANED OUTSTANDING: reservation {id} at protected tip {tip} is commit_unavailable. Answer it with `cargo-berth resolve {id} --retire-orphan --why <reason>` or `cargo-berth resolve {id} --abandon --why <reason>` after reviewing the work.\n\n\
         Reservation {id} cannot retain its recorded HEAD {tip} because the commit is missing. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve {id} --retire-orphan --why <why>`.",
        holder.display()
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stderr, b"");
    assert_eq!(
        json_output(&output)?,
        serde_json::json!({
            "systemMessage": summary,
            "hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": detail}
        })
    );
    Ok(())
}

/// An orphan whose commit is gone can only be retired or abandoned, never recovered.
#[test]
fn session_start_states_the_unavailable_orphan_recovery_actions() -> TestResult {
    let orphans = orphaned_reservations_with(2, OrphanedCommitAvailability::Unavailable)?;

    let output = run_session_start(
        orphans.repository.path(),
        &session_start_payload(orphans.repository.path(), Some(BOARD_SESSION)),
        &AmbientHarnessSession::Absent,
    )?;

    assert_session_start_feedback_matches_corpus(
        &output,
        SESSION_START_UNAVAILABLE_ORPHAN_ENTRY,
        &orphans.corpus_identifiers_for(SESSION_START_UNAVAILABLE_ORPHAN_ENTRY)?,
    )
}

/// Keep the repository and its worktrees alive while the hook checks lost evidence.
fn released_work_trunk_cannot_prove()
-> TestResult<(ReleasedWorkEvidence, ObservedTrunk, TempDir, TempDir)> {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let worktrees = TempDir::new()?;
    let (evidence, trunk) = lose_integration_evidence(&repository, worktrees.path())?;
    Ok((evidence, trunk, repository, worktrees))
}

/// The retired two-step route is gone from the command line, not merely unused by the hook.
///
/// `hook post-tool-use` reads its payload from standard input and completes its answer in one
/// process. The hidden `--post-tool-use-payload` flag on `drift` and `board` was the other half
/// of the two-step route the front end drove before it became a pass-through, and a flag the
/// parser still accepts is a route a later change can put back into service without deciding to.
#[test]
fn the_retired_post_tool_use_payload_flag_is_no_longer_a_command_line_argument() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();

    for verb in ["drift", "board"] {
        let refused = run_berth(
            repository.path(),
            &[verb, "--json", "--post-tool-use-payload"],
        )?;

        assert_ne!(
            refused.status.code(),
            Some(0),
            "`cargo-berth {verb} --json --post-tool-use-payload` should no longer be accepted"
        );
        let refusal = String::from_utf8_lossy(&refused.stderr);
        assert!(
            refusal.contains("--post-tool-use-payload"),
            "the parser should name the argument it does not recognise for {verb}: {refusal}"
        );
    }
    Ok(())
}

/// A cover and an unrelated target session, observed before any settling board read.
struct CoveredBranchHook {
    repository: IntegrationRepository,
    cover:      String,
    lane:       PathBuf,
}

impl CoveredBranchHook {
    fn new() -> TestResult<Self> {
        let repository = IntegrationRepository::from_recorded_template(
            covered_branch_template::COVERED_BRANCH_HOOK,
        );
        let lane = repository.recorded_lane("cover-hook-lane");
        let state: Value = serde_json::from_slice(&fs::read(
            repository.root().join(".git/covered-branch-hook.json"),
        )?)?;
        let cover = required_string(&state, "/cover", "cover")?.to_owned();
        Ok(Self {
            repository,
            cover,
            lane,
        })
    }

    fn claim_target_session(&self) -> TestResult {
        require_success(
            &run_berth_with_session(
                self.repository.root(),
                &["claim", "file:own.rs", "--json"],
                INCURSION_SESSION,
            )?,
            "target session claim",
        )?;
        // The hook confirms incidents with a second reconciliation. Keep this session's work
        // active so that it cannot release the work and resolve its newly recorded incident.
        fs::write(
            self.repository.root().join("own.rs"),
            "ongoing target work\n",
        )?;
        Ok(())
    }

    /// Keep the incumbent active without attributing an old dirty write to the second run.
    fn claim_refused_target_session(&self) -> TestResult {
        run_git(self.repository.root(), &["branch", "incumbent-target"])?;
        require_success(
            &run_berth(
                self.repository.root(),
                &[
                    "claim",
                    "file:own.rs",
                    "--target",
                    "incumbent-target",
                    "--run",
                    SECOND_RUN,
                    "--json",
                ],
            )?,
            "incumbent target session claim",
        )?;
        fs::write(self.repository.root().join("own.rs"), "incumbent work\n")?;
        run_git(self.repository.root(), &["add", "own.rs"])?;
        run_git(
            self.repository.root(),
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "-m",
                "incumbent work awaiting integration",
            ],
        )?;
        // A cached clean path fingerprint cannot see a merge's committed contribution.
        // Exercise the real hook's full phase fallback rather than a no-change shortcut.
        for entry in fs::read_dir(self.repository.root().join(".git/cargo-berth"))? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("drift-fingerprint-")
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Land a covered tip whose own commit names the path the refused run observes.
    fn fast_forward_covered_contribution(&self) -> TestResult {
        // Carry the incumbent's pending work without changing its separate integration target.
        run_git(
            &self.repository.integration,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "merge",
                "--no-ff",
                "--no-edit",
                "main",
            ],
        )?;
        fs::write(
            self.repository.integration.join("integration.txt"),
            "covered fast-forward contribution\n",
        )?;
        run_git(&self.repository.integration, &["add", "integration.txt"])?;
        require_success(
            &GIT.output_with_environment(
                &self.repository.integration,
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "commit",
                    "--quiet",
                    "-m",
                    "covered fast-forward contribution",
                ],
                "GIT_COMMITTER_DATE",
                "2030-01-01T00:00:01Z",
            ),
            "covered fast-forward contribution",
        )?;
        fs::write(
            self.repository.integration.join("integration.txt"),
            "ongoing covered work\n",
        )?;
        run_git(
            self.repository.root(),
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "merge",
                "--ff-only",
                "integration",
            ],
        )
    }

    fn merge(&self) -> TestResult {
        run_git(
            self.repository.root(),
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "merge",
                "--no-ff",
                "--no-edit",
                "integration",
            ],
        )
    }

    fn hook(&self) -> TestResult<Output> {
        run_post_tool_use(
            self.repository.root(),
            &bash_payload(self.repository.root(), INCURSION_SESSION),
        )
    }

    /// Present a separate coordination run rather than joining the incumbent via its marker.
    fn refused_hook(&self) -> TestResult<Output> {
        let root = self.repository.root();
        let mut child = berth_command(BERTH_EXECUTABLE)
            .args(["hook", "post-tool-use"])
            .current_dir(root)
            .env("CARGO_BERTH_RUN", FIRST_RUN)
            .env_remove(SESSION_ENVIRONMENT)
            .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut input = child.stdin.take().ok_or_else(|| failure("hook stdin"))?;
        input.write_all(&serde_json::to_vec(&bash_payload(root, WIDENING_SESSION))?)?;
        drop(input);
        Ok(child.wait_with_output()?)
    }

    fn assert_no_incursion(&self, output: &Output) -> TestResult {
        require_success(output, "covered integration post-write hook")?;
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            !text.to_lowercase().contains("incursion") && !text.contains(STOP_MARKER),
            "{output:?}"
        );
        let events = read_journal(self.repository.root());
        assert!(
            !events.iter().any(|event| event["op"] == "incursion"),
            "{events:?}"
        );
        Ok(())
    }

    fn assert_incursion(&self, output: &Output, holder: &str) -> TestResult {
        require_success(output, "foreign contribution post-write hook")?;
        let text = String::from_utf8_lossy(&output.stdout);
        let events = read_journal(self.repository.root());
        assert!(
            text.to_lowercase().contains("incursion") && text.contains(holder),
            "{output:?}; journal: {events:?}"
        );
        assert!(
            events.iter().any(|event| event["op"] == "incursion"
                && event["blocked_paths"]
                    .as_array()
                    .is_some_and(|paths| paths.iter().any(|path| path["holders"]
                        .as_array()
                        .is_some_and(|holders| holders.iter().any(|id| id == holder))))),
            "{events:?}"
        );
        Ok(())
    }
}

#[test]
fn merging_a_covered_branch_into_its_target_reports_no_incursion() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    fixture.claim_target_session()?;
    fixture.merge()?;
    fixture.assert_no_incursion(&fixture.hook()?)
}

#[test]
fn a_commit_outside_the_covered_branch_still_reports_the_cover_incursion() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    fixture.claim_target_session()?;
    fixture.merge()?;
    fs::write(
        fixture.repository.root().join("integration.txt"),
        "outside contribution\n",
    )?;
    run_git(fixture.repository.root(), &["add", "integration.txt"])?;
    require_success(
        &GIT.output_with_environment(
            fixture.repository.root(),
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "-m",
                "outside covered branch",
            ],
            "GIT_COMMITTER_DATE",
            "2030-01-02T00:00:00Z",
        ),
        "outside contribution",
    )?;
    fixture.assert_incursion(&fixture.hook()?, &fixture.cover)
}

#[test]
fn a_working_tree_write_after_a_covered_merge_still_reports_the_cover_incursion() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    fixture.claim_target_session()?;
    begin_bash(fixture.repository.root(), INCURSION_SESSION)?;
    fixture.merge()?;
    fs::write(
        fixture.repository.root().join("integration.txt"),
        "uncommitted contribution\n",
    )?;
    fixture.assert_incursion(&fixture.hook()?, &fixture.cover)
}

#[test]
fn a_covered_merge_keeps_another_holders_incursion_visible() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    let holder = run_berth(
        &fixture.lane,
        &[
            "claim",
            "file:integration.txt",
            "--run",
            SECOND_RUN,
            "--after",
            &fixture.cover,
            "--overlap-why",
            "retain a separate holder while the covered contribution lands",
            "--json",
        ],
    )?;
    require_success(&holder, "additional lane holder")?;
    let holder = claimed_reservation_id(&holder)?;
    fs::write(fixture.lane.join("integration.txt"), "other holder work\n")?;
    fixture.claim_target_session()?;
    fixture.merge()?;
    let output = fixture.hook()?;
    fixture.assert_incursion(&output, &holder)?;
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains(&fixture.cover),
        "{output:?}"
    );
    Ok(())
}

#[test]
fn unavailable_covered_branch_evidence_still_reports_the_cover_incursion() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    fixture.claim_target_session()?;
    fixture.merge()?;
    run_git(
        fixture.repository.root(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "update-ref",
            "-d",
            "refs/heads/integration",
        ],
    )?;
    fixture.assert_incursion(&fixture.hook()?, &fixture.cover)
}

#[test]
fn an_unmapped_target_session_merging_a_covered_branch_reports_no_incursion() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    fixture.merge()?;
    fixture.assert_no_incursion(&fixture.hook()?)
}

#[test]
fn a_refused_target_run_merging_a_covered_branch_reports_no_incursion() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    fixture.claim_refused_target_session()?;
    fixture.fast_forward_covered_contribution()?;
    let output = fixture.refused_hook()?;
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("cannot acquire work here."),
        "{output:?}"
    );
    fixture.assert_no_incursion(&output)
}

#[test]
fn a_refused_target_runs_write_after_a_covered_merge_reports_the_cover_incursion() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    fixture.claim_refused_target_session()?;
    begin_bash(fixture.repository.root(), INCURSION_SESSION)?;
    fixture.fast_forward_covered_contribution()?;
    fs::write(
        fixture.repository.root().join("integration.txt"),
        "refused run's uncommitted contribution\n",
    )?;
    let output = fixture.refused_hook()?;
    require_success(&output, "refused run post-write hook")?;
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("SCOPE ACQUISITION REFUSED"), "{output:?}");
    assert_stop_causes(&output, &["incursion", "scope_acquisition_refused"])?;
    fixture.assert_incursion(&output, &fixture.cover)
}

#[test]
fn a_refused_target_runs_outside_commit_still_reports_the_cover_incursion() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    fixture.claim_refused_target_session()?;
    fixture.fast_forward_covered_contribution()?;
    fs::write(
        fixture.repository.root().join("integration.txt"),
        "outside the covered branch\n",
    )?;
    run_git(fixture.repository.root(), &["add", "integration.txt"])?;
    require_success(
        &GIT.output_with_environment(
            fixture.repository.root(),
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "-m",
                "refused run outside contribution",
            ],
            "GIT_COMMITTER_DATE",
            "2030-01-02T00:00:00Z",
        ),
        "outside contribution",
    )?;
    let output = fixture.refused_hook()?;
    require_success(&output, "refused run post-write hook")?;
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("SCOPE ACQUISITION REFUSED"), "{output:?}");
    assert_stop_causes(&output, &["incursion", "scope_acquisition_refused"])?;
    fixture.assert_incursion(&output, &fixture.cover)
}

#[test]
fn a_refused_target_run_without_covered_evidence_reports_the_cover_incursion() -> TestResult {
    let fixture = CoveredBranchHook::new()?;
    fixture.claim_refused_target_session()?;
    fixture.fast_forward_covered_contribution()?;
    run_git(
        fixture.repository.root(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "update-ref",
            "-d",
            "refs/heads/integration",
        ],
    )?;
    let output = fixture.refused_hook()?;
    require_success(&output, "refused run post-write hook")?;
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("SCOPE ACQUISITION REFUSED"), "{output:?}");
    assert_stop_causes(&output, &["incursion", "scope_acquisition_refused"])?;
    fixture.assert_incursion(&output, &fixture.cover)
}

fn assert_bash_read(root: &Path, ledger_root: &Path) -> TestResult {
    let before = read_journal(ledger_root);
    let mappings = fs::read(ledger_root.join(SESSION_MAPPING_PATH))?;
    let payload = bash_payload(root, "reader");
    let output = run_post_tool_use(root, &payload)?;
    require_success(&output, "Bash read")?;
    assert_only_merge_observations(ledger_root, before.len());
    assert_eq!(fs::read(ledger_root.join(SESSION_MAPPING_PATH))?, mappings);
    assert_quiet_post_tool_use(&output)?;
    Ok(())
}

fn drift_fingerprint_path(root: &Path) -> TestResult<PathBuf> {
    let events = read_journal(root);
    let claim = events
        .iter()
        .rev()
        .find(|event| event["op"] == "claim")
        .ok_or_else(|| failure("the fixture needs a local claim"))?;
    let worktree = required_string(claim, "/actor/worktree", "local claim")?;
    Ok(hook_evidence_templates::fingerprint_path(root, worktree))
}

/// Start with a valid drift path set. The first Bash read can then record content
/// without acquiring files that were dirty before this call.
fn existing_dirty_paths(root: &Path, tracked: &[&str], untracked: &[&str]) -> TestResult<PathBuf> {
    let path = drift_fingerprint_path(root)?;
    fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "tracked_paths": tracked, "untracked_paths": untracked,
        }))?,
    )?;
    Ok(path)
}

#[test]
fn table_original_reader_without_either_baseline_matches_f828() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    fs::write(root.join("README.md"), "existing tracked edit")?;
    fs::write(root.join("other.rs"), "existing untracked edit")?;
    assert!(!support::bash_baseline(root)?.exists());
    let output = run_post_tool_use(root, &bash_payload(root, "reader"))?;
    require_success(&output, "read without either baseline")?;
    assert!(bash_fingerprint(root)?["files"]["other.rs"].is_object());
    let events = read_journal(root);
    let widen = events
        .iter()
        .find(|event| event["op"] == "widen")
        .ok_or_else(|| failure("the original fallback widens both dirty paths"))?;
    assert_eq!(
        widen["added_scopes"],
        serde_json::json!([
            {"kind":"file","path":"README.md"}, {"kind":"file","path":"other.rs"}
        ])
    );
    let mappings: Value = serde_json::from_slice(&fs::read(root.join(SESSION_MAPPING_PATH))?)?;
    assert!(mappings["identities"].get("reader").is_none());
    assert_bash_read(root, root)
}

#[test]
fn table_original_bash_read_without_a_drift_fingerprint_preserves_dirty_work() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    fs::write(root.join("README.md"), "existing tracked edit")?;
    fs::write(root.join("other.rs"), "existing untracked edit")?;
    let drift = existing_dirty_paths(root, &["README.md"], &["other.rs"])?;
    begin_bash(root, HELD_EDIT_SESSION)?;
    fs::remove_file(drift)?;
    assert_bash_read(root, root)?;
    assert_bash_read(root, root)?;
    let saved = bash_fingerprint(root)?;
    assert!(saved["files"]["other.rs"].is_object());
    Ok(())
}

#[test]
fn bash_read_with_an_old_drift_fingerprint_preserves_dirty_work() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let claim = run_berth_with_session(root, &["claim", "file:seed.rs", "--json"], HOLDER_SESSION)?;
    let id = claimed_reservation_id(&claim)?;
    let primed = run_berth_with_session(
        root,
        &["drift", "--full", "--reservation", &id, "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&primed, "clean fingerprint")?;
    fs::write(root.join("other.rs"), "existing edit")?;
    begin_bash(root, HOLDER_SESSION)?;
    assert_bash_read(root, root)
}

#[test]
fn post_tool_use_reports_foreign_files_in_the_unselected_worktree() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let (payload, _worktrees) = write_in_the_unselected_worktree(&repository)?;
    let output = run_post_tool_use(root, &payload)?;
    require_success(&output, "Bash write in the unselected worktree")?;
    assert_foreign_files(&output, &["held.rs"])?;
    fs::write(root.join(".git/worktrees/selected/index"), "broken index")?;
    let unreadable = run_post_tool_use(root, &payload)?;
    require_success(
        &unreadable,
        "read the session's own claim with a broken index",
    )?;
    assert_foreign_files(&unreadable, &["held.rs"])
}

/// Write a foreign file, a file that the same session holds in the worktree `selected`, and a
/// local file. Return the payload of that Bash call and the two linked worktrees.
fn write_in_the_unselected_worktree(repository: &TempDir) -> TestResult<(Value, [TempDir; 2])> {
    let root = repository.path();
    let (directory, other) = add_worktree(repository, "selected")?;
    let session = "shared-key";
    let local = run_berth_with_session(
        root,
        &["claim", "local.rs", "--run", FIRST_RUN, "--json"],
        session,
    )?;
    require_success(&local, "local claim")?;
    let clear = run_berth_with_session(root, &["identity", "clear-session", "--json"], session)?;
    require_success(&clear, "clear the selection")?;
    dirty_source(&other, "elsewhere.rs")?;
    let selected = run_berth_with_session(
        &other,
        &["claim", "elsewhere.rs", "--run", SECOND_RUN, "--json"],
        session,
    )?;
    require_success(&selected, "selected claim")?;
    let (foreign_directory, foreign) = add_worktree(repository, "another-unit")?;
    dirty_source(&foreign, "held.rs")?;
    let claim = run_berth_with_session(&foreign, &["claim", "held.rs", "--json"], HOLDER_SESSION)?;
    require_success(&claim, "foreign claim")?;
    let payload = begin_bash(root, session)?;
    fs::write(root.join("held.rs"), "foreign work")?;
    fs::write(root.join("elsewhere.rs"), "foreign work")?;
    fs::write(root.join("local.rs"), "own work")?;
    Ok((payload, [directory, foreign_directory]))
}

#[test]
fn post_tool_use_checks_foreign_files_without_a_mapping_or_marker() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let claim = run_berth_with_session(
        root,
        &["claim", "own.rs", "--run", FIRST_RUN, "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "local claim")?;
    let clear = run_berth_with_session(
        root,
        &["identity", "clear-session", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&clear, "clear the selection")?;
    fs::remove_file(root.join(RUN_MARKER_PATH))?;
    dirty_source(root, "own.rs")?;
    let own = run_post_tool_use(root, &bash_payload(root, HOLDER_SESSION))?;
    let other = run_post_tool_use(root, &bash_payload(root, "other-key"))?;
    assert_foreign_files(&other, &["own.rs"])?;
    assert_foreign_files(&own, &[])?;

    fs::remove_file(root.join(SESSION_MAPPING_PATH))?;
    assert_foreign_files(
        &run_post_tool_use(root, &bash_payload(root, HOLDER_SESSION))?,
        &[],
    )?;
    assert_foreign_files(
        &run_post_tool_use(root, &bash_payload(root, "other-key"))?,
        &["own.rs"],
    )?;

    let checkout = CONFIGURED_REPOSITORY.instantiate();
    let trunk = checkout.path();
    let (_directory, holder) = add_worktree_without_configuration(&checkout, "checkpoint-owner")?;
    checkpoint_phase(&holder, &["check", "file:finished.rs", "--json"])?;
    dirty_source(trunk, "finished.rs")?;
    let owner = run_post_tool_use(trunk, &bash_payload(trunk, "director.phase-1"))?;
    let stranger = run_post_tool_use(trunk, &bash_payload(trunk, "other-key"))?;
    assert_foreign_files(&owner, &[])?;
    assert_foreign_files(&stranger, &["finished.rs"])
}

#[test]
fn post_tool_use_lists_foreign_files_even_with_local_protection() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    let local = run_berth_with_session(root, &["claim", "shared.rs", "--json"], "local")?;
    require_success(&local, "local claim")?;
    let foreign =
        run_berth_with_session(&holder, &["claim", "shared.rs", "--json"], HOLDER_SESSION)?;
    require_success(&foreign, "peer claim before the local edit")?;
    dirty_source(&holder, "shared.rs")?;
    let payload = begin_bash(root, "local")?;
    dirty_source(root, "shared.rs")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_file_holders(
        root,
        &output,
        "shared.rs",
        vec![claimed_reservation_id(&foreign)?],
        true,
    )?;
    assert_foreign_files(&output, &["shared.rs"])
}

#[test]
fn post_tool_use_names_both_holders_including_a_detached_holder() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_first_directory, first) = add_worktree(&repository, "first")?;
    let (_second_directory, second) = add_worktree(&repository, "second")?;
    GIT.run_without_hooks(&second, ["checkout", "--detach"]);
    let first_id = claim_path(&first, "shared.rs", "first")?;
    let second_id = claim_path(&second, "shared.rs", "second")?;
    for folder in [first.as_path(), second.as_path(), root] {
        dirty_source(folder, "shared.rs")?;
    }
    // The next call reads the dirty paths without a first-touch acquisition.
    let payload = begin_bash(root, "reader")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_file_holders(root, &output, "shared.rs", vec![first_id, second_id], false)?;
    let holders = changed_file_holders(&output)?;
    assert!(
        required_array(&holders, "/holders", "file holders")?
            .iter()
            .any(|entry| entry["holder"]["branch"]["kind"] == "detached")
    );
    Ok(())
}

#[test]
fn post_tool_use_separates_target_files_until_a_local_edit() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_acting_directory, acting) = add_worktree(&repository, "acting")?;
    let (_holder_directory, holder) = add_worktree(&repository, "holder")?;
    let released = claim_path(&acting, "released.rs", WIDENING_SESSION)?;
    let release = run_berth_with_session(
        &acting,
        &[
            "release",
            &released,
            "--abandon",
            "--why",
            "finished",
            "--json",
        ],
        WIDENING_SESSION,
    )?;
    require_success(&release, "release the file")?;
    let claim = run_berth_with_session(
        &holder,
        &[
            "claim",
            "file:conflict.rs",
            "file:main.rs",
            "file:other.rs",
            "--json",
        ],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "claim the peer files")?;
    let id = claimed_reservation_id(&claim)?;
    for path in ["conflict.rs", "main.rs", "other.rs"] {
        dirty_source(&holder, path)?;
    }
    commit_fixture_file(&acting, "conflict.rs")?;
    for path in ["conflict.rs", "main.rs", "released.rs", "free.rs"] {
        fs::write(root.join(path), "main version\n")?;
    }
    GIT.run_without_hooks(
        root,
        ["add", "conflict.rs", "main.rs", "released.rs", "free.rs"],
    );
    GIT.run_without_hooks(root, ["commit", "-qm", "change main"]);
    assert!(!merge_main(&acting, "--no-edit")?);
    assert_eq!(
        git_revision(&acting, "MERGE_HEAD")?,
        git_revision(root, "HEAD")?
    );

    let payload = bash_payload(&acting, WIDENING_SESSION);
    let check = || run_post_tool_use(&acting, &payload);
    let output = check()?;
    assert_quiet_post_tool_use(&output)?;
    assert!(
        json_output(&output)?["hookSpecificOutput"]["berth"]
            .get("foreign_held_files")
            .is_none()
    );
    let holders = changed_file_holders(&output)?;
    let conflict = json!({"path": "conflict.rs", "reservation_ids": [id], "held_here": false});
    assert_eq!(holders["files"], json!([conflict]));
    assert_eq!(holders["from_target"], json!(["main.rs", "released.rs"]));
    assert_eq!(holders["released_here"], json!([]));
    assert_eq!(holders["holders"][0]["reservation_id"], id);

    let check_edit = || -> TestResult {
        let edited = changed_file_holders(&check()?)?;
        assert_eq!(
            edited["files"],
            json!([
                conflict,
                {"path": "main.rs", "reservation_ids": [id], "held_here": false}
            ])
        );
        assert_eq!(edited["holders"], holders["holders"]);
        assert_eq!(edited["from_target"], json!(["released.rs"]));
        Ok(())
    };
    dirty_source(&acting, "main.rs")?;
    check_edit()?;
    GIT.run_without_hooks(&acting, ["add", "main.rs"]);
    check_edit()
}

#[test]
fn an_open_merge_omits_the_report_when_a_holder_read_fails() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "other")?;
    let id = claim_path(&holder, "seed.rs", HOLDER_SESSION)?;
    dirty_source(&holder, "seed.rs")?;
    commit_fixture_file(root, "incoming.rs")?;
    GIT.run_without_hooks(root, ["switch", "-qc", "acting", "HEAD^"]);
    assert!(merge_main(root, "--no-commit")?);
    dirty_source(root, "seed.rs")?;
    let read = |session| run_post_tool_use(root, &bash_payload(root, session));
    let readable = read(WIDENING_SESSION)?;
    require_success(&readable, "read holders during the merge")?;
    assert_eq!(
        changed_file_holders(&readable)?["files"],
        json!([{"path": "seed.rs", "reservation_ids": [id], "held_here": false}])
    );
    fs::remove_file(root.join("seed.rs"))?;
    dirty_source(&holder, "hidden.rs")?;
    dirty_source(root, "hidden.rs")?;
    fs::write(root.join(".git/worktrees/other/index"), "broken index")?;
    for session in [HOLDER_SESSION, WIDENING_SESSION] {
        let output = read(session)?;
        require_success(&output, "read holders with a broken index during the merge")?;
        assert_foreign_files_unavailable(&output)?;
    }
    Ok(())
}

#[test]
fn a_failed_holder_read_after_an_incursion_removes_the_report() -> TestResult {
    let fixture = CommitFixture::new()?;
    let root = fixture.repository.path();
    dirty_source(&fixture.other, "taken.rs")?;
    claim_path(&fixture.other, "taken.rs", HOLDER_SESSION)?;
    claim_path(root, "seed.rs", WIDENING_SESSION)?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    fs::write(root.join("taken.rs"), "// local edit\n")?;
    let output = fail_holder_read(
        root,
        FailedRead::AfterIncursion,
        &["hook", "post-tool-use"],
        &payload,
    )?;
    assert_states_an_incursion(&output)?;
    assert_foreign_files(&output, &["taken.rs"])?;
    assert_holder_report_absent(&output)
}

#[test]
fn post_tool_use_keeps_a_held_file_when_the_merge_comparison_fails() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "holder")?;
    let id = claim_path(&holder, "incoming.rs", HOLDER_SESSION)?;
    dirty_source(&holder, "incoming.rs")?;
    commit_fixture_file(root, "incoming.rs")?;
    GIT.run_without_hooks(root, ["switch", "-qc", "acting", "HEAD^"]);
    assert!(merge_main(root, "--no-commit")?);
    // The index matches main, but Git cannot compare a blob as a merge parent.
    let blob = git_revision(root, ":incoming.rs")?;
    fs::write(root.join(".git/MERGE_HEAD"), format!("{blob}\n"))?;
    let output = run_post_tool_use(root, &bash_payload(root, WIDENING_SESSION))?;
    assert_file_holders(root, &output, "incoming.rs", vec![id], false)
}

#[test]
fn post_tool_use_names_a_holder_even_when_head_contains_its_work() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_directory, holder) = add_worktree(&repository, "holder")?;
    let id = claim_path(&holder, "shared.rs", HOLDER_SESSION)?;
    commit_fixture_file(&holder, "shared.rs")?;
    let (_acting_directory, acting) = add_worktree(&repository, "acting")?;
    GIT.run_without_hooks(&acting, ["reset", "--hard", "holder"]);
    fs::write(acting.join("shared.rs"), "later edit")?;
    let payload = begin_bash(&acting, "reader")?;
    let output = run_post_tool_use(&acting, &payload)?;
    assert_foreign_files(&output, &[])?;
    let holders = changed_file_holders(&output)?;
    assert_eq!(holders["files"][0]["reservation_ids"], json!([id]));
    assert_eq!(holders["files"][0]["path"], "shared.rs");
    Ok(())
}

#[test]
fn post_tool_use_lists_foreign_files_from_this_calls_reconciliation() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    let foreign =
        run_berth_with_session(&holder, &["claim", "incoming.rs", "--json"], HOLDER_SESSION)?;
    require_success(&foreign, "peer claim")?;
    let local = run_berth_with_session(root, &["claim", "seed.rs", "--json"], "reader")?;
    require_success(&local, "local claim")?;
    let payload = begin_bash(root, "reader")?;
    dirty_source(&holder, "incoming.rs")?;
    fs::write(root.join("incoming.rs"), "local edit")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_eq!(
        json_output(&output)?["hookSpecificOutput"]["berth"]["stop"],
        true
    );
    assert_foreign_files(&output, &["incoming.rs"])
}

/// The recorded extent of another worktree is current, but no hook of that worktree recorded its
/// latest file. A Bash call that writes the same file still stops and lists it.
#[test]
fn a_bash_call_finds_an_unrecorded_foreign_file_beside_a_current_extent() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    let foreign = run_berth_with_session(&holder, &["claim", "held.rs", "--json"], HOLDER_SESSION)?;
    require_success(&foreign, "peer claim")?;
    dirty_source(&holder, "held.rs")?;
    let local = run_berth_with_session(root, &["claim", "seed.rs", "--json"], "reader")?;
    require_success(&local, "local claim")?;
    let payload = begin_bash(root, "reader")?;
    dirty_source(&holder, "loose.rs")?;
    fs::write(root.join("loose.rs"), "local edit")?;
    fs::write(root.join("free.rs"), "local edit")?;

    let output = run_post_tool_use(root, &payload)?;

    assert_eq!(
        json_output(&output)?["hookSpecificOutput"]["berth"]["stop"],
        true
    );
    assert_foreign_files(&output, &["loose.rs"])?;
    let widened = read_journal(root)
        .into_iter()
        .filter(|event| event["op"] == "widen")
        .map(|event| event["added_scopes"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        widened,
        [serde_json::json!([{"kind": "file", "path": "free.rs"}])]
    );
    Ok(())
}

/// Another worktree changed a file that this session holds, and no hook recorded it. The edit check
/// trusts the recorded protection, so the Bash call before the edit must record that change.
#[test]
fn a_bash_call_records_a_foreign_change_to_a_clean_file_that_the_session_holds() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    let foreign = run_berth_with_session(&holder, &["claim", "held.rs", "--json"], HOLDER_SESSION)?;
    require_success(&foreign, "peer claim")?;
    dirty_source(&holder, "held.rs")?;
    let local = run_berth_with_session(root, &["claim", "own.rs", "--json"], "reader")?;
    require_success(&local, "local claim")?;
    let payload = begin_bash(root, "reader")?;
    dirty_source(&holder, "own.rs")?;
    fs::write(root.join("free.rs"), "local edit")?;

    run_post_tool_use(root, &payload)?;

    let edit = run_pre_tool_use(root, &edit_payload(root, "own.rs", Some("reader")))?;
    assert_refused_for_scope(
        &edit,
        "own.rs",
        "an edit of a file that another worktree changed",
    )
}

/// Two other worktrees meet in one file, and only a Bash call of a third worktree reconciles them.
/// The edit check of the reserving worktree trusts the recorded protection.
#[test]
fn a_bash_call_records_a_change_to_a_file_that_a_third_worktree_reserves() -> TestResult {
    for (scope, path) in [("own.rs", "own.rs"), ("tree:shared", "shared/own.rs")] {
        let repository = INITIALIZED_REPOSITORY.instantiate();
        let root = repository.path();
        let (_reserving_directory, reserving) = add_worktree(&repository, "reserving")?;
        let (_changing_directory, changing) = add_worktree(&repository, "changing")?;
        let reserved =
            run_berth_with_session(&reserving, &["claim", scope, "--json"], "reserving")?;
        require_success(&reserved, "reserve the clean file")?;
        let foreign =
            run_berth_with_session(&changing, &["claim", "held.rs", "--json"], HOLDER_SESSION)?;
        require_success(&foreign, "claim another file")?;
        dirty_source(&changing, "held.rs")?;
        let local = run_berth_with_session(root, &["claim", "seed.rs", "--json"], "reader")?;
        require_success(&local, "claim of the reader")?;
        let payload = begin_bash(root, "reader")?;
        let permitted = run_pre_tool_use(
            &changing,
            &edit_payload(&changing, path, Some(HOLDER_SESSION)),
        )?;
        require_success(
            &permitted,
            "edit a file that is clean in its reserving worktree",
        )?;
        dirty_source(&changing, path)?;
        fs::write(root.join("free.rs"), "local edit")?;

        run_post_tool_use(root, &payload)?;

        let edit = run_pre_tool_use(
            &reserving,
            &edit_payload(&reserving, path, Some("reserving")),
        )?;
        assert_refused_for_scope(
            &edit,
            path,
            "an edit of a file that another worktree changed",
        )?;
    }
    Ok(())
}

/// The next check has the saved merge of two unchanged commits. It still reads the changed files of
/// the holder, and a new commit of the holder needs a new merge.
#[test]
fn a_check_after_a_saved_merge_reads_the_new_changes_of_the_holder() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    let foreign = run_berth_with_session(&holder, &["claim", "held.rs", "--json"], HOLDER_SESSION)?;
    require_success(&foreign, "peer claim")?;
    commit_fixture_file(&holder, "held.rs")?;
    let foreign = claimed_reservation_id(&foreign)?;
    let traces = TempDir::new()?;
    let merges_of_refusal = |path: &str| -> TestResult<usize> {
        let trace = traces.path().join(path);
        let mut check = berth_command(BERTH_EXECUTABLE);
        check
            .args(["check", path, "--json"])
            .current_dir(root)
            .env(SESSION_ENVIRONMENT, "reader");
        let output = capture_git_trace(&mut check, &trace)?;
        let refusal = json_output(&output)?;
        assert_eq!(refusal["status"], "blocked_by_overlap", "{refusal}");
        assert!(refusal.to_string().contains(&foreign), "{refusal}");
        Ok(fs::read_to_string(&trace)?
            .lines()
            .filter(|command| command.starts_with("merge-tree "))
            .count())
    };

    assert_eq!(merges_of_refusal("held.rs")?, 1);
    dirty_source(&holder, "changed.rs")?;
    assert_eq!(merges_of_refusal("changed.rs")?, 0);
    commit_fixture_file(&holder, "next.rs")?;
    assert_eq!(merges_of_refusal("next.rs")?, 1);
    Ok(())
}

/// A script can start any Git, and a graft file changes the merge base.
#[test]
fn a_git_script_and_a_graft_file_save_no_merge() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    let foreign = run_berth_with_session(&holder, &["claim", "held.rs", "--json"], HOLDER_SESSION)?;
    require_success(&foreign, "peer claim")?;
    commit_fixture_file(&holder, "held.rs")?;
    let directory = TempDir::new()?;
    DirectorySnapshot::write_shared_shell_script(
        &directory.path().join(GIT_BINARY),
        &format!("#!/bin/sh\nexec '{}' \"$@\"\n", git_binary()?),
    );
    let saved_merges = root.join(SAVED_MERGES_PATH);
    for (name, value, saves) in [
        ("PATH", path_with_first(directory.path())?, false),
        (
            "GIT_GRAFT_FILE",
            directory.path().join("grafts").into(),
            false,
        ),
        ("PATH", test_path()?, true),
    ] {
        if saved_merges.exists() {
            fs::remove_file(&saved_merges)?;
        }
        let check = berth_command(BERTH_EXECUTABLE)
            .args(["check", "held.rs", "--json"])
            .current_dir(root)
            .env(SESSION_ENVIRONMENT, "reader")
            .env(name, value)
            .output()?;
        assert_eq!(json_output(&check)?["status"], "blocked_by_overlap");
        assert_eq!(saved_merges.exists(), saves, "{name}");
    }
    Ok(())
}

/// A path that has no UTF-8 name makes the complete status of a worktree unreadable. A Bash call
/// that judges only other files still reads them.
#[cfg(unix)]
#[test]
fn a_bash_call_reads_its_files_beside_an_unreadable_foreign_path() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    // With `ignoreCase = true`, the default on macOS, each call reads the complete status.
    git_configuration::append_git_configuration(root, IGNORE_CASE_OFF_CONFIGURATION)?;
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    let foreign = run_berth_with_session(&holder, &["claim", "held.rs", "--json"], HOLDER_SESSION)?;
    require_success(&foreign, "peer claim")?;
    dirty_source(&holder, "held.rs")?;
    let local = run_berth_with_session(root, &["claim", "seed.rs", "--json"], "reader")?;
    require_success(&local, "local claim")?;
    let payload = begin_bash(root, "reader")?;
    stage_path_without_utf8_name(&holder)?;
    fs::write(root.join("held.rs"), "local edit")?;

    assert_foreign_files(&run_post_tool_use(root, &payload)?, &["held.rs"])?;

    run_berth(root, &["board", "--json"])?;
    dirty_source(root, "seed.rs")?;
    assert_foreign_files_unavailable(&run_post_tool_use(root, &payload)?)
}

#[test]
fn post_tool_use_omits_foreign_files_until_the_holder_folder_is_readable() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    let foreign =
        run_berth_with_session(&holder, &["claim", "incoming.rs", "--json"], HOLDER_SESSION)?;
    require_success(&foreign, "peer claim")?;
    dirty_source(&holder, "incoming.rs")?;
    let local = run_berth_with_session(root, &["claim", "seed.rs", "--json"], "reader")?;
    require_success(&local, "local claim")?;
    let payload = begin_bash(root, "reader")?;
    let index = root.join(".git/worktrees/peer/index");
    let saved = fs::read(&index)?;
    fs::write(&index, "broken index")?;
    dirty_source(root, "seed.rs")?;
    let disjoint = run_post_tool_use(root, &payload)?;
    require_success(&disjoint, "read a disjoint path")?;
    assert_foreign_files_unavailable(&disjoint)?;

    fs::write(root.join("incoming.rs"), "local edit")?;
    let overlap = run_post_tool_use(root, &payload)?;
    require_success(&overlap, "read a retained path")?;
    assert_foreign_files_unavailable(&overlap)?;
    let response = json_output(&overlap)?;
    assert_eq!(
        response["hookSpecificOutput"]["berth"]["stop"], true,
        "{response}"
    );
    assert_eq!(
        response["systemMessage"],
        "cargo-berth detected drift that requires an immediate stop."
    );
    let detail = &response["hookSpecificOutput"]["additionalContext"];
    assert!(
        detail
            .as_str()
            .is_some_and(|message| message.contains("entered incoming.rs")),
        "{response}"
    );

    fs::write(&index, saved)?;
    assert_foreign_files(&run_post_tool_use(root, &payload)?, &["incoming.rs"])?;
    fs::remove_dir_all(&holder)?;
    assert_foreign_files(&run_post_tool_use(root, &payload)?, &["incoming.rs"])
}

#[test]
fn post_tool_use_omits_foreign_files_when_containment_fails() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_holder_directory, holder) = add_worktree(&repository, "holder")?;
    let claim =
        run_berth_with_session(&holder, &["claim", "foreign.rs", "--json"], HOLDER_SESSION)?;
    require_success(&claim, "foreign claim")?;
    commit_fixture_file(&holder, "foreign.rs")?;
    let (_directory, acting) = add_worktree(&repository, "acting")?;
    GIT.run_without_hooks(&acting, ["checkout", "--orphan", "unrelated"]);
    commit_fixture_file(&acting, "local.rs")?;
    let payload = begin_bash(&acting, "reader")?;
    dirty_source(&acting, "foreign.rs")?;
    let output = run_post_tool_use(&acting, &payload)?;
    assert_held_bash_write(&output, "foreign.rs", &claimed_reservation_id(&claim)?)?;
    assert_foreign_files_unavailable(&output)
}

#[test]
fn foreign_comparison_failures_keep_the_drift_stop_for_a_new_write() -> TestResult {
    enum FailedComparison {
        Holder,
        Target,
    }
    for failure in [FailedComparison::Holder, FailedComparison::Target] {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let (_holder_directory, holder) = add_worktree(&repository, "holder")?;
        let claim =
            run_berth_with_session(&holder, &["claim", "foreign.rs", "--json"], HOLDER_SESSION)?;
        require_success(&claim, "foreign claim")?;
        commit_fixture_file(&holder, "foreign.rs")?;
        let (_directory, acting) = add_worktree(&repository, "acting")?;
        GIT.run_without_hooks(&acting, ["checkout", "--orphan", "unrelated"]);
        commit_fixture_file(&acting, "local.rs")?;
        if matches!(failure, FailedComparison::Target) {
            GIT.run_without_hooks(&acting, ["checkout", "acting"]);
        }
        GIT.run_without_hooks(&acting, ["branch", "integration", "HEAD"]);
        let local = run_berth_with_session(
            &acting,
            &["claim", "seed.rs", "--target", "integration", "--json"],
            "reader",
        )?;
        require_success(&local, "local claim")?;
        let payload = begin_bash(&acting, "reader")?;
        if matches!(failure, FailedComparison::Target) {
            GIT.run_without_hooks(&acting, ["branch", "-f", "integration", "unrelated"]);
        }
        dirty_source(&acting, "foreign.rs")?;
        let output = run_post_tool_use(&acting, &payload)?;
        require_success(&output, "Bash write during a failed comparison")?;
        assert_foreign_files_unavailable(&output)?;
        let response = json_output(&output)?;
        assert_eq!(
            response["hookSpecificOutput"]["berth"]["stop"], true,
            "{response}"
        );
        assert_eq!(
            response["systemMessage"],
            "cargo-berth detected drift that requires an immediate stop."
        );
        let detail = &response["hookSpecificOutput"]["additionalContext"];
        assert!(
            detail
                .as_str()
                .is_some_and(|message| message.contains("entered foreign.rs")),
            "{response}"
        );
    }
    Ok(())
}

#[test]
fn post_tool_use_reports_foreign_files_without_a_local_reservation() -> TestResult {
    let repository = INITIALIZED_REPOSITORY.instantiate();
    let root = repository.path();
    let worktrees = TempDir::new()?;
    let holder = worktrees.path().join("holder");
    hook_repository::add_named_worktree(root, "holder", &holder)?;
    dirty_source(&holder, "held.rs")?;
    let claim = run_berth_with_session(
        &holder,
        &["claim", "file:held.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "foreign claim")?;
    let fresh = worktrees.path().join("fresh");
    hook_repository::add_named_worktree(root, "fresh", &fresh)?;
    fs::write(fresh.join("held.rs"), "foreign")?;
    let unseen = run_post_tool_use(&fresh, &bash_payload(&fresh, "fresh-reader"))?;
    assert_quiet_post_tool_use(&unseen)?;
    assert_foreign_files(&unseen, &["held.rs"])?;
    let repeated = run_post_tool_use(&fresh, &bash_payload(&fresh, "fresh-reader"))?;
    assert_file_holders(
        &fresh,
        &repeated,
        "held.rs",
        vec![claimed_reservation_id(&claim)?],
        false,
    )?;
    let payload = begin_bash(root, "reader")?;
    let claims = journal_events(root, "claim").len();
    fs::write(root.join("held.rs"), "foreign")?;
    fs::write(root.join("free.rs"), "free")?;
    let first = run_post_tool_use(root, &payload)?;
    require_success(&first, "first Bash write")?;
    let feedback = hook_feedback(&first, HookResponseEvent::PostToolUse, "first Bash write")?;
    assert!(feedback.additional_context.contains("free.rs"), "{first:?}");
    assert_held_bash_write(&first, "held.rs", &claimed_reservation_id(&claim)?)?;
    assert_only_new_claim(root, claims, "free.rs");
    assert_foreign_files(&first, &["held.rs"])?;
    fs::write(root.join("free.rs"), "another write")?;
    let repeated = run_post_tool_use(root, &payload)?;
    assert_quiet_post_tool_use(&repeated)?;
    assert_foreign_files(&repeated, &["held.rs"])
}

#[test]
fn bash_read_in_another_worktree_preserves_foreign_work() -> TestResult {
    let repository = TempDir::new()?;
    let root = repository.path();
    hook_repository::build_initialized_repository(root)?;
    let (_directory, other) = add_worktree_without_configuration(&repository, "reader")?;
    let holder =
        run_berth_with_session(root, &["claim", "file:held.rs", "--json"], HOLDER_SESSION)?;
    require_success(&holder, "foreign claim")?;
    let local = run_berth_with_session(&other, &["claim", "file:local.rs", "--json"], "local")?;
    require_success(&local, "local claim")?;
    fs::write(other.join("held.rs"), "existing overlap")?;
    fs::write(other.join("free.rs"), "existing free path")?;
    begin_bash(&other, "local")?;
    assert_bash_read(&other, root)
}

#[test]
fn bash_write_widens_only_the_dirty_file_that_changed() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    fs::write(root.join("edited.rs"), "before")?;
    fs::write(root.join("other.rs"), "unchanged")?;
    let drift = existing_dirty_paths(root, &[], &["edited.rs", "other.rs"])?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::remove_file(drift)?;
    fs::write(root.join("replacement"), "edited")?;
    fs::rename(root.join("replacement"), root.join("edited.rs"))?;
    fs::write(root.join("other.rs"), "unchanged")?;
    let output = run_post_tool_use(root, &payload)?;
    require_success(&output, "dirty edit")?;
    let events = read_journal(root);
    let widens = events
        .iter()
        .filter(|event| event["op"] == "widen")
        .collect::<Vec<_>>();
    assert_eq!(widens.len(), 1);
    assert_eq!(
        widens[0]["added_scopes"],
        serde_json::json!([{"kind":"file","path":"edited.rs"}])
    );
    Ok(())
}

fn write_truncated_baseline(root: &Path) -> TestResult {
    let path = support::bash_baseline(root)?;
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| failure("missing baseline directory"))?,
    )?;
    fs::write(path, "{")?;
    Ok(())
}

fn bash_fingerprint(root: &Path) -> TestResult<Value> {
    let bytes = fs::read(support::bash_baseline(root)?)?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[test]
fn bash_read_replaces_an_unreadable_fingerprint_in_silence() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    write_truncated_baseline(root)?;
    fs::write(root.join("other.rs"), "existing edit")?;
    existing_dirty_paths(root, &[], &["other.rs"])?;
    assert_bash_read(root, root)?;
    assert!(bash_fingerprint(root)?["files"]["other.rs"].is_object());
    Ok(())
}

#[test]
fn codex_shell_write_widens_through_check_without_a_bash_pre_hook() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let claim = run_berth_with_session(root, &["claim", "file:seed.rs", "--json"], "codex.phase")?;
    let id = claimed_reservation_id(&claim)?;
    fs::write(root.join("codex.rs"), "Codex shell write")?;
    let check = run_berth_with_session(root, &["check", "codex.rs", "--json"], "codex.phase")?;
    require_success(&check, "List 2818 shell check")?;
    assert!(read_journal(root).iter().any(|event| event["op"] == "widen"
        && event["reservation_id"] == id
        && event["added_scopes"] == serde_json::json!([{"kind":"file","path":"codex.rs"}])));
    Ok(())
}

fn assert_hooked_write(root: &Path) -> TestResult {
    let events = read_journal(root);
    let owner = events
        .iter()
        .find(|event| event["op"] == "claim")
        .ok_or_else(|| failure("missing owner"))?;
    assert_eq!(
        bash_fingerprint(root)?["hooked"]["edited.rs"],
        owner["actor"]["run"]
    );
    fs::write(root.join("edited.rs"), "authorized edit")?;
    assert_bash_read(root, root)?;
    let saved = bash_fingerprint(root)?;
    assert_eq!(saved["hooked"], serde_json::json!({}));
    assert!(saved["files"]["edited.rs"].is_object());
    Ok(())
}

#[test]
fn edit_hook_excludes_its_write_from_another_sessions_bash_read() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    begin_bash(root, HELD_EDIT_SESSION)?;
    let payload = edit_payload(root, "edited.rs", Some(HELD_EDIT_SESSION));
    require_success(&run_pre_tool_use(root, &payload)?, "Edit authorization")?;
    assert_hooked_write(root)
}

#[test]
fn check_excludes_its_write_from_another_sessions_bash_read() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    begin_bash(root, HELD_EDIT_SESSION)?;
    let output =
        run_berth_with_session(root, &["check", "edited.rs", "--json"], HELD_EDIT_SESSION)?;
    require_success(&output, "Codex authorization")?;
    assert_hooked_write(root)
}

#[test]
fn marker_only_bash_write_widens_without_selecting_a_session() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let before: Value = serde_json::from_slice(&fs::read(root.join(SESSION_MAPPING_PATH))?)?;
    begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("marker-only.rs"), "new work")?;
    let output = run_post_tool_use(root, &bash_payload(root, "marker-only"))?;
    require_success(&output, "marker-only write")?;
    assert!(read_journal(root).iter().any(|event| event["op"] == "widen"
        && event["added_scopes"] == serde_json::json!([{"kind":"file","path":"marker-only.rs"}])));
    let after: Value = serde_json::from_slice(&fs::read(root.join(SESSION_MAPPING_PATH))?)?;
    assert_eq!(after["identities"], before["identities"]);
    assert_eq!(after["owned_reservations"], before["owned_reservations"]);
    assert_ne!(after["journal_position"], before["journal_position"]);
    Ok(())
}

fn prepare_incoming_branch(root: &Path) -> TestResult {
    GIT.run_without_hooks(root, ["switch", "-qc", "incoming"]);
    commit_fixture_file(root, "incoming.rs")?;
    GIT.run_without_hooks(root, ["switch", "-q", "main"]);
    Ok(())
}

fn commit_fixture_file(root: &Path, path: &str) -> TestResult {
    hook_repository::commit_fixture_file(root, path)
}

#[derive(Clone, Copy)]
enum BashHolder {
    Empty,
    Own,
    Foreign,
    Both,
}

#[derive(Clone, Copy)]
enum BashMove {
    FastForward,
    Pull,
    Rebase,
}

fn assert_clean_bash_move(operation: BashMove, holder: BashHolder) -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    prepare_incoming_branch(root)?;
    if matches!(operation, BashMove::Rebase) {
        GIT.run_without_hooks(root, ["switch", "-qc", "topic"]);
        commit_fixture_file(root, "topic.rs")?;
    }
    let foreign = TempDir::new()?;
    match holder {
        BashHolder::Empty => {},
        BashHolder::Own => {
            let claim = run_berth_with_claude_code_session(
                root,
                &["claim", "file:own.rs", "--json"],
                HELD_EDIT_SESSION,
            )?;
            require_success(&claim, "own reservation")?;
        },
        BashHolder::Foreign | BashHolder::Both => {
            if matches!(holder, BashHolder::Both) {
                let own = run_berth_with_session(
                    root,
                    &["claim", "file:own.rs", "--json"],
                    HELD_EDIT_SESSION,
                )?;
                require_success(&own, "local reporting reservation")?;
            }
            let other = foreign.path().join("foreign");
            GIT.add_worktree_without_hooks(root, &other, "foreign", "HEAD");
            let claim = run_berth_with_session(
                &other,
                &["claim", "file:incoming.rs", "--json"],
                HOLDER_SESSION,
            )?;
            require_success(&claim, "foreign reservation")?;
        },
    }
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    let before = git_revision(root, "HEAD")?;
    match operation {
        BashMove::FastForward => GIT.run_without_hooks(root, ["merge", "--ff-only", "incoming"]),
        BashMove::Pull => GIT.run_without_hooks(root, ["pull", "--ff-only", ".", "incoming"]),
        BashMove::Rebase => GIT.run_without_hooks(root, ["rebase", "incoming"]),
    }
    assert_ne!(before, git_revision(root, "HEAD")?);
    assert_unchanged_bash_ledger(root, &payload)?;
    assert_unchanged_bash_ledger(root, &payload)
}

fn assert_unchanged_bash_ledger(root: &Path, payload: &Value) -> TestResult {
    let start = if root.join(JOURNAL_PATH).exists() {
        read_journal(root).len()
    } else {
        0
    };
    let mappings = fs::read(root.join(SESSION_MAPPING_PATH)).ok();
    let output = run_post_tool_use(root, payload)?;
    require_success(&output, "Bash after a HEAD move")?;
    if root.join(JOURNAL_PATH).exists() {
        assert_only_merge_observations(root, start);
    }
    assert_eq!(fs::read(root.join(SESSION_MAPPING_PATH)).ok(), mappings);
    assert_quiet_post_tool_use(&output)?;
    Ok(())
}

#[test]
fn bash_external_fast_forward_empty() -> TestResult {
    assert_clean_bash_move(BashMove::FastForward, BashHolder::Empty)
}

#[test]
fn bash_external_fast_forward_own() -> TestResult {
    assert_clean_bash_move(BashMove::FastForward, BashHolder::Own)
}

#[test]
fn bash_external_fast_forward_foreign() -> TestResult {
    assert_clean_bash_move(BashMove::FastForward, BashHolder::Foreign)
}

#[test]
fn bash_pull_empty() -> TestResult { assert_clean_bash_move(BashMove::Pull, BashHolder::Empty) }

#[test]
fn bash_pull_own() -> TestResult { assert_clean_bash_move(BashMove::Pull, BashHolder::Own) }

#[test]
fn bash_pull_foreign() -> TestResult { assert_clean_bash_move(BashMove::Pull, BashHolder::Foreign) }

#[test]
fn bash_rebase_empty() -> TestResult { assert_clean_bash_move(BashMove::Rebase, BashHolder::Empty) }

#[test]
fn bash_rebase_own() -> TestResult { assert_clean_bash_move(BashMove::Rebase, BashHolder::Own) }

#[test]
fn bash_rebase_foreign() -> TestResult {
    assert_clean_bash_move(BashMove::Rebase, BashHolder::Foreign)
}

fn assert_single_widen(root: &Path, path: &str) {
    let events = read_journal(root);
    let widens: Vec<_> = events
        .iter()
        .filter(|event| event["op"] == "widen")
        .collect();
    assert_eq!(widens.len(), 1, "{events:?}");
    assert_eq!(
        widens[0]["added_scopes"],
        serde_json::json!([{"kind":"file","path":path}])
    );
    assert!(!events.iter().any(|event| event["op"] == "incursion"));
}

#[derive(Clone, Copy)]
enum GitHooks {
    On,
    Off,
}

fn prepare_merge_resolution(root: &Path) -> TestResult {
    prepare_incoming_branch(root)?;
    fs::write(root.join("incoming.rs"), "main\n")?;
    GIT.run_without_hooks(root, ["add", "incoming.rs"]);
    GIT.run_without_hooks(root, ["commit", "-qm", "main"]);
    let merge = GIT.output(
        root,
        ["-c", "core.hooksPath=/dev/null", "merge", "incoming"],
    );
    assert!(!merge.status.success(), "{merge:?}");
    assert_eq!(
        git_revision(root, "MERGE_HEAD")?,
        git_revision(root, "incoming")?
    );
    fs::write(root.join("incoming.rs"), "resolved\n")?;
    GIT.run_without_hooks(root, ["add", "incoming.rs"]);
    Ok(())
}

#[derive(Clone, Copy)]
enum BashCommit {
    CherryPick,
    Revert,
    Merge,
}

fn assert_bash_commit_kind(commit: BashCommit, hooks: GitHooks) -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    // Observe the clean tree before the setup commit can widen the reservation.
    if matches!(commit, BashCommit::Revert) {
        begin_bash(root, HELD_EDIT_SESSION)?;
    }
    let (arguments, prefix): (&[&str], &str) = match commit {
        BashCommit::CherryPick => {
            prepare_incoming_branch(root)?;
            (&["cherry-pick", "incoming"], "cherry-pick:")
        },
        BashCommit::Revert => {
            commit_fixture_file(root, "incoming.rs")?;
            (&["revert", "--no-edit", "HEAD"], "revert:")
        },
        BashCommit::Merge => {
            prepare_merge_resolution(root)?;
            (&["commit", "-qm", "resolve conflict"], "commit (merge):")
        },
    };
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    let before = read_journal(root);
    assert!(
        !before.iter().any(|event| event["op"] == "widen"),
        "{before:?}"
    );
    let mut command = git_command(BERTH_EXECUTABLE);
    command
        .current_dir(root)
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, HELD_EDIT_SESSION);
    if matches!(hooks, GitHooks::Off) {
        command.args(["-c", "core.hooksPath=/dev/null"]);
    }
    require_success(&command.args(arguments).output()?, prefix)?;
    let reflog = GIT.output(root, ["reflog", "-1", "--format=%gs"]);
    require_success(&reflog, "read the HEAD reflog")?;
    let entry = String::from_utf8(reflog.stdout)?;
    assert!(entry.starts_with(prefix), "{entry}");
    match (commit, hooks) {
        (BashCommit::Merge, GitHooks::On) => assert_single_widen(root, "incoming.rs"),
        (_, GitHooks::Off) => assert_eq!(read_journal(root), before),
        (_, GitHooks::On) => assert_only_merge_observations(root, before.len()),
    }
    require_success(&run_post_tool_use(root, &payload)?, "Bash after commit")?;
    assert_single_widen(root, "incoming.rs");
    Ok(())
}

#[test]
#[ignore = "cherry pick with hooks: same as f828a9c82"]
fn table_bash_known_gap_cherry_pick_with_hooks_widens_once() -> TestResult {
    assert_bash_commit_kind(BashCommit::CherryPick, GitHooks::On)
}

#[test]
#[ignore = "cherry pick without hooks: same as f828a9c82"]
fn table_bash_known_gap_cherry_pick_without_hooks_widens_once() -> TestResult {
    assert_bash_commit_kind(BashCommit::CherryPick, GitHooks::Off)
}

#[test]
#[ignore = "revert with hooks: same as f828a9c82"]
fn table_bash_known_gap_revert_with_hooks_widens_once() -> TestResult {
    assert_bash_commit_kind(BashCommit::Revert, GitHooks::On)
}

#[test]
#[ignore = "revert without hooks: same as f828a9c82"]
fn table_bash_known_gap_revert_without_hooks_widens_once() -> TestResult {
    assert_bash_commit_kind(BashCommit::Revert, GitHooks::Off)
}

#[test]
fn bash_merge_commit_with_hooks_widens_once() -> TestResult {
    assert_bash_commit_kind(BashCommit::Merge, GitHooks::On)
}

#[test]
fn table_merge_commit_without_hooks_widens_once() -> TestResult {
    assert_bash_commit_kind(BashCommit::Merge, GitHooks::Off)
}

fn stage_incoming_tree(root: &Path) -> TestResult<Value> {
    prepare_incoming_branch(root)?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    GIT.run_without_hooks(root, ["read-tree", "-m", "-u", "HEAD", "incoming"]);
    Ok(payload)
}

#[test]
fn bash_known_gap_both_head_reads_before_update_ref_claim_incoming_file() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = stage_incoming_tree(root)?;
    require_success(
        &run_post_tool_use(root, &payload)?,
        "Bash before update-ref",
    )?;
    let events = read_journal(root);
    assert!(
        events.iter().any(|event| event["op"] == "claim"
            && event["scopes"] == serde_json::json!([{"kind":"file","path":"incoming.rs"}])),
        "{events:?}"
    );
    GIT.run_without_hooks(root, ["update-ref", "HEAD", "incoming"]);
    Ok(())
}

#[test]
fn bash_divergent_switch_and_backward_reset_do_not_widen() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    prepare_incoming_branch(root)?;
    commit_fixture_file(root, "local.rs")?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    GIT.run_without_hooks(root, ["switch", "-q", "incoming"]);
    assert_unchanged_bash_ledger(root, &payload)?;
    GIT.run_without_hooks(root, ["reset", "--hard", "HEAD^"]);
    assert_unchanged_bash_ledger(root, &payload)
}

#[test]
fn bash_head_move_widens_only_the_dirty_edit() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    prepare_incoming_branch(root)?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    GIT.run_without_hooks(root, ["merge", "--ff-only", "incoming"]);
    fs::write(root.join("edit.rs"), "local edit\n")?;
    require_success(&run_post_tool_use(root, &payload)?, "Bash edit")?;
    assert_single_widen(root, "edit.rs");
    Ok(())
}

#[test]
#[ignore = "Form C has no HEAD validation or retry"]
fn review_1_head_advances_while_first_touch_waits_for_the_lock() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = stage_incoming_tree(root)?;
    let holder = File::options()
        .read(true)
        .write(true)
        .open(root.join(MUTATION_LOCK_PATH))?;
    let ready = UdpSocket::bind("127.0.0.1:0")?;
    ready.set_read_timeout(Some(SCHEDULING_ALLOWANCE))?;
    // Let the marker sweep and reconciliation finish before blocking the claim.
    let mut call =
        PausedHookCall::spawn_with_signal(root, &payload, "post-tool-use", "claim", Some(&ready))?;
    let mut message = [0; 6];
    let count = ready.recv(&mut message)?;
    assert_eq!(&message[..count], b"pause\n");
    holder.lock()?;
    call.pause_pipe.resume()?;
    ready.recv(&mut message)?;
    assert!(bash_fingerprint(root)?["files"]["incoming.rs"].is_object());
    GIT.run_without_hooks(root, ["update-ref", "HEAD", "incoming"]);
    holder.unlock()?;
    require_success(
        &call.child.wait_with_output()?,
        "first touch after checkout",
    )?;
    assert_no_incoming_claim(root);
    Ok(())
}

fn assert_no_incoming_claim(root: &Path) {
    if root.join(JOURNAL_PATH).exists() {
        let events = read_journal(root);
        assert!(
            !events.iter().any(|event| event["op"] == "claim"
                && event["scopes"] == serde_json::json!([{"kind":"file","path":"incoming.rs"}])),
            "{events:?}"
        );
    }
}

#[test]
fn table_review_2_message_only_amend_after_fast_forward() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    prepare_incoming_branch(root)?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    GIT.run_without_hooks(root, ["merge", "--ff-only", "incoming"]);
    GIT.run_without_hooks(root, ["commit", "--amend", "-qm", "new message"]);
    assert_eq!(
        git_revision(root, "incoming^{tree}")?,
        git_revision(root, "HEAD^{tree}")?
    );
    require_success(&run_post_tool_use(root, &payload)?, "message-only amend")?;
    assert_only_merge_observations(root, 1);
    Ok(())
}

fn assert_only_merge_observations(root: &Path, start: usize) {
    let events = read_journal(root);
    let updates = &events[start..];
    assert!(
        updates
            .iter()
            .all(|event| event["op"] == "holder_merge_extent_observed"),
        "{updates:?}"
    );
}

#[test]
#[ignore = "R1.3: same as f828a9c82"]
fn table_review_3_two_commits_after_target_advances() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    GIT.run_without_hooks(root, ["switch", "-qc", "topic"]);
    let claim = run_berth_with_claude_code_session(
        root,
        &["claim", "file:own.rs", "--target", "main", "--json"],
        HELD_EDIT_SESSION,
    )?;
    require_success(&claim, "claim on topic")?;
    GIT.run_without_hooks(root, ["switch", "-q", "main"]);
    commit_fixture_file(root, "target.rs")?;
    GIT.run_without_hooks(root, ["switch", "-q", "topic"]);
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    commit_fixture_file(root, "first.rs")?;
    commit_fixture_file(root, "second.rs")?;
    require_success(&run_post_tool_use(root, &payload)?, "two commits")?;
    let events = read_journal(root);
    let mut widens = events.iter().filter(|event| event["op"] == "widen");
    let paths =
        serde_json::json!([{"kind":"file","path":"first.rs"},{"kind":"file","path":"second.rs"}]);
    assert_eq!(
        widens.next().map(|event| &event["added_scopes"]),
        Some(&paths)
    );
    assert!(widens.next().is_none());
    Ok(())
}

#[test]
#[ignore = "R1.4: same as f828a9c82"]
fn table_review_4_repeated_head_does_not_hide_caller_commit() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    GIT.run_without_hooks(root, ["switch", "-qc", "topic"]);
    commit_fixture_file(root, "caller.rs")?;
    GIT.run_without_hooks(root, ["switch", "-q", "main"]);
    GIT.run_without_hooks(root, ["merge", "--ff-only", "topic"]);
    require_success(&run_post_tool_use(root, &payload)?, "repeated HEAD")?;
    assert_single_widen(root, "caller.rs");
    Ok(())
}

#[test]
fn table_review_5_unborn_head_becomes_valid_before_first_touch() -> TestResult {
    let repository = UNBORN_REPOSITORY.instantiate();
    let root = repository.path();
    git_configuration::append_git_configuration(
        root,
        "\n[user]\n name = Hook Acceptance Test\n email = hooks@example.invalid\n",
    )?;
    GIT.run_without_hooks(root, ["switch", "-qc", "incoming"]);
    commit_fixture_file(root, "incoming.rs")?;
    GIT.run_without_hooks(root, ["switch", "--orphan", "main"]);
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    GIT.run_without_hooks(root, ["read-tree", "--reset", "-u", "incoming"]);
    // Force Git to run the second status query through the wrapper.
    git_configuration::append_git_configuration(root, "\n[core]\n splitIndex = true\n")?;
    let call =
        PausedHookCall::spawn(root, &payload, "post-tool-use", "unborn")?.wait_until_paused()?;
    assert!(bash_fingerprint(root)?["files"]["incoming.rs"].is_object());
    GIT.run_without_hooks(root, ["update-ref", "HEAD", "incoming"]);
    require_success(&call.continue_and_wait()?, "unborn checkout")?;
    assert_no_incoming_claim(root);
    Ok(())
}

#[test]
#[ignore = "Form C completes the hook before the diff-tree pause"]
fn review_6_retry_preserves_the_caller_commit() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    commit_fixture_file(root, "caller.rs")?;
    let committed = git_revision(root, "HEAD")?;
    let args = [
        "commit-tree",
        "HEAD^{tree}",
        "-p",
        "HEAD",
        "-m",
        "descendant",
    ];
    let descendant = GIT.output(root, args);
    require_success(&descendant, "create descendant")?;
    let tip = String::from_utf8(descendant.stdout)?;
    let call =
        PausedHookCall::spawn(root, &payload, "post-tool-use", "diff-tree")?.wait_until_paused()?;
    assert_eq!(git_revision(root, "HEAD")?, committed);
    GIT.run_without_hooks(root, ["update-ref", "HEAD", tip.trim()]);
    require_success(&call.continue_and_wait()?, "commit before HEAD moves")?;
    assert_single_widen(root, "caller.rs");
    require_success(&run_post_tool_use(root, &payload)?, "next Bash call")?;
    assert_single_widen(root, "caller.rs");
    Ok(())
}

#[test]
fn review_7_foreign_paths_with_a_local_reporting_reservation() -> TestResult {
    assert_clean_bash_move(BashMove::FastForward, BashHolder::Both)?;
    assert_clean_bash_move(BashMove::Pull, BashHolder::Both)?;
    assert_clean_bash_move(BashMove::Rebase, BashHolder::Both)
}

#[test]
fn table_review2_1_import_with_commit_message() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    prepare_incoming_branch(root)?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    run_git(root, &["read-tree", "-m", "-u", "HEAD", "incoming"])?;
    run_git(
        root,
        &["update-ref", "-m", "commit: incoming", "HEAD", "incoming"],
    )?;
    require_success(&run_post_tool_use(root, &payload)?, "import")?;
    assert_only_merge_observations(root, 1);
    Ok(())
}

#[test]
#[ignore = "Form C completes the hook before the diff-tree pause"]
fn review2_2_incoming_descendant_after_foreign_claim() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    run_git(root, &["switch", "-qc", "topic"])?;
    let own = run_berth_with_claude_code_session(
        root,
        &["claim", "file:own.rs", "--target", "main", "--json"],
        HELD_EDIT_SESSION,
    )?;
    require_success(&own, "local reservation")?;
    let foreign = TempDir::new()?;
    let other = foreign.path().join("foreign");
    GIT.add_worktree_without_hooks(root, &other, "foreign", "main");
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("shared.rs"), "caller")?;
    run_git(root, &["add", "shared.rs"])?;
    let output = git_command(BERTH_EXECUTABLE)
        .current_dir(root)
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, HELD_EDIT_SESSION)
        .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
        .args(["commit", "-qm", "caller"])
        .output()?;
    require_success(&output, "managed caller commit")?;
    let id = claimed_reservation_id(&own)?;
    let claim = run_berth_with_session(
        &other,
        &[
            "claim",
            "file:shared.rs",
            "--after",
            &id,
            "--overlap-why",
            "later change",
            "--why",
            "foreign edit",
            "--json",
        ],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "later foreign reservation")?;
    let call =
        PausedHookCall::spawn(root, &payload, "post-tool-use", "diff-tree")?.wait_until_paused()?;
    fs::write(root.join("shared.rs"), "incoming")?;
    run_git(root, &["add", "shared.rs"])?;
    let tree = git_revision(root, "HEAD")?;
    let staged = GIT.output(root, ["write-tree"]);
    let staged = String::from_utf8(staged.stdout)?;
    let tip = GIT.output(
        root,
        ["commit-tree", staged.trim(), "-p", &tree, "-m", "incoming"],
    );
    require_success(&tip, "incoming commit")?;
    let tip = String::from_utf8(tip.stdout)?;
    run_git(root, &["reset", "--hard", tip.trim()])?;
    require_success(&call.continue_and_wait()?, "retry after incoming commit")?;
    let events = read_journal(root);
    assert!(
        !events.iter().any(|event| event["op"] == "incursion"),
        "{events:?}"
    );
    Ok(())
}

#[test]
#[ignore = "R2.3: same as f828a9c82"]
fn table_review2_3_failed_head_does_not_transfer_a_write() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("incoming.rs"), "first writer")?;
    let call = PausedHookCall::spawn(root, &payload, "post-tool-use", "failed-head")?
        .wait_until_paused()?;
    require_success(&call.continue_and_wait()?, "failed HEAD")?;
    assert_no_incoming_claim(root);
    require_success(
        &run_post_tool_use(root, &bash_payload(root, HOLDER_SESSION))?,
        "second reader",
    )?;
    assert_no_incoming_claim(root);
    Ok(())
}

#[test]
#[ignore = "Form C has no HEAD validation or retry"]
fn review2_4_failed_validation_prevents_retry() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    prepare_incoming_branch(root)?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("incoming.rs"), "local")?;
    let ready = UdpSocket::bind("127.0.0.1:0")?;
    let call = PausedHookCall::spawn_with_signal(
        root,
        &payload,
        "post-tool-use",
        "failed-claim",
        Some(&ready),
    )?
    .wait_until_paused()?;
    run_git(root, &["update-ref", "HEAD", "incoming"])?;
    require_success(&call.continue_and_wait()?, "failed validation")?;
    assert_no_incoming_claim(root);
    Ok(())
}

#[test]
#[ignore = "R2.5: same as f828a9c82"]
fn table_review2_5_identical_commits_after_reset() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("caller.rs"), "caller")?;
    GIT.run_without_hooks(root, ["add", "caller.rs"]);
    let commit = || {
        git_command(BERTH_EXECUTABLE)
            .current_dir(root)
            .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
            .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z")
            .args(["-c", "core.hooksPath=/dev/null", "commit", "-qm", "caller"])
            .output()
    };
    require_success(&commit()?, "original commit")?;
    let id = git_revision(root, "HEAD")?;
    GIT.run_without_hooks(root, ["reset", "--soft", "HEAD^"]);
    require_success(&commit()?, "repeated commit")?;
    assert_eq!(git_revision(root, "HEAD")?, id);
    require_success(&run_post_tool_use(root, &payload)?, "duplicate commits")?;
    assert_single_widen(root, "caller.rs");
    Ok(())
}

#[test]
#[ignore = "R2.6: same as f828a9c82"]
fn table_review2_6_message_only_amend_of_caller_commit() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    commit_fixture_file(root, "caller.rs")?;
    GIT.run_without_hooks(root, ["commit", "--amend", "-qm", "new message"]);
    require_success(&run_post_tool_use(root, &payload)?, "caller amend")?;
    assert_single_widen(root, "caller.rs");
    Ok(())
}

fn assert_discarded_baseline(root: &Path) -> TestResult {
    assert!(!support::bash_baseline(root)?.try_exists()?);
    Ok(())
}

fn review_incoming_tip(root: &Path, path: &str) -> TestResult {
    fs::write(root.join(path), "incoming\n")?;
    run_git(root, &["add", path])?;
    let tree = GIT.output(root, ["write-tree"]);
    require_success(&tree, "write incoming tree")?;
    let tree = String::from_utf8(tree.stdout)?;
    let tip = GIT.output(
        root,
        ["commit-tree", tree.trim(), "-p", "HEAD", "-m", "incoming"],
    );
    require_success(&tip, "create incoming tip")?;
    let tip = String::from_utf8(tip.stdout)?;
    run_git(root, &["branch", "incoming", tip.trim()])?;
    run_git(
        root,
        &[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--",
            path,
        ],
    )
}

fn assert_no_reported_incursion(root: &Path, output: &Output) -> TestResult {
    require_success(output, "Bash reader")?;
    let feedback = String::from_utf8_lossy(&output.stdout);
    assert!(!feedback.to_lowercase().contains("incursion"), "{feedback}");
    let events = read_journal(root);
    assert!(
        !events.iter().any(|event| event["op"] == "incursion"),
        "{events:?}"
    );
    Ok(())
}

#[test]
#[ignore = "Form C has no HEAD validation or retry"]
fn review3_1_blocked_incoming_path_after_head_advances() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    run_git(root, &["switch", "-qc", "topic"])?;
    review_incoming_tip(root, "incoming.rs")?;
    let (_worktrees, other) = add_worktree(&repository, "foreign")?;
    let claim = run_berth_with_session(
        &other,
        &["claim", "file:incoming.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "foreign claim")?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    run_git(root, &["read-tree", "-m", "-u", "HEAD", "incoming"])?;
    let lock = File::options()
        .read(true)
        .write(true)
        .open(root.join(MUTATION_LOCK_PATH))?;
    let ready = UdpSocket::bind("127.0.0.1:0")?;
    ready.set_read_timeout(Some(SCHEDULING_ALLOWANCE))?;
    let mut call =
        PausedHookCall::spawn_with_signal(root, &payload, "post-tool-use", "claim", Some(&ready))?;
    let mut message = [0; 6];
    let count = ready.recv(&mut message)?;
    assert_eq!(&message[..count], b"pause\n");
    lock.lock()?;
    call.pause_pipe.resume()?;
    ready.recv(&mut message)?;
    run_git(root, &["symbolic-ref", "HEAD", "refs/heads/incoming"])?;
    assert_eq!(git_revision(root, "HEAD")?, git_revision(root, "incoming")?);
    lock.unlock()?;
    assert_no_reported_incursion(root, &call.child.wait_with_output()?)
}

#[test]
fn table_review3_2_reader_does_not_enter_the_committers_reservation() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let claim = run_berth_with_session(
        root,
        &["claim", "file:held.rs", "--run", FIRST_RUN, "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "first run claim")?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    fs::write(root.join("held.rs"), "owner edit")?;
    run_git(root, &["add", "held.rs"])?;
    let commit = git_command(BERTH_EXECUTABLE)
        .current_dir(root)
        .env("CARGO_BERTH_RUN", FIRST_RUN)
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, HOLDER_SESSION)
        .args(["commit", "-qm", "owner edit"])
        .output()?;
    require_success(&commit, "managed owner commit")?;
    let output = spawn_tool_use_with_run(root, &payload, SECOND_RUN, "post-tool-use")?;
    assert_no_reported_incursion(root, &output)
}

#[test]
#[ignore = "R3.3: same as f828a9c82"]
fn table_review3_3_managed_amend_after_fast_forward() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    run_git(root, &["switch", "-qc", "topic"])?;
    let claim = run_berth_with_claude_code_session(
        root,
        &["claim", "file:own.rs", "--target", "main", "--json"],
        HELD_EDIT_SESSION,
    )?;
    require_success(&claim, "topic claim")?;
    review_incoming_tip(root, "incoming.rs")?;
    begin_bash(root, HELD_EDIT_SESSION)?;
    run_git(root, &["merge", "--ff-only", "incoming"])?;
    let before = read_journal(root).len();
    let amend = git_command(BERTH_EXECUTABLE)
        .current_dir(root)
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, HELD_EDIT_SESSION)
        .args(["commit", "--amend", "-qm", "message only"])
        .output()?;
    require_success(&amend, "managed amend")?;
    assert_eq!(
        git_revision(root, "HEAD^{tree}")?,
        git_revision(root, "incoming^{tree}")?
    );
    let events = read_journal(root);
    assert!(
        !events[before..].iter().any(|event| event["op"] == "widen"),
        "{events:?}"
    );
    Ok(())
}

fn review_reader(root: &Path) -> TestResult {
    let output = run_post_tool_use(root, &bash_payload(root, HOLDER_SESSION))?;
    require_success(&output, "read by another session")?;
    assert_no_incoming_claim(root);
    Ok(())
}

#[test]
#[ignore = "R3.4: same as f828a9c82"]
fn table_review3_4_reader_after_index_lock_skips_the_writer() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(
        root.join(".git/info/attributes"),
        "README.md filter=observe\n",
    )?;
    fs::write(root.join(".git/input"), serde_json::to_vec(&payload)?)?;
    // Git runs the clean filter while it holds the index lock.
    let filter = r#"filter.observe.clean=test -f .git/index.lock && echo write > incoming.rs && "$REVIEW_BERTH" hook post-tool-use < .git/input > .git/answer && cat"#;
    let add = git_command(BERTH_EXECUTABLE)
        .current_dir(root)
        .env("REVIEW_BERTH", BERTH_EXECUTABLE)
        .args([
            "-c",
            filter,
            "-c",
            "filter.observe.required=true",
            "add",
            "--renormalize",
            "README.md",
        ])
        .output()?;
    require_success(&add, "Git holds the index lock")?;
    assert_eq!(fs::read(root.join(".git/answer"))?, [] as [u8; 0]);
    assert_eq!(fs::read(root.join("incoming.rs"))?, b"write\n");
    assert_no_incoming_claim(root);
    review_reader(root)
}

#[test]
#[ignore = "R3.5: same as f828a9c82"]
fn table_review3_5_reader_after_mixed_reset() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    review_incoming_tip(root, "incoming.rs")?;
    run_git(root, &["merge", "--ff-only", "incoming"])?;
    begin_bash(root, HELD_EDIT_SESSION)?;
    let contents = fs::read(root.join("incoming.rs"))?;
    run_git(root, &["reset", "--mixed", "HEAD^"])?;
    assert_eq!(fs::read(root.join("incoming.rs"))?, contents);
    review_reader(root)
}

#[test]
#[ignore = "R3.6: same as f828a9c82"]
fn table_review3_6_reader_between_index_and_ref_publication() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    review_incoming_tip(root, "incoming.rs")?;
    begin_bash(root, HELD_EDIT_SESSION)?;
    run_git(root, &["read-tree", "-m", "-u", "HEAD", "incoming"])?;
    let output = run_post_tool_use(root, &bash_payload(root, HOLDER_SESSION))?;
    run_git(root, &["update-ref", "HEAD", "incoming"])?;
    require_success(&output, "reader before ref publication")?;
    assert_no_incoming_claim(root);
    Ok(())
}

#[test]
#[ignore = "Form C has no HEAD validation or retry"]
fn review3_7_failed_validation_survives_journal_change() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_worktrees, other) = add_worktree(&repository, "foreign")?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("incoming.rs"), "writer")?;
    let ready = UdpSocket::bind("127.0.0.1:0")?;
    let call = PausedHookCall::spawn_with_signal(
        root,
        &payload,
        "post-tool-use",
        "failed-claim",
        Some(&ready),
    )?
    .wait_until_paused()?;
    let claim = run_berth_with_session(
        &other,
        &["claim", "file:other.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "concurrent journal append")?;
    require_success(&call.continue_and_wait()?, "repeated validation")?;
    assert_no_incoming_claim(root);
    assert_discarded_baseline(root)
}

#[test]
#[ignore = "R3.8: same as f828a9c82"]
fn table_review3_8_reader_after_repository_discovery_failure() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("incoming.rs"), "writer")?;
    let head = root.join(".git/HEAD");
    let saved = root.join(".git/HEAD.saved");
    fs::rename(&head, &saved)?;
    let output = run_post_tool_use(root, &payload)?;
    fs::rename(saved, head)?;
    require_success(&output, "missing HEAD")?;
    assert_no_incoming_claim(root);
    review_reader(root)
}

#[test]
#[ignore = "R3.9: same as f828a9c82"]
fn table_review3_9_reflog_without_timestamp_or_zone() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("incoming.rs"), "writer")?;
    let head = git_revision(root, "HEAD")?;
    let mut log = OpenOptions::new()
        .append(true)
        .open(root.join(".git/logs/HEAD"))?;
    writeln!(log, "{head} {head} <>")?;
    require_success(&run_post_tool_use(root, &payload)?, "invalid log")?;
    assert_no_incoming_claim(root);
    Ok(())
}

#[test]
#[ignore = "Form C has no HEAD validation or retry"]
fn review3_10_retry_rejects_a_replacement_baseline() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    review_incoming_tip(root, "other.rs")?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("incoming.rs"), "writer")?;
    let call =
        PausedHookCall::spawn(root, &payload, "post-tool-use", "rev-parse")?.wait_until_paused()?;
    run_git(root, &["merge", "--ff-only", "incoming"])?;
    let log = root.join(".git/logs/HEAD");
    let previous = log.with_extension("previous");
    fs::rename(&log, &previous)?;
    fs::copy(previous, log)?;
    review_reader(root)?;
    assert_discarded_baseline(root)?;
    review_reader(root)?;
    require_success(&call.continue_and_wait()?, "retry with new baseline")?;
    assert_no_incoming_claim(root);
    Ok(())
}

#[test]
fn table_review3_11_ledger_read_failure_keeps_the_baseline() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("incoming.rs"), "writer")?;
    assert_baseline_after_journal_failure(root, &payload)?;
    // The first successful call after the failure uses the original drift comparison.
    require_success(&run_post_tool_use(root, &payload)?, "writer retry")?;
    assert_single_widen(root, "incoming.rs");
    assert_bash_read(root, root)
}

#[test]
fn table_review3_8_reader_after_inaccessible_fingerprint() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("incoming.rs"), "writer")?;
    let path = support::bash_baseline(root)?;
    let original = path.metadata()?.permissions();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
    assert_eq!(
        fs::read(&path).err().map(|error| error.kind()),
        Some(std::io::ErrorKind::PermissionDenied)
    );
    let output = run_post_tool_use(root, &payload)?;
    if path.exists() {
        fs::set_permissions(path, original)?;
    }
    require_success(&output, "inaccessible fingerprint")?;
    let before = read_journal(root);
    review_reader(root)?;
    let events = read_journal(root);
    assert!(
        !events[before.len()..].iter().any(|event| {
            event["op"] == "widen" || event["op"] == "claim" || event["op"] == "incursion"
        }),
        "{events:?}"
    );
    Ok(())
}

fn managed_move(arguments: &[&str], divergent: bool) -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    prepare_incoming_branch(root)?;
    run_git(root, &["switch", "-qc", "topic"])?;
    if divergent {
        commit_fixture_file(root, "local.rs")?;
    }
    let claim = run_berth_with_claude_code_session(
        root,
        &["claim", "file:own.rs", "--target", "main", "--json"],
        HELD_EDIT_SESSION,
    )?;
    require_success(&claim, "topic claim")?;
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    let before = read_journal(root).len();
    let head = git_revision(root, "HEAD")?;
    run_git(root, arguments)?;
    assert_ne!(head, git_revision(root, "HEAD")?);
    let events = read_journal(root);
    let updates = &events[before..];
    assert!(
        updates.iter().all(|event| {
            event["op"] == "holder_merge_extent_observed" || event["op"] == "resnapshot"
        }),
        "{updates:?}"
    );
    assert_unchanged_bash_ledger(root, &payload)
}

#[test]
fn table_managed_move_pull() -> TestResult {
    managed_move(&["pull", "--ff-only", ".", "incoming"], false)
}

#[test]
fn table_managed_move_rebase() -> TestResult { managed_move(&["rebase", "incoming"], true) }

#[test]
fn table_managed_move_switch() -> TestResult { managed_move(&["switch", "-q", "incoming"], true) }

#[test]
fn table_managed_move_reset() -> TestResult { managed_move(&["reset", "--hard", "HEAD^"], true) }

#[test]
fn table_managed_move_merge() -> TestResult {
    managed_move(&["merge", "--no-edit", "incoming"], true)
}

#[test]
fn table_managed_move_external_fast_forward() -> TestResult {
    managed_move(&["merge", "--ff-only", "incoming"], false)
}

#[test]
fn xrev_1_reader_after_direct_drift_does_not_enter_the_writers_reservation() -> TestResult {
    assert_reader_after_drift(false)
}

#[test]
fn xrev2_1_reader_after_second_edit_does_not_enter_the_writers_reservation() -> TestResult {
    assert_reader_after_drift(true)
}

fn assert_reader_after_drift(second_edit: bool) -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let claim = run_berth_with_session(
        root,
        &["claim", "file:x.rs", "--run", FIRST_RUN, "--json"],
        HOLDER_SESSION,
    )?;
    let id = claimed_reservation_id(&claim)?;
    begin_bash(root, HOLDER_SESSION)?;
    fs::write(root.join("x.rs"), "owner write")?;
    let drift = run_berth_with_session(
        root,
        &["drift", "--reservation", &id, "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&drift, "direct drift")?;
    if second_edit {
        fs::write(root.join("x.rs"), "owner edits the dirty file again")?;
    }
    let reader = bash_payload(root, WIDENING_SESSION);
    let output = spawn_tool_use_with_run(root, &reader, SECOND_RUN, "post-tool-use")?;
    assert_no_reported_incursion(root, &output)
}

#[test]
fn xrev_2_first_bash_write_creates_one_claim() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    fs::write(root.join("first.rs"), "first write")?;
    let payload = bash_payload(root, WIDENING_SESSION);
    require_success(&run_post_tool_use(root, &payload)?, "first write")?;
    assert!(bash_fingerprint(root)?["files"]["first.rs"].is_object());
    let events = read_journal(root);
    let claims = events
        .iter()
        .filter(|event| event["op"] == "claim")
        .collect::<Vec<_>>();
    assert_eq!(claims.len(), 1, "{events:?}");
    assert_eq!(
        claims[0]["scopes"],
        serde_json::json!([{"kind":"file","path":"first.rs"}])
    );
    assert_bash_read(root, root)
}

#[test]
fn xrev_3_restore_of_a_foreign_file_reports_an_incursion() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_worktrees, other) = add_worktree(&repository, "foreign")?;
    fs::write(other.join("README.md"), "foreign work")?;
    let holder = run_berth_with_session(
        &other,
        &["claim", "file:README.md", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&holder, "foreign claim")?;
    let local = run_berth_with_session(
        root,
        &["claim", "file:local.rs", "--json"],
        WIDENING_SESSION,
    )?;
    require_success(&local, "local claim")?;
    fs::write(root.join("README.md"), "existing edit")?;
    existing_dirty_paths(root, &["README.md"], &[])?;
    let payload = begin_bash(root, WIDENING_SESSION)?;
    assert!(bash_fingerprint(root)?["files"]["README.md"].is_object());
    let before = read_journal(root);
    assert!(!before.iter().any(|event| event["op"] == "incursion"));
    let start = before.len();
    run_git(root, &["restore", "--worktree", "README.md"])?;
    let output = run_post_tool_use(root, &payload)?;
    require_success(&output, "restore")?;
    let events = read_journal(root);
    assert!(
        events[start..]
            .iter()
            .any(|event| event["op"] == "incursion"
                && event["blocked_paths"][0]["path"] == "README.md"),
        "{output:?} {:?}",
        &events[start..]
    );
    Ok(())
}

#[test]
fn xrev_4_unreadable_file_does_not_hide_a_readable_write() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("ok.rs"), "readable")?;
    let path = root.join("unreadable.rs");
    fs::write(&path, "unreadable")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
    assert_eq!(
        fs::read(&path).err().map(|error| error.kind()),
        Some(std::io::ErrorKind::PermissionDenied)
    );
    require_success(&run_post_tool_use(root, &payload)?, "two writes")?;
    let events = read_journal(root);
    assert!(
        events.iter().any(|event| event["op"] == "widen"
            && event["added_scopes"]
                .as_array()
                .is_some_and(|scopes| scopes.iter().any(|scope| scope["path"] == "ok.rs"))),
        "{events:?}"
    );
    Ok(())
}

fn post_commit_observation(root: &Path, run: &str) -> TestResult<Output> {
    Ok(berth_command(BERTH_EXECUTABLE)
        .current_dir(root)
        .env("CARGO_BERTH_POST_COMMIT", "1")
        .env("CARGO_BERTH_RUN", run)
        .env_remove(SESSION_ENVIRONMENT)
        .args(["drift", "--full", "--json"])
        .output()?)
}

fn claim_seed(root: &Path) -> TestResult<String> {
    let claim = run_berth_with_session(
        root,
        &["claim", "file:seed.rs", "--run", FIRST_RUN, "--json"],
        HOLDER_SESSION,
    )?;
    claimed_reservation_id(&claim)
}

#[test]
fn xrev2_2_refused_post_commit_preserves_the_writers_edit() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    claim_seed(root)?;
    let payload = begin_bash(root, HOLDER_SESSION)?;
    fs::write(root.join("new.rs"), "owner write")?;
    let refused = post_commit_observation(root, SECOND_RUN)?;
    assert_eq!(
        json_output(&refused)?["payload"]["data"]["scope_acquisition"]["status"],
        "refused_to_second_run"
    );
    require_success(&run_post_tool_use(root, &payload)?, "owner observation")?;
    assert_single_widen(root, "new.rs");
    Ok(())
}

#[test]
fn xrev2_3_pre_epoch_timestamp_preserves_both_writes() -> TestResult {
    let repository = HELD_EDIT_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HELD_EDIT_SESSION)?;
    fs::write(root.join("ok.rs"), "ordinary")?;
    let old = File::create(root.join("old.rs"))?;
    old.set_modified(std::time::UNIX_EPOCH - Duration::from_secs(1))?;
    assert!(old.metadata()?.modified()? < std::time::UNIX_EPOCH);
    require_success(&run_post_tool_use(root, &payload)?, "two writes")?;
    let events = read_journal(root);
    assert!(events.iter().any(|event| event["op"] == "widen" &&
        event["added_scopes"] == serde_json::json!([{"kind":"file","path":"ok.rs"},{"kind":"file","path":"old.rs"}])), "{events:?}");
    Ok(())
}

fn assert_first_bash_claim(root: &Path, ledger_root: &Path) -> TestResult {
    let start = read_journal(ledger_root).len();
    fs::write(root.join("new.rs"), "independent write")?;
    let payload = bash_payload(root, WIDENING_SESSION);
    require_success(&run_post_tool_use(root, &payload)?, "first Bash write")?;
    let events = read_journal(ledger_root);
    assert!(
        events[start..].iter().any(|event| event["op"] == "claim"
            && event["scopes"] == serde_json::json!([{"kind":"file","path":"new.rs"}])),
        "{:?}",
        &events[start..]
    );
    Ok(())
}

#[test]
fn xrev2_4_release_ends_the_check_exclusion() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    begin_bash(root, HOLDER_SESSION)?;
    let check = run_berth_with_session(root, &["check", "new.rs", "--json"], HOLDER_SESSION)?;
    require_success(&check, "check without a write")?;
    let events = read_journal(root);
    let claim = events
        .iter()
        .find(|event| event["op"] == "claim")
        .ok_or_else(|| failure("missing first claim"))?;
    let id = required_string(claim, "/reservation_id", "first claim")?;
    let release = run_berth_with_session(root, &["release", id, "--json"], HOLDER_SESSION)?;
    fixtures::assert_integrated(&release);
    assert_first_bash_claim(root, root)
}

fn assert_first_bash_widen(root: &Path) -> TestResult {
    fs::write(root.join("new.rs"), "first write")?;
    let payload = bash_payload(root, HOLDER_SESSION);
    require_success(&run_post_tool_use(root, &payload)?, "first Bash write")?;
    assert_single_widen(root, "new.rs");
    Ok(())
}

#[test]
fn baseline_existing_repository_after_upgrade() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    require_success(&run_berth(root, &["init", "--json"])?, "existing ledger")?;
    assert!(!support::bash_baseline(root)?.exists());
    assert_first_bash_claim(root, root)
}

const OLD_BASELINE: &str = ".git/cargo-berth-bash.json";

/// Give the content record of `a.rs` to the file of an older program, then rewrite `a.rs`.
/// Return whether that file is still there after the hook found the rewrite.
fn old_baseline_after_a_rewrite(
    replace_current: impl FnOnce(&Path, &Path) -> TestResult,
) -> TestResult<bool> {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    let current = support::bash_baseline(root)?;
    let old = root.join(OLD_BASELINE);
    assert!(bash_fingerprint(root)?["files"]["a.rs"].is_object());
    fs::rename(&current, &old)?;
    fs::write(root.join("a.rs"), "second shell write")?;
    replace_current(root, &current)?;
    assert_second_shell_claim(root, &payload)?;
    Ok(old.try_exists()?)
}

#[test]
fn bash_migrates_the_old_baseline_before_a_rewrite() -> TestResult {
    assert!(!old_baseline_after_a_rewrite(|_, _| Ok(()))?);
    Ok(())
}

#[test]
fn bash_prefers_the_baseline_that_an_older_program_wrote_later() -> TestResult {
    // The current baseline already has the second contents, so only the old one shows a change.
    let kept = old_baseline_after_a_rewrite(|root, current| {
        let hash = git_command(BERTH_EXECUTABLE)
            .args(["hash-object", "a.rs"])
            .current_dir(root)
            .output()?;
        require_success(&hash, "git hash-object")?;
        let mut saved: Value = from_slice(&fs::read(root.join(OLD_BASELINE))?)?;
        saved["files"]["a.rs"]["Present"]["blob"] = json!(String::from_utf8(hash.stdout)?.trim());
        fs::write(current, saved.to_string())?;
        Ok(())
    })?;
    assert!(!kept);
    Ok(())
}

#[test]
fn bash_uses_the_old_baseline_after_a_failed_move() -> TestResult {
    // A folder at the new path makes the rename fail.
    let kept = old_baseline_after_a_rewrite(|_, current| Ok(fs::create_dir(current)?))?;
    assert!(kept);
    Ok(())
}

#[test]
fn bash_preserves_files_when_identity_recovery_fails() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HOLDER_SESSION)?;
    let baseline = support::bash_baseline(root)?;
    let saved = fs::read(&baseline)?;
    let old = root.join(".git/cargo-berth-bash.json");
    let record = baseline.with_file_name("identity.json");
    let identity = root.join(".git/cargo-berth-worktree-id");
    fs::write(&old, &saved)?;
    fs::write(&record, "{")?;
    fs::remove_file(&identity)?;
    let output = run_post_tool_use(root, &payload)?;
    assert_foreign_files_unavailable(&output)?;
    assert!(!identity.try_exists()?);
    assert_eq!(fs::read(record)?, b"{");
    assert_eq!(fs::read(old)?, saved);
    assert_eq!(fs::read(baseline)?, saved);
    Ok(())
}

#[test]
fn a_linked_checkout_without_commondir_keeps_its_saved_identity() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_parent, lane) = add_worktree(&repository, "lane")?;
    let board = || run_berth(&lane, &["board", "--json"]);
    require_success(&board()?, "save the linked identity")?;
    let git = repository.path().join(".git");
    let admin = git.join("worktrees/lane");
    let identity = admin.join("cargo-berth-worktree-id");
    let record = git.join("cargo-berth/worktrees/lane/identity.json");
    let original = fs::read(&identity)?;
    let saved = fs::read(&record)?;
    let mark = admin.join("commondir");
    let backup = admin.join("commondir.saved");
    fs::rename(&mark, &backup)?;
    fs::remove_file(&identity)?;

    let hook = run_post_tool_use(&lane, &bash_payload(&lane, HOLDER_SESSION))?;
    hook_feedback(&hook, HookResponseEvent::PostToolUse, "missing commondir")?;
    assert_foreign_files_unavailable(&hook)?;
    assert!(!identity.try_exists()?);
    assert_eq!(fs::read(&record)?, saved);
    let failed = board()?;
    assert!(!failed.status.success());
    assert_eq!(json_output(&failed)?["status"], "ledger_unreadable");
    assert!(!identity.try_exists()?);
    assert_eq!(fs::read(&record)?, saved);

    fs::rename(backup, mark)?;
    require_success(&board()?, "restore the linked identity")?;
    assert_eq!(fs::read(identity)?, original);
    Ok(())
}

#[test]
fn bash_ignores_the_previous_checkout_with_the_same_name() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_parent, lane) = add_worktree(&repository, "lane")?;
    assert_first_bash_claim(&lane, root)?;
    let claims = journal_events(root, "claim");
    let id = required_string(&claims[0], "/reservation_id", "first claim")?;
    let args = ["release", id, "--keep-work", "--why", "replace lane"];
    let release = run_berth_with_session(&lane, &args, WIDENING_SESSION)?;
    require_success(&release, "release the first write")?;
    let path = lane.to_str().ok_or_else(|| failure("invalid path"))?;
    run_git(root, &["worktree", "remove", "--force", path])?;
    add_named_worktree(&repository, "replacement", &lane)?;
    // An older program can give the new checkout an identity before any repair.
    fs::write(
        root.join(".git/worktrees/lane/cargo-berth-worktree-id"),
        format!("{}\n", Uuid::now_v7()),
    )?;
    assert_first_bash_claim(&lane, root)
}

#[test]
fn baseline_new_linked_worktree() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let (_worktrees, other) = add_worktree(&repository, "new-link")?;
    assert_first_bash_claim(&other, repository.path())
}

#[test]
fn baseline_linked_worktree_present_at_init() -> TestResult {
    let repository = GIT_REPOSITORY.instantiate();
    let root = repository.path();
    let (_worktrees, other) = add_worktree_without_configuration(&repository, "existing-link")?;
    require_success(&run_berth(root, &["init", "--json"])?, "initialize ledger")?;
    hook_repository::copy_configuration(root, &other)?;
    assert_first_bash_claim(&other, root)
}

#[test]
fn baseline_first_write_after_explicit_claim() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    claim_seed(root)?;
    assert_first_bash_widen(root)
}

#[test]
fn baseline_first_write_after_direct_drift() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let id = claim_seed(root)?;
    let drift = run_berth_with_session(
        root,
        &["drift", "--reservation", &id, "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&drift, "direct drift")?;
    assert_first_bash_widen(root)
}

#[test]
fn baseline_first_write_after_post_commit_drift() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    claim_seed(root)?;
    require_success(
        &post_commit_observation(root, FIRST_RUN)?,
        "post-commit drift",
    )?;
    assert_first_bash_widen(root)
}

#[test]
fn baseline_deleted_after_observation() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    begin_bash(root, HOLDER_SESSION)?;
    fs::remove_file(support::bash_baseline(root)?)?;
    assert_first_bash_claim(root, root)
}

#[test]
fn baseline_truncated_json() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    write_truncated_baseline(root)?;
    assert_first_bash_claim(root, root)?;
    assert!(bash_fingerprint(root)?["files"]["new.rs"].is_object());
    Ok(())
}

/// Stage `bad-\xff`. The Git index accepts path bytes that macOS rejects on disk.
#[cfg(unix)]
fn stage_path_without_utf8_name(root: &Path) -> TestResult {
    let blob = git_revision(root, "HEAD:README.md")?;
    let path = std::ffi::OsStr::from_bytes(b"bad-\xff");
    let staged = git_command(BERTH_EXECUTABLE)
        .current_dir(root)
        .args([
            "-c",
            "core.precomposeunicode=false",
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            &blob,
        ])
        .arg(path)
        .output()?;
    require_success(&staged, "stage a path with invalid UTF-8")?;
    let index = GIT.output(root, ["ls-files", "-z"]);
    require_success(&index, "read the index paths")?;
    assert!(
        index
            .stdout
            .split(|byte| *byte == 0)
            .any(|entry| entry == path.as_bytes())
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn baseline_unrepresentable_path_at_init() -> TestResult {
    let repository = GIT_REPOSITORY.instantiate();
    let root = repository.path();
    stage_path_without_utf8_name(root)?;
    require_success(&run_berth(root, &["init", "--json"])?, "initialize ledger")?;
    let output = run_post_tool_use(root, &bash_payload(root, "index-reader"))?;
    assert_foreign_files_unavailable(&output)?;
    run_git(root, &["read-tree", "HEAD"])?;
    assert!(!support::bash_baseline(root)?.exists());
    assert_first_bash_claim(root, root)
}

#[test]
fn baseline_creation_fails() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    fs::create_dir_all(support::bash_baseline(root)?)?;
    assert_first_bash_claim(root, root)
}

#[test]
fn baseline_lock_is_busy() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    begin_bash(root, HOLDER_SESSION)?;
    let file = File::open(support::bash_baseline(root)?)?;
    file.lock()?;
    assert_first_bash_claim(root, root)
}

#[test]
fn baseline_reconciliation_fails_before_write() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, HOLDER_SESSION)?;
    assert_baseline_after_journal_failure(root, &payload)?;
    assert_first_bash_claim(root, root)
}

fn assert_baseline_after_journal_failure(root: &Path, payload: &Value) -> TestResult {
    let baseline = bash_fingerprint(root)?;
    let journal = root.join(JOURNAL_PATH);
    let original = fs::read(&journal)?;
    OpenOptions::new()
        .append(true)
        .open(&journal)?
        .write_all(CORRUPT_JOURNAL_RECORD)?;
    let failure = run_post_tool_use(root, payload);
    fs::write(journal, original)?;
    let output = failure?;
    require_success(&output, "unreadable journal")?;
    let feedback = hook_feedback(
        &output,
        HookResponseEvent::PostToolUse,
        "unreadable journal",
    )?;
    assert!(
        feedback
            .additional_context
            .contains("cargo-berth drift failed. journal replay failed:"),
        "{feedback:?}"
    );
    assert_eq!(bash_fingerprint(root)?, baseline);
    Ok(())
}

#[test]
fn baseline_file_inaccessible() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    begin_bash(root, HOLDER_SESSION)?;
    let path = support::bash_baseline(root)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
    assert_eq!(
        fs::read(&path).err().map(|err| err.kind()),
        Some(std::io::ErrorKind::PermissionDenied)
    );
    assert_first_bash_claim(root, root)
}

#[test]
fn xrev3_1() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let config = root.join(CONFIGURATION_PATH);
    let original = fs::read(&config)?;
    fs::write(&config, "maximum_reservations = 0\n")?;
    let payload = begin_bash(root, HOLDER_SESSION)?;
    let before = bash_fingerprint(root)?;
    assert_eq!(before["files"][CONFIGURATION_PATH], "Unknown");
    fs::write(root.join("new.rs"), "pending write")?;
    let refused = run_post_tool_use(root, &payload)?;
    require_success(&refused, "hook at capacity")?;
    assert!(
        !read_journal(root)
            .iter()
            .any(|event| event["op"] == "claim")
    );
    assert_eq!(bash_fingerprint(root)?, before);
    fs::write(config, original)?;
    let retry = run_post_tool_use(root, &payload)?;
    require_success(&retry, "retry after capacity returns")?;
    let events = read_journal(root);
    assert!(
        events.iter().any(|event| event["op"] == "claim"
            && event["scopes"] == serde_json::json!([{"kind":"file","path":"new.rs"}])),
        "{retry:?} {events:?}"
    );
    Ok(())
}

fn assert_second_run_incursion(root: &Path, path: &str) -> TestResult {
    let payload = bash_payload(root, WIDENING_SESSION);
    let output = spawn_tool_use_with_run(root, &payload, SECOND_RUN, "post-tool-use")?;
    require_success(&output, "second writer")?;
    let message = String::from_utf8_lossy(&output.stdout);
    assert!(
        message.contains("POST-WRITE INCURSION")
            && message.contains(&format!("changed paths {path} inside foreign reservations")),
        "{output:?}"
    );
    assert_stop_causes(&output, &["incursion", "scope_acquisition_refused"])
}

#[test]
fn xrev3_2() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let claim = run_berth_with_session(
        root,
        &["claim", "file:x.rs", "--run", FIRST_RUN, "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "first writer claims x.rs")?;
    begin_bash(root, HOLDER_SESSION)?;
    let check = run_berth_with_session(root, &["check", "x.rs", "--json"], HOLDER_SESSION)?;
    require_success(&check, "first writer checks x.rs")?;
    fs::write(root.join("x.rs"), "second writer")?;
    assert_second_run_incursion(root, "x.rs")
}

fn observe_untracked_x(root: &Path) -> TestResult {
    let claim = run_berth_with_session(
        root,
        &["claim", "file:x", "--run", FIRST_RUN, "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "first writer claims x")?;
    begin_bash(root, HOLDER_SESSION)?;
    assert!(bash_fingerprint(root)?["files"]["x"].is_object());
    Ok(())
}

#[test]
fn xrev3_3() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let path = root.join("x");
    symlink("target", &path)?;
    observe_untracked_x(root)?;
    fs::remove_file(&path)?;
    fs::write(&path, "target")?;
    run_git(root, &["add", "x"])?;
    assert_second_run_incursion(root, "x")
}

#[test]
fn xrev3_4() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let path = root.join("x");
    fs::write(&path, "before")?;
    observe_untracked_x(root)?;
    let mut file = OpenOptions::new().write(true).open(&path)?;
    let modified = file.metadata()?.modified()?;
    file.write_all(b"after!")?;
    file.set_modified(modified)?;
    assert_eq!(file.metadata()?.modified()?, modified);
    run_git(root, &["add", "x"])?;
    assert_second_run_incursion(root, "x")
}

#[test]
fn first_clean_bash_call_saves_a_baseline_with_or_without_a_reservation() -> TestResult {
    for held in [false, true] {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let root = repository.path();
        if held {
            claim_seed(root)?;
        }
        assert!(!support::bash_baseline(root)?.exists());
        let before = read_journal(root);
        let output = run_post_tool_use(root, &bash_payload(root, HOLDER_SESSION))?;
        require_success(&output, "first clean Bash call")?;
        assert_quiet_post_tool_use(&output)?;
        assert_only_merge_observations(root, before.len());
        assert_eq!(bash_fingerprint(root)?["files"], serde_json::json!({}));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum BashWriteHistory {
    FirstWrite,
    TrackedKeepWork,
    KeepWork,
    Abandon,
    OpenRelease,
    EditBeforeRelease,
}

fn prepare_bash_write(history: BashWriteHistory) -> TestResult<(CommitFixture, Value)> {
    let fixture = CommitFixture::new()?;
    let root = fixture.repository.path();
    if matches!(history, BashWriteHistory::TrackedKeepWork) {
        commit_fixture_file(root, "a.rs")?;
    }
    let payload = begin_bash(root, WIDENING_SESSION)?;
    if matches!(history, BashWriteHistory::FirstWrite) {
        // A clean call can leave drift without a fingerprint. Give both writers a cheap comparison.
        let seed = claim_path(root, "seed.rs", WIDENING_SESSION)?;
        fixtures::assert_integrated(&run_berth_with_session(
            root,
            &["release", &seed, "--json"],
            WIDENING_SESSION,
        )?);
        existing_dirty_paths(root, &[], &[])?;
        return Ok((fixture, payload));
    }

    fs::write(root.join("a.rs"), "first shell write")?;
    require_success(&run_post_tool_use(root, &payload)?, "first shell write")?;
    let claims = journal_events(root, "claim");
    assert_eq!(claims.len(), 1, "{claims:?}");
    assert_eq!(claims[0]["scopes"][0]["path"], "a.rs");
    let id = required_string(&claims[0], "/reservation_id", "first claim")?;
    if matches!(history, BashWriteHistory::EditBeforeRelease) {
        let edit = edit_payload(root, "a.rs", Some(WIDENING_SESSION));
        let output = run_pre_tool_use(root, &edit)?;
        require_success(&output, "edit a.rs")?;
        assert!(output.stdout.is_empty(), "{output:?}");
        fs::write(root.join("a.rs"), "Edit tool write")?;
    }
    if matches!(history, BashWriteHistory::OpenRelease) {
        assert_reservation_open(&run_berth_with_session(
            root,
            &["release", id, "--json"],
            WIDENING_SESSION,
        )?);
    } else {
        let flag = if matches!(history, BashWriteHistory::Abandon) {
            "--abandon"
        } else {
            "--keep-work"
        };
        let release = run_berth_with_session(
            root,
            &["release", id, flag, "--why", "test", "--json"],
            WIDENING_SESSION,
        )?;
        require_success(&release, "release a.rs")?;
    }
    Ok((fixture, payload))
}

#[test]
fn a_shell_edit_after_a_release_claims_a_file_that_was_already_changed() -> TestResult {
    for history in [
        BashWriteHistory::KeepWork,
        BashWriteHistory::Abandon,
        BashWriteHistory::TrackedKeepWork,
    ] {
        let (fixture, payload) = prepare_bash_write(history)?;
        let root = fixture.repository.path();
        fs::write(root.join("a.rs"), "second shell write")?;
        assert_second_shell_claim(root, &payload)?;
    }
    Ok(())
}

#[test]
fn a_first_touch_without_an_incursion_omits_the_holder_report_after_a_release() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::Abandon)?;
    let root = fixture.repository.path();
    assert!(root.join("a.rs").is_file());
    fs::write(root.join("b.rs"), "new shell write")?;
    let output = run_post_tool_use(root, &payload)?;
    require_success(&output, "claim b.rs after the release of a.rs")?;
    assert_only_new_claim(root, 1, "b.rs");
    assert_foreign_files(&output, &[])?;
    // No incursion supplies a later snapshot. The reader must ask the board about a.rs.
    assert_holder_report_absent(&output)?;
    Ok(())
}

#[test]
fn bash_widens_the_active_claim_once_after_a_rewrite() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    let active = claim_path(root, "b.rs", WIDENING_SESSION)?;
    fs::write(root.join("a.rs"), "second shell write")?;
    let output = run_post_tool_use(root, &payload)?;
    require_success(&output, "rewrite beside b.rs")?;
    assert_no_file_holders(&output)?;
    assert_single_widen(root, "a.rs");
    assert_eq!(journal_events(root, "widen")[0]["reservation_id"], active);
    let before = read_journal(root);
    assert_unchanged_bash_ledger(root, &payload)?;
    assert_eq!(read_journal(root), before);
    Ok(())
}

#[test]
fn bash_skips_a_restored_rewrite_beside_an_active_claim() -> TestResult {
    for (held, full) in [(false, false), (true, false), (false, true)] {
        let fixture = CommitFixture::new()?;
        let root = fixture.repository.path();
        if held {
            dirty_source(&fixture.other, "README.md")?;
            claim_path(&fixture.other, "README.md", HOLDER_SESSION)?;
        }
        claim_path(root, "b.rs", WIDENING_SESSION)?;
        fs::write(root.join("README.md"), "first shell write")?;
        let fingerprint = existing_dirty_paths(root, &["README.md"], &[])?;
        let payload = begin_bash(root, WIDENING_SESSION)?;
        if full {
            fs::remove_file(fingerprint)?;
        }
        let start = read_journal(root).len();
        fs::write(root.join("README.md"), "second shell write")?;
        let output = remove_and_change_after_status(
            root,
            &payload,
            RemovalTime::BeforeSecondStatus,
            HookRun::Unspecified,
            || {
                GIT.run_without_hooks(root, ["restore", "README.md"]);
                Ok(())
            },
        )?;
        assert_quiet_post_tool_use(&output)?;
        assert_only_merge_observations(root, start);
        assert!(bash_fingerprint(root)?["files"].get("README.md").is_none());
    }
    Ok(())
}

#[test]
fn bash_removes_a_restored_held_file_beside_a_rewrite() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    let active = claim_path(root, "b.rs", WIDENING_SESSION)?;
    fs::write(root.join("README.md"), "temporary edit")?;
    require_success(&run_post_tool_use(root, &payload)?, "add README.md")?;
    assert_single_widen(root, "README.md");
    GIT.run_without_hooks(root, ["restore", "README.md"]);
    fs::write(root.join("a.rs"), "second shell write")?;
    require_success(&run_post_tool_use(root, &payload)?, "restore and rewrite")?;
    let removed = journal_events(root, "narrow");
    assert_eq!(removed.len(), 1, "{removed:?}");
    assert_eq!(removed[0]["reservation_id"], active);
    assert_eq!(removed[0]["removed_scopes"][0]["path"], "README.md");
    assert_eq!(
        journal_events(root, "widen")[1]["added_scopes"][0]["path"],
        "a.rs"
    );
    Ok(())
}

#[test]
fn bash_widens_once_after_a_rewrite_and_direct_drift() -> TestResult {
    for selected in [false, true] {
        let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
        let root = fixture.repository.path();
        let active = claim_path(root, "b.rs", WIDENING_SESSION)?;
        fs::write(root.join("a.rs"), "second shell write")?;
        let mut args = vec!["drift", "--json"];
        if selected {
            args.extend(["--reservation", active.as_str()]);
        }
        let drift = run_berth_with_session(root, &args, WIDENING_SESSION)?;
        require_success(&drift, "direct drift after rewrite")?;
        assert_eq!(
            json_output(&drift)?["payload"]["data"]["comparison"],
            "cheap_delta"
        );
        assert_eq!(operation_count(root, "widen"), 0);
        require_success(&run_post_tool_use(root, &payload)?, "Bash after drift")?;
        assert_single_widen(root, "a.rs");
        assert_eq!(journal_events(root, "widen")[0]["reservation_id"], active);
        assert_unchanged_bash_ledger(root, &payload)?;
    }
    Ok(())
}

#[test]
fn bash_retries_a_rewrite_without_a_quiet_note_after_a_busy_baseline_lock() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    for note in quiet_notes(root)? {
        fs::remove_file(note)?;
    }
    fs::write(root.join("a.rs"), "second shell write")?;
    let baseline = File::open(support::bash_baseline(root)?)?;
    baseline.try_lock()?;
    let output = run_post_tool_use(root, &payload)?;
    assert_quiet_post_tool_use(&output)?;
    assert_foreign_files(&output, &[])?;
    assert_eq!(quiet_notes(root)?, [] as [PathBuf; 0]);
    drop(baseline);
    assert_second_shell_claim(root, &payload)
}

#[test]
fn bash_reports_a_rewrite_once_between_two_active_claims() -> TestResult {
    let (fixture, _) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    claim_path(root, "b.rs", "phase-15")?;
    claim_path(root, "c.rs", "phase-16")?;
    let payload = bash_payload(root, "unmapped-director");
    let start = read_journal(root).len();
    fs::write(root.join("a.rs"), "second shell write")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_stop_causes(&output, &["attribution_required"])?;
    assert_only_merge_observations(root, start);
    assert_unchanged_bash_ledger(root, &payload)
}

#[test]
fn bash_skips_open_and_edit_marked_rewrites_beside_an_active_claim() -> TestResult {
    for history in [
        BashWriteHistory::OpenRelease,
        BashWriteHistory::EditBeforeRelease,
    ] {
        let (fixture, payload) = prepare_bash_write(history)?;
        let root = fixture.repository.path();
        claim_path(root, "b.rs", "another-phase")?;
        fs::write(root.join("a.rs"), "second shell write")?;
        assert_unchanged_bash_ledger(root, &payload)?;
    }
    Ok(())
}

#[test]
fn bash_keeps_a_locked_baseline_after_a_journal_failure() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    fs::write(root.join("a.rs"), "second shell write")?;
    let path = support::bash_baseline(root)?;
    let before = fs::read(&path)?;
    let baseline = File::open(&path)?;
    baseline.try_lock()?;
    assert_baseline_after_journal_failure(root, &payload)?;
    assert_eq!(fs::read(path)?, before);
    drop(baseline);
    assert_second_shell_claim(root, &payload)
}

#[test]
fn bash_reports_a_held_rewrite_once_beside_an_active_claim() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    // The merge extent of the claim on `b.rs` protects `a.rs`, so the holder claims first.
    let holder = claim_path(&fixture.other, "a.rs", HOLDER_SESSION)?;
    let active = claim_path(root, "b.rs", WIDENING_SESSION)?;
    dirty_source(&fixture.other, "a.rs")?;
    fs::write(root.join("a.rs"), "second shell write")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_stop_causes(&output, &["scope_overlap"])?;
    assert_foreign_files(&output, &["a.rs"])?;
    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "held rewrite")?;
    assert!(
        feedback.additional_context.contains(&format!(
            "reservation {active} could not widen to a.rs because {holder} now holds the path."
        )),
        "{feedback:?}"
    );
    assert_unchanged_bash_ledger(root, &payload)
}

#[test]
fn bash_retries_a_rewrite_after_a_journal_failure_before_comparison() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    fs::write(root.join("a.rs"), "second shell write")?;
    assert_baseline_after_journal_failure(root, &payload)?;
    assert_second_shell_claim(root, &payload)
}

#[test]
fn bash_claims_a_new_write_when_only_the_old_fingerprint_lists_the_file() -> TestResult {
    let (fixture, payload) = failed_bash_cleanup()?;
    let root = fixture.repository.path();
    fs::write(root.join("a.rs"), "new shell write")?;
    assert_second_shell_claim(root, &payload)
}

#[test]
fn bash_reports_a_held_write_when_only_the_old_fingerprint_lists_the_file() -> TestResult {
    let (fixture, payload) = failed_bash_cleanup()?;
    let root = fixture.repository.path();
    let holder = claim_path(&fixture.other, "a.rs", HOLDER_SESSION)?;
    dirty_source(&fixture.other, "a.rs")?;
    fs::write(root.join("a.rs"), "new shell write")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_held_bash_write(&output, "a.rs", &holder)?;
    assert_foreign_files(&output, &["a.rs"])?;
    assert_unchanged_bash_ledger(root, &payload)
}

fn failed_bash_cleanup() -> TestResult<(CommitFixture, Value)> {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    let drift = drift_fingerprint_path(root)?;
    let before: Value = serde_json::from_slice(&fs::read(&drift)?)?;
    assert_eq!(before["untracked_paths"], serde_json::json!(["a.rs"]));
    let mut expected = bash_fingerprint(root)?;
    assert!(expected["files"]["a.rs"].is_object());
    fs::remove_file(root.join("a.rs"))?;
    expected["files"] = serde_json::json!({});
    fail_mutation_after_comparison(root, &payload, |observed| {
        assert!(observed["files"].get("a.rs").is_none());
    })?;
    assert_eq!(bash_fingerprint(root)?, expected);
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(drift)?)?, before);
    Ok((fixture, payload))
}

fn assert_only_new_claim(root: &Path, previous: usize, path: &str) {
    let claims = journal_events(root, "claim");
    assert_eq!(claims.len(), previous + 1, "{claims:?}");
    assert_eq!(
        claims[previous]["scopes"],
        serde_json::json!([{"kind":"file","path":path}])
    );
}

#[derive(Clone, Copy)]
enum FinishOrder {
    FirstWriterFirst,
    SecondWriterFirst,
}

#[derive(Clone, Copy)]
enum HookResults {
    BothFail,
    BothFailWithoutBaseline,
    HeldWritePasses,
    FreeWritePasses,
}

#[test]
fn bash_recovers_both_writes_when_the_first_writer_fails_first() -> TestResult {
    parallel_bash_writes(FinishOrder::FirstWriterFirst, HookResults::BothFail)
}

#[test]
fn bash_recovers_both_writes_when_the_second_writer_fails_first() -> TestResult {
    parallel_bash_writes(FinishOrder::SecondWriterFirst, HookResults::BothFail)
}

#[test]
fn bash_recovers_both_writes_when_the_writer_without_a_baseline_fails_first() -> TestResult {
    parallel_bash_writes(
        FinishOrder::FirstWriterFirst,
        HookResults::BothFailWithoutBaseline,
    )
}

#[test]
fn bash_recovers_both_writes_when_the_writer_without_a_baseline_fails_last() -> TestResult {
    parallel_bash_writes(
        FinishOrder::SecondWriterFirst,
        HookResults::BothFailWithoutBaseline,
    )
}

#[test]
fn bash_retries_only_the_free_write_after_the_held_write_passes_first() -> TestResult {
    parallel_bash_writes(FinishOrder::FirstWriterFirst, HookResults::HeldWritePasses)
}

#[test]
fn bash_retries_only_the_free_write_after_the_held_write_passes_last() -> TestResult {
    parallel_bash_writes(FinishOrder::SecondWriterFirst, HookResults::HeldWritePasses)
}

#[test]
fn bash_retries_only_the_held_write_after_the_free_write_passes_first() -> TestResult {
    parallel_bash_writes(FinishOrder::SecondWriterFirst, HookResults::FreeWritePasses)
}

#[test]
fn bash_retries_only_the_held_write_after_the_free_write_passes_last() -> TestResult {
    parallel_bash_writes(FinishOrder::FirstWriterFirst, HookResults::FreeWritePasses)
}

fn parallel_bash_writes(order: FinishOrder, results: HookResults) -> TestResult {
    let (fixture, payload) = failed_bash_cleanup()?;
    let root = fixture.repository.path();
    fs::remove_file(support::bash_baseline(root)?)?;
    let (first, second, mut expected) = if matches!(results, HookResults::BothFailWithoutBaseline) {
        fs::remove_file(drift_fingerprint_path(root)?)?;
        ("v.rs", "w.rs", serde_json::json!({"v.rs":"Unknown"}))
    } else {
        fs::write(root.join("w.rs"), "X")?;
        existing_dirty_paths(root, &[], &["w.rs"])?;
        require_success(&run_post_tool_use(root, &payload)?, "save X")?;
        let mut before = bash_fingerprint(root)?;
        assert!(before["files"]["w.rs"].is_object());
        ("w.rs", "v.rs", before["files"].take())
    };
    let holder = claim_path(&fixture.other, "w.rs", HOLDER_SESSION)?;
    dirty_source(&fixture.other, "w.rs")?;
    // Record the holder extent so reconciliation waits for each hook's comparison.
    // Neither paused hook can open the lock while we replace it.
    require_success(
        &run_berth(root, &["board", "--json"])?,
        "record the holder extent",
    )?;
    let claims = journal_events(root, "claim").len();
    let ready = status_signal()?;
    let pause = |path: &str| -> TestResult<PausedHookCall> {
        let observation =
            if matches!(results, HookResults::BothFailWithoutBaseline) && path == first {
                // A missing baseline skips the second local status read. Pause the holder status
                // read, which follows the comparison because the extent is recorded.
                "first-baseline"
            } else {
                "parallel-status"
            };
        fs::write(root.join(path), "Y")?;
        let call = pause_after_status(root, &payload, observation, HookRun::Unspecified, &ready)?;
        assert!(bash_fingerprint(root)?["files"][path].is_object());
        Ok(call)
    };
    let first_call = pause(first)?;
    let second_call = pause(second)?;
    let mut both = bash_fingerprint(root)?;
    let pair = match order {
        FinishOrder::FirstWriterFirst => [(first, first_call), (second, second_call)],
        FinishOrder::SecondWriterFirst => [(second, second_call), (first, first_call)],
    };
    for (path, call) in pair {
        match (results, path) {
            (HookResults::HeldWritePasses, "w.rs") => {
                assert_held_bash_write(&call.continue_and_wait()?, path, &holder)?;
            },
            (HookResults::FreeWritePasses, "v.rs") => {
                let output = call.continue_and_wait()?;
                require_success(&output, "claim v.rs")?;
                assert_stop_causes(&output, &[])?;
                assert_only_new_claim(root, claims, path);
            },
            _ => {
                let output = with_blocked_mutation_lock(root, || call.continue_and_wait())?;
                require_success(&output, "mutation lock open failure")?;
                continue;
            },
        }
        expected[path] = both["files"][path].take();
    }
    assert_eq!(bash_fingerprint(root)?["files"], expected);
    if !matches!(results, HookResults::FreeWritePasses) {
        assert_eq!(journal_events(root, "claim").len(), claims);
    }
    let retry = run_post_tool_use(root, &payload)?;
    match results {
        HookResults::BothFail | HookResults::BothFailWithoutBaseline => {
            assert_held_bash_write(&retry, "w.rs", &holder)?;
        },
        HookResults::HeldWritePasses => assert_stop_causes(&retry, &[])?,
        HookResults::FreeWritePasses => {
            assert_stop_causes(&retry, &["incursion"])?;
            let feedback = hook_feedback(&retry, HookResponseEvent::PostToolUse, "held rewrite")?;
            assert!(
                feedback
                    .additional_context
                    .contains(&format!("entered w.rs, held by {holder};")),
                "{feedback:?}"
            );
        },
    }
    assert_only_new_claim(root, claims, "v.rs");
    assert_unchanged_bash_ledger(root, &payload)
}

#[test]
fn bash_retries_a_rewrite_when_the_hook_cannot_open_the_mutation_lock() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    fail_bash_mutation_lock(root, &payload)?;
    assert_eq!(operation_count(root, "claim"), 1);
    assert_second_shell_claim(root, &payload)
}

#[test]
fn bash_retries_a_held_write_without_a_fingerprint_after_a_mutation_lock_failure() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::FirstWrite)?;
    let root = fixture.repository.path();
    let drift = existing_dirty_paths(root, &[], &[])?;
    fs::remove_file(&drift)?;
    let holder = claim_path(&fixture.other, "a.rs", HOLDER_SESSION)?;
    dirty_source(&fixture.other, "a.rs")?;
    fail_bash_mutation_lock(root, &payload)?;
    assert!(!drift.try_exists()?);
    let retry = run_post_tool_use(root, &payload)?;
    assert_held_bash_write(&retry, "a.rs", &holder)?;
    assert_foreign_files(&retry, &["a.rs"])?;
    assert_unchanged_bash_ledger(root, &payload)
}

fn fail_bash_mutation_lock(root: &Path, payload: &Value) -> TestResult {
    let before = bash_fingerprint(root)?;
    let contents = b"second shell write";
    fs::write(root.join("a.rs"), contents)?;
    let expected = gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, contents)?;
    fail_mutation_after_comparison(root, payload, |observed| {
        assert_eq!(
            observed["files"]["a.rs"]["Present"]["blob"],
            expected.to_string()
        );
    })?;
    assert_eq!(bash_fingerprint(root)?, before);
    Ok(())
}

fn fail_mutation_after_comparison(
    root: &Path,
    payload: &Value,
    check: impl FnOnce(&Value),
) -> TestResult {
    let notes = quiet_note_contents(root)?;
    fs::write(root.join("short.tmp"), "temporary")?;
    let output = with_blocked_mutation_lock(root, || {
        let call = pause_after_status(
            root,
            payload,
            "first-write-status",
            HookRun::Unspecified,
            &status_signal()?,
        )?;
        fs::remove_file(root.join("short.tmp"))?;
        let observed = bash_fingerprint(root)?;
        assert!(observed["files"]["short.tmp"].is_object());
        check(&observed);
        call.continue_and_wait()
    })?;
    require_success(&output, "mutation lock open failure")?;
    assert_eq!(quiet_note_contents(root)?, notes);
    Ok(())
}

/// No running hook may be able to open the lock when this call starts.
/// A hook can recreate the file between the rename and the creation of the directory.
fn with_blocked_mutation_lock(
    root: &Path,
    run: impl FnOnce() -> TestResult<Output>,
) -> TestResult<Output> {
    let lock = root.join(MUTATION_LOCK_PATH);
    let saved = lock.with_extension("saved");
    fs::rename(&lock, &saved)?;
    fs::create_dir(&lock)?;
    let result = run();
    fs::remove_dir(&lock)?;
    fs::rename(saved, lock)?;
    result
}

fn assert_second_shell_claim(root: &Path, payload: &Value) -> TestResult {
    require_success(
        &run_post_tool_use(root, payload)?,
        "claim second shell write",
    )?;
    assert_only_new_claim(root, 1, "a.rs");
    assert_unchanged_bash_ledger(root, payload)
}

#[test]
fn bash_reports_each_of_two_held_files_on_separate_writes() -> TestResult {
    assert_separate_held_writes(BashWriteHistory::FirstWrite)
}

#[test]
fn bash_reports_a_held_rewrite_after_a_collision_removes_the_fingerprint() -> TestResult {
    assert_separate_held_writes(BashWriteHistory::KeepWork)
}

fn assert_separate_held_writes(history: BashWriteHistory) -> TestResult {
    let (fixture, payload) = prepare_bash_write(history)?;
    let root = fixture.repository.path();
    let holder = hold_both_bash_files(&fixture.other)?;
    // The front end lists every dirty held file, including earlier writes.
    let both = &["a.rs", "c.rs"][..];
    let first = if matches!(history, BashWriteHistory::KeepWork) {
        both
    } else {
        &["c.rs"]
    };
    for (path, dirty) in [("c.rs", first), ("a.rs", both)] {
        fs::write(root.join(path), "shell write")?;
        let output = run_post_tool_use(root, &payload)?;
        assert_held_bash_write(&output, path, &holder)?;
        assert_foreign_files(&output, dirty)?;
    }
    assert_unchanged_bash_ledger(root, &payload)
}

fn hold_both_bash_files(other: &Path) -> TestResult<String> {
    let claim = run_berth_with_session(
        other,
        &["claim", "file:a.rs", "file:c.rs", "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&claim, "claim both files")?;
    for path in ["a.rs", "c.rs"] {
        dirty_source(other, path)?;
    }
    claimed_reservation_id(&claim)
}

#[test]
fn bash_without_a_fingerprint_skips_an_unchanged_held_file() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::KeepWork)?;
    let root = fixture.repository.path();
    assert!(bash_fingerprint(root)?["files"]["a.rs"].is_object());
    fs::remove_file(drift_fingerprint_path(root)?)?;
    claim_path(&fixture.other, "a.rs", HOLDER_SESSION)?;
    dirty_source(&fixture.other, "a.rs")?;
    assert_unchanged_bash_ledger(root, &payload)
}

#[test]
fn bash_without_a_fingerprint_reports_only_the_write_beside_an_edit() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::EditBeforeRelease)?;
    let root = fixture.repository.path();
    fs::remove_file(existing_dirty_paths(root, &[], &["a.rs"])?)?;
    let (_directory, third) = add_worktree(&fixture.repository, "third")?;
    let earlier = claim_path(&third, "a.rs", "earlier-holder")?;
    let holder = claim_path(&fixture.other, "c.rs", HOLDER_SESSION)?;
    dirty_source(&third, "a.rs")?;
    dirty_source(&fixture.other, "c.rs")?;
    fs::write(root.join("c.rs"), "shell write")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_held_bash_write(&output, "c.rs", &holder)?;
    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "write beside Edit")?;
    assert!(
        !feedback.additional_context.contains(&earlier),
        "{feedback:?}"
    );
    assert_foreign_files(&output, &["a.rs", "c.rs"])?;
    assert_unchanged_bash_ledger(root, &payload)
}

fn assert_held_bash_write(output: &Output, path: &str, holder: &str) -> TestResult {
    assert_stop_causes(output, &["incursion"])?;
    let feedback = hook_feedback(output, HookResponseEvent::PostToolUse, "held file")?;
    assert!(
        feedback.additional_context.contains(&format!(
            "found changed paths {path} inside foreign reservations {holder}."
        )),
        "{feedback:?}"
    );
    assert!(
        feedback
            .additional_context
            .contains("cargo-berth board --json"),
        "{feedback:?}"
    );
    Ok(())
}

#[test]
fn bash_reports_a_held_file_once_on_a_first_write_or_a_rewrite_after_release() -> TestResult {
    for history in [BashWriteHistory::FirstWrite, BashWriteHistory::KeepWork] {
        let (fixture, payload) = prepare_bash_write(history)?;
        let root = fixture.repository.path();
        let holder = claim_path(&fixture.other, "a.rs", HOLDER_SESSION)?;
        dirty_source(&fixture.other, "a.rs")?;
        fs::write(root.join("a.rs"), "shell write inside another reservation")?;
        let output = run_post_tool_use(root, &payload)?;
        assert_held_bash_write(&output, "a.rs", &holder)?;
        assert_foreign_files(&output, &["a.rs"])?;
        assert_unchanged_bash_ledger(root, &payload)?;
    }
    Ok(())
}

#[test]
fn bash_does_not_claim_a_rewrite_after_an_open_release() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::OpenRelease)?;
    let root = fixture.repository.path();
    fs::write(root.join("a.rs"), "second shell write")?;
    require_success(
        &run_post_tool_use(root, &payload)?,
        "rewrite after plain release",
    )?;
    assert_eq!(operation_count(root, "claim"), 1);
    Ok(())
}

#[test]
fn bash_does_not_claim_an_edit_after_keep_work() -> TestResult {
    let (fixture, payload) = prepare_bash_write(BashWriteHistory::EditBeforeRelease)?;
    let root = fixture.repository.path();
    require_success(&run_post_tool_use(root, &payload)?, "Bash after Edit")?;
    assert_eq!(operation_count(root, "claim"), 1);
    Ok(())
}

#[test]
fn bash_metadata_changes_do_not_report_a_write() -> TestResult {
    for touch in [false, true] {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let root = repository.path();
        let path = root.join("x");
        fs::write(&path, "unchanged")?;
        observe_untracked_x(root)?;
        if touch {
            let file = File::open(&path)?;
            file.set_modified(file.metadata()?.modified()? + Duration::from_secs(1))?;
        } else {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
        run_git(root, &["add", "x"])?;
        let payload = bash_payload(root, WIDENING_SESSION);
        let output = spawn_tool_use_with_run(root, &payload, SECOND_RUN, "post-tool-use")?;
        assert_no_reported_incursion(root, &output)?;
        assert_quiet_post_tool_use(&output)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The small state of a Bash call, compared with the complete state
// ---------------------------------------------------------------------------

/// Store a checkpoint of the current journal. A Bash call then loads the small state.
fn save_state(repository_root: &Path) -> TestResult {
    let initialized = run_berth(repository_root, &["init", "--json"])?;
    require_success(&initialized, "save the state")?;
    assert!(repository_root.join(REPLAY_CHECKPOINT_PATH).is_file());
    Ok(())
}

/// What the first answer of [`answer_from_both_states`] reads.
#[derive(Clone, Copy)]
enum FirstAnswer {
    /// The small state alone. The complete state cannot be read.
    SmallStateAlone,
    /// The small state, and then the complete state, which this answer needs by design.
    SmallThenCompleteState,
}

/// Make the complete state unreadable. A replay can use neither the first journal record nor the
/// maintenance part of the checkpoint.
fn leave_only_the_small_state(repository_root: &Path) -> TestResult {
    damage_the_maintenance_part(repository_root)?;
    File::options()
        .write(true)
        .open(repository_root.join(JOURNAL_PATH))?
        .write_all(b"x")?;
    Ok(())
}

/// Damage the checkpoint part that only a complete load reads.
fn damage_the_maintenance_part(repository_root: &Path) -> TestResult {
    replace_in_saved_state(
        repository_root,
        "\"finished_history\"",
        "\"finished_histori\"",
    )
}

/// Make one key of the saved state unreadable. Its length stays, so the header stays correct.
fn replace_in_saved_state(repository_root: &Path, key: &str, unreadable_key: &str) -> TestResult {
    let checkpoint_path = repository_root.join(REPLAY_CHECKPOINT_PATH);
    let checkpoint = fs::read_to_string(&checkpoint_path)?;
    let unreadable = checkpoint.replace(key, unreadable_key);
    assert_ne!(checkpoint, unreadable);
    fs::write(checkpoint_path, unreadable)?;
    Ok(())
}

/// Answer one Bash call in `root` from the state that `first_answer` names. Then restore Git and
/// the ledger, remove the checkpoint, and answer the same call from the complete state.
///
/// Require equal answers and equal new journal records, and return the first answer.
fn answer_from_both_states(
    repository_root: &Path,
    root: &Path,
    payload: &Value,
    first_answer: FirstAnswer,
) -> TestResult<Output> {
    let git_directory = repository_root.join(".git");
    let journal_path = repository_root.join(JOURNAL_PATH);
    let saved = DirectorySnapshot::capture(&git_directory);
    let before = fs::read_to_string(&journal_path)?;
    let answer = || -> TestResult<(Output, [String; 3])> {
        let output = run_post_tool_use(root, payload)?;
        require_success(&output, "Bash hook")?;
        let journal = fs::read_to_string(&journal_path)?;
        // The first byte differs after `leave_only_the_small_state`.
        let appended = journal
            .get(1..)
            .zip(before.get(1..))
            .and_then(|(journal, before)| journal.strip_prefix(before))
            .ok_or_else(|| failure("the hook should only append to the journal"))?;
        let compared = [
            str::from_utf8(&output.stdout)?,
            str::from_utf8(&output.stderr)?,
            appended,
        ]
        .map(|text| with_new_values_replaced(text, &before));
        Ok((output, compared))
    };

    if matches!(first_answer, FirstAnswer::SmallStateAlone) {
        leave_only_the_small_state(repository_root)?;
    }
    let (small, from_small_state) = answer()?;
    saved.restore(&git_directory);
    fs::remove_file(repository_root.join(REPLAY_CHECKPOINT_PATH))?;
    let (_, from_complete_state) = answer()?;
    assert_eq!(from_small_state, from_complete_state);
    Ok(small)
}

/// `text` without the values that differ between two runs: each timestamp, and each identifier
/// that `before` does not hold. An identifier becomes its order of appearance.
fn with_new_values_replaced(text: &str, before: &str) -> String {
    let is_separator =
        |character: char| !(character.is_ascii_alphanumeric() || "-:.".contains(character));
    let mut new_identifiers = Vec::new();
    text.split_inclusive(is_separator)
        .map(|token| {
            let value = token
                .trim_end_matches(is_separator)
                .trim_matches(['.', ':']);
            if value.len() == "2026-01-01T00:00:00.000Z".len()
                && value.ends_with('Z')
                && value.contains('T')
            {
                return token.replace(value, "{time}");
            }
            // A value can follow a name, as in `reservation:<id>`.
            let value = value.rsplit(':').next().unwrap_or(value);
            if Uuid::parse_str(value).is_err() || before.contains(value) {
                return token.to_owned();
            }
            let position = new_identifiers
                .iter()
                .position(|identifier| *identifier == value)
                .unwrap_or_else(|| {
                    new_identifiers.push(value);
                    new_identifiers.len() - 1
                });
            token.replace(value, &format!("{{new {position}}}"))
        })
        .collect()
}

/// Claim `path` in `root` for `session`.
fn claim_path(root: &Path, path: &str, session: &str) -> TestResult<String> {
    hook_repository::claim_path(root, path, session)
}

/// A harness can end the first edit hook after its claim record and before the session index is
/// written. The session then edits its next file, and repeats the first edit.
#[test]
fn an_edit_after_an_ended_hook_uses_its_claim() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_temporary, other_worktree) = add_worktree(&repository, "earlier")?;
    claim_path(&other_worktree, "earlier.rs", "earlier-session")?;
    let index = root.join(SESSION_MAPPING_PATH);
    let behind = fs::read(&index)?;
    let edit = edit_payload(root, "first.rs", Some("interrupted-session"));
    let first = run_pre_tool_use(root, &edit)?;
    require_success(&first, "the first edit")?;
    assert!(first.stdout.is_empty(), "{first:?}");
    let claims = read_journal(root);
    let claim = claims
        .iter()
        .find(|event| event["op"] == "claim" && event["scopes"][0]["path"] == "first.rs")
        .ok_or_else(|| failure("the first edit should claim its file"))?;
    // With a second open reservation, only the session index shows which one is its own.
    claim_path(root, "other.rs", "other-session")?;
    fs::write(&index, behind)?;
    fs::remove_file(root.join(RUN_MARKER_PATH))?;
    let before = read_journal(root);

    for payload in [
        &edit_payload(root, "second.rs", Some("interrupted-session")),
        &edit,
    ] {
        let output = run_pre_tool_use(root, payload)?;
        require_success(&output, "an edit after the ended hook")?;
        assert!(output.stdout.is_empty(), "{output:?}");
    }

    // The next file goes to the claim of this session. The repeated edit needs no new claim.
    let events = read_journal(root);
    let acquisitions = events[before.len()..]
        .iter()
        .filter(|event| matches!(event["op"].as_str(), Some("claim" | "widen")))
        .collect::<Vec<_>>();
    assert_eq!(acquisitions.len(), 1, "{acquisitions:?}");
    assert_eq!(acquisitions[0]["op"], "widen", "{acquisitions:?}");
    assert_eq!(
        acquisitions[0]["reservation_id"], claim["reservation_id"],
        "{acquisitions:?}"
    );
    assert_eq!(acquisitions[0]["added_scopes"][0]["path"], "second.rs");
    Ok(())
}

/// Git moves the folder of a team, and a new worktree takes the old folder. The first call after
/// the move comes from the new worktree.
#[test]
fn a_moved_worktree_keeps_its_files_when_a_new_worktree_takes_its_folder() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (worktrees, team) = add_worktree(&repository, "team")?;
    let edit = |folder: &Path, path: &str, session: &str| {
        run_pre_tool_use(folder, &edit_payload(folder, path, Some(session)))
    };
    require_success(&edit(&team, "held.rs", "team-session")?, "the team edit")?;
    fs::write(team.join("held.rs"), "work of the team")?;
    let moved = worktrees.path().join("team-moved");
    run_git(
        root,
        &[
            "worktree",
            "move",
            &team.to_string_lossy(),
            &moved.to_string_lossy(),
        ],
    )?;
    add_named_worktree(&repository, "second", &team)?;

    let second = edit(&team, "held.rs", "second-session")?;
    assert_refused_for_scope(&second, "held.rs", "an edit in the old folder")?;
    let main = edit(root, "held.rs", "main-session")?;
    assert_refused_for_scope(&main, "held.rs", "an edit in the main folder")?;
    require_success(
        &edit(&team, "free.rs", "second-session")?,
        "an edit of a free file in the old folder",
    )?;

    let events = read_journal(root);
    let claims = events
        .iter()
        .filter(|event| event["op"] == "claim" && event["scopes"][0]["path"] == "held.rs")
        .collect::<Vec<_>>();
    assert_eq!(claims.len(), 1, "{claims:?}");
    let board = run_berth_with_session(root, &["board", "--json"], "main-session")?;
    require_success(&board, "the board")?;
    let board = json_output(&board)?;
    let holder = ["ready_now", "unconstrained_reservations"]
        .into_iter()
        .filter_map(|section| board["payload"]["data"][section]["entries"].as_array())
        .flatten()
        .map(|entry| entry.get("reservation").unwrap_or(entry))
        .find(|entry| entry["reservation_id"] == claims[0]["reservation_id"])
        .map(|entry| &entry["holder"])
        .ok_or_else(|| failure("the board should show the team reservation"))?;
    assert_eq!(holder["liveness"], "live", "{holder}");
    let recorded = fs::canonicalize(&moved)?;
    assert_eq!(holder["worktree_root"], recorded.to_string_lossy().as_ref());

    // The team continues in its new folder with the same claim.
    require_success(
        &edit(&moved, "held.rs", "team-session")?,
        "the next team edit",
    )?;
    let after = read_journal(root);
    assert!(
        after[events.len()..]
            .iter()
            .all(|event| event["op"] != "claim" && event["op"] != "widen"),
        "{after:?}"
    );
    Ok(())
}

/// The small state leaves the settled work of the other worktree in the checkpoint. This call
/// succeeds although neither the journal nor the maintenance part can be replayed.
#[test]
fn a_bash_call_reads_only_the_small_state() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    claim_path(root, "seed.rs", QUIET_DRIFT_SESSION)?;
    let payload = begin_bash(root, QUIET_DRIFT_SESSION)?;
    save_state(root)?;
    leave_only_the_small_state(root)?;

    fs::write(root.join("seed.rs"), "own work")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_quiet_post_tool_use(&output)?;
    assert_foreign_files(&output, &[])
}

#[test]
fn the_small_state_finds_foreign_files_and_the_sessions_own_claims() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let (payload, _worktrees) = write_in_the_unselected_worktree(&repository)?;
    save_state(root)?;
    let output = answer_from_both_states(root, root, &payload, FirstAnswer::SmallStateAlone)?;
    assert_foreign_files(&output, &["held.rs"])
}

/// Drift does not end the merged run of another worktree. The check of the current incursions ends
/// it from the small state.
#[test]
fn the_small_state_ends_a_merged_run_while_it_states_an_incursion() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_merged_directory, merged) = add_worktree(&repository, "merged")?;
    let merged_id = claim_path(&merged, "incoming.rs", EVIDENCE_SESSION)?;
    commit_fixture_file(&merged, "incoming.rs")?;
    let (_foreign_directory, foreign) = add_worktree(&repository, "foreign")?;
    dirty_source(&foreign, "held.rs")?;
    claim_path(&foreign, "held.rs", HOLDER_SESSION)?;
    claim_path(root, "seed.rs", QUIET_DRIFT_SESSION)?;
    let payload = begin_bash(root, QUIET_DRIFT_SESSION)?;
    save_state(root)?;
    let releases = operation_count(root, "release");
    GIT.run_without_hooks(root, ["merge", "--quiet", "--ff-only", "merged"]);
    fs::write(root.join("seed.rs"), "own work")?;
    fs::write(root.join("held.rs"), "stray work")?;

    let output = answer_from_both_states(root, root, &payload, FirstAnswer::SmallStateAlone)?;
    assert_states_an_incursion(&output)?;
    let ended = read_journal(root)
        .into_iter()
        .filter(|event| event["op"] == "release")
        .skip(releases)
        .map(|event| event["reservation_id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(ended, [Value::String(merged_id)]);
    Ok(())
}

/// The board cannot replay a permit that was used before it was issued. The hook does not read the
/// permits, so it still states the incursion, and the board still names its fault.
#[test]
fn a_bash_call_states_an_incursion_when_only_the_board_has_a_fault() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_foreign_directory, foreign) = add_worktree(&repository, "foreign")?;
    dirty_source(&foreign, "held.rs")?;
    claim_path(&foreign, "held.rs", HOLDER_SESSION)?;
    let own = claim_path(root, "seed.rs", QUIET_DRIFT_SESSION)?;
    append_operation(
        root,
        serde_json::json!({
            "op": "consume_forced_integration_permit",
            "permit_id": UNKNOWN_PERMIT_ID,
            "reservation_id": own,
        }),
    )?;
    let payload = begin_bash(root, QUIET_DRIFT_SESSION)?;
    fs::write(root.join("held.rs"), "stray work")?;

    let output = run_post_tool_use(root, &payload)?;
    require_success(&output, "Bash hook")?;
    assert_states_an_incursion(&output)?;
    let board = run_berth(root, &["board", "--json"])?;
    assert!(!board.status.success(), "{board:?}");
    assert!(
        json_output(&board)?["message"]
            .as_str()
            .is_some_and(|message| message.contains(&format!(
                "forced-integration permit {UNKNOWN_PERMIT_ID} was consumed before it was issued"
            ))),
        "{board:?}"
    );
    Ok(())
}

fn claim_peer_file(repository: &TempDir, holder: &Path) -> TestResult<String> {
    add_named_worktree(repository, "peer", holder)?;
    dirty_source(holder, "incoming.rs")?;
    claim_path(holder, "incoming.rs", HOLDER_SESSION)
}

#[test]
fn an_empty_peer_head_keeps_the_holder_live_and_blocks_an_overlapping_claim() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let directory = TempDir::new()?;
    let holder = directory.path().join("peer");
    let id = claim_peer_file(&repository, &holder)?;
    let own = claim_path(root, "seed.rs", "reader")?;
    let payload = begin_bash(root, "reader")?;
    commit_fixture_file(&holder, "peer.rs")?;
    let peer_commit = git_revision(&holder, "HEAD")?;
    let holder_refs = || -> TestResult<Vec<u8>> {
        let output = git_command(BERTH_EXECUTABLE)
            .args(["for-each-ref", &format!("refs/cargo-berth/heads/{id}/")])
            .current_dir(root)
            .output()?;
        require_success(&output, "read the refs of the holder")?;
        Ok(output.stdout)
    };
    let before = holder_refs()?;
    fs::write(root.join(".git/worktrees/peer/HEAD"), [])?;
    dirty_source(root, "seed.rs")?;

    let hook = run_post_tool_use(root, &payload)?;
    require_success(&hook, "check the reader after the edit")?;
    assert_stop_causes(&hook, &[])?;
    let drift =
        run_berth_with_session(root, &["drift", "--reservation", &own, "--json"], "reader")?;
    require_success(&drift, "read drift with an empty peer HEAD")?;
    let refs = String::from_utf8(holder_refs()?)?;
    assert!(!refs.contains(&peer_commit), "{refs}");
    let notice = retained_merge_protection_line(&json_output(&drift)?, &id)?;
    let path = holder.canonicalize()?;
    assert!(
        notice.contains(&format!(
            "holder worktree {} is unavailable",
            path.display()
        )),
        "{notice}"
    );

    let board = run_berth(root, &["board", "--json"])?;
    require_success(&board, "read the holder state")?;
    let board = json_output(&board)?;
    let peer = reservation_row(&board, &id);
    assert_eq!(peer["holder"]["liveness"], "live", "{peer}");
    assert_eq!(peer["lifecycle"]["stage"], "active", "{peer}");

    let claim = run_berth_with_session(root, &["claim", "file:incoming.rs", "--json"], "reader")?;
    let refusal = json_output(&claim)?;
    assert_eq!(claim.status.code(), Some(1), "{refusal}");
    assert_eq!(refusal["status"], "blocked_by_overlap", "{refusal}");
    assert_eq!(refusal["blocked_by"], serde_json::json!([id]), "{refusal}");
    assert_eq!(holder_refs()?, before);
    Ok(())
}

fn peer_reservation(root: &Path, id: &str) -> TestResult<Value> {
    let board = run_berth(root, &["board", "--reservation", id, "--json"])?;
    require_success(&board, "read the peer reservation")?;
    let board = json_output(&board)?;
    let reservation = &board["payload"]["data"];
    assert_eq!(reservation["lifecycle"]["status"], "active", "{board}");
    Ok(reservation.clone())
}

#[test]
fn first_release_checks_reserved_paths_when_the_peer_head_is_empty() -> TestResult {
    for paths in [&["own.rs"][..], &["own.rs", "incoming.rs"]] {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let root = repository.path();
        let directory = TempDir::new()?;
        let holder = directory.path().join("peer");
        let foreign = claim_peer_file(&repository, &holder)?;
        let other = directory.path().join("other");
        add_named_worktree(&repository, "other", &other)?;
        let id = claim_path(&other, "own.rs", "reader")?;
        for path in paths {
            dirty_source(&other, path)?;
        }
        GIT.run_without_hooks(&other, ["add", "-A"]);
        GIT.run_without_hooks(&other, ["commit", "--quiet", "-m", "record the work"]);
        fs::write(root.join(".git/worktrees/peer/HEAD"), [])?;
        // Record the live holder's unavailable HEAD before we measure the effect of release.
        peer_reservation(root, &foreign)?;
        let journal = root.join(JOURNAL_PATH);
        let before = fs::read(&journal)?;
        let release = run_berth_with_session(&other, &["release", &id, "--json"], "reader")?;
        let response = json_output(&release)?;
        if paths.contains(&"incoming.rs") {
            assert_eq!(
                release.status.code(),
                Some(USAGE_ERROR_EXIT_CODE),
                "{response}"
            );
            assert_eq!(response["status"], "invalid_input", "{response}");
            let message = required_string(&response, "/message", "checkpoint refusal")?;
            assert!(
                message.contains(&format!(
                    "(holder of reservation {foreign}) for reservation {id}: the worktree registry has no resolved HEAD"
                )),
                "{message}"
            );
            assert!(message.contains(r#"changes "incoming.rs"."#), "{message}");
            assert_eq!(fs::read(journal)?, before);
        } else {
            assert_reservation_open(&release);
            assert_eq!(response["payload"]["data"]["status"], "checkpointed");
            peer_reservation(root, &foreign)?;
        }
    }
    Ok(())
}

#[test]
fn release_with_an_empty_head_refuses_and_preserves_the_reservation() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let directory = TempDir::new()?;
    let holder = directory.path().join("peer");
    let id = claim_peer_file(&repository, &holder)?;
    let before = peer_reservation(root, &id)?;
    let head = root.join(".git/worktrees/peer/HEAD");
    let saved = fs::read(&head)?;
    fs::write(&head, [])?;
    let release = run_berth_with_session(&holder, &["release", &id, "--json"], HOLDER_SESSION)?;
    fs::write(head, saved)?;

    let refusal = json_output(&release)?;
    assert_eq!(release.status.code(), Some(4), "{refusal}");
    assert_eq!(refusal["status"], "ledger_unreadable", "{refusal}");
    assert!(
        required_string(&refusal, "/message", "release refusal")?.contains("HEAD"),
        "{refusal}"
    );
    assert_eq!(peer_reservation(root, &id)?, before);
    Ok(())
}

#[test]
fn a_check_during_a_registration_rename_preserves_the_peer_reservation() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let directory = TempDir::new()?;
    let holder = directory.path().join("peer");
    let id = claim_peer_file(&repository, &holder)?;
    let before = peer_reservation(root, &id)?;
    let registrations = root.join(".git/worktrees");
    let peer = registrations.join("peer");
    let removing = registrations.join(".removing-123-0123456789abcdef");
    fs::rename(&peer, &removing)?;
    let check = run_berth_with_session(root, &["check", "file:seed.rs", "--json"], "reader")?;
    let overlap = run_berth_with_session(root, &["check", "file:incoming.rs", "--json"], "reader")?;
    fs::rename(removing, peer)?;

    require_success(&check, "check an unrelated path during the rename")?;
    let refusal = json_output(&overlap)?;
    assert_eq!(overlap.status.code(), Some(1), "{refusal}");
    assert_eq!(refusal["status"], "blocked_by_overlap", "{refusal}");
    assert_eq!(refusal["blocked_by"], serde_json::json!([id]), "{refusal}");
    assert_eq!(peer_reservation(root, &id)?, before);
    Ok(())
}

#[test]
fn the_small_state_reports_an_unreadable_holder_worktree() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    claim_path(&holder, "incoming.rs", HOLDER_SESSION)?;
    dirty_source(&holder, "incoming.rs")?;
    claim_path(root, "seed.rs", "reader")?;
    let payload = begin_bash(root, "reader")?;
    save_state(root)?;
    fs::write(root.join(".git/worktrees/peer/index"), "broken index")?;
    dirty_source(root, "seed.rs")?;
    let output = answer_from_both_states(root, root, &payload, FirstAnswer::SmallStateAlone)?;
    assert_foreign_files_unavailable(&output)
}

/// A sibling claim of the same session reads the answered incidents of the abandoned claim.
#[test]
fn the_small_state_keeps_an_incursion_answered_after_its_claim_is_abandoned() -> TestResult {
    let repository = INCURSION_ANSWERED_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let straying_root = root.join(STRAYING_CHECKOUT);
    let events = read_journal(root);
    let straying = events
        .iter()
        .find(|event| event["op"] == "claim" && event["scopes"][0]["path"] == "straying.rs")
        .ok_or_else(|| failure("the fixture should claim straying.rs"))?;
    let straying_id = required_string(straying, "/reservation_id", "straying claim")?;
    claim_path(&straying_root, "sibling.rs", INCURSION_SESSION)?;
    let abandoned = run_berth_with_session(
        &straying_root,
        &[
            "resolve",
            straying_id,
            "--abandon",
            "--why",
            "the sibling claim continues",
            "--json",
        ],
        INCURSION_SESSION,
    )?;
    require_success(&abandoned, "abandon the straying claim")?;
    let payload = begin_bash(&straying_root, INCURSION_SESSION)?;
    save_state(root)?;
    dirty_source(&straying_root, "sibling.rs")?;
    answer_from_both_states(root, &straying_root, &payload, FirstAnswer::SmallStateAlone)?;
    Ok(())
}

#[test]
fn the_small_state_answers_an_open_incursion_whose_file_is_gone() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let (_directory, holder) = add_worktree(&repository, "peer")?;
    dirty_source(&holder, "held.rs")?;
    claim_path(&holder, "held.rs", HOLDER_SESSION)?;
    claim_path(root, "seed.rs", "reader")?;
    let payload = begin_bash(root, "reader")?;
    fs::write(root.join("held.rs"), "foreign work")?;
    let entered = run_post_tool_use(root, &payload)?;
    assert_eq!(
        json_output(&entered)?["hookSpecificOutput"]["berth"]["stop"],
        true
    );
    fs::remove_file(root.join("held.rs"))?;
    save_state(root)?;
    answer_from_both_states(root, root, &payload, FirstAnswer::SmallStateAlone)?;
    Ok(())
}

/// The session of this call still selects its own settled reservation.
#[test]
fn the_small_state_reports_lost_evidence_of_its_own_settled_work() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let integrated_root = root.join(".git/fixture-worktrees/integrated");
    save_state(root)?;
    let output = answer_from_both_states(
        root,
        &integrated_root,
        &bash_payload(&integrated_root, EVIDENCE_SESSION),
        FirstAnswer::SmallStateAlone,
    )?;
    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "lost evidence")?;
    assert_eq!(feedback.system_message, LOST_EVIDENCE_POST_TOOL_USE_SUMMARY);
    Ok(())
}

#[test]
fn the_small_state_claims_a_first_write() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, "writer")?;
    save_state(root)?;
    let claims = operation_count(root, "claim");
    fs::write(root.join("free.rs"), "first write")?;
    // The claim opens the ledger again and validates against the complete state.
    answer_from_both_states(root, root, &payload, FirstAnswer::SmallThenCompleteState)?;
    assert_eq!(operation_count(root, "claim"), claims + 1);
    Ok(())
}

#[test]
fn the_small_state_widens_a_claim_over_a_new_write() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    claim_path(root, "seed.rs", "writer")?;
    let payload = begin_bash(root, "writer")?;
    save_state(root)?;
    let widens = operation_count(root, "widen");
    fs::write(root.join("free.rs"), "new write")?;
    answer_from_both_states(root, root, &payload, FirstAnswer::SmallStateAlone)?;
    assert_eq!(operation_count(root, "widen"), widens + 1);
    Ok(())
}

#[test]
fn the_small_state_records_a_pending_bypass() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    claim_path(root, "seed.rs", "writer")?;
    let payload = begin_bash(root, "writer")?;
    save_state(root)?;
    write_pending_bypass(root)?;
    fs::write(root.join("seed.rs"), "own work")?;
    // An older record of the complete state can already hold the import.
    answer_from_both_states(root, root, &payload, FirstAnswer::SmallThenCompleteState)?;
    assert_eq!(operation_count(root, "bypass"), 1);
    Ok(())
}

/// Write a pending bypass marker. The next drift call imports it as one journal record.
fn write_pending_bypass(root: &Path) -> TestResult {
    let marker = serde_json::json!({
        "cause": {"kind": "environment_override", "bypassed_merge": "model-recovery"},
        "occurrence_time": {"status": "unavailable"},
    });
    fs::write(
        root.join(format!(
            ".git/{PENDING_PREFIX}01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a99.json"
        )),
        format!("{marker}\n"),
    )?;
    Ok(())
}

/// The import of the marker makes drift observe this call again with the released history. The
/// second observation must still see the file that the call wrote.
#[test]
fn a_second_observation_keeps_the_write_of_a_held_file() -> TestResult {
    let (output, widens) = answer_with_a_second_observation("held.rs")?;
    assert_stop_causes(&output, &["incursion"])?;
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains(INCURSION_STATEMENT), "{output:?}");
    assert_eq!(widens, 0);
    Ok(())
}

#[test]
fn a_second_observation_keeps_the_write_of_a_free_file() -> TestResult {
    let (output, widens) = answer_with_a_second_observation("free.rs")?;
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("cargo-berth added free.rs"), "{output:?}");
    assert_eq!(widens, 1);
    Ok(())
}

/// Answer a Bash call that wrote `path` while a bypass marker was pending. Another worktree holds
/// `held.rs`. Return the answer and the number of widenings that the call recorded.
fn answer_with_a_second_observation(path: &str) -> TestResult<(Output, usize)> {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let (_worktrees, peer) = add_worktree(&repository, "peer")?;
    fs::write(peer.join("held.rs"), "peer work")?;
    claim_path(&peer, "held.rs", HOLDER_SESSION)?;
    claim_path(root, "seed.rs", QUIET_DRIFT_SESSION)?;
    let payload = begin_bash(root, QUIET_DRIFT_SESSION)?;
    save_state(root)?;
    let widens = operation_count(root, "widen");
    write_pending_bypass(root)?;
    fs::write(root.join(path), "new write")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_eq!(operation_count(root, "bypass"), 1);
    Ok((output, operation_count(root, "widen") - widens))
}

/// Only the recorded HEAD keeps the commit of this released work after its branch is gone. The
/// small state does not hold the work, so a Bash call in another worktree must not remove it.
#[test]
fn the_small_state_keeps_the_recorded_head_of_unloaded_work() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let worktrees = TempDir::new()?;
    let holder = worktrees.path().join("holder");
    add_named_worktree(&repository, "holder", &holder)?;
    commit_fixture_file(&holder, "incoming.rs")?;
    let tip = git_revision(&holder, "HEAD")?;
    let subject = claim_path(&holder, "incoming.rs", HOLDER_SESSION)?;
    run_git(
        root,
        &["worktree", "remove", "--force", &holder.to_string_lossy()],
    )?;
    let kept = run_berth(
        root,
        &[
            "release",
            &subject,
            "--keep-work",
            "--why",
            "continue later",
            "--json",
        ],
    )?;
    require_success(&kept, "release and keep the work")?;
    let release = read_journal(root)
        .into_iter()
        .find(|event| event["op"] == "release" && event["reservation_id"] == subject)
        .ok_or_else(|| failure("the journal should hold the kept release"))?;
    assert_eq!(release["kept_work"], serde_json::json!({"kind": "unknown"}));

    claim_path(root, "seed.rs", "reader")?;
    let payload = begin_bash(root, "reader")?;
    save_state(root)?;
    let recorded_head = format!("refs/cargo-berth/heads/{subject}/{tip}");
    assert_eq!(git_revision(root, &recorded_head)?, tip);

    fs::write(root.join("seed.rs"), "own work")?;
    assert_quiet_post_tool_use(&run_post_tool_use(root, &payload)?)?;
    assert_eq!(git_revision(root, &recorded_head)?, tip);

    // This call appends a record, so it compares the references with the new state.
    let widens = operation_count(root, "widen");
    fs::write(root.join("free.rs"), "new write")?;
    let widened = run_post_tool_use(root, &payload)?;
    require_success(&widened, "the call that widens the claim")?;
    assert_eq!(operation_count(root, "widen"), widens + 1);
    assert_eq!(git_revision(root, &recorded_head)?, tip);
    Ok(())
}

/// The number of journal records of one operation.
fn operation_count(root: &Path, operation: &str) -> usize { journal_events(root, operation).len() }

// ---------------------------------------------------------------------------
// Alerts of a Bash call whose subject is in another worktree
// ---------------------------------------------------------------------------

/// Require a board alert of `kind` that names `reservation_id`.
fn assert_board_alert(root: &Path, kind: &str, reservation_id: &str) -> TestResult {
    let board = run_berth(root, &["board", "--json"])?;
    require_success(&board, "board")?;
    let board = json_output(&board)?;
    let alerts = required_array(&board, "/payload/data/alerts/entries", "board")?;
    assert!(
        alerts
            .iter()
            .any(|alert| alert["kind"] == kind && alert.to_string().contains(reservation_id)),
        "{board}"
    );
    Ok(())
}

#[test]
fn the_small_state_agrees_on_a_missing_target_of_another_worktree() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let (_directory, peer) = add_worktree(&repository, "peer")?;
    GIT.run_without_hooks(root, ["branch", "integration", TRUNK_BRANCH]);
    let subject =
        hook_evidence_templates::claim_for_integration(&peer, "incoming.rs", HOLDER_SESSION)?;
    commit_fixture_file(&peer, "incoming.rs")?;
    claim_path(root, "seed.rs", "reader")?;
    let payload = begin_bash(root, "reader")?;
    save_state(root)?;
    GIT.run_without_hooks(root, ["update-ref", "-d", "refs/heads/integration"]);

    answer_from_both_states(root, root, &payload, FirstAnswer::SmallStateAlone)?;
    assert_board_alert(root, "target_missing", &subject)
}

fn checkpoint_for_integration(peer: &Path) -> TestResult<String> {
    hook_evidence_templates::save_on_lane(peer, "incoming.rs", HOLDER_SESSION)
}

struct SavedLane {
    repository: TempDir,
    peer:       PathBuf,
    id:         String,
}

impl SavedLane {
    fn new() -> TestResult<Self> { Self::from_template(SAVED_LANE) }

    fn with_held_file() -> TestResult<Self> { Self::from_template(SAVED_LANE_WITH_HELD_FILE) }

    fn from_template(template: LedgerTemplate) -> TestResult<Self> {
        let repository = template.instantiate();
        let root = repository.path();
        let peer = hook_evidence_templates::saved_peer(root);
        let id = Self::checkpoint_id(root, 0)?;
        Ok(Self {
            repository,
            peer,
            id,
        })
    }

    fn checkpoint_id(root: &Path, index: usize) -> TestResult<String> {
        let checkpoints = journal_events(root, "checkpoint");
        let event = checkpoints
            .get(index)
            .ok_or_else(|| failure(format!("missing checkpoint at index {index}")))?;
        Ok(required_string(event, "/reservation_id", "saved checkpoint")?.to_owned())
    }

    fn with_bash_baseline() -> TestResult<Self> {
        let lane = Self::from_template(HELD_BASH)?;
        let root = lane.root();
        let fingerprint = hook_evidence_templates::reader_fingerprint(root)?;
        fs::rename(root.join(HELD_FINGERPRINT), &fingerprint)?;
        fs::rename(root.join(HELD_BASELINE), support::bash_baseline(root)?)?;
        let baseline: Value = from_slice(&fs::read(fingerprint)?)?;
        assert_eq!(baseline["tracked_paths"], json!([]));
        assert_eq!(baseline["untracked_paths"], json!([]));
        Ok(lane)
    }

    fn claim_id(&self) -> TestResult<String> { Ok(fs::read_to_string(self.root().join(CLAIM_ID))?) }

    fn root(&self) -> &Path { self.repository.path() }

    fn refresh_extents(&self) -> TestResult {
        hook_evidence_templates::refresh_extents(self.root())
    }
}

fn claim_incoming(root: &Path, session: &str) -> TestResult<Output> {
    run_berth_with_session(root, &["claim", "incoming.rs", "--json"], session)
}

fn expire_saved_notice(root: &Path, id: &str) -> TestResult {
    let path = root.join(REPOSITORY_TOLD_RECORD_PATH);
    let mut record: Value = from_slice(&fs::read(&path)?)?;
    let times = record["stated_at"]
        .as_object_mut()
        .ok_or_else(|| failure("missing times"))?;
    let (_, time) = times
        .iter_mut()
        .find(|(key, _)| key.starts_with("uncovered_work ") && key.contains(id))
        .ok_or_else(|| failure("missing saved file time"))?;
    *time = json!(
        SystemTime::now()
            - Duration::from_secs(ONE_DAY_SECONDS.unsigned_abs())
            - Duration::from_secs(1)
    );
    fs::write(path, to_vec(&record)?)?;
    Ok(())
}

fn saved_answers(file: &Path) -> TestResult<Vec<Value>> {
    let mut record: Value = serde_json::from_slice(&fs::read(file)?)?;
    Ok(serde_json::from_value(record["answers"].take())?)
}

fn clear_saved_merges(root: &Path) -> TestResult {
    let file = root.join(SAVED_MERGES_PATH);
    if file.try_exists()? {
        fs::remove_file(&file)?;
    }
    assert!(!file.try_exists()?);
    Ok(())
}

fn trace_saved_work(root: &Path, args: &[&str]) -> TestResult<(Vec<Value>, String)> {
    trace_saved_work_with(root, args, &[])
}

fn trace_saved_work_with(
    root: &Path,
    args: &[&str],
    environment: &[(&str, &str)],
) -> TestResult<(Vec<Value>, String)> {
    let traces = TempDir::new()?;
    let trace = traces.path().join("commands");
    let mut command = berth_command(BERTH_EXECUTABLE);
    command
        .current_dir(root)
        .args(args)
        .env_remove("CARGO_BERTH_RUN")
        .env(SESSION_ENVIRONMENT, "reader");
    for &(key, value) in environment {
        command.env(key, value);
    }
    let output = capture_git_trace(&mut command, &trace)?;
    Ok((saved_warnings(&output)?, fs::read_to_string(trace)?))
}

fn saved_warnings(output: &Output) -> TestResult<Vec<Value>> {
    require_success(output, "permitted change")?;
    let answer = json_output(output)?;
    Ok(required_array(&answer, "/payload/alerts", "saved work")?
        .iter()
        .filter(|alert| alert["kind"] == "uncovered_work")
        .map(|alert| alert["data"].clone())
        .collect())
}

#[test]
fn a_claim_warns_once_per_file_and_acting_worktree() -> TestResult {
    let lane = SavedLane::from_template(SAVED_FOLDER)?;
    let root = lane.root();
    let claimed = run_berth_with_session(root, &["claim", "src/a.rs", "--json"], "reader")?;
    let id = claimed_reservation_id(&claimed)?;
    let first = saved_warnings(&claimed)?;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["reservation_id"], lane.id);
    assert_eq!(first[0]["target"], "refs/heads/integration");
    assert_eq!(
        first[0]["comparison"],
        json!({"status":"changed","files":["src/a.rs"]})
    );
    let again = run_berth_with_session(
        root,
        &["claim", "--reservation", &id, "src/b.rs", "--json"],
        "reader",
    )?;
    let second = saved_warnings(&again)?;
    assert_eq!(second.len(), 1, "{second:?}");
    assert_eq!(second[0]["comparison"]["files"], json!(["src/b.rs"]));
    assert_single_widen(root, "src/b.rs");
    let other = IntegrationRepository::recorded_checkout(root, "other");
    let claim = run_berth_with_session(&other, &["claim", "src/b.rs", "--json"], "other")?;
    let warnings = saved_warnings(&claim)?;
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["reservation_id"], lane.id);
    assert_eq!(
        warnings[0]["comparison"],
        json!({"status":"changed","files":["src/b.rs"]})
    );
    Ok(())
}

#[test]
fn a_later_commit_warns_only_for_new_files_in_the_saved_folder() -> TestResult {
    let lane = SavedLane::from_template(SAVED_FOLDER)?;
    let warnings = claim_saved_folder(lane.root())?;
    assert_eq!(
        warnings[0]["comparison"]["files"],
        json!(["src/a.rs", "src/b.rs"])
    );
    assert_later_folder_change(&lane)
}

#[test]
fn a_later_commit_warns_when_the_reader_has_the_checkpoint() -> TestResult {
    let lane = SavedLane::from_template(SAVED_FOLDER)?;
    GIT.run_without_hooks(lane.root(), ["merge", "--ff-only", "peer"]);
    let warnings = claim_saved_folder(lane.root())?;
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_later_folder_change(&lane)
}

fn claim_saved_folder(root: &Path) -> TestResult<Vec<Value>> {
    let first = run_berth_with_session(root, &["claim", "tree:src", "--json"], "reader")?;
    saved_warnings(&first)
}

fn assert_later_folder_change(lane: &SavedLane) -> TestResult {
    let root = lane.root();
    commit_fixture_file(&lane.peer, "src/c.rs")?;
    hook_evidence_templates::advance_integration(root);
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/a.rs"), "old match\n")?;
    fs::write(root.join("src/c.rs"), "new match\n")?;
    let next = run_berth_with_session(root, &["drift", "--full", "--json"], "reader")?;
    let warnings = saved_warnings(&next)?;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["reservation_id"], lane.id);
    assert_eq!(warnings[0]["comparison"]["files"], json!(["src/c.rs"]));
    Ok(())
}

#[test]
fn a_folder_claim_names_only_the_changed_files_of_the_holder() -> TestResult {
    let lane = SavedLane::from_template(SAVED_FILE)?;
    let output = run_berth_with_session(lane.root(), &["claim", "tree:src", "--json"], "reader")?;
    let warnings = saved_warnings(&output)?;
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["reservation_id"], lane.id);
    assert_eq!(
        warnings[0]["comparison"],
        json!({"status":"changed","files":["src/a.rs"]})
    );
    let answer = json_output(&output)?;
    let blocks = required_array(&answer, "/presentation/blocks", "folder claim")?;
    assert!(
        blocks
            .iter()
            .any(|block| block["detail"].as_str().is_some_and(|line| {
                line.contains(&lane.id)
                    && line.contains("src/a.rs")
                    && !line.contains("src/b.rs")
                    && !line.contains("cargo-berth board")
            })),
        "{answer}"
    );
    Ok(())
}

#[test]
fn a_claim_warns_about_an_active_run_merged_without_a_checkpoint() -> TestResult {
    let (lane, id) = active_lane(LANDED_ACTIVE)?;
    assert_active_claim(lane.root(), &id)
}

#[test]
fn two_active_holders_each_warn_for_the_same_file() -> TestResult {
    let (lane, first) = active_lane(ACTIVE_LANE)?;
    let (_directory, spare) = add_worktree(&lane.repository, "spare")?;
    let second = hook_evidence_templates::claim_for_integration(&spare, "active.rs", "spare")?;
    hook_evidence_templates::land_active(lane.root())?;
    let claim = run_berth_with_session(lane.root(), &["claim", "active.rs", "--json"], "reader")?;
    let warnings = saved_warnings(&claim)?;
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    for id in [first, second] {
        assert_run_still_active(lane.root(), &id);
        assert!(
            warnings.iter().any(|warning| {
                warning["reservation_id"] == id
                    && warning["comparison"]["files"] == json!(["active.rs"])
            }),
            "{warnings:?}"
        );
    }
    Ok(())
}

#[test]
fn a_claim_warns_when_the_active_holder_has_two_reservations() -> TestResult {
    let (lane, id) = active_lane(ACTIVE_LANE)?;
    let active = IntegrationRepository::recorded_checkout(lane.root(), "active");
    let second = hook_evidence_templates::claim_for_integration(&active, "other.rs", "second")?;
    assert_ne!(second, id);
    hook_evidence_templates::land_active(lane.root())?;
    assert_active_claim(lane.root(), &id)?;
    assert_run_still_active(lane.root(), &second);
    Ok(())
}

fn change_other_files(root: &Path) -> TestResult {
    let active = IntegrationRepository::recorded_checkout(root, "active");
    fs::write(active.join("incoming.rs"), "changed\n")?;
    fs::write(active.join("untracked.rs"), "new\n")?;
    Ok(())
}

#[test]
fn a_claim_warns_when_the_active_holder_has_other_changes() -> TestResult {
    let (lane, id) = active_lane(LANDED_ACTIVE)?;
    change_other_files(lane.root())?;
    assert_active_claim(lane.root(), &id)
}

#[test]
fn bash_warns_when_the_active_holder_has_other_changes() -> TestResult {
    check_active_bash(change_other_files)
}

fn check_active_bash(after_landing: impl FnOnce(&Path) -> TestResult) -> TestResult {
    let (lane, id) = active_lane(ACTIVE_READER)?;
    let root = lane.root();
    let payload = begin_bash(root, "reader")?;
    hook_evidence_templates::land_active(root)?;
    after_landing(root)?;
    fs::write(root.join("active.rs"), "reader change\n")?;
    assert_saved_notice(&run_post_tool_use(root, &payload)?, &id, "active holder")?;
    assert_run_still_active(root, &id);
    Ok(())
}

fn check_active_landing(merge: impl FnOnce(&Path)) -> TestResult {
    let (lane, id) = active_lane(ACTIVE_READER)?;
    let active = IntegrationRepository::recorded_checkout(lane.root(), "active");
    commit_fixture_file(&active, "active.rs")?;
    merge(&lane.peer);
    hook_evidence_templates::advance_integration(lane.root());
    assert_active_warning(&active_drift(lane.root(), &id)?, &id);
    Ok(())
}

#[test]
fn drift_warns_after_a_squash_of_active_work() -> TestResult {
    check_active_landing(|peer| {
        GIT.run_without_hooks(peer, ["merge", "--squash", "active"]);
        GIT.run_without_hooks(peer, ["commit", "-qm", "squash"]);
    })
}

#[test]
fn drift_warns_after_a_cherry_pick_of_active_work() -> TestResult {
    check_active_landing(|peer| {
        commit_nothing(peer);
        GIT.run_without_hooks(peer, ["cherry-pick", "active"]);
    })
}

#[test]
fn drift_warns_after_a_merge_commit_of_active_work() -> TestResult {
    check_active_landing(|peer| {
        GIT.run_without_hooks(peer, ["merge", "--no-ff", "-m", "land", "active"]);
    })
}

#[test]
fn drift_warns_after_the_target_moves_beyond_active_work() -> TestResult {
    check_active_landing(|peer| {
        GIT.run_without_hooks(peer, ["merge", "--ff-only", "active"]);
        commit_nothing(peer);
    })
}

#[test]
fn a_claim_warns_at_the_new_name_after_main_renames_a_landed_file() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    fs::create_dir_all(root.join("src"))?;
    commit_fixture_file(root, "src/old.rs")?;
    GIT.run_without_hooks(root, ["branch", "integration"]);
    let (_directory, peer) = add_worktree(&repository, "peer")?;
    let id = hook_evidence_templates::claim_for_integration(&peer, "tree:src", HOLDER_SESSION)?;
    fs::write(peer.join("src/old.rs"), "holder change\n")?;
    GIT.run_without_hooks(&peer, ["commit", "-qam", "edit old file"]);
    hook_evidence_templates::advance_integration(root);

    GIT.run_without_hooks(root, ["mv", "src/old.rs", "src/new.rs"]);
    GIT.run_without_hooks(root, ["commit", "-qm", "rename on main"]);
    GIT.run_without_hooks(root, ["switch", "-qc", "reader"]);
    let claim = run_berth_with_session(root, &["claim", "src/new.rs", "--json"], "reader")?;
    let warnings = saved_warnings(&claim)?;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["reservation_id"], id);
    assert_eq!(warnings[0]["comparison"]["files"], json!(["src/new.rs"]));
    assert_run_still_active(root, &id);
    Ok(())
}

#[test]
fn a_claim_omits_a_target_file_unchanged_since_the_active_phase_start() -> TestResult {
    let lane = SavedLane::from_template(SAVED_WITH_SPARE)?;
    let root = lane.root();
    commit_fixture_file(&lane.peer, "active.rs")?;
    hook_evidence_templates::advance_integration(root);
    let spare = IntegrationRepository::recorded_checkout(root, "spare");
    GIT.run_without_hooks(&spare, ["reset", "--hard", "integration"]);
    let id = hook_evidence_templates::claim_for_integration(&spare, "active.rs", "spare")?;
    commit_nothing(&lane.peer);
    hook_evidence_templates::advance_integration(root);
    let claim = run_berth_with_session(root, &["claim", "active.rs", "--json"], "reader")?;
    assert_eq!(saved_warnings(&claim)?, Vec::<Value>::new());
    assert_run_still_active(root, &id);
    Ok(())
}

#[test]
fn a_claim_warns_after_the_merged_active_checkout_disappears() -> TestResult {
    let (lane, id) = active_lane(LANDED_ACTIVE)?;
    lane.refresh_extents()?;
    let root = lane.root();
    let active = IntegrationRepository::recorded_checkout(root, "active");
    let checkout = active
        .to_str()
        .ok_or_else(|| failure("invalid checkout path"))?;
    GIT.run_without_hooks(root, ["worktree", "remove", "--force", checkout]);
    assert_active_claim(root, &id)
}

fn assert_active_claim(root: &Path, id: &str) -> TestResult {
    let output = run_berth_with_session(root, &["claim", "active.rs", "--json"], "reader")?;
    let warnings = saved_warnings(&output)?;
    assert!(
        journal_events(root, "checkpoint")
            .iter()
            .all(|event| event["reservation_id"] != id)
    );
    assert_active_warning(&warnings, id);
    Ok(())
}

fn assert_active_warning(warnings: &[Value], id: &str) {
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["reservation_id"], id);
    assert_eq!(warnings[0]["comparison"]["files"], json!(["active.rs"]));
}

fn active_lane(template: LedgerTemplate) -> TestResult<(SavedLane, String)> {
    let lane = SavedLane::from_template(template)?;
    let id = lane.claim_id()?;
    Ok((lane, id))
}

fn assert_run_still_active(root: &Path, id: &str) {
    assert!(read_journal(root).iter().all(|event| {
        event["reservation_id"] != id || (event["op"] != "checkpoint" && event["op"] != "release")
    }));
}

#[test]
fn bash_warns_when_an_active_holder_lands_without_a_cover() -> TestResult {
    check_active_bash(|_| Ok(()))
}

#[test]
fn full_drift_warns_when_an_active_holder_lands_without_a_cover() -> TestResult {
    let (lane, id) = active_lane(ACTIVE_READER)?;
    hook_evidence_templates::land_active(lane.root())?;
    let warnings = active_drift(lane.root(), &id)?;
    assert_active_warning(&warnings, &id);
    Ok(())
}

#[test]
fn full_drift_warns_when_only_another_file_has_unmerged_work() -> TestResult {
    let (lane, id) = active_lane(ACTIVE_READER)?;
    let root = lane.root();
    let active = IntegrationRepository::recorded_checkout(root, "active");
    let widen = run_berth_with_session(
        &active,
        &["claim", "--reservation", &id, "other.rs", "--json"],
        "active",
    )?;
    require_success(&widen, "widen the active reservation")?;
    commit_fixture_file(&active, "other.rs")?;
    commit_fixture_file(&lane.peer, "active.rs")?;
    hook_evidence_templates::advance_integration(root);
    GIT.run_without_hooks(&active, ["switch", "--detach", "integration"]);
    let warnings = active_drift(root, &id)?;
    assert_active_warning(&warnings, &id);
    Ok(())
}

fn active_drift(root: &Path, id: &str) -> TestResult<Vec<Value>> {
    fs::write(root.join("active.rs"), "reader change\n")?;
    let drift = run_berth_with_session(root, &["drift", "--full", "--json"], "reader")?;
    let warnings = saved_warnings(&drift)?;
    assert_run_still_active(root, id);
    Ok(warnings)
}

#[test]
fn a_change_from_another_branch_can_name_the_active_holder() -> TestResult {
    let (lane, id) = active_lane(ACTIVE_LANE)?;
    let active = IntegrationRepository::recorded_checkout(lane.root(), "active");
    commit_nothing(&active);
    commit_fixture_file(&lane.peer, "active.rs")?;
    hook_evidence_templates::advance_integration(lane.root());
    assert_active_claim(lane.root(), &id)
}

#[test]
fn a_named_widen_warns_about_saved_work() -> TestResult {
    let lane = SavedLane::new()?;
    let id = claim_path(lane.root(), "seed.rs", "reader")?;
    let output = run_berth_with_session(
        lane.root(),
        &["claim", "--reservation", &id, "incoming.rs", "--json"],
        "reader",
    )?;
    assert_eq!(saved_warnings(&output)?[0]["reservation_id"], lane.id);
    assert_single_widen(lane.root(), "incoming.rs");
    Ok(())
}

#[test]
fn an_edit_in_an_unheld_file_warns_after_the_target_moves() -> TestResult {
    let lane = SavedLane::new()?;
    let root = lane.root();
    let edit = run_pre_tool_use(root, &edit_payload(root, "incoming.rs", Some("reader")))?;
    require_success(&edit, "edit")?;
    let notice: Value = from_slice(&edit.stdout)?;
    let context = edit_context(&notice)?;
    assert!(context.contains(&lane.id), "{context}");
    assert_eq!(notice["systemMessage"], SAVED_WORK_SUMMARY);
    for words in [
        "WARNING",
        &format!("The files differ between integration and {TRUNK_BRANCH}."),
        "cargo-berth could not confirm a cover for this work",
    ] {
        assert!(context.contains(words), "{context}");
    }
    Ok(())
}

#[test]
fn an_edit_reports_saved_work_and_a_mapping_failure_once_each() -> TestResult {
    let lane = SavedLane::from_template(SAVED_FILE)?;
    let root = lane.root();
    let mapping = root.join(SESSION_MAPPING_PATH);
    if mapping.is_file() {
        fs::remove_file(&mapping)?;
    }
    fs::create_dir(mapping)?;
    let edit = run_pre_tool_use(root, &edit_payload(root, "src/a.rs", Some("reader")))?;
    require_success(&edit, "edit with two notices")?;
    let notice = json_output(&edit)?;
    let context = edit_context(&notice)?;
    assert_eq!(
        notice["systemMessage"],
        format!("{MAPPING_SUMMARY}\n{SAVED_WORK_SUMMARY}")
    );
    for text in [
        &format!("WARNING: src/a.rs also changed in reservation {}", lane.id),
        MAPPING_FAILURE,
    ] {
        assert_eq!(context.matches(text).count(), 1, "{notice}");
        assert_eq!(
            String::from_utf8_lossy(&edit.stdout).matches(text).count(),
            1
        );
    }
    Ok(())
}

#[test]
fn a_bash_commit_warns_about_saved_work() -> TestResult {
    let lane = SavedLane::with_bash_baseline()?;
    let root = lane.root();
    let payload = bash_payload(root, "reader");
    fs::write(root.join("incoming.rs"), "reader change\n")?;
    GIT.run_without_hooks(root, ["add", "incoming.rs"]);
    GIT.run_without_hooks(root, ["commit", "-qm", "reader"]);
    assert_saved_notice(&run_post_tool_use(root, &payload)?, &lane.id, "Bash commit")
}

fn assert_saved_notice(output: &Output, id: &str, case: &str) -> TestResult {
    require_success(output, case)?;
    let feedback = hook_feedback(output, HookResponseEvent::PostToolUse, case)?;
    assert!(
        feedback
            .additional_context
            .contains(&format!("reservation {id} of")),
        "{case} {feedback:?}"
    );
    Ok(())
}

#[test]
fn a_managed_commit_leaves_the_warning_for_bash() -> TestResult {
    let lane = SavedLane::with_bash_baseline()?;
    let root = lane.root();
    let payload = bash_payload(root, "reader");
    assert!(root.join(".git/hooks/post-commit").is_file());
    fs::write(root.join("incoming.rs"), "reader change\n")?;
    fs::write(root.join("extra.rs"), "widen the reservation\n")?;
    GIT.run_without_hooks(root, ["add", "incoming.rs", "extra.rs"]);
    let committed = GIT.output_with_environment(
        root,
        &["commit", "-qm", "reader"],
        "CARGO_BERTH_EXECUTABLE",
        BERTH_EXECUTABLE,
    );
    require_success(&committed, "managed commit")?;
    assert_single_widen(root, "extra.rs");
    let record = root.join(REPOSITORY_TOLD_RECORD_PATH);
    if record.try_exists()? {
        assert!(!fs::read_to_string(&record)?.contains("uncovered_work "));
    }
    assert_saved_notice(
        &run_post_tool_use(root, &payload)?,
        &lane.id,
        "after managed commit",
    )?;
    assert!(fs::read_to_string(record)?.contains("uncovered_work "));
    Ok(())
}

#[test]
fn bash_warns_after_an_edit_to_a_held_file() -> TestResult {
    let lane = SavedLane::with_held_file()?;
    let root = lane.root();
    let payload = begin_bash(root, "reader")?;
    let edit = edit_payload(root, "incoming.rs", Some("reader"));
    let (_, commands) = trace_saved_hook(root, "pre-tool-use", &edit)?;
    assert_eq!(commands, "", "held edit");
    fs::write(root.join("incoming.rs"), "edit\n")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_saved_notice(&output, &lane.id, "held edit")?;
    let notice: Value = from_slice(&output.stdout)?;
    assert_eq!(notice["systemMessage"], SAVED_WORK_SUMMARY);
    Ok(())
}

#[test]
fn bash_warns_for_a_held_rewrite_after_the_target_moves() -> TestResult {
    let repository = HELD_BEFORE_CHECKPOINT.instantiate();
    let root = repository.path();
    fs::write(root.join("incoming.rs"), "before\n")?;
    let payload = begin_bash(root, "reader")?;
    let id = hook_evidence_templates::finish_held_lane(root)?;
    fs::write(root.join("incoming.rs"), "after\n")?;
    let output = run_post_tool_use(root, &payload)?;
    assert_saved_notice(&output, &id, "dirty rewrite")
}

#[test]
fn full_drift_keeps_the_warning_in_the_payload_and_the_presentation() -> TestResult {
    let lane = SavedLane::with_held_file()?;
    let root = lane.root();
    fs::write(root.join("incoming.rs"), "reader change\n")?;
    let output = run_berth_with_session(root, &["drift", "--full", "--json"], "reader")?;
    assert_eq!(saved_warnings(&output)?[0]["reservation_id"], lane.id);
    let answer = json_output(&output)?;
    let blocks = required_array(&answer, "/presentation/blocks", "full drift")?;
    assert!(
        blocks.iter().any(|block| block["detail"]
            .as_str()
            .is_some_and(|text| text.contains(&lane.id) && text.contains("incoming.rs"))),
        "{answer}"
    );
    let repeat = || run_berth_with_session(root, &["drift", "--full", "--json"], "reader");
    assert_eq!(saved_warnings(&repeat()?)?, [] as [Value; 0]);
    expire_saved_notice(root, &lane.id)?;
    assert_eq!(saved_warnings(&repeat()?)?[0]["reservation_id"], lane.id);
    Ok(())
}

#[test]
fn a_check_omits_unrelated_files_and_work_already_in_head() -> TestResult {
    let lane = SavedLane::new()?;
    let root = lane.root();
    let outside = run_berth_with_session(root, &["check", "outside.rs", "--json"], "reader")?;
    assert_eq!(saved_warnings(&outside)?, [] as [Value; 0], "outside");
    GIT.run_without_hooks(root, ["merge", "--ff-only", "peer"]);
    commit_nothing(root);
    let included = run_berth_with_session(root, &["check", "incoming.rs", "--json"], "reader")?;
    assert_eq!(saved_warnings(&included)?, [] as [Value; 0], "ancestor");
    Ok(())
}

#[test]
fn the_holder_gets_no_warning_for_its_own_saved_work() -> TestResult {
    let claim = SavedLane::from_template(RESET_HOLDER)?;
    assert_eq!(
        saved_warnings(&claim_incoming(&claim.peer, "next")?)?,
        [] as [Value; 0]
    );
    Ok(())
}

#[test]
fn the_holder_gets_no_edit_or_bash_warning_for_its_own_saved_work() -> TestResult {
    let lane = SavedLane::from_template(RESET_HOLDER)?;
    // The foreign claim requires observation. The local checkpoint prevents a disjoint edit proof.
    claim_path(lane.root(), "seed.rs", "reader")?;
    let edit = edit_payload(&lane.peer, "incoming.rs", Some("next"));
    let answer = run_pre_tool_use(&lane.peer, &edit)?;
    require_success(&answer, "holder edit")?;
    assert!(
        !String::from_utf8_lossy(&answer.stdout).contains("WARNING"),
        "{answer:?}"
    );
    assert!(journal_events(lane.root(), "claim").iter().any(|event| {
        event["reservation_id"] != lane.id && event["scopes"][0]["path"] == "incoming.rs"
    }));
    let payload = begin_bash(&lane.peer, "next")?;
    fs::write(lane.peer.join("incoming.rs"), "holder edit\n")?;
    let bash = run_post_tool_use(&lane.peer, &payload)?;
    require_success(&bash, "holder Bash call")?;
    assert!(
        !String::from_utf8_lossy(&bash.stdout).contains(&format!("reservation {} of", lane.id)),
        "{bash:?}"
    );
    Ok(())
}

#[test]
fn a_claim_omits_work_that_the_trunk_has() -> TestResult {
    let lane = SavedLane::new()?;
    GIT.run_without_hooks(lane.root(), ["branch", "-f", TRUNK_BRANCH, "peer"]);
    assert_eq!(
        saved_warnings(&claim_incoming(lane.root(), "reader")?)?,
        [] as [Value; 0]
    );
    Ok(())
}

#[test]
fn a_confirmed_cover_protects_the_file_without_a_warning() -> TestResult {
    let lane = SavedLane::new()?;
    fs::write(lane.peer.join("unfinished.rs"), "still editing\n")?;
    let (_directory, cover) = add_worktree(&lane.repository, "cover")?;
    GIT.run_without_hooks(&cover, ["switch", "integration"]);
    lane.refresh_extents()?;
    let output = run_berth(lane.root(), &["board", "--json"])?;
    require_success(&output, "confirm the cover")?;
    let board = json_output(&output)?;
    let saved = reservation_row(&board, &lane.id);
    assert_eq!(saved["lifecycle"]["stage"], "outstanding", "{board}");
    assert_eq!(
        saved["merge_extent"]["scopes"],
        json!([{"kind":"file","path":"unfinished.rs"}]),
        "{board}"
    );
    let event = journal_events(lane.root(), "claim")
        .into_iter()
        .find(|event| event["source"]["kind"] == "cover")
        .ok_or_else(|| failure("missing cover claim"))?;
    let id = required_string(&event, "/reservation_id", "cover claim")?;
    let row = reservation_row(&board, id);
    assert_eq!(row["lifecycle"]["stage"], "active", "{board}");
    assert_eq!(row["source"]["covered_branch"], "refs/heads/integration");
    assert_eq!(row["merge_extent"]["status"], "protected", "{board}");
    assert_eq!(
        row["merge_extent"]["key"]["head"],
        git_revision(lane.root(), "integration")?
    );
    assert!(
        required_array(&board, "/payload/data/alerts/entries", "cover")?
            .iter()
            .all(|alert| alert["kind"] != "target_uncovered"),
        "{board}"
    );
    let output = run_berth_with_session(
        lane.root(),
        &[
            "claim",
            "incoming.rs",
            "--after",
            id,
            "--overlap-why",
            "integrate the cover first",
            "--json",
        ],
        "reader",
    )?;
    claimed_reservation_id(&output)?;
    assert_eq!(saved_warnings(&output)?, [] as [Value; 0]);
    Ok(())
}

fn replace_trunk_history(root: &Path) -> TestResult {
    let unrelated = GIT.stdout(root, ["commit-tree", "HEAD^{tree}", "-m", "unrelated"]);
    fs::write(
        root.join(TRUNK_REFERENCE_PATH),
        format!("{}\n", unrelated.trim()),
    )?;
    Ok(())
}

fn switch_to_unrelated_trunk(root: &Path) -> TestResult {
    replace_trunk_history(root)?;
    GIT.run_without_hooks(root, ["reset", "--hard", TRUNK_BRANCH]);
    Ok(())
}

#[test]
fn a_stale_scan_repeats_a_failed_warning_comparison() -> TestResult {
    let lane = SavedLane::new()?;
    let root = lane.root();
    switch_to_unrelated_trunk(root)?;
    let first = saved_warnings(&claim_incoming(root, "reader")?)?;
    assert_eq!(first[0]["comparison"]["status"], "failed");
    age_reservations(root, &[&lane.id])?;
    clear_saved_merges(root)?;
    let failures: Vec<Value> = from_slice(&fs::read(root.join(FAILED_MERGES_PATH))?)?;
    let trunk = git_revision(root, TRUNK_BRANCH)?;
    let target = git_revision(root, "integration")?;
    assert!(
        failures.iter().any(|entry| {
            entry["comparison"]["ours"] == trunk
                && entry["comparison"]["theirs"] == target
                && entry["warning"].is_array()
        }),
        "{failures:?}"
    );
    let traces = TempDir::new()?;
    let trace = traces.path().join("commands");
    let board = capture_git_trace(
        berth_command(BERTH_EXECUTABLE)
            .current_dir(root)
            .args(["board", "--json"])
            .env_remove("CARGO_BERTH_RUN")
            .env_remove(SESSION_ENVIRONMENT),
        &trace,
    )?;
    require_success(&board, "stale scan")?;
    assert_target_comparisons(&fs::read_to_string(trace)?, 1);
    let answer = json_output(&board)?;
    let entries = required_array(&answer, "/payload/data/alerts/entries", "stale scan")?;
    assert!(
        entries.iter().any(
            |entry| entry["kind"] == "target_uncovered" && entry.to_string().contains(&lane.id)
        ),
        "{answer}"
    );
    Ok(())
}

#[test]
fn a_second_holder_with_the_same_checkpoint_does_not_hide_a_failed_comparison() -> TestResult {
    let lane = SavedLane::from_template(SAVED_WITH_SPARE)?;
    let root = lane.root();
    let second = IntegrationRepository::recorded_checkout(root, "spare");
    let other_target = root.join(".git/refs/heads/other-target");
    let trunk = GIT.stdout(root, ["rev-parse", TRUNK_BRANCH]);
    fs::write(&other_target, format!("{}\n", trunk.trim()))?;
    let claim = run_berth_with_session(
        &second,
        &["claim", "incoming.rs", "--target", "other-target", "--json"],
        "second",
    )?;
    let id = claimed_reservation_id(&claim)?;
    GIT.run_without_hooks(&second, ["reset", "--hard", "peer"]);
    assert_reservation_open(&run_berth_with_session(
        &second,
        &["release", &id, "--json"],
        "second",
    )?);
    let checkpoints = journal_events(root, "checkpoint");
    assert_eq!(checkpoints.len(), 2, "{checkpoints:?}");
    assert_eq!(
        checkpoints[1]["protected_tip"],
        checkpoints[0]["protected_tip"]
    );
    replace_trunk_history(root)?;
    // Only the second target joins the two histories. The reader has the shared checkpoint.
    let joined = GIT.stdout(
        root,
        [
            "commit-tree",
            "peer^{tree}",
            "-p",
            TRUNK_BRANCH,
            "-p",
            "peer",
            "-m",
            "joined",
        ],
    );
    fs::write(other_target, format!("{}\n", joined.trim()))?;
    GIT.run_without_hooks(root, ["reset", "--hard", "other-target"]);
    clear_saved_merges(root)?;
    let warnings = saved_warnings(&claim_incoming(root, "reader")?)?;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["reservation_id"], lane.id);
    assert_eq!(warnings[0]["comparison"]["status"], "failed");
    let record: Value = serde_json::from_slice(&fs::read(root.join(SAVED_MERGES_PATH))?)?;
    let saved = record["answers"].as_array().ok_or("missing answers")?;
    let lists: Vec<Vec<usize>> = serde_json::from_value(record["lists"].clone())?;
    let paths: Vec<String> = serde_json::from_value(record["paths"].clone())?;
    let trunk = GIT.stdout(root, ["rev-parse", TRUNK_BRANCH]);
    assert!(
        saved.iter().any(|entry| {
            entry["comparison"]["ours"] == trunk.trim()
                && entry["comparison"]["theirs"] == joined.trim()
                && entry["list"]
                    .as_u64()
                    .and_then(|number| usize::try_from(number).ok())
                    .is_some_and(|list| matches!(lists[list].as_slice(), [path] if paths[*path] == "incoming.rs"))
        }),
        "{saved:?}"
    );
    Ok(())
}

#[test]
fn a_failed_target_comparison_warns_with_its_error() -> TestResult {
    let lane = SavedLane::new()?;
    let root = lane.root();
    switch_to_unrelated_trunk(root)?;
    let output = claim_incoming(root, "reader")?;
    let answer = json_output(&output)?;
    let blocks = required_array(&answer, "/presentation/blocks", "failed comparison")?;
    let detail = blocks
        .iter()
        .filter_map(|block| block["detail"].as_str())
        .find(|line| line.contains(&lane.id) && line.contains("WARNING"))
        .ok_or_else(|| failure(format!("missing warning in {answer}")))?;
    assert_eq!(detail.lines().count(), 1, "{detail}");
    assert!(
        detail.contains(&format!("cannot compare integration with {TRUNK_BRANCH}")),
        "{detail}"
    );
    assert!(
        !detail.contains("also changed") && !detail.contains("work is on"),
        "{detail}"
    );
    let warnings = saved_warnings(&output)?;
    assert_eq!(warnings[0]["reservation_id"], lane.id);
    let comparison = &warnings[0]["comparison"];
    assert_eq!(comparison["status"], "failed");
    assert_eq!(
        comparison["scopes"],
        json!([{"path":"incoming.rs","kind":"file"}])
    );
    let error = required_string(comparison, "/error", "comparison")?;
    assert!(!error.is_empty() && error.lines().count() == 1, "{error}");
    assert!(detail.contains(error), "{detail}");
    fs::write(root.join("incoming.rs"), "reader change\n")?;
    let (again, commands) = trace_saved_work(root, &["drift", "--full", "--json"])?;
    assert!(again.is_empty(), "{again:?}");
    assert_target_comparisons(&commands, 0);
    expire_saved_notice(root, &lane.id)?;
    let (repeated, commands) = trace_saved_work(root, &["drift", "--full", "--json"])?;
    assert_target_comparisons(&commands, 0);
    assert_eq!(repeated[0]["comparison"]["error"], error);
    clear_saved_merges(root)?;
    let (uncertain, commands) = trace_saved_work_with(
        root,
        &["drift", "--full", "--json"],
        &[("GIT_ATTR_NOSYSTEM", "1")],
    )?;
    assert!(uncertain.is_empty(), "{uncertain:?}");
    assert_target_comparisons(&commands, 1);
    GIT.run_without_hooks(root, ["branch", "-f", TRUNK_BRANCH, "peer^"]);
    GIT.run_without_hooks(root, ["reset", "--mixed", TRUNK_BRANCH]);
    let recovered = run_berth_with_session(root, &["drift", "--full", "--json"], "reader")?;
    assert_eq!(
        saved_warnings(&recovered)?[0]["comparison"]["files"],
        json!(["incoming.rs"])
    );
    Ok(())
}

#[test]
fn a_refused_claim_leaves_the_warning_for_the_next_claim() -> TestResult {
    let lane = SavedLane::from_template(BUSY_SPARE)?;
    let root = lane.root();
    let blocker = IntegrationRepository::recorded_checkout(root, "spare");
    fs::write(blocker.join("busy.rs"), "busy")?;
    let refused = run_berth_with_session(
        root,
        &["claim", "incoming.rs", "busy.rs", "--json"],
        "reader",
    )?;
    let answer = json_output(&refused)?;
    assert_eq!(answer["status"], "blocked_by_overlap", "{answer}");
    assert_eq!(
        saved_warnings(&claim_incoming(root, "reader")?)?[0]["reservation_id"],
        lane.id
    );
    Ok(())
}

/// The command runner closes stdin. The shell opens the hook payload for the executable.
fn trace_saved_hook(root: &Path, hook: &str, payload: &Value) -> TestResult<(Output, String)> {
    let directory = TempDir::new()?;
    let input = directory.path().join("payload.json");
    let trace = directory.path().join("commands");
    fs::write(&input, to_vec(payload)?)?;
    let output = capture_git_trace(
        berth_command("/bin/sh")
            .args([
                "-c",
                "exec \"$1\" hook \"$2\" < \"$3\"",
                "sh",
                BERTH_EXECUTABLE,
                hook,
            ])
            .arg(input)
            .current_dir(root)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove(SESSION_ENVIRONMENT),
        &trace,
    )?;
    require_success(&output, hook)?;
    // The command summary omits Git processes without the optional lock flag.
    let events = trace.with_extension("events");
    if hook == "pre-tool-use" && events.try_exists()? {
        for line in fs::read_to_string(events)?.lines() {
            let event: Value = from_str(line)?;
            assert_ne!(event["event"], "start", "{event}");
        }
    }
    Ok((output, fs::read_to_string(trace)?))
}

fn assert_target_comparisons(commands: &str, expected: usize) {
    assert_eq!(
        commands
            .lines()
            .filter(|line| line.starts_with("merge-tree "))
            .count(),
        expected,
        "{commands}"
    );
}

fn assert_repeated_saved_check(root: &Path) -> TestResult {
    let args = ["drift", "--full", "--json"];
    let (first, _) = trace_saved_work(root, &args)?;
    assert!(first.is_empty(), "{first:?}");
    let (again, commands) = trace_saved_work(root, &args)?;
    assert!(again.is_empty(), "{again:?}");
    assert_target_comparisons(&commands, 0);
    Ok(())
}

/// Prepare the merge extents separately so the trace counts only the warning comparison.
fn check_new_reader_commits(lane: &SavedLane) -> TestResult {
    let root = lane.root();
    commit_nothing(root);
    let claim = run_berth_with_session(root, &["claim", "active.rs", "--json"], "reader")?;
    assert_eq!(saved_warnings(&claim)?, [] as [Value; 0]);
    for change in ["second", "third"] {
        commit_nothing(root);
        fs::write(root.join("active.rs"), change)?;
        lane.refresh_extents()?;
        let (warnings, commands) = trace_saved_work(root, &["drift", "--full", "--json"])?;
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_target_comparisons(&commands, 0);
    }
    Ok(())
}

#[test]
fn new_reader_commits_above_the_target_need_no_warning_merge() -> TestResult {
    let lane = SavedLane::from_template(LANDED_ACTIVE)?;
    GIT.run_without_hooks(lane.root(), ["merge", "--ff-only", "integration"]);
    check_new_reader_commits(&lane)
}

#[test]
fn new_reader_commits_need_no_merge_when_the_phase_started_with_the_file() -> TestResult {
    let lane = SavedLane::from_template(SAVED_WITH_SPARE)?;
    commit_fixture_file(&lane.peer, "active.rs")?;
    hook_evidence_templates::advance_integration(lane.root());
    let spare = IntegrationRepository::recorded_checkout(lane.root(), "spare");
    GIT.run_without_hooks(&spare, ["reset", "--hard", "integration"]);
    hook_evidence_templates::claim_for_integration(&spare, "active.rs", "spare")?;
    check_new_reader_commits(&lane)
}

#[test]
fn a_divergent_reader_still_merges_and_warns_for_the_changed_file() -> TestResult {
    let (lane, id) = active_lane(LANDED_ACTIVE)?;
    let root = lane.root();
    // The first claim saves the trunk comparison before HEAD moves.
    assert_active_claim(root, &id)?;
    commit_nothing(root);
    fs::write(root.join("active.rs"), "reader change\n")?;
    lane.refresh_extents()?;
    expire_saved_notice(root, &id)?;
    let head = GIT.stdout(root, ["rev-parse", "HEAD"]);
    let target = GIT.stdout(root, ["rev-parse", "integration"]);
    let trunk = GIT.stdout(root, ["rev-parse", TRUNK_BRANCH]);
    let has_pair = |saved: &[Value], base: &str| {
        saved.iter().any(|entry| {
            entry["comparison"]["ours"] == base.trim()
                && entry["comparison"]["theirs"] == target.trim()
        })
    };
    let file = root.join(SAVED_MERGES_PATH);
    let before = saved_answers(&file)?;
    assert!(has_pair(&before, &trunk), "{before:?}");
    assert!(!has_pair(&before, &head), "{before:?}");
    let (warnings, commands) = trace_saved_work(root, &["drift", "--full", "--json"])?;
    assert_active_warning(&warnings, &id);
    assert_target_comparisons(&commands, 1);
    let after = saved_answers(&file)?;
    assert!(has_pair(&after, &head), "{after:?}");
    Ok(())
}

#[test]
fn an_unchanged_file_in_a_saved_folder_needs_no_second_comparison() -> TestResult {
    let lane = SavedLane::from_template(SAVED_FOLDER)?;
    let root = lane.root();
    claim_path(root, "src/c.rs", "reader")?;
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("src/c.rs"), "reader change\n")?;
    assert_repeated_saved_check(root)
}

#[test]
fn identical_work_after_a_squash_needs_no_warning_or_second_merge() -> TestResult {
    let lane = SavedLane::with_held_file()?;
    let root = lane.root();
    GIT.run_without_hooks(root, ["merge", "--squash", "peer"]);
    GIT.run_without_hooks(root, ["commit", "-qm", "squashed work"]);
    fs::write(root.join("incoming.rs"), "reader change\n")?;
    assert_repeated_saved_check(root)
}

fn rename_incoming(root: &Path) {
    GIT.run_without_hooks(root, ["mv", "incoming.rs", "intermediate.rs"]);
    GIT.run_without_hooks(root, ["mv", "intermediate.rs", "Incoming.rs"]);
    GIT.run_without_hooks(root, ["commit", "-qm", "change case"]);
}

#[test]
fn a_case_only_trunk_rename_keeps_the_conflict_with_the_reader() -> TestResult {
    let lane = SavedLane::new()?;
    let root = lane.root();
    GIT.run_without_hooks(root, ["config", "core.ignorecase", "true"]);
    GIT.run_without_hooks(root, ["merge", "--ff-only", "peer"]);
    let (_directory, renamed) = add_worktree(&lane.repository, "renamed")?;
    rename_incoming(&renamed);
    GIT.run_without_hooks(root, ["branch", "-f", TRUNK_BRANCH, "renamed"]);
    for (checkout, text) in [(root, "reader\n"), (lane.peer.as_path(), "holder\n")] {
        fs::write(checkout.join("incoming.rs"), text)?;
        GIT.run_without_hooks(checkout, ["commit", "-qam", "edit incoming"]);
    }
    hook_evidence_templates::advance_integration(root);
    let claim = claim_incoming(root, "reader")?;
    let warnings = saved_warnings(&claim)?;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["comparison"]["files"], json!(["Incoming.rs"]));
    Ok(())
}

#[test]
fn a_told_file_skips_the_merge_with_uncertain_settings() -> TestResult {
    for changed_case in [false, true] {
        let lane = SavedLane::with_held_file()?;
        let root = lane.root();
        if changed_case {
            GIT.run_without_hooks(root, ["config", "core.ignorecase", "true"]);
            rename_incoming(&lane.peer);
            hook_evidence_templates::advance_integration(root);
        }
        fs::write(root.join("incoming.rs"), "reader change\n")?;
        let args = ["drift", "--full", "--json"];
        let first = run_berth_with_session(root, &args, "reader")?;
        let warnings = saved_warnings(&first)?;
        assert_eq!(warnings[0]["reservation_id"], lane.id);
        if changed_case {
            assert_eq!(warnings[0]["comparison"]["files"], json!(["Incoming.rs"]));
        }
        clear_saved_merges(root)?;
        let (warnings, commands) =
            trace_saved_work_with(root, &args, &[("GIT_ATTR_NOSYSTEM", "1")])?;
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_target_comparisons(&commands, 0);
    }
    Ok(())
}

#[test]
fn an_unrelated_checkpoint_starts_no_merge_for_a_bash_write() -> TestResult {
    let lane = SavedLane::new()?;
    let root = lane.root();
    claim_path(root, "seed.rs", "reader")?;
    lane.refresh_extents()?;
    let payload = begin_bash(root, "reader")?;
    fs::write(root.join("seed.rs"), "unrelated write\n")?;
    let (output, commands) = trace_saved_hook(root, "post-tool-use", &payload)?;
    assert_target_comparisons(&commands, 0);
    assert_quiet_post_tool_use(&output)
}

#[test]
fn a_held_rewrite_warns_only_in_the_worktree_that_just_claimed_the_file() -> TestResult {
    let lane = SavedLane::with_held_file()?;
    let root = lane.root();
    lane.refresh_extents()?;
    let payload = begin_bash(root, "reader")?;
    fs::write(root.join("incoming.rs"), "first write\n")?;
    clear_saved_merges(root)?;
    let (first, commands) = trace_saved_hook(root, "post-tool-use", &payload)?;
    assert_target_comparisons(&commands, 1);
    assert_saved_notice(&first, &lane.id, "first write")?;
    fs::write(root.join("incoming.rs"), "another write\n")?;
    let (second, commands) = trace_saved_hook(root, "post-tool-use", &payload)?;
    assert_target_comparisons(&commands, 0);
    assert_quiet_post_tool_use(&second)?;
    fs::remove_file(root.join("incoming.rs"))?;
    let (_directory, other) = add_worktree(&lane.repository, "other")?;
    let payload = begin_bash(&other, "other")?;
    let claims = journal_events(root, "claim").len();
    fs::write(other.join("incoming.rs"), "first write\n")?;
    let claimed = run_post_tool_use(&other, &payload)?;
    require_success(&claimed, "first touch in the second worktree")?;
    assert_eq!(journal_events(root, "claim").len(), claims + 1);
    assert!(
        !String::from_utf8_lossy(&claimed.stdout).contains(&format!("reservation {} of", lane.id))
    );
    fs::write(other.join("incoming.rs"), "another write\n")?;
    let (untold, commands) = trace_saved_hook(&other, "post-tool-use", &payload)?;
    assert_target_comparisons(&commands, 0);
    assert_saved_notice(&untold, &lane.id, "second worktree")
}

#[test]
fn two_saved_reservations_share_one_target_comparison() -> TestResult {
    let lane = SavedLane::from_template(TWO_SAVED_RESERVATIONS)?;
    let root = lane.root();
    let second = SavedLane::checkpoint_id(root, 1)?;
    clear_saved_merges(root)?;
    let (warnings, commands) =
        trace_saved_work(root, &["claim", "incoming.rs", "other.rs", "--json"])?;
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    for id in [&lane.id, &second] {
        assert!(
            warnings
                .iter()
                .any(|warning| warning["reservation_id"] == id.as_str()),
            "{id}"
        );
    }
    assert_target_comparisons(&commands, 1);
    Ok(())
}

fn age_reservations(root: &Path, ids: &[&str]) -> TestResult {
    let events = read_journal(root);
    let mut journal = File::create(root.join(JOURNAL_PATH))?;
    for mut event in events {
        if (event["op"] == "claim" || event["op"] == "checkpoint")
            && ids.iter().any(|id| event["reservation_id"] == *id)
        {
            event["at"] = json!("2020-01-01T00:00:00.000Z");
        }
        writeln!(journal, "{event}")?;
    }
    drop(journal);
    for cache in ["reservations.json", "replay-checkpoint.json"] {
        let path = root.join(".git/cargo-berth").join(cache);
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[test]
fn capacity_recovery_warns_about_a_fresh_active_holder() -> TestResult {
    let (lane, id) = active_lane(ACTIVE_LANE)?;
    let root = lane.root();
    let (_spare_directory, spare) = add_worktree(&lane.repository, "spare")?;
    let stale = claim_path(&spare, "spare.rs", "spare")?;
    age_reservations(root, &[&stale])?;
    hook_evidence_templates::land_active(root)?;
    fs::write(
        root.join(CONFIGURATION_PATH),
        format!("trunk = \"{TRUNK_BRANCH}\"\nmaximum_reservations = 2\n"),
    )?;
    let claim = run_berth_with_session(root, &["claim", "active.rs", "--json"], "reader")?;
    assert_eq!(saved_warnings(&claim)?[0]["reservation_id"], id);
    assert!(
        journal_events(root, "release")
            .iter()
            .any(|event| event["reservation_id"] == stale)
    );
    assert_run_still_active(root, &id);
    Ok(())
}

#[test]
fn an_edit_summarizes_two_automatic_releases_once() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_first_directory, first) = add_worktree(&repository, "first")?;
    let (_second_directory, second) = add_worktree(&repository, "second")?;
    let first_id = claim_path(&first, "first.rs", "first")?;
    let second_id = claim_path(&second, "second.rs", "second")?;
    age_reservations(root, &[&first_id, &second_id])?;
    fs::write(
        root.join(CONFIGURATION_PATH),
        format!("trunk = \"{TRUNK_BRANCH}\"\nmaximum_reservations = 2\n"),
    )?;
    let edit = run_pre_tool_use(root, &edit_payload(root, "free.rs", Some("reader")))?;
    require_success(&edit, "edit at capacity")?;
    let notice = json_output(&edit)?;
    let context = edit_context(&notice)?;
    assert_eq!(
        notice["systemMessage"],
        "cargo-berth released a reservation automatically."
    );
    for id in [first_id, second_id] {
        assert!(
            context.contains(&format!("Automatically released reservation {id}:")),
            "{notice}"
        );
    }
    Ok(())
}

#[test]
fn a_claim_reuses_the_comparison_that_kept_a_stale_checkpoint_open() -> TestResult {
    let lane = SavedLane::from_template(BUSY_SPARE)?;
    let root = lane.root();
    let stale = lane.claim_id()?;
    age_reservations(root, &[&lane.id, &stale])?;
    fs::write(
        root.join(CONFIGURATION_PATH),
        format!("trunk = \"{TRUNK_BRANCH}\"\nmaximum_reservations = 1\n"),
    )?;
    clear_saved_merges(root)?;
    let (warnings, commands) = trace_saved_work(root, &["claim", "incoming.rs", "--json"])?;
    assert!(
        journal_events(root, "release")
            .iter()
            .any(|event| event["reservation_id"] == stale)
    );
    assert_eq!(warnings[0]["reservation_id"], lane.id);
    assert_target_comparisons(&commands, 1);
    Ok(())
}

#[test]
fn the_small_state_reports_only_the_landed_lane_without_a_checkout() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let (_directory, peer) = add_worktree(&repository, "peer")?;
    GIT.run_without_hooks(root, ["branch", "integration", TRUNK_BRANCH]);
    let subject = checkpoint_for_integration(&peer)?;
    let own = hook_evidence_templates::claim_for_integration(root, "seed.rs", "reader")?;
    save_state(root)?;
    GIT.run_without_hooks(root, ["branch", "-f", "integration", "peer"]);
    let payload = bash_payload(&peer, HOLDER_SESSION);
    let output = answer_from_both_states(root, &peer, &payload, FirstAnswer::SmallStateAlone)?;
    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "uncovered target")?;
    assert!(
        feedback.additional_context.contains(&subject),
        "{feedback:?}"
    );
    assert!(!feedback.additional_context.contains(&own), "{feedback:?}");
    Ok(())
}

#[test]
fn only_the_landed_lane_waits_when_the_checkout_is_ahead() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let (_directory, peer) = add_worktree(&repository, "peer")?;
    let (_checkout, integration) = add_worktree(&repository, "integration")?;
    let landed = checkpoint_for_integration(&peer)?;
    let unfinished = hook_evidence_templates::claim_for_integration(root, "seed.rs", "reader")?;
    dirty_source(root, "seed.rs")?;
    GIT.run_without_hooks(&integration, ["branch", "--set-upstream-to=peer"]);
    GIT.run_without_hooks(&integration, ["merge", "--quiet", "--ff-only", "peer"]);
    commit_nothing(&integration);

    let reader = run_post_tool_use(root, &bash_payload(root, "reader"))?;
    require_success(&reader, "unfinished lane")?;
    assert!(
        !str::from_utf8(&reader.stdout)?.contains("Target integration"),
        "{reader:?}"
    );
    let holder = run_post_tool_use(&peer, &bash_payload(&peer, HOLDER_SESSION))?;
    require_success(&holder, "landed lane")?;
    let feedback = hook_feedback(&holder, HookResponseEvent::PostToolUse, "landed lane")?;
    assert!(
        feedback.additional_context.contains(&landed),
        "{feedback:?}"
    );
    assert!(
        feedback.additional_context.contains("judged tip"),
        "{feedback:?}"
    );
    assert!(
        !feedback.additional_context.contains(&unfinished),
        "{feedback:?}"
    );

    let output = run_berth(root, &["board", "--json"])?;
    require_success(&output, "board")?;
    let board = json_output(&output)?;
    let alerts = required_array(&board, "/payload/data/alerts/entries", "board")?;
    let waiting = alerts
        .iter()
        .filter(|entry| entry["kind"] == "target_uncovered")
        .map(|entry| &entry["waiting_reservations"])
        .collect::<Vec<_>>();
    assert_eq!(waiting, [&json!([landed])], "{board}");
    Ok(())
}

#[test]
fn the_small_state_agrees_on_an_unavailable_merge_extent_of_another_worktree() -> TestResult {
    let repository = REWRITTEN_TRUNK_LOST_EVIDENCE.instantiate();
    let root = repository.path();
    let worktrees = TempDir::new()?;
    let (holder, subject) = observed_merge_holder(&repository, worktrees.path())?;
    let (_directory, reader) = add_worktree(&repository, "reader")?;
    claim_path(&reader, "seed.rs", "reader")?;
    let payload = begin_bash(&reader, "reader")?;
    save_state(root)?;
    run_git(
        root,
        &["update-ref", "-d", &format!("refs/heads/{TRUNK_BRANCH}")],
    )?;

    answer_from_both_states(root, &reader, &payload, FirstAnswer::SmallStateAlone)?;
    let drift = run_berth_with_session(
        &holder,
        &["drift", "--reservation", &subject, "--json"],
        HOLDER_SESSION,
    )?;
    require_success(&drift, "drift with an unavailable trunk")?;
    retained_merge_protection_line(&json_output(&drift)?, &subject)?;
    Ok(())
}

/// Whether unfinished work in the reader's worktree waits for the released work.
#[derive(Clone, Copy)]
enum LostWorkSuccessor {
    Absent,
    Active,
}

/// Released work that left trunk after the last reconciliation, so no record states the loss.
struct UnrecordedLoss {
    repository: TempDir,
    _worktrees: TempDir,
    holder:     PathBuf,
    reader:     PathBuf,
    /// The Bash call that `reader` began before the loss.
    payload:    Value,
    subject:    String,
}

impl UnrecordedLoss {
    fn new(successor: LostWorkSuccessor) -> TestResult<Self> {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let root = repository.path();
        let worktrees = TempDir::new()?;
        let [holder, reader] = ["holder", "reader"].map(|name| worktrees.path().join(name));
        add_named_worktree(&repository, "holder", &holder)?;
        add_named_worktree(&repository, "reader", &reader)?;
        let trunk_before = git_revision(root, TRUNK_BRANCH)?;
        commit_fixture_file(&holder, "incoming.rs")?;
        let subject = claim_path(&holder, "incoming.rs", HOLDER_SESSION)?;
        let release = ["release", subject.as_str(), "--json"];
        assert_reservation_open(&run_berth(&holder, &release)?);
        match successor {
            LostWorkSuccessor::Absent => {
                claim_path(&reader, "seed.rs", "reader")?;
            },
            LostWorkSuccessor::Active => {
                let claimed = run_berth_with_session(
                    &reader,
                    &[
                        "claim",
                        "file:incoming.rs",
                        "--after",
                        &subject,
                        "--overlap-why",
                        "this work continues the released work",
                        "--json",
                    ],
                    "reader",
                )?;
                require_success(&claimed, "successor claim")?;
            },
        }
        GIT.run_without_hooks(root, ["merge", "--quiet", "--no-ff", "--no-edit", "holder"]);
        require_success(&run_berth(root, &["board", "--json"])?, "settle")?;
        let settled = run_berth(root, &release)?;
        require_success(&settled, "read the settled release")?;
        assert_eq!(
            json_output(&settled)?["payload"]["data"]["status"],
            "already_settled"
        );
        let payload = begin_bash(&reader, "reader")?;
        save_state(root)?;
        GIT.run_without_hooks(root, ["reset", "--hard", "--quiet", &trunk_before]);
        commit_fixture_file(root, "rewritten.rs")?;
        Ok(Self {
            repository,
            _worktrees: worktrees,
            holder,
            reader,
            payload,
            subject,
        })
    }

    /// Answer the reader's Bash call, and return the number of evidence records that it adds.
    fn records_of_reader_call(&self) -> TestResult<usize> {
        let root = self.repository.path();
        let before = evidence_statuses(root, &self.subject).len();
        answer_from_both_states(
            root,
            &self.reader,
            &self.payload,
            FirstAnswer::SmallStateAlone,
        )?;
        Ok(evidence_statuses(root, &self.subject).len() - before)
    }
}

/// The integration statuses that the journal records for one reservation, oldest first.
fn evidence_statuses(root: &Path, reservation_id: &str) -> Vec<Value> {
    read_journal(root)
        .into_iter()
        .filter(|event| {
            event["op"] == "evidence_revalidated" && event["reservation_id"] == reservation_id
        })
        .map(|event| event["status"]["status"].clone())
        .collect()
}

/// A Bash call leaves released work of another worktree to its holder, in both states.
#[test]
fn the_small_state_leaves_lost_evidence_to_its_holder() -> TestResult {
    let loss = UnrecordedLoss::new(LostWorkSuccessor::Absent)?;
    assert_eq!(loss.records_of_reader_call()?, 0);
    Ok(())
}

/// The first call that finds the loss records it, and the next call of the holder gives the alert.
#[test]
fn the_small_state_records_lost_evidence_that_live_work_depends_on() -> TestResult {
    let loss = UnrecordedLoss::new(LostWorkSuccessor::Active)?;
    assert_eq!(loss.records_of_reader_call()?, 1);

    let root = loss.repository.path();
    save_state(root)?;
    let payload = bash_payload(&loss.holder, HOLDER_SESSION);
    let output =
        answer_from_both_states(root, &loss.holder, &payload, FirstAnswer::SmallStateAlone)?;
    let feedback = hook_feedback(&output, HookResponseEvent::PostToolUse, "lost evidence")?;
    assert_eq!(feedback.system_message, LOST_EVIDENCE_POST_TOOL_USE_SUMMARY);
    Ok(())
}

/// The direct call judges the released work of both worktrees, and the Bash call of `holder` judges
/// its own only. The work of `reader` starts at the trunk commit of the `holder` checkpoint.
#[test]
fn calls_of_two_scopes_record_one_status_for_lost_released_work() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let worktrees = TempDir::new()?;
    let [holder, reader] = ["holder", "reader"].map(|name| worktrees.path().join(name));
    add_named_worktree(&repository, "holder", &holder)?;
    let subject = claim_path(&holder, "incoming.rs", HOLDER_SESSION)?;
    commit_fixture_file(&holder, "incoming.rs")?;
    commit_fixture_file(root, "trunk.rs")?;
    let checkpoint_trunk = git_revision(root, TRUNK_BRANCH)?;
    assert_reservation_open(&run_berth(&holder, &["release", &subject, "--json"])?);
    add_named_worktree(&repository, "reader", &reader)?;
    let other = claim_path(&reader, "other.rs", "reader")?;
    commit_fixture_file(&reader, "other.rs")?;
    assert_reservation_open(&run_berth(&reader, &["release", &other, "--json"])?);
    for branch in ["holder", "reader"] {
        GIT.run_without_hooks(root, ["merge", "--quiet", "--no-ff", "--no-edit", branch]);
    }
    let board = || require_success(&run_berth(root, &["board", "--json"])?, "board");
    board()?;
    for reservation_id in [&subject, &other] {
        let settled = run_berth(root, &["release", reservation_id, "--json"])?;
        assert_eq!(
            json_output(&settled)?["payload"]["data"]["status"],
            "already_settled"
        );
    }
    GIT.run_without_hooks(root, ["reset", "--hard", "--quiet", &checkpoint_trunk]);
    commit_fixture_file(root, "rewritten.rs")?;
    // The first call records the loss, and the second one judges the work without a proof.
    board()?;
    board()?;
    let recorded = evidence_statuses(root, &subject);
    assert_eq!(
        recorded.last().and_then(Value::as_str),
        Some("not_integrated")
    );

    for _ in 0..2 {
        let payload = bash_payload(&holder, HOLDER_SESSION);
        require_success(&run_post_tool_use(&holder, &payload)?, "holder call")?;
        board()?;
    }

    assert_eq!(evidence_statuses(root, &subject), recorded);
    Ok(())
}

// ---------------------------------------------------------------------------
// A hook while another process rebuilds the saved state
// ---------------------------------------------------------------------------

/// A claimed worktree with a large journal and no checkpoint, as an update leaves it.
struct UnsavedState {
    repository: TempDir,
    payload:    Value,
}

impl UnsavedState {
    fn new() -> TestResult<Self> {
        let repository = CONFIGURED_REPOSITORY.instantiate();
        let root = repository.path();
        let reservation_id = claim_path(root, "seed.rs", QUIET_DRIFT_SESSION)?;
        fs::write(root.join("seed.rs"), "// first\n")?;
        let payload = begin_bash(root, QUIET_DRIFT_SESSION)?;
        append_renewals(root, &reservation_id)?;
        // The board publishes the projection of the longer journal, and saves the state.
        require_success(&run_berth(root, &["board", "--json"])?, "read the board")?;
        fs::remove_file(root.join(REPLAY_CHECKPOINT_PATH))?;
        Ok(Self {
            repository,
            payload,
        })
    }

    /// Hold the lock that a process holds while it replays the journal from its start.
    fn hold_rebuild_lock(&self) -> TestResult<File> {
        let journal = File::open(self.repository.path().join(JOURNAL_PATH))?;
        journal.try_lock()?;
        Ok(journal)
    }

    /// Hold the lock that a process holds while it prepares the ledger for a new program version.
    fn hold_update_lock(&self) -> TestResult<File> {
        let root = self.repository.path();
        fs::write(root.join(ENGINE_VERSION_PATH), "previous")?;
        let directory = File::open(root.join(".git/cargo-berth"))?;
        directory.try_lock()?;
        Ok(directory)
    }

    /// Enter the claimed file of another worktree, write each of `own_files`, and start `command`
    /// as the hook of the Bash call. The returned lock stops the check of the current incursions
    /// after drift recorded them.
    fn start_stray_call(
        &self,
        command: Command,
        own_files: &[&str],
    ) -> TestResult<(TempDir, TestProcessGroup, File)> {
        let worktrees = self.enter_first_file()?;
        let (hook, rebuild) = self.start_held_call(command, own_files)?;
        Ok((worktrees, hook, rebuild))
    }

    /// Enter `README.md`, which another worktree claimed.
    fn enter_first_file(&self) -> TestResult<TempDir> {
        let root = self.repository.path();
        let (worktrees, foreign) = add_worktree(&self.repository, "foreign")?;
        fs::write(foreign.join("README.md"), "foreign work")?;
        claim_path(&foreign, "README.md", HOLDER_SESSION)?;
        save_state(root)?;
        fs::write(root.join("README.md"), "stray work")?;
        Ok(worktrees)
    }

    /// Write each of `own_files`, and start `command` as the hook of the Bash call. The returned
    /// lock stops the check of the current incursions.
    fn start_held_call(
        &self,
        mut command: Command,
        own_files: &[&str],
    ) -> TestResult<(TestProcessGroup, File)> {
        let root = self.repository.path();
        for path in own_files {
            fs::write(root.join(path), "new write")?;
        }

        // Drift loads the ledger before it waits for the mutation lock, and it keeps that state.
        // The check of the current incursions is the next load.
        let mutation = File::options()
            .read(true)
            .write(true)
            .open(root.join(MUTATION_LOCK_PATH))?;
        mutation.try_lock()?;
        let ready = UdpSocket::bind("127.0.0.1:0")?;
        ready.set_read_timeout(Some(SCHEDULING_ALLOWANCE))?;
        command.env(
            MUTATION_LOCK_READY_SOCKET_ENVIRONMENT,
            ready.local_addr()?.to_string(),
        );
        let hook = spawn_hook(command, root, "post-tool-use", &self.payload)?;
        ready.recv(&mut [0; 6])?;
        fs::remove_file(root.join(REPLAY_CHECKPOINT_PATH))?;
        let rebuild = self.hold_rebuild_lock()?;
        drop(mutation);
        Ok((hook, rebuild))
    }

    /// The contents of each file in which a hook records what it checked.
    fn recorded_state(&self) -> TestResult<BTreeMap<PathBuf, Vec<u8>>> {
        let git_directory = self.repository.path().join(".git");
        let mut files = BTreeMap::new();
        let ledger = git_directory.join("cargo-berth");
        let linked = ledger.join("worktrees");
        let mut directories = vec![git_directory, ledger.join("main-worktree"), ledger];
        if linked.try_exists()? {
            for entry in fs::read_dir(linked)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    directories.push(entry.path());
                }
            }
        }
        for directory in directories {
            if !directory.try_exists()? {
                continue;
            }
            for entry in fs::read_dir(directory)? {
                let path = entry?.path();
                if path.is_file() {
                    files.insert(path.clone(), fs::read(path)?);
                }
            }
        }
        Ok(files)
    }
}

/// Append renewals of `reservation_id` until the journal needs a saved state.
fn append_renewals(root: &Path, reservation_id: &str) -> TestResult {
    let path = root.join(JOURNAL_PATH);
    let mut journal = fs::read_to_string(&path)?;
    let mut record = last_journal_event(root);
    let mut generation = record["projection_generation"]
        .as_u64()
        .ok_or_else(|| failure("the last record should carry a generation"))?;
    record = serde_json::json!({
        "schema_version": record["schema_version"],
        "actor": record["actor"],
        "at": record["at"],
        "op": "renew",
        "reservation_id": reservation_id,
    });
    while journal.len() < LARGE_JOURNAL_BYTES {
        generation += 1;
        record["event_id"] = Value::String(Uuid::now_v7().to_string());
        record["projection_generation"] = generation.into();
        journal.push_str(&record.to_string());
        journal.push('\n');
    }
    fs::write(path, journal)?;
    Ok(())
}

#[test]
fn a_bash_call_during_a_rebuild_ends_and_records_nothing() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let before = state.recorded_state()?;
    let rebuild = state.hold_rebuild_lock()?;
    let unchecked = run_post_tool_use(root, &state.payload)?;
    assert_hook_output(&unchecked, 0, b"", b"")?;
    assert_eq!(state.recorded_state()?, before);

    drop(rebuild);
    let checked = run_post_tool_use(root, &state.payload)?;
    assert_quiet_post_tool_use(&checked)?;
    assert_foreign_files(&checked, &[])?;
    assert!(root.join(REPLAY_CHECKPOINT_PATH).is_file());
    Ok(())
}

#[test]
fn an_edit_is_refused_when_a_rebuild_outlasts_the_wait() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let payload = edit_payload(root, "seed.rs", Some(QUIET_DRIFT_SESSION));
    let before = state.recorded_state()?;
    let rebuild = state.hold_rebuild_lock()?;
    let refused = spawn_limited_hook(root, "pre-tool-use", &payload)?.wait_with_output()?;
    assert_hook_output(&refused, 2, b"", SAVED_STATE_PREPARATION_REFUSAL)?;
    assert_eq!(state.recorded_state()?, before);

    drop(rebuild);
    let allowed = run_pre_tool_use(root, &payload)?;
    require_success(&allowed, "the edit after the rebuild")
}

#[test]
fn an_edit_is_refused_when_a_rebuild_starts_after_the_first_check() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    save_state(root)?;
    let payload = edit_payload(root, "seed.rs", Some(QUIET_DRIFT_SESSION));
    let hook = PausedHook::spawn(root, "pre-tool-use", &payload)?;
    fs::remove_file(root.join(REPLAY_CHECKPOINT_PATH))?;
    let rebuild = state.hold_rebuild_lock()?;
    let before = state.recorded_state()?;
    let refused = hook.finish()?;
    assert_hook_output(&refused, 2, b"", SAVED_STATE_PREPARATION_REFUSAL)?;
    assert_eq!(state.recorded_state()?, before);

    drop(rebuild);
    let allowed = run_pre_tool_use(root, &payload)?;
    require_success(&allowed, "the edit after the rebuild")
}

#[test]
fn a_bash_call_ends_when_a_rebuild_starts_after_the_first_check() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    save_state(root)?;
    fs::write(root.join("seed.rs"), "// second\n")?;
    let hook = PausedHook::spawn(root, "post-tool-use", &state.payload)?;
    fs::remove_file(root.join(REPLAY_CHECKPOINT_PATH))?;
    let rebuild = state.hold_rebuild_lock()?;
    // Only the Bash baseline can change during preparation for a retry.
    let ledger_files = || -> TestResult<BTreeMap<PathBuf, Vec<u8>>> {
        let mut files = state.recorded_state()?;
        files.remove(&support::bash_baseline(root)?);
        Ok(files)
    };
    let before = ledger_files()?;
    let unchecked = hook.finish()?;
    assert_hook_output(&unchecked, 0, b"", b"")?;
    assert_eq!(ledger_files()?, before);

    drop(rebuild);
    let checked = run_post_tool_use(root, &state.payload)?;
    assert_quiet_post_tool_use(&checked)?;
    assert_foreign_files(&checked, &[])
}

/// The preparation reads only the header of the saved state. Drift then cannot read the small
/// state, and another process holds the lock that the replay from the start needs.
#[test]
fn a_bash_call_ends_when_drift_cannot_load_the_state() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    save_state(root)?;
    replace_in_saved_state(root, "\"record_count\"", "\"record_counx\"")?;
    fs::write(root.join("seed.rs"), "// second\n")?;
    let journal = fs::read(root.join(JOURNAL_PATH))?;
    let rebuild = state.hold_rebuild_lock()?;
    let unchecked = run_post_tool_use(root, &state.payload)?;
    assert_hook_output(&unchecked, 0, b"", b"")?;
    assert_eq!(fs::read(root.join(JOURNAL_PATH))?, journal);

    drop(rebuild);
    let checked = run_post_tool_use(root, &state.payload)?;
    assert_quiet_post_tool_use(&checked)?;
    assert_foreign_files(&checked, &[])
}

/// Drift records the incursion and its baseline, and then the hook cannot read the ledger again.
#[test]
fn a_bash_call_states_an_incursion_after_a_stopped_incursion_check() -> TestResult {
    let unfinished = answer_with_a_stopped_incursion_check(&[])?;
    let feedback = hook_feedback(
        &unfinished,
        HookResponseEvent::PostToolUse,
        "the unfinished check",
    )?;
    assert_eq!(feedback.system_message, UNFINISHED_CHECK_SUMMARY);
    Ok(())
}

/// The next call does not find the widening again, so the call that recorded it must state it.
#[test]
fn a_bash_call_states_a_widening_before_a_stopped_incursion_check() -> TestResult {
    let widened = answer_with_a_stopped_incursion_check(&["free.rs"])?;
    let text = String::from_utf8_lossy(&widened.stdout);
    assert!(text.contains("cargo-berth added free.rs"), "{widened:?}");
    assert!(text.contains(UNFINISHED_CHECK_SUMMARY), "{widened:?}");
    assert!(!text.contains(INCURSION_STATEMENT), "{widened:?}");
    Ok(())
}

/// Enter the claimed file of another worktree, write each of `own_files`, and stop the check of the
/// current incursions. Return that answer, and require that the next call states the incursion.
fn answer_with_a_stopped_incursion_check(own_files: &[&str]) -> TestResult<Output> {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let mut command = berth_command(BERTH_EXECUTABLE);
    command.env(SAVED_STATE_HOOK_WAIT_ENVIRONMENT, "20");
    let (_worktrees, hook, rebuild) = state.start_stray_call(command, own_files)?;
    let answer = hook.wait_with_output()?;
    assert_eq!(operation_count(root, "incursion"), 1);

    drop(rebuild);
    assert_states_an_incursion(&run_post_tool_use(root, &state.payload)?)?;
    assert_eq!(operation_count(root, "incursion"), 1);
    Ok(answer)
}

/// The load of the incursion check waits for the rebuild lock. The journal is damaged during that
/// wait, so only this check fails.
#[test]
fn a_bash_call_states_a_widening_and_a_stop_after_a_failed_incursion_check() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let (_worktrees, hook, rebuild) =
        state.start_stray_call(berth_command(BERTH_EXECUTABLE), &["free.rs"])?;
    let notes = quiet_note_contents(root)?;
    let failed = fail_the_incursion_check(root, hook, rebuild, 1)?;

    let text = String::from_utf8_lossy(&failed.stdout);
    assert!(text.contains("cargo-berth added free.rs"), "{failed:?}");
    assert_eq!(quiet_note_contents(root)?, notes);

    assert_states_an_incursion(&run_post_tool_use(root, &state.payload)?)
}

/// The first call records an incident and cannot state it. The second call finds only a newer
/// incident, because drift gives an incident only for a path that no incident covers.
#[test]
fn a_verified_check_states_the_incident_of_an_earlier_failed_check() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let (worktrees, hook, rebuild) =
        state.start_stray_call(berth_command(BERTH_EXECUTABLE), &["free.rs"])?;
    fail_the_incursion_check(root, hook, rebuild, 1)?;
    enter_second_file(root, &worktrees)?;

    assert_states_both_incidents(root, &state.payload)
}

/// The commit adds its text to the report of an incident that the hook already stated without it.
/// The commit is on a topic branch, because drift ignores a commit of the integration target.
#[test]
fn a_commit_of_a_stated_earlier_incident_is_quiet() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    GIT.run_without_hooks(root, ["switch", "--quiet", "--create", "topic"]);
    let (worktrees, hook, rebuild) =
        state.start_stray_call(berth_command(BERTH_EXECUTABLE), &["free.rs"])?;
    fail_the_incursion_check(root, hook, rebuild, 1)?;
    enter_second_file(root, &worktrees)?;
    assert_states_both_incidents(root, &state.payload)?;

    GIT.run_without_hooks(root, ["commit", "--quiet", "--all", "-m", "stray work"]);

    assert_quiet_post_tool_use(&run_post_tool_use(root, &state.payload)?)
}

#[test]
fn each_failed_incursion_check_stops_the_run() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let (worktrees, hook, rebuild) =
        state.start_stray_call(berth_command(BERTH_EXECUTABLE), &["free.rs"])?;
    fail_the_incursion_check(root, hook, rebuild, 1)?;
    enter_second_file(root, &worktrees)?;
    save_state(root)?;
    let (hook, rebuild) = state.start_held_call(berth_command(BERTH_EXECUTABLE), &["later.rs"])?;
    fail_the_incursion_check(root, hook, rebuild, 2)?;

    assert_states_both_incidents(root, &state.payload)
}

/// The second call finds the incident again, but drift records no new one.
#[test]
fn a_second_failed_check_without_a_new_incident_stops_the_run() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let (_worktrees, hook, rebuild) =
        state.start_stray_call(berth_command(BERTH_EXECUTABLE), &["free.rs"])?;
    fail_the_incursion_check(root, hook, rebuild, 1)?;
    save_state(root)?;
    let (hook, rebuild) = state.start_held_call(berth_command(BERTH_EXECUTABLE), &["later.rs"])?;
    fail_the_incursion_check(root, hook, rebuild, 2)?;
    assert_eq!(operation_count(root, "incursion"), 1);

    assert_states_an_incursion(&run_post_tool_use(root, &state.payload)?)?;
    assert_quiet_post_tool_use(&run_post_tool_use(root, &state.payload)?)
}

/// The hook discards its baseline while another process holds it.
#[test]
fn a_failed_incursion_check_discards_a_held_baseline() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let (_worktrees, hook, rebuild) =
        state.start_stray_call(berth_command(BERTH_EXECUTABLE), &["free.rs"])?;
    wait_for_recorded_drift(root, 1)?;
    let baseline_path = support::bash_baseline(root)?;
    let baseline = File::open(&baseline_path)?;
    baseline.lock()?;
    fail_the_incursion_check(root, hook, rebuild, 1)?;
    assert!(!baseline_path.exists());

    assert_states_an_incursion(&run_post_tool_use(root, &state.payload)?)
}

/// An answered incident of this worktree and an open incident of another worktree are not added.
#[test]
fn an_incursion_answer_adds_only_open_incidents_of_its_worktree() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let (worktrees, hook, rebuild) =
        state.start_stray_call(berth_command(BERTH_EXECUTABLE), &["free.rs"])?;
    fail_the_incursion_check(root, hook, rebuild, 1)?;
    let events = read_journal(root);
    let incident = events
        .iter()
        .find(|event| event["op"] == "incursion")
        .ok_or_else(|| failure("the first call should record an incident"))?;
    let resolved = run_berth_with_session(
        root,
        &[
            "resolve",
            required_string(incident, "/reservation_id", "incursion")?,
            "--every-incursion",
            "--json",
        ],
        QUIET_DRIFT_SESSION,
    )?;
    require_success(&resolved, "answer the first incident")?;
    let foreign = worktrees.path().join("foreign");
    let foreign_payload = begin_bash(&foreign, HOLDER_SESSION)?;
    fs::write(foreign.join("seed.rs"), "foreign stray work")?;
    assert_states_an_incursion(&run_post_tool_use(&foreign, &foreign_payload)?)?;
    enter_second_file(root, &worktrees)?;

    let stated = run_post_tool_use(root, &state.payload)?;

    assert_states_an_incursion(&stated)?;
    let text = String::from_utf8_lossy(&stated.stdout);
    assert!(text.contains("entered second.rs"), "{stated:?}");
    assert!(!text.contains(EARLIER_INCIDENT), "{stated:?}");
    Ok(())
}

/// A subagent got no line for the incidents that the main agent knows.
#[test]
fn an_incursion_answer_limits_the_earlier_incidents() -> TestResult {
    let incursion = incursion_after_bash(EARLIER_INCIDENT_COUNT)?;
    let (_second_directory, second) = add_worktree(&incursion.repository, "second-holder")?;
    dirty_source(&second, "second.rs")?;
    claim_path(&second, "second.rs", HOLDER_SESSION)?;
    incursion.report_another_bash_call()?;
    fs::write(incursion.straying_root.join("second.rs"), "// entered\n")?;
    let mut subagent = bash_payload(&incursion.straying_root, INCURSION_SESSION);
    subagent["agent_id"] = Value::String("many-incidents-subagent".to_owned());

    let stated = run_post_tool_use(&incursion.straying_root, &subagent)?;

    let feedback = hook_feedback(&stated, HookResponseEvent::PostToolUse, "many incidents")?;
    let text = &feedback.additional_context;
    assert!(text.contains("entered second.rs"), "{stated:?}");
    let named_incidents = text.matches(EARLIER_INCIDENT).count();
    assert!(
        (1..EARLIER_INCIDENT_COUNT).contains(&named_incidents),
        "{stated:?}"
    );
    let others = format!(
        "{} more open incidents",
        EARLIER_INCIDENT_COUNT - named_incidents
    );
    assert!(text.contains(&others), "{stated:?}");
    Ok(())
}

/// A file name can contain the text that ends the facts of an incursion line. The names are the
/// same before that text, but the second file is a new fact.
#[test]
fn a_file_name_with_the_stop_text_does_not_hide_a_second_incident() -> TestResult {
    let repository = INCURSION_BESIDE_STOP_TEXT_FILES.instantiate();
    let straying_root = repository.path().join(STRAYING_CHECKOUT);
    let payload = bash_payload(&straying_root, INCURSION_SESSION);
    run_post_tool_use(&straying_root, &payload)?;

    for path in STOP_TEXT_FILES {
        fs::write(straying_root.join(path), "stray work\n")?;
        let stated = run_post_tool_use(&straying_root, &payload)?;
        assert_states_an_incursion(&stated)?;
        let text = String::from_utf8_lossy(&stated.stdout);
        assert!(text.contains(&format!("entered {path}")), "{stated:?}");
        assert_quiet_post_tool_use(&run_post_tool_use(&straying_root, &payload)?)?;
    }
    Ok(())
}

/// A commit after the usual report of an incident adds no new fact.
#[test]
fn a_commit_of_a_reported_incident_is_quiet() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    GIT.run_without_hooks(root, ["switch", "--quiet", "--create", "topic"]);
    let _worktrees = state.enter_first_file()?;
    assert_states_an_incursion(&run_post_tool_use(root, &state.payload)?)?;

    GIT.run_without_hooks(root, ["commit", "--quiet", "--all", "-m", "stray work"]);

    assert_quiet_post_tool_use(&run_post_tool_use(root, &state.payload)?)
}

/// A merge stops the comparison of the files. A call without a baseline then compared nothing.
#[test]
fn a_check_without_a_baseline_writes_no_quiet_note() -> TestResult {
    let repository = CONFIGURED_REPOSITORY.instantiate();
    let root = repository.path();
    let payload = begin_bash(root, QUIET_DRIFT_SESSION)?;
    for note in quiet_notes(root)? {
        fs::remove_file(note)?;
    }
    fs::write(
        root.join(".git/MERGE_HEAD"),
        format!("{}\n", git_revision(root, "HEAD")?),
    )?;
    fs::remove_file(support::bash_baseline(root)?)?;

    for _ in 0..3 {
        assert_quiet_post_tool_use(&run_post_tool_use(root, &payload)?)?;
    }

    assert_eq!(quiet_notes(root)?, Vec::<PathBuf>::new());
    Ok(())
}

/// Damage the journal while the hook waits to check the current incursions, and require that the
/// hook stops the run. Then restore the journal.
fn fail_the_incursion_check(
    root: &Path,
    hook: TestProcessGroup,
    rebuild: File,
    widenings: usize,
) -> TestResult<Output> {
    wait_for_recorded_drift(root, widenings)?;
    let journal_path = root.join(JOURNAL_PATH);
    let journal = fs::read(&journal_path)?;
    damage_journal(root)?;
    drop(rebuild);
    let failed = hook.wait_with_output()?;
    fs::write(&journal_path, journal)?;

    assert_stop_causes(&failed, &["incursion_unverified"])?;
    let text = String::from_utf8_lossy(&failed.stdout);
    assert!(
        text.contains("could not verify the live incursion state"),
        "{failed:?}"
    );
    assert!(!text.contains(INCURSION_STATEMENT), "{failed:?}");
    Ok(failed)
}

/// The holder of the first entered file also claims `second.rs`, and then `root` writes it.
fn enter_second_file(root: &Path, worktrees: &TempDir) -> TestResult {
    let foreign = worktrees.path().join("foreign");
    fs::write(foreign.join("second.rs"), "foreign work")?;
    claim_path(&foreign, "second.rs", HOLDER_SESSION)?;
    fs::write(root.join("second.rs"), "stray work")?;
    Ok(())
}

/// The next answer states each incident one time, and the answer after it is quiet.
fn assert_states_both_incidents(root: &Path, payload: &Value) -> TestResult {
    let stated = run_post_tool_use(root, payload)?;
    assert_states_an_incursion(&stated)?;
    let incidents = read_journal(root)
        .into_iter()
        .filter(|event| event["op"] == "incursion")
        .map(|event| required_string(&event, "/incident_id", "incursion").map(str::to_owned))
        .collect::<TestResult<Vec<_>>>()?;
    assert_eq!(incidents.len(), 2);
    let text = String::from_utf8_lossy(&stated.stdout);
    for incident_id in incidents {
        let statement = format!("; incident {incident_id}.");
        assert_eq!(text.matches(&statement).count(), 1, "{stated:?}");
    }
    assert_quiet_post_tool_use(&run_post_tool_use(root, payload)?)
}

/// Wait until drift recorded an incursion and `widenings` widenings of stray calls.
fn wait_for_recorded_drift(repository_root: &Path, widenings: usize) -> TestResult {
    let deadline = Instant::now() + PAUSED_GIT_TIMEOUT;
    while Instant::now() < deadline {
        if operation_count(repository_root, "incursion") > 0
            && operation_count(repository_root, "widen") >= widenings
        {
            return Ok(());
        }
        thread::sleep(POLL_INTERVAL);
    }
    Err(failure("drift should record the stray call"))
}

/// Require that a Bash hook stops the run and states an incursion.
fn assert_states_an_incursion(output: &Output) -> TestResult {
    assert_stop_causes(output, &["incursion"])?;
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(INCURSION_STATEMENT),
        "{output:?}"
    );
    Ok(())
}

/// After its first record, a Bash hook waits for the saved state, as an edit hook does.
#[test]
fn a_bash_call_that_recorded_an_incursion_waits_for_the_state() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let (_worktrees, hook, rebuild) =
        state.start_stray_call(berth_command(BERTH_EXECUTABLE), &["free.rs"])?;
    wait_for_recorded_drift(root, 1)?;

    drop(rebuild);
    let stated = hook.wait_with_output()?;
    assert_states_an_incursion(&stated)?;
    let text = String::from_utf8_lossy(&stated.stdout);
    assert!(text.contains("cargo-berth added free.rs"), "{stated:?}");
    Ok(())
}

/// Without a saved state, each process reads the complete journal, so a hook often finds the lock
/// busy. It then states the failed store.
#[test]
fn a_bash_call_without_a_check_states_a_failed_store() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let checkpoint_path = root.join(REPLAY_CHECKPOINT_PATH);
    // A rename cannot replace a directory by a file.
    fs::create_dir(&checkpoint_path)?;
    require_success(&run_berth(root, &["board", "--json"])?, "read the board")?;
    let rebuild = state.hold_rebuild_lock()?;
    for _ in 0..2 {
        let unchecked = run_post_tool_use(root, &state.payload)?;
        let feedback = hook_feedback(
            &unchecked,
            HookResponseEvent::PostToolUse,
            "the failed store",
        )?;
        assert_eq!(
            feedback.system_message,
            "cargo-berth did not check this Bash call. Its last store of the saved state failed."
        );
    }

    drop(rebuild);
    fs::remove_dir(&checkpoint_path)?;
    save_state(root)?;
    fs::remove_file(&checkpoint_path)?;
    let _rebuild = state.hold_rebuild_lock()?;
    let unchecked = run_post_tool_use(root, &state.payload)?;
    assert_hook_output(&unchecked, 0, b"", b"")
}

/// A quiet answer needs no saved state, so another process that prepares it does not matter.
#[test]
fn a_repeated_quiet_bash_call_during_a_rebuild_stays_quiet() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    save_state(root)?;
    for _ in 0..2 {
        assert_quiet_post_tool_use(&run_post_tool_use(root, &state.payload)?)?;
    }
    fs::remove_file(root.join(REPLAY_CHECKPOINT_PATH))?;
    let rebuild = state.hold_rebuild_lock()?;
    let repeated = run_post_tool_use(root, &state.payload)?;
    drop(rebuild);
    assert_quiet_post_tool_use(&repeated)?;
    assert_foreign_files(&repeated, &[])
}

#[test]
fn a_bash_call_during_an_update_answers_from_a_ready_state() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    save_state(root)?;
    let update = state.hold_update_lock()?;
    let checked = run_post_tool_use(root, &state.payload)?;
    drop(update);
    assert_quiet_post_tool_use(&checked)?;
    assert_foreign_files(&checked, &[])
}

#[test]
fn an_edit_during_an_update_is_answered_from_a_ready_state() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    save_state(root)?;
    let payload = edit_payload(root, "seed.rs", Some(QUIET_DRIFT_SESSION));
    let update = state.hold_update_lock()?;
    let during = spawn_limited_hook(root, "pre-tool-use", &payload)?.wait_with_output()?;
    drop(update);
    // An edit that is allowed without a check states that in its output.
    assert_hook_output(&during, 0, b"", b"")
}

#[test]
fn a_bash_call_during_an_update_ends_and_records_nothing() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let update = state.hold_update_lock()?;
    let before = state.recorded_state()?;
    let unchecked = run_post_tool_use(root, &state.payload)?;
    assert_hook_output(&unchecked, 0, b"", b"")?;
    assert_eq!(state.recorded_state()?, before);

    drop(update);
    let checked = run_post_tool_use(root, &state.payload)?;
    assert_quiet_post_tool_use(&checked)?;
    assert_foreign_files(&checked, &[])
}

#[test]
fn an_edit_is_refused_when_an_update_outlasts_the_wait() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let payload = edit_payload(root, "seed.rs", Some(QUIET_DRIFT_SESSION));
    let update = state.hold_update_lock()?;
    let before = state.recorded_state()?;
    let refused = spawn_limited_hook(root, "pre-tool-use", &payload)?.wait_with_output()?;
    assert_hook_output(&refused, 2, b"", SAVED_STATE_PREPARATION_REFUSAL)?;
    assert_eq!(state.recorded_state()?, before);

    drop(update);
    let allowed = run_pre_tool_use(root, &payload)?;
    require_success(&allowed, "the edit after the update")
}

#[test]
fn a_bypassed_edit_does_not_prepare_the_ledger() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let update = state.hold_update_lock()?;
    require_bypassed_edit(root, JOURNAL_BYPASS_AUDIT)?;
    drop(update);
    let version = fs::read_to_string(root.join(ENGINE_VERSION_PATH))?;
    assert_eq!(version, "previous");
    Ok(())
}

/// The bypass does not wait for the rebuild, and a pending marker keeps its audit.
#[test]
fn a_bypassed_edit_during_a_rebuild_is_allowed_and_leaves_a_marker() -> TestResult {
    let state = UnsavedState::new()?;
    let root = state.repository.path();
    let before = state.recorded_state()?;
    let rebuild = state.hold_rebuild_lock()?;
    require_bypassed_edit(
        root,
        "A pending-bypass marker records it for the next journal write.",
    )?;
    drop(rebuild);

    let after = state.recorded_state()?;
    let journal = root.join(JOURNAL_PATH);
    assert_eq!(after.get(&journal), before.get(&journal));
    let markers = after
        .keys()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(PENDING_PREFIX))
        })
        .count();
    assert_eq!(markers, 1);
    Ok(())
}

fn require_bypassed_edit(root: &Path, audit: &str) -> TestResult {
    let output = berth_command(BERTH_EXECUTABLE)
        .args(["hook", "pre-tool-use"])
        .current_dir(root)
        .env("CARGO_BERTH_BYPASS", "1")
        .env_remove("CARGO_BERTH_RUN")
        .env_remove(SESSION_ENVIRONMENT)
        .stdin(Stdio::null())
        .output()?;
    require_success(&output, "the bypassed edit")?;
    let notice = json_output(&output)?;
    assert_bypass_notice(&notice, audit)
}

fn assert_bypass_notice(notice: &Value, audit: &str) -> TestResult {
    assert_eq!(
        notice["systemMessage"],
        "CARGO_BERTH_BYPASS=1 skipped cargo-berth for this edit."
    );
    assert_eq!(
        edit_context(notice)?,
        format!("CARGO_BERTH_BYPASS=1 skipped the check of this write. {audit}")
    );
    Ok(())
}

/// A hook that waits between its first check of the saved state and its load.
struct PausedHook {
    hook:               TestProcessGroup,
    configuration_path: PathBuf,
    configuration:      Vec<u8>,
    paused_read:        File,
}

impl PausedHook {
    /// A hook reads the configuration after its first check, so a FIFO there pauses it.
    fn spawn(root: &Path, event: &str, payload: &Value) -> TestResult<Self> {
        let configuration_path = root.join(CONFIGURATION_PATH);
        let configuration = fs::read(&configuration_path)?;
        fs::remove_file(&configuration_path)?;
        let fifo = Command::new("mkfifo").arg(&configuration_path).output()?;
        require_success(&fifo, "create the configuration FIFO")?;
        let hook = spawn_limited_hook(root, event, payload)?;
        let fifo_path = configuration_path.clone();
        // The open returns when the hook opens the other end.
        let opening = thread::spawn(move || OpenOptions::new().write(true).open(fifo_path));
        let deadline = Instant::now() + PAUSED_GIT_TIMEOUT;
        while !opening.is_finished() && Instant::now() < deadline {
            thread::sleep(POLL_INTERVAL);
        }
        let hook_reads = opening.is_finished();
        if !hook_reads {
            // This end lets the open in the thread return.
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&configuration_path)?;
        }
        let paused_read = opening
            .join()
            .map_err(|_| failure("the thread that opens the FIFO should end"))??;
        if !hook_reads {
            return Err(failure(
                "the hook should read the configuration after its first check",
            ));
        }
        Ok(Self {
            hook,
            configuration_path,
            configuration,
            paused_read,
        })
    }

    /// Let the hook continue, and return its output.
    fn finish(mut self) -> TestResult<Output> {
        fs::remove_file(&self.configuration_path)?;
        fs::write(&self.configuration_path, &self.configuration)?;
        self.paused_read.write_all(&self.configuration)?;
        drop(self.paused_read);
        Ok(self.hook.wait_with_output()?)
    }
}

/// Start a hook for `event` that waits 20 ms at most for another process.
fn spawn_limited_hook(root: &Path, event: &str, payload: &Value) -> TestResult<TestProcessGroup> {
    let mut command = berth_command(BERTH_EXECUTABLE);
    command.env(SAVED_STATE_HOOK_WAIT_ENVIRONMENT, "20");
    spawn_hook(command, root, event, payload)
}

/// Start `command` as a hook for `event`.
fn spawn_hook(
    mut command: Command,
    root: &Path,
    event: &str,
    payload: &Value,
) -> TestResult<TestProcessGroup> {
    let mut hook = TestProcessGroup::spawn(
        command
            .args(["hook", event])
            .current_dir(root)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove(SESSION_ENVIRONMENT)
            .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    let mut stdin = hook
        .child_mut()
        .stdin
        .take()
        .ok_or_else(|| failure("the hook stdin should be piped"))?;
    serde_json::to_writer(&mut stdin, payload)?;
    Ok(hook)
}
