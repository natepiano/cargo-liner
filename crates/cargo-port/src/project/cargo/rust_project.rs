use std::path::Path;

use super::package;
use super::package::Package;
use super::rust_info::RustInfo;
use super::vendored_package::VendoredPackage;
use super::workspace;
use super::workspace::Workspace;
use crate::lint::LintRuns;
use crate::project::ProjectFields;
use crate::project::ProjectInfo;
use crate::project::git::CheckoutInfo;
use crate::project::git::WorktreeStatus;
use crate::project::info::Visibility;
use crate::project::info::WorktreeHealth;
use crate::project::paths::AbsolutePath;
use crate::project::paths::DisplayPath;
use crate::project::paths::RootDirectoryName;

pub(crate) enum ProjectInfoLookup<T> {
    Unmatched,
    Found(T),
}

impl<T> From<ProjectInfoLookup<T>> for Option<T> {
    fn from(result: ProjectInfoLookup<T>) -> Self {
        match result {
            ProjectInfoLookup::Found(value) => Some(value),
            ProjectInfoLookup::Unmatched => None,
        }
    }
}

pub(crate) enum RustInfoLookup<T> {
    Unavailable,
    Found(T),
}

impl<T> From<RustInfoLookup<T>> for Option<T> {
    fn from(result: RustInfoLookup<T>) -> Self {
        match result {
            RustInfoLookup::Found(value) => Some(value),
            RustInfoLookup::Unavailable => None,
        }
    }
}

pub(crate) enum RustLintOwnership<T> {
    NotOwnedForPath,
    Owned(T),
}

impl<T> From<RustLintOwnership<T>> for Option<T> {
    fn from(result: RustLintOwnership<T>) -> Self {
        match result {
            RustLintOwnership::Owned(value) => Some(value),
            RustLintOwnership::NotOwnedForPath => None,
        }
    }
}

pub(crate) enum VendoredPackageLookup<T> {
    Unmatched,
    Found(T),
}

impl<T> From<VendoredPackageLookup<T>> for Option<T> {
    fn from(result: VendoredPackageLookup<T>) -> Self {
        match result {
            VendoredPackageLookup::Found(value) => Some(value),
            VendoredPackageLookup::Unmatched => None,
        }
    }
}

pub(crate) enum RustProjectLinkage {
    NoPrimaryLink,
    LinkedToPrimary(AbsolutePath),
}

impl From<RustProjectLinkage> for Option<AbsolutePath> {
    fn from(linkage: RustProjectLinkage) -> Self {
        match linkage {
            RustProjectLinkage::NoPrimaryLink => None,
            RustProjectLinkage::LinkedToPrimary(primary) => Some(primary),
        }
    }
}

/// A Rust project — either a workspace or a standalone package.
///
/// Delegation methods forward to the concrete type via 2-arm matches.
/// For kind-specific access (e.g. `.groups()`), match on the variant.
#[derive(Clone)]
pub(crate) enum RustProject {
    Workspace(Workspace),
    Package(Package),
}

impl RustProject {
    pub(crate) fn path(&self) -> &AbsolutePath {
        match self {
            Self::Workspace(ws) => ws.path(),
            Self::Package(pkg) => pkg.path(),
        }
    }

    pub(crate) fn name(&self) -> Option<&str> {
        match self {
            Self::Workspace(ws) => ws.name(),
            Self::Package(pkg) => pkg.name(),
        }
    }

    pub(crate) fn worktree_status(&self) -> &WorktreeStatus {
        match self {
            Self::Workspace(ws) => ws.worktree_status(),
            Self::Package(pkg) => pkg.worktree_status(),
        }
    }

    pub(crate) fn display_path(&self) -> DisplayPath {
        match self {
            Self::Workspace(ws) => ws.display_path(),
            Self::Package(pkg) => pkg.display_path(),
        }
    }

    pub(crate) fn linked_primary_root(&self) -> RustProjectLinkage {
        match self.worktree_status() {
            WorktreeStatus::Linked { primary } => {
                RustProjectLinkage::LinkedToPrimary(primary.clone())
            },
            WorktreeStatus::NotGit | WorktreeStatus::Primary { .. } => {
                RustProjectLinkage::NoPrimaryLink
            },
        }
    }

    pub(crate) fn root_directory_name(&self) -> RootDirectoryName {
        match self {
            Self::Workspace(ws) => ws.root_directory_name(),
            Self::Package(pkg) => pkg.root_directory_name(),
        }
    }

    pub(crate) fn visibility(&self) -> Visibility {
        match self {
            Self::Workspace(ws) => ws.visibility(),
            Self::Package(pkg) => pkg.visibility(),
        }
    }

    pub(crate) fn worktree_health(&self) -> WorktreeHealth {
        match self {
            Self::Workspace(ws) => ws.worktree_health(),
            Self::Package(pkg) => pkg.worktree_health(),
        }
    }

    pub(crate) fn disk_usage_bytes(&self) -> Option<u64> {
        match self {
            Self::Workspace(ws) => ws.disk_usage_bytes(),
            Self::Package(pkg) => pkg.disk_usage_bytes(),
        }
    }

    pub(crate) fn git_info(&self) -> Option<&CheckoutInfo> {
        match self {
            Self::Workspace(ws) => ws.git_info(),
            Self::Package(pkg) => pkg.git_info(),
        }
    }

