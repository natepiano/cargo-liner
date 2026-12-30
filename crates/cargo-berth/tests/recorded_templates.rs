#![allow(
    clippy::expect_used,
    reason = "fixture setup should stop on an unexpected command or filesystem failure"
)]

//! nextest setup entry point and the cold single-target setup regression.

mod support;

use support::fixtures;
use support::git;

#[path = "fixtures/prepared_lock_tests.rs"]
mod prepared_lock_tests;

#[path = "support/board_templates.rs"]
mod board_templates;
#[path = "support/checkpoint_group_templates.rs"]
mod checkpoint_group_templates;
#[path = "support/proof_subject_templates.rs"]
mod proof_subject_templates;

use std::env;
use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;
use std::time::Instant;

use absent_holder_templates::CLEAN_MERGED_HOLDER;
use absent_holder_templates::LATER_UNMERGED_HOLDER;
use absent_holder_templates::MERGED_ACTIVE_HOLDER;
use absent_holder_templates::SWITCHED_BRANCH_HOLDER;
use edges_fixtures::FULLY_LANDED_PREDECESSOR;
use edges_fixtures::PARTLY_LANDED_PREDECESSOR;
use hook_evidence_templates::ACTIVE_LANE;
use hook_evidence_templates::ACTIVE_READER;
use hook_evidence_templates::BUSY_SPARE;
use hook_evidence_templates::HELD_BASH;
use hook_evidence_templates::HELD_BEFORE_CHECKPOINT;
use hook_evidence_templates::INCURSION_ANSWERED_LOST_EVIDENCE;
use hook_evidence_templates::LANDED_ACTIVE;
use hook_evidence_templates::RESET_HOLDER;
use hook_evidence_templates::REWRITTEN_TRUNK_LOST_EVIDENCE;
use hook_evidence_templates::SAVED_FILE;
use hook_evidence_templates::SAVED_FOLDER;
use hook_evidence_templates::SAVED_LANE;
use hook_evidence_templates::SAVED_LANE_WITH_HELD_FILE;
use hook_evidence_templates::SAVED_WITH_SPARE;
use hook_evidence_templates::TWO_SAVED_RESERVATIONS;
use integration_templates::ACTIVE_BEFORE_LATER_PHASE;
use integration_templates::ACTIVE_WITH_LATER_PHASE_AND_MISSING_TARGET;
use integration_templates::ACTIVE_WITH_SHARED_PHASE_START;
use integration_templates::CHECKPOINT_BEFORE_BACKDATED_CLAIM;
use integration_templates::CHECKPOINT_BEFORE_DISJOINT_PHASE;
use integration_templates::CHECKPOINT_WITH_FOREIGN_MERGE;
use integration_templates::CHECKPOINT_WITH_LATER_WORK;
use integration_templates::ENDED_FIRST_COVER;
use integration_templates::MERGE_EXTENT_LANES_READY;
use integration_templates::MERGED_TRUNK_ONLY;
use integration_templates::MERGED_TRUNK_WITH_OWN_WORK;
use integration_templates::NEWER_TRUNK;
use integration_templates::PENDING_INTEGRATION_MERGE;
use integration_templates::PENDING_SIDE_MERGE;
use integration_templates::RELEASE_LANE_READY;
use integration_templates::TRUNK_CHECKPOINT_WITH_LATER_WORK;
use ledger_templates::PROJECTION_HISTORY;
use ledger_templates::RELEASE_ENROLLMENT;
use ledger_templates::SHARED_ENROLLMENT;
use ledger_templates::STACKED_ENROLLMENT;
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
use reanchoring_templates::ABORTABLE_CHECKPOINT;
use reanchoring_templates::ACCEPTED_FILE_CHANGED_AFTER_CHECKPOINT;
use reanchoring_templates::ACCEPTED_FILE_COMMIT_SKIPPED;
use reanchoring_templates::ACCEPTED_FILE_RESOLVED_AFTER_SKIP;
use reanchoring_templates::ACTIVE_BEFORE_OTHER_REBASE;
use reanchoring_templates::APPLY_CONFLICTED_CHECKPOINT;
use reanchoring_templates::APPLY_SIDE_BRANCH_CHECKPOINT;
use reanchoring_templates::APPLY_UNINTERRUPTED_CHECKPOINT;
use reanchoring_templates::CHECKPOINT_ABOVE_LATER_COMMIT;
use reanchoring_templates::CHECKPOINT_AMENDED_WITH_UNHOLDABLE_FILE;
use reanchoring_templates::CHECKPOINT_AMENDED_WITH_UNRESERVED_FILE;
use reanchoring_templates::CHECKPOINT_BEFORE_OTHER_REBASE;
use reanchoring_templates::CONFLICTING_TWO_HUNK_CHECKPOINT;
use reanchoring_templates::CONTINUED_SPLIT_RETENTION;
use reanchoring_templates::CONTINUED_SPLIT_SIBLING;
use reanchoring_templates::CONTINUED_SPLIT_SWITCHED;
use reanchoring_templates::DRAINED_SPLIT_RETENTION_CHECKPOINT;
use reanchoring_templates::DRAINED_SPLIT_SIBLING_CHECKPOINT;
use reanchoring_templates::DRAINED_SPLIT_SWITCHED_CHECKPOINT;
use reanchoring_templates::INTERACTIVE_ACTIVE_FIRST_SPLIT;
use reanchoring_templates::INTERACTIVE_CHECKPOINT_FIRST_SPLIT;
use reanchoring_templates::LOWER_FIRST_SPLIT;
use reanchoring_templates::ONE_HUNK_CHECKPOINT;
use reanchoring_templates::PENDING_REWRITE_WITH_OTHER_ACTIVE;
use reanchoring_templates::PENDING_REWRITE_WITH_OTHER_OUTSTANDING;
use reanchoring_templates::RECONCILED_INTERACTIVE_CHECKPOINT_SPLIT;
use reanchoring_templates::RECONCILED_SOFT_ACTIVE_SPLIT;
use reanchoring_templates::RECONCILED_SOFT_CHECKPOINT_SPLIT;
use reanchoring_templates::REFUSED_REF_WITH_OTHER_ACTIVE;
use reanchoring_templates::REFUSED_REF_WITH_OTHER_OUTSTANDING;
use reanchoring_templates::SOFT_ACTIVE_FIRST_SPLIT;
use reanchoring_templates::SOFT_CHECKPOINT_FIRST_SPLIT;
use reanchoring_templates::SPLIT_ACTIVE_PHASE;
use reanchoring_templates::SPLIT_LOWER_CHECKPOINT_ACTIVE_RETENTION;
use reanchoring_templates::SPLIT_LOWER_CHECKPOINT_SWITCHED_CHECKOUT;
use reanchoring_templates::SPLIT_LOWER_CHECKPOINT_UPDATED_SIBLING;
use reanchoring_templates::SPLIT_OUTSTANDING_PHASE;
use reanchoring_templates::STACKED_UPPER_CHECKPOINT;
use reanchoring_templates::TWO_CHECKPOINTS_WITH_PENDING_AMENDS;
use reanchoring_templates::TWO_REBASE_HISTORY;
use reanchoring_templates::UNHOLDABLE_REWRITE_BESIDE_OTHER_CHECKPOINT;
use reanchoring_templates::UNRESERVED_REBASE_PREFIX;
use reanchoring_templates::UPPER_FIRST_SPLIT;
use target_rebase_templates::ADVANCED_TARGET_CHECKPOINT;
use target_rebase_templates::MISSING_TARGET_CHECKPOINT;

