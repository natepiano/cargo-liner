use std::sync::Arc;

use tui_pane::Appearance;
use tui_pane::BackdropPolicy;
use tui_pane::FrameBackdrop;
use tui_pane::TerminalAppearance;
use tui_pane::resolve_frame_backdrop;

use crate::config::Transparency;
use crate::tui::app::App;
use crate::tui::startup_services::StartupEffect;
use crate::tui::theme_roles;

impl App {
    /// Per-tick check for changes under the user themes directory.
    /// On a detected change, re-scan, build a fresh registry, swap
    /// it into `tui_pane`'s `THEME_STATE`, and surface a summary
    /// toast. Persistent parse-error toasts are dismissed when the
    /// next reload succeeds with zero failures, matching the keymap
    /// diagnostics flow.
    pub(in crate::tui) fn maybe_reload_themes_from_disk(&mut self) {
        if self.themes.take_change().is_none() {
            return;
        }
        let effect = self.startup_services.theme_directory_effect();
        self.startup_services.record_theme_directory(effect);
        if effect == StartupEffect::Suppressed {
            return;
        }
        let mut registry = tui_pane::ThemeRegistry::from_dir_with_builtins(
            self.themes.dir(),
            crate::themes::builtins(),
        );
        theme_roles::apply_role_defaults_to_registry(&mut registry);
        let status = registry.status().clone();
        let total = registry.len();
        self.startup_services.replace_theme_registry(registry);
        self.themes
            .report_registry(&mut self.framework.toasts, total, &status);
    }
    /// Resolve the active theme from the current config + cached OS
    /// appearance and publish it via [`tui_pane::set_active_theme`].
    ///
    /// Called from two places:
    /// 1. `apply_config` when the `[appearance]` section changed.
    /// 2. The [`crate::scan::BackgroundMsg::AppearanceChanged`] handler when the OS appearance
    ///    flips (Phase 5).
    ///
    /// On miss (configured id absent from the registry), surfaces a
    /// persistent "Theme not found" toast and stashes its id on
    /// `themes.miss_toast_id` so the next clean resolve dismisses it.
    /// An invalid `mode` string surfaces a timed toast separately.
    pub(super) fn resolve_and_apply_active_theme(&mut self) {
        let effect = self.startup_services.process_globals_effect();
        if effect == StartupEffect::Suppressed {
            self.startup_services.record_process_globals(effect);
            self.themes.set_frame_background(None);
            return;
        }
        let registry = tui_pane::registry();
        let appearance_cfg = &self.config.current().appearance;
        let resolved = registry.resolve_active(
            &appearance_cfg.mode,
            &appearance_cfg.light_theme,
            &appearance_cfg.dark_theme,
            self.themes.os_appearance(),
        );
        let transparency = appearance_cfg.transparent;
        let policy = match transparency {
            Transparency::Transparent => BackdropPolicy::TransparentWhenCompatible,
            Transparency::Opaque => BackdropPolicy::Solid,
        };
        let terminal = self.themes.terminal_appearance().map_or(
            TerminalAppearance::Unavailable,
            TerminalAppearance::Detected,
        );
        let backdrop = resolve_frame_backdrop(
            policy,
            terminal,
            resolved.appearance,
            resolved.theme.text.bg_focus.color,
        );
        self.themes.set_frame_background(match backdrop {
            FrameBackdrop::Transparent => None,
            FrameBackdrop::Fill(color) => Some(color),
        });
        let mut active_theme = (*resolved.theme).clone();
        theme_roles::apply_role_defaults_to_theme(&mut active_theme, None, resolved.appearance);
        self.startup_services.publish_active_theme(
            Arc::new(active_theme),
            self.config.current().appearance.focused_pane_tint.into(),
            transparency.into(),
        );

        self.themes
            .report_resolution(&mut self.framework.toasts, resolved);
    }

    /// Record the terminal's detected background appearance and re-resolve
    /// the active theme so the backdrop decision reflects it. Called once
    /// at startup after the OSC 11 probe, before the input thread starts.
    pub(in crate::tui) fn set_terminal_appearance(&mut self, appearance: Option<Appearance>) {
        self.themes.set_terminal_appearance(appearance);
        self.resolve_and_apply_active_theme();
    }
}
