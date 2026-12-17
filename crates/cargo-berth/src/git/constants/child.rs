/// The Git executable.
pub(super) const GIT_BINARY: &str = "git";
/// Disable optional locks for Git reads.
pub(super) const GIT_NO_OPTIONAL_LOCKS_ARG: &str = "--no-optional-locks";
/// Select the Git directory before the subcommand.
pub(crate) const GIT_DIR_PREFIX: &str = "--git-dir=";

/// Maximum bytes read from each ready output pipe per poll pass.
pub(super) const OUTPUT_READ_BUFFER_SIZE: usize = 8192;
