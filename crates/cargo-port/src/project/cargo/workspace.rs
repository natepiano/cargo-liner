use std::ops::Deref;
use std::ops::DerefMut;
use std::path::Path;

use super::member_group::MemberGroup;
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

/// An empty `[package] name` gives `Named("")`.
/// `NotSpecified` alone cannot identify a virtual workspace.
#[derive(Clone, Default)]
pub(crate) enum WorkspaceRootPackageName<T> {
    #[default]
    NotSpecified,
    Named(T),
}

impl WorkspaceRootPackageName<String> {
    fn as_deref(&self) -> WorkspaceRootPackageName<&str> {
        match self {
            Self::NotSpecified => WorkspaceRootPackageName::NotSpecified,
            Self::Named(name) => WorkspaceRootPackageName::Named(name),
        }
    }
}

impl From<Option<String>> for WorkspaceRootPackageName<String> {
    fn from(name: Option<String>) -> Self { name.map_or(Self::NotSpecified, Self::Named) }
}

enum WorkspaceInfoTarget {
    Member {
        group_index:  usize,
        member_index: usize,
    },
    MemberVendored {
        group_index:    usize,
        member_index:   usize,
        vendored_index: usize,
    },
    RootVendored {
        vendored_index: usize,
    },
}

enum WorkspaceVendoredTarget {
    Member {
        group_index:    usize,
        member_index:   usize,
        vendored_index: usize,
    },
    Root {
        vendored_index: usize,
    },
}

/// `Workspace` stores [`MemberGroup`] values in `groups` and shared [`RustInfo`] data in `rust`.
/// `Deref` gives workspaces and packages the same access to `RustInfo`.
/// Tests can use `..Workspace::default()` for empty fields.
#[derive(Clone, Default)]
pub(crate) struct Workspace {
    pub path:            AbsolutePath,
    pub name:            WorkspaceRootPackageName<String>,
    pub worktree_status: WorktreeStatus,
    pub rust:            RustInfo,
    pub groups:          Vec<MemberGroup>,
}

impl Workspace {
    pub(super) const fn from_manifest(
        path: AbsolutePath,
        name: WorkspaceRootPackageName<String>,
        worktree_status: WorktreeStatus,
        rust: RustInfo,
    ) -> Self {
        Self {
            path,
            name,
            worktree_status,
            rust,
            groups: Vec::new(),
        }
    }

    pub(crate) fn groups(&self) -> &[MemberGroup] { &self.groups }

    pub(crate) const fn groups_mut(&mut self) -> &mut Vec<MemberGroup> { &mut self.groups }

    pub(crate) fn has_members(&self) -> bool { self.groups.iter().any(|g| !g.members().is_empty()) }

    /// Cargo package name when present, otherwise directory leaf.
    pub(crate) fn package_label(&self) -> PackageLabel {
        PackageLabel(match self.name.as_deref() {
            WorkspaceRootPackageName::NotSpecified => paths::directory_leaf(self.path.as_path()),
            WorkspaceRootPackageName::Named(name) => name.to_string(),
        })
    }

