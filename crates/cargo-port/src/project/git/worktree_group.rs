use std::path::Path;

use super::worktree_status::WorktreeHealth;
use crate::lint::LintStatus;
use crate::project::ProjectFields;
use crate::project::cargo::Package;
use crate::project::cargo::RustProject;
use crate::project::cargo::VendoredPackage;
use crate::project::cargo::Workspace;
use crate::project::paths::AbsolutePath;
use crate::project::paths::DisplayPath;
use crate::project::status::Visibility;

pub(crate) enum LiveWorktreeSelection<'a> {
    NoneLive,
    MultipleLive,
    Workspace(&'a Workspace),
    Package(&'a Package),
}

pub(crate) enum WorktreeEntryLookup<T> {
    IndexOutOfRange,
    Found(T),
}

impl<T> WorktreeEntryLookup<T> {
    fn map<U>(self, project: impl FnOnce(T) -> U) -> WorktreeEntryLookup<U> {
        match self {
            Self::IndexOutOfRange => WorktreeEntryLookup::IndexOutOfRange,
            Self::Found(value) => WorktreeEntryLookup::Found(project(value)),
        }
    }

    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Found(value) => Some(value),
            Self::IndexOutOfRange => None,
        }
    }
}

pub(crate) enum WorktreeMemberLookup<T> {
    CheckoutOutOfRange,
    CheckoutIsPackage,
    GroupOutOfRange,
    MemberOutOfRange,
    Found(T),
}

impl<T> WorktreeMemberLookup<T> {
    fn map<U>(self, project: impl FnOnce(T) -> U) -> WorktreeMemberLookup<U> {
        match self {
            Self::CheckoutOutOfRange => WorktreeMemberLookup::CheckoutOutOfRange,
            Self::CheckoutIsPackage => WorktreeMemberLookup::CheckoutIsPackage,
            Self::GroupOutOfRange => WorktreeMemberLookup::GroupOutOfRange,
            Self::MemberOutOfRange => WorktreeMemberLookup::MemberOutOfRange,
            Self::Found(value) => WorktreeMemberLookup::Found(project(value)),
        }
    }

    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Found(value) => Some(value),
            Self::CheckoutOutOfRange
            | Self::CheckoutIsPackage
            | Self::GroupOutOfRange
            | Self::MemberOutOfRange => None,
        }
    }
}

pub(crate) enum WorktreeVendoredLookup<T> {
    CheckoutOutOfRange,
    VendoredOutOfRange,
    Found(T),
}

impl<T> WorktreeVendoredLookup<T> {
    fn map<U>(self, project: impl FnOnce(T) -> U) -> WorktreeVendoredLookup<U> {
        match self {
            Self::CheckoutOutOfRange => WorktreeVendoredLookup::CheckoutOutOfRange,
            Self::VendoredOutOfRange => WorktreeVendoredLookup::VendoredOutOfRange,
            Self::Found(value) => WorktreeVendoredLookup::Found(project(value)),
        }
    }

    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Found(value) => Some(value),
            Self::CheckoutOutOfRange | Self::VendoredOutOfRange => None,
        }
    }
}

pub(crate) enum WorktreeMemberVendoredLookup<T> {
    CheckoutOutOfRange,
    CheckoutIsPackage,
    GroupOutOfRange,
    MemberOutOfRange,
    VendoredOutOfRange,
    Found(T),
}

impl<T> WorktreeMemberVendoredLookup<T> {
    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Found(value) => Some(value),
            Self::CheckoutOutOfRange
            | Self::CheckoutIsPackage
            | Self::GroupOutOfRange
            | Self::MemberOutOfRange
            | Self::VendoredOutOfRange => None,
        }
    }
}

/// A worktree group: primary checkout + linked worktree checkouts.
///
/// Each entry independently carries its own project kind (`Workspace` or
/// `Package`). Mixed-kind groups arise during workspace conversion when one
/// checkout has been converted and another has not.
#[derive(Clone)]
pub(crate) struct WorktreeGroup {
    pub primary: RustProject,
    pub linked:  Vec<RustProject>,
}

