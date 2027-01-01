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

#[derive(Clone, Debug)]
pub(crate) enum ManifestDescription {
    Unreported,
    Reported(String),
}

#[derive(Clone, Debug)]
pub(crate) enum ManifestLicense {
    Unreported,
    Reported(String),
}

#[derive(Clone, Debug)]
pub(crate) enum ManifestHomepage {
    Unreported,
    Reported(String),
}

#[derive(Clone, Debug)]
pub(crate) enum ManifestRepository {
    Unreported,
    Reported(String),
}

/// Normalized form of a single package's metadata. Field structure mirrors
/// `cargo_metadata::Package` but keep only the bits the UI and query paths
/// actually need.
#[derive(Clone, Debug)]
pub(crate) struct PackageRecord {
    pub name:          String,
    pub version:       Version,
    pub edition:       String,
    pub description:   ManifestDescription,
    pub license:       ManifestLicense,
    pub homepage:      ManifestHomepage,
    pub repository:    ManifestRepository,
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
            description:   package.description.clone().map_or(
                ManifestDescription::Unreported,
                ManifestDescription::Reported,
            ),
            license:       package
                .license
                .clone()
                .map_or(ManifestLicense::Unreported, ManifestLicense::Reported),
            homepage:      package
                .homepage
                .clone()
                .map_or(ManifestHomepage::Unreported, ManifestHomepage::Reported),
            repository:    package
                .repository
                .clone()
                .map_or(ManifestRepository::Unreported, ManifestRepository::Reported),
            manifest_path: AbsolutePath::from(PathBuf::from(package.manifest_path.as_std_path())),
            targets:       package.targets.iter().map(TargetRecord::from).collect(),
            publish:       PublishPolicy::from(package.publish.as_deref()),
        }
    }
}
