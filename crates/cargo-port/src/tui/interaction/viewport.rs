use tui_pane::FrameworkOverlayId;
use tui_pane::Viewport;

use crate::tui::app::App;
use crate::tui::panes::PaneId;

pub(in crate::tui) enum AppViewportAccess<'a> {
    AppOwned(&'a mut Viewport),
    FrameworkOwned,
}

/// Set the cursor position for `id`'s viewport. Matches by `PaneId`
/// to whichever owner holds the target viewport. `ProjectList`'s
/// cursor lives on `Selection.cursor`; callers route through
/// `app.project_list.set_cursor(row)`, not this fn.
pub(super) fn set_pane_pos(app: &mut App, id: PaneId, row: usize) {
    match id {
        PaneId::ProjectList => {},
        PaneId::Toasts => app.framework.toasts.viewport.set_pos(row),
        PaneId::Keymap => app
            .framework
            .select_framework_overlay_row(FrameworkOverlayId::Keymap, row),
        PaneId::Settings => app
            .framework
            .select_framework_overlay_row(FrameworkOverlayId::Settings, row),
        _ => {
            if let AppViewportAccess::AppOwned(viewport) = viewport_mut_for(app, id) {
                viewport.set_pos(row);
            }
        },
    }
}

/// Mutable viewport accessor by `PaneId`.
pub(in crate::tui) const fn viewport_mut_for(
    app: &mut App,
    pane_id: PaneId,
) -> AppViewportAccess<'_> {
    let viewport = match pane_id {
        PaneId::Cpu => &mut app.panes.cpu.viewport,
        PaneId::Lang => &mut app.panes.lang.viewport,
        PaneId::Lints => &mut app.lint.viewport,
        PaneId::CiRuns => &mut app.ci.viewport,
        PaneId::Package => &mut app.panes.package.viewport,
        PaneId::Git => &mut app.panes.git.viewport,
        PaneId::Finder => &mut app.overlays.finder_pane.viewport,
        PaneId::Output => app.panes.output.viewport_mut(),
        PaneId::Targets => &mut app.panes.targets.viewport,
        PaneId::ProjectList => &mut app.panes.project_list.viewport,
        PaneId::Keymap | PaneId::Settings | PaneId::Toasts => {
            return AppViewportAccess::FrameworkOwned;
        },
    };
    AppViewportAccess::AppOwned(viewport)
}

const fn set_hovered(app: &mut App, pane: PaneId, row: usize) {
    match pane {
        PaneId::Toasts => app.framework.set_hovered_row(None, row),
        PaneId::Keymap => app
            .framework
            .set_hovered_row(Some(FrameworkOverlayId::Keymap), row),
        PaneId::Settings => app
            .framework
            .set_hovered_row(Some(FrameworkOverlayId::Settings), row),
        _ => {
            if let AppViewportAccess::AppOwned(viewport) = viewport_mut_for(app, pane) {
                viewport.set_hovered(Some(row));
            }
        },
    }
}

/// Push the current `hovered_pane_row` into the per-pane viewports.
/// Clears any prior hover across every pane first, then sets the row
/// on the pane indicated by `hovered_pane_row` (if any).
pub(in crate::tui) fn apply_hovered_pane_row(app: &mut App) {
    app.framework.clear_hover();
    app.overlays.finder_pane.viewport.set_hovered(None);
    app.panes.output.viewport.set_hovered(None);
    tui_pane::clear_all_hover(app);
    if let Some(hovered_pane_row) = app.panes.hovered_row() {
        set_hovered(app, hovered_pane_row.pane, hovered_pane_row.row);
    }
}
