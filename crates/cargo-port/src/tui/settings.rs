use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use toml::Table;
use toml::Value;
use tui_pane::Appearance;
use tui_pane::FrameworkOverlayId;
use tui_pane::KeymapPane;
use tui_pane::NavAction;
use tui_pane::Navigation;
use tui_pane::OverlayAction;
use tui_pane::PaneFocusState;
use tui_pane::PaneFrameChrome;
use tui_pane::PaneSelectionState;
use tui_pane::Renderable;
use tui_pane::SECTION_HEADER_INDENT;
use tui_pane::SECTION_ITEM_INDENT;
use tui_pane::SettingCodecs;
use tui_pane::SettingStep;
use tui_pane::SettingsCommand;
use tui_pane::SettingsError;
use tui_pane::SettingsFileSpec;
use tui_pane::SettingsHost;
use tui_pane::SettingsNavigation;
use tui_pane::SettingsPane;
use tui_pane::SettingsRegistry;
use tui_pane::SettingsRenderOptions;
use tui_pane::SettingsRow as FrameworkSettingsRow;
use tui_pane::SettingsSection;
use tui_pane::SettingsSelectionLine;
use tui_pane::SettingsStore;
use tui_pane::ToastDuration;
use tui_pane::ToastSettings;
use tui_pane::ViewportOverflow;
use tui_pane::VimMode;
use tui_pane::error_color;
use tui_pane::inline_error_color;
use tui_pane::label_color;
use tui_pane::read_array;
use tui_pane::read_bool;
use tui_pane::read_float;
use tui_pane::read_int;
use tui_pane::read_string;
use tui_pane::render_overflow_affordance;
use tui_pane::success_color;
use tui_pane::title_color;
use tui_pane::write_value;

use super::app::App;
use super::constants::SETTINGS_POPUP_WIDTH;
use super::constants::TOGGLE_OFF;
use super::constants::TOGGLE_ON;
use super::overlays::PopupFrame;
use super::render;
use super::render_context::PaneRenderCtx;
use super::theme_roles;
use crate::cache_paths;
use crate::config;
use crate::config::CacheRetentionPolicy;
use crate::config::CargoPortConfig;
use crate::config::CargoPortConfigurationPathResolution;
use crate::config::CratesIoReleaseGroupConfig;
use crate::config::LintCommandConfig;
use crate::constants::APP_NAME;
use crate::constants::CONFIG_FILE;
use crate::constants::MIN_CPU_POLL_MS;
use crate::support::branch_names;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingOption {
    CacheRoot,
    InvertScroll,
    IncludeNonRust,
    NavigationKeys,
    EdgeScroll,
    CiRunCount,
    Editor,
    TerminalCommand,
    MainBranch,
    OtherPrimaryBranches,
    IncludeDirs,
    ExcludeDirs,
    InlineDirs,
    StatusToastVisibleSecs,
    FinishedTaskVisibleSecs,
    DiscoveryShimmerSecs,
    CpuPollMs,
    CpuLowUtilizationMaxPercent,
    CpuMediumUtilizationMaxPercent,
    LintsEnabled,
    LintOnDiscovery,
    LintProjects,
    LintCommands,
    LintCacheSize,
    LintIdleBeforeLintSecs,
    AppearanceMode,
    LightTheme,
    DarkTheme,
    FocusedPaneTint,
    Transparent,
}

/// How a setting's row is drawn and how it answers the keys. Every row
/// of one kind draws and behaves alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingKind {
    /// On or off, drawn `< ON >`: left, right, Enter and Space all flip
    /// it.
    Toggle,
    /// One of a run of values, drawn `< value >`: left and right step
    /// it, and Enter steps it forward unless it opens the text editor.
    Stepper,
    /// Drawn as its value: Enter opens the text editor.
    Value,
}

impl SettingOption {
    const fn kind(self) -> SettingKind {
        match self {
            Self::InvertScroll
            | Self::IncludeNonRust
            | Self::NavigationKeys
            | Self::EdgeScroll
            | Self::LintsEnabled
            | Self::LintOnDiscovery
            | Self::FocusedPaneTint
            | Self::Transparent => SettingKind::Toggle,
            Self::CiRunCount | Self::AppearanceMode | Self::LightTheme | Self::DarkTheme => {
                SettingKind::Stepper
            },
            Self::CacheRoot
            | Self::Editor
            | Self::TerminalCommand
            | Self::MainBranch
            | Self::OtherPrimaryBranches
            | Self::IncludeDirs
            | Self::ExcludeDirs
            | Self::InlineDirs
            | Self::StatusToastVisibleSecs
            | Self::FinishedTaskVisibleSecs
            | Self::DiscoveryShimmerSecs
            | Self::CpuPollMs
            | Self::CpuLowUtilizationMaxPercent
            | Self::CpuMediumUtilizationMaxPercent
            | Self::LintProjects
            | Self::LintCommands
            | Self::LintCacheSize
            | Self::LintIdleBeforeLintSecs => SettingKind::Value,
        }
    }
}

/// A toggle row's value: [`TOGGLE_ON`] or [`TOGGLE_OFF`].
fn on_off(on: bool) -> String { if on { TOGGLE_ON } else { TOGGLE_OFF }.to_string() }

fn parse_dir_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

type SettingsUiRow = (Option<SettingOption>, String, String);

fn setting_at_selection(rows: &[SettingsUiRow], selection_index: usize) -> Option<SettingOption> {
    rows.iter()
        .filter_map(|(setting, _, _)| *setting)
        .nth(selection_index)
}

fn selected_setting(app: &App) -> Option<SettingOption> {
    let rows = settings_rows(app, app.config.current());
    setting_at_selection(&rows, app.framework.settings_pane.viewport().pos())
}

pub(super) fn selection_index_for_setting(app: &App, target: SettingOption) -> Option<usize> {
    settings_rows(app, app.config.current())
        .iter()
        .filter_map(|(setting, _, _)| *setting)
        .position(|setting| setting == target)
}

#[cfg(test)]
pub(super) fn selection_index_for_setting_for_test(
    app: &App,
    target: SettingOption,
) -> Option<usize> {
    selection_index_for_setting(app, target)
}

fn settings_popup_height(line_count: usize, area_height: u16) -> u16 {
    let content_height = u16::try_from(line_count)
        .unwrap_or(u16::MAX)
        .saturating_add(3);
    content_height.min(area_height.saturating_sub(2))
}

fn format_lint_projects(cargo_port_config: &CargoPortConfig) -> String {
    if cargo_port_config.lint.include.is_empty() {
        "—".to_string()
    } else {
        format_sorted_list(&cargo_port_config.lint.include)
    }
}

fn format_sorted_list(values: &[String]) -> String {
    let mut sorted = values.to_vec();
    sorted.sort_unstable_by_key(|value| value.to_lowercase());
    sorted.join(", ")
}

fn normalize_sorted_list(value: &str) -> Vec<String> {
    let mut entries = parse_dir_list(value);
    entries.sort_unstable_by_key(|entry| entry.to_lowercase());
    entries
}

fn restore_settings_table(app: &mut App, snapshot: Table) {
    app.framework.settings_store_mut().replace_table(snapshot);
}

fn save_app_table_update(
    app: &mut App,
    mutate: impl FnOnce(&mut Table) -> Result<(), SettingsError>,
) -> Result<CargoPortConfig, String> {
    let snapshot = app.framework.settings_store().table().clone();
    if let Err(err) = mutate(app.framework.settings_store_mut().table_mut()) {
        restore_settings_table(app, snapshot);
        return Err(err.to_string());
    }
    let next = match CargoPortConfig::from_table(app.framework.settings_store().table()) {
        Ok(config) => config,
        Err(err) => {
            restore_settings_table(app, snapshot);
            return Err(err);
        },
    };
    if let Err(err) = app.framework.settings_store_mut().save() {
        restore_settings_table(app, snapshot);
        return Err(err.to_string());
    }
    app.apply_config(&next);
    app.config.sync_stamp();
    Ok(next)
}

fn save_app_setting(
    app: &mut App,
    mutate: impl FnOnce(&mut Table) -> Result<(), SettingsError>,
) -> bool {
    match save_app_table_update(app, mutate) {
        Ok(_) => true,
        Err(err) => {
            app.overlays.set_inline_error(err);
            false
        },
    }
}

fn save_app_setting_with_toast(
    app: &mut App,
    mutate: impl FnOnce(&mut Table) -> Result<(), SettingsError>,
) -> bool {
    let saved = save_app_setting(app, mutate);
    if saved {
        app.show_timed_toast("Settings", "Saved");
    }
    saved
}

fn save_number_setting(
    app: &mut App,
    value: &str,
    apply: impl FnOnce(&mut Table, f64) -> Result<(), SettingsError>,
) -> bool {
    let Ok(number) = value.parse::<f64>() else {
        finish_settings_edit_with_error(app, format!("Invalid number: {value}"));
        return false;
    };
    save_app_setting(app, |table| apply(table, number))
}

fn save_toast_number_setting(
    app: &mut App,
    value: &str,
    key: &'static str,
    apply: impl FnOnce(&mut ToastSettings, ToastDuration),
) -> bool {
    let Ok(number) = value.parse::<f64>() else {
        finish_settings_edit_with_error(app, format!("Invalid number: {value}"));
        return false;
    };
    let Ok(duration) = ToastDuration::try_from_secs(key, number) else {
        finish_settings_edit_with_error(app, format!("Invalid number: {value}"));
        return false;
    };
    let mut settings = app.framework.toast_settings().clone();
    apply(&mut settings, duration);
    save_toast_settings(app, &settings)
}

fn save_toast_settings(app: &mut App, settings: &ToastSettings) -> bool {
    let snapshot = app.framework.settings_store().table().clone();
    settings.write_to_table(app.framework.settings_store_mut().table_mut());
    let next = match ToastSettings::from_table(app.framework.settings_store().table()) {
        Ok(settings) => settings,
        Err(err) => {
            restore_settings_table(app, snapshot);
            app.overlays.set_inline_error(err.to_string());
            return false;
        },
    };
    match app.framework.settings_store_mut().save() {
        Ok(()) => {
            app.framework.set_toast_settings(next);
            app.show_timed_toast("Settings", "Saved");
            true
        },
        Err(err) => {
            restore_settings_table(app, snapshot);
            app.overlays.set_inline_error(err.to_string());
            false
        },
    }
}

