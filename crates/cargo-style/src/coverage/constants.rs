//! Named coverage request and ledger values.

// command arguments
pub(super) const CELLS_FLAG: &str = "--cells";
pub(super) const CRATE_FLAG: &str = "--crate";
pub(super) const LEDGER_FLAG: &str = "--ledger";
pub(super) const REPO_FLAG: &str = "--repo";
pub(super) const RULE_FLAG: &str = "--rule";

// lint configuration
pub(super) const MEND_GLOBAL_CONFIG: &str = "cargo-mend/config.toml";
pub(super) const MEND_GLOBAL_CONFIG_KEY: &str = "global:cargo-mend/config.toml";
pub(super) const MEND_REPO_CONFIG: &str = ".cargo/mend.toml";

// protocol
pub(super) const COVERAGE_REPLY_SCHEMA: u32 = 1;

// stored summaries
/// Change this value when the same inputs give a different reply.
pub(super) const CELL_SUMMARY_VERSION: &[u8] = b"2";

// summary key encoding
pub(super) const BLOB: &[u8] = b"B";
pub(super) const CONFIG_MISSING: &[u8] = b"missing";
pub(super) const CONFIG_PRESENT: &[u8] = b"present";
pub(super) const END_GROUP: &[u8] = b"E";
pub(super) const INTEGER: &[u8] = b"I";
pub(super) const MEMBERSHIP_PATH: &[u8] = b"P";
pub(super) const MEMBERSHIP_RULE: &[u8] = b"M";
pub(super) const NULL: &[u8] = b"N";
pub(super) const REAL: &[u8] = b"F";
pub(super) const ROW: &[u8] = b"R";
pub(super) const SELECTION_INPUTS_VERSION: &[u8] = b"selection-inputs-v2";
pub(super) const TEXT: &[u8] = b"T";
