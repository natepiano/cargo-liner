//! Applies the interval and processor share to each tracked folder.

use std::io;
use std::time::Duration;
use std::time::Instant;

use rustix::time;
use rustix::time::ClockId;

/// The limit on processor time for measures of one folder.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MeasureLimits {
    interval:        Duration,
    processor_share: f64,
}

/// A processor share outside the interval (0, 1].
#[derive(Debug, thiserror::Error)]
#[error("must be greater than 0 and at most 1")]
pub(crate) struct InvalidProcessorShare;

impl MeasureLimits {
    pub(crate) fn new(
        interval: Duration,
        processor_share: f64,
    ) -> Result<Self, InvalidProcessorShare> {
        (processor_share > 0.0 && processor_share <= 1.0)
            .then_some(Self {
                interval,
                processor_share,
            })
            .ok_or(InvalidProcessorShare)
    }

    pub(super) const fn for_sum(self) -> Self {
        Self {
            interval: Duration::ZERO,
            ..self
        }
    }

    fn delay(self, processor_time: Duration) -> Duration {
        let seconds = processor_time.as_secs_f64() / self.processor_share;
        let delay = Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX);
        self.interval.max(delay)
    }
}

/// When the service can measure a folder again.
#[derive(Clone, Copy, Debug, Default)]
pub(super) enum MeasureWindow {
    #[default]
    FirstMeasure,
    After {
        finished: Instant,
        delay:    Duration,
    },
}

impl MeasureWindow {
    pub(super) fn record(
        &mut self,
        finished: Instant,
        processor_time: Duration,
        limits: MeasureLimits,
    ) {
        *self = Self::After {
            finished,
            delay: limits.delay(processor_time),
        };
    }

    pub(super) fn remaining(self, now: Instant) -> Duration {
        match self {
            Self::FirstMeasure => Duration::ZERO,
            Self::After { finished, delay } => {
                delay.saturating_sub(now.saturating_duration_since(finished))
            },
        }
    }
}

/// Read the processor time of this thread in nanoseconds.
pub(super) fn processor_time() -> io::Result<Duration> {
    Duration::try_from(time::clock_gettime(ClockId::ThreadCPUTime)).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use std::time::Instant;

    use super::MeasureLimits;
    use super::MeasureWindow;

    #[test]
    fn the_next_measure_obeys_both_limits() -> anyhow::Result<()> {
        let limits = MeasureLimits::new(Duration::from_secs(10), 0.05)?;
        let now = Instant::now();
        for (cpu, wait, sum_wait) in [(0, 10, 0), (1, 20, 20), (15, 300, 300)] {
            let mut window = MeasureWindow::FirstMeasure;
            window.record(now, Duration::from_secs(cpu), limits);
            let before = now + Duration::from_secs(wait - 1);
            let due = now + Duration::from_secs(wait);
            assert_eq!(window.remaining(before), Duration::from_secs(1));
            assert!(window.remaining(due).is_zero());

            window.record(now, Duration::from_secs(cpu), limits.for_sum());
            assert_eq!(window.remaining(now), Duration::from_secs(sum_wait));
        }
        Ok(())
    }
}
