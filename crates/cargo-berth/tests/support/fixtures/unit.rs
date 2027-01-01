//! Fixtures for unit tests.

mod berth_command;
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
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod repository_seed;
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod scratch_repository;

pub use berth_command::berth_command;
pub use directory_snapshot::DirectorySnapshot;
pub use exit_code::assert_success;
pub use fixture_command::FixtureCommand;
pub use fixture_directory::fixture_tempdir;
pub use git_driver::GitDriver;
pub use git_driver::OptionalLocks;
pub use git_driver::fixture_git_command;
pub use git_trace::capture_git_trace;
pub use repository_seed::copy_git_repository_seed;
pub use scratch_repository::build_scratch_repository;

use crate::ledger::Registration;
use crate::ledger::checkout_names;
