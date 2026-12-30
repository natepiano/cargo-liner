//! Lane preparation before live integration and cover transitions.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

use crate::INITIAL_INTEGRATION_PAIR;
use crate::fixtures;
use crate::fixtures::FIRST_RUN;
use crate::fixtures::FixtureCommand;
use crate::fixtures::GitDriver;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::LedgerFixture;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::OptionalLocks;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::TemplateBuildTiming;
use crate::fixtures::berth_command;
use crate::git_configuration;

const GIT: GitDriver = GitDriver {
    executable:          env!("CARGO_BIN_EXE_cargo-berth"),
    optional_locks:      OptionalLocks::Refused,
    cleared_environment: &[
        "CARGO_BERTH_RUN",
        "CARGO_BERTH_SESSION_ID",
        "CARGO_BERTH_BYPASS",
    ],
};
pub(super) const STATE: &str = ".git/integration-preparation-id";

pub(super) const ENDED_FIRST_COVER: LedgerTemplate = LedgerTemplate {
    repository:   RepositoryTemplate {
        executable: env!("CARGO_BIN_EXE_cargo-berth"),
        name:       "ended-first-cover",
        build:      build_ended_first_cover,
    },
    ledger:       LedgerFixture::Recorded,
    build_timing: TemplateBuildTiming::BeforeRun,
};

pub(super) const MERGE_EXTENT_LANES_READY: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "merge-extent-lanes-ready",
        build: build_merge_extent_lanes,
        ..ENDED_FIRST_COVER.repository
    },
    ..ENDED_FIRST_COVER
};

pub(super) const RELEASE_LANE_READY: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "release-lane-ready",
        build: build_release_lane,
        ..ENDED_FIRST_COVER.repository
    },
    ..ENDED_FIRST_COVER
};

pub(super) const MERGE_REQUESTER: &str = "merge-requester";

pub(super) const MERGED_TRUNK_ONLY: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "merged-trunk-only",
        build: |root| build_merged_trunk(root, BranchWork::TrunkOnly),
        ..ENDED_FIRST_COVER.repository
    },
    ..ENDED_FIRST_COVER
};

pub(super) const MERGED_TRUNK_WITH_OWN_WORK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "merged-trunk-with-own-work",
        build: |root| build_merged_trunk(root, BranchWork::OwnChange),
        ..ENDED_FIRST_COVER.repository
    },
    ..ENDED_FIRST_COVER
};

#[derive(Clone, Copy)]
enum BranchWork {
    TrunkOnly,
    OwnChange,
}

const PENDING_LANE: &str = "pending-merge-lane";
pub(super) const PENDING_REQUESTER: &str = "pending-merge-requester";
const SIDE_BRANCH: &str = "side";

const PENDING_TRUNK_MERGE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "pending-trunk-merge",
        build: build_pending_trunk_merge,
        ..ENDED_FIRST_COVER.repository
    },
    ..ENDED_FIRST_COVER
};

pub(super) const PENDING_INTEGRATION_MERGE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "pending-integration-merge",
        build: |root| start_pending_merge(root, IntegrationRepository::INTEGRATION_BRANCH),
        ..PENDING_TRUNK_MERGE.repository
    },
    ..PENDING_TRUNK_MERGE
};

pub(super) const PENDING_SIDE_MERGE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "pending-side-merge",
        build: |root| start_pending_merge(root, SIDE_BRANCH),
        ..PENDING_TRUNK_MERGE.repository
    },
    ..PENDING_TRUNK_MERGE
};

fn start_pending_merge(root: &Path, parent: &str) {
    PENDING_TRUNK_MERGE.restore_into(root);
    let lane = IntegrationRepository::recorded_checkout(root, PENDING_LANE);
    let merge = fixtures::git_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["merge", "--no-ff", "--no-commit", parent])
        .current_dir(&lane)
        .output()
        .expect("pending merge should run");
    assert_eq!(
        merge.status.code(),
        Some(1),
        "the merge should have a conflict"
    );
    let integration =
        IntegrationRepository::recorded_checkout(root, IntegrationRepository::INTEGRATION_BRANCH);
    commit_tracked_file(&integration, "later.txt", "second\n", "advance target");
    fs::write(lane.join("staged.txt"), "lane edit\n").expect("staged edit should write");
    GIT.run(&lane, ["add", "staged.txt"]);
    fs::write(lane.join("manual.txt"), "manual branch work\n").expect("manual edit should write");
    // Each check reuses the holder extent that this board writes to the journal.
    drop(IntegrationRepository::board_at(GIT.executable, root));
}

pub(super) const NEWER_TRUNK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "newer-trunk-extent",
        build: build_newer_trunk,
        ..ENDED_FIRST_COVER.repository
    },
    ..ENDED_FIRST_COVER
};

fn build_newer_trunk(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane("older-lane", "integration");
    let holder = repo.lane("foreign-holder", "main");
    let own = repo.claim(&lane, "file:own.txt", FIRST_RUN, None);
    let foreign = repo.claim(&holder, "file:foreign.txt", SECOND_RUN, None);
    fixtures::assert_success(&own);
    fixtures::assert_success(&foreign);
    let id = fixtures::json(&own)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("lane reservation")
        .to_owned();
    repo.commit_file(&lane, "own.txt", "own work\n", "unit work");
    repo.commit_file(
        &repo.integration,
        "foreign.txt",
        "other unit's landed work\n",
        "newer trunk",
    );
    repo.write_recorded_template(root);
    fs::write(root.join(STATE), id).expect("lane reservation id should write");
}

fn merge_repository() -> IntegrationRepository {
    let repo = IntegrationRepository::from_recorded_template(INITIAL_INTEGRATION_PAIR);
    git_configuration::append_git_configuration(repo.root(), "\n[core]\n hooksPath = /dev/null\n")
        .expect("the merge fixture should disable hooks");
    repo
}

fn commit_tracked_file(checkout: &Path, file: &str, contents: &str, message: &str) {
    fs::write(checkout.join(file), contents).expect("the tracked file should change");
    GIT.run(
        checkout,
        ["commit", "--quiet", "-m", message, "--only", "--", file],
    );
}

/// Commit all files for one target revision before the lane merges it.
fn commit_target_files(target: &Path, files: &[(&str, &str)], message: &str) {
    let mut add = vec!["add", "--"];
    for &(file, contents) in files {
        fs::write(target.join(file), contents).expect("the target file should write");
        add.push(file);
    }
    GIT.run(target, add);
    GIT.run(target, ["commit", "--quiet", "-m", message]);
}

fn build_pending_trunk_merge(root: &Path) {
    let repo = merge_repository();
    let target = IntegrationRepository::INTEGRATION_BRANCH;
    commit_target_files(
        &repo.integration,
        &[
            ("conflict.txt", "base\n"),
            ("own.txt", "trunk base\n\n\n\nbranch base\n"),
        ],
        "merge base",
    );
    let lane = repo.lane(PENDING_LANE, target);
    drop(repo.lane(PENDING_REQUESTER, target));
    let claimed = repo.claim(&lane, "file:declared.txt", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    let id = fixtures::json(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("lane reservation id")
        .to_owned();
    commit_tracked_file(
        &lane,
        "conflict.txt",
        "branch conflict\n",
        "branch conflict",
    );
    commit_tracked_file(
        &lane,
        "own.txt",
        "trunk base\n\n\n\nbranch work\n",
        "own branch work",
    );
    let side = repo.lane(SIDE_BRANCH, target);
    repo.commit_file(&side, "side.txt", "side work\n", "side work");
    commit_target_files(
        &repo.integration,
        &[
            ("conflict.txt", "trunk conflict\n"),
            ("own.txt", "trunk work\n\n\n\nbranch base\n"),
            ("imported.txt", "trunk work\n"),
            ("manual.txt", "trunk work\n"),
            ("later.txt", "first\n"),
            ("staged.txt", "base\n"),
        ],
        "target changes before the merge",
    );
    repo.git(&side, &["merge", "--no-edit", target]);
    repo.write_recorded_template(root);
    fs::write(root.join(STATE), id).expect("lane reservation id should write");
}

const MERGED_TRUNK_CLAIM: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "merged-trunk-claim",
        build: build_merged_trunk_claim,
        ..MERGED_TRUNK_ONLY.repository
    },
    ..MERGED_TRUNK_ONLY
};

