#![allow(
    clippy::expect_used,
    reason = "tests should stop immediately when git or a fixture is wrong"
)]

//! Fixtures for the unit tests and integration tests of cargo-berth.

mod berth_command;
mod constants;
mod directory_snapshot;
mod fixture_cache;
mod fixture_command;
mod fixture_directory;
mod git_driver;
mod git_trace;
mod hook_command;
mod hook_history;
mod integration_repository;
mod journal_records;
mod recorded_history;
mod repository_template;
mod scratch_repository;

pub use berth_command::berth_command;
pub use berth_command::use_git_read_subprocess;
pub use constants::BLOCKED_BY_ORDERING_EXIT_CODE;
pub use constants::CLAUDE_CODE_SESSION_ENVIRONMENT;
pub use constants::CONFIGURATION_PATH;
pub use constants::FIRST_RUN;
pub use constants::MAIN_COORDINATION_RUN_ID;
pub use constants::PENDING_PREFIX;
pub use constants::RESERVATION_OPEN_EXIT_CODE;
pub use constants::RESERVATION_UNJUDGED_EXIT_CODE;
pub use constants::SECOND_RUN;
pub use constants::SESSION_ENVIRONMENT;
pub use constants::UNKNOWN_RESERVATION_ID;
pub use constants::USAGE_ERROR_EXIT_CODE;
pub use directory_snapshot::DirectorySnapshot;
pub use fixture_cache::FIXTURE_CACHE_ROOT_ENV;
pub use fixture_cache::fixture_cache_root;
pub use fixture_command::FixtureCommand;
pub use fixture_directory::fixture_tempdir;
pub use git_driver::EXECUTABLE_ENVIRONMENT;
pub use git_driver::GitDriver;
pub use git_driver::OptionalLocks;
pub use git_driver::fixture_git_command;
pub(crate) use git_driver::fixture_git_command_with_program;
pub use git_driver::git_command;
pub use git_driver::remove_loose_object;
pub use git_trace::GitTraceError;
pub use git_trace::capture_git_trace;
pub use hook_command::AmbientHarnessSession;
pub use hook_command::spawn_hook_verb;
pub use hook_command::spawn_hook_verb_with_ceiling;
pub use hook_history::ObservedIncursion;
pub use hook_history::ReleasedWorkEvidence;
pub use integration_repository::CrossTargetOrdering;
pub use integration_repository::CrossTargetPair;
pub use integration_repository::IntegrationRepository;
pub use integration_repository::assert_reservation_open;
pub use integration_repository::assert_success;
pub use integration_repository::board_reservation_entries;
pub use integration_repository::board_reservation_ids;
pub use integration_repository::claim_id;
pub use integration_repository::copy_git_repository_seed;
pub use integration_repository::deferring_run_path;
pub use integration_repository::deferring_run_scope;
pub use integration_repository::journal_events;
pub use integration_repository::json;
pub use integration_repository::last_journal_event;
pub use integration_repository::lock_reference;
pub use integration_repository::pending_markers;
pub use integration_repository::read_journal;
pub use integration_repository::read_journal_file;
pub use integration_repository::reservation_row;
pub use integration_repository::worktree_identity_and_marker_run;
pub use integration_repository::write_file;
pub use journal_records::HOLDER_MERGE_EXTENT_OBSERVED;
pub use journal_records::MERGE_EXTENT_OBSERVED;
pub use journal_records::is_merge_extent_observation;
pub use journal_records::observes_merge_extent_of;
pub use recorded_history::copy_recorded_repository;
pub use recorded_history::relocate_tree;
pub use recorded_history::save_recorded_history;
pub use recorded_history::write_recorded_state;
pub use repository_template::LedgerFixture;
pub use repository_template::LedgerTemplate;
pub use repository_template::RepositoryTemplate;
pub use repository_template::TemplateBuildTiming;
pub use scratch_repository::build_scratch_repository;

pub use super::git::fixture_commands::ChildDeadlineExt;
pub use super::git::fixture_commands::CommandDeadlineExt;
pub use super::git::fixture_commands::command_output;
pub use super::git::fixture_commands::fixture_output_with_deadline;
pub use super::git::fixture_commands::spawn_observation::SpawnContention;
pub use super::git::fixture_commands::spawn_observation::observe_spawn_contention;
pub use super::git::fixture_commands::test_process_group::TestProcessGroup;
pub use super::git::fixture_commands::with_spawn_lock;
