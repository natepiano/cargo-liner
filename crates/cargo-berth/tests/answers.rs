#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Built-binary tests for overlap answers, which record in the claim that carries them.

#[path = "support/answers_fixtures.rs"]
mod answers_fixtures;
#[path = "support/pause_pipe.rs"]
mod pause_pipe;
#[path = "support/recorded_history.rs"]
mod recorded_history;
#[path = "support/stale_session_index.rs"]
mod stale_session_index;

use answers_fixtures::AnsweredHolders;
use answers_fixtures::BERTH_EXECUTABLE;
use answers_fixtures::CONFIGURATION_PATH;
use answers_fixtures::FIRST_RUN;
use answers_fixtures::GIT;
use answers_fixtures::RUN_ENVIRONMENT;
use answers_fixtures::RecordedOrders;
use answers_fixtures::THIRD_RUN;
use answers_fixtures::claim;
use answers_fixtures::claim_explicit;
use answers_fixtures::commit_file;
use answers_fixtures::dirty_source;
use answers_fixtures::foreign_worktree;
use answers_fixtures::git;
use answers_fixtures::initialized_repository;
use answers_fixtures::json_output;
use answers_fixtures::reservation_id;
use answers_fixtures::run_berth;
use answers_fixtures::set_default_answer;
use answers_fixtures::two_holders_of_the_library;
use cargo_berth_test_support::DirectorySnapshot;
use cargo_berth_test_support::SECOND_RUN;
use cargo_berth_test_support::SESSION_ENVIRONMENT;
use cargo_berth_test_support::USAGE_ERROR_EXIT_CODE;
use cargo_berth_test_support::assert_reservation_open;
use cargo_berth_test_support::assert_success;

#[path = "support/git_configuration.rs"]
mod git_configuration;

#[path = "support/overlap_refusal.rs"]
mod overlap_refusal;

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Output;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use cargo_berth_test_support::AmbientHarnessSession;
use cargo_berth_test_support::FixtureCommand as Command;
use cargo_berth_test_support::HOLDER_MERGE_EXTENT_OBSERVED;
use cargo_berth_test_support::berth_command;
use cargo_berth_test_support::observes_merge_extent_of;
use cargo_berth_test_support::reservation_row;
use cargo_berth_test_support::spawn_hook_verb;
use overlap_refusal::assert_one_refusal_appended;
use pause_pipe::PausePipe;
use tempfile::TempDir;
use tempfile::tempdir;

const AFTER_EVERY_HOLDER_REASON: &str = "the requester builds on both holders";

const GIT_BINARY: &str = "git";
const GIT_LOOKUP_COMMAND: &str = "command -v git";
const GIT_NO_OPTIONAL_LOCKS_ARG: &str = "--no-optional-locks";
const GIT_CAT_FILE_COMMAND: &str = "cat-file";
const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";
const MANUAL_EVENT_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e";
const MIXED_ANSWER_REASON: &str = "the first holder landed and the second builds on this claim";
const PAUSED_GIT_WRAPPER_TIMEOUT: Duration = Duration::from_secs(60);
const RERULED_ORDER_REASON: &str = "the holder must land first after all";

const SESSION_MAPPING_PATH: &str = ".git/cargo-berth/session-identities.json";
const RUN_MARKER_PATH: &str = ".git/cargo-berth-run-id";
const SHELL_BINARY: &str = "sh";
const SHELL_COMMAND_ARG: &str = "-c";

#[derive(Clone, Copy)]
struct AnswerReasons<'text> {
    purpose: &'text str,
    overlap: &'text str,
}

impl<'text> AnswerReasons<'text> {
    const fn new(purpose: &'text str, overlap: &'text str) -> Self { Self { purpose, overlap } }
}

struct PausedBerthProcess {
    child:             cargo_berth_test_support::TestProcessGroup,
    pause_pipe:        PausePipe,
    ready_path:        PathBuf,
    wrapper_directory: TempDir,
}

impl PausedBerthProcess {
    fn spawn(repository_root: &Path, arguments: &[&str]) -> Self {
        let wrapper_directory = tempdir().expect("git wrapper directory should exist");
        let wrapper_path = wrapper_directory.path().join(GIT_BINARY);
        fs::write(&wrapper_path, paused_git_wrapper()).expect("git wrapper should write");
        let mut permissions = fs::metadata(&wrapper_path)
            .expect("git wrapper metadata should read")
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&wrapper_path, permissions).expect("git wrapper should be executable");
        let ready_path = wrapper_directory.path().join("ready");
        let pause_pipe = PausePipe::create(wrapper_directory.path().join("continue"))
            .expect("continuation FIFO should be created");
        let original_path = std::env::var_os("PATH").expect("test PATH should exist");
        let wrapped_path = std::env::join_paths(
            std::iter::once(wrapper_directory.path().to_path_buf())
                .chain(std::env::split_paths(&original_path)),
        )
        .expect("wrapped PATH should join");
        let child = cargo_berth_test_support::TestProcessGroup::spawn(
            cargo_berth_test_support::use_git_read_subprocess(&mut berth_command(env!(
                "CARGO_BIN_EXE_cargo-berth"
            )))
            .args(arguments)
            .current_dir(repository_root)
            .env("PATH", wrapped_path)
            .env("CARGO_BERTH_TEST_GIT_READY", &ready_path)
            .env("CARGO_BERTH_TEST_GIT_CONTINUE", pause_pipe.path())
            .env("CARGO_BERTH_TEST_REAL_GIT", git_binary())
            .env_remove(RUN_ENVIRONMENT)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        )
        .expect("cargo-berth should start with paused git");
        Self {
            child,
            pause_pipe,
            ready_path,
            wrapper_directory,
        }
    }

    fn wait_until_paused(&mut self) { wait_for_path(&self.ready_path, self.child.child_mut()); }

    fn continue_and_wait(self) -> Output {
        let Self {
            child,
            mut pause_pipe,
            ready_path: _,
            wrapper_directory,
        } = self;
        pause_pipe.resume().expect("paused git should continue");
        let output = child
            .wait_with_output()
            .expect("cargo-berth should finish after git continues");
        std::mem::drop(pause_pipe);
        std::mem::drop(wrapper_directory);
        output
    }
}

#[test]
fn an_answer_records_separate_reasons_and_exact_file_scope() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "crates/a/lib.rs");
    dirty_source(repository.path(), "crates/a/sibling.rs");
    let holder = claim(
        repository.path(),
        "tree:crates",
        FIRST_RUN,
        "docs/holder.md",
        "holder-phase",
        "protect the holder tree",
    );
    let holder_id = reservation_id(&holder);

    let applied = answer_claim(
        &second_root,
        "file:crates/a/lib.rs",
        SECOND_RUN,
        "--override",
        &holder_id,
        AnswerReasons::new(
            "protect only the requested implementation file",
            "the plans intentionally edit this file together",
        ),
    );
    let applied_envelope = json_output(&applied);
    assert!(applied.status.success(), "{applied_envelope:#}");
    assert_eq!(applied_envelope["status"], "claimed");
    let recorded = last_journal_event(repository.path());
    assert_eq!(recorded["purpose"]["kind"], "explained");
    assert_eq!(
        recorded["purpose"]["explanation"],
        "protect only the requested implementation file"
    );
    assert_eq!(recorded["authorization"]["kind"], "override");
    assert_eq!(recorded["authorization"]["blocker"], holder_id);
    assert_eq!(
        recorded["authorization"]["reason"],
        "the plans intentionally edit this file together"
    );
    assert_eq!(
        recorded["authorization"]["overlaps"][0]["scopes"][0]["kind"],
        "file"
    );

    assert!(
        check(repository.path(), &["file:crates/a/lib.rs"], FIRST_RUN)
            .status
            .success()
    );
    assert!(
        check(&second_root, &["file:crates/a/lib.rs"], SECOND_RUN)
            .status
            .success()
    );
    assert_eq!(
        check(&second_root, &["file:crates/a/sibling.rs"], SECOND_RUN)
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        check(&second_root, &["tree:crates/a"], SECOND_RUN)
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn multi_path_first_touch_widens_the_single_answered_reservation() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let holder = claim(
        repository.path(),
        "file:src/lib.rs",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect the holder file",
    );
    let holder_id = reservation_id(&holder);
    let applied = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--override",
        &holder_id,
        AnswerReasons::new(
            "protect the requester file",
            "the integration order is not known yet",
        ),
    );
    assert!(applied.status.success());
    let answered_reservation_id = reservation_id(&applied);
    let answered_claim = last_journal_event(repository.path());
    assert_eq!(answered_claim["authorization"]["kind"], "override");
    assert_eq!(
        answered_claim["scopes"],
        serde_json::json!([{"kind": "file", "path": "src/lib.rs"}])
    );

    assert!(
        check(
            &second_root,
            &["file:src/lib.rs", "file:src/free.rs"],
            SECOND_RUN,
        )
        .status
        .success()
    );
    assert_single_active_reservation_widen(
        repository.path(),
        &answered_reservation_id,
        "src/free.rs",
    );
    assert!(
        check(repository.path(), &["file:src/lib.rs"], FIRST_RUN)
            .status
            .success()
    );

    assert!(
        check(
            &second_root,
            &["file:src/lib.rs", "file:src/other.rs"],
            SECOND_RUN,
        )
        .status
        .success()
    );
    assert_single_active_reservation_widen(
        repository.path(),
        &answered_reservation_id,
        "src/other.rs",
    );
    assert!(
        check(repository.path(), &["file:src/lib.rs"], FIRST_RUN)
            .status
            .success()
    );

    assert_only_answer_reservation_acquires_scope(repository.path(), &answered_reservation_id);
    retire_answer_carrying_reservation(&second_root, &answered_reservation_id);
    let blocked = check(&second_root, &["file:src/lib.rs"], SECOND_RUN);
    assert_eq!(blocked.status.code(), Some(1));
    assert_eq!(
        json_output(&blocked)["blocked_by"],
        serde_json::json!([holder_id])
    );
}

#[test]
fn checkpointed_first_touch_reservation_is_neither_reused_nor_widened() {
    let repository = initialized_repository();

    assert!(
        check(repository.path(), &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );
    let checkpointed_reservation_id = reservation_id_from_last_journal_event(repository.path());
    assert_reservation_open(&run_berth(
        repository.path(),
        ["release", &checkpointed_reservation_id, "--json"],
    ));

    assert!(
        check(repository.path(), &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );
    let replacement = last_journal_event(repository.path());
    assert_eq!(replacement["op"], "claim");
    assert_eq!(replacement["source"]["kind"], "first_touch");
    assert_ne!(replacement["reservation_id"], checkpointed_reservation_id);
    let replacement_reservation_id = replacement["reservation_id"]
        .as_str()
        .expect("replacement reservation identifier should be a string")
        .to_owned();
    assert_reservation_open(&run_berth(
        repository.path(),
        ["release", &replacement_reservation_id, "--json"],
    ));

    assert!(
        check(repository.path(), &["file:src/other.rs"], SECOND_RUN)
            .status
            .success()
    );
    let separate = last_journal_event(repository.path());
    assert_eq!(separate["op"], "claim");
    assert_eq!(separate["source"]["kind"], "first_touch");
    assert_ne!(separate["reservation_id"], checkpointed_reservation_id);
    assert_ne!(separate["reservation_id"], replacement_reservation_id);
    assert_eq!(
        separate["scopes"],
        serde_json::json!([{"kind": "file", "path": "src/other.rs"}])
    );
}

/// `check` documents that an unprefixed path is one exact file, and `claim` recorded it as a tree,
/// so `claim crates/hana_liminal/src` reserved every descendant of a path the command line never
/// marked `tree:`. `src` is a directory prefix here, which is what makes the two readings differ,
/// and a holder of `src/lib.rs` is what makes the difference observable: a file scope on `src`
/// shares nothing with that holder, while the tree scope this used to record covers the held file
/// and is refused as an overlap.
#[test]
fn an_unprefixed_claim_reserves_one_exact_file_rather_than_its_subtree() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    claim_explicit(
        repository.path(),
        "file:src/lib.rs",
        FIRST_RUN,
        "protect one held file",
    );

    let requested = run_berth(
        &second_root,
        [
            "claim",
            "src",
            "--run",
            SECOND_RUN,
            "--why",
            "reserve one directory entry",
            "--json",
        ],
    );

    let envelope = json_output(&requested);
    assert!(
        requested.status.success(),
        "an unprefixed claim on src shares nothing with a holder of src/lib.rs: {envelope:#}"
    );
    assert_eq!(
        envelope["payload"]["data"]["scopes"],
        serde_json::json!([{"kind": "file", "path": "src"}]),
        "an unprefixed claim should record the convention check states"
    );
}

#[test]
fn an_unidentified_caller_records_its_answer() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let holder = claim(
        repository.path(),
        "tree:src",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect source",
    );
    let holder_id = reservation_id(&holder);

    let applied = answer_claim_without_run(
        &second_root,
        "file:src/lib.rs",
        "--override",
        &holder_id,
        AnswerReasons::new("protect the requester file", "the shared edit was reviewed"),
    );

    assert!(
        applied.status.success(),
        "an unidentified answer failed: {}",
        String::from_utf8_lossy(&applied.stdout)
    );
}

#[test]
fn every_permissive_answer_requires_a_reason() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let holder = claim(
        repository.path(),
        "tree:src",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect the holder source",
    );
    let holder_id = reservation_id(&holder);
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());

    for answer in ["--before", "--after", "--defer", "--override"] {
        let missing_reason = run_berth(
            &second_root,
            [
                "claim",
                "file:src/lib.rs",
                "--run",
                SECOND_RUN,
                answer,
                &holder_id,
                "--why",
                "protect the requester file",
                "--json",
            ],
        );
        assert_eq!(missing_reason.status.code(), Some(5));
        assert_eq!(missing_reason.stdout, [] as [u8; 0]);
        assert_eq!(journal_bytes(repository.path()), journal_before);
    }
}

#[test]
fn an_answer_survives_holder_lifecycle_race_and_unrelated_merge_changes() {
    let repository = answers_fixtures::HOLDER_LIFECYCLE_START.instantiate();
    let answers_fixtures::HolderLifecycleStart {
        second_root,
        holder_id,
    } = recorded_history::read(repository.path());
    let applied = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--after",
        &holder_id,
        AnswerReasons::new(
            "protect the requester file",
            "the holder must integrate first",
        ),
    );
    assert!(applied.status.success());
    assert_eq!(
        last_journal_event(repository.path())["authorization"]["blocker"],
        holder_id
    );

    assert!(
        run_berth(repository.path(), ["renew", &holder_id, "--json"])
            .status
            .success()
    );
    assert!(
        check(&second_root, &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );

    let checkpoint = run_berth(repository.path(), ["release", &holder_id, "--json"]);
    assert_reservation_open(&checkpoint);
    assert_eq!(
        json_output(&checkpoint)["payload"]["data"]["status"],
        "checkpointed"
    );
    assert!(
        check(&second_root, &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );

    let revalidated = run_berth(repository.path(), ["release", &holder_id, "--json"]);
    assert_reservation_open(&revalidated);
    assert_eq!(
        json_output(&revalidated)["payload"]["data"]["status"],
        "outstanding"
    );
    assert!(
        check(&second_root, &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );

    append_widen(repository.path(), &holder_id, "docs/new.rs");
    assert!(
        check(&second_root, &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );
    dirty_source(repository.path(), "docs/new.rs");
    assert!(
        check(&second_root, &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );
    let newly_shared = check(&second_root, &["file:docs/new.rs"], SECOND_RUN);
    assert_eq!(newly_shared.status.code(), Some(1));
    assert_eq!(
        json_output(&newly_shared)["blocked_by"],
        serde_json::json!([holder_id])
    );
}

/// An answer to a holder protecting more scopes than one record may declare still records:
/// the answer names the holder's scope revision by digest, not by copying every holder scope.
#[test]
fn an_answer_to_a_holder_with_many_scopes_records() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let root = repository.path();
    let scopes = (0..3)
        .flat_map(|batch| {
            (0..100).map(move |index| {
                let path =
                    format!("src/generated/module_with_a_descriptive_name_{batch}_{index:03}.rs");
                dirty_source(root, &path);
                format!("file:{path}")
            })
        })
        .collect::<Vec<_>>();
    let claim_arguments = [
        "claim",
        "--run",
        FIRST_RUN,
        "--plan",
        "docs/holder.md",
        "--phase",
        "phase-a",
        "--why",
        "protect generated modules",
        "--json",
    ];
    let mut first_arguments = claim_arguments.to_vec();
    first_arguments.extend(scopes[..100].iter().map(String::as_str));
    let first = run_berth(repository.path(), first_arguments);
    assert!(
        first.status.success(),
        "holder claim failed: {}",
        String::from_utf8_lossy(&first.stdout)
    );
    let holder_id = reservation_id(&first);
    for added_scopes in scopes[100..].chunks(100) {
        let mut arguments = vec![
            "claim",
            "--run",
            FIRST_RUN,
            "--reservation",
            holder_id.as_str(),
            "--json",
        ];
        arguments.extend(added_scopes.iter().map(String::as_str));
        let output = run_berth(repository.path(), arguments);
        assert!(
            output.status.success(),
            "holder claim failed: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let shared_scope = "file:src/generated/module_with_a_descriptive_name_0_000.rs";
    let refused = run_berth(
        &second_root,
        ["claim", shared_scope, "--run", SECOND_RUN, "--json"],
    );
    assert_eq!(refused.status.code(), Some(1));
    let refusal = json_output(&refused);
    assert_eq!(refusal["blocked_by"], serde_json::json!([holder_id]));

    let protection = journal_events(repository.path())
        .into_iter()
        .rev()
        .find(|event| observes_merge_extent_of(event, &holder_id))
        .expect("foreign refusal should observe the holder's actual protection");
    assert_eq!(
        protection["extent"]["scopes"]
            .as_array()
            .expect("protected scopes")
            .len(),
        300,
        "the answer must bind a genuinely large protection set: {protection}"
    );

    let applied = answer_claim(
        &second_root,
        shared_scope,
        SECOND_RUN,
        "--after",
        &holder_id,
        AnswerReasons::new(
            "protect the requester file",
            "the holder must integrate first",
        ),
    );
    assert!(
        applied.status.success(),
        "answer failed: {}",
        String::from_utf8_lossy(&applied.stdout)
    );
    let scope_revision =
        &last_journal_event(repository.path())["authorization"]["overlaps"][0]["scope_revision"];
    assert_eq!(
        scope_revision, &refusal["payload"]["data"]["conflicts"][0]["overlap_scope_revision"],
        "the recorded answer must bind the observed large protection revision"
    );
    assert_eq!(
        scope_revision.as_str().map(str::len),
        Some(64),
        "the answer should record the holder revision as a digest: {scope_revision}"
    );
}

/// An ordering answer records in the claim that carries it: exit 0, the ordinary claim envelope,
/// and the ordering edge in the journal and on the board.
#[test]
fn a_one_step_after_answer_records_its_ordering_edge() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let holder = claim(
        repository.path(),
        "tree:src",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect source",
    );
    let holder_id = reservation_id(&holder);

    let answered = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--after",
        &holder_id,
        AnswerReasons::new(
            "protect the requester file",
            "the requester builds on the holder",
        ),
    );
    let envelope = json_output(&answered);

    assert_eq!(answered.status.code(), Some(0), "{envelope:#}");
    assert_eq!(envelope["exit_code"], 0);
    assert_eq!(envelope["status"], "claimed");
    assert_eq!(envelope["payload"]["kind"], "claim");
    let recorded = last_journal_event(repository.path());
    assert_eq!(recorded["op"], "claim");
    assert_eq!(
        recorded["reservation_id"],
        envelope["payload"]["data"]["reservation_id"]
    );
    assert_eq!(recorded["authorization"]["kind"], "sequence");
    assert_eq!(recorded["authorization"]["blocker"], holder_id);
    assert_eq!(
        recorded["authorization"]["direction"],
        "holder_before_requester"
    );
    assert_eq!(
        recorded["authorization"]["reason"],
        "the requester builds on the holder"
    );
    let edge_id = recorded["authorization"]["edge_id"]
        .as_str()
        .expect("a sequence answer records its ordering edge");
    let board = run_berth(repository.path(), ["board", "--json"]);
    assert!(board.status.success());
    assert!(
        String::from_utf8_lossy(&board.stdout).contains(edge_id),
        "the board should report the recorded ordering edge"
    );
    assert!(
        check(&second_root, &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );
}

/// An answer settles only the holder it names: while a second holder also conflicts, the claim
/// is refused as an unanswered one would be, and nothing records.
#[test]
fn an_answer_naming_one_holder_is_refused_while_another_holder_conflicts() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    dirty_source(repository.path(), "src/first.rs");
    let first_holder = claim(
        repository.path(),
        "file:src/first.rs",
        FIRST_RUN,
        "docs/first-holder.md",
        "phase-a",
        "protect first",
    );
    let first_holder_id = reservation_id(&first_holder);
    dirty_source(&third_root, "src/second.rs");
    let second_holder = claim(
        &third_root,
        "file:src/second.rs",
        THIRD_RUN,
        "docs/second-holder.md",
        "phase-c",
        "protect second",
    );
    let second_holder_id = reservation_id(&second_holder);
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());

    let blocked = answer_claim(
        &second_root,
        "tree:src",
        SECOND_RUN,
        "--after",
        &first_holder_id,
        AnswerReasons::new(
            "protect the requester tree",
            "the first holder must integrate first",
        ),
    );
    let blocked_envelope = json_output(&blocked);

    assert_eq!(blocked.status.code(), Some(1), "{blocked_envelope:#}");
    assert_eq!(blocked_envelope["status"], "blocked_by_overlap");
    assert_eq!(blocked_envelope["payload"]["data"]["status"], "blocked");
    assert_eq!(
        blocked_envelope["blocked_by"],
        serde_json::json!([first_holder_id, second_holder_id])
    );
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &blocked_envelope,
    );
}

/// A partial answer gives no order for the other holder. The printed command records an edge to
/// each holder after the caller makes the choice.
#[test]
fn incomplete_before_answer_prints_a_claim_with_a_choice() {
    let repository = initialized_repository();
    let (_requester_directory, requester) = foreign_worktree(&repository, "requester");
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "holder");
    let holders = two_holders_of_the_library(repository.path(), &holder_root);
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());
    let reason = "-both holders build on this director's work";
    let reason_argument = format!("--overlap-why={reason}");
    let refused = run_berth(
        &requester,
        [
            "claim",
            "file:src/lib.rs",
            "--before",
            &holders[0],
            &reason_argument,
            "--json",
        ],
    );
    let envelope = json_output(&refused);
    let command = format!(
        "cargo-berth claim --path file:src/lib.rs --before {} --before-or-after {} --overlap-why='-both holders build on this director'\\''s work' --json",
        holders[0], holders[1],
    );
    let message = format!(
        "The answer names {} but not {}, which also holds paths that overlap the requested paths; one claim answers every holder. Run: `{command}`",
        holders[0], holders[1],
    );
    assert_eq!(refused.status.code(), Some(1), "{envelope:#}");
    assert_eq!(envelope["status"], "blocked_by_overlap");
    assert_eq!(envelope["blocked_by"], serde_json::json!(holders));
    assert_eq!(envelope["payload"]["data"]["status"], "blocked");
    assert_eq!(envelope["message"], message);
    assert!(
        refusal_detail(&envelope).starts_with(&message),
        "{envelope:#}"
    );
    let chooser = "No approver is configured, so this session chooses the answer.";
    let detail = refusal_detail(&envelope);
    assert!(detail.ends_with(chooser), "{detail}");
    let chooser_position = detail.find(chooser).expect("caller chooses the answer");
    for holder in &holders {
        let facts_position = detail
            .find(&format!("Holder `{holder}`:"))
            .expect("holder facts precede chooser");
        assert!(
            message.len() < facts_position && facts_position < chooser_position,
            "{detail}"
        );
    }
    assert_eq!(detail.matches(chooser).count(), 1, "{detail}");
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &envelope,
    );

    let completed = run_printed_claim_with_choice(&requester, &envelope, "--before");
    let completed_envelope = json_output(&completed);
    assert!(completed.status.success(), "{completed_envelope:#}");
    assert_before_edges(repository.path(), &holders, reason);
}

