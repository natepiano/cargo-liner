use crate::cache_paths;
use crate::config;
use crate::project::AbsolutePath;

/// Resolve the app cache root from the last valid configuration that `config::active_config`
/// returns.
pub(crate) fn app_cache_root() -> AbsolutePath {
    let cargo_port_config = config::active_config();
    cache_paths::configured_app_cache_root_for(&cargo_port_config)
}
