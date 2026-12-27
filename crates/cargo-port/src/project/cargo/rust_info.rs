use std::ops::Deref;
use std::ops::DerefMut;

use super::Cargo;
use super::PublishStatus;
use super::crates_io_release::CratesIoReleaseState;
use super::rust_project::RustProject;
use crate::lint::LintRuns;
use crate::project::ProjectFields;
use crate::project::ProjectInfo;
use crate::project::RootItem;
use crate::project::git::CheckoutInfo;
use crate::project::git::WorktreeHealth;
use crate::project::git::WorktreeStatus;
use crate::project::paths;
use crate::project::paths::AbsolutePath;
use crate::project::paths::DisplayPath;
use crate::project::paths::PackageLabel;
use crate::project::paths::RootDirectoryName;
use crate::project::status::Visibility;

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

/// A crate vendored under a parent Rust project.
///
/// Distinct from [`Package`](super::package::Package) because vendored crates do
/// not own lint state and cannot themselves have nested vendored children.
/// Keeping this as its own type makes those invariants structural rather than
/// relying on convention.
#[derive(Clone, Default)]
pub(crate) struct VendoredPackage {
    pub path:            AbsolutePath,
    pub name:            Option<String>,
    pub worktree_status: WorktreeStatus,
    pub project_info:    ProjectInfo,
    pub cargo:           Cargo,
    pub crates_io:       CratesIoReleaseState,
}

impl VendoredPackage {
    pub(crate) fn package_label(&self) -> PackageLabel {
        PackageLabel(self.name.as_deref().map_or_else(
            || paths::directory_leaf(self.path.as_path()),
            str::to_string,
        ))
    }
}

impl ProjectFields for VendoredPackage {
    fn path(&self) -> &AbsolutePath { &self.path }

    fn name(&self) -> Option<&str> { self.name.as_deref() }

    fn visibility(&self) -> Visibility { self.project_info.visibility }

    fn worktree_health(&self) -> WorktreeHealth { self.project_info.worktree_health }

    fn disk_usage_bytes(&self) -> Option<u64> { self.project_info.disk.total() }

    fn git_info(&self) -> Option<&CheckoutInfo> { self.project_info.local_git_state.info() }

    fn info(&self) -> &ProjectInfo { &self.project_info }

    fn display_path(&self) -> DisplayPath { self.path.display_path() }

    fn root_directory_name(&self) -> RootDirectoryName {
        RootDirectoryName(paths::directory_leaf(self.path.as_path()))
    }

    fn worktree_status(&self) -> &WorktreeStatus { &self.worktree_status }

    fn crates_io_name(&self) -> Option<&str> {
        match self.cargo.publish_status() {
            PublishStatus::Publishable => self.name.as_deref(),
            PublishStatus::NotPublishable => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct CannotVendorWorktreeGroup;

impl TryFrom<&RootItem> for VendoredPackage {
    type Error = CannotVendorWorktreeGroup;

    fn try_from(root_item: &RootItem) -> Result<Self, Self::Error> {
        match root_item {
            RootItem::Rust(RustProject::Package(package)) => Ok(Self {
                path:            package.path.clone(),
                name:            package.name().map(String::from),
                worktree_status: package.worktree_status.clone(),
                project_info:    package.rust.project_info.clone(),
                cargo:           package.rust.cargo.clone(),
                crates_io:       package.rust.crates_io.clone(),
            }),
            RootItem::Rust(RustProject::Workspace(workspace)) => Ok(Self {
                path: workspace.path().clone(),
                name: workspace.name().map(String::from),
                worktree_status: workspace.worktree_status().clone(),
                cargo: workspace.cargo.clone(),
                ..Self::default()
            }),
            RootItem::NonRust(project) => Ok(Self {
                path: project.path().clone(),
                name: project.name().map(String::from),
                ..Self::default()
            }),
            RootItem::Worktrees(_) => Err(CannotVendorWorktreeGroup),
        }
    }
}
