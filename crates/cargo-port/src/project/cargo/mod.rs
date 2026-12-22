#[cfg(test)]
mod constants;
mod crates_io_release;
mod manifest_fingerprint;
mod member_group;
mod package;
mod parse;
mod rust_info;
mod rust_project;
mod vendored_package;
mod workspace;
mod workspace_metadata;
mod workspace_metadata_store;

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::Component;
use std::path::Path;

use cargo_metadata::TargetKind;
pub(crate) use crates_io_release::CratesIoRelease;
pub(crate) use crates_io_release::CratesIoReleaseState;
#[cfg(test)]
pub(crate) use manifest_fingerprint::FINGERPRINT_CAPTURES;
#[cfg(test)]
pub(crate) use manifest_fingerprint::FileStamp;
pub(crate) use manifest_fingerprint::ManifestFingerprint;
pub(crate) use member_group::MemberGroup;
pub(crate) use package::Package;
pub(crate) use parse::CargoParseResult;
pub(crate) use parse::ManifestTargets;
pub(crate) use parse::from_cargo_toml;
pub(crate) use parse::manifest_targets;
pub(crate) use rust_info::RustInfo;
pub(crate) use rust_project::ProjectInfoLookup;
pub(crate) use rust_project::RustInfoLookup;
pub(crate) use rust_project::RustLintOwnership;
pub(crate) use rust_project::RustProject;
pub(crate) use rust_project::RustProjectLinkage;
pub(crate) use rust_project::VendoredPackageLookup;
use serde::Deserialize;
use serde::Serialize;
pub(crate) use vendored_package::VendoredPackage;
pub(crate) use workspace::Workspace;
pub(crate) use workspace_metadata::PackageRecord;
pub(crate) use workspace_metadata::PublishPolicy;
#[cfg(test)]
pub(crate) use workspace_metadata::TargetRecord;
pub(crate) use workspace_metadata::WorkspaceMetadata;
pub(crate) use workspace_metadata_store::CheckoutMetadataCoverage;
pub(crate) use workspace_metadata_store::PackageMetadataLookup;
pub(crate) use workspace_metadata_store::WorkspaceMetadataStore;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ProjectType {
    Workspace,
    Binary,
    Library,
    ProcMacro,
}

impl Display for ProjectType {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Workspace => write!(f, "workspace"),
            Self::Binary => write!(f, "binary"),
            Self::Library => write!(f, "library"),
            Self::ProcMacro => write!(f, "proc-macro"),
        }
    }
}

/// A group of examples in a subdirectory, or root-level examples (empty category).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ExampleGroup {
    /// Subdirectory name, or empty for root-level examples.
    pub category: String,
    pub names:    Vec<String>,
}

/// Whether Cargo metadata says the package can be published.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PublishStatus {
    #[default]
    Publishable,
    NotPublishable,
}

impl PublishStatus {
    const fn is_publishable(self) -> bool { matches!(self, Self::Publishable) }
}

/// `LibraryTargetKind` retains procedural-macro precedence across all Cargo targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LibraryTargetKind {
    Absent,
    Library,
    ProcMacro,
}

/// Shared Cargo fields populated from the `cargo metadata`
/// [`WorkspaceMetadata`].
///
/// Step 3b full retirement: these fields are no longer hand-parsed out
/// of `Cargo.toml`. `library_target_kind` / `binaries` / `examples` / `benches`
/// stay empty until the metadata lands and gets stamped in via
/// `Cargo::apply_package_record`; `publish_status` defaults to publishable so
/// the crates.io scheduler continues firing for named packages
/// pre-metadata (matches pre-retirement behavior; the metadata later
/// marks it not publishable when `publish = false`).
#[derive(Clone, Debug)]
pub(crate) struct Cargo {
    pub library_target_kind: LibraryTargetKind,
    /// Names of the package's bin targets, sorted.
    pub binaries:            Vec<String>,
    pub examples:            Vec<ExampleGroup>,
    pub benches:             Vec<String>,
    pub publish_status:      PublishStatus,
}

impl Cargo {
    /// The package's target types: its library kind first, then `ProjectType::Binary`
    /// when it has a bin target.
    pub(crate) fn types(&self) -> Vec<ProjectType> {
        let library_type = match self.library_target_kind {
            LibraryTargetKind::Absent => None,
            LibraryTargetKind::Library => Some(ProjectType::Library),
            LibraryTargetKind::ProcMacro => Some(ProjectType::ProcMacro),
        };
        let binary_type = (!self.binaries.is_empty()).then_some(ProjectType::Binary);
        library_type.into_iter().chain(binary_type).collect()
    }

