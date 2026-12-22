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

use crate::tui::app::App;
use crate::tui::app::HoveredPaneRow;
use crate::tui::constants::HITTABLE_Z_ORDER;
use crate::tui::dismiss_target::DismissTarget;
use crate::tui::hit_test::HoverTarget;
use crate::tui::panes::PaneId;

/// Compile-time enumeration of every tiled pane that implements
/// `tui_pane::Hittable`.
#[derive(EnumIter, Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(in crate::tui) enum HittableId {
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
pub(in crate::tui) enum PaneHoverResolution {
    PaneRow(HoveredPaneRow),
    NoPaneRow,
}

pub(in crate::tui) enum AppHitResolution {
    Target(HoverTarget),
    NoActionableTarget,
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

pub(in crate::tui) fn hovered_pane_row_at(app: &App, pos: Position) -> PaneHoverResolution {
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
/// z-order through this app's [`InputContext`] impl.
pub(in crate::tui) fn hit_test_at(app: &App, pos: Position) -> AppHitResolution {
    tui_pane::dispatch_hit_test(app, pos).map_or(
        AppHitResolution::NoActionableTarget,
        AppHitResolution::Target,
    )
}