    pub(super) fn info_at_path(&self, path: &Path) -> Option<&ProjectInfo> {
        if self.path() == path {
            return Some(&self.rust.project_info);
        }
        for member_group in self.groups() {
            for member in member_group.members() {
                if member.path() == path {
                    return Some(&member.rust.project_info);
                }
                for vendored in member.vendored() {
                    if vendored.path() == path {
                        return Some(&vendored.project_info);
                    }
                }
            }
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
        match self.info_target(path)? {
            WorkspaceInfoTarget::Member {
                group_index,
                member_index,
            } => Some(
                &mut self.groups_mut()[group_index].members_mut()[member_index]
                    .rust
                    .project_info,
            ),
            WorkspaceInfoTarget::MemberVendored {
                group_index,
                member_index,
                vendored_index,
            } => Some(
                &mut self.groups_mut()[group_index].members_mut()[member_index].vendored_mut()
                    [vendored_index]
                    .project_info,
            ),
            WorkspaceInfoTarget::RootVendored { vendored_index } => {
                Some(&mut self.vendored_mut()[vendored_index].project_info)
            },
        }
    }

    fn info_target(&self, path: &Path) -> Option<WorkspaceInfoTarget> {
        for (group_index, member_group) in self.groups().iter().enumerate() {
            for (member_index, member) in member_group.members().iter().enumerate() {
                if member.path() == path {
                    return Some(WorkspaceInfoTarget::Member {
                        group_index,
                        member_index,
                    });
                }
                if let Some(vendored_index) = member
                    .vendored()
                    .iter()
                    .position(|vendored| vendored.path() == path)
                {
                    return Some(WorkspaceInfoTarget::MemberVendored {
                        group_index,
                        member_index,
                        vendored_index,
                    });
                }
            }
        }
        self.vendored()
            .iter()
            .position(|vendored| vendored.path() == path)
            .map(|vendored_index| WorkspaceInfoTarget::RootVendored { vendored_index })
    }

    pub(super) fn rust_info_at_path(&self, path: &Path) -> Option<&RustInfo> {
        if self.path() == path {
            return Some(&self.rust);
        }
        for member_group in self.groups() {
            for member in member_group.members() {
                if member.path() == path {
                    return Some(&member.rust);
                }
            }
        }
        None
    }

    pub(super) fn rust_info_at_path_mut(&mut self, path: &Path) -> Option<&mut RustInfo> {
        if self.path() == path {
            return Some(&mut self.rust);
        }
        let member_index =
            self.groups()
                .iter()
                .enumerate()
                .find_map(|(group_index, member_group)| {
                    member_group
                        .members()
                        .iter()
                        .position(|member| member.path() == path)
                        .map(|member_index| (group_index, member_index))
                });
        if let Some((group_index, member_index)) = member_index {
            return Some(&mut self.groups_mut()[group_index].members_mut()[member_index].rust);
        }
        None
    }

    pub(super) fn vendored_at_path(&self, path: &Path) -> Option<&VendoredPackage> {
        for member_group in self.groups() {
            for member in member_group.members() {
                if let Some(vendored) = member.vendored_at_path(path) {
                    return Some(vendored);
                }
            }
        }
        self.vendored().iter().find(|v| v.path() == path)
    }

    pub(super) fn vendored_at_path_mut(&mut self, path: &Path) -> Option<&mut VendoredPackage> {
        match self.vendored_target(path)? {
            WorkspaceVendoredTarget::Member {
                group_index,
                member_index,
                vendored_index,
            } => Some(
                &mut self.groups_mut()[group_index].members_mut()[member_index].vendored_mut()
                    [vendored_index],
            ),
            WorkspaceVendoredTarget::Root { vendored_index } => {
                Some(&mut self.vendored_mut()[vendored_index])
            },
        }
    }

    fn vendored_target(&self, path: &Path) -> Option<WorkspaceVendoredTarget> {
        for (group_index, member_group) in self.groups().iter().enumerate() {
            for (member_index, member) in member_group.members().iter().enumerate() {
                if let Some(vendored_index) = member
                    .vendored()
                    .iter()
                    .position(|vendored| vendored.path() == path)
                {
                    return Some(WorkspaceVendoredTarget::Member {
                        group_index,
                        member_index,
                        vendored_index,
                    });
                }
            }
        }
        self.vendored()
            .iter()
            .position(|vendored| vendored.path() == path)
            .map(|vendored_index| WorkspaceVendoredTarget::Root { vendored_index })
    }

    pub(super) fn lint_at_path(&self, path: &Path) -> Option<&LintRuns> {
        if self.path() == path {
            return Some(&self.rust.lint_runs);
        }
        let is_member = self
            .groups()
            .iter()
            .any(|member_group| member_group.members().iter().any(|m| m.path() == path));
        is_member.then_some(&self.rust.lint_runs)
    }

    pub(super) fn lint_at_path_mut(&mut self, path: &Path) -> Option<&mut LintRuns> {
        let is_member = self
            .groups()
            .iter()
            .any(|member_group| member_group.members().iter().any(|m| m.path() == path));
        if self.path() == path || is_member {
            return Some(&mut self.rust.lint_runs);
        }
        None
    }

    pub(super) fn collect_project_info(&self, out: &mut Vec<(AbsolutePath, ProjectInfo)>) {
        out.push((self.path().clone(), self.rust.project_info.clone()));
        for member_group in self.groups() {
            for member in member_group.members() {
                out.push((member.path().clone(), member.rust.project_info.clone()));
                for vendored in member.vendored() {
                    out.push((vendored.path().clone(), vendored.project_info.clone()));
                }
            }
        }
        for vendored in self.vendored() {
            out.push((vendored.path().clone(), vendored.project_info.clone()));
        }
    }
}

impl ProjectFields for Workspace {
    fn path(&self) -> &AbsolutePath { &self.path }

    fn name(&self) -> ProjectName<&str> {
        match self.name.as_deref() {
            WorkspaceRootPackageName::NotSpecified => ProjectName::Unnamed,
            WorkspaceRootPackageName::Named(name) => ProjectName::Named(name),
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

impl Deref for Workspace {
    type Target = RustInfo;

    fn deref(&self) -> &RustInfo { &self.rust }
}

impl DerefMut for Workspace {
    fn deref_mut(&mut self) -> &mut RustInfo { &mut self.rust }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Package;

    #[test]
    fn only_an_unspecified_root_name_uses_the_directory_leaf() {
        let mut workspace = Workspace {
            path: AbsolutePath::from("/workspace"),
            ..Workspace::default()
        };
        assert_eq!(workspace.name(), ProjectName::Unnamed);
        assert_eq!(workspace.package_label().0, "workspace");

        workspace.name = Some(String::new()).into();
        assert_eq!(workspace.name(), ProjectName::Named(""));
        assert_eq!(workspace.package_label().0, "");
    }

    #[test]
    fn member_uses_workspace_lint_history() {
        let path = AbsolutePath::from("/workspace/member");
        let member = Package {
            path: path.clone(),
            ..Package::default()
        };
        let workspace = Workspace {
            path: AbsolutePath::from("/workspace"),
            groups: vec![MemberGroup::Inline {
                members: vec![member],
            }],
            ..Workspace::default()
        };
        assert!(matches!(
            workspace.lint_at_path(&path),
            Some(runs) if std::ptr::eq(runs, &raw const workspace.rust.lint_runs)
        ));
    }
}
