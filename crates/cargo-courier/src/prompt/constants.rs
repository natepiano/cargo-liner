//! The words and options of the `prompt` command, and the longer names that its messages show.

use std::time::Duration;

use crate::cli::arguments::OptionForm;

// options
/// The time of the prompt.
pub(crate) const AT: &str = "--at";
pub(super) const DIGEST: &str = "--digest";
pub(super) const HOLD_OPTIONS: [(&str, OptionForm); 4] = [
    (AT, OptionForm::Value),
    (DIGEST, OptionForm::Value),
    (THREAD, OptionForm::Value),
    (TURN, OptionForm::Value),
];
/// The conversation that got the prompt.
pub(crate) const NATIVE: &str = "--native";
pub(super) const RECORD_OPTIONS: [(&str, OptionForm); 2] =
    [(AT, OptionForm::Value), (NATIVE, OptionForm::Value)];
pub(super) const SETTLE_OPTIONS: [(&str, OptionForm); 2] =
    [(THREAD, OptionForm::Value), (TURN, OptionForm::Value)];
pub(super) const THREAD: &str = "--thread";
pub(super) const TURN: &str = "--turn";

// parts
pub(super) const HOLD: &str = "hold";
pub(super) const HOLD_COMMAND: &str = "prompt hold";
pub(crate) const RECORD: &str = "record";
pub(super) const RECORD_COMMAND: &str = "prompt record";
pub(super) const SETTLE: &str = "settle";
pub(super) const SETTLE_COMMAND: &str = "prompt settle";

// reads
/// Maximum bytes of records from the end of one thread history.
pub(super) const HOLD_TAIL_BYTES: u64 = 65_536;
/// Maximum bytes for the index header, its block and one staff row.
pub(super) const LOOKUP_BYTES: u64 = 69_632;
/// Shared allowance for account lookups and history reads across all threads.
pub(super) const SETTLE_BYTES: u64 = 262_144;

// time
/// Reserve half the step for the mailbox lock and the commit.
pub(super) const HISTORY_TIMEOUT: Duration = Duration::from_millis(500);
/// The time for the search of the staff member, and then for each mailbox. The user waits for the
/// prompt hook, so it is short.
pub(super) const RECORD_TIMEOUT: Duration = Duration::from_secs(1);
