use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use toml::Table;
use toml::Value;
use tui_pane::ScopeResolveContext;
use tui_pane::VimMode;
use tui_pane::migrate_overlay_scopes;

use super::KeymapError;
use super::KeymapErrorReason;
use super::constants::CLEAN_ACTION_KEY;
use super::constants::CPU_SCOPE_KEY;
use super::constants::DEFAULT_LEGACY_PAUSE_LINT_BINDING;
use super::constants::GLOBAL_SCOPE_KEY;
#[cfg(test)]
use super::constants::KEYMAP_PATH_OVERRIDE;
use super::constants::LANG_SCOPE_KEY;
use super::constants::LEGACY_CLEAN_SCOPES;
use super::constants::LEGACY_PAUSE_LINT_ACTION_KEY;
use super::constants::PAUSE_ALL_LINTS_ACTION_KEY;
use super::constants::REMOVED_PROJECT_LIST_GLOBAL_ACTIONS;
use super::resolved_keymap;
use super::resolved_keymap::ResolvedKeymap;
use crate::config;
use crate::config::CargoPortConfigurationPathResolution;
use crate::constants::KEYMAP_FILE;

pub(crate) struct KeymapLoadResult {
    pub(in crate::tui) keymap:          ResolvedKeymap,
    pub(in crate::tui) errors:          Vec<KeymapError>,
    pub(in crate::tui) warnings:        Vec<String>,
    pub(in crate::tui) missing_actions: Vec<String>,
}

/// Which source supplies the keymap path for this lookup.
enum KeymapPathResolutionSource {
    /// A thread-local test fixture supplies the complete keymap path.
    #[cfg(test)]
    TestSpecific(PathBuf),
    /// Cargo Port resolves `keymap.toml` under its shared configuration root.
    SharedConfigurationRoot,
}

#[cfg(test)]
pub(crate) enum KeymapPathOverrideGuard {
    Owner { previous: Option<PathBuf> },
    NoOp,
}

#[cfg(test)]
impl Drop for KeymapPathOverrideGuard {
    fn drop(&mut self) {
        let Self::Owner { previous } = self else {
            return;
        };
        let previous = previous.take();
        KEYMAP_PATH_OVERRIDE.with(|slot| {
            *slot.borrow_mut() = previous;
        });
    }
}

/// Path to the keymap config file.
pub(crate) fn keymap_path() -> CargoPortConfigurationPathResolution {
    #[cfg(test)]
    let keymap_path_resolution_source = KEYMAP_PATH_OVERRIDE.with(|slot| {
        slot.borrow().clone().map_or(
            KeymapPathResolutionSource::SharedConfigurationRoot,
            KeymapPathResolutionSource::TestSpecific,
        )
    });
    #[cfg(not(test))]
    let keymap_path_resolution_source = KeymapPathResolutionSource::SharedConfigurationRoot;

    resolve_keymap_path(
        &keymap_path_resolution_source,
        &config::cargo_port_configuration_root(),
    )
}

fn resolve_keymap_path(
    keymap_path_resolution_source: &KeymapPathResolutionSource,
    cargo_port_configuration_root: &CargoPortConfigurationPathResolution,
) -> CargoPortConfigurationPathResolution {
    match keymap_path_resolution_source {
        #[cfg(test)]
        KeymapPathResolutionSource::TestSpecific(path) => {
            CargoPortConfigurationPathResolution::Resolved(path.clone())
        },
        KeymapPathResolutionSource::SharedConfigurationRoot => {
            cargo_port_configuration_root.child(KEYMAP_FILE)
        },
    }
}

#[cfg(test)]
pub(crate) fn override_keymap_path_for_test(path: PathBuf) -> KeymapPathOverrideGuard {
    let previous = KEYMAP_PATH_OVERRIDE.with(|slot| slot.replace(Some(path)));
    KeymapPathOverrideGuard::Owner { previous }
}

