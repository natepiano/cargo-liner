#![allow(
    clippy::expect_used,
    reason = "tests should stop immediately when fixtures or command output are invalid"
)]

//! Built-binary tests for the headless board and its coherent replay projection.

mod support;

use support::fixtures;
use support::git;

#[path = "support/board_templates.rs"]
mod board_templates;

#[path = "support/edges_templates.rs"]
mod edges_templates;
#[path = "support/integration_parent_reservations.rs"]
mod integration_parent_reservations;
#[path = "fixtures/prepared_lock_tests.rs"]
mod prepared_lock_tests;

#[path = "support/pause_pipe.rs"]
mod pause_pipe;
#[path = "support/proof_subject_templates.rs"]
mod proof_subject_templates;
pub use edges_templates::COVER_LANDING;
pub use edges_templates::CROSS_TARGET_AFTER_PAIR;
pub use edges_templates::CROSS_TARGET_PAIR;
pub use edges_templates::DIFFERENT_SUCCESSOR;
pub use edges_templates::EQUIVALENT_SUCCESSOR;
pub use edges_templates::HISTORICAL_PROOF;
pub use edges_templates::INITIAL_INTEGRATION_PAIR;
pub use edges_templates::LEFT_RIGHT_TREES;
pub use edges_templates::LEGACY_NEGATIVE_PROTECTED_GAP;
pub use edges_templates::LEGACY_NEGATIVE_UNRELATED_GAP;
pub use edges_templates::MERGE_EXTENT_MAIN;
pub use edges_templates::MERGE_EXTENT_PAIR;
pub use edges_templates::ONE_PREDECESSOR;
pub use edges_templates::RECORDED_PROJECTION;
pub use edges_templates::RewrittenSuccessorState;
pub use edges_templates::SuccessorGap;
pub use edges_templates::TWO_PREDECESSORS;
pub use edges_templates::append_edge_fixture_event;
pub use edges_templates::build_rewritten_successor;
pub use edges_templates::commit_successor_fixture_file;
pub use edges_templates::legacy_negative_state;
pub use edges_templates::legacy_negative_template;
pub use edges_templates::retain_release;
pub use edges_templates::successor_history_state;
use pause_pipe::PausePipe;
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
use proof_subject_templates::DIFFERENT_TARGET;
use proof_subject_templates::EQUIVALENT_TARGET;
use proof_subject_templates::INITIALIZED_REPOSITORY;
use proof_subject_templates::STATE;

#[cfg(target_os = "macos")]
use crate::fixtures::CLAUDE_CODE_SESSION_ENVIRONMENT;
use crate::fixtures::DirectorySnapshot;
use crate::fixtures::FIRST_RUN;
#[cfg(target_os = "macos")]
use crate::fixtures::FixtureCommand;
use crate::fixtures::GitDriver;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::OptionalLocks;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::assert_reservation_open;
use crate::fixtures::assert_success;
use crate::fixtures::berth_command;
use crate::fixtures::capture_git_trace;
use crate::fixtures::deferring_run_scope;
use crate::fixtures::fixture_tempdir;
use crate::fixtures::is_merge_extent_observation;
use crate::fixtures::journal_events;
use crate::fixtures::json;
use crate::fixtures::last_journal_event;
use crate::fixtures::observes_merge_extent_of;
use crate::fixtures::read_journal;
use crate::fixtures::reservation_row;
use crate::fixtures::use_git_read_subprocess;
use crate::git::TestProcessGroup;

/// The `cargo-berth` a managed hook must run, in place of any installed copy.
const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");

/// How this file drives git: no optional locks, with nothing held back from a hook.
const GIT: GitDriver = GitDriver {
    executable:          BERTH_EXECUTABLE,
    optional_locks:      OptionalLocks::Refused,
    cleared_environment: &[],
};

use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use tempfile::TempDir;
use tempfile::tempdir;

const CONFIGURATION_PATH: &str = ".claude/config/berth.toml";
const BOARD_LOCKED_READ_TIMEOUT: Duration = Duration::from_secs(60);
const GIT_BINARY: &str = "git";
const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";
/// The age of a release that finished long before the history audit window.
const BEFORE_THE_AUDIT_WINDOW: &str = "2020-01-01T00:00:00.000Z";
/// The rendered report's key for a live merge extent.
const MERGE_EXTENT_LABEL: &str = "Merge extent";
/// The rendered report's key for a released reservation's last observed merge extent.
const MERGE_EXTENT_AT_RELEASE_LABEL: &str = "Merge extent at release (not blocking)";
const PENDING_BYPASS_NAME: &str =
    "cargo-berth-pending-bypass-01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a99.json";
const REAL_GIT_ENVIRONMENT: &str = "CARGO_BERTH_TEST_REAL_GIT";

#[test]
fn engine_cover_has_a_cover_source_and_targets_main() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane("board-cover-lane", "integration");
    let claimed = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
    assert_success(&claimed);
    let _ = repo.board();
    let covers = repo.cover_claims();
    assert_eq!(covers.len(), 1);
    let id = covers[0]["reservation_id"].as_str().expect("cover ID");
    let board = repo.board();
    let row = reservation_row(&board, id);
    assert_eq!(
        row["source"],
        serde_json::json!({"kind": "cover", "covered_branch": "refs/heads/integration"}),
        "{board}"
    );
    assert_eq!(row["target"]["ref"], "refs/heads/main");
}

#[test]
fn target_without_a_registered_checkout_alerts_and_keeps_merged_lane_outstanding() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane("uncovered-lane", "integration");
    let claimed = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
    assert_success(&claimed);
    let _ = repo.board();
    let id = json(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("lane ID")
        .to_owned();
    repo.commit_file(&lane, "lane.txt", "landed\n", "lane work");
    repo.git(
        repo.root(),
        &[
            "worktree",
            "remove",
            "--force",
            repo.integration.to_str().expect("UTF-8 worktree"),
        ],
    );
    repo.git(
        repo.root(),
        &["branch", "-f", "integration", "uncovered-lane"],
    );
    let board = repo.board();
    assert_ne!(
        reservation_row(&board, &id)["lifecycle"]["stage"],
        "released",
        "{board}"
    );
    let alerts = board["payload"]["data"]["alerts"]["entries"]
        .as_array()
        .expect("board alerts");
    assert!(
        alerts.iter().any(|alert| {
            alert["kind"] == "target_uncovered"
                && alert["target"] == "refs/heads/integration"
                && alert["waiting_reservations"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|candidate| candidate == &id))
        }),
        "{board}"
    );
    assert!(
        alerts.iter().all(|alert| alert["kind"] != "target_missing"),
        "{board}"
    );
    let probe = repo.claim(repo.root(), "file:unrelated.txt", FIRST_RUN, None);
    assert_success(&probe);
    let response = json(&probe);
    assert!(
        response["payload"]["alerts"]
            .as_array()
            .expect("reconciliation alerts")
            .iter()
            .any(|alert| {
                alert["kind"] == "target_uncovered"
                    && alert["data"]["target"] == "refs/heads/integration"
                    && alert["data"]["waiting_reservations"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|candidate| candidate == &id))
            }),
        "{response}"
    );

    assert_shared_alert_after_release(&repo, &id);

    // The alert names these two steps, and they end the wait.
    let steps = "The target has no checkout. The target owner must register a worktree. Run `cargo-berth board` again. For your outstanding reservation, run `cargo-berth release <id>`.";
    assert!(board["presentation"].to_string().contains(steps), "{board}");
    repo.git(
        repo.root(),
        &[
            "worktree",
            "add",
            "--quiet",
            repo.integration.to_str().expect("UTF-8 worktree"),
            "integration",
        ],
    );
    let released = repo.run(&lane, &["release", &id, "--json"]);
    assert_success(&released);
    let response = json(&released);
    assert_eq!(response["status"], "integrated", "{response}");
}

fn assert_shared_alert_after_release(repo: &IntegrationRepository, waiting: &str) {
    let other = repo.lane("second-uncovered-lane", "integration");
    let id = reservation_id(&repo.claim(&other, "file:other.txt", SECOND_RUN, None));
    repo.commit_file(&other, "other.txt", "second lane\n", "second lane");
    repo.git_without_hooks(
        repo.root(),
        &["branch", "-f", "integration", "second-uncovered-lane"],
    );
    let before = repo.board();
    assert!(
        before["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .expect("board alerts")
            .iter()
            .any(|alert| {
                alert["kind"] == "target_uncovered"
                    && alert["waiting_reservations"].as_array().is_some_and(|ids| {
                        ids.iter().any(|value| value == waiting)
                            && ids.iter().any(|value| value == &id)
                    })
            }),
        "{before}"
    );
    let release = run_berth_with_run(
        &other,
        &[
            "release",
            &id,
            "--abandon",
            "--why",
            "work landed",
            "--json",
        ],
        SECOND_RUN,
    );
    assert_success(&release);
    let answer = json(&release);
    let remaining = answer["payload"]["alerts"]
        .as_array()
        .expect("release alerts")
        .iter()
        .filter(|alert| alert["kind"] == "target_uncovered")
        .map(|alert| &alert["data"]["waiting_reservations"])
        .collect::<Vec<_>>();
    assert_eq!(remaining, [&serde_json::json!([waiting])], "{answer}");
}

#[test]
fn deleted_target_uses_main_without_an_uncovered_alert() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane("deleted-target-lane", "integration");
    let claimed = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
    assert_success(&claimed);
    let id = json(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("lane ID")
        .to_owned();
    repo.commit_file(&lane, "lane.txt", "landed\n", "lane work");
    repo.remove_integration_branch();
    let before = repo.board();
    assert!(
        before["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .expect("board alerts")
            .iter()
            .any(|alert| alert["kind"] == "target_missing"),
        "{before}"
    );
    assert!(
        before["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .expect("board alerts")
            .iter()
            .all(|alert| alert["kind"] != "target_uncovered"),
        "{before}"
    );
    repo.git(
        repo.root(),
        &["merge", "--no-ff", "--no-edit", "deleted-target-lane"],
    );
    let landed = repo.board();
    assert_eq!(
        reservation_row(&landed, &id)["lifecycle"]["stage"],
        "released",
        "{landed}"
    );
}

#[test]
fn an_existing_reservation_covers_only_when_it_targets_the_integration_parent() {
    for (template, unrelated_target) in [
        (integration_parent_reservations::PARENT_RESERVATION, false),
        (integration_parent_reservations::UNRELATED_RESERVATION, true),
    ] {
        let repo = IntegrationRepository::from_recorded_template(template);
        let reservations: integration_parent_reservations::IntegrationParentReservations =
            serde_json::from_slice(
                &fs::read(
                    repo.root()
                        .join(integration_parent_reservations::RESERVATION_IDS_PATH),
                )
                .expect("prepared reservation ids should read"),
            )
            .expect("prepared reservation ids should decode");
        let board = repo.board();
        assert_eq!(
            repo.cover_claims().len(),
            usize::from(unrelated_target),
            "only a reservation targeting main can cover integration"
        );
        let row = reservation_row(&board, &reservations.held_id);
        assert_eq!(row["source"]["kind"], "explicit", "{board}");
        if !unrelated_target {
            repo.merge_fast_forward("covered-by-ordinary-lane");
            let landed = repo.board();
            assert_eq!(
                reservation_row(&landed, &reservations.lane_id)["lifecycle"]["stage"],
                "released",
                "{landed}"
            );
        }
    }
}

const TRACE_ENVIRONMENT: &str = "CARGO_BERTH_TEST_GIT_TRACE";
const BOARD_READY_MESSAGE: &str =
    "The reservation board was read. Use `cargo-berth board --json` to inspect it.";
const ENTER_ALTERNATE_SCREEN: &str = "\u{1b}[?1049h";
#[cfg(target_os = "macos")]
const LEAVE_ALTERNATE_SCREEN: &str = "\u{1b}[?1049l";
const TRACING_GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "$1" = "--no-optional-locks" ]; then
    command_line="$*"
    printf '%s\n' "${command_line#--no-optional-locks }" >> "$CARGO_BERTH_TEST_GIT_TRACE"
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;
const BLOCKING_GIT_WRAPPER: &str = r#"#!/bin/sh

if [ "$1" = "--no-optional-locks" ] && [ "$2" = "worktree" ] && [ "$3" = "list" ] && [ ! -e "$CARGO_BERTH_TEST_BOARD_SIGNAL" ]; then
    : > "$CARGO_BERTH_TEST_BOARD_SIGNAL"
    IFS= read -r release < "$CARGO_BERTH_TEST_BOARD_RELEASE" || exit 1
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@"
"#;

#[test]
fn targets_include_the_repository_trunk_and_only_non_released_reservations() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let a = repo.lane("board-target-a", "integration");
    let b = repo.lane("board-target-b", "integration");
    let main_claim = repo.claim(repo.root(), "file:main.txt", FIRST_RUN, None);
    let a_claim = repo.claim(&a, "file:a.txt", SECOND_RUN, None);
    let b_claim = repo.claim(&b, "file:b.txt", &uuid::Uuid::now_v7().to_string(), None);
    for output in [&main_claim, &a_claim, &b_claim] {
        assert_success(output);
    }
    let main_id = json(&main_claim)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("main reservation ID")
        .to_owned();
    let a_id = json(&a_claim)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("A reservation ID")
        .to_owned();
    let b_id = json(&b_claim)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("B reservation ID")
        .to_owned();
    let before = board_data(repo.root());
    let target_rows = before["targets"].as_array().expect("target rows");
    assert_eq!(target_rows.len(), 2, "{before}");
    assert_eq!(target_rows[0]["ref"], "refs/heads/integration");
    assert_eq!(target_rows[1]["ref"], "refs/heads/main");
    let integration = target_rows
        .iter()
        .find(|target| target["ref"] == "refs/heads/integration")
        .expect("integration target");
    let main = target_rows
        .iter()
        .find(|target| target["ref"] == "refs/heads/main")
        .expect("repository trunk target");
    assert_eq!(
        integration["commit"],
        repo.git_stdout(repo.root(), &["rev-parse", "integration"])
    );
    assert_eq!(
        main["commit"],
        repo.git_stdout(repo.root(), &["rev-parse", "main"])
    );
    let mut integration_ids = vec![a_id.clone(), b_id.clone()];
    integration_ids.sort();
    assert_eq!(
        integration["reservations"],
        serde_json::json!(integration_ids)
    );
    let covers = repo.cover_claims();
    assert_eq!(covers.len(), 1);
    let mut main_ids = vec![
        main_id.clone(),
        covers[0]["reservation_id"]
            .as_str()
            .expect("cover reservation ID")
            .to_owned(),
    ];
    main_ids.sort();
    assert_eq!(main["reservations"], serde_json::json!(main_ids));
    assert_eq!(
        board_reservation_snapshot(&before, &a_id)["target"]["ref"],
        "refs/heads/integration"
    );
    assert_eq!(
        board_reservation_snapshot(&before, &a_id)["target"]["source"],
        "branch_configuration"
    );
    assert_eq!(
        board_reservation_snapshot(&before, &main_id)["target"]["ref"],
        "refs/heads/main"
    );

    repo.commit_file(&a, "a.txt", "A\n", "A work");
    repo.merge_by_commit("board-target-a");
    let after = board_data(repo.root());
    assert_eq!(
        board_reservation_snapshot(&after, &a_id)["lifecycle"]["stage"],
        "released",
        "{after}"
    );
    let integration = after["targets"]
        .as_array()
        .expect("target rows")
        .iter()
        .find(|target| target["ref"] == "refs/heads/integration")
        .expect("integration target");
    assert_eq!(integration["reservations"], serde_json::json!([b_id]));
}

#[test]
fn f003_board_json_schema_requires_a_non_nullable_row_target() {
    let contract: serde_json::Value =
        serde_json::from_str(include_str!("../generated/output-contract.json"))
            .expect("output contract JSON");
    let schemas = contract["schemas"].as_object().expect("output schemas");
    let mut checked = 0;
    for schema in schemas.values() {
        let row = &schema["$defs"]["BoardReservationSnapshot"];
        if row.is_null() {
            continue;
        }
        checked += 1;
        assert_eq!(
            row["properties"]["target"]["$ref"], "#/$defs/TargetView",
            "{row}"
        );
        assert!(
            row["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|field| field == "target")),
            "{row}"
        );
    }
    assert!(checked > 0, "board row schema should be generated");
}

#[test]
fn board_target_evidence_extents_lifecycle_and_alerts_do_not_depend_on_invoker() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let a = repo.lane("invoker-a", "integration");
    let _ = repo.lane("invoker-b", "integration");
    let claimed = repo.claim(&a, "file:invoker.txt", FIRST_RUN, None);
    assert_success(&claimed);
    let id = json(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("reservation ID")
        .to_owned();
    repo.commit_file(&a, "invoker.txt", "lane work\n", "lane work");

    let from_a = board_data(&a);
    let from_integration = board_data(&repo.integration);
    let from_main = board_data(repo.root());
    for observed in [&from_integration, &from_main] {
        assert_eq!(
            observed["targets"],
            from_a["targets"],
            "{}",
            repo.git_state()
        );
        assert_eq!(observed["alerts"]["entries"], from_a["alerts"]["entries"]);
        let actual = board_reservation_snapshot(observed, &id);
        let expected = board_reservation_snapshot(&from_a, &id);
        for field in [
            "target",
            "integration_evidence",
            "merge_extent",
            "lifecycle",
        ] {
            assert_eq!(actual[field], expected[field], "{field} varies by invoker");
        }
    }
    let row = board_reservation_snapshot(&from_a, &id);
    assert_eq!(row["target"]["ref"], "refs/heads/integration");
    assert_eq!(
        row["merge_extent"]["key"]["trunk"],
        repo.git_stdout(repo.root(), &["rev-parse", "integration"])
    );
}

#[test]
fn empty_board_is_headless_and_declares_no_integration_order() {
    let repository = initialized_repository();
    let json = run_berth(repository.path(), &["board", "--json"]);
    assert!(json.status.success());
    let envelope = json_output(&json);
    assert_preserved_board_envelope_fields(&envelope, &[], "board", BOARD_READY_MESSAGE);
    assert_complete_board_payload_sections(&envelope["payload"]["data"]);
    assert_eq!(envelope["status"], "board_ready");
    assert_eq!(envelope["payload"]["kind"], "board");
    assert_eq!(
        envelope["payload"]["data"]["integration_order"],
        "undeclared"
    );
    let targets = envelope["payload"]["data"]["targets"]
        .as_array()
        .expect("repository targets");
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["ref"], "refs/heads/main");
    assert_eq!(targets[0]["reservations"], serde_json::json!([]));
    assert_eq!(
        envelope["presentation"],
        serde_json::json!({
            "kind": "rendered_blocks",
            "blocks": [],
        })
    );
    assert_eq!(envelope["message"], BOARD_READY_MESSAGE);
    assert!(!envelope.to_string().contains("unimplemented"));
    assert!(!String::from_utf8_lossy(&json.stdout).contains(ENTER_ALTERNATE_SCREEN));

    let text = run_berth(repository.path(), &["board"]);
    assert!(text.status.success());
    assert_eq!(
        String::from_utf8_lossy(&text.stdout).trim(),
        BOARD_READY_MESSAGE
    );
    assert!(String::from_utf8_lossy(&text.stdout).contains("--json"));
    assert!(!String::from_utf8_lossy(&text.stdout).contains(ENTER_ALTERNATE_SCREEN));
    assert!(!String::from_utf8_lossy(&text.stdout).contains("BoardReservationSnapshot"));
}

/// The payload carries the complete board, so the JSON presentation adds no copy of it.
#[test]
fn populated_board_json_leaves_the_complete_board_to_its_payload() {
    let fixture = ordered_fixture();
    let output = run_berth(fixture.repository.path(), &["board", "--json"]);
    assert!(
        output.status.success(),
        "board failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope = json_output(&output);
    assert_preserved_board_envelope_fields(
        &envelope,
        &[&fixture.predecessor_id, &fixture.successor_id],
        "board",
        BOARD_READY_MESSAGE,
    );
    assert_complete_board_payload_sections(&envelope["payload"]["data"]);
    assert_eq!(
        envelope["presentation"],
        serde_json::json!({
            "kind": "rendered_blocks",
            "blocks": [],
        })
    );
}

#[test]
fn board_names_an_outstanding_phases_dirty_paths_after_its_sibling_settles() {
    assert_board_retains_pending_phase(PendingPhaseWork::Dirty);
}

#[test]
fn board_keeps_an_outstanding_phases_unmerged_commit_after_its_sibling_settles() {
    assert_board_retains_pending_phase(PendingPhaseWork::Committed);
}

/// The pending phase either still has working-tree changes or has committed them off trunk.
#[derive(Clone, Copy)]
enum PendingPhaseWork {
    Dirty,
    Committed,
}

fn assert_board_retains_pending_phase(work: PendingPhaseWork) {
    let repository = initialized_repository();
    let trunk = repository.path();
    let (_holder_directory, holder) = foreign_worktree(&repository, "board-parallel-phases");
    let claim_phase = |scope, session| {
        let claimed = berth_command(BERTH_EXECUTABLE)
            .args(["claim", scope, "--json"])
            .current_dir(&holder)
            .env_remove("CARGO_BERTH_RUN")
            .env("CARGO_BERTH_SESSION_ID", session)
            .output()
            .expect("phase claim should run");
        assert_success(&claimed);
        reservation_id(&claimed)
    };
    let first_name = "director.team.2026-12-14.12:13:07";
    let first = &claim_phase("file:a.rs", first_name);
    fs::write(holder.join("a.rs"), "// first phase work\n").expect("first phase source");
    fs::write(holder.join("b.rs"), "// second phase work\n").expect("second phase source");
    git(&holder, &["add", "a.rs"]);
    GIT.run_without_hooks(&holder, ["commit", "--quiet", "-m", "first phase"]);
    let second_name = "director.team.2026-12-14.12:13:08";
    let second = &claim_phase("file:b.rs", second_name);
    for id in [first, second] {
        let checkpoint = run_berth(&holder, &["release", id, "--json"]);
        assert_reservation_open(&checkpoint);
        assert_eq!(
            json(&checkpoint)["payload"]["data"]["status"],
            "checkpointed"
        );
    }
    GIT.run_without_hooks(
        trunk,
        ["merge", "--quiet", "--ff-only", "board-parallel-phases"],
    );
    if matches!(work, PendingPhaseWork::Committed) {
        git(&holder, &["add", "b.rs"]);
        GIT.run_without_hooks(&holder, ["commit", "--quiet", "-m", "second phase"]);
    }

    let data = board_data(trunk);
    let integrated = board_reservation_snapshot(&data, first);
    assert_eq!(integrated["lifecycle"]["stage"], "released", "{data}");
    assert_eq!(integrated["lifecycle"]["disposition"]["kind"], "integrated");
    let pending = board_reservation_snapshot(&data, second);
    assert_eq!(pending["lifecycle"]["stage"], "outstanding", "{data}");
    assert_eq!(
        pending["integration_evidence"]["status"]["status"],
        "not_integrated"
    );
    assert_eq!(pending["edit_blocking_status"], "blocking");
    let expected_paths = serde_json::json!([{"kind": "file", "path": "b.rs"}]);
    assert_eq!(pending["merge_extent"]["status"], "protected");
    assert_eq!(pending["merge_extent"]["scopes"], expected_paths);
    let (report, presentation) = reservation_report_and_presentation(trunk, second);
    assert_eq!(report["lifecycle"]["status"], "outstanding");
    assert_eq!(report["race_extent"]["status"], "ended");
    assert_eq!(report["merge_extent"]["scopes"], expected_paths);
    assert_eq!(presentation[MERGE_EXTENT_LABEL]["scopes"], expected_paths);
    let events = read_journal(trunk);
    for (id, name) in [(first, first_name), (second, second_name)] {
        assert!(events.iter().any(|event| {
            event["op"] == "claim"
                && event["reservation_id"] == *id
                && event["resolved_session"]["session_id"] == name
        }));
    }
    assert!(
        !events
            .iter()
            .any(|event| event["op"] == "release" && event["reservation_id"] == *second),
        "board reconciliation must retain pending own work"
    );
}

#[test]
fn waiting_successor_lifecycle_and_extents_are_queryable_and_listed_with_its_hold() {
    let fixture = ordered_fixture();
    fs::write(
        fixture.successor_root.join("src/lib.rs"),
        "pub fn successor() {}\n",
    )
    .expect("successor source should write");
    git(&fixture.successor_root, &["add", "src/lib.rs"]);
    git(
        &fixture.successor_root,
        &["commit", "--quiet", "-m", "successor work"],
    );
    let protected_tip = git_stdout(&fixture.successor_root, &["rev-parse", "HEAD"]);
    let editing = reservation_report(fixture.repository.path(), &fixture.successor_id);
    assert_eq!(
        editing["race_extent"],
        serde_json::json!({
            "status": "editing",
            "scopes": [{"kind": "file", "path": "src/lib.rs"}],
        })
    );
    assert_eq!(editing["merge_extent"]["status"], "protected");
    assert_eq!(
        editing["merge_extent"]["scopes"],
        serde_json::json!([{"kind": "file", "path": "src/lib.rs"}])
    );
    let released = run_berth_with_run(
        &fixture.successor_root,
        &["release", &fixture.successor_id, "--json"],
        SECOND_RUN,
    );
    assert_reservation_open(&released);

    let complete_board = board_data(fixture.repository.path());
    let waiting = &complete_board["waiting"]["entries"][0];
    assert_eq!(waiting["hold"], "ordering_edge");
    assert_eq!(waiting["successor"], fixture.successor_id);
    assert_eq!(
        waiting["reservation"]["reservation_id"],
        fixture.successor_id
    );
    assert!(has_reservation_snapshot(
        &complete_board,
        &fixture.successor_id
    ));
    assert_reservation_lifecycle(
        fixture.repository.path(),
        &fixture.successor_id,
        "outstanding",
        &protected_tip,
    );

    let text_selector = run_berth(
        fixture.repository.path(),
        &["board", "--reservation", &fixture.successor_id],
    );
    assert_eq!(text_selector.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&text_selector.stderr).contains("--json"));
}

#[test]
fn reservation_reports_list_waiting_and_settled_edges_from_both_endpoints() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_subject_directory, subject_root) = foreign_worktree(&repository, "edge-subject");
    dirty_source(root, "shared.rs");
    let predecessor = claim(root, "file:shared.rs", FIRST_RUN);
    assert_success(&predecessor);
    let predecessor_id = reservation_id(&predecessor);
    let successor = answered_claim(
        &subject_root,
        "file:shared.rs",
        SECOND_RUN,
        "--after",
        &predecessor_id,
        "the predecessor lands first",
    );
    assert_success(&successor);
    let successor_id = reservation_id(&successor);
    let waiting = board_data(root);
    let waiting_edge = waiting_ordering_edge(&waiting["waiting"]["entries"][0]);
    assert_eq!(waiting_edge["predecessor"], predecessor_id);
    assert_eq!(waiting_edge["successor"], successor_id);
    for id in [&predecessor_id, &successor_id] {
        let report = reservation_report(root, id);
        assert_eq!(report["ordering_edges"], serde_json::json!([waiting_edge]));
        assert_eq!(
            report["overlap_answers"],
            waiting["live_overlap_answers"]["entries"]
        );
    }

    assert_success(&run_berth_with_run(
        root,
        &[
            "resolve",
            &predecessor_id,
            "--abandon",
            "--why",
            "discard the predecessor",
            "--json",
        ],
        FIRST_RUN,
    ));
    let settled = board_data(root);
    let settled_edges = &settled["settled_ordering_constraints"]["entries"];
    assert_eq!(settled_edges.as_array().expect("settled edges").len(), 1);
    assert_eq!(settled_edges[0]["edge_id"], waiting_edge["edge_id"]);
    assert_eq!(settled_edges[0]["settlement"], "cancelled_constraint_ended");
    for id in [&predecessor_id, &successor_id] {
        let report = reservation_report(root, id);
        assert_eq!(&report["ordering_edges"], settled_edges);
        assert_eq!(
            report["overlap_answers"],
            settled["live_overlap_answers"]["entries"]
        );
    }
}

#[test]
fn reservation_reports_exclude_other_reservations_edges_and_answers() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_subject_directory, subject_root) = foreign_worktree(&repository, "paired-subjects");
    let (_other_holder_directory, other_holder_root) =
        foreign_worktree(&repository, "other-holder");
    let (_other_subject_directory, other_subject_root) =
        foreign_worktree(&repository, "other-subject");
    let mut pairs = Vec::new();
    for (holder_root, subject_root, path) in [
        (root, subject_root.as_path(), "first.rs"),
        (
            other_holder_root.as_path(),
            other_subject_root.as_path(),
            "second.rs",
        ),
    ] {
        dirty_source(holder_root, path);
        let scope = format!("file:{path}");
        let holder = claim(holder_root, &scope, FIRST_RUN);
        assert_success(&holder);
        let holder_id = reservation_id(&holder);
        let subject = answered_claim(
            subject_root,
            &scope,
            SECOND_RUN,
            "--after",
            &holder_id,
            "independent overlap order",
        );
        assert_success(&subject);
        pairs.push((holder_id, reservation_id(&subject)));
    }
    let board = board_data(root);
    let waiting = board["waiting"]["entries"]
        .as_array()
        .expect("waiting edges");
    let answers = board["live_overlap_answers"]["entries"]
        .as_array()
        .expect("live answers");
    assert_eq!(waiting.len(), 2);
    assert_eq!(answers.len(), 2);
    for (holder, subject) in pairs {
        let edge = waiting_ordering_edge(
            waiting
                .iter()
                .find(|entry| entry["successor"] == subject)
                .expect("pair's edge"),
        );
        let answer = answers
            .iter()
            .find(|answer| answer["reservation_id"] == subject)
            .expect("pair's answer");
        for id in [&holder, &subject] {
            let report = reservation_report(root, id);
            assert_eq!(report["ordering_edges"], serde_json::json!([edge]));
            assert_eq!(report["overlap_answers"], serde_json::json!([answer]));
        }
    }
}

#[test]
fn reservation_reports_keep_live_answers_for_both_parties_and_omit_released_history() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_subject_directory, subject_root) = foreign_worktree(&repository, "override-subject");
    dirty_source(root, "shared.rs");
    let holder = claim(root, "file:shared.rs", FIRST_RUN);
    assert_success(&holder);
    let holder_id = reservation_id(&holder);
    let subject = answered_claim(
        &subject_root,
        "file:shared.rs",
        SECOND_RUN,
        "--override",
        &holder_id,
        "parallel edits were agreed",
    );
    assert_success(&subject);
    let subject_id = reservation_id(&subject);
    let board = board_data(root);
    let answers = &board["live_overlap_answers"]["entries"];
    assert_eq!(answers.as_array().expect("live answers").len(), 1);
    assert_eq!(answers[0]["answer"], "override");
    for id in [&holder_id, &subject_id] {
        let report = reservation_report(root, id);
        assert_eq!(&report["overlap_answers"], answers);
        assert_eq!(report["ordering_edges"], serde_json::json!([]));
    }
    assert_success(&run_berth_with_run(
        &subject_root,
        &[
            "resolve",
            &subject_id,
            "--abandon",
            "--why",
            "discard the agreed edit",
            "--json",
        ],
        SECOND_RUN,
    ));
    let released = board_data(root);
    assert_eq!(
        released["live_overlap_answers"]["entries"],
        serde_json::json!([])
    );
    assert_eq!(released["released_overlap_answer_count"], 1);
    for id in [&holder_id, &subject_id] {
        let report = reservation_report(root, id);
        assert_eq!(report["overlap_answers"], serde_json::json!([]));
        assert_eq!(report["ordering_edges"], serde_json::json!([]));
    }
}

#[test]
fn reservation_without_coordination_reports_present_empty_arrays() {
    let repository = initialized_repository();
    dirty_source(repository.path(), "independent.rs");
    let held = claim(repository.path(), "file:independent.rs", FIRST_RUN);
    assert_success(&held);
    let report = reservation_report(repository.path(), &reservation_id(&held));
    assert_eq!(report["ordering_edges"], serde_json::json!([]));
    assert_eq!(report["overlap_answers"], serde_json::json!([]));
}

/// Compare the full waiting hold, whose surrounding reservation row is not part of an edge.
fn waiting_ordering_edge(entry: &serde_json::Value) -> serde_json::Value {
    assert_eq!(entry["hold"], "ordering_edge");
    let mut edge = entry.as_object().expect("waiting entry").clone();
    edge.remove("reservation")
        .expect("waiting entry's reservation row");
    serde_json::Value::Object(edge)
}

