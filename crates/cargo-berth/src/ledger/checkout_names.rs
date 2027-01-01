//! Fixtures include this file by path to share constants and filename constructors.

use std::fmt::Display;

// Checkout directories and files

pub(crate) const CHECKOUTS: &str = "checkouts";
pub(crate) const COORDINATION_RUN_MARKER_ENTRY_PREFIX: &str = "run-";
pub(crate) const COORDINATION_RUN_MARKER_FILE_NAME: &str = "cargo-berth-run-id";
pub(crate) const IDENTITY: &str = "identity.json";
pub(crate) const LEDGER_DIRECTORY_NAME: &str = "cargo-berth";
pub(crate) const LEGACY_BASELINE: &str = "cargo-berth-bash.json";
pub(crate) const LINKED: &str = "worktrees";
pub(crate) const MAIN: &str = "main-worktree";
pub(crate) const WORKTREE_ID_FILE_NAME: &str = "cargo-berth-worktree-id";

// Files keyed by checkout identity

pub(crate) fn baseline(id: impl Display) -> String { format!("bash-{id}.json") }

pub(crate) fn marker(id: impl Display) -> String {
    format!("{COORDINATION_RUN_MARKER_ENTRY_PREFIX}{id}")
}
