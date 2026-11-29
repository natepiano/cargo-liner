//! Constants for the next reply.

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

// staff authority
pub(super) const REMOTE_SECONDS_KEY: &str = "REMOTE_SECONDS";
pub(super) const SSH_UNREACHABLE: i32 = 255;
pub(super) const STAFF_AUTHORITY: &str = "natedev";
pub(super) const STAFF_CONFIG_ENV: &str = "STAFF_CONFIG";
pub(super) const STAFF_FILE_ENV: &str = "STAFF_FILE";
pub(super) const STAFF_POLL_MILLIS: u64 = 10;
pub(super) const STAFF_SNAPSHOT_COMMAND: &str =
    "~/.claude/scripts/lib/py ~/.claude/scripts/production/staff.py show --snapshot --json";
