//! Recorded work before checkpoint-free integration recovery.

use std::fs;
use std::path::Path;
use std::path::PathBuf;

use crate::fixtures;
use crate::fixtures::FIRST_RUN;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::LedgerTemplate;
use crate::recorded_history;

const EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");

pub(super) const MERGED_ACTIVE_HOLDER: LedgerTemplate =
    recorded_history::template("liveness-merged-active-holder-without-checkpoint", |root| {
        build(root, WorkLanding::Merged);
    });
pub(super) const LATER_UNMERGED_HOLDER: LedgerTemplate = recorded_history::template(
    "liveness-later-unmerged-holder-without-checkpoint",
    build_later_unmerged_holder,
);

pub(super) const SWITCHED_BRANCH_HOLDER: LedgerTemplate = recorded_history::template(
    "liveness-switched-branch-holder-without-checkpoint",
    |root| build(root, WorkLanding::SwitchedBranch),
);

pub(super) const CLEAN_MERGED_HOLDER: LedgerTemplate =
    recorded_history::template("liveness-clean-merged-holder-without-checkpoint", |root| {
        build(root, WorkLanding::MergedBeforeClaim);
    });

pub(super) const HOLDER_WORK_PATH: &str = "work.txt";

#[derive(Clone, Copy)]
enum WorkLanding {
    Merged,
    SwitchedBranch,
    MergedBeforeClaim,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct AbsentHolderHistory {
    pub(super) reservation_id: String,
    pub(super) holder:         PathBuf,
    pub(super) claim_head:     String,
    pub(super) work_head:      String,
    pub(super) target:         String,
}

fn build(destination: &Path, landing: WorkLanding) {
    let repository = IntegrationRepository::new(EXECUTABLE);
    let holder = repository.lane("absent-holder", "main");
    if matches!(landing, WorkLanding::MergedBeforeClaim) {
        commit_without_hooks(&repository, &holder, "first work\n");
        merge_holder(&repository, "absent-holder");
    }
    let claim_head = repository.git_stdout(&holder, &["rev-parse", "HEAD"]);
    let scope = format!("file:{HOLDER_WORK_PATH}");
    let claim = repository.claim(&holder, &scope, FIRST_RUN, Some("main"));
    fixtures::assert_success(&claim);
    let reservation_id = fixtures::claim_id(&claim);
    let work_branch = if matches!(landing, WorkLanding::SwitchedBranch) {
        repository.git_without_hooks(&holder, &["checkout", "--quiet", "-b", "switched-holder"]);
        "switched-holder"
    } else {
        "absent-holder"
    };
    if matches!(landing, WorkLanding::MergedBeforeClaim) {
        fixtures::assert_success(&repository.run(repository.root(), &["board", "--json"]));
    } else {
        commit_without_hooks(&repository, &holder, "first work\n");
        fixtures::assert_success(&repository.run(repository.root(), &["board", "--json"]));
        merge_holder(&repository, work_branch);
    }
    let target = repository.git_stdout(repository.root(), &["rev-parse", "HEAD"]);
    let work_head = repository.git_stdout(&holder, &["rev-parse", "HEAD"]);
    check_holder_history(repository.root(), &work_head);
    recorded_history::save(
        destination,
        repository.root(),
        &AbsentHolderHistory {
            reservation_id,
            holder,
            claim_head,
            work_head,
            target,
        },
    );
}

fn build_later_unmerged_holder(destination: &Path) {
    let repo = IntegrationRepository::from_recorded_template(MERGED_ACTIVE_HOLDER);
    let mut state: AbsentHolderHistory = recorded_history::read(repo.root());
    commit_without_hooks(&repo, &state.holder, "later work not merged\n");
    fixtures::assert_success(&repo.run(repo.root(), &["board", "--json"]));
    state.work_head = repo.git_stdout(&state.holder, &["rev-parse", "HEAD"]);
    check_holder_history(repo.root(), &state.work_head);
    recorded_history::save(destination, repo.root(), &state);
}

fn check_holder_history(root: &Path, work_head: &str) {
    let journal = fs::read_to_string(root.join(".git/cargo-berth/journal.ndjson"))
        .expect("fixture journal should read");
    assert!(!journal.contains("\"op\":\"checkpoint\""));
    assert!(journal.contains(work_head));
}

fn merge_holder(repository: &IntegrationRepository, branch: &str) {
    repository.git(
        repository.root(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "--ff-only",
            branch,
        ],
    );
}

fn commit_without_hooks(repository: &IntegrationRepository, holder: &Path, content: &str) {
    fs::write(holder.join(HOLDER_WORK_PATH), content).expect("holder work should write");
    repository.git(holder, &["add", HOLDER_WORK_PATH]);
    repository.git(
        holder,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "holder work",
        ],
    );
}
