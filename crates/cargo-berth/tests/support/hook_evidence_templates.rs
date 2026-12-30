//! Hook fixtures for saved work, lost evidence and transferred holds.

#[path = "reader_compat_hooks.rs"]
#[allow(dead_code, reason = "The template builder only uses the Bash helpers.")]
pub(super) mod reader_compat_hooks;

use std::error::Error;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

use self::hook_repository::CONFIGURED_REPOSITORY;
use self::hook_repository::TRUNK_BRANCH;
use crate::fixtures;
use crate::fixtures::AmbientHarnessSession;
use crate::fixtures::GitDriver;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::LedgerFixture;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::ObservedIncursion;
use crate::fixtures::OptionalLocks;
use crate::fixtures::ReleasedWorkEvidence;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::TemplateBuildTiming;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");
const GIT: GitDriver = GitDriver {
    executable:          EXECUTABLE,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &[],
};
pub(super) const EVIDENCE_SESSION: &str = "evidence-session";
pub(super) const INCURSION_SESSION: &str = "incursion-session";
pub(super) const HOLDER_SESSION: &str = "holder-session";
pub(super) const CLAIM_ID: &str = ".git/hook-claim-id";
pub(super) const HELD_FINGERPRINT: &str = ".git/held-bash-fingerprint.json";
const WORKTREE_ID_PATH: &str = ".git/cargo-berth-worktree-id";
pub(super) const STATE: &str = ".git/hook-evidence-state.json";

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct LostEvidenceState {
    pub(super) reservation_id: String,
    pub(super) protected_tip:  String,
    pub(super) trunk:          String,
}

pub(super) const INCURSION_ANSWERED_LOST_EVIDENCE: LedgerTemplate = LedgerTemplate {
    repository:   RepositoryTemplate {
        executable: EXECUTABLE,
        name:       "incursion-answered-lost-evidence",
        build:      |root| {
            let built = build_answered_incursion_with_lost_evidence(root);
            assert!(
                built.is_ok(),
                "answered incursion fixture failed: {built:?}"
            );
        },
    },
    ledger:       LedgerFixture::Recorded,
    build_timing: TemplateBuildTiming::BeforeRun,
};

/// Released work with lost trunk evidence before the hook response checks.
pub(super) const REWRITTEN_TRUNK_LOST_EVIDENCE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "rewritten-trunk-lost-evidence",
        build: |root| {
            let built = {
                CONFIGURED_REPOSITORY.restore_into(root);
                build_lost_evidence(root, &root.join(".git/fixture-worktrees"))
            };
            assert!(built.is_ok(), "lost evidence fixture failed: {built:?}");
        },
        ..INCURSION_ANSWERED_LOST_EVIDENCE.repository
    },
    ..INCURSION_ANSWERED_LOST_EVIDENCE
};

pub(super) const SAVED_LANE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "hook-saved-lane",
        build: |root| {
            let built = prepare_saved_lane(root, "incoming.rs", "incoming.rs", |_| Ok(()));
            assert!(built.is_ok(), "saved lane failed: {built:?}");
        },
        ..INCURSION_ANSWERED_LOST_EVIDENCE.repository
    },
    ..INCURSION_ANSWERED_LOST_EVIDENCE
};

const fn saved_history(name: &'static str, build: fn(&Path)) -> LedgerTemplate {
    LedgerTemplate {
        repository: RepositoryTemplate {
            name,
            build,
            ..SAVED_LANE.repository
        },
        ..SAVED_LANE
    }
}

pub(super) const SAVED_FILE: LedgerTemplate = saved_history("hook-saved-file", |root| {
    let built = prepare_saved_lane(root, "src/a.rs", "src/a.rs", |_| Ok(()));
    assert!(built.is_ok(), "saved file failed: {built:?}");
    let other = hook_repository::commit_fixture_file(&saved_peer(root), "src/b.rs");
    assert!(other.is_ok(), "second file failed: {other:?}");
    advance_integration(root);
});

pub(super) const RESET_HOLDER: LedgerTemplate = saved_history("hook-reset-holder", |root| {
    SAVED_LANE.restore_into(root);
    GIT.run_without_hooks(&saved_peer(root), ["reset", "--hard", TRUNK_BRANCH]);
});

