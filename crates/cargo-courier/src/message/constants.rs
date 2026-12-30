//! The words of a notice and the urgent prefixes.

use crate::constants::NATIVE_ID_LABEL;

pub(super) const STARTED_BY: &str = ", started by ";

// notice
pub(super) const DELIVERY_LABEL: &str = "Delivery ID:";
pub(super) const ENTRY_INDENT: &str = "   ";
/// The labels that a body line cannot start with.
pub(super) const LINE_LABELS: [&str; 5] = [
    DELIVERY_LABEL,
    NATIVE_ID_LABEL,
    REPLY_LABEL,
    SENDER_LABEL,
    SENT_LABEL,
];
/// The mark before a body line that starts with one of `LINE_LABELS`.
pub(super) const LINE_QUOTE: &str = "> ";
pub(super) const REPLY_LABEL: &str = "Reply to:";
pub(super) const SENDER_LABEL: &str = "Sender:";
pub(super) const SENT_LABEL: &str = "Sent:";
/// The value of a label whose fact is not known.
pub(super) const UNAVAILABLE: &str = "unavailable";

// urgency
/// The prefixes that make a message to a director urgent, in upper or lower case.
pub(super) const DIRECTOR_URGENT_PREFIXES: [&str; 4] =
    [URGENT_PREFIX, "FAULT:", "OUTAGE:", "BLOCKED:"];
pub(super) const URGENT_PREFIX: &str = "URGENT:";
