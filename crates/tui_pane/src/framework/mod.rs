//! `Framework<Ctx>`: the framework aggregator owned by every binary
//! that uses `tui_pane`.

mod focus;
mod global_action;
mod hit_test;
mod input;
mod list_navigation;
mod render;
mod tab_stop;
mod wheel;

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use ratatui::layout::Position;
use ratatui::layout::Rect;

pub use self::focus::focus_next;
pub use self::focus::focus_prev;
pub use self::focus::reconcile_focus_after_toast_change;
pub(crate) use self::global_action::dispatch_global;
pub use self::hit_test::HitTestRegistry;
pub use self::hit_test::Hittable;
pub use self::hit_test::clear_all_hover;
pub use self::input::FrameworkHit;
pub use self::input::InputContext;
pub use self::input::ModalHit;
pub use self::input::dispatch_hit_test;
pub(crate) use self::input::dispatch_with_framework_hit;
pub use self::list_navigation::CycleDirection;
pub use self::list_navigation::ListNavigation;
pub use self::render::PaneFrameChrome;
pub use self::render::PaneRegistry;
pub use self::render::Renderable;
pub use self::render::render_panes;
use self::tab_stop::RegisteredTabStop;
use self::tab_stop::TabOrder;
pub use self::tab_stop::TabStop;
pub use self::wheel::OverlayWheel;
pub use self::wheel::wheel_framework_overlay;
use crate::AppContext;
use crate::ClipboardBackend;
use crate::ColorMode;
use crate::CopyOutcome;
use crate::CopySelection;
use crate::CopySelectionResult;
use crate::FocusedPane;
use crate::FrameworkFocusId;
use crate::FrameworkOverlayId;
use crate::GlobalShortcutsPane;
use crate::KeymapPane;
use crate::LoadedSettings;
use crate::Mode;
use crate::PaneFocusState;
use crate::Repaint;
use crate::SettingsPane;
use crate::SettingsRowHit;
use crate::SettingsStore;
use crate::ToastFocus;
use crate::ToastSettings;
use crate::Toasts;
use crate::VisualDeadline;
use crate::bar::cpu::CpuReading;
use crate::bar::cpu::CpuSampler;
use crate::bar::cpu::ProcessCpuTime;
use crate::bar::disk_reads::DiskReadRate;
use crate::bar::disk_reads::DiskReadSampler;
use crate::copy;
use crate::pane::CycleStep;
use crate::pane::ModeQuery;
use crate::runner::StatusDeadline;

type CopyResolver<Ctx> = fn(&Ctx) -> CopySelectionResult;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LifecycleRequest {
    #[default]
    None,
    Quit,
    Restart,
}

/// The framework aggregator owned by every binary that uses
/// `tui_pane`.
///
/// Tracks the currently focused pane, the open framework overlay (if
/// any), and the lifecycle request that the framework's own dispatch sets when
/// [`GlobalAction::Quit`](crate::GlobalAction::Quit) or
/// [`GlobalAction::Restart`](crate::GlobalAction::Restart) fires. The
/// binary's main loop polls that request every tick and tears down
/// accordingly.
///
/// The overlay layer ([`Self::overlay`]) and the focus layer
/// ([`Self::focused`]) are orthogonal: opening an overlay does not
/// move focus, and Toasts is reachable through focus without ever
/// being an overlay. The two id enums ([`FrameworkOverlayId`] and
/// [`FrameworkFocusId`]) keep that distinction enforced at the type
/// level.
pub struct Framework<Ctx: AppContext> {
    /// The terminal colour policy held by this app.
    pub color_mode:            ColorMode,
    focused:                   FocusedPane<Ctx::AppPaneId>,
    status_cpu:                CpuSampler,
    status_disk_reads:         DiskReadSampler,
    status_deadline:           StatusDeadline,
    lifecycle_request:         LifecycleRequest,
    mode_queries:              HashMap<Ctx::AppPaneId, ModeQuery<Ctx>>,
    cycle_steps:               HashMap<Ctx::AppPaneId, CycleStep<Ctx>>,
    copy_resolvers:            HashMap<Ctx::AppPaneId, CopyResolver<Ctx>>,
    pane_order:                Vec<Ctx::AppPaneId>,
    tab_stops:                 Vec<RegisteredTabStop<Ctx>>,
    overlay:                   Option<FrameworkOverlayId>,
    overlay_bounds:            Rect,
    app_overlay_bounds:        Rect,
    /// Keymap viewer/editor overlay, held inline. Reachable when
    /// [`Self::overlay`] is `Some(FrameworkOverlayId::Keymap)`.
    pub keymap_pane:           KeymapPane,
    /// Settings overlay, held inline. Reachable when
    /// [`Self::overlay`] is `Some(FrameworkOverlayId::Settings)`.
    pub settings_pane:         SettingsPane,
    /// Read-only global shortcuts overlay, held inline. Reachable
    /// when [`Self::overlay`] is
    /// `Some(FrameworkOverlayId::GlobalShortcuts)`.
    pub global_shortcuts_pane: GlobalShortcutsPane,
    settings_store:            SettingsStore,
    /// Transient notification stack. Tab-focusable when
    /// [`Toasts::has_active`](crate::Toasts::has_active) returns
    /// `true`. Owns its own [`ToastSettings`]; framework accessors
    /// (`toast_settings`, `set_toast_settings`) delegate here so
    /// embeddings never thread duration values into toast methods.
    pub toasts:                Toasts<Ctx>,
}

