use std::num::NonZeroU64;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

#[cfg(test)]
pub(super) use self::tests::lint_defaults_from_golden_file;
use super::CacheRetentionPolicy;
use super::lint_command;
use super::lint_command::LintCommandConfig;
use super::parse_cache_size;
use super::support;

/// Whether newly discovered projects trigger an immediate lint run or wait
/// for a real file-system change event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum DiscoveryLint {
    /// Run lints immediately when a new project appears after the initial scan.
    Immediate,
    /// Wait for an actual disk event before running lints on new projects.
    #[default]
    Deferred,
}

impl From<bool> for DiscoveryLint {
    fn from(b: bool) -> Self { if b { Self::Immediate } else { Self::Deferred } }
}

impl From<DiscoveryLint> for bool {
    fn from(val: DiscoveryLint) -> Self { matches!(val, DiscoveryLint::Immediate) }
}

/// Whether lint status indicators render for projects.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum LintIndicator {
    Enabled,
    #[default]
    Disabled,
}

impl From<bool> for LintIndicator {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

impl From<LintIndicator> for bool {
    fn from(value: LintIndicator) -> Self { matches!(value, LintIndicator::Enabled) }
}

#[derive(Clone, Debug, PartialEq, Eq, confique::Config, Serialize)]
pub struct LintConfig {
    /// Show a lint status indicator per project by reading cache-rooted
    /// lint JSON artifacts.
    #[config(default = false)]
    pub enabled: LintIndicator,

    /// Allow-list lint execution to projects whose display or absolute path
    /// starts with one of these prefixes. Empty means no projects are eligible.
    #[config(default = [])]
    pub include: Vec<String>,

    /// Skip lint execution for projects whose display or absolute path starts
    /// with one of these prefixes.
    #[config(default = [])]
    pub exclude: Vec<String>,

    /// Commands to run when a watched project changes. Empty falls back to the
    /// built-in clippy command.
    #[config(default = [])]
    pub commands: Vec<LintCommandConfig>,

    /// Maximum retained size for lint run artifacts. `0` and `unlimited`
    /// disable pruning.
    #[config(default = "512 MiB")]
    pub cache_size: String,

    /// Run lints immediately when a new project appears (`true`), or wait
    /// for an actual file change before linting (`false`). When `false`,
    /// startup and new-project discovery only set up file watchers — lints
    /// run only after you edit code.
    #[config(default = false)]
    pub on_discovery: DiscoveryLint,

    /// Seconds a project's files must go unchanged before a file change
    /// starts a lint run. Each new change restarts the wait, so a lint runs
    /// once editing stops. `0` lints after the short built-in debounce
    /// instead.
    #[config(default = 120)]
    pub idle_before_lint_secs: u64,

    /// A running lint older than this many minutes is considered stale.
    #[config(default = 30)]
    pub(crate) stale_timeout_mins: NonZeroU64,
}

impl LintConfig {
    pub(crate) const fn stale_timeout(&self) -> Duration {
        Duration::from_secs(
            self.stale_timeout_mins
                .get()
                .saturating_mul(crate::constants::SECONDS_PER_MINUTE),
        )
    }

    pub(crate) fn resolved_commands(&self) -> Vec<LintCommandConfig> {
        let commands = lint_command::normalize_lint_commands(&self.commands);
        if commands.is_empty() {
            return vec![lint_command::default_clippy_lint_command()];
        }
        commands
    }

    pub(super) fn normalize(&mut self) -> Result<(), String> {
        self.commands = lint_command::normalize_lint_commands(&self.commands);
        self.cache_size =
            parse_cache_size(&self.cache_size).map(CacheRetentionPolicy::into_normalized)?;
        Ok(())
    }
}

impl Default for LintConfig {
    fn default() -> Self { support::load() }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use confique::Config as _;

    use crate::config::CargoPortConfig;
    use crate::config::LintConfig;
    use crate::config::LintIndicator;

