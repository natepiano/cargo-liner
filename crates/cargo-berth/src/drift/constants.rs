//! Named drift cache file spellings.

// `DRIFT_CACHE_FILE_PREFIX` and `DRIFT_CACHE_FILE_SUFFIX` delimit cache filenames.
/// The prefix every per-worktree drift fingerprint cache file carries.
pub(super) const DRIFT_CACHE_FILE_PREFIX: &str = "drift-fingerprint-";
/// The suffix every per-worktree drift fingerprint cache file carries.
pub(super) const DRIFT_CACHE_FILE_SUFFIX: &str = ".json";

// foreign holder status
/// The largest number of files that a cheap drift reads one by one in each other worktree.
pub(super) const MAXIMUM_JUDGED_FILES: usize = 100;

// incursion log
/// The format fields of one incursion log record, in order.
pub(super) const INCURSION_RECORD_FIELDS: [&str; 3] = ["commit", "committer time", "subject"];
