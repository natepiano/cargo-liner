//! Runtime-swappable theme system.
//!
//! A [`Theme`] is a grouped set of [`StyleSpec`] values consumed by the
//! render layer. The active theme lives behind a global
//! `OnceLock<ThemeState>` and is read via [`theme()`]. The main render
//! loop snapshots the active theme into a per-frame `Arc<Theme>` so
//! every cell of one frame sees one consistent palette.
//!
//! Theme *content* belongs to the client app, not to this crate. An
//! app compiles in its own variants and seeds a [`ThemeRegistry`] with
//! them; the only palette defined here is [`fallback_theme`], reached
//! when the registry has nothing that applies.

mod accessors;
mod backdrop;
mod blend;
mod constants;
mod fallback;
mod loader;
mod poller;
mod registry;
mod resolver;
mod runtime;
mod spec;
mod state;
mod watch;

use std::collections::BTreeMap;

use ratatui::style::Color;
use serde::Deserialize;

pub use self::accessors::accent_color;
pub use self::accessors::active_border_color;
pub use self::accessors::active_focus_color;
pub use self::accessors::dim_value_color;
pub use self::accessors::error_color;
pub use self::accessors::finder_match_bg;
pub use self::accessors::hover_focus_color;
pub use self::accessors::inactive_border_color;
pub use self::accessors::inactive_title_color;
pub use self::accessors::inline_error_color;
pub use self::accessors::label_color;
pub use self::accessors::on_error_color;
pub use self::accessors::remembered_focus_color;
pub use self::accessors::role_color;
pub use self::accessors::role_spec;
pub use self::accessors::role_style;
pub use self::accessors::secondary_text_color;
pub use self::accessors::status_bar_color;
pub use self::accessors::success_color;
pub use self::accessors::text_default;
pub use self::accessors::title_color;
pub use self::accessors::warning_color;
pub use self::backdrop::BackdropPolicy;
pub use self::backdrop::FrameBackdrop;
pub use self::backdrop::TerminalAppearance;
pub use self::backdrop::resolve_frame_backdrop;
pub(crate) use self::blend::BlendRounding;
pub use self::blend::blend_color;
pub(crate) use self::blend::blend_color_with_rounding;
pub use self::blend::color_distance;
pub use self::blend::contrast_ratio;
pub use self::constants::DIM_VALUE_ROLE;
pub use self::fallback::fallback_theme;
pub use self::loader::ThemeSource;
pub use self::poller::spawn_appearance_poller;
pub use self::poller::spawn_appearance_watcher;
pub use self::registry::RegisterOutcome;
pub use self::registry::RegistryStatus;
pub use self::registry::ThemeId;
pub use self::registry::ThemeLoadError;
pub use self::registry::ThemeRegistry;
pub use self::registry::ThemeVariant;
pub use self::resolver::AppearanceMode;
pub use self::resolver::ResolvedTheme;
pub(crate) use self::resolver::resolution_notice;
pub use self::runtime::ThemeRuntime;
pub use self::spec::Modifiers;
pub use self::spec::StyleSpec;
pub use self::state::BackgroundTransparency;
pub use self::state::FocusedPaneTint;
pub(crate) use self::state::RememberedAppearance;
pub use self::state::ThemeState;
pub use self::state::apply_system_appearance;
pub use self::state::ensure_theme_state_installed;
pub use self::state::focused_pane_tint_enabled;
pub use self::state::install_theme_state;
pub use self::state::registry;
pub(crate) use self::state::remembered_system_appearance;
pub use self::state::replace_registry;
pub use self::state::set_active_theme;
pub use self::state::set_focused_pane_tint;
pub use self::state::set_transparent_background;
pub use self::state::theme;
pub use self::state::transparent_background;
pub use self::watch::ThemesWatch;

/// Light vs dark variant target. Identifies which slot in a
/// `(light_theme, dark_theme)` config pair a variant fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// Variant designed for light terminals.
    Light,
    /// Variant designed for dark terminals.
    Dark,
}

/// Pane borders and titles (focused vs unfocused).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PaneChromeTheme {
    /// Border of the currently focused pane, in an app that draws each
    /// pane its own box.
    ///
    /// Only [`PaneBorders::Separate`] reads it. Where neighbours share
    /// a border cell there is no side of it to light, so an app laying
    /// its panes out that way leaves every line the one shade.
    ///
    /// Absent from a theme file, the focused border takes the focused
    /// title's colour, so a theme written before this key existed still
    /// marks focus rather than losing it.
    ///
    /// [`PaneBorders::Separate`]: crate::PaneBorders::Separate
    #[serde(default)]
    pub active_border:   Option<StyleSpec>,
    /// Border of unfocused panes, and of every pane in an app whose
    /// neighbours share their border cells.
    pub inactive_border: StyleSpec,
    /// Title of the currently focused pane.
    pub active_title:    StyleSpec,
    /// Title of unfocused panes.
    pub inactive_title:  StyleSpec,
}

/// Row-highlight states for focused / hovered / remembered selection.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FocusTheme {
    /// Background of the currently focused row.
    pub active:     StyleSpec,
    /// Background of the row currently under the mouse.
    pub hover:      StyleSpec,
    /// Background of the row that held focus before the pane lost focus.
    pub remembered: StyleSpec,
}