pub(super) const HELD_BASH: LedgerTemplate = saved_history("hook-held-bash", |root| {
    SAVED_LANE_WITH_HELD_FILE.restore_into(root);
    let baseline = hook_repository::begin_bash(root, "reader").and_then(|_| {
        // The template renews worktree IDs in files but keeps the original file names.
        fs::rename(reader_fingerprint(root)?, root.join(HELD_FINGERPRINT))?;
        Ok(())
    });
    assert!(baseline.is_ok(), "held file baseline failed: {baseline:?}");
});

pub(super) fn reader_fingerprint(root: &Path) -> TestResult<PathBuf> {
    let id = fs::read_to_string(root.join(WORKTREE_ID_PATH))?;
    Ok(fingerprint_path(root, id.trim()))
}

pub(super) fn fingerprint_path(root: &Path, worktree: &str) -> PathBuf {
    root.join(format!(
        ".git/cargo-berth/drift-fingerprint-{worktree}.json"
    ))
}

fn add_checkout(root: &Path, name: &str) {
    let checkout = IntegrationRepository::recorded_checkout(root, name);
    let added = hook_repository::add_named_worktree(root, name, &checkout);
    assert!(added.is_ok(), "{name} checkout failed: {added:?}");
}

fn save_claim_id(root: &Path, claim: TestResult<String>) {
    let saved = claim.and_then(|id| fs::write(root.join(CLAIM_ID), id).map_err(Into::into));
    assert!(saved.is_ok(), "save claim ID: {saved:?}");
}

pub(super) const SAVED_WITH_SPARE: LedgerTemplate = saved_history("hook-saved-spare", |root| {
    SAVED_LANE.restore_into(root);
    add_checkout(root, "spare");
});

pub(super) const BUSY_SPARE: LedgerTemplate = saved_history("hook-busy-spare", |root| {
    SAVED_WITH_SPARE.restore_into(root);
    let spare = IntegrationRepository::recorded_checkout(root, "spare");
    let claim = hook_repository::claim_path(&spare, "busy.rs", "spare");
    save_claim_id(root, claim);
});

pub(super) const ACTIVE_LANE: LedgerTemplate = saved_history("hook-active-lane", |root| {
    SAVED_LANE.restore_into(root);
    let active = IntegrationRepository::recorded_checkout(root, "active");
    GIT.add_worktree_without_hooks(root, &active, "active", "integration");
    let claim = hook_repository::copy_configuration(root, &active)
        .and_then(|()| claim_for_integration(&active, "active.rs", "active"));
    save_claim_id(root, claim);
});

pub(super) const ACTIVE_READER: LedgerTemplate = saved_history("hook-active-reader", |root| {
    ACTIVE_LANE.restore_into(root);
    let claim = hook_repository::claim_path(root, "active.rs", "reader");
    assert!(claim.is_ok(), "reader claim failed: {claim:?}");
});

pub(super) const LANDED_ACTIVE: LedgerTemplate = saved_history("hook-landed-active", |root| {
    ACTIVE_LANE.restore_into(root);
    let landed = land_active(root);
    assert!(landed.is_ok(), "active commit failed: {landed:?}");
});

pub(super) fn land_active(root: &Path) -> TestResult {
    let active = IntegrationRepository::recorded_checkout(root, "active");
    hook_repository::commit_fixture_file(&active, "active.rs")?;
    GIT.run_without_hooks(root, ["branch", "-f", "integration", "active"]);
    Ok(())
}

pub(super) const SAVED_FOLDER: LedgerTemplate =
    saved_history("hook-saved-folder", build_saved_folder);

fn build_saved_folder(root: &Path) {
    let built = prepare_saved_lane(root, "src/a.rs", "tree:src", |peer| {
        fs::write(peer.join("src/b.rs"), "second file\n")?;
        GIT.run_without_hooks(peer, ["add", "src/b.rs"]);
        Ok(())
    });
    assert!(built.is_ok(), "saved folder failed: {built:?}");
    add_checkout(root, "other");
}

pub(super) const HELD_BEFORE_CHECKPOINT: LedgerTemplate =
    saved_history("hook-held-before-checkpoint", |root| {
        let claim = prepare_lane(root).and_then(|peer| {
            hook_repository::claim_path(root, "incoming.rs", "reader")?;
            claim_for_integration(&peer, "incoming.rs", HOLDER_SESSION)
        });
        save_claim_id(root, claim);
    });