#[test]
fn both_unresolved_overlap_endpoints_are_queryable_and_listed_as_waiting() {
    let repository = initialized_repository();
    git(repository.path(), &["add", "--force", CONFIGURATION_PATH]);
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "configure berth"],
    );
    let (_blocker_directory, blocker_root) = foreign_worktree(&repository, "blocker");
    let (_deferred_directory, deferred_root) = foreign_worktree(&repository, "deferred");
    dirty_source(&blocker_root, "src/lib.rs");
    let blocker = claim(&blocker_root, "file:src/lib.rs", FIRST_RUN);
    let blocker_id = reservation_id(&blocker);
    let deferred = defer_claim(&deferred_root, "file:src/lib.rs", SECOND_RUN, &blocker_id);
    let deferred_id = reservation_id(&deferred);

    fs::write(blocker_root.join("src/lib.rs"), "pub fn blocker() {}\n")
        .expect("blocker source should write");
    git(&blocker_root, &["add", "src/lib.rs"]);
    git(&blocker_root, &["commit", "--quiet", "-m", "blocker work"]);
    let blocker_tip = git_stdout(&blocker_root, &["rev-parse", "HEAD"]);
    assert_reservation_open(&run_berth_with_run(
        &blocker_root,
        &["release", &blocker_id, "--json"],
        FIRST_RUN,
    ));

    fs::write(deferred_root.join("src/lib.rs"), "pub fn deferred() {}\n")
        .expect("deferred source should write");
    git(&deferred_root, &["add", "src/lib.rs"]);
    git(
        &deferred_root,
        &["commit", "--quiet", "-m", "deferred work"],
    );
    let deferred_tip = git_stdout(&deferred_root, &["rev-parse", "HEAD"]);
    assert_reservation_open(&run_berth_with_run(
        &deferred_root,
        &["release", &deferred_id, "--json"],
        SECOND_RUN,
    ));

    let complete_board = board_data(repository.path());
    let overlap = &complete_board["unresolved_overlaps"]["entries"][0];
    assert_eq!(overlap["blocker"], blocker_id);
    assert_eq!(overlap["deferred"], deferred_id);
    assert_eq!(
        overlap["consequence"],
        "both_integrations_held_until_sequence"
    );
    let waiting = complete_board["waiting"]["entries"]
        .as_array()
        .expect("waiting entries");
    for reservation_id in [&blocker_id, &deferred_id] {
        assert!(waiting.iter().any(|entry| {
            entry["hold"] == "unresolved_overlap"
                && entry["reservation"]["reservation_id"] == *reservation_id
        }));
        assert!(has_reservation_snapshot(&complete_board, reservation_id));
    }
    assert_reservation_lifecycle(repository.path(), &blocker_id, "outstanding", &blocker_tip);
    assert_reservation_lifecycle(
        repository.path(),
        &deferred_id,
        "outstanding",
        &deferred_tip,
    );
}

#[test]
fn waiting_reservation_report_retains_merge_evidence_when_its_holder_is_unavailable() {
    let fixture = ordered_fixture();
    dirty_source(&fixture.successor_root, "src/branch.rs");
    let observed = reservation_report(fixture.repository.path(), &fixture.successor_id);
    assert_eq!(observed["merge_extent"]["status"], "protected");
    assert_eq!(
        observed["merge_extent"]["scopes"],
        serde_json::json!([{"kind": "file", "path": "src/branch.rs"}])
    );
    let holder = fixture
        .successor_root
        .canonicalize()
        .expect("canonical holder");
    fs::rename(
        &fixture.successor_root,
        fixture
            .successor_root
            .with_file_name("unavailable-successor"),
    )
    .expect("holder should move without updating git metadata");

    let unavailable = reservation_report(fixture.repository.path(), &fixture.successor_id);
    assert_eq!(
        unavailable["race_extent"],
        serde_json::json!({
            "status": "editing",
            "scopes": [{"kind": "file", "path": "src/lib.rs"}],
        })
    );
    assert_eq!(unavailable["merge_extent"]["status"], "unavailable");
    assert_eq!(
        unavailable["merge_extent"]["retained_evidence"],
        observed["merge_extent"]
    );
    let expected = format!(
        "cannot derive merge extent: holder worktree {} is unavailable",
        holder.display()
    );
    assert_eq!(unavailable["merge_extent"]["failure"], expected);
    assert_recorded_merge_extent_failure(
        fixture.repository.path(),
        &fixture.successor_id,
        &expected,
    );
    let complete_board = board_data(fixture.repository.path());
    assert!(has_reservation_snapshot(
        &complete_board,
        &fixture.successor_id
    ));
}

#[test]
fn outstanding_reservation_report_retains_empty_evidence_when_trunk_is_unreadable() {
    let repository = initialized_repository();
    git(repository.path(), &["add", "--force", CONFIGURATION_PATH]);
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "configure berth"],
    );
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "empty-holder");
    let (_reader_directory, reader_root) = foreign_worktree(&repository, "outside-reader");
    let id = reservation_id(&claim(&holder_root, "file:src/lib.rs", FIRST_RUN));
    fs::write(holder_root.join("src/lib.rs"), "pub fn checkpointed() {}\n")
        .expect("holder source should write");
    git(&holder_root, &["add", "src/lib.rs"]);
    git(&holder_root, &["commit", "--quiet", "-m", "holder work"]);
    let protected_tip = git_stdout(&holder_root, &["rev-parse", "HEAD"]);
    let released = run_berth_with_run(&holder_root, &["release", &id, "--json"], FIRST_RUN);
    assert_reservation_open(&released);
    assert_eq!(json_output(&released)["status"], "outstanding");

    // Empty the branch without integrating or releasing its outstanding checkpoint.
    git(&holder_root, &["reset", "--hard", "--quiet", "main"]);
    let observed = reservation_report(&reader_root, &id);
    assert_eq!(
        observed["lifecycle"],
        serde_json::json!({"status": "outstanding", "protected_tip": protected_tip})
    );
    assert_eq!(
        observed["race_extent"],
        serde_json::json!({"status": "ended"})
    );
    assert_eq!(observed["merge_extent"]["status"], "empty");
    git(repository.path(), &["update-ref", "-d", "refs/heads/main"]);

    let unavailable = reservation_report(&reader_root, &id);
    assert_eq!(unavailable["lifecycle"], observed["lifecycle"]);
    assert_eq!(unavailable["race_extent"], observed["race_extent"]);
    assert_eq!(unavailable["merge_extent"]["status"], "unavailable");
    assert_eq!(
        unavailable["merge_extent"]["retained_evidence"],
        observed["merge_extent"]
    );
    assert_eq!(
        unavailable["merge_extent"]["retained_evidence"]["status"],
        "empty"
    );
    let expected = "cannot derive merge extent: integration target main is unavailable";
    assert_eq!(unavailable["merge_extent"]["failure"], expected);
    assert_recorded_merge_extent_failure(repository.path(), &id, expected);
}

#[test]
fn outstanding_reservation_report_retains_protected_evidence_when_trunk_is_unreadable() {
    let repository = initialized_repository();
    git(repository.path(), &["add", "--force", CONFIGURATION_PATH]);
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "configure berth"],
    );
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "protected-holder");
    let (_reader_directory, reader_root) = foreign_worktree(&repository, "outside-reader");
    let id = reservation_id(&claim(&holder_root, "file:src/lib.rs", FIRST_RUN));
    fs::write(holder_root.join("src/lib.rs"), "pub fn checkpointed() {}\n")
        .expect("holder source should write");
    git(&holder_root, &["add", "src/lib.rs"]);
    git(&holder_root, &["commit", "--quiet", "-m", "holder work"]);
    let protected_tip = git_stdout(&holder_root, &["rev-parse", "HEAD"]);
    let released = run_berth_with_run(&holder_root, &["release", &id, "--json"], FIRST_RUN);
    assert_reservation_open(&released);
    assert_eq!(json_output(&released)["status"], "outstanding");

    let observed = reservation_report(&reader_root, &id);
    assert_eq!(
        observed["lifecycle"],
        serde_json::json!({"status": "outstanding", "protected_tip": protected_tip})
    );
    assert_eq!(
        observed["race_extent"],
        serde_json::json!({"status": "ended"})
    );
    assert_eq!(observed["merge_extent"]["status"], "protected");
    assert_eq!(observed["merge_extent"]["key"]["head"], protected_tip);
    assert_eq!(
        observed["merge_extent"]["scopes"],
        serde_json::json!([{"kind": "file", "path": "src/lib.rs"}])
    );
    git(repository.path(), &["update-ref", "-d", "refs/heads/main"]);

    let unavailable = reservation_report(&reader_root, &id);
    assert_eq!(unavailable["lifecycle"], observed["lifecycle"]);
    assert_eq!(unavailable["race_extent"], observed["race_extent"]);
    assert_eq!(unavailable["merge_extent"]["status"], "unavailable");
    assert_eq!(
        unavailable["merge_extent"]["retained_evidence"],
        observed["merge_extent"]
    );
    assert_eq!(
        unavailable["merge_extent"]["retained_evidence"]["status"],
        "protected"
    );
}

#[test]
fn reservation_report_retains_declared_protection_when_first_derivation_fails() {
    let repository = initialized_repository();
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "unobserved-holder");
    let id = reservation_id(&claim(&holder_root, "tree:src", FIRST_RUN));
    assert_eq!(
        merge_extent_observation_count(repository.path(), &id),
        0,
        "the holder must disappear before its first merge observation"
    );
    fs::rename(
        &holder_root,
        holder_root.with_file_name("unavailable-holder"),
    )
    .expect("holder should move without updating git metadata");

    let report = reservation_report(repository.path(), &id);
    let declared_scopes = serde_json::json!([{"kind": "tree", "path": "src"}]);
    assert_eq!(
        report["race_extent"],
        serde_json::json!({"status": "editing", "scopes": declared_scopes})
    );
    assert_eq!(report["merge_extent"]["status"], "unavailable");
    assert_eq!(
        report["merge_extent"]["retained_evidence"],
        serde_json::json!({"status": "not_derived", "protection": declared_scopes})
    );
    let complete_board = board_data(repository.path());
    let snapshot = board_reservation_snapshot(&complete_board, &id);
    assert_eq!(report["race_extent"], snapshot["race_extent"]);
    assert_eq!(report["merge_extent"], snapshot["merge_extent"]);
}

#[test]
fn released_legacy_reservation_report_preserves_its_not_derived_declaration() {
    let repository = initialized_repository();
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "legacy-holder");
    let id = reservation_id(&claim(&holder_root, "tree:src", FIRST_RUN));
    let resolved = run_berth_with_run(
        &holder_root,
        &[
            "resolve",
            &id,
            "--abandon",
            "--why",
            "discard legacy work",
            "--json",
        ],
        FIRST_RUN,
    );
    assert!(resolved.status.success());

    // Legacy ledgers retain dispositions without ever recording a derived merge extent.
    let journal_path = repository.path().join(JOURNAL_PATH);
    let legacy_events = read_journal(repository.path())
        .into_iter()
        .filter(|event| !is_merge_extent_observation(event))
        .enumerate()
        .map(|(index, mut event)| {
            event["projection_generation"] = serde_json::json!(index + 1);
            serde_json::to_string(&event).expect("legacy event should serialize")
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&journal_path, format!("{legacy_events}\n"))
        .expect("isolated legacy journal should write");
    invalidate_projection(repository.path());

    let report = reservation_report(repository.path(), &id);
    assert_eq!(report["lifecycle"]["status"], "released_without_checkpoint");
    assert_eq!(
        report["race_extent"],
        serde_json::json!({"status": "ended"})
    );
    assert_eq!(
        report["merge_extent"],
        serde_json::json!({
            "status": "released",
            "at_release": {
                "status": "not_derived",
                "protection": [{"kind": "tree", "path": "src"}],
            },
        })
    );
    let complete_board = board_data(repository.path());
    let snapshot = board_reservation_snapshot(&complete_board, &id);
    assert_eq!(report["race_extent"], snapshot["race_extent"]);
    assert_eq!(report["merge_extent"], snapshot["merge_extent"]);
}

#[test]
fn released_abandoned_reservation_reports_its_merge_extent_at_release_while_active_stays_live() {
    let repository = initialized_repository();
    git(repository.path(), &["add", "--force", CONFIGURATION_PATH]);
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "configure berth"],
    );
    let (_holder_directory, holder_root) = foreign_worktree(&repository, "abandoned-holder");
    let id = reservation_id(&claim(&holder_root, "file:src/lib.rs", FIRST_RUN));
    fs::write(holder_root.join("src/lib.rs"), "pub fn discarded() {}\n")
        .expect("holder source should write");
    git(&holder_root, &["add", "src/lib.rs"]);
    git(&holder_root, &["commit", "--quiet", "-m", "holder work"]);
    let holder_tip = git_stdout(&holder_root, &["rev-parse", "HEAD"]);

    let (active, active_presentation) = reservation_report_and_presentation(repository.path(), &id);
    assert_eq!(active["lifecycle"], serde_json::json!({"status": "active"}));
    assert_eq!(active["merge_extent"]["status"], "protected");
    assert_eq!(active["merge_extent"]["key"]["head"], holder_tip);
    assert_eq!(
        active["merge_extent"]["scopes"],
        serde_json::json!([{"kind": "file", "path": "src/lib.rs"}])
    );
    assert_eq!(
        active_presentation[MERGE_EXTENT_LABEL],
        active["merge_extent"]
    );
    assert!(
        active_presentation
            .get(MERGE_EXTENT_AT_RELEASE_LABEL)
            .is_none()
    );

    let resolved = run_berth_with_run(
        &holder_root,
        &[
            "resolve",
            &id,
            "--abandon",
            "--why",
            "discard holder work",
            "--json",
        ],
        FIRST_RUN,
    );
    assert!(
        resolved.status.success(),
        "abandon failed: stdout={} stderr={}",
        String::from_utf8_lossy(&resolved.stdout),
        String::from_utf8_lossy(&resolved.stderr)
    );

    let (released, released_presentation) =
        reservation_report_and_presentation(repository.path(), &id);
    assert_eq!(
        released["lifecycle"]["status"],
        "released_without_checkpoint"
    );
    assert_eq!(released["lifecycle"]["disposition"]["kind"], "abandoned");
    let released_merge_extent = serde_json::json!({
        "status": "released",
        "at_release": active["merge_extent"],
    });
    assert_eq!(released["merge_extent"], released_merge_extent);
    assert_eq!(
        released_presentation[MERGE_EXTENT_AT_RELEASE_LABEL],
        active["merge_extent"]
    );
    assert!(released_presentation.get(MERGE_EXTENT_LABEL).is_none());

    let complete_board = board_data(repository.path());
    let resolved_row = complete_board["resolved"]["entries"]
        .as_array()
        .expect("board should list resolved reservations")
        .iter()
        .map(|entry| entry.get("reservation").unwrap_or(entry))
        .find(|snapshot| snapshot["reservation_id"] == id)
        .expect("abandoned reservation should be a resolved row");
    assert_eq!(resolved_row["merge_extent"], released_merge_extent);
    assert_eq!(resolved_row["edit_blocking_status"], "clear");
}

#[test]
fn unknown_reservation_lifecycle_is_a_typed_invalid_input() {
    let repository = initialized_repository();
    let reservation_id = uuid::Uuid::now_v7().to_string();
    let output = run_berth(
        repository.path(),
        &["board", "--reservation", &reservation_id, "--json"],
    );
    assert_eq!(output.status.code(), Some(5));
    let envelope = json_output(&output);
    assert_eq!(envelope["verb"], "board");
    assert_eq!(envelope["status"], "invalid_input");
    assert_eq!(envelope["exit_code"], 5);
    assert_eq!(
        envelope["reservations"],
        serde_json::json!([reservation_id])
    );
    assert_eq!(envelope["payload"]["kind"], "reservation");
    assert_eq!(
        envelope["payload"]["data"],
        serde_json::json!({
            "status": "unknown_reservation",
            "reservation_id": reservation_id,
        })
    );
}

#[test]
fn reservation_lifecycle_query_distinguishes_all_four_states() {
    let repository = initialized_repository();
    let (_checkpoint_directory, checkpoint_root) =
        foreign_worktree(&repository, "checkpoint-lifecycle");
    let checkpointed = claim(&checkpoint_root, "file:src/lib.rs", FIRST_RUN);
    let checkpointed_id = reservation_id(&checkpointed);
    assert_eq!(
        reservation_lifecycle(repository.path(), &checkpointed_id),
        serde_json::json!({"status": "active"})
    );

    fs::write(
        checkpoint_root.join("src/lib.rs"),
        "pub fn checkpointed() {}\n",
    )
    .expect("checkpointed source should write");
    git(&checkpoint_root, &["add", "src/lib.rs"]);
    git(
        &checkpoint_root,
        &["commit", "--quiet", "-m", "checkpointed work"],
    );
    let protected_tip = git_stdout(&checkpoint_root, &["rev-parse", "HEAD"]);
    assert_reservation_open(&run_berth_with_run(
        &checkpoint_root,
        &["release", &checkpointed_id, "--json"],
        FIRST_RUN,
    ));
    assert_eq!(
        reservation_lifecycle(repository.path(), &checkpointed_id),
        serde_json::json!({
            "status": "outstanding",
            "protected_tip": protected_tip,
        })
    );
    assert!(
        run_berth_with_run(
            &checkpoint_root,
            &[
                "resolve",
                &checkpointed_id,
                "--abandon",
                "--why",
                "checkpointed work is deliberately discarded",
                "--json",
            ],
            FIRST_RUN,
        )
        .status
        .success()
    );
    assert_eq!(
        reservation_lifecycle(repository.path(), &checkpointed_id),
        serde_json::json!({
            "status": "released_after_checkpoint",
            "protected_tip": protected_tip,
            "disposition": {
                "kind": "abandoned",
                "evidence": "checkpointed work is deliberately discarded",
            },
        })
    );

    let (_uncheckpointed_directory, uncheckpointed_root) =
        foreign_worktree(&repository, "uncheckpointed-lifecycle");
    let uncheckpointed = claim(
        &uncheckpointed_root,
        "file:src/uncheckpointed.rs",
        SECOND_RUN,
    );
    let uncheckpointed_id = reservation_id(&uncheckpointed);
    assert!(
        run_berth_with_run(
            &uncheckpointed_root,
            &[
                "resolve",
                &uncheckpointed_id,
                "--abandon",
                "--why",
                "uncheckpointed work is deliberately discarded",
                "--json",
            ],
            SECOND_RUN,
        )
        .status
        .success()
    );
    assert_eq!(
        reservation_lifecycle(repository.path(), &uncheckpointed_id),
        serde_json::json!({
            "status": "released_without_checkpoint",
            "disposition": {
                "kind": "abandoned",
                "evidence": "uncheckpointed work is deliberately discarded",
            },
        })
    );
}

#[cfg(target_os = "macos")]
#[test]
fn human_board_uses_and_restores_an_attached_terminal() {
    let repository = initialized_repository();
    let transcript = repository.path().join("terminal-transcript");
    let mut child = FixtureCommand::new("/usr/bin/script")
        .args([
            "-q",
            transcript
                .to_str()
                .expect("terminal transcript path should be UTF-8"),
            env!("CARGO_BIN_EXE_cargo-berth"),
            "board",
        ])
        .current_dir(repository.path())
        .env("COLUMNS", "100")
        .env("LINES", "30")
        .env_remove("CARGO_BERTH_RUN")
        .env_remove("CARGO_BERTH_SESSION_ID")
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("terminal board should start under a pseudo-terminal");
    child
        .stdin
        .take()
        .expect("script input should be piped")
        .write_all(b"q")
        .expect("quit key should reach the pseudo-terminal");
    let output = child
        .wait_with_output()
        .expect("terminal board should finish after quit");
    assert!(
        output.status.success(),
        "terminal board failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let rendered = fs::read_to_string(transcript).expect("terminal transcript should read");
    let entered = rendered
        .find(ENTER_ALTERNATE_SCREEN)
        .expect("terminal view should enter the alternate screen");
    let restored = rendered
        .rfind(LEAVE_ALTERNATE_SCREEN)
        .expect("terminal view should leave the alternate screen");
    assert!(restored > entered);
    assert!(!rendered.contains(BOARD_READY_MESSAGE));
}

#[test]
fn board_outside_a_git_worktree_reports_the_same_unreadable_facts_in_both_modes() {
    let outside_repository = tempdir().expect("temporary directory should exist");
    let ceiling = outside_repository
        .path()
        .parent()
        .expect("temporary directory should have a parent");
    let run_outside = |arguments: &[&str]| {
        berth_command(BERTH_EXECUTABLE)
            .args(arguments)
            .current_dir(outside_repository.path())
            .env_remove("CARGO_BERTH_RUN")
            .env_remove("CARGO_BERTH_SESSION_ID")
            .env("GIT_CEILING_DIRECTORIES", ceiling)
            .output()
            .expect("cargo-berth should run")
    };
    let json = run_outside(&["board", "--json"]);
    assert_eq!(json.status.code(), Some(4));
    let envelope = json_output(&json);
    assert_eq!(envelope["status"], "ledger_unreadable");
    assert_eq!(envelope["exit_code"], 4);
    assert_eq!(envelope["payload"]["kind"], "no_facts");
    assert_eq!(envelope["reservations"], serde_json::json!([]));
    assert_eq!(envelope["blocked_by"], serde_json::json!([]));

    let human = run_outside(&["board"]);
    assert_eq!(human.status.code(), Some(4));
    assert_eq!(
        String::from_utf8_lossy(&human.stdout).trim(),
        envelope["message"]
            .as_str()
            .expect("unreadable envelope should carry a message")
    );
    assert!(!String::from_utf8_lossy(&human.stdout).contains(ENTER_ALTERNATE_SCREEN));
}

#[test]
fn resolved_deferral_moves_to_answer_audit_with_both_reasons() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let predecessor = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    let predecessor_id = reservation_id(&predecessor);
    let deferred = defer_claim(&second_root, "file:src/lib.rs", SECOND_RUN, &predecessor_id);
    let deferred_id = reservation_id(&deferred);
    let sequenced = run_berth(
        repository.path(),
        &[
            "sequence",
            &predecessor_id,
            &deferred_id,
            "--why",
            "the predecessor API is now chosen first",
            "--json",
        ],
    );
    assert!(sequenced.status.success());

    let board = json_output(&run_berth(repository.path(), &["board", "--json"]));
    let data = &board["payload"]["data"];
    assert_eq!(
        data["recovered_bypasses_this_invocation"],
        serde_json::json!([])
    );
    assert_eq!(
        data["unresolved_overlaps"]["entries"],
        serde_json::json!([])
    );
    let answers = data["live_overlap_answers"]["entries"]
        .as_array()
        .expect("answer audit should be an array");
    let resolved = answers
        .iter()
        .find(|answer| answer["answer"] == "ordering_created_from_deferral")
        .expect("resolved deferral should become an ordering answer");
    assert_eq!(resolved["direction"], "holder_before_requester");
    assert_eq!(
        resolved["deferral_reasons"][0],
        "the order is not known yet"
    );
    assert_eq!(
        resolved["ordering_reason"],
        "the predecessor API is now chosen first"
    );
    assert!(!answers.iter().any(|answer| answer["answer"] == "defer"));

    let position = &data["journal_position"];
    for section in [
        "ready_now",
        "waiting",
        "settled_ordering_constraints",
        "unresolved_overlaps",
        "live_overlap_answers",
        "alerts",
    ] {
        assert_eq!(&data[section]["journal_position"], position);
    }
}

#[test]
fn replaced_deferral_ordering_remains_readable_on_full_and_reservation_boards() {
    let repository = initialized_repository();
    let root = repository.path();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(root, "src/lib.rs");
    let holder_id = reservation_id(&claim(root, "file:src/lib.rs", FIRST_RUN));
    let deferred_id = reservation_id(&defer_claim(
        &second_root,
        "file:src/lib.rs",
        SECOND_RUN,
        &holder_id,
    ));
    assert_success(&run_berth(
        root,
        &[
            "sequence",
            &holder_id,
            &deferred_id,
            "--why",
            "holder first",
            "--json",
        ],
    ));
    assert_success(&run_berth_with_run(
        &second_root,
        &[
            "claim",
            "file:src/lib.rs",
            "--reservation",
            &deferred_id,
            "--before",
            &holder_id,
            "--replace",
            "--overlap-why",
            "reverse the order",
            "--json",
        ],
        SECOND_RUN,
    ));

    let data = board_data(root);
    let answer = data["live_overlap_answers"]["entries"]
        .as_array()
        .expect("live answers")
        .iter()
        .find(|answer| answer["answer"] == "ordering_created_from_deferral")
        .expect("resolved deferral remains an answer");
    assert_eq!(answer["consequence"]["state"], "replaced");
    assert_eq!(answer["consequence"]["reservation_id"], deferred_id);
    for endpoint in [&holder_id, &deferred_id] {
        let report = reservation_report(root, endpoint);
        assert!(
            report["overlap_answers"]
                .as_array()
                .expect("reservation answers")
                .contains(answer)
        );
    }
}

#[test]
fn board_sections_share_one_committed_generation_when_a_claim_arrives_during_preparation() {
    let repository = initialized_repository();
    let wrapper_directory = tempdir().expect("git wrapper directory should exist");
    let wrapper_path = wrapper_directory.path().join(GIT_BINARY);
    let signal_path = wrapper_directory.path().join("board-preparation-paused");
    let mut pause_pipe = PausePipe::create(wrapper_directory.path().join("release-board"))
        .expect("board release FIFO should create");
    fs::write(&wrapper_path, BLOCKING_GIT_WRAPPER).expect("blocking wrapper should write");
    let mut permissions = fs::metadata(&wrapper_path)
        .expect("blocking wrapper metadata should read")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&wrapper_path, permissions).expect("blocking wrapper should execute");
    let original_path = std::env::var_os("PATH").expect("PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(wrapper_directory.path().to_path_buf())
            .chain(std::env::split_paths(&original_path)),
    )
    .expect("wrapped PATH should join");

    let board = TestProcessGroup::spawn(
        use_git_read_subprocess(&mut berth_command(env!("CARGO_BIN_EXE_cargo-berth")))
            .args(["board", "--json"])
            .current_dir(repository.path())
            .env("PATH", wrapped_path)
            .env(REAL_GIT_ENVIRONMENT, git_binary())
            // Exercise preparation races through the explicit command-configuration route.
            .env("CARGO_BERTH_TEST_BOARD_SIGNAL", &signal_path)
            .env("CARGO_BERTH_TEST_BOARD_RELEASE", pause_pipe.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .expect("board should spawn");
    let deadline = Instant::now() + BOARD_LOCKED_READ_TIMEOUT;
    while !signal_path.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        signal_path.exists(),
        "board should pause its repository preparation"
    );

    let claim = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args([
            "claim",
            "file:arrived-mid-read.rs",
            "--run",
            FIRST_RUN,
            "--why",
            "arrive during board read",
            "--json",
        ])
        .current_dir(repository.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("concurrent claim should spawn");
    let claim_output = claim
        .wait_with_output()
        .expect("claim should complete while board preparation is paused");
    assert_success(&claim_output);
    pause_pipe
        .resume()
        .expect("board release signal should write");
    let board_output = board
        .wait_with_output()
        .expect("board should complete after release");
    assert_success(&board_output);

    let board = json_output(&board_output);
    let data = &board["payload"]["data"];
    let position = &data["journal_position"];
    for section in [
        "ready_now",
        "waiting",
        "settled_ordering_constraints",
        "unresolved_overlaps",
        "live_overlap_answers",
        "alerts",
    ] {
        assert_eq!(&data[section]["journal_position"], position);
    }
    let concurrent_id = reservation_id(&claim_output);
    let entries = data["unconstrained_reservations"]["entries"]
        .as_array()
        .expect("unconstrained reservations should be an array");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["reservation_id"], concurrent_id);
    assert!(data.to_string().contains(&concurrent_id));
    assert_eq!(
        fs::metadata(repository.path().join(JOURNAL_PATH))
            .expect("journal metadata should read")
            .len(),
        position["journal_byte_offset"]
            .as_u64()
            .expect("board offset should be numeric")
    );
}

/// The `consequence` cell a board answer row must render for one answer kind.
enum ExpectedOverlapAnswerConsequence {
    SequenceHolding {
        state:         &'static str,
        action_reason: &'static str,
    },
    Deferral(&'static str),
    Override(&'static str),
}

impl ExpectedOverlapAnswerConsequence {
    fn assert_rendered(&self, consequence: &serde_json::Value) {
        match self {
            Self::SequenceHolding {
                state,
                action_reason,
            } => {
                assert_eq!(consequence["state"], *state);
                assert_eq!(consequence["action"]["reason"], *action_reason);
                let instruction = consequence["action"]["instruction"]
                    .as_str()
                    .expect("a held sequence consequence should carry an instruction");
                assert_ne!(instruction, "");
            },
            Self::Deferral(expected) | Self::Override(expected) => {
                assert_eq!(consequence, expected);
            },
        }
    }
}

#[test]
fn overlap_answers_keep_exact_scopes_direction_reason_and_consequence() {
    for (answer_flag, expected_answer, expected_direction, expected_consequence) in [
        (
            "--after",
            "sequence",
            Some("holder_before_requester"),
            ExpectedOverlapAnswerConsequence::SequenceHolding {
                state:         "holding",
                action_reason: "predecessor_checkpoint",
            },
        ),
        (
            "--defer",
            "defer",
            None,
            ExpectedOverlapAnswerConsequence::Deferral("both_integrations_held_until_sequence"),
        ),
        (
            "--override",
            "override",
            None,
            ExpectedOverlapAnswerConsequence::Override(
                "editing_authorized_without_integration_order",
            ),
        ),
    ] {
        let repository = initialized_repository();
        let (_second_directory, second_root) = foreign_worktree(&repository, "second");
        dirty_source(repository.path(), "src/lib.rs");
        let blocker = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
        let blocker_id = reservation_id(&blocker);
        // A deferral acquires no reservation: it attaches to the run's active one.
        if let ExpectedOverlapAnswerConsequence::Deferral(_) = expected_consequence {
            assert!(
                claim(&second_root, &deferring_run_scope(SECOND_RUN), SECOND_RUN)
                    .status
                    .success()
            );
        }
        let answered = answered_claim(
            &second_root,
            "file:src/lib.rs",
            SECOND_RUN,
            answer_flag,
            &blocker_id,
            "the exact overlap answer was chosen",
        );
        let answered_id = reservation_id(&answered);
        let data = board_data(repository.path());
        let answers = data["live_overlap_answers"]["entries"]
            .as_array()
            .expect("recorded answers should be an array");
        let answer = answers
            .iter()
            .find(|answer| answer["answer"] == expected_answer)
            .expect("recorded answer should render");
        assert_eq!(answer["reservation_id"], answered_id);
        assert_eq!(answer["blocker"], blocker_id);
        assert_eq!(
            answer["exact_approved_scopes"][0]["reservation_id"],
            blocker_id
        );
        assert_eq!(
            answer["exact_approved_scopes"][0]["scopes"][0],
            serde_json::json!({"path": "src/lib.rs", "kind": "file"})
        );
        assert_eq!(
            answer["authorization_reason"],
            "the exact overlap answer was chosen"
        );
        match expected_direction {
            Some(direction) => assert_eq!(answer["direction"], direction),
            None => assert!(
                answer.get("direction").is_none(),
                "an answer that orders nothing must have no direction cell"
            ),
        }
        expected_consequence.assert_rendered(&answer["consequence"]);
    }
}

#[test]
fn widening_under_an_existing_before_edge_lists_its_new_scope_answer() {
    assert_existing_ordering_widen_answer("--before", "requester_before_holder");
}

#[test]
fn widening_under_an_existing_after_edge_lists_its_new_scope_answer() {
    assert_existing_ordering_widen_answer("--after", "holder_before_requester");
}

fn assert_existing_ordering_widen_answer(flag: &str, direction: &str) {
    let repository = initialized_repository();
    let root = repository.path();
    let (_subject_directory, subject_root) = foreign_worktree(&repository, "subject");
    dirty_source(root, "shared/first.rs");
    dirty_source(root, "shared/extra.rs");
    let holder = claim(root, "tree:shared", FIRST_RUN);
    assert_success(&holder);
    let holder_id = reservation_id(&holder);
    let initial = answered_claim(
        &subject_root,
        "file:shared/first.rs",
        SECOND_RUN,
        flag,
        &holder_id,
        "the original integration order",
    );
    assert_success(&initial);
    let subject_id = reservation_id(&initial);
    let initial_board = board_data(root);
    let edge_id = initial_board["waiting"]["entries"][0]["edge_id"].clone();
    let holder_scope_revision = initial_board["live_overlap_answers"]["entries"][0]
        ["exact_approved_scopes"][0]["scope_revision"]
        .as_str()
        .expect("the initial answer records the unchanged holder's scope revision")
        .to_owned();
    let widened = run_berth_with_run(
        &subject_root,
        &[
            "claim",
            "file:shared/extra.rs",
            "--reservation",
            &subject_id,
            flag,
            &holder_id,
            "--overlap-why",
            "reuse the earlier order",
            "--json",
        ],
        SECOND_RUN,
    );
    assert_success(&widened);

    let data = board_data(root);
    let answers = data["live_overlap_answers"]["entries"]
        .as_array()
        .expect("live overlap answers");
    let new_scopes = serde_json::json!([{
        "reservation_id": holder_id,
        "scope_revision": holder_scope_revision,
        "scopes": [{"kind": "file", "path": "shared/extra.rs"}]
    }]);
    let added_answers = answers
        .iter()
        .filter(|answer| {
            answer["reservation_id"] == subject_id && answer["exact_approved_scopes"] == new_scopes
        })
        .collect::<Vec<_>>();
    assert_eq!(
        added_answers.len(),
        1,
        "one answer names exactly the new scopes: {answers:?}"
    );
    let answer = added_answers[0];
    assert_eq!(answer["blocker"], holder_id);
    assert_eq!(answer["edge_id"], edge_id);
    assert_eq!(answer["direction"], direction);
    assert_eq!(
        answer["authorization_reason"],
        "the original integration order"
    );
    assert_eq!(answer["acquisition"]["origin"], "widen");
    let edges = data["waiting"]["entries"]
        .as_array()
        .expect("one live edge");
    assert_eq!(edges.len(), 1, "the new answer reuses the old edge: {data}");
    assert_eq!(edges[0]["edge_id"], edge_id);
    assert_eq!(answers.len(), 2, "both scope approvals remain live: {data}");
    assert!(
        answers
            .iter()
            .all(|answer| answer["answer"] == "sequence" && answer["edge_id"] == edge_id)
    );
    let edge = waiting_ordering_edge(&edges[0]);
    for id in [&holder_id, &subject_id] {
        let report = reservation_report(root, id);
        assert_eq!(report["ordering_edges"], serde_json::json!([edge]));
        assert_eq!(
            &report["overlap_answers"],
            &data["live_overlap_answers"]["entries"]
        );
    }
}

#[test]
fn independent_ready_reservations_are_an_unnumbered_tie() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "first.rs");
    let first = claim(repository.path(), "file:first.rs", FIRST_RUN);
    let first_id = reservation_id(&first);
    let second = answered_claim(
        &second_root,
        "file:first.rs",
        SECOND_RUN,
        "--after",
        &first_id,
        "first chain order",
    );
    assert!(second.status.success());

