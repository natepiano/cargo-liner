#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Behavior tests for liveness.

mod support;

use support::fixtures;
use support::git;

#[path = "support/stale_session_index.rs"]
mod stale_session_index;

#[path = "support/absent_holder_templates.rs"]
mod absent_holder_templates;
#[path = "support/liveness_fixtures.rs"]
mod liveness_fixtures;
use absent_holder_templates::AbsentHolderHistory;
use absent_holder_templates::CLEAN_MERGED_HOLDER;
use absent_holder_templates::HOLDER_WORK_PATH;
use absent_holder_templates::LATER_UNMERGED_HOLDER;
use absent_holder_templates::MERGED_ACTIVE_HOLDER;
use absent_holder_templates::SWITCHED_BRANCH_HOLDER;
use liveness_fixtures::AbandonAndRetireDispositionsRemainDistinctAfterReplayState;
use liveness_fixtures::AssertCheckSessionRejectionsHistory;
use liveness_fixtures::AssertMarkerClaimRevalidationHistory;
use liveness_fixtures::AssertStaleMarkerCheckAndNewClaimHistory;
use liveness_fixtures::BEFORE_ABANDON_AND_RETIRE_DISPOSITIONS_REMAIN_DISTINCT_AFTER_REPLAY;
use liveness_fixtures::BEFORE_ORPHAN_ALERT_AND_MANUAL_RECOVERY_USE_THE_RESERVATION_TARGET;
use liveness_fixtures::BEFORE_RELEASE_RECOGNIZES_A_CHECKPOINT_ON_THE_RESERVATION_TARGET;
use liveness_fixtures::BEFORE_RELEASED_INTEGRATION_TARGET_WITNESS_CAN_BE_REPLACED;
use liveness_fixtures::BEFORE_REWRITTEN_INTEGRATION_REPLACEMENT_VALIDATES_EVIDENCE;
use liveness_fixtures::BEFORE_UNRESOLVED_TRUNK_ALERT_SURVIVES_AND_DEFERS_INTEGRATED_AS_RECOVERY;
use liveness_fixtures::BERTH_EXECUTABLE;
use liveness_fixtures::DirectReleaseWaitsForACoverAtAPresentIntegrationTargetHistory;
use liveness_fixtures::ExpectedRetirementAdvice;
use liveness_fixtures::GIT;
use liveness_fixtures::HISTORY_ASSERT_CHECK_SESSION_REJECTIONS_PREPARED;
use liveness_fixtures::HISTORY_ASSERT_MARKER_CLAIM_REVALIDATION_PREPARED;
use liveness_fixtures::HISTORY_ASSERT_STALE_MARKER_CHECK_AND_NEW_CLAIM_PREPARED;
use liveness_fixtures::HISTORY_DIRECT_RELEASE_WAITS_FOR_A_COVER_AT_A_PRESENT_INTEGRATION_TARGET_CHECKPOINT;
use liveness_fixtures::INITIAL_INTEGRATION_PAIR;
use liveness_fixtures::OrphanAlertAndManualRecoveryUseTheReservationTargetState;
use liveness_fixtures::Output;
use liveness_fixtures::Path;
use liveness_fixtures::PathBuf;
use liveness_fixtures::PrunableAndPrunedWorktreesKeepBlockingAndPrunedWorkReportsRecoveryHistory;
use liveness_fixtures::ROUND_THREE_PRUNABLE_AND_PRUNED_WORKTREES_KEEP_BLOCKING_AND_PRUNED_WORK_REPORTS_RECOVERY;
use liveness_fixtures::ROUND_THREE_RELEASE_USES_TRUNK_AFTER_THE_RESERVATION_TARGET_DISAPPEARS;
use liveness_fixtures::ROUND_THREE_RETARGET_REFUSES_RELEASED_RESERVATION;
use liveness_fixtures::ROUND_THREE_RETIRE_ORPHAN_REPLACES_LOST_INTEGRATION_EVIDENCE_AND_SURVIVES_REPLAY;
use liveness_fixtures::RUN_ENVIRONMENT;
use liveness_fixtures::ReleaseRecognizesACheckpointOnTheReservationTargetState;
use liveness_fixtures::ReleaseUsesTrunkAfterTheReservationTargetDisappearsHistory;
use liveness_fixtures::ReleasedIntegrationTargetWitnessCanBeReplacedState;
use liveness_fixtures::RetargetRefusesReleasedReservationHistory;
use liveness_fixtures::RetireOrphanReplacesLostIntegrationEvidenceAndSurvivesReplayHistory;
use liveness_fixtures::RewrittenIntegrationReplacementValidatesEvidenceState;
use liveness_fixtures::TempDir;
use liveness_fixtures::UnresolvedTrunkAlertSurvivesAndDefersIntegratedAsRecoveryState;
use liveness_fixtures::assert_integrated_as_lacks_the_work;
use liveness_fixtures::assert_retire_orphan_is_already_resolved;
use liveness_fixtures::commit_file;
use liveness_fixtures::commit_rewritten_trunk_without_hooks;
use liveness_fixtures::fs;
use liveness_fixtures::git;
use liveness_fixtures::git_stdout;
use liveness_fixtures::initialized_repository;
use liveness_fixtures::json_output;
use liveness_fixtures::lose_the_integration_witness;
use liveness_fixtures::lost_evidence_alert;
use liveness_fixtures::replace_the_integration_evidence;
use liveness_fixtures::reservation_id;
use liveness_fixtures::run_berth;
use liveness_fixtures::run_berth_with_session;

use crate::fixtures::AmbientHarnessSession;
use crate::fixtures::FIRST_RUN;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::assert_success;
use crate::fixtures::berth_command;
use crate::fixtures::json;

#[path = "support/loose_refs.rs"]
mod loose_refs;

#[path = "support/git_configuration.rs"]
mod git_configuration;

#[path = "support/pause_pipe.rs"]
mod pause_pipe;
#[path = "support/recorded_history.rs"]
mod recorded_history;

#[path = "support/history_restore.rs"]
mod history_restore;

// Shared fixture operations and recorded histories for liveness.

#[path = "support/linked_checkout.rs"]
mod linked_checkout;

#[path = "support/held_mutation_lock.rs"]
mod held_mutation_lock;

#[path = "support/lock_contention.rs"]
mod lock_contention;

#[path = "support/timing.rs"]
mod timing;

use std::error::Error;
#[cfg(unix)]
use std::ffi::OsStr;
use std::fs::File;
use std::io::Result as IoResult;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
pub use std::os::unix::fs::PermissionsExt;
pub use std::os::unix::fs::symlink;
pub use std::process::Child;
pub use std::process::Stdio;
use std::sync::Barrier;
pub use std::thread;
pub use std::time::Duration;
pub use std::time::Instant;

use held_mutation_lock::run_contended_berth;
use lock_contention::LOCK_CONTENTION_TOLERANCE;
use pause_pipe::PausePipe;
use serde_json::Value;
pub use tempfile::tempdir;
use timing::POLL_INTERVAL;

use crate::fixtures::BLOCKED_BY_ORDERING_EXIT_CODE;
pub use crate::fixtures::FixtureCommand as Command;
use crate::fixtures::RESERVATION_UNJUDGED_EXIT_CODE;
use crate::fixtures::SESSION_ENVIRONMENT;
use crate::fixtures::USAGE_ERROR_EXIT_CODE;
use crate::fixtures::assert_reservation_open;
use crate::fixtures::journal_events;
use crate::fixtures::last_journal_event;
use crate::fixtures::read_journal;
use crate::fixtures::remove_loose_object;
pub use crate::fixtures::reservation_row;
use crate::fixtures::use_git_read_subprocess;
use crate::fixtures::worktree_identity_and_marker_run;
use crate::git::TestProcessGroup;

// macOS moves the birth time back to an earlier modification time. Use 2100.
const REGISTRATION_TIME: Duration = Duration::from_hours(1_139_568);

const ABSENT_TARGET_LANE: &str = "absent-target-lane";

const HOLDER_BRANCH: &str = "old-holder";

const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";

const REPOSITORY_IDENTITY_PATH: &str = ".git/cargo-berth/repo-instance-id";

const PAUSE_MODE_ENVIRONMENT: &str = "CARGO_BERTH_TEST_GIT_PAUSE";

const PAUSE_MODE_HEAD: &str = "head";

const PAUSE_MODE_MERGE_BASE: &str = "merge-base";

const PAUSED_GIT_WRAPPER: &str = r#"#!/bin/sh
if [ "$CARGO_BERTH_TEST_GIT_PAUSE" = "merge-base" ] && [ "$1" = "--no-optional-locks" ] && [ "$2" = "merge-base" ] && [ "$3" = "--is-ancestor" ] && [ ! -e "$CARGO_BERTH_TEST_GIT_READY" ]; then
    : > "$CARGO_BERTH_TEST_GIT_READY"
    IFS= read -r continuation < "$CARGO_BERTH_TEST_GIT_CONTINUE" || exit 1
fi
if [ "$CARGO_BERTH_TEST_GIT_PAUSE" = "head" ] && [ "$1" = "--no-optional-locks" ] && [ "$2" = "cat-file" ] && [ "$3" = "--batch-check=%(objectname) %(objecttype)" ]; then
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
"#;

const PAUSED_GIT_WRAPPER_TIMEOUT: Duration = Duration::from_secs(60);

const PROJECTION_PATH: &str = ".git/cargo-berth/reservations.json";

struct PausedBerthProcess {
    child:             TestProcessGroup,
    pause_pipe:        PausePipe,
    ready_path:        PathBuf,
    wrapper_directory: TempDir,
}

impl PausedBerthProcess {
    fn spawn(repository_root: &Path, arguments: &[&str], pause_mode: &str) -> Self {
        let wrapper_directory = tempdir().expect("git wrapper directory should exist");
        let wrapper_path = wrapper_directory.path().join("git");
        fs::write(&wrapper_path, PAUSED_GIT_WRAPPER).expect("git wrapper should write");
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
        let child = TestProcessGroup::spawn(
            use_git_read_subprocess(&mut berth_command(env!("CARGO_BIN_EXE_cargo-berth")))
                .args(arguments)
                .current_dir(repository_root)
                .env("PATH", wrapped_path)
                .env(PAUSE_MODE_ENVIRONMENT, pause_mode)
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

/// Orphan recovery remains a separate fact from an unavailable merge derivation.
fn orphan_alert(envelope: &serde_json::Value) -> &serde_json::Value {
    envelope["payload"]["alerts"]
        .as_array()
        .expect("alerts should be a list")
        .iter()
        .find(|alert| alert["kind"] == "orphaned_outstanding")
        .expect("the missing holder must still report orphan recovery")
}

fn assert_orphan_recovery_evidence(repository: &Path, reservation_id: &str, protected_tip: &str) {
    let orphaned = run_berth(repository, &["check", "file:src/lib.rs", "--json"]);
    let orphaned_json = json_output(&orphaned);
    assert_eq!(orphaned.status.code(), Some(1));
    assert_eq!(orphan_alert(&orphaned_json)["kind"], "orphaned_outstanding");
    assert_eq!(
        orphan_alert(&orphaned_json)["data"]["recoverability"],
        "recoverable_from_branch"
    );

    git(
        repository,
        &["update-ref", "refs/heads/phase", "refs/heads/main"],
    );
    let protected = run_berth(repository, &["check", "file:src/lib.rs", "--json"]);
    assert_eq!(
        orphan_alert(&json_output(&protected))["data"]["branch_ref_status"]["status"],
        "present"
    );
    assert_eq!(
        orphan_alert(&json_output(&protected))["data"]["recoverability"],
        "recoverable_from_protected_tip"
    );

    remove_protected_tip_recovery_sources(repository, reservation_id, protected_tip);
    let unavailable = run_berth(repository, &["check", "file:src/lib.rs", "--json"]);
    assert_eq!(
        orphan_alert(&json_output(&unavailable))["data"]["branch_ref_status"]["status"],
        "present"
    );
    assert_eq!(
        orphan_alert(&json_output(&unavailable))["data"]["recoverability"],
        "commit_unavailable"
    );
}

fn remove_protected_tip_recovery_sources(
    repository: &Path,
    reservation_id: &str,
    protected_tip: &str,
) {
    git(
        repository,
        &[
            "update-ref",
            "-d",
            &format!("refs/cargo-berth/reservations/{reservation_id}"),
        ],
    );
    remove_loose_object(repository, protected_tip);
}

fn assert_marker_claim_revalidation(repository: &TempDir) {
    let template = HISTORY_ASSERT_MARKER_CLAIM_REVALIDATION_PREPARED;
    history_restore::restore(template, repository.path());
    let AssertMarkerClaimRevalidationHistory {
        raced_reservation_id,
    } = recorded_history::read(repository.path());
    let mut pending_claim = PausedBerthProcess::spawn(
        repository.path(),
        &["claim", "file:second", "--json"],
        PAUSE_MODE_HEAD,
    );
    pending_claim.wait_until_paused();
    fixtures::assert_integrated(&run_berth(
        repository.path(),
        &["release", &raced_reservation_id, "--json"],
    ));

    let rejected_claim = pending_claim.continue_and_wait();

    assert_eq!(rejected_claim.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_coordination_identity_rejection(
        &json_output(&rejected_claim),
        "stale_marker_run",
        &["reconcile_and_sweep_marker"],
    );
    let journal = fs::read_to_string(repository.path().join(JOURNAL_PATH))
        .expect("journal should read after rejected claim");
    assert_eq!(journal.matches("\"op\":\"claim\"").count(), 1);
}

fn assert_stale_marker_check_and_new_claim(repository: &TempDir) {
    let template = HISTORY_ASSERT_STALE_MARKER_CHECK_AND_NEW_CLAIM_PREPARED;
    history_restore::restore(template, repository.path());
    let AssertStaleMarkerCheckAndNewClaimHistory {} = recorded_history::read(repository.path());
    let blocked = run_berth(repository.path(), &["check", "file:a", "--json"]);
    assert_eq!(blocked.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_coordination_identity_rejection(
        &json_output(&blocked),
        "stale_marker_run",
        &["reconcile_and_sweep_marker"],
    );

    fs::write(
        fixtures::main_marker(repository.path()).expect("find the run marker"),
        format!("{FIRST_RUN}\n"),
    )
    .expect("stale marker should rewrite");
    let second_claim = run_berth(repository.path(), &["claim", "file:b", "--json"]);
    assert!(second_claim.status.success());
    assert_ne!(
        json_output(&second_claim)["payload"]["data"]["coordination_run_id"],
        FIRST_RUN
    );
    commit_file(repository.path(), "b", "second work\n", "second work");
    assert_reservation_open(&run_berth(
        repository.path(),
        &["release", &reservation_id(&second_claim), "--json"],
    ));
}

fn assert_check_session_rejections(repository: &TempDir) {
    let template = HISTORY_ASSERT_CHECK_SESSION_REJECTIONS_PREPARED;
    history_restore::restore(template, repository.path());
    let AssertCheckSessionRejectionsHistory {} = recorded_history::read(repository.path());
    let stale_session = "stale-check-session";
    let stale_rejection = run_berth_with_session(
        repository.path(),
        &["check", "file:stale-mapped", "--json"],
        stale_session,
    );
    assert_eq!(stale_rejection.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_coordination_identity_rejection(
        &json_output(&stale_rejection),
        "stale_session_mapping",
        &["clear_session_mapping"],
    );

    let worktree_parent = tempdir().expect("worktree parent should exist");
    let second_root = worktree_parent.path().join("check-second");
    GIT.add_worktree_without_hooks(repository.path(), &second_root, "check-second", "HEAD");
    let mismatch_session = "foreign-check-session";
    let live_claim = run_berth_with_session(
        repository.path(),
        &["claim", "file:live-mapped", "--run", SECOND_RUN, "--json"],
        mismatch_session,
    );
    assert!(live_claim.status.success());
    let mismatch_rejection = run_berth_with_session(
        &second_root,
        &["check", "file:live-mapped", "--json"],
        mismatch_session,
    );
    assert_eq!(
        mismatch_rejection.status.code(),
        Some(USAGE_ERROR_EXIT_CODE)
    );
    assert_coordination_identity_rejection(
        &json_output(&mismatch_rejection),
        "session_worktree_mismatch",
        &["rerun_from_holding_worktree"],
    );
}

fn create_active_orphan(
    repository: &Path,
    worktree_parent: &Path,
    branch: &str,
    scope: &str,
    run: &str,
) -> String {
    let worktree = worktree_parent.join(branch);
    GIT.add_worktree_without_hooks(repository, &worktree, branch, "HEAD");
    let claim = run_berth(&worktree, &["claim", scope, "--run", run, "--json"]);
    assert!(claim.status.success());
    let reservation_id = reservation_id(&claim);
    fs::remove_dir_all(&worktree).expect("active orphan worktree should be removed");
    git(repository, &["worktree", "prune", "--expire", "now"]);
    reservation_id
}

fn board_reservation_snapshot<'board>(
    data: &'board serde_json::Value,
    reservation_id: &str,
) -> &'board serde_json::Value {
    ["ready_now", "unconstrained_reservations", "resolved"]
        .into_iter()
        .flat_map(|section| data[section]["entries"].as_array().into_iter().flatten())
        .map(|entry| entry.get("reservation").unwrap_or(entry))
        .find(|snapshot| snapshot["reservation_id"] == reservation_id)
        .expect("reservation should have a board snapshot")
}

fn linked_worktree_administrative_directory(worktree_root: &Path) -> PathBuf {
    linked_checkout::administrative_directory(worktree_root)
}

fn assert_coordination_identity_rejection(
    envelope: &serde_json::Value,
    expected_kind: &str,
    expected_action_kinds: &[&str],
) {
    assert_eq!(envelope["payload"]["kind"], "coordination_identity");
    assert_eq!(envelope["payload"]["data"]["kind"], expected_kind);
    let actions = envelope["payload"]["data"]["recovery_actions"]
        .as_array()
        .expect("identity rejection should carry recovery actions");
    assert_ne!(actions.as_slice(), [] as [serde_json::Value; 0]);
    assert_eq!(
        actions
            .iter()
            .map(|action| action["kind"].as_str().expect("action kind should be text"))
            .collect::<Vec<_>>(),
        expected_action_kinds
    );
    for action in actions {
        assert!(
            action["argv"]
                .as_array()
                .is_some_and(|argv| !argv.is_empty())
        );
        assert!(
            action["cwd"]
                .as_str()
                .is_some_and(|cwd| Path::new(cwd).is_absolute())
        );
    }
}

/// Commit on trunk without hooks before the claim, so `--integrated-as` the previous trunk commit
/// names a strict ancestor of trunk and its `merge-base --is-ancestor` query starts git; the same
/// commit on both sides answers without git.
fn advance_trunk_past(repository_root: &Path) {
    git(
        repository_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "advance trunk",
        ],
    );
}

fn git_binary() -> String {
    let output = Command::new("sh")
        .args(["-c", "command -v git"])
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
        thread::sleep(POLL_INTERVAL);
    }
    if !path.exists() {
        assert!(child.kill().is_ok(), "timed-out command should stop");
        assert!(child.wait().is_ok(), "stopped command should be reaped");
    }
    assert!(path.exists(), "git wrapper did not reach its pause point");
}

#[test]
fn retarget_records_new_target_tip_and_refuses_invalid_targets() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane("retarget-lane", "integration");
    let claim = repo.claim(&lane, "file:retarget.txt", FIRST_RUN, None);
    assert_success(&claim);
    let reservation_id = json(&claim)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("claim reservation ID")
        .to_owned();
    for (target, reason) in [
        ("retarget-lane", "own branch"),
        ("no-such-target", "resolve"),
    ] {
        let output = repo.run(
            &lane,
            &["retarget", &reservation_id, "--target", target, "--json"],
        );
        assert!(!output.status.success());
        assert_eq!(json(&output)["status"], "invalid_input");
        assert!(String::from_utf8_lossy(&output.stdout).contains(reason));
        assert!(repo.journal().iter().all(|event| event["op"] != "retarget"));
    }

    let target_tip = repo.git_stdout(repo.root(), &["rev-parse", "main"]);
    let output = repo.run(
        &lane,
        &["retarget", &reservation_id, "--target", "main", "--json"],
    );
    assert_success(&output);
    let response = json(&output);
    assert_eq!(response["status"], "retargeted");
    assert_eq!(
        response["payload"]["data"]["target"]["ref"],
        "refs/heads/main"
    );
    let events = repo.journal();
    let retargets: Vec<_> = events
        .iter()
        .filter(|event| event["op"] == "retarget")
        .collect();
    assert_eq!(retargets.len(), 1);
    assert_eq!(retargets[0]["reservation_id"], reservation_id);
    assert_eq!(retargets[0]["target"], "refs/heads/main");
    assert_eq!(retargets[0]["source"], "claim_argument");
    assert_eq!(retargets[0]["target_commit"], target_tip);
}

#[test]
fn direct_release_waits_for_a_cover_at_a_present_integration_target() {
    for covered in [false, true] {
        let template =
            HISTORY_DIRECT_RELEASE_WAITS_FOR_A_COVER_AT_A_PRESENT_INTEGRATION_TARGET_CHECKPOINT;
        let repo = IntegrationRepository::from_recorded_template(template);
        let DirectReleaseWaitsForACoverAtAPresentIntegrationTargetHistory { lane, id } =
            recorded_history::read(repo.root());
        if covered {
            repo.merge_by_commit("cover-release-lane");
        } else {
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
                &["branch", "-f", "integration", "cover-release-lane"],
            );
        }
        let released = repo.run(&lane, &["release", &id, "--json"]);
        let response = json(&released);
        assert_eq!(
            released.status.code(),
            Some(if covered {
                0
            } else {
                RESERVATION_UNJUDGED_EXIT_CODE
            }),
            "{response}"
        );
        if covered {
            assert_eq!(response["status"], "integrated", "{response}");
        } else {
            assert_eq!(response["status"], "outstanding", "{response}");
            assert_eq!(
                response["exit_code"], RESERVATION_UNJUDGED_EXIT_CODE,
                "{response}"
            );
            assert_eq!(
                response["payload"]["cause"]["kind"], "target_uncovered",
                "{response}"
            );
            assert_eq!(response["payload"]["kind"], "release", "{response}");
            assert_eq!(
                response["payload"]["data"],
                serde_json::json!({
                    "status": "target_uncovered",
                    "reservation_id": id,
                    "target": "refs/heads/integration",
                }),
                "{response}"
            );
            assert_eq!(
                response["message"],
                format!(
                    "Target integration is uncovered; reservation {id} remains outstanding. The target has no checkout. The target owner must register a worktree. Run `cargo-berth release {id}`."
                ),
                "{response}"
            );
            let board = repo.board();
            assert_ne!(
                reservation_row(&board, &id)["lifecycle"]["stage"],
                "released",
                "{board}"
            );
        }
    }
}

#[test]
fn direct_release_accepts_a_clean_integration_checkout_without_a_cover_claim() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    repo.git(&repo.integration, &["reset", "--hard", "main"]);
    let lane = repo.lane("empty-cover-release-lane", "integration");
    let claim = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
    assert_success(&claim);
    let claim = json(&claim);
    let id = claim["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("lane reservation ID");

    let released = repo.run(&lane, &["release", id, "--json"]);
    assert_success(&released);
    let response = json(&released);
    assert_eq!(response["status"], "integrated", "{response}");
    assert_eq!(repo.cover_claims(), [] as [serde_json::Value; 0]);
    assert_eq!(
        git_stdout(
            &lane,
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/cargo-berth/heads/{id}/")
            ]
        ),
        ""
    );
}

#[test]
fn direct_release_waits_when_the_integration_checkout_switches_branch() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    repo.git(&repo.integration, &["reset", "--hard", "main"]);
    let lane = repo.lane("switched-cover-release-lane", "integration");
    let claim = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
    assert_success(&claim);
    let id = reservation_id(&claim);

    repo.commit_file(&lane, "lane.txt", "lane work\n", "lane work");
    let checkpoint = repo.run(&lane, &["release", &id, "--json"]);
    assert_reservation_open(&checkpoint);
    assert_eq!(
        json(&checkpoint)["payload"]["data"]["status"],
        "checkpointed"
    );
    repo.git_without_hooks(
        &repo.integration,
        &["merge", "--ff-only", "switched-cover-release-lane"],
    );
    repo.git_without_hooks(
        &repo.integration,
        &["switch", "--quiet", "-c", "other-integration"],
    );

    let release = repo.run(&lane, &["release", &id, "--json"]);
    let response = json(&release);
    assert_eq!(
        release.status.code(),
        Some(RESERVATION_UNJUDGED_EXIT_CODE),
        "{response}"
    );
    assert_eq!(response["status"], "outstanding", "{response}");
    assert_eq!(
        response["message"],
        format!(
            "Target integration is uncovered; reservation {id} remains outstanding. The target has no checkout. The target owner must register a worktree. Run `cargo-berth release {id}`."
        ),
        "{response}"
    );
}

#[test]
fn integrated_as_accepts_an_uncovered_target_commit() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane("uncovered-recovery-lane", "integration");
    let claimed = repo.claim(&lane, "file:lane.txt", FIRST_RUN, None);
    assert_success(&claimed);
    let _ = repo.board();
    let id = json(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("lane ID")
        .to_owned();
    repo.commit_file(&lane, "lane.txt", "landed\n", "lane work");
    let commit = repo.git_stdout(&lane, &["rev-parse", "HEAD"]);
    let checkpoint = repo.run(&lane, &["release", &id, "--json"]);
    assert_reservation_open(&checkpoint);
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
        &["branch", "-f", "integration", "uncovered-recovery-lane"],
    );
    let resolved = repo.run(
        &lane,
        &["resolve", &id, "--integrated-as", &commit, "--json"],
    );
    assert_success(&resolved);
    assert_eq!(
        json(&resolved)["payload"]["data"]["disposition"]["evidence"],
        commit
    );
}

#[test]
fn retarget_distinguishes_a_nonbranch_target_from_an_unresolved_branch() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane("malformed-retarget-lane", "integration");
    let claim = repo.claim(&lane, "file:retarget.txt", FIRST_RUN, None);
    assert_success(&claim);
    let id = json(&claim)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("reservation id")
        .to_owned();
    for (target, message) in [
        (
            "refs/tags/v1",
            "target `refs/tags/v1` is not a local branch",
        ),
        (
            "bad..branch",
            "target `bad..branch` is not a valid local branch",
        ),
        ("nope", "target `nope` does not resolve to a local branch"),
    ] {
        let output = repo.run(&lane, &["retarget", &id, "--target", target, "--json"]);
        assert!(!output.status.success());
        let response = json(&output);
        assert_eq!(response["status"], "invalid_input");
        assert_eq!(
            response["message"],
            format!("{message}. Run `git branch --list` to select another local branch."),
            "target argument: {target}"
        );
    }
}

#[test]
fn release_recognizes_a_checkpoint_on_the_reservation_target() {
    let repo = IntegrationRepository::from_recorded_template(
        BEFORE_RELEASE_RECOGNIZES_A_CHECKPOINT_ON_THE_RESERVATION_TARGET,
    );
    let ReleaseRecognizesACheckpointOnTheReservationTargetState { lane, id } =
        recorded_history::read(repo.root());
    repo.merge_by_commit("target-release-lane");
    let released = repo.run(&lane, &["release", &id, "--json"]);
    assert_success(&released);
    let response = json(&released);
    assert_eq!(response["status"], "integrated", "{response}");
    assert_eq!(response["payload"]["data"]["status"], "released");
}

#[test]
fn release_uses_trunk_after_the_reservation_target_disappears() {
    let repo = IntegrationRepository::from_recorded_template(
        ROUND_THREE_RELEASE_USES_TRUNK_AFTER_THE_RESERVATION_TARGET_DISAPPEARS,
    );
    let ReleaseUsesTrunkAfterTheReservationTargetDisappearsHistory { lane, id } =
        recorded_history::read(repo.root());
    repo.remove_integration_branch();

    let released = repo.run(&lane, &["release", &id, "--json"]);
    assert_success(&released);
    let response = json(&released);
    assert_eq!(response["status"], "integrated", "{response}");
    assert_eq!(response["payload"]["data"]["status"], "already_settled");
    assert_eq!(
        response["payload"]["data"]["evidence"]["status"],
        "integrated"
    );
}