    pub(crate) fn binaries(&self) -> &[String] { &self.binaries }

    pub(crate) fn examples(&self) -> &[ExampleGroup] { &self.examples }

    pub(crate) fn benches(&self) -> &[String] { &self.benches }

    pub(crate) fn example_count(&self) -> usize {
        self.examples
            .iter()
            .map(|example_group| example_group.names.len())
            .sum()
    }

    pub(crate) const fn publishable(&self) -> bool { self.publish_status.is_publishable() }

    /// Return the category of an example under the package manifest directory.
    /// `examples/foo.rs` has an empty category.
    /// `examples/2d/foo.rs` has the category `2d`.
    /// `TargetsData::from_package_record` uses the same grouping.
    fn example_category(manifest_dir: Option<&Path>, src_path: &Path) -> String {
        let Some(dir) = manifest_dir else {
            return String::new();
        };
        let Ok(rel) = src_path.strip_prefix(dir) else {
            return String::new();
        };
        let parts: Vec<String> = rel
            .components()
            .filter_map(|component| match component {
                Component::Normal(seg) => Some(seg.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if parts.len() >= 3 {
            parts[1].clone()
        } else {
            String::new()
        }
    }
}

impl Default for Cargo {
    fn default() -> Self {
        Self {
            library_target_kind: LibraryTargetKind::Absent,
            binaries:            Vec::new(),
            examples:            Vec::new(),
            benches:             Vec::new(),
            publish_status:      PublishStatus::Publishable,
        }
    }
}

impl From<&PackageRecord> for Cargo {
    /// Derive a `Cargo` from the authoritative [`PackageRecord`] returned
    /// by `cargo metadata`. Called on every metadata arrival (and on
    /// vendored / workspace-member fan-out) to replace the defaults that
    /// `from_cargo_toml` leaves in place.
    ///
    /// `ProjectType::Workspace` is not derived here — that's a property
    /// of the `[workspace]` table presence, owned by the parse path.
    fn from(package_record: &PackageRecord) -> Self {
        let manifest_dir = package_record.manifest_path.as_path().parent();
        let mut library_target_kind = LibraryTargetKind::Absent;
        let mut binaries: Vec<String> = Vec::new();
        let mut example_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut benches: Vec<String> = Vec::new();

        for target_record in &package_record.targets {
            for target_kind in &target_record.kinds {
                match target_kind {
                    TargetKind::Bin => binaries.push(target_record.name.clone()),
                    TargetKind::Lib
                    | TargetKind::RLib
                    | TargetKind::DyLib
                    | TargetKind::CDyLib
                    | TargetKind::StaticLib => {
                        library_target_kind = match library_target_kind {
                            LibraryTargetKind::Absent | LibraryTargetKind::Library => {
                                LibraryTargetKind::Library
                            },
                            LibraryTargetKind::ProcMacro => LibraryTargetKind::ProcMacro,
                        };
                    },
                    TargetKind::ProcMacro => library_target_kind = LibraryTargetKind::ProcMacro,
                    TargetKind::Example => {
                        let category =
                            Self::example_category(manifest_dir, target_record.src_path.as_path());
                        example_groups
                            .entry(category)
                            .or_default()
                            .push(target_record.name.clone());
                    },
                    TargetKind::Bench => benches.push(target_record.name.clone()),
                    _ => {},
                }
            }
        }

        binaries.sort();

        let mut examples: Vec<ExampleGroup> = example_groups
            .into_iter()
            .map(|(category, mut names)| {
                names.sort();
                ExampleGroup { category, names }
            })
            .collect();
        // `examples.sort_by` puts the empty `ExampleGroup::category` first, then
        // sorts categories alphabetically, preserving the pre-retirement ordering.
        examples.sort_by(|left_example_group, right_example_group| {
            let left_is_root = left_example_group.category.is_empty();
            let right_is_root = right_example_group.category.is_empty();
            match (left_is_root, right_is_root) {
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                _ => left_example_group
                    .category
                    .cmp(&right_example_group.category),
            }
        });
        benches.sort();

        let publish_status = if matches!(package_record.publish, PublishPolicy::Never) {
            PublishStatus::NotPublishable
        } else {
            PublishStatus::Publishable
        };

        Self {
            library_target_kind,
            binaries,
            examples,
            benches,
            publish_status,
        }
    }
}