    let (_third_directory, third_root) = foreign_worktree(&repository, "third");
    let fourth_run = uuid::Uuid::now_v7().to_string();
    // Independent merge surfaces belong to independent holder branches.
    let (_fourth_directory, fourth_root) = foreign_worktree(&repository, "fourth");
    dirty_source(&fourth_root, "third.rs");
    let third = claim(&fourth_root, "file:third.rs", FIRST_RUN);
    let third_id = reservation_id(&third);
    let fourth = answered_claim(
        &third_root,
        "file:third.rs",
        &fourth_run,
        "--after",
        &third_id,
        "second chain order",
    );
    assert!(fourth.status.success());

    let ready = board_data(repository.path())["ready_now"]["entries"]
        .as_array()
        .expect("ready set should be an array")
        .clone();
    let ready_ids = ready
        .iter()
        .map(|entry| {
            assert_eq!(entry["relation"], "unordered");
            entry["reservation"]["reservation_id"]
                .as_str()
                .expect("ready row should carry a reservation id")
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert!(ready_ids.contains(&first_id));
    assert!(ready_ids.contains(&third_id));
    assert!(
        !serde_json::Value::Array(ready)
            .to_string()
            .contains("number")
    );
}

#[test]
fn every_reachable_edge_readiness_has_its_own_action_or_settlement() {
    let fixture = ordered_fixture();
    assert_waiting_reason(
        &board_data(fixture.repository.path()),
        "predecessor_checkpoint",
        "nobody can act yet",
    );

    let fixture = ordered_fixture_from(board_templates::CHECKPOINTED_PREDECESSOR);
    let not_integrated = board_data(fixture.repository.path());
    assert_waiting_reason(
        &not_integrated,
        "predecessor_not_integrated",
        "wait for the predecessor to reach trunk",
    );
    assert_eq!(
        board_reservation_snapshot(&not_integrated, &fixture.predecessor_id)["integration_evidence"]
            ["status"]["status"],
        "not_integrated"
    );

    let fixture = ordered_fixture_from(board_templates::LANDED_PREDECESSOR);
    assert_waiting_reason(
        &board_data(fixture.repository.path()),
        "successor_must_incorporate_predecessor",
        "First run `git branch <name> HEAD`, because a rewrite can remove the last ref of a commit. Then rebase this worktree onto current main; only the reader's own rebase clears this hold",
    );
    let fixture = ordered_fixture_from(board_templates::INCORPORATED_PREDECESSOR);
    let fulfilled = board_data(fixture.repository.path());
    assert_eq!(fulfilled["waiting"]["entries"], serde_json::json!([]));
    assert_eq!(
        fulfilled["settled_ordering_constraints"]["entries"][0]["settlement"],
        "fulfilled_successor_contains_predecessor"
    );

    let fixture = ordered_fixture();
    let cancelled_fixture = &fixture;
    let abandoned = run_berth_with_run(
        &cancelled_fixture.predecessor_root,
        &[
            "resolve",
            &cancelled_fixture.predecessor_id,
            "--abandon",
            "--why",
            "the predecessor is deliberately discarded",
            "--json",
        ],
        FIRST_RUN,
    );
    assert!(abandoned.status.success());
    let cancelled = board_data(cancelled_fixture.repository.path());
    assert_eq!(cancelled["waiting"]["entries"], serde_json::json!([]));
    assert_eq!(
        cancelled["settled_ordering_constraints"]["entries"][0]["settlement"],
        "cancelled_constraint_ended"
    );
}

/// A squash of the target of the predecessor can keep the hold, so the line names the step that
/// then works.
#[test]
fn a_hold_between_two_targets_names_the_step_after_a_squash() {
    let pair = IntegrationRepository::cross_target_pair(CROSS_TARGET_AFTER_PAIR);
    assert_waiting_reason(
        &board_data(pair.repository.root()),
        "predecessor_not_integrated",
        "wait for the predecessor to reach trunk. If main gets integration only as new commits, such as a squash or a rebase, this hold can stay. After the predecessor lands on integration, merge integration and the target of the successor into the worktree of the successor. Then land its `HEAD`. This also lands the newer commits of integration",
    );
}

#[test]
fn rewritten_and_unknown_predecessor_evidence_have_distinct_recoveries() {
    let rewritten_fixture = ordered_fixture();
    checkpoint_predecessor(&rewritten_fixture);
    let repository = DirectorySnapshot::capture(rewritten_fixture.repository.path());
    let worktrees = DirectorySnapshot::capture(rewritten_fixture.worktrees.path());
    git(
        rewritten_fixture.repository.path(),
        &["commit", "--quiet", "--amend", "-m", "rewritten trunk"],
    );
    let rewritten = board_data(rewritten_fixture.repository.path());
    let rewritten_wait = &rewritten["waiting"]["entries"][0]["action"];
    assert_eq!(rewritten_wait["reason"], "trunk_evidence_rewritten");
    assert_eq!(
        rewritten_wait["resolve_flag"],
        "resolve --integrated-as <target-oid>"
    );

    repository.restore(rewritten_fixture.repository.path());
    worktrees.restore(rewritten_fixture.worktrees.path());
    let unknown_fixture = &rewritten_fixture;
    // `resolve --integrated-as` correctly rejects an unavailable object, so the protected-tip
    // snapshot is made unavailable directly to exercise the model's `ObjectUnknown` row.
    rewrite_checkpoint_protected_tip(
        unknown_fixture.repository.path(),
        &unknown_fixture.predecessor_id,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    );
    let unknown = board_data(unknown_fixture.repository.path());
    assert_waiting_reason(&unknown, "predecessor_object_unknown", "does not resolve");
    assert_eq!(
        board_reservation_snapshot(&unknown, &unknown_fixture.predecessor_id)["integration_evidence"]
            ["status"]["status"],
        "object_unknown"
    );
}

#[test]
fn release_dispositions_remain_resolved_when_trunk_rewrites() {
    let released = released_disposition_fixture();

    let clean = board_data(released.repository.path());
    assert_eq!(
        clean["resolved"]["entries"].as_array().map(Vec::len),
        Some(4)
    );
    assert_release_disposition_recorded(&clean, &released.integrated);
    assert_release_disposition_recorded(&clean, &released.rewritten_integration);
    assert_release_disposition_recorded(&clean, &released.abandoned);
    assert_release_disposition_recorded(&clean, &released.retired_orphan);

    git(
        released.repository.path(),
        &["commit", "--quiet", "--amend", "-m", "rewrite main"],
    );

    let rewritten = board_data(released.repository.path());
    assert_eq!(
        rewritten["resolved"]["entries"].as_array().map(Vec::len),
        Some(4)
    );
    assert_release_disposition_survives_rewrite(&rewritten, &released.integrated);
    assert_release_disposition_survives_rewrite(&rewritten, &released.rewritten_integration);
    assert_release_disposition_survives_rewrite(&rewritten, &released.abandoned);
    assert_release_disposition_survives_rewrite(&rewritten, &released.retired_orphan);
}

#[test]
fn board_json_renders_a_retained_scoped_patch_equivalence_proof() {
    let repository = initialized_repository();
    let reservation_id =
        reservation_id(&claim(repository.path(), "file:scoped-proof.rs", FIRST_RUN));
    let trunk_oid = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "checkpoint",
            "reservation_id": reservation_id,
            "protected_tip": trunk_oid,
            "trunk_snapshot": trunk_oid,
        }),
    );
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "scoped_patch_equivalence_checked",
            "reservation_id": reservation_id,
            "subject": 1,
            "target": trunk_oid,
            "verdict": "integrated",
        }),
    );

    let board = board_data(repository.path());
    let status =
        &board_reservation_snapshot(&board, &reservation_id)["integration_evidence"]["status"];
    assert_eq!(status["status"], "integrated");
    assert_eq!(status["trunk_oid"], trunk_oid);
    assert_eq!(status["proof"], "scoped_patch_equivalent");
    assert_eq!(
        status["witness"],
        serde_json::json!({"kind": "evaluated_trunk"})
    );
}

#[test]
fn renew_is_activity_but_unrelated_events_and_head_movement_are_not() {
    let repository = initialized_repository();
    git(
        repository.path(),
        &["add", "--force", ".claude/config/berth.toml"],
    );
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "configure berth"],
    );
    let worktrees = tempdir().expect("worktree directory should exist");
    let fresh_root = add_worktree(repository.path(), worktrees.path(), "fresh-holder");
    let stale_root = add_worktree(repository.path(), worktrees.path(), "stale-holder");
    let fresh_id = reservation_id(&claim(&fresh_root, "file:fresh.rs", FIRST_RUN));
    let stale_id = reservation_id(&claim(&stale_root, "file:stale.rs", SECOND_RUN));
    assert_ne!(fresh_id, stale_id);
    let renewed = run_berth_with_run(&fresh_root, &["renew", &fresh_id, "--json"], FIRST_RUN);
    assert!(
        renewed.status.success(),
        "renew failed: {}",
        String::from_utf8_lossy(&renewed.stdout)
    );
    rewrite_operation_times(repository.path(), "claim", "2020-01-01T00:00:00.000Z");
    let stale_claim = journal_events(repository.path(), "claim")
        .into_iter()
        .find(|event| event["reservation_id"] == stale_id)
        .expect("stale claim should remain in the journal");
    assert_eq!(stale_claim["at"], "2020-01-01T00:00:00.000Z");
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "bypass",
            "action": "integration",
            "cause": {
                "kind": "environment_override",
                "bypassed_merge": "unrelated-freshness-event",
            },
            "occurrence_time": {"status": "event_recorded_at"},
            "recording": {"kind": "direct"},
        }),
    );
    fs::write(
        stale_root.join("stale.rs"),
        "head movement within the reserved scope\n",
    )
    .expect("reserved file should write");
    git(&stale_root, &["add", "stale.rs"]);
    git(
        &stale_root,
        &["commit", "--quiet", "-m", "unrelated head movement"],
    );

    let data = board_data(repository.path());
    assert_eq!(
        board_reservation_snapshot(&data, &fresh_id)["freshness"]["status"],
        "fresh"
    );
    let stale_row = board_reservation_snapshot(&data, &stale_id);
    assert_eq!(
        stale_row["freshness"]["status"], "stale",
        "stale row: {stale_row}"
    );
    assert!(
        data["alerts"]["entries"]
            .as_array()
            .is_some_and(|alerts| alerts.iter().any(|alert| {
                alert["kind"] == "stale_reservation"
                    && alert["reservation_id"] == stale_id
                    && alert["resolution"]["action"] == "renew"
                    && alert["resolution"]["reservation_id"] == stale_id
            }))
    );
}

#[test]
fn unconstrained_holders_show_all_liveness_states_and_distinct_history_failures() {
    let repository = initialized_repository();
    git(
        repository.path(),
        &["add", "--force", ".claude/config/berth.toml"],
    );
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "configure berth"],
    );
    let worktrees = tempdir().expect("worktree directory should exist");
    let live_root = add_worktree(repository.path(), worktrees.path(), "live-holder");
    let unavailable_root = add_worktree(repository.path(), worktrees.path(), "unavailable-holder");
    let candidate_root = add_worktree(repository.path(), worktrees.path(), "candidate-holder");
    let orphaned_root = add_worktree(repository.path(), worktrees.path(), "orphaned-holder");
    let unknown_root = add_worktree(repository.path(), worktrees.path(), "unknown-holder");
    let unrelated_root = add_worktree(repository.path(), worktrees.path(), "unrelated-holder");

    let roots = [
        &live_root,
        &unavailable_root,
        &candidate_root,
        &orphaned_root,
        &unknown_root,
    ];
    let reservation_ids = roots
        .iter()
        .enumerate()
        .map(|(index, root)| {
            reservation_id(&claim(
                root,
                &format!("file:liveness-{index}.rs"),
                &uuid::Uuid::now_v7().to_string(),
            ))
        })
        .collect::<Vec<_>>();
    let orphaned_administrative_directory = worktree_administrative_directory(&orphaned_root);
    let unknown_administrative_directory = worktree_administrative_directory(&unknown_root);

    git(
        repository.path(),
        &[
            "worktree",
            "lock",
            unavailable_root
                .to_str()
                .expect("unavailable root should be UTF-8"),
        ],
    );
    fs::remove_dir_all(&candidate_root).expect("candidate root should remove");
    fs::remove_dir_all(&orphaned_root).expect("orphaned root should remove");
    fs::remove_dir_all(orphaned_administrative_directory)
        .expect("orphaned registration should remove");
    fs::write(
        fixtures::checkout_files(&unknown_administrative_directory)
            .expect("find the entry")
            .identity,
        "invalid",
    )
    .expect("invalidate the holder identity");

    git(
        &unrelated_root,
        &["checkout", "--quiet", "--orphan", "unrelated-root"],
    );
    git(&unrelated_root, &["add", "."]);
    git(
        &unrelated_root,
        &["commit", "--quiet", "-m", "unrelated root"],
    );
    let unrelated_id = reservation_id(&claim(
        &unrelated_root,
        "file:unrelated.rs",
        &uuid::Uuid::now_v7().to_string(),
    ));

    let data = board_data(repository.path());
    for (reservation_id, expected_liveness) in reservation_ids.iter().zip([
        "live",
        "unavailable",
        "orphan_candidate",
        "orphaned",
        "unknown",
    ]) {
        assert_eq!(
            board_reservation_snapshot(&data, reservation_id)["holder"]["liveness"],
            expected_liveness
        );
    }
    assert_eq!(
        board_reservation_snapshot(&data, &reservation_ids[3])["ahead_behind_main"]["status"],
        "unavailable"
    );
    assert_eq!(
        board_reservation_snapshot(&data, &unrelated_id)["ahead_behind_main"]["status"],
        "unrelated"
    );
}

fn assert_waiting_reason(data: &serde_json::Value, reason: &str, instruction_fragment: &str) {
    let waiting = data["waiting"]["entries"]
        .as_array()
        .expect("waiting section should be an array");
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0]["action"]["reason"], reason);
    assert!(
        waiting[0]["action"]["instruction"]
            .as_str()
            .is_some_and(|instruction| instruction.contains(instruction_fragment))
    );
    assert_ne!(waiting[0]["action"], "waiting");
}

#[track_caller]
fn board_reservation_snapshot<'board>(
    data: &'board serde_json::Value,
    reservation_id: &str,
) -> &'board serde_json::Value {
    [
        "ready_now",
        "waiting",
        "unconstrained_reservations",
        "resolved",
    ]
    .into_iter()
    .flat_map(|section| data[section]["entries"].as_array().into_iter().flatten())
    .map(|entry| entry.get("reservation").unwrap_or(entry))
    .find(|snapshot| snapshot["reservation_id"] == reservation_id)
    .expect("reservation should have a board snapshot")
}

fn has_reservation_snapshot(data: &serde_json::Value, reservation_id: &str) -> bool {
    [
        "ready_now",
        "waiting",
        "unconstrained_reservations",
        "resolved",
    ]
    .into_iter()
    .flat_map(|section| data[section]["entries"].as_array().into_iter().flatten())
    .map(|entry| entry.get("reservation").unwrap_or(entry))
    .any(|snapshot| snapshot["reservation_id"] == reservation_id)
}

fn assert_reservation_lifecycle(
    repository_root: &Path,
    reservation_id: &str,
    expected_status: &str,
    protected_tip: &str,
) {
    let report = reservation_report(repository_root, reservation_id);
    let lifecycle = &report["lifecycle"];
    assert_eq!(lifecycle["status"], expected_status);
    assert_eq!(lifecycle["protected_tip"], protected_tip);
    assert_eq!(
        report["race_extent"],
        serde_json::json!({"status": "ended"})
    );
    assert_eq!(report["merge_extent"]["status"], "protected");
    assert_eq!(report["merge_extent"]["key"]["head"], protected_tip);
    assert_eq!(
        report["merge_extent"]["scopes"],
        serde_json::json!([{"kind": "file", "path": "src/lib.rs"}])
    );
}

fn reservation_lifecycle(repository_root: &Path, reservation_id: &str) -> serde_json::Value {
    reservation_report(repository_root, reservation_id)["lifecycle"].clone()
}

fn reservation_report(repository_root: &Path, reservation_id: &str) -> serde_json::Value {
    reservation_report_and_presentation(repository_root, reservation_id).0
}

/// Read one reservation's JSON report and the rendered text that must mirror it.
fn reservation_report_and_presentation(
    repository_root: &Path,
    reservation_id: &str,
) -> (serde_json::Value, serde_json::Value) {
    let output = run_berth(
        repository_root,
        &["board", "--reservation", reservation_id, "--json"],
    );
    assert!(
        output.status.success(),
        "reservation lifecycle query failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope = json_output(&output);
    let expected_message = format!("Reservation {reservation_id} lifecycle was read.");
    assert_preserved_board_envelope_fields(
        &envelope,
        &[reservation_id],
        "reservation",
        &expected_message,
    );
    assert_eq!(envelope["verb"], "board");
    assert_eq!(envelope["status"], "board_ready");
    assert_eq!(envelope["exit_code"], 0);
    assert_eq!(
        envelope["reservations"],
        serde_json::json!([reservation_id])
    );
    assert_eq!(envelope["payload"]["kind"], "reservation");
    assert_eq!(
        envelope["payload"]["data"]["reservation_id"],
        reservation_id
    );
    let data = &envelope["payload"]["data"];
    let edges = data["ordering_edges"]
        .as_array()
        .expect("ordering_edges is a present array");
    let answers = data["overlap_answers"]
        .as_array()
        .expect("overlap_answers is a present array");
    for answer in answers {
        if answer["answer"] == "sequence" && answer["consequence"]["state"] != "replaced" {
            let edge_id = answer["edge_id"]
                .as_str()
                .expect("a sequence answer names its edge");
            assert!(
                edges.iter().any(|edge| edge["edge_id"] == edge_id),
                "answer has no matching ordering edge: {data}"
            );
        }
    }
    let report = rendered_board_report(&envelope, "reservation lifecycle");
    let (merge_extent_label, merge_extent) = if data["merge_extent"]["status"] == "released" {
        (
            MERGE_EXTENT_AT_RELEASE_LABEL,
            &data["merge_extent"]["at_release"],
        )
    } else {
        (MERGE_EXTENT_LABEL, &data["merge_extent"])
    };
    assert_eq!(
        report,
        serde_json::json!({
            "Reservation": reservation_id,
            "Lifecycle": data["lifecycle"],
            "Race extent": data["race_extent"],
            merge_extent_label: merge_extent,
            "Ordering edges": data["ordering_edges"],
            "Overlap answers": data["overlap_answers"],
        })
    );
    let detail = envelope["presentation"]["blocks"][0]["detail"]
        .as_str()
        .expect("reservation presentation detail");
    let keys = [
        "Reservation",
        "Lifecycle",
        "Race extent",
        merge_extent_label,
        "Ordering edges",
        "Overlap answers",
    ];
    let mut previous_position = 0;
    for key in keys {
        let position = detail
            .find(&format!("\"{key}\":"))
            .expect("presentation key");
        assert!(
            position > previous_position,
            "presentation keys follow lifecycle, extents, edges, answers: {detail}"
        );
        previous_position = position;
    }
    assert!(!String::from_utf8_lossy(&output.stdout).contains(ENTER_ALTERNATE_SCREEN));
    (data.clone(), report)
}

fn assert_preserved_board_envelope_fields(
    envelope: &serde_json::Value,
    expected_reservations: &[&str],
    expected_payload_kind: &str,
    expected_message: &str,
) {
    let object = envelope
        .as_object()
        .expect("board response should be a JSON object");
    let mut field_names = object.keys().map(String::as_str).collect::<Vec<_>>();
    field_names.sort_unstable();
    assert_eq!(
        field_names,
        [
            "blocked_by",
            "exit_code",
            "message",
            "output_contract_version",
            "payload",
            "presentation",
            "reservations",
            "status",
            "verb",
        ]
    );
    assert_eq!(envelope["output_contract_version"], 7);
    assert_eq!(envelope["verb"], "board");
    assert_eq!(envelope["status"], "board_ready");
    assert_eq!(envelope["exit_code"], 0);
    let mut sorted_expected_reservations = expected_reservations.to_vec();
    sorted_expected_reservations.sort_unstable();
    assert_eq!(
        envelope["reservations"],
        serde_json::json!(sorted_expected_reservations)
    );
    assert_eq!(envelope["blocked_by"], serde_json::json!([]));
    assert_eq!(envelope["message"], expected_message);
    let payload = envelope["payload"]
        .as_object()
        .expect("board payload should remain an object");
    let mut payload_field_names = payload.keys().map(String::as_str).collect::<Vec<_>>();
    payload_field_names.sort_unstable();
    assert_eq!(payload_field_names, ["alerts", "data", "kind"]);
    assert_eq!(envelope["payload"]["kind"], expected_payload_kind);
    assert_eq!(envelope["payload"]["alerts"], serde_json::json!([]));
}

fn assert_complete_board_payload_sections(data: &serde_json::Value) {
    let object = data
        .as_object()
        .expect("complete board payload should be a JSON object");
    let mut field_names = object.keys().map(String::as_str).collect::<Vec<_>>();
    field_names.sort_unstable();
    assert_eq!(
        field_names,
        [
            "alerts",
            "available_forced_permits",
            "bypass_audit",
            "git_cost",
            "integration_order",
            "journal_position",
            "live_overlap_answers",
            "outstanding_incursions",
            "ready_now",
            "recorded_incursion_answers",
            "recovered_bypasses_this_invocation",
            "released_overlap_answer_count",
            "resolved",
            "settled_ordering_constraints",
            "targets",
            "unconstrained_reservations",
            "unresolved_overlaps",
            "waiting",
        ]
    );
    let journal_position = &data["journal_position"];
    for section_name in [
        "ready_now",
        "waiting",
        "settled_ordering_constraints",
        "unresolved_overlaps",
        "live_overlap_answers",
        "unconstrained_reservations",
        "resolved",
        "available_forced_permits",
        "bypass_audit",
        "outstanding_incursions",
        "recorded_incursion_answers",
        "alerts",
    ] {
        assert_eq!(
            data[section_name]["journal_position"], *journal_position,
            "{section_name} moved off the complete board's locked journal position"
        );
        assert!(
            data[section_name]["entries"].is_array(),
            "{section_name} entries are no longer a JSON array"
        );
    }
    let git_cost = data["git_cost"]
        .as_object()
        .expect("board git cost should remain an object");
    let mut git_cost_fields = git_cost.keys().map(String::as_str).collect::<Vec<_>>();
    git_cost_fields.sort_unstable();
    assert_eq!(
        git_cost_fields,
        [
            "merge_extent_path_queries",
            "merge_extent_worktree_status_queries",
            "orphan_recovery_evidence_queries",
            "protected_predecessor_ancestry_queries",
            "reservation_evidence_revalidations",
            "trunk_resolution_calls",
            "worktree_ahead_behind_computations",
            "worktree_list_calls",
        ]
    );
}

fn rendered_board_report(envelope: &serde_json::Value, report_kind: &str) -> serde_json::Value {
    assert_eq!(
        envelope["presentation"]["kind"], "rendered_blocks",
        "{report_kind} presentation was not provided"
    );
    let blocks = envelope["presentation"]["blocks"]
        .as_array()
        .expect("rendered board presentation should carry blocks");
    assert_eq!(
        blocks.len(),
        1,
        "{report_kind} presentation should carry exactly one block"
    );
    let block = blocks
        .first()
        .expect("one rendered board presentation block should exist");
    let summary = block["summary"]
        .as_str()
        .expect("rendered board summary should be text");
    assert_ne!(summary, "");
    assert!(!summary.contains('\n'));
    let detail = block["detail"]
        .as_str()
        .expect("rendered board detail should be text");
    assert_ne!(detail, "");
    serde_json::from_str(detail).expect("rendered board detail should be valid JSON")
}

fn assert_integration_statuses(
    data: &serde_json::Value,
    reservation_ids: &[String],
    expected_status: &str,
) {
    for reservation_id in reservation_ids {
        assert_eq!(
            board_reservation_snapshot(data, reservation_id)["integration_evidence"]["status"]["status"],
            expected_status
        );
    }
}

fn assert_blocking_integration_status(
    data: &serde_json::Value,
    reservation_id: &str,
    expected_status: &str,
) {
    let reservation = board_reservation_snapshot(data, reservation_id);
    assert_eq!(
        reservation["integration_evidence"]["status"]["status"],
        expected_status
    );
    assert_eq!(reservation["edit_blocking_status"], "blocking");
}

#[test]
fn pending_environment_bypass_is_imported_once_and_unknown_time_stays_unknown() {
    let repository = initialized_repository();
    let marker_path = repository.path().join(".git").join(PENDING_BYPASS_NAME);
    fs::write(
        &marker_path,
        r#"{"cause":{"kind":"environment_override","bypassed_merge":"marker-test-merge"},"occurrence_time":{"status":"unavailable"}}
"#,
    )
    .expect("pending bypass marker should write");

    let first = json_output(&run_berth(repository.path(), &["board", "--json"]));
    assert!(!marker_path.exists());
    assert_eq!(
        first["payload"]["data"]["recovered_bypasses_this_invocation"],
        serde_json::json!([PENDING_BYPASS_NAME])
    );
    let bypasses = first["payload"]["data"]["bypass_audit"]["entries"]
        .as_array()
        .expect("bypass audit should be an array");
    assert_eq!(bypasses.len(), 1);
    assert_eq!(bypasses[0]["kind"], "environment_override");
    assert_eq!(bypasses[0]["occurrences"][0]["status"], "unknown");
    assert_eq!(journal_operation_count(repository.path(), "bypass"), 1);

    let second = json_output(&run_berth(repository.path(), &["board", "--json"]));
    assert_eq!(
        second["payload"]["data"]["recovered_bypasses_this_invocation"],
        serde_json::json!([])
    );
    assert_eq!(
        second["payload"]["data"]["bypass_audit"]["entries"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(journal_operation_count(repository.path(), "bypass"), 1);
}

#[test]
fn human_board_names_a_recovered_bypass_once() {
    let repository = initialized_repository();
    let marker_path = repository.path().join(".git").join(PENDING_BYPASS_NAME);
    fs::write(
        &marker_path,
        r#"{"cause":{"kind":"environment_override","bypassed_merge":"human-recovery"},"occurrence_time":{"status":"unavailable"}}
"#,
    )
    .expect("pending bypass marker should write");

    let recovered = run_berth(repository.path(), &["board"]);
    assert!(recovered.status.success());
    assert_eq!(
        String::from_utf8_lossy(&recovered.stdout).trim(),
        format!(
            "{BOARD_READY_MESSAGE}\nRecovered bypass marker {PENDING_BYPASS_NAME}: a bypass recorded earlier while the journal was unwritable has now been filed in the journal."
        )
    );
    assert!(!marker_path.exists());

    let later = run_berth(repository.path(), &["board"]);
    assert!(later.status.success());
    assert_eq!(
        String::from_utf8_lossy(&later.stdout).trim(),
        BOARD_READY_MESSAGE
    );
    assert_eq!(journal_operation_count(repository.path(), "bypass"), 1);
}

#[test]
fn non_board_reconciliation_preserves_recovered_bypass_for_board() {
    let repository = initialized_repository();
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "src/lib.rs");
    let claimed = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    assert!(claimed.status.success());
    let marker_path = repository.path().join(".git").join(PENDING_BYPASS_NAME);
    fs::write(
        &marker_path,
        r#"{"cause":{"kind":"environment_override","bypassed_merge":"non-board-recovery"},"occurrence_time":{"status":"unavailable"}}
"#,
    )
    .expect("pending bypass marker should write");

    let check = run_berth_with_run(
        &second_root,
        &["check", "file:src/lib.rs", "--json"],
        SECOND_RUN,
    );
    assert_eq!(check.status.code(), Some(1));
    assert!(marker_path.exists());
    assert_eq!(journal_operation_count(repository.path(), "bypass"), 1);

    let reporting_board = board_data(repository.path());
    assert_eq!(
        reporting_board["recovered_bypasses_this_invocation"],
        serde_json::json!([PENDING_BYPASS_NAME])
    );
    assert!(!marker_path.exists());
    assert_eq!(journal_operation_count(repository.path(), "bypass"), 1);

    let later_board = board_data(repository.path());
    assert_eq!(
        later_board["recovered_bypasses_this_invocation"],
        serde_json::json!([])
    );
    assert!(!marker_path.exists());
    assert_eq!(journal_operation_count(repository.path(), "bypass"), 1);
}

#[test]
fn environment_bypasses_group_by_merge_identity_not_coordination_run() {
    let repository = initialized_repository();
    let claim_output = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    assert!(claim_output.status.success());
    for bypassed_merge in ["first-merge", "first-merge", "first-merge", "second-merge"] {
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "bypass",
                "action": "integration",
                "cause": {
                    "kind": "environment_override",
                    "bypassed_merge": bypassed_merge,
                },
                "occurrence_time": {"status": "event_recorded_at"},
                "recording": {"kind": "direct"},
            }),
        );
    }

    let bypasses = board_data(repository.path())["bypass_audit"]["entries"]
        .as_array()
        .expect("bypass audit should be an array")
        .clone();
    assert_eq!(bypasses.len(), 2);
    let mut grouped_counts = bypasses
        .iter()
        .map(|entry| {
            assert_eq!(entry["kind"], "environment_override");
            assert_eq!(entry["override_name"], "CARGO_BERTH_BYPASS=1");
            assert!(entry.get("reason").is_none());
            assert_eq!(entry["skipped_holds"], "override_preceded_ledger_read");
            entry["grouped_reference_transactions"]
                .as_u64()
                .expect("group count should be numeric")
        })
        .collect::<Vec<_>>();
    grouped_counts.sort_unstable();
    assert_eq!(grouped_counts, [1, 3]);
}

#[test]
fn forced_bypass_rows_distinguish_edges_deferrals_and_both() {
    let repository = initialized_repository();
    let reservation = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    let reservation_id = reservation_id(&reservation);
    let predecessor_id = reservation_id.clone();
    let edge_id = uuid::Uuid::now_v7().to_string();
    let deferral_event_id = uuid::Uuid::now_v7().to_string();

    for (kind, skipped_holds) in [
        (
            "forced_ordering_edges",
            serde_json::json!({
                "kind": "ordering_edges",
                "edges": [{"edge_id": edge_id, "predecessor": predecessor_id}],
            }),
        ),
        (
            "forced_unresolved_deferrals",
            serde_json::json!({
                "kind": "deferrals",
                "deferrals": [{
                    "declaration_event_id": deferral_event_id,
                    "deferred": reservation_id,
                    "blocker": predecessor_id,
                }],
            }),
        ),
        (
            "forced_edges_and_deferrals",
            serde_json::json!({
                "kind": "ordering_edges_and_deferrals",
                "edges": [{"edge_id": edge_id, "predecessor": predecessor_id}],
                "deferrals": [{
                    "declaration_event_id": deferral_event_id,
                    "deferred": reservation_id,
                    "blocker": predecessor_id,
                }],
            }),
        ),
    ] {
        let permit_id = uuid::Uuid::now_v7().to_string();
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "forced_integration_permit",
                "permit_id": permit_id,
                "reservation_id": reservation_id,
                "reason": format!("approved {kind}"),
                "skipped_holds": skipped_holds,
            }),
        );
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "consume_forced_integration_permit",
                "permit_id": permit_id,
                "reservation_id": reservation_id,
            }),
        );
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "bypass",
                "action": "integration",
                "cause": {
                    "kind": "forced_integration",
                    "permit_id": permit_id,
                    "reason": format!("approved {kind}"),
                },
                "occurrence_time": {"status": "event_recorded_at"},
                "recording": {"kind": "direct"},
            }),
        );
    }

    let entries = board_data(repository.path())["bypass_audit"]["entries"]
        .as_array()
        .expect("bypass rows should be an array")
        .clone();
    for expected_kind in [
        "forced_ordering_edges",
        "forced_unresolved_deferrals",
        "forced_edges_and_deferrals",
    ] {
        let row = entries
            .iter()
            .find(|entry| entry["kind"] == expected_kind)
            .expect("each forced bypass kind should render");
        assert!(
            row["reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty())
        );
        if expected_kind != "forced_unresolved_deferrals" {
            assert_eq!(row["skipped_edges"][0]["predecessor"], predecessor_id);
        }
        if expected_kind != "forced_ordering_edges" {
            assert_eq!(row["skipped_deferrals"][0]["blocker"], predecessor_id);
        }
    }
}