pub(super) const SAVED_LANE_WITH_HELD_FILE: LedgerTemplate =
    saved_history("hook-saved-lane-with-held-file", |root| {
        HELD_BEFORE_CHECKPOINT.restore_into(root);
        let saved = finish_held_lane(root);
        assert!(saved.is_ok(), "held checkpoint failed: {saved:?}");
    });

pub(super) fn finish_held_lane(root: &Path) -> TestResult<String> {
    let id = fs::read_to_string(root.join(CLAIM_ID))?;
    finish_checkpoint(root, "incoming.rs", id)
}

pub(super) const TWO_SAVED_RESERVATIONS: LedgerTemplate =
    saved_history("hook-two-saved-reservations", |root| {
        SAVED_LANE.restore_into(root);
        let built = save_second_reservation(root);
        assert!(built.is_ok(), "second reservation failed: {built:?}");
    });

pub(super) fn saved_peer(root: &Path) -> PathBuf {
    IntegrationRepository::recorded_checkout(root, "peer")
}

fn prepare_lane(root: &Path) -> TestResult<PathBuf> {
    CONFIGURED_REPOSITORY.restore_into(root);
    fs::create_dir_all(root.join(".git/fixture-worktrees"))?;
    let peer = saved_peer(root);
    hook_repository::add_named_worktree(root, "peer", &peer)?;
    GIT.run_without_hooks(root, ["branch", "integration", TRUNK_BRANCH]);
    GIT.run_without_hooks(root, ["switch", "-qc", "reader"]);
    Ok(peer)
}

fn prepare_saved_lane(
    root: &Path,
    file: &str,
    scope: &str,
    before_commit: impl FnOnce(&Path) -> TestResult,
) -> TestResult<String> {
    let peer = prepare_lane(root)?;
    if let Some(parent) = peer.join(file).parent() {
        fs::create_dir_all(parent)?;
    }
    let id = claim_for_integration(&peer, scope, HOLDER_SESSION)?;
    before_commit(&peer)?;
    finish_checkpoint(root, file, id)
}

fn finish_checkpoint(root: &Path, file: &str, id: String) -> TestResult<String> {
    let id = finish_lane_save(&saved_peer(root), file, HOLDER_SESSION, id)?;
    advance_integration(root);
    Ok(id)
}

fn save_second_reservation(root: &Path) -> TestResult {
    save_on_lane(&saved_peer(root), "other.rs", "second")?;
    advance_integration(root);
    refresh_extents(root)
}

pub(super) fn advance_integration(root: &Path) {
    GIT.run_without_hooks(root, ["branch", "-f", "integration", "peer"]);
}

pub(super) fn refresh_extents(root: &Path) -> TestResult {
    hook_repository::require_success(
        &hook_repository::run_berth(root, &["board", "--json"])?,
        "refresh extents",
    )
}

/// Claim `path` in `root` for `session`, with the branch `integration` as its target.
pub(super) fn claim_for_integration(root: &Path, path: &str, session: &str) -> TestResult<String> {
    let claimed = hook_repository::run_berth_with_session(
        root,
        &["claim", path, "--target", "integration", "--json"],
        session,
    )?;
    hook_repository::require_success(&claimed, "claim for the integration branch")?;
    hook_repository::claimed_reservation_id(&claimed)
}

pub(super) fn save_on_lane(peer: &Path, file: &str, session: &str) -> TestResult<String> {
    let subject = claim_for_integration(peer, file, session)?;
    finish_lane_save(peer, file, session, subject)
}

fn finish_lane_save(peer: &Path, file: &str, session: &str, subject: String) -> TestResult<String> {
    hook_repository::commit_fixture_file(peer, file)?;
    fixtures::assert_reservation_open(&hook_repository::run_berth_with_session(
        peer,
        &["release", &subject, "--json"],
        session,
    )?);
    Ok(subject)
}

pub(super) const TRANSFERRED_PLAN_HOLD: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "hook-transferred-plan-hold",
        build: |root| {
            let built = build_transferred_plan_hold(root);
            assert!(built.is_ok(), "transferred hold fixture failed: {built:?}");
        },
        ..INCURSION_ANSWERED_LOST_EVIDENCE.repository
    },
    ..INCURSION_ANSWERED_LOST_EVIDENCE
};

pub(super) const TRANSFERRED_PLAN_HOLD_CHECKOUT: &str = ".git/fixture-worktrees/hold-release";
pub(super) const TRANSFERRED_PLAN_HOLD_PHASE: &str = ".git/next-phase-id";

