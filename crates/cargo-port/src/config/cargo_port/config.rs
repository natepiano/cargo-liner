use confique::Config as _;
use confique::Layer as _;
use serde::Serialize;
use toml::Table;
use toml::Value;
use tui_pane::EdgeScroll;
use tui_pane::VimMode;

use super::AppearanceConfig;
use super::MouseConfig;
use super::cache::CacheConfig;
use super::debug::DebugConfig;
use crate::config::CpuConfig;
use crate::config::HttpConfig;
use crate::config::NonRustInclusion;
use crate::config::ScanConfig;
use crate::config::WatcherConfig;
use crate::config::branch_names;
use crate::config::crates_io;
use crate::config::crates_io::CratesIoConfig;
use crate::config::lint::LintConfig;
use crate::config::lint_command;
use crate::constants::DEFAULT_CI_RUN_COUNT;
use crate::constants::DEFAULT_DISCOVERY_SHIMMER_SECS;
use crate::constants::DEFAULT_EDITOR;
use crate::constants::DEFAULT_INLINE_DIR;
use crate::constants::DEFAULT_MAIN_BRANCH;
use crate::constants::DEFAULT_REMOTE_HOST_URL;

/// TUI display and behaviour settings.
#[derive(Clone, Debug, PartialEq, confique::Config, Serialize)]
pub struct TuiConfig {
    /// Directory names whose members are shown inline (pulled up to the
    /// workspace level). For example, `["crates"]` means projects under
    /// `workspace/crates/` appear directly under the workspace rather than
    /// in a "crates" folder.
    #[config(default = ["crates"])]
    pub inline_dirs: Vec<String>,

    /// Number of recent CI runs to fetch per project.
    #[config(default = 5)]
    pub ci_run_count: u32,

    /// Whether `hjkl` mirrors arrow navigation in non-text panes.
    #[config(default = false)]
    pub navigation_keys: VimMode,

    /// Whether scrolling past the top or bottom of a list moves focus to the
    /// adjacent pane in tab order instead of stopping at the edge.
    #[config(default = false)]
    pub edge_scroll: EdgeScroll,

    /// Directories to scan for projects (relative to the scan root, or
    /// absolute paths). When empty, the entire scan root is walked.
    #[config(default = [])]
    pub include_dirs: Vec<String>,

    /// Directory-name glob patterns to skip while scanning. A matching
    /// directory is not descended into and never becomes a project row.
    /// Patterns match the directory name alone, not the full path; `*` matches
    /// any run of characters and `?` matches exactly one. Example:
    /// `[".tmp*"]` hides the temporary directories test runs leave behind.
    #[config(default = [])]
    pub exclude_dirs: Vec<String>,

    /// Whether to include non-Rust projects (git repos without Cargo.toml).
    #[config(default = false)]
    pub include_non_rust: NonRustInclusion,

    /// Editor application name, opened via `open -a <editor> <path>`.
    #[config(default = "zed")]
    pub editor: String,

    /// OS/terminal-specific shell command used by the global terminal shortcut.
    /// Leave blank to disable terminal opening. The command runs with the
    /// selected project-list path as cwd; use `{path}` if your terminal needs
    /// that path explicitly. Do not add shell quotes around `{path}`.
    /// Examples:
    /// - `open -a Terminal .`
    /// - `osascript -e "tell application \"iTerm2\" to create window with default profile command
    ///   \"cd {path} && exec zsh\""`
    #[config(default = "")]
    pub terminal_command: String,

    /// Preferred local branch used for Git-panel `M` comparisons.
    /// Example: `main`
    #[config(default = "main")]
    pub main_branch: String,

    /// Optional fallback local branch names checked after `main_branch`.
    /// Example: `["primary"]`
    #[config(default = [])]
    pub other_primary_branches: Vec<String>,

    /// Default remote host URL prefix. Remote URLs beginning with this prefix
    /// are shortened in the Git panel's Remotes table to `owner/repo` form;
    /// remotes on other hosts are shown with the full URL.
    #[config(default = "https://github.com/")]
    pub default_remote_host_url: String,

