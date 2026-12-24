use serde::Serialize;

use crate::config::FocusedPaneTint;
use crate::config::Transparency;
use crate::constants::DEFAULT_APPEARANCE_MODE;
use crate::constants::DEFAULT_DARK_THEME;
use crate::constants::DEFAULT_LIGHT_THEME;

/// Theme selection and OS appearance tracking.
///
/// `mode` selects between three resolution strategies:
/// - `"auto"`: follow the OS light/dark setting (Phase 5 plugs OS state in; until then `auto`
///   behaves identically to `"dark"`).
/// - `"light"`: always use `light_theme` regardless of OS state.
/// - `"dark"`: always use `dark_theme` regardless of OS state.
///
/// `light_theme` and `dark_theme` are theme ids (display names) looked up
/// in [`tui_pane::ThemeRegistry`]. Unknown names fall back to the
/// compiled-in built-ins with a toast naming the missing id.
#[derive(Clone, Debug, PartialEq, Eq, confique::Config, Serialize)]
pub struct AppearanceConfig {
    /// Theme appearance mode: `"auto"`, `"light"`, or `"dark"`.
    #[config(default = "dark")]
    pub mode:              String,
    /// Theme name to use when the resolved appearance is light.
    #[config(default = "Default Light")]
    pub light_theme:       String,
    /// Theme name to use when the resolved appearance is dark.
    #[config(default = "Default Dark")]
    pub dark_theme:        String,
    /// Controls whether the focused pane gets a subtle background tint so it
    /// lifts away from neighbouring panes. Disabling it keeps every pane drawn
    /// against the terminal's native background (preserves iTerm2 /
    /// window-level transparency).
    #[config(default = true)]
    pub focused_pane_tint: FocusedPaneTint,
    /// Leaves the main screen transparent: nothing paints a background
    /// under it, the focused-pane tint included, so a transparent
    /// terminal window shows the desktop behind every cell. `false`
    /// paints it solid in the theme's ground.
    #[config(default = true)]
    pub transparent:       Transparency,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            mode:              DEFAULT_APPEARANCE_MODE.to_string(),
            light_theme:       DEFAULT_LIGHT_THEME.to_string(),
            dark_theme:        DEFAULT_DARK_THEME.to_string(),
            focused_pane_tint: FocusedPaneTint::Enabled,
            transparent:       Transparency::Transparent,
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
    use crate::config::FocusedPaneTint;

    #[test]
    fn bool_enums_from_toml() {
        let table = toml::from_str("[appearance]\nfocused_pane_tint = false").expect("table");
        let cargo_port_config =
            CargoPortConfig::from_table(&table).expect("bool enums should parse");
        assert_eq!(
            cargo_port_config.appearance.focused_pane_tint,
            FocusedPaneTint::Disabled
        );
    }
}
