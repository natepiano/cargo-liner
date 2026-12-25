//! The words and options of the `prompt` command, and the longer names that its messages show.

use std::time::Duration;

use crate::cli::arguments::OptionForm;

// options
/// The time of the prompt.
pub(super) const AT: &str = "--at";
/// The conversation that got the prompt.
pub(super) const NATIVE: &str = "--native";
pub(super) const RECORD_OPTIONS: [(&str, OptionForm); 2] =
    [(AT, OptionForm::Value), (NATIVE, OptionForm::Value)];

// parts
pub(super) const HOLD: &str = "hold";
pub(super) const HOLD_COMMAND: &str = "prompt hold";
pub(super) const RECORD: &str = "record";
pub(super) const RECORD_COMMAND: &str = "prompt record";
pub(super) const SETTLE: &str = "settle";
pub(super) const SETTLE_COMMAND: &str = "prompt settle";

// time
/// The time for the search of the staff member, and then for each mailbox. The user waits for the
/// prompt hook, so it is short.
pub(super) const RECORD_TIMEOUT: Duration = Duration::from_secs(1);
