//! Constants for ledger projections.

// ledger capture
pub(super) const BUILD_CONFIG: &str = "build_folders.conf";
pub(super) const BUILD_ROOT: &str = "roots.build";
pub(super) const CAPTURE_FOLDER: &str = "ledger-capture";
pub(super) const EXCLUDED_ROOTS: [&str; 3] = ["roots.system", "roots.session", "roots.temporary"];
pub(super) const LEDGER_FILE: &str = "ledger.sqlite";
pub(super) const SNAPSHOT_PREFIX: &str = "snapshot-";
pub(super) const TEMP_DIRECTORY_VARIABLE: &str = "${TMPDIR}";

// ticket projection
pub(super) const TICKET_COLUMNS: &str = "id, kind, family, crate, files, rules, rule, state, base, checkpoint, branch, sites, cells, finding_ids, proposal";
