use std::ops::Deref;
use std::ops::DerefMut;
use std::path::Path;

use super::rust_info::RustInfo;
use super::rust_project::ProjectInfoLookup;
use super::rust_project::RustInfoLookup;
use super::rust_project::RustLintOwnership;
use super::rust_project::VendoredPackageLookup;
use super::vendored_package::VendoredPackage;
use crate::lint::LintRuns;
use crate::project::ProjectFields;
use crate::project::ProjectInfo;
use crate::project::git::CheckoutInfo;
use crate::project::git::WorktreeStatus;
use crate::project::info::Visibility;
use crate::project::info::WorktreeHealth;
use crate::project::paths;
use crate::project::paths::AbsolutePath;
use crate::project::paths::DisplayPath;
use crate::project::paths::PackageLabel;
use crate::project::paths::RootDirectoryName;

/// A standalone Rust package project. Derefs to `RustInfo` for uniform access.
///
/// Construct via struct literal: `Package { path, name, rust: RustInfo { .. } }`.
/// All fields default to empty/none, so tests can use `..Default::default()`.
#[derive(Clone, Default)]
pub(crate) struct Package {
    pub path:            AbsolutePath,
    pub name:            Option<String>,
    pub worktree_status: WorktreeStatus,
    pub rust:            RustInfo,
}

impl Package {
    /// Cargo package name when present, otherwise directory leaf.
    pub(crate) fn package_label(&self) -> PackageLabel {
        PackageLabel(self.name.as_deref().map_or_else(
            || paths::directory_leaf(self.path.as_path()),
            str::to_string,
        ))
    }

    /// Language icon for the project list.
    pub(crate) const fn lang_icon() -> &'static str { "\u{1f980}" }
}

impl ProjectFields for Package {
    fn path(&self) -> &AbsolutePath { &self.path }

    fn name(&self) -> Option<&str> { self.name.as_deref() }

    fn visibility(&self) -> Visibility { self.rust.project_info.visibility }

    fn worktree_health(&self) -> WorktreeHealth { self.rust.project_info.worktree_health }

    fn disk_usage_bytes(&self) -> Option<u64> { self.rust.project_info.disk.total() }

    fn git_info(&self) -> Option<&CheckoutInfo> { self.rust.project_info.local_git_state.info() }

    fn info(&self) -> &ProjectInfo { &self.rust.project_info }

    fn display_path(&self) -> DisplayPath { self.path.display_path() }

    fn root_directory_name(&self) -> RootDirectoryName {
        RootDirectoryName(paths::directory_leaf(self.path.as_path()))
    }

    fn worktree_status(&self) -> &WorktreeStatus { &self.worktree_status }

    fn crates_io_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .filter(|_| self.rust.cargo.publishable())
    }
}

impl Deref for Package {
    type Target = RustInfo;

    fn deref(&self) -> &RustInfo { &self.rust }
}

impl DerefMut for Package {
    fn deref_mut(&mut self) -> &mut RustInfo { &mut self.rust }
}

pub(super) fn info_in_package<'a>(
    pkg: &'a Package,
    path: &Path,
) -> ProjectInfoLookup<&'a ProjectInfo> {
    if pkg.path() == path {
        return ProjectInfoLookup::Found(&pkg.rust.project_info);
    }
    for vendored in pkg.vendored() {
        if vendored.path() == path {
            return ProjectInfoLookup::Found(&vendored.project_info);
        }
    }
    ProjectInfoLookup::Unmatched
}

pub(super) fn info_in_package_mut<'a>(
    pkg: &'a mut Package,
    path: &Path,
) -> ProjectInfoLookup<&'a mut ProjectInfo> {
    if pkg.path() == path {
        return ProjectInfoLookup::Found(&mut pkg.rust.project_info);
    }
    for vendored in pkg.vendored_mut() {
        if vendored.path() == path {
            return ProjectInfoLookup::Found(&mut vendored.project_info);
        }
    }
    ProjectInfoLookup::Unmatched
}

pub(super) fn rust_info_in_package<'a>(
    pkg: &'a Package,
    path: &Path,
) -> RustInfoLookup<&'a RustInfo> {
    if pkg.path() == path {
        return RustInfoLookup::Found(&pkg.rust);
    }
    RustInfoLookup::Unavailable
}

pub(super) fn rust_info_in_package_mut<'a>(
    pkg: &'a mut Package,
    path: &Path,
) -> RustInfoLookup<&'a mut RustInfo> {
    if pkg.path() == path {
        return RustInfoLookup::Found(&mut pkg.rust);
    }
    RustInfoLookup::Unavailable
}

pub(super) fn vendored_in_package<'a>(
    pkg: &'a Package,
    path: &Path,
) -> VendoredPackageLookup<&'a VendoredPackage> {
    pkg.vendored().iter().find(|v| v.path() == path).map_or(
        VendoredPackageLookup::Unmatched,
        VendoredPackageLookup::Found,
    )
}

pub(super) fn vendored_in_package_mut<'a>(
    pkg: &'a mut Package,
    path: &Path,
) -> VendoredPackageLookup<&'a mut VendoredPackage> {
    pkg.vendored_mut()
        .iter_mut()
        .find(|v| v.path() == path)
        .map_or(
            VendoredPackageLookup::Unmatched,
            VendoredPackageLookup::Found,
        )
}

pub(super) fn lint_in_package<'a>(
    pkg: &'a Package,
    path: &Path,
) -> RustLintOwnership<&'a LintRuns> {
    if pkg.path() == path {
        RustLintOwnership::Owned(&pkg.rust.lint_runs)
    } else {
        RustLintOwnership::NotOwnedForPath
    }
}

pub(super) fn lint_in_package_mut<'a>(
    pkg: &'a mut Package,
    path: &Path,
) -> RustLintOwnership<&'a mut LintRuns> {
    if pkg.path() == path {
        RustLintOwnership::Owned(&mut pkg.rust.lint_runs)
    } else {
        RustLintOwnership::NotOwnedForPath
    }
}

pub(super) fn collect_project_info_from_package(
    pkg: &Package,
    out: &mut Vec<(AbsolutePath, ProjectInfo)>,
) {
    out.push((pkg.path().clone(), pkg.rust.project_info.clone()));
    for vendored in pkg.vendored() {
        out.push((vendored.path().clone(), vendored.project_info.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendored_package_has_metadata_without_lint_history() {
        let mut package = Package {
            path: AbsolutePath::from("/package"),
            ..Package::default()
        };
        let path = AbsolutePath::from("/package/vendor");
        package.vendored_mut().push(VendoredPackage {
            path: path.clone(),
            ..VendoredPackage::default()
        });
        assert!(matches!(
            info_in_package_mut(&mut package, &path),
            ProjectInfoLookup::Found(_)
        ));
        assert!(matches!(
            vendored_in_package(&package, &path),
            VendoredPackageLookup::Found(_)
        ));
        assert!(matches!(
            rust_info_in_package(&package, &path),
            RustInfoLookup::Unavailable
        ));
        assert!(matches!(
            lint_in_package_mut(&mut package, &path),
            RustLintOwnership::NotOwnedForPath
        ));
    }
}
