//! Cross-crate use of the `tui_pane` macros and public types.
//!
//! Compiled as a separate crate that depends on `tui_pane`. Locks the
//! `$crate::*` paths inside the macro expansions and the flat-namespace
//! root re-exports (`tui_pane::BarSlot`, `tui_pane::BarRegion`, etc.)
//! against accidental breakage when the trait or re-export layout
//! shifts.

use std::convert::Infallible;

use crossterm::event::KeyCode;
use crossterm::event::KeyModifiers;
use tui_pane::Action;
use tui_pane::AppContext;
use tui_pane::BarRegion;
use tui_pane::BarSlot;
use tui_pane::Bindings;
use tui_pane::FocusedPane;
use tui_pane::Framework;
use tui_pane::FrameworkFocusId;
use tui_pane::Globals;
use tui_pane::KeyBind;
use tui_pane::KeySequence;
use tui_pane::Mode;
use tui_pane::NavAction;
use tui_pane::Navigation;
use tui_pane::Pane;
use tui_pane::ShortcutState;
use tui_pane::Shortcuts;
use tui_pane::Visibility;

tui_pane::action_enum! {
    /// Cross-crate test actions.
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub enum CrossCrateAction {
        /// First fixture variant.
        Alpha => ("alpha", "alpha", "Alpha");
        /// Second fixture variant.
        Beta  => ("beta",  "beta",  "Beta");
        /// Third fixture variant.
        Gamma => ("gamma", "gamma", "Gamma");
    }
}

tui_pane::action_enum! {
    /// Cross-crate test actions using the two-positional macro form.
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub enum CrossCrateShortAction {
        /// Activate the focused row.
        Activate => ("activate", "Activate");
        /// Clean the project workspace.
        Clean    => ("clean",    "Clean project");
    }
}

#[test]
fn action_enum_two_positional_form_works_from_outside_crate() {
    assert_eq!(CrossCrateShortAction::Activate.toml_key(), "activate");
    assert_eq!(CrossCrateShortAction::Activate.bar_label(), "activate");
    assert_eq!(CrossCrateShortAction::Activate.description(), "Activate");
    assert_eq!(CrossCrateShortAction::Clean.bar_label(), "clean");
    assert_eq!(
        CrossCrateShortAction::ALL,
        &[
            CrossCrateShortAction::Activate,
            CrossCrateShortAction::Clean
        ],
    );
    assert_eq!(
        CrossCrateShortAction::from_toml_key("clean"),
        Some(CrossCrateShortAction::Clean),
    );
}

#[test]
fn action_enum_macro_works_from_outside_crate() {
    assert_eq!(
        CrossCrateAction::ALL,
        &[
            CrossCrateAction::Alpha,
            CrossCrateAction::Beta,
            CrossCrateAction::Gamma,
        ]
    );
    assert_eq!(CrossCrateAction::Alpha.toml_key(), "alpha");
    assert_eq!(CrossCrateAction::Beta.bar_label(), "beta");
    assert_eq!(CrossCrateAction::Beta.description(), "Beta");
    assert_eq!(
        CrossCrateAction::from_toml_key("gamma"),
        Some(CrossCrateAction::Gamma),
    );
    assert_eq!(CrossCrateAction::from_toml_key("zzz"), None);
}

#[test]
fn display_impl_works_from_outside_crate() {
    assert_eq!(format!("{}", CrossCrateAction::Beta), "Beta");
}