#[test]
fn available_forced_permit_becomes_consumed_bypass_history() {
    // Git-abort behavior is covered in `tests/gate.rs`; this board fixture starts at the
    // resulting durable permit because the board cannot observe an aborted git process itself.
    let repository = initialized_repository();
    let reservation = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    let reservation_id = reservation_id(&reservation);
    let permit_id = uuid::Uuid::now_v7().to_string();
    let predecessor = reservation_id.clone();
    let skipped_holds = serde_json::json!({
        "kind": "ordering_edges",
        "edges": [{
            "edge_id": uuid::Uuid::now_v7().to_string(),
            "predecessor": predecessor,
        }],
    });
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "forced_integration_permit",
            "permit_id": permit_id,
            "reservation_id": reservation_id,
            "reason": "retry remains authorized",
            "skipped_holds": skipped_holds,
        }),
    );

    let available = board_data(repository.path());
    let permit = &available["available_forced_permits"]["entries"][0];
    assert_eq!(permit["permit_id"], permit_id);
    assert!(permit["instruction"].as_str().is_some_and(|instruction| {
        instruction.contains("retrying") && instruction.contains("consume")
    }));
    assert_eq!(available["bypass_audit"]["entries"], serde_json::json!([]));

    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "consume_forced_integration_permit",
            "permit_id": permit_id,
            "reservation_id": reservation_id,
        }),
    );
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "bypass",
            "action": "integration",
            "cause": {
                "kind": "forced_integration",
                "permit_id": permit_id,
                "reason": "retry remains authorized",
            },
            "occurrence_time": {"status": "event_recorded_at"},
            "recording": {"kind": "direct"},
        }),
    );
    let consumed = board_data(repository.path());
    assert_eq!(
        consumed["available_forced_permits"]["entries"],
        serde_json::json!([])
    );
    assert_eq!(
        consumed["bypass_audit"]["entries"][0]["kind"],
        "forced_ordering_edges"
    );
}

#[test]
fn interrupted_marker_import_is_deduplicated_before_deletion() {
    let repository = initialized_repository();
    let reservation = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    assert!(reservation.status.success());
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "bypass",
            "action": "integration",
            "cause": {
                "kind": "environment_override",
                "bypassed_merge": "interrupted-import",
            },
            "occurrence_time": {"status": "unavailable"},
            "recording": {
                "kind": "pending_marker",
                "marker_id": PENDING_BYPASS_NAME,
            },
        }),
    );
    let marker_path = repository.path().join(".git").join(PENDING_BYPASS_NAME);
    fs::write(
        &marker_path,
        r#"{"cause":{"kind":"environment_override","bypassed_merge":"interrupted-import"},"occurrence_time":{"status":"unavailable"}}
"#,
    )
    .expect("pending marker should write");

    let board = board_data(repository.path());
    assert!(!marker_path.exists());
    assert_eq!(
        board["recovered_bypasses_this_invocation"],
        serde_json::json!([PENDING_BYPASS_NAME])
    );
    assert_eq!(journal_operation_count(repository.path(), "bypass"), 1);
    assert_eq!(
        board["bypass_audit"]["entries"].as_array().map(Vec::len),
        Some(1)
    );
}

#[test]
fn unappendable_decoded_marker_stays_visible_as_a_timed_alert() {
    let repository = initialized_repository();
    let reservation = claim(repository.path(), "file:src/lib.rs", FIRST_RUN);
    assert!(reservation.status.success());
    let marker_path = repository.path().join(".git").join(PENDING_BYPASS_NAME);
    let bypassed_merge = "x".repeat(4 * 1_024 * 1_024);
    fs::write(
        &marker_path,
        serde_json::to_vec(&serde_json::json!({
            "cause": {
                "kind": "environment_override",
                "bypassed_merge": bypassed_merge,
            },
            "occurrence_time": {
                "status": "known",
                "at": "2026-08-24T12:00:00.000Z",
            },
        }))
        .expect("oversized marker should serialize"),
    )
    .expect("oversized marker should write");

    let board = board_data(repository.path());
    assert!(marker_path.exists());
    assert_eq!(
        board["recovered_bypasses_this_invocation"],
        serde_json::json!([])
    );
    assert_eq!(journal_operation_count(repository.path(), "bypass"), 0);
    let alert = board["alerts"]["entries"]
        .as_array()
        .and_then(|alerts| {
            alerts
                .iter()
                .find(|alert| alert["kind"] == "unrecorded_bypasses")
        })
        .expect("failed marker import should render an alert");
    assert_eq!(alert["count"], 1);
    assert_eq!(
        alert["occurrence_times"][0],
        serde_json::json!({"status": "known", "at": "2026-08-24T12:00:00.000Z"})
    );
}

#[test]
fn incursion_is_one_shared_incident_then_moves_to_answer_audit() {
    let repository = initialized_repository();
    git(
        repository.path(),
        &["add", "--force", ".claude/config/berth.toml"],
    );
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "configure berth"],
    );
    let worktrees = tempdir().expect("worktree directory should exist");
    let foreign_root = add_worktree(repository.path(), worktrees.path(), "foreign");
    let subject = claim(repository.path(), "file:owned.txt", FIRST_RUN);
    let subject_id = reservation_id(&subject);
    dirty_source(&foreign_root, "shared/entered.txt");
    let foreign = claim(&foreign_root, "tree:shared", SECOND_RUN);
    let foreign_id = reservation_id(&foreign);
    fs::create_dir_all(repository.path().join("shared")).expect("shared directory should exist");
    fs::write(repository.path().join("shared/entered.txt"), "incursion\n")
        .expect("incursion path should write");

    let first = run_berth_with_run(
        repository.path(),
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        FIRST_RUN,
    );
    assert_eq!(first.status.code(), Some(1));
    let repeated = run_berth_with_run(
        repository.path(),
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        FIRST_RUN,
    );
    assert_eq!(repeated.status.code(), Some(1));

    let from_straying = board_data(repository.path());
    let from_entered = board_data(&foreign_root);
    assert_eq!(
        from_straying["outstanding_incursions"],
        from_entered["outstanding_incursions"]
    );
    let incidents = from_straying["outstanding_incursions"]["entries"]
        .as_array()
        .expect("incursion section should be an array");
    assert_eq!(incidents.len(), 1);
    let incident = &incidents[0];
    assert_eq!(incident["straying_reservation_id"], subject_id);
    assert_eq!(
        incident["foreign_reservation_ids"],
        serde_json::json!([foreign_id])
    );
    assert_eq!(
        incident["entered_paths"],
        serde_json::json!(["shared/entered.txt"])
    );
    let incident_id = incident["incident_id"]
        .as_str()
        .expect("incident should carry an id")
        .to_owned();
    assert_eq!(
        incident["resolution"]["flag"],
        format!("resolve {subject_id} --incursion {incident_id}")
    );

    let resolved = run_berth_with_run(
        repository.path(),
        &[
            "resolve",
            &subject_id,
            "--incursion",
            &incident_id,
            "--json",
        ],
        FIRST_RUN,
    );
    assert!(resolved.status.success());
    let answered = board_data(repository.path());
    assert_eq!(
        answered["outstanding_incursions"]["entries"],
        serde_json::json!([])
    );
    assert_eq!(
        answered["recorded_incursion_answers"]["entries"][0]["incident_id"],
        incident_id
    );
}

#[test]
fn drift_widen_under_existing_answers_adds_no_overlap_answer_or_ordering() {
    let repository = initialized_repository();
    git(repository.path(), &["add", "--force", CONFIGURATION_PATH]);
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "configure berth",
        ],
    );
    let (_second_directory, second_root) = foreign_worktree(&repository, "second");
    dirty_source(repository.path(), "shared/approved.txt");
    let holder = claim(repository.path(), "tree:shared", FIRST_RUN);
    let holder_id = reservation_id(&holder);
    let subject = answered_claim(
        &second_root,
        "file:shared/approved.txt",
        SECOND_RUN,
        "--override",
        &holder_id,
        "the approved file can overlap",
    );
    let subject_id = reservation_id(&subject);
    dirty_source(&second_root, "shared/approved.txt");
    fs::write(second_root.join("outside.txt"), "new scope\n").expect("new scope should write");
    let widened = run_berth_with_run(
        &second_root,
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        SECOND_RUN,
    );
    assert!(widened.status.success());

    let data = board_data(repository.path());
    let answers = data["live_overlap_answers"]["entries"]
        .as_array()
        .expect("live overlap answers should be an array");
    assert_eq!(
        answers.len(),
        1,
        "only the override should be listed as an overlap answer: {answers:?}"
    );
    let answer = &answers[0];
    assert_eq!(answer["answer"], "override");
    assert_eq!(answer["reservation_id"], subject_id);
    assert_eq!(answer["blocker"], holder_id);
    assert_eq!(data["released_overlap_answer_count"], 0);
    assert_eq!(
        data["settled_ordering_constraints"]["entries"],
        serde_json::json!([])
    );
    assert_eq!(data["waiting"]["entries"], serde_json::json!([]));
    let widen_event = journal_events(repository.path(), "widen")
        .into_iter()
        .find(|event| event["reservation_id"] == subject_id)
        .expect("drift widen should be journalled");
    assert_eq!(
        widen_event["authorization"]["kind"],
        "existing_answers_cover_every_overlap"
    );
}

#[test]
fn transaction_only_post_commit_actor_never_becomes_a_holder_or_orphan() {
    // A markerless post-commit actor is transaction-only and has no public CLI identity.
    let repository = initialized_repository();
    // Both reservations belong to the worktree's one run. The synthetic incursion below names
    // the second as foreign, and the board renders reservation ids without asking whose run
    // they are, so a second run here would only be a way to obtain a second reservation.
    let subject_id = reservation_id(&claim(repository.path(), "file:subject.rs", FIRST_RUN));
    let foreign_id = reservation_id(&claim(repository.path(), "file:foreign.rs", FIRST_RUN));
    let transaction_worktree = uuid::Uuid::now_v7().to_string();
    let transaction_run = uuid::Uuid::now_v7().to_string();
    append_journal_operation_with_actor(
        repository.path(),
        &serde_json::json!({
            "op": "incursion",
            "incident_id": uuid::Uuid::now_v7().to_string(),
            "reservation_id": subject_id,
            "foreign_reservation_ids": [foreign_id],
            "paths": ["foreign.rs"],
        }),
        ActorFixture::TransactionOnly {
            worktree_id: transaction_worktree.clone(),
            run_id:      transaction_run.clone(),
        },
    );
    append_journal_operation_with_actor(
        repository.path(),
        &serde_json::json!({
            "op": "widen",
            "reservation_id": subject_id,
            "added_scopes": [{"path": "added.rs", "kind": "file"}],
            "cause": {"kind": "drift"},
            "authorization": {"kind": "no_conflict"},
            "edit_blocking_status": "blocking",
        }),
        ActorFixture::TransactionOnly {
            worktree_id: transaction_worktree.clone(),
            run_id:      transaction_run.clone(),
        },
    );

    let data = board_data(repository.path());
    assert!(!data.to_string().contains(&transaction_worktree));
    assert!(!data.to_string().contains(&transaction_run));
    assert!(data["alerts"]["entries"].as_array().is_some_and(|alerts| {
        alerts
            .iter()
            .all(|alert| alert["kind"] != "orphaned_outstanding")
    }));
    let subject_row = data["unconstrained_reservations"]["entries"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["reservation_id"] == subject_id))
        .expect("the widened subject should keep its row");
    assert!(subject_row["scopes"].as_array().is_some_and(|scopes| {
        scopes.contains(&serde_json::json!({"path": "added.rs", "kind": "file"}))
    }));
    assert_eq!(
        data["live_overlap_answers"]["entries"],
        serde_json::json!([])
    );
}

#[test]
fn incursion_only_post_commit_runs_add_no_invented_widening_row() {
    // Replay records incidents but no refused-or-unneeded widening outcome, so the answer rows
    // before and after these two incident reports must be identical. The subject has an empty
    // scoped extent, so the incidents resolve while its siblings protect their own dirt.
    let repository = initialized_repository();
    // Three reservations, one run: the subject is the answer rows the board renders, and the
    // incursions below name reservation ids rather than runs.
    let subject_id = reservation_id(&claim(repository.path(), "file:subject.rs", FIRST_RUN));
    let first_foreign = reservation_id(&claim(
        repository.path(),
        "file:first-foreign.rs",
        FIRST_RUN,
    ));
    let second_foreign = reservation_id(&claim(
        repository.path(),
        "file:second-foreign.rs",
        FIRST_RUN,
    ));
    dirty_source(repository.path(), "first-foreign.rs");
    dirty_source(repository.path(), "second-foreign.rs");
    let before = board_data(repository.path())["live_overlap_answers"]["entries"].clone();
    for (foreign_id, path) in [
        (&first_foreign, "first-foreign.rs"),
        (&second_foreign, "second-foreign.rs"),
    ] {
        append_journal_operation_with_actor(
            repository.path(),
            &serde_json::json!({
                "op": "incursion",
                "incident_id": uuid::Uuid::now_v7().to_string(),
                "reservation_id": subject_id,
                "foreign_reservation_ids": [foreign_id],
                "paths": [path],
            }),
            ActorFixture::TransactionOnly {
                worktree_id: uuid::Uuid::now_v7().to_string(),
                run_id:      uuid::Uuid::now_v7().to_string(),
            },
        );
    }
    let data = board_data(repository.path());
    assert_eq!(
        data["outstanding_incursions"]["entries"]
            .as_array()
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(data["live_overlap_answers"]["entries"], before);
    assert!(!data.to_string().contains("ambiguous"));
}

#[test]
fn board_git_cost_separates_each_scaling_dimension() {
    let repository = initialized_repository();
    git(
        repository.path(),
        &["add", "--force", ".claude/config/berth.toml"],
    );
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "configure berth"],
    );
    let worktrees = tempdir().expect("worktree directory should exist");
    let predecessor_root = add_worktree(repository.path(), worktrees.path(), "predecessor");
    let successor_root = add_worktree(repository.path(), worktrees.path(), "successor");
    dirty_source(&predecessor_root, "src/lib.rs");
    let predecessor = claim(&predecessor_root, "file:src/lib.rs", FIRST_RUN);
    let predecessor_id = reservation_id(&predecessor);
    let successor = defer_claim(
        &successor_root,
        "file:src/lib.rs",
        SECOND_RUN,
        &predecessor_id,
    );
    let successor_id = reservation_id(&successor);
    assert!(
        run_berth(
            repository.path(),
            &[
                "sequence",
                &predecessor_id,
                &successor_id,
                "--why",
                "predecessor first",
                "--json",
            ],
        )
        .status
        .success()
    );
    fs::write(
        predecessor_root.join("src/lib.rs"),
        "pub fn predecessor() {}\n",
    )
    .expect("predecessor source should write");
    git(&predecessor_root, &["add", "src/lib.rs"]);
    git(
        &predecessor_root,
        &["commit", "--quiet", "-m", "predecessor work"],
    );
    assert_reservation_open(&run_berth(
        &predecessor_root,
        &["release", &predecessor_id, "--json"],
    ));

    let traced = run_board_with_git_trace(repository.path());
    assert!(traced.output.status.success());
    let board = json_output(&traced.output);
    let cost = &board["payload"]["data"]["git_cost"];
    assert_eq!(cost["worktree_list_calls"], 1);
    assert_eq!(cost["reservation_evidence_revalidations"], 1);
    assert_eq!(cost["protected_predecessor_ancestry_queries"], 1);
    assert_eq!(cost["trunk_resolution_calls"], 1);
    assert_eq!(cost["worktree_ahead_behind_computations"], 1);
    assert_eq!(cost["orphan_recovery_evidence_queries"], 0);

    let trace = fs::read_to_string(traced.trace_path).expect("git trace should read");
    assert_eq!(
        trace
            .lines()
            .filter(|line| *line == "cat-file --batch-check=%(objectname) %(objecttype)")
            .count(),
        0
    );
    assert_eq!(
        trace
            .lines()
            .filter(|line| line.starts_with("worktree list"))
            .count(),
        0
    );
    assert_batched_evidence_and_retention_queries(&trace);
    assert_eq!(
        trace
            .lines()
            .filter(|line| *line == "rev-list --ignore-missing --parents --stdin")
            .count(),
        0,
        "ordinary predecessor and ahead/behind ancestry is read in process"
    );
}

#[test]
fn historical_candidate_proof_retains_a_pending_merge_extent_without_a_rewrite_marker() {
    let fixture = historical_integration_fixture();
    let reservation = &fixture.reservation;
    let root = reservation.repository.path();
    let settled = run_board_with_git_trace(root);
    assert_historical_proof_retains_pending_extent(&fixture, &settled);
    assert_eq!(historical_candidate_queries(&settled), 1);
    assert_eq!(
        historical_candidate_certifications(&settled, &fixture.witness),
        1
    );
    assert_eq!(
        scoped_patch_comparison_attempts(
            &settled,
            &reservation.phase_start_head,
            &reservation.target
        ),
        0
    );
}

#[test]
fn discovered_historical_witness_survives_reserved_dirt_and_restart() {
    let fixture = historical_integration_fixture();
    let reservation = &fixture.reservation;
    let root = reservation.repository.path();
    dirty_source(&fixture.holder_root, "src/lib.rs");
    let dirty = run_board_with_git_trace(root);
    assert!(
        dirty.output.status.success(),
        "{}",
        json_output(&dirty.output)
    );
    let board = json_output(&dirty.output);
    let snapshot =
        board_reservation_snapshot(&board["payload"]["data"], &reservation.reservation_id);
    assert_eq!(snapshot["lifecycle"]["stage"], "outstanding");
    assert_eq!(
        snapshot["integration_evidence"]["status"],
        serde_json::json!({"status": "not_integrated"})
    );
    assert_eq!(historical_candidate_queries(&dirty), 1);
    assert_eq!(journal_operation_count(root, "release"), 0);
    assert_eq!(
        git_stdout(&fixture.holder_root, &["diff", "--name-only"]),
        "src/lib.rs"
    );

    git(
        &fixture.holder_root,
        &["restore", "--worktree", "--", "src/lib.rs"],
    );
    invalidate_projection(root);
    let restarted = run_board_with_git_trace(root);
    assert_historical_proof_retains_pending_extent(&fixture, &restarted);
    assert_eq!(historical_candidate_queries(&restarted), 0);
    assert_eq!(
        historical_candidate_certifications(&restarted, &fixture.witness),
        0
    );
    assert_eq!(
        reservation_verdicts(root, &reservation.reservation_id).len(),
        1
    );
}

#[test]
fn explicit_release_retains_reserved_dirt_despite_a_discovered_historical_witness() {
    let fixture = historical_integration_fixture();
    let reservation = &fixture.reservation;
    let root = reservation.repository.path();
    dirty_source(&fixture.holder_root, "src/lib.rs");
    let dirty = run_board_with_git_trace(root);
    assert!(
        dirty.output.status.success(),
        "{}",
        json_output(&dirty.output)
    );
    let board = json_output(&dirty.output);
    let snapshot =
        board_reservation_snapshot(&board["payload"]["data"], &reservation.reservation_id);
    assert_eq!(snapshot["lifecycle"]["stage"], "outstanding");
    assert_eq!(
        snapshot["integration_evidence"]["status"],
        serde_json::json!({"status": "not_integrated"})
    );
    assert_eq!(historical_candidate_queries(&dirty), 1);
    assert_eq!(journal_operation_count(root, "release"), 0);

    let release = run_berth_with_run(
        &fixture.holder_root,
        &["release", &reservation.reservation_id, "--json"],
        FIRST_RUN,
    );
    assert_reservation_open(&release);
    assert_eq!(json_output(&release)["status"], "outstanding");
    assert_eq!(
        json_output(&release)["payload"]["data"]["pending_paths"],
        serde_json::json!(["src/lib.rs"])
    );
    assert_eq!(
        git_stdout(&fixture.holder_root, &["diff", "--name-only"]),
        "src/lib.rs"
    );
    invalidate_projection(root);
    let restarted = run_board_with_git_trace(root);
    assert!(
        restarted.output.status.success(),
        "{}",
        json_output(&restarted.output)
    );
    let board = json_output(&restarted.output);
    let snapshot =
        board_reservation_snapshot(&board["payload"]["data"], &reservation.reservation_id);
    assert_eq!(snapshot["lifecycle"]["stage"], "outstanding");
    assert_eq!(
        snapshot["integration_evidence"]["status"],
        serde_json::json!({"status": "not_integrated"})
    );
    assert_eq!(historical_candidate_queries(&restarted), 0);
    assert_eq!(journal_operation_count(root, "release"), 0);
}

fn released_tip_on_advanced_trunk() -> RewrittenReservationFixture {
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Different, ReservationCompletion::Released);
    git(
        fixture.repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "-s",
            "ours",
            "--no-edit",
            &fixture.protected_tip,
        ],
    );
    fixture
}

#[test]
fn released_tip_on_advanced_trunk_appends_nothing() {
    let fixture = released_tip_on_advanced_trunk();
    let root = fixture.repository.path();
    let journal = root.join(JOURNAL_PATH);
    let before = fs::read(&journal).expect("journal should read");
    let board = board_data(root);
    let snapshot = board_reservation_snapshot(&board, &fixture.reservation_id);
    assert_eq!(snapshot["lifecycle"]["stage"], "released");
    assert_eq!(
        snapshot["integration_evidence"]["status"]["proof"],
        "protected_tip_ancestor"
    );
    let after = fs::read(&journal).expect("journal should read");
    assert_eq!(after.len(), before.len());
    assert_eq!(after, before);
}

#[test]
fn released_tip_rewrite_uses_the_stored_proving_trunk() {
    let fixture = released_tip_on_advanced_trunk();
    let root = fixture.repository.path();
    let before = journal_operation_count(root, "evidence_revalidated");
    board_data(root);

    // Replace the merge with another descendant of the stored proof.
    git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--amend",
            "-m",
            "replacement merge",
        ],
    );
    let board = board_data(root);
    let snapshot = board_reservation_snapshot(&board, &fixture.reservation_id);
    assert_eq!(
        snapshot["integration_evidence"]["status"]["proof"],
        "protected_tip_ancestor"
    );
    assert_eq!(
        journal_operation_count(root, "evidence_revalidated"),
        before
    );

    // Remove the stored proof as well. The original target contains different work.
    git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "update-ref",
            "HEAD",
            &fixture.target,
        ],
    );
    let rewritten = board_data(root);
    let snapshot = board_reservation_snapshot(&rewritten, &fixture.reservation_id);
    assert_eq!(
        snapshot["integration_evidence"]["status"]["status"],
        "trunk_rewritten"
    );
    assert_eq!(
        journal_operation_count(root, "evidence_revalidated"),
        before + 1
    );
}

#[test]
fn explicit_release_preserves_historical_evidence_for_an_integrated_disposition() {
    let mut fixture =
        rewritten_reservation_fixture(TargetRewrite::Equivalent, ReservationCompletion::Released);
    let witness = fixture.target.clone();
    let root = fixture.repository.path();
    commit_historical_source(
        root,
        "pub fn later_trunk_revision() {}\n",
        "later protected-hunk rewrite",
    );
    fixture.target = git_stdout(root, &["rev-parse", "HEAD"]);
    let discovered = run_board_with_git_trace(root);
    assert!(discovered.output.status.success());
    let board = json_output(&discovered.output);
    let snapshot = board_reservation_snapshot(&board["payload"]["data"], &fixture.reservation_id);
    assert_eq!(snapshot["lifecycle"]["stage"], "released");
    assert_eq!(
        snapshot["lifecycle"]["disposition"],
        serde_json::json!({"kind": "integrated"})
    );
    let mut expected_evidence = serde_json::json!({
        "status": "integrated", "trunk_oid": fixture.target,
        "proof": "scoped_patch_equivalent",
        "witness": {"kind": "historical", "commit": witness},
    });
    assert_eq!(
        snapshot["integration_evidence"]["status"],
        expected_evidence
    );
    assert_eq!(historical_candidate_queries(&discovered), 1);

    let release = run_berth(root, &["release", &fixture.reservation_id, "--json"]);
    assert!(release.status.success(), "{}", json_output(&release));
    let released = json_output(&release);
    assert_eq!(released["payload"]["data"]["status"], "already_settled");
    assert_eq!(
        released["payload"]["data"]["disposition"],
        serde_json::json!({"kind": "integrated"})
    );
    expected_evidence["proof"] = serde_json::json!("rewritten_witness_ancestor");
    assert_eq!(released["payload"]["data"]["evidence"], expected_evidence);
    let evidence = journal_events(root, "evidence_revalidated")
        .into_iter()
        .filter(|event| event["reservation_id"] == fixture.reservation_id)
        .collect::<Vec<_>>();
    assert!(
        evidence
            .iter()
            .all(|event| event["status"]["status"] != "trunk_rewritten")
    );
    assert_eq!(
        evidence.last().expect("release should journal evidence")["status"],
        expected_evidence
    );

    // Remove the witness from trunk ancestry and replace the protected work entirely.
    git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "reset",
            "--hard",
            &fixture.phase_start_head,
        ],
    );
    commit_historical_source(root, "pub fn unrelated() {}\n", "genuinely rewritten trunk");
    invalidate_projection(root);
    let rewritten = board_data(root);
    assert_eq!(
        board_reservation_snapshot(&rewritten, &fixture.reservation_id)["integration_evidence"]["status"]
            ["status"],
        "trunk_rewritten"
    );
    let release = run_berth(root, &["release", &fixture.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(2), "{}", json_output(&release));
    let released = json_output(&release);
    assert_eq!(released["payload"]["data"]["status"], "already_settled");
    assert_eq!(
        released["payload"]["data"]["evidence"]["status"],
        "trunk_rewritten"
    );
    assert_eq!(
        released["payload"]["data"]["disposition"],
        serde_json::json!({"kind": "integrated"})
    );
    assert_eq!(journal_operation_count(root, "release"), 1);
}

#[test]
fn unavailable_historical_discovery_does_not_cache_a_negative_fallback() {
    let fixture = historical_integration_fixture();
    let reservation = &fixture.reservation;
    let root = reservation.repository.path();
    // Only nomination fails: the ordinary current-trunk comparison must still run.
    let wrapper = TRACING_GIT_WRAPPER.replace(
        "exec \"$CARGO_BERTH_TEST_REAL_GIT\" \"$@\"",
        r#"if [ "$2" = "rev-list" ] && [ "$3" = "--cherry-mark" ]; then
    for argument in "$@"; do
        if [ "$argument" = "--right-only" ]; then exit 2; fi
    done
fi
exec "$CARGO_BERTH_TEST_REAL_GIT" "$@""#,
    );
    assert_ne!(wrapper, TRACING_GIT_WRAPPER);
    let unavailable = run_board_with_git_wrapper(root, &wrapper);
    assert!(
        unavailable.output.status.success(),
        "{}",
        json_output(&unavailable.output)
    );
    assert_eq!(
        historical_candidate_queries(&unavailable),
        1,
        "{}",
        json_output(&unavailable.output)
    );
    assert_eq!(
        scoped_patch_comparison_attempts(
            &unavailable,
            &reservation.phase_start_head,
            &reservation.target
        ),
        1
    );
    let board = json_output(&unavailable.output);
    let snapshot =
        board_reservation_snapshot(&board["payload"]["data"], &reservation.reservation_id);
    assert_eq!(snapshot["lifecycle"]["stage"], "outstanding");
    assert_ne!(
        snapshot["integration_evidence"]["status"]["status"],
        "integrated"
    );
    assert_eq!(
        reservation_verdicts(root, &reservation.reservation_id),
        [] as [serde_json::Value; 0]
    );

    invalidate_projection(root);
    let restarted = run_board_with_git_trace(root);
    assert_historical_proof_retains_pending_extent(&fixture, &restarted);
    assert_eq!(historical_candidate_queries(&restarted), 1);
    assert_eq!(
        historical_candidate_certifications(&restarted, &fixture.witness),
        1
    );
}

/// An unobserved cherry-pick followed by a protected-hunk rewrite on actual trunk.
struct HistoricalIntegrationFixture {
    reservation: RewrittenReservationFixture,
    holder_root: PathBuf,
    witness:     String,
    worktrees:   TempDir,
}

/// Keep the holder at its checkpoint so later trunk work is not mistaken for holder work.
fn historical_integration_fixture() -> HistoricalIntegrationFixture {
    let worktrees = tempdir().expect("holder parent should exist");
    let repository =
        edges_templates::HISTORICAL_PROOF.instantiate_with_external_worktrees(worktrees.path());
    let holder_root = fs::canonicalize(worktrees.path().join("historical-holder"))
        .expect("holder should resolve");
    let state: serde_json::Value = serde_json::from_slice(
        &fs::read(repository.path().join(".git/historical-proof.json"))
            .expect("historical proof should read"),
    )
    .expect("historical proof should decode");
    let reservation_id = state["reservation_id"]
        .as_str()
        .expect("reservation id")
        .to_owned();
    let phase_start_head = state["phase_start_head"]
        .as_str()
        .expect("phase start")
        .to_owned();
    let protected_tip = state["protected_tip"]
        .as_str()
        .expect("protected tip")
        .to_owned();
    let witness = state["witness"].as_str().expect("witness").to_owned();
    let target = state["target"].as_str().expect("target").to_owned();
    HistoricalIntegrationFixture {
        reservation: RewrittenReservationFixture {
            repository,
            reservation_id,
            phase_start_head,
            protected_tip,
            target,
        },
        holder_root,
        witness,
        worktrees,
    }
}

/// Commit one protected-hunk revision without invoking the managed gate.
fn commit_historical_source(root: &Path, content: &str, message: &str) {
    fs::write(root.join("src/lib.rs"), content).expect("protected source should write");
    git(root, &["add", "src/lib.rs"]);
    git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            message,
        ],
    );
}

/// Evaluation names actual trunk while its certified witness names the older candidate.
fn historical_evidence(fixture: &HistoricalIntegrationFixture) -> serde_json::Value {
    serde_json::json!({
        "status": "integrated", "trunk_oid": fixture.reservation.target,
        "proof": "scoped_patch_equivalent",
        "witness": {"kind": "historical", "commit": fixture.witness},
    })
}

