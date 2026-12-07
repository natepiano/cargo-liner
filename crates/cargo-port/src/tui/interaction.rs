use ratatui::layout::Position;
use strum::EnumIter;
use tui_pane::FrameworkHit;
use tui_pane::FrameworkOverlayId;
use tui_pane::HitTestRegistry;
use tui_pane::Hittable;
use tui_pane::InputContext;
use tui_pane::ModalHit;
use tui_pane::ToastHit;
use tui_pane::Viewport;

use super::app::App;
use super::app::HoveredPaneRow;
use super::constants::HITTABLE_Z_ORDER;
use super::dismiss_target::DismissTarget;
use super::hit_test::HoverTarget;
use super::panes::PaneId;

#[derive(Clone, Copy)]
pub(super) enum ClickMode {
    FocusOnly,
    Dispatch,
}

/// Compile-time enumeration of every tiled pane that implements
/// `tui_pane::Hittable`.
#[derive(EnumIter, Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum HittableId {
    ProjectList,
    Package,
    Lang,
    Cpu,
    Git,
    Targets,
    Lints,
    CiRuns,
    Output,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaneHoverResolution {
    PaneRow(HoveredPaneRow),
    NoPaneRow,
}

pub(super) enum AppHitResolution {
    Target(HoverTarget),
    NoActionableTarget,
}

pub(super) enum AppViewportAccess<'a> {
    AppOwned(&'a mut Viewport),
    FrameworkOwned,
}

pub(super) fn handle_click(app: &mut App, pos: Position, mode: ClickMode) -> bool {
    let AppHitResolution::Target(hover_target) = hit_test_at(app, pos) else {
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
                set_pane_pos(app, pane, row);
            }
        },
        HoverTarget::GlobalShortcutRow { row } => {
            app.framework
                .global_shortcuts_pane
                .viewport_mut()
                .set_pos(row);
        },
        HoverTarget::Dismiss(target) => {
            if matches!(mode, ClickMode::Dispatch) {
                app.dismiss(target);
            }
        },
        HoverTarget::ToastCard(toast_id) => {
            let active = app.framework.toasts.active_now();
            if let Some(index) = active.iter().position(|toast| toast.id() == toast_id) {
                app.framework.toasts.viewport.set_pos(index);
                app.set_focus_to_pane(PaneId::Toasts);
            }
        },
    }
    true
}

pub(super) fn hovered_pane_row_at(app: &App, pos: Position) -> PaneHoverResolution {
    match hit_test_at(app, pos) {
        AppHitResolution::Target(HoverTarget::PaneRow { pane, row }) => {
            PaneHoverResolution::PaneRow(HoveredPaneRow { pane, row })
        },
        AppHitResolution::Target(
            HoverTarget::GlobalShortcutRow { .. }
            | HoverTarget::Dismiss(_)
            | HoverTarget::ToastCard(_),
        )
        | AppHitResolution::NoActionableTarget => PaneHoverResolution::NoPaneRow,
    }
}

/// Run the framework's full hit-test ladder for `pos`. Delegates
/// to [`tui_pane::dispatch_hit_test`]; the framework orchestrates
/// toast → framework overlay → app-modal overlay (finder) → tiled
/// z-order through this app's [`InputContext`] impl below.
pub(super) fn hit_test_at(app: &App, pos: Position) -> AppHitResolution {
    tui_pane::dispatch_hit_test(app, pos).map_or(
        AppHitResolution::NoActionableTarget,
        AppHitResolution::Target,
    )
}

impl HitTestRegistry for App {
    type PaneId = HittableId;
    type Target = HoverTarget;

    fn z_order() -> &'static [HittableId] { &HITTABLE_Z_ORDER }

    fn pane(&self, hittable_id: HittableId) -> Option<&dyn Hittable<HoverTarget>> {
        Some(match hittable_id {
            HittableId::ProjectList => &self.panes.project_list,
            HittableId::Package => &self.panes.package,
            HittableId::Lang => &self.panes.lang,
            HittableId::Cpu => &self.panes.cpu,
            HittableId::Git => &self.panes.git,
            HittableId::Targets => &self.panes.targets,
            HittableId::Lints => &self.lint,
            HittableId::CiRuns => &self.ci,
            HittableId::Output => &self.panes.output,
        })
    }

    fn viewport_mut(&mut self, hittable_id: HittableId) -> Option<&mut Viewport> {
        Some(match hittable_id {
            HittableId::ProjectList => &mut self.panes.project_list.viewport,
            HittableId::Package => &mut self.panes.package.viewport,
            HittableId::Lang => &mut self.panes.lang.viewport,
            HittableId::Cpu => &mut self.panes.cpu.viewport,
            HittableId::Git => &mut self.panes.git.viewport,
            HittableId::Targets => &mut self.panes.targets.viewport,
            HittableId::Lints => &mut self.lint.viewport,
            HittableId::CiRuns => &mut self.ci.viewport,
            HittableId::Output => &mut self.panes.output.viewport,
        })
    }
}

