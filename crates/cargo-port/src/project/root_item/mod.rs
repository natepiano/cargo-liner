mod ci;
mod labels;
mod vendored_package;

use std::path::Path;

pub(crate) use ci::RootCiDisplayStatus;
pub(crate) use ci::RootCiPathStatus;
pub(crate) use labels::RootProjectName;
pub(crate) use labels::WorktreeBadgeSuffix;
pub(crate) use labels::strip_worktree_badge_suffix;

use super::CratesIoReleaseState;
use super::cargo::CargoParseResult;
use super::cargo::Package;
use super::cargo::RustInfo;
use super::cargo::RustProject;
use super::cargo::VendoredPackage;
use super::git;
use super::git::CheckoutDetection;
use super::git::CheckoutGitDirectory;
use super::git::WorktreeHealth;
use super::nodes::ProjectFields;
use super::nodes::ProjectInfo;
use super::nodes::Submodule;
use super::non_rust::NonRustProject;
use super::paths::AbsolutePath;
use super::visibility::Visibility;
use super::worktree_group::LiveWorktreeSelection;
use super::worktree_group::WorktreeGroup;
use crate::lint::LintRuns;
use crate::lint::LintStatus;

/// The top-level enum for the project list — 3 variants.
#[derive(Clone)]
pub(crate) enum RootItem {
    Rust(RustProject),
    NonRust(NonRustProject),
    Worktrees(WorktreeGroup),
}

pub(crate) enum RootGitDirectory {
    Located(AbsolutePath),
    Unresolved,
}

impl RootGitDirectory {
    pub(crate) fn into_option(self) -> Option<AbsolutePath> {
        match self {
            Self::Located(directory) => Some(directory),
            Self::Unresolved => None,
        }
    }
}

pub(crate) enum RootRustInfoLookup<T> {
    Found(T),
    NoRustInformationAtPath,
}

impl<T> From<Option<T>> for RootRustInfoLookup<T> {
    fn from(result: Option<T>) -> Self { result.map_or(Self::NoRustInformationAtPath, Self::Found) }
}

pub(crate) enum RootLintOwnerLookup<T> {
    Found(T),
    NoEligibleLintOwner,
}

impl<T> From<Option<T>> for RootLintOwnerLookup<T> {
    fn from(result: Option<T>) -> Self { result.map_or(Self::NoEligibleLintOwner, Self::Found) }
}

pub(crate) enum RootVendoredPathLookup<T> {
    Found(T),
    NoVendoredPackageAtPath,
}

impl<T> From<Option<T>> for RootVendoredPathLookup<T> {
    fn from(result: Option<T>) -> Self { result.map_or(Self::NoVendoredPackageAtPath, Self::Found) }
}

pub(crate) enum RootMemberSelection<T> {
    Selected(T),
    NoMemberAtSelection,
}

impl<T> RootMemberSelection<T> {
    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Selected(value) => Some(value),
            Self::NoMemberAtSelection => None,
        }
    }
}

pub(crate) enum RootVendoredSelection<T> {
    Selected(T),
    NoVendoredPackageAtSelection,
}

impl<T> RootVendoredSelection<T> {
    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Selected(value) => Some(value),
            Self::NoVendoredPackageAtSelection => None,
        }
    }
}

impl RootItem {
    pub(crate) fn transfer_lint_runs(&mut self, old: &Self, path: &AbsolutePath) {
        if let RootLintOwnerLookup::Found(source) = old.lint_at_path(path.as_path())
            && let RootLintOwnerLookup::Found(target) = self.lint_at_path_mut(path.as_path())
        {
            target.clone_from(source);
        }
    }

    /// Copy the complete crates.io release from `old` onto the freshly-scanned
    /// `self` for the node at `path`. The node is either a `RustInfo` (workspace
    /// root, member, or standalone package) or a `VendoredPackage`; both store the
    /// values set by `BackgroundMsg::CratesIoVersion`.
    pub(crate) fn transfer_crates_io(&mut self, old: &Self, path: &AbsolutePath) {
        if let RootRustInfoLookup::Found(source_rust_info) = old.rust_info_at_path(path)
            && let CratesIoReleaseState::Released(_) = &source_rust_info.crates_io
            && let RootRustInfoLookup::Found(target_rust_info) = self.rust_info_at_path_mut(path)
        {
            target_rust_info.crates_io = source_rust_info.crates_io.clone();
        }
        if let RootVendoredPathLookup::Found(source_vendored_package) = old.vendored_at_path(path)
            && let CratesIoReleaseState::Released(_) = &source_vendored_package.crates_io
            && let RootVendoredPathLookup::Found(target_vendored_package) =
                self.vendored_at_path_mut(path)
        {
            target_vendored_package.crates_io = source_vendored_package.crates_io.clone();
        }
    }

