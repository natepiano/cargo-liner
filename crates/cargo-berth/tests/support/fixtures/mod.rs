//! Fixtures for the integration tests.

mod berth_command;
#[path = "../../../src/ledger/birth_mark.rs"]
mod birth_mark;
mod checkout_files;
#[path = "../../../src/ledger/checkout_names.rs"]
mod checkout_names;
mod constants;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod directory_snapshot;
mod exit_code;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod fixture_cache;
mod fixture_command;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod fixture_directory;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod git_driver;
mod git_trace;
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
mod repository_seed;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod repository_template;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod scratch_repository;

pub use berth_command::berth_command;
pub(crate) use checkout_files::for_admin as checkout_files;
pub(crate) use checkout_files::main_identity_path;
pub(crate) use checkout_files::read_entry_id;
pub(crate) use checkout_names::COORDINATION_RUN_MARKER_FILE_NAME as RUN_MARKER_FILE_NAME;
pub(crate) use checkout_names::IDENTITY;
pub use constants::CLAUDE_CODE_SESSION_ENVIRONMENT;
pub use constants::SESSION_ENVIRONMENT;
pub use directory_snapshot::DirectorySnapshot;
pub use exit_code::assert_success;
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
pub use git_trace::capture_git_events;
pub use git_trace::capture_git_trace;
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
pub use integration_constants::SLOW_CALL_LIMIT_ENVIRONMENT;
pub use integration_constants::UNKNOWN_RESERVATION_ID;
pub use integration_constants::USAGE_ERROR_EXIT_CODE;
pub use integration_driver::remove_loose_object;
pub use integration_repository::CrossTargetOrdering;
pub use integration_repository::CrossTargetPair;
pub use integration_repository::IntegrationRepository;
pub use integration_repository::assert_integrated;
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
pub use recorded_history::relocate_tree;
pub use recorded_history::save_recorded_history;
pub use repository_seed::copy_git_repository_seed;
pub use repository_template::LedgerFixture;
pub use repository_template::LedgerTemplate;
pub use repository_template::RepositoryTemplate;
pub use repository_template::TemplateBuildTiming;
pub use scratch_repository::build_scratch_repository;
