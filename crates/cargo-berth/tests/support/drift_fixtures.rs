// Shared starting histories and fixture operations.

use crate::fixtures::CONFIGURATION_PATH;
use crate::fixtures::FIRST_RUN;
use crate::fixtures::GitDriver;
use crate::fixtures::OptionalLocks;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::SESSION_ENVIRONMENT;
use crate::fixtures::berth_command;
use crate::fixtures::build_scratch_repository as build_git_repository;

/// The `cargo-berth` a managed hook must run, in place of any installed copy.
pub(super) const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");

/// Committed berth policy and an empty ledger, copied with fresh checkout owners.
///
/// Most drift tests start here, so the setup script builds it before they start.
pub(super) const INITIALIZED_REPOSITORY: LedgerTemplate = RepositoryTemplate {
    executable: BERTH_EXECUTABLE,
    name:       "drift-initialized",
    build:      build_initialized_repository,
}
.before_run();

/// How this file drives git: no optional locks, clearing what its fixtures set for themselves.
pub(super) const GIT: GitDriver = GitDriver {
    executable:          BERTH_EXECUTABLE,
    optional_locks:      OptionalLocks::Refused,
    cleared_environment: &[BYPASS_ENVIRONMENT, RUN_ENVIRONMENT],
};

pub(super) use std::fs;
pub(super) use std::path::Path;
pub(super) use std::path::PathBuf;
pub(super) use std::process::Output;

pub(super) use tempfile::TempDir;
pub(super) use tempfile::tempdir;

use crate::fixtures;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::LedgerTemplate;
use crate::recorded_history;

pub(super) const BYPASS_ENVIRONMENT: &str = "CARGO_BERTH_BYPASS";

pub(super) const THIRD_RUN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d";

pub(super) const POST_COMMIT_ENVIRONMENT: &str = "CARGO_BERTH_POST_COMMIT";

pub(super) const RUN_ENVIRONMENT: &str = "CARGO_BERTH_RUN";

/// Where the holder standing over a widening subject's scopes is, and in what state.
///
/// A widening asks the one foreignness question the pre-edit hook asks, so a same-worktree
/// holder is foreign only while another *presented* run holds it `Active`. These are the
/// two same-worktree standings that question declines --- released and awaiting
/// integration, and claimed under an identity the engine issued for itself --- and the one
/// standing it accepts.
#[derive(Clone, Copy, Debug)]
pub(super) enum OverlappedHolderStanding {
    /// This worktree, another run, released and awaiting integration.
    HereAwaitingIntegration,
    /// This worktree, claimed by post-commit drift under an identity nobody presented.
    HereUnderAnEngineIssuedIdentity,
    /// Another worktree, held `Active` by a run that presented its identity.
    InAnotherWorktreeUnderAPresentedRun,
}

