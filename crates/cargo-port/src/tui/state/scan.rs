//! The `Scan` subsystem.
//!
//! Owns the scan-cluster fields: project list and tree, scan state
//! machine, per-tick data generation counter,
//! discovery shimmer animations, pending first-commit strings,
//! cargo-metadata store, workspace-target-dir index, priority-fetch
//! path and (in test builds) the retry-spawn knob.
//!
//! [`crate::tui::app::TreeMutation`] takes direct `&mut` references
//! to `Scan + Panes + Selection` so the mutation fan-out is declared
//! at the type level (see the "Mutation guard (RAII), fan-out
//! flavor" pattern in `src/tui/app/mod.rs`).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Instant;

use crate::project::AbsolutePath;
use crate::project::CachedWorkspaceMetadata;
use crate::project::CheckoutMetadataCoverage;
use crate::project::CommitDate;
use crate::project::ManifestFingerprint;
use crate::project::MetadataTargetDirectory;
use crate::project::TargetSizeUpdate;
use crate::project::WorkspaceMetadataStore;
use crate::scan::MetadataRefreshQueue;
use crate::scan::SourceMeasurements;
use crate::tui::app::DiscoveryShimmer;
use crate::tui::app::ManifestMetadataStates;
#[cfg(test)]
use crate::tui::app::RetrySpawnMode;
use crate::tui::app::ScanState;
use crate::tui::app::TargetDirIndex;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PriorityFetchHistory<T> {
    NotRequested,
    LastRequested(T),
}

pub(crate) enum TargetDirectoryResolution {
    Resolved(AbsolutePath),
    MetadataMissing,
    MetadataStorePoisoned,
}

pub(crate) struct Scan {
    pub(in crate::tui) source_measurements: Arc<SourceMeasurements>,
    pub(in crate::tui) state:               ScanState,
    data_generation:                        u64,
    discovery_shimmers:                     HashMap<AbsolutePath, DiscoveryShimmer>,
    pending_git_first_commit:               HashMap<AbsolutePath, CommitDate>,
    metadata_store:                         Arc<Mutex<WorkspaceMetadataStore>>,
    pub(in crate::tui) metadata_refreshes:  MetadataRefreshQueue,
    pub(in crate::tui) manifest_metadata:   ManifestMetadataStates,
    pub(in crate::tui) target_dir_index:    TargetDirIndex,
    priority_fetch_path:                    PriorityFetchHistory<AbsolutePath>,
    #[cfg(test)]
    retry_spawn_mode:                       RetrySpawnMode,
}

impl Scan {
    pub(crate) fn new(
        state: ScanState,
        metadata_store: Arc<Mutex<WorkspaceMetadataStore>>,
        metadata_refreshes: MetadataRefreshQueue,
    ) -> Self {
        Self {
            state,
            source_measurements: Arc::default(),
            data_generation: 0,
            discovery_shimmers: HashMap::new(),
            pending_git_first_commit: HashMap::new(),
            metadata_store,
            metadata_refreshes,
            manifest_metadata: ManifestMetadataStates::default(),
            target_dir_index: TargetDirIndex::new(),
            priority_fetch_path: PriorityFetchHistory::NotRequested,
            #[cfg(test)]
            retry_spawn_mode: RetrySpawnMode::Enabled,
        }
    }

    // `Scan::state` tracks scan progress for `is_complete` and `needs_animation`.

    pub(crate) const fn is_complete(&self) -> bool { self.state.phase.is_complete() }

    /// Whether scan-driven animation should keep the render loop
    /// ticking: the scan is still streaming, or discovery shimmers are
    /// still fading. Mirrors the render-time scan spinner and the
    /// discovery-shimmer fade in `tui::columns`.
    pub(crate) fn needs_animation(&self) -> bool {
        !self.is_complete() || self.has_active_shimmers()
    }

    // `generation` and `bump_generation` read and advance `data_generation`.

    pub(crate) const fn generation(&self) -> u64 { self.data_generation }

    pub(crate) const fn bump_generation(&mut self) { self.data_generation += 1; }

    // `discovery_shimmers` and `discovery_shimmers_mut` expose the path-indexed discovery
    // animations.

