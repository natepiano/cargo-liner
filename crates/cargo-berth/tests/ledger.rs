#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! End-to-end ledger durability tests against disposable git repositories.

mod support;

use support::fixtures;
use support::git;

#[path = "fixtures/prepared_lock_tests.rs"]
mod prepared_lock_tests;

#[path = "support/ledger_templates.rs"]
mod ledger_templates;

#[path = "support/recorded_history.rs"]
mod recorded_history;

use ledger_templates::PROJECTION_HISTORY;
use ledger_templates::PROJECTION_HISTORY_STATE;
use ledger_templates::RELEASE_ENROLLMENT;
use ledger_templates::SHARED_ENROLLMENT;
use ledger_templates::STACKED_ENROLLMENT;
use ledger_templates::claim;
use ledger_templates::commit_enrollment_work;
use ledger_templates::run_berth_with_session;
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

use crate::fixtures::CLAUDE_CODE_SESSION_ENVIRONMENT;
use crate::fixtures::GitDriver;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::MAIN_COORDINATION_RUN_ID;
use crate::fixtures::OptionalLocks;
use crate::fixtures::PENDING_PREFIX;
use crate::fixtures::SESSION_ENVIRONMENT;
use crate::fixtures::SLOW_CALL_LIMIT_ENVIRONMENT;
use crate::fixtures::assert_reservation_open;
use crate::fixtures::assert_success;
use crate::fixtures::berth_command;
use crate::fixtures::json;
use crate::fixtures::read_journal;
use crate::fixtures::read_journal_file;
use crate::git::TestProcessGroup;

/// The `cargo-berth` a managed hook must run, in place of any installed copy.
const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");

/// How this file drives git: an ordinary checkout, clearing what its fixtures set for themselves.
const GIT: GitDriver = GitDriver {
    executable:          BERTH_EXECUTABLE,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &[
        RUN_ENVIRONMENT,
        SESSION_ENVIRONMENT,
        GIT_DIRECTORY_ENVIRONMENT,
        GIT_COMMON_DIRECTORY_ENVIRONMENT,
    ],
};

use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

use tempfile::TempDir;
use tempfile::tempdir;

use crate::fixtures::FixtureCommand as Command;

const CONFIGURATION_PATH: &str = ".claude/config/berth.toml";
const EXCLUDE_PATH: &str = ".git/info/exclude";
const GIT_CEILING_ENVIRONMENT: &str = "GIT_CEILING_DIRECTORIES";
const GIT_COMMON_DIRECTORY_ENVIRONMENT: &str = "GIT_COMMON_DIR";
const GIT_DIRECTORY_ENVIRONMENT: &str = "GIT_DIR";
const INITIALIZED_MESSAGE: &str = "Initialized the cargo-berth ledger.\n";
const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";
const MAIN_WORKTREE_ID: &str = "01a03f08-e197-7a83-9b7c-bc7c555d0c00";
const OVERSIZED_IDENTITY_INPUT_BYTES: usize = 32 * 1_024;
const MISMATCHED_PROJECTION_SCHEMA_VERSION: u64 = 2;
const PROJECTION_PATH: &str = ".git/cargo-berth/reservations.json";
const PROJECTION_REPLAY_METADATA_FIELDS: [&str; 3] =
    ["generation", "journal_end_offset", "journal_fingerprint"];
const PROJECTION_SIZE_ADDITIONAL_RENEWALS: usize = 9;
const RECORDED_INCIDENT_COORDINATION_RUN_ID: &str = "01a03f60-2e87-7b93-b933-e3dc5e9211d9";
const RECORDED_INCIDENT_WORKTREE_ID: &str = "01a03f1f-6d9c-7383-8389-a6fd541e79d5";
const RUN_ENVIRONMENT: &str = "CARGO_BERTH_RUN";
const UNKNOWN_RESERVATION_ID: &str = "01a03f08-e197-7a83-9b7c-bc7c555d0c01";

#[test]
fn init_reports_invalid_configured_trunk_as_input_error() {
    let repo = IntegrationRepository::new(BERTH_EXECUTABLE);
    repo.set_trunk("refs/remotes/origin/main");
    let output = repo.run(repo.root(), &["init", "--json"]);
    assert!(!output.status.success());
    let response = json(&output);
    assert_eq!(response["status"], "invalid_input");
    assert!(
        response["message"]
            .as_str()
            .expect("message")
            .contains("refs/remotes/origin/main")
    );
}

#[test]
fn init_enrolls_lane_against_configured_target_merge_base() {
    let repo = IntegrationRepository::new(BERTH_EXECUTABLE);
    let lane = repo.lane("enrolled-target-lane", "integration");
    repo.commit_file(&lane, "lane-work.txt", "committed lane work\n", "lane work");
    fs::write(lane.join("dirty-lane.txt"), "uncommitted lane work\n")
        .expect("dirty lane file writes");
    let expected_phase_start = repo.git_stdout(&lane, &["merge-base", "HEAD", "integration"]);
    let expected_target_commit = repo.git_stdout(&lane, &["rev-parse", "integration"]);
    let output = repo.run(repo.root(), &["init", "--json"]);
    assert_success(&output);
    let claims: Vec<_> = repo
        .journal()
        .into_iter()
        .filter(|event| {
            event["op"] == "claim"
                && event["head_snapshot"]["full_ref"] == "refs/heads/enrolled-target-lane"
        })
        .collect();
    assert_eq!(claims.len(), 1);
    let claim = &claims[0];
    assert_eq!(claim["source"]["kind"], "enrolled");
    assert_eq!(claim["target"]["target"], "refs/heads/integration");
    assert_eq!(claim["target"]["source"], "branch_configuration");
    assert_eq!(claim["phase_start_head"], expected_phase_start);
    assert_eq!(claim["trunk_at_claim"], expected_target_commit);
}

#[test]
fn linked_worktree_uses_main_configuration_for_repository_trunk() {
    let repo = IntegrationRepository::new(BERTH_EXECUTABLE);
    let lane = repo.lane("main-trunk-lane", "integration");
    repo.git(
        repo.root(),
        &[
            "config",
            "--unset",
            "branch.main-trunk-lane.cargoBerthTarget",
        ],
    );
    let linked_config = lane.join(CONFIGURATION_PATH);
    let linked_contents = fs::read_to_string(&linked_config).expect("linked config reads");
    assert!(linked_contents.contains("trunk = \"main\""));
    repo.set_trunk("integration");
    fs::write(
        &linked_config,
        linked_contents.replacen("trunk = \"main\"", "trunk = \"no-such-branch\"", 1),
    )
    .expect("linked-only trunk edit writes");
    assert!(
        fs::read_to_string(repo.root().join(CONFIGURATION_PATH))
            .expect("main config reads")
            .contains("trunk = \"integration\"")
    );
    let claim = repo.claim(
        &lane,
        "file:main-config.txt",
        MAIN_COORDINATION_RUN_ID,
        None,
    );
    assert_success(&claim);
    let target = &json(&claim)["payload"]["data"]["target"];
    assert_eq!(target["ref"], "refs/heads/integration");
    assert_eq!(target["source"], "repository_trunk");
    let recorded = repo
        .journal()
        .into_iter()
        .find(|event| event["op"] == "claim")
        .expect("claim was recorded");
    assert_eq!(recorded["target"]["target"], "refs/heads/integration");
}

#[test]
fn init_reports_each_worktree_beyond_the_reservation_limit() {
    let repository = SHARED_ENROLLMENT.instantiate();
    let root = repository.path();
    let configuration = root.join(CONFIGURATION_PATH);
    fs::create_dir_all(configuration.parent().expect("configuration directory"))
        .expect("create configuration directory");
    fs::write(
        configuration,
        "trunk = \"main\"\nmaximum_reservations = 1\n",
    )
    .expect("write reservation limit");

    let initialized = run_berth(root, ["init", "--json"]);
    let envelope = json_output(&initialized);
    let report = &envelope["payload"]["data"]["enrollment"];
    assert_eq!(enrollment_claims(root).len(), 1, "{envelope}");
    assert_eq!(initialized.status.code(), Some(1));
    assert_eq!(envelope["status"], "reservation_limit_reached");
    assert_eq!(
        report["enrolled"].as_array().expect("enrolled rows").len(),
        1
    );
    assert_eq!(
        report["failures"].as_array().expect("failure rows").len(),
        2
    );
    for checkout in [
        root.to_path_buf(),
        root.join(".git/fixture-worktrees/first"),
        root.join(".git/fixture-worktrees/second"),
    ] {
        if report["enrolled"][0]["worktree_root"] != checkout.to_str().expect("UTF-8 root") {
            assert_enrollment_failure(report, &checkout, "reservation_limit_reached");
        }
    }
}

#[test]
fn linked_init_enrolls_three_worktrees_and_sequences_reported_overlaps() {
    let repository = SHARED_ENROLLMENT.instantiate();
    let root = repository.path();
    let first = root.join(".git/fixture-worktrees/first");
    let second = root.join(".git/fixture-worktrees/second");

    let enrollment = enrollment_report(&first);
    assert_eq!(
        enrollment["enrolled"]
            .as_array()
            .expect("enrolled rows")
            .len(),
        3
    );
    assert_eq!(
        enrollment["overlaps"]
            .as_array()
            .expect("overlap rows")
            .len(),
        3
    );
    assert_eq!(enrollment["failures"], serde_json::json!([]));
    let claims = enrollment_claims(root);
    assert_eq!(claims.len(), 3);
    for checkout in [root, first.as_path(), second.as_path()] {
        let reservation_id = enrolled_reservation(&enrollment, checkout);
        let claim = claims
            .iter()
            .find(|claim| claim["reservation_id"] == reservation_id)
            .expect("each reported reservation should have a claim");
        assert_eq!(claim["source"]["kind"], "enrolled");
        assert_eq!(
            claim["scopes"],
            serde_json::json!([{"kind": "file", "path": "README.md"}])
        );
    }
    let board = enrollment_board(root);
    let unresolved = board["unresolved_overlaps"]["entries"]
        .as_array()
        .expect("unresolved pairs");
    assert_eq!(unresolved.len(), 3);
    assert!(unresolved.iter().all(|pair| pair["origin"] == "enrollment"));
    let answers = board["live_overlap_answers"]["entries"]
        .as_array()
        .expect("recorded answers");
    assert!(answers.iter().any(|answer| answer["answer"] == "enrollment"
        && answer["acquisition"]["origin"] == "enrollment"));
    sequence_reported_enrollment_overlap(root, &enrollment["overlaps"][0]);
    let sequenced = enrollment_board(root);
    assert_eq!(
        sequenced["unresolved_overlaps"]["entries"]
            .as_array()
            .expect("pending pairs")
            .len(),
        2
    );
    assert!(
        sequenced["live_overlap_answers"]["entries"]
            .as_array()
            .expect("answers")
            .iter()
            .any(|answer| answer["answer"] == "ordering_created_from_deferral")
    );
    let before = fs::read(root.join(JOURNAL_PATH)).expect("journal should read");
    let repeated = enrollment_report(&first);
    assert_eq!(repeated["enrolled"], serde_json::json!([]));
    assert_eq!(
        repeated["overlaps"]
            .as_array()
            .expect("pending pairs")
            .len(),
        2
    );
    assert_eq!(
        fs::read(root.join(JOURNAL_PATH)).expect("journal should reread"),
        before
    );
}

#[test]
fn init_never_reenrolls_a_released_worktree() {
    let repository = RELEASE_ENROLLMENT.instantiate();
    let checkout = repository.path().join(".git/fixture-worktrees/released");
    let first = enrollment_report(repository.path());
    let reservation_id = enrolled_reservation(&first, &checkout);
    let released = run_berth(&checkout, ["release", &reservation_id, "--json"]);
    assert_reservation_open(&released);
    assert!(
        read_journal(repository.path())
            .iter()
            .any(|event| event["op"] == "checkpoint" && event["reservation_id"] == reservation_id)
    );
    git(
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "--ff-only",
            "released",
        ],
    );
    let _board = enrollment_board(repository.path());
    assert!(
        read_journal(repository.path())
            .iter()
            .any(|event| event["op"] == "release" && event["reservation_id"] == reservation_id)
    );
    fs::write(checkout.join("later.txt"), "new work after release\n")
        .expect("later work should write");

    let repeated = enrollment_report(repository.path());

    assert_eq!(repeated["enrolled"], serde_json::json!([]));
    assert_eq!(enrollment_claims(repository.path()).len(), 1);
}

#[test]
fn init_reports_a_rebase_and_retries_that_worktree_after_abort() {
    let repository = scratch_repository();
    let root = repository.path();
    let worktrees = tempdir().expect("worktree parent should exist");
    let checkout = add_worktree(root, worktrees.path(), "rebasing");
    commit_enrollment_work(&checkout, "README.md", "branch edit\n");
    commit_enrollment_work(root, "README.md", "trunk edit\n");
    let rebase = GIT.output(&checkout, ["rebase", "main"]);
    assert!(
        !rebase.status.success(),
        "rebase should stop at a real conflict"
    );

    let enrollment = enrollment_report(root);

    assert_eq!(enrollment["enrolled"], serde_json::json!([]));
    assert_enrollment_failure(&enrollment, &checkout, "operation_in_progress");
    git(
        &checkout,
        &["-c", "core.hooksPath=/dev/null", "rebase", "--abort"],
    );
    let retried = enrollment_report(root);
    assert_eq!(
        retried["enrolled"].as_array().expect("enrolled rows").len(),
        1
    );
    assert_eq!(retried["failures"], serde_json::json!([]));
}

