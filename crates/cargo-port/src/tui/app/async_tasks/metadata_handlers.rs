use tui_pane::PERF_LOG_TARGET;

use crate::project;
use crate::project::AbsolutePath;
use crate::project::DispatchFreshness;
use crate::project::WorkspaceMetadata;
use crate::scan;
use crate::scan::CargoMetadataError;
use crate::tui::app::App;
impl App {
    /// Merge a `cargo metadata` arrival back into the process-wide store and
    /// advance the startup metadata phase. The startup path drives the
    /// "Cargo metadata" row of the consolidated Startup panel; post-startup
    /// per-workspace refreshes land with Step 1b (watcher-triggered refresh)
    /// — until then only the startup path can arrive here.
    pub(super) fn handle_cargo_metadata_msg(
        &mut self,
        workspace_root: AbsolutePath,
        generation: u64,
        result: Result<WorkspaceMetadata, CargoMetadataError>,
    ) {
        if !self.project_list.is_rust_at_path(&workspace_root) {
            if let Ok(mut store) = self.scan.metadata_store().lock() {
                store.remove_checkout(&workspace_root);
            }
            return;
        }
        let Some(dispatch_freshness) = self
            .scan
            .metadata_store()
            .lock()
            .ok()
            .map(|store| store.dispatch_freshness(&workspace_root, generation))
        else {
            tracing::warn!(
                workspace_root = %workspace_root.as_path().display(),
                generation,
                "cargo_metadata_store_lock_poisoned"
            );
            return;
        };
        if dispatch_freshness == DispatchFreshness::Stale {
            tracing::debug!(
                workspace_root = %workspace_root.as_path().display(),
                generation,
                "cargo_metadata_msg_stale_generation"
            );
            return;
        }
        match result {
            Ok(workspace_metadata) => {
                self.accept_cargo_metadata(&workspace_root, generation, workspace_metadata);
            },
            Err(err) => match err {
                CargoMetadataError::ManifestChanged => {
                    // Skip the startup bookkeeping. The refresh that the
                    // watcher dispatches for the edit completes the startup
                    // metadata entry for this workspace.
                    tracing::debug!(
                        workspace_root = %workspace_root.display(),
                        generation,
                        "cargo_metadata_msg_fingerprint_drift"
                    );
                    return;
                },
                CargoMetadataError::ManifestRejected { first_line } => {
                    if self.project_list.is_rust_at_path(&workspace_root) {
                        self.scan
                            .manifest_metadata
                            .record_failure(&workspace_root, &first_line);
                    }
                    tracing::warn!(
                        workspace_root = %workspace_root.as_path().display(),
                        generation,
                        error = %first_line,
                        "cargo_metadata_failed"
                    );
                },
                CargoMetadataError::Other(message) => {
                    let label = project::home_relative_path(workspace_root.as_path());
                    self.show_timed_toast(
                        format!("cargo metadata failed ({label})"),
                        message.clone(),
                    );
                    tracing::warn!(
                        workspace_root = %workspace_root.as_path().display(),
                        generation,
                        error = %message,
                        "cargo_metadata_failed"
                    );
                },
                CargoMetadataError::WorkspaceMissing => {
                    // `WorkspaceMissing`: the workspace root vanished
                    // between dispatch and run (typically the user just
                    // deleted a worktree). Stale-refresh race, not a real
                    // failure — suppress the toast.
                    tracing::debug!(
                        workspace_root = %workspace_root.as_path().display(),
                        generation,
                        "cargo_metadata_workspace_missing"
                    );
                },
            },
        }
        self.finish_clean_metadata_confirmation(&workspace_root);
        self.startup.metadata.seen.insert(workspace_root);
        self.maybe_log_startup_phase_completions();
    }
    /// Merge a successful `cargo metadata` arrival. The worker already
    /// dropped a result whose manifest changed during the run, so this
    /// merge reads nothing from the disk.
    pub(super) fn accept_cargo_metadata(
        &mut self,
        workspace_root: &AbsolutePath,
        generation: u64,
        workspace_metadata: WorkspaceMetadata,
    ) {
        let target_directory = workspace_metadata.target_directory.clone();
        let member_roots = workspace_member_roots(&workspace_metadata);
        let needs_out_of_tree_walk = !target_directory
            .as_path()
            .starts_with(workspace_root.as_path());
        let inline_dirs = self.config.current().tui.inline_dirs.clone();
        let selected_path = self
            .project_list
            .selected_project_path()
            .map(AbsolutePath::from);
        let tree_changed = self
            .project_list
            .sync_workspace_members_from_metadata(&workspace_metadata, &inline_dirs);
        // Stamp Cargo fields (types / examples / benches /
        // publish_status) from each PackageRecord onto the matching
        // Package / Workspace / VendoredPackage in the project list.
        // The workspace metadata is authoritative.
        self.project_list
            .apply_cargo_fields_from_workspace_metadata(&workspace_metadata);
        // Publish the accepted metadata before anything below resolves a
        // monitor scope. `sync_selected_project` resolves one, so upserting
        // after it would resolve against the metadata this call replaces.
        let metadata_store = self.scan.metadata_store_handle();
        if let Ok(mut store) = metadata_store.lock() {
            store.upsert(workspace_metadata);
        }
        self.scan.manifest_metadata.record_success(workspace_root);
        if tree_changed {
            self.panes.clear_for_tree_change();
            self.rebuild_visible_rows_now();
            if let Some(path) = selected_path {
                self.project_list.select_project_in_tree(
                    path.as_path(),
                    bool::from(self.config.include_non_rust()),
                );
            }
            self.sync_selected_project();
        }
        if needs_out_of_tree_walk {
            scan::spawn_out_of_tree_target_walk(
                &self.net.http_client.handle,
                self.background.background_sender(),
                workspace_root.clone(),
                target_directory.clone(),
            );
        }
        // Accepted metadata replaces this checkout's target-directory membership.
        self.scan.target_dir_index.replace_checkout(
            workspace_root,
            &member_roots,
            &target_directory,
        );
        for project_root in member_roots {
            self.scan.manifest_metadata.record_success(&project_root);
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            workspace_root = %workspace_root.as_path().display(),
            generation,
            "cargo_metadata_applied"
        );
    }
}
/// Project root for each package covered by a [`WorkspaceMetadata`] —
/// derived from each package's `manifest_path.parent()`. Feeds the
/// `TargetDirIndex` membership update after a successful
/// `BackgroundMsg::CargoMetadata` arrival; every package under a given
/// workspace shares the metadata's `target_directory`.
fn workspace_member_roots(workspace_metadata: &WorkspaceMetadata) -> Vec<AbsolutePath> {
    workspace_metadata
        .packages
        .values()
        .filter_map(|pkg| {
            pkg.manifest_path
                .as_path()
                .parent()
                .map(|parent| AbsolutePath::from(parent.to_path_buf()))
        })
        .collect()
}
