use crate::project::RootItem;
use crate::tui::app::App;
use crate::tui::app::tree_mutation::LeafReplacementOutcome;
use crate::tui::panes::DetailCacheState;

impl App {
    pub(in crate::tui::app) fn handle_project_discovered(&mut self, item: RootItem) -> bool {
        let legacy_expansions = self.project_list.capture_legacy_root_expansions();
        let discovered_path = item.path().to_path_buf();
        let mut already_exists = false;
        self.project_list.for_each_leaf_path(|path, _| {
            if path == discovered_path {
                already_exists = true;
            }
        });
        if already_exists {
            return false;
        }
        let service_root_item = item.clone();
        // `tree.insert_into_hierarchy` inserts `item` under an existing parent workspace or as a
        // top-level peer; `regroup_members` reapplies `inline_dirs`.
        let discovered_path = item.path().to_path_buf();
        let inline_dirs = self.config.current().tui.inline_dirs.clone();
        let metadata_dispatch_context = self.metadata_dispatch();
        {
            let mut tree_mutation = self.mutate_tree();
            tree_mutation.insert_into_hierarchy(item, &metadata_dispatch_context);
            tree_mutation.regroup_members(&inline_dirs);
        }
        self.register_discovery_shimmer(discovered_path.as_path());
        if !legacy_expansions.is_empty() {
            self.project_list
                .migrate_legacy_root_expansions(&legacy_expansions);
            self.rebuild_visible_rows_now();
        }
        self.reload_lint_history(&discovered_path);
        self.background
            .register_item_background_services(&service_root_item);
        self.register_lint_project_if_eligible(&service_root_item);
        // Return `true` so `poll_background` batches `scan.bump_generation` and
        // `maybe_priority_fetch` across multiple `handle_project_discovered` results, refreshing
        // derived state and caches once.
        true
    }
    pub(in crate::tui::app) fn handle_project_refreshed(&mut self, item: RootItem) -> bool {
        let legacy_expansions = self.project_list.capture_legacy_root_expansions();
        let path = item.path().to_path_buf();
        let service_root_item = item.clone();
        // tree.replace_leaf_by_path replaces the project_list leaf and collect_project_info
        // transfers runtime state; preserve freshly probed ProjectInfo::worktree_health, while
        // worktree_status stays on Workspace/Package/NonRustProject and cannot be overwritten
        // through ProjectInfo.
        let inline_dirs = self.config.current().tui.inline_dirs.clone();
        let metadata_dispatch_context = self.metadata_dispatch();
        {
            let mut tree_mutation = self.mutate_tree();
            // The incoming probe leaf carries default Rust project state, so
            // `tree.replace_leaf_by_path` redispatches cargo metadata on each replacement.
            // `WorkspaceMetadataStore`'s per-root generation counter lets the second,
            // runtime-enriched replacement supersede the first transient extraction dispatch.
            let previous_root_item = match tree_mutation.replace_leaf_by_path(
                &path,
                item.clone(),
                &metadata_dispatch_context,
            ) {
                LeafReplacementOutcome::Replaced { previous } => *previous,
                LeafReplacementOutcome::NoCompatibleLeaf => return false,
            };
            let mut item = item;
            for (project_path, project_info) in previous_root_item.collect_project_info() {
                if let Some(project) = item.at_path_mut(&project_path) {
                    let fresh_worktree_health = project.worktree_health;
                    *project = project_info;
                    project.worktree_health = fresh_worktree_health;
                }
                item.transfer_lint_runs(&previous_root_item, &project_path);
                // Crates.io version/downloads live on `RustInfo` /
                // `VendoredPackage`, not `ProjectInfo`, and are never persisted.
                // Re-fetching on every refresh would repeatedly call crates.io,
                // so transfer the values the old item already holds.
                item.transfer_crates_io(&previous_root_item, &project_path);
            }
            // `tree.replace_leaf_by_path` reinstalls `item` after `transfer_lint_runs` and
            // `transfer_crates_io` enrich it with prior runtime state.
            tree_mutation.replace_leaf_by_path(&path, item, &metadata_dispatch_context);
            tree_mutation.regroup_members(&inline_dirs);
            tree_mutation.regroup_top_level_worktrees();
        }
        self.reload_lint_history(&path);
        if !legacy_expansions.is_empty() {
            self.project_list
                .migrate_legacy_root_expansions(&legacy_expansions);
            self.rebuild_visible_rows_now();
        }
        self.ci.clear_content();
        self.lint.clear_content();
        self.panes.clear_detail_data(DetailCacheState::Cleared);
        self.background
            .register_item_background_services(&service_root_item);
        self.register_lint_project_if_eligible(&service_root_item);
        // Return `true` so `poll_background` batches generation and detail refresh after
        // `handle_project_refreshed`.
        true
    }
}