/// Add a real worktree beside the repository, the second party berth has always refused.
///
/// A distinct `--run` inside one worktree now names a second party too, but only a real
/// worktree can hold a reservation of its own alongside another run's. The returned
/// directory owns the worktree and must outlive its use.
pub(super) fn foreign_worktree(repository: &TempDir, name: &str) -> (TempDir, PathBuf) {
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

/// Give a foreign holder actual work that can conflict when its branch merges.
pub(super) fn dirty_source(repository_root: &Path, path: &str) {
    let target = repository_root.join(path);
    fs::create_dir_all(target.parent().expect("held path has a parent"))
        .expect("held directory should exist");
    fs::write(target, "uncommitted holder work\n").expect("held path should write");
}

pub(super) fn initialized_repository() -> TempDir { INITIALIZED_REPOSITORY.instantiate() }

pub(super) fn build_initialized_repository(repository_root: &Path) {
    build_scratch_repository(repository_root);
    assert!(
        run_berth(repository_root, &["init", "--json"])
            .status
            .success()
    );
    git(repository_root, &["add", "--force", CONFIGURATION_PATH]);
    // Init already saved the identity. The gate test checks that this commit leaves it unchanged.
    GIT.run_without_hooks(
        repository_root,
        ["commit", "--quiet", "-m", "configure berth"],
    );
}

pub(super) fn build_scratch_repository(repository_root: &Path) {
    build_git_repository(repository_root, GIT);
}

pub(super) fn claim(repository_root: &Path, scope: &str, run: &str) -> String {
    let claimed = run_berth(
        repository_root,
        &["claim", scope, "--run", run, "--why", "test work", "--json"],
    );
    assert!(
        claimed.status.success(),
        "claim failed: {}",
        String::from_utf8_lossy(&claimed.stdout)
    );
    json_output(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("claim should return a reservation id")
        .to_owned()
}

/// Claim `scope` over another reservation with `overlap_answer`, the `--override` or `--after`
/// arguments and their `--overlap-why`.
pub(super) fn claim_with_overlap_answer(
    repository_root: &Path,
    scope: &str,
    run: &str,
    overlap_answer: &[&str],
) -> String {
    let mut arguments = vec![
        "claim",
        scope,
        "--run",
        run,
        "--why",
        "test overlapping work",
    ];
    arguments.extend_from_slice(overlap_answer);
    arguments.push("--json");
    let claimed = run_berth(repository_root, &arguments);
    fixtures::assert_success(&claimed);
    fixtures::claim_id(&claimed)
}

pub(super) fn post_commit_drift(repository_root: &Path, arguments: &[&str]) -> Output {
    let mut command_arguments = vec!["drift", "--full"];
    command_arguments.extend_from_slice(arguments);
    command_arguments.push("--json");
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(command_arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(POST_COMMIT_ENVIRONMENT, "1")
        .output()
        .expect("post-commit drift should run")
}

pub(super) fn cheap_post_commit_drift(repository_root: &Path) -> Output {
    berth_command(BERTH_EXECUTABLE)
        .args(["drift", "--json"])
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .env(POST_COMMIT_ENVIRONMENT, "1")
        .output()
        .expect("cheap post-commit drift should run")
}

pub(super) fn json_output(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).expect("command should render JSON")
}

pub(super) fn run_berth(repository_root: &Path, arguments: &[&str]) -> Output {
    berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(arguments)
        .current_dir(repository_root)
        .env_remove(BYPASS_ENVIRONMENT)
        .env_remove(RUN_ENVIRONMENT)
        .env_remove(POST_COMMIT_ENVIRONMENT)
        .env_remove(SESSION_ENVIRONMENT)
        .output()
        .expect("cargo-berth should run")
}

pub(super) fn git(repository_root: &Path, arguments: &[&str]) {
    GIT.run(repository_root, arguments);
}

pub(super) const HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_CHECKPOINT: LedgerTemplate =
    recorded_history::template(
        "drift-widening-over-an-overlapped-holder-checkpoint",
        |destination| {
            build_history_widening_over_an_overlapped_holder(
                destination,
                OverlappedHolderStanding::HereAwaitingIntegration,
            );
        },
    );

pub(super) const HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_ENGINE: LedgerTemplate =
    recorded_history::template(
        "drift-widening-over-an-overlapped-holder-engine",
        |destination| {
            build_history_widening_over_an_overlapped_holder(
                destination,
                OverlappedHolderStanding::HereUnderAnEngineIssuedIdentity,
            );
        },
    );

pub(super) const HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_FOREIGN: LedgerTemplate =
    recorded_history::template(
        "drift-widening-over-an-overlapped-holder-foreign",
        |destination| {
            build_history_widening_over_an_overlapped_holder(
                destination,
                OverlappedHolderStanding::InAnotherWorktreeUnderAPresentedRun,
            );
        },
    );

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct WideningOverAnOverlappedHolderHistory {
    pub(super) holder_id:  String,
    pub(super) subject_id: String,
    pub(super) probe_root: PathBuf,
}

const PROBE_AND_HOLDER: LedgerTemplate =
    recorded_history::template("drift-probe-and-holder", |root| {
        let repository = initialized_repository();
        let (_probe_directory, probe_root) = foreign_worktree(&repository, "probe");
        let (_holder_directory, holder_root) = foreign_worktree(&repository, "holder");
        recorded_history::save(root, repository.path(), &(probe_root, holder_root));
    });

fn build_history_widening_over_an_overlapped_holder(
    destination: &Path,
    standing: OverlappedHolderStanding,
) {
    let repository = PROBE_AND_HOLDER.instantiate();
    let (probe_root, holder_root): (PathBuf, PathBuf) = recorded_history::read(repository.path());
    let (holder_id, subject_id) = match standing {
        OverlappedHolderStanding::HereAwaitingIntegration => {
            // The holder must carry unintegrated work, or releasing it leaves nothing to
            // integrate, its evidence reads as clear, and it stops blocking edits at all.
            GIT.run_without_hooks(
                repository.path(),
                ["switch", "--quiet", "-c", "holder-phase"],
            );
            fs::create_dir_all(repository.path().join("shared"))
                .expect("held scope directory should exist");
            fs::write(repository.path().join("shared/held.txt"), "holder work\n")
                .expect("held path should write");
            git(repository.path(), &["add", "shared/held.txt"]);
            git(
                repository.path(),
                &["commit", "--quiet", "-m", "holder work"],
            );
            let holder_id = claim(repository.path(), "file:shared/held.txt", FIRST_RUN);
            let checkpointed = run_berth(repository.path(), &["release", &holder_id, "--json"]);
            fixtures::assert_reservation_open(&checkpointed);
            assert_eq!(
                json_output(&checkpointed)["payload"]["data"]["status"],
                "checkpointed"
            );
            (
                holder_id,
                claim(repository.path(), "tree:shared", SECOND_RUN),
            )
        },
        OverlappedHolderStanding::HereUnderAnEngineIssuedIdentity => {
            fs::create_dir_all(repository.path().join("shared"))
                .expect("held scope directory should exist");
            fs::write(repository.path().join("shared/held.txt"), "engine-issued\n")
                .expect("held path should write");
            let first_touched = post_commit_drift(repository.path(), &[]);
            assert!(first_touched.status.success());
            let holder_id = json_output(&first_touched)["payload"]["data"]["widening"]
                ["acquisition"]["reservation_id"]
                .as_str()
                .expect("the post-write first touch should return a reservation id")
                .to_owned();
            (
                holder_id,
                claim(repository.path(), "tree:shared", SECOND_RUN),
            )
        },
        OverlappedHolderStanding::InAnotherWorktreeUnderAPresentedRun => {
            dirty_source(&holder_root, "shared/held.txt");
            let holder_id = claim(&holder_root, "file:shared/held.txt", FIRST_RUN);
            let subject_id = claim_with_overlap_answer(
                repository.path(),
                "tree:shared",
                SECOND_RUN,
                &[
                    "--override",
                    &holder_id,
                    "--overlap-why",
                    "the shared edit was reviewed",
                ],
            );
            (holder_id, subject_id)
        },
    };

    recorded_history::save(
        destination,
        repository.path(),
        &WideningOverAnOverlappedHolderHistory {
            holder_id,
            subject_id,
            probe_root,
        },
    );
}

pub(super) fn commit_entering_path(root: &Path, path: &str, contents: &str) -> String {
    commit_path_without_hooks(root, path, contents);
    git_stdout(root, &["rev-parse", "HEAD"]).trim().to_owned()
}

/// Disable hooks and set a commit time after the claims.
pub(super) fn commit_path_without_hooks(root: &Path, path: &str, contents: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().expect("entered path parent"))
        .expect("entered directory writes");
    fs::write(file, contents).expect("entered path writes");
    git(root, &["add", path]);
    let committed = git_output_with_environment(
        root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "enter foreign scope",
        ],
        "GIT_COMMITTER_DATE",
        "2030-01-01T00:00:00Z",
    );
    fixtures::assert_success(&committed);
}