#[test]
fn init_enrolls_committed_work_added_after_initialization() {
    let repository = scratch_repository();
    assert_eq!(
        enrollment_report(repository.path())["enrolled"],
        serde_json::json!([])
    );
    let worktrees = tempdir().expect("worktree parent should exist");
    let checkout = add_worktree(repository.path(), worktrees.path(), "later");
    commit_enrollment_work(
        &checkout,
        "later.txt",
        "already committed before first edit\n",
    );

    let enrollment = enrollment_report(repository.path());

    let reservation_id = enrolled_reservation(&enrollment, &checkout);
    let claims = enrollment_claims(repository.path());
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0]["reservation_id"], reservation_id);
    assert_eq!(
        claims[0]["scopes"],
        serde_json::json!([{"kind": "file", "path": "later.txt"}])
    );
}

#[test]
fn init_reports_unavailable_worktrees_and_enrolls_locked_worktrees() {
    let repository = scratch_repository();
    let root = repository.path();
    let worktrees = tempdir().expect("worktree parent should exist");
    let unavailable = add_worktree(root, worktrees.path(), "unavailable");
    let locked = add_worktree(root, worktrees.path(), "locked");
    git(
        root,
        &["worktree", "lock", locked.to_str().expect("UTF-8 path")],
    );
    fs::write(locked.join("locked.txt"), "locked work\n").expect("locked work should write");
    fs::remove_dir_all(&unavailable).expect("registered checkout should become unavailable");

    let enrollment = enrollment_report(root);

    assert_enrollment_failure(&enrollment, &unavailable, "unavailable");
    assert_eq!(
        enrollment["enrolled"]
            .as_array()
            .expect("enrolled rows")
            .len(),
        1
    );
    let _reservation_id = enrolled_reservation(&enrollment, &locked);
}

#[test]
fn init_keeps_stacked_footprints_without_a_contained_overlap() {
    let repository = STACKED_ENROLLMENT.instantiate();
    let root = repository.path();
    let child = root.join(".git/fixture-worktrees/child");

    let enrollment = enrollment_report(root);

    assert_eq!(
        enrollment["enrolled"]
            .as_array()
            .expect("enrolled rows")
            .len(),
        2
    );
    assert_eq!(enrollment["overlaps"], serde_json::json!([]));
    assert_eq!(
        enrollment_board(root)["unresolved_overlaps"]["entries"],
        serde_json::json!([])
    );
    let child_id = enrolled_reservation(&enrollment, &child);
    let claims = enrollment_claims(root);
    let child_claim = claims
        .iter()
        .find(|claim| claim["reservation_id"] == child_id)
        .expect("child claim");
    assert_eq!(
        child_claim["scopes"],
        serde_json::json!([{"kind": "file", "path": "child.txt"}, {"kind": "file", "path": "parent.txt"}])
    );
}

#[test]
fn discarded_trunk_enrollment_ends_but_its_unresolved_overlap_survives_init() {
    let repository = scratch_repository();
    let root = repository.path();
    let worktrees = tempdir().expect("worktree parent should exist");
    let checkout = add_worktree(root, worktrees.path(), "sibling");
    fs::write(root.join("README.md"), "trunk dirty\n").expect("trunk work should write");
    fs::write(checkout.join("README.md"), "sibling dirty\n").expect("sibling work should write");
    let enrollment = enrollment_report(root);
    let trunk_id = enrolled_reservation(&enrollment, root);
    assert_eq!(
        enrollment["overlaps"]
            .as_array()
            .expect("overlap rows")
            .len(),
        1
    );
    git(root, &["restore", "README.md"]);
    let _board = enrollment_board(root);
    assert!(
        read_journal(root)
            .iter()
            .any(|event| event["op"] == "release" && event["reservation_id"] == trunk_id)
    );

    let repeated = enrollment_report(root);

    assert_eq!(repeated["enrolled"], serde_json::json!([]));
    assert_eq!(repeated["overlaps"], enrollment["overlaps"]);
    let board = enrollment_board(root);
    assert_eq!(
        board["unresolved_overlaps"]["entries"]
            .as_array()
            .expect("pending pairs")
            .len(),
        1
    );
}

#[test]
fn clean_init_ignores_its_untracked_configuration_and_keeps_the_legacy_line() {
    let repository = scratch_repository();
    let initialized = run_berth(repository.path(), ["init"]);
    assert!(initialized.status.success());
    assert_eq!(
        String::from_utf8(initialized.stdout).expect("UTF-8 output"),
        INITIALIZED_MESSAGE
    );
    assert_eq!(
        git_stdout(
            repository.path(),
            &["ls-files", "--others", "--exclude-standard"]
        ),
        ""
    );
    assert_eq!(git_stdout(repository.path(), &["status", "--short"]), "");
    assert!(repository.path().join(CONFIGURATION_PATH).is_file());
    let enrollment = enrollment_report(repository.path());
    for section in ["enrolled", "overlaps", "failures"] {
        assert_eq!(enrollment[section], serde_json::json!([]));
    }
    assert_eq!(
        enrollment_claims(repository.path()),
        [] as [serde_json::Value; 0]
    );
}

#[test]
fn init_preserves_session_mapping_and_an_unmapped_session_opens_work_beside_enrollment() {
    let repository = initialized_repository();
    let root = repository.path();
    let session_id = "existing-invoking-session";
    let _existing = claim(
        root,
        "file:existing.txt",
        MAIN_COORDINATION_RUN_ID,
        session_id,
    );
    fs::write(root.join("existing.txt"), "existing work\n").expect("existing work should write");
    let mapping_path = root.join(".git/cargo-berth/session-identities.json");
    let mapping_before = fs::read(&mapping_path).expect("existing session mapping");
    let worktrees = tempdir().expect("worktree parent should exist");
    let checkout = add_worktree(root, worktrees.path(), "unmapped");
    fs::write(checkout.join("README.md"), "enrolled work\n").expect("enrolled work should write");
    let initialized = run_berth_with_session(root, &["init", "--json"], session_id);
    assert!(
        initialized.status.success(),
        "{}",
        json_output(&initialized)
    );
    assert_eq!(
        fs::read(&mapping_path).expect("session mapping after init"),
        mapping_before
    );
    let enrollment = &json_output(&initialized)["payload"]["data"]["enrollment"];
    let reservation_id = enrolled_reservation(enrollment, &checkout);
    let before = read_journal(root);
    let checked = run_berth_with_session(
        &checkout,
        &["check", "file:README.md", "--json"],
        "new-enrolled-session",
    );
    assert!(checked.status.success(), "{}", json_output(&checked));
    let acquired = &json_output(&checked)["payload"]["data"]["acquisition"];
    assert_eq!(acquired["kind"], "already_held");
    assert_eq!(acquired["reservation_id"], reservation_id);
    assert_eq!(
        fs::read(&mapping_path).expect("mapping after covered check"),
        mapping_before
    );
    let acquisition_events = |events: Vec<serde_json::Value>| {
        events
            .into_iter()
            .filter(|event| matches!(event["op"].as_str(), Some("claim" | "widen")))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        acquisition_events(read_journal(root)),
        acquisition_events(before)
    );
    fs::write(
        checkout.join("README.md"),
        "edited through enrolled reservation\n",
    )
    .expect("covered edit should write");

    let opened = run_berth_with_session(
        &checkout,
        &["check", "file:new.txt", "--json"],
        "new-enrolled-session",
    );

    assert!(opened.status.success(), "{}", json_output(&opened));
    let acquired = &json_output(&opened)["payload"]["data"]["acquisition"];
    assert_eq!(acquired["kind"], "appended");
    assert_ne!(acquired["reservation_id"], reservation_id);
    let events = read_journal(root);
    assert_eq!(
        events.iter().filter(|event| event["op"] == "claim").count(),
        3
    );
    let enrolled_claim = events
        .iter()
        .find(|event| event["reservation_id"] == reservation_id)
        .expect("enrolled claim");
    assert_eq!(
        acquired["coordination_run_id"],
        enrolled_claim["actor"]["run"]
    );
    let new_claim = events
        .iter()
        .find(|event| event["reservation_id"] == acquired["reservation_id"])
        .expect("new phase claim");
    assert_eq!(
        new_claim["scopes"],
        serde_json::json!([{"kind": "file", "path": "new.txt"}])
    );
    assert!(!events.iter().any(|event| event["op"] == "widen"));
}

#[test]
fn init_creates_the_shared_ledger_and_is_idempotent() {
    let repository = scratch_repository();

    let first_init = run_berth(repository.path(), ["init", "--json"]);
    assert_success(&first_init);
    let exclude_path = repository.path().join(EXCLUDE_PATH);
    let first_exclude = fs::read(&exclude_path).expect("exclude should read after init");
    let second_init = run_berth(repository.path(), ["init", "--json"]);

    assert!(first_init.status.success());
    assert!(second_init.status.success());
    assert!(repository.path().join(JOURNAL_PATH).is_file());
    assert!(repository.path().join(PROJECTION_PATH).is_file());
    assert!(repository.path().join(CONFIGURATION_PATH).is_file());
    let second_exclude = fs::read(&exclude_path).expect("exclude should read after repeated init");
    assert_eq!(second_exclude, first_exclude);
    assert_eq!(
        String::from_utf8(second_exclude)
            .expect("UTF-8 exclude")
            .lines()
            .filter(|line| *line == format!("/{CONFIGURATION_PATH}"))
            .count(),
        1
    );
}

#[test]
fn init_leaves_an_edited_configuration_untouched() {
    let repository = scratch_repository();
    let first_init = run_berth(repository.path(), ["init"]);
    assert!(first_init.status.success());
    let edited_configuration = "trunk = \"trunk\"\nmaximum_reservations = 1\nmaximum_ordering_edges = 0\ngate_mode = \"enforce\"\n";
    fs::write(
        repository.path().join(CONFIGURATION_PATH),
        edited_configuration,
    )
    .expect("edited configuration should write");
    let exclude_path = repository.path().join(EXCLUDE_PATH);
    fs::write(&exclude_path, "# legacy exclude\n/other-local-file")
        .expect("pre-upgrade exclude should write");

    let second_init = run_berth(repository.path(), ["init"]);

    assert!(second_init.status.success());
    assert_eq!(
        fs::read_to_string(repository.path().join(CONFIGURATION_PATH))
            .expect("configuration should read"),
        edited_configuration
    );
    assert_eq!(
        fs::read_to_string(exclude_path).expect("repaired exclude should read"),
        format!("# legacy exclude\n/other-local-file\n/{CONFIGURATION_PATH}\n")
    );
    assert_eq!(git_stdout(repository.path(), &["status", "--short"]), "");
}

#[test]
fn linked_init_excludes_configuration_in_every_worktree() {
    let repository = scratch_repository();
    let root = repository.path();
    let worktrees = tempdir().expect("worktree parent should exist");
    let checkout = add_worktree(root, worktrees.path(), "linked-init");
    let configuration = "trunk = \"main\"\n";
    for worktree in [root, checkout.as_path()] {
        let configuration_path = worktree.join(CONFIGURATION_PATH);
        fs::create_dir_all(configuration_path.parent().expect("configuration parent"))
            .expect("configuration directory should exist");
        fs::write(configuration_path, configuration).expect("existing configuration should write");
    }

    assert_success(&run_berth(&checkout, ["init", "--json"]));

    for worktree in [root, checkout.as_path()] {
        assert_eq!(git_stdout(worktree, &["status", "--short"]), "");
        assert_eq!(
            git_stdout(worktree, &["ls-files", "--others", "--exclude-standard"]),
            ""
        );
        assert_eq!(
            fs::read_to_string(worktree.join(CONFIGURATION_PATH))
                .expect("configuration should remain in place"),
            configuration
        );
    }
    assert!(
        fs::read_to_string(root.join(EXCLUDE_PATH))
            .expect("common exclude should read")
            .lines()
            .any(|line| line == format!("/{CONFIGURATION_PATH}"))
    );
}

#[test]
fn init_preserves_existing_configuration_exclude_patterns() {
    for prefix in ["/", ""] {
        let repository = scratch_repository();
        let exclude_path = repository.path().join(EXCLUDE_PATH);
        let existing =
            format!("# existing excludes\n/other-local-file\n{prefix}{CONFIGURATION_PATH}\n");
        fs::write(&exclude_path, &existing).expect("existing exclude should write");

        assert_success(&run_berth(repository.path(), ["init", "--json"]));

        assert_eq!(
            fs::read_to_string(exclude_path).expect("existing exclude should read"),
            existing
        );
        assert_eq!(git_stdout(repository.path(), &["status", "--short"]), "");
    }
}

#[test]
fn init_creates_a_missing_common_info_directory() {
    let repository = scratch_repository();
    fs::remove_dir_all(repository.path().join(".git/info"))
        .expect("initial info directory should remove");

    assert_success(&run_berth(repository.path(), ["init", "--json"]));

    assert_eq!(
        fs::read_to_string(repository.path().join(EXCLUDE_PATH)).expect("new exclude should read"),
        format!("/{CONFIGURATION_PATH}\n")
    );
    assert_eq!(git_stdout(repository.path(), &["status", "--short"]), "");
}

