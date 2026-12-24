mod non_rust_inclusion;

pub use self::non_rust_inclusion::NonRustInclusion;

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
}