fn build_merged_trunk_claim(root: &Path) {
    let repo = merge_repository();
    repo.commit_file(
        &repo.integration,
        "shared.txt",
        "trunk base\n\n\n\nbranch base\n",
        "shared base",
    );
    let lane = repo.lane("merged-trunk-lane", "integration");
    drop(repo.lane(MERGE_REQUESTER, IntegrationRepository::INTEGRATION_BRANCH));
    let claimed = repo.claim(&lane, "file:shared.txt", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    let id = fixtures::json(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("lane reservation id")
        .to_owned();
    repo.write_recorded_template(root);
    fs::write(root.join(STATE), id).expect("write the lane reservation ID");
}

fn build_merged_trunk(root: &Path, branch_work: BranchWork) {
    let repo = IntegrationRepository::from_recorded_template(MERGED_TRUNK_CLAIM);
    let lane = repo.recorded_lane("merged-trunk-lane");
    match branch_work {
        BranchWork::TrunkOnly => {
            repo.git(
                &lane,
                &["commit", "--quiet", "--allow-empty", "-m", "lane marker"],
            );
        },
        BranchWork::OwnChange => repo.commit_file(
            &lane,
            "shared.txt",
            "trunk base\n\n\n\nbranch work\n",
            "branch work",
        ),
    }
    commit_tracked_file(
        &repo.integration,
        "shared.txt",
        "trunk work\n\n\n\nbranch base\n",
        "trunk work on the shared path",
    );
    repo.commit_file(
        &repo.integration,
        "foreign.txt",
        "trunk work\n",
        "trunk file",
    );
    repo.git(
        &lane,
        &["merge", "--quiet", "--no-ff", "--no-edit", "integration"],
    );
    commit_tracked_file(
        &repo.integration,
        "foreign.txt",
        "later trunk work\n",
        "advance trunk after the lane merge",
    );
    if matches!(branch_work, BranchWork::TrunkOnly) {
        drop(repo.board());
    }
    repo.write_recorded_template(root);
}

fn build_ended_first_cover(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
    let first = repo.lane("first-cover-lane", "integration");
    let claimed = repo.claim(&first, "file:first.txt", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    let _ = repo.board();
    let id = repo.cover_claims()[0]["reservation_id"]
        .as_str()
        .expect("first cover ID")
        .to_owned();
    repo.commit_file(&first, "first.txt", "first\n", "first lane work");
    repo.merge_fast_forward("first-cover-lane");
    let _ = repo.board();
    repo.git(repo.root(), &["merge", "--ff-only", "integration"]);
    repo.write_recorded_template(root);
    fs::write(root.join(STATE), id).expect("cover id should write");
}

fn build_merge_extent_lanes(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
    let a = repo.lane("lane-a", "integration");
    let b = repo.lane("lane-b", "integration");
    let claimed = repo.claim(&a, "file:shared.txt", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    let id = fixtures::json(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("lane A reservation id")
        .to_owned();
    fixtures::assert_success(&repo.claim(&b, "file:b.txt", SECOND_RUN, None));
    repo.commit_file(&a, "shared.txt", "lane A\n", "lane A work");
    repo.write_recorded_template(root);
    fs::write(root.join(STATE), id).expect("lane id should write");
}

fn build_release_lane(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane("landed-lane", "integration");
    let claimed = repo.claim(&lane, "file:landed.txt", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    let id = fixtures::json(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("reservation id")
        .to_owned();
    repo.commit_file(&lane, "landed.txt", "landed\n", "landed lane");
    repo.write_recorded_template(root);
    fs::write(root.join(STATE), id).expect("lane id should write");
}

/// A reservation and its expected checkpoint tip in a recorded history.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CheckpointWithLaterWork {
    pub(super) reservation_id: String,
    pub(super) checkpoint_tip: String,
}

pub(super) const CHECKPOINT_WITH_LATER_WORK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "checkpoint-with-later-work",
        build: |root| build_checkpoint_with_later_work(root, "integration"),
        ..ENDED_FIRST_COVER.repository
    },
    ..ENDED_FIRST_COVER
};

pub(super) const TRUNK_CHECKPOINT_WITH_LATER_WORK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "trunk-checkpoint-with-later-work",
        build: |root| build_checkpoint_with_later_work(root, "main"),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const CHECKPOINT_LANE: &str = "partly-landed-lane";

pub(super) const ACTIVE_BEFORE_LATER_PHASE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-before-later-phase",
        build: |root| build_shared_phase_history(root, EarlierPhase::Active),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-before-later-kept-checkpoint",
        build: |root| build_active_before_later_kept_checkpoint(root, KeptWork::Checkpoint),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const ACTIVE_BEFORE_LATER_KEPT_SUFFIX: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-before-later-kept-suffix",
        build: |root| build_active_before_later_kept_checkpoint(root, KeptWork::AfterCheckpoint),
        ..ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT.repository
    },
    ..ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT
};

pub(super) const ACTIVE_WITH_PRUNED_KEPT_BRANCH: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-with-pruned-kept-branch",
        build: |root| build_active_before_later_kept_checkpoint(root, KeptWork::PrunedBranch),
        ..ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT.repository
    },
    ..ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT
};

pub(super) const FOREIGN_KEPT_ANCESTOR: &str = ".git/foreign-kept-ancestor";

pub(super) const ACTIVE_WITH_SHARED_KEPT_ANCESTOR: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-with-shared-kept-ancestor",
        build: |root| build_active_before_later_kept_checkpoint(root, KeptWork::SharedAncestor),
        ..ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT.repository
    },
    ..ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT
};

#[derive(Clone, Copy)]
enum KeptWork {
    Checkpoint,
    AfterCheckpoint,
    PrunedBranch,
    SharedAncestor,
}

const UNHOOKED_PAIR: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "integration-without-hooks",
        build: |root| {
            INITIAL_INTEGRATION_PAIR.restore_into(root);
            GIT.run(root, ["config", "core.hooksPath", "/dev/null"]);
        },
        ..INITIAL_INTEGRATION_PAIR.repository
    },
    ..INITIAL_INTEGRATION_PAIR
};

const MAIN_CHECKPOINT_LANE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "main-checkpoint-lane",
        build: |root| {
            let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
            let _ = repo.main_lane(CHECKPOINT_LANE);
            repo.write_recorded_template(root);
        },
        ..UNHOOKED_PAIR.repository
    },
    ..UNHOOKED_PAIR
};

const LATER_PHASE_CHECKPOINT: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "later-phase-checkpoint",
        build: build_later_phase_checkpoint,
        ..MAIN_CHECKPOINT_LANE.repository
    },
    ..MAIN_CHECKPOINT_LANE
};

fn build_later_phase_checkpoint(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(FIRST_PHASE_WORK);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let first = checkpoint_state(repo.root()).reservation_id;
    let later = repo.claim(&holder, "file:later.rs", FIRST_RUN, None);
    fixtures::assert_success(&later);
    let later_id = fixtures::claim_id(&later);
    repo.commit_file(&holder, "later.rs", "later phase\n", "later phase");
    let later_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    let checkpoint = repo.run(&holder, &["release", &later_id, "--json"]);
    fixtures::assert_reservation_open(&checkpoint);
    assert_eq!(fixtures::json(&checkpoint)["status"], "outstanding");
    record_checkpoint_fixture(root, &repo, first, later_tip);
    fs::write(root.join(SIBLING_PHASE_RESERVATION_ID), later_id).expect("later ID should write");
}

fn build_active_before_later_kept_checkpoint(root: &Path, kept_work: KeptWork) {
    let repo = IntegrationRepository::from_recorded_template(LATER_PHASE_CHECKPOINT);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let CheckpointWithLaterWork {
        reservation_id,
        checkpoint_tip: later_tip,
    } = checkpoint_state(repo.root());
    let sibling = repo.root().join(SIBLING_PHASE_RESERVATION_ID);
    let later_id = fs::read_to_string(&sibling).expect("later ID should read");
    fs::remove_file(sibling).expect("the later ID is only needed during setup");
    if !matches!(kept_work, KeptWork::Checkpoint) {
        repo.commit_file(&holder, "later.rs", "kept suffix\n", "kept suffix");
    }
    let kept_parent = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    if matches!(kept_work, KeptWork::SharedAncestor) {
        repo.commit_file(&holder, "later.rs", "kept tip\n", "kept tip");
    }
    let kept_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    let kept = repo.run(
        &holder,
        &[
            "release",
            &later_id,
            "--keep-work",
            "--why",
            "keep later phase",
            "--json",
        ],
    );
    fixtures::assert_success(&kept);
    assert_eq!(fixtures::json(&kept)["status"], "released");
    if !matches!(kept_work, KeptWork::Checkpoint) {
        repo.git(repo.root(), &["merge", "--quiet", "--ff-only", &later_tip]);
        match kept_work {
            KeptWork::PrunedBranch => {
                repo.git(&holder, &["branch", "discarded-work", &kept_tip]);
                repo.git(&holder, &["reset", "--hard", "main"]);
                repo.git(&holder, &["branch", "-D", "discarded-work"]);
            },
            KeptWork::SharedAncestor => repo.git(&holder, &["reset", "--hard", &kept_parent]),
            KeptWork::Checkpoint | KeptWork::AfterCheckpoint => {},
        }
        repo.commit_file(
            &holder,
            "phase.rs",
            "first phase continues\n",
            "first phase continues",
        );
    }
    if matches!(kept_work, KeptWork::PrunedBranch | KeptWork::SharedAncestor) {
        let _ = repo.board();
        if matches!(kept_work, KeptWork::SharedAncestor) {
            // The active reservation also keeps the tip, because its holder left that commit.
            let references = repo.git_stdout(
                repo.root(),
                &[
                    "for-each-ref",
                    "--format=%(refname)",
                    "--points-at",
                    &kept_tip,
                    "refs/cargo-berth/",
                ],
            );
            for reference in references.lines() {
                repo.git(repo.root(), &["update-ref", "-d", reference]);
            }
        }
        repo.git(repo.root(), &["reflog", "expire", "--expire=now", "--all"]);
        repo.git(repo.root(), &["gc", "--prune=now"]);
    }
    record_checkpoint_fixture(root, &repo, reservation_id, kept_tip);
    if matches!(kept_work, KeptWork::SharedAncestor) {
        fs::write(root.join(FOREIGN_KEPT_ANCESTOR), kept_parent)
            .expect("foreign ancestor should record");
    }
}

pub(super) const ACTIVE_WITH_SHARED_PHASE_START: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-with-shared-phase-start",
        build: |root| build_shared_phase_history(root, EarlierPhase::SharedStart),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const DIRECTOR_PLAN_AND_PHASE_CHECKPOINT: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "director-plan-and-phase-checkpoint",
        build: build_director_plan_and_phase_checkpoint,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// A unit alone in its worktree, with one commit of its reserved file. `old.rs` is on `main`.
pub(super) const LONE_UNIT_WITH_PHASE_WORK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "lone-unit-with-phase-work",
        build: build_lone_phase_work,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// The same unit after its first release.
