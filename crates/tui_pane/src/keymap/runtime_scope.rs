//! Runtime-scope vtable for per-pane keymap operations.
//!
//! [`Keymap<Ctx>`](super::Keymap) stores one trait object per
//! registered pane behind [`RuntimeScope<Ctx>`]. The trait is
//! `pub(crate)` — only the keymap and its builder name it. Public
//! callers reach pane operations through the convenience methods on
//! [`Keymap`](super::Keymap) ([`dispatch_app_pane`](super::Keymap::dispatch_app_pane),
//! [`render_app_pane_bar_slots`](super::Keymap::render_app_pane_bar_slots),
//! [`key_for_toml_key`](super::Keymap::key_for_toml_key) /
//! [`is_key_bound_to_toml_key`](super::Keymap::is_key_bound_to_toml_key)).
//!
//! Each trait method is a complete pane operation: typed access to
//! `P::Actions` happens **inside** [`PaneScope<Ctx, P>`]'s impl, where
//! `P: Shortcuts<Ctx>` is in scope. The trait surface itself stays
//! type-parameter-free so the keymap can hold heterogeneous panes in
//! one map.

use super::Action;
use super::Globals;
use super::KeyBind;
use super::KeyOutcome;
use super::KeySequence;
use super::Keymap;
use super::NavAction;
use super::Navigation;
use super::ScopeMap;
use super::Shortcuts;
use crate::AppContext;
use crate::BarRegion;
use crate::BarSlot;
use crate::ShortcutState;
use crate::Visibility;

/// The result of a typed application scope lookup.
pub enum AppGlobalsLookup<'a, A: Copy + Eq + std::hash::Hash> {
    /// The application has no global scope.
    Unregistered,
    /// The application registered a different action type.
    ActionTypeMismatch,
    /// The registered scope matches the requested type.
    Registered(&'a ScopeMap<A>),
}

/// Crate-private vtable for per-pane keymap operations.
pub(crate) trait RuntimeScope<Ctx: AppContext>: 'static {
    /// Resolve `bind` to an action and call the pane's dispatcher.
    /// Returns [`KeyOutcome::Consumed`] on a hit; [`KeyOutcome::Unhandled`]
    /// when no binding matches.
    fn dispatch_key(&self, bind: &KeyBind, ctx: &mut Ctx) -> KeyOutcome;

    /// Bar slots already reduced to label + key + state + visibility.
    /// Slots with [`Visibility::Hidden`] or no bound key are dropped
    /// from the returned `Vec`.
    fn render_bar_slots(&self, ctx: &Ctx) -> Vec<RenderedSlot>;

    /// Reverse lookup: TOML key string → bound [`KeySequence`].
    /// Returns `None` if `key` does not name an action in this scope's
    /// action enum, or if the named action has no binding.
    fn key_for_toml_key(&self, key: &str) -> Option<KeySequence>;

    /// Reverse lookup: TOML key string → every bound [`KeySequence`].
    /// Returns an empty vector if `key` does not name an action in
    /// this scope's action enum, or if the named action has no
    /// binding.
    fn keys_for_toml_key(&self, key: &str) -> Vec<KeySequence>;

    /// Predicate form of [`Self::key_for_toml_key`] that checks every
    /// key bound to the action, not just its primary display key.
    fn is_key_bound_to_toml_key(&self, key: &str, bind: &KeyBind) -> bool;

    /// Help-overlay rows for this scope. Returns one
    /// [`KeymapHelpRow::header`] followed by one row per action in
    /// declaration order, each carrying the resolved binding.
    fn help_rows(&self) -> Vec<KeymapHelpRow>;

    /// TOML action keys in declaration order. Used by the help
    /// overlay's TOML writer to walk every action even when no
    /// binding currently exists. Mirror of [`Self::help_rows`] without
    /// the header / descriptions.
    fn toml_action_keys(&self) -> Vec<&'static str>;

    /// TOML table name for the scope (e.g. `"project_list"`). Used by
    /// the help-overlay TOML writer to label sections.
    fn scope_name(&self) -> &'static str;
}