    pub(crate) fn visibility(&self) -> Visibility {
        match self {
            Self::Rust(p) => p.visibility(),
            Self::NonRust(p) => p.visibility(),
            Self::Worktrees(g) => g.derived_visibility(),
        }
    }

    pub(crate) fn worktree_health(&self) -> WorktreeHealth {
        match self {
            Self::Rust(p) => p.worktree_health(),
            Self::NonRust(p) => p.worktree_health(),
            Self::Worktrees(g) => g.primary_worktree_health(),
        }
    }

    /// Absolute path to the primary project root.
    pub(crate) fn path(&self) -> &AbsolutePath {
        match self {
            Self::Rust(p) => p.path(),
            Self::NonRust(p) => p.path(),
            Self::Worktrees(g) => g.primary_path(),
        }
    }

    pub(crate) fn git_directory(&self) -> RootGitDirectory {
        match git::resolve_git_dir(self.path()) {
            CheckoutGitDirectory::Resolved(path) => RootGitDirectory::Located(path),
            CheckoutGitDirectory::MissingEntry
            | CheckoutGitDirectory::UnreadablePointer
            | CheckoutGitDirectory::InvalidPointer => RootGitDirectory::Unresolved,
        }
    }

    /// Whether this item has expandable children.
    pub(crate) fn has_children(&self) -> bool {
        if !self.submodules().is_empty() {
            return true;
        }
        match self {
            Self::Rust(RustProject::Workspace(ws)) => {
                ws.groups().iter().any(|g| !g.members().is_empty()) || !ws.vendored().is_empty()
            },
            Self::Rust(RustProject::Package(pkg)) => !pkg.vendored().is_empty(),
            Self::NonRust(_) => false,
            Self::Worktrees(g) => {
                if g.renders_as_group() {
                    return true;
                }
                match g.live_selection() {
                    LiveWorktreeSelection::Workspace(ws) => {
                        ws.has_members() || !ws.vendored().is_empty()
                    },
                    LiveWorktreeSelection::Package(pkg) => !pkg.vendored().is_empty(),
                    LiveWorktreeSelection::NoneLive | LiveWorktreeSelection::MultipleLive => false,
                }
            },
        }
    }