pub(super) const LONE_UNIT_AFTER_FIRST_RELEASE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "lone-unit-after-first-release",
        build: |root| build_lone_unit(root, LoneUnitStage::FirstRelease),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// The same unit after a later commit of its reserved file and a second release.
pub(super) const LONE_UNIT_AFTER_SECOND_RELEASE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "lone-unit-after-second-release",
        build: |root| build_lone_unit(root, LoneUnitStage::SecondRelease),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// The released commit of this unit also adds `other.rs`, which no reservation holds. Only
/// `phase.rs` is on `main`, and the worktree is detached there.
pub(super) const LONE_UNIT_WITH_ONE_FILE_LANDED: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "lone-unit-with-one-file-landed",
        build: |root| build_lone_unit(root, LoneUnitStage::OneFileLanded),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// The same unit after a commit of `held.rs`, which another worktree holds.
pub(super) const LONE_UNIT_WITH_FOREIGN_FILE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "lone-unit-with-foreign-file",
        build: |root| build_lone_unit(root, LoneUnitStage::FileOfAnotherWorktree),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

#[derive(Clone, Copy)]
enum LoneUnitStage {
    FirstRelease,
    SecondRelease,
    OneFileLanded,
    FileOfAnotherWorktree,
}

/// A second unit committed `other.rs`. The worktree then left the claim branch and detached at
/// `main`.
pub(super) const SECOND_UNIT_LEFT_CLAIM_BRANCH: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "second-unit-left-claim-branch",
        build: |root| build_second_unit_work(root, SecondUnitStage::LeftClaimBranch),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// A second unit saved a checkpoint of `other.rs` and then committed the file again.
pub(super) const SECOND_UNIT_COMMIT_AFTER_CHECKPOINT: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "second-unit-commit-after-checkpoint",
        build: |root| build_second_unit_work(root, SecondUnitStage::CommitAfterCheckpoint),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// A second unit saved a checkpoint of `other.rs` for the branch `LANDING_LANE`.
pub(super) const SECOND_UNIT_CHECKPOINT_FOR_LANDING: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "second-unit-checkpoint-for-landing",
        build: |root| build_second_unit_work(root, SecondUnitStage::CheckpointForLanding),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// A second unit committed `other.rs` and then abandoned its claim. The commit is `HEAD`.
pub(super) const SECOND_UNIT_ABANDONED: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "second-unit-abandoned",
        build: |root| build_second_unit_work(root, SecondUnitStage::Abandoned),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

#[derive(Clone, Copy)]
enum SecondUnitStage {
    LeftClaimBranch,
    CommitAfterCheckpoint,
    CheckpointForLanding,
    Abandoned,
}

/// A holder with a saved checkpoint of `branch.rs` on its claim branch.
pub(super) const SAVED_ON_CLAIM_BRANCH: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "saved-on-claim-branch",
        build: |root| build_saved_holder(root, HolderHead::ClaimBranch),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// The same checkpoint of a holder that was detached before its claim.
pub(super) const SAVED_ON_DETACHED_HEAD: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "saved-on-detached-head",
        build: |root| build_saved_holder(root, HolderHead::Detached),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

/// The same checkpoint after two earlier commits without a reservation. The first one had a line
/// that the second one removed. `main` has the squash of the checkpoint, and the claim branch is
/// gone.
pub(super) const UNDONE_LINE_BEFORE_CLAIM: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "undone-line-before-claim",
        build: build_undone_line_before_claim,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

#[derive(Clone, Copy)]
enum HolderHead {
    ClaimBranch,
    Detached,
}

pub(super) const DIRECTOR_AND_PHASE_ON_TARGET: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "director-and-phase-on-target",
        build: build_director_and_phase_on_target,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const LONE_PHASE_AFTER_TARGET_MERGES: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "lone-phase-after-target-merges",
        build: build_lone_phase_after_target_merges,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const PHASES_OF_ONE_BASE_MIXED_WORK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "phases-of-one-base-mixed-work",
        build: build_phases_of_one_base_mixed_work,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const GROUP_WITH_PRECLAIM_SIDE_MERGE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "group-with-preclaim-side-merge",
        build: build_group_with_preclaim_side_merge,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const LANE_WITH_INHERITED_MERGE_CONFLICT: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "lane-with-inherited-merge-conflict",
        build: build_lane_with_inherited_merge_conflict,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const GROUP_WITH_PHASE_EDIT_RENAMED_BY_TRUNK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "group-with-phase-edit-renamed-by-trunk",
        build: |root| build_group_with_trunk_rename(root, PhaseEdit::RenamedFile),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const GROUP_WITH_TRUNK_ONLY_RENAME: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "group-with-trunk-only-rename",
        build: |root| build_group_with_trunk_rename(root, PhaseEdit::SeparateFile),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const GROUP_WITH_LANDED_TRUNK_RENAME: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "group-with-landed-trunk-rename",
        build: build_group_with_landed_trunk_rename,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const GROUP_WITH_PRESTART_RENAME: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "group-with-prestart-rename",
        build: build_group_with_prestart_rename,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const GROUP_WITH_CRISS_CROSS_TRUNK_RENAME: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "group-with-criss-cross-trunk-rename",
        build: |root| build_group_with_criss_cross_rename(root, PhaseEdit::SeparateFile),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const GROUP_WITH_CRISS_CROSS_PHASE_EDIT_RENAME: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "group-with-criss-cross-phase-edit-rename",
        build: |root| build_group_with_criss_cross_rename(root, PhaseEdit::RenamedFile),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const INSPECTORS_P17_WITH_UNLANDED_FOREIGN_WORK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "inspectors-p17-with-unlanded-foreign-work",
        build: build_inspectors_p17_with_unlanded_foreign_work,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const GROUP_WITH_MULTIPLE_UNOWNED_CHECKPOINT_PATHS: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "group-with-multiple-unowned-checkpoint-paths",
        build: build_checkpoint_ownership_refusal,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const GROUP_WITH_UNOWNED_AND_FOREIGN_CHECKPOINT_WORK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "group-with-unowned-and-foreign-checkpoint-work",
        build: build_foreign_checkpoint_ownership_refusal,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const SAME_SESSION_MIXED_WORK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "same-session-mixed-work",
        build: build_same_session_mixed_work,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const FOREIGN_CHECKPOINT_ON_TRUNK_ONLY: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "foreign-checkpoint-on-trunk-only",
        build: build_foreign_checkpoint_on_trunk_only,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const NEXT_PHASE_AFTER_LANDED_CHECKPOINT: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "next-phase-after-landed-checkpoint",
        build: |root| build_landed_checkpoint_history(root, LandedCheckpointHistory::SharedBase),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const DIFFERENT_SESSION_AFTER_LANDED_CHECKPOINT: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "different-session-after-landed-checkpoint",
        build: |root| build_landed_checkpoint_history(root, LandedCheckpointHistory::SeparateBases),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const DIFFERENT_TARGET_AFTER_LANDED_CHECKPOINT: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "different-target-after-landed-checkpoint",
        build: |root| {
            build_landed_checkpoint_history(root, LandedCheckpointHistory::SeparateTargets);
        },
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const BOTH_SYNC_PARENTS_ON_TRUNK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "both-sync-parents-on-trunk",
        build: build_both_sync_parents_on_trunk,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const MIXED_WORK_FROM_DIFFERENT_NESTED_SESSIONS: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "mixed-work-from-different-nested-sessions",
        build: |root| {
            build_mixed_session_work(root, "unit.phase-a.phase-1", "unit.phase-b.phase-1");
        },
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const DIRECTOR_RESERVATION_ID: &str = ".git/director-reservation-id";
pub(super) const FOREIGN_RESERVATION_ID: &str = ".git/foreign-reservation-id";
pub(super) const SIBLING_PHASE_RESERVATION_ID: &str = ".git/sibling-phase-reservation-id";
pub(super) const SECOND_UNIT_RESERVATION_ID: &str = ".git/second-unit-reservation-id";
/// The session of a unit that does not own the phase under test.
pub(super) const SECOND_UNIT_SESSION: &str = "second-unit";
/// The branch that receives the work of the second unit.
pub(super) const LANDING_LANE: &str = "landing";
/// The branch and the folder name of the holder of a saved checkpoint.
pub(super) const SAVED_HOLDER: &str = "holder";
const PHASE_PATH: &str = "phase.rs";
const PLAN_PATH: &str = "plan.md";

const RECYCLED_FOREIGN_LANE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "recycled-foreign-lane",
        build: |root| {
            let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
            recycle_foreign_worktree(&repo);
            let _ = repo.main_lane(CHECKPOINT_LANE);
            repo.write_recorded_template(root);
        },
        ..UNHOOKED_PAIR.repository
    },
    ..UNHOOKED_PAIR
};

