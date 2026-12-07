use std::rc::Rc;
use std::time::Instant;

use crossterm::event::Event;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use crossterm::event::MouseButton;
use crossterm::event::MouseEventKind;
use ratatui::layout::Position;
use tui_pane::Action;
use tui_pane::AppContext;
use tui_pane::FocusedPane;
use tui_pane::FrameworkFocusId;
use tui_pane::FrameworkOverlayId;
use tui_pane::Globals;
use tui_pane::KeyBind;
use tui_pane::KeyOutcome;
use tui_pane::KeySequence;
use tui_pane::Mode;
use tui_pane::Navigation;
use tui_pane::OverlayAction;
use tui_pane::OverlayWheel;
use tui_pane::PERF_LOG_TARGET;
use tui_pane::Pane;
use tui_pane::SLOW_INPUT_EVENT_MS;
use tui_pane::ScrollDirection;

use super::editor_terminal;
use crate::config::NavigationKeys;
use crate::config::ScrollDirection as ScrollInversion;
use crate::tui::app::App;
use crate::tui::app::ConfirmAction;
use crate::tui::app::ConfirmationAcceptance;
use crate::tui::app::PendingClean;
use crate::tui::finder;
use crate::tui::integration::AppGlobalAction;
use crate::tui::integration::AppNavigation;
use crate::tui::integration::AppPaneId;
use crate::tui::integration::FinderPane;
use crate::tui::integration::NavAction;
use crate::tui::integration::OutputPane;
use crate::tui::interaction;
use crate::tui::interaction::AppViewportAccess;
use crate::tui::interaction::ClickMode;
use crate::tui::interaction::PaneHoverResolution;
use crate::tui::keymap;
use crate::tui::keymap::OutputAction;
use crate::tui::keymap::ProjectListAction;
use crate::tui::panes;
use crate::tui::panes::CapturedOutputRow;
use crate::tui::panes::OutputCopyAvailability;
use crate::tui::panes::PaneBehavior;
use crate::tui::panes::PaneId;
use crate::tui::sccache;
use crate::tui::settings;
use crate::tui::state::inflight::OwnedRunActivity;
use crate::tui::terminal;

pub fn handle_event(app: &mut App, event: &Event) {
    let started = Instant::now();
    match event {
        Event::Key(key) if key.kind == KeyEventKind::Press => handle_key_event(app, key),
        Event::Mouse(_) if app.confirmation_is_open() => {},
        Event::Mouse(mouse) => {
            tui_pane::record_mouse_pos(mouse.column, mouse.row);
            app.mouse_pos = Some(Position::new(mouse.column, mouse.row));
            handle_mouse_event(app, mouse.kind, mouse.column, mouse.row);
        },
        Event::FocusGained => {
            let _ = terminal::rearm_mouse_capture();
            if let Some((column, row)) = tui_pane::last_mouse_pos() {
                app.mouse_pos = Some(Position::new(column, row));
                handle_mouse_click(app, column, row, ClickMode::FocusOnly);
            }
        },
        _ => {},
    }

    app.sync_selected_project();

    let elapsed = started.elapsed();
    if elapsed.as_millis() >= SLOW_INPUT_EVENT_MS {
        tracing::trace!(
            target: PERF_LOG_TARGET,
            elapsed_ms = tui_pane::perf_log_ms(elapsed.as_millis()),
            kind = %tui_pane::event_label(event),
            focus = pane_label(app.focused_pane_id()),
            scan_complete = app.scan.is_complete(),
            selected = %app.project_list.selected_project_path()
                .map_or_else(|| "-".to_string(), |path| path.display().to_string()),
            "input_event"
        );
    }
}

#[derive(Clone, Copy)]
enum KeyDispatchLayer {
    FrameworkOverlay,
    AppSurface(AppSurfaceKey),
}

#[derive(Clone, Copy)]
struct AppSurfaceKey {
    focused: FocusedPane<AppPaneId>,
}

impl KeyDispatchLayer {
    const fn current(app: &App) -> Self {
        if app.confirmation_is_open() {
            Self::AppSurface(AppSurfaceKey {
                focused: *app.framework.focused(),
            })
        } else if app.framework.overlay().is_some() {
            Self::FrameworkOverlay
        } else {
            Self::AppSurface(AppSurfaceKey {
                focused: *app.framework.focused(),
            })
        }
    }
}