    pub(crate) const fn rust_info(&self) -> &RustInfo {
        match self {
            Self::Workspace(ws) => &ws.rust,
            Self::Package(pkg) => &pkg.rust,
        }
    }

    pub(crate) const fn rust_info_mut(&mut self) -> &mut RustInfo {
        match self {
            Self::Workspace(ws) => &mut ws.rust,
            Self::Package(pkg) => &mut pkg.rust,
        }
    }

    pub(crate) fn at_path(&self, path: &Path) -> ProjectInfoLookup<&ProjectInfo> {
        match self {
            Self::Workspace(ws) => workspace::info_in_workspace(ws, path),
            Self::Package(pkg) => package::info_in_package(pkg, path),
        }
    }

    pub(crate) fn rust_info_at_path(&self, path: &Path) -> RustInfoLookup<&RustInfo> {
        match self {
            Self::Workspace(ws) => workspace::rust_info_in_workspace(ws, path),
            Self::Package(pkg) => package::rust_info_in_package(pkg, path),
        }
    }

    pub(crate) fn at_path_mut(&mut self, path: &Path) -> ProjectInfoLookup<&mut ProjectInfo> {
        match self {
            Self::Workspace(ws) => workspace::info_in_workspace_mut(ws, path),
            Self::Package(pkg) => package::info_in_package_mut(pkg, path),
        }
    }

    pub(crate) fn rust_info_at_path_mut(&mut self, path: &Path) -> RustInfoLookup<&mut RustInfo> {
        match self {
            Self::Workspace(ws) => workspace::rust_info_in_workspace_mut(ws, path),
            Self::Package(pkg) => package::rust_info_in_package_mut(pkg, path),
        }
    }

    /// Workspace roots and members share `Workspace::rust.lint_runs`.
    /// Only the standalone package root owns `Package::rust.lint_runs`.
    /// A `VendoredPackage` has `ProjectInfo` but no `RustInfo` or `LintRuns`.
    pub(crate) fn lint_at_path(&self, path: &Path) -> RustLintOwnership<&LintRuns> {
        match self {
            Self::Workspace(ws) => workspace::lint_in_workspace(ws, path),
            Self::Package(pkg) => package::lint_in_package(pkg, path),
        }
    }

    pub(crate) fn lint_at_path_mut(&mut self, path: &Path) -> RustLintOwnership<&mut LintRuns> {
        match self {
            Self::Workspace(ws) => workspace::lint_in_workspace_mut(ws, path),
            Self::Package(pkg) => package::lint_in_package_mut(pkg, path),
        }
    }

    pub(crate) fn vendored_at_path(&self, path: &Path) -> VendoredPackageLookup<&VendoredPackage> {
        match self {
            Self::Workspace(ws) => workspace::vendored_in_workspace(ws, path),
            Self::Package(pkg) => package::vendored_in_package(pkg, path),
        }
    }

    pub(crate) fn vendored_at_path_mut(
        &mut self,
        path: &Path,
    ) -> VendoredPackageLookup<&mut VendoredPackage> {
        match self {
            Self::Workspace(ws) => workspace::vendored_in_workspace_mut(ws, path),
            Self::Package(pkg) => package::vendored_in_package_mut(pkg, path),
        }
    }

    pub(crate) fn collect_project_info(&self, out: &mut Vec<(AbsolutePath, ProjectInfo)>) {
        match self {
            Self::Workspace(ws) => workspace::collect_project_info_from_workspace(ws, out),
            Self::Package(pkg) => package::collect_project_info_from_package(pkg, out),
        }
    }
}

impl ProjectFields for RustProject {
    fn path(&self) -> &AbsolutePath { Self::path(self) }

    fn name(&self) -> Option<&str> { Self::name(self) }

    fn visibility(&self) -> Visibility { Self::visibility(self) }

    fn worktree_health(&self) -> WorktreeHealth { Self::worktree_health(self) }

    fn disk_usage_bytes(&self) -> Option<u64> { Self::disk_usage_bytes(self) }

    fn git_info(&self) -> Option<&CheckoutInfo> { Self::git_info(self) }

    fn info(&self) -> &ProjectInfo {
        match self {
            Self::Workspace(ws) => ws.info(),
            Self::Package(pkg) => pkg.info(),
        }
    }

    fn display_path(&self) -> DisplayPath { Self::display_path(self) }

    fn root_directory_name(&self) -> RootDirectoryName { Self::root_directory_name(self) }

    fn worktree_status(&self) -> &WorktreeStatus { Self::worktree_status(self) }

    fn crates_io_name(&self) -> Option<&str> {
        match self {
            Self::Workspace(ws) => ws.crates_io_name(),
            Self::Package(pkg) => pkg.crates_io_name(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_linked_projects_return_a_primary_root() {
        let primary = AbsolutePath::from("/primary");
        let project = RustProject::Package(Package {
            worktree_status: WorktreeStatus::Primary {
                root: primary.clone(),
            },
            ..Package::default()
        });
        assert!(matches!(
            project.linked_primary_root(),
            RustProjectLinkage::NoPrimaryLink
        ));
        let linked = RustProject::Workspace(Workspace {
            worktree_status: WorktreeStatus::Linked {
                primary: primary.clone(),
            },
            ..Workspace::default()
        });
        assert!(
            matches!(linked.linked_primary_root(), RustProjectLinkage::LinkedToPrimary(path) if path == primary)
        );
    }
}