fn build_transferred_plan_hold(root: &Path) -> TestResult {
    CONFIGURED_REPOSITORY.restore_into(root);
    fs::create_dir_all(root.join(".git/fixture-worktrees"))?;
    let holder = root.join(TRANSFERRED_PLAN_HOLD_CHECKOUT);
    GIT.add_worktree_without_hooks(root, &holder, "hold-release", "HEAD");
    hook_repository::checkpoint_phase(&holder, &["check", "file:finished.rs", "--json"])?;
    let edit = serde_json::json!({
        "tool_name": "Edit",
        "cwd": holder,
        "tool_input": {"file_path": holder.join("README.md")},
        "session_id": "director",
    });
    let output = fixtures::spawn_hook_verb(
        Path::new(EXECUTABLE),
        &holder,
        "pre-tool-use",
        &serde_json::to_vec(&edit)?,
        &AmbientHarnessSession::Absent,
    )?;
    hook_repository::require_success(&output, "the plan shrink edit")?;
    let next = hook_repository::run_berth_with_session(
        &holder,
        &["check", "file:README.md", "--json"],
        "director.phase-2",
    )?;
    hook_repository::require_success(&next, "the next phase's check")?;
    let envelope = hook_repository::json_output(&next)?;
    let phase_id = hook_repository::required_string(
        &envelope,
        "/payload/data/acquisition/reservation_id",
        "the next phase's check",
    )?;
    fs::write(root.join(TRANSFERRED_PLAN_HOLD_PHASE), phase_id)?;
    fs::write(holder.join("README.md"), "# Plan for the next phase\n")?;
    GIT.run_without_hooks(&holder, ["add", "README.md"]);
    GIT.run_without_hooks(&holder, ["commit", "--quiet", "-m", "update the plan"]);
    Ok(())
}

pub(super) const PENDING_SIBLING: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "hook-pending-sibling",
        build: |root| {
            let built = build_pending_sibling(root);
            assert!(built.is_ok(), "pending sibling fixture failed: {built:?}");
        },
        ..INCURSION_ANSWERED_LOST_EVIDENCE.repository
    },
    ..INCURSION_ANSWERED_LOST_EVIDENCE
};

/// A reported incursion, and a second worktree that holds each of `STOP_TEXT_FILES`.
pub(super) const INCURSION_BESIDE_STOP_TEXT_FILES: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "hook-incursion-beside-stop-text-files",
        build: |root| {
            let built = build_incursion_beside_stop_text_files(root);
            assert!(built.is_ok(), "stop text fixture failed: {built:?}");
        },
        ..INCURSION_ANSWERED_LOST_EVIDENCE.repository
    },
    ..INCURSION_ANSWERED_LOST_EVIDENCE
};

/// File names that contain the text that ends the facts of an incursion line.
pub(super) const STOP_TEXT_FILES: [&str; 2] = ["NOTES STOP.first.md", "NOTES STOP.second.md"];
pub(super) const STRAYING_CHECKOUT: &str = ".git/fixture-worktrees/straying";

fn build_incursion_beside_stop_text_files(root: &Path) -> TestResult {
    CONFIGURED_REPOSITORY.restore_into(root);
    let incursion = prepare_incursion(root, 1)?;
    hook_repository::require_success(&incursion.output, "incursion hook")?;
    let second = root.join(".git/fixture-worktrees/second-holder");
    hook_repository::add_named_worktree(root, "second-holder", &second)?;
    for path in STOP_TEXT_FILES {
        hook_repository::dirty_source(&second, path)?;
        let scope = format!("file:{path}");
        let claimed = hook_repository::run_berth_with_session(
            &second,
            &["claim", &scope, "--json"],
            HOLDER_SESSION,
        )?;
        hook_repository::require_success(&claimed, "claim")?;
    }
    Ok(())
}

pub(super) const PENDING_SIBLING_STATE: &str = ".git/hook-pending-sibling.json";
pub(super) const PENDING_SIBLING_REQUESTER: &str = ".git/fixture-worktrees/parallel-requester";

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct PendingSibling {
    pub(super) first_id:  String,
    pub(super) second_id: String,
}