use crate::fixtures::FIXTURE_CACHE_ROOT_ENV;
use crate::fixtures::FixtureCommand as Command;
use crate::fixtures::GitDriver;
use crate::fixtures::LedgerFixture;
use crate::fixtures::LedgerTemplate;
use crate::fixtures::OptionalLocks;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::fixture_cache_root;
use crate::fixtures::fixture_tempdir;
use crate::git::fixture_output_with_deadline;

#[path = "support/git_configuration.rs"]
mod git_configuration;
#[path = "support/loose_refs.rs"]
mod loose_refs;

#[path = "support/answers_fixtures.rs"]
mod answers_fixtures;

#[path = "support/compaction_fixture.rs"]
mod compaction_fixture;

#[path = "support/ledger_templates.rs"]
mod ledger_templates;

#[path = "support/hook_repository.rs"]
mod hook_repository;

#[path = "support/hook_evidence_templates.rs"]
mod hook_evidence_templates;

#[path = "support/edges_templates.rs"]
mod edges_templates;
#[path = "support/engine_instruction_templates.rs"]
mod engine_instruction_templates;
#[path = "support/integration_parent_reservations.rs"]
mod integration_parent_reservations;
#[path = "support/linked_checkout.rs"]
mod linked_checkout;
#[path = "support/successor_templates.rs"]
mod successor_templates;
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
#[path = "support/covered_branch_template.rs"]
mod covered_branch_template;
#[path = "support/ordered_target_pair_template.rs"]
mod ordered_target_pair_template;
#[path = "support/pending_rewrite_templates.rs"]
mod pending_rewrite_templates;
pub use pending_rewrite_templates::PENDING_ORDERED_REWRITE;
pub use pending_rewrite_templates::TWO_PENDING_ORDERED_REWRITES;
#[path = "support/drift_templates.rs"]
mod drift_templates;
#[path = "support/gate_templates.rs"]
mod gate_templates;
#[path = "support/parallel_templates.rs"]
mod parallel_templates;
#[path = "support/presentation_templates.rs"]
mod presentation_templates;
pub use gate_templates::CrossTargetLandingWitnesses;
pub use gate_templates::ENROLLED_PAIR;
pub use gate_templates::EnrolledPair;
pub use gate_templates::REVALIDATED_CROSS_TARGET_LANDING;
pub use gate_templates::UNENROLLED_PAIR;
pub use gate_templates::build_scratch_repository;
pub use gate_templates::enroll_pair;
pub use gate_templates::read_cross_target_landing;
pub use gate_templates::read_enrolled_pair;
pub use gate_templates::set_gate_mode;
#[path = "support/reanchoring_templates.rs"]
mod reanchoring_templates;

#[path = "support/target_rebase_templates.rs"]
mod target_rebase_templates;

#[path = "support/integration_templates.rs"]
mod integration_templates;
pub use reanchoring_templates::SplitRefChange;
pub use reanchoring_templates::SplitWorkflow;
#[path = "support/split_rebase.rs"]
mod split_rebase;

#[path = "support/stale_session_index.rs"]
mod stale_session_index;

#[path = "support/gate_fixtures.rs"]
mod gate_fixtures;

#[path = "support/edges_fixtures.rs"]
mod edges_fixtures;

#[path = "support/overlap_fixtures.rs"]
mod overlap_fixtures;

#[path = "support/absent_holder_templates.rs"]
mod absent_holder_templates;
#[path = "support/liveness_fixtures.rs"]
mod liveness_fixtures;

#[path = "support/drift_fixtures.rs"]
mod drift_fixtures;

#[path = "support/lifecycle_templates.rs"]
mod lifecycle_templates;

#[path = "support/recorded_history.rs"]
mod recorded_history;

// MAX_PARALLEL_TEMPLATE_BUILDS limits descriptors for fixture locks and child pipes.
const MAX_PARALLEL_TEMPLATE_BUILDS: usize = 4;
// The cold probe builds one template of each ledger kind through the setup wrapper.
const TEMPLATE_SETUP_PROBE_DEADLINE: Duration = Duration::from_secs(120);
const SINGLE_TARGET_SETUP_PROBE: &str = "CARGO_BERTH_SINGLE_TARGET_SETUP_PROBE";

const BERTH_EXECUTABLE: &str = env!("CARGO_BIN_EXE_cargo-berth");
const GIT: GitDriver = GitDriver {
    executable:          BERTH_EXECUTABLE,
    optional_locks:      OptionalLocks::Taken,
    cleared_environment: &[],
};
use crate::fixtures::git_command;