/// Repair guidance preserves the configured answer chooser after every holder's facts.
#[test]
fn incomplete_answer_keeps_the_configured_chooser_after_holder_facts() {
    let repository = initialized_repository();
    let (_requester_directory, requester) = foreign_worktree(&repository, "requester");
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "holder");
    let holders = two_holders_of_the_library(repository.path(), &holder_root);
    let approver_path = holder_root.to_str().expect("approver worktree path");
    let mut configuration = fs::OpenOptions::new()
        .append(true)
        .open(repository.path().join(CONFIGURATION_PATH))
        .expect("configuration should open");
    writeln!(configuration, "approver = \"{approver_path}\"").expect("approver should write");
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());
    let refused = run_berth(
        &requester,
        [
            "claim",
            "file:src/lib.rs",
            "--before",
            &holders[0],
            "--overlap-why",
            "both holders build on this claim",
            "--json",
        ],
    );
    let envelope = json_output(&refused);
    assert_eq!(refused.status.code(), Some(1), "{envelope:#}");
    assert_eq!(envelope["status"], "blocked_by_overlap");
    assert_eq!(envelope["blocked_by"], serde_json::json!(holders));
    assert_eq!(
        envelope["payload"]["data"]["approver"],
        serde_json::json!({"worktree": approver_path, "caller_is_approver": false})
    );
    let detail = refusal_detail(&envelope);
    let message = envelope["message"].as_str().expect("repair message");
    assert!(detail.starts_with(message), "{detail}");
    let chooser = format!(
        "The configured approver is the session working in `{approver_path}`. Send it this overlap: the holder ids, the shared paths, and answers 1-5. Then record the order it chooses by running that answer's claim command from this worktree."
    );
    assert!(detail.ends_with(&chooser), "{detail}");
    let chooser_position = detail.find(&chooser).expect("configured chooser guidance");
    for holder in &holders {
        let facts_position = detail
            .find(&format!("Holder `{holder}`:"))
            .expect("holder facts precede chooser");
        assert!(
            message.len() < facts_position && facts_position < chooser_position,
            "{detail}"
        );
    }
    assert_eq!(detail.matches(&chooser).count(), 1, "{detail}");
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &envelope,
    );
}

/// A partial defer answer names every holder in its executable recovery command.
#[test]
fn incomplete_defer_answer_prints_a_complete_executable_claim() {
    let repository = initialized_repository();
    let (_requester_directory, requester) = foreign_worktree(&repository, "requester");
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "holder");
    let holders = two_holders_of_the_library(repository.path(), &holder_root);
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());
    let reason = "the integration order remains open";
    let refused = run_berth(
        &requester,
        [
            "claim",
            "file:src/lib.rs",
            "--defer",
            &holders[0],
            "--overlap-why",
            reason,
            "--json",
        ],
    );
    let envelope = json_output(&refused);
    let command = format!(
        "cargo-berth claim --path file:src/lib.rs --defer {} --defer {} --overlap-why='{reason}' --json",
        holders[0], holders[1],
    );
    let message = format!(
        "The answer names {} but not {}, which also holds paths that overlap the requested paths; one claim answers every holder. Run: `{command}`",
        holders[0], holders[1],
    );
    assert_eq!(refused.status.code(), Some(1), "{envelope:#}");
    assert_eq!(envelope["status"], "blocked_by_overlap");
    assert_eq!(envelope["blocked_by"], serde_json::json!(holders));
    assert_eq!(envelope["message"], message);
    assert!(
        refusal_detail(&envelope).starts_with(&message),
        "{envelope:#}"
    );
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &envelope,
    );

    let completed = run_printed_claim(&requester, &envelope);
    assert!(completed.status.success(), "{:#}", json_output(&completed));
    let recorded = last_journal_event(repository.path());
    assert_eq!(recorded["op"], "answer");
    let authorizations = recorded["authorizations"]
        .as_array()
        .expect("defer authorizations");
    let mut blockers = authorizations
        .iter()
        .map(|authorization| {
            assert_eq!(authorization["kind"], "defer");
            assert_eq!(authorization["reason"], reason);
            authorization["blocker"]
                .as_str()
                .expect("deferred holder")
                .to_owned()
        })
        .collect::<Vec<_>>();
    blockers.sort();
    assert_eq!(blockers, holders);
}

#[test]
fn named_claim_records_every_requested_scope_on_the_selected_reservation() {
    let repository = initialized_repository();
    let (_worktree_directory, root) = foreign_worktree(&repository, "named-claim");
    fs::write(root.join("Cargo.lock"), "fixture lockfile\n").expect("write lockfile");
    let reservation = reservation_id(&claim_explicit(
        &root,
        "file:Cargo.toml",
        SECOND_RUN,
        "hold the current phase",
    ));
    let demo_paths = [
        "camera/editor_camera.rs",
        "render/glyph_cache.rs",
        "tests/panel.rs",
    ];
    let sibling = run_berth(
        &root,
        ["claim", "--run", SECOND_RUN, "--json"]
            .into_iter()
            .chain(demo_paths),
    );
    assert!(sibling.status.success(), "{:#}", json_output(&sibling));

    let cases: &[(&[&str], serde_json::Value)] = &[
        (
            &[
                "tree:crates/hana_saved",
                "tree:crates/hana_saved_macros",
                "Cargo.lock",
            ],
            serde_json::json!([
                {"kind": "tree", "path": "crates/hana_saved"},
                {"kind": "tree", "path": "crates/hana_saved_macros"},
                {"kind": "file", "path": "Cargo.lock"}
            ]),
        ),
        (
            &["tree:render/panel_text", "tree:render/analytic_paths"],
            serde_json::json!([
                {"kind": "tree", "path": "render/panel_text"},
                {"kind": "tree", "path": "render/analytic_paths"}
            ]),
        ),
        (
            &demo_paths,
            serde_json::json!([
                {"kind": "file", "path": "camera/editor_camera.rs"},
                {"kind": "file", "path": "render/glyph_cache.rs"},
                {"kind": "file", "path": "tests/panel.rs"}
            ]),
        ),
    ];
    for (arguments, expected) in cases {
        let claim = berth_command(BERTH_EXECUTABLE)
            .args(["claim", "--reservation", &reservation, "--json"])
            .args(*arguments)
            .current_dir(&root)
            .env(RUN_ENVIRONMENT, SECOND_RUN)
            .env(SESSION_ENVIRONMENT, "named-claim-director")
            .output()
            .expect("run named claim");
        assert!(claim.status.success(), "{:#}", json_output(&claim));
        let board = run_berth(&root, ["board", "--json"]);
        let board = json_output(&board);
        let scopes = reservation_row(&board, &reservation)["scopes"]
            .as_array()
            .expect("read reservation scopes from the board");
        for scope in expected.as_array().expect("read expected scopes") {
            assert!(scopes.contains(scope), "{scope} is missing from {scopes:?}");
        }
    }

    let redundant = run_berth_with_session(
        &root,
        &[
            "claim",
            "--reservation",
            &reservation,
            "Cargo.lock",
            "--json",
        ],
        "named-claim-director",
    );
    let refusal = json_output(&redundant);
    assert_eq!(redundant.status.code(), Some(5), "{refusal:#}");
    assert_eq!(refusal["status"], "scope_acquisition_refused");
}

#[test]
fn named_claim_with_default_answer_records_absent_trees_and_lockfile() {
    let repository = initialized_repository();
    let (_worktree_directory, root) = foreign_worktree(&repository, "named-default");
    dirty_source(repository.path(), "Cargo.lock");
    let holder = reservation_id(&claim_explicit(
        repository.path(),
        "file:Cargo.lock",
        FIRST_RUN,
        "hold the lockfile",
    ));
    let reservation = reservation_id(&claim_explicit(
        &root,
        "file:Cargo.toml",
        SECOND_RUN,
        "hold the current phase",
    ));
    set_default_answer(repository.path());
    fs::write(root.join("Cargo.lock"), "fixture lockfile").expect("write the lockfile");

    let claim = berth_command(BERTH_EXECUTABLE)
        .args([
            "claim",
            "--reservation",
            &reservation,
            "tree:crates/hana_saved",
            "tree:crates/hana_saved_macros",
            "Cargo.lock",
            "--json",
        ])
        .current_dir(&root)
        .env(RUN_ENVIRONMENT, SECOND_RUN)
        .env(SESSION_ENVIRONMENT, "named-default-director")
        .output()
        .expect("run the named claim");
    let envelope = json_output(&claim);
    assert!(claim.status.success(), "{envelope:#}");
    assert_eq!(envelope["status"], "widened", "{envelope:#}");
    let events = journal_events(repository.path());
    assert!(events.iter().any(|event| {
        event["op"] == "answer"
            && event["reservation_id"] == reservation
            && event["authorizations"][0]["blocker"] == holder
    }));
    let board = json_output(&run_berth(&root, ["board", "--json"]));
    let scopes = reservation_row(&board, &reservation)["scopes"]
        .as_array()
        .expect("read the reservation scopes");
    for (kind, path) in [
        ("tree", "crates/hana_saved"),
        ("tree", "crates/hana_saved_macros"),
        ("file", "Cargo.lock"),
    ] {
        assert!(
            scopes.contains(&serde_json::json!({"kind": kind, "path": path})),
            "{scopes:?}"
        );
    }
}

#[test]
fn edit_hook_refuses_two_path_owners_when_session_selects_another_reservation() {
    let repository = initialized_repository();
    let root = repository.path();
    let session = "unrelated-phase";
    let selected = reservation_id(&run_berth_with_session(
        root,
        &["claim", "elsewhere.rs", "--run", FIRST_RUN, "--json"],
        session,
    ));
    let path = "shared.rs";
    let owners = ["phase-a", "phase-b"].map(|owner| {
        reservation_id(&run_berth_with_session(
            root,
            &["claim", path, owner, "--run", FIRST_RUN, "--json"],
            owner,
        ))
    });

    let edit = run_edit_hook(root, path, session);
    let refusal = String::from_utf8_lossy(&edit.stderr);
    assert_eq!(edit.status.code(), Some(2), "{edit:?}");
    assert!(refusal.contains("check --reservation"), "{refusal}");
    for owner in owners {
        assert!(refusal.contains(&owner), "{refusal}");
    }
    assert!(!refusal.contains(&selected), "{refusal}");
}

#[test]
fn edit_hook_recovery_binds_the_selected_owner_without_a_run_marker() {
    let repository = initialized_repository();
    let root = repository.path();
    let path = "shared draft.rs";
    let first = reservation_id(&claim_explicit(root, path, FIRST_RUN, "hold the edit"));
    let second = reservation_id(&run_berth(
        root,
        ["claim", path, "phase-b.rs", "--run", FIRST_RUN, "--json"],
    ));
    fs::remove_file(root.join(".git/cargo-berth-run-id")).expect("remove the run marker");

    let session = "worker-without-run";
    let edit = run_edit_hook(root, path, session);
    assert_eq!(edit.status.code(), Some(2), "{edit:?}");
    let refusal = String::from_utf8_lossy(&edit.stderr);
    assert_ne!(first, second);
    assert!(printed_check(&refusal, &second).is_some(), "{refusal}");
    let command = printed_check(&refusal, &first).expect("find the first recovery command");
    let check = run_printed_berth(root, command, Some(session));
    assert!(check.status.success(), "{check:?}");
    assert_session_maps_to_owner(root, session, &first);
    assert!(run_edit_hook(root, path, session).status.success());
}

#[test]
fn edit_hook_uses_the_path_owner_without_a_run_marker() {
    let repository = initialized_repository();
    let root = repository.path();
    let path = "owned.rs";
    let owner = reservation_id(&claim_explicit(root, path, FIRST_RUN, "hold the edit"));
    claim_explicit(root, "elsewhere.rs", FIRST_RUN, "hold other work");
    fs::remove_file(root.join(".git/cargo-berth-run-id")).expect("remove the run marker");

    assert_edit_hook_maps_to_owner(root, path, &owner);
}

#[test]
fn edit_hook_uses_the_path_owner_with_another_runs_stale_reservation() {
    let repository = initialized_repository();
    let root = repository.path();
    let path = "owned.rs";
    let owner = reservation_id(&claim_explicit(root, path, FIRST_RUN, "hold the edit"));
    let stale = reservation_id(&claim_explicit(
        root,
        "elsewhere.rs",
        FIRST_RUN,
        "hold other work",
    ));
    let mut events = journal_events(root);
    for event in &mut events {
        if event["reservation_id"] == stale {
            event["actor"]["run"] = serde_json::json!(SECOND_RUN);
        }
    }
    let mut journal = fs::File::create(root.join(JOURNAL_PATH)).expect("open the fixture journal");
    for event in events {
        writeln!(journal, "{event}").expect("restore the fixture journal");
    }
    let ledger = root.join(".git/cargo-berth");
    fs::remove_file(ledger.join("reservations.json")).expect("remove the previous projection");
    let replay_checkpoint = ledger.join("replay-checkpoint.json");
    if replay_checkpoint.exists() {
        fs::remove_file(replay_checkpoint).expect("remove the previous replay checkpoint");
    }
    fs::write(root.join(".git/cargo-berth-run-id"), SECOND_RUN).expect("set the stale run marker");

    assert_edit_hook_maps_to_owner(root, path, &owner);
}

fn assert_edit_hook_maps_to_owner(root: &Path, path: &str, owner: &str) {
    let session = "worker-without-run";
    let edit = run_edit_hook(root, path, session);
    assert!(edit.status.success(), "{edit:?}");
    assert_session_maps_to_owner(root, session, owner);
}

fn assert_session_maps_to_owner(root: &Path, session: &str, owner: &str) {
    let mappings: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join(SESSION_MAPPING_PATH)).expect("read the session mappings"),
    )
    .expect("parse the session mappings");
    assert_eq!(mappings["identities"][session]["reservation_id"], owner);
}

#[test]
fn claim_and_check_accept_a_new_space_named_path() {
    let repository = initialized_repository();
    let root = repository.path();
    for verb in ["claim", "check"] {
        let output = run_berth(root, [verb, "notes draft.rs", "--json"]);
        assert!(output.status.success(), "{:#}", json_output(&output));
    }
}

#[test]
fn claim_and_check_accept_a_literal_path_with_an_existing_part() {
    let repository = initialized_repository();
    let root = repository.path();
    fs::write(root.join("Cargo.toml"), "").expect("create the existing part");
    for verb in ["claim", "check"] {
        let output = run_berth(root, [verb, "--path", "Cargo.toml draft.rs", "--json"]);
        assert!(output.status.success(), "{output:?}");
        let envelope = json_output(&output);
        assert_eq!(
            envelope["payload"]["data"]["scopes"],
            serde_json::json!([{"kind": "file", "path": "Cargo.toml draft.rs"}])
        );
    }
}

#[test]
fn claim_and_check_print_literal_recovery_for_a_refused_bare_path() {
    let repository = initialized_repository();
    let root = repository.path();
    fs::write(root.join("Cargo.toml"), "").expect("create the existing part");
    for verb in ["claim", "check"] {
        let output = run_berth(root, [verb, "Cargo.toml draft.rs", "--json"]);
        let envelope = json_output(&output);
        assert_eq!(output.status.code(), Some(5), "{envelope:#}");
        let message = envelope["message"].as_str().expect("read the refusal");
        assert!(
            message.starts_with("path_contains_whitespace:"),
            "{message}"
        );
        assert!(
            message.contains("existing path \"Cargo.toml\""),
            "{message}"
        );
        let command = message
            .split('`')
            .nth(1)
            .expect("find the literal path recovery command");
        assert!(
            command.contains("--path 'Cargo.toml draft.rs'"),
            "{command}"
        );
        let recovered = run_printed_berth(root, command, None);
        assert!(recovered.status.success(), "{recovered:?}");
    }
}

#[test]
fn claim_and_check_refuse_a_joined_argument_of_seventeen_paths() {
    let paths = [
        "camera/editor_camera.rs",
        "camera/input.rs",
        "render/frame.rs",
        "render/panel.rs",
        "src/lib.rs",
        "src/main.rs",
        "src/tool.rs",
        "src/layout.rs",
        "src/state.rs",
        "src/scene.rs",
        "tests/panel.rs",
        "tests/editor.rs",
        "tests/frame.rs",
        "tests/input.rs",
        "tests/scene.rs",
        "src/cache.rs",
        "glyph_cache.rs",
    ];
    assert_scope_argument_refusal(&paths.join(" "), "path_contains_whitespace:");
}

#[test]
fn claim_and_check_name_the_existing_part_of_a_joined_argument() {
    assert_scope_argument_refusal("Cargo.toml Cargo.lock", "existing path \"Cargo.toml\"");
}