fn save_sorted_list_setting(
    app: &mut App,
    value: &str,
    apply: impl FnOnce(&mut Table, Vec<String>) -> Result<(), SettingsError>,
) {
    let values = normalize_sorted_list(value);
    let _ = save_app_setting(app, |table| apply(table, values));
}

fn save_u32_setting(
    app: &mut App,
    value: &str,
    apply: impl FnOnce(&mut Table, u32) -> Result<(), SettingsError>,
) -> bool {
    let Ok(number) = value.parse::<u32>() else {
        finish_settings_edit_with_error(app, format!("Invalid number: {value}"));
        return false;
    };
    save_app_setting(app, |table| apply(table, number.max(1)))
}

fn bounded_u8_from_u32(value: u32) -> u8 {
    u8::try_from(value.min(u32::from(u8::MAX))).unwrap_or(u8::MAX)
}

fn save_string_setting(
    app: &mut App,
    value: &str,
    apply: impl FnOnce(&mut Table, String) -> Result<(), SettingsError>,
) {
    let value = value.trim().to_string();
    let _ = save_app_setting(app, |table| apply(table, value));
}

fn format_lint_commands_from_commands(commands: &[LintCommandConfig]) -> String {
    commands
        .iter()
        .map(|command| command.command.trim().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_lint_commands(cargo_port_config: &CargoPortConfig) -> String {
    let commands = if cargo_port_config.lint.commands.is_empty() {
        cargo_port_config.lint.resolved_commands()
    } else {
        cargo_port_config.lint.commands.clone()
    };
    format_lint_commands_from_commands(&commands)
}

fn format_lint_cache_size(cargo_port_config: &CargoPortConfig) -> String {
    cargo_port_config.lint.cache_size.clone()
}

fn format_lint_idle_before_lint_secs(cargo_port_config: &CargoPortConfig) -> String {
    format!("{}s", cargo_port_config.lint.idle_before_lint_secs)
}

fn format_cache_root(cargo_port_config: &CargoPortConfig) -> String {
    if cargo_port_config.cache.root.trim().is_empty() {
        format!("{} (default)", cache_paths::default_app_cache_root())
    } else {
        cargo_port_config.cache.root.clone()
    }
}

fn format_terminal_command(cargo_port_config: &CargoPortConfig) -> String {
    if cargo_port_config.tui.terminal_command.trim().is_empty() {
        "Not configured. Set this command to enable the global terminal shortcut.".to_string()
    } else {
        cargo_port_config.tui.terminal_command.clone()
    }
}

fn format_other_primary_branches(cargo_port_config: &CargoPortConfig) -> String {
    if cargo_port_config.tui.other_primary_branches.is_empty() {
        "—".to_string()
    } else {
        cargo_port_config.tui.other_primary_branches.join(", ")
    }
}

fn format_secs(secs: f64) -> String {
    // When `secs.fract()` is zero, `format_secs` omits the decimal point for whole-number seconds.
    if secs.fract() == 0.0 {
        format!("{secs:.0}")
    } else {
        format!("{secs}")
    }
}

fn format_toast_duration_secs(duration: ToastDuration) -> String {
    format_secs(duration.as_secs_f64())
}

fn format_status_toast_visible_secs(app: &App) -> String {
    format_toast_duration_secs(app.framework.toast_settings().status_toast_visible)
}

fn format_finished_task_visible_secs(app: &App) -> String {
    format_toast_duration_secs(app.framework.toast_settings().finished_task_visible)
}

fn format_discovery_shimmer_secs(cargo_port_config: &CargoPortConfig) -> String {
    format_secs(cargo_port_config.tui.discovery_shimmer_secs)
}

fn format_cpu_poll_ms(cargo_port_config: &CargoPortConfig) -> String {
    cargo_port_config.cpu.poll_ms.to_string()
}

fn format_cpu_low_utilization_max(cargo_port_config: &CargoPortConfig) -> String {
    cargo_port_config
        .cpu
        .low_utilization_max_percent
        .to_string()
}

fn format_cpu_medium_utilization_max(cargo_port_config: &CargoPortConfig) -> String {
    cargo_port_config
        .cpu
        .medium_utilization_max_percent
        .to_string()
}

pub(super) fn cargo_port_settings_registry() -> SettingsRegistry {
    let registry = SettingsRegistry::new();
    let registry = register_general_settings(registry);
    let registry = register_cpu_settings(registry);
    let registry = register_lint_settings(registry);
    register_appearance_settings(registry)
}

fn register_appearance_settings(registry: SettingsRegistry) -> SettingsRegistry {
    registry
        .add_string_in(
            SettingsSection::App("appearance"),
            "mode",
            get_appearance_mode,
            set_appearance_mode,
        )
        .add_string_in(
            SettingsSection::App("appearance"),
            "light_theme",
            get_appearance_light_theme,
            set_appearance_light_theme,
        )
        .add_string_in(
            SettingsSection::App("appearance"),
            "dark_theme",
            get_appearance_dark_theme,
            set_appearance_dark_theme,
        )
        .add_bool_in(
            SettingsSection::App("appearance"),
            "focused_pane_tint",
            get_focused_pane_tint,
            set_focused_pane_tint,
        )
        .add_bool_in(
            SettingsSection::App("appearance"),
            "transparent",
            get_transparent,
            set_transparent,
        )
}

fn register_general_settings(registry: SettingsRegistry) -> SettingsRegistry {
    registry
        .add_string_in(
            SettingsSection::App("cache"),
            "root",
            get_cache_root,
            set_cache_root,
        )
        .add_bool_in(
            SettingsSection::App("mouse"),
            "invert_scroll",
            get_invert_scroll,
            set_invert_scroll,
        )
        .add_bool_in(
            SettingsSection::App("tui"),
            "include_non_rust",
            get_include_non_rust,
            set_include_non_rust,
        )
        .add_bool_in(
            SettingsSection::App("tui"),
            "navigation_keys",
            get_navigation_keys,
            set_navigation_keys,
        )
        .add_bool_in(
            SettingsSection::App("tui"),
            "edge_scroll",
            get_edge_scroll,
            set_edge_scroll,
        )
        .add_int_in(
            SettingsSection::App("tui"),
            "ci_run_count",
            get_ci_run_count,
            set_ci_run_count,
        )
        .add_string_in(
            SettingsSection::App("tui"),
            "editor",
            get_editor,
            set_editor,
        )
        .add_string_in(
            SettingsSection::App("tui"),
            "terminal_command",
            get_terminal_command,
            set_terminal_command,
        )
        .add_string_in(
            SettingsSection::App("tui"),
            "main_branch",
            get_main_branch,
            set_main_branch,
        )
        .add_custom_in(
            SettingsSection::App("tui"),
            "other_primary_branches",
            SettingCodecs {
                format: format_other_primary_branches_table,
                parse:  set_other_primary_branches,
                adjust: None,
            },
        )
        .add_custom_in(
            SettingsSection::App("tui"),
            "include_dirs",
            SettingCodecs {
                format: format_include_dirs,
                parse:  set_include_dirs,
                adjust: None,
            },
        )
        .add_custom_in(
            SettingsSection::App("tui"),
            "exclude_dirs",
            SettingCodecs {
                format: format_exclude_dirs,
                parse:  set_exclude_dirs,
                adjust: None,
            },
        )
        .add_custom_in(
            SettingsSection::App("tui"),
            "inline_dirs",
            SettingCodecs {
                format: format_inline_dirs,
                parse:  set_inline_dirs,
                adjust: None,
            },
        )
        .add_float_in(
            SettingsSection::App("tui"),
            "discovery_shimmer_secs",
            get_discovery_shimmer_secs,
            set_discovery_shimmer_secs,
        )
}

fn register_cpu_settings(registry: SettingsRegistry) -> SettingsRegistry {
    registry
        .add_int_in(
            SettingsSection::App("cpu"),
            "poll_ms",
            get_cpu_poll_ms,
            set_cpu_poll_ms,
        )
        .add_int_in(
            SettingsSection::App("cpu"),
            "low_utilization_max_percent",
            get_cpu_low_utilization_max,
            set_cpu_low_utilization_max,
        )
        .add_int_in(
            SettingsSection::App("cpu"),
            "medium_utilization_max_percent",
            get_cpu_medium_utilization_max,
            set_cpu_medium_utilization_max,
        )
}

fn register_lint_settings(registry: SettingsRegistry) -> SettingsRegistry {
    registry
        .add_bool_in(
            SettingsSection::App("lint"),
            "enabled",
            get_lints_enabled,
            set_lints_enabled,
        )
        .add_bool_in(
            SettingsSection::App("lint"),
            "on_discovery",
            get_lint_on_discovery,
            set_lint_on_discovery,
        )
        .add_custom_in(
            SettingsSection::App("lint"),
            "include",
            SettingCodecs {
                format: format_lint_projects_table,
                parse:  set_lint_projects,
                adjust: None,
            },
        )
        .add_custom_in(
            SettingsSection::App("lint"),
            "commands",
            SettingCodecs {
                format: format_lint_commands_table,
                parse:  set_lint_commands,
                adjust: None,
            },
        )
        .add_string_in(
            SettingsSection::App("lint"),
            "cache_size",
            format_lint_cache_size_table,
            set_lint_cache_size,
        )
        .add_int_in(
            SettingsSection::App("lint"),
            "idle_before_lint_secs",
            get_lint_idle_before_lint_secs,
            set_lint_idle_before_lint_secs,
        )
}

pub(super) struct StartupSettings {
    pub(super) cargo_port_config: CargoPortConfig,
    pub(super) store:             SettingsStore,
    pub(super) toast_settings:    ToastSettings,
}

pub(super) fn load_cargo_port_settings_for_startup() -> Result<StartupSettings, String> {
    let (settings_spec, should_seed_file) = match config::config_path() {
        CargoPortConfigurationPathResolution::Resolved(config_path) => (
            SettingsFileSpec::new(APP_NAME, CONFIG_FILE).with_path(&config_path),
            !config_path.exists(),
        ),
        CargoPortConfigurationPathResolution::PlatformDirectoryUnavailable => {
            (SettingsFileSpec::new(APP_NAME, CONFIG_FILE), false)
        },
        CargoPortConfigurationPathResolution::InvalidEmptyOverride => {
            return Err("CARGO_PORT_CONFIG_DIR is set but empty".to_string());
        },
    };
    let mut loaded_settings =
        SettingsStore::load_for_startup(settings_spec, cargo_port_settings_registry())
            .map_err(|err| err.to_string())?;
    if should_seed_file {
        *loaded_settings.store.table_mut() =
            settings_table_from_config(&default_config()).map_err(|err| err.to_string())?;
        loaded_settings
            .toast_settings
            .write_to_table(loaded_settings.store.table_mut());
        loaded_settings
            .store
            .save()
            .map_err(|err| err.to_string())?;
    }
    let cargo_port_config = CargoPortConfig::from_table(loaded_settings.store.table())?;
    Ok(StartupSettings {
        cargo_port_config,
        store: loaded_settings.store,
        toast_settings: loaded_settings.toast_settings,
    })
}

pub(super) fn settings_table_from_config(
    cargo_port_config: &CargoPortConfig,
) -> Result<Table, SettingsError> {
    let mut table = Table::new();
    set_cache_root(&mut table, &cargo_port_config.cache.root)?;
    write_value(
        &mut table,
        "crates_io",
        "release_groups",
        crates_io_release_groups_value(&cargo_port_config.crates_io.release_groups),
    )?;
    set_invert_scroll(
        &mut table,
        bool::from(cargo_port_config.mouse.invert_scroll),
    )?;
    set_include_non_rust(
        &mut table,
        bool::from(cargo_port_config.tui.include_non_rust),
    )?;
    set_navigation_keys(
        &mut table,
        cargo_port_config.tui.navigation_keys == VimMode::Enabled,
    )?;
    set_edge_scroll(&mut table, bool::from(cargo_port_config.tui.edge_scroll))?;
    set_ci_run_count(&mut table, i64::from(cargo_port_config.tui.ci_run_count))?;
    set_editor(&mut table, &cargo_port_config.tui.editor)?;
    set_terminal_command(&mut table, &cargo_port_config.tui.terminal_command)?;
    set_main_branch(&mut table, &cargo_port_config.tui.main_branch)?;
    write_string_array(
        &mut table,
        "tui",
        "other_primary_branches",
        cargo_port_config.tui.other_primary_branches.clone(),
    )?;
    write_string_array(
        &mut table,
        "tui",
        "include_dirs",
        cargo_port_config.tui.include_dirs.clone(),
    )?;
    write_string_array(
        &mut table,
        "tui",
        "exclude_dirs",
        cargo_port_config.tui.exclude_dirs.clone(),
    )?;
    write_string_array(
        &mut table,
        "tui",
        "inline_dirs",
        cargo_port_config.tui.inline_dirs.clone(),
    )?;
    set_discovery_shimmer_secs(&mut table, cargo_port_config.tui.discovery_shimmer_secs)?;
    set_cpu_poll_ms(
        &mut table,
        i64::try_from(cargo_port_config.cpu.poll_ms).unwrap_or(i64::MAX),
    )?;
    set_cpu_low_utilization_max(
        &mut table,
        i64::from(cargo_port_config.cpu.low_utilization_max_percent),
    )?;
    set_cpu_medium_utilization_max(
        &mut table,
        i64::from(cargo_port_config.cpu.medium_utilization_max_percent),
    )?;
    set_lints_enabled(&mut table, bool::from(cargo_port_config.lint.enabled))?;
    set_lint_on_discovery(&mut table, bool::from(cargo_port_config.lint.on_discovery))?;
    write_string_array(
        &mut table,
        "lint",
        "include",
        cargo_port_config.lint.include.clone(),
    )?;
    write_value(
        &mut table,
        "lint",
        "commands",
        lint_commands_value(cargo_port_config.lint.commands.clone()),
    )?;
    set_lint_cache_size(&mut table, &cargo_port_config.lint.cache_size)?;
    set_lint_idle_before_lint_secs(
        &mut table,
        i64::try_from(cargo_port_config.lint.idle_before_lint_secs).unwrap_or(i64::MAX),
    )?;
    set_appearance_mode(&mut table, &cargo_port_config.appearance.mode)?;
    set_appearance_light_theme(&mut table, &cargo_port_config.appearance.light_theme)?;
    set_appearance_dark_theme(&mut table, &cargo_port_config.appearance.dark_theme)?;
    set_focused_pane_tint(
        &mut table,
        bool::from(cargo_port_config.appearance.focused_pane_tint),
    )?;
    set_transparent(
        &mut table,
        bool::from(cargo_port_config.appearance.transparent),
    )?;
    Ok(table)
}

fn settings_invalid(section: &str, key: &str, message: impl Into<String>) -> SettingsError {
    SettingsError::Invalid {
        section: section.to_string(),
        key:     key.to_string(),
        message: message.into(),
    }
}

fn default_config() -> CargoPortConfig { CargoPortConfig::default() }

fn string_array_value(values: Vec<String>) -> Value {
    Value::Array(values.into_iter().map(Value::String).collect())
}

fn crates_io_release_groups_value(release_groups: &[CratesIoReleaseGroupConfig]) -> Value {
    Value::Array(
        release_groups
            .iter()
            .map(|release_group| {
                let mut table = Table::new();
                table.insert(
                    "representative".to_string(),
                    Value::String(release_group.representative.clone()),
                );
                table.insert(
                    "label".to_string(),
                    Value::String(release_group.label.clone()),
                );
                table.insert(
                    "workspace_members".to_string(),
                    Value::Boolean(release_group.workspace_members.into()),
                );
                table.insert(
                    "members".to_string(),
                    string_array_value(release_group.members.clone()),
                );
                Value::Table(table)
            })
            .collect(),
    )
}

fn read_string_array(table: &Table, section: &str, key: &str, default: Vec<String>) -> Vec<String> {
    read_array(table, section, key).map_or(default, |values| {
        values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect::<Vec<_>>()
    })
}

fn write_string_array(
    table: &mut Table,
    section: &str,
    key: &str,
    values: Vec<String>,
) -> Result<(), SettingsError> {
    write_value(table, section, key, string_array_value(values))
}

fn get_invert_scroll(table: &Table) -> bool {
    read_bool(table, "mouse", "invert_scroll")
        .unwrap_or_else(|| bool::from(default_config().mouse.invert_scroll))
}

fn set_invert_scroll(table: &mut Table, value: bool) -> Result<(), SettingsError> {
    write_value(table, "mouse", "invert_scroll", value.into())
}

fn get_include_non_rust(table: &Table) -> bool {
    read_bool(table, "tui", "include_non_rust")
        .unwrap_or_else(|| bool::from(default_config().tui.include_non_rust))
}

fn set_include_non_rust(table: &mut Table, value: bool) -> Result<(), SettingsError> {
    write_value(table, "tui", "include_non_rust", value.into())
}

fn get_navigation_keys(table: &Table) -> bool {
    read_bool(table, "tui", "navigation_keys")
        .unwrap_or_else(|| default_config().tui.navigation_keys == VimMode::Enabled)
}

fn set_navigation_keys(table: &mut Table, value: bool) -> Result<(), SettingsError> {
    write_value(table, "tui", "navigation_keys", value.into())
}

fn get_edge_scroll(table: &Table) -> bool {
    read_bool(table, "tui", "edge_scroll")
        .unwrap_or_else(|| bool::from(default_config().tui.edge_scroll))
}

fn set_edge_scroll(table: &mut Table, value: bool) -> Result<(), SettingsError> {
    write_value(table, "tui", "edge_scroll", value.into())
}

fn get_ci_run_count(table: &Table) -> i64 {
    read_int(table, "tui", "ci_run_count")
        .unwrap_or_else(|| i64::from(default_config().tui.ci_run_count))
}

fn set_ci_run_count(table: &mut Table, value: i64) -> Result<(), SettingsError> {
    let count = u32::try_from(value)
        .map_err(|_| settings_invalid("tui", "ci_run_count", "expected positive integer"))?;
    write_value(table, "tui", "ci_run_count", i64::from(count.max(1)).into())
}

fn get_editor(table: &Table) -> String {
    read_string(table, "tui", "editor").map_or_else(|| default_config().tui.editor, str::to_string)
}

fn set_editor(table: &mut Table, value: &str) -> Result<(), SettingsError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(settings_invalid("tui", "editor", "must not be empty"));
    }
    write_value(table, "tui", "editor", value.into())
}

