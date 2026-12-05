//! Typed cache of `cargo metadata` output, keyed by checkout root.
//!
//! Holds one [`WorkspaceMetadata`] per detected workspace. Defines
//! the structure and read-side access for the `cargo_metadata`
//! integration.

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;

use cargo_metadata::Metadata;
use cargo_metadata::Package;
use cargo_metadata::PackageId;
use cargo_metadata::Target;
use cargo_metadata::TargetKind;
use cargo_metadata::semver::Version;

use super::manifest_fingerprint::ManifestFingerprint;
use crate::constants::CARGO_TOML;
use crate::project::AbsolutePath;
use crate::scan::DiskUsageMeasurements;
use crate::scan::MetadataRefreshQueue;

/// A single build target (bin, lib, example, test, bench, proc-macro, …).
#[derive(Clone, Debug)]
pub(crate) struct TargetRecord {
    pub name:              String,
    pub kinds:             Vec<TargetKind>,
    pub src_path:          AbsolutePath,
    /// Cargo `required-features` for this target. Passed as `--features`
    /// when running so a target gated behind non-default features (e.g. an
    /// example with `required-features = ["fit_overlay"]`) launches without
    /// the user having to enable them by hand.
    pub required_features: Vec<String>,
}

impl From<&Target> for TargetRecord {
    fn from(target: &Target) -> Self {
        Self {
            name:              target.name.clone(),
            kinds:             target.kind.clone(),
            src_path:          AbsolutePath::from(PathBuf::from(target.src_path.as_std_path())),
            required_features: target.required_features.clone(),
        }
    }
}

/// Publish policy, normalized from `Cargo.toml`'s `publish` field. Cargo
/// encodes three states: any-registry (omitted), never (`publish = false`),
/// and allowlisted (`publish = ["crates-io", ...]`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PublishPolicy {
    Any,
    Never,
    Registries(Vec<String>),
}

impl PublishPolicy {
    /// Construct from `cargo_metadata::Package::publish` — `None` means any
    /// registry, `Some(empty)` is the canonical `publish = false`, and a
    /// non-empty list is an allowlist.
    pub(crate) fn from_cargo_publish(raw: Option<&[String]>) -> Self {
        match raw {
            None => Self::Any,
            Some([]) => Self::Never,
            Some(list) => Self::Registries(list.to_vec()),
        }
    }
}

/// Normalized form of a single package's metadata. Field structure mirrors
/// `cargo_metadata::Package` but keep only the bits the UI and query paths
/// actually need.
#[derive(Clone, Debug)]
pub(crate) struct PackageRecord {
    pub name:          String,
    pub version:       Version,
    pub edition:       String,
    pub description:   Option<String>,
    pub license:       Option<String>,
    pub homepage:      Option<String>,
    pub repository:    Option<String>,
    pub manifest_path: AbsolutePath,
    pub targets:       Vec<TargetRecord>,
    pub publish:       PublishPolicy,
}

impl From<&Package> for PackageRecord {
    fn from(package: &Package) -> Self {
        Self {
            name:          package.name.to_string(),
            version:       package.version.clone(),
            edition:       package.edition.to_string(),
            description:   package.description.clone(),
            license:       package.license.clone(),
            homepage:      package.homepage.clone(),
            repository:    package.repository.clone(),
            manifest_path: AbsolutePath::from(PathBuf::from(package.manifest_path.as_std_path())),
            targets:       package.targets.iter().map(TargetRecord::from).collect(),
            publish:       PublishPolicy::from_cargo_publish(package.publish.as_deref()),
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
    /// `None` for in-tree targets (the scan walker's
    /// `in_project_target` covers those) and until the
    /// out-of-tree walk has reported back. Populated by
    /// [`crate::scan::BackgroundMsg::OutOfTreeTargetSize`] arrivals
    /// via `WorkspaceMetadataStore::set_out_of_tree_target_bytes`.
    pub out_of_tree_target_bytes: Option<u64>,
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
            declared_checkout_root,
            target_directory,
            packages,
            fingerprint,
            out_of_tree_target_bytes: None,
        }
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
    ) -> bool {
        let Some(workspace_metadata) = self.by_checkout_root.get_mut(checkout_root) else {
            return false;
        };
        if workspace_metadata.target_directory != *target_dir {
            return false;
        }
        workspace_metadata.out_of_tree_target_bytes = Some(bytes);
        true
    }

    /// Bump the dispatch generation for `workspace_root` and return the new
    /// value. Callers should stamp the spawned work with this value and use
    /// [`Self::is_current_generation`] at merge time.
    pub(crate) fn next_generation(&mut self, workspace_root: &AbsolutePath) -> u64 {
        self.latest_dispatch = self.latest_dispatch.saturating_add(1);
        self.dispatch_generations
            .insert(workspace_root.clone(), self.latest_dispatch);
        self.latest_dispatch
    }

    /// `true` when the captured `generation` still matches the latest
    /// dispatch for `workspace_root`. Arrivals that fail this check are
    /// stale and should be discarded.
    pub(crate) fn is_current_generation(
        &self,
        workspace_root: &AbsolutePath,
        generation: u64,
    ) -> bool {
        self.dispatch_generations.get(workspace_root).copied() == Some(generation)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::project::FileStamp;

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
    fn is_current_generation_rejects_stale_stamps() {
        let mut store = WorkspaceMetadataStore::new();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let gen_a = store.next_generation(&root);
        assert!(store.is_current_generation(&root, gen_a));
        let _ = store.next_generation(&root);
        assert!(
            !store.is_current_generation(&root, gen_a),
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

        let applied = store.set_out_of_tree_target_bytes(&root, &target, 42_000);
        assert!(applied, "matching target_directory accepts the stamp");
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

        let applied = store.set_out_of_tree_target_bytes(&root, &stale_target, 999);
        assert!(
            !applied,
            "stale target_dir is discarded; a fresh walk is already in flight"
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
        let applied = store.set_out_of_tree_target_bytes(&root, &target, 1);
        assert!(!applied, "no metadata → nothing to stamp");
    }
}
