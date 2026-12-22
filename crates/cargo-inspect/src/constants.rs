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