fn get_terminal_command(table: &Table) -> String {
    read_string(table, "tui", "terminal_command")
        .map_or_else(|| default_config().tui.terminal_command, str::to_string)
}

fn set_terminal_command(table: &mut Table, value: &str) -> Result<(), SettingsError> {
    write_value(table, "tui", "terminal_command", value.trim().into())
}

fn get_main_branch(table: &Table) -> String {
    read_string(table, "tui", "main_branch")
        .map_or_else(|| default_config().tui.main_branch, str::to_string)
}

fn set_main_branch(table: &mut Table, value: &str) -> Result<(), SettingsError> {
    let branch = branch_names::normalize_branch_name(value, "tui.main_branch")
        .map_err(|err| settings_invalid("tui", "main_branch", err))?;
    write_value(table, "tui", "main_branch", branch.into())
}

fn set_other_primary_branches(value: &str, table: &mut Table) -> Result<(), SettingsError> {
    let branches =
        branch_names::normalize_branch_list(&parse_dir_list(value), "tui.other_primary_branches")
            .map_err(|err| settings_invalid("tui", "other_primary_branches", err))?;
    write_string_array(table, "tui", "other_primary_branches", branches)
}

fn format_other_primary_branches_table(table: &Table) -> String {
    let values = read_string_array(
        table,
        "tui",
        "other_primary_branches",
        default_config().tui.other_primary_branches,
    );
    if values.is_empty() {
        "—".to_string()
    } else {
        values.join(", ")
    }
}

fn format_include_dirs(table: &Table) -> String {
    let default = default_config().tui.include_dirs;
    format_sorted_list(&read_string_array(table, "tui", "include_dirs", default))
}

