//! The rules that read a setting from its text.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::time::Duration;

use crate::message::QuietPeriod;
use crate::transport::RouteState;
use crate::zone::ZoneError;

/// The name, the default and the text form of one setting.
pub(super) trait Rule {
    type Value;

    fn key(&self) -> &'static str;
    fn default(&self) -> Self::Value;
    fn parse(&self, text: &str) -> Result<Self::Value, SettingError>;
}

/// Why a setting takes its default.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SettingError {
    #[error("the setting is missing")]
    Missing,
    #[error("the value is empty")]
    Empty,
    #[error("the value is not a whole number")]
    NotWhole,
    #[error("the value is not a number")]
    NotNumber,
    #[error("the value is not in the range {0}")]
    WholeOutOfRange(Limits<u64>),
    #[error("the value is not in the range {0}")]
    DecimalOutOfRange(Limits<f64>),
    #[error("the numbers are not in ascending order")]
    NotAscending,
    #[error("the numbers are not a geometric series that stays equal or increases")]
    NotGeometric,
    #[error("the value is not `off` or `on`")]
    NotRouteState,
    #[error("the value is not `linux` or `darwin`")]
    NotPlatform,
    #[error("the value is not a machine name")]
    NotMachineName,
    #[error("no alias has this name")]
    NotAlias,
    #[error(transparent)]
    Zone(#[from] ZoneError),
    #[error("this rule is not met: {0}")]
    Related(RelatedRule),
}

/// A rule between several settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RelatedRule {
    BatchFitsMailbox,
    BodyFitsBatch,
    HelperTargetBelowMaximum,
    ReceiptChecksFitAttempt,
    ReceiptsOutlastRetries,
}

impl Display for RelatedRule {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::BatchFitsMailbox => {
                "courier.batch.bytes is at most courier.mailbox.routine_bytes"
            },
            Self::BodyFitsBatch => "courier.message.body_bytes is at most courier.batch.bytes",
            Self::HelperTargetBelowMaximum => {
                "courier.helper.target_bytes is at most courier.helper.maximum_bytes"
            },
            Self::ReceiptChecksFitAttempt => {
                "three times courier.receipt.check_bytes is at most courier.attempt.read_bytes"
            },
            Self::ReceiptsOutlastRetries => {
                "courier.receipt.keep_hours covers the sum of courier.retry.delays_seconds and \
                 the last number of courier.receipt.check_offsets_seconds"
            },
        })
    }
}

/// The smallest and the largest value of a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits<T> {
    minimum: T,
    maximum: Maximum<T>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Maximum<T> {
    At(T),
    Unlimited,
}

impl<T> Limits<T> {
    pub(super) const fn from(minimum: T) -> Self {
        Self {
            minimum,
            maximum: Maximum::Unlimited,
        }
    }

    pub(super) const fn between(minimum: T, maximum: T) -> Self {
        Self {
            minimum,
            maximum: Maximum::At(maximum),
        }
    }
}

impl<T: Copy + PartialOrd> Limits<T> {
    /// Gives `value` back where it is inside the limits.
    fn admit(&self, value: T) -> Option<T> {
        let below_maximum = match self.maximum {
            Maximum::At(maximum) => value <= maximum,
            Maximum::Unlimited => true,
        };
        (value >= self.minimum && below_maximum).then_some(value)
    }
}

impl<T: Display> Display for Limits<T> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}..", self.minimum)?;
        match &self.maximum {
            Maximum::At(maximum) => maximum.fmt(formatter),
            Maximum::Unlimited => Ok(()),
        }
    }
}

/// A whole number.
pub(super) struct Whole {
    pub(super) key:     &'static str,
    pub(super) limits:  Limits<u64>,
    pub(super) default: u64,
}

impl Rule for Whole {
    type Value = u64;

    fn key(&self) -> &'static str { self.key }

    fn default(&self) -> u64 { self.default }

    fn parse(&self, text: &str) -> Result<u64, SettingError> {
        self.limits
            .admit(whole(text)?)
            .ok_or(SettingError::WholeOutOfRange(self.limits))
    }
}

/// The minutes of a `QuietPeriod`. A `Duration` can hold each value that `parse` gives.
pub(super) struct Minutes {
    pub(super) key:     &'static str,
    pub(super) limits:  Limits<f64>,
    pub(super) default: f64,
}

impl Rule for Minutes {
    type Value = f64;

    fn key(&self) -> &'static str { self.key }

    fn default(&self) -> f64 { self.default }

    fn parse(&self, text: &str) -> Result<f64, SettingError> {
        let minutes = decimal(text, self.limits)?;
        QuietPeriod::time(minutes)
            .map(|_| minutes)
            .map_err(|_| SettingError::DecimalOutOfRange(self.limits))
    }
}

