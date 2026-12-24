use std::collections::HashMap;
use std::path::PathBuf;

use cargo_metadata::Metadata;
use cargo_metadata::Package;
use cargo_metadata::PackageId;
use cargo_metadata::Target;
use cargo_metadata::TargetKind;
use cargo_metadata::semver::Version;

use super::manifest_fingerprint::ManifestFingerprint;
use crate::project::AbsolutePath;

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