fn build_pending_sibling(root: &Path) -> TestResult {
    CONFIGURED_REPOSITORY.restore_into(root);
    let holder = root.join(".git/fixture-worktrees/parallel-holder");
    fs::create_dir_all(root.join(".git/fixture-worktrees"))?;
    GIT.add_worktree_without_hooks(root, &holder, "parallel-holder", "HEAD");
    hook_repository::copy_configuration(root, &holder)?;
    let claim = |path, session| {
        let output =
            hook_repository::run_berth_with_session(&holder, &["claim", path, "--json"], session)?;
        hook_repository::require_success(&output, "phase claim")?;
        hook_repository::claimed_reservation_id(&output)
    };
    let first_id = claim("file:a.rs", "dir-sid.phase-1")?;
    hook_repository::dirty_source(&holder, "a.rs")?;
    hook_repository::dirty_source(&holder, "b.rs")?;
    GIT.run(&holder, ["add", "a.rs"]);
    GIT.run_without_hooks(&holder, ["commit", "--quiet", "-m", "first phase"]);
    let second_id = claim("file:b.rs", "dir-sid.phase-2")?;
    for (id, session, path) in [
        (&first_id, "dir-sid.phase-1", "a.rs"),
        (&second_id, "dir-sid.phase-2", "b.rs"),
    ] {
        let checkpoint =
            hook_repository::run_berth_with_session(&holder, &["release", id, "--json"], session)?;
        fixtures::assert_reservation_open(&checkpoint);
        let checkpoint = hook_repository::json_output(&checkpoint)?;
        assert_eq!(checkpoint["status"], "outstanding", "{checkpoint}");
        assert_eq!(checkpoint["payload"]["data"]["status"], "checkpointed");
        assert_eq!(
            checkpoint["payload"]["data"]["pending_paths"],
            serde_json::json!([path])
        );
        assert!(
            hook_repository::required_string(&checkpoint, "/message", "checkpoint")?.contains(path)
        );
    }
    GIT.run_without_hooks(root, ["merge", "--quiet", "--ff-only", "parallel-holder"]);
    let requester = root.join(PENDING_SIBLING_REQUESTER);
    GIT.add_worktree_without_hooks(root, &requester, "parallel-requester", "HEAD");
    hook_repository::copy_configuration(root, &requester)?;
    fs::write(
        root.join(PENDING_SIBLING_STATE),
        serde_json::to_vec(&PendingSibling {
            first_id,
            second_id,
        })?,
    )?;
    Ok(())
}

fn build_answered_incursion_with_lost_evidence(root: &Path) -> TestResult {
    CONFIGURED_REPOSITORY.restore_into(root);
    let incursion = prepare_incursion(root, 1)?;
    hook_repository::require_success(&incursion.output, "incursion hook")?;
    record_incursions(
        &incursion.straying_root,
        &incursion.straying_reservation_id,
        &incursion.incidents,
    )?;
    build_lost_evidence(root, &root.join(".git/fixture-worktrees"))
}

fn build_lost_evidence(root: &Path, parent: &Path) -> TestResult {
    let trunk_before = GIT.stdout(root, ["rev-parse", "main"]);
    let ReleasedWorkEvidence {
        reservation_id,
        protected_tip,
        ..
    } = settle_integration_evidence(root, parent)?;
    GIT.run(root, ["reset", "--hard", "--quiet", &trunk_before]);
    fs::write(root.join("rewritten.rs"), "// rewritten\n")?;
    GIT.run(root, ["add", "rewritten.rs"]);
    GIT.run(
        root,
        [
            "commit",
            "--quiet",
            "-m",
            "rewrite trunk past the released work",
        ],
    );
    hook_repository::require_success(
        &hook_repository::run_berth(root, &["board", "--json"])?,
        "reconcile lost evidence",
    )?;
    let trunk = GIT.stdout(root, ["rev-parse", "main"]);
    fs::write(
        root.join(STATE),
        serde_json::to_vec(&LostEvidenceState {
            reservation_id,
            protected_tip,
            trunk,
        })?,
    )?;
    Ok(())
}

/// A hook response and the incidents that it reports.
pub(super) struct IncursionObservation {
    pub(super) output:                  Output,
    pub(super) straying_reservation_id: String,
    pub(super) incidents:               Vec<ObservedIncursion>,
    pub(super) straying_root:           PathBuf,
}