fn build_lone_phase_after_target_merges(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(RECYCLED_FOREIGN_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let phase = claim_for_session(
        &holder,
        PHASE_PATH,
        "70f44494-9d6b-48ea-8231-2870af189ac1.phase-11",
    );
    repo.commit_file(&holder, PHASE_PATH, "phase work\n", "start phase work");
    for content in ["first target change\n", "second target change\n"] {
        repo.commit_file(repo.root(), "target.txt", content, "advance target");
        repo.git(
            &holder,
            &["merge", "--quiet", "--no-ff", "--no-edit", "main"],
        );
    }
    repo.commit_file(
        &holder,
        PHASE_PATH,
        "phase checkpoint\n",
        "checkpoint phase 11",
    );
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
}

fn recycle_foreign_worktree(repo: &IntegrationRepository) {
    let branch = "recycled-foreign-lane";
    let previous = repo.main_lane(branch);
    fixtures::assert_success(&repo.claim(&previous, "file:previous.rs", SECOND_RUN, None));
    repo.git(
        repo.root(),
        &[
            "worktree",
            "remove",
            previous.to_str().expect("foreign lane path"),
        ],
    );
    repo.git(repo.root(), &["branch", "-d", branch]);
    let replacement = repo.main_lane(branch);
    fixtures::assert_success(&repo.claim(&replacement, "file:replacement.rs", SECOND_RUN, None));
}

fn build_director_and_phase_on_target(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(RECYCLED_FOREIGN_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let director = claim_for_session(&holder, PLAN_PATH, "70f44494-9d6b-48ea-8231-2870af189ac1");
    let phase = claim_for_session(
        &holder,
        PHASE_PATH,
        "70f44494-9d6b-48ea-8231-2870af189ac1.phase-22",
    );
    commit_plan_and_phase_work(&repo, &holder);
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    repo.git(
        repo.root(),
        &["merge", "--quiet", "--no-ff", "--no-edit", CHECKPOINT_LANE],
    );
    repo.commit_file(repo.root(), "target.txt", "target work\n", "advance target");
    record_checkpoint_fixture(root, &repo, phase, tip);
    fs::write(root.join(DIRECTOR_RESERVATION_ID), director).expect("director ID should write");
}

fn build_director_plan_and_phase_checkpoint(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(MAIN_CHECKPOINT_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let director = claim_for_session(&holder, PLAN_PATH, "7fd6889c-889f-45d3-8a50-88ba068e7e5f");
    repo.commit_file(&holder, PLAN_PATH, "phase plan\n", "write phase plan");
    let phase = claim_for_session(
        &holder,
        PHASE_PATH,
        "7fd6889c-889f-45d3-8a50-88ba068e7e5f.phase-1",
    );
    commit_plan_and_phase_work(&repo, &holder);
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
    fs::write(root.join(DIRECTOR_RESERVATION_ID), director).expect("director ID should write");
}

fn build_lone_phase_work(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    repo.commit_file(repo.root(), "old.rs", "old work\n", "old work");
    let holder = repo.main_lane(CHECKPOINT_LANE);
    let phase = claim_for_session(&holder, PHASE_PATH, "unit.phase-1");
    repo.commit_file(&holder, PHASE_PATH, "phase work\n", "phase work");
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
}

fn checkpoint_state(root: &Path) -> CheckpointWithLaterWork {
    serde_json::from_slice(&fs::read(root.join(STATE)).expect("checkpoint state should read"))
        .expect("checkpoint state should decode")
}

fn build_lone_unit(root: &Path, stage: LoneUnitStage) {
    let base = if matches!(stage, LoneUnitStage::SecondRelease) {
        LONE_UNIT_AFTER_FIRST_RELEASE
    } else {
        LONE_UNIT_WITH_PHASE_WORK
    };
    let repo = IntegrationRepository::from_recorded_template(base);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let CheckpointWithLaterWork {
        reservation_id: phase,
        checkpoint_tip: tip,
    } = checkpoint_state(repo.root());
    match stage {
        LoneUnitStage::FirstRelease => {
            release_unlanded(&holder, &phase);
            record_checkpoint_fixture(root, &repo, phase, tip);
        },
        LoneUnitStage::SecondRelease => {
            repo.commit_file(&holder, PHASE_PATH, "later phase work\n", "later work");
            release_unlanded(&holder, &phase);
            let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
            record_checkpoint_fixture(root, &repo, phase, tip);
        },
        LoneUnitStage::OneFileLanded => {
            fs::write(holder.join("other.rs"), "work without a reservation\n")
                .expect("unreserved file should write");
            repo.git(&holder, &["add", "other.rs"]);
            repo.git(&holder, &["commit", "--amend", "--quiet", "--no-edit"]);
            release_unlanded(&holder, &phase);
            let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
            let take = ["checkout", "--quiet", CHECKPOINT_LANE, "--", PHASE_PATH];
            repo.git(repo.root(), &take);
            repo.git(repo.root(), &["commit", "--quiet", "-m", PHASE_PATH]);
            repo.git(&holder, &["switch", "--quiet", "--detach", "main"]);
            record_checkpoint_fixture(root, &repo, phase, tip);
        },
        LoneUnitStage::FileOfAnotherWorktree => {
            let other = repo.main_lane("other-holder");
            let claimed = repo.claim(&other, "file:held.rs", SECOND_RUN, None);
            fixtures::assert_success(&claimed);
            let held = "work on a file of another worktree\n";
            repo.commit_file(&holder, "held.rs", held, "foreign file");
            record_checkpoint_fixture(root, &repo, phase, tip);
            fs::write(
                root.join(FOREIGN_RESERVATION_ID),
                fixtures::claim_id(&claimed),
            )
            .expect("foreign ID should write");
        },
    }
}

/// Release a reservation whose work is not on the target, so it stays open.
fn release_unlanded(holder: &Path, reservation: &str) {
    let release = berth(holder, &["release", reservation, "--json"], FIRST_RUN);
    fixtures::assert_reservation_open(&release);
}

const SECOND_UNIT_CLAIM: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "second-unit-claim",
        build: build_second_unit_claim,
        ..DIRECTOR_PLAN_AND_PHASE_CHECKPOINT.repository
    },
    ..DIRECTOR_PLAN_AND_PHASE_CHECKPOINT
};

fn build_second_unit_claim(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(DIRECTOR_PLAN_AND_PHASE_CHECKPOINT);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let unit = claim_for_session(&holder, "other.rs", SECOND_UNIT_SESSION);
    repo.write_recorded_template(root);
    fs::write(root.join(SECOND_UNIT_RESERVATION_ID), unit).expect("write the second unit ID");
}

fn build_second_unit_work(root: &Path, stage: SecondUnitStage) {
    let repo = IntegrationRepository::from_recorded_template(SECOND_UNIT_CLAIM);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let unit = fs::read_to_string(repo.root().join(SECOND_UNIT_RESERVATION_ID))
        .expect("read the second unit ID");
    if matches!(stage, SecondUnitStage::CheckpointForLanding) {
        let _ = repo.main_lane(LANDING_LANE);
        let retarget = ["retarget", &unit, "--target", LANDING_LANE, "--json"];
        fixtures::assert_success(&berth(&holder, &retarget, FIRST_RUN));
    }
    let work = "work of the second unit\n";
    repo.commit_file(&holder, "other.rs", work, "second unit");
    match stage {
        SecondUnitStage::LeftClaimBranch => {
            repo.git(&holder, &["switch", "--quiet", "--detach", "main"]);
            let _ = repo.board();
        },
        SecondUnitStage::CommitAfterCheckpoint | SecondUnitStage::CheckpointForLanding => {
            release_unlanded(&holder, &unit);
        },
        SecondUnitStage::Abandoned => {
            let _ = repo.board();
            let abandon = ["release", &unit, "--abandon", "--why", "ended", "--json"];
            fixtures::assert_success(&berth(&holder, &abandon, FIRST_RUN));
        },
    }
    if matches!(stage, SecondUnitStage::CommitAfterCheckpoint) {
        let work = "later work of the second unit\n";
        repo.commit_file(&holder, "other.rs", work, "later work");
        let _ = repo.board();
    }
    repo.write_recorded_template(root);
}

fn build_saved_holder(root: &Path, head: HolderHead) {
    let holder = add_saved_holder(root);
    if matches!(head, HolderHead::Detached) {
        GIT.run(&holder, ["checkout", "--quiet", "--detach"]);
    }
    save_checkpoint(root, &holder);
}

fn build_undone_line_before_claim(root: &Path) {
    let holder = add_saved_holder(root);
    commit_work(&holder, "earlier.rs", "earlier work\ndraft\n");
    commit_work(&holder, "earlier.rs", "earlier work\n");
    save_checkpoint(root, &holder);

    GIT.run(root, ["merge", "--quiet", "--squash", SAVED_HOLDER]);
    GIT.run(root, ["commit", "--quiet", "-m", "squash"]);
    GIT.run(&holder, ["switch", "--quiet", "--detach", "main"]);
    GIT.run(root, ["branch", "--quiet", "-D", SAVED_HOLDER]);
}

/// Create `main` and the worktree `SAVED_HOLDER` on its own branch.
fn add_saved_holder(root: &Path) -> PathBuf {
    crate::MERGE_EXTENT_MAIN.restore_into(root);
    let holder = root.join(".git/fixture-worktrees").join(SAVED_HOLDER);
    GIT.add_worktree_without_hooks(root, &holder, SAVED_HOLDER, "main");
    holder
}

/// Reserve `branch.rs`, commit it, and release it before it lands. Record the reservation and the
/// saved commit below `root`.
fn save_checkpoint(root: &Path, holder: &Path) {
    let claim = ["claim", "file:branch.rs", "--run", FIRST_RUN, "--json"];
    let claimed = berth(holder, &claim, FIRST_RUN);
    fixtures::assert_success(&claimed);
    let id = fixtures::claim_id(&claimed);
    commit_work(holder, "branch.rs", "saved work\n");
    let saved = berth(holder, &["release", &id, "--json"], FIRST_RUN);
    fixtures::assert_reservation_open(&saved);
    assert_eq!(
        fixtures::json(&saved)["payload"]["reservation_state"],
        "open"
    );
    record_checkpoint_state(root, id, GIT.stdout(holder, ["rev-parse", "HEAD"]));
}

fn commit_work(checkout: &Path, file: &str, contents: &str) {
    fs::write(checkout.join(file), contents).expect("the work should write");
    GIT.run(checkout, ["add", file]);
    GIT.run(checkout, ["commit", "--quiet", "-m", file]);
}

/// Prepare `cargo-berth` in `checkout` as `run`, without a session.
pub(super) fn berth_for_run(checkout: &Path, arguments: &[&str], run: &str) -> FixtureCommand {
    let mut command = fixtures::berth_command(env!("CARGO_BIN_EXE_cargo-berth"));
    command
        .args(arguments)
        .current_dir(checkout)
        .env("CARGO_BERTH_RUN", run);
    command
}

/// Run `cargo-berth` in `checkout` as `run`, without a session.
pub(super) fn berth(checkout: &Path, arguments: &[&str], run: &str) -> Output {
    berth_for_run(checkout, arguments, run)
        .output()
        .expect("fixture command should run")
}

fn build_phases_of_one_base_mixed_work(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    repo.git(
        repo.root(),
        &["merge", "--quiet", "--ff-only", "integration"],
    );
    let holder = repo.lane(CHECKPOINT_LANE, "integration");
    let phase = claim_for_session(
        &holder,
        PHASE_PATH,
        "0edf4098-5129-49ec-8a1d-d9b105c7e5d9.phase-8",
    );
    let sibling = claim_for_session(
        &holder,
        PLAN_PATH,
        "0edf4098-5129-49ec-8a1d-d9b105c7e5d9.phase-10",
    );
    claim_for_session(
        &holder,
        "third-phase.rs",
        "0edf4098-5129-49ec-8a1d-d9b105c7e5d9.phase-11",
    );
    commit_plan_and_phase_work(&repo, &holder);
    repo.commit_file(
        &holder,
        "third-phase.rs",
        "phase 11 work\n",
        "start phase 11",
    );
    repo.commit_file(
        repo.root(),
        "trunk.rs",
        "landed trunk work\n",
        "advance trunk",
    );
    repo.git(
        &holder,
        &["merge", "--quiet", "--no-ff", "--no-edit", "main"],
    );
    repo.commit_file(
        &holder,
        PHASE_PATH,
        "phase checkpoint\n",
        "checkpoint phase 8",
    );
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
    fs::write(root.join(SIBLING_PHASE_RESERVATION_ID), sibling).expect("sibling ID should write");
}

fn build_group_with_preclaim_side_merge(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    let side = repo.main_lane("preclaim-side");
    repo.git(&side, &["commit", "--allow-empty", "-m", "start side work"]);
    let side_tip = repo.git_stdout(&side, &["rev-parse", "HEAD"]);
    repo.git(&side, &["reset", "--hard", "main"]);
    repo.git(
        &side,
        &["merge", "--quiet", "--no-ff", "--no-edit", &side_tip],
    );

    let holder = repo.main_lane(CHECKPOINT_LANE);
    repo.commit_file(
        &holder,
        "README.md",
        "inherited lane work\n",
        "prepare lane",
    );
    let phase = claim_for_session(&holder, PHASE_PATH, "group.phase-1");
    let sibling = claim_for_session(&holder, PLAN_PATH, "group.phase-2");
    commit_plan_and_phase_work(&repo, &holder);
    repo.git(
        &holder,
        &["merge", "--quiet", "--no-ff", "--no-edit", "preclaim-side"],
    );
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
    fs::write(root.join(SIBLING_PHASE_RESERVATION_ID), sibling).expect("sibling ID should write");
}

fn build_lane_with_inherited_merge_conflict(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(MAIN_CHECKPOINT_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    repo.commit_file(
        &holder,
        "README.md",
        "inherited lane work\n",
        "prepare lane",
    );
    let phase = claim_for_session(&holder, PHASE_PATH, "holder.phase-1");
    repo.commit_file(
        repo.root(),
        "README.md",
        "independent trunk work\n",
        "advance trunk",
    );
    repo.git(
        &holder,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            "-Xtheirs",
            "main",
        ],
    );
    repo.commit_file(&holder, PHASE_PATH, "phase work\n", "checkpoint phase");
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    claim_for_session(&holder, "later.rs", "other.phase-1");
    repo.commit_file(
        &holder,
        "later.rs",
        "later work\n",
        "checkpoint later claim",
    );
    record_checkpoint_fixture(root, &repo, phase, tip);
}

#[derive(Clone, Copy)]
enum PhaseEdit {
    RenamedFile,
    SeparateFile,
}

const RENAME_LANE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "lane-before-rename",
        build: |root| {
            let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
            repo.commit_file(repo.root(), "src/a.rs", "base\n", "add file to rename");
            let _ = repo.main_lane(CHECKPOINT_LANE);
            repo.write_recorded_template(root);
        },
        ..UNHOOKED_PAIR.repository
    },
    ..UNHOOKED_PAIR
};