fn main() {
    if env::args().any(|argument| argument == "--probe-stalled-template") {
        let (_sender, receiver) = mpsc::channel();
        require_template_progress(&receiver, &["stalled-fixture"], Duration::from_millis(25));
        return;
    }
    let mut arguments = env::args_os().skip(1);
    if arguments
        .next()
        .is_some_and(|argument| argument == "--probe-failed-template")
    {
        let directory = PathBuf::from(arguments.next().expect("failure probe needs a directory"));
        let template = LedgerTemplate {
            repository: RepositoryTemplate {
                name: "failed-fixture",
                build: |_| {
                    eprintln!("deliberate fixture build failure");
                    std::panic::resume_unwind(Box::new("deliberate fixture build failure"));
                },
                ..edges_templates::RECORDED_PROJECTION.repository
            },
            ..edges_templates::RECORDED_PROJECTION
        };
        prepare_template_builds(&[template], &directory);
        return;
    }
    if env::args().any(|argument| argument == "--list") {
        let directory = env::var_os("CARGO_BERTH_TEMPLATE_CACHE").map_or_else(
            || Path::new(env!("CARGO_TARGET_TMPDIR")).join("cargo-berth-templates"),
            PathBuf::from,
        );
        fs::create_dir_all(&directory).expect("builder directory should exist");
        let link = directory.join("builder");
        let replacement = directory.join(format!("builder-{}", std::process::id()));
        symlink(
            env::current_exe().expect("builder path should resolve"),
            &replacement,
        )
        .expect("replacement builder link should write");
        fs::rename(replacement, link).expect("builder link should replace atomically");
        if let Some(run_id) = env::var_os("NEXTEST_RUN_ID") {
            fs::write(directory.join("builder-run-id"), run_id.as_encoded_bytes())
                .expect("the run that listed this builder should record");
        }
        if !env::args().any(|argument| argument == "--ignored") {
            println!("cold_single_target_setup_builds_every_recorded_template: test");
            println!("failed_template_build_names_the_template: test");
            println!("stalled_template_build_fails_with_a_clear_deadline: test");
        }
        return;
    }
    if matches!(run_selected_setup_test(), SetupTestSelection::Completed) {
        return;
    }
    let directory = template_cache_directory();
    let cold_probe = env::var_os(SINGLE_TARGET_SETUP_PROBE).is_some();
    let builds = if cold_probe {
        let templates = single_target_probe_templates();
        let builds = directory.join("before-run").join(
            templates[0]
                .repository
                .before_run_directory()
                .file_name()
                .expect("template build should have a key"),
        );
        prepare_template_builds(&templates, &builds);
        builds
    } else {
        let builds = prepare_single_target_setup_probe(&directory);
        prepare_template_builds(&templates_for_setup(), &builds);
        builds
    };
    if let Some(environment) = env::var_os("NEXTEST_ENV") {
        let mut environment = OpenOptions::new()
            .append(true)
            .open(environment)
            .expect("nextest environment should open");
        writeln!(
            environment,
            "CARGO_BERTH_PREBUILT_TEMPLATES={}",
            builds.display()
        )
        .expect("template directory should publish");
        if !cold_probe {
            let cache = fixture_cache_root();
            writeln!(environment, "{FIXTURE_CACHE_ROOT_ENV}={}", cache.display())
                .expect("fixture cache root should publish");
        }
    }
}

const fn single_target_probe_templates() -> [LedgerTemplate; 2] {
    [
        hook_repository::GIT_REPOSITORY,
        edges_templates::RECORDED_PROJECTION,
    ]
}

fn templates_for_setup() -> Vec<LedgerTemplate> {
    recorded_populations()
        .into_iter()
        .chain([
            integration_parent_reservations::PARENT_RESERVATION,
            integration_parent_reservations::UNRELATED_RESERVATION,
            proof_subject_templates::EQUIVALENT_TARGET,
            proof_subject_templates::DIFFERENT_TARGET,
            board_templates::ORDERED_HOLDERS,
            board_templates::CHECKPOINTED_PREDECESSOR,
            board_templates::LANDED_PREDECESSOR,
            board_templates::INCORPORATED_PREDECESSOR,
            engine_instruction_templates::OVERLAPPING_HOLDER,
            engine_instruction_templates::AMBIGUOUS_FIRST_TOUCH,
            engine_instruction_templates::REPLAY_SEED,
            engine_instruction_templates::POST_TOOL_USE,
            engine_instruction_templates::STALE_HOLDER,
            ledger_templates::PACKED_CHECKPOINT,
            ledger_templates::PACKED_PREDECESSOR,
            integration_templates::ACTIVE_WITH_FOREIGN_KEPT_RELEASE,
            integration_templates::ACTIVE_WITH_FOREIGN_KEPT_SUFFIX,
            gate_fixtures::THREE_COMMIT_REBASE,
            compaction_fixture::PREPARED_COMPACTION,
            answers_fixtures::HOLDER_LIFECYCLE_START,
            answers_fixtures::RECORDED_ORDERS,
            answers_fixtures::DEFAULT_ANSWERED_HOLDERS,
            answers_fixtures::HOLDERS_ORDERED_BY_ANOTHER_RUN,
            edges_fixtures::ORPHANED_MIDDLE_START,
            SPLIT_LOWER_CHECKPOINT_SWITCHED_CHECKOUT,
            INTERACTIVE_ACTIVE_FIRST_SPLIT,
            SOFT_ACTIVE_FIRST_SPLIT,
            INTERACTIVE_CHECKPOINT_FIRST_SPLIT,
            SOFT_CHECKPOINT_FIRST_SPLIT,
            UPPER_FIRST_SPLIT,
            LOWER_FIRST_SPLIT,
            gate_templates::MAIN_PREDECESSOR_INTEGRATION_SUCCESSOR,
            gate_templates::DEFAULT_ANSWERED_GATE,
            gate_templates::SQUASHED_PREDECESSOR,
            gate_templates::REWRITTEN_PREDECESSOR,
            gate_templates::ENROLLED_BEFORE_EDITS,
            gate_templates::ENROLLED_AFTER_FIRST_EDIT,
            drift_templates::TWO_PHASE_REBASE,
            parallel_templates::NAMED_SEED,
            parallel_templates::NAMED_OVERLAP,
            parallel_templates::NAMED_METADATA,
            MERGED_TRUNK_ONLY,
            MERGED_TRUNK_WITH_OWN_WORK,
            PENDING_INTEGRATION_MERGE,
            PENDING_SIDE_MERGE,
            NEWER_TRUNK,
            MERGED_ACTIVE_HOLDER,
            LATER_UNMERGED_HOLDER,
            SWITCHED_BRANCH_HOLDER,
            CLEAN_MERGED_HOLDER,
        ])
        .chain(STARTING_REPOSITORIES.iter().copied())
        .chain(round_two_histories())
        .chain(SAVED_WORK_HISTORIES)
        .chain(prepared_lock_tests::PREPARED_LOCK_REPOSITORIES)
        .chain(GATE_SLOW_HISTORIES.iter().copied())
        .chain(EDGES_SLOW_HISTORIES.iter().copied())
        .chain(OVERLAP_SLOW_HISTORIES.iter().copied())
        .chain(LIVENESS_SLOW_HISTORIES.iter().copied())
        .chain(DRIFT_HELPER_HISTORIES.iter().copied())
        .collect()
}

