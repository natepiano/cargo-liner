//! The time of a message.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use jiff::RoundMode;
use jiff::TimestampRound;
use jiff::Unit;

use crate::identity::serde_through_text;
use crate::zone::Zone;

serde_through_text!(Timestamp);

/// A time in UTC with whole microseconds. The text is RFC 3339 with `Z`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Timestamp(jiff::Timestamp);

impl Timestamp {
    pub(crate) fn now() -> Self { jiff::Timestamp::now().into() }

    /// The milliseconds since 1970, or zero for an earlier time.
    pub(crate) fn unix_millis(self) -> u64 {
        u64::try_from(self.0.as_millisecond()).unwrap_or_default()
    }

    /// The text `YYYY-MM-DD HH:MM <zone label>` in `zone`.
    pub(crate) fn to_minute(self, zone: &Zone) -> String { zone.minute(self.0) }
}

impl From<jiff::Timestamp> for Timestamp {
    fn from(time: jiff::Timestamp) -> Self {
        let whole_microsecond = TimestampRound::new()
            .smallest(Unit::Microsecond)
            .mode(RoundMode::Floor);
        Self(time.round(whole_microsecond).unwrap_or(time))
    }
}

impl TryFrom<&str> for Timestamp {
    type Error = TimestampError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        text.parse::<jiff::Timestamp>()
            .ok()
            .filter(|time| {
                // The parser of the library reads more forms than RFC 3339.
                let seconds = format!("{time:.0}");
                text.strip_suffix('Z')
                    .zip(seconds.strip_suffix('Z'))
                    .and_then(|(text, seconds)| text.strip_prefix(seconds))
                    .is_some_and(|fraction| fraction.is_empty() || fraction.starts_with('.'))
            })
            .map(Self::from)
            .ok_or_else(|| TimestampError(text.to_owned()))
    }
}

impl Display for Timestamp {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:.6}", self.0)
    }
}

/// The text is not an RFC 3339 time in UTC.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not an RFC 3339 time with `Z`")]
pub(crate) struct TimestampError(String);

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::Timestamp;

    #[test]
    fn the_text_has_whole_microseconds_and_z() {
        for (text, written) in [
            ("2026-02-28T23:59:59Z", "2026-02-28T23:59:59.000000Z"),
            (
                "1969-12-31T23:59:59.1234569Z",
                "1969-12-31T23:59:59.123456Z",
            ),
        ] {
            let time = Timestamp::try_from(text).unwrap();
            assert_eq!(time.to_string(), written);
            assert_eq!(Timestamp::try_from(written), Ok(time));
        }
        for text in [
            "",
            "2026-02-28",
            "2026-02-30T00:00:00Z",
            "2026-02-28T00:00:00+07:00",
            "2026-02-28T23:59:60Z",
            "2026-02-28T23:59Z",
            "2026-02-28 23:59:59Z",
            "2026-02-28T23:59:59,5Z",
            "+002026-02-28T23:59:59Z",
        ] {
            assert!(Timestamp::try_from(text).is_err(), "{text}");
        }
        let now = Timestamp::now();
        assert_eq!(Timestamp::try_from(now.to_string().as_str()), Ok(now));
    }
}
