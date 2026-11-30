//! Integration tests for the framework's bar renderer.
//!
//! Drives [`tui_pane::render_status_bar`] from outside the crate to
//! lock the public path. Browse / focused-Toasts coverage live here;
//! the in-crate unit tests in `bar/tests.rs` cover overlay edit
//! states (Awaiting / Conflict / Editing) that need the `cfg(test)`
//! `for_test_*` constructors.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "tests should panic on unexpected values"
)]

use std::convert::Infallible;

use crossterm::event::KeyCode;
use ratatui::text::Span;
use tui_pane::AppContext;
use tui_pane::BarPalette;
use tui_pane::Bindings;
use tui_pane::FocusedPane;
use tui_pane::Framework;
use tui_pane::FrameworkFocusId;
use tui_pane::GlobalAction;
use tui_pane::Globals;
use tui_pane::Keymap;
use tui_pane::NavAction;
use tui_pane::Navigation;
use tui_pane::Pane;
use tui_pane::Shortcuts;
use tui_pane::StatusLineGlobal;
use tui_pane::render_status_bar;
use tui_pane::status_line_global_spans;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum AppPaneId {
    Project,
    Detail,
}

tui_pane::action_enum! {
    /// Test-only project pane actions.
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub enum ProjectAction {
        /// Activate the selected row.
        Activate => ("activate", "go",     "Activate row");
        /// Refresh the pane.
        Refresh  => ("refresh",  "refresh","Refresh");
    }
}

tui_pane::action_enum! {
    /// Test-only app-global actions.
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub enum AppGlobalAction {
        /// Open the finder.
        Find => ("find", "find", "Find");
    }
}

struct App {
    framework: Framework<Self>,
}

impl AppContext for App {
    type AppPaneId = AppPaneId;
    type ToastAction = Infallible;

    fn framework(&self) -> &Framework<Self> { &self.framework }
    fn framework_mut(&mut self) -> &mut Framework<Self> { &mut self.framework }
}

struct ProjectPane;

impl Pane<App> for ProjectPane {
    const APP_PANE_ID: AppPaneId = AppPaneId::Project;
}

impl Shortcuts<App> for ProjectPane {
    type Actions = ProjectAction;

    const SCOPE_NAME: &'static str = "project";

    fn defaults() -> Bindings<Self::Actions> {
        tui_pane::bindings! {
            KeyCode::Enter => ProjectAction::Activate,
            'r' => ProjectAction::Refresh,
        }
    }

    fn dispatcher() -> fn(Self::Actions, &mut App) {
        |_project_action, _ctx| { /* no-op */ }
    }
}

/// A second pane, so the pane cycle has somewhere to step. No
/// shortcuts of its own -- it is here to be tabbed to.
struct DetailPane;

impl Pane<App> for DetailPane {
    const APP_PANE_ID: AppPaneId = AppPaneId::Detail;
}

struct AppNav;

impl Navigation<App> for AppNav {
    fn dispatcher() -> fn(NavAction, FocusedPane<AppPaneId>, &mut App) {
        |_nav_action, _focused, _ctx| { /* no-op */ }
    }
}

struct AppGlobals;

impl Globals<App> for AppGlobals {
    type Actions = AppGlobalAction;

    fn render_order() -> &'static [Self::Actions] { &[AppGlobalAction::Find] }

    fn defaults() -> Bindings<Self::Actions> {
        tui_pane::bindings! { 'f' => AppGlobalAction::Find }
    }

    fn dispatcher() -> fn(Self::Actions, &mut App) {
        |_app_global_action, _ctx| { /* no-op */ }
    }
}

fn fresh(initial: FocusedPane<AppPaneId>) -> (App, Keymap<App>) {
    let mut app = App {
        framework: Framework::new(initial),
    };
    let keymap = Keymap::<App>::builder()
        .register_navigation::<AppNav>()
        .expect("register_navigation")
        .register_globals::<AppGlobals>()
        .expect("register_globals")
        .register::<ProjectPane>(ProjectPane)
        .register_pane::<DetailPane>()
        .build_into(&mut app.framework)
        .expect("build_into");
    (app, keymap)
}