enum SetupTestSelection {
    Completed,
    NoSelection,
}

fn run_selected_setup_test() -> SetupTestSelection {
    for argument in env::args() {
        match argument.as_str() {
            "failed_template_build_names_the_template" => {
                assert_failed_template_name();
            },
            "stalled_template_build_fails_with_a_clear_deadline" => {
                assert_stalled_template_deadline();
            },
            "cold_single_target_setup_builds_every_recorded_template" => {
                assert_single_target_setup(&templates_for_setup());
            },
            _ => continue,
        }
        return SetupTestSelection::Completed;
    }
    SetupTestSelection::NoSelection
}

// Setup publishes its directory after all builds finish. Until then, `LedgerTemplate::restore_into`
// copies shared histories from the builder's cache so each history builds once.
const fn cached_history(mut template: LedgerTemplate, build: fn(&Path)) -> LedgerTemplate {
    template.repository.build = build;
    template
}

const SAVED_WORK_HISTORIES: [LedgerTemplate; 13] = [
    cached_history(SAVED_LANE, |root| SAVED_LANE.restore_into(root)),
    cached_history(ACTIVE_LANE, |root| ACTIVE_LANE.restore_into(root)),
    ACTIVE_READER,
    LANDED_ACTIVE,
    HELD_BASH,
    RESET_HOLDER,
    SAVED_FILE,
    cached_history(SAVED_WITH_SPARE, |root| SAVED_WITH_SPARE.restore_into(root)),
    BUSY_SPARE,
    SAVED_FOLDER,
    cached_history(HELD_BEFORE_CHECKPOINT, |root| {
        HELD_BEFORE_CHECKPOINT.restore_into(root);
    }),
    cached_history(SAVED_LANE_WITH_HELD_FILE, |root| {
        SAVED_LANE_WITH_HELD_FILE.restore_into(root);
    }),
    TWO_SAVED_RESERVATIONS,
];

const fn round_two_histories() -> [LedgerTemplate; 88] {
    [
        ENDED_FIRST_COVER,
        ACTIVE_BEFORE_LATER_PHASE,
        integration_templates::ACTIVE_BEFORE_LATER_KEPT_CHECKPOINT,
        integration_templates::ACTIVE_BEFORE_LATER_KEPT_SUFFIX,
        integration_templates::ACTIVE_WITH_PRUNED_KEPT_BRANCH,
        integration_templates::ACTIVE_WITH_SHARED_KEPT_ANCESTOR,
        ACTIVE_WITH_LATER_PHASE_AND_MISSING_TARGET,
        ACTIVE_WITH_SHARED_PHASE_START,
        integration_templates::LONE_PHASE_AFTER_TARGET_MERGES,
        integration_templates::DIRECTOR_AND_PHASE_ON_TARGET,
        integration_templates::DIRECTOR_PLAN_AND_PHASE_CHECKPOINT,
        integration_templates::LONE_UNIT_WITH_PHASE_WORK,
        integration_templates::LONE_UNIT_AFTER_FIRST_RELEASE,
        integration_templates::LONE_UNIT_AFTER_SECOND_RELEASE,
        integration_templates::LONE_UNIT_WITH_ONE_FILE_LANDED,
        integration_templates::LONE_UNIT_WITH_FOREIGN_FILE,
        integration_templates::SECOND_UNIT_LEFT_CLAIM_BRANCH,
        integration_templates::SECOND_UNIT_COMMIT_AFTER_CHECKPOINT,
        integration_templates::SECOND_UNIT_CHECKPOINT_FOR_LANDING,
        integration_templates::SECOND_UNIT_ABANDONED,
        integration_templates::SAVED_ON_CLAIM_BRANCH,
        integration_templates::SAVED_ON_DETACHED_HEAD,
        integration_templates::UNDONE_LINE_BEFORE_CLAIM,
        integration_templates::PHASES_OF_ONE_BASE_MIXED_WORK,
        integration_templates::GROUP_WITH_PRECLAIM_SIDE_MERGE,
        integration_templates::LANE_WITH_INHERITED_MERGE_CONFLICT,
        integration_templates::GROUP_WITH_PHASE_EDIT_RENAMED_BY_TRUNK,
        integration_templates::GROUP_WITH_TRUNK_ONLY_RENAME,
        integration_templates::GROUP_WITH_LANDED_TRUNK_RENAME,
        integration_templates::GROUP_WITH_PRESTART_RENAME,
        integration_templates::GROUP_WITH_CRISS_CROSS_TRUNK_RENAME,
        integration_templates::GROUP_WITH_CRISS_CROSS_PHASE_EDIT_RENAME,
        integration_templates::INSPECTORS_P17_WITH_UNLANDED_FOREIGN_WORK,
        integration_templates::GROUP_WITH_MULTIPLE_UNOWNED_CHECKPOINT_PATHS,
        integration_templates::GROUP_WITH_UNOWNED_AND_FOREIGN_CHECKPOINT_WORK,
        integration_templates::SAME_SESSION_MIXED_WORK,
        integration_templates::FOREIGN_CHECKPOINT_ON_TRUNK_ONLY,
        integration_templates::NEXT_PHASE_AFTER_LANDED_CHECKPOINT,
        integration_templates::DIFFERENT_SESSION_AFTER_LANDED_CHECKPOINT,
        integration_templates::DIFFERENT_TARGET_AFTER_LANDED_CHECKPOINT,
        integration_templates::BOTH_SYNC_PARENTS_ON_TRUNK,
        integration_templates::MIXED_WORK_FROM_DIFFERENT_NESTED_SESSIONS,
        integration_templates::ACTIVE_WITH_INTERLEAVED_OLDER_PHASE,
        integration_templates::ACTIVE_AFTER_OUTSTANDING_PHASE,
        integration_templates::ACTIVE_WITH_DISJOINT_FOREIGN_MERGE,
        integration_templates::ACTIVE_WITH_BACKDATED_FOREIGN_START,
        CHECKPOINT_BEFORE_BACKDATED_CLAIM,
        CHECKPOINT_BEFORE_DISJOINT_PHASE,
        integration_templates::CHECKPOINT_WITH_EDIT_BEFORE_OVERLAP,
        CHECKPOINT_WITH_FOREIGN_MERGE,
        CHECKPOINT_WITH_LATER_WORK,
        TRUNK_CHECKPOINT_WITH_LATER_WORK,
        integration_templates::TWO_OUTSTANDING_IN_ONE_CHECKOUT,
        MERGE_EXTENT_LANES_READY,
        RELEASE_LANE_READY,
        PROJECTION_HISTORY,
        SHARED_ENROLLMENT,
        STACKED_ENROLLMENT,
        RELEASE_ENROLLMENT,
        INCURSION_ANSWERED_LOST_EVIDENCE,
        REWRITTEN_TRUNK_LOST_EVIDENCE,
        DRAINED_SPLIT_SWITCHED_CHECKPOINT,
        MISSING_TARGET_CHECKPOINT,
        ADVANCED_TARGET_CHECKPOINT,
        ONE_HUNK_CHECKPOINT,
        CHECKPOINT_AMENDED_WITH_UNRESERVED_FILE,
        CHECKPOINT_AMENDED_WITH_UNHOLDABLE_FILE,
        CHECKPOINT_ABOVE_LATER_COMMIT,
        ABORTABLE_CHECKPOINT,
        CONFLICTING_TWO_HUNK_CHECKPOINT,
        APPLY_UNINTERRUPTED_CHECKPOINT,
        APPLY_CONFLICTED_CHECKPOINT,
        APPLY_SIDE_BRANCH_CHECKPOINT,
        ACCEPTED_FILE_COMMIT_SKIPPED,
        ACCEPTED_FILE_RESOLVED_AFTER_SKIP,
        ACCEPTED_FILE_CHANGED_AFTER_CHECKPOINT,
        UNRESERVED_REBASE_PREFIX,
        ACTIVE_BEFORE_OTHER_REBASE,
        CHECKPOINT_BEFORE_OTHER_REBASE,
        cached_history(PENDING_REWRITE_WITH_OTHER_ACTIVE, |root| {
            PENDING_REWRITE_WITH_OTHER_ACTIVE.restore_into(root);
        }),
        cached_history(PENDING_REWRITE_WITH_OTHER_OUTSTANDING, |root| {
            PENDING_REWRITE_WITH_OTHER_OUTSTANDING.restore_into(root);
        }),
        REFUSED_REF_WITH_OTHER_ACTIVE,
        REFUSED_REF_WITH_OTHER_OUTSTANDING,
        UNHOLDABLE_REWRITE_BESIDE_OTHER_CHECKPOINT,
        TWO_CHECKPOINTS_WITH_PENDING_AMENDS,
        RECONCILED_INTERACTIVE_CHECKPOINT_SPLIT,
        RECONCILED_SOFT_ACTIVE_SPLIT,
        RECONCILED_SOFT_CHECKPOINT_SPLIT,
    ]
}

