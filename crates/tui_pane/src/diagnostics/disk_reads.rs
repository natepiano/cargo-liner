//! `DiskReadMeasurement` measures reads on the current task when trace logging is active.

use std::fmt::Display;
use std::fmt::Formatter;

use super::constants::PERF_LOG_TARGET;

/// The number of bytes read from disk, when available.
#[derive(Clone, Copy, Debug)]
pub enum DiskReadBytes {
    /// The measured number of bytes.
    Measured(u64),
    /// The measurement did not produce a value.
    Unavailable,
}

/// The initial read counter for the current task.
pub enum DiskReadMeasurement {
    /// The initial value of the counter in bytes.
    Active(u64),
    /// Trace logging is disabled or the initial counter is unavailable.
    Disabled,
}

impl DiskReadMeasurement {
    /// Return whether the performance log accepts trace events.
    #[must_use]
    pub(super) fn enabled() -> bool {
        tracing::enabled!(target: PERF_LOG_TARGET, tracing::Level::TRACE)
    }

    /// Read the initial counter if the performance log accepts trace events.
    #[must_use]
    pub fn start() -> Self {
        if Self::enabled() {
            Self::read_bytes().map_or(Self::Disabled, Self::Active)
        } else {
            Self::Disabled
        }
    }

    /// Return the increase in the counter since `Self::start`.
    #[must_use]
    pub fn finish(self) -> DiskReadBytes {
        match self {
            Self::Active(before) => Self::read_bytes()
                .map_or(DiskReadBytes::Unavailable, |after| {
                    DiskReadBytes::Measured(after.saturating_sub(before))
                }),
            Self::Disabled => DiskReadBytes::Unavailable,
        }
    }

    #[cfg(target_os = "linux")]
    fn read_bytes() -> Option<u64> {
        std::fs::read_to_string("/proc/thread-self/io")
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("read_bytes:")?.trim().parse().ok())
    }

    #[cfg(not(target_os = "linux"))]
    const fn read_bytes() -> Option<u64> { None }
}

impl DiskReadBytes {
    /// Add the measurements with saturation if both values are available.
    #[must_use]
    pub const fn plus(self, other: Self) -> Self {
        match (self, other) {
            (Self::Measured(left), Self::Measured(right)) => {
                Self::Measured(left.saturating_add(right))
            },
            _ => Self::Unavailable,
        }
    }
}

impl Display for DiskReadBytes {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Measured(bytes) => bytes.fmt(formatter),
            Self::Unavailable => formatter.write_str("unavailable"),
        }
    }
}
