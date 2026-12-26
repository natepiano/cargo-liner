//! The time of a message.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use jiff::RoundMode;
use jiff::TimestampRound;
use jiff::Unit;

use crate::identity::MessageId;
use crate::identity::serde_through_text;
use crate::zone::Zone;

serde_through_text!(Timestamp);

/// A time in UTC with whole microseconds. The text is RFC 3339 with `Z`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Timestamp(jiff::Timestamp);

impl Timestamp {
    /// Reads the clock. The work of a command uses the time of its start. Call this again only for
    /// a step that needs the present time.
    pub(crate) fn now() -> Self {
        let since_1970 = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO);
        Self(jiff::Timestamp::UNIX_EPOCH).plus(since_1970)
    }

    /// The time `duration` later, or the latest time that the crate can hold. That time is in the
    /// last days of the year 9999.
    pub(crate) fn plus(self, duration: Duration) -> Self {
        self.0
            .checked_add(duration)
            .unwrap_or(jiff::Timestamp::MAX)
            .into()
    }

    /// The time from `earlier` to this time, or zero where `earlier` is later.
    pub(crate) fn since(self, earlier: Self) -> Duration {
        Duration::try_from(self.0.duration_since(earlier.0)).unwrap_or(Duration::ZERO)
    }

    /// The milliseconds since 1970, or zero for an earlier time.
    pub(crate) fn unix_millis(self) -> u64 {
        u64::try_from(self.0.as_millisecond()).unwrap_or_default()
    }

    /// The text `YYYY-MM-DD HH:MM <zone label>` in `zone`.
    pub(crate) fn to_minute(self, zone: &Zone) -> String { zone.minute(self.0) }

    /// The text `YYYY-MM-DD HH:MM:SS <zone label>` in `zone`. A part of a second is rounded up, so
    /// the text is never before this time.
    pub(crate) fn to_second(self, zone: &Zone) -> String {
        let whole_second = TimestampRound::new()
            .smallest(Unit::Second)
            .mode(RoundMode::Ceil);
        zone.second(self.0.round(whole_second).unwrap_or(self.0))
    }
}

impl From<MessageId> for Timestamp {
    /// The time at which the ID was made.
    fn from(id: MessageId) -> Self {
        Self(jiff::Timestamp::UNIX_EPOCH).plus(Duration::from_millis(id.milliseconds()))
    }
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
    use std::time::Duration;

    use super::MessageId;
    use super::Timestamp;
    use super::Zone;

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

    #[test]
    fn the_time_of_a_message_id_has_its_milliseconds() {
        for (id, time) in [
            (
                "017f22e2-79b1-7cc3-98c4-dc0c0c07398f",
                "2022-02-22T19:22:22.001000Z",
            ),
            // The latest time of an ID is after the latest time that the crate can hold.
            (
                "ffffffff-ffff-7fff-bfff-ffffffffffff",
                "9999-12-30T22:00:00.999999Z",
            ),
        ] {
            let id = MessageId::try_from(id).unwrap();
            assert_eq!(Timestamp::from(id).to_string(), time);
        }
    }

    #[test]
    fn a_part_of_a_second_is_rounded_up() {
        for (time, text) in [
            ("2026-02-28T10:00:03Z", "2026-02-28 10:00:03 UTC"),
            ("2026-02-28T10:00:03.000001Z", "2026-02-28 10:00:04 UTC"),
            ("2026-02-28T23:59:59.5Z", "2026-03-01 00:00:00 UTC"),
        ] {
            let time = Timestamp::try_from(time).unwrap();
            assert_eq!(time.to_second(&Zone::UTC), text);
        }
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
            assert_eq!(latest, "9999-12-30T22:00:00.999999Z");
            assert!(Timestamp::try_from(latest.as_str()).is_ok());
        }
    }
}
