//! Fixtures for the integration tests.

mod hook_command;
mod hook_history;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod integration_command;
mod integration_constants;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod integration_driver;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod integration_repository;
mod journal_records;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod recorded_history;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod repository_template;
mod shared;

pub use hook_command::AmbientHarnessSession;
pub use hook_command::spawn_hook_verb;
pub use hook_command::spawn_hook_verb_with_ceiling;
pub use hook_history::ObservedIncursion;
pub use hook_history::ReleasedWorkEvidence;
pub use integration_command::use_git_read_subprocess;
pub use integration_constants::BLOCKED_BY_ORDERING_EXIT_CODE;
pub use integration_constants::CONFIGURATION_PATH;
pub use integration_constants::FIRST_RUN;
pub use integration_constants::MAIN_COORDINATION_RUN_ID;
pub use integration_constants::PENDING_PREFIX;
pub use integration_constants::RESERVATION_OPEN_EXIT_CODE;
pub use integration_constants::RESERVATION_UNJUDGED_EXIT_CODE;
pub use integration_constants::SECOND_RUN;
pub use integration_constants::UNKNOWN_RESERVATION_ID;
pub use integration_constants::USAGE_ERROR_EXIT_CODE;
pub use integration_driver::remove_loose_object;
pub use integration_repository::CrossTargetOrdering;
pub use integration_repository::CrossTargetPair;
pub use integration_repository::IntegrationRepository;
pub use integration_repository::assert_reservation_open;
pub use integration_repository::board_reservation_ids;
pub use integration_repository::claim_id;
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
pub use journal_records::is_merge_extent_observation;
pub use journal_records::observes_merge_extent_of;
pub use recorded_history::copy_recorded_repository;
pub use recorded_history::relocate_tree;
pub use recorded_history::save_recorded_history;
pub use repository_template::LedgerFixture;
pub use repository_template::LedgerTemplate;
pub use repository_template::RepositoryTemplate;
pub use repository_template::TemplateBuildTiming;
pub use shared::DirectorySnapshot;
pub use shared::FixtureCommand;
pub use shared::GitDriver;
pub use shared::OptionalLocks;
pub use shared::assert_success;
pub use shared::berth_command;
pub use shared::build_scratch_repository;
pub use shared::capture_git_trace;
pub use shared::constants::CLAUDE_CODE_SESSION_ENVIRONMENT;
pub use shared::constants::SESSION_ENVIRONMENT;
pub use shared::copy_git_repository_seed;
pub use shared::fixture_cache::FIXTURE_CACHE_ROOT_ENV;
pub use shared::fixture_cache_root;
pub use shared::fixture_git_command;
pub use shared::fixture_tempdir;
pub use shared::git_driver::EXECUTABLE_ENVIRONMENT;
pub(crate) use shared::git_driver::fixture_git_command_with_program;
pub use shared::git_driver::git_command;
