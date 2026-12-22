use ratatui::layout::Position;
use tui_pane::FrameworkOverlayId;

use super::hit_resolution;
use super::hit_resolution::AppHitResolution;
use super::viewport;
use crate::tui::app::App;
use crate::tui::hit_test::HoverTarget;
use crate::tui::panes::PaneId;

#[derive(Clone, Copy)]
pub(in crate::tui) enum ClickMode {
    FocusOnly,
    Dispatch,
}

pub(in crate::tui) fn handle_click(app: &mut App, pos: Position, mode: ClickMode) -> bool {
    let AppHitResolution::Target(hover_target) = hit_resolution::hit_test_at(app, pos) else {
        return false;
    };
    match hover_target {
        HoverTarget::PaneRow { pane, row } => {
            app.set_focus_to_pane(pane);
            if pane == PaneId::ProjectList {
                app.project_list.set_cursor(row);
                if matches!(mode, ClickMode::Dispatch)
                    && let Some(row) = app.visible_rows().get(row).copied()
                {
                    let include_non_rust = app.config.include_non_rust();
                    app.project_list.press_row(row, include_non_rust);
                }
                app.record_selection_choice();
            } else {
                viewport::set_pane_pos(app, pane, row);
            }
        },
        HoverTarget::GlobalShortcutRow { row } => {
            app.framework
                .select_framework_overlay_row(FrameworkOverlayId::GlobalShortcuts, row);
        },
        HoverTarget::Dismiss(target) => {
            if matches!(mode, ClickMode::Dispatch) {
                app.dismiss(target);
            }
        },
        HoverTarget::ToastCard(toast_id) => {
            if app.framework.toasts.select_active_card(toast_id).is_some() {
                app.set_focus_to_pane(PaneId::Toasts);
            }
        },
    }
    true
}