const fn recorded_populations() -> [LedgerTemplate; 37] {
    [
        edges_templates::RECORDED_PROJECTION,
        edges_templates::MERGE_EXTENT_MAIN,
        edges_templates::MERGE_EXTENT_PAIR,
        edges_templates::INITIAL_INTEGRATION_PAIR,
        edges_templates::EQUIVALENT_SUCCESSOR,
        edges_templates::DIFFERENT_SUCCESSOR,
        edges_templates::ONE_PREDECESSOR,
        edges_templates::TWO_PREDECESSORS,
        successor_templates::ONE_SUCCESSOR,
        successor_templates::TWO_SUCCESSORS,
        successor_templates::FOUR_SUCCESSORS,
        edges_templates::HISTORICAL_PROOF,
        edges_templates::COVER_LANDING,
        edges_templates::CROSS_TARGET_PAIR,
        edges_templates::CROSS_TARGET_AFTER_PAIR,
        edges_templates::LEGACY_NEGATIVE_UNRELATED_GAP,
        edges_templates::LEGACY_NEGATIVE_PROTECTED_GAP,
        edges_templates::LEFT_RIGHT_TREES,
        covered_branch_template::COVERED_BRANCH_HOOK,
        ordered_target_pair_template::SEPARATE_TARGET_PAIR,
        ordered_target_pair_template::MERGED_TARGET_PAIR,
        PENDING_ORDERED_REWRITE,
        TWO_PENDING_ORDERED_REWRITES,
        gate_templates::ENROLLED_PAIR,
        gate_templates::UNENROLLED_PAIR,
        gate_templates::REVALIDATED_CROSS_TARGET_LANDING,
        TWO_REBASE_HISTORY,
        SPLIT_ACTIVE_PHASE,
        SPLIT_OUTSTANDING_PHASE,
        CONTINUED_SPLIT_RETENTION,
        CONTINUED_SPLIT_SIBLING,
        CONTINUED_SPLIT_SWITCHED,
        DRAINED_SPLIT_RETENTION_CHECKPOINT,
        DRAINED_SPLIT_SIBLING_CHECKPOINT,
        STACKED_UPPER_CHECKPOINT,
        SPLIT_LOWER_CHECKPOINT_ACTIVE_RETENTION,
        SPLIT_LOWER_CHECKPOINT_UPDATED_SIBLING,
    ]
}

/// Bound stalled setup rather than leave nextest waiting on a stuck fixture child.
fn require_template_progress(
    progress: &mpsc::Receiver<Result<&str, &str>>,
    names: &[&str],
    deadline: Duration,
) {
    let mut unfinished = names.to_vec();
    while !unfinished.is_empty() {
        match progress.recv_timeout(deadline) {
            Ok(Ok(name)) => {
                unfinished.retain(|pending| *pending != name);
                eprintln!("cargo-berth template complete: {name}");
            },
            Ok(Err(name)) => eprintln!("cargo-berth template failed: {name}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                eprintln!(
                    "cargo-berth template SETUP failed: no template completed within {deadline:?}; unfinished templates: {}",
                    unfinished.join(", ")
                );
                std::process::exit(1);
            },
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                eprintln!(
                    "cargo-berth template SETUP failed: workers stopped; unfinished templates: {}",
                    unfinished.join(", ")
                );
                std::process::exit(1);
            },
        }
    }
}

fn assert_failed_template_name() {
    let directory = fixture_tempdir("failed-template-probe-");
    let output = Command::new(env::current_exe().expect("builder should resolve"))
        .arg("--probe-failed-template")
        .arg(directory.path())
        .output()
        .expect("failed setup probe should run");
    assert_eq!(output.status.code(), Some(1));
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(diagnostic.contains("deliberate fixture build failure"));
    assert!(diagnostic.contains("template failed: failed-fixture"));
    assert!(diagnostic.contains("workers stopped; unfinished templates: failed-fixture"));
    assert!(!diagnostic.contains("no template completed within"));
}

