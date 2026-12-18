//! Runtime bookkeeping for an app's theme machinery.
//!
//! Holds the [`ThemesWatch`] for the user themes directory, the two
//! diagnostic-toast id slots used to dismiss "themes failed to load"
//! and "theme not found" toasts when the next reload/resolve clears
//! them, and the last OS [`Appearance`] reported by
//! [`crate::spawn_appearance_poller`].

use std::fmt::Write as _;
use std::path::Path;
use std::path::PathBuf;

use ratatui::style::Color;

use super::Appearance;
use super::RegistryStatus;
use super::ResolvedTheme;
use super::ThemesWatch;
use crate::AppContext;
use crate::ToastActivation;
use crate::ToastStyle::Error;
use crate::Toasts;
use crate::toasts::ToastId;

/// Per-app theme runtime state — watch handle, two dismissable
/// toast-id slots, and last OS appearance.
pub struct ThemeRuntime {
    watch:               ThemesWatch,
    /// Toast id for the persistent "Themes reload errors" toast
    /// (parse failures under `themes/*.toml`). Dismissed when the
    /// next reload succeeds with zero failures.
    diagnostics_id:      Option<ToastId>,
    /// Toast id for the persistent "Theme not found" toast emitted
    /// when the configured theme name is absent from the registry.
    /// Dismissed when the next resolve hits.
    miss_toast_id:       Option<ToastId>,
    /// Last OS appearance reported by the appearance poller. `None`
    /// until the poller emits its first event, or always `None` on
    /// platforms where detection fails.
    os_appearance:       Option<Appearance>,
    /// Light/dark appearance of the terminal's actual background, probed
    /// once at startup via an OSC 11 query. `None` when the terminal
    /// didn't answer. Compared against the resolved theme appearance to
    /// decide whether the active theme matches what it's drawing on.
    terminal_appearance: Option<Appearance>,
    /// Backdrop color to fill behind every pane, or `None` to leave the
    /// terminal background showing through. Set when the resolved theme
    /// appearance disagrees with `terminal_appearance` (e.g. a forced
    /// dark theme on a light terminal), so the choice stays readable
    /// instead of relying on a mismatched terminal background.
    frame_background:    Option<Color>,
}

