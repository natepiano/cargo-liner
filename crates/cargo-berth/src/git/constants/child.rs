// The fixture crate also includes this file and defines its own Git arguments.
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

/// Maximum bytes read from each ready output pipe per poll pass.
pub(super) const OUTPUT_READ_BUFFER_SIZE: usize = 8192;
