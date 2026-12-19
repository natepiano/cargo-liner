mod non_rust_inclusion;

use serde::Serialize;
use tui_pane::EdgeScroll;
use tui_pane::VimMode;

pub use self::non_rust_inclusion::NonRustInclusion;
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

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use confique::Config as _;
    use tui_pane::EdgeScroll;
    use tui_pane::VimMode;

    use crate::config::CargoPortConfig;
    use crate::config::NonRustInclusion;
    use crate::constants::DEFAULT_CI_RUN_COUNT;

    #[test]
    fn legacy_toast_tui_keys_do_not_break_config_load() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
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
}
