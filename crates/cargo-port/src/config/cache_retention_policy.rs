use crate::constants::BYTES_PER_GIB;
use crate::constants::BYTES_PER_KIB;
use crate::constants::BYTES_PER_MIB;

/// The retention policy and its normalized configuration text.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CacheRetentionPolicy {
    Unlimited { normalized: String },
    Limited { bytes: u64, normalized: String },
}

impl CacheRetentionPolicy {
    pub(crate) fn into_normalized(self) -> String {
        match self {
            Self::Unlimited { normalized } | Self::Limited { normalized, .. } => normalized,
        }
    }

    pub(super) fn into_limit(self) -> CacheRetentionLimit {
        match self {
            Self::Unlimited { .. } => CacheRetentionLimit::Unlimited,
            Self::Limited { bytes, .. } => CacheRetentionLimit::Bytes(bytes),
        }
    }
}

/// The byte limit for retained lint artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheRetentionLimit {
    Unlimited,
    Bytes(u64),
}

enum CacheSizeUnitResolution {
    Supported {
        canonical_label: &'static str,
        bytes_per_unit:  u64,
    },
    Unsupported,
}

fn normalize_cache_size_number(number: &str) -> Result<String, String> {
    let (whole_raw, fraction_raw) = number
        .split_once('.')
        .map_or((number, None), |(whole, fraction)| (whole, Some(fraction)));

    if whole_raw.is_empty() && fraction_raw.is_none() {
        return Err(format!("Invalid cache size quantity `{number}`"));
    }
    if !whole_raw.is_empty() && !whole_raw.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(format!("Invalid cache size quantity `{number}`"));
    }

    let whole = if whole_raw.is_empty() {
        "0"
    } else {
        whole_raw.trim_start_matches('0')
    };
    let whole = if whole.is_empty() { "0" } else { whole };

    let Some(fraction_raw) = fraction_raw else {
        return Ok(whole.to_string());
    };
    if !fraction_raw.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(format!("Invalid cache size quantity `{number}`"));
    }

    let fraction = fraction_raw.trim_end_matches('0');
    if fraction.is_empty() {
        Ok(whole.to_string())
    } else {
        Ok(format!("{whole}.{fraction}"))
    }
}

fn parse_cache_size_limit(number: &str, multiplier: u64) -> Result<CacheRetentionLimit, String> {
    let (whole_raw, fraction_raw) = number
        .split_once('.')
        .map_or((number, None), |(whole, fraction)| (whole, Some(fraction)));
    if whole_raw.is_empty() && fraction_raw.is_none() {
        return Err(format!("Invalid cache size quantity `{number}`"));
    }

    let whole = if whole_raw.is_empty() {
        0_u128
    } else {
        whole_raw
            .parse::<u128>()
            .map_err(|_| format!("Invalid cache size quantity `{number}`"))?
    };
    let multiplier = u128::from(multiplier);
    let whole_bytes = whole
        .checked_mul(multiplier)
        .ok_or_else(|| "Cache size is too large".to_string())?;

    let Some(fraction_raw) = fraction_raw else {
        return u64::try_from(whole_bytes)
            .map(CacheRetentionLimit::Bytes)
            .map_err(|_| "Cache size is too large".to_string());
    };
    if !fraction_raw.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(format!("Invalid cache size quantity `{number}`"));
    }
    if fraction_raw.is_empty() {
        return u64::try_from(whole_bytes)
            .map(CacheRetentionLimit::Bytes)
            .map_err(|_| "Cache size is too large".to_string());
    }

    let fraction = fraction_raw
        .parse::<u128>()
        .map_err(|_| format!("Invalid cache size quantity `{number}`"))?;
    let scale = 10_u128
        .checked_pow(u32::try_from(fraction_raw.len()).unwrap_or(u32::MAX))
        .ok_or_else(|| "Cache size is too large".to_string())?;
    let fraction_bytes = fraction
        .checked_mul(multiplier)
        .ok_or_else(|| "Cache size is too large".to_string())?
        .div_ceil(scale);
    let total = whole_bytes
        .checked_add(fraction_bytes)
        .ok_or_else(|| "Cache size is too large".to_string())?;

    if total == 0 {
        Ok(CacheRetentionLimit::Unlimited)
    } else {
        u64::try_from(total)
            .map(CacheRetentionLimit::Bytes)
            .map_err(|_| "Cache size is too large".to_string())
    }
}