fn assert_scope_argument_refusal(argument: &str, reason: &str) {
    let repository = initialized_repository();
    let root = repository.path();
    fs::write(root.join("Cargo.toml"), "").expect("create the first path");
    fs::write(root.join("Cargo.lock"), "").expect("create the second path");
    for verb in ["claim", "check"] {
        let output = run_berth(root, [verb, argument, "--json"]);
        let envelope = json_output(&output);
        assert_eq!(output.status.code(), Some(5), "{envelope:#}");
        assert_eq!(envelope["status"], "invalid_input");
        let message = envelope["message"].as_str().expect("read the refusal");
        assert!(
            message.starts_with("path_contains_whitespace:"),
            "{message}"
        );
        assert!(message.contains(reason), "{message}");
    }
}

#[test]
fn new_space_named_write_can_run_the_ambiguous_reservation_recovery() {
    let repository = initialized_repository();
    let root = repository.path();
    fs::write(root.join("Cargo.toml"), "").expect("create the existing part");
    let selected = reservation_id(&run_berth_with_session(
        root,
        &["claim", "one.rs", "--run", FIRST_RUN, "--json"],
        "one",
    ));
    run_berth_with_session(
        root,
        &["claim", "two.rs", "--run", FIRST_RUN, "--json"],
        "two",
    );
    let session = "new-file-worker";
    let path = "Cargo.toml draft.rs";
    let write = run_file_hook(root, path, session, "Write");
    let refusal = String::from_utf8_lossy(&write.stderr);
    assert_eq!(write.status.code(), Some(2), "{write:?}");
    let command = printed_check(&refusal, &selected).expect("find the selected recovery command");
    assert!(command.contains("'file:Cargo.toml draft.rs'"), "{command}");
    let check = run_printed_berth(root, command, Some(session));
    assert!(check.status.success(), "{check:?}");
    assert!(run_file_hook(root, path, session, "Write").status.success());
}

fn printed_check<'refusal>(refusal: &'refusal str, reservation: &str) -> Option<&'refusal str> {
    refusal
        .lines()
        .filter_map(|line| {
            line.strip_prefix("- `")
                .and_then(|line| line.strip_suffix('`'))
        })
        .find(|line| line.contains(&format!("cargo-berth check --reservation {reservation}")))
}

#[test]
fn new_space_named_write_can_run_the_holding_worktree_recovery() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_worktree_directory, issuing_root) = foreign_worktree(&repository, "issuing-write");
    let session = "holder-worker";
    let path = "new file.rs";
    let holder = run_berth_with_session(
        root,
        &["claim", "elsewhere.rs", "--run", FIRST_RUN, "--json"],
        session,
    );
    assert!(holder.status.success(), "{:#}", json_output(&holder));
    let write = run_file_hook(&issuing_root, path, session, "Write");
    let refusal = String::from_utf8_lossy(&write.stderr);
    assert_eq!(write.status.code(), Some(2), "{write:?}");
    assert!(refusal.contains("session_worktree_mismatch"), "{refusal}");
    assert!(refusal.contains("'file:new file.rs'"), "{refusal}");
    let command = refusal
        .split('`')
        .find(|part| part.starts_with("cd ") && part.contains("cargo-berth check"))
        .expect("find the holding worktree recovery command");
    let check = run_printed_berth(&issuing_root, command, Some(session));
    assert!(check.status.success(), "{:#}", json_output(&check));
}

#[test]
fn mismatch_names_the_session_key_and_the_work_start_command() {
    let repository = initialized_repository();
    let (_worktree_directory, issuing_root) = foreign_worktree(&repository, "issuing-check");
    let session = "only-holder-key";
    let reservation = reservation_id(&run_berth_with_session(
        repository.path(),
        &["claim", "held.rs", "--run", FIRST_RUN, "--json"],
        session,
    ));

    let start_root = issuing_root
        .canonicalize()
        .expect("canonical issuing folder");
    let work_start = format!(
        "~/.claude/scripts/lib/py ~/.claude/scripts/direct/phase_reservation.py claim --session-dir <unit run directory> --phase <work id> --repo {}",
        start_root.display()
    );
    let refused = run_edit_hook(&issuing_root, "held.rs", session);
    let detail = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(2), "{detail}");
    for expected in [
        "session_worktree_mismatch",
        &format!("Reservation {reservation} for coordination run"),
        "Session key \"only-holder-key\" selects this reservation.",
        &work_start,
    ] {
        assert!(detail.contains(expected), "{detail}");
    }
    assert!(!detail.contains("also selects"), "{detail}");
    assert!(!detail.contains("clear-session"), "{detail}");
    assert!(detail.trim_end().ends_with("No state changed."), "{detail}");
}

#[test]
fn drift_widens_the_sessions_own_claim_in_each_worktree() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_directory, other) = foreign_worktree(&repository, "second");
    let session = "shared-key";
    let first = reservation_id(&run_berth_with_session(
        root,
        &["claim", "first.rs", "--run", FIRST_RUN, "--json"],
        session,
    ));
    let clear = run_berth_with_session(root, &["identity", "clear-session", "--json"], session);
    assert!(clear.status.success(), "{clear:?}");
    let second = reservation_id(&run_berth_with_session(
        &other,
        &["claim", "second.rs", "--run", SECOND_RUN, "--json"],
        session,
    ));
    fs::write(root.join("explicit.rs"), "new work").expect("write an explicit path");
    let explicit = run_berth_with_session(
        root,
        &["drift", "--reservation", &first, "--full", "--json"],
        session,
    );
    assert!(explicit.status.success(), "{explicit:?}");
    let report = json_output(&explicit);
    assert_eq!(report["status"], "widened", "{report}");
    assert_eq!(
        report["payload"]["data"]["results"][0]["reservation_id"],
        first
    );
    assert_session_maps_to_owner(root, session, &second);
    for (folder, path, id) in [
        (root, "added.rs", first.clone()),
        (other.as_path(), "next.rs", second.clone()),
    ] {
        fs::write(folder.join(path), "new work").expect("write a free path");
        let output = run_berth_with_session(folder, &["drift", "--full", "--json"], session);
        let envelope = json_output(&output);
        assert!(output.status.success(), "{envelope}");
        assert_eq!(envelope["status"], "widened", "{envelope}");
        assert_eq!(
            envelope["payload"]["data"]["results"][0]["reservation_id"],
            id
        );
        assert_session_maps_to_owner(root, session, &second);
    }
    assert_selected_checkout_accepts_work(&other, session);

    let gate = run_selection_gate(root, session, "refs/heads/second");
    assert_eq!(gate.status.code(), Some(5), "{gate:?}");
    let gate_text = String::from_utf8_lossy(&gate.stderr);
    let select = format!("cargo-berth check --reservation {first} --path");
    assert!(
        gate_text.contains(&format!("`{select} <path>`")),
        "{gate_text}"
    );

    let path = "first file.rs";
    let edit = run_edit_hook(root, path, session);
    assert_eq!(edit.status.code(), Some(2), "{edit:?}");
    let refusal = String::from_utf8_lossy(&edit.stderr);
    assert!(refusal.contains("session_worktree_mismatch"), "{refusal}");
    assert!(!refusal.contains("phase_reservation.py"), "{refusal}");
    let command = refusal
        .split('`')
        .find(|part| part.starts_with(&select))
        .expect("find the command that selects the local reservation");
    assert_eq!(command, format!("{select} 'file:{path}'"));
    let check = run_printed_berth(root, command, Some(session));
    assert!(check.status.success(), "{check:?}");
    assert_session_maps_to_owner(root, session, &first);
    assert_edit_authorized(root, path, session);
}

/// Claim `second.rs` in the worktree `second` with `session`, and one file in the root worktree
/// with each key of `root_keys`. A repeated key makes a separate claim. Return the root claims.
fn claim_with_other_keys(
    repository: &TempDir,
    other: &Path,
    session: &str,
    root_keys: &[(&str, &str)],
) -> Vec<String> {
    let root_claims = root_keys
        .iter()
        .map(|(key, path)| {
            let claim = reservation_id(&run_berth_with_session(
                repository.path(),
                &["claim", path, "--json"],
                key,
            ));
            let clear = run_berth_with_session(
                repository.path(),
                &["identity", "clear-session", "--json"],
                key,
            );
            assert!(clear.status.success(), "{clear:?}");
            claim
        })
        .collect();
    let selected = run_berth_with_session(
        other,
        &["claim", "second.rs", "--run", SECOND_RUN, "--json"],
        session,
    );
    assert!(selected.status.success(), "{selected:?}");
    root_claims
}

/// Run drift in the root worktree after a write of a free path.
fn drift_after_a_free_write(root: &Path, session: &str) -> Output {
    fs::write(root.join("added.rs"), "new work").expect("write a free path");
    run_berth_with_session(root, &["drift", "--full", "--json"], session)
}

#[test]
fn drift_uses_the_one_claim_of_another_key_of_the_unit() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_directory, other) = foreign_worktree(&repository, "second");
    let claims = claim_with_other_keys(
        &repository,
        &other,
        "director",
        &[("director.2026-12-14.12:13:07", "first.rs")],
    );
    let output = drift_after_a_free_write(root, "director");
    let envelope = json_output(&output);
    assert!(output.status.success(), "{envelope}");
    assert_eq!(envelope["status"], "widened", "{envelope}");
    assert_eq!(
        envelope["payload"]["data"]["results"][0]["reservation_id"],
        claims[0]
    );
}

#[test]
fn drift_prefers_the_sessions_own_key_to_a_phase_key() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_directory, other) = foreign_worktree(&repository, "second");
    let claims = claim_with_other_keys(
        &repository,
        &other,
        "director",
        &[("director", "first.rs"), ("director.phase-one", "third.rs")],
    );
    let output = drift_after_a_free_write(root, "director");
    let envelope = json_output(&output);
    assert!(output.status.success(), "{envelope}");
    assert_eq!(
        envelope["payload"]["data"]["results"][0]["reservation_id"],
        claims[0]
    );
}

#[test]
fn drift_refuses_two_claims_of_the_unit_and_a_claim_of_another_unit() {
    for root_keys in [
        &[
            ("director.phase-one", "first.rs"),
            ("director.phase-two", "third.rs"),
        ][..],
        &[
            ("director.2026-12-14.12:13:07", "first.rs"),
            ("director.2026-12-15.08:00:00", "third.rs"),
        ],
        &[
            ("director", "first.rs"),
            ("director", "third.rs"),
            ("director.phase-one", "fourth.rs"),
        ],
        &[("designer.phase-one", "first.rs")],
    ] {
        let repository = initialized_repository();
        let (_directory, other) = foreign_worktree(&repository, "second");
        let claims = claim_with_other_keys(&repository, &other, "director", root_keys);
        let separate = claims.iter().collect::<HashSet<_>>();
        assert_eq!(separate.len(), root_keys.len(), "{claims:?}");
        let output = drift_after_a_free_write(repository.path(), "director");
        let envelope = json_output(&output);
        assert_eq!(output.status.code(), Some(5), "{envelope}");
        assert_eq!(
            envelope["payload"]["data"]["kind"], "session_worktree_mismatch",
            "{envelope}"
        );
    }
}

/// The session selects its reservation in the worktree `second`. It can still name the reservation
/// that its phase key made in the root worktree.
#[test]
fn a_named_claim_accepts_a_phase_key_reservation_in_another_worktree() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_directory, other) = foreign_worktree(&repository, "second");
    let claims = claim_with_other_keys(
        &repository,
        &other,
        "director",
        &[
            ("director.phase-one", "first.rs"),
            ("designer.phase-one", "third.rs"),
        ],
    );
    let named = |id: &str| {
        run_berth_with_session(
            root,
            &["claim", "added.rs", "--reservation", id, "--json"],
            "director",
        )
    };
    let foreign = named(&claims[1]);
    assert_eq!(foreign.status.code(), Some(5), "{foreign:?}");
    let own = named(&claims[0]);
    let envelope = json_output(&own);
    assert!(own.status.success(), "{envelope}");
    assert_eq!(envelope["status"], "widened", "{envelope}");

    let drift = run_berth_with_session(
        root,
        &["drift", "--reservation", &claims[0], "--full", "--json"],
        "director",
    );
    let envelope = json_output(&drift);
    assert!(drift.status.success(), "{envelope}");
    assert_eq!(
        envelope["payload"]["data"]["results"][0]["reservation_id"],
        claims[0]
    );
}

/// A named check moves the selection of a session between its worktrees, also for a claim that
/// another key made. The other claims stay active.
#[test]
fn a_named_check_selects_a_claim_in_its_own_worktree() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_second_directory, second) = foreign_worktree(&repository, "second");
    let (_third_directory, third) = foreign_worktree(&repository, "third");
    let claim = |worktree: &Path, path: &str, session: &str| {
        reservation_id(&run_berth_with_session(
            worktree,
            &["claim", path, "--json"],
            session,
        ))
    };
    let local = claim(root, "first.rs", "designer");
    let foreign = claim(&third, "third.rs", "engineer");
    let selected = claim(&second, "second.rs", "director");
    let check = |worktree: &Path, id: &str, path: &str| {
        run_berth_with_session(
            worktree,
            &["check", "--reservation", id, path, "--json"],
            "director",
        )
    };

    let refused = check(root, &foreign, "third.rs");
    assert_eq!(refused.status.code(), Some(5), "{refused:?}");
    assert_session_maps_to_owner(root, "director", &selected);

    let moved = check(root, &local, "first.rs");
    assert!(moved.status.success(), "{moved:?}");
    assert_session_maps_to_owner(root, "director", &local);
    let widened = run_berth_with_session(
        root,
        &["claim", "added.rs", "--reservation", &local, "--json"],
        "director",
    );
    assert_eq!(json_output(&widened)["status"], "widened", "{widened:?}");

    let returned = check(&second, &selected, "second.rs");
    assert!(returned.status.success(), "{returned:?}");
    assert_session_maps_to_owner(root, "director", &selected);
    for id in [&local, &foreign, &selected] {
        let board = run_berth(root, ["board", "--reservation", id, "--json"]);
        assert_eq!(
            json_output(&board)["payload"]["data"]["lifecycle"]["status"],
            "active",
            "{board:?}"
        );
    }
}

fn assert_edit_authorized(root: &Path, path: &str, session: &str) {
    let edit = run_edit_hook(root, path, session);
    assert!(edit.status.success(), "{edit:?}");
    assert!(edit.stderr.is_empty(), "{edit:?}");
    if !edit.stdout.is_empty() {
        assert_eq!(
            json_output(&edit)["systemMessage"],
            "cargo-berth authorized this edit and stated the detail below itself."
        );
    }
}

fn assert_selected_checkout_accepts_work(root: &Path, session: &str) {
    assert_edit_authorized(root, "second.rs", session);
    let claim = run_berth_with_session(root, &["claim", "more.rs", "--json"], session);
    assert!(claim.status.success(), "{claim:?}");
    fs::write(root.join("second.rs"), "selected work").expect("write the selected file");
    GIT.run_without_hooks(root, ["add", "second.rs"]);
    GIT.run_without_hooks(root, ["commit", "-qm", "selected work"]);
    let result = run_selection_gate(root, session, "HEAD");
    assert!(result.status.success(), "{result:?}");
}

fn run_selection_gate(root: &Path, session: &str, proposed: &str) -> Output {
    let tips = Command::new(GIT_BINARY)
        .args(["rev-parse", "refs/heads/main", proposed])
        .current_dir(root)
        .output()
        .expect("read the gate tips");
    assert!(tips.status.success(), "{tips:?}");
    let tips = String::from_utf8(tips.stdout).expect("Git object names");
    let mut gate = berth_command(BERTH_EXECUTABLE)
        .args(["__reference-transaction", "prepared", "refs/heads/main"])
        .current_dir(root)
        .env("CARGO_BERTH_REFERENCE_TRANSACTION_ISSUING_DIRECTORY", root)
        .env_remove(RUN_ENVIRONMENT)
        .env(SESSION_ENVIRONMENT, session)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the commit gate");
    writeln!(
        gate.stdin.take().expect("gate input"),
        "{} refs/heads/main",
        tips.trim().replace('\n', " ")
    )
    .expect("send the proposed commit");
    gate.wait_with_output().expect("run the commit gate")
}

#[test]
fn bash_drift_preserves_the_selected_worktree_after_session_index_recovery() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_directory, other) = foreign_worktree(&repository, "selected");
    let session = "shared-key";
    let first = reservation_id(&run_berth_with_session(
        root,
        &["claim", "first.rs", "--run", FIRST_RUN, "--json"],
        session,
    ));
    let clear = run_berth_with_session(root, &["identity", "clear-session", "--json"], session);
    assert!(clear.status.success(), "{clear:?}");
    let second = reservation_id(&run_berth_with_session(
        &other,
        &["claim", "second.rs", "--run", SECOND_RUN, "--json"],
        session,
    ));
    let bash = || {
        let payload = serde_json::json!({
            "tool_name": "Bash", "cwd": root, "session_id": session,
            "tool_input": {"command": "true"},
        });
        let output = spawn_hook_verb(
            Path::new(BERTH_EXECUTABLE),
            root,
            "post-tool-use",
            &serde_json::to_vec(&payload).expect("encode Bash call"),
            &AmbientHarnessSession::Absent,
        )
        .expect("run the Bash hook");
        assert!(output.status.success(), "{output:?}");
    };
    bash();
    fs::write(root.join("added.rs"), "new work").expect("write a free path");
    bash();
    assert!(journal_events(root).iter().any(|event| {
        event["op"] == "widen"
            && event["reservation_id"] == first
            && event["added_scopes"]
                .as_array()
                .is_some_and(|scopes| scopes.iter().any(|scope| scope["path"] == "added.rs"))
    }));
    assert_session_maps_to_owner(root, session, &second);
    fs::remove_file(root.join(SESSION_MAPPING_PATH)).expect("remove the session index");
    let rebuild = run_berth_with_session(
        root,
        &["claim", "rebuild.rs", "--run", FIRST_RUN, "--json"],
        "rebuild",
    );
    assert!(rebuild.status.success(), "{rebuild:?}");
    assert_session_maps_to_owner(root, session, &second);
    assert_selected_checkout_accepts_work(&other, session);
}

#[test]
fn explicit_drift_preserves_the_selection_and_an_explicit_check_changes_it() {
    let repository = initialized_repository();
    let root = repository.path();
    let session = "shared-key";
    let first = reservation_id(&run_berth_with_session(
        root,
        &["claim", "first.rs", "--run", FIRST_RUN, "--json"],
        session,
    ));
    let clear = run_berth_with_session(root, &["identity", "clear-session", "--json"], session);
    assert!(clear.status.success(), "{clear:?}");
    let second = reservation_id(&run_berth_with_session(
        root,
        &["claim", "second.rs", "--run", FIRST_RUN, "--json"],
        session,
    ));
    assert_ne!(first, second);
    fs::write(root.join("drift.rs"), "local work").expect("write a free path");
    let drift = run_berth_with_session(
        root,
        &["drift", "--reservation", &first, "--full", "--json"],
        session,
    );
    let report = json_output(&drift);
    assert_eq!(report["status"], "widened", "{report}");
    assert_eq!(
        report["payload"]["data"]["results"][0]["reservation_id"],
        first
    );
    assert_session_maps_to_owner(root, session, &second);
    let check = run_berth_with_session(
        root,
        &["check", "--reservation", &first, "free.rs", "--json"],
        session,
    );
    let response = json_output(&check);
    assert_eq!(
        response["payload"]["data"]["acquisition"]["kind"], "widened",
        "{response}"
    );
    assert_session_maps_to_owner(root, session, &first);
}

#[test]
fn direct_drift_selects_the_presented_run_for_an_unmapped_session() {
    let repository = initialized_repository();
    let root = repository.path();
    let claimed = reservation_id(&run_berth_with_session(
        root,
        &["claim", "seed.rs", "--run", FIRST_RUN, "--json"],
        "owner",
    ));
    let session = "unmapped";
    fs::remove_file(root.join(".git/cargo-berth-run-id")).expect("remove the run marker");
    fs::write(root.join("added.rs"), "new work").expect("write a free path");
    let drift = berth_command(BERTH_EXECUTABLE)
        .args(["drift", "--full", "--json"])
        .current_dir(root)
        .env(RUN_ENVIRONMENT, FIRST_RUN)
        .env(SESSION_ENVIRONMENT, session)
        .output()
        .expect("run direct drift");
    let report = json_output(&drift);
    assert_eq!(report["status"], "widened", "{report}");
    assert_eq!(
        report["payload"]["data"]["results"][0]["reservation_id"],
        claimed
    );
    assert_session_maps_to_owner(root, session, &claimed);
}