fn set_include_dirs(value: &str, table: &mut Table) -> Result<(), SettingsError> {
    write_string_array(table, "tui", "include_dirs", normalize_sorted_list(value))
}

fn format_exclude_dirs(table: &Table) -> String {
    let default = default_config().tui.exclude_dirs;
    format_sorted_list(&read_string_array(table, "tui", "exclude_dirs", default))
}

fn set_exclude_dirs(value: &str, table: &mut Table) -> Result<(), SettingsError> {
    write_string_array(table, "tui", "exclude_dirs", normalize_sorted_list(value))
}

fn format_inline_dirs(table: &Table) -> String {
    let default = default_config().tui.inline_dirs;
    format_sorted_list(&read_string_array(table, "tui", "inline_dirs", default))
}

fn set_inline_dirs(value: &str, table: &mut Table) -> Result<(), SettingsError> {
    write_string_array(table, "tui", "inline_dirs", normalize_sorted_list(value))
}

fn get_cache_root(table: &Table) -> String {
    read_string(table, "cache", "root").map_or_else(|| default_config().cache.root, str::to_string)
}

fn set_cache_root(table: &mut Table, value: &str) -> Result<(), SettingsError> {
    write_value(table, "cache", "root", value.trim().into())
}

fn get_discovery_shimmer_secs(table: &Table) -> f64 {
    read_float(table, "tui", "discovery_shimmer_secs")
        .unwrap_or_else(|| default_config().tui.discovery_shimmer_secs)
}

fn set_discovery_shimmer_secs(table: &mut Table, value: f64) -> Result<(), SettingsError> {
    if !value.is_finite() || value < 0.0 {
        return Err(settings_invalid(
            "tui",
            "discovery_shimmer_secs",
            "expected non-negative finite seconds",
        ));
    }
    write_value(table, "tui", "discovery_shimmer_secs", value.into())
}

fn get_cpu_poll_ms(table: &Table) -> i64 {
    read_int(table, "cpu", "poll_ms")
        .unwrap_or_else(|| i64::try_from(default_config().cpu.poll_ms).unwrap_or(i64::MAX))
}

fn set_cpu_poll_ms(table: &mut Table, value: i64) -> Result<(), SettingsError> {
    let poll_ms = u64::try_from(value)
        .map_err(|_| settings_invalid("cpu", "poll_ms", "expected positive integer"))?;
    write_value(
        table,
        "cpu",
        "poll_ms",
        i64::try_from(poll_ms.max(MIN_CPU_POLL_MS))
            .unwrap_or(i64::MAX)
            .into(),
    )
}

fn get_cpu_low_utilization_max(table: &Table) -> i64 {
    read_int(table, "cpu", "low_utilization_max_percent")
        .unwrap_or_else(|| i64::from(default_config().cpu.low_utilization_max_percent))
}

fn set_cpu_low_utilization_max(table: &mut Table, value: i64) -> Result<(), SettingsError> {
    let percent = u8::try_from(value.clamp(0, 100)).unwrap_or(100);
    write_value(
        table,
        "cpu",
        "low_utilization_max_percent",
        i64::from(percent).into(),
    )
}

fn get_cpu_medium_utilization_max(table: &Table) -> i64 {
    read_int(table, "cpu", "medium_utilization_max_percent")
        .unwrap_or_else(|| i64::from(default_config().cpu.medium_utilization_max_percent))
}

fn set_cpu_medium_utilization_max(table: &mut Table, value: i64) -> Result<(), SettingsError> {
    let percent = u8::try_from(value.clamp(0, 100)).unwrap_or(100);
    write_value(
        table,
        "cpu",
        "medium_utilization_max_percent",
        i64::from(percent).into(),
    )
}

fn get_lints_enabled(table: &Table) -> bool {
    read_bool(table, "lint", "enabled").unwrap_or_else(|| bool::from(default_config().lint.enabled))
}

fn set_lints_enabled(table: &mut Table, value: bool) -> Result<(), SettingsError> {
    write_value(table, "lint", "enabled", value.into())
}

fn get_lint_on_discovery(table: &Table) -> bool {
    read_bool(table, "lint", "on_discovery")
        .unwrap_or_else(|| bool::from(default_config().lint.on_discovery))
}

fn set_lint_on_discovery(table: &mut Table, value: bool) -> Result<(), SettingsError> {
    write_value(table, "lint", "on_discovery", value.into())
}

fn format_lint_projects_table(table: &Table) -> String {
    let values = read_string_array(table, "lint", "include", default_config().lint.include);
    if values.is_empty() {
        "—".to_string()
    } else {
        format_sorted_list(&values)
    }
}

fn set_lint_projects(value: &str, table: &mut Table) -> Result<(), SettingsError> {
    write_string_array(table, "lint", "include", normalize_sorted_list(value))
}

fn read_lint_commands(table: &Table) -> Vec<LintCommandConfig> {
    read_array(table, "lint", "commands")
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_table)
        .map(|command| LintCommandConfig {
            name:    command
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            command: command
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        })
        .collect()
}

fn lint_commands_value(commands: Vec<LintCommandConfig>) -> Value {
    Value::Array(
        commands
            .into_iter()
            .map(|command| {
                let mut table = Table::new();
                table.insert("name".to_string(), command.name.into());
                table.insert("command".to_string(), command.command.into());
                Value::Table(table)
            })
            .collect(),
    )
}

fn format_lint_commands_table(table: &Table) -> String {
    let commands = read_lint_commands(table);
    let commands = if commands.is_empty() {
        default_config().lint.resolved_commands()
    } else {
        commands
    };
    format_lint_commands_from_commands(&commands)
}

fn set_lint_commands(value: &str, table: &mut Table) -> Result<(), SettingsError> {
    write_value(
        table,
        "lint",
        "commands",
        lint_commands_value(parse_lint_commands(value)),
    )
}

fn format_lint_cache_size_table(table: &Table) -> String {
    read_string(table, "lint", "cache_size")
        .map_or_else(|| default_config().lint.cache_size, str::to_string)
}

fn set_lint_cache_size(table: &mut Table, value: &str) -> Result<(), SettingsError> {
    let cache_size = parse_lint_cache_size(value).map_err(|_| {
        settings_invalid("lint", "cache_size", format!("Invalid cache size: {value}"))
    })?;
    write_value(table, "lint", "cache_size", cache_size.into())
}

fn get_lint_idle_before_lint_secs(table: &Table) -> i64 {
    read_int(table, "lint", "idle_before_lint_secs").unwrap_or_else(|| {
        i64::try_from(default_config().lint.idle_before_lint_secs).unwrap_or(i64::MAX)
    })
}

fn set_lint_idle_before_lint_secs(table: &mut Table, value: i64) -> Result<(), SettingsError> {
    if value < 0 {
        return Err(settings_invalid(
            "lint",
            "idle_before_lint_secs",
            "expected a whole number of seconds, 0 or more",
        ));
    }
    write_value(table, "lint", "idle_before_lint_secs", value.into())
}

fn get_appearance_mode(table: &Table) -> String {
    read_string(table, "appearance", "mode")
        .map_or_else(|| default_config().appearance.mode, str::to_string)
}

fn set_appearance_mode(table: &mut Table, value: &str) -> Result<(), SettingsError> {
    let trimmed = value.trim();
    tui_pane::AppearanceMode::parse(trimmed)
        .map_err(|err| settings_invalid("appearance", "mode", err))?;
    write_value(table, "appearance", "mode", trimmed.into())
}

fn get_appearance_light_theme(table: &Table) -> String {
    read_string(table, "appearance", "light_theme")
        .map_or_else(|| default_config().appearance.light_theme, str::to_string)
}

fn set_appearance_light_theme(table: &mut Table, value: &str) -> Result<(), SettingsError> {
    write_value(table, "appearance", "light_theme", value.trim().into())
}

fn get_appearance_dark_theme(table: &Table) -> String {
    read_string(table, "appearance", "dark_theme")
        .map_or_else(|| default_config().appearance.dark_theme, str::to_string)
}

fn set_appearance_dark_theme(table: &mut Table, value: &str) -> Result<(), SettingsError> {
    write_value(table, "appearance", "dark_theme", value.trim().into())
}

fn get_focused_pane_tint(table: &Table) -> bool {
    read_bool(table, "appearance", "focused_pane_tint")
        .unwrap_or_else(|| bool::from(default_config().appearance.focused_pane_tint))
}

fn set_focused_pane_tint(table: &mut Table, value: bool) -> Result<(), SettingsError> {
    write_value(table, "appearance", "focused_pane_tint", value.into())
}

fn get_transparent(table: &Table) -> bool {
    read_bool(table, "appearance", "transparent")
        .unwrap_or_else(|| bool::from(default_config().appearance.transparent))
}

fn set_transparent(table: &mut Table, value: bool) -> Result<(), SettingsError> {
    write_value(table, "appearance", "transparent", value.into())
}

fn settings_rows(app: &App, cargo_port_config: &CargoPortConfig) -> Vec<SettingsUiRow> {
    let mut rows = general_settings_rows(app, cargo_port_config);
    rows.extend(toast_settings_rows(app, cargo_port_config));
    rows.extend(cpu_settings_rows(cargo_port_config));
    rows.extend(lint_settings_rows(app, cargo_port_config));
    rows.extend(appearance_settings_rows(cargo_port_config));
    rows
}

fn registry_contains(name: &str) -> bool {
    let id = tui_pane::ThemeId::new(name);
    tui_pane::registry().find(&id).is_some()
}

/// Cycle `current` forward through the registry's variants for `appearance`.
/// If `current` isn't in the list, return the first variant. `step` is
/// `+1` (Right/Enter/Space) or `-1` (Left).
fn cycle_theme(current: &str, appearance: Appearance, step: i32) -> Option<String> {
    let registry = tui_pane::registry();
    let names: Vec<String> = registry
        .variants_by_appearance(appearance)
        .map(|v| v.id.as_str().to_string())
        .collect();
    if names.is_empty() {
        return None;
    }
    let next_index = names.iter().position(|n| n == current).map_or(0, |i| {
        let len = i32::try_from(names.len()).unwrap_or(i32::MAX);
        let raw = i32::try_from(i)
            .unwrap_or(0)
            .saturating_add(step)
            .rem_euclid(len);
        usize::try_from(raw).unwrap_or(0)
    });
    names.get(next_index).cloned()
}