const RENAME_FILE_CLAIMS: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "rename-file-claims",
        build: |root| build_rename_claims(root, "src/a.rs"),
        ..RENAME_LANE.repository
    },
    ..RENAME_LANE
};

const SEPARATE_FILE_CLAIMS: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "separate-file-claims",
        build: |root| build_rename_claims(root, PHASE_PATH),
        ..RENAME_LANE.repository
    },
    ..RENAME_LANE
};

fn build_rename_claims(root: &Path, path: &str) {
    RENAME_LANE.restore_into(root);
    let holder = IntegrationRepository::recorded_checkout(root, CHECKPOINT_LANE);
    let phase = claim_rename_group(&holder, path);
    fs::write(root.join(STATE), phase).expect("phase ID should write");
}

fn rename_group(edit: PhaseEdit) -> (IntegrationRepository, &'static str, String) {
    let (template, path) = match edit {
        PhaseEdit::RenamedFile => (RENAME_FILE_CLAIMS, "src/a.rs"),
        PhaseEdit::SeparateFile => (SEPARATE_FILE_CLAIMS, PHASE_PATH),
    };
    let repo = IntegrationRepository::from_recorded_template(template);
    let phase = fs::read_to_string(repo.root().join(STATE)).expect("phase ID should read");
    (repo, path, phase)
}

fn build_group_with_trunk_rename(root: &Path, edit: PhaseEdit) {
    let (repo, phase_path, phase) = rename_group(edit);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let original_path = "src/a.rs";
    repo.commit_file(&holder, phase_path, "phase work\n", "record phase work");
    fs::create_dir_all(repo.root().join("other")).expect("the rename destination should exist");
    repo.git(repo.root(), &["mv", original_path, "other/a.rs"]);
    repo.git(repo.root(), &["commit", "--quiet", "-m", "rename on trunk"]);
    repo.git(
        &holder,
        &["merge", "--quiet", "--no-ff", "--no-edit", "main"],
    );
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
}