#[test]
fn released_integration_target_witness_can_be_replaced() {
    let repo = IntegrationRepository::from_recorded_template(
        BEFORE_RELEASED_INTEGRATION_TARGET_WITNESS_CAN_BE_REPLACED,
    );
    let ReleasedIntegrationTargetWitnessCanBeReplacedState {
        id,
        target_before,
        integration,
    } = recorded_history::read(repo.root());
    repo.git(&integration, &["reset", "--hard", &target_before]);
    for _ in 0..2 {
        let lost = repo.run(repo.root(), &["release", &id, "--json"]);
        let answer = json(&lost);
        assert_eq!(
            lost.status.code(),
            Some(BLOCKED_BY_ORDERING_EXIT_CODE),
            "{answer}"
        );
        assert_eq!(answer["status"], "trunk_rewritten");
        assert!(
            answer["message"]
                .as_str()
                .is_some_and(|message| message.contains("refs/heads/integration"))
        );
    }

    // Main already carries the original protected commit, which the squashed
    // integration never made reachable. Reuse that real tip for the target check.
    let main_only = loose_refs::read_loose_ref(repo.root(), "refs/heads/main");
    let rejected = repo.run(
        repo.root(),
        &["resolve", &id, "--integrated-as", &main_only, "--json"],
    );
    assert!(!rejected.status.success());
    let rejection = json(&rejected);
    assert_eq!(rejection["status"], "invalid_input");
    assert_eq!(
        rejection["message"],
        format!(
            "Cargo-berth could not verify --integrated-as commit {main_only} for reservation {id}. Use a commit reachable from integration target {target_before}. Run `git log --oneline {target_before}`."
        )
    );

    repo.commit_file(
        &integration,
        "replacement.txt",
        "work\n",
        "replacement evidence",
    );
    let replacement = loose_refs::read_loose_ref(repo.root(), "refs/heads/integration");
    let resolved = repo.run(
        repo.root(),
        &["resolve", &id, "--integrated-as", &replacement, "--json"],
    );
    assert_success(&resolved);
    assert_eq!(
        json(&resolved)["payload"]["data"]["disposition"]["evidence"],
        replacement
    );
}

#[test]
fn orphan_alert_and_manual_recovery_use_the_reservation_target() {
    let repo = IntegrationRepository::from_recorded_template(
        BEFORE_ORPHAN_ALERT_AND_MANUAL_RECOVERY_USE_THE_RESERVATION_TARGET,
    );
    let OrphanAlertAndManualRecoveryUseTheReservationTargetState { lane, id, .. } =
        recorded_history::read(repo.root());
    std::fs::remove_dir_all(&lane).expect("remove lane worktree");
    repo.git(repo.root(), &["worktree", "prune", "--expire", "now"]);
    repo.git(repo.root(), &["branch", "-D", "target-orphan-lane"]);

    let target_before = repo.git_stdout(&repo.integration, &["rev-parse", "HEAD"]);
    let observed = repo.run(repo.root(), &["board", "--json"]);
    let response = json(&observed);
    let alert = response["payload"]["data"]["alerts"]["entries"]
        .as_array()
        .expect("alerts")
        .iter()
        .find(|alert| alert["kind"] == "orphaned_outstanding")
        .expect("orphan alert");
    assert_eq!(alert["resolution"]["recovery"]["trunk_oid"], target_before);

    repo.commit_file(repo.root(), "main-only.txt", "main\n", "main only");
    let main_only = repo.git_stdout(repo.root(), &["rev-parse", "HEAD"]);
    let refused = repo.run(
        repo.root(),
        &["resolve", &id, "--integrated-as", &main_only, "--json"],
    );
    assert!(!refused.status.success());
    let refusal = json(&refused);
    assert_eq!(refusal["status"], "invalid_input");
    assert_eq!(
        refusal["message"],
        format!(
            "Cargo-berth could not verify --integrated-as commit {main_only} for reservation {id}. Use a commit reachable from integration target {target_before}. Run `git log --oneline {target_before}`."
        )
    );
}

#[test]
fn integrated_as_uses_trunk_after_the_reservation_target_disappears() {
    let repo = IntegrationRepository::from_recorded_template(
        liveness_fixtures::HISTORY_MISSING_TARGET_RECOVERY,
    );
    let liveness_fixtures::MissingTargetRecoveryHistory {
        id,
        trunk_commit,
        missing_target_commit,
    } = recorded_history::read(repo.root());
    let refused = repo.run(
        repo.root(),
        &[
            "resolve",
            &id,
            "--integrated-as",
            &missing_target_commit,
            "--json",
        ],
    );
    assert!(!refused.status.success());
    assert_eq!(
        json(&refused)["message"],
        format!(
            "Cargo-berth could not verify --integrated-as commit {missing_target_commit} for reservation {id}. Use a commit reachable from repository trunk {trunk_commit}. Run `git log --oneline {trunk_commit}`."
        )
    );

    let resolved = repo.run(
        repo.root(),
        &["resolve", &id, "--integrated-as", &trunk_commit, "--json"],
    );
    assert_success(&resolved);
    assert_eq!(
        json(&resolved)["payload"]["data"]["disposition"]["evidence"],
        trunk_commit
    );
}

#[test]
fn retarget_of_checkpointed_reservation_remains_outstanding() {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane("checkpoint-retarget-lane", "integration");
    repo.commit_file(&lane, "checkpointed.txt", "work\n", "checkpointed work");
    let claim = repo.claim(&lane, "file:checkpointed.txt", SECOND_RUN, None);
    assert_success(&claim);
    let reservation_id = json(&claim)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("claim reservation ID")
        .to_owned();
    let checkpoint = repo.run(&lane, &["release", &reservation_id, "--json"]);
    assert_reservation_open(&checkpoint);
    assert!(
        repo.journal()
            .iter()
            .any(|event| event["op"] == "checkpoint" && event["reservation_id"] == reservation_id)
    );
    let changed = repo.run(
        &lane,
        &["retarget", &reservation_id, "--target", "main", "--json"],
    );
    assert_success(&changed);
    let board = repo.run(repo.root(), &["board", "--json"]);
    assert_success(&board);
    let rows = &json(&board)["payload"]["data"];
    let reservation = ["ready_now", "waiting", "unconstrained_reservations"]
        .into_iter()
        .flat_map(|section| rows[section]["entries"].as_array().into_iter().flatten())
        .map(|entry| entry.get("reservation").unwrap_or(entry))
        .find(|entry| entry["reservation_id"] == reservation_id)
        .expect("checkpointed reservation remains visible");
    assert_eq!(reservation["lifecycle"]["stage"], "outstanding");
    assert_eq!(
        reservation["integration_evidence"]["status"]["status"],
        "not_integrated"
    );
}

#[test]
fn retarget_refuses_released_reservation() {
    let repo = IntegrationRepository::from_recorded_template(
        ROUND_THREE_RETARGET_REFUSES_RELEASED_RESERVATION,
    );
    let RetargetRefusesReleasedReservationHistory {
        lane,
        reservation_id,
    } = recorded_history::read(repo.root());
    let before = repo.journal().len();
    let retarget = repo.run(
        &lane,
        &["retarget", &reservation_id, "--target", "main", "--json"],
    );
    assert!(!retarget.status.success());
    assert_eq!(json(&retarget)["status"], "invalid_input");
    assert_eq!(repo.journal().len(), before);
}

