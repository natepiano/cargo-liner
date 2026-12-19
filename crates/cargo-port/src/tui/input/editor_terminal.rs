use std::io::Result;
use std::path::Path;
use std::rc::Rc;

use tui_pane::FrameworkOverlayId;
use tui_pane::GlobalAction as FrameworkGlobalAction;
use tui_pane::KeyBind;

use super::open_paths_in_editor;
use crate::project::AbsolutePath;
use crate::tui::app::App;
use crate::tui::app::SelectedRootItem;
use crate::tui::integration::AppGlobalAction;
use crate::tui::settings;
use crate::tui::state::KeymapFilePath;

enum OverlayEditorTarget {
    File(AbsolutePath),
    Unavailable,
}

pub(in crate::tui) fn open_in_editor(app: &mut App) {
    if app.project_list.selected_project_is_deleted() {
        let name = selected_project_display_name(app);
        app.show_timed_warning_toast(
            "Editor unavailable",
            format!("Can't open editor, {name} is deleted"),
        );
        return;
    }
    let Some(selected_path) = app.project_list.selected_project_path() else {
        return;
    };
    let path = app.project_list.editor_path(selected_path);
    let _ = open_paths_in_editor(app.config.editor(), [path]);
}

fn open_path_in_editor(editor: &str, path: &Path) -> Result<()> {
    open_paths_in_editor(editor, [path])
}

fn framework_overlay_editor_target_path(
    overlay: FrameworkOverlayId,
    config_path: Option<&Path>,
    keymap_path: KeymapFilePath<'_>,
) -> OverlayEditorTarget {
    match (overlay, config_path, keymap_path) {
        (FrameworkOverlayId::Settings, Some(path), _)
        | (FrameworkOverlayId::Keymap, _, KeymapFilePath::Resolved(path)) => {
            OverlayEditorTarget::File(AbsolutePath::from(path))
        },
        _ => OverlayEditorTarget::Unavailable,
    }
}

pub(super) fn handle_framework_overlay_editor_key(
    app: &mut App,
    bind: &KeyBind,
    overlay: FrameworkOverlayId,
) -> bool {
    let keymap = Rc::clone(&app.framework_keymap);
    let Some(scope) = keymap.globals::<AppGlobalAction>() else {
        return false;
    };
    let Some(AppGlobalAction::OpenEditor) = scope.action_for(bind) else {
        return false;
    };

    let title = match overlay {
        FrameworkOverlayId::Settings => "Settings editor failed",
        FrameworkOverlayId::Keymap => "Keymap editor failed",
        FrameworkOverlayId::GlobalShortcuts => return false,
    };
    let OverlayEditorTarget::File(path) =
        framework_overlay_editor_target_path(overlay, app.config.path(), app.keymap.path())
    else {
        return false;
    };

    if let Err(err) = open_path_in_editor(app.config.editor(), &path) {
        app.show_timed_toast(title, err.to_string());
    }
    true
}

pub(super) fn terminal_shell_command(command: &str, selected_path: &Path) -> String {
    command.replace("{path}", &tui_pane::shell_escape_path(selected_path))
}

fn open_settings_to_terminal_command(app: &mut App) {
    let keymap = Rc::clone(&app.framework_keymap);
    keymap.dispatch_framework_global(FrameworkGlobalAction::OpenSettings, app);
    settings::focus_terminal_command(app);
}

pub(in crate::tui) fn open_terminal(app: &mut App) {
    if app.project_list.selected_project_is_deleted() {
        let name = selected_project_display_name(app);
        app.show_timed_warning_toast(
            "Terminal unavailable",
            format!("Can't open terminal, {name} is deleted"),
        );
        return;
    }
    let command = app.config.terminal_command().trim();
    if command.is_empty() {
        open_settings_to_terminal_command(app);
        return;
    }

    let Some(selected_path) = app
        .project_list
        .selected_project_path()
        .map(std::path::Path::to_path_buf)
    else {
        app.show_timed_toast("Terminal", "No selected project path");
        return;
    };

    let command = terminal_shell_command(command, &selected_path);
    if let Err(err) = tui_pane::spawn_shell_command(&command, &selected_path) {
        app.show_timed_toast("Terminal failed", err.to_string());
    }
}

fn selected_project_display_name(app: &App) -> String {
    let root_name = match app.selected_item() {
        SelectedRootItem::Root(item) => item.name(),
        SelectedRootItem::Unavailable => None,
    };
    if let Some(name) = root_name {
        return name.to_owned();
    }
    app.project_list
        .selected_project_path()
        .and_then(Path::file_name)
        .map_or_else(
            || "selected project".to_owned(),
            |s| s.to_string_lossy().into_owned(),
        )
}
