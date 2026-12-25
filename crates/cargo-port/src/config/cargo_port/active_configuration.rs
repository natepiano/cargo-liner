use std::sync::OnceLock;
use std::sync::RwLock;

use super::CargoPortConfig;

fn active_config_cell() -> &'static RwLock<CargoPortConfig> {
    static ACTIVE_CONFIG: OnceLock<RwLock<CargoPortConfig>> = OnceLock::new();
    ACTIVE_CONFIG.get_or_init(|| RwLock::new(CargoPortConfig::default()))
}

pub(crate) fn active_config() -> CargoPortConfig {
    active_config_cell().read().map_or_else(
        |_| CargoPortConfig::default(),
        |cargo_port_config| cargo_port_config.clone(),
    )
}

pub(crate) fn set_active_config(cargo_port_config: &CargoPortConfig) {
    if let Ok(mut active_cargo_port_config) = active_config_cell().write() {
        *active_cargo_port_config = cargo_port_config
            .clone()
            .normalize_config()
            .unwrap_or_else(|_| cargo_port_config.clone());
    }
}