    pub(crate) const fn discovery_shimmers(&self) -> &HashMap<AbsolutePath, DiscoveryShimmer> {
        &self.discovery_shimmers
    }

    pub(crate) const fn discovery_shimmers_mut(
        &mut self,
    ) -> &mut HashMap<AbsolutePath, DiscoveryShimmer> {
        &mut self.discovery_shimmers
    }

    pub(crate) fn prune_shimmers(&mut self, now: Instant) {
        self.discovery_shimmers
            .retain(|_, shimmer| shimmer.is_active_at(now));
    }

    /// Whether any discovery shimmer is still present. Shimmers are
    /// pruned each frame by [`prune_shimmers`](Self::prune_shimmers), so
    /// a non-empty map means at least one is still fading and the loop
    /// should keep ticking.
    pub(crate) fn has_active_shimmers(&self) -> bool { !self.discovery_shimmers.is_empty() }

    // `pending_git_first_commit` and its mutable accessor expose the pending first-commit cache.

    #[cfg(test)]
    pub const fn pending_git_first_commit(&self) -> &HashMap<AbsolutePath, CommitDate> {
        &self.pending_git_first_commit
    }

    pub(crate) const fn pending_git_first_commit_mut(
        &mut self,
    ) -> &mut HashMap<AbsolutePath, CommitDate> {
        &mut self.pending_git_first_commit
    }

    // `metadata_store` and `metadata_store_handle` expose shared `WorkspaceMetadataStore` access.

    pub(crate) const fn metadata_store(&self) -> &Arc<Mutex<WorkspaceMetadataStore>> {
        &self.metadata_store
    }

    /// Clone of the process-wide metadata store handle. Used by scan
    /// dispatchers and async-task spawners that need a `Send` handle
    /// independent of the borrow on `Scan`.
    pub(crate) fn metadata_store_handle(&self) -> Arc<Mutex<WorkspaceMetadataStore>> {
        Arc::clone(&self.metadata_store)
    }

    /// Resolve the owning workspace's `target_directory` for any path
    /// inside a known workspace.
    pub(crate) fn resolve_target_dir(&self, path: &AbsolutePath) -> TargetDirectoryResolution {
        let Ok(store) = self.metadata_store.lock() else {
            return TargetDirectoryResolution::MetadataStorePoisoned;
        };
        match store.resolved_target_dir(path) {
            MetadataTargetDirectory::MetadataUnavailable => {
                TargetDirectoryResolution::MetadataMissing
            },
            MetadataTargetDirectory::Resolved(path) => {
                TargetDirectoryResolution::Resolved(path.clone())
            },
        }
    }

    // `Scan::target_dir_index` indexes workspace target directories.

    pub(crate) const fn priority_fetch_path(&self) -> PriorityFetchHistory<&AbsolutePath> {
        match &self.priority_fetch_path {
            PriorityFetchHistory::NotRequested => PriorityFetchHistory::NotRequested,
            PriorityFetchHistory::LastRequested(path) => PriorityFetchHistory::LastRequested(path),
        }
    }

    pub(crate) fn record_priority_fetch(&mut self, path: AbsolutePath) {
        self.priority_fetch_path = PriorityFetchHistory::LastRequested(path);
    }

    pub(crate) fn reset_priority_fetch_history(&mut self) {
        self.priority_fetch_path = PriorityFetchHistory::NotRequested;
    }

    // Test-only `retry_spawn_mode` and `set_retry_spawn_mode` control retry spawning.

    #[cfg(test)]
    pub const fn retry_spawn_mode(&self) -> RetrySpawnMode { self.retry_spawn_mode }

    #[cfg(test)]
    pub const fn set_retry_spawn_mode(&mut self, mode: RetrySpawnMode) {
        self.retry_spawn_mode = mode;
    }