#[derive(Clone, Copy)]
enum OutputCancelPreflight {
    ExitVisualSelection,
    StopRunningExample,
    CloseVisible,
    Pass,
}

fn handle_key_event(app: &mut App, raw: &KeyEvent) {
    app.mouse_pos = None;
    // Drop stale focus on a bottom-row pane the current layout hides so
    // dispatch routes keys to the visible pane, not the overlaid one.
    app.reconcile_bottom_row_focus();

    let normalized = normalize_nav(app, raw);
    let bind = key_bind_from_event(raw);

    match KeyDispatchLayer::current(app) {
        KeyDispatchLayer::FrameworkOverlay => {
            dispatch_framework_overlay_key(app, &bind, &normalized);
            app.pending_nav_chord.clear();
        },
        KeyDispatchLayer::AppSurface(surface) => {
            handle_app_surface_key(app, surface, raw, &bind);
        },
    }
}

fn handle_app_surface_key(app: &mut App, surface: AppSurfaceKey, raw: &KeyEvent, bind: &KeyBind) {
    let code = raw.code;
    if handle_confirm_key(app, code) {
        app.pending_nav_chord.clear();
        return;
    }
    let output_preflight = classify_output_cancel_preflight(app, code, bind);
    if dispatch_output_cancel_preflight(app, output_preflight) {
        app.pending_nav_chord.clear();
        return;
    }
    if dispatch_finder_overlay(app, bind) {
        app.pending_nav_chord.clear();
        return;
    }
    if sccache::dispatch_sccache_overlay(app, bind) {
        app.pending_nav_chord.clear();
        return;
    }
    let focused = surface.focused;
    let focused_on_toasts = matches!(focused, FocusedPane::Framework(FrameworkFocusId::Toasts));
    if focused_on_toasts && tui_pane::dispatch_focused_toasts(app, bind) {
        app.pending_nav_chord.clear();
        return;
    }
    if dispatch_framework_global(app, bind) {
        app.pending_nav_chord.clear();
        return;
    }
    if dispatch_app_global(app, bind) {
        app.pending_nav_chord.clear();
        return;
    }
    if let FocusedPane::App(id) = focused
        && dispatch_focused_app_pane(app, id, bind)
    {
        app.pending_nav_chord.clear();
        return;
    }
    if app.focus_is(PaneId::Output)
        && !focused_text_input_mode(app)
        && dispatch_output_selection_gesture(app, raw)
    {
        app.pending_nav_chord.clear();
        return;
    }
    let _ = dispatch_navigation(app, focused, bind);
}

fn classify_output_cancel_preflight(
    app: &App,
    code: KeyCode,
    bind: &KeyBind,
) -> OutputCancelPreflight {
    let app_overlay_open = app.overlays.is_finder_open() || app.overlays.is_sccache_open();
    let can_handle_output_cancel = !app_overlay_open && !focused_text_input_mode(app);
    let is_output_cancel = can_handle_output_cancel
        && app.framework_keymap.is_key_bound_to_toml_key(
            OutputPane::APP_PANE_ID,
            OutputAction::Cancel.toml_key(),
            bind,
        );
    let output_visual = is_output_cancel
        && app.focus_is(PaneId::Output)
        && app.panes.output.selection().is_visual();
    let running_example = can_handle_output_cancel
        && code == KeyCode::Esc
        && matches!(
            app.inflight.owned_run().activity(),
            OwnedRunActivity::Running
        );
    let visible_output = is_output_cancel
        && matches!(
            app.output_copy_availability(),
            OutputCopyAvailability::CapturedOutput
        );

    match (output_visual, running_example, visible_output) {
        (true, _, _) => OutputCancelPreflight::ExitVisualSelection,
        (false, true, _) => OutputCancelPreflight::StopRunningExample,
        (false, false, true) => OutputCancelPreflight::CloseVisible,
        (false, false, false) => OutputCancelPreflight::Pass,
    }
}

