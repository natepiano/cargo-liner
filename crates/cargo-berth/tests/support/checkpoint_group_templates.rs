//! Claims on one `phase` branch, and the rewritten histories that release tests start from.
//!
//! In each rewritten history, the hooks of the rebase recorded a rewrite marker. No later
//! `cargo-berth` command ran, so the releases of a test move the checkpoints.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

use serde_json::Value;

use crate::fixtures;
use crate::fixtures::FIRST_RUN;
use crate::fixtures::FixtureCommand;
use crate::fixtures::GitDriver;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::LedgerFixture;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::OptionalLocks;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::TemplateBuildTiming;
use crate::fixtures::berth_command;
use crate::git::CommandDeadlineExt as _;
use crate::loose_refs;

const BERTH: &str = env!("CARGO_BIN_EXE_cargo-berth");
/// The work name of the first claim.
pub(super) const CLAIM_SESSION: &str = "widget.2026-12-14.12:13:07";
pub(super) const BUILDER_SESSION: &str = "builder.2026-12-14.12:13:08";
pub(super) const PAINTER_SESSION: &str = "painter.2026-12-14.12:13:09";
pub(super) const FIRST_FILE: &str = "a.rs";
pub(super) const SECOND_FILE: &str = "b.rs";
pub(super) const THIRD_FILE: &str = "c.rs";
pub(super) const FOURTH_FILE: &str = "d.rs";
/// Three claims that share no file.
pub(super) const SEPARATE_CLAIMS: [(&str, &[&str]); 3] = [
    (CLAIM_SESSION, &[FIRST_FILE]),
    (BUILDER_SESSION, &[SECOND_FILE]),
    (PAINTER_SESSION, &[THIRD_FILE]),
];
pub(super) const GIT: GitDriver = GitDriver {
    executable:          BERTH,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &["CARGO_BERTH_RUN", "CARGO_BERTH_SESSION_ID"],
};

/// The rebase put the released commit of the second claim below the commit of the first claim.
/// `main` has the file of the first claim.
pub(super) const SIBLING_COMMIT_BELOW_CLAIM: LedgerTemplate =
    template("sibling-commit-below-claim", |root| {
        RELEASED_STACKED_CLAIMS.restore_into(root);
        reverse_the_phase_commits(root);
        land_file(root, FIRST_FILE);
    });

/// The same history, but the second claim did not release its commit.
pub(super) const ACTIVE_SIBLING_COMMIT_BELOW_CLAIM: LedgerTemplate =
    template("active-sibling-commit-below-claim", |root| {
        STACKED_CLAIMS.restore_into(root);
        // Keep the landing distinct even if both commits occur in the same second.
        let original = GIT.stdout(root, ["show", "-s", "--format=%at", "HEAD^"]);
        let landing = original.parse::<u64>().expect("read the author time") + 1;
        reverse_the_phase_commits(root);
        GIT.run_without_hooks(root, ["checkout", "--quiet", "phase", "--", FIRST_FILE]);
        GIT.run_without_hooks(
            root,
            [
                "commit",
                "--quiet",
                "--date",
                &format!("@{landing}"),
                "-m",
                FIRST_FILE,
            ],
        );
    });

/// The rebase put two commits below the commit of the first claim: the released commit of the
/// second claim, and a commit of `THIRD_FILE`, which no claim holds. `main` has the file of the
/// first claim.
pub(super) const UNHELD_COMMIT_BELOW_CLAIM: LedgerTemplate =
    template("unheld-commit-below-claim", |root| {
        RELEASED_STACKED_CLAIMS.restore_into(root);
        commit_file(root, THIRD_FILE);
        reverse_the_phase_commits(root);
        land_file(root, FIRST_FILE);
    });

/// The rebase put one commit below the commit of the first claim. It has the file of the active
/// second claim, and `THIRD_FILE`, which no claim holds. `main` has the file of the first claim.
pub(super) const PARTLY_HELD_COMMIT_BELOW_CLAIM: LedgerTemplate =
    template("partly-held-commit-below-claim", |root| {
        STACKED_CLAIMS.restore_into(root);
        fs::write(root.join(THIRD_FILE), "// Work of no claim.\n").expect("write the file");
        GIT.run(root, ["add", THIRD_FILE]);
        GIT.run_without_hooks(root, ["commit", "--quiet", "--amend", "--no-edit"]);
        reverse_the_phase_commits(root);
        land_file(root, FIRST_FILE);
    });

/// Two claims with one start released their commits, then a rebase moved both commits onto a new
/// commit of `main`. `main` has the file of the second claim.
pub(super) const REBASED_CLAIMS_WITH_ONE_START: LedgerTemplate =
    template("rebased-claims-with-one-start", |root| {
        RELEASED_CLAIMS_WITH_ONE_START.restore_into(root);
        rebase_after_target_commit(root, THIRD_FILE);
        land_file(root, SECOND_FILE);
    });