#[test]
fn drift_refuses_a_foreign_selection_without_one_owned_worktree_claim() {
    let session = "shared-key";
    for owners in [vec!["other-key"], vec![session, session]] {
        let repository = initialized_repository();
        let root = repository.path();
        let (_directory, other) = foreign_worktree(&repository, "selected");
        for (owner, path) in owners.into_iter().zip(["one.rs", "two.rs"]) {
            let claim =
                run_berth_with_session(root, &["claim", path, "--run", FIRST_RUN, "--json"], owner);
            assert!(claim.status.success(), "{claim:?}");
            let clear =
                run_berth_with_session(root, &["identity", "clear-session", "--json"], owner);
            assert!(clear.status.success(), "{clear:?}");
        }
        let selected = reservation_id(&run_berth_with_session(
            &other,
            &["claim", "selected.rs", "--run", SECOND_RUN, "--json"],
            session,
        ));
        let refused = run_berth_with_session(root, &["drift", "--json"], session);
        assert_eq!(refused.status.code(), Some(5), "{refused:?}");
        let envelope = json_output(&refused);
        assert_coordination_identity_rejection(
            &envelope,
            "session_worktree_mismatch",
            &["rerun_from_holding_worktree"],
        );
        let message = envelope["message"].as_str().expect("read the refusal");
        assert!(
            message.starts_with(&format!(
                "Reservation {selected} for coordination run {SECOND_RUN} is active in "
            )),
            "{message}"
        );
        assert!(
            message.contains(&format!(
                "Session key {session:?} selects this reservation."
            )),
            "{message}"
        );
        assert!(message.ends_with("No state changed."), "{message}");
    }
}

#[test]
fn identity_refusal_output_has_no_manual_session_assignment() {
    let repository = initialized_repository();
    let (_worktree_directory, issuing_root) = foreign_worktree(&repository, "issuing");
    let session = "reserved-work";
    let claim = run_berth_with_session(repository.path(), &["claim", "held.rs", "--json"], session);
    assert!(claim.status.success(), "{claim:?}");

    for output in [
        run_berth_with_session(&issuing_root, &["check", "held.rs", "--json"], session),
        run_berth_with_session(&issuing_root, &["drift", "--full", "--json"], session),
        run_edit_hook(&issuing_root, "held.rs", session),
    ] {
        assert!(!output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stdout.contains("phase_reservation.py claim")
                || stderr.contains("phase_reservation.py claim"),
            "{output:?}"
        );
        assert!(!stdout.contains(SESSION_ENVIRONMENT), "{stdout}");
        assert!(!stderr.contains(SESSION_ENVIRONMENT), "{stderr}");
    }
}

#[test]
fn explicit_check_claim_and_drift_name_the_reservations_checkout() {
    let repository = initialized_repository();
    let (_worktree_directory, issuing_root) = foreign_worktree(&repository, "issuing-explicit");
    let (_target_directory, target_root) = foreign_worktree(&repository, "target-explicit");
    let target_root = target_root
        .canonicalize()
        .expect("canonical reservation folder");
    let mapped_session = "mapped-work";
    let target_session = "target-work";
    let mapped = run_berth_with_session(
        repository.path(),
        &["claim", "file:mapped.rs", "--run", FIRST_RUN, "--json"],
        mapped_session,
    );
    assert!(mapped.status.success(), "{mapped:?}");
    let mapped_id = reservation_id(&mapped);
    let claim = run_berth_with_session(
        &target_root,
        &["claim", "file:issued.rs", "--run", SECOND_RUN, "--json"],
        target_session,
    );
    assert!(claim.status.success(), "{claim:?}");
    let reservation = reservation_id(&claim);
    let holder = repository.path().canonicalize().expect("canonical holder");
    let issuer = issuing_root.canonicalize().expect("canonical issuer");
    let holding_root = holder.display();
    let issuing_folder = issuer.display();
    let target_folder = target_root.display();
    let commands: [&[&str]; 3] = [
        &[
            "check",
            "--reservation",
            &reservation,
            "file:issued.rs",
            "--json",
        ],
        &[
            "claim",
            "--reservation",
            &reservation,
            "file:more.rs",
            "--json",
        ],
        &["drift", "--full", "--reservation", &reservation, "--json"],
    ];
    for arguments in commands {
        let refused = run_berth_with_session(&issuing_root, arguments, mapped_session);
        assert_eq!(refused.status.code(), Some(5), "{refused:?}");
        let envelope = json_output(&refused);
        assert_coordination_identity_rejection(&envelope, "session_worktree_mismatch", &[]);
        let facts = &envelope["payload"]["data"];
        let holding_worktree_id = facts["holding_worktree_id"].as_str().expect("holder id");
        let issuing_worktree_id = facts["issuing_worktree_id"].as_str().expect("issuer id");
        assert_eq!(
            envelope["message"],
            format!(
                "Reservation {mapped_id} for coordination run {FIRST_RUN} is active in {holding_root} ({holding_worktree_id}). This command ran in {issuing_folder} ({issuing_worktree_id}). Session key {mapped_session:?} selects this reservation. This session works under the work name of {holding_root}. The step belongs to the work in {target_folder} for reservation {reservation}. Run the step from the session that has that work. For unit work, dispatch the step to the worker of that phase. Run `cargo-berth board --json` in that session to verify the reservation. No state changed."
            )
        );
        let retried = run_berth_with_session(&target_root, arguments, target_session);
        assert!(retried.status.success(), "{retried:?}");
    }

    let unknown = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0ab0";
    let refused = run_berth_with_session(
        &issuing_root,
        &[
            "check",
            "--reservation",
            unknown,
            "file:issued.rs",
            "--json",
        ],
        mapped_session,
    );
    assert_eq!(refused.status.code(), Some(5), "{refused:?}");
    let envelope = json_output(&refused);
    assert_coordination_identity_rejection(&envelope, "session_worktree_mismatch", &[]);
    let facts = &envelope["payload"]["data"];
    let holding_worktree_id = facts["holding_worktree_id"].as_str().expect("holder id");
    let issuing_worktree_id = facts["issuing_worktree_id"].as_str().expect("issuer id");
    assert_eq!(
        envelope["message"],
        format!(
            "Reservation {mapped_id} for coordination run {FIRST_RUN} is active in {holding_root} ({holding_worktree_id}). This command ran in {issuing_folder} ({issuing_worktree_id}). Session key {mapped_session:?} selects this reservation. The original command names unknown reservation {unknown}. Run `cargo-berth board --json` to find an active reservation. No state changed."
        )
    );
}

#[test]
fn mismatch_keeps_the_same_recovery_actions_when_two_keys_select_the_reservation() {
    let repository = initialized_repository();
    let root = repository
        .path()
        .canonicalize()
        .expect("canonical holder folder");
    let (_worktree_directory, issuing_root) = foreign_worktree(&repository, "issuing-check");
    let issuing_root = issuing_root
        .canonicalize()
        .expect("canonical issuing folder");
    let worker = "holder-worker";
    let director = "holder-director";
    let reservation = reservation_id(&run_berth_with_session(
        &root,
        &["claim", "held.rs", "--run", FIRST_RUN, "--json"],
        worker,
    ));
    let issuing_reservation = reservation_id(&run_berth_with_session(
        &issuing_root,
        &["claim", "other.rs", "--run", SECOND_RUN, "--json"],
        "issuing-owner",
    ));
    assert_ne!(reservation, issuing_reservation);
    let arguments = ["check", "held.rs", "--json"];
    let original = json_output(&run_berth_with_session(&issuing_root, &arguments, worker));
    assert_coordination_identity_rejection(
        &original,
        "session_worktree_mismatch",
        &["rerun_from_holding_worktree"],
    );

    let selection = run_berth_with_session(
        &root,
        &["check", "--reservation", &reservation, "held.rs", "--json"],
        director,
    );
    assert!(selection.status.success(), "{:#}", json_output(&selection));

    let mismatch = json_output(&run_berth_with_session(&issuing_root, &arguments, worker));
    let facts = &mismatch["payload"]["data"];
    assert_eq!(
        facts["recovery_actions"],
        original["payload"]["data"]["recovery_actions"],
    );
    let message = mismatch["message"].as_str().expect("read the refusal");
    assert_eq!(
        refusal_detail(&mismatch),
        format!("COORDINATION IDENTITY: session_worktree_mismatch. {message}")
    );
    let holding_worktree_id = facts["holding_worktree_id"].as_str().expect("holder id");
    let issuing_worktree_id = facts["issuing_worktree_id"].as_str().expect("issuer id");
    let holding_folder = root.display();
    let issuing_folder = issuing_root.display();
    assert_eq!(
        message,
        format!(
            "Reservation {reservation} for coordination run {FIRST_RUN} is active in {holding_folder} ({holding_worktree_id}). This command ran in {issuing_folder} ({issuing_worktree_id}). Session key {worker:?} selects this reservation. Session key {director:?} also selects this reservation. To continue the mapped work, run `cd {holding_folder} && {BERTH_EXECUTABLE} check --json --path held.rs`. For work in the issuing folder, start it with `~/.claude/scripts/lib/py ~/.claude/scripts/direct/phase_reservation.py claim --session-dir <unit run directory> --phase <work id> --repo {issuing_folder}`. Run the command from the session for that work. No state changed."
        )
    );
    assert_eq!(facts["reservation_id"], reservation.as_str());

    let rerun = &facts["recovery_actions"][0];
    assert_eq!(rerun["cwd"].as_str(), root.to_str());
    let argv: Vec<String> = serde_json::from_value(rerun["argv"].clone()).expect("read rerun argv");
    let result = berth_command(&argv[0])
        .args(&argv[1..])
        .current_dir(rerun["cwd"].as_str().expect("read the holder folder"))
        .env_remove(RUN_ENVIRONMENT)
        .env(SESSION_ENVIRONMENT, worker)
        .output()
        .expect("execute the rerun from the holder folder");
    let rerun_result = json_output(&result);
    assert!(result.status.success(), "{rerun_result:#}");
    assert_eq!(
        rerun_result["payload"]["data"]["acquisition"]["reservation_id"],
        reservation
    );
}

#[test]
fn named_check_binds_the_session_and_edit_hooks_choose_the_path_owner() {
    let repository = initialized_repository();
    let root = repository.path();
    let director = "home-director";
    let plan = "docs/cargo-port/cargo-liner-handler.md";
    let p4_path = "src/fault.rs";
    let lfo_paths = [
        "crates/hana/src/annunciator/mod.rs",
        "src/tool/fault_feed.rs",
        "tests/annunciator_turned_panel/mod.rs",
        "tests/control_tool_creation/first_frame_geometry.rs",
        "tests/rear_jack_pixels/assembly_button_pixels.rs",
    ];
    let first = run_berth_with_session(
        root,
        &["claim", plan, "--run", FIRST_RUN, "--json"],
        director,
    );
    let selected = reservation_id(&first);
    let phase_arguments = ["claim", plan, p4_path, "--run", FIRST_RUN, "--json"]
        .into_iter()
        .chain(lfo_paths)
        .collect::<Vec<_>>();
    let second = run_berth_with_session(root, &phase_arguments, "home-director.phase-47");
    let owner = reservation_id(&second);
    let cleared = run_berth_with_session(root, &["identity", "clear-session", "--json"], director);
    assert!(cleared.status.success(), "{:#}", json_output(&cleared));

    let ambiguous = run_edit_hook(root, plan, director);
    assert_eq!(ambiguous.status.code(), Some(2), "{ambiguous:?}");
    assert!(
        String::from_utf8_lossy(&ambiguous.stderr)
            .contains("could not select one active reservation")
    );

    let recovered = run_berth_with_session(
        root,
        &["check", "--reservation", &selected, plan, "--json"],
        director,
    );
    assert!(recovered.status.success(), "{:#}", json_output(&recovered));
    let edit = run_edit_hook(root, plan, director);
    assert!(edit.status.success(), "{edit:?}");

    let p4_edit = run_edit_hook(root, p4_path, "p4-worker");
    assert!(p4_edit.status.success(), "{p4_edit:?}");
    let mappings: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join(SESSION_MAPPING_PATH)).expect("read session mappings"),
    )
    .expect("parse session mappings");
    assert_eq!(mappings["identities"]["p4-worker"]["reservation_id"], owner);

    let cleared = run_berth_with_session(root, &["identity", "clear-session", "--json"], director);
    assert!(cleared.status.success(), "{:#}", json_output(&cleared));
    for path in lfo_paths {
        let check = run_berth(root, ["check", "--reservation", &selected, path, "--json"]);
        let response = json_output(&check);
        assert!(check.status.success(), "{response:#}");
        assert_eq!(
            response["payload"]["data"]["acquisition"]["kind"],
            "widened"
        );
    }
    let board = json_output(&run_berth(root, ["board", "--json"]));
    let scopes = reservation_row(&board, &selected)["scopes"]
        .as_array()
        .expect("read board scopes");
    for path in lfo_paths {
        assert!(
            scopes.contains(&serde_json::json!({"kind": "file", "path": path})),
            "{scopes:?}"
        );
    }
    assert!(
        !scopes.contains(&serde_json::json!({"kind": "file", "path": p4_path})),
        "{scopes:?}"
    );
}

fn run_edit_hook(root: &Path, relative_path: &str, session: &str) -> Output {
    run_file_hook(root, relative_path, session, "Edit")
}

fn run_file_hook(root: &Path, relative_path: &str, session: &str, tool_name: &str) -> Output {
    let payload = serde_json::json!({
        "tool_name": tool_name,
        "cwd": root,
        "session_id": session,
        "tool_input": {"file_path": root.join(relative_path)},
    });
    spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        root,
        "pre-tool-use",
        &serde_json::to_vec(&payload).expect("encode edit payload"),
        &AmbientHarnessSession::Absent,
    )
    .expect("run edit hook without a coordination run")
}

#[test]
fn claim_and_check_refuse_multiple_paths_in_one_argument() {
    let repository = initialized_repository();
    fs::write(repository.path().join("notes"), "").expect("create an existing argument part");
    let arguments = [
        "camera/editor_camera.rs render/glyph_cache.rs",
        "tree:src/panel\tsrc/layout",
        "src/panel\u{2003}src/layout",
        "notes not created.rs",
    ];
    for verb in ["claim", "check"] {
        for argument in arguments {
            let output = run_berth(repository.path(), [verb, argument, "--json"]);
            let envelope = json_output(&output);
            assert_eq!(output.status.code(), Some(5), "{envelope:#}");
            assert_eq!(envelope["status"], "invalid_input");
            let message = envelope["message"]
                .as_str()
                .expect("read the rejection reason");
            assert!(
                message.starts_with("path_contains_whitespace:"),
                "{envelope:#}"
            );
        }
    }

    let subdirectory = repository.path().join("subdirectory");
    fs::create_dir(&subdirectory).expect("create a nested invocation directory");
    fs::create_dir(repository.path().join("existing folder")).expect("create a space-named folder");
    let checked = run_berth(&subdirectory, ["check", "tree:existing folder", "--json"]);
    assert!(checked.status.success(), "{:#}", json_output(&checked));
}

/// A phase answer keeps its explicit reservation in the command and widens that phase.
#[test]
fn incomplete_named_phase_answer_prints_a_claim_with_a_choice() {
    let repository = initialized_repository();
    let (_requester_directory, requester) = foreign_worktree(&repository, "requester");
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "holder");
    let holders = two_holders_of_the_library(repository.path(), &holder_root);
    fs::write(requester.join("-director's notes.rs"), "").expect("create the quoted path");
    let phase = run_berth_with_session(
        &requester,
        &["claim", "file:src/own.rs", "--json"],
        "director.phase-A",
    );
    assert!(phase.status.success(), "{:#}", json_output(&phase));
    let phase_id = reservation_id(&phase);
    let phase_envelope = json_output(&phase);
    let phase_run = phase_envelope["payload"]["data"]["coordination_run_id"]
        .as_str()
        .expect("phase coordination run");
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());
    let reason = "both holders build on this phase";
    let refused = run_berth_with_session(
        &requester,
        &[
            "claim",
            "--reservation",
            &phase_id,
            "--run",
            phase_run,
            "--before",
            &holders[0],
            "--overlap-why",
            reason,
            "--json",
            "--",
            "file:src/lib.rs",
            "-director's notes.rs",
        ],
        "director",
    );
    let envelope = json_output(&refused);
    let command = format!(
        "cargo-berth claim --path file:src/lib.rs --path='-director'\\''s notes.rs' --reservation {phase_id} --run {phase_run} --before {} --before-or-after {} --overlap-why='{reason}' --json",
        holders[0], holders[1],
    );
    let message = format!(
        "The answer names {} but not {}, which also holds paths that overlap the requested paths; one claim answers every holder. Run: `{command}`",
        holders[0], holders[1],
    );
    assert_eq!(refused.status.code(), Some(1), "{envelope:#}");
    assert_eq!(envelope["status"], "blocked_by_overlap");
    assert_eq!(envelope["blocked_by"], serde_json::json!(holders));
    assert_eq!(envelope["message"], message);
    assert!(
        refusal_detail(&envelope).starts_with(&message),
        "{envelope:#}"
    );
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &envelope,
    );

    let completed = run_printed_claim_with_choice(&requester, &envelope, "--before");
    let completed_envelope = json_output(&completed);
    assert!(completed.status.success(), "{completed_envelope:#}");
    assert_eq!(completed_envelope["status"], "widened");
    assert_eq!(
        completed_envelope["reservations"],
        serde_json::json!([phase_id])
    );
    assert_eq!(
        completed_envelope["payload"]["data"]["acquisition"]["coordination_run_id"],
        phase_run
    );
    let recorded = last_journal_event(repository.path());
    assert_eq!(recorded["op"], "widen");
    assert_eq!(recorded["reservation_id"], phase_id);
    let scopes = recorded["added_scopes"].as_array().expect("widened scopes");
    assert!(
        scopes.contains(&serde_json::json!({"kind": "file", "path": "-director's notes.rs"})),
        "{recorded:#}"
    );
    assert!(
        scopes.contains(&serde_json::json!({"kind": "file", "path": "src/lib.rs"})),
        "{recorded:#}"
    );
    assert_before_edges(repository.path(), &holders, reason);
}

/// Mixed directions leave the remaining holder's direction to the caller.
#[test]
fn incomplete_mixed_answer_prints_a_choice_for_the_missing_holder() {
    let repository = initialized_repository();
    let (_requester_directory, requester) = foreign_worktree(&repository, "requester");
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "holder");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third-holder");
    let mut holders = Vec::from(two_holders_of_the_library(repository.path(), &holder_root));
    dirty_source(&third_root, "src/lib.rs");
    let third = run_berth(
        &third_root,
        [
            "claim",
            "file:src/lib.rs",
            "--before",
            &holders[0],
            "--before",
            &holders[1],
            "--overlap-why",
            "third holder goes first",
            "--json",
        ],
    );
    assert!(third.status.success(), "{:#}", json_output(&third));
    holders.push(reservation_id(&third));
    holders.sort();
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());
    let reason = "the remaining direction needs a decision";
    let refused = run_berth(
        &requester,
        [
            "claim",
            "file:src/lib.rs",
            "--before",
            &holders[0],
            "--after",
            &holders[1],
            "--overlap-why",
            reason,
            "--json",
        ],
    );
    let envelope = json_output(&refused);
    let command = format!(
        "cargo-berth claim --path file:src/lib.rs --before {} --after {} --before-or-after {} --overlap-why='{reason}' --json",
        holders[0], holders[1], holders[2],
    );
    let message = format!(
        "The answer names {}, {} but not {}, which also holds paths that overlap the requested paths; one claim answers every holder. Run: `{command}`",
        holders[0], holders[1], holders[2],
    );
    assert_eq!(refused.status.code(), Some(1), "{envelope:#}");
    assert_eq!(envelope["status"], "blocked_by_overlap");
    assert_eq!(envelope["blocked_by"], serde_json::json!(holders));
    assert_eq!(envelope["message"], message);
    assert!(
        refusal_detail(&envelope).starts_with(&message),
        "{envelope:#}"
    );
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &envelope,
    );
}

/// Execute the shell command users copy, substituting only the tested binary's location.
fn run_printed_claim(root: &Path, envelope: &serde_json::Value) -> Output {
    run_printed_berth(root, printed_claim(envelope), None)
}

/// Execute the printed command after the caller replaces each choice with `direction`.
fn run_printed_claim_with_choice(
    root: &Path,
    envelope: &serde_json::Value,
    direction: &str,
) -> Output {
    let command = printed_claim(envelope).replace("--before-or-after", direction);
    run_printed_berth(root, &command, None)
}

fn printed_claim(envelope: &serde_json::Value) -> &str {
    envelope["message"]
        .as_str()
        .expect("refusal message")
        .split("Run: `")
        .nth(1)
        .expect("complete command")
        .strip_suffix('`')
        .expect("command terminator")
}