fn cycle_appearance_mode(current: &str, step: i32) -> String {
    const MODES: [&str; 3] = ["auto", "light", "dark"];
    let position = MODES
        .iter()
        .position(|m| m.eq_ignore_ascii_case(current.trim()))
        .unwrap_or(0);
    let len = i32::try_from(MODES.len()).unwrap_or(i32::MAX);
    let raw = i32::try_from(position)
        .unwrap_or(0)
        .saturating_add(step)
        .rem_euclid(len);
    let idx = usize::try_from(raw).unwrap_or(0);
    MODES[idx.min(MODES.len() - 1)].to_string()
}

fn appearance_settings_rows(cargo_port_config: &CargoPortConfig) -> Vec<SettingsUiRow> {
    let registry = tui_pane::registry();
    let failed_count = registry.status().failed_files.len();
    let section_label = match failed_count {
        0 => "Appearance".to_string(),
        1 => "Appearance — 1 theme file failed to load (see logs)".to_string(),
        n => format!("Appearance — {n} theme files failed to load (see logs)"),
    };
    vec![
        (None, section_label, String::new()),
        (
            Some(SettingOption::AppearanceMode),
            "Mode".to_string(),
            cargo_port_config.appearance.mode.clone(),
        ),
        (
            Some(SettingOption::LightTheme),
            "Light theme".to_string(),
            cargo_port_config.appearance.light_theme.clone(),
        ),
        (
            Some(SettingOption::DarkTheme),
            "Dark theme".to_string(),
            cargo_port_config.appearance.dark_theme.clone(),
        ),
        (
            Some(SettingOption::FocusedPaneTint),
            "Focused pane tint".to_string(),
            on_off(bool::from(cargo_port_config.appearance.focused_pane_tint)),
        ),
        (
            Some(SettingOption::Transparent),
            "Transparent".to_string(),
            on_off(bool::from(cargo_port_config.appearance.transparent)),
        ),
    ]
}

fn general_settings_rows(app: &App, cargo_port_config: &CargoPortConfig) -> Vec<SettingsUiRow> {
    vec![
        (None, "General".to_string(), String::new()),
        (
            Some(SettingOption::InvertScroll),
            "Invert scroll".to_string(),
            on_off(bool::from(app.config.invert_scroll())),
        ),
        (
            Some(SettingOption::IncludeNonRust),
            "Non-Rust projects".to_string(),
            on_off(bool::from(app.config.include_non_rust())),
        ),
        (
            Some(SettingOption::NavigationKeys),
            "Vim nav keys".to_string(),
            on_off(app.config.navigation_keys() == VimMode::Enabled),
        ),
        (
            Some(SettingOption::EdgeScroll),
            "Edge scroll advances pane".to_string(),
            on_off(bool::from(app.config.edge_scroll())),
        ),
        (
            Some(SettingOption::CiRunCount),
            "CI runs to fetch".to_string(),
            cargo_port_config.tui.ci_run_count.to_string(),
        ),
        (
            Some(SettingOption::Editor),
            "Editor".to_string(),
            app.config.editor().to_string(),
        ),
        (
            Some(SettingOption::TerminalCommand),
            "Terminal".to_string(),
            format_terminal_command(cargo_port_config),
        ),
        (
            Some(SettingOption::MainBranch),
            "Main branch".to_string(),
            cargo_port_config.tui.main_branch.clone(),
        ),
        (
            Some(SettingOption::OtherPrimaryBranches),
            "Other primary branches".to_string(),
            format_other_primary_branches(cargo_port_config),
        ),
        (
            Some(SettingOption::IncludeDirs),
            "Include dirs".to_string(),
            format_sorted_list(&cargo_port_config.tui.include_dirs),
        ),
        (
            Some(SettingOption::ExcludeDirs),
            "Exclude dirs".to_string(),
            format_sorted_list(&cargo_port_config.tui.exclude_dirs),
        ),
        (
            Some(SettingOption::InlineDirs),
            "Inline dirs".to_string(),
            format_sorted_list(&cargo_port_config.tui.inline_dirs),
        ),
        (
            Some(SettingOption::CacheRoot),
            "Cache root".to_string(),
            format_cache_root(cargo_port_config),
        ),
    ]
}

fn toast_settings_rows(app: &App, cargo_port_config: &CargoPortConfig) -> Vec<SettingsUiRow> {
    vec![
        (None, "Toasts".to_string(), String::new()),
        (
            Some(SettingOption::StatusToastVisibleSecs),
            "Status toast visible secs".to_string(),
            format_status_toast_visible_secs(app),
        ),
        (
            Some(SettingOption::FinishedTaskVisibleSecs),
            "Finished task visible secs".to_string(),
            format_finished_task_visible_secs(app),
        ),
        (
            Some(SettingOption::DiscoveryShimmerSecs),
            "Discovery shimmer secs".to_string(),
            format_discovery_shimmer_secs(cargo_port_config),
        ),
    ]
}

fn cpu_settings_rows(cargo_port_config: &CargoPortConfig) -> Vec<SettingsUiRow> {
    vec![
        (None, "CPU".to_string(), String::new()),
        (
            Some(SettingOption::CpuPollMs),
            "Poll ms".to_string(),
            format_cpu_poll_ms(cargo_port_config),
        ),
        (
            Some(SettingOption::CpuLowUtilizationMaxPercent),
            "Low utilization max %".to_string(),
            format_cpu_low_utilization_max(cargo_port_config),
        ),
        (
            Some(SettingOption::CpuMediumUtilizationMaxPercent),
            "Medium utilization max %".to_string(),
            format_cpu_medium_utilization_max(cargo_port_config),
        ),
    ]
}

fn lint_settings_rows(app: &App, cargo_port_config: &CargoPortConfig) -> Vec<SettingsUiRow> {
    vec![
        (None, "Lints".to_string(), String::new()),
        (
            Some(SettingOption::LintsEnabled),
            "Enabled".to_string(),
            match app.config.lint_enabled() {
                crate::config::LintIndicator::Enabled => TOGGLE_ON.to_string(),
                crate::config::LintIndicator::Disabled => TOGGLE_OFF.to_string(),
            },
        ),
        (
            Some(SettingOption::LintOnDiscovery),
            "Lint on discovery".to_string(),
            on_off(bool::from(cargo_port_config.lint.on_discovery)),
        ),
        (
            Some(SettingOption::LintProjects),
            "Projects".to_string(),
            format_lint_projects(cargo_port_config),
        ),
        (
            Some(SettingOption::LintCommands),
            "Lint command(s)".to_string(),
            format_lint_commands(cargo_port_config),
        ),
        (
            Some(SettingOption::LintCacheSize),
            "Cache size".to_string(),
            format_lint_cache_size(cargo_port_config),
        ),
        (
            Some(SettingOption::LintIdleBeforeLintSecs),
            "Idle before lint".to_string(),
            format_lint_idle_before_lint_secs(cargo_port_config),
        ),
    ]
}

fn parse_lint_commands(value: &str) -> Vec<LintCommandConfig> {
    config::normalize_lint_commands(
        &parse_dir_list(value)
            .into_iter()
            .map(|command| LintCommandConfig {
                name: String::new(),
                command,
            })
            .collect::<Vec<_>>(),
    )
}

fn parse_lint_cache_size(value: &str) -> Result<String, String> {
    config::parse_cache_size(value).map(CacheRetentionPolicy::into_normalized)
}

fn toggle_vim_mode(app: &mut App) {
    if app.config.navigation_keys() == VimMode::Disabled {
        // `vim_mode_conflicts` checks the h/j/k/l bindings before Vim navigation starts.
        let conflicts = vim_mode_conflicts(app);
        if !conflicts.is_empty() {
            let msg = format!(
                "Cannot enable vim mode — these bindings use h/j/k/l:\n{}",
                conflicts.join(", ")
            );
            app.overlays.set_inline_error(msg);
            return;
        }
    }
    let next = app.config.navigation_keys() == VimMode::Disabled;
    let _ = save_app_setting_with_toast(app, |table| set_navigation_keys(table, next));
}

/// List each current Vim motion binding as `scope.action` for the settings warning.
fn vim_mode_conflicts(app: &App) -> Vec<String> {
    tui_pane::vim_motion_conflicts(KeymapPane::ordered_help_rows(app, &app.framework_keymap))
}

/// The Settings data prepared for this render pass.
#[derive(Clone, Copy)]
pub(super) enum SettingsRenderPreparation<'a> {
    NotPrepared,
    Prepared(&'a SettingsRenderInputs),
}

/// Precomputed render inputs for the Settings overlay. Built in
/// [`prepare_settings_render_inputs`] before `App::split_for_render`
/// runs; consumed by `SettingsPane`'s [`tui_pane::Renderable`] impl
/// via [`crate::tui::render_context::PaneRenderCtx`].
pub(super) struct SettingsRenderInputs {
    pub lines:        Vec<Line<'static>>,
    pub popup_height: u16,
}

/// Build the [`SettingsRenderInputs`] for the current frame. Takes
/// `&mut App` because [`tui_pane::SettingsPane::render_rows`]
/// records line-target metadata on the pane.
pub(super) fn prepare_settings_render_inputs(
    app: &mut App,
    frame_area: Rect,
) -> SettingsRenderInputs {
    let rows = settings_rows(app, app.config.current());
    let content_width = usize::from(SETTINGS_POPUP_WIDTH.min(frame_area.width).saturating_sub(3));
    let framework_rows = framework_settings_rows(app, &rows);
    let render_options = SettingsRenderOptions {
        focus: if app.framework.overlay() == Some(FrameworkOverlayId::Settings) {
            PaneFocusState::Active
        } else {
            PaneFocusState::Remembered
        },
        inline_error: app.overlays.inline_error().map(String::as_str),
        content_width,
        section_header_indent: SECTION_HEADER_INDENT,
        section_item_indent: SECTION_ITEM_INDENT,
        title_style: Style::default().fg(title_color()),
        label_style: Style::default().fg(label_color()),
        muted_style: Style::default().fg(label_color()),
        success_style: Style::default().fg(success_color()),
        error_style: Style::default().fg(error_color()),
        inline_error_style: Style::default().fg(inline_error_color()),
        active_style: theme_roles::selection_style(
            PaneSelectionState::Active,
            app.framework.color_mode,
        ),
        remembered_style: tui_pane::selection_style(
            PaneFocusState::Remembered,
            app.framework.color_mode,
        ),
        hovered_style: Style::default().bg(tui_pane::hover_focus_color()),
    };
    let rendered = app
        .framework
        .settings_pane
        .render_rows(&framework_rows, render_options);
    let popup_height = settings_popup_height(rendered.lines.len(), frame_area.height);
    SettingsRenderInputs {
        lines: rendered.lines,
        popup_height,
    }
}