fn dispatch_output_cancel_preflight(app: &mut App, preflight: OutputCancelPreflight) -> bool {
    match preflight {
        OutputCancelPreflight::ExitVisualSelection => {
            app.panes.output.exit_visual();
            true
        },
        OutputCancelPreflight::StopRunningExample => {
            let _ = terminal::signal_owned_run(&mut app.inflight);
            true
        },
        OutputCancelPreflight::CloseVisible => {
            let was_on_output = app.focus_is(PaneId::Output);
            app.inflight.clear_owned_run_output();
            if was_on_output {
                app.set_focus(FocusedPane::App(AppPaneId::Targets));
            }
            true
        },
        OutputCancelPreflight::Pass => false,
    }
}

fn dispatch_framework_overlay_key(app: &mut App, bind: &KeyBind, normalized: &KeyEvent) {
    if app
        .framework
        .overlay()
        .is_some_and(|overlay| !tui_pane::overlay_is_in_text_mode(&app.framework, overlay))
        && dispatch_lint_pause_global(app, bind)
    {
        return;
    }
    if !dispatch_framework_overlay(app, bind, normalized) {
        let _ = dispatch_framework_global(app, bind);
    }
}

/// Output-pane selection gestures, built in and not rebindable:
///   V (vim mode only)                toggle vim visual-line mode
///   Shift+Up / Shift+Down            extend the range one row
///   Ctrl+Shift+Up / Ctrl+Shift+Down  extend the range to top / bottom
///
/// The cursor row is always a one-line selection, so these grow it from
/// the anchor rather than entering a mode. `V` is the vim affordance:
/// with vim keys off it does nothing. Returns whether the key was
/// consumed. Caller guards on Output focus and non-text-input mode.
fn dispatch_output_selection_gesture(app: &mut App, raw: &KeyEvent) -> bool {
    let code = raw.code;
    if app.config.navigation_keys() == NavigationKeys::ArrowsAndVim
        && code == KeyCode::Char('V')
        && !raw.modifiers.contains(KeyModifiers::CONTROL)
        && !raw.modifiers.contains(KeyModifiers::ALT)
    {
        let live = app.inflight.owned_run().output().to_vec();
        app.panes.output.toggle_visual(&live);
        return true;
    }
    let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    let to_edge = raw.modifiers == ctrl_shift;
    let one_row = raw.modifiers == KeyModifiers::SHIFT;
    if (one_row || to_edge) && matches!(code, KeyCode::Up | KeyCode::Down) {
        let live = app.inflight.owned_run().output().to_vec();
        let output = &mut app.panes.output;
        match (to_edge, code) {
            (false, KeyCode::Up) => output.select_extend_up(&live),
            (false, KeyCode::Down) => output.select_extend_down(&live),
            (true, KeyCode::Up) => output.select_extend_to_top(&live),
            (true, _) => output.select_extend_to_bottom(&live),
            (false, _) => {},
        }
        return true;
    }
    false
}

fn key_bind_from_event(event: &KeyEvent) -> KeyBind {
    let bind = KeyBind::from(*event);
    let (code, mods) = keymap::canonical_event_code_and_mods(bind.code, bind.mods);
    KeyBind { code, mods }
}

fn dispatch_framework_global(app: &mut App, bind: &KeyBind) -> bool {
    let keymap = Rc::clone(&app.framework_keymap);
    let Some(action) = keymap.framework_globals().action_for(bind) else {
        return false;
    };
    let overlay_before = app.framework.overlay();
    keymap.dispatch_framework_global(action, app);
    if app.framework.overlay().is_none()
        && let Some(overlay) = overlay_before
    {
        clear_legacy_framework_overlay_state(app, overlay);
    }
    true
}

fn clear_legacy_framework_overlay_state(app: &mut App, overlay: FrameworkOverlayId) {
    match overlay {
        FrameworkOverlayId::Settings => {
            app.overlays.close_settings();
            app.framework.settings_pane.enter_browse();
        },
        FrameworkOverlayId::Keymap => {
            app.overlays.clear_inline_error();
            app.framework.keymap_pane.enter_browse();
        },
        FrameworkOverlayId::GlobalShortcuts => {},
    }
}

fn dispatch_app_global(app: &mut App, bind: &KeyBind) -> bool {
    let Some(action) = app_global_action_for(app, bind) else {
        return false;
    };
    (AppGlobalAction::dispatcher())(action, app);
    true
}