pub(super) fn prepare_incursion(
    repository: &Path,
    path_count: usize,
) -> TestResult<IncursionObservation> {
    let UncheckedStray {
        straying_reservation_id,
        straying_root,
        payload,
    } = stray_into_held_files(repository, path_count)?;
    let output = hook_repository::run_post_tool_use(&straying_root, &payload)?;
    let incidents = observed_incursions(repository, path_count)?;
    Ok(IncursionObservation {
        output,
        straying_reservation_id,
        incidents,
        straying_root,
    })
}

/// One Bash call that changed files of other holders, before its hook ran.
pub(super) struct UncheckedStray {
    pub(super) straying_reservation_id: String,
    pub(super) straying_root:           PathBuf,
    pub(super) payload:                 serde_json::Value,
}

/// Change `path_count` files that other worktrees hold, and leave the hook to the caller.
pub(super) fn stray_into_held_files(
    repository: &Path,
    path_count: usize,
) -> TestResult<UncheckedStray> {
    let worktrees = repository.join(".git/fixture-worktrees");
    fs::create_dir_all(&worktrees)?;
    for index in 0..path_count {
        let holder_root = worktrees.join(format!("holder-{index}"));
        hook_repository::add_named_worktree(repository, &format!("holder-{index}"), &holder_root)?;
        hook_repository::dirty_source(&holder_root, &format!("path-{index}.rs"))?;
        let scope = format!("file:path-{index}.rs");
        let holder = hook_repository::run_berth_with_session(
            &holder_root,
            &["claim", &scope, "--json"],
            &format!("incursion-holder-{index}"),
        )?;
        hook_repository::require_success(&holder, "incursion holder claim")?;
    }
    let straying_root = repository.join(STRAYING_CHECKOUT);
    hook_repository::add_named_worktree(repository, "straying", &straying_root)?;
    let straying = hook_repository::run_berth_with_session(
        &straying_root,
        &["claim", "file:straying.rs", "--json"],
        INCURSION_SESSION,
    )?;
    hook_repository::require_success(&straying, "straying claim")?;
    let straying_reservation_id = hook_repository::claimed_reservation_id(&straying)?;
    let payload = hook_repository::begin_bash(&straying_root, INCURSION_SESSION)?;
    for index in 0..path_count {
        fs::write(
            straying_root.join(format!("path-{index}.rs")),
            "// entered\n",
        )?;
    }
    Ok(UncheckedStray {
        straying_reservation_id,
        straying_root,
        payload,
    })
}