impl Renderable<PaneRenderCtx<'_>> for SettingsPane {
    fn render(
        &mut self,
        frame: &mut Frame<'_>,
        _: Rect,
        pane_render_ctx: &PaneRenderCtx<'_>,
    ) -> Option<PaneFrameChrome> {
        render_settings_pane_body(frame, self, pane_render_ctx);
        // `SettingsPane` draws its own floating border in `render_settings_pane_body`, so `render`
        // returns no `PaneFrameChrome` for the grid.
        None
    }
}

/// Body of `SettingsPane`'s [`Renderable`] impl. Reads precomputed inputs
/// from `ctx` and viewport state from `pane`, and draws the popup.
fn render_settings_pane_body(frame: &mut Frame, pane: &mut SettingsPane, ctx: &PaneRenderCtx<'_>) {
    let SettingsRenderPreparation::Prepared(inputs) = ctx.settings_render_inputs else {
        return;
    };

    let popup = PopupFrame {
        color_mode:   ctx.color_mode,
        title:        Some(" Settings ".to_string()),
        border_color: title_color(),
        width:        SETTINGS_POPUP_WIDTH,
        height:       inputs.popup_height,
    }
    .render_with_areas(frame);
    let inner = popup.inner;

    pane.set_content_area(inner);
    let visible_height = usize::from(inner.height);
    let selected_line = match pane.line_for_selection(pane.viewport().pos()) {
        SettingsSelectionLine::Rendered(line) => line,
        SettingsSelectionLine::NotRendered => pane.viewport().pos(),
    };
    pane.update_scroll();

    pane.render_lines(frame, inputs.lines.clone());
    render_overflow_affordance(
        frame,
        popup.outer,
        ViewportOverflow::new(
            pane.viewport().content_height(),
            pane.viewport().scroll_offset(),
            visible_height,
            selected_line,
        ),
        Style::default().fg(label_color()),
    );
}

fn framework_settings_rows(app: &App, rows: &[SettingsUiRow]) -> Vec<FrameworkSettingsRow> {
    let selected = selected_setting(app);
    let mut selection_index = 0;
    let mut framework_rows = Vec::with_capacity(rows.len());
    for (setting, label, value) in rows {
        let Some(setting) = *setting else {
            framework_rows.push(FrameworkSettingsRow::section(label.clone()));
            continue;
        };
        let mut row = match setting.kind() {
            SettingKind::Toggle => {
                FrameworkSettingsRow::toggle(selection_index, label.clone(), value == TOGGLE_ON)
            },
            SettingKind::Stepper => {
                FrameworkSettingsRow::stepper(selection_index, label.clone(), value.clone())
            },
            SettingKind::Value => {
                FrameworkSettingsRow::value(selection_index, label.clone(), value.clone())
            },
        };
        if matches!(
            setting,
            SettingOption::LightTheme | SettingOption::DarkTheme
        ) && !registry_contains(value)
        {
            row = row.with_suffix("  Not found");
        }
        if setting == SettingOption::NavigationKeys
            && selected == Some(SettingOption::NavigationKeys)
            && !settings_is_editing(app)
        {
            row = row.with_suffix("  maps h/j/k/l to arrow navigation");
        }
        if setting == SettingOption::LintCacheSize {
            let used = render::format_bytes(app.lint.cache_usage.bytes);
            let limit = &app.config.current().lint.cache_size;
            row = FrameworkSettingsRow::stepper(
                selection_index,
                label.clone(),
                format!("{used} / {limit}"),
            );
        }
        framework_rows.push(row);
        selection_index += 1;
    }
    framework_rows
}

const fn settings_is_editing(app: &App) -> bool { app.framework.settings_pane.is_editing() }

pub(super) fn dispatch_settings_action(action: OverlayAction, app: &mut App) {
    let setting = selected_setting(app);
    match action {
        OverlayAction::StartEdit => {
            app.overlays.clear_inline_error();
            handle_settings_activate_key(app, setting);
        },
        OverlayAction::Cancel => close_settings_overlay(app),
    }
}

pub(super) fn handle_settings_navigation_key(app: &mut App, key: KeyCode) {
    match key {
        KeyCode::Up => navigate_settings(app, NavAction::Up),
        KeyCode::Down => navigate_settings(app, NavAction::Down),
        KeyCode::PageUp => navigate_settings(app, NavAction::PageUp),
        KeyCode::PageDown => navigate_settings(app, NavAction::PageDown),
        KeyCode::Home => navigate_settings(app, NavAction::Home),
        KeyCode::End => navigate_settings(app, NavAction::End),
        KeyCode::Left | KeyCode::Right => {
            app.overlays.clear_inline_error();
            let setting = selected_setting(app);
            handle_settings_adjust_key(app, key, setting);
        },
        KeyCode::Enter | KeyCode::Char(' ') => {
            app.overlays.clear_inline_error();
            let setting = selected_setting(app);
            handle_settings_activate_key(app, setting);
        },
        _ => {},
    }
}

pub(super) fn navigate_settings(app: &mut App, action: NavAction) {
    SettingsNavigation::<App>::dispatcher()(action, *app.framework.focused(), app);
}

impl SettingsHost for App {
    fn before_settings_navigation(&mut self) { self.overlays.clear_inline_error(); }

    fn settings_row_count(&self) -> usize {
        settings_rows(self, self.config.current())
            .iter()
            .filter(|(setting, _, _)| setting.is_some())
            .count()
    }

    fn step_setting(&mut self, step: SettingStep) {
        let setting = selected_setting(self);
        let key = match step {
            SettingStep::Prev => KeyCode::Left,
            SettingStep::Next => KeyCode::Right,
        };
        handle_settings_adjust_key(self, key, setting);
    }
}

fn close_settings_overlay(app: &mut App) {
    if app.config.current().tui.include_dirs.is_empty() {
        app.overlays
            .set_inline_error("Configure at least one include directory before continuing");
        return;
    }
    app.overlays.close_settings();
    app.framework.settings_pane.enter_browse();
    app.close_framework_overlay_if_open();
}

fn handle_settings_adjust_key(app: &mut App, key: KeyCode, setting: Option<SettingOption>) {
    let Some(setting) = setting else { return };
    match setting.kind() {
        SettingKind::Toggle => flip_toggle(app, setting),
        SettingKind::Stepper => {
            step_setting(app, setting, if key == KeyCode::Right { 1 } else { -1 });
        },
        SettingKind::Value => {},
    }
}

/// Flip a [`SettingKind::Toggle`] setting and save it. Every toggle
/// row reaches here, from left, right, Enter and Space alike.
fn flip_toggle(app: &mut App, setting: SettingOption) {
    match setting {
        SettingOption::InvertScroll => {
            let next = !bool::from(app.config.invert_scroll());
            let _ = save_app_setting_with_toast(app, |table| set_invert_scroll(table, next));
        },
        SettingOption::NavigationKeys => toggle_vim_mode(app),
        SettingOption::EdgeScroll => {
            let next = !bool::from(app.config.edge_scroll());
            let _ = save_app_setting_with_toast(app, |table| set_edge_scroll(table, next));
        },
        SettingOption::IncludeNonRust => {
            let next = !bool::from(app.config.include_non_rust());
            let _ = save_app_setting_with_toast(app, |table| set_include_non_rust(table, next));
        },
        SettingOption::LintsEnabled => toggle_lints(app),
        SettingOption::LintOnDiscovery => {
            let next = !bool::from(app.config.current().lint.on_discovery);
            let _ = save_app_setting_with_toast(app, |table| set_lint_on_discovery(table, next));
        },
        SettingOption::FocusedPaneTint => {
            let next = !bool::from(app.config.current().appearance.focused_pane_tint);
            let _ = save_app_setting_with_toast(app, |table| set_focused_pane_tint(table, next));
        },
        SettingOption::Transparent => {
            let next = !bool::from(app.config.current().appearance.transparent);
            let _ = save_app_setting_with_toast(app, |table| set_transparent(table, next));
        },
        SettingOption::CacheRoot
        | SettingOption::CiRunCount
        | SettingOption::Editor
        | SettingOption::TerminalCommand
        | SettingOption::MainBranch
        | SettingOption::OtherPrimaryBranches
        | SettingOption::IncludeDirs
        | SettingOption::ExcludeDirs
        | SettingOption::InlineDirs
        | SettingOption::StatusToastVisibleSecs
        | SettingOption::FinishedTaskVisibleSecs
        | SettingOption::DiscoveryShimmerSecs
        | SettingOption::CpuPollMs
        | SettingOption::CpuLowUtilizationMaxPercent
        | SettingOption::CpuMediumUtilizationMaxPercent
        | SettingOption::LintProjects
        | SettingOption::LintCommands
        | SettingOption::LintCacheSize
        | SettingOption::LintIdleBeforeLintSecs
        | SettingOption::AppearanceMode
        | SettingOption::LightTheme
        | SettingOption::DarkTheme => {},
    }
}

