use serde::Serialize;

/// Cache storage settings shared by CI and lint-history data.
#[derive(Clone, Debug, Default, PartialEq, Eq, confique::Config, Serialize)]
pub struct CacheConfig {
    /// Override the app cache root. Empty uses the system cache directory.
    #[config(default = "")]
    pub root: String,
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use confique::Config as _;

    use crate::config::CargoPortConfig;
    use crate::config::LintIndicator;

    /// Cache root override parses from TOML.
    #[test]
    fn cache_root_override_parses() {
        let temp_dir = tempfile::tempdir().expect("tempdir");
        let path = temp_dir.path().join("config.toml");
        std::fs::write(&path, "[cache]\nroot = \"/tmp/cargo-port\"\n").expect("write");

        let cargo_port_config = CargoPortConfig::builder()
            .file(&path)
            .load()
            .expect("cache root should parse");
        assert_eq!(cargo_port_config.cache.root, "/tmp/cargo-port");
        assert_eq!(cargo_port_config.lint.enabled, LintIndicator::Disabled);
    }
}