fn run_printed_berth(root: &Path, command: &str, session: Option<&str>) -> Output {
    let berth_directory = Path::new(BERTH_EXECUTABLE)
        .parent()
        .expect("berth executable should have a parent directory");
    let original_path = std::env::var_os("PATH").expect("test PATH should exist");
    let path = std::env::join_paths(
        std::iter::once(berth_directory.to_path_buf()).chain(std::env::split_paths(&original_path)),
    )
    .expect("test PATH should join");
    let mut shell = berth_command(SHELL_BINARY);
    shell
        .args([SHELL_COMMAND_ARG, command])
        .env("PATH", path)
        .current_dir(root)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT);
    if let Some(session) = session {
        shell.env("CLAUDE_CODE_SESSION_ID", session);
    }
    shell.output().expect("printed command should execute")
}

fn assert_before_edges(repository: &Path, holders: &[String], reason: &str) {
    let recorded = last_journal_event(repository);
    let authorization = &recorded["authorization"];
    assert_eq!(authorization["kind"], "sequence_per_holder");
    assert_eq!(authorization["reason"], reason);
    let recorded_holders = authorization["holders"]
        .as_array()
        .expect("per-holder edges");
    assert_eq!(recorded_holders.len(), holders.len());
    let mut blockers = recorded_holders
        .iter()
        .map(|holder| {
            assert_eq!(holder["direction"], "requester_before_holder");
            assert!(holder["edge_id"].as_str().is_some_and(|id| !id.is_empty()));
            holder["blocker"].as_str().expect("edge holder").to_owned()
        })
        .collect::<Vec<_>>();
    blockers.sort();
    assert_eq!(blockers, holders);
    let unique_edges = recorded_holders
        .iter()
        .map(|holder| &holder["edge_id"])
        .collect::<HashSet<_>>();
    assert_eq!(
        unique_edges.len(),
        holders.len(),
        "each holder has a distinct edge"
    );
}

/// One claim names both holders of a path with one `--after` each: one `claim` record carries a
/// `sequence_per_holder` authorization with an ordering edge per holder, and the board holds
/// the requester behind both holders.
#[test]
fn one_claim_sequences_after_both_holders_of_a_path() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    let holders = two_holders_of_the_library(repository.path(), &third_root);
    let named = holders.iter().map(String::as_str).collect::<Vec<_>>();

    let answered = claim_after_every_named(&second_root, &named);
    let envelope = json_output(&answered);

    assert_eq!(answered.status.code(), Some(0), "{envelope:#}");
    assert_eq!(envelope["status"], "claimed");
    let requester_id = envelope["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("the claim should return its reservation id");
    let recorded = last_journal_event(repository.path());
    assert_eq!(recorded["op"], "claim");
    assert_eq!(recorded["reservation_id"], requester_id);
    let authorization = &recorded["authorization"];
    assert_eq!(authorization["kind"], "sequence_per_holder");
    assert_eq!(authorization["reason"], AFTER_EVERY_HOLDER_REASON);
    let mut recorded_edges = authorization["holders"]
        .as_array()
        .expect("a several-holder answer records its holders")
        .iter()
        .map(|holder| {
            assert_eq!(holder["direction"], "holder_before_requester", "{holder:#}");
            ordering_pair(&holder["blocker"], &holder["edge_id"])
        })
        .collect::<Vec<_>>();
    recorded_edges.sort();
    assert_eq!(
        recorded_edges
            .iter()
            .map(|(blocker, _)| blocker.as_str())
            .collect::<Vec<_>>(),
        named
    );
    let edge_ids = recorded_edges
        .iter()
        .map(|(_, edge_id)| edge_id.as_str())
        .collect::<HashSet<_>>();
    assert_eq!(
        edge_ids.len(),
        recorded_edges.len(),
        "each holder should record its own ordering edge: {authorization:#}"
    );

    let board = run_berth(repository.path(), ["board", "--json"]);
    assert!(
        board.status.success(),
        "{}",
        String::from_utf8_lossy(&board.stdout)
    );
    let board_json = json_output(&board);
    let mut waiting_edges = board_json["payload"]["data"]["waiting"]["entries"]
        .as_array()
        .expect("the board should list its waiting entries")
        .iter()
        .filter(|entry| entry["successor"] == requester_id)
        .map(|entry| {
            assert_eq!(entry["hold"], "ordering_edge", "{entry:#}");
            ordering_pair(&entry["predecessor"], &entry["edge_id"])
        })
        .collect::<Vec<_>>();
    waiting_edges.sort();
    assert_eq!(
        waiting_edges, recorded_edges,
        "both holders should hold the requester"
    );
    assert!(
        check(&second_root, &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );
}

/// One claim names one holder of a path with `--after` and the other with `--before`: one
/// `claim` record carries a `sequence_per_holder` authorization whose edges each point the way
/// their own flag chose, and the board holds the requester behind the first holder and the second
/// holder behind the requester.
#[test]
fn one_claim_orders_after_one_holder_and_before_the_other() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    let [earlier_holder, later_holder] = two_holders_of_the_library(repository.path(), &third_root);

    let answered = run_berth(
        &second_root,
        [
            "claim",
            "file:src/lib.rs",
            "--run",
            SECOND_RUN,
            "--after",
            &earlier_holder,
            "--before",
            &later_holder,
            "--overlap-why",
            MIXED_ANSWER_REASON,
            "--why",
            "protect the requester file",
            "--json",
        ],
    );
    let envelope = json_output(&answered);

    assert_eq!(answered.status.code(), Some(0), "{envelope:#}");
    assert_eq!(envelope["status"], "claimed");
    let requester_id = envelope["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("the claim should return its reservation id");
    let recorded = last_journal_event(repository.path());
    assert_eq!(recorded["op"], "claim");
    assert_eq!(recorded["reservation_id"], requester_id);
    let authorization = &recorded["authorization"];
    assert_eq!(authorization["kind"], "sequence_per_holder");
    assert_eq!(authorization["reason"], MIXED_ANSWER_REASON);
    let recorded_holders = authorization["holders"]
        .as_array()
        .expect("a several-holder answer records its holders");
    assert_eq!(recorded_holders.len(), 2, "{authorization:#}");
    let recorded_edge = |holder: &str, direction: &str| {
        let entry = recorded_holders
            .iter()
            .find(|entry| entry["blocker"] == holder)
            .expect("each named holder should record an edge");
        assert_eq!(entry["direction"], direction, "{entry:#}");
        ordering_pair(&entry["blocker"], &entry["edge_id"]).1
    };
    let after_edge = recorded_edge(&earlier_holder, "holder_before_requester");
    let before_edge = recorded_edge(&later_holder, "requester_before_holder");
    assert_ne!(
        after_edge, before_edge,
        "each holder should record its own edge"
    );

    let board = run_berth(repository.path(), ["board", "--json"]);
    assert!(
        board.status.success(),
        "{}",
        String::from_utf8_lossy(&board.stdout)
    );
    let board_json = json_output(&board);
    let waiting_edges = board_json["payload"]["data"]["waiting"]["entries"]
        .as_array()
        .expect("the board should list its waiting entries")
        .iter()
        .filter(|entry| entry["hold"] == "ordering_edge")
        .map(|entry| {
            let (predecessor, edge_id) = ordering_pair(&entry["predecessor"], &entry["edge_id"]);
            let successor = entry["successor"]
                .as_str()
                .expect("an ordering hold should name its successor")
                .to_owned();
            (predecessor, successor, edge_id)
        })
        .collect::<HashSet<_>>();
    assert_eq!(
        waiting_edges,
        HashSet::from([
            (earlier_holder, requester_id.to_owned(), after_edge),
            (requester_id.to_owned(), later_holder, before_edge),
        ]),
        "the first holder should hold the requester, and the requester the second holder"
    );
}

/// GM's case: two holders of the library were released as integrated before the claim, and one
/// holder is live. Naming the released holders as well is refused with `blocked_by` naming only
/// the live holder, and `--before` the live holder alone records the one-holder `sequence`.
#[test]
fn released_holders_are_no_longer_answered_and_naming_them_is_refused() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    let released_holders = [
        integrated_holder_of_the_library(repository.path()),
        integrated_holder_of_the_library(repository.path()),
    ];
    dirty_source(&third_root, "src/lib.rs");
    let live_holder = reservation_id(&claim_explicit(
        &third_root,
        "file:src/lib.rs",
        THIRD_RUN,
        "protect the live holder file",
    ));
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());

    let naming_released = run_berth(
        &second_root,
        [
            "claim",
            "file:src/lib.rs",
            "--run",
            SECOND_RUN,
            "--after",
            &released_holders[0],
            "--after",
            &released_holders[1],
            "--before",
            &live_holder,
            "--overlap-why",
            MIXED_ANSWER_REASON,
            "--why",
            "protect the requester file",
            "--json",
        ],
    );
    let refusal = json_output(&naming_released);

    assert_eq!(naming_released.status.code(), Some(1), "{refusal:#}");
    assert_eq!(refusal["status"], "blocked_by_overlap");
    assert_eq!(refusal["blocked_by"], serde_json::json!([live_holder]));
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &refusal,
    );

    let answered = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--before",
        &live_holder,
        AnswerReasons::new(
            "protect the requester file",
            "the live holder builds on this claim",
        ),
    );
    let envelope = json_output(&answered);

    assert_eq!(answered.status.code(), Some(0), "{envelope:#}");
    let authorization = &last_journal_event(repository.path())["authorization"];
    assert_eq!(authorization["kind"], "sequence", "{authorization:#}");
    assert_eq!(authorization["blocker"], live_holder.as_str());
    assert_eq!(authorization["direction"], "requester_before_holder");
}

/// An answer naming both holders and also a reservation that shares nothing with the claim is
/// refused with the obsolete answer identified, and the refusal is journalled.
#[test]
fn a_sequence_answer_naming_a_reservation_that_does_not_conflict_is_refused() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    let holders = two_holders_of_the_library(repository.path(), &third_root);
    let unrelated_id = reservation_id(&claim_explicit(
        &second_root,
        "file:src/own.rs",
        SECOND_RUN,
        "protect a file no holder shares",
    ));
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());
    let named = holders
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(unrelated_id.as_str()))
        .collect::<Vec<_>>();

    let blocked = claim_after_every_named(&second_root, &named);
    let blocked_envelope = json_output(&blocked);

    assert_eq!(blocked.status.code(), Some(1), "{blocked_envelope:#}");
    assert_eq!(blocked_envelope["status"], "blocked_by_overlap");
    assert_eq!(blocked_envelope["blocked_by"], serde_json::json!(holders));
    let message = blocked_envelope["message"]
        .as_str()
        .expect("incomplete answer message");
    assert!(
        message.contains(&format!(
            "{unrelated_id} no longer overlaps the requested paths, so the command leaves it out."
        )),
        "{message}"
    );
    let command = message
        .split("Run: `")
        .nth(1)
        .expect("corrected command")
        .split('`')
        .next()
        .expect("command text");
    assert!(!command.contains(&unrelated_id), "{command}");
    assert!(
        refusal_detail(&blocked_envelope).starts_with(message),
        "{blocked_envelope:#}"
    );
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &blocked_envelope,
    );
}

/// `--override` names one holder, so it is refused while a second holder of the path conflicts.
#[test]
fn refusal_recovery_an_override_naming_one_of_two_holders_is_refused() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    let holders = two_holders_of_the_library(repository.path(), &third_root);
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());
    let overridden_holder = holders
        .first()
        .expect("the library should have a first holder");

    let blocked = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--override",
        overridden_holder,
        AnswerReasons::new(
            "protect the requester file",
            "the overlap with the first holder was reviewed",
        ),
    );
    let blocked_envelope = json_output(&blocked);

    assert_eq!(blocked.status.code(), Some(1), "{blocked_envelope:#}");
    assert_eq!(blocked_envelope["status"], "blocked_by_overlap");
    assert_eq!(blocked_envelope["blocked_by"], serde_json::json!(holders));
    let message = format!(
        "The answer names {} but not {}, which also holds paths that overlap the requested paths; one claim answers every holder. --override settles one holder; narrow the requested scopes until one holder remains, or answer every holder with --before, --after or --defer. Run `cargo-berth board --json` to inspect the holders.",
        holders[0], holders[1],
    );
    assert_eq!(blocked_envelope["message"], message);
    assert!(
        refusal_detail(&blocked_envelope).starts_with(&message),
        "{blocked_envelope:#}"
    );
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &blocked_envelope,
    );
}

/// A stale override prints the sole current holder's id instead of asking to narrow scopes.
#[test]
fn stale_override_prints_an_executable_claim_for_the_current_holder() {
    let repository = initialized_repository();
    let (_requester_directory, requester) = foreign_worktree(&repository, "requester");
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "holder");
    let holders = two_holders_of_the_library(repository.path(), &holder_root);
    let stale = &holders[0];
    let current = &holders[1];
    let abandoned = run_berth(
        repository.path(),
        [
            "resolve",
            stale,
            "--abandon",
            "--why",
            "the holder discarded its work",
            "--json",
        ],
    );
    assert!(abandoned.status.success(), "{:#}", json_output(&abandoned));
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());
    let reason = "the remaining overlap was reviewed";
    let refused = run_berth(
        &requester,
        [
            "claim",
            "file:src/lib.rs",
            "--override",
            stale,
            "--overlap-why",
            reason,
            "--json",
        ],
    );
    let envelope = json_output(&refused);
    assert_eq!(refused.status.code(), Some(1), "{envelope:#}");
    assert_eq!(envelope["status"], "blocked_by_overlap");
    assert_eq!(envelope["blocked_by"], serde_json::json!([current]));
    let message = envelope["message"]
        .as_str()
        .expect("override recovery message");
    let command = format!(
        "cargo-berth claim --path file:src/lib.rs --override {current} --overlap-why='{reason}' --json"
    );
    assert!(
        message.contains(&format!(
            "{stale} no longer overlaps the requested paths, so the command leaves it out."
        )),
        "{message}"
    );
    assert!(message.ends_with(&format!("Run: `{command}`")), "{message}");
    assert!(
        !message.contains("narrow the requested scopes"),
        "{message}"
    );
    assert!(
        refusal_detail(&envelope).starts_with(message),
        "{envelope:#}"
    );
    assert_one_refusal_appended(
        &journal_before,
        &journal_bytes(repository.path()),
        "claim",
        &envelope,
    );

    let completed = run_printed_claim(&requester, &envelope);
    assert!(completed.status.success(), "{:#}", json_output(&completed));
    let recorded = last_journal_event(repository.path());
    assert_eq!(recorded["op"], "claim");
    assert_eq!(recorded["authorization"]["kind"], "override");
    assert_eq!(recorded["authorization"]["blocker"], current.as_str());
    assert_eq!(recorded["authorization"]["reason"], reason);
}

/// The refusal routes the answer choice: the calling session chooses when no approver is
/// configured or when it is the approver, and otherwise sends the overlap to the approver.
#[test]
fn a_configured_approver_is_named_in_the_overlap_refusal() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_approver_directory, approver_root) = foreign_worktree(&repository, "approver");
    dirty_source(repository.path(), "src/lib.rs");
    claim(
        repository.path(),
        "tree:src",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect source",
    );
    let unanswered_claim = [
        "claim",
        "file:src/lib.rs",
        "--run",
        SECOND_RUN,
        "--why",
        "protect the requester file",
        "--json",
    ];

    let unrouted = json_output(&run_berth(&second_root, unanswered_claim));
    assert_eq!(unrouted["status"], "blocked_by_overlap");
    assert!(
        refusal_detail(&unrouted)
            .contains("No approver is configured, so this session chooses the answer."),
        "{unrouted:#}"
    );
    assert!(unrouted["payload"]["data"].get("approver").is_none());

    let approver_path = approver_root
        .to_str()
        .expect("approver worktree path should be UTF-8");
    let configuration_path = repository.path().join(CONFIGURATION_PATH);
    let mut configuration = fs::OpenOptions::new()
        .append(true)
        .open(&configuration_path)
        .expect("configuration should open");
    writeln!(configuration, "approver = \"{approver_path}\"").expect("approver should write");

    let routed = json_output(&run_berth(&second_root, unanswered_claim));
    assert_eq!(routed["status"], "blocked_by_overlap");
    assert!(
        refusal_detail(&routed).contains(&format!(
            "The configured approver is the session working in `{approver_path}`. Send it this overlap"
        )),
        "{routed:#}"
    );
    assert_eq!(
        routed["payload"]["data"]["approver"],
        serde_json::json!({"worktree": approver_path, "caller_is_approver": false})
    );

    let approving = json_output(&check(&approver_root, &["file:src/lib.rs"], THIRD_RUN));
    assert_eq!(approving["status"], "blocked_by_overlap");
    assert!(
        refusal_detail(&approving).contains(&format!(
            "This worktree is the configured approver, `{approver_path}`, so this session chooses the answer."
        )),
        "{approving:#}"
    );
    assert_eq!(
        approving["payload"]["data"]["approver"],
        serde_json::json!({"worktree": approver_path, "caller_is_approver": true})
    );
}

/// An approver must name one absolute worktree every worktree resolves alike.
#[test]
fn an_empty_or_relative_approver_is_rejected_like_other_configuration_errors() {
    let repository = initialized_repository();
    let configuration_path = repository.path().join(CONFIGURATION_PATH);
    let configuration = fs::read_to_string(&configuration_path).expect("configuration should read");
    for approver in ["\"\"", "\"relative/worktree\""] {
        fs::write(
            &configuration_path,
            format!("{}\napprover = {approver}\n", configuration.trim_end()),
        )
        .expect("configuration should write");

        let refused = run_berth(
            repository.path(),
            ["claim", "file:src/lib.rs", "--run", FIRST_RUN, "--json"],
        );
        let envelope = json_output(&refused);

        assert_eq!(refused.status.code(), Some(4), "{envelope:#}");
        assert_eq!(envelope["status"], "ledger_unreadable");
        assert!(
            envelope["message"].as_str().is_some_and(|message| {
                message.contains(&format!("invalid value for approver: {approver}"))
            }),
            "{envelope:#}"
        );
    }
}

#[test]
fn an_answer_without_a_conflict_is_invalid_input() {
    let repository = initialized_repository();
    let holder = claim(
        repository.path(),
        "file:src/held.rs",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect the held file",
    );
    let holder_id = reservation_id(&holder);
    let journal_before = journal_bytes(repository.path());

    // One run for one worktree: the requester's run is incidental here, because the refusal
    // is about a named holder that does not overlap, not about who asked.
    let blocked = answer_claim(
        repository.path(),
        "file:src/unrelated.rs",
        FIRST_RUN,
        "--override",
        &holder_id,
        AnswerReasons::new(
            "protect an unrelated requester file",
            "the named holder does not overlap",
        ),
    );
    let blocked_envelope = json_output(&blocked);

    // The refusal belongs to the command line, not to an overlap. Reporting it as
    // `blocked_by_overlap` published an exit-1 block whose `blocked_by` was derived from the
    // empty conflict list, so the caller was refused an overlap the engine could not name and
    // told to reduce scopes that nothing held.
    assert_eq!(blocked.status.code(), Some(5));
    assert_eq!(blocked_envelope["status"], "invalid_input");
    assert_eq!(blocked_envelope["blocked_by"], serde_json::json!([]));
    assert!(
        blocked_envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains(&holder_id)),
        "the refusal must name the reservation the answer bound to: {}",
        blocked_envelope["message"]
    );
    let journal_after = journal_bytes(repository.path());
    let appended = journal_after
        .strip_prefix(journal_before.as_slice())
        .expect("existing journal records must remain an exact raw-byte prefix");
    let observation: serde_json::Value = serde_json::from_slice(appended)
        .expect("the only appended record must be one merge observation");
    assert_eq!(observation["op"], HOLDER_MERGE_EXTENT_OBSERVED);
    assert!(observes_merge_extent_of(&observation, &holder_id));

    // The recovery the refusal names must work: the same paths claim with no answer at all.
    assert!(
        claim_explicit(
            repository.path(),
            "file:src/unrelated.rs",
            FIRST_RUN,
            "claim the unheld path the answer could not bind",
        )
        .status
        .success()
    );
}

