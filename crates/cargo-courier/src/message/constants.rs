//! The words of a notice, the urgent prefixes and the limits of a message time.

// notice
pub(super) const DELIVERY_LABEL: &str = "Delivery ID:";
pub(super) const ENTRY_INDENT: &str = "   ";
/// Each character that a reader can take as a line break.
pub(super) const LINE_BREAKS: [char; 10] = [
    '\r', '\n', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
];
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
/// Other readers match this spelling.
pub(super) const NATIVE_ID_LABEL: &str = "Sender native id:";
pub(super) const REPLY_LABEL: &str = "Reply to:";
pub(super) const SENDER_LABEL: &str = "Sender:";
pub(super) const SENT_LABEL: &str = "Sent:";

// timestamp
/// The end of the year 9999, in microseconds after the start of 1970.
pub(super) const LATEST_MICROSECONDS: i64 = 253_402_300_799_999_999;

// sender
pub(super) const NAME_KEY_PREFIX: &str = "name:";
pub(super) const STAFF_KEY_PREFIX: &str = "staff:";

// urgency
/// The prefixes that make a message to a director urgent, in upper or lower case.
pub(super) const DIRECTOR_URGENT_PREFIXES: [&str; 4] =
    [URGENT_PREFIX, "FAULT:", "OUTAGE:", "BLOCKED:"];
pub(super) const URGENT_PREFIX: &str = "URGENT:";
