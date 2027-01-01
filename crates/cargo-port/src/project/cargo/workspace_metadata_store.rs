//! Typed cache of `cargo metadata` output, keyed by checkout root.
//!
//! Holds one [`WorkspaceMetadata`] per detected workspace. Defines
//! the structure and read-side access for the `cargo_metadata`
//! integration.

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;

use cargo_metadata::Metadata;
use cargo_metadata::PackageId;

use super::dispatch_generations::DispatchFreshness;
use super::dispatch_generations::DispatchGenerations;
use super::manifest_fingerprint::ManifestFingerprint;
use super::package_record::PackageRecord;
use crate::constants::CARGO_TOML;
use crate::project::AbsolutePath;
use crate::scan::DiskUsageMeasurements;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum TargetSizeUpdate {
    Applied,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetSizeMeasurement {
    InTreeTarget,
    AwaitingExternalWalk,
    Measured(u64),
}

impl TargetSizeMeasurement {
    pub(crate) fn initial(
        target_directory: &AbsolutePath,
        declared_checkout_root: &AbsolutePath,
    ) -> Self {
        if target_directory
            .as_path()
            .starts_with(declared_checkout_root.as_path())
        {
            Self::InTreeTarget
        } else {
            Self::AwaitingExternalWalk
        }
    }
}

/// A single workspace's resolved `cargo metadata` output.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceMetadata {
    /// Dispatch root used as the stable metadata-store key and checkout owner.
    pub declared_checkout_root:   AbsolutePath,
    pub target_directory:         AbsolutePath,
    pub packages:                 HashMap<PackageId, PackageRecord>,
    pub fingerprint:              ManifestFingerprint,
    /// Byte size of `target_directory` when it lives *outside*
    /// `declared_checkout_root` (a sharer — e.g. redirected by
    /// `CARGO_TARGET_DIR` or an ancestor `.cargo/config.toml`).
    /// `InTreeTarget` means that `target_directory` is at or below `declared_checkout_root`.
    /// The scan counts only paths with a `target` component in `in_project_target`.
    /// For external targets, `Scan::handle_out_of_tree_target_size` passes
    /// `workspace_root`, `target_dir`, and `bytes` to
    /// `WorkspaceMetadataStore::set_out_of_tree_target_bytes`.
    pub out_of_tree_target_bytes: TargetSizeMeasurement,
}

impl WorkspaceMetadata {
    pub(crate) fn from_cargo_metadata(
        declared_checkout_root: AbsolutePath,
        metadata: &Metadata,
        fingerprint: ManifestFingerprint,
    ) -> Self {
        let target_directory =
            AbsolutePath::from(PathBuf::from(metadata.target_directory.as_std_path()));
        let packages = metadata
            .packages
            .iter()
            .map(|package| (package.id.clone(), PackageRecord::from(package)))
            .collect();
        Self {
            out_of_tree_target_bytes: TargetSizeMeasurement::initial(
                &target_directory,
                &declared_checkout_root,
            ),
            declared_checkout_root,
            target_directory,
            packages,
            fingerprint,
        }
    }

    /// Ignore the size if `target_directory` differs from `target_dir`.
    /// A later `cargo metadata` run may have redirected the target before the walk finished.
    fn set_out_of_tree_target_bytes(
        &mut self,
        target_dir: &AbsolutePath,
        bytes: u64,
    ) -> TargetSizeUpdate {
        if self.target_directory != *target_dir {
            return TargetSizeUpdate::Stale;
        }
        self.out_of_tree_target_bytes = TargetSizeMeasurement::Measured(bytes);
        TargetSizeUpdate::Applied
    }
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

pub(crate) enum CachedWorkspaceMetadata<T> {
    NotCached,
    Cached(T),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MetadataTargetDirectory<T> {
    MetadataUnavailable,
    Resolved(T),
}

/// Process-wide cache of `cargo metadata` results, keyed by checkout root.
///
/// `BackgroundMsg::CargoMetadata` supplies the entries.
/// Read packages through `WorkspaceMetadataStore::package_for_path` and target
/// directories through `Scan::resolve_target_dir` to keep cache access in one place.
#[derive(Debug, Default)]
pub(crate) struct WorkspaceMetadataStore {
    /// `DiskUsageMeasurements` shares disk indexes between startup scans and watcher updates.
    pub(crate) disk_usage:    DiskUsageMeasurements,
    by_checkout_root:         HashMap<AbsolutePath, WorkspaceMetadata>,
    pub dispatch_generations: DispatchGenerations,
}

impl WorkspaceMetadataStore {
    pub(crate) fn new() -> Self { Self::default() }

    pub(crate) fn retain_checkouts(&mut self, mut is_active: impl FnMut(&AbsolutePath) -> bool) {
        self.by_checkout_root.retain(|root, _| is_active(root));
        self.dispatch_generations.retain_checkouts(is_active);
    }

