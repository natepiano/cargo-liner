use serde::Serialize;

use crate::config::ScrollDirection;

/// Mouse input settings.
#[derive(Clone, Debug, PartialEq, Eq, confique::Config, Serialize)]
pub struct MouseConfig {
    /// Whether to invert mouse scroll direction.
    #[config(default = true)]
    pub invert_scroll: ScrollDirection,
}

impl Default for MouseConfig {
    fn default() -> Self {
        Self {
            invert_scroll: ScrollDirection::Inverted,
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use crate::config::CargoPortConfig;
    use crate::config::ScrollDirection;

    #[test]
    fn bool_enums_from_toml() {
        let table = toml::from_str("[mouse]\ninvert_scroll = false").expect("table");
        let cargo_port_config =
            CargoPortConfig::from_table(&table).expect("bool enums should parse");
        assert_eq!(
            cargo_port_config.mouse.invert_scroll,
            ScrollDirection::Normal
        );
    }
}
