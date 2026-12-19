use crossterm::event::KeyCode;
use tui_pane::Action;
use tui_pane::ScopeResolveContext;
use tui_pane::resolve_scope;
use tui_pane::write_keymap_toml_section;

use super::KeyBind;
use super::ScopeMap;
use super::actions;
use super::actions::CiRunsAction;
use super::actions::GitAction;
use super::actions::LintsAction;
use super::actions::PackageAction;
use super::actions::ProjectListAction;
use super::actions::TargetsAction;

/// Runtime lookup structure: one `ScopeMap` per scope, built from the
/// TOML config at load time.
#[derive(Clone, Debug, Default)]
pub(crate) struct ResolvedKeymap {
    pub(super) project_list:    ScopeMap<ProjectListAction>,
    pub(super) package:         ScopeMap<PackageAction>,
    pub(super) git:             ScopeMap<GitAction>,
    pub(super) targets:         ScopeMap<TargetsAction>,
    pub(in crate::tui) ci_runs: ScopeMap<CiRunsAction>,
    pub(super) lints:           ScopeMap<LintsAction>,
}

impl ResolvedKeymap {
    /// Return the default keymap with the shared project row bindings.
    pub(crate) fn defaults() -> Self {
        Self {
            project_list: ScopeMap::from(ProjectListAction::key_bindings()),
            package:      ScopeMap::from([(
                KeyBind::from(KeyCode::Enter),
                PackageAction::Activate,
            )]),
            git:          ScopeMap::from([(KeyBind::from(KeyCode::Enter), GitAction::Activate)]),
            targets:      ScopeMap::from([
                (KeyBind::from(KeyCode::Enter), TargetsAction::Activate),
                (
                    KeyBind::from(KeyCode::Char('r')),
                    TargetsAction::ReleaseBuild,
                ),
            ]),
            ci_runs:      ScopeMap::from([
                (KeyBind::from(KeyCode::Enter), CiRunsAction::Activate),
                (KeyBind::from(KeyCode::Char('f')), CiRunsAction::FetchMore),
                (KeyBind::from(KeyCode::Char('b')), CiRunsAction::ShowBranch),
                (KeyBind::from(KeyCode::Char('a')), CiRunsAction::ShowAll),
                (KeyBind::from(KeyCode::Char('d')), CiRunsAction::ClearCache),
            ]),
            lints:        ScopeMap::from([
                (KeyBind::from(KeyCode::Enter), LintsAction::Activate),
                (KeyBind::from(KeyCode::Char('d')), LintsAction::ClearHistory),
            ]),
        }
    }

    fn write_scope<A: Copy + Eq + std::hash::Hash>(
        out: &mut String,
        header: &str,
        scope: &ScopeMap<A>,
        actions: &[A],
        toml_key: fn(A) -> &'static str,
    ) {
        let mut entries: Vec<_> = actions
            .iter()
            .map(|&action| {
                let key_str = scope
                    .key_for(action)
                    .map_or_else(String::new, KeyBind::display);
                (toml_key(action), format!("\"{key_str}\""))
            })
            .collect();
        write_keymap_toml_section(out, header, &mut entries);
    }

    /// Generate the default TOML content for `keymap.toml`.
    pub(super) fn default_toml() -> String {
        let km = Self::defaults();
        let mut out = String::from(
            "# cargo-port keymap configuration\n\
             # Edit bindings below. Format: action = \"key\" or \"modifier-key\"\n\
             # Modifiers: ctrl, alt, shift.  Examples: \"ctrl-r\", \"shift-tab\", \"q\"\n\
             # Note: = and + are treated as the same physical key.\n\
             # Note: when vim navigation is enabled, vim navigation keys are reserved\n\
             #       for navigation and cannot be used as action keys.\n\n",
        );

        Self::write_all_scopes(&mut out, &km);

        out
    }

    /// Generate TOML content from the given keymap (for saving after UI edits).
    pub(super) fn default_toml_from(km: &Self) -> String {
        let mut out = String::new();
        Self::write_all_scopes(&mut out, km);
        out
    }

