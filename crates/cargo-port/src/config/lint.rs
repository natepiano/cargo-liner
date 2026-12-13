use std::num::NonZeroU64;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use super::CacheRetentionLimit;
use super::CacheRetentionPolicy;
use super::configuration_defaults;
use super::parse_cache_size;
use crate::constants::CARGO_COMMAND_NAME;
use crate::constants::CLIPPY_LINT_COMMAND_NAME;
use crate::constants::DEFAULT_CLIPPY_LINT_COMMAND;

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

/// Lint status indicator settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintCommandConfig {
    #[serde(default)]
    pub name:    String,
    #[serde(default)]
    pub command: String,
}

enum LintCommandResolution {
    UnrecognizedBuiltin,
    Command(LintCommandConfig),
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
        let commands = normalize_lint_commands(&self.commands);
        if commands.is_empty() {
            return vec![default_clippy_lint_command()];
        }
        commands
    }

    pub(crate) fn cache_retention_limit(&self) -> Result<CacheRetentionLimit, String> {
        parse_cache_size(&self.cache_size).map(CacheRetentionPolicy::into_limit)
    }

    pub(super) fn normalized_cache_size(&self) -> Result<String, String> {
        parse_cache_size(&self.cache_size).map(CacheRetentionPolicy::into_normalized)
    }
}

impl Default for LintConfig {
    fn default() -> Self { configuration_defaults::load() }
}

pub(crate) fn default_clippy_lint_command() -> LintCommandConfig {
    LintCommandConfig {
        name:    CLIPPY_LINT_COMMAND_NAME.to_string(),
        command: DEFAULT_CLIPPY_LINT_COMMAND.to_string(),
    }
}

fn builtin_lint_command(name: &str) -> LintCommandResolution {
    match name.trim().to_ascii_lowercase().as_str() {
        CLIPPY_LINT_COMMAND_NAME => LintCommandResolution::Command(default_clippy_lint_command()),
        _ => LintCommandResolution::UnrecognizedBuiltin,
    }
}

fn infer_lint_command_name(command: &str) -> String {
    let mut parts = command.split_whitespace();
    let Some(first) = parts.next() else {
        return String::new();
    };

    if first == CARGO_COMMAND_NAME {
        if let Some(second) = parts.next()
            && !second.starts_with('-')
        {
            return second.to_string();
        }
        return CARGO_COMMAND_NAME.to_string();
    }

    Path::new(first)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(first)
        .to_string()
}

fn normalize_lint_command(command: &LintCommandConfig) -> LintCommandResolution {
    let name = command.name.trim();
    let command_str = command.command.trim();

    if command_str.is_empty() {
        return builtin_lint_command(name);
    }

    LintCommandResolution::Command(LintCommandConfig {
        name:    if name.is_empty() {
            infer_lint_command_name(command_str)
        } else {
            name.to_string()
        },
        command: command_str.to_string(),
    })
}

pub(crate) fn normalize_lint_commands(commands: &[LintCommandConfig]) -> Vec<LintCommandConfig> {
    commands
        .iter()
        .filter_map(|command| match normalize_lint_command(command) {
            LintCommandResolution::UnrecognizedBuiltin => None,
            LintCommandResolution::Command(command) => Some(command),
        })
        .collect()
}
