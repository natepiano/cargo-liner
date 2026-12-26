#[cfg(test)]
use std::time::Duration;

// cargo metadata
/// Request only workspace members from Cargo.
pub(crate) const METADATA_ARGS: [&str; 4] = ["metadata", FLAG_NO_DEPS, FLAG_FORMAT_VERSION, "1"];

// diagnostics
pub(crate) const PREFIX: &str = "verify.sh:";

// environment
/// The caller supplies the settings file.
pub(crate) const SETTINGS: &str = "CARGO_INSPECT_SETTINGS";

// exit status
#[cfg(test)]
pub(crate) const LOST_TOKEN: u8 = 125;
pub(crate) const REFUSAL_STATUS: u8 = 2;
#[cfg(test)]
pub(crate) const SANDBOX_ERROR: u8 = 3;
#[cfg(test)]
pub(crate) const SIGNAL_STATUS: u8 = 128;

// flags
#[cfg(test)]
pub(crate) const FLAG_ALL: &str = "--all";
#[cfg(test)]
pub(crate) const FLAG_ALLOW_DIRTY: &str = "--allow-dirty";
#[cfg(test)]
pub(crate) const FLAG_ALLOW_NO_VCS: &str = "--allow-no-vcs";
#[cfg(test)]
pub(crate) const FLAG_ALLOW_STAGED: &str = "--allow-staged";
#[cfg(test)]
pub(crate) const FLAG_ALL_FEATURES: &str = "--all-features";
#[cfg(test)]
pub(crate) const FLAG_ALL_TARGETS: &str = "--all-targets";
pub(crate) const FLAG_ATTACHED: &str = "--attached";
#[cfg(test)]
pub(crate) const FLAG_BENCH: &str = "--bench";
pub(crate) const FLAG_BIN: &str = "--bin";
#[cfg(test)]
pub(crate) const FLAG_BINS: &str = "--bins";
#[cfg(test)]
pub(crate) const FLAG_BUILD_INFO: &str = "--build-info";
#[cfg(test)]
pub(crate) const FLAG_CACHED: &str = "--cached";
pub(crate) const FLAG_CHECK: &str = "--check";
#[cfg(test)]
pub(crate) const FLAG_DENY: &str = "-D";
#[cfg(test)]
pub(crate) const FLAG_DIRECTORY: &str = "--directory";
pub(crate) const FLAG_ENV: &str = "--env";
pub(crate) const FLAG_EXAMPLE: &str = "--example";
#[cfg(test)]
pub(crate) const FLAG_EXAMPLES: &str = "--examples";
#[cfg(test)]
pub(crate) const FLAG_EXCLUDE_STANDARD: &str = "--exclude-standard";
#[cfg(test)]
pub(crate) const FLAG_FAIL_ON_WARN: &str = "--fail-on-warn";
pub(crate) const FLAG_FEATURES: &str = "--features";
pub(crate) const FLAG_FETCH: &str = "--fetch";
pub(crate) const FLAG_FILTER: &str = "--filter";
#[cfg(test)]
pub(crate) const FLAG_FILTER_EXPRESSION: &str = "-E";
#[cfg(test)]
pub(crate) const FLAG_FIX: &str = "--fix";
const FLAG_FORMAT_VERSION: &str = "--format-version";
#[cfg(test)]
pub(crate) const FLAG_FULL_TREE: &str = "--full-tree";
#[cfg(test)]
pub(crate) const FLAG_GET: &str = "--get";
#[cfg(test)]
pub(crate) const FLAG_GIT_PATH: &str = "--git-path";
pub(crate) const FLAG_GPU_TESTS: &str = "--gpu-tests";
pub(crate) const FLAG_HELP: &str = "--help";
#[cfg(test)]
pub(crate) const FLAG_IGNORED: &str = "--ignored";
pub(crate) const FLAG_ITEM: &str = "--item";
#[cfg(test)]
pub(crate) const FLAG_JOBS: &str = "--jobs";
pub(crate) const FLAG_KEEP_GOING: &str = "--keep-going";
#[cfg(test)]
pub(crate) const FLAG_LIB: &str = "--lib";
pub(crate) const FLAG_LINUX_ONLY: &str = "--linux-only";
pub(crate) const FLAG_LOCAL: &str = "--local";
pub(crate) const FLAG_MAC: &str = "--mac";
#[cfg(test)]
pub(crate) const FLAG_MANIFEST_PATH: &str = "--manifest-path";
#[cfg(test)]
pub(crate) const FLAG_MESSAGE_FORMAT_JSON_RENDER_DIAGNOSTICS: &str =
    "--message-format=json-render-diagnostics";
