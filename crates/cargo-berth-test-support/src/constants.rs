//! Constants shared by more than one fixture module.

use std::time::Duration;

include!("../../cargo-berth/src/git/constants/child.rs");

// coordination runs
/// The first coordination run used by integration fixtures.
pub const FIRST_RUN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b";
/// The main coordination run used by ledger identity fixtures.
pub const MAIN_COORDINATION_RUN_ID: &str = "01a03f63-03e7-7fb2-ae63-5b297177f59f";
/// The second coordination run used by integration fixtures.
pub const SECOND_RUN: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c";

// environment variables
/// The variable Claude Code sets to its session id in every command a session runs.
///
/// `cargo-berth` reads it as the harness session when `CARGO_BERTH_SESSION_ID` is
/// unset. A test suite started from a Claude Code session inherits it, so every
/// process a test starts clears it; a test that needs it sets it on its own command.
pub const CLAUDE_CODE_SESSION_ENVIRONMENT: &str = "CLAUDE_CODE_SESSION_ID";
/// The path where Git writes structured trace events.
pub(crate) const GIT_TRACE2_EVENT_ENVIRONMENT: &str = "GIT_TRACE2_EVENT";
/// The variable that gives `cargo-berth` its harness session.
pub const SESSION_ENVIRONMENT: &str = "CARGO_BERTH_SESSION_ID";

// exit codes
/// The code of `BerthExit::BlockedByOrdering`.
pub const BLOCKED_BY_ORDERING_EXIT_CODE: i32 = 2;
/// The code of `BerthExit::ReservationOpen`, which `release` returns when its reservation stays
/// open.
pub const RESERVATION_OPEN_EXIT_CODE: i32 = 8;
/// The code of `BerthExit::ReservationUnjudged`, which `release` returns when it cannot judge the
/// open reservation.
pub const RESERVATION_UNJUDGED_EXIT_CODE: i32 = 9;
/// The code of `BerthExit::UsageError`.
pub const USAGE_ERROR_EXIT_CODE: i32 = 5;

// git arguments
/// Prevent Git from taking optional locks during a fixture read.
pub(crate) const GIT_NO_OPTIONAL_LOCKS_ARG: &str = "--no-optional-locks";

// repository paths
/// The `cargo-berth` configuration file, relative to the root of a checkout.
pub const CONFIGURATION_PATH: &str = ".claude/config/berth.toml";
/// The journal, relative to the repository root.
pub(crate) const JOURNAL_PATH: &str = ".git/cargo-berth/journal.ndjson";
/// The start of the name of each pending marker in the common Git directory.
pub const PENDING_PREFIX: &str = "cargo-berth-pending-bypass-";

// reservations
/// A valid reservation ID that no fixture journal records.
pub const UNKNOWN_RESERVATION_ID: &str = "01991f4d-77d8-7f5f-9a1f-000000000001";