#[test]
fn init_recovers_after_the_common_exclude_write_fails() {
    let repository = scratch_repository();
    let info = repository.path().join(".git/info");
    fs::remove_dir_all(&info).expect("initial info directory should remove");
    fs::write(&info, "obstruction\n").expect("exclude parent obstruction should write");

    let failed = run_berth(repository.path(), ["init", "--json"]);
    assert!(
        !failed.status.success(),
        "init must report the exclude failure"
    );
    assert!(repository.path().join(CONFIGURATION_PATH).is_file());
    assert!(repository.path().join(JOURNAL_PATH).is_file());
    let configuration = fs::read(repository.path().join(CONFIGURATION_PATH))
        .expect("configuration written before exclude failure should read");
    fs::remove_file(info).expect("exclude parent obstruction should remove");

    assert_success(&run_berth(repository.path(), ["init", "--json"]));
    assert_success(&run_berth(repository.path(), ["init", "--json"]));

    assert_eq!(
        fs::read_to_string(repository.path().join(EXCLUDE_PATH)).expect("repaired exclude reads"),
        format!("/{CONFIGURATION_PATH}\n")
    );
    assert_eq!(
        fs::read(repository.path().join(CONFIGURATION_PATH)).expect("configuration reads"),
        configuration
    );
    assert_eq!(git_stdout(repository.path(), &["status", "--short"]), "");
}

#[test]
fn init_keeps_tracked_configuration_changes_visible() {
    let repository = initialized_repository();
    let configuration_path = repository.path().join(CONFIGURATION_PATH);
    OpenOptions::new()
        .append(true)
        .open(configuration_path)
        .expect("tracked configuration should open")
        .write_all(b"\n# tracked local edit\n")
        .expect("tracked configuration edit should write");

    assert_success(&run_berth(repository.path(), ["init", "--json"]));

    assert_eq!(
        git_stdout(
            repository.path(),
            &["status", "--short", "--", CONFIGURATION_PATH]
        ),
        format!("M {CONFIGURATION_PATH}")
    );
}

#[test]
fn init_from_a_subdirectory_writes_one_configuration_at_repository_root() {
    let repository = scratch_repository();
    let subdirectory = repository.path().join("crates").join("nested");
    fs::create_dir_all(&subdirectory).expect("subdirectory should exist");

    let initialized = run_berth(&subdirectory, ["init", "--json"]);

    assert!(initialized.status.success());
    assert!(repository.path().join(CONFIGURATION_PATH).is_file());
    assert!(!subdirectory.join(CONFIGURATION_PATH).exists());
    let configuration_directory = repository.path().join(".claude").join("config");
    let mut configuration_count = 0;
    for directory_entry in
        fs::read_dir(configuration_directory).expect("configuration directory should read")
    {
        let directory_entry = directory_entry.expect("configuration entry should read");
        if directory_entry.file_name() == "berth.toml" {
            configuration_count += 1;
        }
    }
    assert_eq!(configuration_count, 1);
}

#[test]
fn deleted_projection_rebuilds_byte_for_byte_from_the_journal() {
    let repository = scratch_repository();
    let first_init = run_berth(repository.path(), ["init"]);
    assert!(first_init.status.success());
    let projection_path = repository.path().join(PROJECTION_PATH);
    let first_projection = fs::read(&projection_path).expect("projection should read");
    fs::remove_file(&projection_path).expect("projection should delete");

    let rebuild = run_berth(repository.path(), ["init"]);

    assert!(rebuild.status.success());
    assert_eq!(
        fs::read(projection_path).expect("rebuilt projection should read"),
        first_projection
    );
}

#[test]
fn a_torn_projection_rebuilds_from_the_journal_on_the_next_read()
-> Result<(), Box<dyn std::error::Error>> {
    let repository = initialized_repository();
    let projection_path = repository.path().join(PROJECTION_PATH);
    let journal_path = repository.path().join(JOURNAL_PATH);
    let projection_before = fs::read(&projection_path)?;
    let journal_before = fs::read(&journal_path)?;
    fs::write(&projection_path, b"{\"schema_version\": 1, \"reserv")?;

    let board = run_berth(repository.path(), ["board", "--json"]);

    assert!(
        board.status.success(),
        "board should rebuild a torn projection: {}",
        String::from_utf8_lossy(&board.stderr)
    );
    assert_eq!(fs::read(projection_path)?, projection_before);
    assert_eq!(fs::read(journal_path)?, journal_before);
    Ok(())
}

#[test]
fn projection_size_does_not_grow_with_journal_event_count() -> Result<(), Box<dyn std::error::Error>>
{
    let repository = PROJECTION_HISTORY.instantiate();
    let reservation_id = fs::read_to_string(repository.path().join(PROJECTION_HISTORY_STATE))?;

    let renewed = run_berth_with_session(
        repository.path(),
        &["renew", &reservation_id, "--json"],
        "projection-size",
    );
    assert!(renewed.status.success());
    let short_journal_events = read_journal(repository.path());
    let short_projection_size = projection_size_with_replay_metadata_normalized(&fs::read(
        repository.path().join(PROJECTION_PATH),
    )?)?;

    for _ in 0..PROJECTION_SIZE_ADDITIONAL_RENEWALS {
        let renewed = run_berth_with_session(
            repository.path(),
            &["renew", &reservation_id, "--json"],
            "projection-size",
        );
        assert!(renewed.status.success());
    }
    let long_journal_events = read_journal(repository.path());
    let long_projection_size = projection_size_with_replay_metadata_normalized(&fs::read(
        repository.path().join(PROJECTION_PATH),
    )?)?;

    assert!(long_journal_events.len() > short_journal_events.len());
    assert_eq!(
        short_journal_events
            .iter()
            .filter(|event| event["op"] == "claim")
            .count(),
        1
    );
    assert_eq!(
        long_journal_events
            .iter()
            .filter(|event| event["op"] == "claim")
            .count(),
        1
    );
    assert!(
        short_journal_events
            .iter()
            .all(|event| event["op"] != "release")
    );
    assert!(
        long_journal_events
            .iter()
            .all(|event| event["op"] != "release")
    );
    assert_eq!(short_projection_size, long_projection_size);
    Ok(())
}

#[test]
fn a_projection_with_a_different_schema_version_rebuilds_without_changing_the_journal()
-> Result<(), Box<dyn std::error::Error>> {
    let repository = initialized_repository();
    let reservation_id = claim(
        repository.path(),
        "file:old-projection.rs",
        MAIN_COORDINATION_RUN_ID,
        "old-projection",
    );
    let observed = run_berth(repository.path(), ["board", "--json"]);
    assert!(observed.status.success());
    let projection_path = repository.path().join(PROJECTION_PATH);
    let journal_path = repository.path().join(JOURNAL_PATH);
    let journal_before = fs::read(&journal_path)?;
    let events_before = read_journal(repository.path());
    assert!(
        events_before
            .iter()
            .any(|event| { event["op"] == "claim" && event["reservation_id"] == reservation_id })
    );
    let mut previous_projection: serde_json::Value =
        serde_json::from_slice(&fs::read(&projection_path)?)?;
    assert_eq!(previous_projection["schema_version"], 3);
    previous_projection["schema_version"] = serde_json::json!(MISMATCHED_PROJECTION_SCHEMA_VERSION);
    previous_projection["events"] = serde_json::Value::Array(events_before.clone());
    let mut serialized_previous_projection = serde_json::to_vec_pretty(&previous_projection)?;
    serialized_previous_projection.push(b'\n');
    fs::write(&projection_path, serialized_previous_projection)?;

    let rebuilt = run_berth_with_session(
        repository.path(),
        &["renew", UNKNOWN_RESERVATION_ID, "--json"],
        "old-projection",
    );

    assert_eq!(rebuilt.status.code(), Some(5));
    let rebuilt_projection: serde_json::Value =
        serde_json::from_slice(&fs::read(projection_path)?)?;
    assert_eq!(rebuilt_projection["schema_version"], 3);
    assert!(rebuilt_projection.get("events").is_none());
    assert_eq!(
        rebuilt_projection
            .as_object()
            .ok_or("projection should be an object")?
            .len(),
        5
    );
    assert_eq!(fs::read(journal_path)?, journal_before);
    assert_eq!(read_journal(repository.path()), events_before);
    Ok(())
}

#[test]
fn unsupported_projection_schema_rebuilds_without_changing_the_journal()
-> Result<(), Box<dyn std::error::Error>> {
    let repository = initialized_repository();
    let projection_path = repository.path().join(PROJECTION_PATH);
    let journal_path = repository.path().join(JOURNAL_PATH);
    let projection_before = fs::read(&projection_path)?;
    let journal_before = fs::read(&journal_path)?;
    let mut unsupported_projection: serde_json::Value = serde_json::from_slice(&projection_before)?;
    let current_schema_version = unsupported_projection["schema_version"]
        .as_u64()
        .ok_or("projection schema version should be an unsigned integer")?;
    unsupported_projection["schema_version"] = serde_json::json!(current_schema_version + 1);
    let mut serialized_unsupported_projection = serde_json::to_vec_pretty(&unsupported_projection)?;
    serialized_unsupported_projection.push(b'\n');
    fs::write(&projection_path, serialized_unsupported_projection)?;

    let rebuilt = run_berth_with_session(
        repository.path(),
        &["renew", UNKNOWN_RESERVATION_ID, "--json"],
        "unsupported-projection",
    );

    assert_eq!(rebuilt.status.code(), Some(5));
    assert_eq!(fs::read(projection_path)?, projection_before);
    assert_eq!(fs::read(journal_path)?, journal_before);
    Ok(())
}

#[test]
fn explicit_projection_repair_changes_neither_journal_nor_configuration() {
    let repository = scratch_repository();
    assert!(run_berth(repository.path(), ["init"]).status.success());
    let journal_path = repository.path().join(JOURNAL_PATH);
    OpenOptions::new()
        .append(true)
        .open(&journal_path)
        .expect("journal should open for incomplete tail write")
        .write_all(b"{\"op\":")
        .expect("incomplete journal tail should write");
    let journal_before = fs::read(&journal_path).expect("journal should read before repair");
    fs::remove_file(repository.path().join(PROJECTION_PATH)).expect("projection should delete");
    fs::remove_file(repository.path().join(CONFIGURATION_PATH))
        .expect("configuration should delete");

    let repaired = run_berth(repository.path(), ["init", "--repair-projection", "--json"]);
    let output: serde_json::Value =
        serde_json::from_slice(&repaired.stdout).expect("repair should render JSON");

    assert!(repaired.status.success());
    assert_eq!(output["status"], "projection_repaired");
    assert_eq!(output["payload"]["kind"], "projection_repair");
    assert_eq!(
        output["payload"]["data"]["projection"],
        "reservations_json_rebuilt"
    );
    assert_eq!(output["payload"]["data"]["journal"], "unchanged");
    assert_eq!(
        fs::read(journal_path).expect("journal should read after repair"),
        journal_before
    );
    assert!(!repository.path().join(CONFIGURATION_PATH).exists());
}

#[test]
fn init_repairs_only_a_truncated_final_journal_record() {
    let repository = scratch_repository();
    let initialized = run_berth(repository.path(), ["init"]);
    assert!(initialized.status.success());
    let journal_path = repository.path().join(JOURNAL_PATH);
    OpenOptions::new()
        .append(true)
        .open(&journal_path)
        .expect("journal should open for tail write")
        .write_all(b"{\"op\":")
        .expect("tail should write");

    let repaired = run_berth(repository.path(), ["init"]);

    assert!(repaired.status.success());
    assert_eq!(fs::read(journal_path).expect("journal should read"), b"");
}

#[test]
fn init_rejects_a_corrupt_middle_journal_record() {
    let repository = scratch_repository();
    let initialized = run_berth(repository.path(), ["init"]);
    assert!(initialized.status.success());
    fs::write(
        repository.path().join(JOURNAL_PATH),
        b"{}\n{\"not\":\"a journal event\"}\n",
    )
    .expect("corrupt journal should write");

    let failed_init = run_berth(repository.path(), ["init", "--json"]);
    let output: serde_json::Value = serde_json::from_slice(&failed_init.stdout)
        .expect("failed init should still render its envelope");

    assert_eq!(failed_init.status.code(), Some(4));
    assert_eq!(output["status"], "ledger_unreadable");
    assert_eq!(output["exit_code"], 4);
    assert_eq!(output["payload"]["kind"], "no_facts");
    assert!(output["payload"].get("ledger").is_none());
    assert!(output["payload"].get("configuration").is_none());
}

#[test]
fn init_agrees_across_process_status_json_and_text() {
    let repository = scratch_repository();

    let json_init = run_berth(repository.path(), ["init", "--json"]);
    let text_init = run_berth(repository.path(), ["init"]);
    let json: serde_json::Value =
        serde_json::from_slice(&json_init.stdout).expect("json init should render an envelope");

    assert_eq!(json_init.status.code(), Some(0));
    assert_eq!(json["status"], "initialized");
    assert_eq!(json["exit_code"], 0);
    assert_eq!(
        String::from_utf8(text_init.stdout).expect("text output should be UTF-8"),
        INITIALIZED_MESSAGE
    );
    assert!(text_init.status.success());
}

