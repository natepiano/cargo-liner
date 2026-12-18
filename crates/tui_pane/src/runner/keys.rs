//! The key dispatch ladder, and the keys each framework overlay owns.

use std::rc::Rc;

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;

use super::app::TerminalApp;
use crate::FrameworkOverlayId;
use crate::GlobalAction;
use crate::Globals;
use crate::KeyBind;
use crate::KeyOutcome;
use crate::Keymap;
use crate::Navigation;
use crate::OverlayAction;
use crate::SettingStep;
use crate::SettingsCommand;
use crate::SettingsNavigation;
use crate::matches_open_overlay_toggle;
use crate::overlay_is_in_text_mode;

/// Dispatch one key press through the ladder.
///
/// The app's modal is asked first and owns every key while it is open
/// ([`TerminalApp::modal_key`]). An open framework overlay comes next:
/// the key that opened it closes it, and everything else is the
/// overlay's. Then [`TerminalApp::attract_key`], then the framework
/// globals, then the app's own globals scope.
pub fn dispatch_key<A: TerminalApp>(app: &mut A, key: KeyEvent) {
    // `keymap` is re-borrowed every key: rebinding in the keymap overlay
    // swaps the whole map out from under the dispatch.
    let keymap: Rc<Keymap<A>> = app.keymap();
    let key_bind = KeyBind::from(key);
    if app.modal_key(&keymap, &key_bind) == KeyOutcome::Consumed {
        return;
    }
    if let Some(framework_overlay_id) = app.framework().overlay() {
        let in_text_mode = overlay_is_in_text_mode(app.framework(), framework_overlay_id);
        if let Some(global_action) = keymap.framework_globals().action_for(&key_bind)
            && !in_text_mode
            && matches_open_overlay_toggle(global_action, framework_overlay_id)
        {
            keymap.dispatch_framework_global(global_action, app);
            return;
        }
        dispatch_overlay_key(app, &keymap, framework_overlay_id, key_bind);
        return;
    }
    if app.attract_key(&keymap, &key_bind) == KeyOutcome::Consumed {
        return;
    }
    if let Some(global_action) = keymap.framework_globals().action_for(&key_bind) {
        keymap.dispatch_framework_global(global_action, app);
        return;
    }
    if let Some(action) = keymap
        .globals::<A::AppGlobals>()
        .and_then(|scope_map| scope_map.action_for(&key_bind))
    {
        A::AppGlobals::dispatcher()(action, app);
    }
}

/// Route the key to the open overlay.
/// `dispatch_keymap_key` checks capture first because each key can replace a binding during
/// capture.
fn dispatch_overlay_key<A: TerminalApp>(
    app: &mut A,
    keymap: &Keymap<A>,
    framework_overlay_id: FrameworkOverlayId,
    key_bind: KeyBind,
) {
    match framework_overlay_id {
        FrameworkOverlayId::Settings => dispatch_settings_key(app, keymap, key_bind),
        FrameworkOverlayId::Keymap => {
            dispatch_keymap_key(app, keymap, key_bind, key_bind.code, |_| false);
        },
        FrameworkOverlayId::GlobalShortcuts => {
            dispatch_global_shortcuts_key(app, keymap, key_bind, key_bind.code, |app| {
                keymap.dispatch_framework_global(GlobalAction::Dismiss, app);
            });
        },
    }
}

/// Capture a replacement binding before the application handles text or editor keys.
/// Then try the overlay actions and the normalized navigation key.
pub fn dispatch_keymap_key<A: crate::KeymapEditContext + 'static>(
    app: &mut A,
    keymap: &Keymap<A>,
    key_bind: KeyBind,
    navigation: KeyCode,
    handle_app_key: impl FnOnce(&mut A) -> bool,
) {
    if app.framework().keymap_pane.is_capturing() {
        let command = app.framework_mut().keymap_pane.handle_capture_key(key_bind);
        crate::handle_keymap_capture_command(app, keymap, command);
        return;
    }
    if handle_app_key(app) {
        return;
    }
    if let Some(action) = keymap.overlay().action_for(&key_bind) {
        crate::dispatch_keymap_action(action, app, keymap);
        return;
    }
    crate::handle_keymap_navigation_key(app, keymap, navigation);
}