fn assert_stalled_template_deadline() {
    let output = Command::new(env::current_exe().expect("builder should resolve"))
        .arg("--probe-stalled-template")
        .output()
        .expect("stalled setup probe should run");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("template SETUP failed: no template completed within 25ms; unfinished templates: stalled-fixture")
    );
}

fn template_cache_directory() -> PathBuf {
    env::var_os("CARGO_BERTH_TEMPLATE_CACHE").map_or_else(fixture_cache_root, PathBuf::from)
}

/// Start the suite's template cache through the wrapper with an explicit builder.
/// Normal setup uses this cache for the remaining templates.
fn prepare_single_target_setup_probe(directory: &Path) -> PathBuf {
    let probe = directory.join("single-target-setup");
    if probe.exists() {
        fs::remove_dir_all(&probe).expect("previous setup probe should remove");
    }
    fs::create_dir(&probe).expect("empty setup probe should exist");
    assert!(
        fs::read_dir(&probe)
            .expect("empty setup probe should read")
            .next()
            .is_none()
    );
    let environment = directory.join("single-target-environment");
    fs::write(&environment, "").expect("probe environment should start empty");
    let mut command = Command::new("bash");
    command
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/setup-recorded-templates.sh"))
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env("CARGO_BERTH_TEMPLATE_CACHE", &probe)
        .env(
            "CARGO_BERTH_TEMPLATE_BUILDER",
            env::current_exe().expect("running builder should resolve"),
        )
        .env(SINGLE_TARGET_SETUP_PROBE, "1")
        .env("NEXTEST_ENV", &environment);
    let started = Instant::now();
    let output = fixture_output_with_deadline(&mut command, TEMPLATE_SETUP_PROBE_DEADLINE)
        .expect("cold single-target setup should run");
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "cold single-target setup failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .any(|line| line == "cargo-berth template builder source: explicit builder"),
        "cold setup should reuse the running builder: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    eprintln!("cargo-berth cold template probe completed in {elapsed:.3?}");
    let publication = fs::read_to_string(environment).expect("probe publication should read");
    let builds = publication
        .trim()
        .strip_prefix("CARGO_BERTH_PREBUILT_TEMPLATES=")
        .expect("cold single-target setup should publish its builds");
    let builds_path = Path::new(builds);
    assert!(builds_path.starts_with(&probe));
    assert_template_artifacts(builds_path, &single_target_probe_templates());
    fs::write(directory.join("single-target-builds"), builds)
        .expect("actual cold setup artifacts should be recorded");
    builds_path.to_owned()
}

fn assert_single_target_setup(templates: &[LedgerTemplate]) {
    let directory = template_cache_directory();
    let probe = directory.join("single-target-setup");
    assert!(
        !probe.join("builder-run-id").exists(),
        "the regression must take the path without a listed builder"
    );
    let publication = fs::read_to_string(directory.join("single-target-builds"))
        .expect("cold setup should have published its actual builds");
    let builds = Path::new(publication.trim());
    assert!(builds.starts_with(&probe));
    assert_template_artifacts(builds, templates);
}

fn assert_template_artifacts(builds: &Path, templates: &[LedgerTemplate]) {
    for template in templates {
        let root = builds.join(template.repository.name);
        assert!(
            root.with_extension("complete").is_file(),
            "single-target setup did not complete {}",
            template.repository.name
        );
        assert!(
            root.join(".git/HEAD").is_file(),
            "single-target setup did not build repository {}",
            template.repository.name
        );
        let journal = root.join(".git/cargo-berth/journal.ndjson");
        match template.ledger {
            LedgerFixture::Recorded => assert!(
                journal.is_file(),
                "single-target setup did not build recorded ledger {}",
                template.repository.name
            ),
            LedgerFixture::Empty => {
                let records = match fs::read(&journal) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                    records => records.expect("single-target setup journal should be readable"),
                };
                assert!(
                    records.is_empty(),
                    "single-target setup added journal records to empty fixture {}",
                    template.repository.name
                );
            },
        }
    }
}