/// Historical certification survives while current pending paths prevent settlement.
fn assert_historical_proof_retains_pending_extent(
    fixture: &HistoricalIntegrationFixture,
    traced: &TracedBoard,
) {
    assert!(
        traced.output.status.success(),
        "{}",
        json_output(&traced.output)
    );
    let board = json_output(&traced.output);
    let reservation = &fixture.reservation;
    let snapshot =
        board_reservation_snapshot(&board["payload"]["data"], &reservation.reservation_id);
    assert_eq!(snapshot["lifecycle"]["stage"], "outstanding", "{board}");
    assert_eq!(snapshot["merge_extent"]["status"], "protected");
    assert_eq!(
        snapshot["merge_extent"]["scopes"],
        serde_json::json!([{"kind": "file", "path": "src/lib.rs"}])
    );
    assert_eq!(
        snapshot["integration_evidence"]["status"],
        serde_json::json!({"status": "not_integrated"})
    );
    assert!(
        board["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .expect("alerts should exist")
            .iter()
            .all(|alert| alert["reservation_id"] != reservation.reservation_id)
    );
    let verdicts = reservation_verdicts(reservation.repository.path(), &reservation.reservation_id);
    let verdict = verdicts
        .last()
        .expect("historical proof should be journaled");
    assert_eq!(verdict["target"], reservation.target);
    assert_eq!(verdict["witness"], historical_evidence(fixture)["witness"]);
    assert_eq!(verdict["evaluator_version"], "historical_candidate");
    assert_eq!(
        journal_operation_count_for_reservation(
            reservation.repository.path(),
            "release",
            &reservation.reservation_id
        ),
        0
    );
}

/// Count the whole-phase replay at the nominated destination.
fn historical_candidate_certifications(traced: &TracedBoard, witness: &str) -> usize {
    fs::read_to_string(&traced.trace_path)
        .expect("Git trace should read")
        .lines()
        .filter(|line| {
            line.starts_with("merge-tree ")
                && line.split_whitespace().any(|argument| argument == witness)
        })
        .count()
}

/// Count only the trunk-side cherry-mark nomination query, separately from certification.
fn historical_candidate_queries(traced: &TracedBoard) -> usize {
    fs::read_to_string(&traced.trace_path)
        .expect("Git trace should read")
        .lines()
        .filter(|line| {
            line.starts_with("rev-list --cherry-mark --left-right ")
                && line
                    .split_whitespace()
                    .any(|argument| argument == "--right-only")
        })
        .count()
}

/// Read the durable comparison history for one reservation.
fn reservation_verdicts(root: &Path, reservation_id: &str) -> Vec<serde_json::Value> {
    journal_events(root, "scoped_patch_equivalence_checked")
        .into_iter()
        .filter(|event| event["reservation_id"] == reservation_id)
        .collect()
}

#[test]
fn retained_historical_witness_survives_dirty_settlement_and_process_restart() {
    let (fixture, evaluated_trunk) = retained_historical_witness_fixture();
    let root = fixture.repository.path();
    let witness = &fixture.target;
    let historical_witness = serde_json::json!({"kind": "historical", "commit": witness});
    let expected_evidence = serde_json::json!({
        "status": "integrated",
        "trunk_oid": evaluated_trunk,
        "proof": "scoped_patch_equivalent",
        "witness": historical_witness,
    });
    dirty_source(root, "src/lib.rs");
    invalidate_projection(root);

    let dirty = run_board_with_git_trace(root);
    assert!(dirty.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(&dirty, &fixture.phase_start_head, &evaluated_trunk),
        0
    );
    let dirty_board = json_output(&dirty.output);
    let outstanding =
        board_reservation_snapshot(&dirty_board["payload"]["data"], &fixture.reservation_id);
    assert_eq!(outstanding["lifecycle"]["stage"], "outstanding");
    assert_eq!(
        outstanding["integration_evidence"]["status"],
        serde_json::json!({"status": "not_integrated"})
    );
    assert_eq!(journal_operation_count(root, "release"), 0);
    assert_eq!(git_stdout(root, &["diff", "--name-only"]), "src/lib.rs");

    git(root, &["restore", "--worktree", "--", "src/lib.rs"]);
    invalidate_projection(root);
    let settled = run_board_with_git_trace(root);
    assert!(settled.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(&settled, &fixture.phase_start_head, &evaluated_trunk),
        0
    );
    let settled_board = json_output(&settled.output);
    let released =
        board_reservation_snapshot(&settled_board["payload"]["data"], &fixture.reservation_id);
    assert_eq!(released["lifecycle"]["stage"], "released");
    assert_eq!(
        released["lifecycle"]["disposition"],
        serde_json::json!({"kind": "rewritten_integration", "evidence": witness})
    );
    assert_eq!(
        released["integration_evidence"]["status"],
        expected_evidence
    );
    assert_historical_witness_settlement_journal(&fixture, &expected_evidence, witness);

    let restarted = run_board_with_git_trace(root);
    assert!(restarted.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(&restarted, &fixture.phase_start_head, &evaluated_trunk),
        0
    );
    let restarted_board = json_output(&restarted.output);
    let revalidated =
        board_reservation_snapshot(&restarted_board["payload"]["data"], &fixture.reservation_id);
    assert_eq!(revalidated["lifecycle"], released["lifecycle"]);
    assert_eq!(
        revalidated["integration_evidence"]["status"],
        serde_json::json!({
            "status": "integrated",
            "trunk_oid": evaluated_trunk,
            "proof": "rewritten_witness_ancestor",
            "witness": historical_witness,
        })
    );
    assert_eq!(journal_operation_count(root, "release"), 1);
    assert_eq!(
        journal_operation_count(root, "scoped_patch_equivalence_checked"),
        1
    );
    assert_eq!(
        journal_operation_count(root, "scoped_patch_comparison_attempted"),
        0
    );
}

/// Seed a historical verdict over older materialized evidence without running reconciliation.
fn retained_historical_witness_fixture() -> (RewrittenReservationFixture, String) {
    let fixture = rewritten_reservation_fixture(
        TargetRewrite::Equivalent,
        ReservationCompletion::Outstanding,
    );
    let root = fixture.repository.path();
    let evaluated_trunk = commit_unprotected_target(root);
    assert_ne!(evaluated_trunk, fixture.target);
    assert_eq!(
        git_stdout(root, &["rev-parse", &format!("{evaluated_trunk}^")]),
        fixture.target
    );
    append_journal_operation(
        root,
        &serde_json::json!({
            "op": "scoped_patch_equivalence_checked",
            "reservation_id": fixture.reservation_id,
            "subject": 1,
            "target": evaluated_trunk,
            "verdict": "integrated",
            "witness": {"kind": "historical", "commit": fixture.target},
        }),
    );
    assert!(
        journal_events(root, "evidence_revalidated")
            .iter()
            .all(|event| event["status"]["trunk_oid"] != evaluated_trunk),
        "the retained verdict must supply the evidence on the first restart"
    );
    (fixture, evaluated_trunk)
}

/// Delayed settlement pairs the evaluated trunk evidence with the historical release witness.
fn assert_historical_witness_settlement_journal(
    fixture: &RewrittenReservationFixture,
    expected_evidence: &serde_json::Value,
    witness: &str,
) {
    let events = read_journal(fixture.repository.path());
    let release_index = events
        .iter()
        .position(|event| {
            event["op"] == "release" && event["reservation_id"] == fixture.reservation_id
        })
        .expect("clean reconciliation should release the reservation");
    assert_eq!(
        events[release_index]["disposition"],
        serde_json::json!({"kind": "rewritten_integration", "evidence": witness})
    );
    let evidence = &events[release_index
        .checked_sub(1)
        .expect("release must follow evidence")];
    assert_eq!(evidence["op"], "evidence_revalidated");
    assert_eq!(evidence["reservation_id"], fixture.reservation_id);
    assert_eq!(evidence["status"], *expected_evidence);
}

#[test]
fn retained_scoped_patch_verdicts_reuse_both_results_after_process_restart() {
    let positive =
        rewritten_reservation_fixture(TargetRewrite::Equivalent, ReservationCompletion::Released);
    assert_retained_positive_verdict(&positive);
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Different, ReservationCompletion::Released);
    assert_retained_negative_verdict(&fixture);
    assert_legacy_negative_is_replaced_once();
}

#[test]
fn old_position_refusal_retries_once_after_restart() {
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Different, ReservationCompletion::Released);
    let root = fixture.repository.path();
    append_journal_operation(
        root,
        &serde_json::json!({
            "op": "scoped_patch_equivalence_checked",
            "reservation_id": fixture.reservation_id,
            "subject": 1,
            "target": fixture.target,
            "verdict": "trunk_rewritten",
            "evaluator_version": "historical_candidate",
        }),
    );
    for expected in [1, 0] {
        let pass = run_board_with_git_trace(root);
        assert!(
            pass.output.status.success(),
            "{}",
            json_output(&pass.output)
        );
        assert_eq!(
            scoped_patch_comparison_attempts(&pass, &fixture.phase_start_head, &fixture.target),
            expected
        );
        let verdicts = reservation_verdicts(root, &fixture.reservation_id);
        assert_eq!(verdicts.len(), 2);
        assert_eq!(verdicts[1]["verdict"], "trunk_rewritten");
        assert_eq!(verdicts[1]["position_rules"], "shared_history");
        invalidate_projection(root);
    }
}

#[test]
fn old_position_refusal_releases_outstanding_reservation_after_retry() {
    let fixture = rewritten_reservation_fixture(
        TargetRewrite::Equivalent,
        ReservationCompletion::Outstanding,
    );
    let root = fixture.repository.path();
    let id = &fixture.reservation_id;
    assert_eq!(reservation_verdicts(root, id), [] as [serde_json::Value; 0]);
    assert_eq!(
        journal_operation_count_for_reservation(root, "release", id),
        0
    );
    append_journal_operation(
        root,
        &serde_json::json!({
            "op": "scoped_patch_equivalence_checked",
            "reservation_id": id,
            "subject": 1,
            "target": fixture.target,
            "verdict": "trunk_rewritten",
            "evaluator_version": "historical_candidate",
        }),
    );
    for expected in [1, 0] {
        invalidate_projection(root);
        let pass = run_board_with_git_trace(root);
        assert!(
            pass.output.status.success(),
            "{}",
            json_output(&pass.output)
        );
        assert_eq!(
            scoped_patch_comparison_attempts(&pass, &fixture.phase_start_head, &fixture.target),
            expected
        );
        let verdicts = reservation_verdicts(root, id);
        assert_eq!(verdicts.len(), 2);
        assert_eq!(verdicts[0]["verdict"], "trunk_rewritten");
        assert!(verdicts[0].get("position_rules").is_none());
        assert_eq!(verdicts[1]["target"], fixture.target);
        assert_eq!(verdicts[1]["verdict"], "integrated");
        assert_eq!(verdicts[1]["position_rules"], "shared_history");
        assert_eq!(
            journal_operation_count_for_reservation(root, "release", id),
            1
        );
    }
}

/// An absent evaluator version retries once, then the replacement survives process restarts.
fn assert_legacy_negative_is_replaced_once() {
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Different, ReservationCompletion::Released);
    let root = fixture.repository.path();
    append_journal_operation(
        root,
        &serde_json::json!({
            "op": "scoped_patch_equivalence_checked",
            "reservation_id": fixture.reservation_id,
            "subject": 1,
            "target": fixture.target,
            "verdict": "trunk_rewritten",
        }),
    );
    let first = run_board_with_git_trace(root);
    assert!(
        first.output.status.success(),
        "{}",
        json_output(&first.output)
    );
    assert_eq!(
        scoped_patch_comparison_attempts(&first, &fixture.phase_start_head, &fixture.target),
        1
    );
    assert_eq!(historical_candidate_queries(&first), 1);
    let verdicts = reservation_verdicts(root, &fixture.reservation_id);
    assert_eq!(verdicts.len(), 2);
    assert!(verdicts[0].get("evaluator_version").is_none());
    assert_eq!(verdicts[1]["verdict"], "trunk_rewritten");
    assert_eq!(verdicts[1]["evaluator_version"], "historical_candidate");
    for _ in 0..2 {
        invalidate_projection(root);
        let restarted = run_board_with_git_trace(root);
        assert!(restarted.output.status.success());
        assert_eq!(historical_candidate_queries(&restarted), 0);
        assert_eq!(
            scoped_patch_comparison_attempts(
                &restarted,
                &fixture.phase_start_head,
                &fixture.target
            ),
            0
        );
        assert_eq!(
            reservation_verdicts(root, &fixture.reservation_id),
            verdicts
        );
    }
}

fn assert_retained_positive_verdict(positive: &RewrittenReservationFixture) {
    let first_positive = run_board_with_git_trace(positive.repository.path());
    assert!(first_positive.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(
            &first_positive,
            &positive.phase_start_head,
            &positive.target,
        ),
        1
    );
    let positive_board = json_output(&first_positive.output);
    let positive_status = &board_reservation_snapshot(
        &positive_board["payload"]["data"],
        &positive.reservation_id,
    )["integration_evidence"]["status"];
    assert_eq!(positive_status["status"], "integrated");
    assert_eq!(positive_status["proof"], "scoped_patch_equivalent");
    assert_eq!(
        journal_operation_count(
            positive.repository.path(),
            "scoped_patch_equivalence_checked"
        ),
        1
    );

    for _ in 0..2 {
        let restarted_positive = run_board_with_git_trace(positive.repository.path());
        assert!(restarted_positive.output.status.success());
        assert_eq!(
            scoped_patch_comparison_attempts(
                &restarted_positive,
                &positive.phase_start_head,
                &positive.target,
            ),
            0
        );
    }

    git(
        positive.repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "second target",
        ],
    );
    let later_target = git_stdout(positive.repository.path(), &["rev-parse", "HEAD"]);
    let moved_positive = run_board_with_git_trace(positive.repository.path());
    assert!(moved_positive.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(
            &moved_positive,
            &positive.phase_start_head,
            &later_target,
        ),
        1
    );
    assert_eq!(
        journal_operation_count(
            positive.repository.path(),
            "scoped_patch_equivalence_checked"
        ),
        2
    );
}

fn assert_retained_negative_verdict(negative: &RewrittenReservationFixture) {
    let before = journal_record_count(negative.repository.path());
    let first_negative = run_board_with_git_trace(negative.repository.path());
    assert!(first_negative.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(
            &first_negative,
            &negative.phase_start_head,
            &negative.target,
        ),
        1
    );
    let negative_board = json_output(&first_negative.output);
    assert_eq!(
        board_reservation_snapshot(&negative_board["payload"]["data"], &negative.reservation_id,)["integration_evidence"]
            ["status"]["status"],
        "trunk_rewritten"
    );
    assert_eq!(
        journal_operation_count(
            negative.repository.path(),
            "scoped_patch_equivalence_checked"
        ),
        1
    );

    let appended_operations = read_journal(negative.repository.path())
        .into_iter()
        .skip(before)
        .map(|record| {
            record["op"]
                .as_str()
                .expect("operation should be named")
                .to_owned()
        })
        .collect::<Vec<_>>();
    let evidence_index = appended_operations
        .iter()
        .position(|operation| operation == "evidence_revalidated")
        .expect("changed evidence should be journaled");
    let scheduling_index = appended_operations
        .iter()
        .position(|operation| operation == "scoped_patch_equivalence_checked")
        .expect("scoped verdict should be journaled");
    assert!(evidence_index < scheduling_index);

    let restarted_negative = run_board_with_git_trace(negative.repository.path());
    assert!(restarted_negative.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(
            &restarted_negative,
            &negative.phase_start_head,
            &negative.target,
        ),
        0
    );

    git(
        negative.repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "second negative target",
        ],
    );
    let later_negative_target = git_stdout(negative.repository.path(), &["rev-parse", "HEAD"]);
    let moved_negative = run_board_with_git_trace(negative.repository.path());
    assert!(moved_negative.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(
            &moved_negative,
            &negative.phase_start_head,
            &later_negative_target,
        ),
        1
    );
    assert_eq!(
        journal_operation_count(
            negative.repository.path(),
            "scoped_patch_equivalence_checked"
        ),
        2
    );
    let restarted_moved_negative = run_board_with_git_trace(negative.repository.path());
    assert!(restarted_moved_negative.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(
            &restarted_moved_negative,
            &negative.phase_start_head,
            &later_negative_target,
        ),
        0
    );
}

#[test]
fn persistent_object_unknown_records_one_attempt_without_starving_other_subjects() {
    let fixture = persistent_unavailable_comparison_fixture();
    let first = run_board_with_git_trace(fixture.repository.path());
    assert!(first.output.status.success());
    assert_eq!(merge_base_ancestor_invocations(&first), 0);
    assert_eq!(
        board_reservation_snapshot(
            &json_output(&first.output)["payload"]["data"],
            &fixture.reservation_ids[0],
        )["integration_evidence"]["status"]["status"],
        "object_unknown"
    );
    let mut unavailable_comparisons =
        scoped_patch_comparison_attempts(&first, fixture.unavailable_phase_start, &fixture.target);

    for _ in &fixture.reservation_ids[1..] {
        let traced = run_board_with_git_trace(fixture.repository.path());
        assert!(traced.output.status.success());
        assert_eq!(merge_base_ancestor_invocations(&traced), 0);
        unavailable_comparisons += scoped_patch_comparison_attempts(
            &traced,
            fixture.unavailable_phase_start,
            &fixture.target,
        );
        assert_eq!(
            board_reservation_snapshot(
                &json_output(&traced.output)["payload"]["data"],
                &fixture.reservation_ids[0],
            )["integration_evidence"]["status"]["status"],
            "object_unknown"
        );
    }
    for _ in 0..2 {
        let traced = run_board_with_git_trace(fixture.repository.path());
        assert!(traced.output.status.success());
        assert_eq!(merge_base_ancestor_invocations(&traced), 0);
        unavailable_comparisons += scoped_patch_comparison_attempts(
            &traced,
            fixture.unavailable_phase_start,
            &fixture.target,
        );
        assert_eq!(
            board_reservation_snapshot(
                &json_output(&traced.output)["payload"]["data"],
                &fixture.reservation_ids[0],
            )["integration_evidence"]["status"]["status"],
            "object_unknown"
        );
    }
    assert!(unavailable_comparisons > 1);
    assert_eq!(
        journal_operation_count(
            fixture.repository.path(),
            "scoped_patch_comparison_attempted"
        ),
        1
    );
    assert_eq!(
        journal_operation_count(
            fixture.repository.path(),
            "scoped_patch_equivalence_checked"
        ),
        fixture.reservation_ids.len() - 1
    );
    assert_available_subjects_compared(&fixture);

    let board = board_data(fixture.repository.path());
    assert_integration_statuses(&board, &fixture.reservation_ids[..1], "object_unknown");
    assert_integration_statuses(&board, &fixture.reservation_ids[1..], "not_integrated");
}

#[test]
fn proof_subject_changes_force_rechecks_at_an_unchanged_target() {
    std::thread::scope(|workers| {
        for target_rewrite in [TargetRewrite::Equivalent, TargetRewrite::Different] {
            workers.spawn(move || {
                let fixture = rewritten_reservation_fixture(
                    target_rewrite,
                    ReservationCompletion::Outstanding,
                );
                // These mutations require an outstanding subject even after an equivalent proof
                // warms.
                dirty_source(fixture.repository.path(), "src/lib.rs");
                let baseline_journal = fs::read(fixture.repository.path().join(JOURNAL_PATH))
                    .expect("baseline journal should read");
                for proof_subject_change in [
                    ProofSubjectChange::Widen,
                    ProofSubjectChange::Resnapshot,
                    ProofSubjectChange::ReleaseDispositionReplacement,
                ] {
                    fs::write(
                        fixture.repository.path().join(JOURNAL_PATH),
                        &baseline_journal,
                    )
                    .expect(
                        "baseline journal should restore before each independent subject mutation",
                    );
                    invalidate_projection(fixture.repository.path());
                    if matches!(
                        proof_subject_change,
                        ProofSubjectChange::ReleaseDispositionReplacement
                    ) {
                        append_journal_operation(
                            fixture.repository.path(),
                            &serde_json::json!({
                                "op": "release",
                                "reservation_id": fixture.reservation_id,
                                "disposition": {"kind": "integrated"},
                            }),
                        );
                    }
                    assert_proof_subject_change_rechecks(
                        &fixture,
                        target_rewrite,
                        proof_subject_change,
                    );
                }
            });
        }
    });
}

#[test]
fn reachability_integrates_every_outstanding_subject_without_scoped_comparisons() {
    for (reservation_count, seed_integrated_evidence) in [(1, false), (4, false), (1, true)] {
        let fixture = reachable_outstanding_reservations_fixture(reservation_count);
        assert_eq!(
            git_stdout(
                fixture.repository.path(),
                &["status", "--porcelain", "--", CONFIGURATION_PATH],
            ),
            format!("?? {CONFIGURATION_PATH}"),
            "unrelated untracked configuration must not prevent settlement"
        );
        if seed_integrated_evidence {
            // Model a restart after durable affirmative evidence but before the release append.
            for reservation_id in &fixture.reservation_ids {
                append_journal_operation(
                    fixture.repository.path(),
                    &serde_json::json!({
                        "op": "evidence_revalidated",
                        "reservation_id": reservation_id,
                        "status": {
                            "status": "integrated",
                            "trunk_oid": fixture.target,
                            "proof": "protected_tip_ancestor",
                        },
                        "edit_blocking_status": "clear",
                    }),
                );
            }
        }
        assert_eq!(
            journal_operation_count(fixture.repository.path(), "release"),
            0
        );
        let traced = run_board_with_git_trace(fixture.repository.path());
        assert!(traced.output.status.success());
        assert_eq!(
            scoped_patch_comparison_attempts(&traced, &fixture.phase_start_head, &fixture.target),
            0
        );
        let board = json_output(&traced.output);
        let data = &board["payload"]["data"];
        assert_integration_statuses(data, &fixture.reservation_ids, "integrated");
        for reservation_id in &fixture.reservation_ids {
            let snapshot = board_reservation_snapshot(data, reservation_id);
            assert_eq!(snapshot["lifecycle"]["stage"], "released");
            assert_eq!(snapshot["lifecycle"]["disposition"]["kind"], "integrated");
            assert_eq!(
                snapshot["integration_evidence"]["status"]["proof"],
                "protected_tip_ancestor"
            );
            assert_eq!(
                journal_operation_count_for_reservation(
                    fixture.repository.path(),
                    "release",
                    reservation_id,
                ),
                1
            );
            assert!(
                data["alerts"]["entries"]
                    .as_array()
                    .expect("board alerts should exist")
                    .iter()
                    .all(|alert| alert["reservation_id"] != *reservation_id),
                "the settlement pass must not emit a stale orphan notice: {board}"
            );
        }
        assert_ancestry_settlement_journal(&fixture);
        let settled_journal = fs::read(fixture.repository.path().join(JOURNAL_PATH))
            .expect("settled journal should read");
        let replayed = run_board_with_git_trace(fixture.repository.path());
        assert!(replayed.output.status.success());
        assert_eq!(
            scoped_patch_comparison_attempts(&replayed, &fixture.phase_start_head, &fixture.target),
            0
        );
        assert_eq!(
            fs::read(fixture.repository.path().join(JOURNAL_PATH)).expect("journal should read"),
            settled_journal,
            "reconciliation after settlement must append nothing"
        );
    }
}

/// Each automatic ancestry release follows an affirmative record for the actual trunk.
fn assert_ancestry_settlement_journal(fixture: &OutstandingReservationFixture) {
    let settled_events = read_journal(fixture.repository.path());
    for reservation_id in &fixture.reservation_ids {
        let release_index = settled_events
            .iter()
            .position(|event| {
                event["op"] == "release" && event["reservation_id"] == *reservation_id
            })
            .expect("settlement should append a release");
        let evidence = &settled_events[release_index
            .checked_sub(1)
            .expect("release should follow evidence")];
        assert_eq!(evidence["op"], "evidence_revalidated");
        assert_eq!(evidence["reservation_id"], *reservation_id);
        assert_eq!(evidence["status"]["status"], "integrated");
        assert_eq!(evidence["status"]["trunk_oid"], fixture.target);
    }
}

/// The companion to the content-proof case above, and the reason the two now read alike: what a
/// deferred pass may say does not depend on which proof is on file. Ancestry refuted this
/// reservation's `protected_tip_ancestor` proof for the observed trunk, but the trunk that proof
/// named was rewritten away, and only the comparison this pass skipped could say whether the work
/// survived the rewrite. So the board is told the trunk was rewritten, nothing is journaled, and
/// no alert names the proof lost -- while the operator's own recovery stays available throughout.
#[test]
fn a_deferred_comparison_withholds_the_alert_for_a_rewritten_ancestor_proof() {
    let (fixture, history) = warmed_ancestor_proof_after_trunk_rewrite();
    let competing_reservations = append_prepared_released_competitor(&fixture, &history.competitor);
    append_scoped_patch_attempt(
        fixture.repository.path(),
        &fixture.reservation_id,
        &fixture.target,
    );
    let evidence_before = journal_operation_count_for_reservation(
        fixture.repository.path(),
        "evidence_revalidated",
        &fixture.reservation_id,
    );

    let traced = run_board_with_git_trace(fixture.repository.path());
    assert!(traced.output.status.success());
    assert_eq!(
        subject_scoped_patch_comparison_attempts(
            &traced,
            &fixture.phase_start_head,
            &fixture.protected_tip,
            &fixture.target,
        ),
        0
    );
    let board = json_output(&traced.output);
    let data = &board["payload"]["data"];
    assert_integration_statuses(
        data,
        std::slice::from_ref(&fixture.reservation_id),
        "trunk_rewritten",
    );
    let reservation_snapshot = board_reservation_snapshot(data, &fixture.reservation_id);
    assert_eq!(reservation_snapshot["edit_blocking_status"], "clear");
    assert!(
        lost_integration_evidence_alert(data, &fixture.reservation_id).is_none(),
        "a pass that never ran the comparison must not report the proof lost: {data:#}"
    );
    assert_integration_statuses(data, &competing_reservations, "trunk_rewritten");
    assert_eq!(
        journal_operation_count_for_reservation(
            fixture.repository.path(),
            "evidence_revalidated",
            &fixture.reservation_id,
        ),
        evidence_before,
        "a status nothing evaluated must not reach the journal"
    );

    // A second deferred pass reads no row off disk, because the first wrote none, so it derives the
    // same answer from the same proof rather than reporting a loss the first pass appeared to
    // record. `resolve --integrated-as` is deliberately not exercised here: `recovery.rs` admits it
    // only once the ledger's own status has gone proofless, which is a pass that ran the comparison
    // -- covered by
    // `liveness::recovery_dispositions_validate_evidence_and_remain_distinct_after_replay`.
    // The template prepared this competitor's commit; the pass and its reservation stay live.
    append_prepared_released_competitor(&fixture, &history.later_competitor);
    append_scoped_patch_attempt(
        fixture.repository.path(),
        &fixture.reservation_id,
        &fixture.target,
    );
    let following = run_board_with_git_trace(fixture.repository.path());
    assert!(following.output.status.success());
    let following_board = json_output(&following.output);
    let following_data = &following_board["payload"]["data"];
    assert_integration_statuses(
        following_data,
        std::slice::from_ref(&fixture.reservation_id),
        "trunk_rewritten",
    );
    assert!(
        lost_integration_evidence_alert(following_data, &fixture.reservation_id).is_none(),
        "no later pass may report the proof lost until something has examined it: {following_data:#}"
    );
    assert_eq!(
        journal_operation_count_for_reservation(
            fixture.repository.path(),
            "evidence_revalidated",
            &fixture.reservation_id,
        ),
        evidence_before
    );
}

#[test]
fn lost_evidence_alert_covers_an_unknown_protected_tip() {
    let unknown_tip_repository = initialized_repository();
    let unknown_tip_id = reservation_id(&claim(
        unknown_tip_repository.path(),
        "file:unknown-tip.rs",
        FIRST_RUN,
    ));
    let trunk_oid = git_stdout(unknown_tip_repository.path(), &["rev-parse", "HEAD"]);
    let unavailable_tip = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    append_journal_operation(
        unknown_tip_repository.path(),
        &serde_json::json!({
            "op": "checkpoint",
            "reservation_id": unknown_tip_id,
            "protected_tip": unavailable_tip,
            "trunk_snapshot": trunk_oid,
        }),
    );
    append_journal_operation(
        unknown_tip_repository.path(),
        &serde_json::json!({
            "op": "evidence_revalidated",
            "reservation_id": unknown_tip_id,
            "status": {"status": "integrated", "trunk_oid": trunk_oid},
            "edit_blocking_status": "clear",
        }),
    );
    append_journal_operation(
        unknown_tip_repository.path(),
        &serde_json::json!({
            "op": "release",
            "reservation_id": unknown_tip_id,
            "disposition": {"kind": "integrated"},
        }),
    );

    // Trunk is rewritten past the commit the proof named, so nothing on file covers the observed
    // trunk and the unavailable tip becomes the only thing left to answer from.
    git(
        unknown_tip_repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "trunk rewritten past the proof",
        ],
    );
    let rewritten_trunk = git_stdout(unknown_tip_repository.path(), &["rev-parse", "HEAD"]);

    // The pass that first derives the loss reads a repository that is still moving, so it records
    // the status and stays silent. Only the pass that agrees with the row it left speaks. See
    // `ReconciliationAction::confirmed_lost_evidence`.
    let deriving_board = board_data(unknown_tip_repository.path());
    assert_eq!(
        board_reservation_snapshot(&deriving_board, &unknown_tip_id)["integration_evidence"]["status"]
            ["status"],
        "object_unknown"
    );
    assert!(
        lost_integration_evidence_alert(&deriving_board, &unknown_tip_id).is_none(),
        "one pass alone must not report integration evidence lost: {deriving_board:#}"
    );

    let unknown_tip_board = board_data(unknown_tip_repository.path());
    let unknown_tip_row = board_reservation_snapshot(&unknown_tip_board, &unknown_tip_id);
    assert_eq!(unknown_tip_row["edit_blocking_status"], "clear");
    assert_eq!(
        unknown_tip_row["integration_evidence"]["status"]["status"],
        "object_unknown"
    );
    let unknown_tip_alert = unknown_tip_board["alerts"]["entries"]
        .as_array()
        .and_then(|alerts| {
            alerts.iter().find(|alert| {
                alert["kind"] == "lost_integration_evidence"
                    && alert["reservation_id"] == unknown_tip_id
            })
        })
        .expect("an unavailable protected tip should raise an alert");
    assert_eq!(
        unknown_tip_alert["recovery"]["kind"],
        "name_carrying_trunk_commit"
    );
    assert_eq!(unknown_tip_alert["recovery"]["trunk_oid"], rewritten_trunk);
}

/// The monotone rule as its own contract, rather than something the deferral fixtures exercise in
/// passing: a proof is re-derived only when the trunk commit it names leaves history. An ordinary
/// commit moves trunk forward over that commit, so `IntegrationProofStanding::observe` answers
/// `Holds`, `reanchored_proof` carries the recorded `scoped_patch_equivalent` onto the observed
/// trunk, and no scoped-patch comparison runs. Re-deriving on every pass is what let a settled
/// proof read as lost between one commit and the next.
#[test]
fn a_standing_proof_is_reanchored_onto_a_trunk_that_moved_forward() {
    let (fixture, history) = warmed_scoped_patch_proof_after_release();
    let root = fixture.repository.path();
    let proving = run_board_with_git_trace(root);
    assert!(proving.output.status.success());
    assert_scoped_patch_proof_at(
        &json_output(&proving.output)["payload"]["data"],
        &fixture.reservation_id,
        &fixture.target,
    );
    let comparisons_before = journal_operation_count(root, "scoped_patch_equivalence_checked");

    // Twice, because a proof that survives one advance and is re-derived on the next would still
    // report a loss on a repository that keeps committing.
    for advanced_trunk in history.advances {
        git(
            root,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "reset",
                "--hard",
                &advanced_trunk,
            ],
        );
        let following = run_board_with_git_trace(root);
        assert!(following.output.status.success());
        let data = &json_output(&following.output)["payload"]["data"];
        assert_scoped_patch_proof_at(data, &fixture.reservation_id, &advanced_trunk);
        assert_eq!(
            subject_scoped_patch_comparison_attempts(
                &following,
                &fixture.phase_start_head,
                &fixture.protected_tip,
                &advanced_trunk,
            ),
            0,
            "a proof whose trunk commit trunk still reaches must cost no comparison: {data:#}"
        );
        assert_eq!(
            journal_operation_count(root, "scoped_patch_equivalence_checked"),
            comparisons_before,
            "a standing proof must not record a fresh verdict"
        );
        assert!(
            lost_integration_evidence_alert(data, &fixture.reservation_id).is_none(),
            "a proof that still stands cannot be reported lost: {data:#}"
        );
    }
}

/// The two-pass gate as its own contract: the pass that first derives a proofless status records it
/// and says nothing, and only a pass that reads that row and derives the same answer raises
/// `alert::for_lost_integration_evidence`. A repository mid-rewrite produced the first answer on
/// every push, and the directive that followed named a loss the next pass had already undone.
#[test]
fn the_lost_evidence_alert_waits_for_a_second_pass_to_agree() {
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Different, ReservationCompletion::Released);
    let root = fixture.repository.path();
    let evidence_before = journal_operation_count_for_reservation(
        root,
        "evidence_revalidated",
        &fixture.reservation_id,
    );

    let deriving = board_data(root);
    assert_eq!(
        board_reservation_snapshot(&deriving, &fixture.reservation_id)["integration_evidence"]["status"]
            ["status"],
        "trunk_rewritten"
    );
    assert!(
        lost_integration_evidence_alert(&deriving, &fixture.reservation_id).is_none(),
        "the pass that first derives the loss must record it and stay silent: {deriving:#}"
    );
    assert_eq!(
        journal_operation_count_for_reservation(
            root,
            "evidence_revalidated",
            &fixture.reservation_id
        ),
        evidence_before + 1,
        "a pass that ran the comparison must journal what it found"
    );

    let confirming = board_data(root);
    assert_eq!(
        board_reservation_snapshot(&confirming, &fixture.reservation_id)["integration_evidence"]["status"]
            ["status"],
        "trunk_rewritten"
    );
    assert!(
        lost_integration_evidence_alert(&confirming, &fixture.reservation_id).is_some(),
        "the pass that agrees with the row on file must report the proof lost: {confirming:#}"
    );
}

/// A trunk rewrite after the audit window records no loss, because the history is ready for
/// removal.
#[test]
fn work_that_finished_before_the_audit_window_gives_no_lost_evidence_alert() {
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Different, ReservationCompletion::Released);
    let root = fixture.repository.path();
    rewrite_operation_times(root, "release", BEFORE_THE_AUDIT_WINDOW);
    let evidence_before = journal_operation_count_for_reservation(
        root,
        "evidence_revalidated",
        &fixture.reservation_id,
    );

    // Two passes, because the alert speaks only when a second pass agrees with the first one.
    for _ in 0..2 {
        let data = board_data(root);
        assert_eq!(
            board_reservation_snapshot(&data, &fixture.reservation_id)["integration_evidence"]["status"]
                ["status"],
            "integrated",
            "the last recorded proof stays: {data:#}"
        );
        assert!(
            lost_integration_evidence_alert(&data, &fixture.reservation_id).is_none(),
            "old finished work must not be reported lost: {data:#}"
        );
    }
    assert_eq!(
        journal_operation_count_for_reservation(
            root,
            "evidence_revalidated",
            &fixture.reservation_id
        ),
        evidence_before,
        "a recorded loss would keep the old reservation in the journal"
    );
}