/// Set the keymap path override only if no override is already
/// active. Returned guard is a no-op when an override existed; the
/// caller's outer override stays in effect. Lets `make_app` provide
/// a hermetic-default fallback that test helpers like
/// `make_app_with_keymap_toml` can layer on top of without being
/// clobbered.
#[cfg(test)]
pub(crate) fn override_keymap_path_for_test_if_absent(path: PathBuf) -> KeymapPathOverrideGuard {
    let already_set = KEYMAP_PATH_OVERRIDE.with(|slot| slot.borrow().is_some());
    if already_set {
        KeymapPathOverrideGuard::NoOp
    } else {
        override_keymap_path_for_test(path)
    }
}

pub(crate) fn migrate_removed_action_keys_on_disk(path: &Path) -> std::io::Result<()> {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let Ok(mut table) = contents.parse::<Table>() else {
        return Ok(());
    };
    if migrate_removed_action_keys(&mut table) {
        std::fs::write(path, table.to_string())?;
    }
    Ok(())
}

/// Load and validate keymap from disk. Creates the default file if missing.
pub(crate) fn load_keymap(vim_mode: VimMode) -> KeymapLoadResult {
    let path = match keymap_path() {
        CargoPortConfigurationPathResolution::Resolved(path) => path,
        CargoPortConfigurationPathResolution::PlatformDirectoryUnavailable
        | CargoPortConfigurationPathResolution::InvalidEmptyOverride => {
            return KeymapLoadResult {
                keymap:          ResolvedKeymap::defaults(),
                errors:          Vec::new(),
                warnings:        Vec::new(),
                missing_actions: Vec::new(),
            };
        },
    };

    if !path.exists() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, ResolvedKeymap::default_toml());
        return KeymapLoadResult {
            keymap:          ResolvedKeymap::defaults(),
            errors:          Vec::new(),
            warnings:        Vec::new(),
            missing_actions: Vec::new(),
        };
    }

    let contents = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) => {
            return KeymapLoadResult {
                keymap:          ResolvedKeymap::defaults(),
                errors:          vec![KeymapError {
                    scope:  String::new(),
                    action: String::new(),
                    key:    String::new(),
                    reason: KeymapErrorReason::Parse(format!("read error: {e}")),
                }],
                warnings:        Vec::new(),
                missing_actions: Vec::new(),
            };
        },
    };

    let mut table: Table = match contents.parse() {
        Ok(t) => t,
        Err(e) => {
            return KeymapLoadResult {
                keymap:          ResolvedKeymap::defaults(),
                errors:          vec![KeymapError {
                    scope:  String::new(),
                    action: String::new(),
                    key:    String::new(),
                    reason: KeymapErrorReason::Parse(format!("TOML parse error: {e}")),
                }],
                warnings:        Vec::new(),
                missing_actions: Vec::new(),
            };
        },
    };

    let migrated = migrate_removed_action_keys(&mut table);
    let result = resolve_from_table(&table, vim_mode);

    // Backfill missing entries into the file.
    if !result.missing_actions.is_empty() {
        let content = ResolvedKeymap::default_toml_from(&result.keymap);
        let _ = std::fs::write(&path, content);
    } else if migrated {
        let _ = std::fs::write(&path, table.to_string());
    }

    result
}

/// Load keymap from a TOML string (for testing and hot-reload).
pub(crate) fn load_keymap_from_str(toml_str: &str, vim_mode: VimMode) -> KeymapLoadResult {
    let mut table: Table = match toml_str.parse() {
        Ok(t) => t,
        Err(e) => {
            return KeymapLoadResult {
                keymap:          ResolvedKeymap::defaults(),
                errors:          vec![KeymapError {
                    scope:  String::new(),
                    action: String::new(),
                    key:    String::new(),
                    reason: KeymapErrorReason::Parse(format!("TOML parse error: {e}")),
                }],
                warnings:        Vec::new(),
                missing_actions: Vec::new(),
            };
        },
    };
    migrate_removed_action_keys(&mut table);
    resolve_from_table(&table, vim_mode)
}

