// Each file that includes this file must import `std::time::Duration`. An import here would be a
// second definition of the name in `git/constants.rs`.
// `tests/support/mod.rs` also includes this file, because the integration tests compile
// `git/child.rs`.

mod git_arguments {
    /// The Git executable.
    pub(crate) const GIT_BINARY: &str = "git";
    /// Disable optional locks for Git reads.
    pub(crate) const GIT_NO_OPTIONAL_LOCKS_ARG: &str = "--no-optional-locks";
    /// Select the Git directory before the subcommand.
    pub(crate) const GIT_DIR_PREFIX: &str = "--git-dir=";
}

pub(super) use git_arguments::GIT_BINARY;
pub(crate) use git_arguments::GIT_DIR_PREFIX;
pub(super) use git_arguments::GIT_NO_OPTIONAL_LOCKS_ARG as CHILD_NO_OPTIONAL_LOCKS_ARG;

/// The pending work that a late child names in its error.
pub(super) const CHILD_EXIT: &str = "child exit";
/// Repository history walks and hooks may need seconds on a loaded host.
pub(super) const GIT_COMMAND_DEADLINE: Duration = Duration::from_secs(30);
/// The pending work that a late output pipe names in its error.
pub(super) const OUTPUT_END: &str =
    "the end of the child output; a process outside the child's group can hold the pipe open";
/// Maximum bytes read from each ready output pipe per poll pass.
pub(super) const OUTPUT_READ_BUFFER_SIZE: usize = 8192;
/// Adopted fixture children may have pipe writers outside a group we own.
pub(super) const PIPE_EOF_DEADLINE: Duration = Duration::from_millis(250);
/// The time between two checks for the end of a child in `wait_with_checks` and in
/// `ChildProcess::stop`. A check allocates no descriptor and no worker.
pub(super) const REAP_CHECK_INTERVAL: Duration = Duration::from_millis(1);
/// SIGKILL cleanup is bounded independently of the operation that failed.
pub(super) const REAP_DEADLINE: Duration = Duration::from_millis(250);
/// Git removes its lock files on SIGTERM, so a late command gets this time before SIGKILL.
pub(super) const TERMINATION_DEADLINE: Duration = Duration::from_millis(250);