    /// How long (in seconds) newly discovered project names shimmer in the
    /// project list. `0.0` disables the effect.
    #[config(default = 10.0)]
    pub discovery_shimmer_secs: f64,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            inline_dirs:             vec![DEFAULT_INLINE_DIR.to_string()],
            ci_run_count:            DEFAULT_CI_RUN_COUNT,
            navigation_keys:         VimMode::Disabled,
            edge_scroll:             EdgeScroll::Stops,
            include_dirs:            Vec::new(),
            exclude_dirs:            Vec::new(),
            include_non_rust:        NonRustInclusion::Exclude,
            editor:                  DEFAULT_EDITOR.to_string(),
            terminal_command:        String::new(),
            main_branch:             DEFAULT_MAIN_BRANCH.to_string(),
            other_primary_branches:  Vec::new(),
            default_remote_host_url: DEFAULT_REMOTE_HOST_URL.to_string(),
            discovery_shimmer_secs:  DEFAULT_DISCOVERY_SHIMMER_SECS,
        }
    }
}

/// Top-level application configuration.
#[derive(Clone, Debug, Default, PartialEq, confique::Config, Serialize)]
pub struct CargoPortConfig {
    #[config(nested)]
    pub(crate) scan:    ScanConfig,
    #[config(nested)]
    pub(crate) watcher: WatcherConfig,
    #[config(nested)]
    pub(crate) http:    HttpConfig,
    #[config(nested)]
    pub cache:          CacheConfig,
    #[config(nested)]
    pub crates_io:      CratesIoConfig,
    #[config(nested)]
    pub cpu:            CpuConfig,
    #[config(nested)]
    pub mouse:          MouseConfig,
    #[config(nested)]
    pub tui:            TuiConfig,
    #[config(nested)]
    pub lint:           LintConfig,
    #[config(nested)]
    pub debug:          DebugConfig,
    #[config(nested)]
    pub appearance:     AppearanceConfig,
}

impl CargoPortConfig {
    pub(crate) fn from_table(table: &Table) -> Result<Self, String> {
        let value = Value::Table(table.clone());
        let layer: <Self as confique::Config>::Layer = value
            .try_into()
            .map_err(|err| format!("config from table: {err}"))?;
        Self::from_layer(layer.with_fallback(<Self as confique::Config>::Layer::default_values()))
            .map_err(|err| format!("config from table: {err}"))
            .and_then(Self::normalize_config)
    }