impl<Ctx: AppContext> Framework<Ctx> {
    /// Construct a fresh framework with the given initial focus and
    /// both lifecycle flags cleared.
    #[must_use]
    pub fn new(initial_focus: FocusedPane<Ctx::AppPaneId>) -> Self {
        let now = Instant::now();
        let mut status_cpu = CpuSampler::new();
        status_cpu.sample(now, ProcessCpuTime::read());
        let mut status_disk_reads = DiskReadSampler::new();
        status_disk_reads.sample(now);
        Self {
            color_mode: ColorMode::Colored,
            focused: initial_focus,
            status_cpu,
            status_disk_reads,
            status_deadline: StatusDeadline::new(now),
            lifecycle_request: LifecycleRequest::None,
            mode_queries: HashMap::new(),
            cycle_steps: HashMap::new(),
            copy_resolvers: HashMap::new(),
            pane_order: Vec::new(),
            tab_stops: Vec::new(),
            overlay: None,
            overlay_bounds: Rect::default(),
            app_overlay_bounds: Rect::default(),
            keymap_pane: KeymapPane::new(),
            settings_pane: SettingsPane::new(),
            global_shortcuts_pane: GlobalShortcutsPane::new(),
            settings_store: SettingsStore::empty(),
            toasts: Toasts::new(),
        }
    }

    /// Read the CPU reading held between status ticks.
    pub(crate) const fn status_cpu_reading(&self) -> CpuReading { self.status_cpu.reading() }

    /// Read the disk rate held between status ticks.
    pub(crate) const fn status_disk_read_rate(&self) -> DiskReadRate {
        self.status_disk_reads.reading()
    }

    /// Read the next whole second of the framework uptime.
    ///
    /// An app with its own event loop wakes no later than this deadline.
    #[must_use]
    pub const fn status_visual_deadline(&self) -> VisualDeadline {
        self.status_deadline.visual_deadline()
    }

    /// Sample CPU and disk reads once when the status deadline passes.
    ///
    /// An app with its own event loop calls this before each frame and
    /// draws when it returns [`Repaint::Needed`].
    #[must_use]
    pub fn tick_status(&mut self, now: Instant) -> Repaint {
        let repaint = self.status_deadline.take_tick(now);
        if repaint == Repaint::Needed {
            self.status_cpu.sample(now, ProcessCpuTime::read());
            self.status_disk_reads.sample(now);
        }
        repaint
    }

    /// Construct a framework and install settings loaded through the
    /// framework settings store.
    #[must_use]
    pub fn new_with_settings(
        initial_focus: FocusedPane<Ctx::AppPaneId>,
        loaded_settings: LoadedSettings,
    ) -> Self {
        let mut framework = Self::new(initial_focus);
        framework.install_loaded_settings(loaded_settings);
        framework
    }

    /// Install framework settings loaded from disk.
    pub fn install_loaded_settings(&mut self, loaded_settings: LoadedSettings) {
        self.settings_store = loaded_settings.store;
        self.toasts.set_settings(loaded_settings.toast_settings);
    }

    /// Install the framework-owned settings store.
    pub fn install_settings_store(&mut self, store: SettingsStore) { self.settings_store = store; }