fn build_group_with_landed_trunk_rename(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(RENAME_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let upstream = repo.main_lane("upstream-trunk");
    let phase = claim_rename_group(&holder, PHASE_PATH);
    repo.commit_file(&holder, PHASE_PATH, "phase work\n", "record phase work");
    repo.commit_file(
        repo.root(),
        "src/a.rs",
        "local edit\n",
        "edit on local trunk",
    );
    record_rename(&repo, &upstream, "src/a.rs", "other/a.rs");
    repo.git(repo.root(), &["config", "remote.origin.url", "."]);
    repo.git(
        repo.root(),
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    repo.git(
        repo.root(),
        &["update-ref", "refs/remotes/origin/main", "upstream-trunk"],
    );
    repo.git(
        repo.root(),
        &["branch", "--set-upstream-to=origin/main", "main"],
    );
    merge_for_rename_fixture(&repo, &holder, "main");
    merge_for_rename_fixture(&repo, &holder, "refs/remotes/origin/main");
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
}

fn build_group_with_prestart_rename(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    repo.commit_file(repo.root(), "old/a.rs", "base\n", "add file to rename");
    let holder = repo.main_lane(CHECKPOINT_LANE);
    record_rename(&repo, &holder, "old/a.rs", "new/a.rs");
    let phase = claim_rename_group(&holder, PHASE_PATH);
    repo.commit_file(&holder, PHASE_PATH, "phase work\n", "record phase work");
    repo.commit_file(
        repo.root(),
        "old/a.rs",
        "trunk edit\n",
        "edit old path on trunk",
    );
    merge_for_rename_fixture(&repo, &holder, "main");
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
}

fn build_group_with_criss_cross_rename(root: &Path, edit: PhaseEdit) {
    let (repo, phase_path, phase) = rename_group(edit);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    repo.commit_file(&holder, PLAN_PATH, "plan edit\n", "record plan work");
    let lane_base = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    repo.commit_file(repo.root(), "src/a.rs", "trunk edit\n", "advance trunk");
    let trunk_base = repo.git_stdout(repo.root(), &["rev-parse", "HEAD"]);
    merge_for_rename_fixture(&repo, &holder, &trunk_base);
    merge_for_rename_fixture(&repo, repo.root(), &lane_base);
    record_rename(&repo, repo.root(), "src/a.rs", "other/a.rs");
    repo.commit_file(&holder, phase_path, "phase work\n", "record phase work");
    merge_for_rename_fixture(&repo, &holder, "main");
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
}

fn claim_rename_group(holder: &Path, phase_path: &str) -> String {
    let phase = claim_for_session(holder, phase_path, "rename-group.phase-1");
    claim_for_session(holder, PLAN_PATH, "rename-group.phase-2");
    phase
}

fn record_rename(repo: &IntegrationRepository, checkout: &Path, source: &str, destination: &str) {
    let path = checkout.join(destination);
    fs::create_dir_all(path.parent().expect("the rename destination has a parent"))
        .expect("the rename destination directory should exist");
    repo.git(checkout, &["mv", source, destination]);
    repo.git(
        checkout,
        &["commit", "--quiet", "-m", "rename tracked file"],
    );
}

fn merge_for_rename_fixture(repo: &IntegrationRepository, checkout: &Path, parent: &str) {
    repo.git(
        checkout,
        &["merge", "--quiet", "--no-ff", "--no-edit", parent],
    );
}

fn build_inspectors_p17_with_unlanded_foreign_work(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(MAIN_CHECKPOINT_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let earlier = claim_for_session(&holder, "jack_controls.rs", "inspectors.phase-17");
    repo.commit_file(
        &holder,
        "jack_controls.rs",
        "earlier work\n",
        "record prior checkpoint",
    );
    fixtures::assert_reservation_open(&repo.run(&holder, &["release", &earlier, "--json"]));
    let landing = claim_for_session(&holder, "landing.rs", "inspectors.phase-landing");
    repo.commit_file(repo.root(), "trunk.rs", "landed work\n", "advance trunk");
    merge_for_rename_fixture(&repo, &holder, "main");
    let director = claim_for_session(&holder, PLAN_PATH, "inspectors");
    claim_for_session(&holder, "cable_motion.rs", "inspectors.phase-cables");
    let imported = repo.main_lane("unlanded-cables");
    let cables = repo.claim(&imported, "file:cable_motion.rs", SECOND_RUN, None);
    fixtures::assert_success(&cables);
    repo.commit_file(
        &imported,
        "cable_motion.rs",
        "unlanded work\n",
        "record cable work",
    );
    merge_for_rename_fixture(&repo, &holder, "unlanded-cables");
    repo.commit_file(
        &holder,
        "landing.rs",
        "finish landing\n",
        "finish landing work",
    );
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, landing, tip);
    fs::write(root.join(SIBLING_PHASE_RESERVATION_ID), director).expect("director ID should write");
    fs::write(
        root.join(FOREIGN_RESERVATION_ID),
        fixtures::claim_id(&cables),
    )
    .expect("foreign reservation ID should write");
}

fn build_checkpoint_ownership_refusal(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    repo.commit_file(repo.root(), "conflict.rs", "base\n", "add conflict file");
    let holder = repo.main_lane(CHECKPOINT_LANE);
    repo.commit_file(
        &holder,
        "conflict.rs",
        "inherited edit\n",
        "edit before the claim",
    );
    let phase = claim_rename_group(&holder, PHASE_PATH);
    repo.commit_file(
        &holder,
        "unclaimed.rs",
        "unclaimed edit\n",
        "edit outside the scopes",
    );
    repo.git(repo.root(), &["rm", "conflict.rs"]);
    repo.git(
        repo.root(),
        &["commit", "--quiet", "-m", "remove the conflict file"],
    );
    repo.git(
        &holder,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            "-s",
            "ours",
            "main",
        ],
    );
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
}

fn build_foreign_checkpoint_ownership_refusal(root: &Path) {
    let repo =
        IntegrationRepository::from_recorded_template(GROUP_WITH_MULTIPLE_UNOWNED_CHECKPOINT_PATHS);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let CheckpointWithLaterWork {
        reservation_id: phase,
        checkpoint_tip: merge,
    } = checkpoint_state(repo.root());
    let foreign = repo.main_lane("checkpoint-foreign-work");
    let claim = repo.claim(&foreign, "file:foreign.rs", SECOND_RUN, None);
    fixtures::assert_success(&claim);
    repo.commit_file(
        &foreign,
        "foreign.rs",
        "foreign work\n",
        "record foreign work",
    );
    repo.git(&holder, &["branch", "checkpoint-unowned-conflict", &merge]);
    merge_for_rename_fixture(&repo, &holder, "checkpoint-foreign-work");
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
    fs::write(
        root.join(SIBLING_PHASE_RESERVATION_ID),
        fixtures::claim_id(&claim),
    )
    .expect("foreign claim ID should write");
}

fn build_same_session_mixed_work(root: &Path) {
    let session = "70f44494-9d6b-48ea-8231-2870af189ac1";
    build_mixed_session_work(root, session, session);
}

fn build_mixed_session_work(root: &Path, first_session: &str, second_session: &str) {
    let repo = IntegrationRepository::from_recorded_template(MAIN_CHECKPOINT_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let first = claim_for_session(&holder, PHASE_PATH, first_session);
    let sibling = claim_for_session(&holder, PLAN_PATH, second_session);
    commit_plan_and_phase_work(&repo, &holder);
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, first, tip);
    fs::write(root.join(SIBLING_PHASE_RESERVATION_ID), sibling).expect("sibling ID should write");
}

fn build_foreign_checkpoint_on_trunk_only(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    repo.git(
        repo.root(),
        &["merge", "--quiet", "--ff-only", "integration"],
    );
    let foreign = repo.lane("foreign-checkpoint", "integration");
    let foreign_id = claim_for_session(&foreign, PLAN_PATH, "foreign.phase-1");
    repo.commit_file(
        &foreign,
        PLAN_PATH,
        "foreign work\n",
        "checkpoint foreign work",
    );
    let release = repo.run(&foreign, &["release", &foreign_id, "--json"]);
    fixtures::assert_reservation_open(&release);
    assert_eq!(fixtures::json(&release)["status"], "outstanding");

    let holder = repo.main_lane(CHECKPOINT_LANE);
    let phase = claim_for_session(&holder, PHASE_PATH, "holder.phase-1");
    repo.commit_file(&holder, PHASE_PATH, "phase work\n", "checkpoint phase");
    repo.git(
        &holder,
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            "foreign-checkpoint",
        ],
    );
    repo.git(
        repo.root(),
        &[
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            "foreign-checkpoint",
        ],
    );
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
    fs::write(root.join(SIBLING_PHASE_RESERVATION_ID), foreign_id)
        .expect("foreign ID should write");
}

#[derive(Clone, Copy)]
enum LandedCheckpointHistory {
    SharedBase,
    SeparateBases,
    SeparateTargets,
}

fn build_landed_checkpoint_history(root: &Path, history: LandedCheckpointHistory) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    let holder = match history {
        LandedCheckpointHistory::SeparateTargets => repo.lane(CHECKPOINT_LANE, "integration"),
        LandedCheckpointHistory::SharedBase | LandedCheckpointHistory::SeparateBases => {
            repo.main_lane(CHECKPOINT_LANE)
        },
    };
    let (earlier_scope, earlier_path, earlier_session, next_path, next_session) = match history {
        LandedCheckpointHistory::SharedBase => (
            "file:plan.md",
            PLAN_PATH,
            "tonnage.phase-2",
            PHASE_PATH,
            "tonnage.phase-3",
        ),
        LandedCheckpointHistory::SeparateBases => (
            "tree:src",
            "src/phase.rs",
            "x.phase-2",
            "src/phase.rs",
            "y.phase-3",
        ),
        LandedCheckpointHistory::SeparateTargets => (
            "file:earlier.rs",
            "earlier.rs",
            "x.phase-2",
            "src/phase.rs",
            "y.phase-3",
        ),
    };
    let earlier =
        claim_scope_for_run_and_session(&holder, earlier_scope, FIRST_RUN, earlier_session);
    repo.commit_file(
        &holder,
        earlier_path,
        "earlier work\n",
        "checkpoint earlier phase",
    );
    let release = repo.run(&holder, &["release", &earlier, "--json"]);
    fixtures::assert_reservation_open(&release);
    assert_eq!(fixtures::json(&release)["status"], "outstanding");
    let landing = match history {
        LandedCheckpointHistory::SeparateTargets => repo.lane("phase-landing", "integration"),
        LandedCheckpointHistory::SharedBase | LandedCheckpointHistory::SeparateBases => {
            repo.main_lane("phase-landing")
        },
    };
    repo.git(
        &landing,
        &["merge", "--quiet", "--no-ff", "--no-edit", CHECKPOINT_LANE],
    );
    repo.git(
        &holder,
        &["merge", "--quiet", "--no-ff", "--no-edit", "phase-landing"],
    );

    let earlier_target: &Path = match history {
        LandedCheckpointHistory::SeparateTargets => {
            repo.git(
                &holder,
                &[
                    "config",
                    &format!("branch.{CHECKPOINT_LANE}.cargoBerthTarget"),
                    "main",
                ],
            );
            &repo.integration
        },
        LandedCheckpointHistory::SharedBase | LandedCheckpointHistory::SeparateBases => repo.root(),
    };
    let next = claim_for_run_and_session(&holder, next_path, SECOND_RUN, next_session);
    repo.git(
        earlier_target,
        &["merge", "--quiet", "--ff-only", "phase-landing"],
    );
    match history {
        LandedCheckpointHistory::SharedBase => commit_plan_and_phase_work(&repo, &holder),
        LandedCheckpointHistory::SeparateBases | LandedCheckpointHistory::SeparateTargets => {
            repo.commit_file(&holder, next_path, "later work\n", "checkpoint later phase");
        },
    }
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, next, tip);
    fs::write(root.join(SIBLING_PHASE_RESERVATION_ID), earlier).expect("earlier ID should write");
}

fn build_both_sync_parents_on_trunk(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    repo.git(
        repo.root(),
        &["merge", "--quiet", "--ff-only", "integration"],
    );
    let holder = repo.lane(CHECKPOINT_LANE, "integration");
    let phase = claim_for_session(&holder, PHASE_PATH, "holder.phase-1");
    claim_for_session(&holder, PLAN_PATH, "holder.phase-2");
    repo.commit_file(
        repo.root(),
        "integration.txt",
        "new trunk version\n",
        "update trunk file",
    );
    let tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, phase, tip);
}

