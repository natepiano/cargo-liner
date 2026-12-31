//! Constants for the next reply.

// decision files
pub(super) const BUILT_IN: &str = "built in ";
pub(super) const GENERATED_END: &str = "<!-- style-decision:end -->";
pub(super) const GENERATED_START: &str = "<!-- style-decision:start -->";
pub(super) const GITHUB_HTTPS_PREFIX: &str = "https://github.com/";
pub(super) const GITHUB_SSH_PREFIX: &str = "git@github.com:";
pub(super) const NOTHING_LEFT: &str = "nothing left to build: ";
pub(super) const PARENT_LINE: &str = "Parent: ";

// decision rank
pub(super) const NO_MAGIC_VALUES_RULE_STEM: &str = "no-magic-values";

// pipeline footprints
pub(super) const WORKSPACE_BUILD_INPUTS: &[&str] = &[
    ".cargo/config",
    ".cargo/config.toml",
    "Cargo.lock",
    "Cargo.toml",
    "rust-toolchain",
    "rust-toolchain.toml",
];

// program
pub(crate) const SUBCOMMAND: &str = "next";

// queued tickets
pub(super) const CLOSED_DECISION: &str = "a decision is closed";
pub(super) const LOST_APPROVAL: &str = "a decision lost its approval";
pub(super) const NEWER_JUDGMENTS: &str = "each cell has a newer judgment";

// staff authority
pub(super) const REMOTE_SECONDS_KEY: &str = "remote_seconds";
pub(super) const SSH_UNREACHABLE: i32 = 255;
pub(super) const STAFF_AUTHORITY: &str = "natedev";
pub(super) const STAFF_CONFIG_ENV: &str = "STAFF_CONFIG";
pub(super) const STAFF_FILE_ENV: &str = "STAFF_FILE";
pub(super) const STAFF_POLL_MILLIS: u64 = 10;
pub(super) const STAFF_SNAPSHOT_COMMAND: &str =
    "~/.claude/scripts/lib/py ~/.claude/scripts/production/staff.py show --snapshot --json";