    /// Borrow the framework-owned settings store.
    #[must_use]
    pub const fn settings_store(&self) -> &SettingsStore { &self.settings_store }

    /// Mutably borrow the framework-owned settings store.
    pub const fn settings_store_mut(&mut self) -> &mut SettingsStore { &mut self.settings_store }

    /// Replace framework-owned toast settings. Delegates to
    /// [`Toasts::set_settings`], which owns the canonical copy.
    pub fn set_toast_settings(&mut self, settings: ToastSettings) {
        self.toasts.set_settings(settings);
    }

    /// Borrow framework-owned toast settings. Delegates to
    /// [`Toasts::settings`].
    #[must_use]
    pub const fn toast_settings(&self) -> &ToastSettings { self.toasts.settings() }

    /// Mutably borrow framework-owned toast settings. Delegates to
    /// [`Toasts::settings_mut`].
    pub const fn toast_settings_mut(&mut self) -> &mut ToastSettings { self.toasts.settings_mut() }

    /// The currently focused pane.
    #[must_use]
    pub const fn focused(&self) -> &FocusedPane<Ctx::AppPaneId> { &self.focused }

    /// Return whether the toast pane currently holds framework focus.
    #[must_use]
    pub const fn toast_pane_focus_state(&self) -> crate::PaneFocusState {
        match self.focused {
            FocusedPane::Framework(FrameworkFocusId::Toasts) => PaneFocusState::Active,
            _ => PaneFocusState::Inactive,
        }
    }

    /// Update the currently focused pane.
    pub const fn set_focused(&mut self, focus: FocusedPane<Ctx::AppPaneId>) {
        self.focused = focus;
    }

    /// Whether the user has requested the application quit.
    ///
    /// Set by the framework's own dispatch when
    /// [`GlobalAction::Quit`](crate::GlobalAction::Quit) fires; the
    /// binary's main loop polls this and tears down accordingly.
    #[must_use]
    pub const fn quit_requested(&self) -> bool {
        matches!(self.lifecycle_request, LifecycleRequest::Quit)
    }

    /// Whether the user has requested the application restart.
    ///
    /// Set by the framework's own dispatch when
    /// [`GlobalAction::Restart`](crate::GlobalAction::Restart) fires;
    /// the binary's main loop polls this and tears down accordingly.
    #[must_use]
    pub const fn restart_requested(&self) -> bool {
        matches!(self.lifecycle_request, LifecycleRequest::Restart)
    }

    /// Set the lifecycle request to quit. `pub(super)` because only the
    /// framework's built-in [`GlobalAction::Quit`](crate::GlobalAction::Quit)
    /// dispatcher (sibling: `framework/global_action.rs`) calls it.
    pub(super) const fn request_quit(&mut self) { self.lifecycle_request = LifecycleRequest::Quit; }

    /// Set the lifecycle request to restart. `pub(super)` for the same
    /// reason as [`Self::request_quit`].
    pub(super) const fn request_restart(&mut self) {
        self.lifecycle_request = LifecycleRequest::Restart;
    }

    /// Register an app-pane id with the framework. Called once per
    /// `P: Pane<Ctx>` from
    /// [`KeymapBuilder::build_into`](crate::KeymapBuilder::build_into).
    /// `pub(super)` so only the keymap builder (sibling crate module)
    /// can call it.
    pub(super) fn register_app_pane(
        &mut self,
        app_pane_id: Ctx::AppPaneId,
        mode_query: ModeQuery<Ctx>,
        tab_stop: TabStop<Ctx>,
        cycle_step: Option<CycleStep<Ctx>>,
    ) {
        if self.mode_queries.insert(app_pane_id, mode_query).is_none() {
            let registration_index = self.pane_order.len();
            self.pane_order.push(app_pane_id);
            self.tab_stops.push(RegisteredTabStop::new(
                app_pane_id,
                registration_index,
                tab_stop,
            ));
            if let Some(step) = cycle_step {
                self.cycle_steps.insert(app_pane_id, step);
            }
        }
    }

    /// The pane-local Tab handler registered for `id`, if that pane
    /// declared one through [`Pane::cycle_step`](crate::Pane::cycle_step).
    fn cycle_step_for(&self, id: Ctx::AppPaneId) -> Option<CycleStep<Ctx>> {
        self.cycle_steps.get(&id).copied()
    }