/// One bar slot, fully resolved for the renderer.
///
/// Pre-resolves everything the typed scope used to expose piecemeal so
/// no typed action enum has to cross the trait. Hidden slots and
/// unbound slots are dropped before this struct is built; `visibility`
/// is preserved on the struct so renderers can still distinguish
/// current visible-ness without requiring another lookup.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RenderedSlot {
    /// Which bar region this slot belongs to.
    pub region:         BarRegion,
    /// The action's bar label (e.g. `"activate"`).
    pub label:          &'static str,
    /// The currently bound key.
    pub key:            KeySequence,
    /// Active vs greyed-out.
    pub shortcut_state: ShortcutState,
    /// Always [`Visibility::Visible`] in the returned `Vec` (hidden
    /// slots are dropped); kept on the struct for renderer
    /// uniformity.
    pub visibility:     Visibility,
    /// Secondary key for paired bar rows. `None` means this is a
    /// normal single-key slot; `Some` means render `{key}/{secondary}`
    /// with the slot's shared `label`.
    pub secondary_key:  Option<KeySequence>,
}

/// One row in the framework-owned global shortcut help overlay.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct GlobalShortcutRow {
    /// Heading under which the row is rendered.
    pub section:     &'static str,
    /// TOML scope containing the action.
    pub scope:       &'static str,
    /// Stable TOML action key used to open the selected row in the
    /// keymap editor.
    pub action:      &'static str,
    /// Human-readable action description.
    pub description: &'static str,
    /// Currently bound display key. `None` keeps registered but
    /// unbound actions visible in the help list.
    pub key:         Option<KeySequence>,
}

/// Kind of row rendered by the keymap help overlay.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum KeymapHelpRowKind {
    /// Section heading row that precedes a scope's action rows.
    Header,
    /// Selectable action row with an optional key binding.
    Action,
}

/// One row of the keymap help overlay built from a registered scope.
///
/// Headers have empty `action` / `description` / `bind` fields. Action
/// rows carry the current resolved binding, or `None` when no key is
/// assigned. `scope` is the TOML table name (e.g. `"project_list"`) and
/// `action` is the TOML action key, both stable across renames.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct KeymapHelpRow {
    /// Human-readable section heading (e.g. `"Project List"`).
    pub section:     &'static str,
    /// TOML scope name (e.g. `"project_list"`).
    pub scope:       &'static str,
    /// TOML action key for the row (e.g. `"expand_all"`). Empty for
    /// headers.
    pub action:      &'static str,
    /// Human-readable description for the row. Empty for headers.
    pub description: &'static str,
    /// Resolved binding for action rows; `None` keeps registered but
    /// unbound actions visible. Always `None` for headers.
    pub bind:        Option<KeySequence>,
    /// Whether this row is a section heading or an action row.
    pub row_kind:    KeymapHelpRowKind,
}

impl KeymapHelpRow {
    pub(super) const fn header(section: &'static str, scope: &'static str) -> Self {
        Self {
            section,
            scope,
            action: "",
            description: "",
            bind: None,
            row_kind: KeymapHelpRowKind::Header,
        }
    }
}

/// The single implementor of [`RuntimeScope<Ctx>`]. Captures the
/// typed pane and its bindings at registration time so the impl can
/// call `P::dispatcher()`, `P::Actions::from_toml_key`, `P::bar_slots`,
/// etc. without leaking `P` into the trait.
pub(super) struct PaneScope<Ctx: AppContext + 'static, P: Shortcuts<Ctx>> {
    pub(super) pane:     P,
    pub(super) bindings: ScopeMap<P::Actions>,
}