fn flatten(spans: &[Span<'static>]) -> String {
    let mut s = String::new();
    for span in spans {
        s.push_str(&span.content);
    }
    s
}

#[test]
fn render_status_bar_navigable_pane_shows_every_region() {
    let (app, keymap) = fresh(FocusedPane::App(AppPaneId::Project));
    let bar_palette = BarPalette::default();
    let status_bar = render_status_bar(
        &FocusedPane::App(AppPaneId::Project),
        &app,
        &keymap,
        app.framework(),
        &bar_palette,
    );
    let nav = flatten(&status_bar.nav);
    let pane_action = flatten(&status_bar.pane_action);
    let global = flatten(&status_bar.global);

    assert!(
        nav.contains("tab"),
        "nav must show tab pane-cycle (got {nav:?})"
    );
    assert!(nav.contains('↑'), "nav must show ↑ glyph (got {nav:?})");
    assert!(
        pane_action.contains("go"),
        "pane action must show project's Activate label (got {pane_action:?})",
    );
    assert!(
        pane_action.contains("refresh"),
        "pane action must show Refresh (got {pane_action:?})",
    );
    assert!(
        global.contains("find"),
        "global must show app-globals Find (got {global:?})",
    );
    assert!(
        global.contains("quit"),
        "global must show framework's Quit (got {global:?})",
    );
}

/// The row promises a step, so it is drawn only where there is one to
/// take: a lone registered pane with no ring of its own has none.
#[test]
fn render_status_bar_lone_pane_drops_the_pane_cycle_row() {
    let mut app = App {
        framework: Framework::new(FocusedPane::App(AppPaneId::Project)),
    };
    let keymap = Keymap::<App>::builder()
        .register_navigation::<AppNav>()
        .expect("register_navigation")
        .register_globals::<AppGlobals>()
        .expect("register_globals")
        .register::<ProjectPane>(ProjectPane)
        .build_into(&mut app.framework)
        .expect("build_into");
    let status_bar = render_status_bar(
        &FocusedPane::App(AppPaneId::Project),
        &app,
        &keymap,
        app.framework(),
        &BarPalette::default(),
    );
    let nav = flatten(&status_bar.nav);

    assert!(
        nav.contains('↑'),
        "nav still shows the list keys (got {nav:?})"
    );
    assert!(
        !nav.contains("tab"),
        "one pane and no ring of its own leaves the step nowhere to go (got {nav:?})",
    );
}

#[test]
fn status_line_global_spans_follow_supplied_policy_order() {
    let (_app, keymap) = fresh(FocusedPane::App(AppPaneId::Project));
    let status_line_globals = [
        StatusLineGlobal::app(AppGlobalAction::Find),
        StatusLineGlobal::framework(GlobalAction::OpenSettings),
        StatusLineGlobal::framework(GlobalAction::Quit),
    ];

    let spans = status_line_global_spans::<App, AppGlobals>(
        &keymap,
        &status_line_globals,
        &BarPalette::default(),
    );
    let global = flatten(&spans);

    assert_contains_in_order(&global, &["find", "settings", "quit"]);
    assert!(
        !global.contains("dismiss"),
        "status-line policy omitted Dismiss, so renderer must not add it (got {global:?})",
    );
}

#[test]
fn render_status_bar_focused_toasts_renders_dismiss_in_global() {
    let (mut app, keymap) = fresh(FocusedPane::Framework(FrameworkFocusId::Toasts));
    let _ = app.framework_mut().toasts.push("Build done", "ok");
    let bar_palette = BarPalette::default();
    let status_bar = render_status_bar(
        &FocusedPane::Framework(FrameworkFocusId::Toasts),
        &app,
        &keymap,
        app.framework(),
        &bar_palette,
    );
    let pane_action = flatten(&status_bar.pane_action);
    let global = flatten(&status_bar.global);

    assert!(
        pane_action.contains("enter open"),
        "Toast focus must show ToastsAction::Activate (got {pane_action:?})",
    );
    assert!(
        global.contains("dismiss"),
        "Toast focus must show GlobalAction::Dismiss (got {global:?})",
    );
}

fn assert_contains_in_order(text: &str, needles: &[&str]) {
    let mut start = 0;
    for needle in needles {
        let Some(offset) = text[start..].find(needle) else {
            panic!("expected {needle:?} after byte {start} in {text:?}");
        };
        start += offset + needle.len();
    }
}

#[test]
fn status_bar_default_is_empty() {
    let status_bar = tui_pane::StatusBar::default();
    assert!(status_bar.is_empty());
}