    pub(super) fn normalize_config(mut self) -> Result<Self, String> {
        self.scan.validate_storage_thresholds()?;
        crates_io::normalize_crates_io_release_groups(&mut self.crates_io.release_groups)?;
        self.lint.commands = lint_command::normalize_lint_commands(&self.lint.commands);
        self.lint.cache_size = self.lint.normalized_cache_size()?;
        self.cpu.normalize();
        self.tui.main_branch =
            branch_names::normalize_branch_name(&self.tui.main_branch, "tui.main_branch")?;
        self.tui.other_primary_branches = branch_names::normalize_branch_list(
            &self.tui.other_primary_branches,
            "tui.other_primary_branches",
        )?;
        let discovery_shimmer_secs = self.tui.discovery_shimmer_secs;
        if !discovery_shimmer_secs.is_finite() || discovery_shimmer_secs < 0.0 {
            self.tui.discovery_shimmer_secs = 0.0;
        }
        Ok(self)
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::time::Duration;

    use tui_pane::EdgeScroll;
    use tui_pane::VimMode;

    use super::*;
    use crate::config::LintCommandConfig;
    use crate::config::LintIndicator;
    use crate::config::NonRustInclusion;
    use crate::config::ScrollDirection;
    use crate::config::lint::lint_defaults_from_golden_file;
    use crate::constants::CONFIG_FILE;
    use crate::constants::DEFAULT_CI_RUN_COUNT;
    use crate::constants::DEFAULT_CPU_POLL_MS;
    use crate::constants::DEFAULT_DISCOVERY_SHIMMER_SECS;
    use crate::constants::DEFAULT_EDITOR;
    use crate::constants::DEFAULT_INLINE_DIR;
    use crate::constants::DEFAULT_LOW_CPU_UTILIZATION_MAX_PERCENT;
    use crate::constants::DEFAULT_MAIN_BRANCH;
    use crate::constants::DEFAULT_MEDIUM_CPU_UTILIZATION_MAX_PERCENT;
    use crate::test_support;

    fn assert_default_config_subset(
        cargo_port_config: &CargoPortConfig,
        expected_ci_run_count: u32,
    ) {
        assert_eq!(cargo_port_config.cache.root, "");
        assert_eq!(cargo_port_config.cpu.poll_ms, DEFAULT_CPU_POLL_MS);
        assert_eq!(
            cargo_port_config.cpu.low_utilization_max_percent,
            DEFAULT_LOW_CPU_UTILIZATION_MAX_PERCENT
        );
        assert_eq!(
            cargo_port_config.cpu.medium_utilization_max_percent,
            DEFAULT_MEDIUM_CPU_UTILIZATION_MAX_PERCENT
        );
        assert_eq!(
            cargo_port_config.tui.inline_dirs,
            vec![DEFAULT_INLINE_DIR.to_string()]
        );
        assert_eq!(cargo_port_config.tui.ci_run_count, expected_ci_run_count);
        assert_eq!(cargo_port_config.tui.include_dirs, [] as [String; 0]);
        assert_eq!(
            cargo_port_config.tui.include_non_rust,
            NonRustInclusion::Exclude
        );
        assert_eq!(cargo_port_config.tui.editor, DEFAULT_EDITOR);
        assert_eq!(cargo_port_config.tui.terminal_command, "");
        assert_eq!(cargo_port_config.tui.main_branch, DEFAULT_MAIN_BRANCH);
        assert_eq!(
            cargo_port_config.tui.other_primary_branches,
            [] as [String; 0]
        );
        assert!(
            (cargo_port_config.tui.discovery_shimmer_secs - DEFAULT_DISCOVERY_SHIMMER_SECS).abs()
                < f64::EPSILON
        );
        assert_eq!(cargo_port_config.tui.navigation_keys, VimMode::Disabled);
        assert_eq!(cargo_port_config.tui.edge_scroll, EdgeScroll::Stops);
        assert_eq!(
            cargo_port_config.mouse.invert_scroll,
            ScrollDirection::Inverted
        );
        assert_eq!(cargo_port_config.lint.enabled, LintIndicator::Disabled);
        assert_eq!(cargo_port_config.lint.include, [] as [String; 0]);
        assert_eq!(cargo_port_config.lint.exclude, [] as [String; 0]);
        assert_eq!(
            cargo_port_config.lint.commands,
            [] as [LintCommandConfig; 0]
        );
        assert_eq!(
            cargo_port_config.lint.cache_size,
            lint_defaults_from_golden_file().cache_size
        );
        assert_eq!(
            cargo_port_config.lint.idle_before_lint_secs,
            lint_defaults_from_golden_file().idle_before_lint_secs
        );
    }

    /// `Config::default()` returns correct values for every field.
    #[test]
    fn defaults_are_correct() {
        let cargo_port_config = CargoPortConfig::default();
        assert_default_config_subset(&cargo_port_config, DEFAULT_CI_RUN_COUNT);
    }

    /// Generated template parses back into a valid `CargoPortConfig` via confique.
    #[test]
    fn template_round_trips() {
        let template =
            confique::toml::template::<CargoPortConfig>(confique::toml::FormatOptions::default());

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, &template).expect("write template");

        // `template` comments out every setting, so
        // `CargoPortConfig::builder().file(&path).load()` must succeed using defaults for all
        // fields.
        let cargo_port_config = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("template should parse");
        assert_default_config_subset(&cargo_port_config, DEFAULT_CI_RUN_COUNT);
    }

    /// A partial config file gets defaults for missing fields.
    #[test]
    fn partial_config_fills_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[tui]\nci_run_count = 10\n").expect("write");