#[test]
fn recorded_linked_worktree_resolve_incident_uses_the_invoking_actor() {
    let repository = initialized_repository();
    write_identity_markers(
        &repository.path().join(".git"),
        MAIN_WORKTREE_ID,
        MAIN_COORDINATION_RUN_ID,
    );
    let worktrees = tempdir().expect("worktree parent should exist");
    let linked_root = add_worktree(repository.path(), worktrees.path(), "cargo-tile-favorites");
    let linked_administrative_directory = worktree_administrative_directory(&linked_root);
    write_identity_markers(
        &linked_administrative_directory,
        RECORDED_INCIDENT_WORKTREE_ID,
        RECORDED_INCIDENT_COORDINATION_RUN_ID,
    );
    fs::create_dir_all(repository.path().join("shared")).expect("holder directory should exist");
    fs::write(
        repository.path().join("shared/entered.txt"),
        "holder work\n",
    )
    .expect("holder merge surface should exist");
    let holder_id = claim(
        repository.path(),
        "tree:shared",
        MAIN_COORDINATION_RUN_ID,
        "main-holder-session",
    );
    let subject_id = claim(
        &linked_root,
        "file:owned.txt",
        RECORDED_INCIDENT_COORDINATION_RUN_ID,
        "favorites-phase-1",
    );
    fs::create_dir_all(linked_root.join("shared")).expect("shared directory should exist");
    fs::write(linked_root.join("shared/entered.txt"), "incursion\n")
        .expect("incursion path should write");

    let incursion = run_berth_with_session(
        &linked_root,
        &["drift", "--full", "--reservation", &subject_id, "--json"],
        "favorites-phase-1",
    );
    assert_eq!(incursion.status.code(), Some(1));
    let incursion_event = read_journal(repository.path())
        .into_iter()
        .find(|event| event["op"] == "incursion")
        .expect("drift should append an incursion");
    assert_eq!(
        incursion_event["actor"]["worktree"],
        RECORDED_INCIDENT_WORKTREE_ID
    );
    assert_eq!(
        incursion_event["actor"]["run"],
        RECORDED_INCIDENT_COORDINATION_RUN_ID
    );
    assert_eq!(
        incursion_event["blocked_paths"][0]["holders"],
        serde_json::json!([holder_id])
    );
    let incident_id = incursion_event["incident_id"]
        .as_str()
        .expect("incursion should carry an incident id")
        .to_owned();

    let resolved = run_berth_with_session(
        &linked_root,
        &[
            "resolve",
            &subject_id,
            "--incursion",
            &incident_id,
            "--json",
        ],
        "favorites-phase-1",
    );
    assert!(
        resolved.status.success(),
        "resolve failed: {}",
        String::from_utf8_lossy(&resolved.stdout)
    );
    let resolution_event = read_journal(repository.path())
        .into_iter()
        .find(|event| event["op"] == "resolve_incursion")
        .expect("resolve should append its decision");
    assert_eq!(
        resolution_event["actor"]["worktree"],
        RECORDED_INCIDENT_WORKTREE_ID
    );
    assert_eq!(
        resolution_event["actor"]["run"],
        RECORDED_INCIDENT_COORDINATION_RUN_ID
    );
    assert_recorded_identity_inputs(
        &resolution_event,
        &linked_root,
        &serde_json::json!({"status": "utf8", "value": "favorites-phase-1"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
    );
}

#[test]
fn main_checkout_claim_records_the_invoking_actor_with_unset_environment() {
    let repository = initialized_repository();
    write_identity_markers(
        &repository.path().join(".git"),
        MAIN_WORKTREE_ID,
        MAIN_COORDINATION_RUN_ID,
    );

    let claimed = run_berth(
        repository.path(),
        [
            "claim",
            "file:main-owned.rs",
            "--run",
            MAIN_COORDINATION_RUN_ID,
            "--why",
            "main identity fixture",
            "--json",
        ],
    );
    assert!(claimed.status.success());
    let claim_event = last_journal_operation(repository.path(), "claim");

    assert_journalled_actor(&claim_event, MAIN_WORKTREE_ID, MAIN_COORDINATION_RUN_ID);
    assert_recorded_identity_inputs(
        &claim_event,
        repository.path(),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
    );
}

/// A session taken from `CLAUDE_CODE_SESSION_ID` is explained by the record's own inputs.
#[test]
fn claude_code_session_claim_records_the_claude_code_session_input() {
    let repository = initialized_repository();
    write_identity_markers(
        &repository.path().join(".git"),
        MAIN_WORKTREE_ID,
        MAIN_COORDINATION_RUN_ID,
    );

    let claimed = run_berth_with_claude_code_session(
        repository.path(),
        &[
            "claim",
            "file:claude-code-owned.rs",
            "--run",
            MAIN_COORDINATION_RUN_ID,
            "--why",
            "Claude Code session identity fixture",
            "--json",
        ],
        "claude-code-session",
    );
    assert!(
        claimed.status.success(),
        "claim failed: {}",
        String::from_utf8_lossy(&claimed.stdout)
    );
    let claim_event = last_journal_operation(repository.path(), "claim");

    assert_journalled_actor(&claim_event, MAIN_WORKTREE_ID, MAIN_COORDINATION_RUN_ID);
    assert_recorded_identity_inputs(
        &claim_event,
        repository.path(),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "utf8", "value": "claude-code-session"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
    );
}

#[test]
fn oversized_session_identity_input_still_appends_the_claim() {
    let repository = initialized_repository();
    let oversized_session_id = "s".repeat(OVERSIZED_IDENTITY_INPUT_BYTES);

    let claimed = run_berth_with_session(
        repository.path(),
        &[
            "claim",
            "file:oversized-session.rs",
            "--run",
            MAIN_COORDINATION_RUN_ID,
            "--why",
            "oversized identity input fixture",
            "--json",
        ],
        &oversized_session_id,
    );

    assert!(
        claimed.status.success(),
        "claim failed: {}",
        String::from_utf8_lossy(&claimed.stdout)
    );
    let claim_event = last_journal_operation(repository.path(), "claim");
    assert_eq!(claim_event["actor"]["run"], MAIN_COORDINATION_RUN_ID);
    assert_eq!(
        claim_event["identity_inputs"]["cargo_berth_session_id"],
        serde_json::json!({
            "status": "too_long",
            "observed_bytes": OVERSIZED_IDENTITY_INPUT_BYTES,
        })
    );
}

#[test]
fn relative_git_environment_does_not_replace_invocation_filesystem_identity() {
    let repository = initialized_repository();
    write_identity_markers(
        &repository.path().join(".git"),
        MAIN_WORKTREE_ID,
        MAIN_COORDINATION_RUN_ID,
    );
    let claimed = run_berth_with_git_environment(
        repository.path(),
        &[
            "claim",
            "file:relative-environment.rs",
            "--run",
            MAIN_COORDINATION_RUN_ID,
            "--why",
            "relative Git environment fixture",
            "--json",
        ],
        ".git",
        ".git",
    );
    assert!(
        claimed.status.success(),
        "claim failed: {}",
        String::from_utf8_lossy(&claimed.stdout)
    );
    let claim_event = last_journal_operation(repository.path(), "claim");

    assert_journalled_actor(&claim_event, MAIN_WORKTREE_ID, MAIN_COORDINATION_RUN_ID);
    assert_recorded_identity_inputs(
        &claim_event,
        repository.path(),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "utf8", "value": ".git"}),
        &serde_json::json!({"status": "utf8", "value": ".git"}),
    );
}

#[test]
fn separate_git_directory_claim_records_the_invoking_actor() {
    let fixture = separate_git_directory_repository();
    let worktree_root = fixture.temporary_directory.path().join("worktree");
    write_identity_markers(
        &fixture.administrative_directory,
        MAIN_WORKTREE_ID,
        MAIN_COORDINATION_RUN_ID,
    );

    let claimed = claim(
        &worktree_root,
        "file:separate-git-dir.rs",
        MAIN_COORDINATION_RUN_ID,
        "separate-git-directory",
    );
    let claim_event = read_journal_file(&fixture.journal_path)
        .into_iter()
        .find(|event| event["op"] == "claim" && event["reservation_id"] == claimed)
        .expect("claim should append to the separate Git directory");

    assert_journalled_actor(&claim_event, MAIN_WORKTREE_ID, MAIN_COORDINATION_RUN_ID);
    assert_recorded_identity_inputs(
        &claim_event,
        &worktree_root,
        &serde_json::json!({"status": "utf8", "value": "separate-git-directory"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
    );
}

#[test]
fn submodule_claim_records_the_submodule_actor() {
    let parent = initialized_repository();
    let source = scratch_repository();
    let submodule_root = parent.path().join("component");
    git(
        parent.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            source.path().to_str().expect("source path should be UTF-8"),
            "component",
        ],
    );
    git(
        parent.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "add component submodule",
        ],
    );
    assert!(
        run_berth(&submodule_root, ["init", "--json"])
            .status
            .success()
    );
    let administrative_directory = worktree_administrative_directory(&submodule_root);
    write_identity_markers(
        &administrative_directory,
        RECORDED_INCIDENT_WORKTREE_ID,
        RECORDED_INCIDENT_COORDINATION_RUN_ID,
    );

    let claimed = claim(
        &submodule_root,
        "file:submodule-owned.rs",
        RECORDED_INCIDENT_COORDINATION_RUN_ID,
        "submodule-session",
    );
    let journal_path = administrative_directory
        .join("cargo-berth")
        .join("journal.ndjson");
    let claim_event = read_journal_file(&journal_path)
        .into_iter()
        .find(|event| event["op"] == "claim" && event["reservation_id"] == claimed)
        .expect("submodule claim should append to its administrative directory");

    assert_journalled_actor(
        &claim_event,
        RECORDED_INCIDENT_WORKTREE_ID,
        RECORDED_INCIDENT_COORDINATION_RUN_ID,
    );
    assert_recorded_identity_inputs(
        &claim_event,
        &submodule_root,
        &serde_json::json!({"status": "utf8", "value": "submodule-session"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
    );
}

#[test]
fn integrated_as_replacement_uses_invoking_worktree_actor() {
    let repository = initialized_repository();
    write_identity_markers(
        &repository.path().join(".git"),
        MAIN_WORKTREE_ID,
        MAIN_COORDINATION_RUN_ID,
    );
    let worktrees = tempdir().expect("worktree parent should exist");
    let linked_root = add_worktree(repository.path(), worktrees.path(), "replacement-operator");
    write_identity_markers(
        &worktree_administrative_directory(&linked_root),
        RECORDED_INCIDENT_WORKTREE_ID,
        RECORDED_INCIDENT_COORDINATION_RUN_ID,
    );
    assert_linked_replacement_operator(&linked_root, repository.path());
    let reservation_id = release_rewritten_reservation(repository.path());

    git(repository.path(), &["switch", "--quiet", "main"]);
    // A trunk commit carrying the work settles the reservation during reconciliation, before an
    // `--integrated-as` resolution could run, so the replacement is the operator's own record.
    commit_integration_evidence(
        repository.path(),
        "rewritten.rs",
        "original result\n",
        "squashed integration",
    );
    let settled = run_berth_with_session(
        repository.path(),
        &["release", &reservation_id, "--json"],
        "rewritten-holder",
    );
    assert_eq!(json_output(&settled)["status"], "integrated");
    invalidate_release_disposition(repository.path(), &reservation_id);
    let replacement_evidence = commit_integration_evidence(
        repository.path(),
        "rewritten.rs",
        "original result\n",
        "replacement integration evidence",
    );
    let replacement_event = resolve_integrated_as_from_linked_worktree(
        &linked_root,
        repository.path(),
        &reservation_id,
        &replacement_evidence,
        "replace_release_disposition",
    );
    assert_journalled_actor(
        &replacement_event,
        RECORDED_INCIDENT_WORKTREE_ID,
        RECORDED_INCIDENT_COORDINATION_RUN_ID,
    );
    assert_recorded_identity_inputs(
        &replacement_event,
        &linked_root,
        &serde_json::json!({"status": "utf8", "value": "replacement-operator"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
        &serde_json::json!({"status": "unset"}),
    );
}

fn assert_linked_replacement_operator(linked_root: &Path, repository_root: &Path) {
    let reservation_id = claim(
        linked_root,
        "file:operator-owned.rs",
        RECORDED_INCIDENT_COORDINATION_RUN_ID,
        "replacement-operator",
    );
    let operator_claim = read_journal(repository_root)
        .into_iter()
        .find(|event| event["op"] == "claim" && event["reservation_id"] == reservation_id)
        .expect("operator claim should append");
    assert_journalled_actor(
        &operator_claim,
        RECORDED_INCIDENT_WORKTREE_ID,
        RECORDED_INCIDENT_COORDINATION_RUN_ID,
    );
}

fn release_rewritten_reservation(repository_root: &Path) -> String {
    git(repository_root, &["switch", "--quiet", "-c", "rewritten"]);
    fs::write(repository_root.join("rewritten.rs"), "original result\n")
        .expect("rewritten source should write");
    git(repository_root, &["add", "rewritten.rs"]);
    git(
        repository_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "rewritten source",
        ],
    );
    let reservation_id = claim(
        repository_root,
        "file:rewritten.rs",
        MAIN_COORDINATION_RUN_ID,
        "rewritten-holder",
    );
    let checkpoint = run_berth_with_session(
        repository_root,
        &["release", &reservation_id, "--json"],
        "rewritten-holder",
    );
    assert_reservation_open(&checkpoint);
    assert_journalled_actor(
        &last_journal_operation(repository_root, "checkpoint"),
        MAIN_WORKTREE_ID,
        MAIN_COORDINATION_RUN_ID,
    );
    reservation_id
}

fn commit_integration_evidence(
    repository_root: &Path,
    file_name: &str,
    contents: &str,
    message: &str,
) -> String {
    fs::write(repository_root.join(file_name), contents)
        .expect("integration evidence should write");
    git(repository_root, &["add", file_name]);
    git(
        repository_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            message,
        ],
    );
    git_stdout(repository_root, &["rev-parse", "HEAD"])
}

fn resolve_integrated_as_from_linked_worktree(
    linked_root: &Path,
    repository_root: &Path,
    reservation_id: &str,
    evidence_commit: &str,
    expected_operation: &str,
) -> serde_json::Value {
    let resolution = run_berth_with_session(
        linked_root,
        &[
            "resolve",
            reservation_id,
            "--integrated-as",
            evidence_commit,
            "--json",
        ],
        "replacement-operator",
    );
    assert!(
        resolution.status.success(),
        "integrated-as resolution failed: {}",
        String::from_utf8_lossy(&resolution.stdout)
    );
    last_journal_operation(repository_root, expected_operation)
}

fn invalidate_release_disposition(repository_root: &Path, reservation_id: &str) {
    git(
        repository_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "reset",
            "--hard",
            "--quiet",
            "HEAD^",
        ],
    );
    let revalidated = run_berth_with_session(
        repository_root,
        &["release", reservation_id, "--json"],
        "rewritten-holder",
    );
    assert_eq!(revalidated.status.code(), Some(2));
    assert_eq!(json_output(&revalidated)["exit_code"], 2);
    assert_eq!(json_output(&revalidated)["status"], "trunk_rewritten");
}

#[test]
fn bare_repository_retains_repository_not_found_rejection() {
    let bare_repository = tempdir().expect("bare repository should exist");
    git(bare_repository.path(), &["init", "--bare", "--quiet"]);

    let rejected = berth_command(BERTH_EXECUTABLE)
        .args([
            "claim",
            "file:bare.rs",
            "--run",
            MAIN_COORDINATION_RUN_ID,
            "--why",
            "bare repository rejection fixture",
            "--json",
        ])
        .current_dir(bare_repository.path())
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env_remove(GIT_DIRECTORY_ENVIRONMENT)
        .env_remove(GIT_COMMON_DIRECTORY_ENVIRONMENT)
        .env(
            GIT_CEILING_ENVIRONMENT,
            bare_repository
                .path()
                .parent()
                .expect("temporary directory should have a parent"),
        )
        .output()
        .expect("cargo-berth should run");
    let envelope = json_output(&rejected);

    assert_eq!(rejected.status.code(), Some(4));
    assert_eq!(envelope["status"], "ledger_unreadable");
    assert!(
        envelope["message"]
            .as_str()
            .is_some_and(|message| message.contains("no containing git worktree"))
    );
}

fn initialized_repository() -> TempDir {
    let repository = scratch_repository();
    assert!(
        run_berth(repository.path(), ["init", "--json"])
            .status
            .success()
    );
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
    repository
}

struct SeparateGitDirectoryRepository {
    temporary_directory:      TempDir,
    administrative_directory: PathBuf,
    journal_path:             PathBuf,
}

fn separate_git_directory_repository() -> SeparateGitDirectoryRepository {
    let temporary_directory = tempdir().expect("temporary repository parent should exist");
    let worktree_root = temporary_directory.path().join("worktree");
    let administrative_directory = temporary_directory.path().join("administrative.git");
    git(
        temporary_directory.path(),
        &[
            "init",
            "--quiet",
            "--initial-branch",
            "main",
            "--separate-git-dir",
            administrative_directory
                .to_str()
                .expect("administrative path should be UTF-8"),
            worktree_root
                .to_str()
                .expect("worktree path should be UTF-8"),
        ],
    );
    git(
        &worktree_root,
        &["config", "user.email", "test@example.invalid"],
    );
    git(&worktree_root, &["config", "user.name", "Berth Test"]);
    fs::write(worktree_root.join("README.md"), "separate git directory\n")
        .expect("base file should write");
    git(&worktree_root, &["add", "README.md"]);
    git(&worktree_root, &["commit", "--quiet", "-m", "initial"]);
    assert!(
        run_berth(&worktree_root, ["init", "--json"])
            .status
            .success()
    );
    git(&worktree_root, &["add", "--force", CONFIGURATION_PATH]);
    git(
        &worktree_root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "configure berth",
        ],
    );
    let journal_path = administrative_directory
        .join("cargo-berth")
        .join("journal.ndjson");
    SeparateGitDirectoryRepository {
        temporary_directory,
        administrative_directory,
        journal_path,
    }
}