fn dispatch_lint_pause_global(app: &mut App, bind: &KeyBind) -> bool {
    let Some(action) = app_global_action_for(app, bind) else {
        return false;
    };
    if !matches!(
        action,
        AppGlobalAction::PauseSelectedLint | AppGlobalAction::PauseAllLints
    ) {
        return false;
    }
    (AppGlobalAction::dispatcher())(action, app);
    true
}

fn app_global_action_for(app: &App, bind: &KeyBind) -> Option<AppGlobalAction> {
    let keymap = Rc::clone(&app.framework_keymap);
    keymap.globals::<AppGlobalAction>()?.action_for(bind)
}

fn dispatch_focused_app_pane(app: &mut App, app_pane_id: AppPaneId, bind: &KeyBind) -> bool {
    let keymap = Rc::clone(&app.framework_keymap);
    matches!(
        keymap.dispatch_app_pane(app_pane_id, bind, app),
        KeyOutcome::Consumed
    )
}

fn dispatch_framework_overlay(app: &mut App, bind: &KeyBind, normalized: &KeyEvent) -> bool {
    let Some(overlay) = app.framework.overlay() else {
        return false;
    };

    // When the user presses the global open-overlay key for the
    // currently-open overlay, fall through to the global dispatcher
    // so it can toggle the overlay closed. Keeps overlay open/close
    // symmetric across every framework overlay regardless of what the
    // overlay-local scope binds. Editing and capture modes still
    // short-circuit below — text input should not be hijacked into a
    // close.
    if let Some(action) = app.framework_keymap.framework_globals().action_for(bind)
        && tui_pane::matches_open_overlay_toggle(action, overlay)
        && !tui_pane::overlay_is_in_text_mode(&app.framework, overlay)
    {
        return false;
    }

    if overlay == FrameworkOverlayId::Settings && app.framework.settings_pane.is_editing() {
        let command = app.framework.settings_pane.handle_text_input(*bind);
        settings::handle_settings_text_command(app, command);
        return true;
    }

    if overlay == FrameworkOverlayId::Keymap && app.framework.keymap_pane.is_capturing() {
        let command = app.framework.keymap_pane.handle_capture_key(*bind);
        let keymap = Rc::clone(&app.framework_keymap);
        tui_pane::handle_keymap_capture_command(app, &keymap, command);
        return true;
    }

    if let Some(Mode::TextInput(handler)) = app.framework.focused_pane_mode(app) {
        handler(*bind, app);
        return true;
    }

    if editor_terminal::handle_framework_overlay_editor_key(app, bind, overlay) {
        return true;
    }

    match overlay {
        FrameworkOverlayId::Settings => dispatch_settings_overlay(app, bind, normalized),
        FrameworkOverlayId::Keymap => dispatch_keymap_overlay(app, bind, normalized),
        FrameworkOverlayId::GlobalShortcuts => {
            dispatch_global_shortcuts_overlay(app, bind, normalized);
        },
    }
    true
}

fn dispatch_settings_overlay(app: &mut App, bind: &KeyBind, normalized: &KeyEvent) {
    if let Some(action) = app.framework_keymap.overlay().action_for(bind) {
        settings::dispatch_settings_action(action, app);
        return;
    }
    settings::handle_settings_navigation_key(app, normalized.code);
}

fn dispatch_keymap_overlay(app: &mut App, bind: &KeyBind, normalized: &KeyEvent) {
    let keymap = Rc::clone(&app.framework_keymap);
    if let Some(action) = keymap.overlay().action_for(bind) {
        tui_pane::dispatch_keymap_action(action, app, &keymap);
        return;
    }
    tui_pane::handle_keymap_navigation_key(app, &keymap, normalized.code);
}

fn dispatch_global_shortcuts_overlay(app: &mut App, bind: &KeyBind, normalized: &KeyEvent) {
    let keymap = Rc::clone(&app.framework_keymap);
    if let Some(action) = keymap.overlay().action_for(bind) {
        match action {
            OverlayAction::StartEdit => {
                tui_pane::edit_selected_global_shortcut(app, &keymap);
            },
            OverlayAction::Cancel => {
                app.close_framework_overlay_if_open();
            },
        }
    } else {
        app.framework
            .global_shortcuts_pane
            .handle_navigation_key(normalized.code);
    }
}

