//! Typed cache of `cargo metadata` output, keyed by checkout root.
//!
//! Holds one [`WorkspaceMetadata`] per detected workspace. Defines
//! the structure and read-side access for the `cargo_metadata`
//! integration.

use std::collections::HashMap;
use std::path::Path;

use super::workspace_metadata::PackageRecord;
use super::workspace_metadata::WorkspaceMetadata;
use crate::constants::CARGO_TOML;
use crate::project::AbsolutePath;
use crate::scan::DiskUsageMeasurements;
use crate::scan::MetadataRefreshQueue;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum TargetSizeUpdate {
    Applied,
    Stale,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum DispatchFreshness {
    Current,
    Stale,
}

pub(crate) enum CheckoutMetadataCoverage<T> {
    Uncovered,
    Checkout(T),
}

pub(crate) enum PackageMetadataLookup<T> {
    NoCachedCheckout,
    PackageMissingFromCachedMetadata,
    Found(T),
}

/// Process-wide cache of `cargo metadata` results, keyed by checkout root.
///
/// Populated by [`BackgroundMsg::CargoMetadata`](crate::scan::BackgroundMsg)
/// arrivals. Callers that want read-only access should go through
/// `App::resolve_metadata` / `App::resolve_target_dir` rather than touching
/// this type directly.
#[derive(Debug, Default)]
pub(crate) struct WorkspaceMetadataStore {
    /// `DiskUsageMeasurements` shares disk indexes between startup scans and watcher updates.
    pub(crate) disk_usage:         DiskUsageMeasurements,
    by_checkout_root:              HashMap<AbsolutePath, WorkspaceMetadata>,
    /// Latest dispatch stamp for each checkout. The process-wide sequence
    /// prevents a removed and recreated checkout from accepting old replies.
    pub dispatch_generations:      HashMap<AbsolutePath, u64>,
    latest_dispatch:               u64,
    pub(crate) metadata_refreshes: MetadataRefreshQueue,
}

impl WorkspaceMetadataStore {
    pub(crate) fn new() -> Self { Self::default() }

    pub(crate) fn retain_checkouts(&mut self, mut is_active: impl FnMut(&AbsolutePath) -> bool) {
        self.by_checkout_root.retain(|root, _| is_active(root));
        self.dispatch_generations.retain(|root, _| is_active(root));
    }

    pub(crate) fn remove_checkout(&mut self, root: &AbsolutePath) {
        self.by_checkout_root.remove(root);
        self.dispatch_generations.remove(root);
    }

    /// Look up the metadata keyed by `checkout_root`.
    pub(crate) fn get(&self, checkout_root: &AbsolutePath) -> Option<&WorkspaceMetadata> {
        self.by_checkout_root.get(checkout_root)
    }

    /// Walk `path`'s ancestors and return the first checkout root with metadata.
    /// Enables callers to resolve `target_directory` from any path inside a
    /// known checkout without locating the checkout root themselves.
    pub(crate) fn containing_checkout_root(
        &self,
        path: &AbsolutePath,
    ) -> CheckoutMetadataCoverage<&AbsolutePath> {
        let mut cursor: Option<&Path> = Some(path.as_path());
        while let Some(p) = cursor {
            if let Some((root, _)) = self
                .by_checkout_root
                .iter()
                .find(|(root, _)| root.as_path() == p)
            {
                return CheckoutMetadataCoverage::Checkout(root);
            }
            cursor = p.parent();
        }
        CheckoutMetadataCoverage::Uncovered
    }

    /// Resolve the owning checkout's `target_directory` for any `path`
    /// inside a known checkout. Returns `None` when no metadata covers
    /// `path` yet; callers should fall back to `<project_root>/target`.
    /// This is the lock-free core of `App::resolve_target_dir`.
    pub(crate) fn resolved_target_dir(&self, path: &AbsolutePath) -> Option<&AbsolutePath> {
        let CheckoutMetadataCoverage::Checkout(checkout_root) = self.containing_checkout_root(path)
        else {
            return None;
        };
        self.by_checkout_root
            .get(checkout_root)
            .map(|workspace_metadata| &workspace_metadata.target_directory)
    }

    /// Find the record for the manifest at `path/Cargo.toml`.
    /// A cached checkout can lack a record until Cargo metadata refreshes.
    pub(crate) fn package_for_path(
        &self,
        path: &AbsolutePath,
    ) -> PackageMetadataLookup<&PackageRecord> {
        let CheckoutMetadataCoverage::Checkout(checkout_root) = self.containing_checkout_root(path)
        else {
            return PackageMetadataLookup::NoCachedCheckout;
        };
        let Some(workspace_metadata) = self.by_checkout_root.get(checkout_root) else {
            return PackageMetadataLookup::NoCachedCheckout;
        };
        let expected_manifest = path.as_path().join(CARGO_TOML);
        workspace_metadata
            .packages
            .values()
            .find(|package| package.manifest_path.as_path() == expected_manifest)
            .map_or(
                PackageMetadataLookup::PackageMissingFromCachedMetadata,
                PackageMetadataLookup::Found,
            )
    }

    /// Insert or replace the metadata for `declared_checkout_root`.
    pub(crate) fn upsert(&mut self, workspace_metadata: WorkspaceMetadata) {
        self.by_checkout_root.insert(
            workspace_metadata.declared_checkout_root.clone(),
            workspace_metadata,
        );
    }

    /// Stamp the cached out-of-tree target size onto an existing metadata
    /// entry. No-op when `checkout_root` has no metadata (it may have
    /// been replaced between dispatch and arrival) or when the entry's
    /// current `target_directory` no longer matches `target_dir` (a follow-
    /// up `cargo metadata` redirected the target before the walk landed).
    pub(crate) fn set_out_of_tree_target_bytes(
        &mut self,
        checkout_root: &AbsolutePath,
        target_dir: &AbsolutePath,
        bytes: u64,
    ) -> TargetSizeUpdate {
        let Some(workspace_metadata) = self.by_checkout_root.get_mut(checkout_root) else {
            return TargetSizeUpdate::Stale;
        };
        if workspace_metadata.target_directory != *target_dir {
            return TargetSizeUpdate::Stale;
        }
        workspace_metadata.out_of_tree_target_bytes = Some(bytes);
        TargetSizeUpdate::Applied
    }

    /// Bump the dispatch generation for `workspace_root` and return the new
    /// value. Callers should stamp the spawned work with this value and use
    /// [`Self::dispatch_freshness`] at merge time.
    pub(crate) fn next_generation(&mut self, workspace_root: &AbsolutePath) -> u64 {
        self.latest_dispatch = self.latest_dispatch.saturating_add(1);
        self.dispatch_generations
            .insert(workspace_root.clone(), self.latest_dispatch);
        self.latest_dispatch
    }

    /// Return [`DispatchFreshness::Current`] when `generation` matches the latest dispatch for
    /// `workspace_root`. Discard stale arrivals.
    pub(crate) fn dispatch_freshness(
        &self,
        workspace_root: &AbsolutePath,
        generation: u64,
    ) -> DispatchFreshness {
        if self.dispatch_generations.get(workspace_root).copied() == Some(generation) {
            DispatchFreshness::Current
        } else {
            DispatchFreshness::Stale
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use cargo_metadata::PackageId;
    use cargo_metadata::semver::Version;

    use super::*;
    use crate::project::FileStamp;
    use crate::project::ManifestFingerprint;
    use crate::project::PublishPolicy;

    #[test]
    fn next_generation_is_strictly_monotonic() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let g1 = store.next_generation(&root);
        let g2 = store.next_generation(&root);
        let g3 = store.next_generation(&root);
        assert!(g1 < g2 && g2 < g3);
    }

    #[test]
    fn dispatch_freshness_rejects_stale_stamps() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let gen_a = store.next_generation(&root);
        assert_eq!(
            store.dispatch_freshness(&root, gen_a),
            DispatchFreshness::Current
        );
        let _ = store.next_generation(&root);
        assert_eq!(
            store.dispatch_freshness(&root, gen_a),
            DispatchFreshness::Stale,
            "older generation no longer current after a new dispatch"
        );
    }

    fn fake_metadata(
        checkout_root: AbsolutePath,
        target_directory: AbsolutePath,
    ) -> WorkspaceMetadata {
        WorkspaceMetadata {
            declared_checkout_root: checkout_root,
            target_directory,
            packages: std::collections::HashMap::new(),
            fingerprint: ManifestFingerprint {
                manifest:       FileStamp {
                    content_hash: [0_u8; 32],
                },
                lockfile:       None,
                rust_toolchain: None,
                configs:        BTreeMap::new(),
            },
            out_of_tree_target_bytes: None,
        }
    }

    #[test]
    fn resolved_target_dir_is_none_without_metadata() {
        let store = WorkspaceMetadataStore::new();
        let path = AbsolutePath::from(PathBuf::from("/ws/src/lib.rs"));
        assert!(
            store.resolved_target_dir(&path).is_none(),
            "no metadata → None; callers fall back to <project>/target"
        );
    }

    #[test]
    fn resolved_target_dir_returns_target_for_checkout_root() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let target = AbsolutePath::from(PathBuf::from("/tmp/out-of-tree-target"));
        store.upsert(fake_metadata(root.clone(), target.clone()));

        assert_eq!(
            store.resolved_target_dir(&root).cloned(),
            Some(target),
            "exact-match checkout root resolves its own target_directory"
        );
    }

    #[test]
    fn resolved_target_dir_walks_ancestors_from_member_or_worktree_paths() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let target = AbsolutePath::from(PathBuf::from("/tmp/out-of-tree-target"));
        store.upsert(fake_metadata(root, target.clone()));

        let member = AbsolutePath::from(PathBuf::from("/ws/crates/core/src/lib.rs"));
        assert_eq!(
            store.resolved_target_dir(&member).cloned(),
            Some(target),
            "member paths resolve via ancestor walk up to the checkout root"
        );
    }

    fn fake_package_record(name: &str, manifest_path: AbsolutePath) -> (PackageId, PackageRecord) {
        let id = PackageId {
            repr: format!("{name}-test-id"),
        };
        let record = PackageRecord {
            name: name.into(),
            version: Version::new(0, 1, 0),
            edition: "2021".into(),
            description: None,
            license: Some("MIT".into()),
            homepage: None,
            repository: Some(format!("https://example.test/{name}")),
            manifest_path,
            targets: Vec::new(),
            publish: PublishPolicy::Any,
        };
        (id, record)
    }

    #[test]
    fn package_for_path_reports_missing_checkout_metadata() {
        let store = WorkspaceMetadataStore::new();
        let path = AbsolutePath::from(PathBuf::from("/ws"));
        assert!(matches!(
            store.package_for_path(&path),
            PackageMetadataLookup::NoCachedCheckout,
        ));
    }

    #[test]
    fn package_for_path_matches_standalone_package_at_its_root() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let target = AbsolutePath::from(PathBuf::from("/ws/target"));
        let mut snap = fake_metadata(root.clone(), target);
        let (pkg_id, pkg) =
            fake_package_record("demo", AbsolutePath::from(PathBuf::from("/ws/Cargo.toml")));
        snap.packages.insert(pkg_id, pkg);
        store.upsert(snap);

        assert!(matches!(
            store.package_for_path(&root),
            PackageMetadataLookup::Found(record)
                if record.name == "demo" && record.license.as_deref() == Some("MIT"),
        ));
    }

    #[test]
    fn package_for_path_matches_workspace_member() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let target = AbsolutePath::from(PathBuf::from("/ws/target"));
        let mut snap = fake_metadata(root, target);
        let member_root = AbsolutePath::from(PathBuf::from("/ws/crates/core"));
        let (pkg_id, pkg) = fake_package_record(
            "core",
            AbsolutePath::from(PathBuf::from("/ws/crates/core/Cargo.toml")),
        );
        snap.packages.insert(pkg_id, pkg);
        store.upsert(snap);

        assert!(matches!(
            store.package_for_path(&member_root),
            PackageMetadataLookup::Found(record) if record.name == "core",
        ));
    }

    #[test]
    fn package_for_path_reports_missing_package_in_cached_checkout() {
        // A new manifest can exist before `WorkspaceMetadata` includes its package.
        // `package_for_path` distinguishes this case from a checkout without metadata.
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let target = AbsolutePath::from(PathBuf::from("/ws/target"));
        store.upsert(fake_metadata(root, target));
        let phantom_member = AbsolutePath::from(PathBuf::from("/ws/crates/never"));
        assert!(matches!(
            store.package_for_path(&phantom_member),
            PackageMetadataLookup::PackageMissingFromCachedMetadata,
        ));
    }

    #[test]
    fn set_out_of_tree_target_bytes_stamps_matching_metadata() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let target = AbsolutePath::from(PathBuf::from("/elsewhere/target"));
        store.upsert(fake_metadata(root.clone(), target.clone()));

        let target_size_update = store.set_out_of_tree_target_bytes(&root, &target, 42_000);
        assert_eq!(
            target_size_update,
            TargetSizeUpdate::Applied,
            "matching target_directory accepts the stamp"
        );
        assert_eq!(
            store.get(&root).and_then(|s| s.out_of_tree_target_bytes),
            Some(42_000)
        );
    }

    #[test]
    fn set_out_of_tree_target_bytes_declines_stale_target_dir() {
        // `store.upsert` installs `current_target` between the `stale_target` walk's
        // dispatch and arrival; `set_out_of_tree_target_bytes` must reject that
        // walk so old measurements cannot overwrite the new metadata.
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let stale_target = AbsolutePath::from(PathBuf::from("/old/target"));
        let current_target = AbsolutePath::from(PathBuf::from("/new/target"));
        store.upsert(fake_metadata(root.clone(), current_target));

        let target_size_update = store.set_out_of_tree_target_bytes(&root, &stale_target, 999);
        assert_eq!(
            target_size_update,
            TargetSizeUpdate::Stale,
            "A new walk is in progress for the current target directory. Ignore the stale result."
        );
        assert!(
            store
                .get(&root)
                .and_then(|s| s.out_of_tree_target_bytes)
                .is_none()
        );
    }

    #[test]
    fn set_out_of_tree_target_bytes_noop_without_metadata() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let target = AbsolutePath::from(PathBuf::from("/elsewhere/target"));
        let target_size_update = store.set_out_of_tree_target_bytes(&root, &target, 1);
        assert_eq!(
            target_size_update,
            TargetSizeUpdate::Stale,
            "No metadata exists for this checkout."
        );
    }
}