/// A loss that the ledger recorded inside the audit window stays visible after the window.
#[test]
fn a_loss_recorded_inside_the_audit_window_keeps_its_alert() {
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Different, ReservationCompletion::Released);
    let root = fixture.repository.path();
    let deriving = board_data(root);
    assert!(lost_integration_evidence_alert(&deriving, &fixture.reservation_id).is_none());

    rewrite_operation_times(root, "release", BEFORE_THE_AUDIT_WINDOW);
    let confirming = board_data(root);
    assert!(
        lost_integration_evidence_alert(&confirming, &fixture.reservation_id).is_some(),
        "the recorded loss must stay reported: {confirming:#}"
    );
}

/// An unfinished successor needs the proof of its predecessor, whatever the age of that proof.
#[test]
fn old_finished_work_that_an_unfinished_successor_needs_keeps_its_alert() {
    let fixture = ordered_fixture();
    let root = fixture.repository.path();
    checkpoint_predecessor(&fixture);
    fs::write(root.join("src/lib.rs"), "pub fn predecessor() {}\n")
        .expect("equivalent trunk source should write");
    git(root, &["add", "src/lib.rs"]);
    git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "equivalent trunk witness",
        ],
    );
    board_data(root);
    assert_eq!(
        journal_operation_count_for_reservation(root, "release", &fixture.predecessor_id),
        1
    );
    rewrite_operation_times(root, "release", BEFORE_THE_AUDIT_WINDOW);
    git(
        root,
        &["-c", "core.hooksPath=/dev/null", "reset", "--hard", "HEAD^"],
    );

    let deriving = board_data(root);
    assert!(lost_integration_evidence_alert(&deriving, &fixture.predecessor_id).is_none());
    let confirming = board_data(root);
    assert!(
        lost_integration_evidence_alert(&confirming, &fixture.predecessor_id).is_some(),
        "the successor needs this proof, so its loss must be reported: {confirming:#}"
    );
}

/// Work that reached trunk through a merge's second parent stays integrated after the trunk commit
/// its proof names is amended away. The phase commit fast-forwards into trunk and a push amends it
/// with an edit outside the reservation; a branch that forked before the phase merges that trunk,
/// then rewrites the phase's own line; trunk fast-forwards to the branch and its tip is amended.
/// Re-derivation has to nominate the merge as the historical integration site, which needs a patch
/// identity limited to the reserved paths, and has to accept the merge as the commit that carried
/// the phase, which a first-parent-only walk never sees.
#[test]
fn work_merged_through_a_second_parent_survives_an_amended_trunk_tip() {
    let fixture = released_phase_amended_outside_its_scope();
    let root = fixture.repository.path();
    let merge = fast_forward_trunk_onto_a_branch_that_merged_it(&fixture);
    let catalyst_tip = git_stdout(root, &["rev-parse", "HEAD"]);
    assert_scoped_patch_proof_at(&board_data(root), &fixture.reservation_id, &catalyst_tip);

    git(
        root,
        &[
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "catalyst tip, amended",
        ],
    );
    let amended_tip = git_stdout(root, &["rev-parse", "HEAD"]);
    // Two passes, because `alert::for_lost_integration_evidence` speaks only when a second pass
    // agrees with a proofless status the first one recorded.
    for _ in 0..2 {
        let data = board_data(root);
        assert_scoped_patch_proof_at(&data, &fixture.reservation_id, &amended_tip);
        assert_eq!(
            board_reservation_snapshot(&data, &fixture.reservation_id)["integration_evidence"]["status"]
                ["witness"],
            serde_json::json!({"kind": "historical", "commit": merge}),
            "the merge that carried the phase is the integration witness: {data:#}"
        );
        assert!(
            lost_integration_evidence_alert(&data, &fixture.reservation_id).is_none(),
            "work carried by a merge must not be reported lost: {data:#}"
        );
    }
}

/// A released phase whose trunk commit a push amended with an edit outside the reservation.
struct AmendedPhaseFixture {
    repository:       TempDir,
    reservation_id:   String,
    phase_start_head: String,
    reserved_base:    String,
    phase_source:     String,
}

/// Release a phase that fast-forwarded into trunk, then amend it outside the reserved file.
fn released_phase_amended_outside_its_scope() -> AmendedPhaseFixture {
    let repository = initialized_repository();
    let root = repository.path();
    let reserved_base =
        "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\neleven\ntwelve\n";
    fs::write(root.join("src/lib.rs"), reserved_base).expect("reserved source should write");
    git(root, &["add", "--force", CONFIGURATION_PATH, "src/lib.rs"]);
    git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "configuration and reserved base",
        ],
    );
    git(root, &["config", "core.hooksPath", "/dev/null"]);
    let phase_start_head = git_stdout(root, &["rev-parse", "HEAD"]);
    let reservation_id = reservation_id(&claim(root, "file:src/lib.rs", FIRST_RUN));
    let phase_source = reserved_base.replace("two\n", "two phase\n");
    commit_historical_source(root, &phase_source, "protected phase");
    let protected_tip = git_stdout(root, &["rev-parse", "HEAD"]);
    append_journal_operation(
        root,
        &serde_json::json!({
            "op": "checkpoint", "reservation_id": reservation_id,
            "protected_tip": protected_tip, "trunk_snapshot": protected_tip,
        }),
    );
    let released = board_data(root);
    let released_row = board_reservation_snapshot(&released, &reservation_id);
    assert_eq!(released_row["lifecycle"]["stage"], "released");
    assert_eq!(
        released_row["integration_evidence"]["status"]["proof"],
        "protected_tip_ancestor"
    );

    fs::write(root.join("src/amended.rs"), "pub fn amended() {}\n")
        .expect("unreserved source should write");
    git(root, &["add", "src/amended.rs"]);
    git(
        root,
        &[
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "protected phase, amended",
        ],
    );
    let amended_phase = git_stdout(root, &["rev-parse", "HEAD"]);
    assert_scoped_patch_proof_at(&board_data(root), &reservation_id, &amended_phase);
    AmendedPhaseFixture {
        repository,
        reservation_id,
        phase_start_head,
        reserved_base: reserved_base.to_owned(),
        phase_source,
    }
}

/// A branch forked at the phase start edits the reserved file, merges trunk, rewrites the phase's
/// own line, and trunk fast-forwards onto it. Returns the merge that carried the phase.
fn fast_forward_trunk_onto_a_branch_that_merged_it(fixture: &AmendedPhaseFixture) -> String {
    let root = fixture.repository.path();
    git(
        root,
        &[
            "checkout",
            "--quiet",
            "-b",
            "catalyst",
            &fixture.phase_start_head,
        ],
    );
    commit_historical_source(
        root,
        &fixture.reserved_base.replace("ten\n", "ten catalyst\n"),
        "catalyst edit before the merge",
    );
    git(
        root,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "Merge main into catalyst",
            "main",
        ],
    );
    let merge = git_stdout(root, &["rev-parse", "HEAD"]);
    let merged_source = fixture.phase_source.replace("ten\n", "ten catalyst\n");
    assert_eq!(
        fs::read_to_string(root.join("src/lib.rs")).expect("merged source should read"),
        merged_source
    );
    let rewritten_source = merged_source.replace("two phase\n", "two bumped\n");
    commit_historical_source(root, &rewritten_source, "catalyst rewrites the phase line");
    commit_historical_source(
        root,
        &rewritten_source.replace("twelve\n", "twelve later\n"),
        "catalyst edit after the rewrite",
    );
    git(root, &["checkout", "--quiet", "main"]);
    git(root, &["merge", "--quiet", "--ff-only", "catalyst"]);
    merge
}

/// The reported proof, and the trunk `reanchored_proof` anchored it to.
#[track_caller]
fn assert_scoped_patch_proof_at(data: &serde_json::Value, reservation_id: &str, trunk_oid: &str) {
    let status =
        &board_reservation_snapshot(data, reservation_id)["integration_evidence"]["status"];
    assert_eq!(status["status"], "integrated");
    assert_eq!(status["proof"], "scoped_patch_equivalent");
    assert_eq!(status["trunk_oid"], trunk_oid);
}

#[test]
fn release_preserves_checkpoint_when_trunk_rewrites_and_paths_are_unavailable() {
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Different, ReservationCompletion::Outstanding);
    let root = fixture.repository.path();
    append_journal_operation(
        root,
        &serde_json::json!({
            "op": "evidence_revalidated",
            "reservation_id": fixture.reservation_id,
            "status": {"status": "trunk_rewritten"},
            "edit_blocking_status": "blocking",
        }),
    );
    // The monitor configuration selects Git's status protocol for this fault-injection case.
    git(root, &["config", "core.fsmonitor", "true"]);
    // Fail only the holder's pending-path observation; commit ancestry remains readable.
    let wrapper = TRACING_GIT_WRAPPER.replace(
        "exec \"$CARGO_BERTH_TEST_REAL_GIT\" \"$@\"",
        "for argument in \"$@\"; do\n    if [ \"$2\" = \"status\" ] && [ \"$argument\" = \"--porcelain\" ]; then\n        printf '%s\\n' 'pending-path observation unavailable' >&2\n        exit 128\n    fi\ndone\nexec \"$CARGO_BERTH_TEST_REAL_GIT\" \"$@\"",
    );
    let observed = run_board_with_git_wrapper(root, &wrapper);
    assert_success(&observed.output);
    let observed = json(&observed.output);
    let snapshot =
        board_reservation_snapshot(&observed["payload"]["data"], &fixture.reservation_id);
    assert_eq!(snapshot["merge_extent"]["status"], "unavailable");
    assert_eq!(
        snapshot["integration_evidence"]["status"]["status"],
        "trunk_rewritten"
    );

    let released = run_berth_with_git_wrapper(
        root,
        &["release", &fixture.reservation_id, "--json"],
        &wrapper,
    );
    assert_reservation_open(&released.output);
    let answer = json(&released.output);
    assert_eq!(answer["status"], "trunk_rewritten", "{answer}");
    let payload = &answer["payload"]["data"];
    assert_eq!(payload["status"], "evidence_revalidated", "{answer}");
    assert_eq!(payload["evidence"]["status"], "trunk_rewritten", "{answer}");
    assert!(payload.get("pending_paths").is_none(), "{answer}");
    assert_eq!(journal_operation_count(root, "resnapshot"), 0);
}

#[test]
fn release_names_pending_paths_when_trunk_was_rewritten() {
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Different, ReservationCompletion::Outstanding);
    fs::write(
        fixture.repository.path().join("src/lib.rs"),
        "// pending own work\n",
    )
    .expect("pending work should write");
    let output = run_berth(
        fixture.repository.path(),
        &["release", &fixture.reservation_id, "--json"],
    );
    assert_reservation_open(&output);
    let answer = json(&output);
    assert_eq!(answer["status"], "outstanding", "{answer}");
    assert_eq!(
        answer["payload"]["data"]["pending_paths"],
        serde_json::json!(["src/lib.rs"]),
        "{answer}"
    );
    assert!(
        answer["message"]
            .as_str()
            .expect("release message")
            .contains("src/lib.rs")
    );
}

#[test]
fn release_names_pending_paths_when_integration_objects_are_unknown() {
    let fixture = rewritten_reservation_fixture(
        TargetRewrite::Equivalent,
        ReservationCompletion::Outstanding,
    );
    let root = fixture.repository.path();
    append_journal_operation(
        root,
        &serde_json::json!({
            "op": "resnapshot", "reservation_id": fixture.reservation_id,
            "snapshot": {"stage":"outstanding", "phase_start_head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "protected_tip":fixture.protected_tip, "trunk_oid":fixture.target}
        }),
    );
    fs::write(root.join("src/lib.rs"), "// pending own work\n").expect("pending work should write");
    let output = run_berth(root, &["release", &fixture.reservation_id, "--json"]);
    assert_reservation_open(&output);
    let answer = json(&output);
    assert_eq!(answer["status"], "outstanding", "{answer}");
    assert_eq!(
        answer["payload"]["data"]["pending_paths"],
        serde_json::json!(["src/lib.rs"]),
        "{answer}"
    );
    assert!(
        answer["message"]
            .as_str()
            .expect("release message")
            .contains("src/lib.rs")
    );
    let data = board_data(root);
    assert_eq!(
        board_reservation_snapshot(&data, &fixture.reservation_id)["integration_evidence"]["status"]
            ["status"],
        "object_unknown"
    );
}

#[test]
fn release_records_a_budget_deferred_proof_before_its_integrated_disposition() {
    let repository = initialized_repository();
    let root = repository.path();
    let base = git_stdout(root, &["rev-parse", "HEAD"]);
    let first = reservation_id(&claim(root, "file:src/lib.rs", FIRST_RUN));
    let second = reservation_id(&claim(root, "file:src/second.rs", FIRST_RUN));
    fs::write(root.join("src/lib.rs"), "pub fn first_phase() {}\n").expect("first phase work");
    fs::write(root.join("src/second.rs"), "pub fn second_phase() {}\n").expect("second phase work");
    git(root, &["add", "src"]);
    git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "both phases",
        ],
    );
    let protected_tip = git_stdout(root, &["rev-parse", "HEAD"]);
    for id in [&first, &second] {
        append_journal_operation(
            root,
            &serde_json::json!({
                "op":"checkpoint", "reservation_id":id,
                "protected_tip":protected_tip, "trunk_snapshot":base
            }),
        );
    }
    git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "squashed phases",
        ],
    );
    let id = &second;
    let output = run_berth(root, &["release", id, "--json"]);
    assert_success(&output);
    let answer = json(&output);
    assert_eq!(answer["payload"]["data"]["status"], "released", "{answer}");
    assert_eq!(
        answer["payload"]["data"]["disposition"]["kind"], "integrated",
        "{answer}"
    );
    let events = read_journal(root);
    assert!(
        !events
            .iter()
            .any(|event| event["op"] == "scoped_patch_equivalence_checked"
                && event["reservation_id"] == *id),
        "the reconciliation comparison must have been budget deferred"
    );
    let release = events
        .iter()
        .position(|event| event["op"] == "release" && event["reservation_id"] == *id)
        .expect("release event");
    assert_eq!(events[release - 1]["op"], "evidence_revalidated");
    assert_eq!(events[release - 1]["reservation_id"], *id);
    assert_eq!(events[release - 1]["status"]["status"], "integrated");
    assert_eq!(
        board_reservation_snapshot(&board_data(root), id)["lifecycle"]["stage"],
        "released"
    );
}

#[test]
fn deferred_comparison_preserves_a_scoped_patch_equivalence_proof() {
    let fixture =
        rewritten_reservation_fixture(TargetRewrite::Equivalent, ReservationCompletion::Released);
    append_scoped_patch_equivalence_evidence(
        fixture.repository.path(),
        &fixture.reservation_id,
        &fixture.target,
    );
    let competing_reservations =
        append_released_reservations(&fixture, 1, ProofSubjectSimilarity::DistinctCommittedScope);
    append_scoped_patch_attempt(
        fixture.repository.path(),
        &fixture.reservation_id,
        &fixture.target,
    );

    let deferred = run_board_with_git_trace(fixture.repository.path());
    assert!(deferred.output.status.success());
    assert_eq!(
        subject_scoped_patch_comparison_attempts(
            &deferred,
            &fixture.phase_start_head,
            &fixture.protected_tip,
            &fixture.target,
        ),
        0
    );
    let deferred_board = json_output(&deferred.output);
    let data = &deferred_board["payload"]["data"];
    assert_integration_statuses(
        data,
        std::slice::from_ref(&fixture.reservation_id),
        "integrated",
    );
    assert_eq!(
        board_reservation_snapshot(data, &fixture.reservation_id)["integration_evidence"]["status"]
            ["proof"],
        "scoped_patch_equivalent"
    );
    assert_eq!(
        board_reservation_snapshot(data, &fixture.reservation_id)["integration_evidence"]["status"]
            ["trunk_oid"],
        fixture.target
    );
    assert_integration_statuses(data, &competing_reservations, "trunk_rewritten");
}

/// A released phase that edited nothing inside its own scopes keeps its proof across a trunk
/// rewrite that left those scopes alone.
///
/// First-touch claiming and drift widening both produce reservations covering paths a tool only
/// read. A release then amends the phase tip -- formatters and lint fixers rewrite unrelated
/// files -- and rebases it onto trunk. Every byte the reservation protected is still in trunk, so
/// no evidence was lost and no `resolve --integrated-as` may ever be required to say so.
#[test]
fn released_reservation_without_scoped_changes_survives_a_trunk_rewrite() {
    let repository = initialized_repository();
    fs::write(
        repository.path().join("src/read-only.rs"),
        "pub fn read_only() {}\n",
    )
    .expect("read-only source should write");
    git(repository.path(), &["add", "src/read-only.rs"]);
    git(
        repository.path(),
        &["commit", "--quiet", "-m", "source the phase only reads"],
    );
    let reservation_id = reservation_id(&claim(
        repository.path(),
        "file:src/read-only.rs",
        FIRST_RUN,
    ));
    // The phase commits elsewhere: the claimed path is read, never edited.
    fs::write(
        repository.path().join("src/lib.rs"),
        "pub fn protected() {}\n",
    )
    .expect("protected source should write");
    git(repository.path(), &["add", "src/lib.rs"]);
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "phase work outside the claimed scope",
        ],
    );
    let protected_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "checkpoint",
            "reservation_id": reservation_id,
            "protected_tip": protected_tip,
            "trunk_snapshot": protected_tip,
        }),
    );
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "evidence_revalidated",
            "reservation_id": reservation_id,
            "status": {
                "status": "integrated",
                "trunk_oid": protected_tip,
                "proof": "protected_tip_ancestor",
            },
            "edit_blocking_status": "clear",
        }),
    );
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "release",
            "reservation_id": reservation_id,
            "disposition": {"kind": "integrated"},
        }),
    );
    // The rewrite: trunk's tip is replaced without any scoped content changing.
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "rewritten trunk",
        ],
    );
    let target = git_stdout(repository.path(), &["rev-parse", "HEAD"]);

    let board = json_output(&run_berth(repository.path(), &["board", "--json"]));
    let data = &board["payload"]["data"];
    assert_integration_statuses(data, std::slice::from_ref(&reservation_id), "integrated");
    let snapshot = board_reservation_snapshot(data, &reservation_id);
    assert_eq!(
        snapshot["integration_evidence"]["status"]["proof"],
        "scoped_patch_equivalent"
    );
    assert_eq!(
        snapshot["integration_evidence"]["status"]["trunk_oid"],
        target
    );
    let lost_evidence_alerts: Vec<&serde_json::Value> = data["alerts"]["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|alert| alert["kind"] == "lost_integration_evidence")
        .collect();
    assert!(
        lost_evidence_alerts.is_empty(),
        "a phase that changed nothing inside its scopes must not report lost integration \
         evidence: {lost_evidence_alerts:?}"
    );
}

/// A reservation proven by content against a trunk that has since been rewritten away. Ancestry
/// alone places the rewrite, and the board is told that much; only the deferred comparison could
/// say whether the content survived it, so no pass that skipped the comparison writes or reports a
/// verdict on the proof.
#[test]
fn a_deferred_comparison_reports_the_rewrite_without_discarding_a_scoped_patch_proof() {
    let fixture = reverted_scoped_patch_proof_fixture();
    let reservation = &fixture.reservation;
    dirty_source(reservation.repository.path(), "src/lib.rs");
    let competing_reservations = append_released_reservations(
        reservation,
        1,
        ProofSubjectSimilarity::DistinctCommittedScope,
    );
    append_scoped_patch_attempt(
        reservation.repository.path(),
        &reservation.reservation_id,
        &reservation.target,
    );
    let evidence_before = journal_operation_count_for_reservation(
        reservation.repository.path(),
        "evidence_revalidated",
        &reservation.reservation_id,
    );
    let attempts_before = journal_operation_count_for_reservation(
        reservation.repository.path(),
        "scoped_patch_comparison_attempted",
        &reservation.reservation_id,
    );
    let verdicts_before = journal_operation_count_for_reservation(
        reservation.repository.path(),
        "scoped_patch_equivalence_checked",
        &reservation.reservation_id,
    );

    let deferred = run_board_with_git_trace(reservation.repository.path());
    assert!(
        deferred.output.status.success(),
        "{}",
        String::from_utf8_lossy(&deferred.output.stdout)
    );
    assert_eq!(
        subject_scoped_patch_comparison_attempts(
            &deferred,
            &reservation.phase_start_head,
            &reservation.protected_tip,
            &reservation.target,
        ),
        0
    );
    assert_ne!(fixture.earlier_proof_target, reservation.target);
    let deferred_board = json_output(&deferred.output);
    let data = &deferred_board["payload"]["data"];
    assert_blocking_integration_status(data, &reservation.reservation_id, "trunk_rewritten");
    assert_integration_statuses(data, &competing_reservations, "trunk_rewritten");
    // The subject reads the same as its competitors: trunk left the commit each was last measured
    // against. What no pass may do is leave a verdict on the content on disk. Only the deferred
    // comparison can tell a reverted scope from an intact one, so the row would be a conclusion
    // nothing reached, and the next reconciliation reads such a row back as settled evidence and
    // reports the proof lost. Every pass re-derives this answer from the materialized proof
    // instead, until the budget admits the comparison and records what it actually found.
    assert_eq!(
        journal_operation_count_for_reservation(
            reservation.repository.path(),
            "evidence_revalidated",
            &reservation.reservation_id,
        ),
        evidence_before
    );
    assert_comparison_unrecorded(reservation, attempts_before, verdicts_before);

    let replay_competitor = append_released_reservations(
        reservation,
        1,
        ProofSubjectSimilarity::DistinctCommittedScope,
    );
    let replayed = run_board_with_git_trace(reservation.repository.path());
    assert!(replayed.output.status.success());
    assert_eq!(
        subject_scoped_patch_comparison_attempts(
            &replayed,
            &reservation.phase_start_head,
            &reservation.protected_tip,
            &reservation.target,
        ),
        0
    );
    let replayed_board = json_output(&replayed.output);
    let replayed_data = &replayed_board["payload"]["data"];
    assert_blocking_integration_status(
        replayed_data,
        &reservation.reservation_id,
        "trunk_rewritten",
    );
    assert_integration_statuses(replayed_data, &replay_competitor, "trunk_rewritten");
    assert_comparison_unrecorded(reservation, attempts_before, verdicts_before);
}

/// A pass that ran no comparison examined nothing about the reservation's content, so it reports
/// what its ancestry answers do support -- trunk left the commit the proof named -- and never that
/// the proof is lost. `/validate_and_push` amends on every push, so this shape recurs on every
/// commit, and the comparison the next reconciliation ran restored the proof intact within seconds
/// each time.
#[test]
fn a_deferred_comparison_withholds_the_alert_for_an_unevaluated_content_proof() {
    let (fixture, _) = warmed_scoped_patch_proof_after_release();
    let evidence_before = journal_operation_count_for_reservation(
        fixture.repository.path(),
        "evidence_revalidated",
        &fixture.reservation_id,
    );
    append_released_reservations(&fixture, 1, ProofSubjectSimilarity::Distinct);
    append_scoped_patch_attempt(
        fixture.repository.path(),
        &fixture.reservation_id,
        &fixture.target,
    );

    let deferred = run_board_with_git_trace(fixture.repository.path());
    assert!(deferred.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(&deferred, &fixture.phase_start_head, &fixture.target),
        0,
        "the case under test needs this reservation's comparison deferred"
    );
    let deferred_board = json_output(&deferred.output);
    let data = &deferred_board["payload"]["data"];
    assert_integration_statuses(
        data,
        std::slice::from_ref(&fixture.reservation_id),
        "trunk_rewritten",
    );
    assert!(
        lost_integration_evidence_alert(data, &fixture.reservation_id).is_none(),
        "a pass that never ran the comparison must not name a trunk as having lost the proof: \
         {data:#}"
    );

    // Nothing was written down, so a further pass that also defers re-derives the same unevaluated
    // answer rather than reading a claim off disk. Withholding for a single pass bought nothing in
    // practice: a repository reconciles several times between a commit and its settlement, and the
    // pass in between reported the proof lost from the row the degrading pass had just journaled.
    assert_eq!(
        journal_operation_count_for_reservation(
            fixture.repository.path(),
            "evidence_revalidated",
            &fixture.reservation_id,
        ),
        evidence_before,
        "a status nothing evaluated must not reach the journal"
    );
    append_released_reservations(&fixture, 1, ProofSubjectSimilarity::Distinct);
    append_scoped_patch_attempt(
        fixture.repository.path(),
        &fixture.reservation_id,
        &fixture.target,
    );
    let following = run_board_with_git_trace(fixture.repository.path());
    assert!(following.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(&following, &fixture.phase_start_head, &fixture.target),
        0
    );
    let following_board = json_output(&following.output);
    let following_data = &following_board["payload"]["data"];
    assert_integration_statuses(
        following_data,
        std::slice::from_ref(&fixture.reservation_id),
        "trunk_rewritten",
    );
    assert!(
        lost_integration_evidence_alert(following_data, &fixture.reservation_id).is_none(),
        "no later pass may report the proof lost until something has examined it: {following_data:#}"
    );
}

#[test]
fn comparisons_without_retained_verdicts_advance_through_every_distinct_subject() {
    let fixture = comparison_reservations_without_retained_verdicts_fixture(4);
    let mut compared_scopes = Vec::new();

    for _ in 0..fixture.reservation_ids.len() {
        let traced = run_board_with_git_trace(fixture.repository.path());
        assert!(traced.output.status.success());
        assert_eq!(
            scoped_patch_comparison_attempts(&traced, &fixture.phase_start_head, &fixture.target),
            1
        );
        assert_integration_statuses(
            &json_output(&traced.output)["payload"]["data"],
            &fixture.reservation_ids,
            "not_integrated",
        );
        let trace = fs::read_to_string(&traced.trace_path).expect("git trace should read");
        compared_scopes.extend(
            fixture
                .scopes
                .iter()
                .filter(|scope| trace.contains(scope.as_str()))
                .cloned(),
        );
    }

    compared_scopes.sort();
    compared_scopes.dedup();
    assert_eq!(compared_scopes, fixture.scopes);
    assert_eq!(
        journal_operation_count(
            fixture.repository.path(),
            "scoped_patch_comparison_attempted"
        ),
        0
    );
    assert_eq!(
        journal_operation_count(
            fixture.repository.path(),
            "scoped_patch_equivalence_checked"
        ),
        fixture.reservation_ids.len()
    );
    let stable_journal_size = journal_record_count(fixture.repository.path());
    for _ in 0..2 {
        let traced = run_board_with_git_trace(fixture.repository.path());
        assert!(traced.output.status.success());
        assert_eq!(
            scoped_patch_comparison_attempts(&traced, &fixture.phase_start_head, &fixture.target),
            0
        );
    }
    assert_eq!(
        journal_record_count(fixture.repository.path()),
        stable_journal_size
    );
}

#[test]
fn historical_candidate_subjects_bound_git_evaluation_for_distinct_and_duplicate_reservations() {
    let historical = historical_integration_fixture();
    let repository = DirectorySnapshot::capture(historical.reservation.repository.path());
    let worktrees = DirectorySnapshot::capture(historical.worktrees.path());
    assert_historical_candidate_subject_budget(&historical, &repository, &worktrees);
}

#[test]
fn mapped_acceptance_defers_historical_subjects_until_the_next_pass() {
    let historical = historical_integration_fixture();
    assert_mapped_acceptance_defers_historical_subjects(&historical);
}

#[test]
fn cold_proof_subjects_bound_git_evaluation_for_distinct_and_duplicate_reservations() {
    let historical = historical_integration_fixture();
    let mut one = released_historical_subject(historical);
    let equivalent = DirectorySnapshot::capture(one.repository.path());
    for target_rewrite in [TargetRewrite::Equivalent, TargetRewrite::Different] {
        equivalent.restore(one.repository.path());
        if matches!(target_rewrite, TargetRewrite::Different) {
            // Both cases start from the same protected history and released reservation.
            // Only the target's protected content differs.
            fs::write(
                one.repository.path().join("src/lib.rs"),
                "pub fn replacement() {}\n",
            )
            .expect("replacement source should write");
            git(one.repository.path(), &["add", "src/lib.rs"]);
            git(
                one.repository.path(),
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "commit",
                    "--quiet",
                    "--amend",
                    "-m",
                    "rewritten target",
                ],
            );
        }
        one.target = git_stdout(one.repository.path(), &["rev-parse", "HEAD"]);
        let baseline = DirectorySnapshot::capture(one.repository.path());
        let one_trace = run_board_with_git_trace(one.repository.path());
        assert!(one_trace.output.status.success());
        let one_argv = scoped_patch_git_argv(
            &one_trace,
            &one.phase_start_head,
            &one.protected_tip,
            &one.target,
        );

        for similarity in [
            ProofSubjectSimilarity::Distinct,
            ProofSubjectSimilarity::Duplicate,
        ] {
            baseline.restore(one.repository.path());
            let two = &one;
            let additional_reservation_ids = append_released_reservations(two, 1, similarity);
            let two_trace = run_board_with_git_trace(two.repository.path());
            assert!(two_trace.output.status.success());
            let two_argv = scoped_patch_git_argv(
                &two_trace,
                &two.phase_start_head,
                &two.protected_tip,
                &two.target,
            );

            assert_eq!(historical_candidate_queries(&one_trace), 1);
            assert_eq!(historical_candidate_queries(&two_trace), 1);
            // A clean replay needs a diff. A conflict needs the parent list instead.
            assert_eq!(one_argv.len(), 6, "{one_argv:#?}");
            assert_eq!(two_argv.len(), 6, "{two_argv:#?}");
            assert_eq!(merge_base_ancestor_invocations(&one_trace), 0);
            assert_eq!(
                merge_base_ancestor_invocations(&two_trace),
                merge_base_ancestor_invocations(&one_trace)
            );
            assert_eq!(
                canonical_git_command_sequence(&two_argv),
                canonical_git_command_sequence(&one_argv)
            );
            let two_data = &json_output(&two_trace.output)["payload"]["data"];
            let expected_first_status = match target_rewrite {
                TargetRewrite::Equivalent => "integrated",
                TargetRewrite::Different => "trunk_rewritten",
            };
            assert_integration_statuses(
                two_data,
                std::slice::from_ref(&two.reservation_id),
                expected_first_status,
            );
            // A competitor with scopes of its own is a second proof subject, so the budget the
            // reservation under test spends leaves its comparison deferred whether or not its
            // protected tip committed anything inside them.
            let additional_status = match similarity {
                ProofSubjectSimilarity::Distinct
                | ProofSubjectSimilarity::DistinctCommittedScope => "trunk_rewritten",
                ProofSubjectSimilarity::Duplicate => expected_first_status,
            };
            assert_integration_statuses(two_data, &additional_reservation_ids, additional_status);
        }
    }
}

/// Reuse the protected phase and equivalent trunk already built for historical proof queries.
fn released_historical_subject(
    historical: HistoricalIntegrationFixture,
) -> RewrittenReservationFixture {
    // The historical case already built a protected phase and its equivalent
    // target commit. Reuse that history for the released-subject cases instead
    // of initializing and claiming a second repository.
    git(
        historical.reservation.repository.path(),
        &["reset", "--hard", &historical.witness],
    );
    for operation in [
        serde_json::json!({
            "op": "evidence_revalidated",
            "reservation_id": historical.reservation.reservation_id,
            "status": {
                "status": "integrated",
                "trunk_oid": historical.reservation.protected_tip,
                "proof": "protected_tip_ancestor",
            },
            "edit_blocking_status": "clear",
        }),
        serde_json::json!({
            "op": "release",
            "reservation_id": historical.reservation.reservation_id,
            "disposition": {"kind": "integrated"},
        }),
    ] {
        append_journal_operation(historical.reservation.repository.path(), &operation);
    }
    historical.reservation
}

/// A mapped acceptance spends actual trunk's admission before historical discovery can run.
fn assert_mapped_acceptance_defers_historical_subjects(fixture: &HistoricalIntegrationFixture) {
    let reservation = &fixture.reservation;
    let root = reservation.repository.path();
    let duplicates = append_comparison_reservations(
        reservation,
        1,
        ProofSubjectSimilarity::Duplicate,
        ReservationCompletion::Outstanding,
    );
    let mapped_id = append_pending_mapped_subject(fixture);
    let first = run_board_with_git_trace(root);
    assert!(
        first.output.status.success(),
        "{}",
        json_output(&first.output)
    );
    assert_eq!(
        journal_operation_count_for_reservation(root, "resnapshot", &mapped_id),
        1
    );
    assert_eq!(historical_candidate_queries(&first), 0);
    for id in [&reservation.reservation_id, &duplicates[0]] {
        assert_eq!(reservation_verdicts(root, id), [] as [serde_json::Value; 0]);
    }
    let first_board = json_output(&first.output);
    let snapshot =
        board_reservation_snapshot(&first_board["payload"]["data"], &reservation.reservation_id);
    assert_eq!(snapshot["lifecycle"]["stage"], "outstanding");

    invalidate_projection(root);
    let second = run_board_with_git_trace(root);
    assert_historical_proof_retains_pending_extent(fixture, &second);
    assert_eq!(historical_candidate_queries(&second), 1);
    assert_eq!(
        historical_candidate_certifications(&second, &fixture.witness),
        1
    );
    let second_board = json_output(&second.output);
    let duplicate = board_reservation_snapshot(&second_board["payload"]["data"], &duplicates[0]);
    assert_eq!(
        duplicate["integration_evidence"]["status"],
        serde_json::json!({"status": "not_integrated"})
    );
}

