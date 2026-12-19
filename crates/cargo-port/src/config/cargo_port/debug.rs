use serde::Deserialize;
use serde::Serialize;

/// Whether GitHub HTTP calls synthesize rate-limit responses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum GitHubRateLimitMode {
    Forced,
    #[default]
    Normal,
}

impl From<bool> for GitHubRateLimitMode {
    fn from(forced: bool) -> Self { if forced { Self::Forced } else { Self::Normal } }
}

impl From<GitHubRateLimitMode> for bool {
    fn from(github_rate_limit_mode: GitHubRateLimitMode) -> Self {
        matches!(github_rate_limit_mode, GitHubRateLimitMode::Forced)
    }
}

/// Developer / testing affordances. Intentionally narrow — anything here
/// exists only to exercise code paths that are hard to reproduce
/// organically (e.g. GitHub rate-limit behaviour).
#[derive(Clone, Debug, Default, PartialEq, Eq, confique::Config, Serialize)]
pub struct DebugConfig {
    /// When true, all GitHub HTTP requests short-circuit to a synthetic
    /// rate-limited response without hitting the network. Lets the
    /// rate-limit toast, `/rate_limit` display, and recovery probe be
    /// verified deterministically. Default false.
    #[config(default = false)]
    pub force_github_rate_limit: GitHubRateLimitMode,
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use crate::config::CargoPortConfig;
    use crate::config::GitHubRateLimitMode;

    #[test]
    fn bool_enums_from_toml() {
        let table = toml::from_str("[debug]\nforce_github_rate_limit = true\n").expect("table");
        let cargo_port_config =
            CargoPortConfig::from_table(&table).expect("bool enums should parse");
        assert_eq!(
            cargo_port_config.debug.force_github_rate_limit,
            GitHubRateLimitMode::Forced
        );
    }
}