const GATE_SLOW_HISTORIES: &[LedgerTemplate] = &[
    gate_fixtures::HISTORY_LOWER_BEFORE_UPDATE_REFS,
    gate_fixtures::HISTORY_PREPARED_SUBJECT_PASS_1,
    gate_fixtures::HISTORY_PREPARED_SUBJECT_PASS_2,
    gate_fixtures::HISTORY_PREPARED_SUBJECT_PASS_3,
    gate_fixtures::HISTORY_PREPARED_SUBJECT_PASS_5,
    gate_fixtures::ORDERED_SUCCESSOR_RETRY,
    gate_fixtures::DEFAULT_ANSWERED_SUCCESSOR_RETRY,
    gate_fixtures::HISTORY_LOCK_DEADLINE,
    gate_fixtures::HISTORY_POST_COMMIT_CELL,
    gate_fixtures::HISTORY_DEFERRED_ENDPOINT_REQUESTER,
    gate_fixtures::HISTORY_DEFERRED_ENDPOINT_FORCE,
    gate_fixtures::HISTORY_DEFERRED_ENDPOINT_REPLAY,

    gate_fixtures::HISTORY_SETTLED_PREDECESSOR_GATE,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P33C0,
    gate_fixtures::BEFORE_OBSERVE_ENFORCE_AND_ONE_USE_FORCE_APPLY_TO_BOTH_DEFERRED_ENDPOINTS,
    gate_fixtures::BEFORE_ACTIVE_LOWER_RESERVATION_KEEPS_BOTH_SPLIT_COMMITS_AFTER_UPDATE_REFS,
    gate_fixtures::BEFORE_PREPARED_GATE_SETTLES_ACTUAL_TRUNK_EVIDENCE_BUT_NEVER_A_PROPOSED_WITNESS,
    gate_fixtures::BEFORE_LISTED_TARGET_IN_REPOSITORY_PATH_WITH_BACKSLASH_IS_GATED,
    gate_fixtures::BEFORE_TARGET_GATE_HOLDS_NEITHER_LANE_AFTER_A_DEFAULT_ANSWERED_OVERLAP,
    gate_fixtures::BEFORE_RENAMED_TRUNK_REFUSAL_NAMES_ITS_BRANCH,
    gate_fixtures::BEFORE_UNINTERRUPTED_APPLY_REBASE_REANCHORS_ACTIVE_RESERVATION_ABOVE_UNRELATED_TRUNK_WORK,
    gate_fixtures::BEFORE_FORCED_CHECKPOINT_CONSUMES_ITS_PERMIT_BEFORE_ORDINARY_RECONCILIATION_SETTLES_IT,
    gate_fixtures::BEFORE_PERMIT_CONSUMPTION_WAITS_FOR_COMMITTED_AND_ABORTED_DOES_NOT_SPEND_IT,
    gate_fixtures::RECEIVED_CHECKPOINT,
    gate_fixtures::EMPTY_CHECKPOINT,
    gate_fixtures::BEFORE_PREPARED_GATE_SCOPED_COMPARISON,
    gate_fixtures::HISTORY_POST_COMMIT_RESERVATION_CARDINALITY_TRACE_1,
    gate_fixtures::HISTORY_POST_COMMIT_RESERVATION_CARDINALITY_TRACE_3,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P1C1,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P1C2,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P2C1,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P2C2,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C0,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C1,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C2,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C14,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P0C100,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P1C0,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P2C0,
    gate_fixtures::HISTORY_POST_COMMIT_PATH_COMMIT_CARDINALITY_TRACE_P4C0,
    gate_fixtures::HISTORY_TRACE_RETENTION_REF_RECONCILIATION_REPAIR_1,
    gate_fixtures::HISTORY_TRACE_RETENTION_REF_RECONCILIATION_REPAIR_3,
    gate_fixtures::HISTORY_TRACE_RETENTION_REF_RECONCILIATION_DELETE_1,
    gate_fixtures::HISTORY_TRACE_RETENTION_REF_RECONCILIATION_DELETE_3,
    gate_fixtures::HISTORY_PREPARED_TRUNK_UPDATE_HOOK_PHASES_READY,
    gate_fixtures::HISTORY_COMMITTED_FEATURE_REBASE_HOOK_PHASES_READY,
    gate_fixtures::HISTORY_INTEGRATE_MOVES_THE_PRESENT_TARGET_AND_MISSING_TARGET_FALLS_BACK_TO_MAIN_PRESENT,
    gate_fixtures::HISTORY_INTEGRATE_MOVES_THE_PRESENT_TARGET_AND_MISSING_TARGET_FALLS_BACK_TO_MAIN_MISSING,
    gate_fixtures::HISTORY_ASSERT_REFERENCE_TRANSACTION_REJECTS_STALE_MARKER_PREPARED,
    gate_fixtures::HISTORY_ASSERT_REFERENCE_TRANSACTION_REJECTS_STALE_SESSION_MAPPING_PREPARED,
    gate_fixtures::HISTORY_ASSERT_REFERENCE_TRANSACTION_REJECTS_SESSION_WORKTREE_MISMATCH_PREPARED,
    gate_fixtures::HISTORY_FORCED_INTEGRATION_PHASES,
    gate_fixtures::RECOVERY_BRANCH_HISTORIES[0].1,
    gate_fixtures::RECOVERY_BRANCH_HISTORIES[1].1,
    gate_fixtures::RECOVERY_BRANCH_HISTORIES[2].1,
    gate_fixtures::HISTORY_LISTED_TARGET,
];

const LIVENESS_SLOW_HISTORIES: &[LedgerTemplate] = &[
    liveness_fixtures::ROUND_THREE_RETIRE_ORPHAN_REPLACES_LOST_INTEGRATION_EVIDENCE_AND_SURVIVES_REPLAY,
    liveness_fixtures::ROUND_THREE_RELEASE_USES_TRUNK_AFTER_THE_RESERVATION_TARGET_DISAPPEARS,
    liveness_fixtures::ROUND_THREE_RETARGET_REFUSES_RELEASED_RESERVATION,
    liveness_fixtures::ROUND_THREE_PRUNABLE_AND_PRUNED_WORKTREES_KEEP_BLOCKING_AND_PRUNED_WORK_REPORTS_RECOVERY,

    liveness_fixtures::HISTORY_MISSING_TARGET_RECOVERY,
    liveness_fixtures::HISTORY_MANUAL_ORPHAN_RECOVERY_ACCEPTS_THE_RESERVATION_TARGET,
    liveness_fixtures::HISTORY_REWRITTEN_INTEGRATION_REPLACEMENT_ACCEPTS_EQUIVALENT_CONTENT,
    liveness_fixtures::HISTORY_REWRITTEN_INTEGRATION_REPLACEMENT_ACCEPTS_MERGED_ANCESTRY,
    liveness_fixtures::BEFORE_ABANDON_AND_RETIRE_DISPOSITIONS_REMAIN_DISTINCT_AFTER_REPLAY,
    liveness_fixtures::BEFORE_RELEASED_INTEGRATION_TARGET_WITNESS_CAN_BE_REPLACED,
    liveness_fixtures::BEFORE_ORPHAN_ALERT_AND_MANUAL_RECOVERY_USE_THE_RESERVATION_TARGET,
    liveness_fixtures::BEFORE_REWRITTEN_INTEGRATION_REPLACEMENT_VALIDATES_EVIDENCE,
    liveness_fixtures::BEFORE_RELEASE_RECOGNIZES_A_CHECKPOINT_ON_THE_RESERVATION_TARGET,
    liveness_fixtures::BEFORE_UNRESOLVED_TRUNK_ALERT_SURVIVES_AND_DEFERS_INTEGRATED_AS_RECOVERY,
    liveness_fixtures::HISTORY_DIRECT_RELEASE_WAITS_FOR_A_COVER_AT_A_PRESENT_INTEGRATION_TARGET_CHECKPOINT,
    liveness_fixtures::HISTORY_ASSERT_MARKER_CLAIM_REVALIDATION_PREPARED,
    liveness_fixtures::HISTORY_ASSERT_STALE_MARKER_CHECK_AND_NEW_CLAIM_PREPARED,
    liveness_fixtures::HISTORY_ASSERT_CHECK_SESSION_REJECTIONS_PREPARED,
];