#[test]
fn an_answer_is_invalid_input_once_its_sole_holder_is_released() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let holder = claim(
        repository.path(),
        "tree:src",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect source",
    );
    let holder_id = reservation_id(&holder);
    fs::remove_file(repository.path().join("src/lib.rs")).expect("holder restores its work");
    assert_reservation_open(&run_berth(
        repository.path(),
        ["release", &holder_id, "--json"],
    ));
    assert_success(&run_berth(
        repository.path(),
        ["release", &holder_id, "--json"],
    ));
    reconcile_fixture(repository.path());
    let journal_before_apply = journal_bytes(repository.path());

    let blocked = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--override",
        &holder_id,
        AnswerReasons::new("protect the requester file", "the shared edit was reviewed"),
    );
    let blocked_envelope = json_output(&blocked);

    // A released holder leaves the requested scopes unheld, so the answer binds nothing. The
    // refusal is the command line's, not an overlap's: reporting `blocked_by_overlap` here
    // published an exit-1 block whose `blocked_by` could name no reservation at all.
    assert_eq!(blocked.status.code(), Some(5));
    assert_eq!(blocked_envelope["status"], "invalid_input");
    assert_eq!(blocked_envelope["blocked_by"], serde_json::json!([]));
    assert_eq!(journal_bytes(repository.path()), journal_before_apply);
}

#[test]
fn an_answer_claim_reports_reconciliation_alerts_on_its_own_envelope() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    git(
        repository.path(),
        ["add", "--force", ".claude/config/berth.toml"],
    );
    git(
        repository.path(),
        ["commit", "--quiet", "-m", "track berth config"],
    );
    dirty_source(repository.path(), "src/lib.rs");
    let holder = claim(
        repository.path(),
        "tree:src",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect source",
    );
    let holder_id = reservation_id(&holder);
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let orphan_worktree = worktree_parent.path().join("orphan");
    GIT.add_worktree_without_hooks(repository.path(), &orphan_worktree, "orphan", "HEAD");
    commit_file(
        &orphan_worktree,
        "orphan.txt",
        "orphan work\n",
        "orphan work",
    );
    let orphan_claim = claim(
        &orphan_worktree,
        "file:orphan.txt",
        THIRD_RUN,
        "docs/orphan.md",
        "phase-c",
        "protect orphan work",
    );
    let orphan_id = reservation_id(&orphan_claim);
    assert_reservation_open(&run_berth(
        &orphan_worktree,
        ["release", &orphan_id, "--json"],
    ));
    fs::remove_dir_all(&orphan_worktree).expect("orphan worktree should be removed");
    git(repository.path(), ["worktree", "prune", "--expire", "now"]);

    let applied = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--override",
        &holder_id,
        AnswerReasons::new("protect the requester file", "the shared edit was reviewed"),
    );
    let applied_envelope = json_output(&applied);
    assert!(applied.status.success());
    assert!(
        applied_envelope["payload"]["alerts"]
            .as_array()
            .expect("applied answer reports alerts")
            .iter()
            .any(|alert| alert["kind"] == "orphaned_outstanding"
                && alert["data"]["reservation_id"] == orphan_id)
    );
}

#[test]
fn claim_rejects_invalid_coordination_identities() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    assert_answer_marker_revalidation(&repository, &second_root);
    assert_stale_claim_session_rejection(&repository, &second_root);
    assert_foreign_claim_session_rejection(&repository, &second_root);
}

fn assert_answer_marker_revalidation(repository: &TempDir, second_root: &Path) {
    dirty_source(repository.path(), "src/lib.rs");
    let holder = claim(
        repository.path(),
        "tree:src",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect source",
    );
    let holder_id = reservation_id(&holder);
    let marker_seed = claim(
        second_root,
        "file:seed.txt",
        SECOND_RUN,
        "docs/requester.md",
        "seed-phase",
        "keep the requester marker active",
    );
    let marker_seed_id = reservation_id(&marker_seed);
    let arguments = [
        "claim",
        "file:src/lib.rs",
        "--plan",
        "docs/requester.md",
        "--phase",
        "requester-phase",
        "--why",
        "protect the requester file",
        "--override",
        holder_id.as_str(),
        "--overlap-why",
        "the shared edit was reviewed",
        "--json",
    ];
    let mut applying_claim = PausedBerthProcess::spawn(second_root, &arguments);
    applying_claim.wait_until_paused();
    assert_reservation_open(&run_berth(
        second_root,
        ["release", &marker_seed_id, "--json"],
    ));

    let rejected = applying_claim.continue_and_wait();
    let rejected_envelope = json_output(&rejected);
    assert_eq!(rejected.status.code(), Some(5));
    assert_eq!(rejected_envelope["status"], "invalid_input");
    assert_coordination_identity_rejection(
        &rejected_envelope,
        "stale_marker_run",
        &["reconcile_and_sweep_marker"],
    );
    assert_eq!(
        journal_events(repository.path())
            .iter()
            .filter(|event| event["op"] == "claim")
            .count(),
        2
    );
}

fn assert_stale_claim_session_rejection(repository: &TempDir, second_root: &Path) {
    let session_id = "stale-claim-session";
    let mapped_claim = run_berth_with_session(
        second_root,
        &[
            "claim",
            "file:mapped.txt",
            "--run",
            THIRD_RUN,
            "--why",
            "establish a session mapping",
            "--json",
        ],
        session_id,
    );
    assert!(mapped_claim.status.success());
    let mapped_reservation_id = reservation_id(&mapped_claim);
    let mapping_path = repository.path().join(SESSION_MAPPING_PATH);
    let stale_mapping = fs::read(&mapping_path).expect("session mapping should read");
    assert_reservation_open(&run_berth(
        second_root,
        ["release", &mapped_reservation_id, "--json"],
    ));
    // Complete automatic settlement before restoring a deliberately stale mapping.
    assert!(run_berth(second_root, ["board", "--json"]).status.success());
    let stale_mapping = stale_session_index::without_journal_position(&stale_mapping)
        .expect("index with a journal position");
    fs::write(&mapping_path, stale_mapping).expect("stale session mapping should write");

    let arguments = [
        "claim",
        "file:new.txt",
        "--why",
        "protect a new file",
        "--json",
    ];
    let rejected = run_berth_with_session(second_root, &arguments, session_id);
    let rejected_envelope = json_output(&rejected);

    assert_eq!(rejected.status.code(), Some(5));
    assert_coordination_identity_rejection(
        &rejected_envelope,
        "stale_session_mapping",
        &["clear_session_mapping"],
    );
    assert_eq!(
        rejected_envelope["payload"]["data"]["recovery_actions"][0]["argv"],
        serde_json::json!(["cargo-berth", "identity", "clear-session", "--json"])
    );
    let message = rejected_envelope["message"]
        .as_str()
        .expect("refusal message");
    let issuing_root = second_root.canonicalize().expect("canonical issuer");
    assert_eq!(
        message,
        format!(
            "Harness session mapping points to inactive reservation {mapped_reservation_id} for coordination run {THIRD_RUN}. Clear the mapping only for finished or abandoned work. In the same session, run `cd {} && cargo-berth identity clear-session --json`. Then retry the original command. No reservation or edit decision changed.",
            issuing_root.display()
        )
    );
    let named_claim = run_berth_with_session(
        second_root,
        &[
            "claim",
            "--reservation",
            &mapped_reservation_id,
            "file:new.txt",
            "--json",
        ],
        session_id,
    );
    assert_eq!(named_claim.status.code(), Some(5), "{named_claim:?}");
    let named_envelope = json_output(&named_claim);
    assert_coordination_identity_rejection(
        &named_envelope,
        "stale_session_mapping",
        &["clear_session_mapping"],
    );
    assert_eq!(named_envelope["message"], message);
    let command = message.split('`').nth(1).expect("printed clear command");
    let result = run_printed_berth(second_root, command, Some(session_id));
    assert!(result.status.success(), "{result:?}");
    assert_eq!(json_output(&result)["status"], "session_mapping_cleared");
    let retried = run_berth_with_session(second_root, &arguments, session_id);
    assert!(retried.status.success(), "{retried:?}");
}

fn assert_foreign_claim_session_rejection(repository: &TempDir, second_root: &Path) {
    let session_id = "foreign-claim-session";
    let mapped_claim = run_berth_with_session(
        repository.path(),
        &[
            "claim",
            "file:mapped.txt",
            "--run",
            FIRST_RUN,
            "--why",
            "hold work in the first checkout",
            "--json",
        ],
        session_id,
    );
    assert!(mapped_claim.status.success());

    let rejected = run_berth_with_session(
        second_root,
        &[
            "claim",
            "file:separate.txt",
            "--why",
            "attempt work in the second checkout",
            "--json",
        ],
        session_id,
    );
    let rejected_envelope = json_output(&rejected);

    assert_eq!(rejected.status.code(), Some(5));
    assert_coordination_identity_rejection(
        &rejected_envelope,
        "session_worktree_mismatch",
        &["rerun_from_holding_worktree"],
    );
    assert_eq!(
        rejected_envelope["payload"]["data"]["holding_root"],
        repository
            .path()
            .canonicalize()
            .expect("repository root should canonicalize")
            .to_str()
            .expect("repository root should be UTF-8")
    );
    assert_eq!(
        rejected_envelope["payload"]["data"]["issuing_root"],
        second_root
            .canonicalize()
            .expect("second root should canonicalize")
            .to_str()
            .expect("second root should be UTF-8")
    );
    let recovery_actions = &rejected_envelope["payload"]["data"]["recovery_actions"];
    assert_eq!(recovery_actions[0]["kind"], "rerun_from_holding_worktree");
}

#[test]
fn identity_clear_session_removes_only_the_current_mapping() {
    let repository = initialized_repository();
    let first_session = "clear-only-first-session";
    let second_session = "preserve-second-session";
    // Two harness sessions share one checkout, so they share its coordination run. The
    // subject is that clearing one session's mapping leaves the other's, which is a question
    // about sessions rather than about runs.
    assert!(
        run_berth_with_session(
            repository.path(),
            &[
                "claim",
                "file:first-session.txt",
                "--run",
                FIRST_RUN,
                "--json",
            ],
            first_session,
        )
        .status
        .success()
    );
    assert!(
        run_berth_with_session(
            repository.path(),
            &[
                "claim",
                "file:second-session.txt",
                "--run",
                FIRST_RUN,
                "--json",
            ],
            second_session,
        )
        .status
        .success()
    );

    let cleared = run_berth_with_session(
        repository.path(),
        &["identity", "clear-session", "--json"],
        first_session,
    );
    let cleared_envelope = json_output(&cleared);
    let mappings: serde_json::Value = serde_json::from_slice(
        &fs::read(repository.path().join(SESSION_MAPPING_PATH))
            .expect("session mappings should read"),
    )
    .expect("session mappings should decode");

    assert!(cleared.status.success());
    assert_eq!(cleared_envelope["verb"], "identity");
    assert_eq!(cleared_envelope["status"], "session_mapping_cleared");
    assert_eq!(
        cleared_envelope["payload"]["data"]["status"],
        "session_mapping_removed"
    );
    assert!(mappings["identities"].get(first_session).is_none());
    assert!(mappings["identities"].get(second_session).is_some());
    let journal = fs::read_to_string(repository.path().join(JOURNAL_PATH))
        .expect("journal should read after removal");
    let removals: Vec<serde_json::Value> = journal
        .lines()
        .map(|line| serde_json::from_str(line).expect("journal event"))
        .filter(|event: &serde_json::Value| event["op"] == "clear_session_selection")
        .collect();
    assert_eq!(removals.len(), 1);
    assert_eq!(removals[0]["session_id"], first_session);

    let unavailable = run_berth(repository.path(), ["identity", "clear-session", "--json"]);
    let unavailable_envelope = json_output(&unavailable);

    assert_eq!(unavailable.status.code(), Some(5));
    assert_eq!(
        unavailable_envelope["status"],
        "session_mapping_unavailable"
    );
    assert_eq!(
        unavailable_envelope["payload"]["data"]["status"],
        "current_session_unavailable"
    );
    assert!(
        unavailable_envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains(
                "In the session that selected the finished or abandoned work, run `cargo-berth identity clear-session --json`."
            ))
    );
}

#[test]
fn session_index_recovery_preserves_unrelated_selections_and_ownership() {
    let repository = initialized_repository();
    let root = repository.path();
    let first_session = "first-recoverable-session";
    let second_session = "second-recoverable-session";
    for (session, scope) in [
        (first_session, "file:first-session.txt"),
        (second_session, "file:second-session.txt"),
    ] {
        let claim = run_berth_with_session(
            root,
            &["claim", scope, "--run", FIRST_RUN, "--json"],
            session,
        );
        assert!(claim.status.success(), "{claim:?}");
    }
    let index = root.join(SESSION_MAPPING_PATH);
    let original: serde_json::Value =
        serde_json::from_slice(&fs::read(&index).expect("original index")).expect("index JSON");
    fs::write(&index, b"{broken").expect("damage index");
    let cleared = run_berth_with_session(
        root,
        &["identity", "clear-session", "--json"],
        first_session,
    );
    assert!(cleared.status.success(), "{cleared:?}");
    let recovered: serde_json::Value =
        serde_json::from_slice(&fs::read(&index).expect("recovered index")).expect("index JSON");
    assert_eq!(
        recovered["identities"],
        serde_json::json!({
            (second_session): original["identities"][second_session].clone()
        })
    );
    assert_eq!(
        recovered["owned_reservations"],
        original["owned_reservations"]
    );
}

#[test]
fn a_session_finds_its_claim_when_the_command_ended_before_the_index_was_written() {
    let repository = initialized_repository();
    let root = repository.path();
    let earlier = "earlier-session";
    let interrupted = "interrupted-session";
    let first = run_berth_with_session(
        root,
        &["claim", "file:first.txt", "--run", FIRST_RUN, "--json"],
        earlier,
    );
    assert!(first.status.success(), "{first:?}");
    let index = root.join(SESSION_MAPPING_PATH);
    let behind = fs::read(&index).expect("index before the interrupted claim");
    let claim = run_berth_with_session(
        root,
        &["claim", "file:second.txt", "--run", FIRST_RUN, "--json"],
        interrupted,
    );
    assert!(claim.status.success(), "{claim:?}");
    let reservation = json_output(&claim)["reservations"][0].clone();
    fs::write(&index, &behind).expect("restore the index that misses the claim");
    fs::remove_file(root.join(RUN_MARKER_PATH)).expect("remove the run marker");

    let drift = run_berth_with_session(root, &["drift", "--json"], interrupted);
    assert!(drift.status.success(), "{drift:?}");
    assert_eq!(
        json_output(&drift)["reservations"],
        serde_json::json!([reservation])
    );
    let check = run_berth_with_session(root, &["check", "second.txt", "--json"], interrupted);
    assert!(check.status.success(), "{check:?}");
    assert_eq!(
        json_output(&check)["reservations"],
        serde_json::json!([reservation])
    );
    let repaired: serde_json::Value =
        serde_json::from_slice(&fs::read(&index).expect("repaired index")).expect("index JSON");
    assert_eq!(
        repaired["identities"][interrupted]["reservation_id"],
        reservation
    );
    assert!(repaired["identities"].get(earlier).is_some());
    let journal = fs::metadata(root.join(JOURNAL_PATH)).expect("journal metadata");
    assert_eq!(repaired["journal_position"]["end"], journal.len());
}

/// Hooks can append many records that no command publishes. A reader then saves the index, so the
/// next readers do not read those records again.
#[test]
fn a_reader_saves_the_index_only_after_a_long_unsaved_journal_tail() {
    let repository = initialized_repository();
    let root = repository.path();
    let reader = "reader-session";
    let writer = "writer-session";
    let claim = |session, first: u32, count: u32| {
        let scopes = (first..first + count)
            .map(|file| format!("file:a-directory-with-a-long-name/source-file-{file}.txt"))
            .collect::<Vec<_>>();
        let mut arguments = vec!["claim", "--json"];
        arguments.extend(scopes.iter().map(String::as_str));
        let output = run_berth_with_session(root, &arguments, session);
        assert!(output.status.success(), "{output:?}");
    };
    let journal_length = || {
        fs::metadata(root.join(JOURNAL_PATH))
            .expect("journal metadata")
            .len()
    };
    let index = root.join(SESSION_MAPPING_PATH);
    let drift = || {
        let output = run_berth_with_session(root, &["drift", "--json"], reader);
        assert!(output.status.success(), "{output:?}");
    };
    claim(reader, 0, 1);
    let behind = fs::read(&index).expect("index before the later records");

    claim(writer, 1, 1);
    fs::write(&index, &behind).expect("restore the index with a short tail");
    drift();
    assert_eq!(fs::read(&index).expect("index after a short tail"), behind);

    for batch in 1..=6 {
        claim(writer, batch * 200, 200);
    }
    let long_length = journal_length();
    fs::write(&index, &behind).expect("restore the index with a long tail");
    drift();
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(&index).expect("saved index")).expect("index JSON");
    assert!(
        saved["journal_position"]["end"]
            .as_u64()
            .is_some_and(|end| end >= long_length),
        "{saved}"
    );
    assert!(saved["identities"].get(writer).is_some());
}

#[test]
fn a_bad_index_entry_keeps_valid_legacy_entries() {
    let repository = initialized_repository();
    let root = repository.path();
    let retained = "legacy-session";
    let cleared = "clear-legacy-session";
    let first = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e";
    let second = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f";
    let record = |reservation_id| {
        serde_json::json!({
            "coordination_run_id": FIRST_RUN, "reservation_id": reservation_id
        })
    };
    let index = root.join(SESSION_MAPPING_PATH);
    let contents = serde_json::json!({
        "identities": {
            (retained): record(first),
            (cleared): record(second),
            "damaged": "invalid mapping"
        },
        "owned_reservations": {
            (retained): { (first): FIRST_RUN, "invalid reservation id": FIRST_RUN }
        }
    });
    fs::write(&index, contents.to_string()).expect("write legacy index");
    let output = run_berth_with_session(root, &["identity", "clear-session", "--json"], cleared);
    assert!(output.status.success(), "{output:?}");
    let recovered: serde_json::Value =
        serde_json::from_slice(&fs::read(&index).expect("recovered index")).expect("index JSON");
    assert_eq!(
        recovered["identities"],
        serde_json::json!({ (retained): record(first) })
    );
    assert_eq!(
        recovered["owned_reservations"],
        serde_json::json!({
            (retained): { (first): FIRST_RUN }
        })
    );
}

#[test]
fn recovery_keeps_an_index_only_selection_after_the_index_gains_a_journal_position() {
    let repository = initialized_repository();
    let root = repository.path();
    let legacy = "legacy-index-selection";
    let peer = "peer-index-selection";
    let unrelated = "unrelated-index-selection";
    for (session, scope) in [(legacy, "file:first"), (peer, "file:second")] {
        let claim = run_berth_with_session(
            root,
            &["claim", scope, "--run", FIRST_RUN, "--json"],
            session,
        );
        assert!(claim.status.success(), "{claim:?}");
    }
    let index = root.join(SESSION_MAPPING_PATH);
    let mut legacy_index: serde_json::Value =
        serde_json::from_slice(&fs::read(&index).expect("index")).expect("index JSON");
    legacy_index
        .as_object_mut()
        .expect("index object")
        .remove("journal_position");
    legacy_index["identities"][legacy] = legacy_index["identities"][peer].clone();
    fs::write(&index, legacy_index.to_string()).expect("write legacy selection");
    let claim = run_berth_with_session(
        root,
        &["claim", "file:unrelated", "--run", FIRST_RUN, "--json"],
        unrelated,
    );
    assert!(claim.status.success(), "{claim:?}");
    let stamped: serde_json::Value =
        serde_json::from_slice(&fs::read(&index).expect("index")).expect("index JSON");
    assert!(stamped["journal_position"].is_object());
    assert_eq!(
        stamped["identities"][legacy],
        legacy_index["identities"][legacy]
    );
    let mut damaged = stamped.clone();
    damaged["identities"][unrelated] = serde_json::json!("invalid");
    fs::write(&index, damaged.to_string()).expect("damage one entry");
    let cleared = run_berth_with_session(
        root,
        &["identity", "clear-session", "--json"],
        "unknown-session",
    );
    assert!(cleared.status.success(), "{cleared:?}");
    let recovered: serde_json::Value =
        serde_json::from_slice(&fs::read(&index).expect("index")).expect("index JSON");
    assert_eq!(recovered["identities"], stamped["identities"]);
    assert_eq!(
        recovered["owned_reservations"],
        stamped["owned_reservations"]
    );
}

