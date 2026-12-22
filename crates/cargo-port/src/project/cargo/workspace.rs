use std::ops::Deref;
use std::ops::DerefMut;
use std::path::Path;

use super::member_group::MemberGroup;
use super::package;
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

/// A Rust workspace project. Contains member groups in addition to the
/// shared `RustInfo` data. Implements `Deref<Target = RustInfo>` for uniform
/// access.
///
/// Construct via struct literal — all fields default to empty/none, so tests
/// can use `..Default::default()`.
#[derive(Clone, Default)]
pub(crate) struct Workspace {
    pub path:            AbsolutePath,
    pub name:            Option<String>,
    pub worktree_status: WorktreeStatus,
    pub rust:            RustInfo,
    pub groups:          Vec<MemberGroup>,
}

impl Workspace {
    pub(crate) fn groups(&self) -> &[MemberGroup] { &self.groups }

    pub(crate) const fn groups_mut(&mut self) -> &mut Vec<MemberGroup> { &mut self.groups }

    pub(crate) fn has_members(&self) -> bool { self.groups.iter().any(|g| !g.members().is_empty()) }

    /// Cargo package name when present, otherwise directory leaf.
    pub(crate) fn package_label(&self) -> PackageLabel {
        PackageLabel(self.name.as_deref().map_or_else(
            || paths::directory_leaf(self.path.as_path()),
            str::to_string,
        ))
    }
}

impl ProjectFields for Workspace {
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

impl Deref for Workspace {
    type Target = RustInfo;

    fn deref(&self) -> &RustInfo { &self.rust }
}

impl DerefMut for Workspace {
    fn deref_mut(&mut self) -> &mut RustInfo { &mut self.rust }
}

pub(super) fn info_in_workspace<'a>(
    ws: &'a Workspace,
    path: &Path,
) -> ProjectInfoLookup<&'a ProjectInfo> {
    if ws.path() == path {
        return ProjectInfoLookup::Found(&ws.rust.project_info);
    }
    for member_group in ws.groups() {
        for member in member_group.members() {
            if member.path() == path {
                return ProjectInfoLookup::Found(&member.rust.project_info);
            }
            for vendored in member.vendored() {
                if vendored.path() == path {
                    return ProjectInfoLookup::Found(&vendored.project_info);
                }
            }
        }
    }
    for vendored in ws.vendored() {
        if vendored.path() == path {
            return ProjectInfoLookup::Found(&vendored.project_info);
        }
    }
    ProjectInfoLookup::Unmatched
}

pub(super) fn info_in_workspace_mut<'a>(
    ws: &'a mut Workspace,
    path: &Path,
) -> ProjectInfoLookup<&'a mut ProjectInfo> {
    if ws.path() == path {
        return ProjectInfoLookup::Found(&mut ws.rust.project_info);
    }
    let Some(target) = workspace_info_target(ws, path) else {
        return ProjectInfoLookup::Unmatched;
    };
    match target {
        WorkspaceInfoTarget::Member {
            group_index,
            member_index,
        } => ProjectInfoLookup::Found(
            &mut ws.groups_mut()[group_index].members_mut()[member_index]
                .rust
                .project_info,
        ),
        WorkspaceInfoTarget::MemberVendored {
            group_index,
            member_index,
            vendored_index,
        } => ProjectInfoLookup::Found(
            &mut ws.groups_mut()[group_index].members_mut()[member_index].vendored_mut()
                [vendored_index]
                .project_info,
        ),
        WorkspaceInfoTarget::RootVendored { vendored_index } => {
            ProjectInfoLookup::Found(&mut ws.vendored_mut()[vendored_index].project_info)
        },
    }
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

fn workspace_info_target(ws: &Workspace, path: &Path) -> Option<WorkspaceInfoTarget> {
    for (group_index, member_group) in ws.groups().iter().enumerate() {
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
    ws.vendored()
        .iter()
        .position(|vendored| vendored.path() == path)
        .map(|vendored_index| WorkspaceInfoTarget::RootVendored { vendored_index })
}

pub(super) fn rust_info_in_workspace<'a>(
    ws: &'a Workspace,
    path: &Path,
) -> RustInfoLookup<&'a RustInfo> {
    if ws.path() == path {
        return RustInfoLookup::Found(&ws.rust);
    }
    for member_group in ws.groups() {
        for member in member_group.members() {
            if member.path() == path {
                return RustInfoLookup::Found(&member.rust);
            }
        }
    }
    RustInfoLookup::Unavailable
}