fn dispatch_finder_overlay(app: &mut App, bind: &KeyBind) -> bool {
    if !app.overlays.is_finder_open() {
        return false;
    }
    match (FinderPane::mode())(app) {
        Mode::TextInput(handler) => handler(*bind, app),
        Mode::Static | Mode::Navigable => finder::handle_finder_text_key(app, bind.code),
    }
    true
}

fn dispatch_navigation(app: &mut App, focused: FocusedPane<AppPaneId>, bind: &KeyBind) -> bool {
    let keymap = Rc::clone(&app.framework_keymap);
    let Some(nav_scope) = keymap.navigation() else {
        return false;
    };
    app.pending_nav_chord.push(*bind);
    let pending = KeySequence::new(app.pending_nav_chord.clone());
    if let Some(action) = nav_scope.action_for_sequence(&pending)
        && !nav_scope.has_prefix(pending.keys())
    {
        app.pending_nav_chord.clear();
        dispatch_navigation_choice(app, action, focused);
        return true;
    }
    if nav_scope.has_prefix(pending.keys()) {
        return true;
    }

    app.pending_nav_chord.clear();
    let single = KeySequence::from(*bind);
    if let Some(action) = nav_scope.action_for_sequence(&single)
        && !nav_scope.has_prefix(single.keys())
    {
        dispatch_navigation_choice(app, action, focused);
        return true;
    }
    if nav_scope.has_prefix(single.keys()) {
        app.pending_nav_chord.push(*bind);
        return true;
    }
    false
}

fn dispatch_navigation_choice(app: &mut App, action: NavAction, focused: FocusedPane<AppPaneId>) {
    (AppNavigation::dispatcher())(action, focused, app);
    if focused == FocusedPane::App(AppPaneId::ProjectList) {
        app.record_selection_choice();
    }
}

fn focused_text_input_mode(app: &App) -> bool {
    if app.framework.overlay() == Some(FrameworkOverlayId::Keymap)
        && app.framework.keymap_pane.is_capturing()
    {
        return true;
    }
    matches!(
        app.framework.focused_pane_mode(app),
        Some(Mode::TextInput(_))
    )
}

/// Normalize navigation keys only. Vim hjkl conversion applies only when
/// no modifiers are held (so `Ctrl+k` is never eaten by vim mode).
/// Arrow remapping in list panes also only applies to bare arrows.
///
/// A framework overlay owns the keyboard while it is open, so the
/// pane underneath never shapes the mapping: an overlay is always a
/// four-direction surface (settings adjust values with left/right),
/// even when the pane it covers folds left/right into up/down.
fn normalize_nav(app: &App, raw: &KeyEvent) -> KeyEvent {
    if focused_text_input_mode(app) {
        return *raw;
    }

    let folds_horizontal = app.framework.overlay().is_none()
        && matches!(
            panes::behavior(app.focused_pane_id()),
            PaneBehavior::DetailFields
                | PaneBehavior::DetailTargets
                | PaneBehavior::Cpu
                | PaneBehavior::CiRuns
                | PaneBehavior::Toasts
        );

    let code = if raw.modifiers == KeyModifiers::NONE
        && app.config.navigation_keys() == NavigationKeys::ArrowsAndVim
    {
        if folds_horizontal {
            match raw.code {
                KeyCode::Char('h' | 'k') => KeyCode::Up,
                KeyCode::Char('j' | 'l') => KeyCode::Down,
                _ => raw.code,
            }
        } else {
            match raw.code {
                KeyCode::Char('h') => KeyCode::Left,
                KeyCode::Char('j') => KeyCode::Down,
                KeyCode::Char('k') => KeyCode::Up,
                KeyCode::Char('l') => KeyCode::Right,
                _ => raw.code,
            }
        }
    } else {
        raw.code
    };

    // In list panes, bare left/right map to up/down.
    let code = if raw.modifiers == KeyModifiers::NONE && folds_horizontal {
        match code {
            KeyCode::Left => KeyCode::Up,
            KeyCode::Right => KeyCode::Down,
            _ => code,
        }
    } else {
        code
    };

    KeyEvent::new(code, raw.modifiers)
}