    /// Language icon for the project list.
    pub(crate) const fn lang_icon(&self) -> &'static str {
        match self {
            Self::Rust(_) | Self::Worktrees(_) => "\u{1f980}",
            Self::NonRust(_) => "  ",
        }
    }

    /// Git submodules for this item's primary project info.
    pub(crate) fn submodules(&self) -> &[Submodule] {
        match self {
            Self::Rust(RustProject::Workspace(ws)) => &ws.project_info.submodules,
            Self::Rust(RustProject::Package(pkg)) => &pkg.project_info.submodules,
            Self::NonRust(p) => &p.project_info.submodules,
            Self::Worktrees(g) => &g.primary.rust_info().project_info.submodules,
        }
    }

    pub(crate) fn submodules_mut(&mut self) -> &mut Vec<Submodule> {
        match self {
            Self::Rust(RustProject::Workspace(ws)) => &mut ws.project_info.submodules,
            Self::Rust(RustProject::Package(pkg)) => &mut pkg.project_info.submodules,
            Self::NonRust(p) => &mut p.project_info.submodules,
            Self::Worktrees(g) => &mut g.primary.rust_info_mut().project_info.submodules,
        }
    }

    /// Whether this is a Rust project (has `Cargo.toml`).
    pub(crate) const fn is_rust(&self) -> bool {
        matches!(self, Self::Rust(_) | Self::Worktrees(_))
    }

    /// Disk usage for this item. Worktree groups sum primary + linked.
    pub(crate) fn disk_usage_bytes(&self) -> Option<u64> {
        match self {
            Self::Rust(p) => p.disk_usage_bytes(),
            Self::NonRust(p) => p.disk_usage_bytes(),
            Self::Worktrees(g) => g
                .linked
                .iter()
                .map(ProjectFields::disk_usage_bytes)
                .try_fold(g.primary.disk_usage_bytes()?, |total, bytes| {
                    Some(total.saturating_add(bytes?))
                }),
        }
    }

    pub(crate) fn git_info(&self) -> CheckoutDetection<'_> {
        let project = match self {
            Self::Rust(project) => project.info(),
            Self::NonRust(project) => project.info(),
            Self::Worktrees(group) => group.primary.info(),
        };
        project.local_git_state.info()
    }

    pub(crate) fn at_path(&self, path: &Path) -> Option<&ProjectInfo> {
        let result = match self {
            Self::Rust(p) => p.at_path(path),
            Self::NonRust(p) => (p.path() == path).then_some(&p.project_info),
            Self::Worktrees(g) => g.iter_entries().find_map(|p| p.at_path(path)),
        };
        result.or_else(|| {
            self.submodules()
                .iter()
                .find(|s| s.path.as_path() == path)
                .map(|s| &s.project_info)
        })
    }

    pub(crate) fn rust_info_at_path(&self, path: &Path) -> RootRustInfoLookup<&RustInfo> {
        match self {
            Self::Rust(p) => p.rust_info_at_path(path),
            Self::NonRust(_) => None,
            Self::Worktrees(g) => g.iter_entries().find_map(|p| p.rust_info_at_path(path)),
        }
        .into()
    }

    pub(crate) fn at_path_mut(&mut self, path: &Path) -> Option<&mut ProjectInfo> {
        // Check submodules before the main match. This lets submodule_info_mut
        // borrow self without a second mutable borrow of the hierarchy.
        if self.submodules().iter().any(|s| s.path.as_path() == path) {
            return self.submodule_info_mut(path);
        }
        match self {
            Self::Rust(p) => p.at_path_mut(path),
            Self::NonRust(p) => (p.path() == path).then_some(&mut p.project_info),
            Self::Worktrees(g) => find_in_group_mut(g, path, RustProject::at_path_mut),
        }
    }

    fn submodule_info_mut(&mut self, path: &Path) -> Option<&mut ProjectInfo> {
        self.submodules_mut()
            .iter_mut()
            .find(|s| s.path.as_path() == path)
            .map(|s| &mut s.project_info)
    }

    pub(crate) fn rust_info_at_path_mut(
        &mut self,
        path: &Path,
    ) -> RootRustInfoLookup<&mut RustInfo> {
        match self {
            Self::Rust(p) => p.rust_info_at_path_mut(path),
            Self::NonRust(_) => None,
            Self::Worktrees(g) => find_in_group_mut(g, path, RustProject::rust_info_at_path_mut),
        }
        .into()
    }

    /// Returns the `LintRuns` for the lint-owning node that contains `path`.
    pub(crate) fn lint_at_path(&self, path: &Path) -> RootLintOwnerLookup<&LintRuns> {
        match self {
            Self::Rust(p) => p.lint_at_path(path),
            Self::NonRust(_) => None,
            Self::Worktrees(g) => g.iter_entries().find_map(|p| p.lint_at_path(path)),
        }
        .into()
    }

    pub(crate) fn vendored_at_path(&self, path: &Path) -> RootVendoredPathLookup<&VendoredPackage> {
        match self {
            Self::Rust(p) => p.vendored_at_path(path),
            Self::NonRust(_) => None,
            Self::Worktrees(g) => g.iter_entries().find_map(|p| p.vendored_at_path(path)),
        }
        .into()
    }

    pub(crate) fn vendored_at_path_mut(
        &mut self,
        path: &Path,
    ) -> RootVendoredPathLookup<&mut VendoredPackage> {
        match self {
            Self::Rust(p) => p.vendored_at_path_mut(path),
            Self::NonRust(_) => None,
            Self::Worktrees(g) => find_in_group_mut(g, path, RustProject::vendored_at_path_mut),
        }
        .into()
    }

    pub(crate) fn lint_at_path_mut(&mut self, path: &Path) -> RootLintOwnerLookup<&mut LintRuns> {
        match self {
            Self::Rust(p) => p.lint_at_path_mut(path),
            Self::NonRust(_) => None,
            Self::Worktrees(g) => find_in_group_mut(g, path, RustProject::lint_at_path_mut),
        }
        .into()
    }

    /// Aggregate lint status for this root item.
    ///
    /// For `Worktrees`, aggregates across all entries.
    /// For `Rust`, returns the node's own lint status.
    /// For `NonRust`, returns `NoLog`.
    pub(crate) fn lint_rollup_status(&self) -> LintStatus {
        match self {
            Self::Rust(p) => p
                .lint_at_path(p.path())
                .map_or(LintStatus::NoLog, |lr| lr.status().clone()),
            Self::NonRust(_) => LintStatus::NoLog,
            Self::Worktrees(g) => g.lint_rollup_status(),
        }
    }

    pub(crate) fn collect_project_info(&self) -> Vec<(AbsolutePath, ProjectInfo)> {
        let mut out = Vec::new();
        match self {
            Self::Rust(p) => p.collect_project_info(&mut out),
            Self::NonRust(p) => {
                out.push((p.path().clone(), p.project_info.clone()));
            },
            Self::Worktrees(g) => {
                for entry in g.iter_entries() {
                    entry.collect_project_info(&mut out);
                }
            },
        }
        out
    }

    /// Borrowed `Path` for a member by group/member index (workspace
    /// member or single-live worktree-workspace member).
    pub(crate) fn member_path_ref(
        &self,
        group_index: usize,
        member_index: usize,
    ) -> RootMemberSelection<&Path> {
        match self.resolve_member(group_index, member_index) {
            RootMemberSelection::Selected(member) => {
                RootMemberSelection::Selected(member.path().as_path())
            },
            RootMemberSelection::NoMemberAtSelection => RootMemberSelection::NoMemberAtSelection,
        }
    }

    /// Borrowed `Path` for a vendored package by index.
    pub(crate) fn vendored_path_ref(&self, vendored_index: usize) -> RootVendoredSelection<&Path> {
        match self.resolve_vendored(vendored_index) {
            RootVendoredSelection::Selected(package) => {
                RootVendoredSelection::Selected(package.path().as_path())
            },
            RootVendoredSelection::NoVendoredPackageAtSelection => {
                RootVendoredSelection::NoVendoredPackageAtSelection
            },
        }
    }

    /// Resolve a member `Package` from this item (workspace member or
    /// single-live worktree-workspace member).
    pub(crate) fn resolve_member(
        &self,
        group_index: usize,
        member_index: usize,
    ) -> RootMemberSelection<&Package> {
        let workspace = match self {
            Self::Rust(RustProject::Workspace(workspace)) => workspace,
            Self::Worktrees(group) if !group.renders_as_group() => {
                let LiveWorktreeSelection::Workspace(workspace) = group.live_selection() else {
                    return RootMemberSelection::NoMemberAtSelection;
                };
                workspace
            },
            _ => return RootMemberSelection::NoMemberAtSelection,
        };
        workspace
            .groups()
            .get(group_index)
            .and_then(|group| group.members().get(member_index))
            .map_or(
                RootMemberSelection::NoMemberAtSelection,
                RootMemberSelection::Selected,
            )
    }

    pub(crate) fn resolve_member_vendored(
        &self,
        group_index: usize,
        member_index: usize,
        vendored_index: usize,
    ) -> RootVendoredSelection<&VendoredPackage> {
        let RootMemberSelection::Selected(member) = self.resolve_member(group_index, member_index)
        else {
            return RootVendoredSelection::NoVendoredPackageAtSelection;
        };
        member.vendored().get(vendored_index).map_or(
            RootVendoredSelection::NoVendoredPackageAtSelection,
            RootVendoredSelection::Selected,
        )
    }

    /// Resolve a vendored package from this item (workspace, package,
    /// or single-live worktree workspace/package).
    pub(crate) fn resolve_vendored(
        &self,
        vendored_index: usize,
    ) -> RootVendoredSelection<&VendoredPackage> {
        match self {
            Self::Rust(RustProject::Workspace(ws)) => ws.vendored().get(vendored_index),
            Self::Rust(RustProject::Package(pkg)) => pkg.vendored().get(vendored_index),
            Self::Worktrees(worktree_group) if !worktree_group.renders_as_group() => {
                match worktree_group.live_selection() {
                    LiveWorktreeSelection::Workspace(workspace) => {
                        workspace.vendored().get(vendored_index)
                    },
                    LiveWorktreeSelection::Package(package) => {
                        package.vendored().get(vendored_index)
                    },
                    LiveWorktreeSelection::NoneLive | LiveWorktreeSelection::MultipleLive => None,
                }
            },
            _ => None,
        }
        .map_or(
            RootVendoredSelection::NoVendoredPackageAtSelection,
            RootVendoredSelection::Selected,
        )
    }

    /// All absolute paths for this item (root + worktrees, deduplicated).
    pub(crate) fn unique_paths(&self) -> Vec<AbsolutePath> {
        let mut paths = Vec::new();
        paths.push(self.path().clone());
        if let Self::Worktrees(g) = self {
            for l in &g.linked {
                let p = l.path().clone();
                if !paths.contains(&p) {
                    paths.push(p);
                }
            }
        }
        paths
    }
}

impl From<CargoParseResult> for RootItem {
    fn from(parsed: CargoParseResult) -> Self {
        match parsed {
            CargoParseResult::Workspace(workspace) => Self::Rust(RustProject::Workspace(workspace)),
            CargoParseResult::Package(package) => Self::Rust(RustProject::Package(package)),
        }
    }
}

/// Apply a per-entry mutable accessor across primary + linked, returning the
/// first match. Encapsulates the "find which entry contains `path`, then take
/// `&mut`" pattern used by `at_path_mut` / `lint_at_path_mut` / etc.
fn find_in_group_mut<'a, T, F>(
    group: &'a mut WorktreeGroup,
    path: &Path,
    accessor: F,
) -> Option<&'a mut T>
where
    F: Fn(&'a mut RustProject, &Path) -> Option<&'a mut T>,
    T: ?Sized,
{
    let WorktreeGroup { primary, linked } = group;
    if let Some(found) = accessor(primary, path) {
        return Some(found);
    }
    for entry in linked {
        if let Some(found) = accessor(entry, path) {
            return Some(found);
        }
    }
    None
}
