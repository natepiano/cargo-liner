use std::ops::Deref;
use std::ops::DerefMut;

use super::Cargo;
use super::crates_io_release::CratesIoReleaseState;
use crate::lint::LintRuns;
use crate::project::CratesIoQuery;
use crate::project::ProjectFields;
use crate::project::ProjectInfo;
use crate::project::ProjectName;
use crate::project::git::CheckoutDetection;
use crate::project::git::WorktreeHealth;
use crate::project::git::WorktreeStatus;
use crate::project::paths;
use crate::project::paths::AbsolutePath;
use crate::project::paths::DisplayPath;
use crate::project::paths::PackageLabel;
use crate::project::paths::RootDirectoryName;
use crate::project::visibility::Visibility;

/// Rust-specific project data shared by both `Workspace` and `Package`.
/// Derefs to `ProjectInfo` for uniform metadata access.
#[derive(Clone, Default)]
pub(crate) struct RustInfo {
    pub project_info: ProjectInfo,
    pub cargo:        Cargo,
    pub vendored:     Vec<VendoredPackage>,
    pub lint_runs:    LintRuns,
    pub crates_io:    CratesIoReleaseState,
}

impl RustInfo {
    pub(crate) fn vendored(&self) -> &[VendoredPackage] { &self.vendored }

    pub(crate) const fn vendored_mut(&mut self) -> &mut Vec<VendoredPackage> { &mut self.vendored }
}

impl Deref for RustInfo {
    type Target = ProjectInfo;

    fn deref(&self) -> &ProjectInfo { &self.project_info }
}

impl DerefMut for RustInfo {
    fn deref_mut(&mut self) -> &mut ProjectInfo { &mut self.project_info }
}

#[derive(Clone, Default)]
pub(crate) enum VendoredEntryName<T> {
    #[default]
    Unnamed,
    Named(T),
}

impl VendoredEntryName<String> {
    pub(crate) fn as_deref(&self) -> VendoredEntryName<&str> {
        match self {
            Self::Unnamed => VendoredEntryName::Unnamed,
            Self::Named(name) => VendoredEntryName::Named(name),
        }
    }
}

/// A crate vendored under a parent Rust project.
///
/// Distinct from [`Package`](super::package::Package) because vendored crates do
/// not own lint state and cannot themselves have nested vendored children.
/// Keeping this as its own type makes those invariants structural rather than
/// relying on convention.
#[derive(Clone, Default)]
pub(crate) struct VendoredPackage {
    pub path:            AbsolutePath,
    pub name:            VendoredEntryName<String>,
    pub worktree_status: WorktreeStatus,
    pub project_info:    ProjectInfo,
    pub cargo:           Cargo,
    pub crates_io:       CratesIoReleaseState,
}

impl VendoredPackage {
    pub(crate) fn package_label(&self) -> PackageLabel {
        PackageLabel(match self.name.as_deref() {
            VendoredEntryName::Unnamed => paths::directory_leaf(self.path.as_path()),
            VendoredEntryName::Named(name) => name.to_string(),
        })
    }
}

impl ProjectFields for VendoredPackage {
    fn path(&self) -> &AbsolutePath { &self.path }

    fn name(&self) -> ProjectName<&str> {
        match self.name.as_deref() {
            VendoredEntryName::Unnamed => ProjectName::Unnamed,
            VendoredEntryName::Named(name) => ProjectName::Named(name),
        }
    }

    fn visibility(&self) -> Visibility { self.project_info.visibility }

    fn worktree_health(&self) -> WorktreeHealth { self.project_info.worktree_health }

    fn disk_usage_bytes(&self) -> Option<u64> { self.project_info.disk.total() }

    fn git_info(&self) -> CheckoutDetection<'_> { self.project_info.local_git_state.info() }

    fn info(&self) -> &ProjectInfo { &self.project_info }

    fn display_path(&self) -> DisplayPath { self.path.display_path() }

    fn root_directory_name(&self) -> RootDirectoryName {
        RootDirectoryName(paths::directory_leaf(self.path.as_path()))
    }

    fn worktree_status(&self) -> &WorktreeStatus { &self.worktree_status }

    fn crates_io_name(&self) -> CratesIoQuery<'_> {
        self.cargo.publish_status().crates_io_query(self.name())
    }
}