impl WorktreeGroup {
    pub(crate) const fn new(primary: RustProject, linked: Vec<RustProject>) -> Self {
        Self { primary, linked }
    }

    pub(crate) fn primary_path(&self) -> &AbsolutePath { self.primary.path() }

    pub(crate) fn derived_visibility(&self) -> Visibility {
        if self.visible_entry_count() > 0 {
            return Visibility::Visible;
        }
        if self.has_deleted_entry() {
            return Visibility::Deleted;
        }
        Visibility::Dismissed
    }

    pub(crate) fn primary_worktree_health(&self) -> WorktreeHealth {
        self.primary.worktree_health()
    }

    pub(crate) fn live_entry_count(&self) -> usize {
        self.iter_visibility()
            .filter(|v| !matches!(v, Visibility::Dismissed))
            .count()
    }

    fn has_deleted_entry(&self) -> bool { self.iter_visibility().any(|v| v == Visibility::Deleted) }

    pub(crate) fn visible_entry_count(&self) -> usize {
        self.iter_visibility()
            .filter(|v| *v == Visibility::Visible)
            .count()
    }

    pub(crate) fn renders_as_group(&self) -> bool { self.live_entry_count() > 1 }

    /// Iterate every entry (primary + linked) in canonical order.
    pub(crate) fn iter_entries(&self) -> impl Iterator<Item = &RustProject> + '_ {
        std::iter::once(&self.primary).chain(self.linked.iter())
    }

    /// Deleted entries remain live until the user dismisses them.
    pub(crate) fn live_selection(&self) -> LiveWorktreeSelection<'_> {
        let mut live = self
            .iter_entries()
            .filter(|entry| entry.visibility() != Visibility::Dismissed);
        let Some(first) = live.next() else {
            return LiveWorktreeSelection::NoneLive;
        };
        if live.next().is_some() {
            return LiveWorktreeSelection::MultipleLive;
        }
        match first {
            RustProject::Workspace(workspace) => LiveWorktreeSelection::Workspace(workspace),
            RustProject::Package(package) => LiveWorktreeSelection::Package(package),
        }
    }

    /// Aggregate lint status across all worktree entries (primary + linked).
    ///
    /// `Running` takes priority: if any entry is actively running, the rollup
    /// reports `Running` so the user sees that work is in progress.
    pub(crate) fn lint_rollup_status(&self) -> LintStatus {
        let statuses: Vec<LintStatus> = self
            .iter_entries()
            .filter(|entry| entry.visibility() == Visibility::Visible)
            .map(|entry| entry.rust_info().lint_runs.status())
            .cloned()
            .collect();
        let running: Vec<LintStatus> = statuses
            .iter()
            .filter(|s| matches!(s, LintStatus::Running(..)))
            .cloned()
            .collect();
        if !running.is_empty() {
            return LintStatus::aggregate(running);
        }
        LintStatus::aggregate(statuses)
    }

    /// Iterate the group's checkout paths in canonical order: primary first,
    /// then each linked checkout.
    pub(crate) fn iter_paths(&self) -> impl Iterator<Item = &AbsolutePath> + '_ {
        self.iter_entries().map(ProjectFields::path)
    }

    /// Iterate the visibility of every entry (primary + linked) in canonical
    /// order.
    fn iter_visibility(&self) -> impl Iterator<Item = Visibility> + '_ {
        self.iter_entries().map(ProjectFields::visibility)
    }

    /// Index zero selects the primary checkout. Linked checkouts start at index one.
    pub(crate) fn entry(&self, index: usize) -> WorktreeEntryLookup<&RustProject> {
        if index == 0 {
            return WorktreeEntryLookup::Found(&self.primary);
        }
        self.linked.get(index - 1).map_or(
            WorktreeEntryLookup::IndexOutOfRange,
            WorktreeEntryLookup::Found,
        )
    }

    pub(crate) fn member_ref(
        &self,
        worktree_index: usize,
        group_index: usize,
        member_index: usize,
    ) -> WorktreeMemberLookup<&Package> {
        let workspace = match self.entry(worktree_index) {
            WorktreeEntryLookup::Found(RustProject::Workspace(workspace)) => workspace,
            WorktreeEntryLookup::Found(RustProject::Package(_)) => {
                return WorktreeMemberLookup::CheckoutIsPackage;
            },
            WorktreeEntryLookup::IndexOutOfRange => {
                return WorktreeMemberLookup::CheckoutOutOfRange;
            },
        };
        let Some(group) = workspace.groups().get(group_index) else {
            return WorktreeMemberLookup::GroupOutOfRange;
        };
        group.members().get(member_index).map_or(
            WorktreeMemberLookup::MemberOutOfRange,
            WorktreeMemberLookup::Found,
        )
    }

    pub(crate) fn vendored_ref(
        &self,
        worktree_index: usize,
        vendored_index: usize,
    ) -> WorktreeVendoredLookup<&VendoredPackage> {
        let WorktreeEntryLookup::Found(entry) = self.entry(worktree_index) else {
            return WorktreeVendoredLookup::CheckoutOutOfRange;
        };
        entry.rust_info().vendored().get(vendored_index).map_or(
            WorktreeVendoredLookup::VendoredOutOfRange,
            WorktreeVendoredLookup::Found,
        )
    }

    pub(crate) fn member_vendored_ref(
        &self,
        worktree_index: usize,
        group_index: usize,
        member_index: usize,
        vendored_index: usize,
    ) -> WorktreeMemberVendoredLookup<&VendoredPackage> {
        match self.member_ref(worktree_index, group_index, member_index) {
            WorktreeMemberLookup::CheckoutOutOfRange => {
                WorktreeMemberVendoredLookup::CheckoutOutOfRange
            },
            WorktreeMemberLookup::CheckoutIsPackage => {
                WorktreeMemberVendoredLookup::CheckoutIsPackage
            },
            WorktreeMemberLookup::GroupOutOfRange => WorktreeMemberVendoredLookup::GroupOutOfRange,
            WorktreeMemberLookup::MemberOutOfRange => {
                WorktreeMemberVendoredLookup::MemberOutOfRange
            },
            WorktreeMemberLookup::Found(member) => member.vendored().get(vendored_index).map_or(
                WorktreeMemberVendoredLookup::VendoredOutOfRange,
                WorktreeMemberVendoredLookup::Found,
            ),
        }
    }

    /// Display path for a single worktree entry (0 = primary).
    pub(crate) fn worktree_display_path(&self, wi: usize) -> WorktreeEntryLookup<DisplayPath> {
        self.entry(wi).map(ProjectFields::display_path)
    }

    /// Display path for a member inside a worktree workspace entry.
    pub(crate) fn worktree_member_display_path(
        &self,
        wi: usize,
        gi: usize,
        mi: usize,
    ) -> WorktreeMemberLookup<DisplayPath> {
        self.member_ref(wi, gi, mi).map(ProjectFields::display_path)
    }

    /// Display path for a vendored package inside a worktree entry.
    pub(crate) fn worktree_vendored_display_path(
        &self,
        wi: usize,
        vi: usize,
    ) -> WorktreeVendoredLookup<DisplayPath> {
        self.vendored_ref(wi, vi).map(ProjectFields::display_path)
    }

    /// Owned absolute path for a worktree entry.
    pub(crate) fn worktree_abs_path(&self, wi: usize) -> WorktreeEntryLookup<AbsolutePath> {
        self.entry(wi).map(|p| p.path().clone())
    }

    /// Owned absolute path for a member inside a worktree workspace entry.
    pub(crate) fn worktree_member_abs_path(
        &self,
        wi: usize,
        gi: usize,
        mi: usize,
    ) -> WorktreeMemberLookup<AbsolutePath> {
        self.member_ref(wi, gi, mi).map(|p| p.path().clone())
    }

    /// Owned absolute path for a vendored package inside a worktree entry.
    pub(crate) fn worktree_vendored_abs_path(
        &self,
        wi: usize,
        vi: usize,
    ) -> WorktreeVendoredLookup<AbsolutePath> {
        self.vendored_ref(wi, vi).map(|p| p.path().clone())
    }

    /// Borrowed `Path` for a worktree entry.
    pub(crate) fn worktree_path_ref(&self, wi: usize) -> WorktreeEntryLookup<&Path> {
        self.entry(wi).map(|p| p.path().as_path())
    }

    /// Borrowed `Path` for a member inside a worktree workspace entry.
    pub(crate) fn worktree_member_path_ref(
        &self,
        wi: usize,
        gi: usize,
        mi: usize,
    ) -> WorktreeMemberLookup<&Path> {
        self.member_ref(wi, gi, mi).map(|p| p.path().as_path())
    }

    /// Borrowed `Path` for a vendored package inside a worktree entry.
    pub(crate) fn worktree_vendored_path_ref(
        &self,
        wi: usize,
        vi: usize,
    ) -> WorktreeVendoredLookup<&Path> {
        self.vendored_ref(wi, vi).map(|p| p.path().as_path())
    }

    /// Lint status for a single worktree entry by index (0 = primary).
    pub(crate) fn lint_status_for_worktree(&self, worktree_index: usize) -> LintStatus {
        match self.entry(worktree_index) {
            WorktreeEntryLookup::Found(entry) => entry.rust_info().lint_runs.status().clone(),
            WorktreeEntryLookup::IndexOutOfRange => LintStatus::NoLog,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::path::PathBuf;

    use super::*;

    fn pkg(path: &str) -> RustProject {
        RustProject::Package(Package {
            path: AbsolutePath::from(Path::new(path)),
            ..Package::default()
        })
    }

    fn ws(path: &str) -> RustProject {
        RustProject::Workspace(Workspace {
            path: AbsolutePath::from(Path::new(path)),
            ..Workspace::default()
        })
    }

    fn p(path: &str) -> PathBuf { crate::project::normalize_test_path(Path::new(path)) }

    #[test]
    fn projections_keep_the_lookup_failure() {
        let group = WorktreeGroup::new(pkg("/abs/main"), vec![ws("/abs/linked")]);
        assert!(matches!(
            group.live_selection(),
            LiveWorktreeSelection::MultipleLive
        ));
        assert!(matches!(
            group.worktree_path_ref(2),
            WorktreeEntryLookup::IndexOutOfRange
        ));
        assert!(matches!(
            group.worktree_member_abs_path(0, 0, 0),
            WorktreeMemberLookup::CheckoutIsPackage
        ));
        assert!(matches!(
            group.worktree_member_display_path(1, 0, 0),
            WorktreeMemberLookup::GroupOutOfRange
        ));
        assert!(matches!(
            group.worktree_vendored_path_ref(1, 0),
            WorktreeVendoredLookup::VendoredOutOfRange
        ));
        assert!(matches!(
            group.member_vendored_ref(2, 0, 0, 0),
            WorktreeMemberVendoredLookup::CheckoutOutOfRange
        ));
    }

    #[test]
    fn iter_paths_yields_entries_in_canonical_order() {
        for (group, expected) in [
            (
                WorktreeGroup::new(
                    pkg("/abs/main"),
                    vec![pkg("/abs/feat-a"), pkg("/abs/feat-b")],
                ),
                vec![p("/abs/main"), p("/abs/feat-a"), p("/abs/feat-b")],
            ),
            (
                WorktreeGroup::new(ws("/abs/ws-main"), vec![ws("/abs/ws-feat")]),
                vec![p("/abs/ws-main"), p("/abs/ws-feat")],
            ),
            (
                WorktreeGroup::new(pkg("/abs/solo"), Vec::new()),
                vec![p("/abs/solo")],
            ),
            (
                WorktreeGroup::new(pkg("/abs/main"), vec![ws("/abs/api-fix")]),
                vec![p("/abs/main"), p("/abs/api-fix")],
            ),
        ] {
            let paths: Vec<PathBuf> = group
                .iter_paths()
                .map(|path| path.as_path().to_path_buf())
                .collect();
            assert_eq!(paths, expected);
        }
    }
}
