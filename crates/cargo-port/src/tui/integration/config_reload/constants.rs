use super::ConfigHandler;
use super::ConfigKey;

// `collect_reload_actions` applies `CONFIG_HANDLERS` to changed `ConfigKey` values.
pub(super) const CONFIG_HANDLERS: &[ConfigHandler] = &[
    ConfigHandler {
        key:  ConfigKey::CpuPollMs,
        mark: super::mark_refresh_cpu,
    },
    ConfigHandler {
        key:  ConfigKey::CpuLowUtilizationMax,
        mark: super::mark_refresh_cpu,
    },
    ConfigHandler {
        key:  ConfigKey::CpuMediumUtilizationMax,
        mark: super::mark_refresh_cpu,
    },
    ConfigHandler {
        key:  ConfigKey::InlineDirs,
        mark: super::mark_regroup_members,
    },
    ConfigHandler {
        key:  ConfigKey::IncludeNonRust,
        mark: super::mark_include_non_rust,
    },
    ConfigHandler {
        key:  ConfigKey::CiRunCount,
        mark: super::mark_full_rescan,
    },
    ConfigHandler {
        key:  ConfigKey::MainBranch,
        mark: super::mark_full_rescan,
    },
    ConfigHandler {
        key:  ConfigKey::OtherPrimaryBranches,
        mark: super::mark_full_rescan,
    },
    ConfigHandler {
        key:  ConfigKey::IncludeDirs,
        mark: super::mark_full_rescan,
    },
    ConfigHandler {
        key:  ConfigKey::ExcludeDirs,
        mark: super::mark_full_rescan,
    },
    ConfigHandler {
        key:  ConfigKey::CacheRoot,
        mark: super::mark_full_rescan,
    },
    ConfigHandler {
        key:  ConfigKey::CacheRoot,
        mark: super::mark_refresh_lint_runtime,
    },
    ConfigHandler {
        key:  ConfigKey::LintEnabled,
        mark: super::mark_refresh_lint_runtime,
    },
    ConfigHandler {
        key:  ConfigKey::LintInclude,
        mark: super::mark_refresh_lint_runtime,
    },
    ConfigHandler {
        key:  ConfigKey::LintExclude,
        mark: super::mark_refresh_lint_runtime,
    },
    ConfigHandler {
        key:  ConfigKey::LintCommands,
        mark: super::mark_refresh_lint_runtime,
    },
    ConfigHandler {
        key:  ConfigKey::LintCacheSize,
        mark: super::mark_refresh_lint_runtime,
    },
    ConfigHandler {
        key:  ConfigKey::LintOnDiscovery,
        mark: super::mark_refresh_lint_runtime,
    },
    ConfigHandler {
        key:  ConfigKey::LintIdleBeforeLintSecs,
        mark: super::mark_refresh_lint_runtime,
    },
];