fn commit_plan_and_phase_work(repo: &IntegrationRepository, holder: &Path) {
    fs::write(holder.join(PLAN_PATH), "phase report\n").expect("plan should write");
    fs::write(holder.join(PHASE_PATH), "phase work\n").expect("phase work should write");
    repo.git(holder, &["add", "--", PLAN_PATH, PHASE_PATH]);
    repo.git(holder, &["commit", "-qm", "checkpoint the phase"]);
}

fn claim_for_session(holder: &Path, path: &str, session: &str) -> String {
    claim_for_run_and_session(holder, path, FIRST_RUN, session)
}

fn claim_for_run_and_session(holder: &Path, path: &str, run: &str, session: &str) -> String {
    claim_scope_for_run_and_session(holder, &format!("file:{path}"), run, session)
}

fn claim_scope_for_run_and_session(holder: &Path, scope: &str, run: &str, session: &str) -> String {
    let claim = berth_command(env!("CARGO_BIN_EXE_cargo-berth"))
        .args(["claim", scope, "--run", run, "--json"])
        .current_dir(holder)
        .env("CARGO_BERTH_SESSION_ID", session)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove("CARGO_BERTH_BYPASS")
        .output()
        .expect("session claim should run");
    fixtures::assert_success(&claim);
    fixtures::claim_id(&claim)
}

pub(super) const ACTIVE_WITH_LATER_PHASE_AND_MISSING_TARGET: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-with-later-phase-and-missing-target",
        build: |root| build_shared_phase_history(root, EarlierPhase::MissingTarget),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const CHECKPOINT_BEFORE_BACKDATED_CLAIM: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "checkpoint-before-backdated-claim",
        build: build_checkpoint_before_backdated_claim,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const CHECKPOINT_BEFORE_DISJOINT_PHASE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "checkpoint-before-disjoint-phase",
        build: |root| build_shared_phase_history(root, EarlierPhase::Checkpointed),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const TWO_OUTSTANDING_IN_ONE_CHECKOUT: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "two-outstanding-in-one-checkout",
        build: build_two_outstanding_in_one_checkout,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

fn build_two_outstanding_in_one_checkout(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
    let holder = repo.main_lane(CHECKPOINT_LANE);
    let _requester = repo.main_lane("conflict-requester");
    let first = repo.claim(&holder, "file:first.rs", FIRST_RUN, None);
    fixtures::assert_success(&first);
    let oldest = fixtures::claim_id(&first);
    repo.commit_file(
        &holder,
        "first.rs",
        "first checkpoint\n",
        "first checkpoint",
    );
    let first_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    let second = repo.claim(&holder, "file:second.rs", FIRST_RUN, None);
    fixtures::assert_success(&second);
    let newer = fixtures::claim_id(&second);
    repo.commit_file(
        &holder,
        "second.rs",
        "second checkpoint\n",
        "second checkpoint",
    );
    for id in [&oldest, &newer] {
        let released = repo.run(&holder, &["release", id, "--json"]);
        fixtures::assert_reservation_open(&released);
        assert_eq!(fixtures::json(&released)["status"], "outstanding");
    }
    record_checkpoint_fixture(root, &repo, oldest, first_tip);
}

pub(super) const CHECKPOINT_WITH_FOREIGN_MERGE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "checkpoint-with-foreign-merge",
        build: build_checkpoint_with_foreign_merge,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const ACTIVE_WITH_INTERLEAVED_OLDER_PHASE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-with-interleaved-older-phase",
        build: build_interleaved_older_phase,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const ACTIVE_AFTER_OUTSTANDING_PHASE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-after-outstanding-phase",
        build: build_active_after_outstanding_phase,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const ACTIVE_WITH_DISJOINT_FOREIGN_MERGE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-with-disjoint-foreign-merge",
        build: build_disjoint_foreign_merge,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const ACTIVE_WITH_BACKDATED_FOREIGN_START: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-with-backdated-foreign-start",
        build: build_backdated_foreign_start,
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

pub(super) const CHECKPOINT_WITH_EDIT_BEFORE_OVERLAP: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "checkpoint-with-edit-before-overlap",
        build: |root| build_shared_phase_history(root, EarlierPhase::EditedBeforeOverlap),
        ..CHECKPOINT_WITH_LATER_WORK.repository
    },
    ..CHECKPOINT_WITH_LATER_WORK
};

#[derive(Clone, Copy)]
enum EarlierPhase {
    Active,
    SharedStart,
    MissingTarget,
    Checkpointed,
    EditedBeforeOverlap,
}

fn start_shared_phase(earlier: EarlierPhase) -> (IntegrationRepository, CheckpointWithLaterWork) {
    let base = match earlier {
        EarlierPhase::Active => Some(FIRST_PHASE_WORK),
        EarlierPhase::Checkpointed | EarlierPhase::EditedBeforeOverlap => {
            Some(RELEASED_FIRST_PHASE)
        },
        EarlierPhase::SharedStart | EarlierPhase::MissingTarget => None,
    };
    if let Some(template) = base {
        let repo = IntegrationRepository::from_recorded_template(template);
        let state = checkpoint_state(repo.root());
        return (repo, state);
    }
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    let holder = if matches!(earlier, EarlierPhase::MissingTarget) {
        repo.lane(CHECKPOINT_LANE, "integration")
    } else {
        repo.main_lane(CHECKPOINT_LANE)
    };
    let claim = repo.claim(&holder, "file:phase.rs", FIRST_RUN, None);
    fixtures::assert_success(&claim);
    let reservation_id = fixtures::claim_id(&claim);
    if matches!(earlier, EarlierPhase::SharedStart) {
        fixtures::assert_success(&repo.claim(&holder, "file:later.rs", FIRST_RUN, None));
    }
    repo.commit_file(&holder, "phase.rs", "first phase\n", "first phase");
    let checkpoint_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    (
        repo,
        CheckpointWithLaterWork {
            reservation_id,
            checkpoint_tip,
        },
    )
}

fn build_shared_phase_history(root: &Path, earlier: EarlierPhase) {
    let (
        repo,
        CheckpointWithLaterWork {
            reservation_id,
            checkpoint_tip,
        },
    ) = start_shared_phase(earlier);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let later_path = match earlier {
        EarlierPhase::Active | EarlierPhase::MissingTarget => {
            fixtures::assert_success(&repo.claim(&holder, "file:later.rs", FIRST_RUN, None));
            "later.rs"
        },
        EarlierPhase::SharedStart => "later.rs",
        EarlierPhase::Checkpointed => {
            repo.git(repo.root(), &["config", "core.ignorecase", "true"]);
            fixtures::assert_success(&repo.claim(&holder, "file:LATER.rs", SECOND_RUN, None));
            "later.rs"
        },
        EarlierPhase::EditedBeforeOverlap => {
            fs::write(holder.join("phase.rs"), "first phase pending edit\n")
                .expect("pending edit should write");
            fixtures::assert_success(&repo.claim(&holder, "file:phase.rs", SECOND_RUN, None));
            "phase.rs"
        },
    };
    let content = if matches!(earlier, EarlierPhase::EditedBeforeOverlap) {
        "first phase pending edit\n"
    } else {
        "second phase\n"
    };
    repo.commit_file(&holder, later_path, content, "pending work");
    if matches!(
        earlier,
        EarlierPhase::Checkpointed | EarlierPhase::EditedBeforeOverlap
    ) {
        repo.git(
            repo.root(),
            &["merge", "--quiet", "--ff-only", &checkpoint_tip],
        );
    }
    record_checkpoint_fixture(root, &repo, reservation_id, checkpoint_tip);
}