fn migrate_removed_action_keys(table: &mut Table) -> bool {
    let mut changed = false;
    changed |= migrate_project_list_globals(table);
    changed |= migrate_overlay_scopes(table);
    changed |= migrate_clean_to_global(table);
    changed |= migrate_legacy_pause_lint(table);
    changed
}

/// Replace the former all-lints `pause_lint` action. Its generated Space
/// default is dropped so the new selected-project/all-lints defaults apply;
/// a user-selected non-default shortcut carries over to `pause_all_lints`.
fn migrate_legacy_pause_lint(table: &mut Table) -> bool {
    let Some(global) = table
        .get_mut(GLOBAL_SCOPE_KEY)
        .and_then(toml::Value::as_table_mut)
    else {
        return false;
    };
    let Some(binding) = global.remove(LEGACY_PAUSE_LINT_ACTION_KEY) else {
        return false;
    };
    if global.contains_key(PAUSE_ALL_LINTS_ACTION_KEY) {
        return true;
    }
    if binding
        .as_str()
        .is_some_and(|key| key.eq_ignore_ascii_case(DEFAULT_LEGACY_PAUSE_LINT_BINDING))
    {
        return true;
    }
    global.insert(PAUSE_ALL_LINTS_ACTION_KEY.to_string(), binding);
    true
}

fn migrate_project_list_globals(table: &mut Table) -> bool {
    if matches!(table.get(GLOBAL_SCOPE_KEY), Some(value) if !value.is_table()) {
        return false;
    }

    let Some(project_list) = table
        .get_mut("project_list")
        .and_then(toml::Value::as_table_mut)
    else {
        return false;
    };

    let mut removed = Vec::new();
    for (old_key, global_key) in REMOVED_PROJECT_LIST_GLOBAL_ACTIONS {
        if let Some(value) = project_list.remove(old_key) {
            removed.push((global_key, value));
        }
    }
    if removed.is_empty() {
        return false;
    }

    if !table.contains_key(GLOBAL_SCOPE_KEY) {
        table.insert(GLOBAL_SCOPE_KEY.to_string(), Value::Table(Table::new()));
    }
    let Some(global) = table
        .get_mut(GLOBAL_SCOPE_KEY)
        .and_then(toml::Value::as_table_mut)
    else {
        return false;
    };
    for (global_key, value) in removed {
        if !global.contains_key(global_key) {
            global.insert(global_key.to_string(), value);
        }
    }

    true
}

/// Fold legacy per-pane `clean` bindings into `[global].clean`. Each
/// scope in [`LEGACY_CLEAN_SCOPES`] gets its `clean` key removed; the
/// first non-empty value found is inserted into `[global]` (unless
/// `[global].clean` already exists). Empty `[lang]` / `[cpu]` tables
/// left behind by the removal get pruned, since those scopes no
/// longer hold any pane-local actions.
fn migrate_clean_to_global(table: &mut Table) -> bool {
    let mut migrated_value: Option<Value> = None;
    let mut changed = false;

    for scope in LEGACY_CLEAN_SCOPES {
        let Some(scope_table) = table.get_mut(scope).and_then(toml::Value::as_table_mut) else {
            continue;
        };
        if let Some(value) = scope_table.remove(CLEAN_ACTION_KEY) {
            changed = true;
            if migrated_value.is_none() {
                migrated_value = Some(value);
            }
        }
        if matches!(scope, LANG_SCOPE_KEY | CPU_SCOPE_KEY) && scope_table.is_empty() {
            table.remove(scope);
        }
    }

    if let Some(value) = migrated_value {
        if !table.contains_key(GLOBAL_SCOPE_KEY) {
            table.insert(GLOBAL_SCOPE_KEY.to_string(), Value::Table(Table::new()));
        }
        if let Some(global) = table
            .get_mut(GLOBAL_SCOPE_KEY)
            .and_then(toml::Value::as_table_mut)
            && !global.contains_key(CLEAN_ACTION_KEY)
        {
            global.insert(CLEAN_ACTION_KEY.to_string(), value);
        }
    }

    changed
}

