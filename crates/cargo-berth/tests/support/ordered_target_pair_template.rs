//! Ordered integration lanes recorded before the gate test clocks start.
use std::fs;
use std::path::Path;
use std::process::Output;

use crate::edges_templates::INITIAL_INTEGRATION_PAIR;
use crate::fixtures;
use crate::fixtures::FIRST_RUN;
use crate::fixtures::GitDriver;
use crate::fixtures::LedgerFixture;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::OptionalLocks;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::SECOND_RUN;
use crate::fixtures::TemplateBuildTiming;
use crate::fixtures::berth_command;
use crate::git::CommandDeadlineExt as _;

const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");
const GIT: GitDriver = GitDriver {
    executable:          BERTH_EXECUTABLE,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &[
        "CARGO_BERTH_RUN",
        "CARGO_BERTH_SESSION_ID",
        "GIT_DIR",
        "GIT_COMMON_DIR",
    ],
};
pub(super) const WITNESSES: &str = ".git/ordered-target-pair.json";

/// Two independent tips with a real deferred claim and sequence edge.
pub(crate) const SEPARATE_TARGET_PAIR: LedgerTemplate = LedgerTemplate {
    repository:   RepositoryTemplate {
        executable: BERTH_EXECUTABLE,
        name:       "separate-ordered-target-pair",
        build:      build_pair,
    },
    ledger:       LedgerFixture::Recorded,
    build_timing: TemplateBuildTiming::BeforeRun,
};

/// The ordered successor contains its predecessor, which has not reached the target.
pub(crate) const MERGED_TARGET_PAIR: LedgerTemplate = LedgerTemplate {
    repository: RepositoryTemplate {
        name: "merged-ordered-target-pair",
        build: build_merged_pair,
        ..SEPARATE_TARGET_PAIR.repository
    },
    ..SEPARATE_TARGET_PAIR
};

/// Recorded identities and commit witnesses used by the unchanged gate subjects.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct TargetPairWitnesses {
    pub(crate) predecessor_id:     String,
    pub(crate) successor_id:       String,
    pub(crate) integration_before: String,
    pub(crate) predecessor_tip:    String,
    pub(crate) successor_tip:      String,
}

fn build_pair(root: &Path) {
    INITIAL_INTEGRATION_PAIR.restore_into(root);
    let worktrees = root.join(".git/fixture-worktrees");
    let predecessor = worktrees.join("target-a");
    let successor = worktrees.join("target-b");
    for (checkout, branch) in [(&predecessor, "target-a"), (&successor, "target-b")] {
        GIT.add_worktree_without_hooks(root, checkout, branch, "integration");
        GIT.run(
            root,
            [
                "config",
                &format!("branch.{branch}.cargoBerthTarget"),
                "integration",
            ],
        );
    }
    let integration_before = GIT.stdout(root, ["rev-parse", "integration"]);
    fs::write(predecessor.join("shared.txt"), "A\n").expect("predecessor work should write");
    let (predecessor_id, successor_id) = order_claims(root, &predecessor, &successor);
    for (checkout, contents, message) in [
        (&predecessor, "A\n", "A work"),
        (&successor, "B\n", "B work"),
    ] {
        fs::write(checkout.join("shared.txt"), contents).expect("lane work should write");
        GIT.run(checkout, ["add", "shared.txt"]);
        GIT.run(checkout, ["commit", "--quiet", "-m", message]);
    }
    let witnesses = TargetPairWitnesses {
        predecessor_id,
        successor_id,
        integration_before,
        predecessor_tip: GIT.stdout(&predecessor, ["rev-parse", "HEAD"]),
        successor_tip: GIT.stdout(&successor, ["rev-parse", "HEAD"]),
    };
    write_witnesses(root, &witnesses);
}

fn build_merged_pair(root: &Path) {
    SEPARATE_TARGET_PAIR.restore_into(root);
    let successor = root.join(".git/fixture-worktrees/target-b");
    GIT.run(&successor, ["merge", "-s", "ours", "--no-edit", "target-a"]);
    let mut witnesses: TargetPairWitnesses = serde_json::from_slice(
        &fs::read(root.join(WITNESSES)).expect("target pair witnesses should read"),
    )
    .expect("target pair witnesses should decode");
    witnesses.successor_tip = GIT.stdout(&successor, ["rev-parse", "HEAD"]);
    write_witnesses(root, &witnesses);
}

fn write_witnesses(root: &Path, witnesses: &TargetPairWitnesses) {
    fs::write(
        root.join(WITNESSES),
        serde_json::to_vec(witnesses).expect("target pair witnesses should encode"),
    )
    .expect("target pair witnesses should write");
}

fn order_claims(root: &Path, predecessor: &Path, successor: &Path) -> (String, String) {
    let claimed = run_berth(
        predecessor,
        &[
            "claim",
            "file:shared.txt",
            "--run",
            FIRST_RUN,
            "--json",
            "--target",
            "integration",
        ],
    );
    let predecessor_id = claim_id(&claimed);
    let own_scope = fixtures::deferring_run_scope(SECOND_RUN);
    drop(run_berth(
        successor,
        &[
            "claim",
            &own_scope,
            "--run",
            SECOND_RUN,
            "--why",
            "protect deferred work",
            "--target",
            "integration",
            "--json",
        ],
    ));
    let deferred = run_berth(
        successor,
        &[
            "claim",
            "file:shared.txt",
            "--run",
            SECOND_RUN,
            "--defer",
            &predecessor_id,
            "--overlap-why",
            "the order needs a decision",
            "--why",
            "protect deferred work",
            "--json",
        ],
    );
    let successor_id = claim_id(&deferred);
    drop(run_berth(
        root,
        &[
            "sequence",
            &predecessor_id,
            &successor_id,
            "--why",
            "A lands before B",
            "--json",
        ],
    ));
    (predecessor_id, successor_id)
}

fn run_berth(root: &Path, args: &[&str]) -> Output {
    let output = berth_command(BERTH_EXECUTABLE)
        .args(args)
        .current_dir(root)
        .env_remove("CARGO_BERTH_RUN")
        .env_remove("CARGO_BERTH_SESSION_ID")
        .bounded_output()
        .expect("target pair setup command should run");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn claim_id(output: &Output) -> String {
    let envelope: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("claim should print JSON");
    envelope["payload"]["data"]["reservation_id"]
        .as_str()
        .expect("claim should identify its reservation")
        .to_owned()
}
