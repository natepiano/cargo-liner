//! Constants for an app's configuration directory: the names of the
//! files in it, the `[appearance]` default no app overrides, and the
//! values the framework's `[tiles]` keys take.

use super::tile_fill::TileFill;

// `CONFIG_FILENAME`, `KEYMAP_FILENAME`, and `THEMES_DIRNAME` name configuration files and
// directories.
/// Default file name for the configuration that [`super::LoadedConfig`] reads at startup and saves.
pub const CONFIG_FILENAME: &str = "config.toml";
/// Keymap overrides loaded by [`crate::KeymapBuilder::load_toml`].
pub(super) const KEYMAP_FILENAME: &str = "keymap.toml";
/// Per-user theme directory scanned by
/// [`crate::ThemeRegistry::from_dir_with_builtins`].
pub(super) const THEMES_DIRNAME: &str = "themes";

// `DEFAULT_APPEARANCE_MODE` supplies the common appearance default.
/// The `appearance.mode` default: follow the terminal's own appearance.
pub(super) const DEFAULT_APPEARANCE_MODE: &str = "auto";

// `DEFAULT_INITIAL_ROWS`, `MAX_INITIAL_ROWS`, and `TILE_FILLS` configure tile steppers.
/// `tiles.initial_rows` default: rows the grid grows to in a single
/// column before it starts arranging itself into a square.
pub(super) const DEFAULT_INITIAL_ROWS: usize = 4;
/// Ceiling the settings stepper walks `tiles.initial_rows` up to.
pub(super) const MAX_INITIAL_ROWS: usize = 8;
/// Values `tiles.fill` steps through, in stepper order.
pub(super) const TILE_FILLS: [TileFill; 2] = [TileFill::AddNew, TileFill::Redistribute];