/// The same claims and commits, but the rebase also added `FOURTH_FILE` to the commit of the second
/// claim. No claim holds `FOURTH_FILE`. `main` has the file of the second claim.
pub(super) const REBASED_CLAIMS_WITH_ADDED_FILE: LedgerTemplate =
    template("rebased-claims-with-added-file", |root| {
        RELEASED_CLAIMS_WITH_ONE_START.restore_into(root);
        fs::write(root.join(FOURTH_FILE), "// Work of no claim.\n").expect("write the file");
        GIT.run(root, ["add", FOURTH_FILE]);
        GIT.run_without_hooks(root, ["commit", "--quiet", "--fixup", "HEAD"]);
        rebase_with(
            root,
            THIRD_FILE,
            &[
                "-c",
                "sequence.editor=:",
                "rebase",
                "--quiet",
                "-i",
                "--autosquash",
                "main",
            ],
        );
        land_file(root, SECOND_FILE);
    });

/// Two claims with one start released their commits, then two rebases moved both commits, each onto
/// a new commit of `main`. Each rebase left one marker.
pub(super) const CLAIMS_REBASED_TWICE: LedgerTemplate = template("claims-rebased-twice", |root| {
    RELEASED_CLAIMS_WITH_ONE_START.restore_into(root);
    for file in [THIRD_FILE, FOURTH_FILE] {
        rebase_after_target_commit(root, file);
    }
    assert_eq!(fixtures::pending_markers(root).len(), 2);
});

/// One claim started above a commit of `THIRD_FILE` and released its own commit, then a rebase
/// moved both commits onto a new commit of `main`. `main` has the file of the claim.
pub(super) const REBASED_CLAIM_ABOVE_EARLIER_COMMIT: LedgerTemplate =
    template("rebased-claim-above-earlier-commit", |root| {
        build_phase_repository(root);
        commit_file(root, THIRD_FILE);
        let id = claim(root, SEPARATE_CLAIMS[0]);
        let commit = commit_file(root, FIRST_FILE);
        assert_protected_tip(root, &id, CLAIM_SESSION, &commit);
        rebase_after_target_commit(root, FOURTH_FILE);
        land_file(root, FIRST_FILE);
    });

/// The first claim released its commit. The second claim started there and committed its work. Only
/// the templates in this file start from it.
const STACKED_CLAIMS: LedgerTemplate = template("stacked-claims", |root| {
    build_phase_repository(root);
    let [first_claim, second_claim, _] = SEPARATE_CLAIMS;
    let first = claim(root, first_claim);
    let first_commit = commit_file(root, FIRST_FILE);
    assert_protected_tip(root, &first, CLAIM_SESSION, &first_commit);
    claim(root, second_claim);
    commit_file(root, SECOND_FILE);
});

const fn template(name: &'static str, build: fn(&Path)) -> LedgerTemplate {
    LedgerTemplate {
        repository:   RepositoryTemplate {
            executable: BERTH,
            name,
            build,
        },
        ledger:       LedgerFixture::Recorded,
        build_timing: TemplateBuildTiming::BeforeRun,
    }
}

/// Initialize `cargo-berth` on `main`, then check out the new branch `phase`.
pub(super) fn build_phase_repository(root: &Path) {
    IntegrationRepository::build_main_template(root, BERTH);
    GIT.run_without_hooks(root, ["switch", "--quiet", "-c", "phase"]);
}

const RELEASED_CLAIMS_WITH_ONE_START: LedgerTemplate = template(
    "released-claims-with-one-start",
    build_released_claims_with_one_start,
);

/// Release one commit for each of two claims that have the same start.
fn build_released_claims_with_one_start(root: &Path) {
    build_phase_repository(root);
    let [first_claim, second_claim, _] = SEPARATE_CLAIMS;
    let [first, second] = [first_claim, second_claim].map(|selected| claim(root, selected));
    let commits = [FIRST_FILE, SECOND_FILE].map(|file| commit_file(root, file));
    assert_protected_tip(root, &first, CLAIM_SESSION, &commits[0]);
    assert_protected_tip(root, &second, BUILDER_SESSION, &commits[1]);
}

const RELEASED_STACKED_CLAIMS: LedgerTemplate =
    template("released-stacked-claims", build_released_stacked_claims);

/// Restore `STACKED_CLAIMS`, then release the commit of the second claim.
fn build_released_stacked_claims(root: &Path) {
    STACKED_CLAIMS.restore_into(root);
    let second = claimed_ids(root).pop().expect("the journal has two claims");
    assert_protected_tip(root, &second, BUILDER_SESSION, &head_commit(root));
}

/// Rebase the `phase` branch with its commits in the opposite order, then check out `main`. The
/// hooks record the rewrite.
fn reverse_the_phase_commits(root: &Path) {
    GIT.rebase_in_reverse_order(root, "main");
    let changed = GIT.stdout(root, ["diff", "--name-only", "HEAD~1", "HEAD"]);
    assert_eq!(changed, FIRST_FILE);
    assert_rewrite_is_pending(root);
    GIT.run_without_hooks(root, ["switch", "--quiet", "main"]);
}

