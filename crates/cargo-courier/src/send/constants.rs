//! The option names of `send`.

use crate::cli::arguments::OptionForm;

// handled options
pub(super) const FILE: &str = "--file";
pub(super) const FROM: &str = "--from";
/// Each option that `send` acts on.
pub(super) const HANDLED_OPTIONS: &[(&str, OptionForm)] = &[
    (FILE, OptionForm::Value),
    (FROM, OptionForm::Value),
    (HERE, OptionForm::Flag),
    (HUMAN, OptionForm::Flag),
    (MACHINE, OptionForm::Value),
    (SUMMARY, OptionForm::Value),
    (TEXT, OptionForm::Value),
    (TIMEOUT, OptionForm::Value),
    (TO, OptionForm::Value),
    (URGENT, OptionForm::Flag),
];
pub(super) const HERE: &str = "--here";
pub(super) const HUMAN: &str = "--human";
pub(super) const MACHINE: &str = "--machine";
/// The `--file` value that names the standard input.
pub(super) const STANDARD_INPUT: &str = "-";
pub(super) const SUMMARY: &str = "--summary";
pub(super) const TEXT: &str = "--text";
pub(super) const TIMEOUT: &str = "--timeout";
pub(super) const TO: &str = "--to";
pub(super) const URGENT: &str = "--urgent";

// refused options
/// Each option of `send.py` that `send` knows and does not act on.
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
/// The `--to` value that names the user and not an agent.
pub(super) const USER: &str = "user";
/// How a refusal names a push to the user.
pub(super) const USER_PUSH: &str = "--to user";
