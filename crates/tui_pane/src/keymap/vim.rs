//! `VimMode`: builder-time flag controlling whether vim navigation
//! extras are appended to the keymap.

use serde::Deserialize;
use serde::Serialize;

/// Whether vim-mode extras (`h` / `j` / `k` / `l` navigation and each
/// pane's `vim_extras()`) are appended to the keymap at build time.
///
/// Inert flag in this module — the `KeymapBuilder` consumes it to
/// apply the extras after TOML overlay (so the user's `[navigation]`
/// table replacement does not disable vim-mode).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum VimMode {
    /// Vim navigation extras are not applied. The default.
    #[default]
    Disabled,
    /// Append vim navigation extras (`h` / `j` / `k` / `l` to the four
    /// nav directions, plus each pane's `vim_extras()`) after TOML
    /// overlay.
    Enabled,
}

impl From<bool> for VimMode {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

impl From<VimMode> for bool {
    fn from(mode: VimMode) -> Self { matches!(mode, VimMode::Enabled) }
}

#[cfg(test)]
mod tests {
    use super::VimMode;

    #[test]
    fn default_is_disabled() {
        assert_eq!(VimMode::default(), VimMode::Disabled);
    }
}