    /// Whether a Tab step has anywhere to go, which is what the bar's
    /// `Tab pane` row promises. True when the live cycle holds more
    /// than one stop, or when the focused pane owns a ring of its own.
    #[must_use]
    pub fn pane_cycle_is_live(&self, ctx: &Ctx) -> bool {
        if self.live_focus_cycle(ctx).len() > 1 {
            return true;
        }
        match self.focused {
            FocusedPane::App(id) => self.cycle_steps.contains_key(&id),
            FocusedPane::Framework(FrameworkFocusId::Toasts) => false,
        }
    }

    /// Register copy support for an app pane.
    pub fn register_copy_selection<P>(&mut self)
    where
        P: CopySelection<Ctx> + crate::Pane<Ctx>,
    {
        self.copy_resolvers
            .insert(P::APP_PANE_ID, P::copy_selection);
    }

    /// Copy the focused app pane's current selection through `backend`.
    pub fn copy_selection<B>(&self, ctx: &Ctx, backend: &mut B) -> CopyOutcome
    where
        B: ClipboardBackend,
    {
        if self.overlay.is_some() {
            return CopyOutcome::NothingToCopy;
        }
        let FocusedPane::App(id) = self.focused else {
            return CopyOutcome::NothingToCopy;
        };
        if matches!(self.focused_pane_mode(ctx), Some(crate::Mode::TextInput(_))) {
            return CopyOutcome::NothingToCopy;
        }
        self.copy_pane_selection(id, ctx, backend)
    }

    /// Copy a registered pane target without changing the focused pane.
    pub fn copy_pane_selection<B>(
        &self,
        id: Ctx::AppPaneId,
        ctx: &Ctx,
        backend: &mut B,
    ) -> CopyOutcome
    where
        B: ClipboardBackend,
    {
        let selection = self
            .copy_resolvers
            .get(&id)
            .map_or(CopySelectionResult::Nothing, |resolve| resolve(ctx));
        copy::copy_payload(selection, backend)
    }

    /// Resolved mode for the focused pane.
    ///
    /// Overlay layer wins — when [`Self::overlay`] is `Some`, returns
    /// the overlay pane's mode regardless of [`Self::focused`].
    /// Otherwise dispatches by focus:
    ///
    /// - [`FocusedPane::App`] → looks up the registered mode query.
    /// - [`FocusedPane::Framework(FrameworkFocusId::Toasts)`](crate::FocusedPane) → the toast
    ///   manager's [`Mode`] (`Navigable`).
    #[must_use]
    pub fn focused_pane_mode(&self, ctx: &Ctx) -> Option<Mode<Ctx>> {
        if let Some(overlay) = self.overlay {
            return Some(match overlay {
                FrameworkOverlayId::Keymap => self.keymap_pane.mode(ctx),
                FrameworkOverlayId::Settings => self.settings_pane.mode(ctx),
                FrameworkOverlayId::GlobalShortcuts => self.global_shortcuts_pane.mode(ctx),
            });
        }
        match self.focused {
            FocusedPane::App(id) => self.mode_queries.get(&id).map(|q| q(ctx)),
            FocusedPane::Framework(FrameworkFocusId::Toasts) => Some(self.toasts.mode(ctx)),
        }
    }

    /// Registered app-pane ids in registration order. This remains
    /// registration metadata for diagnostics and tests; focus cycling
    /// uses tab-stop metadata recorded beside this slice.
    #[must_use]
    pub fn pane_order(&self) -> &[Ctx::AppPaneId] { &self.pane_order }

    /// Current focus cycle, filtered by each pane's live tab-stop
    /// predicate.
    fn live_focus_cycle(&self, ctx: &Ctx) -> Vec<FocusedPane<Ctx::AppPaneId>> {
        let mut explicit = Vec::new();
        let mut registration = Vec::new();
        for entry in &self.tab_stops {
            let tab_stop = entry.tab_stop();
            if matches!(tab_stop.order(), TabOrder::Never) || !tab_stop.is_tabbable(ctx) {
                continue;
            }
            match tab_stop.order() {
                TabOrder::Explicit(order) => {
                    explicit.push((order, entry.registration_index(), entry.id()));
                },
                TabOrder::Registration => registration.push(entry.id()),
                TabOrder::Never => {},
            }
        }
        explicit.sort_by_key(|entry| (entry.0, entry.1));
        let mut cycle: Vec<FocusedPane<Ctx::AppPaneId>> = explicit
            .into_iter()
            .map(|entry| FocusedPane::App(entry.2))
            .chain(registration.into_iter().map(FocusedPane::App))
            .collect();
        if self.toasts.has_active() {
            cycle.push(FocusedPane::Framework(FrameworkFocusId::Toasts));
        }
        cycle
    }

