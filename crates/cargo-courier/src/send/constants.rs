//! The option names of `send`, the interval of its direct delivery, and the time and
//! the marks of its alerts.

use std::time::Duration;

use crate::cli::arguments::OptionForm;
use crate::constants::FROM;
use crate::constants::HERE;
use crate::constants::ID;
use crate::constants::MACHINE;
use crate::constants::TO;

// command line
pub(super) const SEND_COMMAND: &str = "send";

// direct delivery
/// The time between two tries to take a slot, and between two receipt checks.
pub(super) const DIRECT_INTERVAL: Duration = Duration::from_secs(1);

// end of the delivery
/// The time after the time limit of a message in which `send` stores the result of its delivery.
pub(super) const DELIVERY_SETTLEMENT_TIME: Duration = Duration::from_secs(3);

// failure alerts
/// The time for all alerts of one `send` when the result of its delivery used all of
/// `DELIVERY_SETTLEMENT_TIME`. An earlier result leaves more time, up to the sum of both. The
/// README has this sum, because the caller waits for the end of the command.
pub(super) const ALERT_TIME: Duration = Duration::from_millis(1_500);
/// The folder in the state root with a mark for each recipient whose deliveries fail.
pub(crate) const DIRECT_FAILURES_FOLDER: &str = "direct-failures";
/// The folder in the state root with the marks of the conditions of the machine.
pub(crate) const MACHINE_FAILURES_FOLDER: &str = "machine-failures";
/// The ending of a mark whose alert is not stored yet.
pub(super) const OPEN_SUFFIX: &str = ".open";
/// The ending of a mark whose alert is stored.
pub(super) const SENT_SUFFIX: &str = ".sent";
/// The name of the mark of the session records.
pub(super) const SESSION_RECORDS_MARK: &str = "session-records";
pub(super) const WAIT_TIMES_MARK: &str = "wait-times";

// handled options
pub(super) const FILE: &str = "--file";
/// Each option that `send` accepts. `SUMMARY` has no effect.
pub(super) const HANDLED_OPTIONS: &[(&str, OptionForm)] = &[
    (FILE, OptionForm::Value),
    (FROM, OptionForm::Value),
    (HERE, OptionForm::Flag),
    (HUMAN, OptionForm::Flag),
    (ID, OptionForm::Value),
    (MACHINE, OptionForm::Value),
    (SUMMARY, OptionForm::Value),
    (TEXT, OptionForm::Text),
    (TIMEOUT, OptionForm::Value),
    (TO, OptionForm::Value),
    (URGENT, OptionForm::Flag),
];
pub(super) const HUMAN: &str = "--human";
/// The `--file` value that names the standard input.
pub(super) const STANDARD_INPUT: &str = "-";
pub(super) const SUMMARY: &str = "--summary";
pub(crate) const TEXT: &str = "--text";
pub(super) const TIMEOUT: &str = "--timeout";
pub(crate) const URGENT: &str = "--urgent";

// refused options
/// Each option of `send.py` that `send` knows and refuses.
pub(super) const REFUSED_OPTIONS: &[(&str, OptionForm)] = &[
    // A push to the user.
    ("--action", OptionForm::Value),
    ("--answerable", OptionForm::Flag),
    ("--clears-when", OptionForm::Value),
    ("--due", OptionForm::Value),
    ("--need", OptionForm::Value),
    ("--no-action", OptionForm::Flag),
    ("--priority", OptionForm::Value),
    ("--push-reference", OptionForm::Value),
    ("--question", OptionForm::Value),
    ("--self-clearing", OptionForm::Flag),
    ("--text-id", OptionForm::Value),
    ("--through-silence", OptionForm::Flag),
    ("--user-asked", OptionForm::Flag),
    ("--value", OptionForm::Value),
    // A send with a key.
    ("--key", OptionForm::Value),
    ("--once-per-key", OptionForm::Flag),
    ("--recipient-key", OptionForm::Value),
    ("--repeat-minutes", OptionForm::Value),
    // A special caller.
    ("--announcement", OptionForm::Flag),
    ("--arrival-warning", OptionForm::Flag),
    ("--broadcast-notice", OptionForm::Value),
    ("--broadcast-retry", OptionForm::Flag),
    ("--no-accounting", OptionForm::Flag),
    ("--peer-receipt", OptionForm::Value),
    ("--prior-copies", OptionForm::Value),
    ("--recipient-kind", OptionForm::Value),
    ("--report-recipient", OptionForm::Flag),
    ("--result-context", OptionForm::Value),
    ("--retry-words", OptionForm::Flag),
    ("--review-ask", OptionForm::Value),
    ("--review-delivery", OptionForm::Flag),
    ("--skip-closed", OptionForm::Flag),
    // The old form of a forwarded message.
    ("--delivery-id", OptionForm::Value),
    ("--forwarded-conversation", OptionForm::Flag),
    ("--forwarded-kept", OptionForm::Flag),
    ("--forwarded-relay-staff", OptionForm::Value),
    ("--forwarded-sender-stamp", OptionForm::Value),
    ("--forwarded-shown-sender", OptionForm::Value),
    ("--owner-generation", OptionForm::Value),
];