/// A time in seconds that can have a fraction.
pub(super) struct Seconds {
    pub(super) key:     &'static str,
    pub(super) limits:  Limits<f64>,
    pub(super) default: Duration,
}

impl Rule for Seconds {
    type Value = Duration;

    fn key(&self) -> &'static str { self.key }

    fn default(&self) -> Duration { self.default }

    fn parse(&self, text: &str) -> Result<Duration, SettingError> {
        Duration::try_from_secs_f64(decimal(text, self.limits)?)
            .map_err(|_| SettingError::DecimalOutOfRange(self.limits))
    }
}

/// The order that the numbers of a list must have.
pub(super) enum ListOrder {
    Any,
    Ascending,
    /// Each number is at least 1 and not smaller than the one before it, and the ratio between
    /// neighbors is the same.
    Geometric,
}

/// Whole seconds with white space between them.
pub(super) struct SecondsList {
    pub(super) key:     &'static str,
    pub(super) order:   ListOrder,
    pub(super) default: &'static [u64],
}

impl Rule for SecondsList {
    type Value = Vec<Duration>;

    fn key(&self) -> &'static str { self.key }

    fn default(&self) -> Vec<Duration> {
        self.default
            .iter()
            .copied()
            .map(Duration::from_secs)
            .collect()
    }

    fn parse(&self, text: &str) -> Result<Vec<Duration>, SettingError> {
        let seconds = text
            .split_ascii_whitespace()
            .map(|word| whole(word).map(Duration::from_secs))
            .collect::<Result<Vec<_>, _>>()?;
        match self.order {
            _ if seconds.is_empty() => Err(SettingError::Empty),
            ListOrder::Ascending if !seconds.is_sorted_by(|left, right| left < right) => {
                Err(SettingError::NotAscending)
            },
            ListOrder::Geometric if !is_geometric(&seconds) => Err(SettingError::NotGeometric),
            ListOrder::Any | ListOrder::Ascending | ListOrder::Geometric => Ok(seconds),
        }
    }
}

/// Whether `ListOrder::Geometric` admits the list. A product that is too large refuses it.
fn is_geometric(delays: &[Duration]) -> bool {
    let product = |left: Duration, right: Duration| left.as_secs().checked_mul(right.as_secs());
    delays.first().is_some_and(|first| !first.is_zero())
        && delays.is_sorted()
        && delays.windows(3).all(|neighbors| {
            let outer = product(neighbors[0], neighbors[2]);
            outer.is_some() && outer == product(neighbors[1], neighbors[1])
        })
}

/// The state of the route to one agent family. Each route is off by default.
pub(super) struct Route {
    pub(super) key: &'static str,
}

impl Rule for Route {
    type Value = RouteState;

    fn key(&self) -> &'static str { self.key }

    fn default(&self) -> RouteState { RouteState::Off }

    fn parse(&self, text: &str) -> Result<RouteState, SettingError> {
        match text {
            "off" => Ok(RouteState::Off),
            "on" => Ok(RouteState::On),
            _ => Err(SettingError::NotRouteState),
        }
    }
}

/// A text that is not empty.
pub(super) struct Text {
    pub(super) key:     &'static str,
    pub(super) default: &'static str,
}

impl Rule for Text {
    type Value = String;

    fn key(&self) -> &'static str { self.key }

    fn default(&self) -> String { self.default.to_owned() }

    fn parse(&self, text: &str) -> Result<String, SettingError> {
        if text.is_empty() {
            Err(SettingError::Empty)
        } else {
            Ok(text.to_owned())
        }
    }
}

fn whole(text: &str) -> Result<u64, SettingError> {
    text.parse().map_err(|_| SettingError::NotWhole)
}

fn decimal(text: &str, limits: Limits<f64>) -> Result<f64, SettingError> {
    let value = text
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or(SettingError::NotNumber)?;
    limits
        .admit(value)
        .ok_or(SettingError::DecimalOutOfRange(limits))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::ListOrder;
    use super::Rule;
    use super::SecondsList;
    use super::SettingError;

    #[test]
    fn a_geometric_list_stays_equal_or_increases_with_one_ratio() {
        let rule = SecondsList {
            key:     "delays",
            order:   ListOrder::Geometric,
            default: &[],
        };
        for (text, numbers) in [("30 60 120", vec![30, 60, 120]), ("30", vec![30])] {
            let delays: Vec<_> = numbers.into_iter().map(Duration::from_secs).collect();
            assert!(
                matches!(rule.parse(text), Ok(parsed) if parsed == delays),
                "{text}"
            );
        }
        for text in ["30 60 100", "120 60 30", "0 0"] {
            assert!(
                matches!(rule.parse(text), Err(SettingError::NotGeometric)),
                "{text}"
            );
        }
    }
}