fn resolve_from_table(table: &Table, vim_mode: VimMode) -> KeymapLoadResult {
    let defaults = ResolvedKeymap::defaults();
    let mut keymap = ResolvedKeymap::default();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut missing_actions = Vec::new();

    let mut scope_resolve_context = ScopeResolveContext {
        table,
        errors: &mut errors,
        warnings: &mut warnings,
        missing_actions: &mut missing_actions,
        vim_mode,
        canonical_code: super::canonical_code,
    };
    resolved_keymap::resolve_pane_scopes(&mut scope_resolve_context, &defaults, &mut keymap);

    KeymapLoadResult {
        keymap,
        errors,
        warnings,
        missing_actions,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use crossterm::event::KeyCode;
    use crossterm::event::KeyModifiers;

    use super::*;
    use crate::tui::keymap::CiRunsAction;
    use crate::tui::keymap::KeyBind;
    use crate::tui::keymap::PackageAction;
    use crate::tui::keymap::ProjectListAction;
    use crate::tui::keymap::constants::APP_SIDE_ARRAY_TOML;
    #[test]
    fn test_specific_keymap_path_wins_over_the_shared_configuration_root() {
        let test_keymap_path = PathBuf::from("/test-fixture/keymap.toml");
        let shared_configuration_root =
            CargoPortConfigurationPathResolution::Resolved(PathBuf::from("/ambient/cargo-port"));

        assert_eq!(
            resolve_keymap_path(
                &KeymapPathResolutionSource::TestSpecific(test_keymap_path.clone()),
                &shared_configuration_root,
            ),
            CargoPortConfigurationPathResolution::Resolved(test_keymap_path)
        );
    }

    #[test]
    fn default_toml_loads_without_errors() {
        let toml_str = ResolvedKeymap::default_toml();
        let result = load_keymap_from_str(&toml_str, VimMode::Disabled);
        assert!(
            result.errors.is_empty(),
            "errors: {:?}",
            result
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn existing_shift_arrow_keymap_keeps_its_bindings_and_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("keymap.toml");
        let mut table: Table = ResolvedKeymap::default_toml().parse().unwrap();
        for (action, key) in [
            ("expand_row", "Shift+Right"),
            ("collapse_row", "Shift+Left"),
        ] {
            table["project_list"][action] = Value::String(key.to_string());
        }
        let contents = table.to_string();
        std::fs::write(&path, &contents).unwrap();
        let _keymap_path = override_keymap_path_for_test(path.clone());

        let loaded = load_keymap(VimMode::Disabled);

        assert!(loaded.errors.is_empty());
        assert_eq!(loaded.missing_actions, [] as [std::string::String; 0]);
        for (action, code) in [
            (ProjectListAction::ExpandRow, KeyCode::Right),
            (ProjectListAction::CollapseRow, KeyCode::Left),
        ] {
            assert_eq!(
                loaded.keymap.project_list.key_for(action),
                Some(&KeyBind::from_parts(code, KeyModifiers::SHIFT))
            );
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    }

    #[test]
    fn action_with_secondary_binding_keeps_its_primary_key_hint() {
        let result = load_keymap_from_str(APP_SIDE_ARRAY_TOML, VimMode::Disabled);
        assert!(result.errors.is_empty());
        let primary = KeyBind::from_parts(KeyCode::Right, KeyModifiers::SHIFT);
        let secondary = KeyBind::from(KeyCode::Char('l'));
        let scope = &result.keymap.project_list;

        assert_eq!(
            scope.action_for(&primary),
            Some(ProjectListAction::ExpandRow)
        );
        assert_eq!(
            scope.action_for(&secondary),
            Some(ProjectListAction::ExpandRow)
        );
        assert_eq!(scope.key_for(ProjectListAction::ExpandRow), Some(&primary));
    }

    #[test]
    fn pane_scope_conflict_detected() {
        let toml = r#"
[project_list]
expand_all = "c"
collapse_all = "c"
"#;
        let result = load_keymap_from_str(toml, VimMode::Disabled);
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e.reason, KeymapErrorReason::ConflictWithinScope(_))),
            "expected intra-scope conflict for duplicate 'c'"
        );
    }

    #[test]
    fn occupied_default_key_reports_a_conflict_without_overwriting_a_loaded_binding() {
        let result = load_keymap_from_str(
            r#"[project_list]
expand_all = "-"
"#,
            VimMode::Disabled,
        );
        let key = KeyBind::from(KeyCode::Char('-'));
        assert_eq!(
            result.keymap.project_list.action_for(&key),
            Some(ProjectListAction::ExpandAll)
        );
        assert_eq!(
            result
                .keymap
                .project_list
                .key_for(ProjectListAction::ExpandAll),
            Some(&key)
        );
        assert_eq!(
            result
                .keymap
                .project_list
                .key_for(ProjectListAction::CollapseAll),
            None
        );
        assert_eq!(result.errors.len(), 1);
        let conflict = &result.errors[0];
        assert_eq!(conflict.scope, "project_list");
        assert_eq!(conflict.action, "collapse_all");
        assert_eq!(conflict.key, "-");
        assert!(matches!(
            &conflict.reason,
            KeymapErrorReason::ConflictWithinScope(existing) if existing == "expand_all"
        ));
    }

    #[test]
    fn cross_scope_same_key_is_ok() {
        let toml = r#"
[global]
quit = "q"
restart = "Shift+r"
find = "/"
settings = "s"
next_pane = "Tab"
prev_pane = "Shift+Tab"
open_keymap = "Ctrl+k"

[project_list]
expand_all = "d"

[ci_runs]
clear_cache = "d"
"#;
        let result = load_keymap_from_str(toml, VimMode::Disabled);
        assert!(
            !result
                .errors
                .iter()
                .any(|e| !matches!(e.reason, KeymapErrorReason::UnknownAction)),
            "unexpected errors"
        );
    }

    #[test]
    fn vim_mode_reservation() {
        let toml = r#"
[global]
quit = "q"
restart = "Shift+r"
find = "/"
settings = "s"
next_pane = "Tab"
prev_pane = "Shift+Tab"
open_keymap = "Ctrl+k"

[project_list]
expand_all = "h"
"#;
        let result = load_keymap_from_str(toml, VimMode::Enabled);
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e.reason, KeymapErrorReason::ReservedForVimMode)),
            "expected vim reservation error for 'h'"
        );
    }

    #[test]
    fn vim_mode_allows_modified_hjkl() {
        let toml = r#"
[global]
quit = "q"
restart = "Shift+r"
find = "/"
settings = "s"
next_pane = "Tab"
prev_pane = "Shift+Tab"
focus_list = "Esc"
open_keymap = "Ctrl+h"
"#;
        let result = load_keymap_from_str(toml, VimMode::Enabled);
        assert!(
            !result
                .errors
                .iter()
                .any(|e| matches!(e.reason, KeymapErrorReason::ReservedForVimMode)),
            "Ctrl+h should be allowed even with vim mode"
        );
    }

    #[test]
    fn unknown_action_reported() {
        let toml = r#"
[project_list]
claen = "c"
"#;
        let result = load_keymap_from_str(toml, VimMode::Disabled);
        let unknown: Vec<_> = result
            .errors
            .iter()
            .filter(|e| matches!(e.reason, KeymapErrorReason::UnknownAction))
            .collect();
        assert!(
            !unknown.is_empty(),
            "expected unknown action for typo 'claen'"
        );
        assert_eq!(unknown[0].action, "claen");
        assert_eq!(unknown[0].key, "c");
        assert_eq!(
            unknown[0].to_string(),
            "project_list.claen: \"c\" — unknown action (ignored)",
        );
    }

    #[test]
    fn legacy_project_list_removed_actions_move_to_global_table_before_validation() {
        let mut table: Table = r#"
[global]
quit = "q"
restart = "R"
find = "/"
settings = "s"
next_pane = "Tab"
prev_pane = "Shift+Tab"
open_keymap = "Ctrl+k"
dismiss = "x"

[project_list]
open_editor = "Enter"
rescan = "Ctrl+r"
expand_all = "="
collapse_all = "-"
"#
        .parse()
        .unwrap();

        assert!(migrate_removed_action_keys(&mut table));

        let project_list = table.get("project_list").and_then(Value::as_table).unwrap();
        assert!(!project_list.contains_key("open_editor"));
        assert!(!project_list.contains_key("rescan"));
        let global = table.get("global").and_then(Value::as_table).unwrap();
        assert_eq!(
            global.get("open_editor").and_then(Value::as_str),
            Some("Enter"),
        );
        assert_eq!(global.get("rescan").and_then(Value::as_str), Some("Ctrl+r"),);

        let result = resolve_from_table(&table, VimMode::Disabled);
        assert!(
            result
                .errors
                .iter()
                .all(|e| !matches!(e.reason, KeymapErrorReason::UnknownAction)),
            "migrated removed actions should not be reported as unknown: {:?}",
            result
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn legacy_project_list_removed_action_does_not_override_global_value() {
        let mut table: Table = r#"
[global]
open_editor = "E"

[project_list]
open_editor = "Enter"
"#
        .parse()
        .unwrap();

        assert!(migrate_removed_action_keys(&mut table));

        let project_list = table.get("project_list").and_then(Value::as_table).unwrap();
        assert!(!project_list.contains_key("open_editor"));
        let global = table.get("global").and_then(Value::as_table).unwrap();
        assert_eq!(global.get("open_editor").and_then(Value::as_str), Some("E"),);
    }

    #[test]
    fn legacy_space_pause_binding_yields_new_pause_defaults() {
        let mut table: Table = "[global]\npause_lint = \"space\"\n".parse().unwrap();

        assert!(migrate_removed_action_keys(&mut table));

        let global = table.get("global").and_then(Value::as_table).unwrap();
        assert!(!global.contains_key("pause_lint"));
        assert!(!global.contains_key("pause_all_lints"));
    }

    #[test]
    fn legacy_custom_pause_binding_moves_to_all_lints() {
        let mut table: Table = "[global]\npause_lint = \"ctrl-p\"\n".parse().unwrap();

        assert!(migrate_removed_action_keys(&mut table));

        let global = table.get("global").and_then(Value::as_table).unwrap();
        assert_eq!(
            global.get("pause_all_lints").and_then(Value::as_str),
            Some("ctrl-p"),
        );
    }

    #[test]
    fn partial_acceptance_valid_bindings_applied() {
        let toml = r#"
[project_list]
expand_all = "x"
collapse_all = "x"
"#;
        let result = load_keymap_from_str(toml, VimMode::Disabled);
        // expand_all = "x" should be accepted.
        assert_eq!(
            result
                .keymap
                .project_list
                .key_for(ProjectListAction::ExpandAll),
            Some(&KeyBind::from(KeyCode::Char('x')))
        );
        // collapse_all = "x" conflicts with expand_all, so it falls back.
        assert!(
            result
                .keymap
                .project_list
                .key_for(ProjectListAction::CollapseAll)
                .is_some(),
            "collapse_all should have a fallback binding"
        );
        assert!(!result.errors.is_empty());
    }

    #[test]
    fn malformed_toml_returns_defaults() {
        let result = load_keymap_from_str("{{invalid toml", VimMode::Disabled);
        assert!(!result.errors.is_empty());
        // Should have defaults for all actions.
        assert!(
            result
                .keymap
                .project_list
                .key_for(ProjectListAction::ExpandAll)
                .is_some()
        );
    }

    #[test]
    fn legacy_loader_no_longer_checks_global_conflicts() {
        let toml = r#"
[global]
quit = "q"
restart = "R"
find = "/"
open_editor = "e"
open_terminal = "t"
settings = "s"
next_pane = "Tab"
prev_pane = "Shift+Tab"
dismiss = "x"
open_keymap = "Ctrl+k"

[ci_runs]
activate = "Enter"
show_branch = "t"
clear_cache = "d"
"#;
        let result = load_keymap_from_str(toml, VimMode::Disabled);

        assert!(
            result.errors.is_empty(),
            "legacy loader should ignore framework-owned globals: {:?}",
            result
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            result.keymap.ci_runs.key_for(CiRunsAction::ShowBranch),
            Some(&KeyBind::from(KeyCode::Char('t')))
        );
    }

    #[test]
    fn missing_action_detected() {
        // Omit `activate` from package — should appear in missing_actions.
        let toml = r"
[package]
";
        let result = load_keymap_from_str(toml, VimMode::Disabled);
        assert!(
            result
                .missing_actions
                .iter()
                .any(|m| m == "package.activate"),
            "expected package.activate in missing_actions: {:?}",
            result.missing_actions
        );
        // Default should still be applied.
        assert_eq!(
            result.keymap.package.key_for(PackageAction::Activate),
            Some(&KeyBind::from(KeyCode::Enter))
        );
    }

    #[test]
    fn complete_keymap_has_no_missing() {
        let toml_str = ResolvedKeymap::default_toml();
        let result = load_keymap_from_str(&toml_str, VimMode::Disabled);
        assert!(
            result.missing_actions.is_empty(),
            "default toml should have no missing actions: {:?}",
            result.missing_actions
        );
    }

    #[test]
    fn app_side_loader_accepts_array_bindings_without_marking_actions_missing() {
        let result = load_keymap_from_str(APP_SIDE_ARRAY_TOML, VimMode::Disabled);

        assert!(
            result.missing_actions.is_empty(),
            "array-valued bindings are present, not missing: {:?}",
            result.missing_actions
        );
        assert!(result.errors.is_empty());
        assert_eq!(
            result
                .keymap
                .project_list
                .action_for(&KeyBind::from(KeyCode::Char('h'))),
            Some(ProjectListAction::CollapseRow)
        );
        assert_eq!(
            result
                .keymap
                .project_list
                .action_for(&KeyBind::from_parts(KeyCode::Left, KeyModifiers::SHIFT,)),
            Some(ProjectListAction::CollapseRow)
        );
    }

    #[test]
    fn vim_reserved_secondary_array_binding_does_not_error_when_primary_is_valid() {
        let result = load_keymap_from_str(APP_SIDE_ARRAY_TOML, VimMode::Enabled);

        assert!(result.errors.is_empty());
        assert_eq!(
            result.warnings,
            vec![
                "Ignored secondary binding project_list.expand_row: \"l\" — reserved for vim navigation. Remove it from keymap.toml or disable vim navigation.",
                "Ignored secondary binding project_list.collapse_row: \"h\" — reserved for vim navigation. Remove it from keymap.toml or disable vim navigation.",
            ],
        );
        assert_eq!(result.missing_actions, [] as [String; 0]);
        assert_eq!(
            result
                .keymap
                .project_list
                .action_for(&KeyBind::from_parts(KeyCode::Right, KeyModifiers::SHIFT,)),
            Some(ProjectListAction::ExpandRow)
        );
        assert_eq!(
            result
                .keymap
                .project_list
                .action_for(&KeyBind::from(KeyCode::Char('l'))),
            None
        );
    }

    #[test]
    fn missing_entire_scope_detected() {
        // No [lints] section at all — its actions should appear in missing.
        let toml = r#"
[global]
quit = "q"
restart = "R"
find = "/"
settings = "s"
next_pane = "Tab"
prev_pane = "Shift+Tab"
dismiss = "x"
open_keymap = "Ctrl+k"
"#;
        let result = load_keymap_from_str(toml, VimMode::Disabled);
        assert!(
            result
                .missing_actions
                .iter()
                .any(|m| m.starts_with("lints.")),
            "expected lints actions in missing: {:?}",
            result.missing_actions
        );
    }
}