fn canonical_cache_size_unit(unit: &str) -> CacheSizeUnitResolution {
    match unit.trim().to_ascii_lowercase().as_str() {
        "b" | "byte" | "bytes" => CacheSizeUnitResolution::Supported {
            canonical_label: "B",
            bytes_per_unit:  1,
        },
        "kib" | "kb" => CacheSizeUnitResolution::Supported {
            canonical_label: "KiB",
            bytes_per_unit:  BYTES_PER_KIB,
        },
        "mib" | "mb" => CacheSizeUnitResolution::Supported {
            canonical_label: "MiB",
            bytes_per_unit:  BYTES_PER_MIB,
        },
        "gib" | "gb" => CacheSizeUnitResolution::Supported {
            canonical_label: "GiB",
            bytes_per_unit:  BYTES_PER_GIB,
        },
        _ => CacheSizeUnitResolution::Unsupported,
    }
}

pub(crate) fn parse_cache_size(value: &str) -> Result<CacheRetentionPolicy, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("Cache size cannot be empty".to_string());
    }
    if trimmed.eq_ignore_ascii_case("unlimited") {
        return Ok(CacheRetentionPolicy::Unlimited {
            normalized: "unlimited".to_string(),
        });
    }
    if trimmed == "0" {
        return Ok(CacheRetentionPolicy::Unlimited {
            normalized: "0".to_string(),
        });
    }

    let split_at = trimmed
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(trimmed.len());
    let number = trimmed[..split_at].trim();
    let unit = trimmed[split_at..].trim();

    if number.is_empty() || unit.is_empty() {
        return Err(
            "Cache size must include a number and unit like `512 MiB` or `1.5 GiB`".to_string(),
        );
    }

    let CacheSizeUnitResolution::Supported {
        canonical_label,
        bytes_per_unit,
    } = canonical_cache_size_unit(unit)
    else {
        return Err(format!("Unsupported cache size unit `{unit}`"));
    };
    let normalized = format!(
        "{} {}",
        normalize_cache_size_number(number)?,
        canonical_label
    );
    match parse_cache_size_limit(number, bytes_per_unit)? {
        CacheRetentionLimit::Unlimited => Ok(CacheRetentionPolicy::Unlimited { normalized }),
        CacheRetentionLimit::Bytes(bytes) => {
            Ok(CacheRetentionPolicy::Limited { bytes, normalized })
        },
    }
}

#[cfg(test)]
mod tests {
    use super::CacheRetentionPolicy;
    use super::parse_cache_size;
    use crate::constants::BYTES_PER_GIB;

    #[test]
    fn parse_cache_size_accepts_decimal_binary_units() -> Result<(), String> {
        assert_eq!(
            parse_cache_size("1.5 GiB")?,
            CacheRetentionPolicy::Limited {
                bytes:      BYTES_PER_GIB + BYTES_PER_GIB / 2,
                normalized: "1.5 GiB".to_string(),
            }
        );
        Ok(())
    }

    #[test]
    fn parse_cache_size_accepts_unlimited_aliases() -> Result<(), String> {
        for value in ["unlimited", "0"] {
            assert_eq!(
                parse_cache_size(value)?,
                CacheRetentionPolicy::Unlimited {
                    normalized: value.to_string(),
                }
            );
        }
        Ok(())
    }

    #[test]
    fn parse_cache_size_preserves_zero_quantity_limits() -> Result<(), String> {
        for value in ["0 B", "0. B", ". B"] {
            assert_eq!(
                parse_cache_size(value)?,
                CacheRetentionPolicy::Limited {
                    bytes:      0,
                    normalized: "0 B".to_string(),
                },
                "{value}"
            );
        }
        assert_eq!(
            parse_cache_size("0.0 B")?,
            CacheRetentionPolicy::Unlimited {
                normalized: "0 B".to_string(),
            }
        );
        Ok(())
    }
}