    pub(crate) fn remove_checkout(&mut self, root: &AbsolutePath) {
        self.by_checkout_root.remove(root);
        self.dispatch_generations.remove_checkout(root);
    }

    /// Look up the metadata keyed by `checkout_root`.
    pub(crate) fn get(
        &self,
        checkout_root: &AbsolutePath,
    ) -> CachedWorkspaceMetadata<&WorkspaceMetadata> {
        self.by_checkout_root.get(checkout_root).map_or(
            CachedWorkspaceMetadata::NotCached,
            CachedWorkspaceMetadata::Cached,
        )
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
    /// inside a known checkout. Returns `MetadataUnavailable` when no metadata covers
    /// `path` yet; callers should fall back to `<project_root>/target`.
    /// `Scan::resolve_target_dir` holds the store lock during this lookup.
    pub(crate) fn resolved_target_dir(
        &self,
        path: &AbsolutePath,
    ) -> MetadataTargetDirectory<&AbsolutePath> {
        let CheckoutMetadataCoverage::Checkout(root) = self.containing_checkout_root(path) else {
            return MetadataTargetDirectory::MetadataUnavailable;
        };
        match self.get(root) {
            CachedWorkspaceMetadata::NotCached => MetadataTargetDirectory::MetadataUnavailable,
            CachedWorkspaceMetadata::Cached(entry) => {
                MetadataTargetDirectory::Resolved(&entry.target_directory)
            },
        }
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

    /// Update the cached out-of-tree target size for `checkout_root`.
    /// Return `TargetSizeUpdate::Stale` if the checkout has no metadata.
    /// Another checkout may have replaced it between dispatch and arrival.
    pub(crate) fn set_out_of_tree_target_bytes(
        &mut self,
        checkout_root: &AbsolutePath,
        target_dir: &AbsolutePath,
        bytes: u64,
    ) -> TargetSizeUpdate {
        let Some(workspace_metadata) = self.by_checkout_root.get_mut(checkout_root) else {
            return TargetSizeUpdate::Stale;
        };
        workspace_metadata.set_out_of_tree_target_bytes(target_dir, bytes)
    }

    pub(crate) fn next_generation(&mut self, workspace_root: &AbsolutePath) -> u64 {
        self.dispatch_generations.next_generation(workspace_root)
    }

    pub(crate) fn dispatch_freshness(
        &self,
        workspace_root: &AbsolutePath,
        generation: u64,
    ) -> DispatchFreshness {
        self.dispatch_generations
            .dispatch_freshness(workspace_root, generation)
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
    use crate::project::ManifestDescription;
    use crate::project::ManifestFingerprint;
    use crate::project::ManifestHomepage;
    use crate::project::ManifestLicense;
    use crate::project::ManifestRepository;
    use crate::project::PublishPolicy;

    fn fake_metadata(
        checkout_root: AbsolutePath,
        target_directory: AbsolutePath,
    ) -> WorkspaceMetadata {
        WorkspaceMetadata {
            out_of_tree_target_bytes: TargetSizeMeasurement::initial(
                &target_directory,
                &checkout_root,
            ),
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
        }
    }

    #[test]
    fn resolved_target_dir_is_unavailable_without_metadata() {
        let store = WorkspaceMetadataStore::new();
        let path = AbsolutePath::from(PathBuf::from("/ws/src/lib.rs"));
        assert_eq!(
            store.resolved_target_dir(&path),
            MetadataTargetDirectory::MetadataUnavailable,
            "no metadata → MetadataUnavailable; callers fall back to <project>/target"
        );
    }

    #[test]
    fn resolved_target_dir_returns_target_for_checkout_root() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let target = AbsolutePath::from(PathBuf::from("/tmp/out-of-tree-target"));
        store.upsert(fake_metadata(root.clone(), target.clone()));

        assert_eq!(
            store.resolved_target_dir(&root),
            MetadataTargetDirectory::Resolved(&target),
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
            store.resolved_target_dir(&member),
            MetadataTargetDirectory::Resolved(&target),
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
            description: ManifestDescription::Unreported,
            license: ManifestLicense::Reported("MIT".into()),
            homepage: ManifestHomepage::Unreported,
            repository: ManifestRepository::Reported(format!("https://example.test/{name}")),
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
                if record.name == "demo" && matches!(&record.license, ManifestLicense::Reported(license) if license == "MIT"),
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
        assert!(matches!(
            store.get(&root),
            CachedWorkspaceMetadata::Cached(metadata)
                if metadata.out_of_tree_target_bytes == TargetSizeMeasurement::Measured(42_000)
        ));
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
        assert!(matches!(
            store.get(&root),
            CachedWorkspaceMetadata::Cached(metadata)
                if metadata.out_of_tree_target_bytes == TargetSizeMeasurement::AwaitingExternalWalk
        ));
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