pub(super) fn rust_info_in_workspace_mut<'a>(
    ws: &'a mut Workspace,
    path: &Path,
) -> RustInfoLookup<&'a mut RustInfo> {
    if ws.path() == path {
        return RustInfoLookup::Found(&mut ws.rust);
    }
    let member_index = ws
        .groups()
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
        return RustInfoLookup::Found(
            &mut ws.groups_mut()[group_index].members_mut()[member_index].rust,
        );
    }
    RustInfoLookup::Unavailable
}

pub(super) fn vendored_in_workspace<'a>(
    ws: &'a Workspace,
    path: &Path,
) -> VendoredPackageLookup<&'a VendoredPackage> {
    for member_group in ws.groups() {
        for member in member_group.members() {
            if let VendoredPackageLookup::Found(vendored) =
                package::vendored_in_package(member, path)
            {
                return VendoredPackageLookup::Found(vendored);
            }
        }
    }
    ws.vendored().iter().find(|v| v.path() == path).map_or(
        VendoredPackageLookup::Unmatched,
        VendoredPackageLookup::Found,
    )
}

pub(super) fn vendored_in_workspace_mut<'a>(
    ws: &'a mut Workspace,
    path: &Path,
) -> VendoredPackageLookup<&'a mut VendoredPackage> {
    let Some(target) = workspace_vendored_target(ws, path) else {
        return VendoredPackageLookup::Unmatched;
    };
    match target {
        WorkspaceVendoredTarget::Member {
            group_index,
            member_index,
            vendored_index,
        } => VendoredPackageLookup::Found(
            &mut ws.groups_mut()[group_index].members_mut()[member_index].vendored_mut()
                [vendored_index],
        ),
        WorkspaceVendoredTarget::Root { vendored_index } => {
            VendoredPackageLookup::Found(&mut ws.vendored_mut()[vendored_index])
        },
    }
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

fn workspace_vendored_target(ws: &Workspace, path: &Path) -> Option<WorkspaceVendoredTarget> {
    for (group_index, member_group) in ws.groups().iter().enumerate() {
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
    ws.vendored()
        .iter()
        .position(|vendored| vendored.path() == path)
        .map(|vendored_index| WorkspaceVendoredTarget::Root { vendored_index })
}

pub(super) fn lint_in_workspace<'a>(
    ws: &'a Workspace,
    path: &Path,
) -> RustLintOwnership<&'a LintRuns> {
    if ws.path() == path {
        return RustLintOwnership::Owned(&ws.rust.lint_runs);
    }
    let is_member = ws
        .groups()
        .iter()
        .any(|member_group| member_group.members().iter().any(|m| m.path() == path));
    if is_member {
        RustLintOwnership::Owned(&ws.rust.lint_runs)
    } else {
        RustLintOwnership::NotOwnedForPath
    }
}

pub(super) fn lint_in_workspace_mut<'a>(
    ws: &'a mut Workspace,
    path: &Path,
) -> RustLintOwnership<&'a mut LintRuns> {
    let is_member = ws
        .groups()
        .iter()
        .any(|member_group| member_group.members().iter().any(|m| m.path() == path));
    if ws.path() == path || is_member {
        return RustLintOwnership::Owned(&mut ws.rust.lint_runs);
    }
    RustLintOwnership::NotOwnedForPath
}

pub(super) fn collect_project_info_from_workspace(
    ws: &Workspace,
    out: &mut Vec<(AbsolutePath, ProjectInfo)>,
) {
    out.push((ws.path().clone(), ws.rust.project_info.clone()));
    for member_group in ws.groups() {
        for member in member_group.members() {
            out.push((member.path().clone(), member.rust.project_info.clone()));
            for vendored in member.vendored() {
                out.push((vendored.path().clone(), vendored.project_info.clone()));
            }
        }
    }
    for vendored in ws.vendored() {
        out.push((vendored.path().clone(), vendored.project_info.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Package;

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
        assert!(
            matches!(lint_in_workspace(&workspace, &path), RustLintOwnership::Owned(runs) if std::ptr::eq(runs, &raw const workspace.rust.lint_runs))
        );
    }
}