    /// Does the workspace covering `project_path` need a re-fetch
    /// before the confirm opens? True when the on-disk manifest
    /// fingerprint differs from the stored metadata's fingerprint
    /// (a `.cargo/config.toml` edit, a manifest save, etc.), OR when
    /// no metadata covers `project_path` at all.
    pub(crate) fn should_verify_before_clean(&self, project_path: &AbsolutePath) -> bool {
        let Ok(store) = self.metadata_store.lock() else {
            return false;
        };
        let CheckoutMetadataCoverage::Checkout(checkout_root) =
            store.containing_checkout_root(project_path)
        else {
            // `should_verify_before_clean` needs a cached fingerprint for comparison.
            return true;
        };
        let CachedWorkspaceMetadata::Cached(metadata) = store.get(checkout_root) else {
            return true;
        };
        let Ok(current) = ManifestFingerprint::capture(checkout_root.as_path()) else {
            return false;
        };
        current != metadata.fingerprint
    }

    /// Merge an out-of-tree target walk result into the metadata cache.
    /// Declines when the cached metadata's `target_directory` has since been
    /// redirected — a fresh walk is already in flight under the new dir.
    pub(crate) fn handle_out_of_tree_target_size(
        &self,
        workspace_root: &AbsolutePath,
        target_dir: &AbsolutePath,
        bytes: u64,
    ) {
        let Ok(mut store) = self.metadata_store.lock() else {
            return;
        };
        if store.set_out_of_tree_target_bytes(workspace_root, target_dir, bytes)
            == TargetSizeUpdate::Stale
        {
            tracing::debug!(
                workspace_root = %workspace_root.as_path().display(),
                target_dir = %target_dir.as_path().display(),
                "out_of_tree_target_size_discarded_stale"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;
    use std::time::Instant;

    use super::*;
    use crate::project::CommitDate;

    fn fresh() -> Scan {
        Scan::new(
            ScanState::new(Instant::now()),
            Arc::new(Mutex::new(WorkspaceMetadataStore::new())),
            MetadataRefreshQueue::default(),
        )
    }

    fn abs(p: &str) -> AbsolutePath { AbsolutePath::from(PathBuf::from(p)) }

    #[test]
    fn new_starts_with_zero_generation_and_clean_dirty() {
        let scan = fresh();
        assert_eq!(scan.generation(), 0);
        assert!(scan.discovery_shimmers().is_empty());
        assert!(scan.pending_git_first_commit().is_empty());
        assert_eq!(
            scan.priority_fetch_path(),
            PriorityFetchHistory::NotRequested
        );
    }

    #[test]
    fn bump_generation_increments_monotonically() {
        let mut scan = fresh();
        scan.bump_generation();
        scan.bump_generation();
        assert_eq!(scan.generation(), 2);
    }

    #[test]
    fn priority_fetch_path_round_trip() {
        let mut scan = fresh();
        let p = abs("/tmp/proj");
        scan.record_priority_fetch(p.clone());
        assert_eq!(
            scan.priority_fetch_path(),
            PriorityFetchHistory::LastRequested(&p)
        );
        scan.reset_priority_fetch_history();
        assert_eq!(
            scan.priority_fetch_path(),
            PriorityFetchHistory::NotRequested
        );
    }

    #[test]
    fn discovery_shimmers_independent_of_pending_first_commit() {
        let mut scan = fresh();
        let p = abs("/tmp/proj");
        scan.discovery_shimmers_mut().insert(
            p.clone(),
            DiscoveryShimmer::new(Instant::now(), Duration::from_millis(50)),
        );
        assert!(scan.discovery_shimmers().contains_key(&p));
        assert!(scan.pending_git_first_commit().is_empty());
    }

    #[test]
    fn pending_git_first_commit_round_trip() {
        let mut scan = fresh();
        let p = abs("/tmp/proj");
        scan.pending_git_first_commit_mut()
            .insert(p.clone(), CommitDate::At("abc123".to_string()));
        assert_eq!(
            scan.pending_git_first_commit().get(&p),
            Some(&CommitDate::At("abc123".to_string()))
        );
    }

    #[test]
    fn metadata_store_returns_shared_arc() {
        let scan = fresh();
        let arc1 = Arc::clone(scan.metadata_store());
        let arc2 = Arc::clone(scan.metadata_store());
        assert!(Arc::ptr_eq(&arc1, &arc2));
    }
}