/// Commit `file` on `main`, rebase the `phase` branch onto it, then check out `main`. The hooks
/// record the rewrite.
fn rebase_after_target_commit(root: &Path, file: &str) {
    rebase_with(root, file, &["rebase", "--quiet", "main"]);
}

/// Do the steps of [`rebase_after_target_commit`] with the Git `arguments` of the rebase.
fn rebase_with(root: &Path, file: &str, arguments: &[&str]) {
    GIT.run_without_hooks(root, ["switch", "--quiet", "main"]);
    commit_file(root, file);
    GIT.run_without_hooks(root, ["switch", "--quiet", "phase"]);
    GIT.run(root, arguments);
    assert_rewrite_is_pending(root);
    GIT.run_without_hooks(root, ["switch", "--quiet", "main"]);
}

/// Check that the hooks recorded the rewrite and that no checkpoint moved to a rewritten commit.
/// The hooks can move the start of an active claim.
#[track_caller]
fn assert_rewrite_is_pending(root: &Path) {
    assert_ne!(fixtures::pending_markers(root), [] as [PathBuf; 0]);
    let moved_checkpoints = fixtures::journal_events(root, "resnapshot")
        .into_iter()
        .filter(|event| event["snapshot"]["stage"] == "outstanding")
        .collect::<Vec<_>>();
    assert_eq!(moved_checkpoints, [] as [Value; 0]);
}

/// Read the reservation IDs from the journal, in the order of the claims.
pub(super) fn claimed_ids(root: &Path) -> Vec<String> {
    fixtures::journal_events(root, "claim")
        .iter()
        .map(|event| {
            event["reservation_id"]
                .as_str()
                .expect("a claim names its reservation")
                .to_owned()
        })
        .collect()
}

/// Commit `file` of the `phase` branch on `main`, the checked-out branch.
pub(super) fn land_file(root: &Path, file: &str) {
    GIT.run_without_hooks(root, ["checkout", "--quiet", "phase", "--", file]);
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", file]);
}

#[track_caller]
pub(super) fn assert_protected_tip(root: &Path, id: &str, session: &str, commit: &str) {
    assert_eq!(
        open_release_data(root, id, session)["protected_tip"],
        commit
    );
}

/// Release a reservation that stays open, and return the answer.
#[track_caller]
pub(super) fn open_release_response(root: &Path, id: &str, session: &str) -> Value {
    let release = berth(root, &["release", id, "--json"], session);
    fixtures::assert_reservation_open(&release);
    fixtures::json(&release)
}

/// Release a reservation that stays open, and return `payload.data` of the answer.
#[track_caller]
pub(super) fn open_release_data(root: &Path, id: &str, session: &str) -> Value {
    open_release_response(root, id, session)["payload"]["data"].take()
}

/// Claim the files under one session and return the reservation ID.
pub(super) fn claim(root: &Path, (session, files): (&str, &[&str])) -> String {
    claimed_reservation(&mut claim_command(root, files, session))
}

pub(super) fn claim_command(root: &Path, files: &[&str], session: &str) -> FixtureCommand {
    let mut command = selected_command(root, &["claim"], session);
    command
        .args(files.iter().copied().map(file_scope))
        .arg("--json");
    command
}

pub(super) fn file_scope(file: &str) -> String { format!("file:{file}") }

pub(super) fn claimed_reservation(claim_command: &mut FixtureCommand) -> String {
    let claim = claim_command.bounded_output().expect("run cargo-berth");
    fixtures::assert_success(&claim);
    fixtures::claim_id(&claim)
}

/// Read the commit of the checked-out branch without a Git process.
pub(super) fn head_commit(root: &Path) -> String {
    let head = fs::read_to_string(root.join(".git/HEAD")).expect("read HEAD");
    let branch = head
        .trim()
        .strip_prefix("ref: ")
        .expect("HEAD names a branch");
    loose_refs::read_loose_ref(root, branch)
}

/// Write each file with its contents, commit the files together, and return the commit ID.
pub(super) fn commit_files(root: &Path, files: &[(&str, &str)], message: &str) -> String {
    for (file, contents) in files {
        fs::write(root.join(file), contents).expect("write the file");
        GIT.run(root, ["add", file]);
    }
    GIT.run_without_hooks(root, ["commit", "--quiet", "-m", message]);
    head_commit(root)
}

/// Commit one file and return the commit ID.
pub(super) fn commit_file(root: &Path, file: &str) -> String {
    commit_files(root, &[(file, "// Work of one claim.\n")], file)
}

pub(super) fn berth(root: &Path, arguments: &[&str], session: &str) -> Output {
    selected_command(root, arguments, session)
        .bounded_output()
        .expect("run cargo-berth")
}

fn selected_command(root: &Path, arguments: &[&str], session: &str) -> FixtureCommand {
    let mut command = berth_command(BERTH);
    command
        .args(arguments)
        .current_dir(root)
        .env("CARGO_BERTH_RUN", FIRST_RUN)
        .env("CARGO_BERTH_SESSION_ID", session);
    command
}
