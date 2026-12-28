//! Constants shared by more than one fixture module.

// environment variables
/// The variable Claude Code sets to its session id in every command a session runs.
///
/// `cargo-berth` reads it as the harness session when `CARGO_BERTH_SESSION_ID` is
/// unset. A test suite started from a Claude Code session inherits it, so every
/// process a test starts clears it; a test that needs it sets it on its own command.
pub const CLAUDE_CODE_SESSION_ENVIRONMENT: &str = "CLAUDE_CODE_SESSION_ID";
/// The path where Git writes structured trace events.
pub(super) const GIT_TRACE2_EVENT_ENVIRONMENT: &str = "GIT_TRACE2_EVENT";
/// The variable that gives `cargo-berth` its harness session.
pub const SESSION_ENVIRONMENT: &str = "CARGO_BERTH_SESSION_ID";

// git arguments
/// Prevent Git from taking optional locks during a fixture read.
pub(super) const GIT_NO_OPTIONAL_LOCKS_ARG: &str = "--no-optional-locks";

// repository paths
/// The main checkout within a completed fixture build.
pub(in super::super) const REPOSITORY_DIRECTORY_NAME: &str = "repository";