    fn write_all_scopes(out: &mut String, km: &Self) {
        Self::write_scope(
            out,
            "project_list",
            &km.project_list,
            <ProjectListAction as Action>::ALL,
            actions::action_toml_key::<ProjectListAction>,
        );
        Self::write_scope(
            out,
            "package",
            &km.package,
            <PackageAction as Action>::ALL,
            actions::action_toml_key::<PackageAction>,
        );
        Self::write_scope(
            out,
            "git",
            &km.git,
            <GitAction as Action>::ALL,
            actions::action_toml_key::<GitAction>,
        );
        Self::write_scope(
            out,
            "targets",
            &km.targets,
            <TargetsAction as Action>::ALL,
            actions::action_toml_key::<TargetsAction>,
        );
        Self::write_scope(
            out,
            "ci_runs",
            &km.ci_runs,
            <CiRunsAction as Action>::ALL,
            actions::action_toml_key::<CiRunsAction>,
        );
        Self::write_scope(
            out,
            "lints",
            &km.lints,
            <LintsAction as Action>::ALL,
            actions::action_toml_key::<LintsAction>,
        );
    }
}

pub(super) fn resolve_pane_scopes(
    ctx: &mut ScopeResolveContext<'_>,
    defaults: &ResolvedKeymap,
    keymap: &mut ResolvedKeymap,
) {
    resolve_scope(
        ctx,
        "project_list",
        <ProjectListAction as Action>::ALL,
        actions::action_from_toml_key::<ProjectListAction>,
        actions::action_toml_key::<ProjectListAction>,
        &defaults.project_list,
        &mut keymap.project_list,
    );
    resolve_scope(
        ctx,
        "package",
        <PackageAction as Action>::ALL,
        actions::action_from_toml_key::<PackageAction>,
        actions::action_toml_key::<PackageAction>,
        &defaults.package,
        &mut keymap.package,
    );
    resolve_scope(
        ctx,
        "git",
        <GitAction as Action>::ALL,
        actions::action_from_toml_key::<GitAction>,
        actions::action_toml_key::<GitAction>,
        &defaults.git,
        &mut keymap.git,
    );
    resolve_scope(
        ctx,
        "targets",
        <TargetsAction as Action>::ALL,
        actions::action_from_toml_key::<TargetsAction>,
        actions::action_toml_key::<TargetsAction>,
        &defaults.targets,
        &mut keymap.targets,
    );
    resolve_scope(
        ctx,
        "ci_runs",
        <CiRunsAction as Action>::ALL,
        actions::action_from_toml_key::<CiRunsAction>,
        actions::action_toml_key::<CiRunsAction>,
        &defaults.ci_runs,
        &mut keymap.ci_runs,
    );
    resolve_scope(
        ctx,
        "lints",
        <LintsAction as Action>::ALL,
        actions::action_from_toml_key::<LintsAction>,
        actions::action_toml_key::<LintsAction>,
        &defaults.lints,
        &mut keymap.lints,
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use crossterm::event::KeyModifiers;
    use toml::Table;
    use tui_pane::VimMode;

    use super::*;
    use crate::tui::keymap::load_keymap_from_str;

    /// List the `scope.action` names that conflict with Vim navigation in `ResolvedKeymap`.
    fn vim_mode_conflicts(keymap: &ResolvedKeymap) -> Vec<String> {
        fn check_scope<A: Copy + Eq + std::hash::Hash>(
            scope_name: &str,
            scope: &ScopeMap<A>,
            vim_keys: &[KeyCode; 4],
            toml_key: fn(A) -> &'static str,
            conflicts: &mut Vec<String>,
        ) {
            for (bind, &action) in scope.bindings() {
                if bind.mods == KeyModifiers::NONE && vim_keys.contains(&bind.code) {
                    conflicts.push(format!("{scope_name}.{}", toml_key(action)));
                }
            }
        }

        let vim_keys: [KeyCode; 4] = [
            KeyCode::Char('h'),
            KeyCode::Char('j'),
            KeyCode::Char('k'),
            KeyCode::Char('l'),
        ];
        let mut conflicts = Vec::new();

        check_scope(
            "project_list",
            &keymap.project_list,
            &vim_keys,
            actions::action_toml_key::<ProjectListAction>,
            &mut conflicts,
        );
        check_scope(
            "package",
            &keymap.package,
            &vim_keys,
            actions::action_toml_key::<PackageAction>,
            &mut conflicts,
        );
        check_scope(
            "git",
            &keymap.git,
            &vim_keys,
            actions::action_toml_key::<GitAction>,
            &mut conflicts,
        );
        check_scope(
            "targets",
            &keymap.targets,
            &vim_keys,
            actions::action_toml_key::<TargetsAction>,
            &mut conflicts,
        );
        check_scope(
            "ci_runs",
            &keymap.ci_runs,
            &vim_keys,
            actions::action_toml_key::<CiRunsAction>,
            &mut conflicts,
        );
        check_scope(
            "lints",
            &keymap.lints,
            &vim_keys,
            actions::action_toml_key::<LintsAction>,
            &mut conflicts,
        );

        conflicts
    }

    #[test]
    fn vim_mode_conflicts_detected() {
        let defaults = ResolvedKeymap::defaults();
        let conflicts = vim_mode_conflicts(&defaults);
        // Default keymap doesn't use bare hjkl.
        assert_eq!(conflicts, [] as [String; 0]);

        // Build a keymap with 'h' bound.
        let toml = r#"
[package]
activate = "h"
"#;
        let result = load_keymap_from_str(toml, VimMode::Disabled);
        let conflicts = vim_mode_conflicts(&result.keymap);
        assert!(!conflicts.is_empty(), "expected conflict for 'h' binding");
    }

    #[test]
    fn action_description_and_display_key() {
        let km = ResolvedKeymap::defaults();
        assert_eq!(
            <ProjectListAction as tui_pane::Action>::description(ProjectListAction::ExpandAll),
            "Expand all"
        );
        assert_eq!(
            km.project_list
                .display_key_for(ProjectListAction::ExpandAll),
            "="
        );
        assert_eq!(km.ci_runs.display_key_for(CiRunsAction::ShowBranch), "b");
        assert_eq!(km.ci_runs.display_key_for(CiRunsAction::ShowAll), "a");
    }

    #[test]
    fn project_list_defaults_match_framework_bindings() {
        let defaults = ResolvedKeymap::defaults();
        let framework = ProjectListAction::bindings().into_scope_map();
        for &action in <ProjectListAction as Action>::ALL {
            assert_eq!(
                defaults.project_list.key_for(action).copied(),
                framework
                    .key_for(action)
                    .and_then(tui_pane::KeySequence::single_key),
                "default binding differs for {action:?}"
            );
        }
    }

    #[test]
    fn defaults_scope_map_consistency() {
        fn check<A: Copy + Eq + std::hash::Hash>(scope: &ScopeMap<A>, actions: &[A]) {
            for &action in actions {
                assert!(
                    scope.key_for(action).is_some(),
                    "action missing from by_action"
                );
            }
            for (key, &action) in scope.bindings() {
                assert_eq!(
                    scope.key_for(action),
                    Some(key),
                    "by_key/by_action mismatch"
                );
            }
            assert_eq!(scope.bindings().count(), actions.len());
        }

        let km = ResolvedKeymap::defaults();
        check(&km.project_list, <ProjectListAction as Action>::ALL);
        check(&km.package, <PackageAction as Action>::ALL);
        check(&km.git, <GitAction as Action>::ALL);
        check(&km.targets, <TargetsAction as Action>::ALL);
        check(&km.ci_runs, <CiRunsAction as Action>::ALL);
        check(&km.lints, <LintsAction as Action>::ALL);
    }

    #[test]
    fn default_toml_is_parseable() {
        let toml_str = ResolvedKeymap::default_toml();
        let table: Table = toml_str.parse().unwrap();
        assert!(table.contains_key("project_list"));
        assert!(table.contains_key("package"));
        assert!(table.contains_key("git"));
        assert!(table.contains_key("targets"));
        assert!(table.contains_key("ci_runs"));
        assert!(table.contains_key("lints"));
        for (action, key) in [("expand_row", "right"), ("collapse_row", "left")] {
            assert_eq!(table["project_list"][action].as_str(), Some(key));
        }
    }
}