fn handle_confirm_key(app: &mut App, key: KeyCode) -> bool {
    if !app.confirmation_is_open() {
        return false;
    }
    match key {
        KeyCode::Char('y') => match app.accept_confirmation() {
            ConfirmationAcceptance::Closed => return false,
            ConfirmationAcceptance::Verifying => {},
            ConfirmationAcceptance::Ready(action) => execute_confirmed_action(app, action),
        },
        KeyCode::Char('n') | KeyCode::Esc => app.dismiss_confirmation(),
        _ => {},
    }
    true
}

fn execute_confirmed_action(app: &mut App, action: ConfirmAction) {
    match action {
        ConfirmAction::Clean(abs_path) => {
            if app.start_clean(&abs_path) {
                app.inflight
                    .pending_cleans_mut()
                    .push_back(PendingClean { abs_path });
            }
        },
        ConfirmAction::CleanGroup { primary, linked } => {
            // Fan out `start_clean` over every checkout in the
            // group. Paths whose resolved target dir is absent
            // short-circuit with the "Already clean" toast inside
            // `start_clean` and don't contribute a pending entry;
            // the remainder queue up for execution like individual
            // project cleans.
            for path in std::iter::once(primary).chain(linked) {
                if app.start_clean(&path) {
                    app.inflight
                        .pending_cleans_mut()
                        .push_back(PendingClean { abs_path: path });
                }
            }
        },
        ConfirmAction::PauseLintProject(project_root) => {
            app.pause_project_lints(&project_root);
        },
        ConfirmAction::PauseAllLints => app.pause_all_lints(),
    }
}

fn handle_mouse_event(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    if app.confirmation_is_open() {
        return;
    }

    match kind {
        MouseEventKind::ScrollUp => scroll_pane_at(app, column, row, ScrollDirection::Up),
        MouseEventKind::ScrollDown => scroll_pane_at(app, column, row, ScrollDirection::Down),
        MouseEventKind::Down(MouseButton::Left) => {
            handle_mouse_click(app, column, row, ClickMode::Dispatch);
        },
        MouseEventKind::Drag(MouseButton::Left) => handle_output_drag(app, column, row),
        _ => {},
    }
}

/// Extend the output pane's linewise selection to the row under the
/// pointer while the left button is held. Gated on output focus, so a
/// drag that began in another pane never reaches here. Motion off the
/// captured-output rows yields no row and leaves the range as-is.
fn handle_output_drag(app: &mut App, column: u16, row: u16) {
    if !app.focus_is(PaneId::Output) {
        return;
    }
    let pos = Position::new(column, row);
    let CapturedOutputRow::Inside(row) = app.panes.output.captured_output_row_at(pos) else {
        return;
    };
    let live = app.inflight.owned_run().output().to_vec();
    app.panes.output.select_drag_to(&live, row);
}

fn scroll_pane_at(app: &mut App, column: u16, row: u16, direction: ScrollDirection) {
    let direction = if app.config.invert_scroll() == ScrollInversion::Inverted {
        match direction {
            ScrollDirection::Up => ScrollDirection::Down,
            ScrollDirection::Down => ScrollDirection::Up,
        }
    } else {
        direction
    };
    let pos = Position::new(column, row);

    if scroll_modal_overlay_at(app, pos, direction) {
        return;
    }

    if app.panes.project_list.body_rect.contains(pos) {
        if direction == ScrollDirection::Up {
            app.project_list.move_up();
        } else {
            app.project_list.move_down();
        }
        app.record_selection_choice();
        return;
    }

    let pane_regions = app
        .panes
        .tiled_layout
        .panes
        .iter()
        .map(|resolved| (resolved.pane, resolved.area))
        .collect::<Vec<_>>();
    for (pane_id, pane_rect) in pane_regions {
        if pane_id == PaneId::ProjectList || !pane_rect.contains(pos) {
            continue;
        }
        if pane_id == PaneId::Package {
            let action = if direction == ScrollDirection::Up {
                NavAction::Up
            } else {
                NavAction::Down
            };
            panes::navigate_package_detail(app, action);
            return;
        }
        if let AppViewportAccess::AppOwned(pane) = interaction::viewport_mut_for(app, pane_id) {
            if direction == ScrollDirection::Up {
                pane.up();
            } else {
                pane.down();
            }
        }
        return;
    }
}

