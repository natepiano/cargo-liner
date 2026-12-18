//! Framework-owned panes: built-in overlays.
//!
//! Three overlay structs live here:
//! - [`KeymapPane`]: keymap viewer/editor overlay.
//! - [`SettingsPane`]: settings overlay.
//! - [`GlobalShortcutsPane`]: selectable global shortcut viewer.
//!
//! Both consume [`OverlayAction`], the single action set for the
//! framework-owned overlay bar (`StartEdit` / `Cancel`). The TOML
//! source for that action set is the shared `[overlay]` table.
//!
//! These ship inherent methods rather than implementing
//! [`Pane<Ctx>`](crate::Pane) / [`Shortcuts<Ctx>`](crate::Shortcuts):
//! those traits require a [`Self::APP_PANE_ID`](crate::Pane::APP_PANE_ID),
//! and framework panes carry [`FrameworkOverlayId`](crate::FrameworkOverlayId)
//! / [`FrameworkFocusId`](crate::FrameworkFocusId) instead. The bar
//! renderer and input dispatcher special-case framework panes.
//!
//! [`draw_framework_overlay`] draws whichever framework overlay is open
//! after the app's panes, toasts and modal.

mod constants;
mod frame_tail;
mod global_shortcuts;
#[cfg(test)]
mod global_shortcuts_tests;
mod keymap;
mod keymap_edit;
mod keymap_ui;
mod settings;

/// How wide `line` draws, counting what each character actually
/// occupies rather than how many there are.
///
/// What the overlays size their popups by. A popup measured in
/// `char`s is too narrow wherever a description holds anything wide,
/// and too wide wherever one holds a combining mark.
fn line_width(line: &Line<'_>) -> usize {
    line.spans
        .iter()
        .map(|span| span.content.as_ref().width())
        .sum()
}

crate::action_enum! {
    /// Actions reachable on a framework overlay's local bar.
    ///
    /// Shared by [`KeymapPane`] and [`SettingsPane`]. The TOML overlay
    /// source for both panes is the single `[overlay]` table.
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub enum OverlayAction {
        /// Begin editing the selected row.
        StartEdit => ("start_edit", "edit",   "Edit selected row");
        /// Discard pending edits and close.
        Cancel    => ("cancel",     "cancel", "Cancel");
    }
}

pub use constants::KEYMAP_POPUP_MAX_HEIGHT;
pub(crate) use constants::POPUP_BORDER_HEIGHT;
pub(crate) use constants::POPUP_BORDER_WIDTH;
pub use frame_tail::draw_framework_overlay;
pub use frame_tail::render_toasts;
pub use frame_tail::render_toasts_over_grid;
pub use global_shortcuts::GlobalShortcutsPane;
pub use global_shortcuts::draw_global_shortcuts_overlay;
pub use keymap::KeymapCaptureCommand;
pub use keymap::KeymapPane;
pub use keymap_edit::KeymapEditContext;
pub use keymap_edit::dispatch_keymap_action;
pub use keymap_edit::edit_selected_global_shortcut;
pub use keymap_edit::handle_keymap_capture_command;
pub use keymap_edit::handle_keymap_navigation_key;
pub use keymap_edit::keymap_toml;
pub use keymap_edit::save_keymap_to_disk;
pub use keymap_edit::write_keymap_toml_section;
pub use keymap_ui::KeymapOverlayInputs;
pub use keymap_ui::KeymapUiContext;
pub use keymap_ui::draw_keymap_overlay;
use ratatui::text::Line;
pub use settings::SettingsCommand;
pub use settings::SettingsLineTarget;
pub use settings::SettingsPane;
pub use settings::SettingsRenderOptions;
pub use settings::SettingsRowHit;
pub use settings::SettingsSelectionLine;
use toml::Table;
use toml::Value;
use unicode_width::UnicodeWidthStr as _;

enum LegacyOverlayExtraction {
    Missing,
    PreservedNonTable,
    Removed(Table),
}

/// Merge the former settings and keymap scopes into the overlay scope.
///
/// Keep existing entries and skip the obsolete save action.
/// Settings take priority because the old loader registered settings first.
/// Return true when the loader must write the merged table.
pub fn migrate_overlay_scopes(table: &mut Table) -> bool {
    let legacy_settings = take_legacy_overlay(table, "settings");
    let legacy_keymap = take_legacy_overlay(table, "keymap");
    if !matches!(legacy_settings, LegacyOverlayExtraction::Removed(_))
        && !matches!(legacy_keymap, LegacyOverlayExtraction::Removed(_))
    {
        return false;
    }

    if !table.contains_key("overlay") {
        table.insert("overlay".to_string(), Value::Table(Table::new()));
    }
    let Some(overlay) = table.get_mut("overlay").and_then(toml::Value::as_table_mut) else {
        return false;
    };

    for legacy in [legacy_settings, legacy_keymap] {
        let LegacyOverlayExtraction::Removed(legacy) = legacy else {
            continue;
        };
        for (action, value) in legacy {
            if action == "save" {
                continue;
            }
            if !overlay.contains_key(&action) {
                overlay.insert(action, value);
            }
        }
    }

    true
}

fn take_legacy_overlay(table: &mut Table, scope: &str) -> LegacyOverlayExtraction {
    let Some(value) = table.remove(scope) else {
        return LegacyOverlayExtraction::Missing;
    };
    match value {
        Value::Table(inner) => LegacyOverlayExtraction::Removed(inner),
        other => {
            table.insert(scope.to_string(), other);
            LegacyOverlayExtraction::PreservedNonTable
        },
    }
}

#[cfg(test)]
mod tests {
    use toml::de::Error;

    use super::*;

    #[test]
    fn overlay_preserves_existing_keys_and_prefers_settings() -> Result<(), Error> {
        let mut table: Table = toml::from_str(
            r#"
            [settings]
            save = "s"
            start_edit = "e"
            cancel = "c"
            [keymap]
            start_edit = "k"
            [overlay]
            cancel = "esc"
        "#,
        )?;
        assert!(migrate_overlay_scopes(&mut table));
        let expected: Table = toml::from_str("[overlay]\nstart_edit = 'e'\ncancel = 'esc'")?;
        assert_eq!(table, expected);
        assert!(!migrate_overlay_scopes(&mut table));
        Ok(())
    }

    #[test]
    fn malformed_destination_keeps_original_removal_order() -> Result<(), Error> {
        let mut table: Table = toml::from_str("overlay = 1\nsettings = false\n[keymap]")?;
        assert!(!migrate_overlay_scopes(&mut table));
        let expected: Table = toml::from_str("overlay = 1\nsettings = false")?;
        assert_eq!(table, expected);
        Ok(())
    }
}