/// Semantic accents: success, error, warning, accent text, labels.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SemanticTheme {
    /// Spinners, shortcut hints, finder cursor.
    pub accent:       StyleSpec,
    /// Error text, failure icons, error backgrounds.
    pub error:        StyleSpec,
    /// Foreground for text drawn on the error background.
    #[serde(default = "default_on_error")]
    pub on_error:     StyleSpec,
    /// Inline errors on selected settings rows (where `error` would
    /// clash with the selection highlight background).
    pub inline_error: StyleSpec,
    /// Clean / passed / synced states.
    pub success:      StyleSpec,
    /// Field labels, stat labels, countdowns, hints, chevrons.
    pub label:        StyleSpec,
    /// Cautionary text — service unavailability placeholders, pending
    /// data that depends on an unreachable service. Distinct from
    /// `error` (which means "the operation failed") — `warning` means
    /// "this is degraded but recoverable."
    pub warning:      StyleSpec,
}

const fn default_on_error() -> StyleSpec { StyleSpec::from_color(Color::White) }

/// Foreground text styles (default, secondary, dim, bright, focus bg).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct TextTheme {
    /// Universal "regular foreground" text.
    pub default:   StyleSpec,
    /// Dim secondary text (shortcut descriptions, scan progress).
    pub secondary: StyleSpec,
    /// Faded text one step below `secondary`.
    pub dim:       StyleSpec,
    /// Bright accent text (matches `semantic.accent` in built-ins).
    pub bright:    StyleSpec,
    /// Background under high-contrast focus text.
    pub bg_focus:  StyleSpec,
}

/// Status-bar background.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct StatusTheme {
    /// Bottom status bar background.
    pub bar: StyleSpec,
}

/// Finder overlay styles.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FinderTheme {
    /// Background tint on fuzzy-matched characters.
    pub match_bg: StyleSpec,
}

/// Three stops of the per-row disk-usage gradient.
///
/// The interpolation math (low→mid→high via `mul_add` against each
/// row's percentile) stays in code; only `.color` is consumed by the
/// gradient. Modifiers on these specs are ignored.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DiskUsageTheme {
    /// Smallest disk-usage rows. Default dark: green.
    pub low:  StyleSpec,
    /// Mid-percentile rows. Default dark: white. Default light: a
    /// neutral gray (white-on-white is invisible).
    pub mid:  StyleSpec,
    /// Largest disk-usage rows. Default dark: red.
    pub high: StyleSpec,
}

/// Complete palette consumed by the render layer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Theme {
    /// Pane borders and titles.
    pub pane_chrome: PaneChromeTheme,
    /// Row-highlight states.
    pub focus:       FocusTheme,
    /// Semantic accents.
    pub semantic:    SemanticTheme,
    /// Foreground text styles.
    pub text:        TextTheme,
    /// Status bar and accents.
    pub status:      StatusTheme,
    /// Finder overlay styles.
    pub finder:      FinderTheme,
    /// Per-row disk-usage gradient stops.
    pub disk_usage:  DiskUsageTheme,
    /// Client-defined style roles keyed by app-owned names.
    pub roles:       BTreeMap<String, StyleSpec>,
}

/// Wrapper accepted by the Phase 1 roundtrip test.
///
/// A family file holds one or more variants. Phase 2 will widen the
/// registry around this (overrides, ids, error reporting); Phase 1
/// uses it only to parse the starter templates and assert they match
/// the Rust constructors.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeFamily {
    /// Schema version. Phase 1 only accepts `1`.
    pub schema:   u32,
    /// Family display name.
    pub name:     String,
    /// One or more named variants.
    pub variants: Vec<ThemeVariantFile>,
}

/// Single variant inside a [`ThemeFamily`] TOML file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeVariantFile {
    /// Unique variant name.
    pub name:        String,
    /// Light or dark target.
    pub appearance:  Appearance,
    /// Pane borders and titles.
    pub pane_chrome: PaneChromeTheme,
    /// Row-highlight states.
    pub focus:       FocusTheme,
    /// Semantic accents.
    pub semantic:    SemanticTheme,
    /// Foreground text styles.
    pub text:        TextTheme,
    /// Status bar and accents.
    pub status:      StatusTheme,
    /// Finder overlay styles.
    pub finder:      FinderTheme,
    /// Per-row disk-usage gradient stops.
    pub disk_usage:  DiskUsageTheme,
    /// Client-defined style roles keyed by app-owned names.
    pub roles:       BTreeMap<String, StyleSpec>,
}

impl ThemeVariantFile {
    /// Convert a parsed variant to its [`Theme`] (drops the name and
    /// appearance fields the registry uses separately).
    #[must_use]
    pub fn into_theme(self) -> Theme {
        Theme {
            pane_chrome: self.pane_chrome,
            focus:       self.focus,
            semantic:    self.semantic,
            text:        self.text,
            status:      self.status,
            finder:      self.finder,
            disk_usage:  self.disk_usage,
            roles:       self.roles,
        }
    }
}
