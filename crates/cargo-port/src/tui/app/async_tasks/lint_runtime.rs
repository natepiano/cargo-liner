use std::collections::HashSet;
use std::path::Path;
use std::time::SystemTime;

use tui_pane::PERF_LOG_TARGET;

use crate::config::LintIndicator;
use crate::lint;
use crate::lint::CachedLintAvailability;
use crate::lint::LintRun;
use crate::lint::RegisterProjectRequest;
use crate::lint::StartupLintDecision;
use crate::lint::StartupLintRequestTime;
use crate::lint::StartupSourceFreshness;
use crate::project;
use crate::project::AbsolutePath;
use crate::project::RootItem;
use crate::project::RustProject;
use crate::project::RustProjectLinkage;
use crate::scan;
use crate::scan::BackgroundMsg;
use crate::tui::app::App;
use crate::tui::startup_services::StartupEffect;
use crate::tui::startup_services::WatcherStartup;
use crate::watcher::WatcherMsg;

impl App {
    pub(in crate::tui::app) fn respawn_watcher(&mut self) {
        let watch_roots = scan::resolve_include_dirs(&self.config.current().tui.include_dirs);
        let watcher_handle = self.startup_services.spawn_watcher(WatcherStartup {
            watch_roots:         &watch_roots,
            background_tx:       self.background.background_sender(),
            source_measurements: std::sync::Arc::clone(&self.scan.source_measurements),
            non_rust:            self.config.include_non_rust(),
            exclude_dirs:        self.config.exclude_dirs(),
            client:              self.net.http_client(),
            lint_runtime:        self.lint.runtime_clone(),
            metadata_store:      self.scan.metadata_store_handle(),
        });
        self.background.replace_watcher(watcher_handle);
    }
    pub(in crate::tui::app) fn register_existing_projects(&self) {
        self.project_list.for_each_leaf(|project_entry| {
            self.background
                .register_item_background_services(project_entry);
        });
    }
    pub(in crate::tui::app) fn finish_watcher_registration_batch(&self) {
        let _ = self
            .background
            .send_watcher(WatcherMsg::InitialRegistrationComplete);
    }
    pub(super) fn respawn_watcher_and_register_existing_projects(&mut self) {
        self.respawn_watcher();
        self.register_existing_projects();
        self.finish_watcher_registration_batch();
    }
    /// Every Rust leaf project's path — the set whose lint history is read
    /// from disk at startup. Drives both the off-thread load in
    /// [`Self::refresh_lint_runs_from_disk`] and the startup panel's "Lint
    /// history" row, so the row's denominator is identical to the set the
    /// load reports back and the row always completes.
    pub(in crate::tui::app) fn lint_history_project_paths(&self) -> HashSet<AbsolutePath> {
        let mut paths = HashSet::new();
        self.project_list.for_each_leaf_path(|path, is_rust| {
            if is_rust {
                paths.insert(AbsolutePath::from(path.to_path_buf()));
            }
        });
        paths
    }