fn build_interleaved_older_phase(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(MAIN_CHECKPOINT_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    fixtures::assert_success(&repo.claim(&holder, "file:b.rs", FIRST_RUN, None));
    repo.commit_file(&holder, "b.rs", "older work\n", "older work");
    let boundary = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    let claimed = repo.claim(&holder, "file:a.rs", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    repo.commit_file(&holder, "b.rs", "more older work\n", "more older work");
    repo.commit_file(&holder, "a.rs", "newer work\n", "newer work");
    record_checkpoint_fixture(root, &repo, fixtures::claim_id(&claimed), boundary);
}

fn build_active_after_outstanding_phase(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(MAIN_CHECKPOINT_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let earlier = repo.claim(&holder, "file:b.rs", FIRST_RUN, None);
    fixtures::assert_success(&earlier);
    let earlier = fixtures::claim_id(&earlier);
    repo.commit_file(&holder, "b.rs", "first checkpoint\n", "first checkpoint");
    fixtures::assert_reservation_open(&repo.run(&holder, &["release", &earlier, "--json"]));
    let claimed = repo.claim(&holder, "file:a.rs", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    repo.commit_file(
        &holder,
        "b.rs",
        "older pending work\n",
        "older pending work",
    );
    let earlier_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    let updated = repo.run(&holder, &["release", &earlier, "--json"]);
    fixtures::assert_reservation_open(&updated);
    assert_eq!(
        repo.git_stdout(
            repo.root(),
            &[
                "rev-parse",
                &format!("refs/cargo-berth/reservations/{earlier}")
            ],
        ),
        earlier_tip
    );
    repo.commit_file(&holder, "a.rs", "newer work\n", "newer work");
    record_checkpoint_fixture(root, &repo, fixtures::claim_id(&claimed), earlier_tip);
}

fn build_disjoint_foreign_merge(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(MAIN_CHECKPOINT_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let foreign = repo.main_lane("foreign-phase");
    fixtures::assert_success(&repo.claim(&foreign, "file:b.rs", SECOND_RUN, None));
    repo.commit_file(&foreign, "b.rs", "foreign work\n", "foreign work");
    let foreign_tip = repo.git_stdout(&foreign, &["rev-parse", "HEAD"]);
    let claimed = repo.claim(&holder, "file:a.rs", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    repo.commit_file(&holder, "a.rs", "holder work\n", "holder work");
    repo.git(
        &holder,
        &["merge", "--quiet", "--no-ff", "--no-edit", "foreign-phase"],
    );
    record_checkpoint_fixture(root, &repo, fixtures::claim_id(&claimed), foreign_tip);
}

pub(super) const ACTIVE_WITH_FOREIGN_KEPT_RELEASE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-with-foreign-kept-release",
        build: |root| build_foreign_kept_release(root, ForeignCheckpoint::Absent),
        ..ACTIVE_WITH_DISJOINT_FOREIGN_MERGE.repository
    },
    ..ACTIVE_WITH_DISJOINT_FOREIGN_MERGE
};

pub(super) const ACTIVE_WITH_FOREIGN_KEPT_SUFFIX: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "active-with-foreign-kept-suffix",
        build: |root| build_foreign_kept_release(root, ForeignCheckpoint::Landed),
        ..ACTIVE_WITH_FOREIGN_KEPT_RELEASE.repository
    },
    ..ACTIVE_WITH_FOREIGN_KEPT_RELEASE
};

#[derive(Clone, Copy)]
enum ForeignCheckpoint {
    Absent,
    Landed,
}

fn build_foreign_kept_release(root: &Path, checkpoint: ForeignCheckpoint) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    let foreign = repo.main_lane("foreign-phase");
    let claimed = repo.claim(&foreign, "file:b.rs", SECOND_RUN, None);
    fixtures::assert_success(&claimed);
    let foreign_id = fixtures::claim_id(&claimed);
    if matches!(checkpoint, ForeignCheckpoint::Landed) {
        repo.commit_file(&foreign, "b.rs", "checkpoint work\n", "foreign checkpoint");
        let release = repo.run(&foreign, &["release", &foreign_id, "--json"]);
        fixtures::assert_reservation_open(&release);
        assert_eq!(fixtures::json(&release)["status"], "outstanding");
        repo.git(
            repo.root(),
            &["merge", "--quiet", "--ff-only", "foreign-phase"],
        );
    }
    repo.commit_file(&foreign, "b.rs", "foreign work\n", "kept work");
    let kept_tip = repo.git_stdout(&foreign, &["rev-parse", "HEAD"]);
    let kept = repo.run(
        &foreign,
        &[
            "release",
            &foreign_id,
            "--keep-work",
            "--why",
            "keep foreign work",
            "--json",
        ],
    );
    fixtures::assert_success(&kept);
    assert_eq!(fixtures::json(&kept)["status"], "released");
    let holder = repo.main_lane(CHECKPOINT_LANE);
    let claimed = repo.claim(&holder, "file:a.rs", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    repo.commit_file(&holder, "a.rs", "holder work\n", "holder work");
    repo.git(
        &holder,
        &["merge", "--quiet", "--no-ff", "--no-edit", "foreign-phase"],
    );
    record_checkpoint_fixture(root, &repo, fixtures::claim_id(&claimed), kept_tip);
}

fn build_backdated_foreign_start(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(MAIN_CHECKPOINT_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let foreign = repo.main_lane("foreign-phase");
    let foreign_claim = repo.claim(&foreign, "file:phase.rs", SECOND_RUN, None);
    fixtures::assert_success(&foreign_claim);
    repo.commit_file(&foreign, "phase.rs", "foreign work\n", "foreign work");
    let foreign_tip = repo.git_stdout(&foreign, &["rev-parse", "HEAD"]);
    repo.commit_file(&holder, "other.rs", "holder boundary\n", "holder boundary");
    let claimed = repo.run(
        &holder,
        &[
            "claim",
            "file:phase.rs",
            "--run",
            FIRST_RUN,
            "--head",
            &foreign_tip,
            "--override",
            &fixtures::claim_id(&foreign_claim),
            "--overlap-why",
            "reviewed phase overlap",
            "--json",
        ],
    );
    fixtures::assert_success(&claimed);
    repo.git(
        &holder,
        &["merge", "--quiet", "--no-ff", "--no-edit", "foreign-phase"],
    );
    repo.commit_file(&holder, "phase.rs", "holder work\n", "holder work");
    record_checkpoint_fixture(root, &repo, fixtures::claim_id(&claimed), foreign_tip);
}

const FIRST_PHASE_WORK: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "first-phase-work",
        build: build_first_phase_work,
        ..MAIN_CHECKPOINT_LANE.repository
    },
    ..MAIN_CHECKPOINT_LANE
};

fn build_first_phase_work(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(MAIN_CHECKPOINT_LANE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let claim = repo.claim(&holder, "file:phase.rs", FIRST_RUN, None);
    fixtures::assert_success(&claim);
    let reservation_id = fixtures::claim_id(&claim);
    repo.commit_file(&holder, "phase.rs", "first phase\n", "first phase");
    let checkpoint_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    record_checkpoint_fixture(root, &repo, reservation_id, checkpoint_tip);
}

const RELEASED_FIRST_PHASE: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "released-first-phase",
        build: |root| {
            let repo = IntegrationRepository::from_recorded_template(FIRST_PHASE_WORK);
            let holder = repo.recorded_lane(CHECKPOINT_LANE);
            let id = checkpoint_state(repo.root()).reservation_id;
            fixtures::assert_reservation_open(&repo.run(&holder, &["release", &id, "--json"]));
            repo.write_recorded_template(root);
        },
        ..FIRST_PHASE_WORK.repository
    },
    ..FIRST_PHASE_WORK
};

fn build_checkpoint_before_backdated_claim(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(RELEASED_FIRST_PHASE);
    let holder = repo.recorded_lane(CHECKPOINT_LANE);
    let CheckpointWithLaterWork {
        reservation_id,
        checkpoint_tip,
    } = checkpoint_state(repo.root());
    repo.commit_file(
        &holder,
        "phase.rs",
        "more first phase work\n",
        "more first phase work",
    );
    fixtures::assert_success(&repo.run(
        &holder,
        &[
            "claim",
            "file:phase.rs",
            "--head",
            &checkpoint_tip,
            "--run",
            SECOND_RUN,
            "--json",
        ],
    ));
    repo.git(
        repo.root(),
        &["merge", "--quiet", "--ff-only", &checkpoint_tip],
    );
    record_checkpoint_fixture(root, &repo, reservation_id, checkpoint_tip);
}

fn build_checkpoint_with_foreign_merge(root: &Path) {
    let repo = IntegrationRepository::from_recorded_template(UNHOOKED_PAIR);
    repo.commit_file(
        repo.root(),
        "phase.rs",
        "first line\n\n\n\n\nlast line\n",
        "base",
    );
    let holder = repo.main_lane(CHECKPOINT_LANE);
    let outsider = repo.main_lane("foreign-phase");
    let claim = repo.claim(&holder, "file:phase.rs", FIRST_RUN, None);
    fixtures::assert_success(&claim);
    let reservation_id = fixtures::claim_id(&claim);
    repo.commit_file(
        &holder,
        "phase.rs",
        "first phase\n\n\n\n\nlast line\n",
        "first phase",
    );
    let checkpoint_tip = repo.git_stdout(&holder, &["rev-parse", "HEAD"]);
    fixtures::assert_reservation_open(&repo.run(&holder, &["release", &reservation_id, "--json"]));
    fixtures::assert_success(&repo.run(
        &outsider,
        &[
            "claim",
            "file:phase.rs",
            "--run",
            SECOND_RUN,
            "--override",
            &reservation_id,
            "--overlap-why",
            "reviewed phase overlap",
            "--json",
        ],
    ));
    repo.commit_file(
        &outsider,
        "phase.rs",
        "first line\n\n\n\n\nforeign phase\n",
        "foreign phase",
    );
    repo.git(
        &holder,
        &["merge", "--quiet", "--no-ff", "--no-edit", "foreign-phase"],
    );
    record_checkpoint_fixture(root, &repo, reservation_id, checkpoint_tip);
}

fn build_checkpoint_with_later_work(root: &Path, target: &str) {
    let repo = IntegrationRepository::from_recorded_template(crate::INITIAL_INTEGRATION_PAIR);
    let lane = repo.lane(CHECKPOINT_LANE, target);
    let claimed = repo.claim(&lane, "file:checkpoint.txt", FIRST_RUN, None);
    fixtures::assert_success(&claimed);
    let reservation_id = fixtures::json(&claimed)["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("reservation id")
        .to_owned();
    repo.commit_file(&lane, "checkpoint.txt", "checkpoint\n", "checkpoint work");
    let checkpoint_tip = repo.git_stdout(&lane, &["rev-parse", "HEAD"]);
    fixtures::assert_reservation_open(&repo.run(&lane, &["release", &reservation_id, "--json"]));
    repo.commit_file(&lane, "later.txt", "later\n", "later work");
    record_checkpoint_fixture(root, &repo, reservation_id, checkpoint_tip);
}

fn record_checkpoint_fixture(
    root: &Path,
    repo: &IntegrationRepository,
    reservation_id: String,
    checkpoint_tip: String,
) {
    repo.write_recorded_template(root);
    record_checkpoint_state(root, reservation_id, checkpoint_tip);
}

fn record_checkpoint_state(root: &Path, reservation_id: String, checkpoint_tip: String) {
    let state = CheckpointWithLaterWork {
        reservation_id,
        checkpoint_tip,
    };
    fs::write(
        root.join(STATE),
        serde_json::to_vec(&state).expect("checkpoint state should encode"),
    )
    .expect("checkpoint state should write");
}