        let cargo_port_config = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("partial config should load");
        assert_default_config_subset(&cargo_port_config, 10);
    }

    #[test]
    fn table_config_fills_defaults() {
        let table = toml::from_str::<toml::Table>("[tui]\nci_run_count = 10\n").expect("table");

        let cargo_port_config = CargoPortConfig::from_table(&table).expect("config from table");

        assert_default_config_subset(&cargo_port_config, 10);
    }

    #[test]
    fn table_config_rejects_invalid_normalized_values() {
        let table = toml::from_str::<toml::Table>("[tui]\nmain_branch = \"\"\n").expect("table");

        let err = CargoPortConfig::from_table(&table).expect_err("invalid branch");

        assert!(err.contains("tui.main_branch must not be empty"));
    }

    #[test]
    fn normalize_config_trims_main_and_other_primary_branches() {
        let table = toml::from_str(
            "[tui]\nmain_branch = \"  primary  \"\n\
             other_primary_branches = [\"  main  \", \" \", \"release\"]",
        )
        .expect("table");
        let normalized = CargoPortConfig::from_table(&table).expect("normalize config");

        assert_eq!(normalized.tui.main_branch, "primary");
        assert_eq!(
            normalized.tui.other_primary_branches,
            vec!["main".to_string(), "release".to_string()]
        );
    }

    #[test]
    fn legacy_toast_tui_keys_do_not_break_config_load() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let path = temp_dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[tui]\nstatus_flash_secs = 5.0\ntask_linger_secs = 1.0\n",
        )
        .expect("write legacy config");

        let cargo_port_config = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("legacy toast keys should be ignored by app config");

        assert_eq!(cargo_port_config.tui.ci_run_count, DEFAULT_CI_RUN_COUNT);
    }

    #[test]
    fn normalize_config_clamps_invalid_tui_seconds_to_zero() {
        let table = toml::from_str("[tui]\ndiscovery_shimmer_secs = inf").expect("table");
        let normalized = CargoPortConfig::from_table(&table).expect("normalize config");

        assert!(normalized.tui.discovery_shimmer_secs.abs() < f64::EPSILON);
    }

    #[test]
    fn bool_enums_from_toml() {
        let table = toml::from_str(
            "[tui]\ninclude_non_rust = true\nnavigation_keys = true\nedge_scroll = true",
        )
        .expect("table");
        let cargo_port_config =
            CargoPortConfig::from_table(&table).expect("bool enums should parse");
        assert_eq!(
            cargo_port_config.tui.include_non_rust,
            NonRustInclusion::Include
        );
        assert_eq!(cargo_port_config.tui.navigation_keys, VimMode::Enabled);
        assert_eq!(cargo_port_config.tui.edge_scroll, EdgeScroll::AdvancesPane);
    }

    /// An empty config file gets all defaults.
    #[test]
    fn empty_config_gets_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "").expect("write");

        let cargo_port_config = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("empty config should load");
        assert_default_config_subset(&cargo_port_config, DEFAULT_CI_RUN_COUNT);
    }

    /// Saving and reloading preserves all values.
    #[test]
    fn save_and_reload_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = "/tmp/cargo-port-cache".to_string();
        cargo_port_config.tui.ci_run_count = 42;
        cargo_port_config.tui.editor = "vim".to_string();
        cargo_port_config.tui.terminal_command = "open -a Terminal .".to_string();
        cargo_port_config.tui.main_branch = "primary".to_string();
        cargo_port_config.tui.other_primary_branches =
            vec!["main".to_string(), "release".to_string()];
        cargo_port_config.tui.navigation_keys = VimMode::Enabled;
        cargo_port_config.tui.discovery_shimmer_secs = 4.5;
        cargo_port_config.cpu.poll_ms = 1500;
        cargo_port_config.cpu.low_utilization_max_percent = 55;
        cargo_port_config.cpu.medium_utilization_max_percent = 90;
        cargo_port_config.mouse.invert_scroll = ScrollDirection::Normal;

        let contents = toml::to_string_pretty(&cargo_port_config).expect("serialize");
        std::fs::write(&path, &contents).expect("write");

        let reloaded = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("reloaded config");
        assert_eq!(reloaded.cache.root, "/tmp/cargo-port-cache");
        assert_eq!(reloaded.tui.ci_run_count, 42);
        assert_eq!(reloaded.tui.editor, "vim");
        assert_eq!(reloaded.cpu.poll_ms, 1500);
        assert_eq!(reloaded.cpu.low_utilization_max_percent, 55);
        assert_eq!(reloaded.cpu.medium_utilization_max_percent, 90);
        assert_eq!(reloaded.tui.terminal_command, "open -a Terminal .");
        assert_eq!(reloaded.tui.main_branch, "primary");
        assert_eq!(
            reloaded.tui.other_primary_branches,
            vec!["main".to_string(), "release".to_string()]
        );
        assert_eq!(reloaded.tui.navigation_keys, VimMode::Enabled);
        assert!((reloaded.tui.discovery_shimmer_secs - 4.5).abs() < f64::EPSILON);
        assert_eq!(reloaded.mouse.invert_scroll, ScrollDirection::Normal);
        assert_eq!(reloaded.tui.include_dirs, [] as [String; 0]);
        assert_eq!(reloaded.tui.include_non_rust, NonRustInclusion::Exclude);
        assert_eq!(reloaded.lint.commands, [] as [LintCommandConfig; 0]);
        assert_eq!(reloaded.lint.include, [] as [String; 0]);
        assert_eq!(reloaded.lint.exclude, [] as [String; 0]);
        assert_eq!(reloaded.lint.enabled, LintIndicator::Disabled);
        assert_eq!(
            reloaded.lint.cache_size,
            lint_defaults_from_golden_file().cache_size
        );
    }

    #[test]
    fn operational_config_file_overrides_every_tunable() {
        let defaults = CargoPortConfig::default();
        let mut table: Table =
            toml::from_str(&toml::to_string(&defaults).expect("serialize defaults"))
                .expect("default table");
        let timing_keys = [
            ("scan", "disk_concurrency"),
            ("scan", "metadata_concurrency"),
            ("scan", "metadata_timeout_secs"),
            ("watcher", "debounce_ms"),
            ("watcher", "max_wait_ms"),
            ("watcher", "new_project_debounce_ms"),
            ("watcher", "poll_interval_ms"),
            ("watcher", "disk_concurrency"),
            ("watcher", "git_concurrency"),
            ("http", "timeout_secs"),
            ("http", "retry_secs"),
            ("http", "unavailable_grace_secs"),
            ("lint", "stale_timeout_mins"),
        ];
        for (section, key) in timing_keys {
            let value = table[section][key]
                .as_integer()
                .expect("positive integer default");
            table[section][key] = Value::Integer(value + 1);
        }
        let ample = defaults.scan.storage_ample_free.bytes() * 2;
        let low = defaults.scan.storage_low_free.bytes() / 2;
        table["scan"]["storage_ample_free"] = Value::String(format!("{ample} B"));
        table["scan"]["storage_low_free"] = Value::String(format!("{low} B"));
        let dir = tempfile::tempdir().expect("config directory");
        let path = dir.path().join(CONFIG_FILE);
        std::fs::write(&path, toml::to_string(&table).expect("override TOML"))
            .expect("write config");
        let loaded = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("load overrides")
            .normalize_config()
            .expect("normalize overrides");
        let seconds = |section: &str, key: &str| {
            Duration::from_secs(
                u64::try_from(table[section][key].as_integer().expect("seconds"))
                    .expect("positive seconds"),
            )
        };
        let millis = |key: &str| {
            Duration::from_millis(
                u64::try_from(table["watcher"][key].as_integer().expect("milliseconds"))
                    .expect("positive milliseconds"),
            )
        };
        let workers = |section: &str, key: &str| {
            usize::try_from(table[section][key].as_integer().expect("workers"))
                .expect("positive workers")
        };
        assert_eq!(
            loaded.scan.disk_concurrency.get(),
            workers("scan", "disk_concurrency")
        );
        assert_eq!(
            loaded.scan.metadata_concurrency.get(),
            workers("scan", "metadata_concurrency")
        );
        assert_eq!(
            loaded.scan.metadata_timeout(),
            seconds("scan", "metadata_timeout_secs")
        );
        assert_eq!(loaded.scan.storage_ample_free.bytes(), ample);
        assert_eq!(loaded.scan.storage_low_free.bytes(), low);
        assert_eq!(loaded.watcher.debounce(), millis("debounce_ms"));
        assert_eq!(loaded.watcher.max_wait(), millis("max_wait_ms"));
        assert_eq!(
            loaded.watcher.new_project_debounce(),
            millis("new_project_debounce_ms")
        );
        assert_eq!(loaded.watcher.poll_interval(), millis("poll_interval_ms"));
        assert_eq!(
            loaded.watcher.disk_concurrency.get(),
            workers("watcher", "disk_concurrency")
        );
        assert_eq!(
            loaded.watcher.git_concurrency.get(),
            workers("watcher", "git_concurrency")
        );
        assert_eq!(loaded.http.timeout(), seconds("http", "timeout_secs"));
        assert_eq!(loaded.http.retry(), seconds("http", "retry_secs"));
        assert_eq!(
            loaded.http.unavailable_grace(),
            seconds("http", "unavailable_grace_secs")
        );
        assert_eq!(
            loaded.lint.stale_timeout(),
            seconds("lint", "stale_timeout_mins")
                * u32::try_from(crate::constants::SECONDS_PER_MINUTE).expect("seconds per minute")
        );
    }

    #[test]
    fn default_config_template_matches_golden_file() {
        let template =
            confique::toml::template::<CargoPortConfig>(confique::toml::FormatOptions::default());
        let expected = include_str!("../../../tests/assets/default-config.toml");

        assert_eq!(
            test_support::normalize_line_endings(&template),
            test_support::normalize_line_endings(expected)
        );
    }
}
