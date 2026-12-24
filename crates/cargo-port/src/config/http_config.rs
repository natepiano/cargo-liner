use std::num::NonZeroU64;
use std::time::Duration;

use serde::Serialize;

use super::support;

/// HTTP request timing and recovery probes. All values must be positive.
#[derive(Clone, Debug, PartialEq, Eq, confique::Config, Serialize)]
#[expect(
    clippy::struct_field_names,
    reason = "raw numeric unit suffixes mirror stable file keys (avoid-repeated-field-affixes exceptions)"
)]
pub struct HttpConfig {
    /// Request timeout, in seconds.
    #[config(default = 5)]
    timeout_secs:           NonZeroU64,
    /// Recovery probe timeout and interval between retries, in seconds.
    #[config(default = 1)]
    retry_secs:             NonZeroU64,
    /// Delay before confirming an unreachable service, in seconds.
    #[config(default = 3)]
    unavailable_grace_secs: NonZeroU64,
}

impl HttpConfig {
    pub(crate) const fn timeout(&self) -> Duration { Duration::from_secs(self.timeout_secs.get()) }
    pub(crate) const fn retry(&self) -> Duration { Duration::from_secs(self.retry_secs.get()) }
    pub(crate) const fn unavailable_grace(&self) -> Duration {
        Duration::from_secs(self.unavailable_grace_secs.get())
    }
}

impl Default for HttpConfig {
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
        for key in ["timeout_secs", "retry_secs", "unavailable_grace_secs"] {
            let table: Table = toml::from_str(&format!("[http]\n{key} = 0")).expect("zero fixture");
            assert!(
                CargoPortConfig::from_table(&table).is_err(),
                "http.{key} must reject zero"
            );
        }
    }
}