#[test]
fn prunable_and_pruned_worktrees_keep_blocking_and_pruned_work_reports_recovery() {
    let repository =
        ROUND_THREE_PRUNABLE_AND_PRUNED_WORKTREES_KEEP_BLOCKING_AND_PRUNED_WORK_REPORTS_RECOVERY
            .instantiate();
    let PrunableAndPrunedWorktreesKeepBlockingAndPrunedWorkReportsRecoveryHistory {
        phase_worktree,
        reservation_id,
        protected_tip,
    } = recorded_history::read(repository.path());
    let worktree_parent = repository.path().join(".git/fixture-worktrees");
    fs::remove_dir_all(&phase_worktree).expect("worktree directory should be removed");
    let orphan_candidate = run_berth(repository.path(), &["check", "file:src/lib.rs", "--json"]);
    assert_eq!(orphan_candidate.status.code(), Some(1));
    assert!(
        json_output(&orphan_candidate)["payload"]["alerts"]
            .as_array()
            .is_some_and(|alerts| alerts
                .iter()
                .all(|alert| alert["kind"] == "merge_extent_unavailable"))
    );

    git(repository.path(), &["worktree", "prune", "--expire", "now"]);
    assert_orphan_recovery_evidence(repository.path(), &reservation_id, &protected_tip);

    let replacement_worktree = worktree_parent.as_path().join("replacement");
    GIT.add_worktree_without_hooks(
        repository.path(),
        &replacement_worktree,
        "recovered",
        "HEAD",
    );
    let recovered = run_berth(
        &replacement_worktree,
        &["resolve", &reservation_id, "--recovered", "--json"],
    );
    let recovered_json = json_output(&recovered);
    assert!(recovered.status.success());
    assert_eq!(recovered_json["status"], "recovered");
    assert!(
        recovered_json["payload"]["alerts"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    let renewed = run_berth(&replacement_worktree, &["renew", &reservation_id, "--json"]);
    assert!(renewed.status.success());
    assert!(
        json_output(&renewed)["payload"]["alerts"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
}

/// The state of the registrations when rehome runs.
#[derive(Clone, Copy, Debug)]
enum RehomeScenario {
    Removed,
    Moved,
    UnrelatedBranch,
    Detached,
    HolderBranch,
    InvalidIdentity,
    Prunable(PrunableIdentity),
    Checkout(CheckoutFault),
    SeveralRegistrations,
}

#[derive(Clone, Copy, Debug)]
enum PrunableIdentity {
    Missing,
    Different,
    Invalid,
    Holder,
}

#[derive(Clone, Copy, Debug)]
enum CheckoutFault {
    MissingGitFile,
    InaccessibleParent,
}

impl CheckoutFault {
    fn check_refusal(self, root: &Path, command: impl FnOnce() -> Output) -> Output {
        let parent = tempdir().expect("create the checkout parent");
        let checkout = parent.path().join("blocked");
        GIT.run_without_hooks(
            root,
            [
                "worktree",
                "add",
                "--detach",
                checkout.to_str().expect("checkout path"),
                "HEAD",
            ],
        );
        let admin = linked_worktree_administrative_directory(&checkout);
        let permissions = parent
            .path()
            .metadata()
            .expect("read the parent")
            .permissions();
        let reason = match self {
            Self::MissingGitFile => {
                fs::remove_file(checkout.join(".git")).expect("remove only the Git file");
                "the checkout path still exists"
            },
            Self::InaccessibleParent => {
                fixtures::checkout_files(&admin)
                    .expect("find the entry")
                    .write_id("00000000-0000-7000-8000-000000000123")
                    .expect("record a different identity");
                fs::set_permissions(parent.path(), fs::Permissions::from_mode(0o000))
                    .expect("deny access to the parent");
                "cannot check the checkout folder: Permission denied"
            },
        };
        let result = command();
        fs::set_permissions(parent.path(), permissions).expect("restore access to the parent");
        let response = json_output(&result);
        let message = response["message"].as_str().expect("read the refusal");
        let detail = format!(
            "{} (worktree {}): {reason}",
            admin.display(),
            checkout.display()
        );
        assert!(message.contains(&detail), "{message}");
        result
    }
}

impl PrunableIdentity {
    fn assert_reason(self, message: &str) {
        let correct_reason = match self {
            Self::Invalid => message.contains("cannot read the cargo-berth identity"),
            Self::Holder => {
                message.contains("the registration retains the recorded holder identity")
            },
            Self::Missing | Self::Different => false,
        };
        assert!(correct_reason, "{message}");
    }
}

fn leave_registration(root: &Path, checkout: &Path, identity: PrunableIdentity, holder: &str) {
    GIT.run_without_hooks(
        root,
        [
            "worktree",
            "add",
            "--detach",
            checkout.to_str().expect("checkout path"),
            "HEAD",
        ],
    );
    let admin = linked_worktree_administrative_directory(checkout);
    let file = fixtures::checkout_files(&admin)
        .expect("find the entry")
        .legacy_identity;
    let write = |contents: &str| fs::write(&file, contents).expect("write the identity");
    match identity {
        PrunableIdentity::Missing => {
            fs::write(root.join(".git/worktrees/.DS_Store"), "metadata")
                .expect("write a regular file beside the registrations");
        },
        PrunableIdentity::Different => write("00000000-0000-7000-8000-000000000123"),
        PrunableIdentity::Invalid => write("invalid"),
        PrunableIdentity::Holder => write(holder),
    }
    let path = checkout.canonicalize().expect("resolve the checkout");
    fs::remove_dir_all(checkout).expect("remove only the checkout");
    let listing = git_stdout(root, &["worktree", "list", "--porcelain"]);
    let header = format!("worktree {}", path.display());
    assert!(
        listing.split("\n\n").any(|record| {
            let mut lines = record.lines();
            lines.next() == Some(header.as_str())
                && lines.any(|line| line.split_whitespace().next() == Some("prunable"))
        }),
        "{listing}"
    );
}

#[test]
fn recreated_holder_ignores_a_prunable_registration_without_identity() {
    assert_recreated_holder_recovery(RehomeScenario::Prunable(PrunableIdentity::Missing));
}

#[test]
fn recreated_holder_ignores_a_prunable_registration_with_another_identity() {
    assert_recreated_holder_recovery(RehomeScenario::Prunable(PrunableIdentity::Different));
}

#[test]
fn recreated_holder_refuses_an_invalid_prunable_identity() {
    assert_recreated_holder_recovery(RehomeScenario::Prunable(PrunableIdentity::Invalid));
}

#[test]
fn recreated_holder_refuses_a_prunable_holder_identity() {
    assert_recreated_holder_recovery(RehomeScenario::Prunable(PrunableIdentity::Holder));
}

#[test]
fn recreated_holder_refuses_a_checkout_without_its_git_file() {
    assert_recreated_holder_recovery(RehomeScenario::Checkout(CheckoutFault::MissingGitFile));
}

#[test]
fn recreated_holder_refuses_an_inaccessible_checkout() {
    assert_recreated_holder_recovery(RehomeScenario::Checkout(CheckoutFault::InaccessibleParent));
}

#[test]
fn recreated_holder_names_only_the_blocking_registrations() {
    assert_recreated_holder_recovery(RehomeScenario::SeveralRegistrations);
}

#[test]
fn recreated_holder_recovers_only_after_the_old_identity_is_gone() {
    for scenario in [RehomeScenario::Removed, RehomeScenario::Moved] {
        assert_recreated_holder_recovery(scenario);
    }
}

#[test]
fn recreated_holder_ignores_unrelated_checkouts_without_an_identity() {
    for scenario in [RehomeScenario::UnrelatedBranch, RehomeScenario::Detached] {
        assert_recreated_holder_recovery(scenario);
    }
}

#[test]
fn recreated_holder_refuses_when_a_registration_prevents_verification() {
    for scenario in [
        RehomeScenario::HolderBranch,
        RehomeScenario::InvalidIdentity,
    ] {
        assert_recreated_holder_recovery(scenario);
    }
}

fn prepare_holder_registration(root: &Path, other: &Path, scenario: RehomeScenario) {
    let path = other.to_str().expect("read the checkout path");
    match scenario {
        RehomeScenario::Removed
        | RehomeScenario::Moved
        | RehomeScenario::Prunable(_)
        | RehomeScenario::Checkout(_) => {},
        RehomeScenario::SeveralRegistrations => {
            GIT.run_without_hooks(root, ["worktree", "add", path, HOLDER_BRANCH]);
            leave_registration(
                root,
                &other.with_file_name("broken"),
                PrunableIdentity::Invalid,
                "",
            );
            leave_registration(
                root,
                &other.with_file_name("ignored"),
                PrunableIdentity::Missing,
                "",
            );
        },
        RehomeScenario::UnrelatedBranch | RehomeScenario::InvalidIdentity => {
            GIT.add_worktree_without_hooks(root, other, "other", "HEAD");
            if matches!(scenario, RehomeScenario::InvalidIdentity) {
                let admin = linked_worktree_administrative_directory(other);
                fs::write(
                    fixtures::checkout_files(&admin)
                        .expect("find the entry")
                        .legacy_identity,
                    "invalid",
                )
                .expect("write an invalid identity");
            }
        },
        RehomeScenario::Detached => {
            GIT.run_without_hooks(root, ["worktree", "add", "--detach", path, "HEAD"]);
        },
        RehomeScenario::HolderBranch => {
            GIT.run_without_hooks(root, ["worktree", "add", path, HOLDER_BRANCH]);
        },
    }
}

fn replace_holder(root: &Path, holder: &Path, scenario: RehomeScenario) {
    let path = holder.to_str().expect("read the holder path");
    if matches!(scenario, RehomeScenario::Moved) {
        let moved = holder.with_file_name("moved");
        git(
            root,
            &[
                "worktree",
                "move",
                path,
                moved.to_str().expect("read the new path"),
            ],
        );
    } else {
        git(root, &["worktree", "remove", "--force", path]);
    }
    GIT.add_worktree_without_hooks(root, holder, "replacement-holder", "HEAD");
}

fn assert_recreated_holder_recovery(scenario: RehomeScenario) {
    let repository = initialized_repository();
    let parent = tempdir().expect("worktree parent should exist");
    let holder = parent.path().join("holder");
    GIT.add_worktree_without_hooks(repository.path(), &holder, HOLDER_BRANCH, "HEAD");
    let session = "recreated-holder-session";
    let claim = run_berth_with_session(
        &holder,
        &["claim", "file:surviving", "--run", FIRST_RUN, "--json"],
        session,
    );
    assert_success(&claim);
    let reservation = reservation_id(&claim);
    let old_id = Value::String(worktree_identity_and_marker_run(&holder).0);
    replace_holder(repository.path(), &holder, scenario);
    let mismatch = run_berth_with_session(&holder, &["check", "file:surviving", "--json"], session);
    assert_eq!(mismatch.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_coordination_identity_rejection(
        &json_output(&mismatch),
        "session_worktree_mismatch",
        &["rerun_from_holding_worktree"],
    );
    let arguments = [
        "resolve",
        &reservation,
        "--rehome",
        "--why",
        "the holder was recreated",
        "--json",
    ];
    let before = fs::read(repository.path().join(JOURNAL_PATH)).expect("journal should read");
    let wrong_path = run_berth(repository.path(), &arguments);
    assert!(
        !wrong_path.status.success(),
        "{}",
        String::from_utf8_lossy(&wrong_path.stdout)
    );
    assert_eq!(
        fs::read(repository.path().join(JOURNAL_PATH)).expect("journal should read"),
        before
    );
    prepare_holder_registration(repository.path(), &parent.path().join("other"), scenario);
    if let RehomeScenario::Prunable(identity) = scenario {
        leave_registration(
            repository.path(),
            &parent.path().join("gone"),
            identity,
            old_id.as_str().expect("holder identity"),
        );
    }
    let rehome = || run_berth_with_session(&holder, &arguments, session);
    let recovered = match scenario {
        RehomeScenario::Checkout(fault) => fault.check_refusal(repository.path(), rehome),
        _ => rehome(),
    };
    match scenario {
        RehomeScenario::Moved => {
            assert!(!recovered.status.success());
            assert!(
                json_output(&recovered)["message"]
                    .as_str()
                    .expect("refusal should have a message")
                    .contains(
                        "is still live. Run `git worktree list` to find its current worktree."
                    )
            );
            assert_eq!(
                fs::read(repository.path().join(JOURNAL_PATH)).expect("journal should read"),
                before
            );
        },
        RehomeScenario::HolderBranch
        | RehomeScenario::InvalidIdentity
        | RehomeScenario::Checkout(_)
        | RehomeScenario::SeveralRegistrations
        | RehomeScenario::Prunable(PrunableIdentity::Invalid | PrunableIdentity::Holder) => {
            assert_rehome_refusal(repository.path(), parent.path(), scenario, &recovered);
            assert_eq!(
                fs::read(repository.path().join(JOURNAL_PATH)).expect("read the journal"),
                before
            );
        },
        RehomeScenario::Removed
        | RehomeScenario::UnrelatedBranch
        | RehomeScenario::Detached
        | RehomeScenario::Prunable(PrunableIdentity::Missing | PrunableIdentity::Different) => {
            assert_recovered_holder(
                repository.path(),
                &holder,
                &reservation,
                &old_id,
                &recovered,
                session,
            );
        },
    }
}

fn assert_rehome_refusal(root: &Path, parent: &Path, scenario: RehomeScenario, recovered: &Output) {
    assert_eq!(
        recovered.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{scenario:?}"
    );
    let response = json_output(recovered);
    let message = response["message"].as_str().expect("read the refusal");
    match scenario {
        RehomeScenario::SeveralRegistrations => {
            assert_rehome_blockers(root, parent, message);
        },
        RehomeScenario::Prunable(identity) => identity.assert_reason(message),
        RehomeScenario::HolderBranch => assert!(
            message.contains("no cargo-berth identity on the recorded holder branch"),
            "{message}"
        ),
        RehomeScenario::InvalidIdentity => assert!(
            message.contains("cannot read the cargo-berth identity"),
            "{message}"
        ),
        _ => {},
    }
    assert!(
        message.contains("could not verify holder identity"),
        "{message}"
    );
}

fn assert_rehome_blockers(root: &Path, parent: &Path, message: &str) {
    for (name, reason) in [
        (
            "other",
            "no cargo-berth identity on the recorded holder branch",
        ),
        ("broken", "cannot read the cargo-berth identity"),
    ] {
        let admin = root.join(".git/worktrees").join(name);
        let path = parent.join(name);
        let detail = format!(
            "{} (worktree {}): {reason}",
            admin.display(),
            path.display()
        );
        assert!(message.contains(&detail), "{message}");
    }
    assert!(!message.contains("ignored"), "{message}");
}

fn assert_recovered_holder(
    repository: &Path,
    holder: &Path,
    reservation: &str,
    old_id: &Value,
    recovered: &Output,
    session: &str,
) {
    assert_success(recovered);
    let response = json_output(recovered);
    assert_eq!(response["status"], "recovered");
    assert_ne!(&response["payload"]["data"]["worktree_id"], old_id);
    assert_eq!(
        response["payload"]["data"]["worktree_id"],
        worktree_identity_and_marker_run(holder).0
    );
    assert_holder_recovery_audit(repository, reservation, old_id, &response);
    let checked = run_berth_with_session(holder, &["check", "file:surviving", "--json"], session);
    assert_success(&checked);
    let released = run_berth_with_session(holder, &["release", reservation, "--json"], session);
    fixtures::assert_integrated(&released);
    let board = run_berth(repository, &["board", "--json"]);
    assert_eq!(
        reservation_row(&json_output(&board), reservation)["lifecycle"]["stage"],
        "released"
    );
}

fn assert_holder_recovery_audit(
    repository: &Path,
    reservation: &str,
    old_id: &Value,
    response: &Value,
) {
    let event = journal_events(repository, "rebind_worktree")
        .into_iter()
        .find(|event| event["reservation_id"] == reservation)
        .expect("recovery should append the holder change");
    assert_eq!(event["previous_worktree_id"], *old_id);
    assert_eq!(
        event["current_worktree_id"],
        response["payload"]["data"]["worktree_id"]
    );
    assert_eq!(event["recovery"]["why"], "the holder was recreated");
    assert_eq!(
        event["actor"]["worktree"],
        response["payload"]["data"]["worktree_id"]
    );
    assert_eq!(event["actor"]["run"], FIRST_RUN);
}

#[test]
fn moved_worktree_keeps_its_identity_and_updates_its_recorded_root() {
    assert_moved_worktree_identity(|_, _, _| {});
}

#[test]
fn moved_worktree_keeps_its_identity_when_locked_before_the_first_read() {
    assert_moved_worktree_identity(assert_locked_worktree_protection);
}

#[test]
fn locked_worktree_protects_changes_after_the_last_observation() {
    let repository = initialized_repository();
    let parent = tempdir().expect("create the worktree parent");
    let holder = parent.path().join("original");
    GIT.add_worktree_without_hooks(repository.path(), &holder, "locked-phase", "HEAD");
    let claim = run_berth(
        &holder,
        &["claim", "file:moved", "--run", FIRST_RUN, "--json"],
    );
    assert_locked_worktree_protection(repository.path(), &holder, &reservation_id(&claim));
}

/// The edit hook of a session claims first, so the claim needs the same answer as the check.
#[test]
fn a_claim_refuses_a_reserved_file_of_a_holder_that_it_cannot_read() {
    let repository = initialized_repository();
    let parent = tempdir().expect("create the worktree parent");
    let holder = parent.path().join("holder");
    GIT.add_worktree_without_hooks(repository.path(), &holder, "unread-phase", "HEAD");
    let id = reservation_id(&run_berth(
        &holder,
        &["claim", "file:held.rs", "--run", FIRST_RUN, "--json"],
    ));
    assert_success(&run_berth(repository.path(), &["board", "--json"]));
    fs::write(
        linked_worktree_administrative_directory(&holder).join("index"),
        "not an index",
    )
    .expect("damage the index of the holder");
    let claim = |scope: &str| {
        run_berth(
            repository.path(),
            &["claim", scope, "--run", SECOND_RUN, "--json"],
        )
    };

    let refused = claim("file:held.rs");
    let refusal = json_output(&refused);
    assert_eq!(refused.status.code(), Some(6), "{refusal}");
    assert_eq!(refusal["status"], "holder_unread", "{refusal}");
    assert_eq!(refusal["blocked_by"], serde_json::json!([id]));
    assert_eq!(refusal["reservations"], serde_json::json!([]));

    // An overlap answer gives no knowledge of the present work of the holder.
    let answered = json_output(&run_berth(
        repository.path(),
        &[
            "claim",
            "file:held.rs",
            "--run",
            SECOND_RUN,
            "--override",
            &id,
            "--overlap-why",
            "the holder permits it",
            "--json",
        ],
    ));
    assert_eq!(answered["status"], "holder_unread", "{answered}");

    for (scope, alerts) in [("file:first.rs", 1), ("file:second.rs", 0)] {
        let claimed = json_output(&claim(scope));
        assert_eq!(claimed["status"], "claimed", "{claimed}");
        let stated = claimed["payload"]["alerts"]
            .as_array()
            .expect("a claim has alerts")
            .iter()
            .filter(|alert| alert["kind"] == "holder_unread")
            .count();
        assert_eq!(stated, alerts, "{claimed}");
    }
}

fn assert_locked_worktree_protection(root: &Path, checkout: &Path, id: &str) {
    let checkout = checkout.canonicalize().expect("resolve the checkout path");
    let path = checkout.to_str().expect("read the checkout path");
    git(root, &["worktree", "lock", path]);
    fs::write(checkout.join("moved"), "work in progress").expect("write the reserved path");
    fs::write(checkout.join("new.rs"), "new work").expect("write an unreserved path");
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    let response = json_output(&board);
    let data = &response["payload"]["data"];
    let holder = &board_reservation_snapshot(data, id)["holder"];
    assert_eq!(holder["worktree_root"], path);
    assert_eq!(holder["liveness"], "unavailable");
    assert_eq!(
        data["alerts"]["entries"],
        serde_json::json!([]),
        "{response}"
    );

    for scope in ["file:moved", "file:new.rs"] {
        let check = run_berth(root, &["check", scope, "--json"]);
        let refusal = json_output(&check);
        assert_eq!(check.status.code(), Some(1), "{refusal}");
        assert_eq!(refusal["status"], "blocked_by_overlap");
        assert_eq!(refusal["blocked_by"], serde_json::json!([id]));
        assert_eq!(
            refusal["payload"]["alerts"],
            serde_json::json!([]),
            "{refusal}"
        );
        assert!(
            !refusal.to_string().contains("--retire-orphan"),
            "{refusal}"
        );
    }
    git(root, &["worktree", "unlock", path]);
}

fn assert_moved_worktree_identity(after_move: impl FnOnce(&Path, &Path, &str)) {
    let repository = initialized_repository();
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let original_worktree = worktree_parent.path().join("original");
    let moved_worktree = worktree_parent.path().join("moved");
    GIT.add_worktree_without_hooks(repository.path(), &original_worktree, "moved-phase", "HEAD");
    let claim = run_berth(
        &original_worktree,
        &["claim", "file:moved", "--run", FIRST_RUN, "--json"],
    );
    let reservation_id = reservation_id(&claim);
    let entry = fixtures::checkout_files(&linked_worktree_administrative_directory(
        &original_worktree,
    ))
    .expect("find the entry")
    .identity;
    let before = fs::read(&entry).expect("read the original entry");
    git(
        repository.path(),
        &[
            "worktree",
            "move",
            original_worktree
                .to_str()
                .expect("original path should be UTF-8"),
            moved_worktree.to_str().expect("moved path should be UTF-8"),
        ],
    );

    after_move(repository.path(), &moved_worktree, &reservation_id);
    assert!(
        run_berth(&moved_worktree, &["renew", &reservation_id, "--json"])
            .status
            .success()
    );
    assert_eq!(
        run_berth(&moved_worktree, &["check", "file:moved", "--json"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(fs::read(entry).expect("read the moved entry"), before);
    let journal = fs::read_to_string(repository.path().join(JOURNAL_PATH))
        .expect("journal should read after relocation");
    assert!(journal.contains("\"op\":\"relocate_worktree\""));
    assert!(journal.contains(moved_worktree.to_str().expect("moved path should be UTF-8")));
}

#[test]
fn nul_porcelain_preserves_a_worktree_root_that_git_would_quote() {
    let repository = initialized_repository();
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let unusual_worktree = worktree_parent.path().join("phase\n\"backslash\\café");
    GIT.add_worktree_without_hooks(
        repository.path(),
        &unusual_worktree,
        "unusual-path-phase",
        "HEAD",
    );
    commit_file(
        &unusual_worktree,
        "unusual",
        "unusual path work\n",
        "unusual path work",
    );
    let claim = run_berth(
        &unusual_worktree,
        &["claim", "file:unusual", "--run", FIRST_RUN, "--json"],
    );
    let reservation_id = reservation_id(&claim);
    assert_reservation_open(&run_berth(
        &unusual_worktree,
        &["release", &reservation_id, "--json"],
    ));

    let blocked = run_berth(repository.path(), &["check", "file:unusual", "--json"]);

    assert_eq!(blocked.status.code(), Some(1));
    assert!(
        json_output(&blocked)["payload"]["alerts"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
}

#[test]
fn locked_missing_worktree_keeps_blocking_without_an_orphan_alert() {
    let repository = initialized_repository();
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let locked_worktree = worktree_parent.path().join("locked");
    GIT.add_worktree_without_hooks(repository.path(), &locked_worktree, "locked-phase", "HEAD");
    assert!(
        run_berth(
            &locked_worktree,
            &["claim", "tree:locked", "--run", FIRST_RUN, "--json"],
        )
        .status
        .success()
    );
    git(
        repository.path(),
        &[
            "worktree",
            "lock",
            locked_worktree
                .to_str()
                .expect("locked path should be UTF-8"),
        ],
    );
    fs::remove_dir_all(&locked_worktree).expect("locked worktree should be removable");

    let blocked = run_berth(repository.path(), &["check", "file:locked/file", "--json"]);
    assert_eq!(blocked.status.code(), Some(1));
    assert!(
        json_output(&blocked)["payload"]["alerts"]
            .as_array()
            .is_some_and(|alerts| alerts
                .iter()
                .all(|alert| alert["kind"] == "merge_extent_unavailable"))
    );
}

#[test]
fn locked_accessible_worktree_has_its_stale_marker_swept() {
    let repository = initialized_repository();
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let locked_worktree = worktree_parent.path().join("locked-accessible");
    GIT.add_worktree_without_hooks(
        repository.path(),
        &locked_worktree,
        "locked-accessible-phase",
        "HEAD",
    );
    commit_file(&locked_worktree, "locked", "locked work\n", "locked work");
    let claim = run_berth(
        &locked_worktree,
        &["claim", "file:locked", "--run", FIRST_RUN, "--json"],
    );
    let reservation_id = reservation_id(&claim);
    assert_reservation_open(&run_berth(
        &locked_worktree,
        &["release", &reservation_id, "--json"],
    ));
    let marker_path =
        fixtures::checkout_files(&linked_worktree_administrative_directory(&locked_worktree))
            .and_then(|files| files.marker())
            .expect("find the locked marker");
    fs::write(&marker_path, format!("{FIRST_RUN}\n"))
        .expect("stale locked-worktree marker should write");
    git(
        repository.path(),
        &[
            "worktree",
            "lock",
            locked_worktree
                .to_str()
                .expect("locked path should be UTF-8"),
        ],
    );

    let blocked = run_berth(repository.path(), &["check", "file:locked", "--json"]);

    assert_eq!(blocked.status.code(), Some(1));
    assert!(!marker_path.exists());
    assert!(
        json_output(&blocked)["payload"]["alerts"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
}

#[test]
fn journal_from_another_repository_is_rejected_before_projection_repair() {
    let source = initialized_repository();
    assert!(
        run_berth(
            source.path(),
            &["claim", "file:foreign", "--run", FIRST_RUN, "--json"],
        )
        .status
        .success()
    );
    let destination = initialized_repository();
    let recorded_id = fs::read_to_string(source.path().join(REPOSITORY_IDENTITY_PATH))
        .expect("source repository identity should read");
    let expected_id = fs::read_to_string(destination.path().join(REPOSITORY_IDENTITY_PATH))
        .expect("destination repository identity should read");
    fs::copy(
        source.path().join(JOURNAL_PATH),
        destination.path().join(JOURNAL_PATH),
    )
    .expect("foreign journal should copy");
    fs::remove_file(destination.path().join(PROJECTION_PATH))
        .expect("destination projection should delete");

    let refused = run_berth(destination.path(), &["check", "file:foreign", "--json"]);
    assert_eq!(refused.status.code(), Some(4));
    assert_eq!(
        json_output(&refused)["message"],
        format!(
            "cargo-berth check failed. journal at {} records repository instance {}, but \
             the ledger expects {}. Restore the original identity file from backup. Run `cargo-berth board --json`.",
            destination
                .path()
                .canonicalize()
                .expect("repository root")
                .join(JOURNAL_PATH)
                .display(),
            recorded_id.trim(),
            expected_id.trim()
        )
    );
    assert_eq!(
        run_berth(
            destination.path(),
            &["init", "--repair-projection", "--json"],
        )
        .status
        .code(),
        Some(4)
    );
}

#[test]
fn foreign_administrative_directory_is_refused_without_sweeping_its_marker() {
    let repository = initialized_repository();
    let foreign_repository = initialized_repository();
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let worktree = worktree_parent.path().join("local");
    let foreign_worktree = worktree_parent.path().join("foreign");
    GIT.add_worktree_without_hooks(repository.path(), &worktree, "local-phase", "HEAD");
    GIT.add_worktree_without_hooks(
        foreign_repository.path(),
        &foreign_worktree,
        "foreign-phase",
        "HEAD",
    );
    let local_claim = run_berth(
        &worktree,
        &["claim", "file:local", "--run", FIRST_RUN, "--json"],
    );
    assert!(local_claim.status.success());
    let local_reservation_id = reservation_id(&local_claim);
    assert!(
        run_berth(
            &foreign_worktree,
            &["claim", "file:foreign", "--run", SECOND_RUN, "--json"],
        )
        .status
        .success()
    );
    let foreign_dot_git = fs::read_to_string(foreign_worktree.join(".git"))
        .expect("foreign administrative pointer should read");
    let foreign_admin = linked_checkout::administrative_directory(&foreign_worktree);
    let foreign_marker = fixtures::checkout_files(&foreign_admin)
        .and_then(|files| files.marker())
        .expect("find the foreign marker");
    let marker_before = fs::read(&foreign_marker).expect("foreign marker should read");
    fs::write(worktree.join(".git"), foreign_dot_git)
        .expect("local administrative pointer should be replaceable");

    let blocked = run_berth(repository.path(), &["check", "file:local", "--json"]);
    assert_eq!(blocked.status.code(), Some(1));
    let board = run_berth(repository.path(), &["board", "--json"]);
    assert!(board.status.success());
    let board_envelope = json_output(&board);
    assert_eq!(
        board_reservation_snapshot(&board_envelope["payload"]["data"], &local_reservation_id,)["holder"]
            ["liveness"],
        "unknown"
    );
    assert_eq!(
        fs::read(foreign_marker).expect("foreign marker should remain"),
        marker_before
    );
    assert!(
        !fs::read_to_string(repository.path().join(JOURNAL_PATH))
            .expect("local journal should read")
            .contains("\"op\":\"relocate_worktree\"")
    );
}

#[test]
fn failed_head_deletion_preserves_the_release_and_retries_on_reconciliation() {
    let repository = initialized_repository();
    let root = repository.path();
    let id = reservation_id(&run_berth(
        root,
        &["claim", "file:held", "--run", FIRST_RUN, "--json"],
    ));
    let tip = git_stdout(root, &["rev-parse", "HEAD"]);
    let reference = format!("refs/cargo-berth/heads/{id}/{tip}");
    let lock = root.join(".git").join(format!("{reference}.lock"));
    fs::write(&lock, "").expect("block the ref deletion");
    let release = run_berth(
        root,
        &[
            "release",
            &id,
            "--abandon",
            "--why",
            "discard work",
            "--json",
        ],
    );
    assert_success(&release);
    let notice = String::from_utf8_lossy(&release.stderr);
    let diagnostic = notice
        .split_once(": ")
        .expect("Git diagnostic")
        .1
        .strip_suffix(". The next reconciliation will retry the deletion.\n")
        .expect("retry notice");
    let canonical = root.canonicalize().expect("resolve the repository root");
    assert_eq!(
        notice,
        format!(
            "Cannot remove the recorded HEAD reference {reference} at {}: {diagnostic}. The next reconciliation will retry the deletion.\n",
            canonical.display()
        )
    );
    assert_eq!(git_stdout(root, &["rev-parse", &reference]), tip);
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    let envelope = json_output(&board);
    let message = envelope["message"].as_str().expect("board message");
    let (_, notice) = message.split_once('\n').expect("deferred deletion notice");
    let diagnostic = notice
        .split_once(": ")
        .expect("lock diagnostic")
        .1
        .strip_suffix(". The next reconciliation will retry the deletion.")
        .expect("retry");
    assert!(diagnostic.starts_with(&format!(
        "git ref write refused by lock {} (written: ",
        lock.canonicalize().expect("lock path").display()
    )));
    assert_eq!(
        notice,
        format!(
            "Git refused deletion of the recorded HEAD reference {reference}: {diagnostic}. The next reconciliation will retry the deletion."
        )
    );
    assert_eq!(notice.matches("Git refused deletion").count(), 1);
    assert_eq!(board.stderr, b"");
    assert_eq!(git_stdout(root, &["rev-parse", &reference]), tip);
    fs::remove_file(lock).expect("allow the retry");
    assert_success(&run_berth(root, &["board", "--json"]));
    assert_eq!(
        git_stdout(root, &["for-each-ref", "--format=%(refname)", &reference]),
        ""
    );
}

#[test]
fn reconciliation_discards_an_interrupted_head_update() {
    let repository = initialized_repository();
    let root = repository.path();
    let id = reservation_id(&run_berth(
        root,
        &["claim", "file:held", "--run", FIRST_RUN, "--json"],
    ));
    let tip = git_stdout(root, &["rev-parse", "HEAD"]);
    let prefix = format!("refs/cargo-berth/heads/{id}");
    // Simulate an interruption after the ref write. The journal still names the original HEAD.
    let other = git_stdout(root, &["rev-parse", "HEAD^"]);
    git(root, &["update-ref", &format!("{prefix}/{other}"), &other]);
    git(root, &["pack-refs", "--all"]);
    assert_success(&run_berth(root, &["board", "--json"]));
    assert_eq!(
        git_stdout(root, &["for-each-ref", "--format=%(refname)", &prefix]),
        format!("{prefix}/{tip}")
    );
}

#[test]
fn first_release_accepts_separate_work_beside_an_unknown_holder() {
    check_unknown_holder_release(CheckpointChange::Separate);
    check_unknown_holder_release(CheckpointChange::Locked);
}

#[test]
fn first_release_refuses_a_restored_file_of_an_unknown_holder() {
    check_unknown_holder_release(CheckpointChange::RestoredFile);
}

#[test]
fn first_release_refuses_a_file_in_an_unknown_holders_folder() {
    check_unknown_holder_release(CheckpointChange::InFolder);
}

#[test]
fn first_release_refuses_a_path_that_cannot_form_a_file_scope() {
    check_unknown_holder_release(CheckpointChange::InvalidScope);
}

#[derive(Clone, Copy)]
enum CheckpointChange {
    Separate,
    Locked,
    RestoredFile,
    InFolder,
    InvalidScope,
}

fn check_unknown_holder_release(change: CheckpointChange) {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create the worktree parent");
    let holder = parent.path().join("holder");
    let other = parent.path().join("other");
    GIT.add_worktree_without_hooks(root, &holder, "holder", "HEAD");
    GIT.add_worktree_without_hooks(root, &other, "other", "HEAD");
    let scope = if matches!(change, CheckpointChange::InFolder) {
        "tree:held"
    } else {
        "file:held"
    };
    let foreign = reservation_id(&run_berth(
        &holder,
        &["claim", scope, "--run", FIRST_RUN, "--json"],
    ));
    let id = reservation_id(&run_berth(
        &other,
        &["claim", "file:other", "--run", SECOND_RUN, "--json"],
    ));

    // `GIT.run_without_hooks` disables the hooks so the fixture commits do not change the
    // reservations.
    fs::write(other.join("other"), "own work\n").expect("write the separate file");
    match change {
        CheckpointChange::Separate | CheckpointChange::Locked => {},
        CheckpointChange::RestoredFile => {
            fs::write(other.join("held"), "shared\n").expect("write the reserved file");
        },
        CheckpointChange::InFolder => {
            fs::create_dir(other.join("held")).expect("create the reserved folder");
            fs::write(other.join("held/child"), "shared\n").expect("write the child");
        },
        CheckpointChange::InvalidScope => {
            fs::write(other.join(r"bad\name"), "invalid scope\n").expect("write the Git path");
        },
    }
    GIT.run_without_hooks(&other, ["add", "-A"]);
    GIT.run_without_hooks(&other, ["commit", "--quiet", "-m", "record the work"]);
    let commit = git_stdout(&other, &["rev-parse", "HEAD"]);
    if matches!(
        change,
        CheckpointChange::RestoredFile | CheckpointChange::InvalidScope
    ) {
        let path = if matches!(change, CheckpointChange::RestoredFile) {
            "held"
        } else {
            r"bad\name"
        };
        fs::remove_file(other.join(path)).expect("restore the original tree entry");
        GIT.run_without_hooks(&other, ["commit", "-am", "restore the path"]);
    }

    let admin = linked_worktree_administrative_directory(&holder);
    fs::write(
        fixtures::checkout_files(&admin)
            .expect("find the entry")
            .identity,
        "invalid",
    )
    .expect("invalidate the holder identity");
    let expected = if matches!(change, CheckpointChange::Locked) {
        git(
            root,
            &["worktree", "lock", holder.to_str().expect("holder path")],
        );
        "unavailable"
    } else {
        "unknown"
    };
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    assert_eq!(
        board_reservation_snapshot(&json_output(&board)["payload"]["data"], &foreign)["holder"]["liveness"],
        expected
    );
    let journal = root.join(JOURNAL_PATH);
    let before = fs::read(&journal).expect("read the journal before release");
    let release = run_berth(&other, &["release", &id, "--json"]);
    let response = json_output(&release);
    if matches!(change, CheckpointChange::Separate) {
        assert_reservation_open(&release);
        assert_eq!(response["payload"]["data"]["status"], "checkpointed");
    } else {
        assert_eq!(
            release.status.code(),
            Some(USAGE_ERROR_EXIT_CODE),
            "{response}"
        );
        let message = response["message"].as_str().expect("read the refusal");
        assert_holder_diagnostic(change, message, &foreign, &id, &commit);
        assert_eq!(
            fs::read(journal).expect("read the journal after release"),
            before
        );
    }
}

fn assert_holder_diagnostic(
    change: CheckpointChange,
    message: &str,
    foreign: &str,
    id: &str,
    commit: &str,
) {
    if matches!(change, CheckpointChange::Locked) {
        assert!(message.contains(&format!("(holder of reservation {foreign}) for reservation {id}: the worktree registry has no resolved HEAD. The reservation remains active. Restore the checkpoint evidence. Run `cargo-berth release {id}`.")), "{message}");
    } else {
        assert!(message.contains(&format!("(holder of reservation {foreign}) for reservation {id}: cannot verify the worktree identity")), "{message}");
    }
    let retry = if matches!(change, CheckpointChange::Locked) {
        "Run"
    } else {
        "After that, run"
    };
    assert!(
        message.ends_with(&format!(" {retry} `cargo-berth release {id}`.")),
        "{message}"
    );
    assert_eq!(message.matches(foreign).count(), 1, "{message}");
    match change {
        CheckpointChange::RestoredFile | CheckpointChange::InFolder => {
            let path = if matches!(change, CheckpointChange::RestoredFile) {
                "held"
            } else {
                "held/child"
            };
            assert!(
                message.contains(&format!(
                    "Commit {commit} changes {path:?}. The holder's reservation protects this path."
                )),
                "{message}"
            );
            assert!(message.contains("with the holder's agreement"), "{message}");
        },
        CheckpointChange::InvalidScope => {
            assert!(
                message.contains(r"invalid repository-relative reservation scope path: bad\name"),
                "{message}"
            );
            assert!(!message.contains("protects this path"), "{message}");
        },
        CheckpointChange::Locked | CheckpointChange::Separate => {},
    }
}

#[test]
fn another_checkout_can_release_after_git_prunes_the_holder_branch() {
    release_after_pruning_holder(|_, _, _| {});
}

#[test]
fn unknown_kept_work_survives_branch_deletion_and_pruning() {
    release_after_pruning_holder(|root, id, tip| {
        let kept = run_berth(
            root,
            &[
                "release",
                id,
                "--keep-work",
                "--why",
                "continue later",
                "--json",
            ],
        );
        assert_success(&kept);
        let release = journal_events(root, "release")
            .into_iter()
            .find(|event| event["reservation_id"] == id)
            .expect("find the kept release");
        assert_eq!(release["kept_work"], serde_json::json!({"kind":"unknown"}));
        let reference = format!("refs/cargo-berth/heads/{id}/{tip}");
        assert_eq!(git_stdout(root, &["rev-parse", &reference]), tip);
        git(root, &["update-ref", "-d", &reference]);
        assert_success(&run_berth(root, &["board", "--json"]));
        assert_eq!(git_stdout(root, &["rev-parse", &reference]), tip);
    });
}

fn release_after_pruning_holder(after_removal: impl FnOnce(&Path, &str, &str)) {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create the worktree directory");
    let holder = parent.path().join("holder");
    let other = parent.path().join("other");
    let base = git_stdout(root, &["rev-parse", "HEAD"]);
    GIT.add_worktree_without_hooks(root, &holder, "holder", "HEAD");
    GIT.add_worktree_without_hooks(root, &other, "other", "HEAD");
    let id = reservation_id(&run_berth(
        &holder,
        &["claim", "file:held", "--run", FIRST_RUN, "--json"],
    ));
    let prefix = format!("refs/cargo-berth/heads/{id}");
    assert_eq!(
        git_stdout(root, &["rev-parse", &format!("{prefix}/{base}")]),
        base
    );
    commit_file(&holder, "held", "held\n", "holder work");
    let tip = git_stdout(&holder, &["rev-parse", "HEAD"]);
    assert_success(&run_berth(root, &["board", "--json"]));
    assert_eq!(
        git_stdout(root, &["for-each-ref", "--format=%(objectname)", &prefix]),
        tip
    );
    let other_id = reservation_id(&run_berth(
        &other,
        &["claim", "file:other", "--run", SECOND_RUN, "--json"],
    ));
    commit_file(&other, "other", "other\n", "other work");
    git(
        root,
        &[
            "worktree",
            "remove",
            "--force",
            holder.to_str().expect("holder path"),
        ],
    );
    after_removal(root, &id, &tip);
    git(root, &["branch", "-D", "holder"]);
    git(root, &["reflog", "expire", "--expire=now", "--all"]);
    git(root, &["gc", "--prune=now"]);
    assert_eq!(git_stdout(&other, &["merge-base", "HEAD", &tip]), base);
    let release = run_berth(&other, &["release", &other_id, "--json"]);
    assert_reservation_open(&release);
    assert_eq!(
        json_output(&release)["payload"]["data"]["status"],
        "checkpointed"
    );
}

#[test]
fn reconcile_reports_a_missing_head_and_repairs_the_next_claim() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create the worktree directory");
    let holder = parent.path().join("holder");
    GIT.add_worktree_without_hooks(root, &holder, "holder", "HEAD");
    let id = reservation_id(&run_berth(
        &holder,
        &["claim", "file:held", "--run", FIRST_RUN, "--json"],
    ));
    commit_file(&holder, "held", "held\n", "holder work");
    let tip = git_stdout(&holder, &["rev-parse", "HEAD"]);
    let other = reservation_id(&run_berth(
        root,
        &["claim", "file:other", "--run", SECOND_RUN, "--json"],
    ));
    assert_success(&run_berth(root, &["board", "--json"]));
    let base = git_stdout(root, &["rev-parse", "HEAD"]);
    let reference = format!("refs/cargo-berth/heads/{other}/{base}");
    git(
        root,
        &[
            "worktree",
            "remove",
            "--force",
            holder.to_str().expect("holder path"),
        ],
    );
    git(root, &["branch", "-D", "holder"]);
    git(
        root,
        &[
            "update-ref",
            "-d",
            &format!("refs/cargo-berth/heads/{id}/{tip}"),
        ],
    );
    git(root, &["update-ref", "-d", &reference]);
    git(root, &["reflog", "expire", "--expire=now", "--all"]);
    git(root, &["gc", "--prune=now"]);
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    assert_eq!(
        String::from_utf8_lossy(&board.stderr),
        format!(
            "Reservation {id} cannot retain its recorded HEAD {tip} because the commit is missing. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve {id} --retire-orphan --why <why>`.\n"
        )
    );
    assert_eq!(git_stdout(root, &["rev-parse", &reference]), base);
}

#[test]
fn reconciliation_repairs_a_retention_ref_after_the_checkpoint_append_survives_failure() {
    let repository = initialized_repository();
    let observer_parent = tempdir().expect("observer worktree parent should exist");
    let observer = observer_parent.path().join("observer");
    git(
        repository.path(),
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            observer.to_str().expect("observer path should be UTF-8"),
            "main",
        ],
    );
    git(repository.path(), &["switch", "--quiet", "-c", "retention"]);
    commit_file(repository.path(), "retained", "work\n", "retained work");
    let protected_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    let claim = run_berth(
        repository.path(),
        &["claim", "file:retained", "--run", FIRST_RUN, "--json"],
    );
    let reservation_id = reservation_id(&claim);
    let ref_namespace_blocker = repository.path().join(".git/refs/cargo-berth/reservations");
    fs::write(&ref_namespace_blocker, "blocks ref directory\n")
        .expect("ref namespace blocker should write");

    let failed_checkpoint = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert_eq!(failed_checkpoint.status.code(), Some(4));
    assert!(
        fs::read_to_string(repository.path().join(JOURNAL_PATH))
            .expect("journal should retain the checkpoint")
            .contains("\"op\":\"checkpoint\"")
    );
    fs::remove_file(ref_namespace_blocker).expect("ref namespace blocker should delete");
    fs::remove_file(fixtures::main_marker(repository.path()).expect("find the run marker"))
        .expect("failed checkpoint marker should remove for retention repair check");

    let blocked = run_berth(&observer, &["check", "file:retained", "--json"]);
    assert_eq!(blocked.status.code(), Some(1));
    let retention_ref = format!("refs/cargo-berth/reservations/{reservation_id}");
    assert_eq!(
        git_stdout(repository.path(), &["rev-parse", &retention_ref]),
        protected_tip
    );
    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should delete");
    assert!(run_berth(repository.path(), &["init"]).status.success());
    assert_eq!(
        git_stdout(repository.path(), &["rev-parse", &retention_ref]),
        protected_tip
    );
}

#[test]
fn active_checkpoint_release_reconciles_outstanding_retention_refs() {
    let repository = initialized_repository();
    git(
        repository.path(),
        &["switch", "--quiet", "-c", "release-reconcile"],
    );
    commit_file(repository.path(), "retained", "work\n", "retained work");
    let protected_tip = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    let first_claim = run_berth(
        repository.path(),
        &["claim", "file:retained", "--run", FIRST_RUN, "--json"],
    );
    let first_reservation_id = reservation_id(&first_claim);
    assert_reservation_open(&run_berth(
        repository.path(),
        &["release", &first_reservation_id, "--json"],
    ));
    let active_claim = run_berth(
        repository.path(),
        &["claim", "file:active", "--run", SECOND_RUN, "--json"],
    );
    let active_reservation_id = reservation_id(&active_claim);
    fs::write(repository.path().join("active"), "active work\n").expect("write the active file");
    GIT.run_without_hooks(repository.path(), ["add", "active"]);
    GIT.run_without_hooks(
        repository.path(),
        ["commit", "--quiet", "-m", "active work"],
    );
    let first_retention_ref = format!("refs/cargo-berth/reservations/{first_reservation_id}");
    GIT.run_without_hooks(
        repository.path(),
        ["update-ref", "-d", &first_retention_ref],
    );
    assert!(!GIT.succeeds(
        repository.path(),
        &["show-ref", "--verify", "--quiet", &first_retention_ref],
    ));
    let active_release = run_berth(
        repository.path(),
        &["release", &active_reservation_id, "--json"],
    );

    assert_reservation_open(&active_release);
    assert_eq!(
        git_stdout(repository.path(), &["rev-parse", &first_retention_ref]),
        protected_tip
    );
}

#[test]
fn release_ends_an_orphan_without_a_fresh_merge_extent() {
    let repository = initialized_repository();
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let phase_worktree = worktree_parent.path().join("release-alert");
    GIT.add_worktree_without_hooks(
        repository.path(),
        &phase_worktree,
        "release-alert-phase",
        "HEAD",
    );
    commit_file(
        &phase_worktree,
        "release-alert",
        "integrated work\n",
        "release alert work",
    );
    let claim = run_berth(
        &phase_worktree,
        &["claim", "file:release-alert", "--run", FIRST_RUN, "--json"],
    );
    let reservation_id = reservation_id(&claim);
    assert_reservation_open(&run_berth(
        &phase_worktree,
        &["release", &reservation_id, "--json"],
    ));
    fs::remove_dir_all(&phase_worktree).expect("phase worktree should be removed");
    git(repository.path(), &["worktree", "prune", "--expire", "now"]);
    git(
        repository.path(),
        &["merge", "--quiet", "--ff-only", "release-alert-phase"],
    );

    let settled = run_berth(repository.path(), &["board", "--json"]);
    assert!(settled.status.success());
    let settled_json = json_output(&settled);
    let reservation = reservation_row(&settled_json, &reservation_id);
    assert_eq!(reservation["lifecycle"]["stage"], "outstanding");
    assert_eq!(reservation["merge_extent"]["status"], "unavailable");
    assert_eq!(
        reservation["integration_evidence"]["status"]["status"],
        "integrated"
    );
    assert!(
        settled_json["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .expect("board alerts should exist")
            .iter()
            .any(|alert| alert["reservation_id"] == reservation_id
                && alert["kind"] == "orphaned_outstanding")
    );
    let repeated = run_berth(repository.path(), &["release", &reservation_id, "--json"]);
    assert_eq!(repeated.status.code(), Some(0));
    assert_eq!(
        json_output(&repeated)["payload"]["data"]["status"],
        "released"
    );
    assert!(
        json_output(&repeated)["payload"]["alerts"]
            .as_array()
            .is_none_or(|alerts| alerts
                .iter()
                .all(|alert| alert["kind"] != "orphaned_outstanding"))
    );
}

#[test]
fn check_rejects_invalid_coordination_identities_and_claim_renews_stale_markers() {
    let repository = initialized_repository();
    assert_marker_claim_revalidation(&repository);
    assert_stale_marker_check_and_new_claim(&repository);
    assert_check_session_rejections(&repository);
}

#[test]
fn rewritten_integration_reachability_leaves_the_mutation_lock_available() {
    let repository = initialized_repository();
    let earlier_trunk = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    advance_trunk_past(repository.path());
    let claim = run_berth(
        repository.path(),
        &[
            "claim",
            "file:locked-validation",
            "--run",
            FIRST_RUN,
            "--json",
        ],
    );
    let reservation_id = reservation_id(&claim);
    let mut resolution = PausedBerthProcess::spawn(
        repository.path(),
        &[
            "resolve",
            &reservation_id,
            "--integrated-as",
            &earlier_trunk,
            "--json",
        ],
        PAUSE_MODE_MERGE_BASE,
    );
    resolution.wait_until_paused();
    let competing_lock = fs::File::options()
        .read(true)
        .write(true)
        .open(repository.path().join(".git/cargo-berth/mutation.lock"))
        .expect("ledger mutation lock should exist");
    competing_lock
        .try_lock()
        .expect("recovery Git preparation must leave the mutation lock available");

    let contender = run_contended_berth(
        berth_command(BERTH_EXECUTABLE)
            .current_dir(repository.path())
            .args(["claim", "file:contender", "--run", SECOND_RUN, "--json"])
            .env_remove(RUN_ENVIRONMENT)
            .env_remove(SESSION_ENVIRONMENT),
        LOCK_CONTENTION_TOLERANCE,
    );

    assert_eq!(contender.status.code(), Some(6));
    assert_eq!(json_output(&contender)["status"], "contention");
    competing_lock
        .unlock()
        .expect("competing holder should unlock");
    let resolution = resolution.continue_and_wait();
    let resolution_envelope = json_output(&resolution);
    assert_eq!(
        resolution.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{resolution_envelope}"
    );
    assert!(
        resolution_envelope["message"]
            .as_str()
            .is_some_and(|message| {
                message.contains("protected checkpoint") && message.contains("cargo-berth release")
            }),
        "{resolution_envelope}"
    );
}

#[test]
fn identity_clear_session_reports_mutation_lock_contention() {
    let repository = initialized_repository();
    let session_id = "contended-clear-session";
    let claim = run_berth_with_session(
        repository.path(),
        &[
            "claim",
            "file:locked-session-clear",
            "--run",
            FIRST_RUN,
            "--json",
        ],
        session_id,
    );
    assert!(claim.status.success(), "{}", json_output(&claim));
    let competing_lock = fs::File::options()
        .read(true)
        .write(true)
        .open(repository.path().join(".git/cargo-berth/mutation.lock"))
        .expect("ledger mutation lock should exist");
    competing_lock.lock().expect("competing holder should lock");

    let clear_session = run_contended_berth(
        berth_command(BERTH_EXECUTABLE)
            .current_dir(repository.path())
            .args(["identity", "clear-session", "--json"])
            .env_remove(RUN_ENVIRONMENT)
            .env(SESSION_ENVIRONMENT, session_id),
        LOCK_CONTENTION_TOLERANCE,
    );

    assert_eq!(clear_session.status.code(), Some(6));
    assert_eq!(json_output(&clear_session)["status"], "contention");
    competing_lock
        .unlock()
        .expect("competing holder should unlock");
}

#[test]
fn marker_sweep_restores_the_marker_name_after_metadata_failure() {
    let repository = initialized_repository();
    assert!(
        run_berth(
            repository.path(),
            &["claim", "file:any", "--run", FIRST_RUN, "--json"]
        )
        .status
        .success()
    );
    let marker_path = fixtures::main_marker(repository.path()).expect("find the run marker");
    fs::remove_file(&marker_path).expect("published coordination marker should remove");
    symlink("missing-marker-target", &marker_path)
        .expect("broken coordination marker symlink should be created");

    let failed = run_berth(repository.path(), &["check", "file:any", "--json"]);

    assert_eq!(failed.status.code(), Some(4));
    assert_eq!(json_output(&failed)["status"], "ledger_unreadable");
    assert!(
        fs::symlink_metadata(marker_path).is_ok_and(|metadata| metadata.file_type().is_symlink())
    );
}

#[test]
fn explicit_projection_repair_recovers_ahead_caches_without_changing_the_journal() {
    let repository = initialized_repository();
    let journal_before =
        fs::read(repository.path().join(JOURNAL_PATH)).expect("journal should read");
    for field in ["generation", "journal_end_offset"] {
        let projection_path = repository.path().join(PROJECTION_PATH);
        let mut projection: serde_json::Value =
            serde_json::from_slice(&fs::read(&projection_path).expect("projection should read"))
                .expect("projection should parse");
        projection[field] = serde_json::Value::from(9);
        fs::write(
            &projection_path,
            serde_json::to_vec_pretty(&projection).expect("projection should serialize"),
        )
        .expect("ahead projection should write");

        let refused = run_berth(repository.path(), &["init", "--json"]);
        assert_eq!(refused.status.code(), Some(4));
        assert!(
            json_output(&refused)["message"]
                .as_str()
                .is_some_and(|message| message.contains("--repair-projection"))
        );
        let repaired = run_berth(
            repository.path(),
            &["init", "--repair-projection", "--json"],
        );
        assert!(repaired.status.success());
        assert_eq!(
            fs::read(repository.path().join(JOURNAL_PATH)).expect("journal should reread"),
            journal_before
        );
    }
}

#[test]
fn retire_orphan_removes_the_recorded_head_ref_immediately() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create the worktree directory");
    let id = create_active_orphan(root, parent.path(), "retire-head", "file:held", FIRST_RUN);
    let tip = git_stdout(root, &["rev-parse", "HEAD"]);
    let reference = format!("refs/cargo-berth/heads/{id}/{tip}");
    assert_eq!(git_stdout(root, &["rev-parse", &reference]), tip);
    assert_success(&run_berth(
        root,
        &[
            "resolve",
            &id,
            "--retire-orphan",
            "--why",
            "work ended",
            "--json",
        ],
    ));
    assert_eq!(
        git_stdout(root, &["for-each-ref", "--format=%(refname)", &reference]),
        ""
    );
}

#[test]
fn active_orphans_accept_confirmed_terminal_dispositions_without_a_checkpoint() {
    let repository = initialized_repository();
    let incomplete = run_berth(
        repository.path(),
        &[
            "resolve",
            "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d",
            "--retire-orphan",
            "--json",
        ],
    );
    assert_eq!(incomplete.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let worktree_parent = tempdir().expect("worktree parent should exist");
    let abandoned_id = create_active_orphan(
        repository.path(),
        worktree_parent.path(),
        "active-abandoned",
        "file:active-abandoned",
        FIRST_RUN,
    );
    let retired_id = create_active_orphan(
        repository.path(),
        worktree_parent.path(),
        "active-retired",
        "file:active-retired",
        SECOND_RUN,
    );
    assert_eq!(
        run_berth(repository.path(), &["release", &abandoned_id, "--json"])
            .status
            .code(),
        Some(USAGE_ERROR_EXIT_CODE)
    );

    let abandoned = run_berth(
        repository.path(),
        &[
            "resolve",
            &abandoned_id,
            "--abandon",
            "--why",
            "confirmed active orphan abandonment",
            "--json",
        ],
    );
    let retired = run_berth(
        repository.path(),
        &[
            "resolve",
            &retired_id,
            "--retire-orphan",
            "--why",
            "confirmed active orphan retirement",
            "--json",
        ],
    );

    assert!(abandoned.status.success());
    assert!(retired.status.success());
    assert_eq!(
        json_output(&abandoned)["payload"]["data"]["disposition"]["kind"],
        "abandoned"
    );
    assert_eq!(
        json_output(&retired)["payload"]["data"]["disposition"]["kind"],
        "retired_orphan"
    );
    let journal = fs::read_to_string(repository.path().join(JOURNAL_PATH))
        .expect("journal should read after active orphan retirement");
    assert!(!journal.contains("\"op\":\"checkpoint\""));
    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should delete");
    assert!(
        run_berth(
            repository.path(),
            &["init", "--repair-projection", "--json"]
        )
        .status
        .success()
    );
    assert!(journal.contains("confirmed active orphan abandonment"));
    assert!(journal.contains("confirmed active orphan retirement"));
    assert_eq!(
        run_berth(
            repository.path(),
            &["check", "file:active-abandoned", "--json"]
        )
        .status
        .code(),
        Some(0)
    );
    assert_eq!(
        run_berth(
            repository.path(),
            &["check", "file:active-retired", "--json"]
        )
        .status
        .code(),
        Some(0)
    );
}

#[test]
fn abandon_and_retire_dispositions_remain_distinct_after_replay() {
    let repository =
        BEFORE_ABANDON_AND_RETIRE_DISPOSITIONS_REMAIN_DISTINCT_AFTER_REPLAY.instantiate();
    let AbandonAndRetireDispositionsRemainDistinctAfterReplayState {
        abandoned_id,
        retired_id,
    } = recorded_history::read(repository.path());
    assert!(
        run_berth(repository.path(), &["board", "--json"])
            .status
            .success()
    );
    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should delete");
    assert!(run_berth(repository.path(), &["init"]).status.success());
    let replayed_journal = fs::read_to_string(repository.path().join(JOURNAL_PATH))
        .expect("journal should read after projection rebuild");
    assert!(replayed_journal.contains("user confirmed discard"));
    assert!(replayed_journal.contains("\"kind\":\"abandoned\""));
    assert!(replayed_journal.contains("user confirmed retirement"));
    assert!(replayed_journal.contains("\"kind\":\"retired_orphan\""));
    assert_eq!(
        run_berth(repository.path(), &["renew", &abandoned_id, "--json"])
            .status
            .code(),
        Some(USAGE_ERROR_EXIT_CODE)
    );
    assert_eq!(
        run_berth(repository.path(), &["renew", &retired_id, "--json"])
            .status
            .code(),
        Some(USAGE_ERROR_EXIT_CODE)
    );
    let trunk_commit = loose_refs::read_loose_ref(repository.path(), "refs/heads/main");
    for reservation_id in [&abandoned_id, &retired_id] {
        let rejected = run_berth(
            repository.path(),
            &[
                "resolve",
                reservation_id,
                "--integrated-as",
                &trunk_commit,
                "--json",
            ],
        );
        let rejected_json = json_output(&rejected);

        assert_eq!(rejected.status.code(), Some(USAGE_ERROR_EXIT_CODE));
        assert_eq!(rejected_json["status"], "invalid_input");
        assert_eq!(
            rejected_json["message"],
            format!(
                "Reservation {reservation_id} is already resolved. Run `cargo-berth board --reservation {reservation_id} --json` to inspect the disposition."
            )
        );
    }
}

#[test]
fn unresolved_trunk_alert_survives_and_defers_integrated_as_recovery() {
    let repository =
        BEFORE_UNRESOLVED_TRUNK_ALERT_SURVIVES_AND_DEFERS_INTEGRATED_AS_RECOVERY.instantiate();
    let UnresolvedTrunkAlertSurvivesAndDefersIntegratedAsRecoveryState {
        reservation_id,
        integrated_tip,
    } = recorded_history::read(repository.path());
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "branch",
            "-m",
            "trunk-unavailable",
        ],
    );

    // Renaming the branch is the first thing a pass sees, so that pass records the unresolved
    // trunk without speaking; every pass after it reads that row back and reports. See
    // `ReconciliationAction::confirmed_lost_evidence`.
    let deriving = run_berth(repository.path(), &["board", "--json"]);
    assert!(deriving.status.success());
    assert!(
        json_output(&deriving)["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .is_none_or(|alerts| {
                alerts
                    .iter()
                    .all(|alert| alert["kind"] != "lost_integration_evidence")
            }),
        "one pass alone must not report integration evidence lost: {:#}",
        json_output(&deriving)
    );

    for _ in 0..2 {
        let board = run_berth(repository.path(), &["board", "--json"]);
        assert!(board.status.success());
        let alert = json_output(&board)["payload"]["data"]["alerts"]["entries"]
            .as_array()
            .and_then(|alerts| {
                alerts.iter().find(|alert| {
                    alert["kind"] == "lost_integration_evidence"
                        && alert["reservation_id"] == reservation_id
                })
            })
            .cloned()
            .expect("the unresolved trunk alert should remain on each board");
        assert_eq!(alert["evidence_status"]["status"], "object_unknown");
        assert_eq!(alert["recovery"]["kind"], "resolve_trunk_first");
    }

    let unavailable = run_berth(
        repository.path(),
        &[
            "resolve",
            &reservation_id,
            "--integrated-as",
            &integrated_tip,
            "--json",
        ],
    );
    assert_eq!(unavailable.status.code(), Some(4));
    assert_eq!(json_output(&unavailable)["status"], "ledger_unreadable");
}

#[test]
fn retire_orphan_replaces_lost_integration_evidence_and_survives_replay() {
    let repository =
        ROUND_THREE_RETIRE_ORPHAN_REPLACES_LOST_INTEGRATION_EVIDENCE_AND_SURVIVES_REPLAY
            .instantiate();
    let RetireOrphanReplacesLostIntegrationEvidenceAndSurvivesReplayHistory { reservation_id } =
        recorded_history::read(repository.path());
    let retired = run_berth(
        repository.path(),
        &[
            "resolve",
            &reservation_id,
            "--retire-orphan",
            "--why",
            "work landed as a reworked commit",
            "--json",
        ],
    );
    assert!(retired.status.success(), "{:#}", json_output(&retired));
    assert_eq!(
        json_output(&retired)["payload"]["data"]["disposition"]["kind"],
        "retired_orphan"
    );

    // Git no longer revalidates the retired reservation, so no later pass reports lost evidence.
    let mut snapshot = serde_json::Value::Null;
    for _ in 0..2 {
        let board = json_output(&run_berth(repository.path(), &["board", "--json"]));
        assert!(
            lost_evidence_alert(&board, &reservation_id).is_none(),
            "{board:#}"
        );
        snapshot = board_reservation_snapshot(&board["payload"]["data"], &reservation_id).clone();
    }
    assert_eq!(
        snapshot["lifecycle"]["disposition"]["kind"],
        "retired_orphan"
    );
    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should delete");
    assert!(run_berth(repository.path(), &["init"]).status.success());
    let replayed = json_output(&run_berth(repository.path(), &["board", "--json"]));
    assert!(
        lost_evidence_alert(&replayed, &reservation_id).is_none(),
        "{replayed:#}"
    );
    assert_eq!(
        board_reservation_snapshot(&replayed["payload"]["data"], &reservation_id),
        &snapshot
    );
    assert_retire_orphan_is_already_resolved(repository.path(), &reservation_id);
}

#[test]
fn rewritten_integration_replacement_validates_evidence() {
    let sources = BEFORE_REWRITTEN_INTEGRATION_REPLACEMENT_VALIDATES_EVIDENCE.instantiate();
    let RewrittenIntegrationReplacementValidatesEvidenceState {
        rewritten_id,
        unreachable_tip,
    } = recorded_history::read(sources.path());
    let repository = sources.path();
    let rejected = run_berth(
        repository,
        &[
            "resolve",
            &rewritten_id,
            "--integrated-as",
            &unreachable_tip,
            "--json",
        ],
    );
    assert_eq!(rejected.status.code(), Some(USAGE_ERROR_EXIT_CODE));

    // The existing trunk tip does not carry the rewritten work. Accepting it would
    // record a witness that ancestry alone keeps valid; no extra commit is needed
    // to exercise that content rejection or the later reset to missing evidence.
    let unrelated_commit = loose_refs::read_loose_ref(repository, "refs/heads/main");
    assert_integrated_as_lacks_the_work(
        repository,
        &rewritten_id,
        &unrelated_commit,
        &unreachable_tip,
        ExpectedRetirementAdvice::Withheld,
    );

    // A trunk commit carrying identical scoped content proves the work, so reconciliation
    // settles the reservation on that commit before any resolution runs.
    commit_rewritten_trunk_without_hooks(repository, "squashed integration");
    let squashed_commit = loose_refs::read_loose_ref(repository, "refs/heads/main");
    let settlement = json_output(&run_berth(
        repository,
        &["release", &rewritten_id, "--json"],
    ));
    assert_eq!(settlement["status"], "integrated", "{settlement:#}");
    // Revalidate the disposition the release itself just recorded; no hook settled it first.
    let settled = json_output(&run_berth(
        repository,
        &["release", &rewritten_id, "--json"],
    ));
    assert_eq!(settled["status"], "integrated", "{settled:#}");
    assert_eq!(
        settled["payload"]["data"]["evidence"]["witness"]["commit"],
        squashed_commit.as_str()
    );

    // The released reservation is non-blocking, so replacing its lost evidence is refused for
    // a trunk commit lacking the work and accepted for one carrying identical scoped content.
}

#[test]
fn manual_orphan_recovery_accepts_the_reservation_target() {
    let repo = IntegrationRepository::from_recorded_template(
        liveness_fixtures::HISTORY_MANUAL_ORPHAN_RECOVERY_ACCEPTS_THE_RESERVATION_TARGET,
    );
    let liveness_fixtures::ManualOrphanRecoveryAcceptsTheReservationTargetHistory {
        id,
        protected_tip,
    } = recorded_history::read(repo.root());
    repo.git(
        &repo.integration,
        &["merge", "--no-ff", "--no-edit", &protected_tip],
    );
    let resolved = repo.run(
        repo.root(),
        &["resolve", &id, "--integrated-as", &protected_tip, "--json"],
    );
    assert_success(&resolved);
    let resolution = json(&resolved);
    assert_eq!(
        resolution["payload"]["data"]["disposition"]["evidence"],
        protected_tip
    );
}

#[test]
fn rewritten_integration_replacement_accepts_equivalent_content() {
    let sources =
        liveness_fixtures::HISTORY_REWRITTEN_INTEGRATION_REPLACEMENT_ACCEPTS_EQUIVALENT_CONTENT
            .instantiate();
    let liveness_fixtures::RewrittenIntegrationReplacementAcceptsEquivalentContentHistory {
        rewritten_id,
        unreachable_tip,
        unrelated_commit,
    } = recorded_history::read(sources.path());
    let repository = sources.path();
    lose_the_integration_witness(repository, &rewritten_id, &unrelated_commit);
    assert_integrated_as_lacks_the_work(
        repository,
        &rewritten_id,
        &unrelated_commit,
        &unreachable_tip,
        ExpectedRetirementAdvice::Offered,
    );
    commit_rewritten_trunk_without_hooks(repository, "squashed again");
    let equivalent_commit = loose_refs::read_loose_ref(repository, "refs/heads/main");
    replace_the_integration_evidence(repository, &rewritten_id, &equivalent_commit);
}

#[test]
fn rewritten_integration_replacement_accepts_merged_ancestry() {
    let sources =
        liveness_fixtures::HISTORY_REWRITTEN_INTEGRATION_REPLACEMENT_ACCEPTS_MERGED_ANCESTRY
            .instantiate();
    let liveness_fixtures::RewrittenIntegrationReplacementAcceptsMergedAncestryHistory {
        rewritten_id,
        unrelated_commit,
    } = recorded_history::read(sources.path());
    let repository = sources.path();
    // Merging the work branch makes the protected tip an ancestor of the replacement evidence.
    lose_the_integration_witness(repository, &rewritten_id, &unrelated_commit);
    GIT.run_without_hooks(
        repository,
        [
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "merge the rewritten work",
            "rewritten",
        ],
    );
    let merge_commit = loose_refs::read_loose_ref(repository, "refs/heads/main");
    replace_the_integration_evidence(repository, &rewritten_id, &merge_commit);
    assert_eq!(
        fs::read_to_string(repository.join(JOURNAL_PATH))
            .expect("journal should read")
            .matches("\"op\":\"replace_release_disposition\"")
            .count(),
        2
    );
    assert_eq!(
        run_berth(repository, &["check", "file:rewritten", "--json"])
            .status
            .code(),
        Some(0)
    );
}

fn remove_clean_holder(root: &Path) -> AbsentHolderHistory {
    let history: AbsentHolderHistory = recorded_history::read(root);
    advance_trunk_past(root);
    assert_success(&run_berth(root, &["board", "--json"]));
    remove_integration_holder(root, &history);
    history
}

#[test]
fn release_refuses_a_checkout_without_its_git_file() {
    check_checkout_release(CheckoutFault::MissingGitFile);
}

#[test]
fn release_refuses_an_inaccessible_checkout() {
    check_checkout_release(CheckoutFault::InaccessibleParent);
}

fn check_checkout_release(fault: CheckoutFault) {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history = remove_clean_holder(root);
    assert_success(&run_berth(root, &["board", "--json"]));
    let journal = root.join(JOURNAL_PATH);
    let before = fs::read(&journal).expect("read the journal");
    let release = fault.check_refusal(root, || {
        run_berth(root, &["release", &history.reservation_id, "--json"])
    });
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_eq!(fs::read(journal).expect("read the journal"), before);
}

#[test]
fn release_ignores_a_prunable_registration_without_identity() {
    check_prunable_release(PrunableIdentity::Missing);
}

#[test]
fn release_ignores_a_prunable_registration_with_another_identity() {
    check_prunable_release(PrunableIdentity::Different);
}

#[test]
fn release_refuses_a_prunable_registration_with_an_invalid_identity() {
    check_prunable_release(PrunableIdentity::Invalid);
}

#[test]
fn release_refuses_a_prunable_holder_identity() {
    check_prunable_release(PrunableIdentity::Holder);
}

fn check_prunable_release(identity: PrunableIdentity) {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    let holder = worktree_identity_and_marker_run(&history.holder).0;
    let history = remove_clean_holder(root);
    let parent = tempdir().expect("create the worktree parent");
    // Record the removal before we compare the journal across the release command.
    assert_success(&run_berth(root, &["board", "--json"]));
    leave_registration(root, &parent.path().join("gone"), identity, &holder);
    let journal = root.join(JOURNAL_PATH);
    let before = fs::read(&journal).expect("read the journal");
    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    match identity {
        PrunableIdentity::Missing | PrunableIdentity::Different => {
            assert_success(&release);
            assert_eq!(json_output(&release)["status"], "integrated");
        },
        PrunableIdentity::Invalid | PrunableIdentity::Holder => {
            assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
            let response = json_output(&release);
            let message = response["message"].as_str().expect("read the refusal");
            identity.assert_reason(message);
            if matches!(identity, PrunableIdentity::Invalid) {
                check_registration_errors(root, parent.path(), &history.reservation_id, &holder);
            }
            assert!(!message.contains("cargo-berth board"), "{message}");
            assert_eq!(fs::read(journal).expect("read the journal"), before);
        },
    }
}

fn check_registration_errors(root: &Path, parent: &Path, reservation: &str, holder: &str) {
    leave_registration(
        root,
        &parent.join("second"),
        PrunableIdentity::Invalid,
        holder,
    );
    let registrations = root.join(".git/worktrees");
    let broken = registrations.join("broken");
    fs::create_dir(&broken).expect("create a registration without gitdir");
    let retry = run_berth(root, &["release", reservation, "--json"]);
    assert_eq!(retry.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let response = json_output(&retry);
    let message = response["message"].as_str().expect("read the refusal");
    for name in ["gone", "second"] {
        let admin = registrations.join(name);
        let checkout = parent.join(name);
        assert!(
            message.contains(&format!(
                "{} (worktree {}): cannot read the cargo-berth identity",
                admin.display(),
                checkout.display()
            )),
            "{message}"
        );
    }
    assert_eq!(
        message.matches(&broken.display().to_string()).count(),
        1,
        "{message}"
    );
    assert!(
        message.contains(&broken.join("gitdir").display().to_string()),
        "{message}"
    );
    assert!(
        message.contains("read the linked worktree registration"),
        "{message}"
    );
}

#[test]
fn release_ignores_a_detached_build_among_153_registrations() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history = remove_clean_holder(root);
    let parent = tempdir().expect("create the build directory");
    let build = parent.path().join("build");
    // Write the linked checkout metadata directly to avoid 152 Git processes.
    for index in 1..=152 {
        let checkout = build.join(index.to_string());
        let admin = root.join(".git/worktrees").join(index.to_string());
        fs::create_dir_all(&checkout).expect("create the checkout");
        fs::create_dir_all(&admin).expect("create the registration");
        fs::write(
            checkout.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .expect("link the checkout");
        fs::write(
            admin.join("gitdir"),
            format!("{}/.git\n", checkout.display()),
        )
        .expect("link the registration");
        fs::write(admin.join("commondir"), "../..\n").expect("link the common directory");
        File::open(admin.join("commondir"))
            .expect("open the registration")
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(index))
            .expect("give each checkout a distinct mark");
        fs::write(admin.join("HEAD"), format!("{}\n", history.work_head)).expect("detach HEAD");
        if index != 3 {
            fixtures::checkout_files(&admin)
                .expect("find the entry")
                .write_id(&format!("00000000-0000-7000-8000-{index:012}"))
                .expect("write the identity");
        }
    }
    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_success(&release);
    assert_eq!(json_output(&release)["status"], "integrated");
}

#[test]
fn release_names_the_replacement_checkout_and_recorded_holder()
-> Result<(), Box<dyn std::error::Error>> {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    let old = worktree_identity_and_marker_run(&history.holder).0;
    let history = remove_clean_holder(root);
    GIT.add_worktree_without_hooks(root, &history.holder, "replacement", "HEAD");
    let admin = linked_worktree_administrative_directory(&history.holder);
    let replacement = "00000000-0000-7000-8000-000000000123";
    fixtures::checkout_files(&admin)?.write_id(replacement)?;

    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let envelope = json_output(&release);
    assert_eq!(envelope["status"], "invalid_input");
    let id = &history.reservation_id;
    let expected = format!(
        "A replacement checkout with identity {replacement} occupies {}. \
         Reservation {id} belongs to the previous holder {old}. \
         The reservation remains active. \
         Run `git merge-base --is-ancestor {} main`. \
         If Git exits with code 0, move or remove the replacement checkout from `{0}`. \
         Once that path no longer exists, run `cargo-berth release {id}`.",
        history.holder.display(),
        history.work_head
    );
    assert_eq!(envelope["message"], expected);
    let terminal = run_berth(root, &["release", id]);
    assert_eq!(terminal.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_eq!(terminal.stdout, format!("{expected}\n").as_bytes());

    let parent = tempdir()?;
    let (other, _, other_id) = claimed_lane(root, parent.path(), "other", 123, SECOND_RUN);
    commit_file(&other, "other", "work", "keep the other reservation open");
    remove_lane(root, &other);
    GIT.add_worktree_without_hooks(root, &other, "other-replacement", "lane-other");
    let repeated = run_berth(root, &["release", id]);
    assert_eq!(repeated.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let text = String::from_utf8(repeated.stdout)?;
    assert!(text.starts_with(&expected));
    assert!(text.contains(&format!("cargo-berth resolve {other_id} --recovered")));
    assert!(!text.contains(&format!("cargo-berth resolve {id} --recovered")));

    let json = run_berth(root, &["release", id, "--json"]);
    assert_eq!(json.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let answer = json_output(&json);
    let alerts = answer["payload"]["alerts"]
        .as_array()
        .ok_or("missing alerts")?;
    let has_recovery = |reservation: &str| {
        alerts.iter().any(|alert| {
            alert["kind"] == "holder_without_checkout"
                && alert["data"]["reservation_id"] == reservation
        })
    };
    assert!(!has_recovery(id));
    assert!(has_recovery(&other_id));
    Ok(())
}

#[test]
fn release_blocks_a_missing_identity_at_the_holder_path() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history = remove_clean_holder(root);
    GIT.add_worktree_without_hooks(root, &history.holder, "replacement", "HEAD");
    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let envelope = json_output(&release);
    assert_eq!(envelope["status"], "invalid_input");
    let message = envelope["message"].as_str().expect("release message");
    assert!(message.contains("no cargo-berth identity"), "{message}");
    assert!(
        message.contains(&history.holder.display().to_string()),
        "{message}"
    );

    fs::remove_dir_all(&history.holder).expect("leave the registration without a checkout");
    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let response = json_output(&release);
    let message = response["message"].as_str().expect("read the refusal");
    assert!(
        message.contains("no cargo-berth identity at the recorded holder path"),
        "{message}"
    );
}

#[test]
fn release_blocks_a_missing_identity_on_the_holder_branch() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history = remove_clean_holder(root);
    let parent = tempdir().expect("create the worktree parent");
    let replacement = parent.path().join("replacement");
    GIT.run_without_hooks(
        root,
        [
            "worktree",
            "add",
            replacement.to_str().expect("checkout path"),
            "absent-holder",
        ],
    );
    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let envelope = json_output(&release);
    assert_eq!(envelope["status"], "invalid_input");
    let message = envelope["message"].as_str().expect("release message");
    assert!(message.contains("no cargo-berth identity"), "{message}");
    assert!(message.contains("refs/heads/absent-holder"), "{message}");

    let head = linked_worktree_administrative_directory(&replacement).join("HEAD");
    let saved = fs::read(&head).expect("read the replacement HEAD");
    fs::write(&head, []).expect("empty the replacement HEAD");
    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    fs::write(head, saved).expect("restore the replacement HEAD");
    let envelope = json_output(&release);
    assert_eq!(
        release.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{envelope}"
    );
    assert_eq!(envelope["status"], "invalid_input");
    let message = envelope["message"].as_str().expect("release message");
    assert!(
        message.contains("no cargo-berth identity, and its HEAD cannot be read"),
        "{message}"
    );

    fs::remove_dir_all(&replacement).expect("leave the registration without a checkout");
    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let response = json_output(&release);
    let message = response["message"].as_str().expect("read the refusal");
    assert!(
        message.contains(
            "no cargo-berth identity on the recorded holder branch refs/heads/absent-holder"
        ),
        "{message}"
    );
}

#[test]
fn release_names_each_registration_that_blocks_proof_of_holder_absence() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history = remove_clean_holder(root);
    let parent = tempdir().expect("create the worktree parent");
    let missing = parent.path().join("missing");
    let invalid = parent.path().join("invalid");
    GIT.run_without_hooks(
        root,
        [
            "worktree",
            "add",
            missing.to_str().expect("checkout path"),
            "absent-holder",
        ],
    );
    GIT.add_worktree_without_hooks(root, &invalid, "invalid", "HEAD");
    let missing_admin = linked_worktree_administrative_directory(&missing);
    let invalid_admin = linked_worktree_administrative_directory(&invalid);
    fs::write(
        fixtures::checkout_files(&invalid_admin)
            .expect("find the entry")
            .legacy_identity,
        "invalid",
    )
    .expect("write an invalid identity");

    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let envelope = json_output(&release);
    assert_eq!(envelope["status"], "invalid_input");
    let message = envelope["message"].as_str().expect("release message");
    assert!(
        message.contains(&history.holder.display().to_string()),
        "{message}"
    );
    assert!(message.contains("was not found"), "{message}");
    assert!(
        message.contains(&format!(
            "{} (worktree {}): no cargo-berth identity",
            missing_admin.display(),
            missing.display()
        )),
        "{message}"
    );
    assert!(
        message.contains(&format!(
            "{} (worktree {}): cannot read the cargo-berth identity",
            invalid_admin.display(),
            invalid.display()
        )),
        "{message}"
    );
    assert!(message.contains("cargo-berth board"), "{message}");
    assert_success(&run_berth(&missing, &["board", "--json"]));
    assert!(
        fixtures::checkout_files(&missing_admin)
            .expect("find the entry")
            .identity
            .is_file()
    );
}

#[test]
fn release_keeps_the_live_holder_message() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    let id = history.reservation_id;
    let release = run_berth(root, &["release", &id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let envelope = json_output(&release);
    assert_eq!(envelope["status"], "invalid_input");
    assert_eq!(
        envelope["message"],
        format!(
            "reservation {id} is active in another worktree and must be checkpointed from its holder. In {}, run `cargo-berth release {id}`.",
            history.holder.display()
        )
    );

    complete_pass(root);
    let admin = linked_worktree_administrative_directory(&history.holder);
    let record = fixtures::checkout_files(&admin)
        .expect("find the entry")
        .identity;
    assert!(
        !fixtures::checkout_files(&admin)
            .expect("find the entry")
            .legacy_identity
            .exists()
    );
    fs::write(record, "{").expect("damage the entry");
    let refused = run_berth(root, &["release", &id, "--json"]);
    assert_eq!(refused.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let response = json_output(&refused);
    assert_eq!(response["status"], "invalid_input");
    PrunableIdentity::Invalid
        .assert_reason(response["message"].as_str().expect("read the refusal"));
}

#[test]
fn release_uses_the_absent_holders_clean_merged_head() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    advance_trunk_past(root);
    assert_success(&run_berth(root, &["board", "--json"]));
    remove_integration_holder(root, &history);
    git(root, &["branch", "-d", "absent-holder"]);

    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_success(&release);
    assert_eq!(json_output(&release)["status"], "integrated");
    let board = json_output(&run_berth(root, &["board", "--json"]));
    let row = reservation_row(&board, &history.reservation_id);
    assert_eq!(row["lifecycle"]["stage"], "released");
    let checkpoint = journal_events(root, "checkpoint")
        .into_iter()
        .find(|event| event["reservation_id"] == history.reservation_id)
        .expect("find the release checkpoint");
    assert_eq!(checkpoint["protected_tip"], history.work_head);
}

#[test]
fn release_keeps_an_absent_holder_when_its_branch_has_new_work() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    advance_trunk_past(root);
    assert_success(&run_berth(root, &["board", "--json"]));
    commit_file(
        &history.holder,
        HOLDER_WORK_PATH,
        "new work\n",
        "edit after observation",
    );
    remove_integration_holder(root, &history);

    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let board = json_output(&run_berth(root, &["board", "--json"]));
    assert_eq!(
        reservation_row(&board, &history.reservation_id)["lifecycle"]["stage"],
        "active"
    );
}

#[test]
fn release_rechecks_the_last_protected_head_after_the_holder_disappears() {
    let repository = MERGED_ACTIVE_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    remove_integration_holder(root, &history);
    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_success(&release);
    assert_eq!(json_output(&release)["status"], "integrated");
}

#[test]
fn release_keeps_an_absent_holders_unmerged_head() {
    let repository = LATER_UNMERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    remove_integration_holder(root, &history);
    git(root, &["branch", "-D", "absent-holder"]);
    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert!(
        json_output(&release)["message"]
            .as_str()
            .expect("read the refusal")
            .contains(&history.work_head)
    );
    let board = json_output(&run_berth(root, &["board", "--json"]));
    assert_eq!(
        reservation_row(&board, &history.reservation_id)["lifecycle"]["stage"],
        "active"
    );
}

#[test]
fn release_keeps_an_absent_holders_work_from_an_earlier_comparison() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    remove_holder_with_kept_work(root, &history);

    let id = &history.reservation_id;
    let message = pending_holder_refusal(root, &["release", id, "--json"]);
    assert!(
        message.contains("No record confirms a clean HEAD"),
        "{message}"
    );
    assert!(message.contains(HOLDER_WORK_PATH), "{message}");
    let board = json_output(&run_berth(root, &["board", "--json"]));
    assert_eq!(reservation_row(&board, id)["lifecycle"]["stage"], "active");
}

#[test]
fn release_keeps_later_work_when_only_the_removed_holders_checkpoint_landed() {
    let repository = LATER_UNMERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    let id = &history.reservation_id;
    assert_reservation_open(&run_berth(&history.holder, &["release", id, "--json"]));
    remove_holder_with_kept_work(root, &history);

    let release = run_berth(root, &["release", id, "--json"]);
    let answer = json_output(&release);
    assert_eq!(
        release.status.code(),
        Some(RESERVATION_UNJUDGED_EXIT_CODE),
        "{answer}"
    );
    assert_eq!(answer["payload"]["reservation_state"], "open", "{answer}");
    assert_eq!(
        answer["payload"]["cause"]["kind"], "git_inconclusive",
        "{answer}"
    );
    let detail = answer["payload"]["cause"]["detail"]
        .as_str()
        .expect("cause detail");
    assert!(detail.contains(HOLDER_WORK_PATH), "{answer}");
    let message = answer["message"].as_str().expect("release message");
    assert!(message.contains(HOLDER_WORK_PATH), "{message}");
    assert_absent_holder_recovery_steps(message, id);
    assert_eq!(
        answer["payload"]["data"]["evidence"]["status"], "object_unknown",
        "{answer}"
    );
    let board = json_output(&run_berth(root, &["board", "--json"]));
    assert_eq!(
        reservation_row(&board, id)["lifecycle"]["stage"],
        "outstanding"
    );
}

#[test]
fn recovery_after_release_refusal_protects_later_work_in_the_replacement_worktree() {
    let repository = LATER_UNMERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    let id = &history.reservation_id;
    assert_reservation_open(&run_berth(&history.holder, &["release", id, "--json"]));
    remove_holder_with_kept_work(root, &history);
    let release = run_berth(root, &["release", id, "--json"]);
    assert_eq!(release.status.code(), Some(RESERVATION_UNJUDGED_EXIT_CODE));
    let answer = json_output(&release);
    assert_absent_holder_recovery_steps(answer["message"].as_str().expect("release message"), id);

    let parent = tempdir().expect("create the worktree parent");
    let replacement = parent.path().join("replacement");
    let path = replacement.to_str().expect("replacement path");
    GIT.run_without_hooks(root, ["worktree", "add", path, "later-work"]);
    let recovered = run_berth(&replacement, &["resolve", id, "--recovered", "--json"]);
    assert_success(&recovered);
    assert_eq!(json_output(&recovered)["status"], "recovered");
    let board = json_output(&run_berth(root, &["board", "--json"]));
    let row = reservation_row(&board, id);
    assert_eq!(row["lifecycle"]["stage"], "outstanding", "{board}");
    assert_eq!(row["merge_extent"]["status"], "protected", "{board}");
    assert!(
        row["merge_extent"]["scopes"]
            .as_array()
            .expect("protected scopes")
            .iter()
            .any(|scope| scope["path"] == HOLDER_WORK_PATH),
        "{board}"
    );
}

#[test]
fn release_reports_later_claim_branch_work_before_kept_paths() {
    let repository = LATER_UNMERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    let id = &history.reservation_id;
    assert_reservation_open(&run_berth(&history.holder, &["release", id, "--json"]));
    remove_holder_with_kept_work(root, &history);
    GIT.run_without_hooks(root, ["switch", "--quiet", "absent-holder"]);
    commit_file(
        root,
        HOLDER_WORK_PATH,
        "later change\n",
        "later claim branch work",
    );
    GIT.run_without_hooks(root, ["switch", "--quiet", "main"]);

    let release = run_berth(root, &["release", id, "--json"]);
    assert_reservation_open(&release);
    let answer = json_output(&release);
    assert_eq!(answer["status"], "outstanding", "{answer}");
    let message = answer["message"].as_str().expect("release message");
    assert!(
        message.contains("has the work of the saved commit"),
        "{message}"
    );
    assert!(message.contains(HOLDER_WORK_PATH), "{message}");
    assert!(
        message.contains("later work of refs/heads/absent-holder"),
        "{message}"
    );
}

/// The target contains the claim branch. Only the second branch contains the later change.
fn remove_holder_with_kept_work(root: &Path, history: &AbsentHolderHistory) {
    let holder = &history.holder;
    let upstream = "refs/heads/base";
    GIT.run_without_hooks(holder, ["switch", "--quiet", "-c", "later-work"]);
    commit_file(
        holder,
        HOLDER_WORK_PATH,
        "work on another branch\n",
        "later work",
    );
    GIT.run_without_hooks(root, ["merge", "--quiet", "--ff-only", "absent-holder"]);
    GIT.run_without_hooks(root, ["update-ref", upstream, "main"]);
    git(root, &["config", "branch.main.remote", "."]);
    git(root, &["config", "branch.main.merge", upstream]);
    let id = &history.reservation_id;
    let board = json_output(&run_berth(root, &["board", "--json"]));
    let extent = &reservation_row(&board, id)["merge_extent"];
    assert_eq!(extent["status"], "protected", "{board}");
    assert_eq!(
        extent["key"]["head"],
        git_stdout(holder, &["rev-parse", "HEAD"])
    );

    GIT.run_without_hooks(root, ["update-ref", "-d", upstream]);
    GIT.run_without_hooks(holder, ["switch", "--quiet", "absent-holder"]);
    let board = json_output(&run_berth(root, &["board", "--json"]));
    let retained = &reservation_row(&board, id)["merge_extent"]["retained_evidence"];
    assert_eq!(retained["key"]["head"], history.work_head, "{board}");
    assert_eq!(retained["kept"][0]["path"], HOLDER_WORK_PATH, "{board}");
    remove_integration_holder(root, history);
    GIT.run_without_hooks(root, ["update-ref", upstream, "main"]);
}

#[test]
fn release_keeps_recorded_edits_when_only_the_commit_reaches_trunk() {
    let repository = LATER_UNMERGED_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    fs::write(history.holder.join(HOLDER_WORK_PATH), "pending edit\n").expect("edit the held file");
    assert_success(&run_berth(root, &["board", "--json"]));
    remove_integration_holder(root, &history);
    git(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "--ff-only",
            &history.work_head,
        ],
    );

    let release = run_berth(root, &["release", &history.reservation_id, "--json"]);
    assert_eq!(release.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    let board = json_output(&run_berth(root, &["board", "--json"]));
    assert_eq!(
        reservation_row(&board, &history.reservation_id)["lifecycle"]["stage"],
        "active"
    );
}

#[test]
fn release_reports_an_unmerged_orphan_checkpoint_as_outstanding() {
    let repository =
        ROUND_THREE_PRUNABLE_AND_PRUNED_WORKTREES_KEEP_BLOCKING_AND_PRUNED_WORK_REPORTS_RECOVERY
            .instantiate();
    let PrunableAndPrunedWorktreesKeepBlockingAndPrunedWorkReportsRecoveryHistory {
        phase_worktree,
        reservation_id,
        protected_tip,
    } = recorded_history::read(repository.path());
    let root = repository.path();
    git(
        root,
        &[
            "worktree",
            "remove",
            "--force",
            phase_worktree.to_str().expect("holder path"),
        ],
    );
    let release = run_berth(root, &["release", &reservation_id, "--json"]);
    assert_reservation_open(&release);
    let response = json_output(&release);
    assert_eq!(response["status"], "outstanding");
    assert_eq!(
        orphan_alert(&response)["data"]["protected_tip"],
        protected_tip
    );
    assert_eq!(
        orphan_alert(&response)["data"]["object_availability"],
        "available"
    );
}

#[test]
fn absent_holder_integrates_without_checkpoint_and_replays() {
    let repository = MERGED_ACTIVE_HOLDER.instantiate();
    let history: AbsentHolderHistory = recorded_history::read(repository.path());
    remove_integration_holder(repository.path(), &history);
    let resolved = run_berth(
        repository.path(),
        &[
            "resolve",
            &history.reservation_id,
            "--integrated-as",
            &history.target,
            "--json",
        ],
    );
    assert_success(&resolved);
    let events = read_journal(repository.path());
    assert!(!events.iter().any(|event| event["op"] == "checkpoint"));
    let integrated = events
        .iter()
        .find(|event| event["op"] == "integrate_absent_holder")
        .expect("checkpoint-free integration should have an audit event");
    assert_eq!(integrated["evidence"]["work_head"], history.work_head);
    assert_eq!(integrated["evidence"]["target"], history.target);
    assert_eq!(
        integrated["evidence"]["reason"],
        "holder_absent_and_head_integrated"
    );
    assert!(integrated["actor"]["worktree"].is_string());
    assert!(integrated["actor"]["run"].is_string());
    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should remove");
    assert_success(&run_berth(
        repository.path(),
        &["init", "--repair-projection", "--json"],
    ));
    let board = run_berth(repository.path(), &["board", "--json"]);
    assert_success(&board);
    let board = json_output(&board);
    let reservation = reservation_row(&board, &history.reservation_id);
    assert_eq!(reservation["lifecycle"]["stage"], "released");
    let lifecycle = run_berth(
        repository.path(),
        &["board", "--reservation", &history.reservation_id, "--json"],
    );
    assert_success(&lifecycle);
    assert_eq!(
        json_output(&lifecycle)["payload"]["data"]["lifecycle"]["status"],
        "released_without_checkpoint"
    );
    assert_eq!(
        reservation["integration_evidence"]["status"]["status"],
        "integrated"
    );
    assert_ended_release(repository.path(), &history.reservation_id, 0, "integrated");
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "reset",
            "--hard",
            &history.claim_head,
        ],
    );
    let rewritten = run_berth(repository.path(), &["board", "--json"]);
    assert_success(&rewritten);
    let rewritten = json_output(&rewritten);
    assert_eq!(
        reservation_row(&rewritten, &history.reservation_id)["integration_evidence"]["status"]["status"],
        "trunk_rewritten"
    );
    assert_ended_release(
        repository.path(),
        &history.reservation_id,
        BLOCKED_BY_ORDERING_EXIT_CODE,
        "trunk_rewritten",
    );
}

/// An integration that `resolve --integrated-as` recorded without a checkpoint.
struct IntegrationWithoutCheckpoint {
    integration_repository: IntegrationRepository,
    id:                     String,
    work:                   String,
    target_before:          String,
    main_before:            String,
}

impl IntegrationWithoutCheckpoint {
    fn new() -> Self {
        let integration_repository =
            IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
        let lane = integration_repository.lane(ABSENT_TARGET_LANE, "integration");
        let claim = integration_repository.claim(&lane, "file:lane.txt", SECOND_RUN, None);
        assert_success(&claim);
        let id = json(&claim)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("reservation id")
            .to_owned();
        integration_repository.commit_file(&lane, "lane.txt", "work\n", "lane work");
        let work = integration_repository.git_stdout(&lane, &["rev-parse", "HEAD"]);
        let target_before = integration_repository
            .git_stdout(&integration_repository.integration, &["rev-parse", "HEAD"]);
        let main_before = integration_repository
            .git_stdout(integration_repository.root(), &["rev-parse", "HEAD"]);
        let integration_without_checkpoint = Self {
            integration_repository,
            id,
            work,
            target_before,
            main_before,
        };
        let Self {
            integration_repository,
            id,
            work,
            ..
        } = &integration_without_checkpoint;
        let merge = ["merge", "--quiet", "--ff-only", work];
        integration_repository.git_without_hooks(&integration_repository.integration, &merge);
        integration_repository.git_without_hooks(integration_repository.root(), &merge);
        let lane = lane.to_str().expect("lane path");
        integration_repository.git(
            integration_repository.root(),
            &["worktree", "remove", "--force", lane],
        );
        assert_success(&integration_repository.run(
            integration_repository.root(),
            &["resolve", id, "--integrated-as", work, "--json"],
        ));
        integration_without_checkpoint
    }

    fn reset(&self, root: &Path, commit: &str) {
        self.integration_repository
            .git_without_hooks(root, &["reset", "--quiet", "--hard", commit]);
    }
}

/// `main` keeps the integrated commit, and the reservation target loses it.
#[test]
fn lost_integration_without_checkpoint_names_the_reservation_target() {
    let integration_without_checkpoint = IntegrationWithoutCheckpoint::new();
    let integration_repository = &integration_without_checkpoint.integration_repository;
    integration_without_checkpoint.reset(
        &integration_repository.integration,
        &integration_without_checkpoint.target_before,
    );

    let answer = assert_ended_release(
        integration_repository.root(),
        &integration_without_checkpoint.id,
        BLOCKED_BY_ORDERING_EXIT_CODE,
        "trunk_rewritten",
    );
    let message = answer["message"].as_str().expect("release message");
    assert!(message.contains("refs/heads/integration"), "{message}");
    assert!(!message.contains("refs/heads/main"), "{message}");
}

/// Git loses the integrated commit, so the ended reservation keeps exit code 0.
#[test]
fn unreadable_integration_without_checkpoint_names_the_missing_commit() {
    let integration_without_checkpoint = IntegrationWithoutCheckpoint::new();
    let integration_repository = &integration_without_checkpoint.integration_repository;
    let work = &integration_without_checkpoint.work;
    integration_without_checkpoint.reset(
        &integration_repository.integration,
        &integration_without_checkpoint.target_before,
    );
    integration_without_checkpoint.reset(
        integration_repository.root(),
        &integration_without_checkpoint.main_before,
    );
    integration_repository.git_without_hooks(
        integration_repository.root(),
        &["branch", "-D", ABSENT_TARGET_LANE],
    );
    remove_loose_object(integration_repository.root(), work);

    let answer = assert_ended_release(
        integration_repository.root(),
        &integration_without_checkpoint.id,
        0,
        "object_unknown",
    );
    let message = answer["message"].as_str().expect("release message");
    assert!(message.contains(work), "{message}");
    assert!(message.contains("was already released"), "{message}");
}

/// Release an integration that has no checkpoint, and check its exit code and its evidence.
#[track_caller]
fn assert_ended_release(root: &Path, id: &str, exit_code: i32, evidence: &str) -> Value {
    let release = run_berth(root, &["release", id, "--json"]);
    let answer = json_output(&release);
    assert_eq!(release.status.code(), Some(exit_code), "{answer}");
    assert_eq!(answer["exit_code"], exit_code, "{answer}");
    assert_eq!(answer["status"], evidence, "{answer}");
    let payload = &answer["payload"];
    assert_eq!(payload["reservation_state"], "already_ended", "{answer}");
    assert_eq!(payload["data"]["status"], "already_settled", "{answer}");
    assert_eq!(payload["data"]["evidence"]["status"], evidence, "{answer}");
    assert_eq!(
        payload["data"]["disposition"]["kind"], "rewritten_integration",
        "{answer}"
    );
    answer
}

#[test]
fn checkpoint_free_replay_keeps_journaled_head_after_extent_changes() {
    let repository = MERGED_ACTIVE_HOLDER.instantiate();
    let history: AbsentHolderHistory = recorded_history::read(repository.path());
    assert_ne!(history.work_head, history.claim_head);
    remove_integration_holder(repository.path(), &history);
    assert_success(&run_berth(
        repository.path(),
        &[
            "resolve",
            &history.reservation_id,
            "--integrated-as",
            &history.target,
            "--json",
        ],
    ));
    append_changed_merge_extent(repository.path(), &history);
    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should remove");
    assert_success(&run_berth(
        repository.path(),
        &["init", "--repair-projection", "--json"],
    ));
    let board = run_berth(repository.path(), &["board", "--json"]);
    assert_success(&board);
    let board = json_output(&board);
    let reservation = reservation_row(&board, &history.reservation_id);
    assert_eq!(
        reservation["merge_extent"]["at_release"]["key"]["head"],
        history.claim_head
    );
    assert_eq!(
        reservation["integration_evidence"]["status"]["status"],
        "integrated"
    );
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "reset",
            "--hard",
            &history.claim_head,
        ],
    );
    let board = run_berth(repository.path(), &["board", "--json"]);
    assert_success(&board);
    let board = json_output(&board);
    assert_eq!(
        reservation_row(&board, &history.reservation_id)["integration_evidence"]["status"]["status"],
        "trunk_rewritten",
        "the board must judge journaled work head {} instead of merge extent head {}",
        history.work_head,
        history.claim_head
    );
    let replacement = run_berth(
        repository.path(),
        &[
            "resolve",
            &history.reservation_id,
            "--integrated-as",
            &history.claim_head,
            "--json",
        ],
    );
    assert_eq!(replacement.status.code(), Some(USAGE_ERROR_EXIT_CODE));
    assert_eq!(
        json_output(&replacement)["message"],
        format!(
            "Reservation {} needs a protected checkpoint. Run `cargo-berth release {}`.",
            history.reservation_id, history.reservation_id,
        )
    );
}

fn append_changed_merge_extent(root: &Path, history: &AbsentHolderHistory) {
    let path = root.join(JOURNAL_PATH);
    let mut journal = fs::read_to_string(&path).expect("journal should read");
    let previous = last_journal_event(root);
    let integrated = journal_events(root, "integrate_absent_holder")
        .into_iter()
        .next()
        .expect("integration should be journaled");
    assert_eq!(integrated["evidence"]["work_head"], history.work_head);
    let mut event = serde_json::json!({
        "op": "merge_extent_observed",
        "event_id": uuid::Uuid::now_v7().to_string(),
        "projection_generation": previous["projection_generation"]
            .as_u64().expect("generation should exist") + 1,
        "reservation_id": history.reservation_id,
        "extent": {
            "status": "empty",
            "key": {
                "trunk": history.target,
                "head": history.claim_head,
                "working_tree": {"tracked_paths": [], "untracked_paths": []},
            },
        },
        "run_status": "ended",
    });
    for field in ["schema_version", "actor", "at"] {
        event[field] = previous[field].clone();
    }
    journal.push_str(&event.to_string());
    journal.push('\n');
    fs::write(path, journal).expect("changed merge extent should append");
}

fn remove_holder_with_pending_paths(root: &Path) -> AbsentHolderHistory {
    let history: AbsentHolderHistory = recorded_history::read(root);
    fs::write(history.holder.join(HOLDER_WORK_PATH), "pending edit\n").expect("edit tracked file");
    fs::write(history.holder.join("new.txt"), "pending file\n").expect("write untracked file");
    assert_success(&run_berth(root, &["board", "--json"]));
    remove_integration_holder(root, &history);
    history
}

fn pending_holder_refusal(root: &Path, args: &[&str]) -> String {
    let output = run_berth(root, args);
    let response = json_output(&output);
    assert_eq!(
        output.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{response}"
    );
    assert_eq!(response["status"], "invalid_input", "{response}");
    response["message"]
        .as_str()
        .expect("read refusal")
        .to_owned()
}

fn assert_pending_holder_guidance(message: &str, id: &str) {
    assert!(message.contains("2 pending paths"), "{message}");
    assert_absent_holder_recovery_steps(message, id);
}

fn assert_absent_holder_recovery_steps(message: &str, id: &str) {
    assert!(message.contains(&format!("Recover surviving work with `cargo-berth resolve {id} --recovered` from a replacement worktree that contains this work. If the owner confirms the work landed or is not needed, run `cargo-berth resolve {id} --retire-orphan --why <reason>`.")), "{message}");
    assert!(!message.contains("cargo-berth release"), "{message}");
}

#[test]
fn pending_holder_release_names_recovery() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history = remove_holder_with_pending_paths(root);
    let id = &history.reservation_id;
    let message = pending_holder_refusal(root, &["release", id, "--json"]);
    assert_pending_holder_guidance(&message, id);
}

#[test]
fn pending_holder_integration_names_recovery() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let root = repository.path();
    let history = remove_holder_with_pending_paths(root);
    let id = &history.reservation_id;
    let unrelated = tempfile::tempdir().expect("create unrelated worktree directory");
    GIT.add_worktree_without_hooks(root, &unrelated.path().join("other"), "other", "HEAD");
    let message = pending_holder_refusal(
        root,
        &["resolve", id, "--integrated-as", &history.target, "--json"],
    );
    assert_pending_holder_guidance(&message, id);
}

#[test]
fn pending_holder_retirement_succeeds_after_either_refusal() {
    for release in [true, false] {
        let repository = CLEAN_MERGED_HOLDER.instantiate();
        let root = repository.path();
        let history = remove_holder_with_pending_paths(root);
        let id = &history.reservation_id;
        let message = if release {
            pending_holder_refusal(root, &["release", id, "--json"])
        } else {
            pending_holder_refusal(
                root,
                &["resolve", id, "--integrated-as", &history.target, "--json"],
            )
        };
        assert_pending_holder_guidance(&message, id);
        let retired = run_berth(
            root,
            &[
                "resolve",
                id,
                "--retire-orphan",
                "--why",
                "Owner confirmed the pending edits are unnecessary",
                "--json",
            ],
        );
        assert_success(&retired);
        let board = json_output(&run_berth(root, &["board", "--json"]));
        assert_eq!(
            reservation_row(&board, id)["lifecycle"]["stage"],
            "released"
        );
    }
}

#[test]
fn pending_holder_clean_head_still_allows_release() {
    let repository = MERGED_ACTIVE_HOLDER.instantiate();
    let root = repository.path();
    let history: AbsentHolderHistory = recorded_history::read(root);
    remove_integration_holder(root, &history);
    assert_checkpoint_free_refusal(root, &history, &history.claim_head);
    assert_success(&run_berth(
        root,
        &["release", &history.reservation_id, "--json"],
    ));
    assert!(journal_events(root, "checkpoint").iter().any(|event| {
        event["reservation_id"] == history.reservation_id
            && event["protected_tip"] == history.work_head
    }));
}

#[test]
fn absent_holder_refuses_an_ancestor_target_that_lacks_its_work_head() {
    let repository = MERGED_ACTIVE_HOLDER.instantiate();
    let history: AbsentHolderHistory = recorded_history::read(repository.path());
    remove_integration_holder(repository.path(), &history);
    assert_checkpoint_free_refusal(repository.path(), &history, &history.claim_head);
}

#[test]
fn absent_holder_refuses_a_later_unmerged_commit_after_its_claim_head_landed() {
    let repository = LATER_UNMERGED_HOLDER.instantiate();
    let history: AbsentHolderHistory = recorded_history::read(repository.path());
    assert_ne!(history.work_head, history.claim_head);
    assert_ne!(history.work_head, history.target);
    remove_integration_holder(repository.path(), &history);
    assert_checkpoint_free_refusal(repository.path(), &history, &history.target);
}

#[cfg(unix)]
#[test]
fn checkpoint_free_integration_accepts_a_clean_live_holder() {
    enum LiveHolderState {
        RecordedHead,
        LaterMergedHead,
        #[cfg(target_os = "linux")]
        UntrackedNonUtf8Path,
        StagedNonUtf8Path,
    }

    for state in [
        LiveHolderState::RecordedHead,
        #[cfg(target_os = "linux")]
        LiveHolderState::UntrackedNonUtf8Path,
        LiveHolderState::StagedNonUtf8Path,
        LiveHolderState::LaterMergedHead,
    ] {
        let repository = CLEAN_MERGED_HOLDER.instantiate();
        let root = repository.path();
        let history: AbsentHolderHistory = recorded_history::read(root);
        assert_clean_integrated_holder(root, &history, &history.holder);

        match state {
            LiveHolderState::RecordedHead => {},
            LiveHolderState::LaterMergedHead => {
                // Keep the reservation active through reconciliation of the shared holder.
                assert_success(&run_berth_with_session(
                    &history.holder,
                    &["claim", "file:sibling.txt", "--target", "main", "--json"],
                    "live-holder-sibling",
                ));
                fs::write(history.holder.join(HOLDER_WORK_PATH), "later merged work\n")
                    .expect("scoped edit should write");
                git(&history.holder, &["add", HOLDER_WORK_PATH]);
                GIT.run_without_hooks(&history.holder, ["commit", "--quiet", "-m", "later work"]);
                GIT.run_without_hooks(root, ["merge", "--quiet", "--ff-only", "absent-holder"]);
            },
            #[cfg(target_os = "linux")]
            LiveHolderState::UntrackedNonUtf8Path => {
                let path = OsStr::from_bytes(b"outside-scope-\xff");
                fs::write(history.holder.join(path), "untracked work\n")
                    .expect("untracked file should write");
            },
            LiveHolderState::StagedNonUtf8Path => {
                fs::write(history.holder.join("outside-scope"), "untracked work\n")
                    .expect("untracked file should write");
                let blob = git_stdout(&history.holder, &["hash-object", "-w", "outside-scope"]);
                GIT.run(
                    &history.holder,
                    [
                        OsStr::new("update-index"),
                        OsStr::new("--add"),
                        OsStr::new("--cacheinfo"),
                        OsStr::new("100644"),
                        OsStr::new(&blob),
                        OsStr::from_bytes(b"outside-scope-\xff"),
                    ],
                );
            },
        }

        let work_head = git_stdout(&history.holder, &["rev-parse", "HEAD"]);
        let target = git_stdout(root, &["rev-parse", "HEAD"]);
        if matches!(state, LiveHolderState::LaterMergedHead) {
            assert_ne!(work_head, history.work_head);
        }
        assert_live_holder_integration(root, &history, &target, &work_head);
    }
}

#[test]
fn checkpoint_free_integration_accepts_a_clean_live_holder_at_a_moved_path() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let history: AbsentHolderHistory = recorded_history::read(repository.path());
    let moved = history.holder.with_file_name("moved-holder");
    git(
        repository.path(),
        &[
            "worktree",
            "move",
            history.holder.to_str().expect("holder path"),
            moved.to_str().expect("moved path"),
        ],
    );
    assert_clean_integrated_holder(repository.path(), &history, &moved);
    advance_trunk_past(repository.path());
    let target = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    assert_live_holder_integration(repository.path(), &history, &target, &history.work_head);
}

