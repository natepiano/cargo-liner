use std::num::NonZeroU64;
use std::num::NonZeroUsize;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use super::CacheRetentionPolicy;
use super::configuration_defaults;
use super::parse_cache_size;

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
    fn default() -> Self { configuration_defaults::load() }
}