pub(super) fn git_stdout(repository_root: &Path, arguments: &[&str]) -> String {
    GIT.stdout(repository_root, arguments)
}

pub(super) fn git_output_with_environment(
    repository_root: &Path,
    arguments: &[&str],
    name: &str,
    value: &str,
) -> Output {
    GIT.output_with_environment(repository_root, arguments, name, value)
}

pub(super) const HISTORY_RELEASED_SIBLING: LedgerTemplate =
    recorded_history::template("drift-released-sibling", build_released_sibling);

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct ReleasedSiblingHistory {
    pub(super) released_commit: String,
    pub(super) staying_id:      String,
    pub(super) holder_id:       String,
}

fn build_released_sibling(destination: &Path) {
    let repository = initialized_repository();
    GIT.run_without_hooks(repository.path(), ["switch", "--quiet", "-c", "phase"]);
    let (holder_directory, holder_root) = foreign_worktree(&repository, "holder");
    dirty_source(&holder_root, "shared/held.txt");
    let holder_id = claim(&holder_root, "file:shared/held.txt", SECOND_RUN);
    let released_id = claim(repository.path(), "file:released.txt", FIRST_RUN);
    let base = git_stdout(repository.path(), &["rev-parse", "HEAD"]);
    let released_commit =
        commit_entering_path(repository.path(), "shared/held.txt", "released work\n");
    let checkpointed = run_berth(repository.path(), &["release", &released_id, "--json"]);
    fixtures::assert_reservation_open(&checkpointed);
    assert_eq!(
        json_output(&checkpointed)["payload"]["data"]["status"],
        "checkpointed"
    );

    let staying = run_berth(
        repository.path(),
        &[
            "claim",
            "file:staying.txt",
            "--run",
            FIRST_RUN,
            "--head",
            &base,
            "--json",
        ],
    );
    assert!(staying.status.success(), "{staying:?}");
    let staying = json_output(&staying);
    let staying_id = staying["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("staying reservation id")
        .to_owned();
    commit_entering_path(repository.path(), "staying.txt", "staying work\n");
    recorded_history::save(
        destination,
        repository.path(),
        &ReleasedSiblingHistory {
            released_commit,
            staying_id,
            holder_id,
        },
    );
    drop(holder_directory);
}

pub(super) const COMMITTED_INCURSION: LedgerTemplate =
    recorded_history::template("drift-committed-incursion", |destination| {
        let repository = initialized_repository();
        let (subject_directory, subject_root) =
            foreign_worktree(&repository, "commit-entry-subject");
        dirty_source(repository.path(), "shared/entered.txt");
        dirty_source(repository.path(), "shared/local.txt");
        dirty_source(repository.path(), "shared/authored.txt");
        let holder_id = claim(repository.path(), "tree:shared", FIRST_RUN);
        let subject_id = claim(&subject_root, "file:own.txt", SECOND_RUN);
        let entering_commit =
            commit_entering_path(&subject_root, "shared/entered.txt", "entered\n");

        recorded_history::save(
            destination,
            repository.path(),
            &CommittedIncursionHistory {
                subject_root,
                subject_id,
                holder_id,
                entering_commit,
            },
        );
        drop(subject_directory);
    });
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CommittedIncursionHistory {
    pub(super) subject_root:    PathBuf,
    pub(super) subject_id:      String,
    pub(super) holder_id:       String,
    pub(super) entering_commit: String,
}

/// One phase in a linked worktree, recorded before the tested rebase.
///
/// The phase committed its claimed path and one path its reservation does not cover.
/// Then main gained a path that the worktree never opened.
pub(super) const PHASE_BEFORE_REBASE: LedgerTemplate =
    recorded_history::template("drift-phase-before-rebase", |destination| {
        let repository = initialized_repository();
        let worktree_parent = tempdir().expect("worktree parent should exist");
        let feature = worktree_parent.path().join("feature");
        GIT.add_worktree_without_hooks(repository.path(), &feature, "feature", "HEAD");
        let reservation_id = claim(&feature, "file:claimed.txt", FIRST_RUN);
        fs::write(feature.join("claimed.txt"), "phase\n").expect("claimed path should write");
        fs::write(feature.join("phase-extra.txt"), "phase\n").expect("extra path should write");
        git(&feature, &["add", "claimed.txt", "phase-extra.txt"]);
        git(&feature, &["commit", "--quiet", "-m", "phase work"]);
        fs::write(repository.path().join("upstream.txt"), "upstream\n")
            .expect("upstream path should write");
        git(repository.path(), &["add", "upstream.txt"]);
        git(
            repository.path(),
            &["commit", "--quiet", "-m", "upstream work"],
        );

        recorded_history::save(
            destination,
            repository.path(),
            &PhaseBeforeRebase {
                feature,
                reservation_id,
            },
        );
        drop(worktree_parent);
    });
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct PhaseBeforeRebase {
    pub(super) feature:        PathBuf,
    pub(super) reservation_id: String,
}

/// A main lane with its own claim after `integration` received two commits.
///
/// `integration` committed a path its holder claimed and one free path, and the holder
/// still edits the claimed path. A child lane targets `integration`, so it reads as a trunk.
pub(super) const INTEGRATED_MERGE: LedgerTemplate =
    recorded_history::template("drift-integrated-merge", |destination| {
        let repo = IntegrationRepository::new(BERTH_EXECUTABLE);
        let lane = repo.main_lane("receiving-unit");
        let child = repo.lane("child-unit", "integration");
        fixtures::assert_success(&repo.claim(&child, "file:child.txt", THIRD_RUN, None));
        let claim = repo.claim(&lane, "file:own.txt", SECOND_RUN, None);
        fixtures::assert_success(&claim);
        let reservation_id = json_output(&claim)["payload"]["data"]["reservation_id"]
            .as_str()
            .expect("id")
            .to_owned();
        fixtures::assert_success(&repo.claim(&repo.integration, "file:held.txt", FIRST_RUN, None));
        commit_entering_path(&repo.integration, "held.txt", "integrated held content\n");
        commit_entering_path(
            &repo.integration,
            "received.txt",
            "integrated free content\n",
        );
        fs::write(repo.integration.join("held.txt"), "holder still working\n")
            .expect("holder edit");

        recorded_history::save(
            destination,
            repo.root(),
            &IntegratedMerge {
                lane,
                reservation_id,
            },
        );
    });
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct IntegratedMerge {
    pub(super) lane:           PathBuf,
    pub(super) reservation_id: String,
}

/// A claim that drift widened onto `design.md`, beside a clean worktree of another holder.
///
/// The claimed file has uncommitted work, so a claim of it from the other worktree needs an answer.
pub(super) const DRIFT_ADDED_FILE_BESIDE_ANOTHER_WORKTREE: LedgerTemplate =
    recorded_history::template("drift-added-file-beside-another-worktree", |destination| {
        let repository = initialized_repository();
        let reservation_id = add_files_by_drift(repository.path(), &["design.md"]);
        fs::write(repository.path().join("claimed.txt"), "work\n")
            .expect("claimed file should write");
        let (foreign_directory, foreign_root) = foreign_worktree(&repository, "answered");

        recorded_history::save(
            destination,
            repository.path(),
            &DriftAddedFileBesideAnotherWorktree {
                reservation_id,
                foreign_root,
            },
        );
        drop(foreign_directory);
    });
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct DriftAddedFileBesideAnotherWorktree {
    pub(super) reservation_id: String,
    pub(super) foreign_root:   PathBuf,
}

/// Commit `files`, claim `claimed.txt`, edit `files`, and let a cheap comparison add them.
/// Return the reservation ID.
pub(super) fn add_files_by_drift(root: &Path, files: &[&str]) -> String {
    for file in files {
        fs::write(root.join(file), "original\n").expect("tracked file should write");
        git(root, &["add", file]);
    }
    git(root, &["commit", "--quiet", "-m", "tracked files"]);
    let reservation_id = claim(root, "file:claimed.txt", FIRST_RUN);
    assert_eq!(
        json_output(&cheap_post_commit_drift(root))["status"],
        "clear"
    );
    for file in files {
        fs::write(root.join(file), "edited\n").expect("tracked file should edit");
    }
    assert_eq!(
        json_output(&cheap_post_commit_drift(root))["status"],
        "widened"
    );
    reservation_id
}
