use std::path::PathBuf;

use cargo_metadata::Package;
use cargo_metadata::Target;
use cargo_metadata::TargetKind;
use cargo_metadata::semver::Version;

use super::publish_status::PublishPolicy;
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
            publish:       PublishPolicy::from(package.publish.as_deref()),
        }
    }
}
