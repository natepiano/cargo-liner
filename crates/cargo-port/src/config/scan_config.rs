use std::num::NonZeroU64;
use std::num::NonZeroUsize;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use super::CacheRetentionPolicy;
use super::parse_cache_size;
use super::support;

/// A finite storage threshold, parsed with the shared cache-size grammar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StorageFreeSpaceThreshold {
    bytes:      u64,
    normalized: String,
}

impl StorageFreeSpaceThreshold {
    pub(crate) const fn bytes(&self) -> u64 { self.bytes }
}

impl<'de> Deserialize<'de> for StorageFreeSpaceThreshold {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        match parse_cache_size(&value).map_err(serde::de::Error::custom)? {
            CacheRetentionPolicy::Limited { bytes, normalized } => Ok(Self { bytes, normalized }),
            CacheRetentionPolicy::Unlimited { .. } => Err(serde::de::Error::custom(
                "storage free-space thresholds must be finite sizes with units",
            )),
        }
    }
}

impl Serialize for StorageFreeSpaceThreshold {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.normalized)
    }
}

/// Scan worker limits, metadata timing and storage headroom policy.
#[derive(Clone, Debug, PartialEq, Eq, confique::Config, Serialize)]
pub struct ScanConfig {
    /// Maximum simultaneous scan disk walks. Must be positive.
    #[config(default = 6)]
    pub(crate) disk_concurrency:     NonZeroUsize,
    /// Maximum simultaneous cargo metadata jobs. Must be positive.
    #[config(default = 4)]
    pub(crate) metadata_concurrency: NonZeroUsize,
    /// Wall-clock timeout for cargo metadata, in seconds. Must be positive.
    #[config(default = 10)]
    metadata_timeout_secs:           NonZeroU64,
    /// Free space above which storage headroom is ample. Finite size with units.
    #[config(default = "100 GiB")]
    pub(crate) storage_ample_free:   StorageFreeSpaceThreshold,
    /// Free space below which storage headroom is critical. Must be below `storage_ample_free`.
    #[config(default = "50 GiB")]
    pub(crate) storage_low_free:     StorageFreeSpaceThreshold,
}

impl ScanConfig {
    pub(crate) const fn metadata_timeout(&self) -> Duration {
        Duration::from_secs(self.metadata_timeout_secs.get())
    }

    pub(super) fn validate_storage_thresholds(&self) -> Result<(), String> {
        if self.storage_low_free.bytes >= self.storage_ample_free.bytes {
            return Err("scan.storage_low_free must be below scan.storage_ample_free".to_string());
        }
        Ok(())
    }
}

impl Default for ScanConfig {
    fn default() -> Self { support::load() }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use toml::Table;
    use toml::Value;

    use crate::config::CacheRetentionPolicy;
    use crate::config::CargoPortConfig;
    use crate::config::ScanConfig;

    #[test]
    fn operational_config_rejects_inverted_storage_thresholds() {
        let defaults = ScanConfig::default();
        let ample = defaults.storage_ample_free.bytes();
        for low in [ample, ample + 1] {
            let table: Table = toml::from_str(&format!(
                "[scan]\nstorage_ample_free = \"{ample} B\"\nstorage_low_free = \"{low} B\""
            ))
            .expect("threshold fixture");
            let error = CargoPortConfig::from_table(&table).expect_err("inverted thresholds");
            assert!(error.contains("scan.storage_low_free"), "{error}");
            assert!(error.contains("scan.storage_ample_free"), "{error}");
        }
    }

    #[test]
    fn operational_config_sizes_reuse_cache_units_and_reject_unbounded_values() {
        let defaults = CargoPortConfig::default();
        let mut table: Table =
            toml::from_str(&toml::to_string(&defaults).expect("defaults")).expect("table");
        let configured = format!(
            "{} mib",
            defaults.scan.storage_ample_free.bytes() / crate::constants::BYTES_PER_MIB
        );
        table["scan"]["storage_ample_free"] = Value::String(configured.clone());
        let loaded = CargoPortConfig::from_table(&table).expect("shared unit grammar");
        let normalized = configured.replace("mib", "MiB");
        assert_eq!(
            super::parse_cache_size(&configured).expect("cache grammar"),
            CacheRetentionPolicy::Limited {
                bytes:      loaded.scan.storage_ample_free.bytes(),
                normalized: normalized.clone(),
            }
        );
        assert_eq!(
            toml::Value::try_from(&loaded.scan).expect("serialize scan")["storage_ample_free"]
                .as_str(),
            Some(normalized.as_str())
        );
        for invalid in ["unlimited", "0", "not a size"] {
            table["scan"]["storage_ample_free"] = Value::String(invalid.to_string());
            assert!(CargoPortConfig::from_table(&table).is_err(), "{invalid}");
        }
    }

    #[test]
    fn operational_config_rejects_zero_workers_and_timing() {
        for key in [
            "disk_concurrency",
            "metadata_concurrency",
            "metadata_timeout_secs",
        ] {
            let table: Table = toml::from_str(&format!("[scan]\n{key} = 0")).expect("zero fixture");
            assert!(
                CargoPortConfig::from_table(&table).is_err(),
                "scan.{key} must reject zero"
            );
        }
    }
}