fn scroll_modal_overlay_at(app: &mut App, pos: Position, direction: ScrollDirection) -> bool {
    if app.overlays.is_finder_open() {
        app.overlays
            .finder_pane
            .viewport
            .scroll_if_contains(pos, direction);
        return true;
    }
    if app.overlays.is_sccache_open() {
        app.overlays
            .sccache_pane
            .viewport_mut()
            .scroll_if_contains(pos, direction);
        return true;
    }

    matches!(
        tui_pane::wheel_framework_overlay(app, pos, direction),
        OverlayWheel::Consumed
    )
}

const fn pane_label(pane: PaneId) -> &'static str {
    match pane {
        PaneId::ProjectList => "project_list",
        PaneId::Package => "package",
        PaneId::Lang => "lang",
        PaneId::Cpu => "cpu",
        PaneId::Git => "git",
        PaneId::Targets => "targets",
        PaneId::Lints => "lints",
        PaneId::CiRuns => "ci_runs",
        PaneId::Output => "output",
        PaneId::Toasts => "toasts",
        PaneId::Settings => "settings",
        PaneId::Finder => "finder",
        PaneId::Keymap => "keymap",
        PaneId::Sccache => "sccache",
    }
}

fn handle_mouse_click(app: &mut App, column: u16, row: u16, mode: ClickMode) {
    let pos = Position::new(column, row);

    if app.confirmation_is_open() {
        return;
    }

    // A fresh left-press in the output body collapses any prior drag
    // selection back to the single clicked line, so release-then-click
    // starts over instead of extending from the old anchor. Handled here
    // because the generic hit-test only moves the cursor.
    if matches!(mode, interaction::ClickMode::Dispatch)
        && let PaneHoverResolution::PaneRow(hovered) = interaction::hovered_pane_row_at(app, pos)
        && hovered.pane == PaneId::Output
    {
        app.set_focus(FocusedPane::App(AppPaneId::Output));
        let live = app.inflight.owned_run().output().to_vec();
        app.panes.output.click_select_row(&live, hovered.row);
        return;
    }

    if interaction::handle_click(app, pos, mode) {
        return;
    }

    if app.framework.overlay().is_some()
        || app.overlays.is_finder_open()
        || app.overlays.is_sccache_open()
    {
        return;
    }

    let project_list = app.panes.project_list.body_rect;
    let pane_regions = app
        .panes
        .tiled_layout
        .panes
        .iter()
        .map(|resolved| (resolved.pane, resolved.area))
        .collect::<Vec<_>>();

    if project_list.contains(pos) {
        app.set_focus(FocusedPane::App(AppPaneId::ProjectList));
        return;
    }

    for (pane_id, pane_rect) in pane_regions {
        if pane_id != PaneId::ProjectList && pane_rect.contains(pos) {
            if let Some(id) = AppPaneId::from_legacy(pane_id) {
                app.set_focus(FocusedPane::App(id));
            }
            return;
        }
    }
}
pub fn dispatch_project_list_action(action: ProjectListAction, app: &mut App) {
    let include_non_rust = bool::from(app.config.include_non_rust());
    match action {
        ProjectListAction::ExpandAll => app.project_list.expand_all(include_non_rust),
        ProjectListAction::CollapseAll => app.project_list.collapse_all(include_non_rust),
        ProjectListAction::ExpandRow => {
            if !app.expand() {
                app.project_list.move_down();
            }
        },
        ProjectListAction::CollapseRow => {
            if !app.project_list.collapse(include_non_rust) {
                app.project_list.move_up();
            }
        },
    }
    app.record_selection_choice();
}

pub fn dispatch_output_action(action: OutputAction, app: &mut App) {
    match action {
        // Select-all covers the captured-output buffer.
        OutputAction::SelectAll => {
            let live = app.inflight.owned_run().output().to_vec();
            app.panes.output.select_all(&live);
        },
        // Stopping and clearing act only on Cargo Port's own run.
        OutputAction::Cancel => cancel_owned_output(app),
    }
}