/// Stage an unrelated mapped checkpoint in its own holder without invoking reconciliation.
fn append_pending_mapped_subject(fixture: &HistoricalIntegrationFixture) -> String {
    let reservation = &fixture.reservation;
    let root = reservation.repository.path();
    let mapped_root = add_worktree(root, fixture.worktrees.path(), "mapped-holder");
    git(
        &mapped_root,
        &["reset", "--hard", &reservation.protected_tip],
    );
    let administrative = PathBuf::from(git_stdout(
        &mapped_root,
        &["rev-parse", "--absolute-git-dir"],
    ));
    let mapped_worktree_id = uuid::Uuid::now_v7().to_string();
    fixtures::checkout_files(&administrative)
        .expect("find the entry")
        .write_id(&mapped_worktree_id)
        .expect("mapped worktree identity should write");
    let claim = journal_events(root, "claim")
        .into_iter()
        .find(|event| event["reservation_id"] == reservation.reservation_id)
        .expect("historical holder claim should exist");
    let mapped_id = uuid::Uuid::now_v7().to_string();
    let mut mapped_claim = claim;
    mapped_claim["reservation_id"] = serde_json::json!(mapped_id);
    mapped_claim["scopes"] = serde_json::json!([{"path": "src/mapped.rs", "kind": "file"}]);
    for field in ["phase_start_head", "trunk_at_claim"] {
        mapped_claim[field] = serde_json::json!(reservation.protected_tip);
    }
    mapped_claim["head_snapshot"]["head"] = serde_json::json!(reservation.protected_tip);
    mapped_claim["head_snapshot"]["full_ref"] = serde_json::json!("refs/heads/mapped-holder");
    mapped_claim["worktree_root"] = serde_json::json!(mapped_root);
    // `git rev-parse --absolute-git-dir` resolves symlinks before printing, so on macOS
    // `administrative` arrives under `/private/tmp` while `root` is still the unresolved tempdir.
    // Resolve the common git directory the same way, or `strip_prefix` fails on that prefix alone.
    let common_git_directory =
        fs::canonicalize(root.join(".git")).expect("common git directory should canonicalize");
    mapped_claim["worktree_administrative_locator"] = serde_json::json!(
        administrative
            .strip_prefix(&common_git_directory)
            .expect("linked administrative locator should be relative")
    );
    append_journal_operation_with_actor(
        root,
        &mapped_claim,
        ActorFixture::TransactionOnly {
            worktree_id: mapped_worktree_id,
            run_id:      FIRST_RUN.to_owned(),
        },
    );
    fs::write(mapped_root.join("src/mapped.rs"), "// mapped phase\n")
        .expect("mapped source should write");
    git(&mapped_root, &["add", "src/mapped.rs"]);
    git(
        &mapped_root,
        &["commit", "--quiet", "-m", "mapped checkpoint"],
    );
    let old_tip = git_stdout(&mapped_root, &["rev-parse", "HEAD"]);
    append_journal_operation(
        root,
        &serde_json::json!({
            "op": "checkpoint", "reservation_id": mapped_id,
            "protected_tip": old_tip, "trunk_snapshot": reservation.target,
        }),
    );
    git(
        &mapped_root,
        &["commit", "--quiet", "--amend", "-m", "mapped replacement"],
    );
    let new_tip = git_stdout(&mapped_root, &["rev-parse", "HEAD"]);
    assert_ne!(old_tip, new_tip);
    fs::write(root.join(".git").join(PENDING_BYPASS_NAME), serde_json::json!({
        "kind": "branch_rewrite",
        "pairs": [{"old": old_tip, "new": new_tip}],
        "new_tips": [new_tip], "created_commits": [new_tip],
        "worktree_administrative_directory": git_stdout(&mapped_root, &["rev-parse", "--absolute-git-dir"]),
    }).to_string()).expect("mapped marker should write");
    mapped_id
}

/// Discovery and certification share one observed-trunk admission, including duplicate witnesses.
fn assert_historical_candidate_subject_budget(
    fixture: &HistoricalIntegrationFixture,
    repository: &DirectorySnapshot,
    worktrees: &DirectorySnapshot,
) {
    for similarity in [
        ProofSubjectSimilarity::Distinct,
        ProofSubjectSimilarity::Duplicate,
    ] {
        repository.restore(fixture.reservation.repository.path());
        worktrees.restore(fixture.worktrees.path());
        let reservation = &fixture.reservation;
        let extra = append_comparison_reservations(
            reservation,
            1,
            similarity,
            ReservationCompletion::Outstanding,
        );
        let traced = run_board_with_git_trace(reservation.repository.path());
        assert_historical_proof_retains_pending_extent(fixture, &traced);
        assert_eq!(historical_candidate_queries(&traced), 1);
        assert_eq!(
            historical_candidate_certifications(&traced, &fixture.witness),
            1
        );
        assert_eq!(
            scoped_patch_comparison_attempts(
                &traced,
                &reservation.phase_start_head,
                &reservation.target
            ),
            0
        );
        let board = json_output(&traced.output);
        let snapshot = board_reservation_snapshot(&board["payload"]["data"], &extra[0]);
        match similarity {
            ProofSubjectSimilarity::Duplicate => {
                assert_eq!(
                    snapshot["integration_evidence"]["status"],
                    serde_json::json!({"status": "not_integrated"})
                );
                let verdicts = reservation_verdicts(reservation.repository.path(), &extra[0]);
                assert_eq!(verdicts.len(), 1);
                assert_eq!(verdicts[0]["target"], reservation.target);
                assert_eq!(
                    verdicts[0]["witness"],
                    historical_evidence(fixture)["witness"]
                );
            },
            ProofSubjectSimilarity::Distinct | ProofSubjectSimilarity::DistinctCommittedScope => {
                assert_ne!(
                    snapshot["integration_evidence"]["status"]["status"],
                    "integrated"
                );
                assert_eq!(
                    reservation_verdicts(reservation.repository.path(), &extra[0]),
                    [] as [serde_json::Value; 0]
                );
            },
        }
    }
}

#[test]
fn an_orphan_whose_work_landed_suggests_verifying_resolved_trunk() {
    let fixture = orphan_alert_fixture();
    let root = fixture.repository.path();
    GIT.run_without_hooks(root, ["merge", "--quiet", "--ff-only", "orphan-alert"]);
    let trunk = git_stdout(root, &["rev-parse", "HEAD"]);
    let output = run_berth(root, &["board", "--json"]);
    assert_success(&output);
    let answer = json(&output);
    let data = &answer["payload"]["data"];
    let id = &fixture.reservation_id;
    let tip = &fixture.protected_tip;
    let snapshot = board_reservation_snapshot(data, id);
    assert_eq!(snapshot["holder"]["liveness"], "orphaned", "{answer}");
    assert_eq!(snapshot["merge_extent"]["status"], "unavailable");
    assert_eq!(
        snapshot["integration_evidence"]["status"]["status"],
        "integrated"
    );
    let alert = orphan_alert(data, id);
    assert_eq!(
        alert["resolution"]["recovery"],
        serde_json::json!({
            "kind": "verify_resolved_trunk",
            "trunk_oid": trunk,
            "action": {"action": "resolve_integrated_as", "reservation_id": id},
        })
    );
    assert_orphan_alert_text(
        &answer,
        &format!(
            "ORPHANED OUTSTANDING: reservation {id} at protected tip {tip} is recoverable_from_branch. Answer it with `cargo-berth resolve {id} --recovered` or `cargo-berth resolve {id} --integrated-as {trunk}` after reviewing the work. Use --recovered after restoring the worktree; for a merged branch, use --integrated-as, since integration target commit {trunk} carries the work."
        ),
    );
}

#[test]
fn an_orphan_whose_work_did_not_land_keeps_the_unproven_alert() {
    let fixture = orphan_alert_fixture();
    let root = fixture.repository.path();
    let trunk = git_stdout(root, &["rev-parse", "HEAD"]);
    let output = run_berth(root, &["board", "--json"]);
    assert_success(&output);
    let answer = json(&output);
    let data = &answer["payload"]["data"];
    let id = &fixture.reservation_id;
    let tip = &fixture.protected_tip;
    let snapshot = board_reservation_snapshot(data, id);
    assert_eq!(snapshot["holder"]["liveness"], "orphaned", "{answer}");
    assert_eq!(snapshot["merge_extent"]["status"], "unavailable");
    assert_ne!(
        snapshot["integration_evidence"]["status"]["status"],
        "integrated"
    );
    assert_eq!(
        orphan_alert(data, id)["resolution"]["recovery"]["kind"],
        "name_carrying_trunk_commit"
    );
    assert_orphan_alert_text(
        &answer,
        &format!(
            "ORPHANED OUTSTANDING: reservation {id} at protected tip {tip} is recoverable_from_branch. Answer it with `cargo-berth resolve {id} --recovered` or `cargo-berth resolve {id} --retire-orphan --why <reason>` or `cargo-berth resolve {id} --abandon --why <reason>` after reviewing the work. The reservation's integration target at {trunk} does not contain protected tip {tip}; --integrated-as needs an integration target commit that carries this work. Use --recovered after restoring the worktree, or --retire-orphan when the work landed where git cannot match it, such as a reworked squash or a branch other than the integration target."
        ),
    );
}

struct OrphanAlertFixture {
    repository:     TempDir,
    reservation_id: String,
    protected_tip:  String,
}

fn orphan_alert_fixture() -> OrphanAlertFixture {
    let repository = initialized_repository();
    let root = repository.path();
    GIT.run(root, ["add", "--force", CONFIGURATION_PATH]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", "configure berth"]);
    let worktrees = tempdir().expect("orphan worktree parent");
    let holder = add_worktree(root, worktrees.path(), "orphan-alert");
    let id = reservation_id(&claim(&holder, "file:src/lib.rs", FIRST_RUN));
    fs::write(holder.join("src/lib.rs"), "pub fn protected_orphan() {}\n")
        .expect("orphan work should write");
    GIT.run(&holder, ["add", "src/lib.rs"]);
    GIT.run_without_hooks(&holder, ["commit", "--quiet", "-m", "orphan work"]);
    let protected_tip = git_stdout(&holder, &["rev-parse", "HEAD"]);
    let checkpoint = run_berth_with_run(&holder, &["release", &id, "--json"], FIRST_RUN);
    assert_reservation_open(&checkpoint);
    assert_eq!(
        json(&checkpoint)["payload"]["data"]["status"],
        "checkpointed"
    );
    fs::remove_dir_all(&holder).expect("orphan checkout should remove");
    GIT.run(root, ["worktree", "prune", "--expire", "now"]);
    OrphanAlertFixture {
        repository,
        reservation_id: id,
        protected_tip,
    }
}

fn orphan_alert<'report>(data: &'report serde_json::Value, id: &str) -> &'report serde_json::Value {
    data["alerts"]["entries"]
        .as_array()
        .expect("board alerts")
        .iter()
        .find(|alert| alert["kind"] == "orphaned_outstanding" && alert["reservation_id"] == id)
        .expect("orphan recovery alert")
}

fn assert_orphan_alert_text(answer: &serde_json::Value, expected: &str) {
    assert!(
        answer["presentation"]["blocks"]
            .as_array()
            .expect("board presentation")
            .iter()
            .filter_map(|block| block["detail"].as_str())
            .flat_map(str::lines)
            .any(|line| line == expected),
        "missing exact orphan guidance {expected:?}: {answer}"
    );
}

#[test]
fn orphan_recoverability_and_each_observed_git_query_are_explicit() {
    let repository = initialized_repository();
    git(
        repository.path(),
        &["add", "--force", ".claude/config/berth.toml"],
    );
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "configure berth"],
    );
    let worktrees = tempdir().expect("worktree directory should exist");
    let orphan_root = add_worktree(repository.path(), worktrees.path(), "orphan-recovery");
    fs::write(orphan_root.join("src/lib.rs"), "pub fn orphaned() {}\n")
        .expect("orphan work should write");
    git(&orphan_root, &["add", "src/lib.rs"]);
    git(&orphan_root, &["commit", "--quiet", "-m", "orphan work"]);
    let reservation = claim(&orphan_root, "file:src/lib.rs", FIRST_RUN);
    let reservation_id = reservation_id(&reservation);
    let released = run_berth_with_run(
        &orphan_root,
        &["release", &reservation_id, "--json"],
        FIRST_RUN,
    );
    assert_reservation_open(&released);
    let protected_tip = json_output(&released)["payload"]["data"]["protected_tip"]
        .as_str()
        .expect("checkpoint should report its protected tip")
        .to_owned();
    fs::remove_dir_all(&orphan_root).expect("orphan worktree should remove");
    git(repository.path(), &["worktree", "prune", "--expire", "now"]);

    let traced = run_board_with_git_trace(repository.path());
    assert!(traced.output.status.success());
    assert_orphan_git_trace(&traced, &protected_tip, &reservation_id);
    let traced_board = json_output(&traced.output);
    assert_eq!(
        traced_board["payload"]["data"]["git_cost"]["trunk_resolution_calls"],
        1
    );
    assert_eq!(
        traced_board["payload"]["data"]["git_cost"]["orphan_recovery_evidence_queries"],
        4
    );
    let trunk_oid = git_stdout(repository.path(), &["rev-parse", "refs/heads/main"]);
    assert_orphan_verdict(
        &traced_board["payload"]["data"],
        "recoverable_from_branch",
        "work_recoverable",
        "recover_with_trunk",
        &trunk_oid,
    );

    git(
        repository.path(),
        &[
            "update-ref",
            "refs/heads/orphan-recovery",
            "refs/heads/main",
        ],
    );
    assert_orphan_verdict(
        &board_data(repository.path()),
        "recoverable_from_protected_tip",
        "work_recoverable",
        "recover_with_trunk",
        &trunk_oid,
    );

    let recorded_head = format!("refs/cargo-berth/heads/{reservation_id}/{protected_tip}");
    git(repository.path(), &["update-ref", "-d", &recorded_head]);
    git(
        repository.path(),
        &[
            "update-ref",
            "-d",
            &format!("refs/cargo-berth/reservations/{reservation_id}"),
        ],
    );
    git(
        repository.path(),
        &["reflog", "expire", "--expire=now", "--all"],
    );
    git(repository.path(), &["gc", "--prune=now"]);
    assert_orphan_verdict(
        &board_data(repository.path()),
        "commit_unavailable",
        "commits_lost",
        "retire_or_abandon",
        &trunk_oid,
    );
}

/// Orphan recovery reuses the batched observations and queries each extra fact once.
fn assert_orphan_git_trace(traced: &TracedBoard, protected_tip: &str, reservation_id: &str) {
    let branch = "rev-parse refs/heads/orphan-recovery".to_owned();
    let retention = format!("rev-parse refs/cargo-berth/reservations/{reservation_id}");
    let branch_ancestry = format!("merge-base --is-ancestor {protected_tip} {protected_tip}");
    let trace = fs::read_to_string(&traced.trace_path).expect("git trace should read");
    assert_eq!(trace.lines().filter(|line| *line == branch).count(), 0);
    let protected_object_query = format!("cat-file -e {protected_tip}^{{commit}}");
    assert_eq!(
        trace
            .lines()
            .filter(|line| *line == protected_object_query)
            .count(),
        0,
        "orphan object availability must reuse the operation's batch reader"
    );
    assert_batched_evidence_and_retention_queries(&trace);
    assert_eq!(trace.lines().filter(|line| *line == retention).count(), 0);
    // The branch still points at the protected tip, and a commit is its own ancestor.
    assert_eq!(
        trace
            .lines()
            .filter(|line| *line == branch_ancestry)
            .count(),
        0
    );
}

fn assert_orphan_verdict(
    data: &serde_json::Value,
    recoverability: &str,
    consequence: &str,
    action: &str,
    trunk_oid: &str,
) {
    let alert = data["alerts"]["entries"]
        .as_array()
        .and_then(|alerts| {
            alerts
                .iter()
                .find(|alert| alert["kind"] == "orphaned_outstanding")
        })
        .expect("orphan alert should render");
    assert_eq!(alert["recoverability"], recoverability);
    assert_eq!(alert["recovery_consequence"], consequence);
    assert_eq!(alert["resolution"]["action"], action);
    if action == "recover_with_trunk" {
        let recovery = &alert["resolution"]["recovery"];
        assert_eq!(recovery["kind"], "name_carrying_trunk_commit");
        assert_eq!(recovery["trunk_oid"], trunk_oid);
        assert_eq!(recovery["action"]["action"], "resolve_integrated_as");
        assert_eq!(
            recovery["action"]["reservation_id"],
            alert["reservation_id"]
        );
    }
    let encoded = alert.to_string();
    if consequence == "commits_lost" {
        assert!(encoded.contains("commits_lost"));
    } else {
        assert!(!encoded.contains("commits_lost"));
    }
}

fn assert_batched_evidence_and_retention_queries(trace: &str) {
    assert_eq!(
        trace
            .lines()
            .filter(|line| line.starts_with("cat-file --batch-check"))
            .count(),
        0
    );
    assert_eq!(
        trace
            .lines()
            .filter(|line| *line == "update-ref --stdin")
            .count(),
        1
    );
}

struct TracedBoard {
    output:     Output,
    trace_path: std::path::PathBuf,
    _directory: TempDir,
}

struct RewrittenReservationFixture {
    repository:       TempDir,
    reservation_id:   String,
    phase_start_head: String,
    protected_tip:    String,
    target:           String,
}

struct RevertedScopedPatchProofFixture {
    reservation:          RewrittenReservationFixture,
    earlier_proof_target: String,
}

struct OutstandingReservationFixture {
    repository:       TempDir,
    reservation_ids:  Vec<String>,
    scopes:           Vec<String>,
    phase_start_head: String,
    target:           String,
}

struct PersistentUnavailableComparisonFixture {
    repository:              TempDir,
    reservation_ids:         Vec<String>,
    unavailable_phase_start: &'static str,
    target:                  String,
}

#[derive(Clone, Copy)]
enum TargetRewrite {
    Equivalent,
    Different,
}

#[derive(Clone, Copy)]
enum ReservationCompletion {
    Outstanding,
    Released,
}

#[derive(Clone, Copy)]
enum ProofSubjectChange {
    Widen,
    Resnapshot,
    ReleaseDispositionReplacement,
}

#[derive(Clone, Copy)]
enum ProofSubjectSimilarity {
    /// Scopes of its own, which no commit in the fixture ever touched.
    Distinct,
    /// Scopes of its own, committed by a protected tip this competitor alone carries.
    ///
    /// A competitor whose protected tip never edited the scopes it claims has an empty scoped
    /// patch, and `compare_scoped_patch` answers an empty patch by comparing scoped content
    /// instead -- which for a path no commit ever created reports the competitor integrated.
    /// Tests that need the competitor only to spend the comparison budget want a verdict that
    /// does not turn on that, so this variant gives it a real change to protect.
    DistinctCommittedScope,
    /// The subject's own scopes, so both share one proof subject.
    Duplicate,
}

struct OrderedFixture {
    repository:       TempDir,
    worktrees:        TempDir,
    predecessor_root: PathBuf,
    successor_root:   PathBuf,
    predecessor_id:   String,
    successor_id:     String,
}

/// A board holding one released reservation for each of the four durable release dispositions.
struct ReleasedDispositionFixture {
    repository:            TempDir,
    integrated:            ReleasedDisposition,
    rewritten_integration: ReleasedDisposition,
    abandoned:             ReleasedDisposition,
    retired_orphan:        ReleasedDisposition,
}

/// One released reservation together with the disposition it was released under.
struct ReleasedDisposition {
    reservation_id: String,
    kind:           &'static str,
    evidence:       ReleaseEvidence,
}

/// What a release disposition leaves behind for a later trunk rewrite to reinterpret.
enum ReleaseEvidence {
    /// The release rests on recorded integration evidence, which a trunk rewrite restates.
    RecordedIntegration,
    /// The release rests on a stated reason, which no trunk rewrite can reach.
    StatedReason,
}

/// Release four reservations over one trunk commit, one under each durable disposition.
///
/// The CLI records git-backed terminal dispositions only after a real merge. Direct journal facts
/// let the model test cover all four durable variants without coupling it to gate I/O.
fn released_disposition_fixture() -> ReleasedDispositionFixture {
    let repository = initialized_repository();
    // Four reservations in one worktree, so one run owns them all. Each is released under a
    // different disposition below, and the disposition is what this fixture is for.
    let reservation_ids = (0..4)
        .map(|index| {
            reservation_id(&claim(
                repository.path(),
                &format!("file:release-{index}.rs"),
                FIRST_RUN,
            ))
        })
        .collect::<Vec<_>>();
    let trunk_oid = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    for reservation_id in &reservation_ids[..2] {
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "checkpoint",
                "reservation_id": reservation_id,
                "protected_tip": trunk_oid,
                "trunk_snapshot": trunk_oid,
            }),
        );
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "evidence_revalidated",
                "reservation_id": reservation_id,
                "status": {"status": "integrated", "trunk_oid": trunk_oid},
                "edit_blocking_status": "clear",
            }),
        );
    }
    let releases = [
        (
            ReleasedDisposition {
                reservation_id: reservation_ids[0].clone(),
                kind:           "integrated",
                evidence:       ReleaseEvidence::RecordedIntegration,
            },
            serde_json::json!({"kind": "integrated"}),
        ),
        (
            ReleasedDisposition {
                reservation_id: reservation_ids[1].clone(),
                kind:           "rewritten_integration",
                evidence:       ReleaseEvidence::RecordedIntegration,
            },
            serde_json::json!({"kind": "rewritten_integration", "evidence": trunk_oid}),
        ),
        (
            ReleasedDisposition {
                reservation_id: reservation_ids[2].clone(),
                kind:           "abandoned",
                evidence:       ReleaseEvidence::StatedReason,
            },
            serde_json::json!({"kind": "abandoned", "evidence": "discarded deliberately"}),
        ),
        (
            ReleasedDisposition {
                reservation_id: reservation_ids[3].clone(),
                kind:           "retired_orphan",
                evidence:       ReleaseEvidence::StatedReason,
            },
            serde_json::json!({"kind": "retired_orphan", "evidence": "retired after review"}),
        ),
    ];
    for (released, disposition) in &releases {
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "release",
                "reservation_id": released.reservation_id,
                "disposition": disposition,
            }),
        );
    }
    let [integrated, rewritten_integration, abandoned, retired_orphan] =
        releases.map(|(released, _)| released);
    ReleasedDispositionFixture {
        repository,
        integrated,
        rewritten_integration,
        abandoned,
        retired_orphan,
    }
}

/// Prove one released reservation reached the resolved audit under its own disposition.
#[track_caller]
fn assert_release_disposition_recorded(data: &serde_json::Value, released: &ReleasedDisposition) {
    let snapshot = board_reservation_snapshot(data, &released.reservation_id);
    assert_eq!(
        snapshot["lifecycle"]["disposition"]["kind"], released.kind,
        "{} should be recorded under its own disposition",
        released.kind
    );
    if matches!(released.evidence, ReleaseEvidence::RecordedIntegration) {
        assert_eq!(
            snapshot["integration_evidence"]["status"]["status"], "integrated",
            "{} should rest on recorded integration evidence",
            released.kind
        );
    }
}

/// Prove one released reservation stays resolved and unblocking once trunk is rewritten.
#[track_caller]
fn assert_release_disposition_survives_rewrite(
    data: &serde_json::Value,
    released: &ReleasedDisposition,
) {
    let snapshot = board_reservation_snapshot(data, &released.reservation_id);
    assert_eq!(
        snapshot["lifecycle"]["disposition"]["kind"], released.kind,
        "{} should keep its disposition across a trunk rewrite",
        released.kind
    );
    assert_eq!(
        snapshot["visibility"], "resolved_audit",
        "{} should stay in the resolved audit",
        released.kind
    );
    assert_eq!(
        snapshot["edit_blocking_status"], "clear",
        "{} should block no edit",
        released.kind
    );
    if matches!(released.evidence, ReleaseEvidence::RecordedIntegration) {
        assert_eq!(
            snapshot["integration_evidence"]["status"]["status"], "trunk_rewritten",
            "{} should restate its integration evidence as rewritten",
            released.kind
        );
    }
}

fn persistent_unavailable_comparison_fixture() -> PersistentUnavailableComparisonFixture {
    let repository = initialized_repository();
    let base = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    let scopes = [
        "src/unavailable.rs".to_owned(),
        "src/available-1.rs".to_owned(),
        "src/available-2.rs".to_owned(),
    ];
    let reservation_ids = scopes
        .iter()
        .map(|scope| {
            reservation_id(&claim(
                repository.path(),
                &format!("file:{scope}"),
                FIRST_RUN,
            ))
        })
        .collect::<Vec<_>>();
    let unavailable_phase_start = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "resnapshot",
            "reservation_id": reservation_ids[0],
            "snapshot": {
                "stage": "active",
                "claim_snapshot": unavailable_phase_start,
            },
        }),
    );
    for scope in &scopes {
        fs::write(
            repository.path().join(scope),
            format!("pub fn {}() {{}}\n", fixture_function_name(scope)),
        )
        .expect("protected source should write");
    }
    git(repository.path(), &["add", "src"]);
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "protected identity",
        ],
    );
    let protected_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    git(
        repository.path(),
        &[
            "update-ref",
            "refs/heads/unavailable-fixture",
            &protected_tip,
        ],
    );
    for reservation_id in &reservation_ids {
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "checkpoint",
                "reservation_id": reservation_id,
                "protected_tip": protected_tip,
                "trunk_snapshot": base,
            }),
        );
    }
    git(
        repository.path(),
        &["-c", "core.hooksPath=/dev/null", "reset", "--hard", &base],
    );
    let target = commit_unprotected_target(repository.path());
    PersistentUnavailableComparisonFixture {
        repository,
        reservation_ids,
        unavailable_phase_start,
        target,
    }
}

fn commit_unprotected_target(repository_root: &Path) -> String {
    fs::write(
        repository_root.join("src/target.rs"),
        "pub fn target() {}\n",
    )
    .expect("target source should write");
    git(repository_root, &["add", "src/target.rs"]);
    git(
        repository_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "target without protected content",
        ],
    );
    git_stdout(repository_root, &["rev-parse", "HEAD"])
}

fn assert_available_subjects_compared(fixture: &PersistentUnavailableComparisonFixture) {
    let comparisons = journal_events(
        fixture.repository.path(),
        "scoped_patch_equivalence_checked",
    );
    let compared_reservations = comparisons
        .into_iter()
        .filter(|record| record["target"] == fixture.target)
        .map(|record| {
            record["reservation_id"]
                .as_str()
                .expect("comparison should identify its reservation")
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        compared_reservations.len(),
        fixture.reservation_ids.len() - 1
    );
    for reservation_id in &fixture.reservation_ids[1..] {
        assert!(compared_reservations.contains(reservation_id));
    }
}

fn assert_proof_subject_change_rechecks(
    fixture: &RewrittenReservationFixture,
    target_rewrite: TargetRewrite,
    proof_subject_change: ProofSubjectChange,
) {
    let warm = run_board_with_git_trace(fixture.repository.path());
    assert!(warm.output.status.success());
    assert_eq!(
        scoped_patch_comparison_attempts(&warm, &fixture.phase_start_head, &fixture.target),
        1
    );
    assert_eq!(
        journal_operation_count(
            fixture.repository.path(),
            "scoped_patch_equivalence_checked"
        ),
        1
    );

    match proof_subject_change {
        ProofSubjectChange::Widen => append_journal_operation(
            fixture.repository.path(),
            &serde_json::json!({
                "op": "widen",
                "reservation_id": fixture.reservation_id,
                "added_scopes": [{"path": "src/extra.rs", "kind": "file"}],
                "cause": {"kind": "explicit", "reason": "include the companion source"},
                "authorization": {"kind": "no_conflict"},
                "edit_blocking_status": "clear",
            }),
        ),
        ProofSubjectChange::Resnapshot => append_journal_operation(
            fixture.repository.path(),
            &serde_json::json!({
                "op": "resnapshot",
                "reservation_id": fixture.reservation_id,
                "snapshot": {
                    "stage": "outstanding",
                    "protected_tip": fixture.protected_tip,
                    "trunk_oid": fixture.protected_tip,
                },
            }),
        ),
        ProofSubjectChange::ReleaseDispositionReplacement => append_journal_operation(
            fixture.repository.path(),
            &serde_json::json!({
                "op": "replace_release_disposition",
                "reservation_id": fixture.reservation_id,
                "superseded": {"kind": "integrated"},
                "replacement": {
                    "kind": "rewritten_integration",
                    "evidence": fixture.protected_tip,
                },
            }),
        ),
    };

    let rechecked = run_board_with_git_trace(fixture.repository.path());
    assert!(
        rechecked.output.status.success(),
        "{}",
        String::from_utf8_lossy(&rechecked.output.stdout)
    );
    let witness_replacement = matches!(
        proof_subject_change,
        ProofSubjectChange::ReleaseDispositionReplacement
    );
    assert_eq!(
        scoped_patch_comparison_attempts(&rechecked, &fixture.phase_start_head, &fixture.target,),
        usize::from(!witness_replacement)
    );
    let expected_status = match (target_rewrite, witness_replacement) {
        (TargetRewrite::Equivalent, false) => "not_integrated",
        (TargetRewrite::Different, _) | (TargetRewrite::Equivalent, true) => "trunk_rewritten",
    };
    assert_eq!(
        board_reservation_snapshot(
            &json_output(&rechecked.output)["payload"]["data"],
            &fixture.reservation_id,
        )["integration_evidence"]["status"]["status"],
        expected_status
    );
    assert_eq!(
        journal_operation_count(
            fixture.repository.path(),
            "scoped_patch_equivalence_checked"
        ),
        1 + usize::from(!witness_replacement)
    );
}

fn rewritten_reservation_fixture(
    target_rewrite: TargetRewrite,
    reservation_completion: ReservationCompletion,
) -> RewrittenReservationFixture {
    let template = match target_rewrite {
        TargetRewrite::Equivalent => EQUIVALENT_TARGET,
        TargetRewrite::Different => DIFFERENT_TARGET,
    };
    let repository = template.instantiate();
    let state: proof_subject_templates::RewrittenTargetState = serde_json::from_slice(
        &fs::read(repository.path().join(STATE)).expect("proof state should read"),
    )
    .expect("proof state should decode");
    if matches!(reservation_completion, ReservationCompletion::Released) {
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "release",
                "reservation_id": state.reservation_id,
                "disposition": {"kind": "integrated"},
            }),
        );
    }
    RewrittenReservationFixture {
        repository,
        reservation_id: state.reservation_id,
        phase_start_head: state.phase_start_head,
        protected_tip: state.protected_tip,
        target: state.target,
    }
}

fn reverted_scoped_patch_proof_fixture() -> RevertedScopedPatchProofFixture {
    let repository = initialized_repository();
    let phase_start_head = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    let reservation_id = reservation_id(&claim(repository.path(), "file:src/lib.rs", FIRST_RUN));
    fs::write(
        repository.path().join("src/lib.rs"),
        "pub fn protected() {}\n",
    )
    .expect("protected source should write");
    git(repository.path(), &["add", "src/lib.rs"]);
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "protected side-branch tip",
        ],
    );
    let protected_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    append_outstanding_ancestor_evidence(repository.path(), &reservation_id, &protected_tip);
    git(
        repository.path(),
        &[
            "update-ref",
            "refs/heads/protected-scoped-patch-proof",
            &protected_tip,
        ],
    );
    let earlier_proof_target = commit_library_target_from_base(
        repository.path(),
        &phase_start_head,
        "pub fn protected() {}\n",
        "equivalent proof target",
    );
    // Keep the old phase subject available for the deliberately stale comparison record.
    dirty_source(repository.path(), "src/lib.rs");
    let warmed = run_board_with_git_trace(repository.path());
    assert!(
        warmed.output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&warmed.output.stdout),
        String::from_utf8_lossy(&warmed.output.stderr)
    );
    let warmed_board = json_output(&warmed.output);
    let warmed_status = &board_reservation_snapshot(
        &warmed_board["payload"]["data"],
        &reservation_id,
    )["integration_evidence"]["status"];
    assert_eq!(warmed_status["status"], "not_integrated");
    let verdicts = reservation_verdicts(repository.path(), &reservation_id);
    let verdict = verdicts
        .last()
        .expect("committed-work proof should be retained");
    assert_eq!(verdict["verdict"], "integrated");
    assert_eq!(verdict["target"], earlier_proof_target);
    // Older ledgers could retain this proof as integrated despite dirty own paths. A deferred
    // comparison must preserve that historical record without certifying the current extent.
    append_journal_operation(
        repository.path(),
        &serde_json::json!({
            "op": "evidence_revalidated",
            "reservation_id": reservation_id,
            "status": {
                "status": "integrated",
                "trunk_oid": earlier_proof_target,
                "proof": "scoped_patch_equivalent",
            },
            "edit_blocking_status": "clear",
        }),
    );

    let target = commit_library_target_from_base(
        repository.path(),
        &phase_start_head,
        "pub fn replacement() {}\n",
        "reverted scoped content target",
    );
    let current_target_source = git_stdout(
        repository.path(),
        &["show", &format!("{target}:src/lib.rs")],
    );
    assert_eq!(current_target_source, "pub fn replacement() {}");

    RevertedScopedPatchProofFixture {
        reservation: RewrittenReservationFixture {
            repository,
            reservation_id,
            phase_start_head,
            protected_tip,
            target,
        },
        earlier_proof_target,
    }
}