#[test]
fn answers_are_not_transitive_to_a_third_reservation() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    dirty_source(repository.path(), "crates/a/lib.rs");
    let holder = claim(
        repository.path(),
        "tree:crates",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect crates",
    );
    let holder_id = reservation_id(&holder);
    let third = claim(
        &third_root,
        "file:docs/other.md",
        THIRD_RUN,
        "docs/third.md",
        "phase-c",
        "protect unrelated documentation",
    );
    let third_id = reservation_id(&third);
    assert!(
        answer_claim(
            &second_root,
            "file:crates/a/lib.rs",
            SECOND_RUN,
            "--override",
            &holder_id,
            AnswerReasons::new(
                "protect the requester file",
                "the A and B overlap was reviewed",
            ),
        )
        .status
        .success()
    );
    append_widen(repository.path(), &third_id, "crates/a/lib.rs");

    dirty_source(&third_root, "crates/a/lib.rs");
    let blocked_by_third = check(&second_root, &["file:crates/a/lib.rs"], SECOND_RUN);
    let blocked_envelope = json_output(&blocked_by_third);
    assert_eq!(blocked_by_third.status.code(), Some(1));
    assert_eq!(
        blocked_envelope["blocked_by"],
        serde_json::json!([third_id])
    );
}

#[test]
fn defer_records_both_integration_holds_and_permits_both_editors() {
    let defer_repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&defer_repository, "second");
    dirty_source(defer_repository.path(), "src/lib.rs");
    let holder = claim(
        defer_repository.path(),
        "tree:src",
        FIRST_RUN,
        "docs/holder.md",
        "phase-a",
        "protect source",
    );
    let holder_id = reservation_id(&holder);
    let requester_id = reservation_id(&claim_explicit(
        &second_root,
        "file:docs/requester.md",
        SECOND_RUN,
        "protect the requester plan",
    ));
    let answered = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--defer",
        &holder_id,
        AnswerReasons::new(
            "protect the requester file",
            "the integration order is not known yet",
        ),
    );
    assert!(answered.status.success());
    assert_eq!(json_output(&answered)["status"], "answered");
    let answer = last_journal_event(defer_repository.path());
    assert_eq!(answer["op"], "answer");
    assert_eq!(answer["reservation_id"], requester_id);
    assert_eq!(answer["authorizations"][0]["kind"], "defer");
    assert_eq!(answer["authorizations"][0]["blocker"], holder_id);
    assert!(
        check(defer_repository.path(), &["file:src/lib.rs"], FIRST_RUN)
            .status
            .success()
    );
    assert!(
        check(&second_root, &["file:src/lib.rs"], SECOND_RUN)
            .status
            .success()
    );
}

/// A `--defer` answer appends an `answer` op and no `claim` or `widen`, so the answered paths
/// gain no holder: a third lane edits the unheld path and meets only the original holder on
/// the held one.
#[test]
fn a_defer_answer_adds_no_blocking_holder() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    dirty_source(repository.path(), "src/lib.rs");
    let holder_id = reservation_id(&claim_explicit(
        repository.path(),
        "file:src/lib.rs",
        FIRST_RUN,
        "protect the holder file",
    ));
    let answered = run_berth(
        &second_root,
        [
            "claim",
            "file:src/lib.rs",
            "file:src/free.rs",
            "--run",
            SECOND_RUN,
            "--defer",
            &holder_id,
            "--overlap-why",
            "the integration order is not known yet",
            "--why",
            "protect the requester files",
            "--json",
        ],
    );
    let answered_json = json_output(&answered);
    assert!(answered.status.success(), "{answered_json}");
    assert_eq!(answered_json["status"], "answered");
    assert!(answered_json["payload"]["data"]["reservation_id"].is_null());
    assert!(
        journal_events(repository.path())
            .iter()
            .filter(|event| event["actor"]["run"] == SECOND_RUN)
            .all(|event| event["op"] != "claim" && event["op"] != "widen"),
        "a deferral must acquire no scope"
    );

    assert!(
        check(&third_root, &["file:src/free.rs"], THIRD_RUN)
            .status
            .success()
    );
    let blocked = check(&third_root, &["file:src/lib.rs"], THIRD_RUN);
    assert_eq!(blocked.status.code(), Some(1));
    assert_eq!(
        json_output(&blocked)["blocked_by"],
        serde_json::json!([holder_id])
    );
}

/// One claim answers every holder of a path with one `--defer` each, and the answers let the
/// lane edit that path.
#[test]
fn one_claim_defers_to_both_holders_of_a_path() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    dirty_source(repository.path(), "src/lib.rs");
    let first_holder_id = reservation_id(&claim_explicit(
        repository.path(),
        "file:src/lib.rs",
        FIRST_RUN,
        "protect the first holder file",
    ));
    dirty_source(&second_root, "src/lib.rs");
    let second_holder = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--override",
        &first_holder_id,
        AnswerReasons::new(
            "protect the second holder file",
            "both holders reviewed the overlap",
        ),
    );
    assert!(second_holder.status.success());
    let second_holder_id = reservation_id(&second_holder);

    let answered = run_berth(
        &third_root,
        [
            "claim",
            "file:src/lib.rs",
            "--run",
            THIRD_RUN,
            "--defer",
            &first_holder_id,
            "--defer",
            &second_holder_id,
            "--overlap-why",
            "the integration order is not known yet",
            "--why",
            "protect the requester file",
            "--json",
        ],
    );
    let answered_json = json_output(&answered);
    assert!(answered.status.success(), "{answered_json}");
    let mut blockers = [first_holder_id, second_holder_id];
    blockers.sort();
    assert_eq!(
        answered_json["payload"]["data"]["blockers"],
        serde_json::json!(blockers)
    );
    assert!(
        check(&third_root, &["file:src/lib.rs"], THIRD_RUN)
            .status
            .success()
    );
}

/// A `--defer` answer from a lane that holds an active reservation attaches to it, and the
/// ordering graph holds that reservation against the holder until `sequence` resolves the
/// deferral.
#[test]
fn a_defer_answer_attaches_to_the_lanes_active_reservation() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let holder_id = reservation_id(&claim_explicit(
        repository.path(),
        "file:src/lib.rs",
        FIRST_RUN,
        "protect the holder file",
    ));
    let requester_id = reservation_id(&claim_explicit(
        &second_root,
        "file:docs/requester.md",
        SECOND_RUN,
        "protect the requester plan",
    ));
    let answered = answer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "--defer",
        &holder_id,
        AnswerReasons::new(
            "protect the requester file",
            "the integration order is not known yet",
        ),
    );
    assert!(answered.status.success());
    assert_eq!(reservation_id(&answered), requester_id);
    let answer = last_journal_event(repository.path());
    assert_eq!(answer["op"], "answer");
    assert_eq!(answer["reservation_id"], requester_id);

    let sequenced = run_berth(
        repository.path(),
        [
            "sequence",
            &holder_id,
            &requester_id,
            "--why",
            "the holder lands first",
            "--json",
        ],
    );
    let sequenced_json = json_output(&sequenced);
    assert!(sequenced.status.success(), "{sequenced_json}");
    assert_eq!(
        sequenced_json["payload"]["data"]["edge"]["declaration"],
        "deferred_resolution"
    );
    assert_eq!(last_journal_event(repository.path())["op"], "resolve_defer");
}

/// A foreign holder growing onto a path the run already holds must not freeze the whole run.
///
/// A merge extent grows while its worktree works, so it reaches paths other runs acquired
/// cleanly before it covered them. `bind_widened_scopes` re-binds the subject's complete
/// widened scope set, and refusing on that whole set meant one unanswered overlap on an
/// already-held path refused every later widening the run attempted --- the pre-edit hook
/// reporting the requested path as blocked while the holder's shared scope named a path the
/// edit never touched. Only the scopes a widening adds may refuse it.
#[test]
fn a_foreign_holder_reaching_an_already_held_path_still_permits_widening_elsewhere() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");

    // The subject acquires `src/shared.rs` by first touch while nothing foreign covers it.
    assert!(
        check(repository.path(), &["file:src/shared.rs"], FIRST_RUN)
            .status
            .success()
    );

    // The holder's merge extent then grows onto that same path, unanswered by anyone.
    dirty_source(&second_root, "src/holder.rs");
    claim(
        &second_root,
        "file:src/holder.rs",
        SECOND_RUN,
        "docs/holder.md",
        "phase-a",
        "protect the holder file",
    );
    dirty_source(&second_root, "src/shared.rs");
    reconcile_fixture(&second_root);

    // An unrelated new path must still widen the subject's reservation.
    let widened = check(repository.path(), &["file:src/fresh.rs"], FIRST_RUN);
    let envelope = json_output(&widened);
    assert!(
        widened.status.success(),
        "a stale overlap on src/shared.rs must not refuse src/fresh.rs: {envelope}"
    );
}

/// A re-ruled order to the same holder, from the same run and worktree, is refused while the
/// earlier edge stands: the refusal names that edge and appends nothing. The same order again is
/// no contradiction and still records.
#[test]
fn a_reruled_order_is_refused_without_replace() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (holder, earlier, earlier_edge) =
        requester_ordered_before_holder(repository.path(), &second_root);
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());

    let refused = claim_library_answering(&second_root, &["--after", &holder]);
    let envelope = json_output(&refused);

    assert_eq!(refused.status.code(), Some(1), "{envelope:#}");
    assert_eq!(envelope["status"], "contradicts_live_ordering");
    assert_eq!(envelope["blocked_by"], serde_json::json!([earlier]));
    assert_eq!(
        envelope["payload"]["data"]["contradicted"],
        serde_json::json!([{
            "reservation_id": earlier,
            "edge_id": earlier_edge,
            "holder": holder,
        }]),
        "{envelope:#}"
    );
    assert!(
        envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains("--replace")),
        "{envelope:#}"
    );
    assert_eq!(journal_bytes(repository.path()), journal_before);

    let same_order = claim_library_answering(&second_root, &["--before", &holder]);
    assert_eq!(
        same_order.status.code(),
        Some(0),
        "{:#}",
        json_output(&same_order)
    );
}

/// `--replace` retires the contradicted edge in the claim record that adds the re-ruled one: the
/// record names the retired edge, the board holds only the new order, and the earlier answer
/// shows which reservation replaced it.
#[test]
fn replace_retires_the_contradicted_order() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (holder, earlier, earlier_edge) =
        requester_ordered_before_holder(repository.path(), &second_root);

    let replaced = claim_library_answering(&second_root, &["--after", &holder, "--replace"]);
    let envelope = json_output(&replaced);

    assert_eq!(replaced.status.code(), Some(0), "{envelope:#}");
    let reruled = reservation_id(&replaced);
    let authorization = &last_journal_event(repository.path())["authorization"];
    assert_eq!(authorization["kind"], "sequence");
    assert_eq!(authorization["direction"], "holder_before_requester");
    let contradicted = serde_json::json!([{
        "reservation_id": earlier,
        "edge_id": earlier_edge,
        "holder": holder,
    }]);
    assert_eq!(authorization["replaced"], contradicted, "{authorization:#}");
    let reruled_edge = authorization["edge_id"].clone();

    let board = run_berth(repository.path(), ["board", "--json"]);
    let board_json = json_output(&board);
    assert!(board.status.success(), "{board_json:#}");
    let data = &board_json["payload"]["data"];
    let ordering_edges = data["waiting"]["entries"]
        .as_array()
        .expect("the board should list its waiting entries")
        .iter()
        .filter(|entry| entry["hold"] == "ordering_edge")
        .map(|entry| entry["edge_id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(ordering_edges, vec![reruled_edge], "{data:#}");
    let answers = data["live_overlap_answers"]["entries"]
        .as_array()
        .expect("the board should list live overlap answers");
    let answer_of = |reservation: &str| {
        answers
            .iter()
            .find(|answer| {
                answer["answer"] == "sequence" && answer["reservation_id"] == reservation
            })
            .expect("each reservation should list its sequence answer")
    };
    assert_eq!(
        answer_of(&earlier)["consequence"],
        serde_json::json!({ "state": "replaced", "reservation_id": reruled })
    );
    assert_eq!(answer_of(&reruled)["replaced"], contradicted);
}

/// `--replace` with no contradicted edge is refused as invalid input and appends nothing, so a
/// stale re-ruling never records silently.
#[test]
fn replace_with_nothing_to_replace_is_invalid_input() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let holder = reservation_id(&claim_explicit(
        repository.path(),
        "file:src/lib.rs",
        FIRST_RUN,
        "protect the holder file",
    ));
    dirty_source(&second_root, "src/lib.rs");
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());

    let refused = claim_library_answering(&second_root, &["--after", &holder, "--replace"]);
    let envelope = json_output(&refused);

    assert_eq!(refused.status.code(), Some(5), "{envelope:#}");
    assert_eq!(envelope["status"], "invalid_input");
    assert!(
        envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains(&holder) && message.contains("--replace")),
        "{envelope:#}"
    );
    assert_eq!(journal_bytes(repository.path()), journal_before);

    let without_answer = run_berth(
        &second_root,
        ["claim", "file:src/lib.rs", "--replace", "--json"],
    );
    assert_eq!(without_answer.status.code(), Some(5));
}

/// Publish initial derived observations before comparing refusal journal bytes.
fn reconcile_fixture(root: &Path) {
    assert!(run_berth(root, ["board", "--json"]).status.success());
}

fn answer_claim(
    repository_root: &Path,
    scope: &str,
    run: &str,
    answer: &str,
    holder_id: &str,
    reasons: AnswerReasons<'_>,
) -> Output {
    run_berth(
        repository_root,
        [
            "claim",
            scope,
            "--run",
            run,
            "--plan",
            "docs/requester.md",
            "--phase",
            "requester-phase",
            "--why",
            reasons.purpose,
            answer,
            holder_id,
            "--overlap-why",
            reasons.overlap,
            "--json",
        ],
    )
}

fn answer_claim_without_run(
    repository_root: &Path,
    scope: &str,
    answer: &str,
    holder_id: &str,
    reasons: AnswerReasons<'_>,
) -> Output {
    run_berth(
        repository_root,
        [
            "claim",
            scope,
            "--plan",
            "docs/requester.md",
            "--phase",
            "requester-phase",
            "--why",
            reasons.purpose,
            answer,
            holder_id,
            "--overlap-why",
            reasons.overlap,
            "--json",
        ],
    )
}

fn assert_single_active_reservation_widen(
    repository_root: &Path,
    reservation_id: &str,
    added_scope: &str,
) {
    let widened = last_journal_event(repository_root);
    assert_eq!(widened["op"], "widen");
    assert_eq!(widened["reservation_id"], reservation_id);
    assert_eq!(
        widened["authorization"]["kind"],
        "existing_answers_cover_every_overlap"
    );
    assert_eq!(
        widened["added_scopes"],
        serde_json::json!([{"kind": "file", "path": added_scope}])
    );
}

fn reservation_id_from_last_journal_event(repository_root: &Path) -> String {
    last_journal_event(repository_root)["reservation_id"]
        .as_str()
        .expect("reservation identifier should be a string")
        .to_owned()
}

fn assert_only_answer_reservation_acquires_scope(
    repository_root: &Path,
    answered_reservation_id: &str,
) {
    let answered_scope_acquisitions = journal_events(repository_root)
        .into_iter()
        .filter(|event| event["actor"]["run"] == SECOND_RUN)
        .filter(|event| {
            event["scopes"]
                .as_array()
                .or_else(|| event["added_scopes"].as_array())
                .is_some_and(|scopes| scopes.iter().any(|scope| scope["path"] == "src/lib.rs"))
        })
        .collect::<Vec<_>>();
    assert_eq!(answered_scope_acquisitions.len(), 1);
    assert_eq!(
        answered_scope_acquisitions[0]["reservation_id"],
        answered_reservation_id
    );
    assert_eq!(
        answered_scope_acquisitions[0]["authorization"]["kind"],
        "override"
    );
}

fn retire_answer_carrying_reservation(repository_root: &Path, reservation_id: &str) {
    let abandoned = run_berth(
        repository_root,
        [
            "resolve",
            reservation_id,
            "--abandon",
            "--why",
            "retire the answer-carrying reservation",
            "--json",
        ],
    );
    assert!(abandoned.status.success());
    assert_eq!(
        json_output(&abandoned)["payload"]["data"]["disposition"]["kind"],
        "abandoned"
    );
}

fn check(repository_root: &Path, scopes: &[&str], run: &str) -> Output {
    let arguments = std::iter::once("check")
        .chain(scopes.iter().copied())
        .chain(std::iter::once("--json"));
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env(RUN_ENVIRONMENT, run)
        .output()
        .expect("cargo-berth check should run")
}

fn run_berth_with_session(repository_root: &Path, arguments: &[&str], session_id: &str) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(RUN_ENVIRONMENT)
        .env(SESSION_ENVIRONMENT, session_id)
        .output()
        .expect("cargo-berth should run")
}

fn assert_coordination_identity_rejection(
    envelope: &serde_json::Value,
    expected_kind: &str,
    expected_action_kinds: &[&str],
) {
    assert_eq!(
        envelope["payload"]["kind"], "coordination_identity",
        "{envelope:#}"
    );
    assert_eq!(envelope["payload"]["data"]["kind"], expected_kind);
    let actions = envelope["payload"]["data"]["recovery_actions"]
        .as_array()
        .expect("identity rejection should carry recovery actions");
    assert_eq!(
        actions
            .iter()
            .map(|action| action["kind"].as_str().expect("action kind should be text"))
            .collect::<Vec<_>>(),
        expected_action_kinds
    );
    for action in actions {
        assert!(
            action["argv"].as_array().is_some_and(
                |argv| !argv.is_empty() && argv.iter().all(serde_json::Value::is_string)
            )
        );
        assert!(
            action["cwd"]
                .as_str()
                .is_some_and(|cwd| Path::new(cwd).is_absolute())
        );
    }
}

fn append_widen(repository_root: &Path, reservation_id: &str, added_scope: &str) {
    let journal_path = repository_root.join(JOURNAL_PATH);
    let events = journal_events(repository_root);
    let claim = events
        .iter()
        .find(|event| event["reservation_id"] == reservation_id)
        .expect("reservation claim should exist");
    let next_generation = events
        .iter()
        .map(|event| {
            event["projection_generation"]
                .as_u64()
                .expect("projection generation should be numeric")
        })
        .max()
        .expect("journal should contain a claim")
        + 1;
    let event = serde_json::json!({
        "schema_version": claim["schema_version"].clone(),
        "event_id": MANUAL_EVENT_ID,
        "actor": claim["actor"].clone(),
        "at": "2026-08-23T17:34:54.123Z",
        "projection_generation": next_generation,
        "op": "widen",
        "reservation_id": reservation_id,
        "added_scopes": [{"path": added_scope, "kind": "file"}],
        "cause": {"kind": "explicit", "reason": "test widens the reservation"},
        "authorization": {"kind": "no_conflict"},
        "edit_blocking_status": "blocking",
    });
    let mut journal = fs::OpenOptions::new()
        .append(true)
        .open(journal_path)
        .expect("journal should open for the synthetic widen");
    serde_json::to_writer(&mut journal, &event).expect("widen event should serialize");
    journal
        .write_all(b"\n")
        .expect("widen record terminator should write");
}

fn journal_events(repository_root: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(repository_root.join(JOURNAL_PATH))
        .expect("journal should read")
        .lines()
        .map(|line| serde_json::from_str(line).expect("journal event should decode"))
        .collect()
}

fn last_journal_event(repository_root: &Path) -> serde_json::Value {
    journal_events(repository_root)
        .into_iter()
        .last()
        .expect("journal should contain an event")
}

fn journal_bytes(repository_root: &Path) -> Vec<u8> {
    fs::read(repository_root.join(JOURNAL_PATH)).expect("journal should read")
}

fn refusal_detail(envelope: &serde_json::Value) -> &str {
    envelope
        .pointer("/presentation/blocks/0/detail")
        .and_then(serde_json::Value::as_str)
        .expect("a refusal should render its detail")
}

fn paused_git_wrapper() -> String {
    format!(
        r#"#!/bin/sh
if [ "$1" = "{GIT_NO_OPTIONAL_LOCKS_ARG}" ] && [ "$2" = "{GIT_CAT_FILE_COMMAND}" ] && [ "$3" = "--batch-check=%(objectname) %(objecttype)" ]; then
    while IFS= read -r expression; do
        if [ "$expression" = "HEAD" ] && [ ! -e "$CARGO_BERTH_TEST_GIT_READY" ]; then
            : > "$CARGO_BERTH_TEST_GIT_READY"
            IFS= read -r continuation < "$CARGO_BERTH_TEST_GIT_CONTINUE" || exit 1
        fi
        printf '%s\n' "$expression"
    done | "$CARGO_BERTH_TEST_REAL_GIT" "$@"
    exit $?
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#
    )
}

fn git_binary() -> String {
    let output = Command::new(SHELL_BINARY)
        .args([SHELL_COMMAND_ARG, GIT_LOOKUP_COMMAND])
        .output()
        .expect("git lookup should run");
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .expect("git path should be UTF-8")
        .trim()
        .to_owned()
}