impl ThemeRuntime {
    /// Build runtime state for the themes directory at `dir`. Pass
    /// `None` when the OS config dir cannot be resolved.
    #[must_use]
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            watch:               ThemesWatch::new(dir),
            diagnostics_id:      None,
            miss_toast_id:       None,
            os_appearance:       None,
            terminal_appearance: None,
            frame_background:    None,
        }
    }

    /// Replace the previous registry diagnostics with the current reload result.
    pub fn report_registry<Ctx: AppContext>(
        &mut self,
        toasts: &mut Toasts<Ctx>,
        total: usize,
        status: &RegistryStatus,
    ) {
        let failed = &status.failed_files;
        let overridden = &status.overridden;
        if let Some(id) = self.take_diagnostics_id() {
            toasts.dismiss(id);
        }

        if failed.is_empty() {
            let mut body = format!("{total} variants registered");
            if !overridden.is_empty() {
                let names = overridden
                    .iter()
                    .map(|id| id.as_str().to_owned())
                    .collect::<Vec<_>>()
                    .join(", ");
                let _ = write!(body, " ({names} overridden)");
            }
            toasts.push_status("Themes reloaded", body);
        } else {
            let body = failed
                .iter()
                .map(|(path, err)| format!("{}: {}", path.display(), err))
                .collect::<Vec<_>>()
                .join("\n");
            let id = toasts.push_persistent(
                "Themes reload errors",
                body,
                Error,
                ToastActivation::Informational,
                1,
            );
            self.set_diagnostics_id(Some(id));
        }
    }

    /// Dismiss the previous miss even when a new miss replaces it.
    pub fn report_resolution<Ctx: AppContext>(
        &mut self,
        toasts: &mut Toasts<Ctx>,
        resolved: ResolvedTheme,
    ) {
        if let Some(id) = self.take_miss_toast_id() {
            toasts.dismiss(id);
        }
        if let Some(miss) = resolved.miss {
            let id = toasts.push_persistent(
                "Theme not found",
                format!("{miss} (using built-in fallback)"),
                Error,
                ToastActivation::Informational,
                1,
            );
            self.set_miss_toast_id(Some(id));
        }
        if let Some(err) = resolved.mode_error {
            toasts.push_status("Appearance mode", err);
        }
    }

    /// Themes directory being watched.
    #[must_use]
    pub fn dir(&self) -> Option<&Path> { self.watch.dir() }

    /// Return `Some(dir)` if the themes directory's fingerprint has
    /// changed since the last check, swallowing the delta.
    pub fn take_change(&mut self) -> Option<&Path> { self.watch.take_change() }

    /// Set the diagnostics toast id (parse failures).
    pub const fn set_diagnostics_id(&mut self, id: Option<ToastId>) { self.diagnostics_id = id; }

    /// Take and clear the diagnostics toast id.
    pub const fn take_diagnostics_id(&mut self) -> Option<ToastId> { self.diagnostics_id.take() }

    /// Set the miss toast id (configured name not found).
    pub const fn set_miss_toast_id(&mut self, id: Option<ToastId>) { self.miss_toast_id = id; }

    /// Take and clear the miss toast id.
    pub const fn take_miss_toast_id(&mut self) -> Option<ToastId> { self.miss_toast_id.take() }

    /// Stash the last OS appearance reported by the poller.
    pub const fn set_os_appearance(&mut self, appearance: Option<Appearance>) {
        self.os_appearance = appearance;
    }

    /// Last OS appearance reported by the poller.
    #[must_use]
    pub const fn os_appearance(&self) -> Option<Appearance> { self.os_appearance }

    /// Stash the terminal's detected background appearance.
    pub const fn set_terminal_appearance(&mut self, appearance: Option<Appearance>) {
        self.terminal_appearance = appearance;
    }

    /// The terminal's detected background appearance.
    #[must_use]
    pub const fn terminal_appearance(&self) -> Option<Appearance> { self.terminal_appearance }

    /// Set the backdrop color painted behind the panes (or `None` to
    /// leave the terminal background showing through).
    pub const fn set_frame_background(&mut self, background: Option<Color>) {
        self.frame_background = background;
    }

    /// The backdrop color painted behind the panes, if any.
    #[must_use]
    pub const fn frame_background(&self) -> Option<Color> { self.frame_background }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_seeds_diagnostics_id_to_none() {
        let mut runtime = ThemeRuntime::new(None);
        assert!(runtime.take_diagnostics_id().is_none());
        assert!(runtime.dir().is_none());
    }

    #[test]
    fn toast_ids_round_trip_set_take() {
        let mut runtime = ThemeRuntime::new(None);
        runtime.set_diagnostics_id(Some(ToastId(42)));
        runtime.set_miss_toast_id(Some(ToastId(7)));

        assert_eq!(runtime.take_diagnostics_id(), Some(ToastId(42)));
        assert!(runtime.take_diagnostics_id().is_none());
        assert_eq!(runtime.take_miss_toast_id(), Some(ToastId(7)));
        assert!(runtime.take_miss_toast_id().is_none());
    }

    #[test]
    fn appearance_and_background_round_trip_set_get() {
        let mut runtime = ThemeRuntime::new(None);
        assert!(runtime.os_appearance().is_none());
        assert!(runtime.terminal_appearance().is_none());
        assert!(runtime.frame_background().is_none());

        runtime.set_os_appearance(Some(Appearance::Light));
        runtime.set_terminal_appearance(Some(Appearance::Dark));
        runtime.set_frame_background(Some(Color::Black));

        assert_eq!(runtime.os_appearance(), Some(Appearance::Light));
        assert_eq!(runtime.terminal_appearance(), Some(Appearance::Dark));
        assert_eq!(runtime.frame_background(), Some(Color::Black));

        runtime.set_os_appearance(None);
        runtime.set_terminal_appearance(None);
        runtime.set_frame_background(None);

        assert!(runtime.os_appearance().is_none());
        assert!(runtime.terminal_appearance().is_none());
        assert!(runtime.frame_background().is_none());
    }
}