fn scratch_repository() -> TempDir { ledger_templates::SCRATCH_REPOSITORY.instantiate() }

fn add_worktree(repository_root: &Path, parent: &Path, branch: &str) -> PathBuf {
    let root = parent.join(branch);
    GIT.add_worktree_without_hooks(repository_root, &root, branch, "main");
    // `git worktree add` registers the resolved path, and `WorktreeEnrollmentFailure` reports
    // whatever git registered, so a failure row names the resolved form. On macOS the tempdir
    // parent is reached through a symlink -- `/tmp` resolves to `/private/tmp` -- and the
    // unresolved `parent.join(branch)` never equals the row `assert_enrollment_failure` looks
    // for. Resolve it here, while the directory still exists:
    // `init_reports_unavailable_worktrees_and_enrolls_locked_worktrees` removes the checkout
    // before it asserts, and nothing could resolve the path afterwards.
    fs::canonicalize(&root).expect("new worktree should canonicalize")
}

fn worktree_administrative_directory(worktree_root: &Path) -> PathBuf {
    let git_file = fs::read_to_string(worktree_root.join(".git"))
        .expect("linked worktree git file should read");
    let locator = PathBuf::from(
        git_file
            .trim()
            .strip_prefix("gitdir: ")
            .expect("linked worktree should name its administrative directory"),
    );
    if locator.is_absolute() {
        locator
    } else {
        worktree_root.join(locator)
    }
}

fn write_identity_markers(
    administrative_directory: &Path,
    worktree_id: &str,
    coordination_run_id: &str,
) {
    let files =
        fixtures::checkout_files(administrative_directory).expect("find the checkout files");
    files
        .write_id(worktree_id)
        .expect("write the checkout identity");
    fs::write(
        files.marker().expect("find the marker"),
        format!("{coordination_run_id}\n"),
    )
    .expect("coordination run marker should write");
}

fn projection_size_with_replay_metadata_normalized(
    serialized_projection: &[u8],
) -> Result<usize, Box<dyn std::error::Error>> {
    let mut projection: serde_json::Value = serde_json::from_slice(serialized_projection)?;
    assert!(projection.get("events").is_none());
    let projection_fields = projection
        .as_object_mut()
        .ok_or("projection should be an object")?;
    for field in PROJECTION_REPLAY_METADATA_FIELDS {
        let field_value = projection_fields
            .get_mut(field)
            .ok_or("projection should contain all replay metadata fields")?;
        *field_value = serde_json::Value::from(0);
    }
    Ok(serde_json::to_vec(&projection)?.len())
}

fn last_journal_operation(repository_root: &Path, operation: &str) -> serde_json::Value {
    read_journal(repository_root)
        .into_iter()
        .rfind(|event| event["op"] == operation)
        .expect("journal operation should exist")
}

fn assert_journalled_actor(
    event: &serde_json::Value,
    expected_worktree_id: &str,
    expected_coordination_run_id: &str,
) {
    assert_eq!(event["actor"]["worktree"], expected_worktree_id);
    assert_eq!(event["actor"]["run"], expected_coordination_run_id);
}

fn assert_recorded_identity_inputs(
    event: &serde_json::Value,
    invocation_directory: &Path,
    cargo_berth_session_id: &serde_json::Value,
    claude_code_session_id: &serde_json::Value,
    cargo_berth_run: &serde_json::Value,
    git_dir: &serde_json::Value,
    git_common_dir: &serde_json::Value,
) {
    let invocation_directory = fs::canonicalize(invocation_directory)
        .expect("invocation directory should canonicalize")
        .to_str()
        .expect("invocation directory should be UTF-8")
        .to_owned();
    assert_eq!(event["identity_inputs"]["status"], "recorded");
    assert_eq!(
        event["identity_inputs"]["invocation_directory"],
        serde_json::json!({"status": "utf8", "path": invocation_directory})
    );
    assert_eq!(
        &event["identity_inputs"]["cargo_berth_session_id"],
        cargo_berth_session_id
    );
    assert_eq!(
        &event["identity_inputs"]["claude_code_session_id"],
        claude_code_session_id
    );
    assert_eq!(
        &event["identity_inputs"]["cargo_berth_run"],
        cargo_berth_run
    );
    assert_eq!(&event["identity_inputs"]["git_dir"], git_dir);
    assert_eq!(&event["identity_inputs"]["git_common_dir"], git_common_dir);
}

fn json_output(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).expect("command should render JSON")
}

fn git(repository_root: &Path, arguments: &[&str]) { GIT.run(repository_root, arguments); }

fn git_stdout(repository_root: &Path, arguments: &[&str]) -> String {
    GIT.stdout(repository_root, arguments)
}

fn run_berth<const ARGUMENT_COUNT: usize>(
    repository_root: &Path,
    arguments: [&str; ARGUMENT_COUNT],
) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(SLOW_CALL_LIMIT_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env_remove(GIT_DIRECTORY_ENVIRONMENT)
        .env_remove(GIT_COMMON_DIRECTORY_ENVIRONMENT)
        .output()
        .expect("cargo-berth should run")
}

/// Run under only `CLAUDE_CODE_SESSION_ID`, as a Claude Code session's own command does.
fn run_berth_with_claude_code_session(
    repository_root: &Path,
    arguments: &[&str],
    session_id: &str,
) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(CLAUDE_CODE_SESSION_ENVIRONMENT, session_id)
        .env_remove(GIT_DIRECTORY_ENVIRONMENT)
        .env_remove(GIT_COMMON_DIRECTORY_ENVIRONMENT)
        .output()
        .expect("cargo-berth should run")
}

fn run_berth_with_git_environment(
    repository_root: &Path,
    arguments: &[&str],
    git_directory: &str,
    git_common_directory: &str,
) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(GIT_DIRECTORY_ENVIRONMENT, git_directory)
        .env(GIT_COMMON_DIRECTORY_ENVIRONMENT, git_common_directory)
        .output()
        .expect("cargo-berth should run")
}

fn enrollment_report(root: &Path) -> serde_json::Value {
    let initialized = run_berth(root, ["init", "--json"]);
    let envelope = json_output(&initialized);
    assert!(initialized.status.success(), "{envelope}");
    assert_eq!(envelope["payload"]["kind"], "init");
    envelope["payload"]["data"]["enrollment"].clone()
}

fn enrollment_board(root: &Path) -> serde_json::Value {
    let board = run_berth(root, ["board", "--json"]);
    let envelope = json_output(&board);
    assert!(board.status.success(), "{envelope}");
    envelope["payload"]["data"].clone()
}

fn enrollment_claims(root: &Path) -> Vec<serde_json::Value> {
    read_journal(root)
        .into_iter()
        .filter(|event| event["op"] == "claim" && event["source"]["kind"] == "enrolled")
        .collect()
}

fn enrolled_reservation(report: &serde_json::Value, root: &Path) -> String {
    let canonical_root = fs::canonicalize(root).expect("checkout should canonicalize");
    let row = report["enrolled"]
        .as_array()
        .expect("enrolled rows")
        .iter()
        .find(|row| row["worktree_root"] == canonical_root.to_str().expect("UTF-8 root"))
        .expect("checkout should have an enrolled reservation");
    assert!(
        row["branch"]
            .as_str()
            .is_some_and(|branch| !branch.is_empty())
    );
    row["reservation_id"]
        .as_str()
        .expect("reservation id")
        .to_owned()
}

fn assert_enrollment_failure(report: &serde_json::Value, root: &Path, reason: &str) {
    let failures = report["failures"].as_array().expect("failure rows");
    let failure = failures
        .iter()
        .find(|failure| failure["worktree_root"] == root.to_str().expect("UTF-8 root"))
        .expect("checkout should have a reported failure");
    assert_eq!(failure["reason"], reason);
    assert!(
        failure["diagnostic"]
            .as_str()
            .is_some_and(|diagnostic| !diagnostic.is_empty())
    );
}