/// Step a [`SettingKind::Stepper`] setting `step` values along and
/// save it.
fn step_setting(app: &mut App, setting: SettingOption, step: i32) {
    match setting {
        SettingOption::CiRunCount => {
            let current = app.config.current().tui.ci_run_count;
            let next = if step > 0 {
                current.saturating_add(1)
            } else {
                current.saturating_sub(1).max(1)
            };
            let _ =
                save_app_setting_with_toast(app, |table| set_ci_run_count(table, i64::from(next)));
        },
        SettingOption::AppearanceMode => {
            let next = cycle_appearance_mode(&app.config.current().appearance.mode, step);
            let _ = save_app_setting_with_toast(app, |table| set_appearance_mode(table, &next));
        },
        SettingOption::LightTheme => cycle_appearance_theme_setting(app, Appearance::Light, step),
        SettingOption::DarkTheme => cycle_appearance_theme_setting(app, Appearance::Dark, step),
        SettingOption::CacheRoot
        | SettingOption::InvertScroll
        | SettingOption::IncludeNonRust
        | SettingOption::NavigationKeys
        | SettingOption::EdgeScroll
        | SettingOption::Editor
        | SettingOption::TerminalCommand
        | SettingOption::MainBranch
        | SettingOption::OtherPrimaryBranches
        | SettingOption::IncludeDirs
        | SettingOption::ExcludeDirs
        | SettingOption::InlineDirs
        | SettingOption::StatusToastVisibleSecs
        | SettingOption::FinishedTaskVisibleSecs
        | SettingOption::DiscoveryShimmerSecs
        | SettingOption::CpuPollMs
        | SettingOption::CpuLowUtilizationMaxPercent
        | SettingOption::CpuMediumUtilizationMaxPercent
        | SettingOption::LintsEnabled
        | SettingOption::LintOnDiscovery
        | SettingOption::LintProjects
        | SettingOption::LintCommands
        | SettingOption::LintCacheSize
        | SettingOption::LintIdleBeforeLintSecs
        | SettingOption::FocusedPaneTint
        | SettingOption::Transparent => {},
    }
}

fn cycle_appearance_theme_setting(app: &mut App, appearance: Appearance, step: i32) {
    let current = match appearance {
        Appearance::Light => app.config.current().appearance.light_theme.clone(),
        Appearance::Dark => app.config.current().appearance.dark_theme.clone(),
    };
    let Some(next) = cycle_theme(&current, appearance, step) else {
        return;
    };
    let _ = save_app_setting_with_toast(app, |table| match appearance {
        Appearance::Light => set_appearance_light_theme(table, &next),
        Appearance::Dark => set_appearance_dark_theme(table, &next),
    });
}

fn finish_settings_edit_with_error(app: &mut App, error: impl Into<String>) {
    app.framework.settings_pane.enter_browse();
    app.overlays.set_inline_error(error.into());
}

fn begin_settings_edit(app: &mut App, value: String) {
    app.framework.settings_pane.begin_editing(value);
}

fn handle_settings_activate_key(app: &mut App, setting: Option<SettingOption>) {
    let Some(setting) = setting else { return };
    if let Some(seed) = settings_edit_seed(app, setting) {
        begin_settings_edit(app, seed);
        return;
    }
    toggle_setting(app, setting);
}

/// Current value of a setting that activates into the inline text editor,
/// used to seed the edit buffer. Settings that toggle or cycle in place
/// return `None` and are handled by `toggle_setting`.
fn settings_edit_seed(app: &App, setting: SettingOption) -> Option<String> {
    let cargo_port_config = app.config.current();
    match setting {
        SettingOption::CiRunCount => Some(cargo_port_config.tui.ci_run_count.to_string()),
        SettingOption::CacheRoot => Some(cargo_port_config.cache.root.clone()),
        SettingOption::InlineDirs => Some(cargo_port_config.tui.inline_dirs.join(", ")),
        SettingOption::IncludeDirs => Some(cargo_port_config.tui.include_dirs.join(", ")),
        SettingOption::ExcludeDirs => Some(cargo_port_config.tui.exclude_dirs.join(", ")),
        SettingOption::LintProjects => Some(cargo_port_config.lint.include.join(", ")),
        SettingOption::LintCommands => Some(format_lint_commands(cargo_port_config)),
        SettingOption::LintCacheSize => Some(cargo_port_config.lint.cache_size.clone()),
        SettingOption::LintIdleBeforeLintSecs => {
            Some(cargo_port_config.lint.idle_before_lint_secs.to_string())
        },
        SettingOption::StatusToastVisibleSecs => Some(format_status_toast_visible_secs(app)),
        SettingOption::FinishedTaskVisibleSecs => Some(format_finished_task_visible_secs(app)),
        SettingOption::DiscoveryShimmerSecs => {
            Some(format_discovery_shimmer_secs(cargo_port_config))
        },
        SettingOption::CpuPollMs => Some(format_cpu_poll_ms(cargo_port_config)),
        SettingOption::CpuLowUtilizationMaxPercent => {
            Some(format_cpu_low_utilization_max(cargo_port_config))
        },
        SettingOption::CpuMediumUtilizationMaxPercent => {
            Some(format_cpu_medium_utilization_max(cargo_port_config))
        },
        SettingOption::Editor => Some(app.config.editor().to_string()),
        SettingOption::TerminalCommand => Some(cargo_port_config.tui.terminal_command.clone()),
        SettingOption::MainBranch => Some(cargo_port_config.tui.main_branch.clone()),
        SettingOption::OtherPrimaryBranches => {
            Some(cargo_port_config.tui.other_primary_branches.join(", "))
        },
        SettingOption::InvertScroll
        | SettingOption::NavigationKeys
        | SettingOption::EdgeScroll
        | SettingOption::IncludeNonRust
        | SettingOption::LintsEnabled
        | SettingOption::LintOnDiscovery
        | SettingOption::AppearanceMode
        | SettingOption::LightTheme
        | SettingOption::DarkTheme
        | SettingOption::FocusedPaneTint
        | SettingOption::Transparent => None,
    }
}

/// Apply a setting that changes in place on activation rather than opening
/// the inline editor: a toggle flips, a stepper steps forward. Settings
/// with an editor seed never reach here.
fn toggle_setting(app: &mut App, setting: SettingOption) {
    match setting.kind() {
        SettingKind::Toggle => flip_toggle(app, setting),
        SettingKind::Stepper => step_setting(app, setting, 1),
        SettingKind::Value => {},
    }
}

fn apply_settings_edit(app: &mut App) {
    let setting = selected_setting(app);
    let value = app.framework.settings_pane.edited_text().to_string();
    let result = setting.map_or(Ok(()), |setting| {
        apply_settings_edit_for(app, setting, &value)
    });
    if let Err(err) = result {
        finish_settings_edit_with_error(app, err);
        return;
    }
    app.framework.settings_pane.enter_browse();
}

fn apply_settings_edit_for(
    app: &mut App,
    setting: SettingOption,
    value: &str,
) -> Result<(), String> {
    if apply_general_settings_edit(app, setting, value)? {
        return Ok(());
    }
    if apply_lint_settings_edit(app, setting, value) {
        return Ok(());
    }
    Ok(())
}

fn apply_general_settings_edit(
    app: &mut App,
    setting: SettingOption,
    value: &str,
) -> Result<bool, String> {
    match setting {
        SettingOption::CiRunCount => {
            if !save_u32_setting(app, value, |table, count| {
                set_ci_run_count(table, i64::from(count))
            }) {
                return Ok(true);
            }
        },
        SettingOption::InlineDirs => save_sorted_list_setting(app, value, |table, dirs| {
            write_string_array(table, "tui", "inline_dirs", dirs)
        }),
        SettingOption::IncludeDirs => save_sorted_list_setting(app, value, |table, dirs| {
            write_string_array(table, "tui", "include_dirs", dirs)
        }),
        SettingOption::ExcludeDirs => save_sorted_list_setting(app, value, |table, dirs| {
            write_string_array(table, "tui", "exclude_dirs", dirs)
        }),
        SettingOption::Editor if !value.trim().is_empty() => {
            save_string_setting(app, value, |table, editor| set_editor(table, &editor));
        },
        SettingOption::CacheRoot => {
            save_string_setting(app, value, |table, root| set_cache_root(table, &root));
        },
        SettingOption::TerminalCommand => {
            save_string_setting(app, value, |table, command| {
                set_terminal_command(table, &command)
            });
        },
        SettingOption::Editor
        | SettingOption::InvertScroll
        | SettingOption::IncludeNonRust
        | SettingOption::NavigationKeys
        | SettingOption::EdgeScroll
        | SettingOption::LintsEnabled
        | SettingOption::LintOnDiscovery
        | SettingOption::LintProjects
        | SettingOption::LintCommands
        | SettingOption::LintCacheSize
        | SettingOption::LintIdleBeforeLintSecs
        | SettingOption::AppearanceMode
        | SettingOption::LightTheme
        | SettingOption::DarkTheme
        | SettingOption::FocusedPaneTint
        | SettingOption::Transparent => return Ok(false),
        SettingOption::StatusToastVisibleSecs => {
            if !save_toast_number_setting(
                app,
                value,
                "status_toast_visible",
                |settings, duration| {
                    settings.status_toast_visible = duration;
                },
            ) {
                return Ok(true);
            }
        },
        SettingOption::FinishedTaskVisibleSecs => {
            if !save_toast_number_setting(
                app,
                value,
                "finished_task_visible",
                |settings, duration| {
                    settings.finished_task_visible = duration;
                },
            ) {
                return Ok(true);
            }
        },
        SettingOption::MainBranch => {
            let branch = branch_names::normalize_branch_name(value, "Main branch")?;
            let _ = save_app_setting_with_toast(app, |table| {
                write_value(table, "tui", "main_branch", branch.into())
            });
        },
        SettingOption::OtherPrimaryBranches => {
            let branches = branch_names::normalize_branch_list(
                &parse_dir_list(value),
                "Other primary branches",
            )?;
            let _ = save_app_setting_with_toast(app, |table| {
                write_string_array(table, "tui", "other_primary_branches", branches)
            });
        },
        SettingOption::DiscoveryShimmerSecs => {
            if !save_number_setting(app, value, |table, secs| {
                set_discovery_shimmer_secs(table, secs)
            }) {
                return Ok(true);
            }
        },
        SettingOption::CpuPollMs
        | SettingOption::CpuLowUtilizationMaxPercent
        | SettingOption::CpuMediumUtilizationMaxPercent => {
            if !apply_cpu_settings_edit(app, setting, value) {
                return Ok(true);
            }
        },
    }
    Ok(true)
}