#[test]
fn checkpoint_free_integration_refuses_a_live_holder_with_scoped_changes() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let history: AbsentHolderHistory = recorded_history::read(repository.path());
    fs::write(
        history.holder.join(HOLDER_WORK_PATH),
        "uncommitted holder work\n",
    )
    .expect("scoped edit should write");
    assert_checkpoint_free_refusal(repository.path(), &history, &history.target);
}

#[test]
fn checkpoint_free_integration_refuses_a_live_holder_with_an_unmerged_head() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let history: AbsentHolderHistory = recorded_history::read(repository.path());
    git(&history.holder, &["checkout", "--quiet", "--detach"]);
    fs::write(
        history.holder.join(HOLDER_WORK_PATH),
        "unmerged holder work\n",
    )
    .expect("scoped edit should write");
    git(&history.holder, &["add", HOLDER_WORK_PATH]);
    GIT.run_without_hooks(
        &history.holder,
        ["commit", "--quiet", "-m", "unmerged holder work"],
    );
    assert_checkpoint_free_refusal(repository.path(), &history, &history.target);
}

#[test]
fn checkpoint_free_integration_refuses_an_unverifiable_registration() {
    let repository = CLEAN_MERGED_HOLDER.instantiate();
    let history: AbsentHolderHistory = recorded_history::read(repository.path());
    assert_clean_integrated_holder(repository.path(), &history, &history.holder);
    git(
        repository.path(),
        &[
            "worktree",
            "lock",
            history.holder.to_str().expect("holder path"),
        ],
    );
    fs::remove_dir_all(&history.holder).expect("locked holder should remove");
    assert_checkpoint_free_refusal(repository.path(), &history, &history.target);
}

