use std::path::Path;

use super::package::Package;
use super::rust_info::RustInfo;
use super::rust_info::VendoredPackage;
use super::workspace::Workspace;
use crate::lint::LintRuns;
use crate::project::CratesIoQuery;
use crate::project::ProjectFields;
use crate::project::ProjectInfo;
use crate::project::ProjectName;
use crate::project::git::CheckoutDetection;
use crate::project::git::WorktreeHealth;
use crate::project::git::WorktreeStatus;
use crate::project::paths::AbsolutePath;
use crate::project::paths::DisplayPath;
use crate::project::paths::RootDirectoryName;
use crate::project::visibility::Visibility;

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

    pub(crate) fn name(&self) -> ProjectName<&str> {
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

    pub(crate) fn linked_primary_root(&self) -> Option<AbsolutePath> {
        match self.worktree_status() {
            WorktreeStatus::Linked { primary } => Some(primary.clone()),
            WorktreeStatus::NotGit | WorktreeStatus::Primary { .. } => None,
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

    pub(crate) fn git_info(&self) -> CheckoutDetection<'_> {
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

    pub(crate) fn at_path(&self, path: &Path) -> Option<&ProjectInfo> {
        match self {
            Self::Workspace(ws) => ws.info_at_path(path),
            Self::Package(pkg) => pkg.info_at_path(path),
        }
    }

    pub(crate) fn rust_info_at_path(&self, path: &Path) -> Option<&RustInfo> {
        match self {
            Self::Workspace(ws) => ws.rust_info_at_path(path),
            Self::Package(pkg) => pkg.rust_info_at_path(path),
        }
    }

    pub(crate) fn at_path_mut(&mut self, path: &Path) -> Option<&mut ProjectInfo> {
        match self {
            Self::Workspace(ws) => ws.info_at_path_mut(path),
            Self::Package(pkg) => pkg.info_at_path_mut(path),
        }
    }

    pub(crate) fn rust_info_at_path_mut(&mut self, path: &Path) -> Option<&mut RustInfo> {
        match self {
            Self::Workspace(ws) => ws.rust_info_at_path_mut(path),
            Self::Package(pkg) => pkg.rust_info_at_path_mut(path),
        }
    }

    /// Workspace roots and members share `Workspace::rust.lint_runs`.
    /// Only the standalone package root owns `Package::rust.lint_runs`.
    /// A `VendoredPackage` has `ProjectInfo` but no `RustInfo` or `LintRuns`.
    pub(crate) fn lint_at_path(&self, path: &Path) -> Option<&LintRuns> {
        match self {
            Self::Workspace(ws) => ws.lint_at_path(path),
            Self::Package(pkg) => pkg.lint_at_path(path),
        }
    }

    pub(crate) fn lint_at_path_mut(&mut self, path: &Path) -> Option<&mut LintRuns> {
        match self {
            Self::Workspace(ws) => ws.lint_at_path_mut(path),
            Self::Package(pkg) => pkg.lint_at_path_mut(path),
        }
    }

    pub(crate) fn vendored_at_path(&self, path: &Path) -> Option<&VendoredPackage> {
        match self {
            Self::Workspace(ws) => ws.vendored_at_path(path),
            Self::Package(pkg) => pkg.vendored_at_path(path),
        }
    }

    pub(crate) fn vendored_at_path_mut(&mut self, path: &Path) -> Option<&mut VendoredPackage> {
        match self {
            Self::Workspace(ws) => ws.vendored_at_path_mut(path),
            Self::Package(pkg) => pkg.vendored_at_path_mut(path),
        }
    }

    pub(crate) fn collect_project_info(&self, out: &mut Vec<(AbsolutePath, ProjectInfo)>) {
        match self {
            Self::Workspace(ws) => ws.collect_project_info(out),
            Self::Package(pkg) => pkg.collect_project_info(out),
        }
    }
}

impl ProjectFields for RustProject {
    fn path(&self) -> &AbsolutePath { Self::path(self) }

    fn name(&self) -> ProjectName<&str> { Self::name(self) }

    fn visibility(&self) -> Visibility { Self::visibility(self) }

    fn worktree_health(&self) -> WorktreeHealth { Self::worktree_health(self) }

    fn disk_usage_bytes(&self) -> Option<u64> { Self::disk_usage_bytes(self) }

    fn git_info(&self) -> CheckoutDetection<'_> { Self::git_info(self) }

    fn info(&self) -> &ProjectInfo {
        match self {
            Self::Workspace(ws) => ws.info(),
            Self::Package(pkg) => pkg.info(),
        }
    }

    fn display_path(&self) -> DisplayPath { Self::display_path(self) }

    fn root_directory_name(&self) -> RootDirectoryName { Self::root_directory_name(self) }

    fn worktree_status(&self) -> &WorktreeStatus { Self::worktree_status(self) }

    fn crates_io_name(&self) -> CratesIoQuery<'_> {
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
        assert!(project.linked_primary_root().is_none());
        let linked = RustProject::Workspace(Workspace {
            worktree_status: WorktreeStatus::Linked {
                primary: primary.clone(),
            },
            ..Workspace::default()
        });
        assert_eq!(linked.linked_primary_root(), Some(primary));
    }
}