/// Stop the owned run if it is still running, and otherwise close its captured
/// output and hand focus back to Targets.
fn cancel_owned_output(app: &mut App) {
    if matches!(
        app.inflight.owned_run().activity(),
        OwnedRunActivity::Running
    ) {
        let _ = terminal::signal_owned_run(&mut app.inflight);
    } else if matches!(
        app.output_copy_availability(),
        OutputCopyAvailability::CapturedOutput
    ) {
        app.inflight.clear_owned_run_output();
        app.set_focus(FocusedPane::App(AppPaneId::Targets));
    }
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;
    use tui_pane::GlobalAction;
    use tui_pane::ResolvedPane;
    use tui_pane::ResolvedPaneLayout;

    use super::*;
    use crate::config;
    use crate::tui::test_support;

    fn overlay_selections(app: &App) -> [usize; 3] {
        [
            app.framework.settings_pane.viewport().pos(),
            app.framework.keymap_pane.viewport().pos(),
            app.framework.global_shortcuts_pane.viewport().pos(),
        ]
    }

    fn check_framework_overlay_wheel(action: GlobalAction, selection_index: usize) {
        for inversion in [
            config::ScrollDirection::Normal,
            config::ScrollDirection::Inverted,
        ] {
            let mut config = config::CargoPortConfig::default();
            config.mouse.invert_scroll = inversion;
            let mut app = test_support::make_app_with_config(&[], &config);
            let overlay_area = Rect::new(4, 4, 8, 2);
            app.framework.settings_pane.set_content_area(overlay_area);
            for viewport in [
                app.framework.keymap_pane.viewport_mut(),
                app.framework.global_shortcuts_pane.viewport_mut(),
            ] {
                viewport.set_content_area(overlay_area);
                viewport.set_len(3);
            }
            app.panes.tiled_layout = ResolvedPaneLayout::new(vec![ResolvedPane {
                pane: PaneId::Output,
                area: Rect::new(0, 0, 20, 20),
            }]);
            app.panes.output.viewport.set_len(3);
            let keymap = Rc::clone(&app.framework_keymap);
            keymap.dispatch_framework_global(action, &mut app);
            app.overlays.set_inline_error("previous settings error");

            let down = if inversion == ScrollInversion::Inverted {
                MouseEventKind::ScrollUp
            } else {
                MouseEventKind::ScrollDown
            };
            let up = if inversion == ScrollInversion::Inverted {
                MouseEventKind::ScrollDown
            } else {
                MouseEventKind::ScrollUp
            };
            // The pointer is over Output, just outside the overlay's content.
            handle_mouse_event(&mut app, down, 3, 5);
            assert_eq!(overlay_selections(&app), [0, 0, 0]);
            assert_eq!(app.panes.output.viewport.pos(), 0);
            assert!(app.overlays.inline_error().is_some());

            handle_mouse_event(&mut app, down, 5, 5);
            let mut expected = [0, 0, 0];
            expected[selection_index] = 1;
            assert_eq!(
                overlay_selections(&app),
                expected,
                "{action:?}, {inversion:?}"
            );
            assert_eq!(app.panes.output.viewport.pos(), 0);
            if action == GlobalAction::OpenSettings {
                assert!(app.overlays.inline_error().is_none());
            } else {
                assert!(app.overlays.inline_error().is_some());
            }
            handle_mouse_event(&mut app, down, 3, 5);
            assert_eq!(overlay_selections(&app), expected);
            assert_eq!(app.panes.output.viewport.pos(), 0);

            handle_mouse_event(&mut app, up, 5, 5);
            assert_eq!(overlay_selections(&app), [0, 0, 0]);
            handle_mouse_event(&mut app, up, 5, 5);
            assert_eq!(overlay_selections(&app), [0, 0, 0]);
            assert_eq!(app.panes.output.viewport.pos(), 0);

            // Prove the underlying pane can move once the modal closes.
            keymap.dispatch_framework_global(GlobalAction::Dismiss, &mut app);
            handle_mouse_event(&mut app, down, 3, 5);
            assert_eq!(app.panes.output.viewport.pos(), 1);
        }
    }

    #[test]
    fn framework_overlay_wheel_settings_moves_selection_and_blocks_output() {
        check_framework_overlay_wheel(GlobalAction::OpenSettings, 0);
    }

    #[test]
    fn framework_overlay_wheel_keymap_moves_selection_and_blocks_output() {
        check_framework_overlay_wheel(GlobalAction::OpenKeymap, 1);
    }

    #[test]
    fn framework_overlay_wheel_global_shortcuts_moves_selection_and_blocks_output() {
        check_framework_overlay_wheel(GlobalAction::OpenGlobalShortcuts, 2);
    }
}