    /// The framework overlay currently open over the focused pane, if
    /// any. Overlays are an orthogonal modal layer:
    /// [`Self::focused`] keeps tracking the underlying pane while
    /// `overlay` is `Some(_)`.
    #[must_use]
    pub const fn overlay(&self) -> Option<FrameworkOverlayId> { self.overlay }

    /// Move a framework overlay's selection to the row that was clicked.
    pub fn select_framework_overlay_row(&mut self, id: FrameworkOverlayId, row: usize) {
        match id {
            FrameworkOverlayId::Settings => self.settings_pane.select_row(row),
            FrameworkOverlayId::Keymap => self.keymap_pane.viewport_mut().set_pos(row),
            FrameworkOverlayId::GlobalShortcuts => {
                self.global_shortcuts_pane.viewport_mut().set_pos(row);
            },
        }
    }

    /// Set the hovered row in an overlay or in the toast pane when no overlay ID is supplied.
    /// Global shortcuts do not track row hover.
    pub const fn set_hovered_row(&mut self, overlay: Option<FrameworkOverlayId>, row: usize) {
        match overlay {
            None => self.toasts.viewport.set_hovered(Some(row)),
            Some(FrameworkOverlayId::Keymap) => {
                self.keymap_pane.viewport_mut().set_hovered(Some(row));
            },
            Some(FrameworkOverlayId::Settings) => self.settings_pane.set_hovered(Some(row)),
            Some(FrameworkOverlayId::GlobalShortcuts) => {},
        }
    }

    /// Clear hovered-row state on every framework-owned pane
    /// (toasts, keymap overlay, settings overlay). Use alongside
    /// [`crate::clear_all_hover`] (which handles the embedding app's
    /// tiled panes) to wipe hover before re-applying it from a fresh
    /// hit-test pass.
    pub const fn clear_hover(&mut self) {
        self.toasts.viewport.set_hovered(None);
        self.keymap_pane.viewport_mut().set_hovered(None);
        self.settings_pane.set_hovered(None);
        self.global_shortcuts_pane.viewport_mut().set_hovered(None);
    }

    pub(crate) const fn set_framework_overlay_bounds(&mut self, bounds: Rect) {
        self.overlay_bounds = bounds;
    }

    #[cfg(feature = "backdrop")]
    pub(crate) const fn set_app_overlay_bounds(&mut self, bounds: Rect) {
        self.app_overlay_bounds = bounds;
    }

    /// Close the focused visible toast or the newest visible toast.
    pub fn dismiss_visible_toast(&mut self) -> bool {
        let pane = self.toast_pane_focus_state();
        let framework = self.overlay_bounds;
        let app = self.app_overlay_bounds;
        self.toasts
            .dismiss_visible(pane, |card| toast_card_is_visible(card, framework, app))
    }

    /// Run the framework-owned hit-test ladder at `pos`: first the
    /// visible toast stack (close button > card body), then, if a framework
    /// overlay is open, that overlay's row geometry. When an overlay
    /// is open the framework consumes the click whether or not it
    /// lands on a selectable row — the
    /// [`crate::FrameworkHit::ModalMissed`] variant signals "modal
    /// active, click missed" so dispatch never falls through to the
    /// tiled panes underneath. Returns `None` only when no
    /// framework-owned surface is participating in dispatch.
    #[must_use]
    pub fn hit_test_at(&self, pos: Position) -> Option<crate::FrameworkHit> {
        use crate::Hittable;

        if !self.overlay_bounds.contains(pos)
            && !self.app_overlay_bounds.contains(pos)
            && let Some(hit) = self.toasts.hit_test_at(pos)
        {
            return Some(FrameworkHit::Toast(hit));
        }
        match self.overlay {
            Some(FrameworkOverlayId::Keymap) => Some(self.keymap_pane.row_at(pos).map_or(
                FrameworkHit::ModalMissed,
                |row| FrameworkHit::Overlay {
                    id: FrameworkOverlayId::Keymap,
                    row,
                },
            )),
            Some(FrameworkOverlayId::Settings) => Some(match self.settings_pane.row_at(pos) {
                SettingsRowHit::Missed => FrameworkHit::ModalMissed,
                SettingsRowHit::Row(row) => FrameworkHit::Overlay {
                    id: FrameworkOverlayId::Settings,
                    row,
                },
            }),
            Some(FrameworkOverlayId::GlobalShortcuts) => Some(
                self.global_shortcuts_pane
                    .row_at(pos)
                    .map_or(FrameworkHit::ModalMissed, |row| FrameworkHit::Overlay {
                        id: FrameworkOverlayId::GlobalShortcuts,
                        row,
                    }),
            ),
            None => None,
        }
    }

