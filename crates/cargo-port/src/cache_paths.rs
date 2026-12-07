use crate::config;
use crate::config::CargoPortConfig;
use crate::constants::APP_NAME;
use crate::project::AbsolutePath;

/// Default app-owned cache root under the platform cache directory.
pub(crate) fn default_app_cache_root() -> AbsolutePath {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(APP_NAME)
        .into()
}

/// Resolve the configured cache root for a given `CargoPortConfig`.
pub(crate) fn configured_app_cache_root_for(cargo_port_config: &CargoPortConfig) -> AbsolutePath {
    if cargo_port_config.cache.root.is_empty() {
        return default_app_cache_root();
    }

    AbsolutePath::resolve_no_canonicalize(&cargo_port_config.cache.root, &default_app_cache_root())
}

/// Resolve the active app cache root from the process' last good config.
pub(crate) fn app_cache_root() -> AbsolutePath {
    let cargo_port_config = config::active_config();
    configured_app_cache_root_for(&cargo_port_config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_root_is_app_scoped() {
        let root = default_app_cache_root();
        assert_eq!(root.file_name().and_then(|n| n.to_str()), Some(APP_NAME));
    }

    #[test]
    fn empty_cache_root_uses_default() {
        let cargo_port_config = CargoPortConfig::default();
        assert_eq!(
            configured_app_cache_root_for(&cargo_port_config),
            default_app_cache_root()
        );
    }

    #[test]
    fn relative_cache_root_extends_default_root() {
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = "custom-cache".to_string();

        assert_eq!(
            configured_app_cache_root_for(&cargo_port_config),
            default_app_cache_root().join("custom-cache")
        );
    }

    #[test]
    fn absolute_cache_root_replaces_default_root() {
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = "/tmp/cargo-port-cache".to_string();

        assert_eq!(
            configured_app_cache_root_for(&cargo_port_config),
            AbsolutePath::from("/tmp/cargo-port-cache")
        );
    }
}