fn apply_cpu_settings_edit(app: &mut App, setting: SettingOption, value: &str) -> bool {
    match setting {
        SettingOption::CpuPollMs => save_u32_setting(app, value, |table, poll_ms| {
            set_cpu_poll_ms(table, i64::from(poll_ms))
        }),
        SettingOption::CpuLowUtilizationMaxPercent => {
            save_u32_setting(app, value, |table, percent| {
                set_cpu_low_utilization_max(table, i64::from(bounded_u8_from_u32(percent.min(100))))
            })
        },
        SettingOption::CpuMediumUtilizationMaxPercent => {
            save_u32_setting(app, value, |table, percent| {
                set_cpu_medium_utilization_max(
                    table,
                    i64::from(bounded_u8_from_u32(percent.min(100))),
                )
            })
        },
        _ => true,
    }
}

fn apply_lint_settings_edit(app: &mut App, setting: SettingOption, value: &str) -> bool {
    match setting {
        SettingOption::LintProjects => {
            save_sorted_list_setting(app, value, |table, dirs| {
                write_string_array(table, "lint", "include", dirs)
            });
            if app.overlays.inline_error().is_none() {
                app.show_timed_toast("Settings", "Lint projects updated");
            }
        },
        SettingOption::LintCommands => {
            if save_app_setting(app, |table| set_lint_commands(value, table)) {
                app.show_timed_toast("Settings", "Lint commands updated");
            }
        },
        SettingOption::LintCacheSize => {
            if save_app_setting(app, |table| set_lint_cache_size(table, value)) {
                app.show_timed_toast("Settings", "Lint cache size updated");
            }
        },
        SettingOption::LintIdleBeforeLintSecs => {
            let Ok(secs) = value.trim().parse::<u64>() else {
                finish_settings_edit_with_error(app, format!("Invalid number: {value}"));
                return true;
            };
            let secs = i64::try_from(secs).unwrap_or(i64::MAX);
            if save_app_setting(app, |table| set_lint_idle_before_lint_secs(table, secs)) {
                app.show_timed_toast("Settings", "Lint idle time updated");
            }
        },
        _ => return false,
    }
    true
}

pub(super) fn handle_settings_text_command(app: &mut App, command: SettingsCommand) {
    match command {
        SettingsCommand::None => {},
        SettingsCommand::Save => apply_settings_edit(app),
        SettingsCommand::Cancel => app.framework.settings_pane.enter_browse(),
    }
}

fn toggle_lints(app: &mut App) {
    let enabled = !bool::from(app.config.current().lint.enabled);
    if !save_app_setting(app, |table| set_lints_enabled(table, enabled)) {
        return;
    }
    app.show_timed_toast(
        "Settings",
        format!("Lints {}", if enabled { "enabled" } else { "disabled" }),
    );
}

pub(super) fn focus_terminal_command(app: &mut App) {
    if let Some(index) = selection_index_for_setting(app, SettingOption::TerminalCommand) {
        app.framework.settings_pane.select_row(index);
    }
}

#[cfg(test)]
#[path = "settings_scroll_tests.rs"]
mod settings_scroll_tests;

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use tui_pane::GlobalAction;

    use super::config::Transparency;
    use super::config::WorkspaceMemberInclusion;
    use super::*;
    use crate::tui::test_support;

    #[test]
    fn settings_navigation_clears_inline_errors_only_with_settings_open() {
        let mut app = test_support::make_app(&[]);
        app.overlays.set_inline_error("previous settings error");
        navigate_settings(&mut app, NavAction::Down);
        assert!(app.overlays.inline_error().is_some());
        assert_eq!(app.framework.settings_pane.viewport().pos(), 0);

        let keymap = app.framework_keymap.clone();
        keymap.dispatch_framework_global(GlobalAction::OpenSettings, &mut app);
        for key in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Home,
            KeyCode::End,
        ] {
            app.overlays.set_inline_error("previous settings error");
            handle_settings_navigation_key(&mut app, key);
            assert!(app.overlays.inline_error().is_none(), "{key:?}");
        }
    }

    #[test]
    fn setting_selection_ignores_section_headers() {
        let rows: Vec<SettingsUiRow> = vec![
            (None, "General".to_string(), String::new()),
            (
                Some(SettingOption::InvertScroll),
                "Invert scroll".to_string(),
                on_off(true),
            ),
            (None, "Toasts".to_string(), String::new()),
            (
                Some(SettingOption::StatusToastVisibleSecs),
                "Status flash secs".to_string(),
                "5".to_string(),
            ),
        ];

        assert_eq!(
            setting_at_selection(&rows, 0),
            Some(SettingOption::InvertScroll)
        );
        assert_eq!(
            setting_at_selection(&rows, 1),
            Some(SettingOption::StatusToastVisibleSecs)
        );
        assert_eq!(setting_at_selection(&rows, 2), None);
    }

    /// Every row showing ON or OFF is a toggle, so it draws `< ON >`
    /// and flips on every key like the rest, the appearance rows among
    /// them.
    #[test]
    fn every_on_off_row_is_a_toggle() {
        let app = test_support::make_app(&[]);
        let rows = settings_rows(&app, app.config.current());
        let on_off_rows: Vec<SettingOption> = rows
            .iter()
            .filter(|(_, _, value)| value == TOGGLE_ON || value == TOGGLE_OFF)
            .filter_map(|(setting, _, _)| *setting)
            .collect();

        assert!(on_off_rows.contains(&SettingOption::FocusedPaneTint));
        assert!(on_off_rows.contains(&SettingOption::Transparent));
        for setting in on_off_rows {
            assert_eq!(setting.kind(), SettingKind::Toggle, "{setting:?}");
        }
    }

    #[test]
    fn settings_popup_height_is_capped_to_terminal() {
        assert_eq!(settings_popup_height(10, 80), 13);
        assert_eq!(settings_popup_height(100, 20), 18);
    }

    #[test]
    fn format_discovery_shimmer_secs_renders_whole_numbers_cleanly() {
        let mut cargo_port_config = config::CargoPortConfig::default();
        cargo_port_config.tui.discovery_shimmer_secs = 4.0;
        assert_eq!(format_discovery_shimmer_secs(&cargo_port_config), "4");
    }

    #[test]
    fn format_terminal_command_marks_blank_value_as_unconfigured() {
        let cargo_port_config = config::CargoPortConfig::default();

        assert!(format_terminal_command(&cargo_port_config).contains("Not configured"));
    }

    #[test]
    fn format_terminal_command_preserves_configured_value() {
        let mut cargo_port_config = config::CargoPortConfig::default();
        cargo_port_config.tui.terminal_command = "open -a Terminal .".to_string();

        assert_eq!(
            format_terminal_command(&cargo_port_config),
            "open -a Terminal ."
        );
    }

    #[test]
    fn format_cache_root_shows_resolved_default_for_blank_value() {
        let cargo_port_config = config::CargoPortConfig::default();

        assert_eq!(
            format_cache_root(&cargo_port_config),
            format!("{} (default)", cache_paths::default_app_cache_root())
        );
    }

    #[test]
    fn format_cache_root_preserves_configured_value() {
        let mut cargo_port_config = config::CargoPortConfig::default();
        cargo_port_config.cache.root = "/tmp/cargo-port-cache".to_string();

        assert_eq!(
            format_cache_root(&cargo_port_config),
            "/tmp/cargo-port-cache"
        );
    }

    #[test]
    fn parse_lint_commands_splits_on_commas() {
        let commands = parse_lint_commands("cargo fmt --check, cargo clippy --workspace");
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].name, "fmt");
        assert_eq!(commands[1].name, "clippy");
    }

    #[test]
    fn parse_lint_commands_accepts_arbitrary_shell_commands() {
        let commands = parse_lint_commands("something --else");
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "something");
        assert_eq!(commands[0].command, "something --else");
    }

    #[test]
    fn parse_lint_cache_size_normalizes_units() {
        assert_eq!(
            parse_lint_cache_size("1.5 gib").expect("cache size"),
            "1.5 GiB"
        );
    }

    #[test]
    fn settings_store_saves_table_settings_and_framework_toasts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let settings_spec = SettingsFileSpec::new(APP_NAME, CONFIG_FILE).with_path(&path);
        let mut loaded =
            SettingsStore::load_for_startup(settings_spec, cargo_port_settings_registry())
                .expect("load settings");
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.tui.ci_run_count = 9;
        cargo_port_config
            .crates_io
            .release_groups
            .push(CratesIoReleaseGroupConfig {
                representative:    "bevy".to_string(),
                label:             "Bevy".to_string(),
                workspace_members: WorkspaceMemberInclusion::Include,
                members:           Vec::new(),
            });
        let mut toast_settings = ToastSettings::default();
        toast_settings.status_toast_visible =
            ToastDuration::try_from_secs("status_toast_visible", 3.0).expect("toast duration");

        *loaded.store.table_mut() =
            settings_table_from_config(&cargo_port_config).expect("settings table");
        toast_settings.write_to_table(loaded.store.table_mut());
        loaded.store.save().expect("save settings");

        let saved = std::fs::read_to_string(path).expect("read saved config");
        assert!(saved.contains("ci_run_count = 9"));
        assert!(saved.contains("[[crates_io.release_groups]]"));
        assert!(saved.contains("representative = \"bevy\""));
        assert!(saved.contains("workspace_members = true"));
        assert!(saved.contains("[toasts]"));
        assert!(saved.contains("status_toast_visible = 3.0"));
    }

    #[test]
    fn transparent_round_trips_through_the_settings_table() {
        let mut cargo_port_config = CargoPortConfig::default();
        let table = settings_table_from_config(&cargo_port_config).expect("settings table");
        assert!(get_transparent(&table));

        cargo_port_config.appearance.transparent = Transparency::Opaque;
        let table = settings_table_from_config(&cargo_port_config).expect("settings table");
        assert!(!get_transparent(&table));
    }

    #[test]
    fn parse_dir_list_sorts_alphabetically() {
        assert_eq!(
            normalize_sorted_list("zeta, alpha, beta"),
            vec!["alpha", "beta", "zeta"]
        );
    }

    #[test]
    fn other_primary_branches_preserve_input_order() {
        assert_eq!(
            parse_dir_list("release, main, primary"),
            vec![
                "release".to_string(),
                "main".to_string(),
                "primary".to_string()
            ]
        );
    }
}