    /// Open a framework overlay over the currently focused pane.
    /// `pub(super)` so only the framework's own dispatch (sibling:
    /// `framework/dispatch.rs`) can call it; the binary opens overlays
    /// by firing [`GlobalAction::OpenKeymap`](crate::GlobalAction::OpenKeymap)
    /// or [`GlobalAction::OpenSettings`](crate::GlobalAction::OpenSettings).
    pub(super) const fn open_overlay(&mut self, overlay: FrameworkOverlayId) {
        self.overlay = Some(overlay);
    }

    /// Test-only helper: directly open a framework overlay without
    /// going through the [`GlobalAction`](crate::GlobalAction)
    /// dispatcher. Used by bar snapshot tests so they can place the
    /// framework in a specific overlay state without synthesizing a
    /// key event.
    #[cfg(test)]
    pub(crate) const fn set_overlay_for_test(&mut self, overlay: FrameworkOverlayId) {
        self.overlay = Some(overlay);
    }

    /// Close any open framework overlay. Returns `true` if an overlay
    /// was open and is now cleared, `false` otherwise. `pub(super)`
    /// because the dispatcher routes through [`Self::dismiss_framework`]
    /// rather than calling this directly.
    pub(super) const fn close_overlay(&mut self) -> bool {
        if self.overlay.is_some() {
            self.overlay = None;
            true
        } else {
            false
        }
    }

    /// Run the framework dismiss chain. Returns `true` when something
    /// was dismissed at the framework level. The free
    /// `dismiss_chain`
    /// helper (called from the
    /// [`GlobalAction::Dismiss`](crate::GlobalAction::Dismiss)
    /// dispatcher) consults this; on `false`, it falls through to the
    /// binary's registered `dismiss_fallback` hook (if any).
    ///
    /// Order:
    /// 1. Close the focused toast if no overlay covers it.
    /// 2. Else if an overlay is open, close it.
    /// 3. Else return `false`.
    pub fn dismiss_framework(&mut self) -> bool {
        let focus = self.toast_pane_focus_state();
        if let ToastFocus::PaneFocusedOn(id) = self.toasts.focused_toast_id(focus)
            && (self.overlay_bounds.is_empty() && self.app_overlay_bounds.is_empty()
                || self.toasts.hits().iter().any(|hit| {
                    hit.id == id
                        && toast_card_is_visible(
                            hit.card_rect,
                            self.overlay_bounds,
                            self.app_overlay_bounds,
                        )
                }))
            && self.toasts.dismiss(id)
        {
            return true;
        }
        self.close_overlay()
    }

    /// File path of the editor currently active on a framework
    /// overlay, if any. Returns the keymap or settings pane's
    /// [`editor_target`](crate::KeymapPane::editor_target) when the
    /// matching overlay is open, `None` otherwise. Drives the binary's
    /// status line during edits.
    #[must_use]
    pub fn editor_target_path(&self) -> Option<&Path> {
        match self.overlay {
            Some(FrameworkOverlayId::Keymap) => self.keymap_pane.editor_target(),
            Some(FrameworkOverlayId::Settings) => self.settings_pane.editor_target(),
            Some(FrameworkOverlayId::GlobalShortcuts) | None => None,
        }
    }
}