pub(super) fn observed_incursions(
    repository_root: &Path,
    path_count: usize,
) -> TestResult<Vec<ObservedIncursion>> {
    let board = hook_repository::run_berth(repository_root, &["board", "--json"])?;
    hook_repository::require_success(&board, "incursion board")?;
    let envelope = hook_repository::json_output(&board)?;
    let entries = hook_repository::required_array(
        &envelope,
        "/payload/data/outstanding_incursions/entries",
        "incursion board",
    )?;
    (0..path_count)
        .map(|index| {
            let path = format!("path-{index}.rs");
            let entry = entries
                .iter()
                .find(|entry| {
                    entry["entered_paths"]
                        .as_array()
                        .is_some_and(|paths| paths.iter().any(|entered| *entered == path))
                })
                .ok_or_else(|| {
                    hook_repository::failure(format!(
                        "the board should report an incursion into {path}"
                    ))
                })?;
            Ok(ObservedIncursion {
                incident_id:            hook_repository::required_string(
                    entry,
                    "/incident_id",
                    "incursion entry",
                )?
                .to_owned(),
                foreign_reservation_id: hook_repository::required_string(
                    entry,
                    "/foreign_reservation_ids/0",
                    "incursion entry",
                )?
                .to_owned(),
            })
        })
        .collect()
}
pub(super) fn record_incursions(
    straying_root: &Path,
    straying_reservation_id: &str,
    incidents: &[ObservedIncursion],
) -> TestResult {
    for incident in incidents {
        let recorded = hook_repository::run_berth_with_session(
            straying_root,
            &[
                "resolve",
                straying_reservation_id,
                "--incursion",
                &incident.incident_id,
                "--json",
            ],
            INCURSION_SESSION,
        )?;
        hook_repository::require_success(&recorded, "incursion answer")?;
    }
    Ok(())
}
pub(super) fn settle_integration_evidence(
    repository: &Path,
    worktrees: &Path,
) -> TestResult<ReleasedWorkEvidence> {
    let integrated_root = worktrees.join("integrated");
    hook_repository::add_named_worktree(repository, "integrated", &integrated_root)?;
    let source = "src/integrated.rs";
    fs::create_dir_all(integrated_root.join("src"))?;
    fs::write(integrated_root.join(source), "// released work\n")?;
    hook_repository::run_git(&integrated_root, &["add", source])?;
    hook_repository::run_git(
        &integrated_root,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "released work",
        ],
    )?;
    let claimed = hook_repository::run_berth_with_session(
        &integrated_root,
        &["claim", &format!("file:{source}"), "--json"],
        EVIDENCE_SESSION,
    )?;
    hook_repository::require_success(&claimed, "released work claim")?;
    let reservation_id = hook_repository::claimed_reservation_id(&claimed)?;
    let released =
        hook_repository::run_berth(&integrated_root, &["release", &reservation_id, "--json"])?;
    fixtures::assert_reservation_open(&released);
    let protected_tip = hook_repository::required_string(
        &hook_repository::json_output(&released)?,
        "/payload/data/protected_tip",
        "released work release",
    )?
    .to_owned();

    hook_repository::run_git(
        repository,
        &[
            "-c",
            "commit.gpgsign=false",
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "integrate released work",
            "integrated",
        ],
    )?;
    let reconciled = hook_repository::run_berth(repository, &["board", "--json"])?;
    hook_repository::require_success(&reconciled, "settle integrated reservation")?;
    let settled = hook_repository::run_berth(repository, &["release", &reservation_id, "--json"])?;
    hook_repository::require_success(&settled, "automatic integration settlement")?;
    assert_eq!(
        hook_repository::json_output(&settled)?["payload"]["data"]["status"],
        "already_settled"
    );
    assert_eq!(
        hook_repository::json_output(&settled)?["payload"]["data"]["evidence"]["status"],
        "integrated"
    );
    Ok(ReleasedWorkEvidence {
        reservation_id,
        protected_tip,
        reporting_root: integrated_root,
    })
}

/// Repository preparation for the hook tests and the template builder.
pub(super) mod hook_repository {
    use std::error::Error;
    use std::fs;
    use std::path::Path;
    use std::process::Output;

    use serde_json::Value;

    use super::reader_compat_hooks::begin_bash_with;
    use crate::fixtures;
    use crate::fixtures::AmbientHarnessSession;
    use crate::fixtures::CLAUDE_CODE_SESSION_ENVIRONMENT;
    use crate::fixtures::GitDriver;
    use crate::fixtures::LedgerFixture;
    use crate::fixtures::LedgerTemplate;
    use crate::fixtures::OptionalLocks;
    use crate::fixtures::RepositoryTemplate;
    use crate::fixtures::berth_command;
    use crate::git_configuration;
    use crate::prepared_lock_tests::HOOK_WORKTREE;

    type TestResult<T = ()> = Result<T, Box<dyn Error>>;
    const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");
    const GIT: GitDriver = GitDriver {
        executable:          BERTH_EXECUTABLE,
        optional_locks:      OptionalLocks::Taken,
        cleared_environment: &[],
    };
    /// The trunk branch every fixture repository configures.
    pub(crate) const TRUNK_BRANCH: &str = "main";
    pub(crate) const CONFIGURATION_PATH: &str = ".claude/config/berth.toml";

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
    pub(crate) const GIT_REPOSITORY: LedgerTemplate = GIT_ONLY.before_run();
    pub(crate) const INITIALIZED_REPOSITORY: LedgerTemplate = INITIALIZED.before_run();
    pub(crate) const CONFIGURED_REPOSITORY: LedgerTemplate = CONFIGURED.before_run();