#[test]
fn absent_holder_integrates_work_recorded_after_a_branch_switch() {
    let repository = SWITCHED_BRANCH_HOLDER.instantiate();
    let history: AbsentHolderHistory = recorded_history::read(repository.path());
    assert_eq!(
        git_stdout(repository.path(), &["rev-parse", "absent-holder"]),
        history.claim_head
    );
    assert_ne!(history.work_head, history.claim_head);
    assert_clean_integrated_holder(repository.path(), &history, &history.holder);
    remove_integration_holder(repository.path(), &history);
    let resolved = run_berth(
        repository.path(),
        &[
            "resolve",
            &history.reservation_id,
            "--integrated-as",
            &history.target,
            "--json",
        ],
    );
    assert_success(&resolved);
    let journal =
        fs::read_to_string(repository.path().join(JOURNAL_PATH)).expect("journal should read");
    assert!(journal.contains("\"op\":\"integrate_absent_holder\""));
    assert!(!journal.contains("\"op\":\"checkpoint\""));
}

fn assert_live_holder_integration(
    root: &Path,
    history: &AbsentHolderHistory,
    target: &str,
    work_head: &str,
) {
    let resolved = run_berth(
        root,
        &[
            "resolve",
            &history.reservation_id,
            "--integrated-as",
            target,
            "--json",
        ],
    );
    assert_success(&resolved);
    let events = read_journal(root);
    assert!(!events.iter().any(|event| event["op"] == "checkpoint"));
    let integrated = events
        .iter()
        .find(|event| event["op"] == "integrate_absent_holder")
        .expect("checkpoint-free integration should have an audit event");
    assert_eq!(integrated["reservation_id"], history.reservation_id);
    assert_eq!(integrated["evidence"]["reason"], "holder_head_integrated");
    assert_eq!(integrated["evidence"]["work_head"], work_head);
    assert_eq!(integrated["evidence"]["target"], target);
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    let board = json_output(&board);
    let reservation = reservation_row(&board, &history.reservation_id);
    assert_eq!(reservation["lifecycle"]["stage"], "released");
}

