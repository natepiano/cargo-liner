use std::rc::Rc;

use tui_pane::ToastActivation;
use tui_pane::ToastStyle::Error;
use tui_pane::ToastStyle::Warning;

use crate::project::AbsolutePath;
use crate::tui::app::App;
use crate::tui::app::CargoPortToastAction;
use crate::tui::keymap;
use crate::tui::keymap::KeymapError;
use crate::tui::keymap::KeymapErrorReason;
use crate::tui::keymap::KeymapErrorReason::Parse;
use crate::tui::state::KeymapDiagnosticsNotice;
use crate::tui::state::KeymapFilePath;
use crate::tui::state::KeymapReloadCheck;
use crate::tui::state::KeymapWarningsNotice;

impl App {
    pub(in crate::tui::app) fn load_initial_keymap(&mut self) {
        let vim_mode = self.config.current().tui.navigation_keys;
        let keymap_missing =
            matches!(self.keymap.path(), KeymapFilePath::Resolved(path) if !path.exists());
        let result = keymap::load_keymap(vim_mode);
        self.keymap.replace_current(result.keymap);
        self.keymap.sync_stamp();
        // framework_keymap.unknown_warnings is authoritative across scopes after
        // ignore_unknown_entries build succeeds; suppress duplicate
        // KeymapErrorReason::UnknownAction from result.errors but retain other legacy-loader
        // diagnostics if loaders disagree.
        let diagnostics: Vec<String> = result
            .errors
            .iter()
            .filter(|err| !matches!(err.reason, KeymapErrorReason::UnknownAction))
            .map(ToString::to_string)
            .collect();
        if diagnostics.is_empty() {
            self.dismiss_keymap_diagnostics();
        } else {
            self.show_keymap_diagnostics(&diagnostics);
        }
        let mut warnings = result.warnings;
        self.append_framework_warnings(&mut warnings);
        self.update_keymap_warnings(&warnings);
        if !result.missing_actions.is_empty() {
            let keymap = Rc::clone(&self.framework_keymap);
            tui_pane::save_keymap_to_disk(self, &keymap);
            self.show_timed_toast(
                "Keymap updated",
                format!(
                    "Defaults written for missing entries:\n{}",
                    result.missing_actions.join(", ")
                ),
            );
        } else if keymap_missing {
            let keymap = Rc::clone(&self.framework_keymap);
            tui_pane::save_keymap_to_disk(self, &keymap);
        }
    }
    pub(in crate::tui) fn maybe_reload_keymap_from_disk(&mut self) {
        let KeymapReloadCheck::Changed(path) = self.keymap.take_stamp_change() else {
            return;
        };
        let path = path.to_path_buf();
        let contents = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => {
                self.show_keymap_diagnostics(&[KeymapError {
                    scope:  String::new(),
                    action: String::new(),
                    key:    String::new(),
                    reason: Parse(format!("read error: {e}")),
                }
                .to_string()]);
                self.dismiss_keymap_warnings();
                return;
            },
        };

        let vim_mode = self.config.current().tui.navigation_keys;
        let result = keymap::load_keymap_from_str(&contents, vim_mode);
        self.keymap.replace_current(result.keymap);

        let mut warnings = result.warnings;
        if result.errors.is_empty() {
            if let Err(err) = self.rebuild_framework_keymap_from_disk() {
                self.show_timed_toast("Keymap reload failed", err);
                return;
            }
            self.dismiss_keymap_diagnostics();
            self.append_framework_warnings(&mut warnings);
        } else {
            let messages: Vec<String> = result.errors.iter().map(ToString::to_string).collect();
            self.show_keymap_diagnostics(&messages);
        }
        if !result.missing_actions.is_empty() {
            warnings.push(format!(
                "Missing keymap entries are using defaults until added:\n{}",
                result.missing_actions.join(", ")
            ));
        }
        self.update_keymap_warnings(&warnings);
    }

    fn append_framework_warnings(&self, warnings: &mut Vec<String>) {
        // Both global action sets can report the same unknown key.
        for message in self.framework_keymap.unknown_warnings() {
            if !warnings.contains(message) {
                warnings.push(message.clone());
            }
        }
    }

    fn update_keymap_warnings(&mut self, warnings: &[String]) {
        self.dismiss_keymap_warnings();
        if warnings.is_empty() {
            return;
        }
        let body = warnings.join("\n");
        let activation = match self.keymap.path() {
            KeymapFilePath::Unavailable => ToastActivation::Informational,
            KeymapFilePath::Resolved(path) => ToastActivation::Opens(CargoPortToastAction::from(
                AbsolutePath::from(path.to_path_buf()),
            )),
        };

        let id =
            self.framework
                .toasts
                .push_persistent("Keymap warnings", body, Warning, activation, 1);
        self.keymap.set_warnings_id(id);
    }

    pub(super) fn show_keymap_diagnostics(&mut self, messages: &[String]) {
        // `dismiss_keymap_diagnostics` removes the prior persistent diagnostics toast, if any,
        // before `show_keymap_diagnostics` installs its replacement.
        self.dismiss_keymap_diagnostics();

        let body = messages.join("\n");
        let activation = match self.keymap.path() {
            KeymapFilePath::Unavailable => ToastActivation::Informational,
            KeymapFilePath::Resolved(path) => ToastActivation::Opens(CargoPortToastAction::from(
                AbsolutePath::from(path.to_path_buf()),
            )),
        };

        let id = self.framework.toasts.push_persistent(
            "Keymap errors (using defaults)",
            body,
            Error,
            activation,
            1,
        );
        self.keymap.set_diagnostics_id(id);
    }
    pub(super) fn dismiss_keymap_diagnostics(&mut self) {
        if let KeymapDiagnosticsNotice::Tracked(id) = self.keymap.take_diagnostics_id() {
            self.framework.toasts.dismiss(id);
        }
    }
    pub(super) fn dismiss_keymap_warnings(&mut self) {
        if let KeymapWarningsNotice::Tracked(id) = self.keymap.take_warnings_id() {
            self.framework.toasts.dismiss(id);
        }
    }
}
