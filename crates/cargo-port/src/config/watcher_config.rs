use std::num::NonZeroU64;
use std::num::NonZeroUsize;
use std::time::Duration;

use serde::Serialize;

use super::support;

/// File watcher scheduling and worker limits. All values must be positive.
#[derive(Clone, Debug, PartialEq, Eq, confique::Config, Serialize)]
pub struct WatcherConfig {
    /// Quiet time before recalculating after filesystem changes, in milliseconds.
    #[config(default = 500)]
    pub(crate) debounce_ms:      NonZeroU64,
    /// Maximum delay before recalculating during continuous changes, in milliseconds.
    #[config(default = 1000)]
    pub(crate) max_wait_ms:      NonZeroU64,
    /// Settling time for new project directories, in milliseconds.
    #[config(default = 2000)]
    new_project_debounce_ms:     NonZeroU64,
    /// Interval between watcher timer checks, in milliseconds.
    #[config(default = 500)]
    poll_interval_ms:            NonZeroU64,
    /// Maximum simultaneous watcher disk walks.
    #[config(default = 2)]
    pub(crate) disk_concurrency: NonZeroUsize,
    /// Maximum simultaneous watcher Git probes.
    #[config(default = 2)]
    pub(crate) git_concurrency:  NonZeroUsize,
}

impl WatcherConfig {
    pub(crate) const fn debounce(&self) -> Duration {
        Duration::from_millis(self.debounce_ms.get())
    }
    pub(crate) const fn max_wait(&self) -> Duration {
        Duration::from_millis(self.max_wait_ms.get())
    }
    pub(crate) const fn new_project_debounce(&self) -> Duration {
        Duration::from_millis(self.new_project_debounce_ms.get())
    }
    pub(crate) const fn poll_interval(&self) -> Duration {
        Duration::from_millis(self.poll_interval_ms.get())
    }
}

impl Default for WatcherConfig {
    fn default() -> Self { support::load() }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use toml::Table;

    use crate::config::CargoPortConfig;

    #[test]
    fn operational_config_rejects_zero_workers_and_timing() {
        for key in [
            "debounce_ms",
            "max_wait_ms",
            "new_project_debounce_ms",
            "poll_interval_ms",
            "disk_concurrency",
            "git_concurrency",
        ] {
            let table: Table =
                toml::from_str(&format!("[watcher]\n{key} = 0")).expect("zero fixture");
            assert!(
                CargoPortConfig::from_table(&table).is_err(),
                "watcher.{key} must reject zero"
            );
        }
    }
}