    /// An initialized repository with an unborn trunk.
    pub(crate) const UNBORN_REPOSITORY: LedgerTemplate = RepositoryTemplate {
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

    pub(crate) const HELD_EDIT_SESSION: &str = "locked-edit-session";

    /// A Claude Code session holds `held.rs` before the hook runs.
    pub(crate) const HELD_EDIT_REPOSITORY: LedgerTemplate = LedgerTemplate {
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

    pub(crate) const BUSY_EDIT_SESSION: &str = "busy-edit-session";
    pub(crate) const BUSY_EDIT_FOREIGN_ID_PATH: &str = ".git/hook-busy-edit-foreign-id";

    /// The acting session holds one path. A foreign checkout holds live work.
    pub(crate) const BUSY_EDIT_REPOSITORY: LedgerTemplate = LedgerTemplate {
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

    pub(crate) fn checkpoint_phase(holder: &Path, acquisition: &[&str]) -> TestResult {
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

    pub(crate) fn dirty_source(root: &Path, path: &str) -> TestResult {
        let file = root.join(path);
        let parent = file
            .parent()
            .ok_or_else(|| failure("dirty source needs a parent"))?;
        fs::create_dir_all(parent)?;
        fs::write(file, "// uncommitted holder work\n")?;
        Ok(())
    }

    pub(crate) fn build_initialized_repository(root: &Path) -> TestResult {
        build_git_repository(root)?;
        let initialized = run_berth(root, &["init", "--json"])?;
        require_success(&initialized, "cargo-berth init")
    }

    pub(crate) fn build_git_repository(root: &Path) -> TestResult {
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

    pub(crate) fn run_berth(repository_root: &Path, arguments: &[&str]) -> TestResult<Output> {
        Ok(berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
            .args(arguments)
            .current_dir(repository_root)
            .env_remove("CARGO_BERTH_RUN")
            .env_remove("CARGO_BERTH_SESSION_ID")
            .output()?)
    }

    pub(crate) fn run_berth_with_session(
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
    pub(crate) fn run_berth_with_claude_code_session(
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

    pub(crate) fn run_git(repository_root: &Path, arguments: &[&str]) -> TestResult {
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

    pub(crate) fn require_success(output: &Output, operation: &str) -> TestResult {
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

    pub(crate) fn json_output(output: &Output) -> TestResult<Value> {
        serde_json::from_slice(&output.stdout).map_err(Into::into)
    }

    pub(crate) fn required_string<'value>(
        value: &'value Value,
        pointer: &str,
        context: &str,
    ) -> TestResult<&'value str> {
        value
            .pointer(pointer)
            .and_then(Value::as_str)
            .ok_or_else(|| failure(format!("{context} should carry string {pointer}")))
    }

    pub(crate) fn required_array<'value>(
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

    pub(crate) fn failure(message: impl Into<String>) -> Box<dyn Error> {
        std::io::Error::other(message.into()).into()
    }

    pub(crate) fn claimed_reservation_id(claimed: &Output) -> TestResult<String> {
        let envelope = json_output(claimed)?;
        Ok(required_string(&envelope, "/payload/data/reservation_id", "claim")?.to_owned())
    }

    pub(crate) fn begin_bash(root: &Path, session: &str) -> TestResult<Value> {
        begin_bash_with(Path::new(BERTH_EXECUTABLE), root, session)
    }

    pub(crate) fn add_named_worktree(repository: &Path, branch: &str, root: &Path) -> TestResult {
        GIT.add_worktree_without_hooks(repository, root, branch, "HEAD");
        copy_configuration(repository, root)
    }

    pub(crate) fn copy_configuration(repository: &Path, root: &Path) -> TestResult {
        let configuration_path = root.join(CONFIGURATION_PATH);
        let configuration_directory = configuration_path
            .parent()
            .ok_or_else(|| failure("worktree configuration should have a parent"))?;
        fs::create_dir_all(configuration_directory)?;
        fs::copy(repository.join(CONFIGURATION_PATH), configuration_path)?;
        Ok(())
    }

    pub(crate) fn run_post_tool_use(
        working_directory: &Path,
        payload: &Value,
    ) -> TestResult<Output> {
        run_post_tool_use_with_ambient_session(
            working_directory,
            payload,
            &AmbientHarnessSession::Absent,
        )
    }

    pub(crate) fn run_post_tool_use_with_ambient_session(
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

    pub(crate) fn commit_fixture_file(root: &Path, path: &str) -> TestResult {
        fs::write(root.join(path), "new file\n")?;
        GIT.run_without_hooks(root, ["add", path]);
        GIT.run_without_hooks(root, ["commit", "-qm", path]);
        Ok(())
    }

    pub(crate) fn claim_path(root: &Path, path: &str, session: &str) -> TestResult<String> {
        let claimed =
            run_berth_with_session(root, &["claim", &format!("file:{path}"), "--json"], session)?;
        require_success(&claimed, "claim")?;
        claimed_reservation_id(&claimed)
    }
}