pub(crate) const FLAG_NAME: &str = "--name";
pub(crate) const FLAG_NO_CACHE: &str = "--no-cache";
pub(crate) const FLAG_NO_DEPS: &str = "--no-deps";
#[cfg(test)]
pub(crate) const FLAG_NO_FAIL_FAST: &str = "--no-fail-fast";
#[cfg(test)]
pub(crate) const FLAG_NO_FILTERS: &str = "--no-filters";
#[cfg(test)]
pub(crate) const FLAG_NO_OPTIONAL_LOCKS: &str = "--no-optional-locks";
#[cfg(test)]
pub(crate) const FLAG_NO_RENAMES: &str = "--no-renames";
#[cfg(test)]
pub(crate) const FLAG_NO_TESTS_WARN: &str = "--no-tests=warn";
#[cfg(test)]
pub(crate) const FLAG_NULL: &str = "--null";
#[cfg(test)]
pub(crate) const FLAG_NUL_ENDED: &str = "-z";
#[cfg(test)]
pub(crate) const FLAG_OTHERS: &str = "--others";
pub(crate) const FLAG_OUTSIDE_DAILY_LIMIT: &str = "--outside-daily-limit";
#[cfg(test)]
pub(crate) const FLAG_PACKAGE: &str = "-p";
#[cfg(test)]
pub(crate) const FLAG_PATH: &str = "--path";
#[cfg(test)]
pub(crate) const FLAG_PATH_FORMAT_ABSOLUTE: &str = "--path-format=absolute";
#[cfg(test)]
pub(crate) const FLAG_PORCELAIN: &str = "--porcelain";
#[cfg(test)]
pub(crate) const FLAG_QUIET: &str = "-q";
#[cfg(test)]
pub(crate) const FLAG_RECURSIVE: &str = "-r";
pub(crate) const FLAG_RELEASE: &str = "--release";
pub(crate) const FLAG_REPLACE: &str = "--replace";
pub(crate) const FLAG_RUN_IGNORED: &str = "--run-ignored";
pub(crate) const FLAG_SAVED: &str = "--saved";
pub(crate) const FLAG_SESSION_DIR: &str = "--session-dir";
pub(crate) const FLAG_SHORT_HELP: &str = "-h";
pub(crate) const FLAG_SHOW_TOPLEVEL: &str = "--show-toplevel";
#[cfg(test)]
pub(crate) const FLAG_STDIN: &str = "--stdin";
pub(crate) const FLAG_TARGET: &str = "--target";
pub(crate) const FLAG_TEST: &str = "--test";
#[cfg(test)]
pub(crate) const FLAG_TESTS: &str = "--tests";
pub(crate) const FLAG_TREE: &str = "--tree";
#[cfg(test)]
pub(crate) const FLAG_UNSET: &str = "-u";
#[cfg(test)]
pub(crate) const FLAG_UNTRACKED_FILES_ALL: &str = "--untracked-files=all";
#[cfg(test)]
pub(crate) const FLAG_VERSION: &str = "--version";
pub(crate) const FLAG_WORKSPACE: &str = "--workspace";

// output
#[cfg(test)]
pub(crate) const CARGO_FINISHED: &[u8] = b"Finished ";
#[cfg(test)]
pub(crate) const SANDBOX_FAULT: &[u8] = b"sandbox_apply: Operation not permitted";

// programs
pub(crate) const BASH: &str = "bash";
pub(crate) const CARGO: &str = "cargo";
#[cfg(test)]
pub(crate) const DIRENV: &str = "direnv";
pub(crate) const GIT: &str = "git";
#[cfg(test)]
pub(crate) const TAPLO: &str = "taplo";

// time limits
/// Wait between checks after a child closes its pipes.
#[cfg(test)]
pub(crate) const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(1);
/// This limit expires while a child stops or a descendant holds its pipes open.
#[cfg(test)]
pub(crate) const EXPIRING_LIMIT: Duration = Duration::from_millis(20);
/// This limit stops a test that hangs. It never decides the result.
#[cfg(test)]
pub(crate) const HANG_GUARD: Duration = Duration::from_secs(30);