impl<Ctx: AppContext + 'static, P: Shortcuts<Ctx>> RuntimeScope<Ctx> for PaneScope<Ctx, P> {
    fn dispatch_key(&self, bind: &KeyBind, ctx: &mut Ctx) -> KeyOutcome {
        self.bindings
            .action_for(bind)
            .map_or(KeyOutcome::Unhandled, |action| {
                P::dispatcher()(action, ctx);
                KeyOutcome::Consumed
            })
    }

    fn render_bar_slots(&self, ctx: &Ctx) -> Vec<RenderedSlot> {
        self.pane
            .bar_slots(ctx)
            .into_iter()
            .filter_map(|(bar_region, slot)| match slot {
                BarSlot::Single(action) => {
                    let visibility = self.pane.visibility(action, ctx);
                    if matches!(visibility, Visibility::Hidden) {
                        return None;
                    }
                    let key = self.bindings.key_for(action).cloned()?;
                    Some(RenderedSlot {
                        region: bar_region,
                        label: self.pane.bar_label(action, ctx),
                        key,
                        shortcut_state: self.pane.state(action, ctx),
                        visibility,
                        secondary_key: None,
                    })
                },
                BarSlot::Paired(primary, secondary, label) => {
                    let primary_visibility = self.pane.visibility(primary, ctx);
                    let secondary_visibility = self.pane.visibility(secondary, ctx);
                    if matches!(primary_visibility, Visibility::Hidden)
                        || matches!(secondary_visibility, Visibility::Hidden)
                    {
                        return None;
                    }
                    let key = self.bindings.key_for(primary).cloned()?;
                    let secondary_key = self.bindings.key_for(secondary).cloned()?;
                    Some(RenderedSlot {
                        region: bar_region,
                        label,
                        key,
                        shortcut_state: self.pane.state(primary, ctx),
                        visibility: primary_visibility,
                        secondary_key: Some(secondary_key),
                    })
                },
            })
            .collect()
    }

    fn key_for_toml_key(&self, key: &str) -> Option<KeySequence> {
        let action = P::Actions::from_toml_key(key)?;
        self.bindings.key_for(action).cloned()
    }

    fn keys_for_toml_key(&self, key: &str) -> Vec<KeySequence> {
        let Some(action) = P::Actions::from_toml_key(key) else {
            return Vec::new();
        };
        self.bindings.display_keys_for(action).to_vec()
    }

    fn is_key_bound_to_toml_key(&self, key: &str, bind: &KeyBind) -> bool {
        let Some(action) = P::Actions::from_toml_key(key) else {
            return false;
        };
        self.bindings.action_for(bind) == Some(action)
    }

    fn help_rows(&self) -> Vec<KeymapHelpRow> {
        let mut keymap_help_rows = Vec::with_capacity(P::Actions::ALL.len() + 1);
        keymap_help_rows.push(KeymapHelpRow::header(P::SECTION_NAME, P::SCOPE_NAME));
        keymap_help_rows.extend(P::Actions::ALL.iter().copied().map(|action| KeymapHelpRow {
            section:     P::SECTION_NAME,
            scope:       P::SCOPE_NAME,
            action:      action.toml_key(),
            description: action.description(),
            bind:        self.bindings.display_keys_for(action).first().cloned(),
            row_kind:    KeymapHelpRowKind::Action,
        }));
        keymap_help_rows
    }

    fn toml_action_keys(&self) -> Vec<&'static str> {
        P::Actions::ALL.iter().map(|a| a.toml_key()).collect()
    }

    fn scope_name(&self) -> &'static str { P::SCOPE_NAME }
}

/// Materialize bar slots for a generic action enum + scope map. Used
/// by the type-erased nav / globals render fns the bar reads.
///
/// `region` controls the [`BarRegion`] tag every produced slot
/// carries. Actions with no bound key are dropped.
pub(super) fn slots_from_scope<A: Action>(
    region: BarRegion,
    actions: &'static [A],
    scope: &ScopeMap<A>,
) -> Vec<RenderedSlot> {
    actions
        .iter()
        .copied()
        .filter_map(|action| {
            let key = scope.key_for(action).cloned()?;
            Some(RenderedSlot {
                region,
                label: action.bar_label(),
                key,
                shortcut_state: ShortcutState::Enabled,
                visibility: Visibility::Visible,
                secondary_key: None,
            })
        })
        .collect()
}

