use std::ops::Deref;
use std::ops::DerefMut;
use std::path::Path;

use super::rust_info::RustInfo;
use super::rust_info::VendoredPackage;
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

/// An empty `[package] name` is `Named("")`, not `Unspecified`.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) enum PackageDeclaredName<T> {
    #[default]
    Unspecified,
    Named(T),
}

impl PackageDeclaredName<String> {
    fn as_deref(&self) -> PackageDeclaredName<&str> {
        match self {
            Self::Unspecified => PackageDeclaredName::Unspecified,
            Self::Named(name) => PackageDeclaredName::Named(name),
        }
    }
}

impl From<Option<String>> for PackageDeclaredName<String> {
    fn from(name: Option<String>) -> Self { name.map_or(Self::Unspecified, Self::Named) }
}

/// A standalone Rust package project. Derefs to `RustInfo` for uniform access.
///
/// Construct via struct literal: `Package { path, name, rust: RustInfo { .. } }`.
/// All fields default to empty/none, so tests can use `..Default::default()`.
#[derive(Clone, Default)]
pub(crate) struct Package {
    pub path:            AbsolutePath,
    pub name:            PackageDeclaredName<String>,
    pub worktree_status: WorktreeStatus,
    pub rust:            RustInfo,
}

impl Package {
    /// Cargo package name when present, otherwise directory leaf.
    pub(crate) fn package_label(&self) -> PackageLabel {
        PackageLabel(match self.name.as_deref() {
            PackageDeclaredName::Unspecified => paths::directory_leaf(self.path.as_path()),
            PackageDeclaredName::Named(name) => name.to_string(),
        })
    }

    /// Language icon for the project list.
    pub(crate) const fn lang_icon() -> &'static str { "\u{1f980}" }
}

impl Package {
    pub(super) fn info_at_path(&self, path: &Path) -> Option<&ProjectInfo> {
        if self.path() == path {
            return Some(&self.rust.project_info);
        }
        for vendored in self.vendored() {
            if vendored.path() == path {
                return Some(&vendored.project_info);
            }
        }
        None
    }

    pub(super) fn info_at_path_mut(&mut self, path: &Path) -> Option<&mut ProjectInfo> {
        if self.path() == path {
            return Some(&mut self.rust.project_info);
        }
        for vendored in self.vendored_mut() {
            if vendored.path() == path {
                return Some(&mut vendored.project_info);
            }
        }
        None
    }

    pub(super) fn rust_info_at_path(&self, path: &Path) -> Option<&RustInfo> {
        if self.path() == path {
            return Some(&self.rust);
        }
        None
    }

    pub(super) fn rust_info_at_path_mut(&mut self, path: &Path) -> Option<&mut RustInfo> {
        if self.path() == path {
            return Some(&mut self.rust);
        }
        None
    }

    pub(super) fn vendored_at_path(&self, path: &Path) -> Option<&VendoredPackage> {
        self.vendored().iter().find(|v| v.path() == path)
    }

    pub(super) fn vendored_at_path_mut(&mut self, path: &Path) -> Option<&mut VendoredPackage> {
        self.vendored_mut().iter_mut().find(|v| v.path() == path)
    }

    pub(super) fn lint_at_path(&self, path: &Path) -> Option<&LintRuns> {
        (self.path() == path).then_some(&self.rust.lint_runs)
    }

    pub(super) fn lint_at_path_mut(&mut self, path: &Path) -> Option<&mut LintRuns> {
        if self.path() == path {
            Some(&mut self.rust.lint_runs)
        } else {
            None
        }
    }

    pub(super) fn collect_project_info(&self, out: &mut Vec<(AbsolutePath, ProjectInfo)>) {
        out.push((self.path().clone(), self.rust.project_info.clone()));
        for vendored in self.vendored() {
            out.push((vendored.path().clone(), vendored.project_info.clone()));
        }
    }
}

impl ProjectFields for Package {
    fn path(&self) -> &AbsolutePath { &self.path }

    fn name(&self) -> ProjectName<&str> {
        match self.name.as_deref() {
            PackageDeclaredName::Unspecified => ProjectName::Unnamed,
            PackageDeclaredName::Named(name) => ProjectName::Named(name),
        }
    }

    fn visibility(&self) -> Visibility { self.rust.project_info.visibility }

    fn worktree_health(&self) -> WorktreeHealth { self.rust.project_info.worktree_health }

    fn disk_usage_bytes(&self) -> Option<u64> { self.rust.project_info.disk.total() }

    fn git_info(&self) -> CheckoutDetection<'_> { self.rust.project_info.local_git_state.info() }

    fn info(&self) -> &ProjectInfo { &self.rust.project_info }

    fn display_path(&self) -> DisplayPath { self.path.display_path() }

    fn root_directory_name(&self) -> RootDirectoryName {
        RootDirectoryName(paths::directory_leaf(self.path.as_path()))
    }

    fn worktree_status(&self) -> &WorktreeStatus { &self.worktree_status }

    fn crates_io_name(&self) -> CratesIoQuery<'_> {
        self.rust
            .cargo
            .publish_status()
            .crates_io_query(self.name())
    }
}

impl Deref for Package {
    type Target = RustInfo;

    fn deref(&self) -> &RustInfo { &self.rust }
}

impl DerefMut for Package {
    fn deref_mut(&mut self) -> &mut RustInfo { &mut self.rust }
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
        assert!(package.info_at_path_mut(&path).is_some());
        assert!(package.vendored_at_path(&path).is_some());
        assert!(package.rust_info_at_path(&path).is_none());
        assert!(package.lint_at_path_mut(&path).is_none());
    }
}