fn assert_clean_integrated_holder(root: &Path, history: &AbsentHolderHistory, holder: &Path) {
    assert_eq!(git_stdout(holder, &["status", "--porcelain"]), "");
    assert_eq!(
        git_stdout(holder, &["rev-parse", "HEAD"]),
        history.work_head
    );
    git(
        root,
        &[
            "merge-base",
            "--is-ancestor",
            &history.work_head,
            &history.target,
        ],
    );
}

fn remove_integration_holder(root: &Path, history: &AbsentHolderHistory) {
    git(
        root,
        &[
            "worktree",
            "remove",
            "--force",
            history.holder.to_str().expect("holder path"),
        ],
    );
}

fn assert_checkpoint_free_refusal(root: &Path, history: &AbsentHolderHistory, target: &str) {
    let resolved = run_berth(
        root,
        &[
            "resolve",
            &history.reservation_id,
            "--integrated-as",
            target,
            "--json",
        ],
    );
    assert_eq!(
        resolved.status.code(),
        Some(USAGE_ERROR_EXIT_CODE),
        "{}",
        String::from_utf8_lossy(&resolved.stdout)
    );
    assert_eq!(
        json_output(&resolved)["message"],
        format!(
            "Reservation {} needs a protected checkpoint. Run `cargo-berth release {}`.",
            history.reservation_id, history.reservation_id,
        )
    );
    let journal = fs::read_to_string(root.join(JOURNAL_PATH)).expect("journal should read");
    assert!(!journal.contains("\"op\":\"integrate_absent_holder\""));
    assert!(!journal.contains("\"op\":\"checkpoint\""));
}

fn complete_pass(root: &Path) { assert_success(&run_berth(root, &["board", "--json"])); }

fn entry_id(admin: &Path) -> String {
    fixtures::checkout_files(admin)
        .expect("find the entry")
        .entry_id()
        .expect("read the checkout entry")
}

fn release_kept_work(root: &Path, id: &str) {
    let args = [
        "release",
        id,
        "--keep-work",
        "--why",
        "retain work",
        "--json",
    ];
    assert_success(&run_berth(root, &args));
}

fn claim_actor<'journal>(events: &'journal [Value], id: &str) -> &'journal Value {
    let event = events
        .iter()
        .find(|event| event["op"] == "claim" && event["reservation_id"] == id)
        .expect("find the claim");
    &event["actor"]
}

fn archived(root: &Path, owner: &str) -> PathBuf {
    root.join(".git/cargo-berth/checkouts").join(owner)
}

fn assert_archived(root: &Path, owner: &str) {
    let saved = fs::read(archived(root, owner).join("identity.json")).expect("read the archive");
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).expect("read the owner")["id"],
        owner
    );
}

#[derive(Clone, Copy)]
enum LaneWork {
    Empty,
    Committed,
    Uncommitted,
}

impl LaneWork {
    fn claim(self, checkout: &Path) -> Option<String> {
        let scope = match self {
            Self::Empty => return None,
            Self::Committed => "file:lane",
            Self::Uncommitted => "file:README.md",
        };
        let claim = run_berth(checkout, &["claim", scope, "--run", FIRST_RUN, "--json"]);
        assert_success(&claim);
        if matches!(self, Self::Uncommitted) {
            fs::write(checkout.join("README.md"), "unfinished").expect("edit the tracked file");
        } else {
            commit_file(checkout, "lane", "work", "keep the lane open");
        }
        Some(reservation_id(&claim))
    }
}

fn check_name_reuse(remove: impl Fn(&Path, &Path), work: LaneWork) {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let checkout = parent.path().join("lane");

    GIT.add_worktree_without_hooks(root, &checkout, "first-lane", "HEAD");
    let reservation = work.claim(&checkout);
    let reserve = reservation.is_some();
    complete_pass(&checkout);
    let original_files =
        fixtures::checkout_files(&linked_worktree_administrative_directory(&checkout))
            .expect("find the original entry");
    let original = original_files
        .entry_id()
        .expect("read the original identity");
    let link = root.join(".git/cargo-berth/worktrees/lane");
    let target = fs::read_link(&link).expect("read the old link");
    remove(root, &checkout);
    let replacement_path = parent.path().join("replacement/lane");
    if matches!(work, LaneWork::Uncommitted) {
        let id = reservation.expect("find the claim");
        check_uncommitted_recovery(root, &replacement_path, &id);
        return;
    }
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    assert!(
        !original_files
            .identity
            .try_exists()
            .expect("check the old entry")
    );
    assert_eq!(
        archived(root, &original)
            .try_exists()
            .expect("check the archive"),
        reserve
    );
    if let Some(id) = &reservation {
        let response = json_output(&board);
        let snapshot = board_reservation_snapshot(&response["payload"]["data"], id);
        assert_eq!(snapshot["holder"]["worktree_id"], original);
        assert!(matches!(
            snapshot["lifecycle"]["stage"].as_str(),
            Some("active" | "outstanding")
        ));
    }
    let checkout = replacement_path;
    GIT.add_worktree_without_hooks(root, &checkout, "second-lane", "HEAD");
    assert!(!link.is_symlink());
    symlink(&target, &link).expect("model reuse before link cleanup");
    let replacement_board = run_berth(&checkout, &["board", "--json"]);
    assert_success(&replacement_board);
    assert_ne!(fs::read_link(&link).expect("read the new link"), target);
    let admin = linked_worktree_administrative_directory(&checkout);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    let replacement = files.entry_id().expect("read the replacement identity");
    assert_ne!(replacement, original);
    assert!(!files.legacy_identity.exists());
    let claim = run_berth(&checkout, &["claim", "file:replacement", "--json"]);
    assert_success(&claim);
    assert_eq!(
        claim_actor(&read_journal(root), &reservation_id(&claim))["worktree"],
        replacement
    );
    if let Some(id) = reservation {
        let response = json_output(&replacement_board);
        assert!(
            response["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .expect("read alerts")
                .iter()
                .all(|alert| alert["kind"] != "holder_without_checkout"
                    || alert["reservation_id"] != id)
        );
        let snapshot = board_reservation_snapshot(&response["payload"]["data"], &id);
        assert_eq!(snapshot["holder"]["worktree_id"], original);
        assert_archived(root, &original);
        release_kept_work(root, &id);
        complete_pass(root);
        assert!(
            !archived(root, &original)
                .try_exists()
                .expect("check the archive")
        );
        assert_eq!(
            files.entry_id().expect("read the replacement identity"),
            replacement
        );
    }
}

fn check_uncommitted_recovery(root: &Path, checkout: &Path, id: &str) {
    GIT.add_worktree_without_hooks(root, checkout, "second-lane", "HEAD");
    let board = run_berth(checkout, &["board", "--json"]);
    assert_success(&board);
    let current = entry_id(&linked_worktree_administrative_directory(checkout));
    let path = checkout.canonicalize().expect("read the new path");
    let expected = format!(
        "Verify that checkout {current} at {} contains the work of this reservation, also the work without a commit. If it does, run `cargo-berth resolve {id} --recovered` there. If it does not, restore the old checkout.",
        path.display()
    );
    let response = json_output(&board);
    let alerts = &response["payload"]["data"]["alerts"]["entries"];
    assert!(
        alerts.as_array().expect("read alerts").iter().any(|alert| {
            alert["kind"] == "holder_without_checkout"
                && alert["reservation_id"] == id
                && alert["recovery"]
                    .as_str()
                    .is_some_and(|text| text.ends_with(&expected))
        }),
        "{alerts}"
    );
}

fn remove_lane(root: &Path, checkout: &Path) {
    git(
        root,
        &[
            "worktree",
            "remove",
            checkout.to_str().expect("read the path"),
        ],
    );
}

fn prune_lane(root: &Path, checkout: &Path) {
    fs::remove_dir_all(checkout).expect("remove the checkout");
    git(root, &["worktree", "prune", "--expire", "now"]);
}

#[test]
fn removed_lane_keeps_open_work() { check_name_reuse(remove_lane, LaneWork::Committed); }

#[test]
fn removed_lane_without_work_expires() { check_name_reuse(remove_lane, LaneWork::Empty); }

#[test]
fn pruned_lane_keeps_open_work() {
    check_name_reuse(prune_lane, LaneWork::Committed);
    check_name_reuse(prune_lane, LaneWork::Uncommitted);
}

#[test]
fn pruned_lane_without_work_expires() { check_name_reuse(prune_lane, LaneWork::Empty); }

/// Keep the original inodes allocated. Git still uses the same absolute paths after the swap.
fn restore_copy(source: &Path, parent: &Path) {
    let copy = parent.join("copy");
    assert_success(
        &Command::new("cp")
            .arg("-Rp")
            .arg(source)
            .arg(&copy)
            .output()
            .expect("copy the repository"),
    );
    fs::rename(source, parent.join("original")).expect("save the original");
    fs::rename(copy, source).expect("restore the copy");
}

fn claimed_lane(
    root: &Path,
    parent: &Path,
    name: &str,
    millis: u64,
    run: &str,
) -> (PathBuf, String, String) {
    let lane = parent.join(name);
    GIT.add_worktree_without_hooks(root, &lane, &format!("lane-{name}"), "HEAD");
    set_registration_time(&lane, millis);
    let claim = run_berth(
        &lane,
        &["claim", &format!("file:{name}"), "--run", run, "--json"],
    );
    assert_success(&claim);
    let admin = linked_worktree_administrative_directory(&lane);
    (lane, entry_id(&admin), reservation_id(&claim))
}

fn edit_file(work: &Path, file: &str) -> Output {
    let input = serde_json::json!({
        "tool_name": "Edit", "cwd": work, "tool_input": {"file_path": work.join(file)}
    });
    fixtures::spawn_hook_verb(
        Path::new(BERTH_EXECUTABLE),
        work,
        "pre-tool-use",
        input.to_string().as_bytes(),
        &AmbientHarnessSession::Absent,
    )
    .expect("run the edit hook")
}

fn repair_board(root: &Path, path: &Path) -> Value {
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    let response = json_output(&board);
    let alerts = &response["payload"]["data"]["alerts"]["entries"];
    let expected = path.canonicalize().expect("find the failed path");
    assert!(
        alerts
            .as_array()
            .expect("read board alerts")
            .iter()
            .any(|alert| {
                alert["kind"] == "checkout_repair_failed"
                    && alert["path"] == expected.display().to_string()
                    && alert["failure"]
                        .as_str()
                        .is_some_and(|text| !text.is_empty())
            }),
        "{alerts}"
    );
    response
}

fn without_access(path: &Path, action: impl FnOnce()) {
    let saved = path.metadata().expect("read access").permissions();
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).expect("deny access");
    action();
    fs::set_permissions(path, saved).expect("restore access");
}

#[test]
fn the_first_edit_after_a_copy_keeps_work_and_retires_an_empty_holder() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let (empty, _, ended) = claimed_lane(root, parent.path(), "empty", 123, FIRST_RUN);
    let (lane, owner, id) = claimed_lane(root, parent.path(), "work", 456, SECOND_RUN);
    commit_file(&lane, "work", "new", "keep the work");
    fs::write(lane.join("work"), "unfinished").expect("leave an uncommitted edit");
    complete_pass(root);

    let copy = parent.path().join("copy");
    fs::create_dir(&copy).expect("create the destination");
    let sources = [root, empty.as_path(), lane.as_path()];
    assert_success(
        &Command::new("cp")
            .arg("-Rp")
            .args(sources)
            .arg(&copy)
            .output()
            .expect("copy the repository and both checkouts"),
    );
    let [main, idle, work] =
        sources.map(|source| copy.join(source.file_name().expect("read the checkout name")));
    fs::rename(root.join(".git"), root.join("saved")).expect("keep the original Git directory");
    fs::remove_dir_all(empty).expect("remove the old empty checkout");
    let old_root = lane.canonicalize().expect("read the old path");
    fs::remove_dir_all(&lane).expect("remove the old holder");
    git(
        &main,
        &[
            "worktree",
            "repair",
            idle.to_str().expect("read the path"),
            work.to_str().expect("read the path"),
        ],
    );
    let refused = edit_file(&work, "work");
    assert_eq!(refused.status.code(), Some(2));
    let text = String::from_utf8(refused.stderr).expect("read the refusal");
    let current = entry_id(&linked_worktree_administrative_directory(&work));
    assert_ne!(current, owner);
    let work = work.canonicalize().expect("read the new path");
    assert!(text.starts_with(&format!(
        "cargo-berth refused this edit.\n\nThe holder of open reservation {id} has no checkout. The old checkout was {owner} at {}. A copy or restore can leave the new checkout without its own identity. Verify that checkout {current} at {} contains the work of this reservation, also the work without a commit. If it does, run `cargo-berth resolve {id} --recovered` there. If it does not, restore the old checkout.\n\n",
        old_root.display(), work.display()
    )), "{text}");
    assert!(text.contains(&format!(
        "Automatically released reservation {ended}: berth retired this orphan"
    )));
    assert!(!text.contains("--override"));
    // Only the registration name still matches after Git detaches HEAD at the new path.
    GIT.run_without_hooks(&work, ["switch", "--detach"]);
    let board = run_berth(&main, &["board", "--json"]);
    assert_success(&board);
    let answer = json_output(&board);
    let data = &answer["payload"]["data"];
    assert!(
        data["alerts"]["entries"]
            .as_array()
            .expect("read alerts")
            .iter()
            .any(|alert| {
                alert["kind"] == "holder_without_checkout"
                    && alert["reservation_id"] == id
                    && alert["recovery"].as_str().is_some_and(|message| {
                        message.contains(&format!(
                            "Verify that checkout {current} at {} contains the work",
                            work.display()
                        ))
                    })
            })
    );
    assert_eq!(
        board_reservation_snapshot(data, &ended)["lifecycle"]["disposition"]["kind"],
        "retired_orphan"
    );
    assert_eq!(
        board_reservation_snapshot(data, &id)["lifecycle"]["stage"],
        "active"
    );
    assert_archived(&main, &owner);
}

#[test]
fn a_copy_with_distinct_times_keeps_open_work_beside_an_unfinished_entry() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    complete_pass(root);
    let git = root.join(".git");
    let main = entry_id(&git);
    let lanes = [
        claimed_lane(root, parent.path(), "main", 123, FIRST_RUN),
        claimed_lane(root, parent.path(), "ended", 1000, SECOND_RUN),
    ];
    // Other checkouts see the observed merge extent of each lane.
    for ((lane, _, _), name) in lanes.iter().zip(["main", "ended"]) {
        fs::write(lane.join(name), "work").expect("change the claimed file");
    }
    complete_pass(root);
    assert_ne!(main, lanes[0].1);
    assert_ne!(main, lanes[1].1);
    assert_ne!(lanes[0].1, lanes[1].1);
    let identities = || {
        lanes.each_ref().map(|(lane, _, _)| {
            fixtures::checkout_files(&linked_worktree_administrative_directory(lane))
                .expect("find the entry")
                .identity
        })
    };
    let original = identities();
    assert_ne!(original[0], original[1]);
    let abandoned = git.join("cargo-berth/checkouts/unfinished");
    fs::create_dir(&abandoned).expect("start a baseline");
    fs::write(abandoned.join(format!("bash-{main}.json")), "unfinished").expect("write a baseline");
    restore_copy(root, parent.path());
    for path in identities() {
        assert!(!original.contains(&path));
    }
    check_unregistered_identity(root, &abandoned, &lanes);
    assert_eq!(entry_id(&git), main);
    assert!(
        !fixtures::checkout_files(&git)
            .expect("find main")
            .legacy_identity
            .exists()
    );
    let current = lanes.each_ref().map(|(lane, _, id)| {
        let name = lane.file_name().expect("find the lane").to_string_lossy();
        let scope = format!("file:{name}");
        let check = if name == "main" {
            run_berth(lane, &["check", "--accept-held", &scope, "--json"])
        } else {
            run_berth(lane, &["claim", &scope, "--json"])
        };
        assert!(!check.status.success());
        let answer = json_output(&check);
        let request = if name == "main" { "check" } else { "claim" };
        let blocks = answer["presentation"]["blocks"]
            .as_array()
            .expect("read the refusal");
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            blocks[0]["summary"],
            format!("cargo-berth refused this {request}.")
        );
        assert_eq!(blocks[0]["detail"], answer["message"]);
        let detail = blocks[0]["detail"].as_str().expect("read the instruction");
        assert!(detail.contains(&format!("cargo-berth resolve {id} --recovered")));
        assert!(!detail.contains("--override"));
        let admin = linked_worktree_administrative_directory(lane);
        let fresh = entry_id(&admin);
        assert_ne!(fresh, main);
        assert!(lanes.iter().all(|(_, old, _)| old != &fresh));
        assert!(
            !fixtures::checkout_files(&admin)
                .expect("find the entry")
                .legacy_identity
                .exists()
        );
        fresh
    });
    assert_ne!(current[0], current[1]);
    for ((lane, old, id), run) in lanes.iter().zip([FIRST_RUN, SECOND_RUN]) {
        assert_archived(root, old);
        recover_run(lane, id, run);
    }
}

fn check_unregistered_identity(root: &Path, abandoned: &Path, lanes: &[(PathBuf, String, String)]) {
    let unreadable = abandoned.with_file_name("unreadable");
    fs::create_dir(&unreadable).expect("create an unrelated entry");
    let record = unreadable.join("identity.json");
    fs::write(&record, "{}").expect("save the identity");
    without_access(&record, || {
        let answer = repair_board(root, &unreadable);
        for (_, old, id) in lanes {
            assert_archived(root, old);
            assert!(
                answer["payload"]["data"]["alerts"]["entries"]
                    .to_string()
                    .contains(&format!("cargo-berth resolve {id} --recovered"))
            );
        }
    });
    assert!(!abandoned.try_exists().expect("check the unfinished entry"));
    repair_board(root, &unreadable);
    assert_eq!(fs::read(&record).expect("keep the damaged identity"), b"{}");
    let unused = "00000000-0000-7000-8000-000000000456";
    for identity in [
        serde_json::json!({"id": unused}),
        serde_json::json!({"id": unused, "mark": "Invalid"}),
    ] {
        let bytes = identity.to_string();
        fs::write(&record, &bytes).expect("save the invalid mark");
        repair_board(root, &unreadable);
        assert_eq!(
            fs::read(&record).expect("keep the identity"),
            bytes.as_bytes()
        );
    }
    fs::remove_dir_all(&unreadable).expect("remove the unneeded entry");
}

#[test]
fn a_single_saved_identity_cannot_follow_the_old_name_after_a_copy() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let y = parent.path().join("y");
    GIT.add_worktree_without_hooks(root, &y, "y", "HEAD");
    set_registration_time(&y, 123);
    let (x, old, id) = claimed_lane(root, parent.path(), "x", 123, FIRST_RUN);
    let a = linked_worktree_administrative_directory(&x);
    let b = a.with_file_name("b");
    let y_admin = linked_worktree_administrative_directory(&y);
    assert!(
        !fixtures::checkout_files(&y_admin)
            .expect("find Y")
            .identity
            .exists()
    );
    rename_registration(&x, &b);
    rename_registration(&y, &a);
    restore_copy(root, parent.path());
    rewrite_registration(&b);
    set_registration_time(&x, 456);
    complete_pass(&y);
    assert_ne!(entry_id(&a), old);
    assert_archived(root, &old);
    complete_pass(&x);
    assert_ne!(entry_id(&b), old);
    assert_ne!(entry_id(&b), entry_id(&a));
    recover_run(&x, &id, FIRST_RUN);
}