/// `N`-monomorphized renderer the keymap stores at
/// [`KeymapBuilder::register_navigation`](crate::KeymapBuilder::register_navigation)
/// time. The bar reads it via
/// [`Keymap::render_navigation_slots`](Keymap::render_navigation_slots).
///
/// Emits one [`BarRegion::Nav`] slot per [`Action::ALL`] entry in the
/// app's navigation enum that has a bound key. The bar's
/// `nav_region.rs` reduces these to the rendered nav row.
pub(super) fn render_navigation_slots<Ctx: AppContext + 'static>(
    keymap: &Keymap<Ctx>,
) -> Vec<RenderedSlot> {
    let Some(scope) = keymap.navigation() else {
        return Vec::new();
    };
    slots_from_scope(BarRegion::Nav, NavAction::ALL, scope)
}

/// `G`-monomorphized renderer the keymap stores at
/// [`KeymapBuilder::register_globals`](crate::KeymapBuilder::register_globals)
/// time. See [`render_navigation_slots`].
pub(super) fn render_app_globals_slots<Ctx: AppContext + 'static, G: Globals<Ctx>>(
    keymap: &Keymap<Ctx>,
) -> Vec<RenderedSlot> {
    let Some(scope) = keymap.globals::<G>() else {
        return Vec::new();
    };
    slots_from_scope(BarRegion::Global, G::render_order(), scope)
}

/// `G`-monomorphized renderer for the framework-owned global
/// shortcut overlay.
pub(super) fn render_app_global_shortcut_rows<Ctx: AppContext + 'static, G: Globals<Ctx>>(
    keymap: &Keymap<Ctx>,
) -> Vec<GlobalShortcutRow> {
    let Some(scope) = keymap.globals::<G>() else {
        return Vec::new();
    };
    G::Actions::ALL
        .iter()
        .copied()
        .map(|action| GlobalShortcutRow {
            section:     "Global Shortcuts",
            scope:       "global",
            action:      action.toml_key(),
            description: action.description(),
            key:         scope.key_for(action).cloned(),
        })
        .collect()
}

/// `N`-monomorphized renderer for the keymap help overlay's
/// navigation section. Emits one [`KeymapHelpRow::header`] (with
/// `N::SECTION_NAME`) followed by one row per [`Action::ALL`] entry.
pub(super) fn keymap_help_rows_for_navigation<Ctx: AppContext + 'static, N: Navigation<Ctx>>(
    keymap: &Keymap<Ctx>,
) -> Vec<KeymapHelpRow> {
    let Some(scope) = keymap.navigation() else {
        return Vec::new();
    };
    let mut keymap_help_rows = Vec::with_capacity(NavAction::ALL.len() + 1);
    keymap_help_rows.push(KeymapHelpRow::header(N::SECTION_NAME, N::SCOPE_NAME));
    keymap_help_rows.extend(NavAction::ALL.iter().copied().map(|action| KeymapHelpRow {
        section:     N::SECTION_NAME,
        scope:       N::SCOPE_NAME,
        action:      action.toml_key(),
        description: action.description(),
        bind:        scope.display_keys_for(action).first().cloned(),
        row_kind:    KeymapHelpRowKind::Action,
    }));
    keymap_help_rows
}

/// `G`-monomorphized renderer for the keymap help overlay's
/// app-globals section. Section name comes from [`Globals::SECTION_NAME`].
pub(super) fn keymap_help_rows_for_app_globals<Ctx: AppContext + 'static, G: Globals<Ctx>>(
    keymap: &Keymap<Ctx>,
) -> Vec<KeymapHelpRow> {
    let Some(scope) = keymap.globals::<G>() else {
        return Vec::new();
    };
    G::Actions::ALL
        .iter()
        .copied()
        .map(|action| KeymapHelpRow {
            section:     G::SECTION_NAME,
            scope:       G::SCOPE_NAME,
            action:      action.toml_key(),
            description: action.description(),
            bind:        scope.display_keys_for(action).first().cloned(),
            row_kind:    KeymapHelpRowKind::Action,
        })
        .collect()
}

