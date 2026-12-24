use serde::Serialize;

use crate::constants::DEFAULT_CPU_POLL_MS;
use crate::constants::DEFAULT_LOW_CPU_UTILIZATION_MAX_PERCENT;
use crate::constants::DEFAULT_MEDIUM_CPU_UTILIZATION_MAX_PERCENT;
use crate::constants::MIN_CPU_POLL_MS;

/// CPU meter settings for the TUI host metrics pane.
#[derive(Clone, Debug, PartialEq, Eq, confique::Config, Serialize)]
pub struct CpuConfig {
    /// How often to refresh CPU utilization values in milliseconds.
    #[config(default = 1000)]
    pub poll_ms: u64,

    /// Upper bound for the low CPU utilization band.
    #[config(default = 60)]
    pub low_utilization_max_percent: u8,

    /// Upper bound for the medium CPU utilization band.
    #[config(default = 85)]
    pub medium_utilization_max_percent: u8,
}

impl CpuConfig {
    pub(super) fn normalize(&mut self) {
        self.poll_ms = self.poll_ms.max(MIN_CPU_POLL_MS);
        self.low_utilization_max_percent = self.low_utilization_max_percent.min(100);
        self.medium_utilization_max_percent = self
            .medium_utilization_max_percent
            .max(self.low_utilization_max_percent)
            .min(100);
    }
}

impl Default for CpuConfig {
    fn default() -> Self {
        Self {
            poll_ms:                        DEFAULT_CPU_POLL_MS,
            low_utilization_max_percent:    DEFAULT_LOW_CPU_UTILIZATION_MAX_PERCENT,
            medium_utilization_max_percent: DEFAULT_MEDIUM_CPU_UTILIZATION_MAX_PERCENT,
        }
    }
}