#[test]
fn only_a_second_registration_with_the_same_file_blocks_lookup() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let (x, old, id) = claimed_lane(root, parent.path(), "x", 123, FIRST_RUN);
    let a = linked_worktree_administrative_directory(&x).join("commondir");
    fs::write(x.join("x"), "work").expect("change the claimed file");
    fs::hard_link(&a, parent.path().join("backup")).expect("link the backup");
    complete_pass(&x);
    assert_eq!(entry_id(a.parent().expect("find X")), old);
    let y = parent.path().join("y");
    GIT.add_worktree_without_hooks(root, &y, "y", "HEAD");
    let admin = linked_worktree_administrative_directory(&y);
    let b = admin.join("commondir");
    fs::remove_file(&b).expect("remove the separate file");
    fs::hard_link(&a, &b).expect("share the registration");
    let failed = run_berth(&y, &["board", "--json"]);
    assert!(!failed.status.success());
    let response = json_output(&failed);
    let reason = response["message"].as_str().expect("read the error");
    for path in [&a, &b] {
        assert!(reason.contains(&path.display().to_string()));
    }
    fs::remove_file(&b).expect("remove the hard link");
    symlink(&a, &b).expect("link the registration");
    let linked = run_berth(&y, &["board", "--json"]);
    assert!(!linked.status.success());
    let answer = json_output(&linked);
    let error = answer["message"].as_str().expect("read the refusal");
    assert!(error.contains(&b.display().to_string()) && error.contains("Replace the link"));
    assert_eq!(entry_id(a.parent().expect("find X")), old);
    rewrite_registration(&admin);
    complete_pass(&y);
    assert_ne!(entry_id(&admin), old);
    let bad = root.join(".git/cargo-berth/checkouts/unrelated");
    fs::create_dir(&bad).expect("create an unrelated entry");
    let record = bad.join("identity.json");
    fs::write(&record, "{}").expect("save the identity");
    without_access(&record, || {
        let claim = run_berth(&y, &["claim", "file:y", "--run", SECOND_RUN, "--json"]);
        assert_success(&claim);
        let check = run_berth(&y, &["check", "file:x", "--json"]);
        assert_eq!(check.status.code(), Some(1));
        let response = json_output(&check);
        assert_eq!(response["status"], "blocked_by_overlap");
        assert_eq!(response["blocked_by"], serde_json::json!([id]));
        assert!(
            !response["payload"]["alerts"]
                .to_string()
                .contains("checkout_repair_failed")
        );
        let edit = edit_file(&y, "x");
        assert_eq!(edit.status.code(), Some(2));
        assert!(!String::from_utf8_lossy(&edit.stderr).contains("unrelated"));
    });
}

#[test]
fn a_copy_with_shared_times_and_a_reused_inode_requires_recovery() { check_shared_copy(false); }

#[test]
fn a_copied_replacement_cannot_take_the_renamed_reservation() { check_shared_copy(true); }

fn rename_registration(lane: &Path, target: &Path) {
    fs::rename(linked_worktree_administrative_directory(lane), target)
        .expect("move the registration");
    fs::write(lane.join(".git"), format!("gitdir: {}", target.display()))
        .expect("repair the pointer");
}

fn recover_run(lane: &Path, reservation: &str, run: &str) {
    let before = entry_id(&linked_worktree_administrative_directory(lane));
    let recovered = run_berth(lane, &["resolve", reservation, "--recovered", "--json"]);
    assert_success(&recovered);
    let (current, marker) = worktree_identity_and_marker_run(lane);
    assert_eq!(current, before);
    assert_eq!(
        json_output(&recovered)["payload"]["data"]["reservation_id"],
        reservation
    );
    assert_eq!(
        json_output(&recovered)["payload"]["data"]["worktree_id"],
        current
    );
    assert_eq!(marker, run);
}

fn check_shared_copy(rename: bool) {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let lanes = [
        claimed_lane(root, parent.path(), "first", 123, FIRST_RUN),
        claimed_lane(root, parent.path(), "second", 123, SECOND_RUN),
    ];
    let [first, second] = lanes
        .each_ref()
        .map(|(lane, _, _)| linked_worktree_administrative_directory(lane));
    let previous = fixtures::checkout_files(&second)
        .expect("find the old entry")
        .identity;
    if rename {
        rename_registration(&lanes[0].0, &first.with_file_name("renamed"));
        rename_registration(&lanes[1].0, &first);
    }
    let git = root.join(".git");
    restore_copy(if rename { &git } else { root }, parent.path());
    if !rename {
        // Give B's saved directory the inode of the new A. Keep B's original birth time.
        let directory = previous.parent().expect("find the old entry");
        let (birth, _) = directory
            .file_name()
            .expect("find the name")
            .to_str()
            .expect("read the name")
            .rsplit_once('-')
            .expect("split the inode");
        let inode = first
            .join("commondir")
            .metadata()
            .expect("read the new inode")
            .ino();
        let current = fixtures::checkout_files(&first).expect("find the new entry");
        let name = format!("{birth}-{inode}");
        let name = if directory.with_file_name(&name).join("identity.json") == current.identity {
            format!("1-000000000-{inode}")
        } else {
            name
        };
        let target = directory.with_file_name(&name);
        fs::rename(directory, &target).expect("reuse the inode number");
        let link = root.join(".git/cargo-berth/worktrees/second");
        fs::remove_file(&link).expect("remove the old link");
        symlink(format!("../checkouts/{name}"), link).expect("link the renamed entry");
    }
    let current = lanes.each_ref().map(|(lane, _, _)| {
        complete_pass(lane);
        let id = entry_id(&linked_worktree_administrative_directory(lane));
        assert!(lanes.iter().all(|(_, old, _)| old != &id));
        id
    });
    assert_ne!(current[0], current[1]);
    for (_, old, _) in &lanes {
        assert_archived(root, old);
    }
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    let response = json_output(&board);
    for (_, owner, id) in &lanes {
        let row = board_reservation_snapshot(&response["payload"]["data"], id);
        assert_eq!(row["holder"]["worktree_id"], *owner);
        assert_eq!(row["lifecycle"]["stage"], "active");
        assert!(
            response
                .to_string()
                .contains(&format!("cargo-berth resolve {id} --recovered"))
        );
    }
    recover_run(&lanes[0].0, &lanes[0].2, FIRST_RUN);
    complete_pass(&lanes[1].0);
    assert_eq!(
        entry_id(&linked_worktree_administrative_directory(&lanes[1].0)),
        current[1]
    );
    recover_run(&lanes[1].0, &lanes[1].2, SECOND_RUN);
}

#[test]
fn rewriting_commondir_keeps_the_open_entry_until_recovery() {
    let repository = initialized_repository();
    let parent = tempdir().expect("create a parent");
    let root = repository.path();
    let (lane, owner, id) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
    let admin = linked_worktree_administrative_directory(&lane);
    rewrite_registration(&admin);
    set_registration_time(&lane, 456);
    let first = run_berth(&lane, &["check", "file:lane", "--json"]);
    assert!(!first.status.success());
    assert!(
        json_output(&first)["presentation"]
            .to_string()
            .contains(&format!("cargo-berth resolve {id} --recovered"))
    );
    assert_ne!(entry_id(&admin), owner);
    assert_archived(root, &owner);
    recover_run(&lane, &id, FIRST_RUN);
}

fn rewrite_registration(admin: &Path) {
    let path = admin.join("commondir");
    let next = admin.join("next");
    fs::copy(&path, &next).expect("copy the registration");
    fs::rename(next, path).expect("replace the registration");
}

fn with_checkout_pair(
    exercise: impl FnOnce(&Path, &Path, &Path, &str, &str) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir()?;
    let (original, owner, reservation) =
        claimed_lane(root, parent.path(), "original", 123, FIRST_RUN);
    let other = parent.path().join("other");
    GIT.add_worktree_without_hooks(root, &other, "other", "HEAD");
    exercise(root, &original, &other, &owner, &reservation)
}

#[test]
fn a_commit_on_main_keeps_an_unreadable_linked_marker() -> Result<(), Box<dyn Error>> {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir()?;
    let (lane, _, _) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
    let files = fixtures::checkout_files(&linked_worktree_administrative_directory(&lane))?;
    let marker = files.marker()?;
    let saved = File::open(&marker)?;
    fs::write(root.join("unrelated"), "work")?;
    git(root, &["add", "unrelated"]);
    fs::write(&marker, [0xff])?;
    git(root, &["commit", "--quiet", "-m", "unrelated work on main"]);
    assert_eq!(marker.metadata()?.ino(), saved.metadata()?.ino());
    assert_eq!(fs::read(marker)?, [0xff]);
    Ok(())
}

#[test]
fn an_unreadable_entry_marker_is_local() -> Result<(), Box<dyn Error>> {
    check_unreadable_marker(false)
}

#[test]
fn an_unreadable_git_marker_is_local() -> Result<(), Box<dyn Error>> {
    check_unreadable_marker(true)
}

fn check_unreadable_marker(git: bool) -> Result<(), Box<dyn Error>> {
    with_checkout_pair(|_, original, other, _, _| {
        let files = fixtures::checkout_files(&linked_worktree_administrative_directory(original))?;
        let mut marker = files.marker()?;
        if git {
            fs::rename(marker, &files.legacy_marker)?;
            marker = files.legacy_marker;
        }
        fs::write(&marker, [0xff])?;
        let saved = File::open(&marker)?;
        repair_board(other, &marker);
        for scope in ["file:one", "file:two"] {
            assert_success(&run_berth(other, &["claim", scope, "--json"]));
            assert_eq!(marker.metadata()?.ino(), saved.metadata()?.ino());
            assert_eq!(fs::read(&marker)?, [0xff]);
        }
        commit_file(
            other,
            "one",
            "work",
            "commit with the other marker unreadable",
        );
        assert_eq!(marker.metadata()?.ino(), saved.metadata()?.ino());
        assert_eq!(fs::read(&marker)?, [0xff]);
        fs::write(marker, FIRST_RUN)?;
        let board = run_berth(other, &["board", "--json"]);
        assert_success(&board);
        assert!(
            !json_output(&board)["payload"]["data"]["alerts"]
                .to_string()
                .contains("checkout_repair_failed")
        );
        Ok(())
    })
}

#[test]
fn a_duplicate_in_main_and_a_linked_checkout_keeps_both_identities() -> Result<(), Box<dyn Error>> {
    with_checkout_pair(|root, original, other, owner, _| {
        complete_pass(root);
        let main = fixtures::checkout_files(&root.join(".git"))?;
        let linked = fixtures::checkout_files(&linked_worktree_administrative_directory(original))?;
        let previous = main.entry_id()?;
        assert_ne!(previous, owner);
        fs::rename(linked.marker()?, &linked.legacy_marker)?;
        fs::remove_file(&linked.identity)?;
        for files in [&main, &linked] {
            fs::write(&files.legacy_identity, owner)?;
        }
        let board = repair_board(other, &main.legacy_identity);
        let alerts = &board["payload"]["data"]["alerts"]["entries"];
        let failure = alerts
            .as_array()
            .ok_or("missing alerts")?
            .iter()
            .find(|alert| alert["kind"] == "checkout_repair_failed")
            .ok_or("missing duplicate alert")?;
        for path in [
            &main.legacy_identity,
            &linked.legacy_identity,
            &main.identity,
        ] {
            assert!(
                failure
                    .to_string()
                    .contains(&path.canonicalize()?.display().to_string())
            );
        }
        assert_eq!(main.entry_id()?, previous);
        assert_eq!(fs::read_to_string(main.legacy_identity)?, owner);
        assert_eq!(fs::read_to_string(linked.legacy_identity)?, owner);
        assert_eq!(fs::read_to_string(linked.legacy_marker)?.trim(), FIRST_RUN);
        assert!(!linked.identity.try_exists()?);
        Ok(())
    })
}

#[test]
fn two_git_identities_keep_the_original_reservation() -> Result<(), Box<dyn Error>> {
    check_duplicate_identity(false)
}

#[test]
fn a_git_identity_and_an_entry_keep_the_original_reservation() -> Result<(), Box<dyn Error>> {
    check_duplicate_identity(true)
}

fn check_duplicate_identity(migrated: bool) -> Result<(), Box<dyn Error>> {
    with_checkout_pair(|root, original, copy, owner, reservation| {
        let first = fixtures::checkout_files(&linked_worktree_administrative_directory(original))?;
        let second = fixtures::checkout_files(&linked_worktree_administrative_directory(copy))?;
        let main = fixtures::checkout_files(&root.join(".git"))?;
        complete_pass(root);
        let main_id = main.entry_id()?;
        fs::write(&main.legacy_identity, &main_id)?;
        fs::remove_file(&main.identity)?;
        let source = root.join(".git/cargo-berth/checkouts/old");
        fs::create_dir(&source)?;
        let baseline = source.join(format!("bash-{owner}.json"));
        fs::write(&baseline, owner)?;
        let original_id = if migrated {
            second.write_id(owner)?;
            &first.identity
        } else {
            fs::rename(first.marker()?, &first.legacy_marker)?;
            fs::write(&first.legacy_identity, owner)?;
            fs::remove_file(&first.identity)?;
            &first.legacy_identity
        };
        fs::write(&second.legacy_identity, owner)?;
        fs::write(&second.legacy_marker, SECOND_RUN)?;
        fs::write(&second.legacy_baseline, owner)?;
        for _ in 0..2 {
            let board = run_berth(root, &["board", "--json"]);
            assert_success(&board);
            let response = json_output(&board);
            let alerts = response["payload"]["data"]["alerts"]["entries"]
                .as_array()
                .ok_or("missing alerts")?;
            let failures: Vec<_> = alerts
                .iter()
                .filter(|alert| alert["kind"] == "checkout_repair_failed")
                .collect();
            let [failure] = failures.as_slice() else {
                return Err(format!("expected one repair failure in {response}").into());
            };
            let mut identities = vec![original_id, &second.legacy_identity];
            if migrated {
                identities.push(&second.identity);
            } else {
                assert!(!second.identity.try_exists()?);
            }
            for file in identities {
                let path = file.canonicalize()?.display().to_string();
                assert!(failure.to_string().contains(&path));
            }
            if !migrated {
                assert_eq!(fs::read_to_string(&first.legacy_marker)?.trim(), FIRST_RUN);
                assert!(!first.identity.try_exists()?);
            }
            assert_eq!(fs::read_to_string(&second.legacy_marker)?, SECOND_RUN);
            assert_eq!(fs::read_to_string(&second.legacy_baseline)?, owner);
            assert_eq!(fs::read_to_string(&baseline)?, owner);
            assert_eq!(main.entry_id()?, main_id);
            assert!(!main.legacy_identity.try_exists()?);
        }
        fs::remove_file(&second.legacy_marker)?;
        fs::remove_file(&second.legacy_baseline)?;
        if migrated {
            fs::remove_file(&second.identity)?;
        }
        fs::remove_file(&second.legacy_identity)?;
        let board = run_berth(copy, &["board", "--json"]);
        assert_success(&board);
        assert_ne!(second.entry_id()?, owner);
        assert_eq!(first.entry_id()?, owner);
        assert_eq!(fs::read_to_string(first.marker()?)?.trim(), FIRST_RUN);
        let response = json_output(&board);
        let row = board_reservation_snapshot(&response["payload"]["data"], reservation);
        assert_eq!(row["holder"]["worktree_id"], owner);
        assert_eq!(row["holder"]["liveness"], "live");
        assert_eq!(row["lifecycle"]["stage"], "active");
        assert!(
            !response["payload"]["data"]["alerts"]
                .to_string()
                .contains("checkout_repair_failed")
        );
        Ok(())
    })
}

#[test]
fn an_unreadable_checkout_list_preserves_both_git_markers() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    complete_pass(root);
    let lanes = [
        claimed_lane(root, parent.path(), "first", 123, FIRST_RUN),
        claimed_lane(root, parent.path(), "second", 456, SECOND_RUN),
    ];
    for (lane, _, _) in &lanes {
        let files = fixtures::checkout_files(&linked_worktree_administrative_directory(lane))
            .expect("find the entry");
        fs::rename(files.marker().expect("find the run"), files.legacy_marker)
            .expect("simulate install 27");
    }
    restore_copy(root, parent.path());
    let entries = root.join(".git/cargo-berth/checkouts");
    let saved = entries
        .metadata()
        .expect("read the permissions")
        .permissions();
    fs::set_permissions(&entries, fs::Permissions::from_mode(0o300))
        .expect("allow traversal without listing");
    repair_board(root, &entries);
    fs::set_permissions(&entries, saved).expect("restore directory access");
    for ((lane, _, _), run) in lanes.iter().zip([FIRST_RUN, SECOND_RUN]) {
        let marker = fixtures::checkout_files(&linked_worktree_administrative_directory(lane))
            .expect("find the Git marker")
            .legacy_marker;
        assert_eq!(
            fs::read_to_string(marker)
                .expect("keep the Git marker")
                .trim(),
            run
        );
    }
    complete_pass(root);
    for ((lane, owner, id), run) in lanes.into_iter().zip([FIRST_RUN, SECOND_RUN]) {
        assert_archived(root, &owner);
        complete_pass(&lane);
        assert_ne!(
            entry_id(&linked_worktree_administrative_directory(&lane)),
            owner
        );
        recover_run(&lane, &id, run);
    }
}

#[test]
fn a_copy_without_file_times_keeps_the_previous_open_entry() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let (lane, owner, id) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
    let admin = linked_worktree_administrative_directory(&lane);
    restore_copy(root, parent.path());
    set_registration_time(&lane, 456);
    let board = run_berth(&lane, &["board", "--json"]);
    assert_success(&board);
    assert_ne!(entry_id(&admin), owner);
    assert_archived(root, &owner);
    let response = json_output(&board);
    assert_eq!(
        board_reservation_snapshot(&response["payload"]["data"], &id)["holder"]["worktree_id"],
        owner
    );
}

#[test]
fn lost_identity_requires_a_readable_matching_mark() {
    let repository = initialized_repository();
    let parent = tempdir().expect("create a parent");
    let checkout = parent.path().join("lane");
    GIT.add_worktree_without_hooks(repository.path(), &checkout, "lane", "HEAD");
    complete_pass(&checkout);
    let admin = linked_worktree_administrative_directory(&checkout);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    let old = files.legacy_identity;
    let record = files.identity;
    let original = entry_id(&admin);
    assert!(!old.exists());
    fs::write(&record, "{").expect("damage the entry");
    let failed = run_berth(&checkout, &["board", "--json"]);
    assert!(!failed.status.success());
    let response = json_output(&failed);
    let message = response["message"].as_str().expect("read the failure");
    let damaged = record.canonicalize().expect("resolve the damaged record");
    assert!(
        message.contains(&damaged.display().to_string()),
        "{message}"
    );
    assert!(!old.exists());
    assert_eq!(fs::read(&record).expect("keep the entry"), b"{");
    fs::remove_file(&record).expect("remove only the damaged record");
    complete_pass(&checkout);
    let recovered = entry_id(&admin);
    assert_ne!(recovered, original);
    let saved = fs::read(&record).expect("read the new record");
    assert!(!old.exists());
    let mark = admin.join("commondir");
    fs::rename(&mark, admin.join("saved")).expect("save commondir");
    fs::create_dir(&mark).expect("prevent a file read");
    assert!(!run_berth(&checkout, &["board", "--json"]).status.success());
    assert!(!old.exists());
    assert_eq!(fs::read(&record).expect("keep the entry"), saved);
    fs::remove_dir(&mark).expect("remove the directory");
    fs::rename(admin.join("saved"), &mark).expect("restore commondir");
    let commondir = File::open(&mark).expect("open commondir");
    let original_time = commondir
        .metadata()
        .expect("read commondir metadata")
        .modified()
        .expect("read the modification time");
    commondir
        .set_modified(std::time::UNIX_EPOCH + REGISTRATION_TIME + Duration::from_secs(1))
        .expect("change the mark");
    let mismatch = run_berth(&checkout, &["board", "--json"]);
    assert!(!mismatch.status.success());
    let response = json_output(&mismatch);
    let repair = response["message"].as_str().expect("read the repair");
    assert!(
        repair.contains(
            "If only the commondir modification time changed, restore it from the mark in identity.json.",
        ),
        "{repair}"
    );
    commondir
        .set_modified(original_time)
        .expect("restore the modification time");
    complete_pass(&checkout);
    assert_eq!(entry_id(&admin), recovered);
    rewrite_registration(&admin);
    set_registration_time(&checkout, 123);
    complete_pass(&checkout);
    let replacement = entry_id(&admin);
    assert_ne!(replacement, original);
    assert_ne!(replacement, recovered);

    // A whole-second mark uses the inode. A previous Git identity must migrate too.
    rewrite_registration(&admin);
    set_registration_time(&checkout, 0);
    let previous = File::open(&mark).expect("hold the old inode");
    fs::write(&old, &replacement).expect("restore the old Git identity");
    complete_pass(&checkout);
    assert!(!old.exists());
    assert_eq!(entry_id(&admin), replacement);
    complete_pass(&checkout);
    assert_eq!(entry_id(&admin), replacement);

    // Keep the previous inode open while Git registers another checkout with the same name.
    remove_lane(repository.path(), &checkout);
    GIT.add_worktree_without_hooks(repository.path(), &checkout, "next-lane", "HEAD");
    let next = linked_worktree_administrative_directory(&checkout);
    assert_eq!(next, admin);
    File::open(next.join("commondir"))
        .expect("open the next mark")
        .set_modified(std::time::UNIX_EPOCH + REGISTRATION_TIME)
        .expect("reuse the whole second");
    complete_pass(&checkout);
    assert_ne!(entry_id(&admin), replacement);
    assert!(!old.exists());
    drop(previous);
    drop(commondir);
}

#[test]
fn first_locked_check_keeps_the_run_visible_until_the_install_27_pass() -> Result<(), Box<dyn Error>>
{
    first_check_before_repair(|_| Ok(()))?;
    first_check_before_repair(|path| fs::write(path, "damaged"))
}

fn first_check_before_repair(
    prepare_git: impl FnOnce(&Path) -> IoResult<()>,
) -> Result<(), Box<dyn Error>> {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir()?;
    let lane = parent.path().join("lane");
    GIT.add_worktree_without_hooks(root, &lane, "lane", "HEAD");
    set_registration_time(&lane, 123);
    let admin = linked_worktree_administrative_directory(&lane);
    let files = fixtures::checkout_files(&admin)?;
    let old = files.prepare_install_27(root)?;
    let id = fs::read_to_string(&files.legacy_identity)?;
    let entry = files.identity.parent().ok_or("missing entry")?;
    prepare_git(&files.legacy_marker)?;

    let check = run_berth(&lane, &["check", "file:first.txt", "--json"]);
    assert_success(&check);
    let answer = json_output(&check);
    let acquisition = &answer["payload"]["data"]["acquisition"];
    assert_eq!(acquisition["marker_publication"]["status"], "published");
    assert_eq!(files.entry_id()?, id);
    assert!(old.symlink_metadata()?.is_dir());
    let run = acquisition["coordination_run_id"]
        .as_str()
        .ok_or("missing run")?;
    assert_eq!(fs::read_to_string(&files.legacy_marker)?.trim(), run);
    let marker = files.marker()?;
    assert_eq!(fs::read_to_string(&marker)?.trim(), run);
    fs::write(
        old.join(marker.file_name().ok_or("missing marker")?),
        FIRST_RUN,
    )?;
    complete_pass(root);
    assert!(!files.legacy_marker.try_exists()?);
    assert_eq!(fs::read_to_string(files.baseline()?)?, "saved");
    assert_eq!(fs::canonicalize(old)?, entry.canonicalize()?);
    assert_eq!(files.entry_id()?, id);
    assert_eq!(fs::read_to_string(marker)?.trim(), run);
    Ok(())
}

#[test]
fn a_file_at_the_checkout_link_keeps_the_selected_run_in_git() -> Result<(), Box<dyn Error>> {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir()?;
    let lane = parent.path().join("lane");
    GIT.add_worktree_without_hooks(root, &lane, "lane", "HEAD");
    let original = run_berth(&lane, &["claim", "file:first", "--json"]);
    assert_success(&original);
    let admin = linked_worktree_administrative_directory(&lane);
    let files = fixtures::checkout_files(&admin)?;
    let marker = files.marker()?;
    let link = root.join(".git/cargo-berth/worktrees/lane");
    fs::remove_file(&link)?;
    fs::write(&link, "keep")?;
    fs::write(&files.legacy_identity, files.entry_id()?)?;
    fs::rename(&marker, &files.legacy_marker)?;
    repair_board(root, &link);
    let select = run_berth(
        &lane,
        &["claim", "file:second", "--run", SECOND_RUN, "--json"],
    );
    assert_success(&select);
    assert_eq!(fs::read_to_string(&marker)?.trim(), SECOND_RUN);
    assert_eq!(fs::read_to_string(&files.legacy_marker)?.trim(), SECOND_RUN);
    let next = run_berth(&lane, &["claim", "file:next", "--json"]);
    assert_success(&next);
    assert_eq!(
        json_output(&next)["payload"]["data"]["coordination_run_id"],
        SECOND_RUN
    );
    assert_eq!(fs::read_to_string(&link)?, "keep");
    fs::remove_file(&link)?;
    complete_pass(root);
    assert!(link.is_symlink());
    assert!(!files.legacy_marker.try_exists()?);
    assert_eq!(fs::read_to_string(marker)?.trim(), SECOND_RUN);
    Ok(())
}

#[test]
fn complete_pass_moves_install_27_and_repairs_an_interrupted_move() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let lane = parent.path().join("lane");
    GIT.add_worktree_without_hooks(root, &lane, "lane", "HEAD");
    let claim = run_berth(&lane, &["claim", "file:lane", "--run", FIRST_RUN, "--json"]);
    assert_success(&claim);
    let admin = linked_worktree_administrative_directory(&lane);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    let entry = files.identity.parent().expect("find the directory");
    let id = files.entry_id().expect("read the identity");
    let baseline = files.baseline().expect("find the baseline");
    let marker = files.marker().expect("find the marker");
    fs::write(&baseline, "baseline").expect("save the comparison");
    assert!(!files.legacy_marker.exists());
    let inodes = || [&baseline, &marker].map(|path| path.metadata().expect("read the inode").ino());
    let original = inodes();
    let link = root.join(".git/cargo-berth/worktrees/lane");
    fs::remove_file(&link).expect("remove the link");
    fs::rename(entry, &link).expect("restore the install 27 directory");
    fs::write(&files.legacy_identity, &id).expect("restore the Git identity");

    let check = || {
        assert_eq!(files.entry_id().expect("read the entry"), id);
        assert_eq!(
            fs::read(&baseline).expect("read the comparison"),
            b"baseline"
        );
        assert_eq!(
            fs::read_to_string(&marker).expect("read the marker").trim(),
            FIRST_RUN
        );
        assert!(!files.legacy_identity.exists());
        assert_eq!(
            fs::canonicalize(&link).expect("follow the link"),
            entry.canonicalize().expect("resolve the entry")
        );
        assert!(!fs::read_link(&link).expect("read the link").is_absolute());
        assert_eq!(inodes(), original);
    };
    complete_pass(root);
    check();
    let snapshot = || {
        [&files.identity, &baseline, &marker, &link].map(|path| {
            let metadata = path.symlink_metadata().expect("read the metadata");
            (metadata.ino(), metadata.modified().expect("read the time"))
        })
    };
    let before = snapshot();
    complete_pass(root);
    assert_eq!(snapshot(), before);
    fs::write(&files.legacy_identity, &id).expect("restore the Git identity");
    fs::remove_file(&link).expect("stop before link publication");
    assert_eq!(
        fs::read_to_string(&files.legacy_identity).expect("read the Git identity"),
        id
    );
    complete_pass(root);
    check();
}