impl InputContext for App {
    fn framework_hit(&self, pos: Position) -> Option<FrameworkHit> {
        self.framework.hit_test_at(pos)
    }

    fn app_modal_overlay_hit(&self, pos: Position) -> ModalHit<HoverTarget> {
        if self.overlays.is_sccache_open() {
            return self
                .overlays
                .sccache_pane
                .hit_test_at(pos)
                .map_or(ModalHit::MissedRow, ModalHit::Hit);
        }
        if !self.overlays.is_finder_open() {
            return ModalHit::Closed;
        }
        self.overlays
            .finder_pane
            .hit_test_at(pos)
            .map_or(ModalHit::MissedRow, ModalHit::Hit)
    }

    fn map_framework_hit(&self, hit: FrameworkHit) -> Option<HoverTarget> {
        match hit {
            FrameworkHit::Toast(ToastHit::Close(toast_id)) => {
                Some(HoverTarget::Dismiss(DismissTarget::Toast(toast_id)))
            },
            FrameworkHit::Toast(ToastHit::Card(toast_id)) => Some(HoverTarget::ToastCard(toast_id)),
            FrameworkHit::Overlay {
                id: FrameworkOverlayId::Keymap,
                row,
            } => Some(HoverTarget::PaneRow {
                pane: PaneId::Keymap,
                row,
            }),
            FrameworkHit::Overlay {
                id: FrameworkOverlayId::Settings,
                row,
            } => Some(HoverTarget::PaneRow {
                pane: PaneId::Settings,
                row,
            }),
            FrameworkHit::Overlay {
                id: FrameworkOverlayId::GlobalShortcuts,
                row,
            } => Some(HoverTarget::GlobalShortcutRow { row }),
            FrameworkHit::ModalMissed => None,
        }
    }
}

/// Set the cursor position for `id`'s viewport. Matches by `PaneId`
/// to whichever owner holds the target viewport. `ProjectList`'s
/// cursor lives on `Selection.cursor`; callers route through
/// `app.project_list.set_cursor(row)`, not this fn.
pub(super) fn set_pane_pos(app: &mut App, id: PaneId, row: usize) {
    match id {
        PaneId::ProjectList => {},
        PaneId::Toasts => app.framework.toasts.viewport.set_pos(row),
        PaneId::Keymap => app.framework.keymap_pane.viewport_mut().set_pos(row),
        PaneId::Settings => app.framework.settings_pane.select_row(row),
        PaneId::Sccache => app.overlays.sccache_pane.viewport_mut().set_pos(row),
        _ => {
            if let AppViewportAccess::AppOwned(viewport) = viewport_mut_for(app, id) {
                viewport.set_pos(row);
            }
        },
    }
}

/// Mutable viewport accessor by `PaneId`.
pub(super) const fn viewport_mut_for(app: &mut App, pane_id: PaneId) -> AppViewportAccess<'_> {
    let viewport = match pane_id {
        PaneId::Cpu => &mut app.panes.cpu.viewport,
        PaneId::Lang => &mut app.panes.lang.viewport,
        PaneId::Lints => &mut app.lint.viewport,
        PaneId::CiRuns => &mut app.ci.viewport,
        PaneId::Package => &mut app.panes.package.viewport,
        PaneId::Git => &mut app.panes.git.viewport,
        PaneId::Finder => &mut app.overlays.finder_pane.viewport,
        PaneId::Sccache => &mut app.overlays.sccache_pane.viewport,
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
        PaneId::Toasts => app.framework.toasts.viewport.set_hovered(Some(row)),
        PaneId::Keymap => app
            .framework
            .keymap_pane
            .viewport_mut()
            .set_hovered(Some(row)),
        PaneId::Settings => app.framework.settings_pane.set_hovered(Some(row)),
        PaneId::Sccache => app
            .overlays
            .sccache_pane
            .viewport_mut()
            .set_hovered(Some(row)),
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
pub(super) fn apply_hovered_pane_row(app: &mut App) {
    app.framework.clear_hover();
    app.overlays.finder_pane.viewport.set_hovered(None);
    app.overlays.sccache_pane.viewport.set_hovered(None);
    app.panes.output.viewport.set_hovered(None);
    tui_pane::clear_all_hover(app);
    if let Some(hovered_pane_row) = app.panes.hovered_row() {
        set_hovered(app, hovered_pane_row.pane, hovered_pane_row.row);
    }
}