    /// Load every Rust project's lint history off the main thread. Reading
    /// and JSON-parsing one history file per project synchronously freezes
    /// the first content paint for over a second on a large tree, so the
    /// reads run on the tokio blocking pool and land back as
    /// [`BackgroundMsg::LintHistoryLoaded`], applied by
    /// [`Self::apply_lint_history_loaded`].
    pub(in crate::tui::app) fn refresh_lint_runs_from_disk(&self) {
        let startup_effect = self.startup_services.lint_history_hydration_effect();
        self.startup_services
            .record_lint_history_hydration(startup_effect);
        if startup_effect == StartupEffect::Suppressed {
            self.refresh_lint_cache_usage_from_disk();
            return;
        }
        let paths: Vec<AbsolutePath> = self.lint_history_project_paths().into_iter().collect();
        let sender = self.background.background_sender();
        let handle = self.net.http_client().handle;
        handle.spawn(async move {
            let entries = tokio::task::spawn_blocking(move || {
                paths
                    .into_iter()
                    .map(|path| {
                        let runs = lint::read_history(path.as_path());
                        (path, runs)
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            let _ = sender.send(BackgroundMsg::LintHistoryLoaded { entries });
        });
        self.refresh_lint_cache_usage_from_disk();
    }
    /// Apply lint history read off the main thread by
    /// [`Self::refresh_lint_runs_from_disk`], mark the startup "Lint history"
    /// row's projects as loaded, then invalidate the detail cache so the
    /// selected project's lint runs render.
    pub(super) fn apply_lint_history_loaded(&mut self, entries: Vec<(AbsolutePath, Vec<LintRun>)>) {
        for (path, runs) in entries {
            if let Some(lint_runs) = self.project_list.lint_at_path_mut(path.as_path()) {
                lint_runs.set_hydrated_runs(runs);
            }
            self.startup.lint_phase.seen.insert(path);
        }
        self.scan.bump_generation();
        self.maybe_log_startup_phase_completions();
    }
    pub(in crate::tui::app) fn reload_lint_history(&mut self, project_path: &Path) {
        if self.config.lint_enabled() == LintIndicator::Disabled {
            return;
        }
        if !self.project_list.is_rust_at_path(project_path) {
            return;
        }
        let startup_effect = self.startup_services.lint_history_hydration_effect();
        self.startup_services
            .record_lint_history_hydration(startup_effect);
        if startup_effect == StartupEffect::Suppressed {
            return;
        }
        let runs = lint::read_history(project_path);
        if let Some(lint_runs) = self.project_list.lint_at_path_mut(project_path) {
            lint_runs.set_hydrated_runs(runs);
        }
    }
    /// Spawn the lint-cache-size disk walk on the tokio blocking pool.
    /// The result lands on the main thread as
    /// [`BackgroundMsg::LintCacheUsage`] and is applied by
    /// [`crate::tui::state::Lint::set_cache_usage`]. Returns immediately
    /// so callers don't block the first paint (or any frame) on a walk
    /// of `~/Library/Caches/cargo-port/lint-runs`, which can hold
    /// thousands of archived run files.
    pub(in crate::tui) fn refresh_lint_cache_usage_from_disk(&self) {
        let startup_effect = self.startup_services.lint_cache_scan_effect();
        self.startup_services.record_lint_cache_scan(startup_effect);
        if startup_effect == StartupEffect::Suppressed {
            return;
        }
        let sender = self.background.background_sender();
        let handle = self.net.http_client().handle;
        handle.spawn(async move {
            let cache_usage = tokio::task::spawn_blocking(lint::retained_cache_usage)
                .await
                .unwrap_or_default();
            let _ = sender.send(BackgroundMsg::LintCacheUsage { usage: cache_usage });
        });
    }
    pub(in crate::tui::app) fn lint_runtime_projects(&self) -> Vec<RegisterProjectRequest> {
        if !self.scan.is_complete() {
            return Vec::new();
        }
        self.project_list
            .lint_runtime_root_entries()
            .into_iter()
            .filter(|lint_runtime_root_entry| {
                !self
                    .project_list
                    .is_deleted(lint_runtime_root_entry.path.as_path())
            })
            .map(|lint_runtime_root_entry| {
                RegisterProjectRequest::new(
                    project::home_relative_path(&lint_runtime_root_entry.path),
                    lint_runtime_root_entry.path,
                )
                .with_linked_primary_root(lint_runtime_root_entry.linked_primary_root)
            })
            .collect()
    }
    pub(super) fn sync_lint_runtime_projects(&self) {
        let Some(runtime_handle) = self.lint.runtime() else {
            return;
        };
        runtime_handle.sync_projects(self.lint_runtime_projects());
    }
    pub(super) fn register_lint_project_if_eligible(&self, item: &RootItem) {
        if !item.is_rust() {
            tracing::trace!(
                target: PERF_LOG_TARGET,
                reason = "not_rust",
                path = %item.display_path(),
                "lint_register_skip"
            );
            return;
        }
        let path = item.path();
        let Some(runtime_handle) = self.lint.runtime() else {
            tracing::trace!(
                target: PERF_LOG_TARGET,
                reason = "no_runtime",
                path = %item.display_path(),
                "lint_register_skip"
            );
            return;
        };
        // Skip paths inside another `RootItem::Rust(RustProject::Workspace(_))`, because the
        // workspace root's watcher already covers its members.
        let mut is_member = false;
        self.project_list.for_each_leaf(|existing| {
            if matches!(
                &existing.root_item,
                RootItem::Rust(RustProject::Workspace(_))
            ) && existing.root_item.path() != path
                && path.starts_with(existing.root_item.path())
            {
                is_member = true;
            }
        });
        if is_member {
            tracing::trace!(
                target: PERF_LOG_TARGET,
                reason = "workspace_member",
                path = %item.display_path(),
                "lint_register_skip"
            );
            return;
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            path = %item.display_path(),
            "lint_register"
        );
        if item_is_linked_worktree(item) {
            self.register_lint_for_root_items();
            return;
        }
        let linked_primary_root = match item {
            RootItem::Rust(project) => project.linked_primary_root(),
            RootItem::Worktrees(group) => group.primary.linked_primary_root(),
            RootItem::NonRust(_) => RustProjectLinkage::NoPrimaryLink,
        };
        runtime_handle.register_project(
            RegisterProjectRequest::new(item.display_path().into_string(), path.clone())
                .with_linked_primary_root(linked_primary_root.into()),
        );
    }
    pub(in crate::tui::app) fn register_lint_for_path(&self, path: &Path) {
        if let Some(item) = self.project_list.iter().find(|i| i.path() == path) {
            self.register_lint_project_if_eligible(item);
        }
    }

    /// As the startup phase closes, lint every eligible project whose source
    /// changed since its last run — or that was never linted, when discovery
    /// linting is enabled. Deferred to here rather than run during sync so
    /// these lints never contend with startup work. The newest source mtime
    /// per project comes from the disk walk (`Startup::source_mtimes`); the
    /// same-run start time is retained by `LintRuns::cached_status` at hydration.
    /// Surfaces the batch in a one-shot toast naming the projects.
    pub(in crate::tui::app) fn kick_off_startup_lints(&mut self) {
        let Some(runtime) = self.lint.runtime().cloned() else {
            return;
        };
        let discovery_lint = self.config.current().lint.on_discovery;

        let mut pending: Vec<(AbsolutePath, Option<SystemTime>)> = Vec::new();
        for request in self.lint_runtime_projects() {
            if !lint::project_is_eligible(
                &self.config.current().lint,
                &request.project_label,
                request.abs_path.as_path(),
                true,
            ) {
                continue;
            }
            let Some(runs) = self.project_list.lint_at_path(request.abs_path.as_path()) else {
                continue;
            };
            // `LintRuns::cached_status` excludes live and pending lint states,
            // so startup never triggers a second run for those projects.
            let cached_lint_status = match runs.cached_status() {
                CachedLintAvailability::Available(status) => status,
                CachedLintAvailability::SupersededByLiveOrPending => continue,
            };
            let max_source_mtime = self.startup.source_mtimes.get(&request.abs_path).copied();
            let source_freshness = max_source_mtime.map_or(
                StartupSourceFreshness::Unobserved,
                StartupSourceFreshness::NewestSourceAt,
            );
            let pending_request =
                match cached_lint_status.startup_lint_decision(source_freshness, discovery_lint) {
                    StartupLintDecision::Required => (request.abs_path, max_source_mtime),
                    StartupLintDecision::Skipped => continue,
                };
            pending.push(pending_request);
        }

        self.startup.source_mtimes.clear();
        if pending.is_empty() {
            return;
        }

        for (path, max_source_mtime) in pending.iter().cloned() {
            let request_time = max_source_mtime.map_or(
                StartupLintRequestTime::AtRequest,
                StartupLintRequestTime::SourceChangedAt,
            );
            runtime.request_startup_lint(path, request_time);
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            count = pending.len(),
            "startup_lints_kicked_off"
        );
    }
}

fn item_is_linked_worktree(item: &RootItem) -> bool {
    match item {
        RootItem::Rust(project) => project.worktree_status().is_linked_worktree(),
        RootItem::Worktrees(worktree_group) => worktree_group
            .primary
            .worktree_status()
            .is_linked_worktree(),
        RootItem::NonRust(_) => false,
    }
}
