#[cfg(test)]
use std::time::Duration;

// Wait between checks for the end of a child that closed its pipes.
#[cfg(test)]
pub(crate) const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(1);

// Limit that always ends first: the child stops, or a descendant keeps its pipes open.
#[cfg(test)]
pub(crate) const EXPIRING_LIMIT: Duration = Duration::from_millis(20);

// Limit that only stops a test that hangs. It never decides the result of a test.
#[cfg(test)]
pub(crate) const HANG_GUARD: Duration = Duration::from_secs(30);

// Names of the programs that this crate starts.
pub(crate) const BASH: &str = "bash";
pub(crate) const CARGO: &str = "cargo";
#[cfg(test)]
pub(crate) const DIRENV: &str = "direnv";
pub(crate) const GIT: &str = "git";
#[cfg(test)]
pub(crate) const TAPLO: &str = "taplo";

// Request only workspace members from Cargo.
pub(crate) const METADATA_ARGS: [&str; 4] = ["metadata", "--no-deps", "--format-version", "1"];

// The caller supplies the settings file.
pub(crate) const SETTINGS: &str = "CARGO_INSPECT_SETTINGS";

// Keep the script's diagnostic prefix and refusal status.
pub(crate) const PREFIX: &str = "verify.sh:";
pub(crate) const REFUSAL_STATUS: u8 = 2;

#[cfg(test)]
pub(crate) const SANDBOX_ERROR: u8 = 3;
#[cfg(test)]
pub(crate) const LOST_TOKEN: u8 = 125;
#[cfg(test)]
pub(crate) const SIGNAL_STATUS: u8 = 128;

#[cfg(test)]
pub(crate) const SANDBOX_FAULT: &[u8] = b"sandbox_apply: Operation not permitted";
#[cfg(test)]
pub(crate) const CARGO_FINISHED: &[u8] = b"Finished ";