fn run_printed_enrollment_sequence(root: &Path, printed: &str) {
    let arguments = printed
        .strip_prefix("cargo berth ")
        .or_else(|| printed.strip_prefix("cargo-berth "))
        .expect("command should invoke berth");
    let output = Command::new("sh")
        .args([
            "-c",
            &format!("exec \"$BERTH_ENROLLMENT_TEST_EXECUTABLE\" {arguments}"),
        ])
        .env("BERTH_ENROLLMENT_TEST_EXECUTABLE", BERTH_EXECUTABLE)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env_remove(CLAUDE_CODE_SESSION_ENVIRONMENT)
        .env_remove(GIT_DIRECTORY_ENVIRONMENT)
        .env_remove(GIT_COMMON_DIRECTORY_ENVIRONMENT)
        .current_dir(root)
        .output()
        .expect("printed sequence should execute");
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn sequence_reported_enrollment_overlap(root: &Path, overlap: &serde_json::Value) {
    assert_eq!(
        overlap["shared_scopes"],
        serde_json::json!([{"kind": "file", "path": "README.md"}])
    );
    let commands = overlap["sequence_commands"]
        .as_array()
        .expect("sequence commands");
    assert_eq!(commands.len(), 2);
    for (index, command) in commands.iter().enumerate() {
        let command = command.as_str().expect("rendered sequence command");
        let first_id = overlap["first_reservation_id"]
            .as_str()
            .expect("first endpoint");
        let second_id = overlap["second_reservation_id"]
            .as_str()
            .expect("second endpoint");
        let (before, after) = if index == 0 {
            (first_id, second_id)
        } else {
            (second_id, first_id)
        };
        assert!(
            command.contains(&format!("sequence {before} {after} --why ")),
            "{command}"
        );
    }
    run_printed_enrollment_sequence(root, commands[0].as_str().expect("printed command"));
}

/// Leave a real outstanding checkpoint with a packed retention reference.
fn checkpoint_with_packed_retention() -> (IntegrationRepository, String) {
    ledger_templates::packed_retention_fixture(ledger_templates::PACKED_CHECKPOINT)
}

/// Keep a released predecessor's packed reference until its last successor ends.
fn successor_with_packed_predecessor() -> (IntegrationRepository, String) {
    ledger_templates::packed_retention_fixture(ledger_templates::PACKED_PREDECESSOR)
}

fn pending_retention_bypass(repo: &IntegrationRepository) -> PathBuf {
    let marker = repo
        .root()
        .join(format!(".git/{PENDING_PREFIX}retention-lock.json"));
    fs::write(&marker, r#"{"cause":{"kind":"environment_override","bypassed_merge":"retention-lock-test"},"occurrence_time":{"status":"unavailable"}}"#).expect("pending bypass writes");
    marker
}

fn assert_deferred_retention(output: &Output) {
    assert_success(output);
    let envelope = json(output);
    let message = envelope["message"].as_str().expect("message");
    assert_eq!(
        message
            .matches("Retention-ref maintenance deferred:")
            .count(),
        1,
        "{envelope}"
    );
    assert!(message.contains("(written: "), "{message}");
    assert_no_lock_holder(message);
}

/// Check the holder answer for a lock file that no process holds.
fn assert_no_lock_holder(message: &str) {
    #[cfg(target_os = "macos")]
    assert!(message.contains("no process holds it"), "{message}");
    // Linux hides the descriptors of a same-user process that is not dumpable, and other
    // systems have no holder scan, so absence can be unprovable there.
    #[cfg(not(target_os = "macos"))]
    assert!(
        message.contains("no process holds it") || message.contains("process holders unavailable"),
        "{message}"
    );
}

#[test]
fn board_defers_a_locked_retention_deletion_after_append_and_retries_only_the_maintenance() {
    let (repo, id) = checkpoint_with_packed_retention();
    let tip = repo.git_stdout(repo.root(), &["rev-parse", "HEAD"]);
    repo.git_without_hooks(repo.root(), &["branch", "--force", "main", &tip]);
    let marker = pending_retention_bypass(&repo);
    let lock = repo.root().join(".git/packed-refs.lock");
    fs::write(&lock, "").expect("stale packed refs lock writes");
    let before = repo.journal().len();
    let board = repo.run(repo.root(), &["board", "--json"]);
    assert_deferred_retention(&board);
    assert_eq!(json(&board)["status"], "board_ready");
    assert!(
        repo.journal().len() > before,
        "read must durably append before maintenance"
    );
    assert_eq!(
        repo.journal()
            .iter()
            .filter(|event| event["op"] == "release" && event["reservation_id"] == id)
            .count(),
        1
    );
    assert_eq!(
        repo.journal()
            .iter()
            .filter(|event| event["op"] == "bypass")
            .count(),
        1
    );
    assert!(
        !marker.exists(),
        "other marker maintenance must still complete"
    );
    assert_eq!(fs::read(&lock).expect("lock remains"), b"");
    let retained = format!("refs/cargo-berth/reservations/{id}");
    assert_eq!(repo.git_stdout(repo.root(), &["rev-parse", &retained]), tip);
    let journal = fs::read(repo.root().join(JOURNAL_PATH)).expect("durable journal reads");
    fs::remove_file(lock).expect("fixture removes its own lock");
    let retried = repo.run(repo.root(), &["board", "--json"]);
    assert_success(&retried);
    assert!(
        !json(&retried)["message"]
            .as_str()
            .expect("message")
            .contains("maintenance deferred")
    );
    assert_eq!(
        fs::read(repo.root().join(JOURNAL_PATH)).expect("journal reads"),
        journal
    );
    assert!(!GIT.succeeds(repo.root(), &["show-ref", "--verify", &retained]));
}

#[test]
fn board_defers_a_locked_retention_repair_and_finishes_other_marker_maintenance() {
    let (repo, id) = checkpoint_with_packed_retention();
    let retained = format!("refs/cargo-berth/reservations/{id}");
    let tip = repo.git_stdout(repo.root(), &["rev-parse", &retained]);
    repo.git_without_hooks(repo.root(), &["update-ref", "-d", &retained]);
    let marker = pending_retention_bypass(&repo);
    let lock = repo.root().join(format!(".git/{retained}.lock"));
    fs::create_dir_all(lock.parent().expect("lock parent")).expect("lock directory");
    fs::write(&lock, "").expect("stale ref lock writes");
    let board = repo.run(repo.root(), &["board", "--json"]);
    assert_deferred_retention(&board);
    assert!(!marker.exists());
    assert!(lock.exists());
    let journal = fs::read(repo.root().join(JOURNAL_PATH)).expect("journal reads");
    fs::remove_file(lock).expect("fixture removes its own lock");
    assert_success(&repo.run(repo.root(), &["board", "--json"]));
    assert_eq!(repo.git_stdout(repo.root(), &["rev-parse", &retained]), tip);
    assert_eq!(
        fs::read(repo.root().join(JOURNAL_PATH)).expect("journal reads"),
        journal
    );
}

#[test]
fn explicit_retention_deletion_reports_the_stale_lock_and_preserves_its_durable_release() {
    let (repo, id) = successor_with_packed_predecessor();
    let lock = repo.root().join(".git/packed-refs.lock");
    fs::write(&lock, "").expect("stale packed refs lock writes");
    fs::File::open(&lock)
        .expect("lock opens for timestamp")
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(120))
        .expect("fixture sets the lock time");
    let output = repo.run(
        repo.root(),
        &[
            "resolve",
            &id,
            "--abandon",
            "--why",
            "discard this checkpoint",
            "--json",
        ],
    );
    assert!(
        !output.status.success(),
        "explicit deletion must fail: {}",
        json(&output)
    );
    let message = json(&output)["message"]
        .as_str()
        .expect("message")
        .to_owned();
    assert!(
        message.contains(lock.to_str().expect("lock path")),
        "{message}"
    );
    assert!(
        message.contains("(written: 1970-01-01T00:02:00.000Z; "),
        "{message}"
    );
    assert_no_lock_holder(&message);
    assert_eq!(fs::read(lock).expect("lock remains"), b"");
    assert_eq!(
        repo.journal()
            .iter()
            .filter(|event| event["op"] == "release" && event["reservation_id"] == id)
            .count(),
        1
    );
}

#[test]
fn retention_maintenance_does_not_hide_a_non_lock_git_failure() {
    let (repo, id) = checkpoint_with_packed_retention();
    let retained = format!("refs/cargo-berth/reservations/{id}");
    repo.git_without_hooks(repo.root(), &["update-ref", "-d", &retained]);
    let namespace = repo.root().join(".git/refs/cargo-berth");
    fs::create_dir_all(&namespace).expect("namespace exists before obstruction");
    fs::remove_dir_all(&namespace).expect("empty namespace removes");
    fs::write(namespace, "not a directory\n").expect("namespace obstruction writes");
    let marker = pending_retention_bypass(&repo);
    let output = repo.run(repo.root(), &["board", "--json"]);
    assert!(
        !output.status.success(),
        "non-lock failure must remain visible"
    );
    assert!(
        json(&output)["message"]
            .as_str()
            .expect("message")
            .contains(&format!(
                "git update-ref at {} failed",
                repo.root()
                    .canonicalize()
                    .expect("repository root")
                    .display()
            ))
    );
    assert_eq!(
        repo.journal()
            .iter()
            .filter(|event| event["op"] == "bypass")
            .count(),
        1
    );
    assert!(
        marker.exists(),
        "failed non-lock maintenance does not claim completion"
    );
}

#[test]
fn committed_hook_defers_a_retention_repair_without_abandoning_rewrite_marker_maintenance() {
    let (repo, id) = checkpoint_with_packed_retention();
    let root = repo.root();
    let old_tip = repo.git_stdout(root, &["rev-parse", "HEAD"]);
    repo.git_without_hooks(
        root,
        &[
            "commit",
            "--quiet",
            "--amend",
            "-m",
            "rewritten outstanding work",
        ],
    );
    let rewritten_tip = repo.git_stdout(root, &["rev-parse", "HEAD"]);
    assert_ne!(old_tip, rewritten_tip);
    let base = repo.git_stdout(root, &["rev-parse", "main"]);
    // Advance the actual target with unrelated work, leaving the checkpoint outstanding.
    repo.git_without_hooks(root, &["switch", "--quiet", "main"]);
    fs::write(root.join("unrelated.txt"), "target work\n").expect("target work writes");
    repo.git_without_hooks(root, &["add", "unrelated.txt"]);
    repo.git_without_hooks(root, &["commit", "--quiet", "-m", "advance target"]);
    let target = repo.git_stdout(root, &["rev-parse", "HEAD"]);
    repo.git_without_hooks(root, &["switch", "--quiet", "retention-lock"]);
    let marker = root.join(format!(".git/{PENDING_PREFIX}retention-rewrite.json"));
    fs::write(
        &marker,
        serde_json::to_vec(&serde_json::json!({
            "kind": "branch_rewrite",
            "pairs": [{"old": old_tip, "new": rewritten_tip}],
            "worktree_administrative_directory": root.join(".git"),
            "new_tips": [rewritten_tip],
            "created_commits": [rewritten_tip]
        }))
        .expect("rewrite marker encodes"),
    )
    .expect("rewrite marker writes");
    let retained = format!("refs/cargo-berth/reservations/{id}");
    let lock = root.join(format!(".git/{retained}.lock"));
    fs::create_dir_all(lock.parent().expect("lock parent")).expect("lock directory");
    fs::write(&lock, "").expect("stale ref lock writes");
    let mut child = berth_command(BERTH_EXECUTABLE)
        .args(["__reference-transaction", "committed", "refs/heads/main"])
        .current_dir(root)
        .env("CARGO_BERTH_REFERENCE_TRANSACTION_ISSUING_DIRECTORY", root)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("committed hook starts");
    child
        .stdin
        .take()
        .expect("hook input")
        .write_all(format!("{base} {target} refs/heads/main\n").as_bytes())
        .expect("hook input writes");
    let output = child.wait_with_output().expect("committed hook finishes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        diagnostic
            .matches("Retention-ref maintenance deferred:")
            .count(),
        1,
        "{diagnostic}"
    );
    assert!(
        !marker.exists(),
        "accepted rewrite marker maintenance must finish"
    );
    assert!(lock.exists());
    assert_eq!(repo.git_stdout(root, &["rev-parse", &retained]), old_tip);
    assert_eq!(
        repo.journal()
            .iter()
            .filter(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
            .count(),
        1
    );
    fs::remove_file(lock).expect("fixture removes its own lock");
    assert_success(&repo.run(root, &["board", "--json"]));
    assert_eq!(
        repo.git_stdout(root, &["rev-parse", &retained]),
        rewritten_tip
    );
    assert_eq!(
        repo.journal()
            .iter()
            .filter(|event| event["op"] == "resnapshot" && event["reservation_id"] == id)
            .count(),
        1
    );
}

#[test]
fn explicit_retention_write_reports_its_lock_and_keeps_the_appended_checkpoint() {
    let (repo, _) = checkpoint_with_packed_retention();
    fs::write(repo.root().join("second.txt"), "second phase\n").expect("work writes");
    repo.git_without_hooks(repo.root(), &["add", "second.txt"]);
    repo.git_without_hooks(repo.root(), &["commit", "--quiet", "-m", "second phase"]);
    let claim = repo.run(
        repo.root(),
        &[
            "claim",
            "file:second.txt",
            "--run",
            MAIN_COORDINATION_RUN_ID,
            "--json",
        ],
    );
    assert_success(&claim);
    let id = json(&claim)["reservations"][0]
        .as_str()
        .expect("id")
        .to_owned();
    repo.git_without_hooks(repo.root(), &["config", "core.packedRefsTimeout", "20"]);
    repo.git_without_hooks(repo.root(), &["config", "core.filesRefLockTimeout", "20"]);
    let lock = repo
        .root()
        .join(format!(".git/refs/cargo-berth/reservations/{id}.lock"));
    fs::create_dir_all(lock.parent().expect("lock parent")).expect("lock directory");
    fs::write(&lock, "").expect("stale ref lock writes");
    let output = repo.run(repo.root(), &["release", &id, "--json"]);
    assert!(!output.status.success());
    let message = json(&output)["message"]
        .as_str()
        .expect("message")
        .to_owned();
    assert!(
        message.contains(lock.to_str().expect("lock path")),
        "{message}"
    );
    assert!(message.contains("(written: "), "{message}");
    assert_no_lock_holder(&message);
    assert!(lock.exists());
    assert_eq!(
        repo.journal()
            .iter()
            .filter(|event| event["op"] == "checkpoint" && event["reservation_id"] == id)
            .count(),
        1
    );
    fs::remove_file(lock).expect("fixture removes its own lock");
    assert_success(&repo.run(repo.root(), &["board", "--json"]));
    assert_eq!(
        repo.journal()
            .iter()
            .filter(|event| event["op"] == "checkpoint" && event["reservation_id"] == id)
            .count(),
        1
    );
    let retained = format!("refs/cargo-berth/reservations/{id}");
    assert_eq!(
        repo.git_stdout(repo.root(), &["rev-parse", &retained]),
        repo.git_stdout(repo.root(), &["rev-parse", "HEAD"])
    );
}

#[test]
fn explicit_retention_lock_diagnostic_identifies_a_process_holding_it_open_for_writing() {
    assert_held_retention_lock_names_this_process(LockAccess::Write);
}

#[test]
fn explicit_retention_lock_diagnostic_identifies_a_process_holding_it_open_for_reading() {
    assert_held_retention_lock_names_this_process(LockAccess::Read);
}

/// How this test process holds the packed-refs lock open.
#[derive(Clone, Copy)]
enum LockAccess {
    Write,
    Read,
}

/// Each access mode starts from its own restored template, so no case restores state.
fn assert_held_retention_lock_names_this_process(access: LockAccess) {
    let repo = IntegrationRepository::from_recorded_template(prepared_lock_tests::PACKED_SUCCESSOR);
    let info: prepared_lock_tests::RetainedPredecessorHistory =
        prepared_lock_tests::read_history(repo.root())
            .expect("prepared retention history should read");
    let id = info.successor_id.as_str();
    let packed_path = repo.root().join(".git/packed-refs");
    let packed_before = fs::read(&packed_path).expect("packed predecessor should read");
    let lock = repo.root().join(".git/packed-refs.lock");
    fs::write(&lock, "").expect("held lock writes");
    let held = fs::File::options()
        .read(true)
        .write(matches!(access, LockAccess::Write))
        .open(&lock)
        .expect("held lock opens");
    let output = repo.run(
        repo.root(),
        &[
            "resolve",
            id,
            "--abandon",
            "--why",
            "discard held checkpoint",
            "--json",
        ],
    );
    assert!(!output.status.success());
    let message = json(&output)["message"]
        .as_str()
        .expect("message")
        .to_owned();
    assert!(message.contains("held open by processes"), "{message}");
    assert!(
        message.contains(&std::process::id().to_string()),
        "{message}"
    );
    assert!(lock.exists());
    assert_eq!(
        fs::read(&packed_path).expect("packed refs should read"),
        packed_before
    );
    drop(held);
}

#[test]
fn explicit_retention_lock_diagnostic_identifies_an_unrelated_process_holding_it_open() {
    let repo = IntegrationRepository::from_recorded_template(prepared_lock_tests::PACKED_SUCCESSOR);
    let info: prepared_lock_tests::RetainedPredecessorHistory =
        prepared_lock_tests::read_history(repo.root())
            .expect("prepared retention history should read");
    let id = info.successor_id.as_str();
    let lock = repo.root().join(".git/packed-refs.lock");
    fs::write(&lock, "").expect("held lock writes");
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "exec 3<\"$1\"; printf r; read -r line", "lock-holder"])
        .arg(&lock)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut holder = TestProcessGroup::spawn(&mut command).expect("unrelated holder should start");
    let holder_id = holder.child_mut().id();
    let mut ready = [0];
    std::io::Read::read_exact(
        holder.child_mut().stdout.as_mut().expect("holder output"),
        &mut ready,
    )
    .expect("holder should open the lock");
    assert_eq!(ready, [b'r']);
    let output = repo.run(
        repo.root(),
        &[
            "resolve",
            id,
            "--abandon",
            "--why",
            "discard held checkpoint",
            "--json",
        ],
    );
    assert!(!output.status.success());
    let message = json(&output)["message"]
        .as_str()
        .expect("message")
        .to_owned();
    assert!(message.contains("held open by processes"), "{message}");
    assert!(message.contains(&holder_id.to_string()), "{message}");
    assert!(lock.exists());
    drop(holder);
}