#[test]
fn bindings_macro_works_from_outside_crate() {
    let table = tui_pane::bindings! {
        KeyCode::Enter => CrossCrateAction::Alpha,
        [KeyBind::from('b'), KeyBind::from(KeyCode::F(1))] => CrossCrateAction::Beta,
        KeyBind::ctrl(KeyBind::shift('g')) => CrossCrateAction::Gamma,
    };
    let scope_map = table.into_scope_map();

    assert_eq!(
        scope_map.action_for(&KeyBind::from(KeyCode::Enter)),
        Some(CrossCrateAction::Alpha),
    );
    assert_eq!(
        scope_map.action_for(&KeyBind::from('b')),
        Some(CrossCrateAction::Beta),
    );
    assert_eq!(
        scope_map.action_for(&KeyBind::from(KeyCode::F(1))),
        Some(CrossCrateAction::Beta),
    );
    assert_eq!(
        scope_map
            .key_for(CrossCrateAction::Beta)
            .and_then(KeySequence::single_key),
        Some(KeyBind::from('b')),
        "first key in list arm is primary",
    );

    let key_bind = KeyBind {
        code: KeyCode::Char('g'),
        mods: KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    };
    assert_eq!(
        scope_map.action_for(&key_bind),
        Some(CrossCrateAction::Gamma),
        "Ctrl+Shift composition survives macro expansion",
    );
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum CrossCratePaneId {
    Alpha,
}

struct CrossCrateApp {
    framework: Framework<Self>,
}

impl AppContext for CrossCrateApp {
    type AppPaneId = CrossCratePaneId;
    type ToastAction = Infallible;

    fn framework(&self) -> &Framework<Self> { &self.framework }
    fn framework_mut(&mut self) -> &mut Framework<Self> { &mut self.framework }
}

#[test]
fn framework_skeleton_reachable_from_outside_crate() {
    let mut cross_crate_app = CrossCrateApp {
        framework: Framework::new(FocusedPane::App(CrossCratePaneId::Alpha)),
    };

    assert_eq!(
        cross_crate_app.framework().focused(),
        &FocusedPane::App(CrossCratePaneId::Alpha),
    );
    assert!(!cross_crate_app.framework().quit_requested());
    assert!(!cross_crate_app.framework().restart_requested());

    cross_crate_app.set_focus(FocusedPane::Framework(FrameworkFocusId::Toasts));
    assert_eq!(
        cross_crate_app.framework().focused(),
        &FocusedPane::Framework(FrameworkFocusId::Toasts),
    );
}

const fn no_op_text_input(_: KeyBind, _: &mut CrossCrateApp) {}

#[test]
fn bar_primitives_reachable_from_outside_crate() {
    let single_bar_slot: BarSlot<CrossCrateAction> = BarSlot::Single(CrossCrateAction::Alpha);
    let paired_bar_slot: BarSlot<CrossCrateAction> =
        BarSlot::Paired(CrossCrateAction::Alpha, CrossCrateAction::Beta, "/");

    assert_eq!(single_bar_slot, BarSlot::Single(CrossCrateAction::Alpha));
    assert_eq!(
        paired_bar_slot,
        BarSlot::Paired(CrossCrateAction::Alpha, CrossCrateAction::Beta, "/"),
    );

    assert_eq!(
        BarRegion::ALL,
        &[BarRegion::Nav, BarRegion::PaneAction, BarRegion::Global],
    );

    assert_ne!(ShortcutState::Enabled, ShortcutState::Disabled);

    let navigable_mode: Mode<CrossCrateApp> = Mode::Navigable;
    let static_mode: Mode<CrossCrateApp> = Mode::Static;
    let text_input_mode: Mode<CrossCrateApp> = Mode::TextInput(no_op_text_input);
    assert!(matches!(navigable_mode, Mode::Navigable));
    assert!(matches!(static_mode, Mode::Static));
    assert!(matches!(text_input_mode, Mode::TextInput(_)));

    assert_eq!(Visibility::Visible, Visibility::Visible);
    assert_ne!(Visibility::Visible, Visibility::Hidden);
}

tui_pane::action_enum! {
    /// Cross-crate test navigation actions.
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub enum CrossCrateNavAction {
        /// Move up.
        Up    => ("up",    "up",    "Move up");
        /// Move down.
        Down  => ("down",  "down",  "Move down");
        /// Move left.
        Left  => ("left",  "left",  "Move left");
        /// Move right.
        Right => ("right", "right", "Move right");
        /// Jump to the start.
        Home  => ("home",  "home",  "Jump to start");
        /// Jump to the end.
        End   => ("end",   "end",   "Jump to end");
    }
}

tui_pane::action_enum! {
    /// Cross-crate test app-global actions.
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub enum CrossCrateGlobalAction {
        /// Open the finder overlay.
        Find   => ("find",   "find",   "Open finder");
        /// Rescan the workspace.
        Rescan => ("rescan", "rescan", "Rescan");
    }
}

struct CrossCratePane;

impl Pane<CrossCrateApp> for CrossCratePane {
    const APP_PANE_ID: CrossCratePaneId = CrossCratePaneId::Alpha;
}

impl Shortcuts<CrossCrateApp> for CrossCratePane {
    type Actions = CrossCrateAction;

    const SCOPE_NAME: &'static str = "cross_crate";

    fn defaults() -> Bindings<Self::Actions> {
        tui_pane::bindings! {
            KeyCode::Enter => CrossCrateAction::Alpha,
            'b' => CrossCrateAction::Beta,
            'g' => CrossCrateAction::Gamma,
        }
    }

    fn dispatcher() -> fn(Self::Actions, &mut CrossCrateApp) {
        |_cross_crate_action, _ctx| { /* no-op for the smoke test */ }
    }
}

struct CrossCrateNavigation;

impl Navigation<CrossCrateApp> for CrossCrateNavigation {
    fn dispatcher() -> fn(NavAction, FocusedPane<CrossCratePaneId>, &mut CrossCrateApp) {
        |_nav_action, _focused, _ctx| { /* no-op for the smoke test */ }
    }
}

struct CrossCrateGlobals;

impl Globals<CrossCrateApp> for CrossCrateGlobals {
    type Actions = CrossCrateGlobalAction;

    fn render_order() -> &'static [Self::Actions] {
        &[CrossCrateGlobalAction::Find, CrossCrateGlobalAction::Rescan]
    }

    fn defaults() -> Bindings<Self::Actions> {
        tui_pane::bindings! {
            'f' => CrossCrateGlobalAction::Find,
            KeyCode::F(5) => CrossCrateGlobalAction::Rescan,
        }
    }

    fn dispatcher() -> fn(Self::Actions, &mut CrossCrateApp) {
        |_cross_crate_global_action, _ctx| { /* no-op for the smoke test */ }
    }
}