/// TOML-action-keys collector for the navigation scope. Used by the
/// keymap TOML writer to enumerate every action regardless of whether
/// it currently has a binding. The action set is framework-owned, so
/// this is not parameterized by the app's `Navigation` impl.
pub(super) fn navigation_toml_action_keys<Ctx: AppContext + 'static>(
    _: &Keymap<Ctx>,
) -> Vec<&'static str> {
    NavAction::ALL
        .iter()
        .map(|nav_action| nav_action.toml_key())
        .collect()
}

/// `G`-monomorphized TOML-action-keys collector for the app-globals
/// scope. Mirror of [`navigation_toml_action_keys`].
pub(super) fn app_globals_toml_action_keys<Ctx: AppContext + 'static, G: Globals<Ctx>>(
    _: &Keymap<Ctx>,
) -> Vec<&'static str> {
    G::Actions::ALL.iter().map(|a| a.toml_key()).collect()
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::AtomicUsize;
    use core::sync::atomic::Ordering;
    use std::convert::Infallible;

    use crossterm::event::KeyCode;

    use super::PaneScope;
    use super::RenderedSlot;
    use super::RuntimeScope;
    use crate::AppContext;
    use crate::BarRegion;
    use crate::BarSlot;
    use crate::FocusedPane;
    use crate::Framework;
    use crate::Pane;
    use crate::ShortcutState;
    use crate::Visibility;
    use crate::keymap::Bindings;
    use crate::keymap::KeyBind;
    use crate::keymap::KeyOutcome;
    use crate::keymap::Shortcuts;

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum TestPaneId {
        Foo,
    }

    crate::action_enum! {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum FooAction {
            Activate => ("activate", "go",    "Activate row");
            Clean    => ("clean",    "clean", "Clean target");
        }
    }

    struct TestApp {
        framework:  Framework<Self>,
        dispatched: AtomicUsize,
    }

    impl AppContext for TestApp {
        type AppPaneId = TestPaneId;
        type ToastAction = Infallible;

        fn framework(&self) -> &Framework<Self> { &self.framework }
        fn framework_mut(&mut self) -> &mut Framework<Self> { &mut self.framework }
    }

    struct FooPane;

    impl Pane<TestApp> for FooPane {
        const APP_PANE_ID: TestPaneId = TestPaneId::Foo;
    }

    impl Shortcuts<TestApp> for FooPane {
        type Actions = FooAction;

        const SCOPE_NAME: &'static str = "foo";

        fn defaults() -> Bindings<Self::Actions> {
            crate::bindings! {
                KeyCode::Enter => FooAction::Activate,
                'c' => FooAction::Clean,
            }
        }

        fn dispatcher() -> fn(Self::Actions, &mut TestApp) {
            |_foo_action, ctx| {
                ctx.dispatched.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    fn fresh_app() -> TestApp {
        TestApp {
            framework:  Framework::new(FocusedPane::App(TestPaneId::Foo)),
            dispatched: AtomicUsize::new(0),
        }
    }

    fn fresh_scope() -> PaneScope<TestApp, FooPane> {
        PaneScope {
            pane:     FooPane,
            bindings: FooPane::defaults().into_scope_map(),
        }
    }

    #[test]
    fn dispatch_consumed_on_match_and_calls_dispatcher() {
        let scope = fresh_scope();
        let mut test_app = fresh_app();
        let key_outcome = scope.dispatch_key(&KeyCode::Enter.into(), &mut test_app);
        assert_eq!(key_outcome, KeyOutcome::Consumed);
        assert_eq!(test_app.dispatched.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dispatch_unhandled_on_miss_does_not_call_dispatcher() {
        let scope = fresh_scope();
        let mut test_app = fresh_app();
        let key_outcome = scope.dispatch_key(&'z'.into(), &mut test_app);
        assert_eq!(key_outcome, KeyOutcome::Unhandled);
        assert_eq!(test_app.dispatched.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn render_bar_slots_resolves_label_key_and_state() {
        let scope = fresh_scope();
        let test_app = fresh_app();
        let rendered_slots = scope.render_bar_slots(&test_app);
        assert_eq!(rendered_slots.len(), 2);
        assert_eq!(
            rendered_slots[0],
            RenderedSlot {
                region:         BarRegion::PaneAction,
                label:          "go",
                key:            KeyBind::from(KeyCode::Enter).into(),
                shortcut_state: ShortcutState::Enabled,
                visibility:     Visibility::Visible,
                secondary_key:  None,
            },
        );
        assert_eq!(
            rendered_slots[1],
            RenderedSlot {
                region:         BarRegion::PaneAction,
                label:          "clean",
                key:            KeyBind::from('c').into(),
                shortcut_state: ShortcutState::Enabled,
                visibility:     Visibility::Visible,
                secondary_key:  None,
            },
        );
    }

    #[test]
    fn render_bar_slots_drops_hidden_slots() {
        struct HidesActivate;
        impl Pane<TestApp> for HidesActivate {
            const APP_PANE_ID: TestPaneId = TestPaneId::Foo;
        }
        impl Shortcuts<TestApp> for HidesActivate {
            type Actions = FooAction;
            const SCOPE_NAME: &'static str = "hides";
            fn defaults() -> Bindings<Self::Actions> { FooPane::defaults() }
            fn dispatcher() -> fn(Self::Actions, &mut TestApp) { FooPane::dispatcher() }
            fn visibility(&self, action: Self::Actions, _: &TestApp) -> Visibility {
                match action {
                    FooAction::Activate => Visibility::Hidden,
                    FooAction::Clean => Visibility::Visible,
                }
            }
        }

        let scope = PaneScope {
            pane:     HidesActivate,
            bindings: HidesActivate::defaults().into_scope_map(),
        };
        let test_app = fresh_app();
        let rendered_slots = scope.render_bar_slots(&test_app);
        assert_eq!(rendered_slots.len(), 1);
        assert_eq!(rendered_slots[0].label, "clean");
    }

    #[test]
    fn render_bar_slots_preserves_paired_secondary_key_and_label() {
        struct PairedPane;
        impl Pane<TestApp> for PairedPane {
            const APP_PANE_ID: TestPaneId = TestPaneId::Foo;
        }
        impl Shortcuts<TestApp> for PairedPane {
            type Actions = FooAction;
            const SCOPE_NAME: &'static str = "paired";
            fn defaults() -> Bindings<Self::Actions> { FooPane::defaults() }
            fn dispatcher() -> fn(Self::Actions, &mut TestApp) { FooPane::dispatcher() }
            fn bar_slots(&self, _: &TestApp) -> Vec<(BarRegion, BarSlot<Self::Actions>)> {
                vec![(
                    BarRegion::PaneAction,
                    BarSlot::Paired(FooAction::Activate, FooAction::Clean, "/"),
                )]
            }
        }

        let scope = PaneScope {
            pane:     PairedPane,
            bindings: PairedPane::defaults().into_scope_map(),
        };
        let test_app = fresh_app();
        let rendered_slots = scope.render_bar_slots(&test_app);
        assert_eq!(rendered_slots.len(), 1);
        assert_eq!(rendered_slots[0].label, "/");
        assert_eq!(rendered_slots[0].key, KeyBind::from(KeyCode::Enter));
        assert_eq!(
            rendered_slots[0].secondary_key,
            Some(KeyBind::from('c').into())
        );
    }

    #[test]
    fn key_for_toml_key_round_trips_known_actions() {
        let scope = fresh_scope();
        assert_eq!(
            scope.key_for_toml_key("activate"),
            Some(KeyBind::from(KeyCode::Enter).into()),
        );
        assert_eq!(
            scope.key_for_toml_key("clean"),
            Some(KeyBind::from('c').into())
        );
    }

    #[test]
    fn key_for_toml_key_unknown_action_returns_none() {
        let scope = fresh_scope();
        assert!(scope.key_for_toml_key("frobnicate").is_none());
    }

    #[test]
    fn dispatch_through_trait_object() {
        let scope = fresh_scope();
        let runtime_scope: &dyn RuntimeScope<TestApp> = &scope;
        let mut test_app = fresh_app();
        let key_outcome = runtime_scope.dispatch_key(&KeyCode::Enter.into(), &mut test_app);
        assert_eq!(key_outcome, KeyOutcome::Consumed);
    }
}