fn wait_for_path(path: &Path, child: &mut Child) {
    let deadline = Instant::now() + PAUSED_GIT_WRAPPER_TIMEOUT;
    while !path.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if !path.exists() {
        assert!(child.kill().is_ok(), "timed-out command should stop");
        assert!(child.wait().is_ok(), "stopped command should be reaped");
    }
    assert!(path.exists(), "git wrapper did not reach its pause point");
}

/// A holder of `src/lib.rs` in the main worktree, on trunk, released as integrated: the first
/// `release` checkpoints `HEAD`, already on trunk, and the second settles it.
fn integrated_holder_of_the_library(repository: &Path) -> String {
    let holder_id = reservation_id(&claim_explicit(
        repository,
        "file:src/lib.rs",
        FIRST_RUN,
        "protect the holder file",
    ));
    let checkpointed = run_berth(repository, ["release", &holder_id, "--json"]);
    assert_reservation_open(&checkpointed);
    let released = run_berth(repository, ["release", &holder_id, "--json"]);
    let envelope = json_output(&released);
    assert!(released.status.success(), "{envelope:#}");
    assert_eq!(envelope["status"], "integrated", "{envelope:#}");
    assert_eq!(
        envelope["payload"]["data"]["status"], "released",
        "{envelope:#}"
    );
    holder_id
}

/// Claim `src/lib.rs` from `requester_root` as `SECOND_RUN`, with one `--after` per named
/// reservation.
fn claim_after_every_named(requester_root: &Path, named: &[&str]) -> Output {
    let after_flags = named
        .iter()
        .flat_map(|reservation_id| ["--after", *reservation_id]);
    let arguments = ["claim", "file:src/lib.rs", "--run", SECOND_RUN]
        .into_iter()
        .chain(after_flags)
        .chain([
            "--overlap-why",
            AFTER_EVERY_HOLDER_REASON,
            "--why",
            "protect the requester file",
            "--json",
        ]);
    run_berth(requester_root, arguments)
}

/// Claim `src/lib.rs` from `requester_root` as `SECOND_RUN` with `answer`: the order flags
/// naming the holder, `--replace` when the test re-rules an earlier order, and `--reservation`
/// when the test continues a reservation. The claim gives no `--why`, because `--reservation`
/// refuses it.
fn claim_library_answering(requester_root: &Path, answer: &[&str]) -> Output {
    let arguments = ["claim", "file:src/lib.rs", "--run", SECOND_RUN]
        .into_iter()
        .chain(answer.iter().copied())
        .chain(["--overlap-why", RERULED_ORDER_REASON, "--json"]);
    run_berth(requester_root, arguments)
}

/// A holder of `src/lib.rs` in the main worktree, answered from `requester_root` with
/// `--before`: the holder, the requester's reservation, and the edge that answer recorded.
fn requester_ordered_before_holder(
    repository: &Path,
    requester_root: &Path,
) -> (String, String, String) {
    dirty_source(repository, "src/lib.rs");
    let holder = reservation_id(&claim_explicit(
        repository,
        "file:src/lib.rs",
        FIRST_RUN,
        "protect the holder file",
    ));
    dirty_source(requester_root, "src/lib.rs");
    let first_answer = claim_library_answering(requester_root, &["--before", &holder]);
    assert!(
        first_answer.status.success(),
        "{:#}",
        json_output(&first_answer)
    );
    let earlier = reservation_id(&first_answer);
    let edge_id = last_journal_event(repository)["authorization"]["edge_id"]
        .as_str()
        .expect("the first answer should record its edge")
        .to_owned();
    (holder, earlier, edge_id)
}

/// Claim `src/lib.rs` with `answer` and return the refusal of the incomplete answer.
fn refuse_incomplete_answer(requester_root: &Path, answer: &[&str]) -> serde_json::Value {
    let refused = claim_library_answering(requester_root, answer);
    let envelope = json_output(&refused);
    assert_eq!(refused.status.code(), Some(1), "{envelope:#}");
    assert_eq!(envelope["status"], "blocked_by_overlap", "{envelope:#}");
    envelope
}

/// Check the order flags and the end of the command that a refusal prints.
fn assert_printed_answer(envelope: &serde_json::Value, answer: &str, ending: &str) {
    let message = envelope["message"].as_str().expect("refusal message");
    let printed = format!(" {answer} --overlap-why='{RERULED_ORDER_REASON}'{ending} --json`");
    assert!(message.ends_with(&printed), "{message}");
}

/// The printed command keeps the recorded order of the holder that the answer does not name, so
/// `--replace` retires only the order that the caller changed.
#[test]
fn incomplete_answer_keeps_the_recorded_order_of_an_unnamed_holder() {
    let repository = answers_fixtures::RECORDED_ORDERS.instantiate();
    let RecordedOrders {
        requester_root,
        ordered_both_ways,
        ordered_after_requester,
        requester_id,
        ..
    } = recorded_history::read(repository.path());

    let envelope = refuse_incomplete_answer(
        &requester_root,
        &["--after", &ordered_both_ways, "--replace"],
    );
    let answer = format!("--after {ordered_both_ways} --before {ordered_after_requester}");
    assert_printed_answer(&envelope, &answer, " --replace");

    let completed = run_printed_claim(&requester_root, &envelope);
    assert!(completed.status.success(), "{:#}", json_output(&completed));
    let recorded = last_journal_event(repository.path());
    let replaced = recorded["authorization"]["replaced"]
        .as_array()
        .expect("the claim should record the orders it replaced");
    assert_eq!(replaced.len(), 1, "{recorded:#}");
    assert_eq!(replaced[0]["holder"], ordered_both_ways.as_str());
    assert_eq!(replaced[0]["reservation_id"], requester_id.as_str());
}

/// Recorded orders in both directions leave the choice to the caller.
#[test]
fn incomplete_answer_prints_a_choice_for_a_holder_ordered_both_ways() {
    let repository = answers_fixtures::RECORDED_ORDERS.instantiate();
    let RecordedOrders {
        requester_root,
        ordered_both_ways,
        ordered_after_requester,
        ..
    } = recorded_history::read(repository.path());

    let envelope =
        refuse_incomplete_answer(&requester_root, &["--before", &ordered_after_requester]);

    let answer =
        format!("--before {ordered_after_requester} --before-or-after {ordered_both_ways}");
    assert_printed_answer(&envelope, &answer, "");
}

/// Each choice for a holder ordered both ways contradicts one order, so the printed command keeps
/// `--replace`.
#[test]
fn incomplete_answer_keeps_replace_for_a_holder_ordered_both_ways() {
    let repository = answers_fixtures::RECORDED_ORDERS.instantiate();
    let RecordedOrders {
        requester_root,
        ordered_both_ways,
        ordered_after_requester,
        ..
    } = recorded_history::read(repository.path());

    let envelope = refuse_incomplete_answer(
        &requester_root,
        &["--before", &ordered_after_requester, "--replace"],
    );

    let answer =
        format!("--before {ordered_after_requester} --before-or-after {ordered_both_ways}");
    assert_printed_answer(&envelope, &answer, " --replace");
}

/// An order of a sibling reservation is not an order of the named reservation, so the caller
/// chooses.
#[test]
fn incomplete_named_answer_prints_a_choice_for_a_holder_that_a_sibling_ordered() {
    let repository = answers_fixtures::RECORDED_ORDERS.instantiate();
    let RecordedOrders {
        requester_root,
        ordered_both_ways,
        ordered_after_requester,
        sibling_id,
        ..
    } = recorded_history::read(repository.path());

    let envelope = refuse_incomplete_answer(
        &requester_root,
        &["--reservation", &sibling_id, "--after", &ordered_both_ways],
    );

    let answer = format!("--after {ordered_both_ways} --before-or-after {ordered_after_requester}");
    assert_printed_answer(&envelope, &answer, "");
}

/// The named reservation has an opposite order with the named holder, so the printed command keeps
/// `--replace`. The order of the sibling still leaves a choice.
#[test]
fn incomplete_named_answer_keeps_replace_for_its_own_order() {
    let repository = answers_fixtures::RECORDED_ORDERS.instantiate();
    let RecordedOrders {
        requester_root,
        ordered_both_ways,
        ordered_after_requester,
        sibling_id,
        ..
    } = recorded_history::read(repository.path());

    let envelope = refuse_incomplete_answer(
        &requester_root,
        &[
            "--reservation",
            &sibling_id,
            "--before",
            &ordered_both_ways,
            "--replace",
        ],
    );

    let answer =
        format!("--before {ordered_both_ways} --before-or-after {ordered_after_requester}");
    assert_printed_answer(&envelope, &answer, " --replace");
}

/// Only a sibling has an opposite order, and a named claim cannot replace it. The printed command
/// thus does not keep `--replace`.
#[test]
fn incomplete_named_answer_drops_replace_for_the_order_of_a_sibling() {
    let repository = answers_fixtures::RECORDED_ORDERS.instantiate();
    let RecordedOrders {
        requester_root,
        ordered_both_ways,
        ordered_after_requester,
        sibling_id,
        ..
    } = recorded_history::read(repository.path());

    let envelope = refuse_incomplete_answer(
        &requester_root,
        &[
            "--reservation",
            &sibling_id,
            "--after",
            &ordered_after_requester,
            "--replace",
        ],
    );
    let answer = format!("--after {ordered_after_requester} --after {ordered_both_ways}");
    assert_printed_answer(&envelope, &answer, "");

    let completed = run_printed_claim(&requester_root, &envelope);
    assert!(completed.status.success(), "{:#}", json_output(&completed));
}

/// A complete named claim with `--replace` is refused when only a sibling has an opposite order.
#[test]
fn named_replace_refuses_the_order_of_a_sibling() {
    let repository = answers_fixtures::RECORDED_ORDERS.instantiate();
    let RecordedOrders {
        requester_root,
        ordered_both_ways,
        ordered_after_requester,
        sibling_id,
        ..
    } = recorded_history::read(repository.path());
    reconcile_fixture(repository.path());
    let journal_before = journal_bytes(repository.path());

    let refused = claim_library_answering(
        &requester_root,
        &[
            "--reservation",
            &sibling_id,
            "--after",
            &ordered_both_ways,
            "--after",
            &ordered_after_requester,
            "--replace",
        ],
    );

    let envelope = json_output(&refused);
    assert_eq!(refused.status.code(), Some(5), "{envelope:#}");
    assert_eq!(envelope["status"], "invalid_input", "{envelope:#}");
    let message = envelope["message"].as_str().expect("refusal message");
    assert!(
        message.contains(&format!("selected reservation {sibling_id}")),
        "{message}"
    );
    assert_eq!(journal_bytes(repository.path()), journal_before);
}

/// The default answer records no order, so the printed command does not copy the caller's flag.
#[test]
fn incomplete_answer_prints_a_choice_after_an_answer_without_a_direction() {
    let repository = answers_fixtures::DEFAULT_ANSWERED_HOLDERS.instantiate();
    let AnsweredHolders {
        requester_root,
        holders,
    } = recorded_history::read(repository.path());
    let [named, unnamed] = &holders;

    let envelope = refuse_incomplete_answer(&requester_root, &["--after", named]);

    let answer = format!("--after {named} --before-or-after {unnamed}");
    assert_printed_answer(&envelope, &answer, "");
}

/// The place for a choice has no shell characters and is not a flag. A copy that keeps it thus
/// fails, records no event and makes no file.
#[test]
fn an_unchanged_copy_of_a_printed_choice_changes_nothing() {
    let repository = answers_fixtures::DEFAULT_ANSWERED_HOLDERS.instantiate();
    let AnsweredHolders {
        requester_root,
        holders,
    } = recorded_history::read(repository.path());
    let [named, unnamed] = &holders;
    let envelope = refuse_incomplete_answer(&requester_root, &["--after", named]);
    let command = printed_claim(&envelope);
    assert!(
        command.contains(&format!(" --before-or-after {unnamed} ")),
        "{command}"
    );
    let journal_before = journal_bytes(repository.path());
    let files_before = DirectorySnapshot::capture(&requester_root);

    let copied = run_printed_berth(&requester_root, command, None);

    assert_eq!(
        copied.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{copied:?}"
    );
    assert_eq!(journal_bytes(repository.path()), journal_before);
    assert_eq!(DirectorySnapshot::capture(&requester_root), files_before);
}

/// An order of a different run in the same worktree gives the new run no direction.
#[test]
fn incomplete_answer_prints_a_choice_for_a_holder_that_another_run_ordered() {
    let repository = answers_fixtures::HOLDERS_ORDERED_BY_ANOTHER_RUN.instantiate();
    let AnsweredHolders {
        requester_root,
        holders,
    } = recorded_history::read(repository.path());
    let [named, unnamed] = &holders;

    let envelope = refuse_incomplete_answer(&requester_root, &["--after", named]);

    let answer = format!("--after {named} --before-or-after {unnamed}");
    assert_printed_answer(&envelope, &answer, "");
}

/// `--replace` without a contradicted order is refused, so the printed command does not keep it.
#[test]
fn incomplete_answer_drops_replace_when_no_order_is_contradicted() {
    let repository = answers_fixtures::DEFAULT_ANSWERED_HOLDERS.instantiate();
    let AnsweredHolders {
        requester_root,
        holders,
    } = recorded_history::read(repository.path());
    let [named, unnamed] = &holders;
    let ordered = claim_library_answering(&requester_root, &["--after", named, "--after", unnamed]);
    assert!(ordered.status.success(), "{:#}", json_output(&ordered));

    let envelope = refuse_incomplete_answer(&requester_root, &["--after", named, "--replace"]);
    let answer = format!("--after {named} --after {unnamed}");
    assert_printed_answer(&envelope, &answer, "");

    let completed = run_printed_claim(&requester_root, &envelope);
    assert!(completed.status.success(), "{:#}", json_output(&completed));
}

/// A recorded order stays in the command that the default answer prints.
#[test]
fn a_default_answer_prints_the_recorded_order_of_each_holder() {
    let repository = answers_fixtures::RECORDED_ORDERS.instantiate();
    let RecordedOrders {
        requester_root,
        ordered_both_ways,
        ordered_after_requester,
        ..
    } = recorded_history::read(repository.path());
    set_default_answer(repository.path());

    let answered = claim_explicit(
        &requester_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "protect the requester file",
    );

    let envelope = json_output(&answered);
    assert_eq!(envelope["status"], "answered", "{envelope:#}");
    let message = envelope["message"].as_str().expect("read the answer");
    assert!(
        message.contains(&format!(" --before-or-after {ordered_both_ways}")),
        "{message}"
    );
    assert!(
        message.contains(&format!(" --before {ordered_after_requester}")),
        "{message}"
    );
}

/// When each holder has one recorded direction, the text of the answer leaves no choice.
#[test]
fn a_default_answer_prints_no_choice_when_each_holder_has_one_direction() {
    let repository = answers_fixtures::DEFAULT_ANSWERED_HOLDERS.instantiate();
    let AnsweredHolders {
        requester_root,
        holders,
    } = recorded_history::read(repository.path());
    let [first, second] = &holders;
    let ordered = claim_library_answering(&requester_root, &["--before", first, "--after", second]);
    assert!(ordered.status.success(), "{:#}", json_output(&ordered));

    let answered = claim_explicit(
        &requester_root,
        "file:src/lib.rs",
        SECOND_RUN,
        "protect the requester file",
    );

    let envelope = json_output(&answered);
    assert_eq!(envelope["status"], "answered", "{envelope:#}");
    let message = envelope["message"].as_str().expect("read the answer");
    assert!(
        message.contains(&format!(" --before {first} --after {second} --overlap-why")),
        "{message}"
    );
    assert!(!message.contains("--before-or-after"), "{message}");
}

/// The holder and edge id one recorded holder or one board hold names.
fn ordering_pair(holder: &serde_json::Value, edge_id: &serde_json::Value) -> (String, String) {
    (
        holder
            .as_str()
            .expect("an ordering edge should name its holder")
            .to_owned(),
        edge_id
            .as_str()
            .expect("an ordering edge should name its edge id")
            .to_owned(),
    )
}

#[test]
fn a_default_answer_names_the_claim_that_acquires_with_every_holder() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    let holders = two_holders_of_the_library(repository.path(), &third_root);
    set_default_answer(repository.path());

    let answered = run_berth(
        &second_root,
        ["claim", "--path", "file:src/lib.rs", "--json"],
    );
    let envelope = json_output(&answered);
    assert!(answered.status.success(), "{envelope}");
    assert_eq!(envelope["status"], "answered");
    let message = envelope["message"].as_str().expect("read the answer");
    let [first, second] = &holders;
    let command = format!(
        "`cargo-berth claim --head <phase start> --before-or-after {first} --before-or-after {second} --overlap-why \"<reason>\" --path <file> ... --json`."
    );
    assert!(
        message.contains("this worktree may edit those paths"),
        "{message}"
    );
    assert!(message.ends_with(&command), "{message}");
    assert!(!message.contains("--defer"), "{message}");
    assert_eq!(refusal_detail(&envelope), message);
}

#[test]
fn a_default_answer_overrides_an_overlapping_claim_for_every_holder() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    let holders = two_holders_of_the_library(repository.path(), &third_root);
    set_default_answer(repository.path());

    let answered = run_berth(
        &second_root,
        [
            "claim",
            "file:src/lib.rs",
            "--run",
            SECOND_RUN,
            "--why",
            "protect the requester file",
            "--json",
        ],
    );
    let answered_json = json_output(&answered);
    assert!(answered.status.success(), "{answered_json}");
    assert_eq!(answered_json["status"], "answered");
    assert_eq!(
        answered_json["payload"]["data"]["blockers"],
        serde_json::json!(holders)
    );
    let answers = journal_events(repository.path())
        .into_iter()
        .filter(|event| event["op"] == "answer")
        .collect::<Vec<_>>();
    assert_eq!(
        answers.len(),
        1,
        "one answer op should be recorded: {answers:?}"
    );
    let authorizations = answers
        .first()
        .and_then(|answer| answer["authorizations"].as_array())
        .expect("the answer should record authorizations");
    let mut answered_holders = authorizations
        .iter()
        .map(|authorization| {
            assert_eq!(authorization["kind"], "override", "{authorization}");
            assert!(
                authorization["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("default_answer = \"first_ready\"")),
                "the recorded reason should name the default: {authorization}"
            );
            authorization["blocker"].clone()
        })
        .collect::<Vec<_>>();
    answered_holders.sort_by_key(ToString::to_string);
    assert_eq!(
        serde_json::json!(answered_holders),
        serde_json::json!(holders)
    );

    let selected = reservation_id(&claim_explicit(
        &second_root,
        "file:src/own.rs",
        SECOND_RUN,
        "hold the current phase",
    ));
    let named = run_berth(
        &second_root,
        [
            "claim",
            "--reservation",
            &selected,
            "file:src/lib.rs",
            "tree:crates/new",
            "--json",
        ],
    );
    let response = json_output(&named);
    assert!(named.status.success(), "{response:#}");
    assert_eq!(response["status"], "widened");
    let board = json_output(&run_berth(&second_root, ["board", "--json"]));
    let scopes = reservation_row(&board, &selected)["scopes"]
        .as_array()
        .expect("read board scopes");
    assert!(
        scopes.contains(&serde_json::json!({"kind": "file", "path": "src/lib.rs"})),
        "{board:#}"
    );
    assert!(
        scopes.contains(&serde_json::json!({"kind": "tree", "path": "crates/new"})),
        "{board:#}"
    );
}

#[test]
fn a_default_answer_lets_an_overlapping_first_touch_edit_proceed() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    let holders = two_holders_of_the_library(repository.path(), &third_root);
    set_default_answer(repository.path());
    claim_explicit(
        &second_root,
        "file:src/own.rs",
        SECOND_RUN,
        "give the lane a run",
    );

    let checked = run_berth(&second_root, ["check", "file:src/lib.rs", "--json"]);
    let checked_json = json_output(&checked);
    assert!(checked.status.success(), "{checked_json}");
    assert_eq!(checked_json["status"], "clear");
    assert_eq!(
        checked_json["payload"]["data"]["answered"],
        serde_json::json!(holders)
    );
}

#[test]
fn without_a_default_answer_an_overlapping_claim_still_stops() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    two_holders_of_the_library(repository.path(), &third_root);

    let refused = run_berth(
        &second_root,
        [
            "claim",
            "file:src/lib.rs",
            "--run",
            SECOND_RUN,
            "--why",
            "protect the requester file",
            "--json",
        ],
    );
    assert_eq!(json_output(&refused)["status"], "blocked_by_overlap");
    assert!(
        journal_events(repository.path())
            .iter()
            .all(|event| event["op"] != "answer")
    );
}