fn append_outstanding_ancestor_evidence(
    repository_root: &Path,
    reservation_id: &str,
    protected_tip: &str,
) {
    append_journal_operation(
        repository_root,
        &serde_json::json!({
            "op": "checkpoint",
            "reservation_id": reservation_id,
            "protected_tip": protected_tip,
            "trunk_snapshot": protected_tip,
        }),
    );
    append_journal_operation(
        repository_root,
        &serde_json::json!({
            "op": "evidence_revalidated",
            "reservation_id": reservation_id,
            "status": {
                "status": "integrated",
                "trunk_oid": protected_tip,
                "proof": "protected_tip_ancestor",
            },
            "edit_blocking_status": "clear",
        }),
    );
}

fn commit_library_target_from_base(
    repository_root: &Path,
    phase_start_head: &str,
    source: &str,
    message: &str,
) -> String {
    GIT.commit_library_target_from_base(repository_root, phase_start_head, source, message)
}

fn warmed_ancestor_proof_after_trunk_rewrite() -> (
    RewrittenReservationFixture,
    prepared_lock_tests::AncestorProofCommits,
) {
    let repository = prepared_lock_tests::ANCESTOR_CHECKPOINT.instantiate();
    let info: prepared_lock_tests::ReleasedProofHistory<prepared_lock_tests::AncestorProofCommits> =
        prepared_lock_tests::read_history(repository.path())
            .expect("prepared proof history should read");
    let phase_start_head = info.phase_start_head;
    let reservation_id = info.reservation_id;
    let protected_tip = info.protected_tip;
    let warmed = run_board_with_git_trace(repository.path());
    assert!(
        warmed.output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&warmed.output.stdout),
        String::from_utf8_lossy(&warmed.output.stderr)
    );
    let warmed_board = json_output(&warmed.output);
    assert_eq!(
        board_reservation_snapshot(&warmed_board["payload"]["data"], &reservation_id)["integration_evidence"]
            ["status"]["proof"],
        "protected_tip_ancestor",
        "{warmed_board}"
    );
    assert_eq!(
        board_reservation_snapshot(&warmed_board["payload"]["data"], &reservation_id)["lifecycle"]
            ["stage"],
        "released",
        "ordinary reconciliation should settle the reachable checkpoint"
    );
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "rewritten ancestor target",
        ],
    );
    let target = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    (
        RewrittenReservationFixture {
            repository,
            reservation_id,
            phase_start_head,
            protected_tip,
            target,
        },
        info.commits,
    )
}

fn lost_integration_evidence_alert<'board>(
    data: &'board serde_json::Value,
    reservation_id: &str,
) -> Option<&'board serde_json::Value> {
    data["alerts"]["entries"].as_array().and_then(|alerts| {
        alerts.iter().find(|alert| {
            alert["kind"] == "lost_integration_evidence"
                && alert["reservation_id"] == reservation_id
        })
    })
}

/// Restore a released reservation and verify its content proof before selecting the amended target.
fn warmed_scoped_patch_proof_after_release() -> (
    RewrittenReservationFixture,
    prepared_lock_tests::ContentProofCommits,
) {
    let repository = prepared_lock_tests::CONTENT_CHECKPOINT.instantiate();
    let info: prepared_lock_tests::ReleasedProofHistory<prepared_lock_tests::ContentProofCommits> =
        prepared_lock_tests::read_history(repository.path())
            .expect("prepared proof history should read");
    let phase_start_head = info.phase_start_head;
    let reservation_id = info.reservation_id;
    let protected_tip = info.protected_tip;
    let released = run_board_with_git_trace(repository.path());
    assert!(
        released.output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&released.output.stdout),
        String::from_utf8_lossy(&released.output.stderr)
    );
    let released_board = json_output(&released.output);
    assert_eq!(
        board_reservation_snapshot(&released_board["payload"]["data"], &reservation_id)["lifecycle"]
            ["stage"],
        "released",
        "ordinary reconciliation should settle the reachable checkpoint"
    );

    // The prepared target holds equivalent content outside the protected tip's history.
    // The live board command verifies the content proof.
    let warmed_target = info.commits.warmed_target.clone();
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "reset",
            "--hard",
            &warmed_target,
        ],
    );
    let warmed = run_board_with_git_trace(repository.path());
    assert!(warmed.output.status.success());
    let warmed_board = json_output(&warmed.output);
    let warmed_status = &board_reservation_snapshot(
        &warmed_board["payload"]["data"],
        &reservation_id,
    )["integration_evidence"]["status"];
    assert_eq!(warmed_status["status"], "integrated");
    assert_eq!(warmed_status["proof"], "scoped_patch_equivalent");
    assert_eq!(warmed_status["trunk_oid"], warmed_target);

    let target = info.commits.amended_target.clone();
    git(
        repository.path(),
        &["-c", "core.hooksPath=/dev/null", "reset", "--hard", &target],
    );
    assert_ne!(target, warmed_target);
    (
        RewrittenReservationFixture {
            repository,
            reservation_id,
            phase_start_head,
            protected_tip,
            target,
        },
        info.commits,
    )
}

fn reachable_outstanding_reservations_fixture(
    reservation_count: usize,
) -> OutstandingReservationFixture {
    let repository = initialized_repository();
    // Retain coverage for configurations left untracked by pre-upgrade init.
    fs::remove_file(repository.path().join(".git/info/exclude"))
        .expect("configuration exclude should remove for the legacy fixture");
    let phase_start_head = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    let scopes = (0..reservation_count)
        .map(|index| format!("src/reachable-{index}.rs"))
        .collect::<Vec<_>>();
    let reservation_ids = scopes
        .iter()
        .map(|scope| {
            reservation_id(&claim(
                repository.path(),
                &format!("file:{scope}"),
                FIRST_RUN,
            ))
        })
        .collect::<Vec<_>>();
    for scope in &scopes {
        fs::write(
            repository.path().join(scope),
            format!("pub fn {}() {{}}\n", fixture_function_name(scope)),
        )
        .expect("reachable source should write");
    }
    git(repository.path(), &["add", "src"]);
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "reachable protected tips",
        ],
    );
    let target = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    for reservation_id in &reservation_ids {
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "checkpoint",
                "reservation_id": reservation_id,
                "protected_tip": target,
                "trunk_snapshot": phase_start_head,
            }),
        );
    }
    OutstandingReservationFixture {
        repository,
        reservation_ids,
        scopes,
        phase_start_head,
        target,
    }
}

fn comparison_reservations_without_retained_verdicts_fixture(
    reservation_count: usize,
) -> OutstandingReservationFixture {
    let repository = initialized_repository();
    let phase_start_head = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    let scopes = (0..reservation_count)
        .map(|index| format!("src/without-retained-verdict-{index}.rs"))
        .collect::<Vec<_>>();
    let reservation_ids = scopes
        .iter()
        .map(|scope| {
            reservation_id(&claim(
                repository.path(),
                &format!("file:{scope}"),
                FIRST_RUN,
            ))
        })
        .collect::<Vec<_>>();
    for scope in &scopes {
        fs::write(
            repository.path().join(scope),
            format!("pub fn {}() {{}}\n", fixture_function_name(scope)),
        )
        .expect("protected source without a retained verdict should write");
    }
    git(repository.path(), &["add", "src"]);
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "protected content without a retained verdict",
        ],
    );
    let protected_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    git(
        repository.path(),
        &["update-ref", "refs/heads/protected-fixture", &protected_tip],
    );
    for reservation_id in &reservation_ids {
        append_journal_operation(
            repository.path(),
            &serde_json::json!({
                "op": "checkpoint",
                "reservation_id": reservation_id,
                "protected_tip": protected_tip,
                "trunk_snapshot": phase_start_head,
            }),
        );
    }
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "reset",
            "--hard",
            &phase_start_head,
        ],
    );
    fs::write(
        repository.path().join("src/target.rs"),
        "pub fn target() {}\n",
    )
    .expect("target source should write");
    git(repository.path(), &["add", "src/target.rs"]);
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "target without protected content",
        ],
    );
    let target = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    OutstandingReservationFixture {
        repository,
        reservation_ids,
        scopes,
        phase_start_head,
        target,
    }
}

fn fixture_function_name(scope: &str) -> String { scope.replace(['/', '-', '.'], "_") }

fn merge_base_ancestor_invocations(traced_board: &TracedBoard) -> usize {
    fs::read_to_string(&traced_board.trace_path)
        .expect("git trace should read")
        .lines()
        .filter(|line| line.starts_with("merge-base --is-ancestor "))
        .count()
}

fn scoped_patch_comparison_attempts(
    traced_board: &TracedBoard,
    phase_start_head: &str,
    target: &str,
) -> usize {
    scoped_patch_comparison_lines(traced_board, phase_start_head, target).len()
}

/// Assert the pass left the journal free of both an attempt and a verdict for this reservation.
///
/// A rejection only the deferred comparison could have reached is a conclusion nothing drew, and
/// the next reconciliation reads such a row back as settled evidence.
fn assert_comparison_unrecorded(
    reservation: &RewrittenReservationFixture,
    attempts_before: usize,
    verdicts_before: usize,
) {
    assert_eq!(
        journal_operation_count_for_reservation(
            reservation.repository.path(),
            "scoped_patch_comparison_attempted",
            &reservation.reservation_id,
        ),
        attempts_before
    );
    assert_eq!(
        journal_operation_count_for_reservation(
            reservation.repository.path(),
            "scoped_patch_equivalence_checked",
            &reservation.reservation_id,
        ),
        verdicts_before
    );
}

/// Count only the comparisons this proof subject ran.
///
/// A fabricated competitor copies the subject's `phase_start_head`, so its own comparison carries
/// the same `^phase_start` exclusion and [`scoped_patch_comparison_attempts`] counts it too. The
/// protected tip is what separates the two subjects.
fn subject_scoped_patch_comparison_attempts(
    traced_board: &TracedBoard,
    phase_start_head: &str,
    protected_tip: &str,
    target: &str,
) -> usize {
    scoped_patch_comparison_lines(traced_board, phase_start_head, target)
        .iter()
        .filter(|line| line.contains(protected_tip))
        .count()
}

fn scoped_patch_comparison_lines(
    traced_board: &TracedBoard,
    phase_start_head: &str,
    target: &str,
) -> Vec<String> {
    let merge_base_query = format!("merge-base {phase_start_head} {target}");
    let excluded_phase_start = format!("^{phase_start_head}");
    fs::read_to_string(&traced_board.trace_path)
        .expect("git trace should read")
        .lines()
        .filter(|line| {
            *line == merge_base_query
                || (line.starts_with("rev-list --cherry-mark --left-right ")
                    && !line
                        .split_whitespace()
                        .any(|argument| argument == "--right-only")
                    && line
                        .split_whitespace()
                        .any(|argument| argument == excluded_phase_start)
                    && line.contains(target))
        })
        .map(str::to_owned)
        .collect()
}

fn append_released_reservations(
    fixture: &RewrittenReservationFixture,
    additional_reservations: usize,
    proof_subject_similarity: ProofSubjectSimilarity,
) -> Vec<String> {
    append_comparison_reservations(
        fixture,
        additional_reservations,
        proof_subject_similarity,
        ReservationCompletion::Released,
    )
}

/// Duplicate a subject's lifecycle context while optionally varying its protected scopes.
fn append_comparison_reservations(
    fixture: &RewrittenReservationFixture,
    additional_reservations: usize,
    proof_subject_similarity: ProofSubjectSimilarity,
    completion: ReservationCompletion,
) -> Vec<String> {
    let claim = comparison_claim(fixture);
    let mut reservation_ids = Vec::new();
    for reservation_index in 0..additional_reservations {
        let reservation_id = uuid::Uuid::now_v7().to_string();
        reservation_ids.push(reservation_id.clone());
        let distinct_scope_path = format!("src/distinct-{reservation_index}.rs");
        let (scopes, protected_tip) = match proof_subject_similarity {
            ProofSubjectSimilarity::Distinct => (
                serde_json::json!([{"path": distinct_scope_path, "kind": "file"}]),
                fixture.protected_tip.clone(),
            ),
            ProofSubjectSimilarity::DistinctCommittedScope => (
                serde_json::json!([{"path": distinct_scope_path, "kind": "file"}]),
                commit_competitor_scope(
                    fixture.repository.path(),
                    &distinct_scope_path,
                    &fixture.phase_start_head,
                    reservation_index,
                ),
            ),
            ProofSubjectSimilarity::Duplicate => {
                (claim["scopes"].clone(), fixture.protected_tip.clone())
            },
        };
        append_comparison_reservation(
            fixture,
            &claim,
            &reservation_id,
            &scopes,
            &protected_tip,
            completion,
        );
    }
    reservation_ids
}

fn append_prepared_released_competitor(
    fixture: &RewrittenReservationFixture,
    protected_tip: &str,
) -> Vec<String> {
    let claim = comparison_claim(fixture);
    let reservation_id = uuid::Uuid::now_v7().to_string();
    let scopes = serde_json::json!([{"path": "src/distinct-0.rs", "kind": "file"}]);
    append_comparison_reservation(
        fixture,
        &claim,
        &reservation_id,
        &scopes,
        protected_tip,
        ReservationCompletion::Released,
    );
    vec![reservation_id]
}

fn comparison_claim(fixture: &RewrittenReservationFixture) -> serde_json::Value {
    journal_events(fixture.repository.path(), "claim")
        .into_iter()
        .next()
        .expect("fixture should contain a claim")
}

fn append_comparison_reservation(
    fixture: &RewrittenReservationFixture,
    claim: &serde_json::Value,
    reservation_id: &str,
    scopes: &serde_json::Value,
    protected_tip: &str,
    completion: ReservationCompletion,
) {
    append_journal_operation(
        fixture.repository.path(),
        &serde_json::json!({
            "op": "claim",
            "reservation_id": reservation_id,
            "scopes": scopes,
            "source": claim["source"],
            "purpose": claim["purpose"],
            "trunk_at_claim": claim["trunk_at_claim"],
            "head_snapshot": claim["head_snapshot"],
            "phase_start_head": claim["phase_start_head"],
            "worktree_root": claim["worktree_root"],
            "worktree_administrative_locator": claim["worktree_administrative_locator"],
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": claim["coordination_identity_provenance"],
        }),
    );
    append_journal_operation(
        fixture.repository.path(),
        &serde_json::json!({
            "op": "checkpoint",
            "reservation_id": reservation_id,
            "protected_tip": protected_tip,
            "trunk_snapshot": match completion {
                ReservationCompletion::Outstanding => fixture.phase_start_head.as_str(),
                ReservationCompletion::Released => protected_tip,
            },
        }),
    );
    if matches!(completion, ReservationCompletion::Outstanding) {
        return;
    }
    append_journal_operation(
        fixture.repository.path(),
        &serde_json::json!({
            "op": "evidence_revalidated",
            "reservation_id": reservation_id,
            "status": {
                "status": "integrated",
                "trunk_oid": protected_tip,
                "proof": "protected_tip_ancestor",
            },
            "edit_blocking_status": "clear",
        }),
    );
    append_journal_operation(
        fixture.repository.path(),
        &serde_json::json!({
            "op": "release",
            "reservation_id": reservation_id,
            "disposition": {"kind": "integrated"},
        }),
    );
}

/// Commit a competitor's claimed path on a branch of its own and return that commit.
///
/// The commit branches from the phase start, so it is no ancestor of the rewritten trunk and the
/// content it adds is nowhere in it. `compare_scoped_patch` therefore answers `Different` for this
/// competitor whichever reservation spends the comparison budget, which is what keeps it a
/// competitor rather than a second subject under test.
///
/// Every step runs against a temporary index, so `HEAD`, the repository's own index and the
/// working tree are all left as the caller had them -- one of these fixtures dirties a source file
/// before appending its competitor, and a checkout would refuse to run over it.
fn commit_competitor_scope(
    repository_root: &Path,
    scope_path: &str,
    phase_start_head: &str,
    reservation_index: usize,
) -> String {
    GIT.commit_competitor_scope(
        repository_root,
        scope_path,
        phase_start_head,
        reservation_index,
    )
}

fn append_scoped_patch_attempt(repository_root: &Path, reservation_id: &str, target: &str) {
    append_journal_operation(
        repository_root,
        &serde_json::json!({
            "op": "scoped_patch_comparison_attempted",
            "reservation_id": reservation_id,
            "subject": 1,
            "target": target,
        }),
    );
}

fn append_scoped_patch_equivalence_evidence(
    repository_root: &Path,
    reservation_id: &str,
    target: &str,
) {
    append_journal_operation(
        repository_root,
        &serde_json::json!({
            "op": "evidence_revalidated",
            "reservation_id": reservation_id,
            "status": {
                "status": "integrated",
                "trunk_oid": target,
                "proof": "scoped_patch_equivalent",
            },
            "edit_blocking_status": "clear",
        }),
    );
}

fn scoped_patch_git_argv(
    traced_board: &TracedBoard,
    phase_start_head: &str,
    protected_tip: &str,
    target: &str,
) -> Vec<String> {
    fs::read_to_string(&traced_board.trace_path)
        .expect("git trace should read")
        .lines()
        .filter(|line| {
            matches!(
                line.split_whitespace().next(),
                Some(
                    "cat-file"
                        | "merge-base"
                        | "diff"
                        | "log"
                        | "rev-list"
                        | "read-tree"
                        | "update-index"
                        | "write-tree"
                        | "merge-tree"
                )
            ) && (line.starts_with("cat-file --batch-check=")
                || line.contains(phase_start_head)
                || line.contains(protected_tip)
                || line.contains(target)
                || matches!(
                    line.split_whitespace().next(),
                    Some("update-index" | "write-tree")
                ))
        })
        .map(str::to_owned)
        .collect()
}

fn canonical_git_command_sequence(invocations: &[String]) -> Vec<&str> {
    let mut commands = invocations
        .iter()
        .filter_map(|line| line.split_whitespace().next())
        .collect::<Vec<_>>();
    commands.sort_unstable();
    commands
}

fn ordered_fixture() -> OrderedFixture { ordered_fixture_from(board_templates::ORDERED_HOLDERS) }

fn ordered_fixture_from(template: LedgerTemplate) -> OrderedFixture {
    let worktrees = tempdir().expect("worktree directory should exist");
    let repository = template.instantiate_with_external_worktrees(worktrees.path());
    let state: board_templates::OrderedHolders = serde_json::from_slice(
        &fs::read(repository.path().join(STATE)).expect("ordered identities should read"),
    )
    .expect("ordered identities should decode");
    let parent = fs::canonicalize(worktrees.path()).expect("ordered worktrees should resolve");
    OrderedFixture {
        repository,
        worktrees,
        predecessor_root: parent.join("predecessor"),
        successor_root: parent.join("successor"),
        predecessor_id: state.predecessor_id,
        successor_id: state.successor_id,
    }
}

#[test]
fn first_equivalence_settlement_retains_the_witness_for_a_nonterminal_successor() {
    let fixture = ordered_fixture();
    checkpoint_predecessor(&fixture);
    let checkpoint = git_stdout(&fixture.predecessor_root, &["rev-parse", "HEAD"]);
    let retention_ref = format!("refs/cargo-berth/reservations/{}", fixture.predecessor_id);
    assert_eq!(
        git_stdout(fixture.repository.path(), &["rev-parse", &retention_ref]),
        checkpoint
    );
    fs::write(
        fixture.repository.path().join("src/lib.rs"),
        "pub fn predecessor() {}\n",
    )
    .expect("equivalent trunk source should write");
    git(fixture.repository.path(), &["add", "src/lib.rs"]);
    git(
        fixture.repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "equivalent trunk witness",
        ],
    );
    let witness = git_stdout(fixture.repository.path(), &["rev-parse", "HEAD"]);
    assert_ne!(checkpoint, witness);

    let settled = board_data(fixture.repository.path());
    assert_eq!(
        journal_operation_count_for_reservation(
            fixture.repository.path(),
            "release",
            &fixture.predecessor_id
        ),
        1,
        "{settled}"
    );
    assert_eq!(
        journal_operation_count_for_reservation(
            fixture.repository.path(),
            "release",
            &fixture.successor_id
        ),
        0
    );
    assert_eq!(
        git_stdout(fixture.repository.path(), &["rev-parse", &retention_ref]),
        witness
    );
    // No further berth pass repairs retention before the only trunk reference disappears.
    git(
        fixture.repository.path(),
        &["-c", "core.hooksPath=/dev/null", "reset", "--hard", "HEAD^"],
    );
    git(
        fixture.repository.path(),
        &["reflog", "expire", "--expire=now", "--all"],
    );
    git(fixture.repository.path(), &["gc", "--prune=now"]);
    assert_eq!(
        git_stdout(
            fixture.repository.path(),
            &["rev-parse", &format!("{retention_ref}^{{commit}}")]
        ),
        witness
    );
}

fn checkpoint_predecessor(fixture: &OrderedFixture) {
    fs::write(
        fixture.predecessor_root.join("src/lib.rs"),
        "pub fn predecessor() {}\n",
    )
    .expect("predecessor source should write");
    git(&fixture.predecessor_root, &["add", "src/lib.rs"]);
    git(
        &fixture.predecessor_root,
        &["commit", "--quiet", "-m", "predecessor work"],
    );
    let released = run_berth_with_run(
        &fixture.predecessor_root,
        &["release", &fixture.predecessor_id, "--json"],
        FIRST_RUN,
    );
    assert_reservation_open(&released);
}

fn run_board_with_git_trace(repository_root: &Path) -> TracedBoard {
    let directory = fixture_tempdir("board-trace-");
    let trace_path = directory.path().join("trace");
    let mut command = berth_command(BERTH_EXECUTABLE);
    command
        .args(["board", "--json"])
        .current_dir(repository_root);
    let output = capture_git_trace(&mut command, &trace_path)
        .expect("board should run with native Git tracing");
    TracedBoard {
        output,
        trace_path,
        _directory: directory,
    }
}

/// Run a board process with a traceable, narrowly injected Git failure.
fn run_board_with_git_wrapper(repository_root: &Path, wrapper: &str) -> TracedBoard {
    run_berth_with_git_wrapper(repository_root, &["board", "--json"], wrapper)
}

fn run_berth_with_git_wrapper(
    repository_root: &Path,
    arguments: &[&str],
    wrapper: &str,
) -> TracedBoard {
    let directory = fixture_tempdir("board-wrapper-");
    let wrapper_path = directory.path().join(GIT_BINARY);
    let trace_path = directory.path().join("trace");
    DirectorySnapshot::write_shared_shell_script(&wrapper_path, wrapper);
    let original_path = std::env::var_os("PATH").expect("PATH should exist");
    let wrapped_path = std::env::join_paths(
        std::iter::once(directory.path().to_path_buf())
            .chain(std::env::split_paths(&original_path)),
    )
    .expect("wrapped PATH should join");
    let output = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env("PATH", wrapped_path)
        .env(REAL_GIT_ENVIRONMENT, git_binary())
        .env(TRACE_ENVIRONMENT, &trace_path)
        .output()
        .expect("board should run");
    TracedBoard {
        output,
        trace_path,
        _directory: directory,
    }
}

/// Add a real worktree beside the repository, the second party berth has always refused.
///
/// A distinct `--run` inside one worktree now names a second party too, but only a real
/// worktree can hold a reservation of its own alongside another run's. The returned
/// directory owns the worktree and must outlive its use.
fn foreign_worktree(repository: &TempDir, name: &str) -> (TempDir, PathBuf) {
    let directory = tempdir().expect("foreign worktree parent should exist");
    let root = directory.path().join(name);
    GIT.add_worktree_without_hooks(repository.path(), &root, name, "HEAD");
    let configuration = root.join(CONFIGURATION_PATH);
    if let Some(parent) = configuration.parent() {
        fs::create_dir_all(parent).expect("foreign worktree configuration should have a directory");
    }
    fs::copy(repository.path().join(CONFIGURATION_PATH), configuration)
        .expect("foreign worktree should share the repository configuration");
    (directory, root)
}

fn initialized_repository() -> TempDir { INITIALIZED_REPOSITORY.before_run().instantiate() }

fn add_worktree(repository_root: &Path, parent: &Path, branch: &str) -> std::path::PathBuf {
    let root = parent.join(branch);
    GIT.add_worktree_without_hooks(repository_root, &root, branch, "main");
    // `git worktree add` registers the resolved path, so every claim this fixture writes to the
    // journal must carry the same form the engine parses into `CanonicalWorktreeRoot`. On macOS
    // `/tmp` resolves to `/private/tmp`, which the unresolved `parent.join(branch)` would not.
    fs::canonicalize(&root).expect("new worktree should canonicalize")
}

fn worktree_administrative_directory(worktree_root: &Path) -> PathBuf {
    let git_file = fs::read_to_string(worktree_root.join(".git")).expect("git file should read");
    PathBuf::from(
        git_file
            .trim()
            .strip_prefix("gitdir: ")
            .expect("linked worktree git file should name its directory"),
    )
}

/// A declared overlap needs actual uncommitted work in the holder's branch.
fn dirty_source(root: &Path, path: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().expect("dirty source has a parent"))
        .expect("dirty source parent should exist");
    fs::write(file, "// uncommitted holder work\n").expect("dirty source should write");
}

fn claim(repository_root: &Path, scope: &str, run: &str) -> Output {
    run_berth(
        repository_root,
        &[
            "claim",
            scope,
            "--run",
            run,
            "--why",
            "protect board test work",
            "--json",
        ],
    )
}

/// Claim [`deferring_run_scope`] for `run`, then answer `blocker` on `scope` with `--defer`.
///
/// A deferral acquires no reservation, so the answer attaches to the one claimed first, and the
/// ordering graph holds that reservation against `blocker`.
fn defer_claim(repository_root: &Path, scope: &str, run: &str, blocker: &str) -> Output {
    assert!(
        claim(repository_root, &deferring_run_scope(run), run)
            .status
            .success()
    );
    answered_claim(
        repository_root,
        scope,
        run,
        "--defer",
        blocker,
        "the order is not known yet",
    )
}

fn answered_claim(
    repository_root: &Path,
    scope: &str,
    run: &str,
    answer_flag: &str,
    blocker: &str,
    answer_reason: &str,
) -> Output {
    run_berth(
        repository_root,
        &[
            "claim",
            scope,
            "--run",
            run,
            answer_flag,
            blocker,
            "--overlap-why",
            answer_reason,
            "--why",
            "protect answered board work",
            "--json",
        ],
    )
}

fn board_data(repository_root: &Path) -> serde_json::Value {
    let output = run_berth(repository_root, &["board", "--json"]);
    assert!(
        output.status.success(),
        "board failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    json_output(&output)["payload"]["data"].clone()
}

/// Append an otherwise unreachable journal fact while retaining the real event envelope.
fn append_journal_operation(
    repository_root: &Path,
    operation: &serde_json::Value,
) -> serde_json::Value {
    append_journal_operation_with_actor(repository_root, operation, ActorFixture::Retained)
}

enum ActorFixture {
    Retained,
    TransactionOnly {
        worktree_id: String,
        run_id:      String,
    },
}

fn append_journal_operation_with_actor(
    repository_root: &Path,
    operation: &serde_json::Value,
    actor_fixture: ActorFixture,
) -> serde_json::Value {
    let journal_path = repository_root.join(JOURNAL_PATH);
    let previous = last_journal_event(repository_root);
    let mut event = operation
        .as_object()
        .expect("operation should be an object")
        .clone();
    event.insert(
        "schema_version".to_owned(),
        previous["schema_version"].clone(),
    );
    event.insert(
        "event_id".to_owned(),
        serde_json::json!(uuid::Uuid::now_v7().to_string()),
    );
    let actor = match actor_fixture {
        ActorFixture::Retained => previous["actor"].clone(),
        ActorFixture::TransactionOnly {
            worktree_id,
            run_id,
        } => serde_json::json!({
            "repository": previous["actor"]["repository"],
            "worktree": worktree_id,
            "run": run_id,
        }),
    };
    event.insert("actor".to_owned(), actor);
    event.insert("at".to_owned(), previous["at"].clone());
    event.insert(
        "projection_generation".to_owned(),
        serde_json::json!(
            previous["projection_generation"]
                .as_u64()
                .expect("generation should be numeric")
                + 1
        ),
    );
    let event = serde_json::Value::Object(event);
    let mut journal = OpenOptions::new()
        .append(true)
        .open(journal_path)
        .expect("journal should open for append");
    serde_json::to_writer(&mut journal, &event).expect("event should serialize");
    journal
        .write_all(b"\n")
        .expect("event newline should write");
    journal.sync_all().expect("journal event should sync");
    event
}

fn rewrite_operation_times(repository_root: &Path, operation: &str, at: &str) {
    let journal_path = repository_root.join(JOURNAL_PATH);
    let rewritten = read_journal(repository_root)
        .into_iter()
        .map(|mut event| {
            if event["op"] == operation {
                event["at"] = serde_json::json!(at);
            }
            serde_json::to_string(&event).expect("event should serialize")
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(journal_path, format!("{rewritten}\n")).expect("journal fixture should rewrite");
    invalidate_projection(repository_root);
}

fn rewrite_checkpoint_protected_tip(
    repository_root: &Path,
    reservation_id: &str,
    protected_tip: &str,
) {
    let journal_path = repository_root.join(JOURNAL_PATH);
    let rewritten = read_journal(repository_root)
        .into_iter()
        .map(|mut event| {
            if event["op"] == "checkpoint" && event["reservation_id"] == reservation_id {
                event["protected_tip"] = serde_json::json!(protected_tip);
            }
            serde_json::to_string(&event).expect("event should serialize")
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(journal_path, format!("{rewritten}\n")).expect("journal fixture should rewrite");
    invalidate_projection(repository_root);
}

fn invalidate_projection(repository_root: &Path) {
    let projection_path = repository_root.join(".git/cargo-berth/reservations.json");
    match fs::remove_file(projection_path) {
        Ok(()) => {},
        Err(error) => assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "projection fixture should remove: {error}"
        ),
    }
}

fn reservation_id(output: &Output) -> String {
    assert!(output.status.success());
    json_output(output)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("claim should report a reservation id")
        .to_owned()
}

fn journal_operation_count(repository_root: &Path, operation: &str) -> usize {
    journal_events(repository_root, operation).len()
}

fn journal_operation_count_for_reservation(
    repository_root: &Path,
    operation: &str,
    reservation_id: &str,
) -> usize {
    journal_events(repository_root, operation)
        .iter()
        .filter(|event| event["reservation_id"] == reservation_id)
        .count()
}

fn assert_recorded_merge_extent_failure(
    repository_root: &Path,
    reservation_id: &str,
    expected: &str,
) {
    let observation = read_journal(repository_root)
        .into_iter()
        .rfind(|event| observes_merge_extent_of(event, reservation_id))
        .expect("journal should record the reservation's merge extent");
    assert_eq!(observation["extent"]["failure"], expected);
}

fn merge_extent_observation_count(repository_root: &Path, reservation_id: &str) -> usize {
    read_journal(repository_root)
        .iter()
        .filter(|event| observes_merge_extent_of(event, reservation_id))
        .count()
}

fn journal_record_count(repository_root: &Path) -> usize {
    fs::read_to_string(repository_root.join(JOURNAL_PATH))
        .expect("journal should read")
        .lines()
        .count()
}

fn json_output(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).expect("command should print JSON")
}

fn run_berth(repository_root: &Path, arguments: &[&str]) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove("CARGO_BERTH_SESSION_ID")
        .output()
        .expect("cargo-berth should run")
}

fn run_berth_with_run(repository_root: &Path, arguments: &[&str], run: &str) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env("CARGO_BERTH_RUN", run)
        .env_remove("CARGO_BERTH_SESSION_ID")
        .output()
        .expect("identified cargo-berth command should run")
}

fn git(repository_root: &Path, arguments: &[&str]) { GIT.run(repository_root, arguments); }

fn git_stdout(repository_root: &Path, arguments: &[&str]) -> String {
    GIT.stdout(repository_root, arguments)
}

fn git_binary() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("test PATH should exist"))
        .map(|directory| directory.join(GIT_BINARY))
        .find(|candidate| {
            candidate.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
        .expect("git should exist on PATH")
}