#[test]
fn shortcuts_trait_works_from_outside_crate() {
    let cross_crate_app = CrossCrateApp {
        framework: Framework::new(FocusedPane::App(CrossCratePaneId::Alpha)),
    };
    let cross_crate_pane = CrossCratePane;

    assert_eq!(
        <CrossCratePane as Shortcuts<CrossCrateApp>>::SCOPE_NAME,
        "cross_crate"
    );
    assert_eq!(
        <CrossCratePane as Pane<CrossCrateApp>>::APP_PANE_ID,
        CrossCratePaneId::Alpha,
    );
    assert_eq!(
        cross_crate_pane.visibility(CrossCrateAction::Alpha, &cross_crate_app),
        Visibility::Visible,
    );
    assert_eq!(
        cross_crate_pane.state(CrossCrateAction::Beta, &cross_crate_app),
        ShortcutState::Enabled
    );

    let slots = cross_crate_pane.bar_slots(&cross_crate_app);
    assert_eq!(slots.len(), 3);
    assert_eq!(
        slots[0],
        (
            BarRegion::PaneAction,
            BarSlot::Single(CrossCrateAction::Alpha)
        )
    );

    let query: fn(&CrossCrateApp) -> Mode<CrossCrateApp> =
        <CrossCratePane as Pane<CrossCrateApp>>::mode();
    assert!(matches!(query(&cross_crate_app), Mode::Navigable));
    assert_eq!(CrossCratePane::vim_extras(), []);

    let scope_map = CrossCratePane::defaults().into_scope_map();
    assert_eq!(
        scope_map.action_for(&KeyCode::Enter.into()),
        Some(CrossCrateAction::Alpha),
    );
}

#[test]
fn navigation_trait_works_from_outside_crate() {
    assert_eq!(
        <CrossCrateNavigation as Navigation<CrossCrateApp>>::SCOPE_NAME,
        "navigation",
    );
}

#[test]
fn globals_trait_works_from_outside_crate() {
    assert_eq!(
        <CrossCrateGlobals as Globals<CrossCrateApp>>::SCOPE_NAME,
        "global",
    );
    assert_eq!(
        CrossCrateGlobals::render_order(),
        &[CrossCrateGlobalAction::Find, CrossCrateGlobalAction::Rescan],
    );
    let scope_map = CrossCrateGlobals::defaults().into_scope_map();
    assert_eq!(
        scope_map.action_for(&'f'.into()),
        Some(CrossCrateGlobalAction::Find),
    );
}