    // Read lint defaults from the public template. This keeps the checks independent of
    // LintConfig::default() and avoids duplicate literals.
    pub(in crate::config) fn lint_defaults_from_golden_file() -> LintConfig {
        let explicit_defaults = include_str!("../../tests/assets/default-config.toml")
            .lines()
            .map(|line| {
                line.strip_prefix('#')
                    .filter(|value| !value.starts_with(' '))
                    .unwrap_or(line)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let table = toml::from_str(&explicit_defaults).expect("explicit golden defaults");
        CargoPortConfig::from_table(&table)
            .expect("valid golden defaults")
            .lint
    }

    /// Older `[lint]` tables omit `idle_before_lint_secs` and use the default wait.
    /// Saving and reloading preserves an explicit wait.
    #[test]
    fn lint_idle_before_lint_secs_defaults_when_missing_and_round_trips() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let path = temp_dir.path().join("config.toml");
        std::fs::write(&path, "[lint]\nenabled = true\ncache_size = \"1 GiB\"\n").expect("write");

        let mut cargo_port_config = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("lint config without the idle key should load");
        assert_eq!(
            cargo_port_config.lint.idle_before_lint_secs,
            lint_defaults_from_golden_file().idle_before_lint_secs
        );

        cargo_port_config.lint.idle_before_lint_secs = 45;
        let contents = toml::to_string_pretty(&cargo_port_config).expect("serialize");
        std::fs::write(&path, &contents).expect("write");
        let reloaded_cargo_port_config = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("reloaded config");
        assert_eq!(reloaded_cargo_port_config.lint.idle_before_lint_secs, 45);
    }

    /// Lint command arrays parse from TOML and preserve ordering.
    #[test]
    fn lint_commands_parse() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let path = temp_dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[lint]\n\
             enabled = true\n\
             include = [\"~/rust/cargo-port_report\"]\n\
             exclude = [\"~/rust/archive\"]\n\
             [[lint.commands]]\n\
             name = \"fmt\"\n\
             command = \"cargo fmt --check\"\n\
             [[lint.commands]]\n\
             name = \"clippy\"\n\
             command = \"cargo clippy -- -D warnings\"\n",
        )
        .expect("write");

        let cargo_port_config = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("lint commands should parse");
        assert_eq!(cargo_port_config.lint.enabled, LintIndicator::Enabled);
        assert_eq!(
            cargo_port_config.lint.include,
            vec!["~/rust/cargo-port_report"]
        );
        assert_eq!(cargo_port_config.lint.exclude, vec!["~/rust/archive"]);
        assert_eq!(cargo_port_config.lint.commands.len(), 2);
        assert_eq!(cargo_port_config.lint.commands[0].name, "fmt");
        assert_eq!(
            cargo_port_config.lint.commands[0].command,
            "cargo fmt --check"
        );
        assert_eq!(cargo_port_config.lint.commands[1].name, "clippy");
    }

    /// Empty lint command config falls back to the built-in clippy command.
    #[test]
    fn resolved_lint_commands_default_to_builtins() {
        let cargo_port_config = CargoPortConfig::default();
        let lint_command_configs = cargo_port_config.lint.resolved_commands();
        assert_eq!(lint_command_configs.len(), 1);
        assert_eq!(lint_command_configs[0].name, "clippy");
        assert!(lint_command_configs[0].command.contains("cargo clippy"));
    }

    #[test]
    fn normalize_config_normalizes_cache_size_units() {
        let table = toml::from_str("[lint]\ncache_size = \"1.50 gib\"").expect("table");
        let cargo_port_config = CargoPortConfig::from_table(&table).expect("normalize config");

        assert_eq!(cargo_port_config.lint.cache_size, "1.5 GiB");
    }

    #[test]
    fn bool_enums_from_toml() {
        let table = toml::from_str("[lint]\nenabled = true").expect("table");
        let cargo_port_config =
            CargoPortConfig::from_table(&table).expect("bool enums should parse");
        assert_eq!(cargo_port_config.lint.enabled, LintIndicator::Enabled);
    }

    #[test]
    fn stale_timeout_rejects_zero() {
        let table = toml::from_str("[lint]\nstale_timeout_mins = 0").expect("zero fixture");
        assert!(
            CargoPortConfig::from_table(&table).is_err(),
            "lint.stale_timeout_mins must reject zero"
        );
    }
}