#[test]
fn install_27_merges_around_a_new_baseline_and_resumes_between_moves() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let (lane, id, _) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
    let admin = linked_worktree_administrative_directory(&lane);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    let entry = files.identity.parent().expect("find the entry directory");
    let link = root.join(".git/cargo-berth/worktrees/lane");
    let baseline = files.baseline().expect("find the baseline");
    let marker = files.marker().expect("find the marker");
    assert!(!files.legacy_marker.exists());
    for interrupted in [false, true] {
        fs::write(&files.legacy_identity, &id).expect("restore the Git identity");
        fs::write(&baseline, "old").expect("save the previous baseline");
        fs::remove_file(&link).expect("remove the compatibility link");
        fs::rename(entry, &link).expect("restore the real directory");
        fs::create_dir(entry).expect("create the Bash directory");
        fs::write(&baseline, "new").expect("save the new baseline");
        if interrupted {
            fs::rename(
                link.join(marker.file_name().expect("find the marker name")),
                &marker,
            )
            .expect("stop after the first move");
        }
        complete_pass(root);
        assert_eq!(files.entry_id().expect("read the entry"), id);
        assert_eq!(fs::read(&baseline).expect("keep the new baseline"), b"new");
        assert_eq!(
            fs::read_to_string(&marker).expect("keep the run").trim(),
            FIRST_RUN
        );
        assert!(link.is_symlink());
        assert!(!files.legacy_identity.exists());
    }
}

fn install_27_directory(root: &Path, lane: &Path, owner: &str) -> PathBuf {
    let admin = linked_worktree_administrative_directory(lane);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    let link = root
        .join(".git/cargo-berth/worktrees")
        .join(admin.file_name().expect("find the name"));
    assert!(files.marker().expect("find the run").is_file());
    fs::remove_file(link).expect("remove the link");
    files
        .move_to_install_27(root, owner)
        .expect("restore the old directory")
}

#[test]
fn a_damaged_install_27_identity_keeps_the_open_run() -> Result<(), Box<dyn Error>> {
    for invalid_mark in [false, true] {
        let repository = initialized_repository();
        let root = repository.path();
        let parent = tempdir()?;
        let (lane, owner, _) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
        let (other, second, _) = claimed_lane(root, parent.path(), "other", 456, SECOND_RUN);
        let files = fixtures::checkout_files(&linked_worktree_administrative_directory(&lane))?;
        let peer = fixtures::checkout_files(&linked_worktree_administrative_directory(&other))?;
        let identity = fs::read(&files.identity)?;
        let source = install_27_directory(root, &lane, &owner);
        let damaged = if invalid_mark {
            serde_json::json!({"id": owner, "mark": "Invalid"}).to_string()
        } else {
            String::from("damaged")
        };
        fs::write(source.join("identity.json"), damaged)?;
        assert!(!files.legacy_marker.try_exists()?);
        let peer_source = install_27_directory(root, &other, &second);
        fs::write(&peer.legacy_marker, SECOND_RUN)?;

        complete_pass(root);
        assert!(source.is_symlink());
        assert_eq!(
            source.join("identity.json").canonicalize()?,
            files.identity.canonicalize()?
        );
        assert_eq!(fs::read(&files.identity)?, identity);
        assert!(!files.legacy_identity.try_exists()?);
        assert_eq!(fs::read_to_string(files.marker()?)?.trim(), FIRST_RUN);
        assert_eq!(fs::read_to_string(files.baseline()?)?, owner);
        assert!(peer_source.is_symlink());
        assert!(!peer.legacy_identity.try_exists()?);
        assert!(!peer.legacy_marker.try_exists()?);
        assert_eq!(fs::read_to_string(peer.marker()?)?.trim(), SECOND_RUN);

        let claim = run_berth(&lane, &["claim", "file:plain", "--json"]);
        assert_success(&claim);
        assert_eq!(
            claim_actor(&read_journal(root), &reservation_id(&claim))["run"],
            FIRST_RUN
        );
    }
    Ok(())
}

#[test]
fn a_damaged_absent_checkout_defers_only_its_file_owners() -> Result<(), Box<dyn Error>> {
    for shared in [false, true] {
        let repository = initialized_repository();
        let root = repository.path();
        let parent = tempdir()?;
        let (lane, owner, _) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
        let files = fixtures::checkout_files(&linked_worktree_administrative_directory(&lane))?;
        let source = install_27_directory(root, &lane, &owner);
        let absent = source.with_file_name("absent");
        fs::create_dir(&absent)?;
        let record = absent.join("identity.json");
        fs::write(&record, "damaged")?;
        let marker = format!("run-{owner}");
        if shared {
            fs::rename(source.join(&marker), absent.join(&marker))?;
        } else {
            fs::write(&files.legacy_marker, FIRST_RUN)?;
        }

        repair_board(root, &absent);
        assert!(!absent.is_symlink());
        assert_eq!(fs::read_to_string(record)?, "damaged");
        assert!(source.is_symlink());
        assert_eq!(files.entry_id()?, owner);
        assert_eq!(fs::read_to_string(files.baseline()?)?, owner);
        if shared {
            assert_eq!(fs::read_to_string(files.legacy_identity)?.trim(), owner);
            assert_eq!(fs::read_to_string(absent.join(marker))?.trim(), FIRST_RUN);
        } else {
            assert!(!files.legacy_identity.try_exists()?);
            assert!(!files.legacy_marker.try_exists()?);
            assert_eq!(fs::read_to_string(files.marker()?)?.trim(), FIRST_RUN);
        }
    }
    Ok(())
}

#[test]
fn a_deferred_checkout_keeps_both_active_runs_after_repair() -> Result<(), Box<dyn Error>> {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir()?;
    let (lane, owner, _) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
    let files = fixtures::checkout_files(&linked_worktree_administrative_directory(&lane))?;
    let marker = files.marker()?;
    let original = fs::read(&marker)?;
    fs::remove_file(&marker)?;
    let second = run_berth(&lane, &["claim", "file:second", "--json"]);
    assert_success(&second);
    let answer = json_output(&second);
    let run = answer["payload"]["data"]["coordination_run_id"]
        .as_str()
        .ok_or("missing run")?;
    assert_ne!(run, FIRST_RUN);
    fs::write(&files.legacy_identity, &owner)?;
    fs::rename(&marker, &files.legacy_marker)?;
    let absent = root.join(".git/cargo-berth/worktrees/absent");
    fs::create_dir(&absent)?;
    let record = absent.join("identity.json");
    fs::write(&record, "damaged")?;
    fs::write(absent.join(format!("run-{owner}")), original)?;

    repair_board(root, &absent);
    assert_eq!(fs::read_to_string(&files.legacy_marker)?.trim(), run);
    assert!(!marker.try_exists()?);

    fs::copy(&files.identity, record)?;
    repair_board(root, &files.legacy_marker);
    assert_eq!(fs::read_to_string(marker)?.trim(), FIRST_RUN);
    assert_eq!(fs::read_to_string(files.legacy_marker)?.trim(), run);
    Ok(())
}

#[test]
fn a_duplicate_keeps_the_git_owner_of_an_exchanged_directory() -> Result<(), Box<dyn Error>> {
    with_checkout_pair(|root, original, copy, owner, _| {
        complete_pass(root);
        let main = fixtures::checkout_files(&root.join(".git"))?;
        let files = fixtures::checkout_files(&linked_worktree_administrative_directory(original))?;
        let other = fixtures::checkout_files(&linked_worktree_administrative_directory(copy))?;
        let source = install_27_directory(root, original, owner);
        let blocked = source.with_file_name("other");
        if blocked.is_symlink() {
            fs::remove_file(&blocked)?;
        }
        fs::rename(source, &blocked)?;
        let duplicate = main.entry_id()?;
        fs::write(&main.legacy_identity, &duplicate)?;
        fs::write(&other.legacy_identity, duplicate)?;
        repair_board(original, &main.legacy_identity);
        assert_eq!(fs::read_to_string(&files.legacy_identity)?, owner);
        assert!(blocked.join(format!("run-{owner}")).is_file());
        assert!(blocked.join(format!("bash-{owner}.json")).is_file());
        fs::remove_file(other.legacy_identity)?;
        complete_pass(root);
        assert!(!files.legacy_identity.try_exists()?);
        assert_eq!(fs::read_to_string(files.marker()?)?.trim(), FIRST_RUN);
        assert_eq!(fs::read_to_string(files.baseline()?)?, owner);
        Ok(())
    })
}

#[test]
fn exchanged_legacy_directories_follow_the_git_identities() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let lanes = [
        claimed_lane(root, parent.path(), "first", 123, FIRST_RUN),
        claimed_lane(root, parent.path(), "second", 123, SECOND_RUN),
    ];
    let [first, second] = lanes
        .each_ref()
        .map(|(lane, owner, _)| install_27_directory(root, lane, owner));
    let temporary = first.with_file_name("swap");
    fs::rename(&first, &temporary).expect("save the first directory");
    fs::rename(&second, first).expect("move the second directory");
    fs::rename(temporary, &second).expect("move the first directory");
    let admin = linked_worktree_administrative_directory(&lanes[0].0);
    rename_registration(&lanes[0].0, &admin.with_file_name("renamed"));
    fs::set_permissions(
        second.join("identity.json"),
        fs::Permissions::from_mode(0o000),
    )
    .expect("deny access to the exchanged record");
    complete_pass(root);
    for ((lane, owner, _), run) in lanes.into_iter().zip([FIRST_RUN, SECOND_RUN]) {
        let files = fixtures::checkout_files(&linked_worktree_administrative_directory(&lane))
            .expect("find the entry");
        assert!(!files.legacy_identity.exists());
        assert_eq!(files.entry_id().expect("read the ID"), owner);
        assert_eq!(
            fs::read_to_string(files.baseline().expect("find the baseline"))
                .expect("read the baseline"),
            owner
        );
        assert_eq!(
            fs::read_to_string(files.marker().expect("find the marker"))
                .expect("read the marker")
                .trim(),
            run
        );
    }
}

#[test]
fn a_legacy_baseline_needs_only_the_git_identity() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let (lane, owner, _) = claimed_lane(root, parent.path(), "lane", 1000, FIRST_RUN);
    let files = fixtures::checkout_files(&linked_worktree_administrative_directory(&lane))
        .expect("find the entry");
    let marker = files.marker().expect("find the marker");
    let source = install_27_directory(root, &lane, &owner);
    fs::rename(
        source.join(marker.file_name().expect("find the name")),
        &files.legacy_marker,
    )
    .expect("restore the Git marker");
    fs::remove_file(source.join("identity.json")).expect("keep only the baseline");
    complete_pass(root);
    assert!(!files.legacy_identity.exists());
    assert_eq!(files.entry_id().expect("read the ID"), owner);
    assert_eq!(
        fs::read_to_string(files.baseline().expect("find the baseline"))
            .expect("read the baseline"),
        owner
    );
}

#[test]
fn an_open_holder_keeps_a_legacy_baseline_without_an_identity_file() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let (lane, owner, id) = claimed_lane(root, parent.path(), "lane", 1000, FIRST_RUN);
    commit_file(&lane, "lane", "work", "keep the lane open");
    complete_pass(&lane);
    let source = install_27_directory(root, &lane, &owner);
    fs::remove_file(source.join("identity.json")).expect("remove the identity");
    fs::remove_file(source.join(format!("run-{owner}"))).expect("leave only the baseline");
    remove_lane(root, &lane);
    complete_pass(root);
    let saved = archived(root, &owner).join(format!("bash-{owner}.json"));
    assert_eq!(
        fs::read_to_string(&saved).expect("keep the baseline"),
        owner
    );
    release_kept_work(root, &id);
    complete_pass(root);
    assert!(!saved.exists());
}

#[test]
fn an_unreadable_git_identity_defers_the_legacy_move() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let (lane, owner, _) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
    let admin = linked_worktree_administrative_directory(&lane);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    let source = install_27_directory(root, &lane, &owner);
    let git = &files.legacy_identity;
    without_access(git, || {
        repair_board(root, git);
    });
    assert!(!source.is_symlink());
    assert!(source.join(format!("bash-{owner}.json")).is_file());
    assert!(source.join(format!("run-{owner}")).is_file());
    complete_pass(root);
    assert_eq!(entry_id(&admin), owner);
    assert_eq!(
        fs::read_to_string(files.baseline().expect("find the baseline"))
            .expect("read the baseline"),
        owner
    );
    assert_eq!(
        fs::read_to_string(files.marker().expect("find the marker"))
            .expect("read the marker")
            .trim(),
        FIRST_RUN
    );
}

#[test]
fn a_directory_cannot_replace_the_only_legacy_marker() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let (lane, owner, _) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
    let admin = linked_worktree_administrative_directory(&lane);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    let marker = files.marker().expect("find the marker");
    let source = install_27_directory(root, &lane, &owner);
    fs::create_dir_all(&marker).expect("block the marker");
    repair_board(root, &source);
    assert_eq!(
        fs::read_to_string(source.join(format!("run-{owner}")))
            .expect("keep the source")
            .trim(),
        FIRST_RUN
    );
    assert!(marker.is_dir());
    fs::remove_dir(&marker).expect("remove the obstruction");
    complete_pass(root);
    assert_eq!(
        fs::read_to_string(marker)
            .expect("restore the marker")
            .trim(),
        FIRST_RUN
    );
}

#[test]
fn a_reused_legacy_name_keeps_the_open_holder_until_release() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let (lane, owner, id) = claimed_lane(root, parent.path(), "lane", 123, FIRST_RUN);
    commit_file(&lane, "lane", "work", "keep the lane open");
    complete_pass(&lane);
    let link = install_27_directory(root, &lane, &owner);
    remove_lane(root, &lane);
    let lane = parent.path().join("replacement/lane");
    GIT.add_worktree_without_hooks(root, &lane, "replacement", "HEAD");
    let admin = linked_worktree_administrative_directory(&lane);
    let files = fixtures::checkout_files(&admin).expect("find the replacement");
    let replacement = "00000000-0000-7000-8000-000000000123";
    fs::write(&files.legacy_identity, replacement).expect("write the replacement ID");
    complete_pass(root);
    assert!(link.is_symlink());
    assert_eq!(entry_id(&admin), replacement);
    assert!(!files.legacy_identity.exists());
    let archive = root.join(".git/cargo-berth/checkouts").join(owner);
    assert!(archive.join("identity.json").is_file());
    release_kept_work(root, &id);
    complete_pass(root);
    assert!(!archive.exists());
}

#[test]
fn git_identity_migrates_again_after_rollback_and_marker_retirement_still_works() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let checkout = parent.path().join("lane");
    GIT.add_worktree_without_hooks(root, &checkout, "lane", "HEAD");
    let admin = linked_worktree_administrative_directory(&checkout);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    let old = &files.legacy_identity;
    let legacy_marker = &files.legacy_marker;
    let id = "00000000-0000-7000-8000-000000000123";
    fs::write(old, format!("{id}\n")).expect("write the old identity");
    let claim = run_berth(
        &checkout,
        &["claim", "file:lane", "--run", FIRST_RUN, "--json"],
    );
    assert_success(&claim);
    complete_pass(&checkout);
    assert!(!old.exists());
    assert_eq!(entry_id(&admin), id);
    let marker = files.marker().expect("find the run");
    fs::write(legacy_marker, format!("{FIRST_RUN}\n")).expect("write the old marker");
    // Install 27 restores the Git file. Both copies also model a stop after entry publication.
    fs::write(old, id).expect("restore the Git identity");
    let reservation = reservation_id(&claim);
    let board = run_berth(root, &["board", "--json"]);
    assert_success(&board);
    assert!(!old.exists());
    assert!(!legacy_marker.exists());
    assert_eq!(
        fs::read_to_string(&marker).expect("keep the marker").trim(),
        FIRST_RUN
    );
    let response = json_output(&board);
    let snapshot = board_reservation_snapshot(&response["payload"]["data"], &reservation);
    assert_eq!(snapshot["holder"]["liveness"], "live");
    assert_eq!(snapshot["holder"]["worktree_id"], id);
    assert_eq!(snapshot["lifecycle"]["stage"], "active");

    complete_pass(&checkout);
    assert!(!old.exists());
    let saved_run = fs::read_to_string(&marker).expect("read the old marker");
    assert_eq!(entry_id(&admin), id);
    assert_eq!(saved_run.trim(), FIRST_RUN);

    let saved = fs::read(&files.identity).expect("save the migrated identity");
    fs::write(&files.identity, "{").expect("damage the migrated entry");
    complete_pass(root);
    assert_eq!(
        fs::read_to_string(&marker).expect("retain the active run"),
        saved_run
    );
    fs::write(&files.identity, saved).expect("restore the migrated identity");
    release_kept_work(&checkout, &reservation);
    assert!(!marker.exists());
}

enum RegistrationName {
    Free,
    FreeWithEntry,
    ReusedByFirstCaller,
    ReusedByOtherCheckout,
    ReusedWithoutIdentity,
}

fn renamed_registration(name: &RegistrationName, first: impl FnOnce(&Path, &Path, &str)) {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let lane = parent.path().join("lane");
    GIT.add_worktree_without_hooks(root, &lane, "lane", "HEAD");
    let claim = run_berth_with_session(
        &lane,
        &["claim", "file:lane", "--run", FIRST_RUN, "--json"],
        "renamed",
    );
    assert_success(&claim);
    complete_pass(&lane);
    let admin = linked_worktree_administrative_directory(&lane);
    let files = fixtures::checkout_files(&admin).expect("find the original files");
    let id = files.entry_id().expect("read the original identity");
    assert!(!files.legacy_identity.exists());
    let baseline = files.baseline().expect("find the baseline");
    fs::write(&baseline, "original").expect("save the baseline");
    let marker = files.marker().expect("find the entry marker");
    // Give the first edit the same migrated entry with either writer.
    if matches!(name, RegistrationName::FreeWithEntry) && !marker.exists() {
        fs::rename(&files.legacy_marker, &marker).expect("prepare the entry for the first edit");
    }
    assert!(!files.legacy_marker.exists());
    let renamed = admin.with_file_name("new-name");
    fs::rename(&admin, &renamed).expect("rename the registration");
    fs::write(
        lane.join(".git"),
        format!("gitdir: {}\n", renamed.display()),
    )
    .expect("repair the pointer");

    let replacement = parent.path().join("replacement/lane");
    if !matches!(
        name,
        RegistrationName::Free | RegistrationName::FreeWithEntry
    ) {
        GIT.add_worktree_without_hooks(root, &replacement, "replacement", "HEAD");
        assert_eq!(
            linked_worktree_administrative_directory(&replacement),
            admin
        );
    }
    let caller = match name {
        RegistrationName::ReusedByFirstCaller => &replacement,
        RegistrationName::Free
        | RegistrationName::FreeWithEntry
        | RegistrationName::ReusedByOtherCheckout
        | RegistrationName::ReusedWithoutIdentity => &lane,
    };
    first(root, caller, &reservation_id(&claim));

    let current = fixtures::checkout_files(&renamed).expect("find the renamed checkout");
    assert_eq!(files.identity, current.identity);
    assert!(!current.legacy_identity.exists());
    assert_eq!(entry_id(&renamed), id);
    assert_eq!(fs::read(baseline).expect("read the baseline"), b"original");
    assert!(!current.legacy_marker.exists());
    assert_eq!(
        fs::read_to_string(marker)
            .expect("read the selected run")
            .trim(),
        FIRST_RUN
    );
    if matches!(name, RegistrationName::ReusedByFirstCaller) {
        assert_ne!(entry_id(&admin), id);
    }
}

#[test]
fn first_held_check_recovers_the_renamed_registration() {
    renamed_registration(&RegistrationName::Free, |_, lane, _| {
        let check = run_berth_with_session(
            lane,
            &["check", "--accept-held", "file:lane", "--json"],
            "renamed",
        );
        assert_success(&check);
    });
}

#[test]
fn first_edit_hook_keeps_the_run_after_a_registration_rename() {
    renamed_registration(
        &RegistrationName::FreeWithEntry,
        |root, lane, reservation| {
            let claims = fixtures::journal_events(root, "claim");
            let edit = serde_json::json!({
                "tool_name": "Edit",
                "cwd": lane,
                "session_id": "fresh-edit",
                "tool_input": {"file_path": lane.join("next.txt")},
            });
            let answer = fixtures::spawn_hook_verb(
                Path::new(BERTH_EXECUTABLE),
                lane,
                "pre-tool-use",
                edit.to_string().as_bytes(),
                &AmbientHarnessSession::Absent,
            )
            .expect("run the first edit hook");
            assert_success(&answer);
            assert_eq!(fixtures::journal_events(root, "claim"), claims);
            let widen = fixtures::journal_events(root, "widen")
                .pop()
                .expect("the edit must widen the original reservation");
            assert_eq!(widen["reservation_id"], reservation);
            assert_eq!(widen["actor"]["run"], FIRST_RUN);
            assert_eq!(widen["added_scopes"][0]["path"], "next.txt");
        },
    );
}

#[test]
fn complete_pass_recovers_the_renamed_registration_before_sweep() {
    renamed_registration(&RegistrationName::Free, |root, lane, reservation| {
        let old = root.join(".git/cargo-berth/worktrees/lane");
        let new = old.with_file_name("new-name");
        let target = fs::read_link(&old).expect("read the previous link");
        assert!(!new.is_symlink());
        let files = fixtures::checkout_files(&linked_worktree_administrative_directory(lane))
            .expect("find the entry");
        let board = run_berth(root, &["board", "--json"]);
        assert_success(&board);
        let response = json_output(&board);
        let snapshot = board_reservation_snapshot(&response["payload"]["data"], reservation);
        assert_eq!(snapshot["holder"]["liveness"], "unknown");
        assert!(!old.is_symlink());
        assert_eq!(fs::read_link(&new).expect("make the new link"), target);
        symlink(&target, &old).expect("give the entry two links");
        complete_pass(root);
        assert!(!old.is_symlink());
        assert_eq!(fs::read_link(&new).expect("keep the current link"), target);
        assert!(files.identity.is_file());
    });
}

#[test]
fn a_replacement_without_identity_loses_the_old_link() {
    renamed_registration(&RegistrationName::ReusedWithoutIdentity, |root, lane, _| {
        let old = root.join(".git/cargo-berth/worktrees/lane");
        let target = fs::read_link(&old).expect("read the old link");
        let new = old.with_file_name("new-name");
        complete_pass(root);
        assert!(!old.is_symlink());
        assert_eq!(fs::read_link(new).expect("read the new link"), target);
        let admin = linked_worktree_administrative_directory(lane).with_file_name("lane");
        assert!(
            !fixtures::checkout_files(&admin)
                .expect("find the entry")
                .identity
                .exists()
        );
    });
}

#[test]
fn plain_claim_recovers_the_run_after_the_old_name_is_reused() {
    renamed_registration(&RegistrationName::ReusedByOtherCheckout, |root, lane, _| {
        let claim = run_berth(lane, &["claim", "file:plain", "--json"]);
        assert_success(&claim);
        assert_eq!(
            claim_actor(&read_journal(root), &reservation_id(&claim))["run"],
            FIRST_RUN
        );
    });
}

#[test]
fn first_call_in_the_replacement_preserves_the_renamed_entry() {
    renamed_registration(
        &RegistrationName::ReusedByFirstCaller,
        |_, replacement, _| {
            let claim = run_berth(replacement, &["claim", "file:replacement", "--json"]);
            assert_success(&claim);
        },
    );
}

#[test]
fn equal_registration_times_give_distinct_identities() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let lanes = ["first", "second"].map(|name| {
        let lane = parent.path().join(name);
        GIT.add_worktree_without_hooks(root, &lane, name, "HEAD");
        set_registration_time(&lane, 123);
        lane
    });
    let ids = lanes.each_ref().map(|lane| {
        complete_pass(lane);
        entry_id(&linked_worktree_administrative_directory(lane))
    });
    assert_ne!(ids[0], ids[1]);
    complete_pass(root);
    for (lane, id) in lanes.iter().zip(ids) {
        assert_eq!(
            entry_id(&linked_worktree_administrative_directory(lane)),
            id
        );
    }
}

fn set_registration_time(lane: &Path, millis: u64) {
    File::open(linked_worktree_administrative_directory(lane).join("commondir"))
        .expect("open commondir")
        .set_modified(std::time::UNIX_EPOCH + REGISTRATION_TIME + Duration::from_millis(millis))
        .expect("set the registration time");
}

#[test]
fn a_linked_entry_cannot_redirect_migration_outside_the_ledger() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let lane = parent.path().join("lane");
    GIT.add_worktree_without_hooks(root, &lane, "lane", "HEAD");
    complete_pass(&lane);
    let admin = linked_worktree_administrative_directory(&lane);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    let id = files.entry_id().expect("read the ID");
    fs::write(&files.legacy_identity, &id).expect("restore the Git identity");
    let entry = files.identity.parent().expect("find the directory");
    let outside = parent.path().join("outside");
    fs::rename(entry, parent.path().join("saved")).expect("save the directory");
    fs::create_dir(&outside).expect("create an outside directory");
    let protected = outside.join(format!("run-{SECOND_RUN}"));
    fs::write(&protected, "keep").expect("write the outside file");
    symlink(&outside, entry).expect("redirect the entry");
    complete_pass(root);
    let answer = run_berth(&lane, &["board", "--json"]);
    assert!(!answer.status.success());
    let response = json_output(&answer);
    let error = response["message"].as_str().expect("read the error");
    assert!(error.contains(&entry.display().to_string()) && error.contains("Remove the link"));
    assert_eq!(
        fs::read_to_string(&files.legacy_identity).expect("keep the Git ID"),
        id
    );
    assert_eq!(
        fs::read_dir(&outside)
            .expect("read the outside directory")
            .count(),
        1
    );
    assert_eq!(fs::read(protected).expect("keep the outside file"), b"keep");
}

#[test]
fn simultaneous_first_calls_share_one_identity() {
    let repository = initialized_repository();
    let parent = tempdir().expect("create a parent");
    let checkout = parent.path().join("lane");
    GIT.add_worktree_without_hooks(repository.path(), &checkout, "lane", "HEAD");
    let barrier = Barrier::new(2);
    let claim = |path: &str| {
        barrier.wait();
        let args = ["claim", path, "--run", FIRST_RUN, "--json"];
        let output = run_berth_with_session(&checkout, &args, path);
        assert_success(&output);
        reservation_id(&output)
    };
    let ids = thread::scope(|scope| {
        let other = scope.spawn(|| claim("file:b.rs"));
        [
            claim("file:a.rs"),
            other.join().expect("finish the other claim"),
        ]
    });
    assert_ne!(ids[0], ids[1]);
    let admin = linked_worktree_administrative_directory(&checkout);
    let files = fixtures::checkout_files(&admin).expect("find the entry");
    assert!(!files.legacy_identity.exists());
    let published = files.entry_id().expect("read the identity");
    let events = read_journal(repository.path());
    for id in ids {
        assert_eq!(claim_actor(&events, &id)["worktree"], published.trim());
    }
}

#[test]
fn git_preserves_the_checkout_birth_mark() {
    let repository = initialized_repository();
    let root = repository.path();
    let parent = tempdir().expect("create a parent");
    let checkout = parent.path().join("lane");
    let moved = parent.path().join("moved");
    GIT.add_worktree_without_hooks(root, &checkout, "lane", "HEAD");
    let mark = linked_worktree_administrative_directory(&checkout).join("commondir");
    let time = || {
        fs::metadata(&mark)
            .expect("read commondir")
            .modified()
            .expect("read the time")
    };
    let original = time();
    let path = checkout.to_str().expect("read the path");
    let destination = moved.to_str().expect("read the destination");
    for args in [
        &["worktree", "lock", path][..],
        &["worktree", "unlock", path],
        &["worktree", "move", path, destination],
        &["worktree", "repair", destination],
        &["worktree", "prune"],
        &["gc", "--quiet"],
    ] {
        git(root, args);
        assert_eq!(time(), original, "{args:?}");
    }
}
