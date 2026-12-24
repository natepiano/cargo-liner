//! The time of a message.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::time::Duration;

use chrono::DateTime;
use chrono::DurationRound;
use chrono::SecondsFormat;
use chrono::TimeDelta;
use chrono::Utc;

use super::constants::LATEST_MICROSECONDS;
use super::constants::MINUTE_FORMAT;
use crate::identity::serde_through_text;

serde_through_text!(Timestamp);

/// A time in UTC with whole microseconds. The text is RFC 3339 with `Z`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Timestamp(DateTime<Utc>);

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `send` command")
)]
impl Timestamp {
    /// Reads the clock. A command calls this one time at its start.
    pub(crate) fn now() -> Self { Self::from(Utc::now()) }

    /// The time `duration` later, or the end of the year 9999, which is the last RFC 3339 time.
    pub(crate) fn plus(self, duration: Duration) -> Self {
        TimeDelta::from_std(duration)
            .ok()
            .and_then(|delta| self.0.checked_add_signed(delta))
            .map_or_else(latest, |time| time.min(latest()))
            .into()
    }

    /// The time from `earlier` to this time, or zero where `earlier` is later.
    pub(crate) fn since(self, earlier: Self) -> Duration {
        (self.0 - earlier.0).to_std().unwrap_or(Duration::ZERO)
    }

    /// The text `YYYY-MM-DD HH:MM` in UTC.
    pub(super) fn to_minute(self) -> String { self.0.format(MINUTE_FORMAT).to_string() }
}

impl From<DateTime<Utc>> for Timestamp {
    fn from(time: DateTime<Utc>) -> Self {
        Self(
            time.duration_trunc(TimeDelta::microseconds(1))
                .unwrap_or(time),
        )
    }
}

fn latest() -> DateTime<Utc> {
    DateTime::from_timestamp_micros(LATEST_MICROSECONDS).unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// The text is not an RFC 3339 time in UTC.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not an RFC 3339 time with `Z`")]
pub(crate) struct TimestampError(String);

impl TryFrom<&str> for Timestamp {
    type Error = TimestampError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        text.ends_with('Z')
            .then(|| DateTime::parse_from_rfc3339(text).ok())
            .flatten()
            .map(|time| Self::from(time.to_utc()))
            .ok_or_else(|| TimestampError(text.to_owned()))
    }
}

impl Display for Timestamp {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0.to_rfc3339_opts(SecondsFormat::Micros, true))
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::time::Duration;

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
        ] {
            assert!(Timestamp::try_from(text).is_err(), "{text}");
        }
        let now = Timestamp::now();
        assert_eq!(Timestamp::try_from(now.to_string().as_str()), Ok(now));
    }

    #[test]
    fn arithmetic_stays_in_range() {
        let time = Timestamp::try_from("2026-02-28T23:59:59Z").unwrap();
        let later = time.plus(Duration::from_secs(1));
        assert_eq!(later.to_string(), "2026-03-01T00:00:00.000000Z");
        assert_eq!(later.since(time), Duration::from_secs(1));
        assert_eq!(time.since(later), Duration::ZERO);
        for duration in [Duration::MAX, Duration::from_secs(1 << 40)] {
            let latest = time.plus(duration).to_string();
            assert_eq!(latest, "9999-12-31T23:59:59.999999Z");
            assert!(Timestamp::try_from(latest.as_str()).is_ok());
        }
    }
}