/// Edit the selected shortcut, close the overlay or navigate with the normalized key.
pub fn dispatch_global_shortcuts_key<A: crate::KeymapEditContext + 'static>(
    app: &mut A,
    keymap: &Keymap<A>,
    key_bind: KeyBind,
    navigation: KeyCode,
    close: impl FnOnce(&mut A),
) {
    match keymap.overlay().action_for(&key_bind) {
        Some(OverlayAction::StartEdit) => crate::edit_selected_global_shortcut(app, keymap),
        Some(OverlayAction::Cancel) => close(app),
        None => app
            .framework_mut()
            .global_shortcuts_pane
            .handle_navigation_key(navigation),
    }
}

/// Keys the settings overlay owns: move the selection, step the value,
/// and type into a row that takes text.
///
/// While a typed row is being edited every key is text, Enter commits
/// it through [`SettingsHost::commit_setting_text`](crate::SettingsHost::commit_setting_text)
/// and Esc drops it. Otherwise movement comes from the navigation
/// scope, so the keys that walk this list are the ones `keymap.toml`
/// says they are. Enter and space stay here: they are this overlay's
/// own way of saying "the next value", or "edit this" on a typed row,
/// not a direction anyone would rebind.
fn dispatch_settings_key<A: TerminalApp>(app: &mut A, keymap: &Keymap<A>, key_bind: KeyBind) {
    if app.framework().settings_pane.is_editing() {
        match app
            .framework_mut()
            .settings_pane
            .handle_text_input(key_bind)
        {
            SettingsCommand::None => {},
            SettingsCommand::Save => {
                let text = app.framework().settings_pane.edited_text().to_string();
                app.framework_mut().settings_pane.enter_browse();
                app.commit_setting_text(&text);
            },
            SettingsCommand::Cancel => app.framework_mut().settings_pane.enter_browse(),
        }
        return;
    }
    if keymap.overlay().action_for(&key_bind) == Some(OverlayAction::Cancel) {
        keymap.dispatch_framework_global(GlobalAction::Dismiss, app);
        return;
    }
    if let Some(nav_action) = keymap
        .navigation()
        .and_then(|scope_map| scope_map.action_for(&key_bind))
    {
        let focused_pane = *app.framework().focused();
        SettingsNavigation::<A>::dispatcher()(nav_action, focused_pane, app);
        return;
    }
    if matches!(key_bind.code, KeyCode::Enter | KeyCode::Char(' ')) {
        match app.setting_text() {
            Some(text) => app.framework_mut().settings_pane.begin_editing(text),
            None => app.step_setting(SettingStep::Next),
        }
    }
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::convert::Infallible;
    use std::path::PathBuf;
    use std::rc::Rc;

    use crossterm::event::KeyCode;
    use crossterm::event::KeyEvent;
    use crossterm::event::KeyModifiers;
    use ratatui::Frame;
    use ratatui::layout::Position;

    use super::dispatch_key;
    use crate::AppContext;
    use crate::AppIdentity;
    use crate::Bindings;
    use crate::FocusedPane;
    use crate::Framework;
    use crate::FrameworkOverlayId;
    use crate::Globals;
    use crate::KeyBind;
    use crate::KeyOutcome;
    use crate::Keymap;
    use crate::KeymapEditContext;
    use crate::KeymapUiContext;
    use crate::NoProbe;
    use crate::SettingStep;
    use crate::SettingsHost;
    use crate::SettingsNavigation;
    use crate::TerminalApp;

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum TestPaneId {
        Main,
    }

    crate::action_enum! {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum TestAppGlobalAction {
            OpenModal => ("open_modal", "modal", "Open the app modal");
            Toggle => ("toggle", "toggle", "Toggle a flag");
        }
    }

    struct TestIdentity(Infallible);

    impl AppIdentity for TestIdentity {
        const BINARY_NAME: &'static str = "runner-test";
        const CONFIG_DIRNAME: &'static str = "runner-test";
        const DEFAULT_LIGHT_THEME: &'static str = "light";
        const DEFAULT_DARK_THEME: &'static str = "dark";
    }

    /// An app with one modal of its own, opened by an app global and
    /// closed by Esc, and a flag another app global toggles.
    struct TestApp {
        framework:  Framework<Self>,
        keymap:     Rc<Keymap<Self>>,
        modal_open: bool,
        toggled:    bool,
        steps:      Vec<SettingStep>,
        /// The selected row's text, when it is one the user types in.
        text:       Option<String>,
        committed:  Vec<String>,
    }

    impl TestApp {
        fn new() -> Self {
            let keymap = Keymap::<Self>::builder()
                .register_navigation::<SettingsNavigation<Self>>()
                .expect("navigation registers")
                .register_globals::<TestAppGlobals>()
                .expect("app globals register")
                .register_overlay()
                .expect("overlay scope registers")
                .build()
                .expect("test keymap builds");
            Self {
                framework:  Framework::new(FocusedPane::App(TestPaneId::Main)),
                keymap:     Rc::new(keymap),
                modal_open: false,
                toggled:    false,
                steps:      Vec::new(),
                text:       None,
                committed:  Vec::new(),
            }
        }
    }

    impl AppContext for TestApp {
        type AppPaneId = TestPaneId;
        type ToastAction = Infallible;

        fn framework(&self) -> &Framework<Self> { &self.framework }

        fn framework_mut(&mut self) -> &mut Framework<Self> { &mut self.framework }
    }

    impl KeymapUiContext for TestApp {
        fn keymap_inline_error(&self) -> Option<&str> { None }

        fn keymap_pane_display_order(&self) -> &[TestPaneId] { &[] }
    }

    struct TestAppGlobals;

    impl Globals<TestApp> for TestAppGlobals {
        type Actions = TestAppGlobalAction;

        fn render_order() -> &'static [Self::Actions] {
            &[TestAppGlobalAction::OpenModal, TestAppGlobalAction::Toggle]
        }

        fn defaults() -> Bindings<Self::Actions> {
            crate::bindings! {
                'o' => TestAppGlobalAction::OpenModal,
                'f' => TestAppGlobalAction::Toggle,
            }
        }

        fn dispatcher() -> fn(Self::Actions, &mut TestApp) {
            |action, app| match action {
                TestAppGlobalAction::OpenModal => app.modal_open = true,
                TestAppGlobalAction::Toggle => app.toggled = !app.toggled,
            }
        }
    }

    impl KeymapEditContext for TestApp {
        type AppGlobals = TestAppGlobals;

        const KEYMAP_TOML_HEADER: &'static str = "";

        fn keymap_file_path(&self) -> Option<PathBuf> { None }

        fn set_keymap_inline_error(&mut self, _: String) {}

        fn clear_keymap_inline_error(&mut self) {}

        fn reload_keymap(&mut self, _: &str) {}
    }

    impl SettingsHost for TestApp {
        fn settings_row_count(&self) -> usize { 1 }

        fn step_setting(&mut self, step: SettingStep) { self.steps.push(step); }

        fn setting_text(&self) -> Option<String> { self.text.clone() }

        fn commit_setting_text(&mut self, text: &str) { self.committed.push(text.to_string()); }
    }

    impl TerminalApp for TestApp {
        type Identity = TestIdentity;
        type Probe = NoProbe;

        fn keymap(&self) -> Rc<Keymap<Self>> { Rc::clone(&self.keymap) }

        fn draw(&mut self, _: &mut Frame, _: &Keymap<Self>) {}

        fn click(&mut self, _: Position) {}

        fn modal_key(&mut self, _: &Keymap<Self>, bind: &KeyBind) -> KeyOutcome {
            if !self.modal_open {
                return KeyOutcome::Unhandled;
            }
            if bind.code == KeyCode::Esc {
                self.modal_open = false;
            }
            KeyOutcome::Consumed
        }
    }

    fn key(key_code: KeyCode) -> KeyEvent { KeyEvent::new(key_code, KeyModifiers::NONE) }

    #[test]
    fn app_modal_consumes_app_and_framework_globals_until_escape() {
        let mut app = TestApp::new();
        dispatch_key(&mut app, key(KeyCode::Char('o')));
        assert!(app.modal_open);

        dispatch_key(&mut app, key(KeyCode::Char('f')));
        dispatch_key(&mut app, key(KeyCode::Char('?')));
        assert!(!app.toggled);
        assert_eq!(app.framework.overlay(), None);
        assert!(app.modal_open);

        dispatch_key(&mut app, key(KeyCode::Esc));
        assert!(!app.modal_open);
        dispatch_key(&mut app, key(KeyCode::Char('f')));
        assert!(
            app.toggled,
            "with the modal closed the app globals answer again"
        );
    }

    #[test]
    fn x_leaves_each_framework_overlay_open_while_escape_closes_it() {
        let mut app = TestApp::new();
        for (framework_overlay_id, opener) in [
            (FrameworkOverlayId::Settings, key(KeyCode::Char('s'))),
            (
                FrameworkOverlayId::Keymap,
                KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
            ),
            (FrameworkOverlayId::GlobalShortcuts, key(KeyCode::Char('?'))),
        ] {
            dispatch_key(&mut app, opener);
            assert_eq!(app.framework.overlay(), Some(framework_overlay_id));
            dispatch_key(&mut app, key(KeyCode::Char('x')));
            assert_eq!(app.framework.overlay(), Some(framework_overlay_id));
            dispatch_key(&mut app, key(KeyCode::Esc));
            assert_eq!(app.framework.overlay(), None);
        }
    }

    #[test]
    fn framework_overlay_prevents_the_app_modal_from_opening() {
        let mut app = TestApp::new();
        dispatch_key(&mut app, key(KeyCode::Char('s')));
        assert_eq!(app.framework.overlay(), Some(FrameworkOverlayId::Settings));

        dispatch_key(&mut app, key(KeyCode::Char('o')));
        assert_eq!(app.framework.overlay(), Some(FrameworkOverlayId::Settings));
        assert!(!app.modal_open);
    }

    #[test]
    fn settings_overlay_steps_on_enter_space_and_the_sideways_keys() {
        let mut app = TestApp::new();
        dispatch_key(&mut app, key(KeyCode::Char('s')));
        for key_code in [
            KeyCode::Enter,
            KeyCode::Char(' '),
            KeyCode::Left,
            KeyCode::Right,
        ] {
            dispatch_key(&mut app, key(key_code));
        }
        assert_eq!(
            app.steps,
            [
                SettingStep::Next,
                SettingStep::Next,
                SettingStep::Prev,
                SettingStep::Next
            ]
        );
        assert_eq!(app.framework.overlay(), Some(FrameworkOverlayId::Settings));
    }

    /// Every key typed while editing is text -- `s` included, which
    /// would otherwise close the overlay -- until Enter commits it.
    #[test]
    fn enter_opens_a_text_row_and_commits_what_was_typed() {
        let mut app = TestApp::new();
        app.text = Some("port".to_string());
        dispatch_key(&mut app, key(KeyCode::Char('s')));
        dispatch_key(&mut app, key(KeyCode::Enter));
        assert!(app.framework.settings_pane.is_editing());
        for c in [',', ' ', 's'] {
            dispatch_key(&mut app, key(KeyCode::Char(c)));
        }
        dispatch_key(&mut app, key(KeyCode::Enter));
        assert_eq!(app.committed, ["port, s"]);
        assert!(app.steps.is_empty(), "a text row is never stepped");
        assert!(!app.framework.settings_pane.is_editing());
        assert_eq!(app.framework.overlay(), Some(FrameworkOverlayId::Settings));
    }

    #[test]
    fn escape_drops_a_text_edit_and_a_second_escape_closes_the_overlay() {
        let mut app = TestApp::new();
        app.text = Some("port".to_string());
        dispatch_key(&mut app, key(KeyCode::Char('s')));
        dispatch_key(&mut app, key(KeyCode::Enter));
        dispatch_key(&mut app, key(KeyCode::Char('x')));
        dispatch_key(&mut app, key(KeyCode::Esc));
        assert_eq!(app.committed, [] as [String; 0]);
        assert!(!app.framework.settings_pane.is_editing());
        assert_eq!(app.framework.overlay(), Some(FrameworkOverlayId::Settings));
        dispatch_key(&mut app, key(KeyCode::Esc));
        assert_eq!(app.framework.overlay(), None);
    }
}
