use std::time::Instant;

use crate::config::CargoPortConfig;
use crate::config::GitHubRateLimitMode;
use crate::http::ServiceKind;
use crate::http::ServiceSignal;
use crate::tui::app::App;
use crate::tui::columns::LintColumnStatus;
use crate::tui::integration;
use crate::tui::integration::NonRustCacheState;
use crate::tui::integration::ReloadContext;
use crate::tui::integration::ScanState;
use crate::tui::integration::TreeReaction;

impl App {
    pub(super) fn record_config_reload_failure(&mut self, err: &str) {
        self.overlays.set_status_flash(
            "Config reload failed; keeping previous settings".to_string(),
            Instant::now(),
        );
        self.show_timed_toast("Config reload failed", err.to_string());
    }
    pub(in crate::tui) fn maybe_reload_config_from_disk(&mut self) {
        let Some(path) = self.config.take_stamp_change() else {
            return;
        };
        let path = path.to_path_buf();
        let path_buf = path.display().to_string();
        match self
            .framework
            .settings_store_mut()
            .reload_validated(path, CargoPortConfig::from_table)
        {
            Ok((settings, config)) => {
                self.framework.set_toast_settings(settings.toast_settings);
                self.apply_config(&config);
                self.config.sync_stamp();
                self.show_timed_toast("Settings", "Reloaded from disk");
            },
            Err(err) => self.record_config_reload_failure(&format!("{path_buf}: {err}")),
        }
    }
    pub(in crate::tui) fn apply_config(&mut self, cargo_port_config: &CargoPortConfig) {
        if self.config.current() == cargo_port_config {
            return;
        }

        let appearance_changed = self.config.current().appearance != cargo_port_config.appearance;
        let prev_force = self.config.current().debug.force_github_rate_limit;
        let next_force = cargo_port_config.debug.force_github_rate_limit;

        let actions = integration::collect_reload_actions(
            self.config.current(),
            cargo_port_config,
            ReloadContext {
                scan:           if self.scan.is_complete() {
                    ScanState::Complete
                } else {
                    ScanState::Pending
                },
                non_rust_cache: if self.project_list.has_cached_non_rust_projects() {
                    NonRustCacheState::Present
                } else {
                    NonRustCacheState::Missing
                },
            },
        );
        self.startup_services
            .install_active_config(cargo_port_config);
        *self.config.current_mut() = cargo_port_config.clone();
        if !self.config.discovery_shimmer_enabled() {
            self.scan.discovery_shimmers_mut().clear();
        }

        if prev_force != next_force {
            self.net.set_force_github_rate_limit(next_force);
            // apply_service_signal(ServiceSignal::RateLimited(ServiceKind::GitHub)) reflects
            // next_force immediately rather than waiting for a natural request; the debug flag
            // simulates quota exhaustion, not network outage. mark_service_recovered handles
            // disabling it.
            if next_force == GitHubRateLimitMode::Forced {
                self.apply_service_signal(ServiceSignal::RateLimited(ServiceKind::GitHub));
            } else {
                self.mark_service_recovered(ServiceKind::GitHub);
            }
        }
        if actions.refresh_cpu.should_apply() {
            self.reset_cpu_monitor();
        }

        if actions.refresh_lint_runtime.should_apply() {
            self.refresh_lint_runtime_from_config(cargo_port_config);
        }

        match actions.tree {
            TreeReaction::FullRescan => {
                self.rescan();
                self.force_settings_if_unconfigured();
            },
            TreeReaction::RegroupMembers => {
                if actions.refresh_lint_runtime.should_apply() {
                    self.respawn_watcher_and_register_existing_projects();
                }
                let inline_dirs = self.config.current().tui.inline_dirs.clone();
                self.mutate_tree().regroup_members(&inline_dirs);
                self.scan.bump_generation();
            },
            TreeReaction::None => {
                if actions.refresh_lint_runtime.should_apply() {
                    self.respawn_watcher_and_register_existing_projects();
                }
            },
        }

        if appearance_changed {
            self.resolve_and_apply_active_theme();
        }
    }
    /// Apply a lint configuration change. Cross-subsystem
    /// orchestration — not a method on any single subsystem because
    /// lint config changes fan out across three areas:
    ///
    /// - **Runtime**: respawns the lint runtime and syncs registered projects.
    /// - **Toast**: reconciles the running-lint toast from cleared project lint state.
    /// - **Scan**: clears in-memory lint state on `projects`, refreshes lint runs from disk, bumps
    ///   `data_generation` so detail panes redraw.
    /// - **Selection**: recomputes `cached_fit_widths` because the project pane's column schema
    ///   depends on whether lints are enabled.
    ///
    /// Called from the per-tick config-reload handler (today via the
    /// `refresh_lint_runtime_from_config` shim below). New side-
    /// effects of a lint-config change MUST be added here (or in
    /// the relevant subsystem method this function calls), not in
    /// random callers — that's the point of having a single
    /// orchestrator. See "Recurring patterns" in
    /// `src/tui/app/mod.rs` for the cross-subsystem orchestrator
    /// pattern.
    pub(in crate::tui::app) fn apply_lint_config_change(
        &mut self,
        cargo_port_config: &CargoPortConfig,
    ) {
        // `startup_services.spawn_lint_runtime` replaces `lint.runtime` through `set_runtime`, then
        // `reapply_lint_pause_after_runtime_swap` and `sync_lint_runtime_projects` restore runtime
        // policy and registrations.
        let lint_spawn = self
            .startup_services
            .spawn_lint_runtime(cargo_port_config, self.background.background_sender());
        self.lint.set_runtime(lint_spawn.handle);
        self.reapply_lint_pause_after_runtime_swap();
        self.sync_lint_runtime_projects();

        // `clear_all_lint_state` and `refresh_lint_runs_from_disk` reset project lint records;
        // `sync_running_lint_toast` reconciles the toast and `scan.bump_generation` invalidates
        // detail views.
        self.clear_all_lint_state();
        self.sync_running_lint_toast();
        self.refresh_lint_runs_from_disk();
        self.scan.bump_generation();

        // `project_list.reset_fit_widths` recomputes fit widths because
        // `config.current().lint.enabled` changes the available column schema.
        self.project_list
            .reset_fit_widths(LintColumnStatus::from(self.config.current().lint.enabled));

        if let Some(warning) = lint_spawn.warning {
            self.overlays
                .set_status_flash(warning.clone(), Instant::now());
            self.show_timed_toast("Lint runtime", warning);
        }
    }
    /// Backwards-compatible shim. Existing callers (rescan, config
    /// reload) still call `refresh_lint_runtime_from_config`; the
    /// real orchestration lives in [`Self::apply_lint_config_change`].
    pub(in crate::tui::app) fn refresh_lint_runtime_from_config(
        &mut self,
        cargo_port_config: &CargoPortConfig,
    ) {
        self.apply_lint_config_change(cargo_port_config);
    }
}