fn toast_card_is_visible(card: Rect, framework_overlay: Rect, app_overlay: Rect) -> bool {
    let framework = card.intersection(framework_overlay);
    let app = card.intersection(app_overlay);
    let covered = framework.area() + (app.area() - framework.intersection(app).area());
    covered < card.area()
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::Framework;
    use crate::AppContext;
    use crate::FocusedPane;
    use crate::FrameworkFocusId;
    use crate::FrameworkOverlayId;
    use crate::LoadedSettings;
    use crate::SettingsStore;
    use crate::ToastSettings;

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum TestPaneId {
        Foo,
        Bar,
    }

    struct TestApp {
        framework: Framework<Self>,
    }

    impl AppContext for TestApp {
        type AppPaneId = TestPaneId;
        type ToastAction = Infallible;

        fn framework(&self) -> &Framework<Self> { &self.framework }
        fn framework_mut(&mut self) -> &mut Framework<Self> { &mut self.framework }
    }

    fn fresh_app(initial: FocusedPane<TestPaneId>) -> TestApp {
        TestApp {
            framework: Framework::new(initial),
        }
    }

    #[test]
    fn an_overlay_row_pick_selects_that_row_in_each_overlay() {
        const ROW: usize = 3;
        for id in [
            FrameworkOverlayId::Settings,
            FrameworkOverlayId::Keymap,
            FrameworkOverlayId::GlobalShortcuts,
        ] {
            let mut app = fresh_app(FocusedPane::App(TestPaneId::Foo));
            app.framework.select_framework_overlay_row(id, ROW);

            let viewport = match id {
                FrameworkOverlayId::Settings => app.framework.settings_pane.viewport(),
                FrameworkOverlayId::Keymap => app.framework.keymap_pane.viewport(),
                FrameworkOverlayId::GlobalShortcuts => {
                    app.framework.global_shortcuts_pane.viewport()
                },
            };
            assert_eq!(viewport.pos(), ROW, "{id:?}");
        }
    }

    #[test]
    fn hover_routes_to_the_requested_pane_and_skips_global_shortcuts() {
        let mut framework = fresh_app(FocusedPane::App(TestPaneId::Foo)).framework;
        framework.set_hovered_row(None, 1);
        framework.set_hovered_row(Some(FrameworkOverlayId::Keymap), 2);
        framework.set_hovered_row(Some(FrameworkOverlayId::Settings), 3);
        framework.set_hovered_row(Some(FrameworkOverlayId::GlobalShortcuts), 4);
        assert_eq!(framework.toasts.viewport.hovered(), Some(1));
        assert_eq!(framework.keymap_pane.viewport().hovered(), Some(2));
        assert_eq!(framework.settings_pane.viewport().hovered(), Some(3));
        assert_eq!(framework.global_shortcuts_pane.viewport().hovered(), None);
        framework.clear_hover();
        assert_eq!(framework.toasts.viewport.hovered(), None);
        assert_eq!(framework.keymap_pane.viewport().hovered(), None);
        assert_eq!(framework.settings_pane.viewport().hovered(), None);
    }

    #[test]
    fn new_initializes_focus_and_clears_flags() {
        let app = fresh_app(FocusedPane::App(TestPaneId::Foo));
        assert_eq!(
            app.framework().focused(),
            &FocusedPane::App(TestPaneId::Foo)
        );
        assert!(!app.framework().quit_requested());
        assert!(!app.framework().restart_requested());
    }

    #[test]
    fn new_with_settings_installs_loaded_settings() {
        let mut toast_settings = ToastSettings::default();
        toast_settings.set_toasts_enabled(false);

        let framework = Framework::<TestApp>::new_with_settings(
            FocusedPane::App(TestPaneId::Foo),
            LoadedSettings {
                store: SettingsStore::empty(),
                toast_settings,
            },
        );

        assert!(!framework.toast_settings().toasts_enabled());
    }

    #[test]
    fn set_focused_updates_focus() {
        let mut app = fresh_app(FocusedPane::App(TestPaneId::Foo));
        app.framework_mut()
            .set_focused(FocusedPane::App(TestPaneId::Bar));
        assert_eq!(
            app.framework().focused(),
            &FocusedPane::App(TestPaneId::Bar)
        );

        app.framework_mut()
            .set_focused(FocusedPane::Framework(FrameworkFocusId::Toasts));
        assert_eq!(
            app.framework().focused(),
            &FocusedPane::Framework(FrameworkFocusId::Toasts),
        );
    }

    #[test]
    fn default_set_focus_on_app_context_delegates_to_framework() {
        let mut app = fresh_app(FocusedPane::App(TestPaneId::Foo));
        app.set_focus(FocusedPane::Framework(FrameworkFocusId::Toasts));
        assert_eq!(
            app.framework().focused(),
            &FocusedPane::Framework(FrameworkFocusId::Toasts),
        );
    }
}