#[test]
fn check_keeps_its_answer_when_reconciliation_defers_a_packed_retention_deletion() {
    let (repo, _) = checkpoint_with_packed_retention();
    let tip = repo.git_stdout(repo.root(), &["rev-parse", "HEAD"]);
    repo.git_without_hooks(repo.root(), &["branch", "--force", "main", &tip]);
    let reader = repo.lane("retention-reader", "main");
    let lock = repo.root().join(".git/packed-refs.lock");
    fs::write(&lock, "").expect("stale packed refs lock writes");
    let checked = repo.run(&reader, &["check", "file:retained.txt", "--json"]);
    assert_deferred_retention(&checked);
    assert_ne!(json(&checked)["status"], "ledger_unreadable");
    assert!(lock.exists());
}

#[test]
fn drift_and_installed_hooks_report_deferred_maintenance_without_losing_their_answers() {
    let (repo, id) = checkpoint_with_packed_retention();
    let root = repo.root();
    let tip = repo.git_stdout(root, &["rev-parse", "HEAD"]);
    repo.git_without_hooks(root, &["branch", "--force", "main", &tip]);
    assert_success(&repo.run(root, &["board", "--json"]));
    assert_success(&repo.claim(root, "file:reader.txt", MAIN_COORDINATION_RUN_ID, None));
    // Recreate an unfinished deletion from the durable released state.
    let retained = format!("refs/cargo-berth/reservations/{id}");
    repo.git_without_hooks(root, &["update-ref", &retained, &tip]);
    repo.git_without_hooks(root, &["pack-refs", "--all"]);
    let lock = root.join(".git/packed-refs.lock");
    fs::write(&lock, "").expect("stale packed refs lock writes");
    let drift = repo.run(root, &["drift", "--full", "--json"]);
    assert_deferred_retention(&drift);

    let committed = berth_command(BERTH_EXECUTABLE)
        .args(["drift", "--full"])
        .env("CARGO_BERTH_POST_COMMIT", "1")
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .current_dir(root)
        .output()
        .expect("commit drift finishes");
    assert!(
        committed.status.success(),
        "{}",
        String::from_utf8_lossy(&committed.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&committed.stderr)
            .matches("Retention-ref maintenance deferred:")
            .count(),
        1
    );

    let mut hook = berth_command(BERTH_EXECUTABLE)
        .args(["hook", "post-tool-use"])
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .current_dir(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("tool hook starts");
    hook.stdin
        .take()
        .expect("hook input")
        .write_all(
            serde_json::to_string(&serde_json::json!({
                "tool_name": "Bash", "session_id": "retention-lock-reader", "cwd": root
            }))
            .expect("hook payload encodes")
            .as_bytes(),
        )
        .expect("hook payload writes");
    let output = hook.wait_with_output().expect("tool hook finishes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let payload = json(&output);
    let detail = payload["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("maintenance feedback");
    assert_eq!(
        detail
            .matches("Retention-ref maintenance deferred:")
            .count(),
        1,
        "{payload}"
    );
    assert!(lock.exists());
}

fn assert_mutation_reports_deferred_maintenance(arguments: &[&str]) {
    let (repo, id) = checkpoint_with_packed_retention();
    let retained = format!("refs/cargo-berth/reservations/{id}");
    repo.git_without_hooks(repo.root(), &["update-ref", "-d", &retained]);
    let lock = repo.root().join(format!(".git/{retained}.lock"));
    fs::create_dir_all(lock.parent().expect("lock parent")).expect("lock directory");
    fs::write(&lock, b"").expect("stale lock");
    let arguments = arguments
        .iter()
        .map(|argument| {
            if *argument == "ID" {
                id.as_str()
            } else {
                argument
            }
        })
        .collect::<Vec<_>>();
    let output = repo.run(repo.root(), &arguments);
    if arguments[0] == "release" {
        // The explicit write still fails; its preceding reconciliation notice survives.
        assert!(!output.status.success(), "{output:?}");
        let envelope = json(&output);
        let message = envelope["message"].as_str().expect("message");
        assert!(
            message.contains("git ref write refused by lock"),
            "{message}"
        );
        assert_eq!(
            message
                .matches("Retention-ref maintenance deferred:")
                .count(),
            1
        );
    } else {
        assert_deferred_retention(&output);
    }
    assert!(lock.exists());
    assert!(
        output.stderr.is_empty(),
        "envelope owns its notice: {output:?}"
    );
}

#[test]
fn claim_reports_a_deferred_reconciliation_repair_once() {
    assert_mutation_reports_deferred_maintenance(&[
        "claim",
        "file:other.txt",
        "--run",
        MAIN_COORDINATION_RUN_ID,
        "--json",
    ]);
}

#[test]
fn release_reports_a_deferred_reconciliation_repair_once() {
    assert_mutation_reports_deferred_maintenance(&["release", "ID", "--json"]);
}

#[test]
fn retarget_reports_a_deferred_reconciliation_repair_once() {
    assert_mutation_reports_deferred_maintenance(&["retarget", "ID", "--target", "main", "--json"]);
}

#[test]
fn sequence_reports_a_deferred_reconciliation_repair_once() {
    // Rejection still follows a completed reconciliation and must retain its notice.
    let (repo, id) = checkpoint_with_packed_retention();
    let retained = format!("refs/cargo-berth/reservations/{id}");
    repo.git_without_hooks(repo.root(), &["update-ref", "-d", &retained]);
    let lock = repo.root().join(format!(".git/{retained}.lock"));
    fs::create_dir_all(lock.parent().expect("lock parent")).expect("lock directory");
    fs::write(&lock, b"").expect("lock");
    let output = repo.run(
        repo.root(),
        &["sequence", &id, &id, "--why", "order", "--json"],
    );
    let message = json(&output)["message"]
        .as_str()
        .expect("message")
        .to_owned();
    assert_eq!(
        message
            .matches("Retention-ref maintenance deferred:")
            .count(),
        1,
        "{output:?}"
    );
    assert!(lock.exists());
}

#[test]
fn gate_reports_a_deferred_reconciliation_repair_once() {
    let (repo, id) = checkpoint_with_packed_retention();
    let retained = format!("refs/cargo-berth/reservations/{id}");
    repo.git_without_hooks(repo.root(), &["update-ref", "-d", &retained]);
    let lock = repo.root().join(format!(".git/{retained}.lock"));
    fs::create_dir_all(lock.parent().expect("lock parent")).expect("lock directory");
    fs::write(&lock, b"").expect("lock");
    let tip = repo.git_stdout(repo.root(), &["rev-parse", "main"]);
    let proposed = repo.git_stdout(repo.root(), &["rev-parse", "HEAD"]);
    assert_ne!(tip, proposed, "the gate must judge a real target movement");
    let mut child = berth_command(BERTH_EXECUTABLE)
        .args(["__reference-transaction", "prepared", "refs/heads/main"])
        .current_dir(repo.root())
        .env(
            "CARGO_BERTH_REFERENCE_TRANSACTION_ISSUING_DIRECTORY",
            repo.root(),
        )
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("gate starts");
    child
        .stdin
        .take()
        .expect("input")
        .write_all(format!("{tip} {proposed} refs/heads/main\n").as_bytes())
        .expect("write");
    let output = child.wait_with_output().expect("gate ends");
    assert!(output.status.success(), "{output:?}");
    let notice = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        notice
            .matches("Retention-ref maintenance deferred:")
            .count(),
        1,
        "{output:?}"
    );
    assert!(lock.exists());
}

#[cfg(debug_assertions)]
mod slow_calls {
    use std::error::Error;
    use std::fs;
    use std::path::Path;
    use std::process::Output;
    use std::process::Stdio;

    use serde_json::Value;
    use serde_json::from_str;
    use serde_json::json;
    use serde_json::to_vec;

    use super::BERTH_EXECUTABLE;
    use super::HOOK_WORKTREE;
    use super::JOURNAL_PATH;
    use super::LIVE_FOREIGN_HOLDER;
    use super::PROJECTION_HISTORY;
    use super::RUN_ENVIRONMENT;
    use super::SESSION_ENVIRONMENT;
    use super::assert_success;
    use super::berth_command;
    use super::git_stdout;
    use super::run_berth;
    use super::run_berth_with_session;
    use crate::fixtures;
    use crate::fixtures::AmbientHarnessSession;
    use crate::fixtures::SLOW_CALL_LIMIT_ENVIRONMENT;
    use crate::git::TestProcessGroup;

    const SESSION: &str = "projection-size";
    const RECORD: &str = ".git/cargo-berth/slow-calls.jsonl";

    fn measured(root: &Path, arguments: &[&str], input: &[u8]) -> Output {
        TestProcessGroup::spawn(
            berth_command(BERTH_EXECUTABLE)
                .current_dir(root)
                .args(arguments)
                .env(SLOW_CALL_LIMIT_ENVIRONMENT, "0")
                .env("CARGO_BERTH_REFERENCE_TRANSACTION_ISSUING_DIRECTORY", root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
        .expect("start the command")
        .output_with_input(input)
        .expect("read the answer")
    }

    fn records(root: &Path) -> Vec<Value> {
        let text = fs::read_to_string(root.join(RECORD)).expect("read the measurements");
        assert!(text.ends_with('\n'));
        assert!(!text.contains(['/', '\\']));
        assert!(!text.contains("projection-size.rs"));
        assert!(!text.contains("--json"));
        text.lines()
            .map(|line| from_str(line).expect("one JSON object"))
            .collect()
    }

    fn unmeasured_hook(root: &Path, event: &str, input: &[u8]) -> Output {
        let output = fixtures::spawn_hook_verb(
            Path::new(BERTH_EXECUTABLE),
            root,
            event,
            input,
            &AmbientHarnessSession::Absent,
        )
        .expect("run the hook without the recorder");
        assert_success(&output);
        output
    }

    fn assert_call(root: &Path, count: usize, name: &str) -> Value {
        let mut lines = records(root);
        assert_eq!(lines.len(), count);
        let line = lines.pop().expect("a measurement");
        assert_eq!(line["call"], name);
        line
    }

    #[test]
    fn the_edit_hook_records_one_call_and_preserves_the_answer() {
        let repository = PROJECTION_HISTORY.instantiate();
        let root = repository.path();
        let input = to_vec(&json!({
            "tool_name": "Edit", "cwd": root, "session_id": SESSION,
            "tool_input": {"file_path": root.join("projection-size.rs")}
        }))
        .expect("encode the edit");
        let expected = unmeasured_hook(root, "pre-tool-use", &input);
        assert!(!root.join(RECORD).exists());
        assert_eq!(measured(root, &["hook", "pre-tool-use"], &input), expected);
        assert_call(root, 1, "hook pre-tool-use");
    }

    #[test]
    fn the_quiet_bash_hook_records_one_call_without_preparing_the_ledger() {
        let repository = PROJECTION_HISTORY.instantiate();
        let root = repository.path();
        let mut payload = json!({
            "tool_name": "Bash", "cwd": root, "session_id": SESSION,
            "tool_input": {"command": "true"}
        });
        // Store the `WorkingTreeFingerprint`. The `agent_id` below selects a `HookReader` without a
        // `QuietNote`.
        let expected = unmeasured_hook(
            root,
            "post-tool-use",
            &to_vec(&payload).expect("encode Bash"),
        );
        assert!(!root.join(RECORD).exists());
        payload["agent_id"] = json!("measurement");
        let input = to_vec(&payload).expect("encode Bash for the subagent");
        for count in 1..=2 {
            assert_eq!(measured(root, &["hook", "post-tool-use"], &input), expected);
            let line = assert_call(root, count, "hook post-tool-use");
            let steps = line["steps"].as_array().expect("steps");
            assert_eq!(
                steps.iter().any(|step| step["name"] == "EnginePreparation"),
                count == 1,
                "{line}"
            );
            if count == 2 {
                assert!(
                    steps.iter().any(|step| step["name"] == "BashStateRead"),
                    "{line}"
                );
            }
        }
        assert_eq!(unmeasured_hook(root, "post-tool-use", &input), expected);
    }

    #[test]
    fn check_records_one_call_and_preserves_the_answer() {
        let repository = PROJECTION_HISTORY.instantiate();
        let root = repository.path();
        let arguments = ["check", "file:projection-size.rs", "--json"];
        let expected = run_berth_with_session(root, &arguments, SESSION);
        assert_success(&expected);
        assert!(!root.join(RECORD).exists());
        let actual = berth_command(BERTH_EXECUTABLE)
            .args(arguments)
            .current_dir(root)
            .env(SESSION_ENVIRONMENT, SESSION)
            .env(SLOW_CALL_LIMIT_ENVIRONMENT, "0")
            .output()
            .expect("run check with the recorder");
        assert_eq!(actual, expected);
        assert_call(root, 1, "check");
    }

    #[test]
    fn each_board_call_appends_one_measurement_without_paths_or_arguments() {
        let repository = PROJECTION_HISTORY.instantiate();
        let root = repository.path();
        for count in 1..=2 {
            let trace = root.join(format!(".git/board-{count}.events"));
            let mut command = berth_command(BERTH_EXECUTABLE);
            command
                .current_dir(root)
                .args(["board", "--json"])
                .env(SLOW_CALL_LIMIT_ENVIRONMENT, "0");
            let (output, events) = fixtures::capture_git_events(&mut command, &trace)
                .expect("run the board with Git tracing");
            assert_success(&output);
            let lines = records(root);
            assert_eq!(lines.len(), count);
            let line = lines.last().expect("a measurement");
            assert_eq!(line.as_object().expect("object").len(), 20);
            crate::support::assert_passes(line, &["First"]);
            assert!(line.get("remote_reads").is_none());
            assert_eq!(line["call"], "board");
            let slowest = &line["slowest_git"];
            let operation = slowest["operation"].as_str().expect("Git operation");
            assert!(
                events.lines().any(|event| {
                    let event: Value = from_str(event).expect("Git trace event");
                    event["event"] == "cmd_name" && event["name"] == operation
                }),
                "{line}"
            );
            assert!(
                slowest["ms"].as_u64().expect("process time")
                    <= line["git_ms"].as_u64().expect("total Git time"),
                "{line}"
            );
            assert!(
                line["ended_at"]
                    .as_str()
                    .is_some_and(|time| time.ends_with('Z'))
            );
            assert_eq!(line["holders"], 1);
            assert_eq!(line["reserved_files"], 1);
            for field in [
                "ms",
                "processor_ms",
                "git_processes",
                "git_ms",
                "scope_comparisons",
                "scope_comparison_ms",
                "scope_git_fallbacks",
                "status_reads",
                "status_ms",
                "status_processor_ms",
            ] {
                assert!(line[field].is_u64(), "{line}");
            }
            let steps = line["steps"].as_array().expect("steps");
            for name in ["Other", "IdentityFiles", "Decision", "AnswerWrite"] {
                assert!(steps.iter().any(|step| step["name"] == name), "{line}");
            }
            assert!(!steps.iter().any(|step| step["name"] == "Discovery"));
            for step in steps {
                assert_eq!(step.as_object().expect("step").len(), 3);
                assert!(step["name"].is_string());
                assert!(step["ms"].is_u64());
                assert!(step["processor_ms"].is_u64());
            }
        }
    }

    fn assert_record_work(root: &Path, board: &Value) {
        let checkpoint = fs::read_to_string(root.join(".git/cargo-berth/replay-checkpoint.json"))
            .expect("read the saved state");
        let header: Value = from_str(checkpoint.lines().next().expect("header")).expect("JSON");
        let offset = usize::try_from(header["end_offset"].as_u64().expect("journal offset"))
            .expect("offset fits in memory");
        let journal = fs::read_to_string(root.join(JOURNAL_PATH)).expect("read the journal");
        let tail = &journal[offset..];
        assert!(tail.ends_with('\n'));
        let work = &board["record_work"];
        assert_eq!(work["checkpoint_loads"], 1);
        assert_eq!(work["complete_load_us"], 0);
        assert_eq!(work["checkpoint_bytes"], checkpoint.len());
        assert_eq!(work["tail_records"], tail.lines().count());
        assert_eq!(work["tail_bytes"], tail.len());
        let comparisons = work["stale_comparisons"]
            .as_object()
            .expect("stale comparisons");
        assert_eq!(comparisons.len(), 4);
        for field in [
            "target_count",
            "target_us",
            "protected_count",
            "protected_us",
        ] {
            assert_eq!(comparisons[field], 0, "{field} in {board}");
        }
        let milliseconds = board["ms"].as_u64().expect("call time");
        for field in [
            "validator_us",
            "small_load_us",
            "complete_load_us",
            "history_probe_us",
            "stale_scope_us",
            "conclude_us",
            "compaction_us",
        ] {
            let micros = work[field].as_u64().expect("timer");
            assert!(micros / 1000 <= milliseconds, "{field} in {board}");
        }
    }

    #[test]
    fn full_drift_counts_status_reads_and_board_measures_foreign_holder_reads() {
        let repository = PROJECTION_HISTORY.instantiate();
        let root = repository.path();
        assert_success(&measured(root, &["drift", "--full", "--json"], b""));
        let lines = records(root);
        let line = lines.first().expect("drift measurement");
        assert_eq!(line["call"], "drift");
        assert!(
            line["status_reads"].as_u64().is_some_and(|count| count > 0),
            "{line}"
        );

        let linked = LIVE_FOREIGN_HOLDER.instantiate();
        let main = linked.path();
        let arguments = ["board", "--json"];
        // The engine refresh saves a checkpoint before the board records the change to
        // `foreign.rs`.
        fs::write(main.join(".git/cargo-berth/engine-version"), "previous")
            .expect("request an engine refresh");
        assert_success(&run_berth(main, arguments));
        let expected = run_berth(main, arguments);
        assert_success(&expected);
        assert_eq!(measured(main, &arguments, b""), expected);
        let board = assert_call(main, 1, "board");
        assert_record_work(main, &board);
        crate::support::assert_passes(&board, &["First"]);
        let passes = board["holder_reads"]
            .as_array()
            .map_or_default(Vec::as_slice);
        assert_eq!(
            passes.len(),
            1,
            "expected one holder_reads entry in {board}"
        );
        let reads = &passes[0];
        assert_eq!(reads["pass"], 0);
        assert_eq!(reads["readers"], 1);
        assert_eq!(reads["complete"], 1);
        assert_eq!(reads["selected"], 0);
        assert_eq!(reads["promoted"], 0);
        assert_eq!(reads["index"]["count"], reads["complete"]);
        // `open.count` includes the extra repository open for `claim_branch_tip`.
        assert_eq!(reads["open"]["count"], 2);
        assert_eq!(reads["setup"]["count"], reads["open"]["count"]);
    }

    #[test]
    fn a_trunk_commit_records_one_pass_in_each_gate_phase() -> Result<(), Box<dyn Error>> {
        let repository = HOOK_WORKTREE.instantiate();
        let root = repository.path();
        let commit = fixtures::git_command(BERTH_EXECUTABLE)
            .current_dir(root)
            .args(["commit", "--allow-empty", "-m", "advance main"])
            .env_remove(RUN_ENVIRONMENT)
            .env_remove(SESSION_ENVIRONMENT)
            .env_remove("CARGO_BERTH_BYPASS")
            .env(SLOW_CALL_LIMIT_ENVIRONMENT, "0")
            .output()?;
        assert_success(&commit);
        let lines = records(root);
        let phases = lines
            .iter()
            .filter(|line| line["call"] == "__reference-transaction")
            .collect::<Vec<_>>();
        let [prepared, committed] = phases.as_slice() else {
            return Err(format!("expected two gate records, got {phases:?}").into());
        };
        for phase in [prepared, committed] {
            crate::support::assert_passes(phase, &["First"]);
            assert!(phase["passes"][0].get("stopped").is_none());
        }
        Ok(())
    }

    #[test]
    fn a_hook_and_a_reference_transaction_record_their_names() {
        let repository = PROJECTION_HISTORY.instantiate();
        let root = repository.path();
        assert_success(&measured(root, &["hook", "session-start"], b"{}"));
        let tip = git_stdout(root, &["rev-parse", "HEAD"]);
        let update = format!("{:040} {tip} refs/heads/measurement\n", 0);
        assert_success(&measured(
            root,
            &["__reference-transaction", "prepared", "refs/heads/main"],
            update.as_bytes(),
        ));
        let lines = records(root);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["call"], "hook session-start");
        assert_eq!(lines[1]["call"], "__reference-transaction");
        let steps = lines[1]["steps"].as_array().expect("gate steps");
        assert!(steps.iter().any(|step| step["name"] == "EnginePreparation"));
        assert!(steps.iter().any(|step| step["name"] == "InputRead"));
        assert_eq!(lines[1]["holders"], Value::Null);
        assert_eq!(lines[1]["reserved_files"], Value::Null);
    }

    #[test]
    fn an_unwritable_record_preserves_both_streams_and_the_exit_code() {
        let repository = PROJECTION_HISTORY.instantiate();
        let root = repository.path();
        let arguments = ["identity", "clear-session", "--json"];
        let expected = run_berth(root, arguments);
        assert!(!root.join(RECORD).exists());
        let recorded = measured(root, &arguments, b"");
        assert_eq!(recorded, expected);
        let lines = records(root);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["call"], "identity clear-session");
        fs::remove_file(root.join(RECORD)).expect("remove the test record");
        fs::create_dir(root.join(RECORD)).expect("occupy the record path");
        let actual = measured(root, &arguments, b"");
        assert_eq!(actual.stdout, expected.stdout);
        assert_eq!(actual.stderr, expected.stderr);
        assert_eq!(actual.status, expected.status);
    }
}
