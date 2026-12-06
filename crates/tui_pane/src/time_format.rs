use chrono::DateTime;
use chrono::FixedOffset;
use chrono::ParseError;

/// Trim surrounding whitespace and parse an RFC3339 timestamp.
///
/// # Errors
///
/// Return a parse error if the trimmed value is an invalid RFC3339 timestamp.
pub fn parse_rfc3339_timestamp(value: &str) -> Result<DateTime<FixedOffset>, ParseError> {
    DateTime::parse_from_rfc3339(value.trim())
}
