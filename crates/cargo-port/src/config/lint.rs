use std::num::NonZeroU64;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use super::CacheRetentionPolicy;
use super::configuration_defaults;
use super::lint_command;
use super::lint_command::LintCommandConfig;
use super::parse_cache_size;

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

    pub(super) fn normalized_cache_size(&self) -> Result<String, String> {
        parse_cache_size(&self.cache_size).map(CacheRetentionPolicy::into_normalized)
    }
}

impl Default for LintConfig {
    fn default() -> Self { configuration_defaults::load() }
}