const EDGES_SLOW_HISTORIES: &[LedgerTemplate] = &[
    edges_fixtures::MANY_ORDERED_HOLDERS,
    edges_fixtures::HISTORY_SAME_TARGET_EDGE_REFUSES_INTEGRATION_BEFORE_THE_PREDECESSOR,
    edges_fixtures::HISTORY_SAME_TARGET_EDGE_REQUIRES_INCORPORATION_AFTER_THE_PREDECESSOR_LANDS,
    edges_fixtures::HISTORY_SAME_TARGET_EDGE_SETTLES_AFTER_SUCCESSOR_INCORPORATION,
    edges_fixtures::HISTORY_READINESS_NOT_INTEGRATED,
    edges_fixtures::HISTORY_READINESS_INCORPORATED,
    edges_fixtures::HISTORY_READINESS_MISSING_OBJECT,
    edges_fixtures::BEFORE_RELEASED_PREDECESSOR_REF_RETIRES_ONLY_AFTER_EVERY_SUCCESSOR_IS_TERMINAL,
    edges_fixtures::BEFORE_SUCCESSOR_HEAD_AND_CURRENT_TRUNK_BOTH_CONTROL_READINESS,
    edges_fixtures::BEFORE_SAME_TARGET_EDGE_WAITS_FOR_PREDECESSOR_TO_REACH_INTEGRATION,
    edges_fixtures::BEFORE_SEQUENCE_REJECTS_EACH_INVALID_IDENTITY_AND_CARRIES_ALERTS,
    edges_fixtures::HISTORY_CHECKPOINT_PAIR,
    edges_fixtures::RELEASED_PREDECESSOR,
    {
        // Both histories use the same partial merge in the setup cache.
        let mut partial = PARTLY_LANDED_PREDECESSOR;
        partial.repository.build = |root| PARTLY_LANDED_PREDECESSOR.restore_into(root);
        partial
    },
    FULLY_LANDED_PREDECESSOR,
];

const OVERLAP_SLOW_HISTORIES: &[LedgerTemplate] = &[
    overlap_fixtures::HISTORY_SIBLING_LANDED_COVER,
    overlap_fixtures::BEFORE_CHECK_USES_THE_CURRENT_RUNS_TARGET_WHEN_AN_OLDER_RUN_IS_STILL_OUTSTANDING,
    overlap_fixtures::BEFORE_A_FIRST_TOUCH_HOLDER_BLOCK_NAMES_THE_VERBS_THAT_CLEAR_IT,
];

/// The repositories tests start with: each binary's shared start, then single-test setups.
///
/// The setup script builds them before tests start, so no test waits for them.
const STARTING_REPOSITORIES: &[LedgerTemplate] = &[
    answers_fixtures::INITIALIZED_REPOSITORY.before_run(),
    proof_subject_templates::INITIALIZED_REPOSITORY.before_run(),
    edges_fixtures::INITIALIZED_REPOSITORY.before_run(),
    edges_fixtures::CONFIGURED_REPOSITORY.before_run(),
    gate_fixtures::INITIALIZED_REPOSITORY.before_run(),
    liveness_fixtures::INITIALIZED_REPOSITORY.before_run(),
    overlap_fixtures::INITIALIZED_REPOSITORY.before_run(),
    hook_repository::GIT_REPOSITORY,
    hook_repository::INITIALIZED_REPOSITORY,
    hook_repository::CONFIGURED_REPOSITORY,
    hook_repository::UNBORN_REPOSITORY,
    hook_repository::HELD_EDIT_REPOSITORY,
    hook_repository::BUSY_EDIT_REPOSITORY,
    hook_evidence_templates::PENDING_SIBLING,
    hook_evidence_templates::INCURSION_BESIDE_STOP_TEXT_FILES,
    hook_evidence_templates::TRANSFERRED_PLAN_HOLD,
    ledger_templates::SCRATCH_REPOSITORY,
    drift_fixtures::INITIALIZED_REPOSITORY,
    parallel_templates::INITIALIZED_BEFORE_RUN,
    presentation_templates::INITIALIZED,
    parallel_templates::SIBLING_PHASES,
    parallel_templates::SIBLING_PHASES_AFTER_DRIFT,
    presentation_templates::INTEGRATION_PHASE,
    lifecycle_templates::INITIALIZED_REPOSITORY,
    lifecycle_templates::COMMITTED_POLICY_REPOSITORY,
    lifecycle_templates::INITIALIZED_REFTABLE_REPOSITORY,
    checkpoint_group_templates::SIBLING_COMMIT_BELOW_CLAIM,
    checkpoint_group_templates::ACTIVE_SIBLING_COMMIT_BELOW_CLAIM,
    checkpoint_group_templates::UNHELD_COMMIT_BELOW_CLAIM,
    checkpoint_group_templates::PARTLY_HELD_COMMIT_BELOW_CLAIM,
    checkpoint_group_templates::REBASED_CLAIMS_WITH_ONE_START,
    checkpoint_group_templates::REBASED_CLAIMS_WITH_ADDED_FILE,
    checkpoint_group_templates::CLAIMS_REBASED_TWICE,
    checkpoint_group_templates::REBASED_CLAIM_ABOVE_EARLIER_COMMIT,
];

const DRIFT_HELPER_HISTORIES: &[LedgerTemplate] = &[
    drift_fixtures::COMMITTED_INCURSION,
    drift_fixtures::HISTORY_RELEASED_SIBLING,
    drift_fixtures::PHASE_BEFORE_REBASE,
    drift_fixtures::INTEGRATED_MERGE,
    drift_fixtures::DRIFT_ADDED_FILE_BESIDE_ANOTHER_WORKTREE,
    drift_fixtures::HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_CHECKPOINT,
    drift_fixtures::HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_ENGINE,
    drift_fixtures::HISTORY_WIDENING_OVER_AN_OVERLAPPED_HOLDER_FOREIGN,
];

fn prepare_template_builds(templates: &[LedgerTemplate], builds: &Path) {
    let failed = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (completed, progress) = mpsc::channel();
        for worker in 0..MAX_PARALLEL_TEMPLATE_BUILDS {
            let completed = completed.clone();
            let failed = &failed;
            scope.spawn(move || {
                for template in templates
                    .iter()
                    .skip(worker)
                    .step_by(MAX_PARALLEL_TEMPLATE_BUILDS)
                {
                    if failed.load(Ordering::Relaxed) {
                        break;
                    }
                    let name = template.repository.name;
                    if std::panic::catch_unwind(|| template.prepare_before_run(builds)).is_err() {
                        failed.store(true, Ordering::Relaxed);
                        completed
                            .send(Err(name))
                            .expect("setup failure should publish");
                        break;
                    }
                    completed
                        .send(Ok(name))
                        .expect("setup progress should publish");
                }
            });
        }
        drop(completed);
        // Cold SETUP took 39.527 s under tracing. Allow over three times that
        // for one completion, so machine load does not look like a stalled child.
        let names: Vec<_> = templates
            .iter()
            .map(|template| template.repository.name)
            .collect();
        require_template_progress(&progress, &names, Duration::from_secs(120));
    });
}
