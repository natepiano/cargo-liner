use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::HashSet;
use std::ops::Index;
use std::path::Path;

use VisibleRow::GroupHeader;
use VisibleRow::Member;
use VisibleRow::MemberVendored;
use VisibleRow::Root;
use VisibleRow::Submodule;
use VisibleRow::Vendored;
use VisibleRow::WorktreeEntry;
use VisibleRow::WorktreeGroupHeader;
use VisibleRow::WorktreeMember;
use VisibleRow::WorktreeMemberVendored;
use VisibleRow::WorktreeVendored;
use indexmap::map::Values;
use indexmap::map::ValuesMut;
use tui_pane::ExpansionChange;
use tui_pane::ExpansionModel;
use tui_pane::ExpansionTree;
use tui_pane::RowExpansion;
use tui_pane::RowParent;
use tui_pane::RowPressResult;

use super::expand_state;
use super::expand_state::ExpandTarget;
use super::expand_state::ExpansionKeyLayout;
use super::grouping;
use super::grouping::ProjectPlacement;
use super::visible_rows;
use super::visible_rows::ExpandKey;
use super::visible_rows::LegacyRootExpansion;
use super::visible_rows::LegacyRootExpansionKind;
use super::visible_rows::VisibleRow;
use crate::ci::CiRun;
use crate::ci::CiStatus;
use crate::config::NonRustInclusion;
use crate::http::RepositoryDescription;
use crate::lint::LintRuns;
use crate::project;
use crate::project::AbsolutePath;
use crate::project::Cargo;
use crate::project::CheckoutInfo;
use crate::project::CratesIoRelease;
use crate::project::DiskMeasurement;
use crate::project::DisplayPath;
use crate::project::EntryRepository;
use crate::project::GitHubDescription;
use crate::project::GitRepo;
use crate::project::GitStatus;
use crate::project::HeadBranch;
use crate::project::LanguageStats;
use crate::project::MemberGroup;
use crate::project::OwnerRepo;
use crate::project::Package;
use crate::project::PackageDeclaredName;
use crate::project::PackageRecord;
use crate::project::PrimaryRemoteUrl;
use crate::project::ProjectCiData;
use crate::project::ProjectCiInfoAccess;
use crate::project::ProjectEntry;
use crate::project::ProjectFields;
use crate::project::ProjectInfo;
use crate::project::ProjectLanguageScan;
use crate::project::ProjectName;
use crate::project::ProjectPrData;
use crate::project::ProjectPrInfo;
use crate::project::PullRequestInfoAccess;
use crate::project::RemoteFetchUrl;
use crate::project::RepoInfo;
use crate::project::RootCiDisplayStatus;
use crate::project::RootCiPathStatus;
use crate::project::RootItem;
use crate::project::RustInfo;
use crate::project::RustProject;
use crate::project::TestCounts;
use crate::project::VendoredPackage;
use crate::project::Visibility;
use crate::project::Workspace;
use crate::project::WorkspaceMetadata;
use crate::project::WorktreeBadgeSuffix;
use crate::project::WorktreeGroup;
use crate::project::WorktreeStatus;
use crate::scan::ProjectStorage;
use crate::tui::app::CiRunDisplayMode;
use crate::tui::app::CleanSelection;
use crate::tui::app::SelectionPaths;
use crate::tui::app::SelectionSync;
use crate::tui::columns::LintColumnStatus;
use crate::tui::columns::ProjectListWidths;
use crate::tui::columns::RowLifecycle;
use crate::tui::dismiss_target::DismissTarget;
use crate::tui::panes;
use crate::tui::panes::GitReadHealth;
use crate::tui::project_list_state::CheckoutLocation;
use crate::tui::project_list_state::DiskCacheKey;
use crate::tui::project_list_state::FitWidthsCacheKey;
use crate::tui::project_list_state::LintRuntimeRootEntry;
use crate::tui::project_list_state::ListCacheState;
use crate::tui::project_list_state::ProjectList;
use crate::tui::project_list_state::ProjectLocation;
use crate::tui::project_list_state::ProjectNodeLocation;
use crate::tui::project_list_state::RepositoryLocation;
use crate::tui::project_list_state::RustOwnerLocation;
use crate::tui::project_list_state::SyncResolution;
use crate::tui::state::CheckoutProbe;
use crate::tui::state::Ci;
use crate::tui::state::CiApplicability;
use crate::tui::state::CiStatusLookup;
use crate::tui::state::RepoBranchProbe;

fn project_lint_is_running(project: &RustProject) -> bool {
    project.visibility() == Visibility::Visible
        && matches!(
            project.lint_at_path(project.path()).map(LintRuns::status),
            Some(crate::lint::LintStatus::Running(..))
        )
}

fn push_unique_path(paths: &mut Vec<AbsolutePath>, path: &AbsolutePath) {
    if !paths.contains(path) {
        paths.push(path.clone());
    }
}

/// Whether a typed visible row still resolves to the display path a caller
/// needs to freeze into a confirmation or render pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ProjectListRowDisplayPathResolution {
    /// The row remains present and supplies its display path.
    Resolved(DisplayPath),
    /// The row no longer resolves through the current project list.
    Unavailable,
}

impl From<Option<DisplayPath>> for ProjectListRowDisplayPathResolution {
    fn from(display_path: Option<DisplayPath>) -> Self {
        display_path.map_or(Self::Unavailable, Self::Resolved)
    }
}

/// The path index distinguishes absent paths from invalid stored routes.
pub(in crate::tui) enum ProjectPathLookup<T> {
    Found(T),
    UnknownPath,
    StaleRoute,
}

#[cfg(test)]
mod lookup_test_support {
    #![allow(clippy::panic, reason = "tests require a valid indexed project")]

    use super::ProjectPathLookup;

    impl<T> ProjectPathLookup<T> {
        pub(in crate::tui) fn expect_found(self, context: &str) -> T {
            match self {
                Self::Found(value) => value,
                Self::UnknownPath => panic!("unknown project path: {context}"),
                Self::StaleRoute => panic!("stale project route: {context}"),
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::tui) enum ReplacementExpansion {
    RestoreSavedTargets,
    #[cfg(test)]
    KeepValidKeys,
}

fn retain_info(info: &mut ProjectInfo) -> bool {
    info.submodules
        .retain_mut(|child| retain_info(&mut child.project_info));
    info.visibility != Visibility::Visible || !info.submodules.is_empty()
}

fn retain_rust_info(info: &mut RustInfo) -> bool {
    let retained = retain_info(&mut info.project_info);
    info.vendored
        .retain_mut(|child| retain_info(&mut child.project_info));
    retained || !info.vendored.is_empty()
}

fn retain_package(package: &mut Package) -> bool { retain_rust_info(&mut package.rust) }

fn retain_rust_project(project: &mut RustProject) -> bool {
    let retained = retain_rust_info(project.rust_info_mut());
    match project {
        RustProject::Workspace(workspace) => {
            for group in &mut workspace.groups {
                group.members_mut().retain_mut(retain_package);
            }
            workspace.groups.retain(|group| !group.members().is_empty());
            retained || !workspace.groups.is_empty()
        },
        RustProject::Package(_) => retained,
    }
}

fn retain_root(root: &mut RootItem) -> bool {
    match root {
        RootItem::Rust(project) => retain_rust_project(project),
        RootItem::NonRust(project) => retain_info(project),
        RootItem::Worktrees(group) => {
            let retained = retain_rust_project(&mut group.primary);
            group.linked.retain_mut(retain_rust_project);
            retained || !group.linked.is_empty()
        },
    }
}

/// Keep deletion states during individual project refreshes.
fn retain_deletion_states(mut root: RootItem) -> Option<RootItem> {
    retain_root(&mut root).then_some(root)
}

fn preserve_replacement_deletion_states(
    current: &mut RootItem,
    previous: RootItem,
    inline_dirs: &[String],
) {
    if let Some(retained) = retain_deletion_states(previous) {
        merge_retained_root(current, retained, inline_dirs);
    }
}

fn preserve_submodule_deletion_states(
    current: &mut Vec<crate::project::Submodule>,
    previous: Vec<crate::project::Submodule>,
) {
    merge_by_path(
        current,
        previous
            .into_iter()
            .filter(|child| child.visibility() != Visibility::Visible),
        |current, retained| {
            current.project_info = retained.project_info;
        },
    );
}

fn merge_retained_info(current: &mut ProjectInfo, retained: ProjectInfo) {
    if retained.visibility == Visibility::Visible {
        merge_retained_children(&mut current.submodules, retained.submodules);
    } else {
        *current = retained;
    }
}

fn merge_by_path<T: ProjectFields>(
    current: &mut Vec<T>,
    retained: impl IntoIterator<Item = T>,
    mut merge: impl FnMut(&mut T, T),
) {
    for retained in retained {
        if let Some(current) = current
            .iter_mut()
            .find(|current| current.path() == retained.path())
        {
            merge(current, retained);
        } else {
            current.push(retained);
        }
    }
}

fn merge_retained_children<T: ProjectFields>(current: &mut Vec<T>, retained: Vec<T>) {
    merge_by_path(current, retained, |current, retained| *current = retained);
}

pub(super) fn merge_retained_rust_info(current: &mut RustInfo, retained: RustInfo) {
    merge_retained_info(&mut current.project_info, retained.project_info);
    merge_retained_children(&mut current.vendored, retained.vendored);
}

fn merge_retained_rust(
    current: &mut RustProject,
    mut retained: RustProject,
    inline_dirs: &[String],
) {
    merge_retained_rust_info(
        current.rust_info_mut(),
        std::mem::take(retained.rust_info_mut()),
    );
    if let RustProject::Workspace(mut retained_workspace) = retained {
        match current {
            RustProject::Workspace(workspace) => {
                let mut members: Vec<_> = std::mem::take(&mut workspace.groups)
                    .into_iter()
                    .flat_map(crate::project::MemberGroup::into_members)
                    .collect();
                let retained_members = std::mem::take(&mut retained_workspace.groups)
                    .into_iter()
                    .flat_map(crate::project::MemberGroup::into_members);
                merge_by_path(&mut members, retained_members, |current, retained| {
                    merge_retained_rust_info(&mut current.rust, retained.rust);
                });
                grouping::replace_workspace_members(workspace, members, inline_dirs);
            },
            RustProject::Package(_) => {
                retained_workspace.rust = std::mem::take(current.rust_info_mut());
                *current = RustProject::Workspace(retained_workspace);
            },
        }
    }
}

fn merge_retained_root(current: &mut RootItem, retained: RootItem, inline_dirs: &[String]) {
    match (current, retained) {
        (RootItem::Rust(current), RootItem::Rust(retained)) => {
            merge_retained_rust(current, retained, inline_dirs);
        },
        (RootItem::Worktrees(current), RootItem::Worktrees(retained)) => {
            merge_retained_rust(&mut current.primary, retained.primary, inline_dirs);
            merge_by_path(&mut current.linked, retained.linked, |current, retained| {
                merge_retained_rust(current, retained, inline_dirs);
            });
        },
        (current @ RootItem::Rust(_), RootItem::Worktrees(retained)) => {
            merge_retained_root(current, RootItem::Rust(retained.primary), inline_dirs);
            for linked in retained.linked {
                if let ProjectPlacement::Unplaced(item) =
                    grouping::try_attach_worktree(current, Box::new(RootItem::Rust(linked)))
                    && let RootItem::Rust(linked) = *item
                {
                    match current {
                        RootItem::Worktrees(group) => group.linked.push(linked),
                        RootItem::Rust(primary) => {
                            let primary = std::mem::replace(
                                primary,
                                RustProject::Package(Package::default()),
                            );
                            *current =
                                RootItem::Worktrees(WorktreeGroup::new(primary, vec![linked]));
                        },
                        RootItem::NonRust(_) => {},
                    }
                }
            }
        },
        (RootItem::Worktrees(current), RootItem::Rust(retained)) => {
            merge_retained_rust(&mut current.primary, retained, inline_dirs);
        },
        (
            current @ RootItem::NonRust(_),
            retained @ (RootItem::Rust(_) | RootItem::Worktrees(_)),
        ) => {
            // Keep the Rust container while it owns retained members or worktrees.
            let previous = std::mem::replace(current, retained);
            if let RootItem::NonRust(mut fresh) = previous
                && let Some(info) = current.at_path_mut(fresh.path())
            {
                let retained_info = std::mem::take(info);
                let mut fresh_info = std::mem::take(&mut *fresh);
                merge_retained_info(&mut fresh_info, retained_info);
                *info = fresh_info;
            }
        },
        (current, RootItem::NonRust(mut retained)) => {
            if let Some(info) = current.at_path_mut(retained.path()) {
                merge_retained_info(info, std::mem::take(&mut *retained));
            }
        },
    }
}

impl ProjectList {
    pub(in crate::tui) fn new(items: Vec<RootItem>) -> Self {
        let mut projects = Self {
            roots: items
                .into_iter()
                .map(|item| {
                    let entry = ProjectEntry::new(item);
                    (entry.root_item.path().clone(), entry)
                })
                .collect(),
            ..Self::default()
        };
        projects.rebuild_path_index();
        projects
    }

    /// Production-only seeding: load `last_selected` from the terminal-state
    /// file and stamp lint column visibility into the column-width cache.
    /// Tests build via `ProjectList::new` / `ProjectList::default` and skip
    /// this side-effecting initialization.
    pub(in crate::tui) fn init_runtime_state(&mut self, lint_column: LintColumnStatus) {
        self.paths = SelectionPaths::new();
        self.reset_fit_widths(lint_column);
    }

    // `len`, `is_empty`, `iter` and indexed access expose the `ProjectList::roots` collection.

    pub(in crate::tui) fn len(&self) -> usize { self.roots.len() }

    pub(in crate::tui) fn is_empty(&self) -> bool { self.roots.is_empty() }

    pub(in crate::tui) fn iter(&self) -> Values<'_, AbsolutePath, ProjectEntry> {
        self.roots.values()
    }

    /// Return no total while any visible root has no measurement.
    pub(in crate::tui) fn visible_disk_total(&self) -> DiskMeasurement {
        self.cached_visible_rows
            .iter()
            .filter_map(|row| match row {
                VisibleRow::Root { node_index } => self
                    .get(*node_index)
                    .filter(|entry| !self.is_deleted(entry.root_item.path())),
                _ => None,
            })
            .try_fold(0_u64, |total, entry| {
                Some(total.saturating_add(entry.root_item.disk_usage_bytes()?))
            })
            .map_or(DiskMeasurement::NotMeasured, DiskMeasurement::TotalOnly)
    }

    /// Mounted-volume probe paths for all currently visible top-level rows.
    pub(in crate::tui) fn visible_project_storage_paths(&self) -> Vec<AbsolutePath> {
        let mut paths = Vec::new();
        for row in &self.cached_visible_rows {
            let VisibleRow::Root { node_index } = row else {
                continue;
            };
            let Some(entry) = self.get(*node_index) else {
                continue;
            };
            match &entry.root_item {
                RootItem::Worktrees(group) if group.renders_as_group() => {
                    for worktree in group.iter_entries() {
                        if worktree.visibility() == Visibility::Visible {
                            push_unique_path(&mut paths, worktree.path());
                        }
                    }
                },
                root => push_unique_path(&mut paths, root.path()),
            }
        }
        paths
    }

    /// Stored result of the latest visible-project volume probe.
    pub(in crate::tui) const fn project_storage(&self) -> ProjectStorage { self.storage }

    /// Accept a volume probe only while it still describes the current roots.
    pub(in crate::tui) fn set_project_storage(
        &mut self,
        paths: &[AbsolutePath],
        storage: ProjectStorage,
    ) {
        if self.visible_project_storage_paths() == paths {
            self.storage = storage;
        }
    }

    /// Disk bytes rendered by one visible row, excluding label-only group rows.
    pub(in crate::tui) fn visible_row_disk_usage(&self, row: VisibleRow) -> Option<u64> {
        match row {
            VisibleRow::Root { node_index } => self
                .get(node_index)
                .and_then(|entry| entry.root_item.disk_usage_bytes()),
            VisibleRow::GroupHeader { .. } | VisibleRow::WorktreeGroupHeader { .. } => None,
            row => self
                .path_for_row(row)
                .and_then(|path| match self.at_path(path) {
                    ProjectPathLookup::Found(info) => info.disk.total(),
                    ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => None,
                }),
        }
    }

    /// Install the scanned hierarchy and its index without previous deletion states.
    pub(in crate::tui) fn replace_roots_from(
        &mut self,
        replacement: Self,
        expansion: ReplacementExpansion,
    ) {
        self.roots = replacement.roots;
        self.path_index = replacement.path_index;
        self.row_generation += 1;
        match expansion {
            ReplacementExpansion::RestoreSavedTargets => self.expanded.reset(),
            #[cfg(test)]
            ReplacementExpansion::KeepValidKeys => {
                let keys: HashSet<_> = self
                    .expandable_rows()
                    .chain(WorktreeContainerExpansion(self).expandable_rows())
                    .map(|(key, _)| key)
                    .collect();
                self.expanded.retain(|key| keys.contains(key));
            },
        }
    }

    /// Split-borrow accessor for bulk-expansion paths that need to inspect
    /// the tree structure while mutating the expansion set. Used by
    /// `App::expand_all`, `App::expand_path_in_tree`, and the legacy-root
    /// migration in `async_tasks::tree`.
    fn iter_with_expanded_mut(
        &mut self,
    ) -> (
        Values<'_, AbsolutePath, ProjectEntry>,
        &mut ExpansionModel<ExpandKey>,
    ) {
        let Self {
            roots, expanded, ..
        } = self;
        (roots.values(), expanded)
    }

    #[cfg(test)]
    pub fn first(&self) -> Option<&ProjectEntry> { self.roots.first().map(|(_, entry)| entry) }

    pub(in crate::tui) fn get(&self, index: usize) -> Option<&ProjectEntry> {
        self.roots.get_index(index).map(|(_, entry)| entry)
    }

    pub(in crate::tui) fn resolved_root_labels(&self, include_non_rust: bool) -> Vec<String> {
        let mut labels: Vec<String> = self
            .roots
            .values()
            .map(|entry| entry.root_item.root_directory_name().into_string())
            .collect();
        let mut collision_sets: HashMap<String, Vec<usize>> = HashMap::new();

        for (index, entry) in self.roots.values().enumerate() {
            if matches!(entry.root_item.visibility(), Visibility::Dismissed) {
                continue;
            }
            if !include_non_rust && !entry.root_item.is_rust() {
                continue;
            }
            collision_sets
                .entry(entry.root_item.root_directory_name().into_string())
                .or_default()
                .push(index);
        }

        for indices in collision_sets
            .into_values()
            .filter(|indices| indices.len() > 1)
        {
            let suffixes = grouping::differing_path_labels(
                &indices
                    .iter()
                    .map(|&index| self.roots[index].root_item.display_path().into_string())
                    .collect::<Vec<_>>(),
            );
            for (index, suffix) in indices.into_iter().zip(suffixes) {
                labels[index] = format!("{} [{suffix}]", labels[index]);
            }
        }

        for (label, entry) in labels.iter_mut().zip(self.roots.values()) {
            if let WorktreeBadgeSuffix::Shown(suffix) = entry.root_item.worktree_badge_suffix() {
                label.push_str(&suffix);
            }
        }

        labels
    }

    pub(in crate::tui) fn git_directories(&self) -> Vec<AbsolutePath> {
        self.roots
            .values()
            .filter_map(|entry| entry.root_item.git_directory().into_option())
            .collect()
    }

    // `for_each_leaf` and `for_each_leaf_path` traverse projects beneath `roots`.

    /// Iterate all leaf-level projects from the hierarchy.
    ///
    /// For `Rust`, `NonRust`: yields the entry directly.
    /// For worktree groups: yields primary and each linked leaf wrapped in
    /// a synthesized `ProjectEntry` whose `item` is `Rust(Workspace(..))`
    /// or `Rust(Package(..))`. The synthesized entries share the outer
    /// `git_repo` via clone so each leaf sees the same repo-level data.
    pub(in crate::tui) fn for_each_leaf(&self, mut f: impl FnMut(&ProjectEntry)) {
        for entry in self.roots.values() {
            match &entry.root_item {
                RootItem::Worktrees(group) => {
                    for project in group.iter_entries() {
                        f(&ProjectEntry::with_repo(
                            RootItem::Rust(project.clone()),
                            entry.git_repo.clone(),
                        ));
                    }
                },
                _ => f(entry),
            }
        }
    }

    /// Zero-allocation leaf path iteration. Yields `(path, is_rust)` for
    /// every leaf project without cloning any `RootItem`.
    pub(in crate::tui) fn for_each_leaf_path(&self, mut f: impl FnMut(&Path, bool)) {
        for entry in self.roots.values() {
            match &entry.root_item {
                RootItem::Worktrees(group) => {
                    for project in group.iter_entries() {
                        f(project.path(), true);
                    }
                },
                other => f(other.path(), other.is_rust()),
            }
        }
    }

    /// Rebuild routes only when the hierarchy changes; data writes keep routes valid.
    pub(in crate::tui) fn rebuild_path_index(&mut self) {
        self.row_generation += 1;
        let mut previous = std::mem::take(&mut self.path_index);
        let mut index: HashMap<AbsolutePath, ProjectLocation> =
            HashMap::with_capacity(previous.capacity().max(self.roots.len()));
        for (root_index, entry) in self.roots.values().enumerate() {
            let mut add = |path: &AbsolutePath, checkout, node| {
                let repository = match node {
                    ProjectNodeLocation::Submodule(index) => {
                        RepositoryLocation::Submodule { root_index, index }
                    },
                    _ => RepositoryLocation::ContainingRoot,
                };
                if let Some(location) = index.get_mut(path) {
                    if matches!(location.repository, RepositoryLocation::ContainingRoot)
                        && matches!(repository, RepositoryLocation::Submodule { .. })
                    {
                        location.repository = repository;
                    }
                } else {
                    let key = previous
                        .remove_entry(path)
                        .map_or_else(|| path.clone(), |(key, _)| key);
                    index.insert(
                        key,
                        ProjectLocation {
                            root_index,
                            checkout,
                            node,
                            repository,
                        },
                    );
                }
            };
            match &entry.root_item {
                RootItem::Rust(project) => {
                    index_rust_project(project, CheckoutLocation::Root, &mut add);
                },
                RootItem::NonRust(project) => add(
                    project.path(),
                    CheckoutLocation::Root,
                    ProjectNodeLocation::NonRust,
                ),
                RootItem::Worktrees(group) => {
                    index_rust_project(&group.primary, CheckoutLocation::Primary, &mut add);
                    for (linked, project) in group.linked.iter().enumerate() {
                        index_rust_project(project, CheckoutLocation::Linked(linked), &mut add);
                    }
                },
            }
            for (submodule, project) in entry.root_item.submodules().iter().enumerate() {
                add(
                    &project.path,
                    CheckoutLocation::Root,
                    ProjectNodeLocation::Submodule(submodule),
                );
            }
        }
        // Preserve the direct-root precedence of IndexMap::get even when
        // a scan temporarily includes a root in another root's descendants.
        for (root_index, entry) in self.roots.values().enumerate() {
            let (checkout, node) = match &entry.root_item {
                RootItem::Rust(_) => (
                    CheckoutLocation::Root,
                    ProjectNodeLocation::Rust(RustOwnerLocation::Checkout),
                ),
                RootItem::Worktrees(_) => (
                    CheckoutLocation::Primary,
                    ProjectNodeLocation::Rust(RustOwnerLocation::Checkout),
                ),
                RootItem::NonRust(_) => (CheckoutLocation::Root, ProjectNodeLocation::NonRust),
            };
            if let Some(location) = index.get_mut(entry.root_item.path()) {
                *location = ProjectLocation {
                    root_index,
                    checkout,
                    node,
                    repository: location.repository,
                };
            }
        }
        self.path_index = index;
    }

    pub(in crate::tui) fn replace_submodules(
        &mut self,
        path: &Path,
        submodules: Vec<crate::project::Submodule>,
    ) -> bool {
        match self.at_path_mut(path) {
            ProjectPathLookup::Found(info) => {
                let declarations_match = info.submodules.len() == submodules.len()
                    && info
                        .submodules
                        .iter()
                        .zip(&submodules)
                        .all(|(current, accepted)| {
                            current.name == accepted.name
                                && current.path == accepted.path
                                && current.relative_path == accepted.relative_path
                                && current.url == accepted.url
                                && current.branch == accepted.branch
                                && current.commit == accepted.commit
                        });
                let mut submodules = submodules;
                preserve_submodule_deletion_states(
                    &mut submodules,
                    std::mem::take(&mut info.submodules),
                );
                info.submodules = submodules;
                !declarations_match
            },
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => false,
        }
    }

    pub(in crate::tui) fn at_path(&self, target: &Path) -> ProjectPathLookup<&ProjectInfo> {
        match self.checked_node(target) {
            ProjectPathLookup::Found((_, node)) => ProjectPathLookup::Found(node.info()),
            ProjectPathLookup::UnknownPath => ProjectPathLookup::UnknownPath,
            ProjectPathLookup::StaleRoute => ProjectPathLookup::StaleRoute,
        }
    }

    fn project_location(&self, target: &Path) -> ProjectPathLookup<ProjectLocation> {
        match self.checked_node(target) {
            ProjectPathLookup::Found((location, _)) => ProjectPathLookup::Found(location),
            ProjectPathLookup::UnknownPath => ProjectPathLookup::UnknownPath,
            ProjectPathLookup::StaleRoute => ProjectPathLookup::StaleRoute,
        }
    }

    fn checked_node(
        &self,
        target: &Path,
    ) -> ProjectPathLookup<(ProjectLocation, &dyn ProjectFields)> {
        let Some(&location) = self.path_index.get(target) else {
            return ProjectPathLookup::UnknownPath;
        };
        match self.node_at_location(location) {
            Some(node) if node.path().as_path() == target => {
                ProjectPathLookup::Found((location, node))
            },
            Some(_) | None => ProjectPathLookup::StaleRoute,
        }
    }

    fn node_at_location(&self, location: ProjectLocation) -> Option<&dyn ProjectFields> {
        let root = &self.get(location.root_index)?.root_item;
        match location.node {
            ProjectNodeLocation::Rust(owner) => {
                rust_node(checkout(root, location.checkout)?, owner).map(RustProjectNode::fields)
            },
            ProjectNodeLocation::Vendored { owner, index } => Some(
                rust_owner(checkout(root, location.checkout)?, owner)?
                    .vendored()
                    .get(index)?,
            ),
            ProjectNodeLocation::NonRust => match root {
                RootItem::NonRust(project) => Some(project),
                _ => None,
            },
            ProjectNodeLocation::Submodule(index) => Some(root.submodules().get(index)?),
        }
    }

    pub(in crate::tui) fn at_path_mut(
        &mut self,
        target: &Path,
    ) -> ProjectPathLookup<&mut ProjectInfo> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath => return ProjectPathLookup::UnknownPath,
            ProjectPathLookup::StaleRoute => return ProjectPathLookup::StaleRoute,
        };
        self.info_at_location_mut(location)
            .map_or(ProjectPathLookup::StaleRoute, ProjectPathLookup::Found)
    }

    fn info_at_location_mut(&mut self, location: ProjectLocation) -> Option<&mut ProjectInfo> {
        let root = &mut self.roots.get_index_mut(location.root_index)?.1.root_item;
        match location.node {
            ProjectNodeLocation::Rust(owner) => Some(
                &mut rust_owner_mut(checkout_mut(root, location.checkout)?, owner)?.project_info,
            ),
            ProjectNodeLocation::Vendored { owner, index } => Some(
                &mut rust_owner_mut(checkout_mut(root, location.checkout)?, owner)?
                    .vendored_mut()
                    .get_mut(index)?
                    .project_info,
            ),
            ProjectNodeLocation::NonRust => match root {
                RootItem::NonRust(project) => Some(project),
                _ => None,
            },
            ProjectNodeLocation::Submodule(index) => {
                Some(&mut root.submodules_mut().get_mut(index)?.project_info)
            },
        }
    }

    /// Whether `target` is the path of a submodule under any root entry.
    /// CI fetches and GitHub repo metadata for submodules belong to the
    /// upstream repository and are suppressed at the parent project's
    /// level — see the `BackgroundMsg::GitInfo` handler.
    pub(in crate::tui) fn is_submodule_path(&self, target: &Path) -> bool {
        match self.project_location(target) {
            ProjectPathLookup::Found(location) => {
                matches!(location.repository, RepositoryLocation::Submodule { .. })
            },
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => false,
        }
    }

    pub(in crate::tui) fn rust_info_at_path(&self, target: &Path) -> Option<&RustInfo> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        let ProjectNodeLocation::Rust(owner) = location.node else {
            return None;
        };
        rust_owner(
            checkout(&self.get(location.root_index)?.root_item, location.checkout)?,
            owner,
        )
    }

    fn rust_info_at_path_mut(&mut self, target: &Path) -> Option<&mut RustInfo> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        let ProjectNodeLocation::Rust(owner) = location.node else {
            return None;
        };
        rust_owner_mut(
            checkout_mut(
                &mut self.roots.get_index_mut(location.root_index)?.1.root_item,
                location.checkout,
            )?,
            owner,
        )
    }

    pub(in crate::tui) fn vendored_at_path(&self, target: &Path) -> Option<&VendoredPackage> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        let ProjectNodeLocation::Vendored { owner, index } = location.node else {
            return None;
        };
        rust_owner(
            checkout(&self.get(location.root_index)?.root_item, location.checkout)?,
            owner,
        )?
        .vendored()
        .get(index)
    }

    fn vendored_at_path_mut(&mut self, target: &Path) -> Option<&mut VendoredPackage> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        let ProjectNodeLocation::Vendored { owner, index } = location.node else {
            return None;
        };
        rust_owner_mut(
            checkout_mut(
                &mut self.roots.get_index_mut(location.root_index)?.1.root_item,
                location.checkout,
            )?,
            owner,
        )?
        .vendored_mut()
        .get_mut(index)
    }

    pub(in crate::tui) fn vendored_owner_lint(&self, target: &Path) -> Option<&LintRuns> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        if !matches!(location.node, ProjectNodeLocation::Vendored { .. }) {
            return None;
        }
        Some(
            &checkout(&self.get(location.root_index)?.root_item, location.checkout)?
                .rust_info()
                .lint_runs,
        )
    }

    pub(in crate::tui) fn lint_at_path(&self, target: &Path) -> Option<&LintRuns> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        if !matches!(location.node, ProjectNodeLocation::Rust(_)) {
            return None;
        }
        Some(
            &checkout(&self.get(location.root_index)?.root_item, location.checkout)?
                .rust_info()
                .lint_runs,
        )
    }

    pub(in crate::tui) fn lint_at_path_mut(&mut self, target: &Path) -> Option<&mut LintRuns> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        if !matches!(location.node, ProjectNodeLocation::Rust(_)) {
            return None;
        }
        Some(
            &mut checkout_mut(
                &mut self.roots.get_index_mut(location.root_index)?.1.root_item,
                location.checkout,
            )?
            .rust_info_mut()
            .lint_runs,
        )
    }

    pub(in crate::tui) fn lint_owner_path(&self, target: &Path) -> Option<AbsolutePath> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        if !matches!(location.node, ProjectNodeLocation::Rust(_)) {
            return None;
        }
        Some(
            checkout(&self.get(location.root_index)?.root_item, location.checkout)?
                .path()
                .clone(),
        )
    }

    fn checkout_root_for(&self, target: &Path) -> Option<AbsolutePath> {
        let location = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        let root = &self.get(location.root_index)?.root_item;
        match location.node {
            ProjectNodeLocation::NonRust => Some(root.path().clone()),
            ProjectNodeLocation::Submodule(_) => None,
            _ => Some(checkout(root, location.checkout)?.path().clone()),
        }
    }

    pub(in crate::tui) fn has_running_lints(&self) -> bool {
        self.roots.values().any(|entry| match &entry.root_item {
            RootItem::Rust(project) => project_lint_is_running(project),
            RootItem::Worktrees(group) => group.iter_entries().any(project_lint_is_running),
            RootItem::NonRust(_) => false,
        })
    }

    /// Top-level entry whose hierarchy contains `target`. One-shot
    /// replacement for the per-field per-path lookups used elsewhere.
    pub(in crate::tui) fn entry_containing(&self, target: &Path) -> Option<&ProjectEntry> {
        match self.project_location(target) {
            ProjectPathLookup::Found(location) => self.get(location.root_index),
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => None,
        }
    }

    pub(in crate::tui) fn worktree_status_for(&self, path: &Path) -> Option<&WorktreeStatus> {
        let location = match self.project_location(path) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        let root = &self.get(location.root_index)?.root_item;
        match location.node {
            ProjectNodeLocation::Submodule(_) => None,
            ProjectNodeLocation::NonRust => match root {
                RootItem::NonRust(project) => Some(project.worktree_status()),
                _ => None,
            },
            _ => Some(checkout(root, location.checkout)?.worktree_status()),
        }
    }

    pub(in crate::tui) fn entry_containing_mut(
        &mut self,
        target: &Path,
    ) -> Option<&mut ProjectEntry> {
        let root_index = match self.project_location(target) {
            ProjectPathLookup::Found(location) => location.root_index,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        self.roots.get_index_mut(root_index).map(|(_, entry)| entry)
    }

    /// Replace `git_repo.ci_data` for `path`. Routes through
    /// `git_repo_for_mut` so a submodule path lands on the submodule's
    /// own `git_repo`. Silently no-ops when `path` has no associated
    /// `GitRepo`.
    pub(in crate::tui) fn replace_ci_data_for_path(&mut self, path: &Path, ci_data: ProjectCiData) {
        if let Some(repo) = self.git_repo_for_mut(path) {
            repo.ci_data = ci_data;
        }
    }

    pub(in crate::tui) fn replace_pr_data_for_repo(
        &mut self,
        owner_repo: &OwnerRepo,
        data: &ProjectPrData,
    ) {
        let targets: Vec<AbsolutePath> = self
            .roots
            .values()
            .flat_map(|entry| {
                std::iter::once(entry.root_item.path()).chain(
                    entry
                        .root_item
                        .submodules()
                        .iter()
                        .map(|submodule| &submodule.path),
                )
            })
            .filter_map(|path| {
                let url = self.fetch_url_for(path)?;
                (project::parse_owner_repo(&url).as_ref() == Some(owner_repo)).then(|| path.clone())
            })
            .collect();
        for path in targets {
            if let Some(repo) = self.git_repo_for_mut(path.as_path()) {
                repo.pr_data = data.clone();
            }
        }
    }

    pub(in crate::tui) fn pr_info_for_repo(
        &self,
        owner_repo: &OwnerRepo,
    ) -> Option<&ProjectPrInfo> {
        self.roots.values().find_map(|entry| {
            let url = self.fetch_url_for(entry.root_item.path())?;
            if project::parse_owner_repo(&url).as_ref() != Some(owner_repo) {
                return None;
            }
            match entry.git_repo.as_ref()?.pr_data.info() {
                PullRequestInfoAccess::Available(info) => Some(info),
                PullRequestInfoAccess::NoCachedResult => None,
            }
        })
    }

    // `git_info_for`, `repo_info_for` and `git_repo_for` resolve checkout and repository data for
    // project paths.

    pub(in crate::tui) fn git_info_for(&self, path: &Path) -> Option<&CheckoutInfo> {
        match self.at_path(path) {
            ProjectPathLookup::Found(project) => project.local_git_state.info().into(),
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => None,
        }
    }

    /// Return repository data for the entry or submodule at `path`.
    /// Return `None` if `git_repo_for` finds no `GitRepo`.
    /// `RepositoryProbe::Awaiting` and `RepositoryProbe::NoRepository` also give `None`.
    /// A refresh can leave cached data available while `RepoInfo::get` runs.
    pub(in crate::tui) fn repo_info_for(&self, path: &Path) -> Option<&RepoInfo> {
        self.git_repo_for(path)
            .and_then(|repo| repo.repo_info.as_ref())
    }

    /// Per-repo data for the git repo whose checkout lives at `path`.
    ///
    /// Resolves through the hierarchy index in this order:
    /// 1. Direct entry hit (path is a top-level project root).
    /// 2. Submodule hit (path matches a submodule under some entry).
    /// 3. Containing-entry fallback (path is inside an entry's hierarchy).
    pub(in crate::tui) fn git_repo_for(&self, path: &Path) -> Option<&GitRepo> {
        match GitRepoLookup::find(self, path)? {
            GitRepoLookup::Submodule { entry, submodule } => self
                .roots
                .get(&entry)?
                .root_item
                .submodules()
                .get(submodule)?
                .git_repo
                .as_ref(),
            GitRepoLookup::Direct(key) | GitRepoLookup::Containing(key) => {
                self.roots.get(&key)?.git_repo.as_ref()
            },
        }
    }

    /// Mutable counterpart of `git_repo_for`. Used by handlers writing
    /// per-repo data (`handle_repo_info`, etc.) so a submodule path
    /// lands on the submodule's own `git_repo` instead of the parent's.
    fn git_repo_for_mut(&mut self, path: &Path) -> Option<&mut GitRepo> {
        match GitRepoLookup::find(self, path)? {
            GitRepoLookup::Submodule { entry, submodule } => self
                .roots
                .get_mut(&entry)?
                .root_item
                .submodules_mut()
                .get_mut(submodule)?
                .git_repo
                .as_mut(),
            GitRepoLookup::Direct(key) | GitRepoLookup::Containing(key) => {
                self.roots.get_mut(&key)?.git_repo.as_mut()
            },
        }
    }

    /// Ensure a `GitRepo` slot exists for the given path (submodule or
    /// entry) and return a mutable reference to it.
    pub(in crate::tui) fn ensure_git_repo_for(&mut self, path: &Path) -> Option<&mut GitRepo> {
        match GitRepoLookup::find(self, path)? {
            GitRepoLookup::Direct(key) | GitRepoLookup::Containing(key) => {
                Some(self.roots.get_mut(&key)?.git_repo.associate())
            },
            GitRepoLookup::Submodule { entry, submodule } => Some(
                self.roots
                    .get_mut(&entry)?
                    .root_item
                    .submodules_mut()
                    .get_mut(submodule)?
                    .git_repo
                    .ensure_attached(),
            ),
        }
    }

    /// Convenience: the primary remote's URL for the checkout at `path`.
    pub(in crate::tui) fn primary_url_for(&self, path: &Path) -> Option<&str> {
        let checkout = self.git_info_for(path)?;
        let repo = self.repo_info_for(path)?;
        match checkout.primary_url(repo) {
            PrimaryRemoteUrl::Known(url) => Some(url),
            PrimaryRemoteUrl::NoResolvedTrackedRemote | PrimaryRemoteUrl::UrlUnavailable => None,
        }
    }

    /// Sync state for the checkout at `path`. Pending checkout or repository
    /// evidence has no baseline, so startup fetches cannot create a sync toast.
    pub(in crate::tui) fn primary_sync_resolution(&self, path: &Path) -> SyncResolution {
        let (Some(checkout), Some(repo)) = (self.git_info_for(path), self.repo_info_for(path))
        else {
            return SyncResolution::Unresolved;
        };
        SyncResolution::Resolved(checkout.primary_ahead_behind(repo))
    }

    /// Pick a remote URL to drive the GitHub fetch for the entry
    /// containing `path`. Independent of the current checkout's
    /// upstream tracking: a worktree on a branch without an upstream
    /// still belongs to the repo and should fetch repo-level metadata.
    /// Preference order: `upstream`, then `origin`, then the first
    /// remote with a parseable owner/repo URL.
    pub(in crate::tui) fn fetch_url_for(&self, path: &Path) -> Option<String> {
        let repo = self.repo_info_for(path)?;
        let parseable = |name: &str| {
            repo.remotes
                .listed()
                .iter()
                .find(|r| r.name == name)
                .and_then(|r| match &r.url {
                    RemoteFetchUrl::Normalized(url) => Some(url.as_str()),
                    RemoteFetchUrl::Unrecognized => None,
                })
                .filter(|url| project::parse_owner_repo(url).is_some())
        };
        parseable("upstream")
            .or_else(|| parseable("origin"))
            .or_else(|| {
                repo.remotes.listed().iter().find_map(|r| {
                    let RemoteFetchUrl::Normalized(url) = &r.url else {
                        return None;
                    };
                    project::parse_owner_repo(url).map(|_| url.as_str())
                })
            })
            .map(String::from)
    }

    pub(in crate::tui) fn git_status_for(&self, path: &Path) -> Option<GitStatus> {
        self.git_info_for(path).map(|info| info.status)
    }

    /// Display marker includes every completed git probe, not only path status.
    pub(in crate::tui) fn git_row_status_for(&self, path: &Path) -> Option<GitStatus> {
        let health = panes::GitReadHealth::of(self.git_info_for(path), self.repo_info_for(path));
        let unreadable_pin = self.entry_containing(path).is_some_and(|entry| {
            entry.submodules().iter().any(|submodule| {
                submodule.path.as_path() == path
                    && matches!(submodule.commit, crate::project::PinnedCommit::Unreadable)
            })
        });
        match health {
            GitReadHealth::Unreadable => Some(GitStatus::Unreadable),
            GitReadHealth::Readable if unreadable_pin => Some(GitStatus::Unreadable),
            GitReadHealth::Readable => self.git_status_for(path),
        }
    }

    /// Roll up the worst git path state across all **visible** children of a
    /// `RootItem`. For worktree groups, checks primary + non-dismissed linked
    /// entries. For everything else, returns the state for the single path.
    pub(in crate::tui) fn git_status_for_item(&self, item: &RootItem) -> Option<GitStatus> {
        match item {
            RootItem::Worktrees(g) => visible_rows::worst_git_status(
                std::iter::once(self.git_row_status_for(g.primary.path())).chain(
                    g.linked
                        .iter()
                        .filter(|l| l.visibility() == Visibility::Visible)
                        .map(|l| self.git_row_status_for(l.path())),
                ),
            ),
            _ => self.git_row_status_for(item.path()),
        }
    }

    /// Formatted ahead/behind sync status for the project list columns.
    pub(in crate::tui) fn git_sync(&self, path: &Path) -> String {
        panes::GitSyncLabels::of(self.git_info_for(path), self.repo_info_for(path)).origin
    }

    pub(in crate::tui) fn ci_data_for(&self, path: &Path) -> Option<&ProjectCiData> {
        self.entry_containing(path)
            .and_then(|entry| entry.git_repo.as_ref())
            .map(|repo| &repo.ci_data)
    }

    pub(in crate::tui) fn ci_info_for(&self, path: &Path) -> ProjectCiInfoAccess<'_> {
        self.ci_data_for(path)
            .map_or(ProjectCiInfoAccess::Unfetched, ProjectCiData::info)
    }

    /// Whether the parent repository's CI describes this checkout, including
    /// unpublished branches and unreadable HEAD, upstream or default-branch evidence.
    pub(in crate::tui) fn ci_applicability(&self, path: &Path) -> CiApplicability {
        let owner = self.ci_branch_owner_path(path);
        let checkout = self
            .git_info_for(owner.as_path())
            .map_or(CheckoutProbe::Awaiting, CheckoutProbe::Probed);
        let default_branch = self
            .repo_info_for(owner.as_path())
            .map_or(RepoBranchProbe::Awaiting, |repo| {
                RepoBranchProbe::Probed(&repo.default_branch)
            });
        CiApplicability::of(checkout, default_branch)
    }

    /// Latest CI status at `path`, with display-mode resolved through
    /// the render-time [`CiStatusLookup`] snapshot. Suppressed for
    /// unpublished worktree branches whose parent-repo CI doesn't
    /// apply.
    pub(in crate::tui) fn ci_status_using_lookup(
        &self,
        path: &Path,
        lookup: &CiStatusLookup,
    ) -> Option<CiStatus> {
        if self.ci_applicability(path) != CiApplicability::Applies {
            return None;
        }
        let display_mode = lookup.display_mode_for(self.ci_branch_owner_path(path).as_path());
        let ProjectCiInfoAccess::Loaded(info) = self.ci_info_for(path) else {
            return None;
        };
        let runs = info.runs.as_slice();
        let latest = match self.current_branch_for(path) {
            None => runs.first(),
            Some(_) if display_mode == CiRunDisplayMode::All => runs.first(),
            Some(branch) => runs.iter().find(|run| run.branch == branch),
        };
        latest.map(|run| run.ci_status)
    }

    /// Latest CI status for a `RootItem`, dispatching to either the path-keyed
    /// lookup or `RootItem::ci_status`'s aggregator (for `WorktreeGroup`,
    /// which spans multiple checkouts and therefore can't be addressed by a
    /// single path).
    pub(in crate::tui) fn ci_status_for_root_item_using_lookup(
        &self,
        item: &RootItem,
        lookup: &CiStatusLookup,
    ) -> Option<CiStatus> {
        let root_ci_display_status = item.ci_status(|path| {
            self.ci_status_using_lookup(path, lookup)
                .map_or(RootCiPathStatus::NoDisplayStatus, RootCiPathStatus::Status)
        });
        match root_ci_display_status {
            RootCiDisplayStatus::Status(status) => Some(status),
            RootCiDisplayStatus::NoDisplayStatus => None,
        }
    }

    pub(in crate::tui) fn is_deleted(&self, path: &Path) -> bool {
        self.row_lifecycle(path) == RowLifecycle::Deleted
    }

    pub(in crate::tui) fn row_lifecycle(&self, path: &Path) -> RowLifecycle {
        match self.at_path(path) {
            ProjectPathLookup::Found(project) => match project.visibility {
                Visibility::Deleted => RowLifecycle::Deleted,
                Visibility::Visible | Visibility::Dismissed => RowLifecycle::Present,
            },
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => RowLifecycle::Present,
        }
    }

    pub(in crate::tui) fn descendant_row_lifecycle(
        &self,
        ancestor_lifecycle: RowLifecycle,
        path: &Path,
    ) -> RowLifecycle {
        match ancestor_lifecycle {
            RowLifecycle::Deleted => RowLifecycle::Deleted,
            RowLifecycle::Present => self.row_lifecycle(path),
        }
    }

    pub(in crate::tui) fn is_rust_at_path(&self, path: &Path) -> bool {
        match self.project_location(path) {
            ProjectPathLookup::Found(location) => matches!(
                location.node,
                ProjectNodeLocation::Rust(_) | ProjectNodeLocation::Vendored { .. }
            ),
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => false,
        }
    }

    pub(in crate::tui) fn is_vendored_path(&self, path: &Path) -> bool {
        match self.project_location(path) {
            ProjectPathLookup::Found(location) => {
                matches!(location.node, ProjectNodeLocation::Vendored { .. })
            },
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => false,
        }
    }

    pub(in crate::tui) fn is_workspace_member_path(&self, path: &Path) -> bool {
        match self.project_location(path) {
            ProjectPathLookup::Found(location) => matches!(
                location.node,
                ProjectNodeLocation::Rust(RustOwnerLocation::Member { .. })
            ),
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => false,
        }
    }

    pub(in crate::tui) fn git_main(&self, path: &Path) -> String {
        panes::GitSyncLabels::of(self.git_info_for(path), self.repo_info_for(path)).main
    }

    // `replace_leaf_by_path`, `promote_to_worktree_group` and `insert_into_hierarchy` mutate
    // `ProjectList::roots`.

    /// Find a leaf item by absolute path and replace it, returning the old
    /// item. Descends into worktree groups to find matching leaves. The
    /// outer `ProjectEntry.git_repo` is preserved; callers that want to
    /// promote a leaf into a worktree group must use
    /// `promote_to_worktree_group` instead, so the intent is explicit.
    ///
    /// The caller must pass a `replacement` whose own path equals `path`.
    /// This preserves the `IndexMap` key invariant: no mutation here can
    /// change a root entry's primary path, so keys stay in sync with the
    /// entries they index.
    pub(in crate::tui) fn replace_leaf_by_path(
        &mut self,
        path: &Path,
        replacement: RootItem,
    ) -> Option<RootItem> {
        let result = self.replace_leaf_by_path_without_index(path, replacement);
        self.rebuild_path_index();
        result
    }

    fn replace_leaf_by_path_without_index(
        &mut self,
        path: &Path,
        mut replacement: RootItem,
    ) -> Option<RootItem> {
        for entry in self.roots.values_mut() {
            match &mut entry.root_item {
                item @ (RootItem::Rust(_) | RootItem::NonRust(_)) => {
                    if item.path() == path {
                        debug_assert_eq!(
                            replacement.path().as_path(),
                            path,
                            "replacement path must match target path"
                        );
                        std::mem::swap(item, &mut replacement);
                        preserve_replacement_deletion_states(item, replacement.clone(), &[]);
                        return Some(replacement);
                    }
                },
                RootItem::Worktrees(group) => {
                    for checkout in std::iter::once(&mut group.primary).chain(&mut group.linked) {
                        if checkout.path() == path
                            && let RootItem::Rust(project) = replacement
                        {
                            let mut updated = RootItem::Rust(project);
                            preserve_replacement_deletion_states(
                                &mut updated,
                                RootItem::Rust(checkout.clone()),
                                &[],
                            );
                            return match updated {
                                RootItem::Rust(updated) => {
                                    Some(RootItem::Rust(std::mem::replace(checkout, updated)))
                                },
                                RootItem::NonRust(_) | RootItem::Worktrees(_) => None,
                            };
                        }
                    }
                },
            }
        }
        None
    }

    /// Promote the top-level entry whose primary path matches `path` into a
    /// worktree group. Preserves the entry's `git_repo` — a worktree
    /// promotion never crosses repo boundaries, so the existing repo data
    /// carries over unchanged.
    ///
    /// Returns `true` if an entry was found and promoted.
    #[expect(
        dead_code,
        reason = "kept for use by upcoming worktree promotion sites"
    )]
    fn promote_to_worktree_group(&mut self, path: &Path, group: WorktreeGroup) -> bool {
        let Some(entry) = self.roots.get_mut(path) else {
            return false;
        };
        debug_assert_eq!(
            group.primary_path().as_path(),
            path,
            "promoted group primary must retain the same root path"
        );
        entry.root_item = RootItem::Worktrees(group);
        self.rebuild_path_index();
        true
    }

    /// Insert a discovered item into the hierarchy. If the item is a package
    /// whose path falls inside an existing workspace, it is added as an
    /// inline member of that workspace. Otherwise it is pushed as a
    /// top-level peer.
    ///
    /// Returns `true` if the item was inserted into an existing workspace.
    pub(in crate::tui) fn insert_into_hierarchy(&mut self, item: RootItem) -> bool {
        let result = self.insert_into_hierarchy_without_index(item);
        self.rebuild_path_index();
        result
    }

    fn insert_into_hierarchy_without_index(&mut self, item: RootItem) -> bool {
        let mut item = Box::new(item);
        for entry in self.roots.values_mut() {
            item = match grouping::try_attach_worktree(&mut entry.root_item, item) {
                ProjectPlacement::Inserted => return false,
                ProjectPlacement::Unplaced(item) => item,
            };
            let (primary, linked) = match &mut entry.root_item {
                RootItem::Rust(project) => (Some(project), &mut [][..]),
                RootItem::Worktrees(group) => {
                    (Some(&mut group.primary), group.linked.as_mut_slice())
                },
                RootItem::NonRust(_) => (None, &mut [][..]),
            };
            for project in primary.into_iter().chain(linked.iter_mut()) {
                if let RustProject::Workspace(workspace) = project {
                    item = match grouping::try_insert_member(workspace, item) {
                        ProjectPlacement::Inserted => return true,
                        ProjectPlacement::Unplaced(item) => item,
                    };
                }
            }
        }
        // When `grouping::try_insert_member` finds no parent workspace, use `shift_insert` to add a
        // `ProjectEntry` to `ProjectList::roots` in `RootItem::list_order`, matching the scan tree
        // builder's order.
        let insert_index = self
            .roots
            .values()
            .position(|existing| existing.root_item.list_order(&item) == Ordering::Greater)
            .unwrap_or(self.roots.len());
        let key = item.path().clone();
        self.roots.shift_insert(
            insert_index,
            key,
            ProjectEntry::with_repo(*item, EntryRepository::Unassociated),
        );
        false
    }

    // `regroup_members` and `regroup_top_level_worktrees` rebuild workspace/member and worktree
    // grouping.

    /// Regroup workspace members based on `inline_dirs` config. Walks all
    /// workspaces (including inside worktree groups) and re-sorts their
    /// members into `Named` / `Inline` groups.
    pub(in crate::tui) fn regroup_members(&mut self, inline_dirs: &[String]) {
        self.regroup_members_without_index(inline_dirs);
        self.rebuild_path_index();
    }

    fn regroup_members_without_index(&mut self, inline_dirs: &[String]) {
        for entry in self.roots.values_mut() {
            match &mut entry.root_item {
                RootItem::Rust(RustProject::Workspace(ws)) => {
                    grouping::regroup_workspace(ws, inline_dirs);
                },
                RootItem::Worktrees(group) => {
                    for entry in std::iter::once(&mut group.primary).chain(group.linked.iter_mut())
                    {
                        if let RustProject::Workspace(ws) = entry {
                            grouping::regroup_workspace(ws, inline_dirs);
                        }
                    }
                },
                _ => {},
            }
        }
    }

    pub(in crate::tui) fn regroup_top_level_worktrees(&mut self) {
        self.regroup_top_level_worktrees_without_index();
        self.rebuild_path_index();
    }

    fn regroup_top_level_worktrees_without_index(&mut self) {
        let mut index = 0;
        while index < self.roots.len() {
            let Some(identity) =
                grouping::linked_worktree_identity(&self.roots[index].root_item).cloned()
            else {
                index += 1;
                continue;
            };
            let Some(mut target_index) =
                grouping::find_matching_worktree_container(&self.roots, index, &identity)
            else {
                index += 1;
                continue;
            };

            let Some((_key, linked_entry)) = self.roots.shift_remove_index(index) else {
                index += 1;
                continue;
            };
            if target_index > index {
                target_index -= 1;
            }
            let attached = grouping::try_attach_worktree(
                &mut self.roots[target_index].root_item,
                Box::new(linked_entry.root_item),
            );
            debug_assert!(
                matches!(attached, grouping::ProjectPlacement::Inserted),
                "linked worktree regroup should attach after container match"
            );
            if target_index >= index {
                index += 1;
            }
        }
    }

    /// Clear the roots and their index for a full rescan.
    pub(in crate::tui) fn clear(&mut self) {
        if !self.roots.is_empty() {
            self.roots.clear();
            self.path_index.clear();
            self.row_generation += 1;
        }
    }

    #[cfg(test)]
    pub fn push(&mut self, item: RootItem) {
        let key = item.path().clone();
        self.roots.insert(key, ProjectEntry::new(item));
        self.rebuild_path_index();
    }
}

impl ExpansionTree for ProjectList {
    type Key = ExpandKey;
    type Row = VisibleRow;

    fn row_expansion(&self, row: &VisibleRow) -> RowExpansion<ExpandKey> {
        self.expand_key_for_row(*row)
            .map_or(RowExpansion::Leaf, |key| {
                let mut depth = 0;
                let mut ancestor = *row;
                while let RowParent::Parent(parent) = self.parent(&ancestor) {
                    depth += 1;
                    ancestor = parent;
                }
                RowExpansion::Branch { key, depth }
            })
    }

    fn parent(&self, row: &VisibleRow) -> RowParent<VisibleRow> {
        let parent = match *row {
            Root { .. } => return RowParent::Root,
            GroupHeader { node_index, .. }
            | Vendored { node_index, .. }
            | Submodule { node_index, .. }
            | WorktreeEntry { node_index, .. } => Root { node_index },
            Member {
                node_index,
                group_index,
                ..
            } => {
                if self.is_inline_group(node_index, group_index) {
                    Root { node_index }
                } else {
                    GroupHeader {
                        node_index,
                        group_index,
                    }
                }
            },
            MemberVendored {
                node_index,
                group_index,
                member_index,
                ..
            } => Member {
                node_index,
                group_index,
                member_index,
            },
            WorktreeGroupHeader {
                node_index,
                worktree_index,
                ..
            }
            | WorktreeVendored {
                node_index,
                worktree_index,
                ..
            } => WorktreeEntry {
                node_index,
                worktree_index,
            },
            WorktreeMember {
                node_index,
                worktree_index,
                group_index,
                ..
            } => {
                if self.is_worktree_inline_group(node_index, worktree_index, group_index) {
                    WorktreeEntry {
                        node_index,
                        worktree_index,
                    }
                } else {
                    WorktreeGroupHeader {
                        node_index,
                        worktree_index,
                        group_index,
                    }
                }
            },
            WorktreeMemberVendored {
                node_index,
                worktree_index,
                group_index,
                member_index,
                ..
            } => WorktreeMember {
                node_index,
                worktree_index,
                group_index,
                member_index,
            },
        };
        RowParent::Parent(parent)
    }

    fn expandable_rows(&self) -> impl Iterator<Item = (ExpandKey, usize)> {
        self.expansion_rows_for_layout(ExpansionKeyLayout::VisibleRows)
    }
}

impl ProjectList {
    fn expansion_rows_for_layout(
        &self,
        layout: ExpansionKeyLayout,
    ) -> impl Iterator<Item = (ExpandKey, usize)> {
        expand_state::collect_expansion_containers(self, layout)
            .into_iter()
            .map(|(key, _)| {
                let depth = match self.row_expansion(&key.row()) {
                    RowExpansion::Branch { depth, .. } => depth,
                    RowExpansion::Leaf => 0,
                };
                (key, depth)
            })
    }
}

/// Preserve the bulk command's checkout keys when one worktree renders as a plain workspace.
struct WorktreeContainerExpansion<'a>(&'a ProjectList);

impl ExpansionTree for WorktreeContainerExpansion<'_> {
    type Key = ExpandKey;
    type Row = VisibleRow;

    fn row_expansion(&self, row: &VisibleRow) -> RowExpansion<ExpandKey> {
        self.0.row_expansion(row)
    }

    fn parent(&self, row: &VisibleRow) -> RowParent<VisibleRow> { self.0.parent(row) }

    fn expandable_rows(&self) -> impl Iterator<Item = (ExpandKey, usize)> {
        self.0
            .expansion_rows_for_layout(ExpansionKeyLayout::WorktreeContainers)
    }
}

// -- Index<usize> so call sites can do `projects[i]` like a slice.

impl Index<usize> for ProjectList {
    type Output = ProjectEntry;

    fn index(&self, index: usize) -> &ProjectEntry { &self.roots[index] }
}

// -- IntoIterator for `for entry in &projects` / `for entry in &mut projects`

impl<'a> IntoIterator for &'a ProjectList {
    type IntoIter = Values<'a, AbsolutePath, ProjectEntry>;
    type Item = &'a ProjectEntry;

    fn into_iter(self) -> Self::IntoIter { self.roots.values() }
}

impl<'a> IntoIterator for &'a mut ProjectList {
    type IntoIter = ValuesMut<'a, AbsolutePath, ProjectEntry>;
    type Item = &'a mut ProjectEntry;

    fn into_iter(self) -> Self::IntoIter { self.roots.values_mut() }
}

// ── Selection-cluster surface ───────────────────────────────────────
//
// `ProjectList::cursor`, `expanded`, `finder`, `cached_root_sorted` and
// `cached_fit_widths` belong directly to `ProjectList` because all are project-list scoped and
// shared with no other pane. Expansion methods refresh `cached_visible_rows` after a change.

impl ProjectList {
    // `cursor` and `set_cursor` access the `ProjectList` row position.

    pub(in crate::tui) const fn cursor(&self) -> usize { self.cursor }

    pub(in crate::tui) const fn set_cursor(&mut self, cursor: usize) { self.cursor = cursor; }

    pub(in crate::tui) fn select_project_path(&mut self, selected_project_path: AbsolutePath) {
        if self.paths.selected_project.as_ref() != Some(&selected_project_path) {
            self.paths.selected_project = Some(selected_project_path);
        }
    }

    pub(in crate::tui) fn clear_selected_project(&mut self) {
        if self.paths.selected_project.is_some() {
            self.paths.selected_project = None;
        }
    }

    // `SelectionPaths` tracks selected and last-selected project paths for `ProjectList`.

    // `sync`, `mark_sync_changed` and `mark_sync_stable` expose and update `SelectionSync`.

    pub(in crate::tui) const fn sync(&self) -> SelectionSync { self.sync }

    pub(in crate::tui) const fn mark_sync_changed(&mut self) { self.sync = SelectionSync::Changed; }

    pub(in crate::tui) const fn mark_sync_stable(&mut self) { self.sync = SelectionSync::Stable; }

    // `ProjectList::expanded` owns the shared expansion model.

    // `visible_rows` and `row_count` read `cached_visible_rows`.

    pub(in crate::tui) fn visible_rows(&self) -> &[VisibleRow] { &self.cached_visible_rows }

    pub(in crate::tui) const fn row_count(&self) -> usize { self.cached_visible_rows.len() }

    // `move_up`, `move_down`, their step variants and top/bottom helpers update `cursor`.

    pub(in crate::tui) const fn move_up(&mut self) {
        let count = self.row_count();
        if count == 0 {
            return;
        }
        let current = self.cursor;
        if current > 0 {
            self.cursor = current - 1;
        }
    }

    pub(in crate::tui) const fn move_down(&mut self) {
        let count = self.row_count();
        if count == 0 {
            return;
        }
        let current = self.cursor;
        if current < count - 1 {
            self.cursor = current + 1;
        }
    }

    pub(in crate::tui) const fn move_up_by(&mut self, step: usize) {
        self.cursor = self.cursor.saturating_sub(step);
    }

    pub(in crate::tui) fn move_down_by(&mut self, step: usize) {
        let count = self.row_count();
        if count == 0 {
            return;
        }
        self.cursor = self.cursor.saturating_add(step).min(count - 1);
    }

    pub(in crate::tui) const fn move_to_top(&mut self) {
        if self.row_count() > 0 {
            self.cursor = 0;
        }
    }

    pub(in crate::tui) const fn move_to_bottom(&mut self) {
        let count = self.row_count();
        if count > 0 {
            self.cursor = count - 1;
        }
    }

    /// Recompute visible rows after expansion changes or `TreeMutation::drop`.
    pub(in crate::tui) fn recompute_visibility(&mut self, include_non_rust: bool) {
        let visible_rows = self.compute_visible_rows(&self.expanded, include_non_rust);
        if self.cached_visible_rows != visible_rows {
            self.cached_visible_rows = visible_rows;
        }
        let len = self.cached_visible_rows.len();
        if len == 0 {
            self.cursor = 0;
        } else if self.cursor >= len {
            self.cursor = len - 1;
        }
    }

    /// All displayable descendants participate in fitting even while collapsed.
    pub(in crate::tui) fn width_input_rows(&self) -> Vec<VisibleRow> {
        let expanded = ExpansionModel::from_open_keys(
            expand_state::collect_expandable_targets(self)
                .into_iter()
                .map(|(key, _)| key),
        );
        self.compute_visible_rows(&expanded, true)
    }

    pub(in crate::tui) fn disk_cache_key(&self) -> DiskCacheKey {
        DiskCacheKey {
            visible_bytes: self
                .visible_rows()
                .iter()
                .filter(|row| {
                    !self
                        .path_for_row(**row)
                        .is_some_and(|path| self.is_deleted(path))
                })
                .filter_map(|row| self.visible_row_disk_usage(*row))
                .collect(),
        }
    }

    pub(in crate::tui) fn set_disk_cache(&mut self, key: DiskCacheKey, sorted: Vec<u64>) {
        #[cfg(test)]
        {
            self.disk_cache_builds += 1;
        }
        self.cached_root_sorted = sorted;
        self.disk_cache_state = ListCacheState::Current(key);
    }

    // `fit_widths_mut`, `set_fit_widths` and `reset_fit_widths` access or replace
    // `cached_fit_widths`.

    /// Test-only — production paths replace the whole `ProjectListWidths`
    /// via [`Self::set_fit_widths`] and never observe individual columns
    /// after seeding.
    #[cfg(test)]
    pub const fn fit_widths_mut(&mut self) -> &mut ProjectListWidths { &mut self.cached_fit_widths }

    pub(in crate::tui) fn set_fit_widths(
        &mut self,
        key: FitWidthsCacheKey,
        widths: ProjectListWidths,
    ) {
        self.cached_fit_widths = widths;
        self.fit_widths_state = ListCacheState::Current(key);
    }

    pub(in crate::tui) fn reset_fit_widths(&mut self, lint_column: LintColumnStatus) {
        self.cached_fit_widths = ProjectListWidths::new(lint_column);
        self.fit_widths_state = ListCacheState::NotComputed;
    }
}

// ── Row-navigation read-side ─────────────────────────────────────────────
//
// Pure ProjectList queries: row → path resolution, expand-key lookup,
// dismiss-target lookup, CI/branch lookups that don't cross into Ci/panes
// state.
impl ProjectList {
    pub(in crate::tui) fn selected_row(&self) -> Option<VisibleRow> {
        let rows = self.visible_rows();
        let selected = self.cursor();
        rows.get(selected).copied()
    }

    pub(in crate::tui) fn editor_path<'a>(&'a self, selected_path: &'a Path) -> &'a Path {
        let workspace = self.iter().find_map(|item| match &item.root_item {
            RootItem::Rust(RustProject::Workspace(workspace))
                if workspace.groups().iter().any(|group| {
                    group
                        .members()
                        .iter()
                        .any(|member| member.path() == selected_path)
                }) =>
            {
                Some(workspace.path().as_path())
            },
            _ => None,
        });
        workspace.unwrap_or(selected_path)
    }

    pub(in crate::tui) fn selected_project_path(&self) -> Option<&Path> {
        let row = self.selected_row()?;
        self.path_for_row(row)
    }

    /// When the selected row is a worktree-group **parent** (a `Root` over a
    /// group that renders as one), the paths of its visible checkouts
    /// (primary first). `None` for every other row, including an individual
    /// checkout (`WorktreeEntry`) — callers then fall back to the single
    /// selected path. Lets the Lints pane aggregate the whole group's
    /// history instead of just the primary's.
    pub(in crate::tui) fn selected_worktree_group_checkout_paths(
        &self,
    ) -> Option<Vec<AbsolutePath>> {
        let VisibleRow::Root { node_index } = self.selected_row()? else {
            return None;
        };
        let RootItem::Worktrees(group) = &self.get(node_index)?.root_item else {
            return None;
        };
        if !group.renders_as_group() {
            return None;
        }
        Some(
            group
                .iter_entries()
                .filter(|entry| entry.visibility() == Visibility::Visible)
                .map(|entry| entry.path().clone())
                .collect(),
        )
    }

    pub(in crate::tui) fn path_for_row(&self, row: VisibleRow) -> Option<&Path> {
        match row {
            VisibleRow::Root { node_index } | VisibleRow::GroupHeader { node_index, .. } => {
                Some(self.get(node_index)?.path().as_path())
            },
            VisibleRow::Member {
                node_index,
                group_index,
                member_index,
            } => self
                .get(node_index)?
                .root_item
                .member_path_ref(group_index, member_index)
                .into_option(),
            VisibleRow::MemberVendored {
                node_index,
                group_index,
                member_index,
                vendored_index,
            } => self
                .get(node_index)?
                .root_item
                .resolve_member_vendored(group_index, member_index, vendored_index)
                .into_option()
                .map(|vendored| vendored.path().as_path()),
            VisibleRow::Vendored {
                node_index,
                vendored_index,
            } => self
                .get(node_index)?
                .root_item
                .vendored_path_ref(vendored_index)
                .into_option(),
            VisibleRow::WorktreeEntry {
                node_index,
                worktree_index,
            }
            | VisibleRow::WorktreeGroupHeader {
                node_index,
                worktree_index,
                ..
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(worktree_group) => worktree_group
                    .worktree_path_ref(worktree_index)
                    .into_option(),
                _ => None,
            },
            VisibleRow::WorktreeMember {
                node_index,
                worktree_index,
                group_index,
                member_index,
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(worktree_group) => worktree_group
                    .worktree_member_path_ref(worktree_index, group_index, member_index)
                    .into_option(),
                _ => None,
            },
            VisibleRow::WorktreeMemberVendored {
                node_index,
                worktree_index,
                group_index,
                member_index,
                vendored_index,
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(worktree_group) => worktree_group
                    .member_vendored_ref(worktree_index, group_index, member_index, vendored_index)
                    .into_option()
                    .map(|vendored| vendored.path().as_path()),
                _ => None,
            },
            VisibleRow::WorktreeVendored {
                node_index,
                worktree_index,
                vendored_index,
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(worktree_group) => worktree_group
                    .worktree_vendored_path_ref(worktree_index, vendored_index)
                    .into_option(),
                _ => None,
            },
            VisibleRow::Submodule {
                node_index,
                submodule_index,
            } => self
                .get(node_index)?
                .submodules()
                .get(submodule_index)
                .map(|s| s.path.as_path()),
        }
    }

    pub(in crate::tui) fn display_path_for_row(
        &self,
        row: VisibleRow,
    ) -> ProjectListRowDisplayPathResolution {
        let display_path = (|| -> Option<DisplayPath> {
            match row {
                VisibleRow::Root { node_index } | VisibleRow::GroupHeader { node_index, .. } => {
                    let item = self.get(node_index)?;
                    Some(item.display_path())
                },
                VisibleRow::Member {
                    node_index,
                    group_index,
                    member_index,
                } => self
                    .get(node_index)?
                    .resolve_member(group_index, member_index)
                    .into_option()
                    .map(ProjectFields::display_path),
                VisibleRow::MemberVendored {
                    node_index,
                    group_index,
                    member_index,
                    vendored_index,
                } => self
                    .get(node_index)?
                    .resolve_member_vendored(group_index, member_index, vendored_index)
                    .into_option()
                    .map(ProjectFields::display_path),
                VisibleRow::Vendored {
                    node_index,
                    vendored_index,
                } => self
                    .get(node_index)?
                    .resolve_vendored(vendored_index)
                    .into_option()
                    .map(ProjectFields::display_path),
                VisibleRow::WorktreeEntry {
                    node_index,
                    worktree_index,
                }
                | VisibleRow::WorktreeGroupHeader {
                    node_index,
                    worktree_index,
                    ..
                } => match &self.get(node_index)?.root_item {
                    RootItem::Worktrees(worktree_group) => worktree_group
                        .worktree_display_path(worktree_index)
                        .into_option(),
                    _ => None,
                },
                VisibleRow::WorktreeMember {
                    node_index,
                    worktree_index,
                    group_index,
                    member_index,
                } => match &self.get(node_index)?.root_item {
                    RootItem::Worktrees(worktree_group) => worktree_group
                        .worktree_member_display_path(worktree_index, group_index, member_index)
                        .into_option(),
                    _ => None,
                },
                VisibleRow::WorktreeMemberVendored {
                    node_index,
                    worktree_index,
                    group_index,
                    member_index,
                    vendored_index,
                } => match &self.get(node_index)?.root_item {
                    RootItem::Worktrees(worktree_group) => worktree_group
                        .member_vendored_ref(
                            worktree_index,
                            group_index,
                            member_index,
                            vendored_index,
                        )
                        .into_option()
                        .map(ProjectFields::display_path),
                    _ => None,
                },
                VisibleRow::WorktreeVendored {
                    node_index,
                    worktree_index,
                    vendored_index,
                } => match &self.get(node_index)?.root_item {
                    RootItem::Worktrees(worktree_group) => worktree_group
                        .worktree_vendored_display_path(worktree_index, vendored_index)
                        .into_option(),
                    _ => None,
                },
                VisibleRow::Submodule {
                    node_index,
                    submodule_index,
                } => {
                    let item = self.get(node_index)?;
                    let submodule = item.submodules().get(submodule_index)?;
                    Some(DisplayPath::new(project::home_relative_path(
                        &submodule.path,
                    )))
                },
            }
        })();
        display_path.into()
    }

    pub(in crate::tui) fn abs_path_for_row(&self, row: VisibleRow) -> Option<AbsolutePath> {
        match row {
            VisibleRow::Root { node_index } | VisibleRow::GroupHeader { node_index, .. } => {
                let item = self.get(node_index)?;
                Some(item.path().clone())
            },
            VisibleRow::Member {
                node_index,
                group_index,
                member_index,
            } => self
                .get(node_index)?
                .root_item
                .resolve_member(group_index, member_index)
                .into_option()
                .map(|p| p.path().clone()),
            VisibleRow::MemberVendored {
                node_index,
                group_index,
                member_index,
                vendored_index,
            } => self
                .get(node_index)?
                .root_item
                .resolve_member_vendored(group_index, member_index, vendored_index)
                .into_option()
                .map(|p| p.path().clone()),
            VisibleRow::Vendored {
                node_index,
                vendored_index,
            } => self
                .get(node_index)?
                .root_item
                .resolve_vendored(vendored_index)
                .into_option()
                .map(|p| p.path().clone()),
            VisibleRow::WorktreeEntry {
                node_index,
                worktree_index,
            }
            | VisibleRow::WorktreeGroupHeader {
                node_index,
                worktree_index,
                ..
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(worktree_group) => worktree_group
                    .worktree_abs_path(worktree_index)
                    .into_option(),
                _ => None,
            },
            VisibleRow::WorktreeMember {
                node_index,
                worktree_index,
                group_index,
                member_index,
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(worktree_group) => worktree_group
                    .worktree_member_abs_path(worktree_index, group_index, member_index)
                    .into_option(),
                _ => None,
            },
            VisibleRow::WorktreeMemberVendored {
                node_index,
                worktree_index,
                group_index,
                member_index,
                vendored_index,
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(worktree_group) => worktree_group
                    .member_vendored_ref(worktree_index, group_index, member_index, vendored_index)
                    .into_option()
                    .map(|p| p.path().clone()),
                _ => None,
            },
            VisibleRow::WorktreeVendored {
                node_index,
                worktree_index,
                vendored_index,
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(worktree_group) => worktree_group
                    .worktree_vendored_abs_path(worktree_index, vendored_index)
                    .into_option(),
                _ => None,
            },
            VisibleRow::Submodule {
                node_index,
                submodule_index,
            } => {
                let item = self.get(node_index)?;
                item.submodules()
                    .get(submodule_index)
                    .map(|s| s.path.clone())
            },
        }
    }

    pub(in crate::tui) fn expand_key_for_row(&self, row: VisibleRow) -> Option<ExpandKey> {
        match row {
            VisibleRow::Root { node_index } => self
                .get(node_index)?
                .has_children()
                .then_some(ExpandKey::Node(node_index)),
            VisibleRow::GroupHeader {
                node_index,
                group_index,
            } => Some(ExpandKey::Group(node_index, group_index)),
            VisibleRow::Member {
                node_index,
                group_index,
                member_index,
            } => {
                let member = self
                    .get(node_index)?
                    .root_item
                    .resolve_member(group_index, member_index)
                    .into_option()?;
                (!member.vendored().is_empty()).then_some(ExpandKey::Member(
                    node_index,
                    group_index,
                    member_index,
                ))
            },
            VisibleRow::WorktreeEntry {
                node_index,
                worktree_index,
            } => {
                let item = self.get(node_index)?;
                match &item.root_item {
                    RootItem::Worktrees(group) => {
                        match group.entry(worktree_index).into_option()? {
                            RustProject::Workspace(ws) => (ws.has_members()
                                || !ws.vendored().is_empty())
                            .then_some(ExpandKey::Worktree(node_index, worktree_index)),
                            RustProject::Package(pkg) => (!pkg.vendored().is_empty())
                                .then_some(ExpandKey::Worktree(node_index, worktree_index)),
                        }
                    },
                    _ => None,
                }
            },
            VisibleRow::WorktreeMember {
                node_index,
                worktree_index,
                group_index,
                member_index,
            } => {
                let item = self.get(node_index)?;
                match &item.root_item {
                    RootItem::Worktrees(group) => {
                        let member = group
                            .member_ref(worktree_index, group_index, member_index)
                            .into_option()?;
                        (!member.vendored().is_empty()).then_some(ExpandKey::WorktreeMember(
                            node_index,
                            worktree_index,
                            group_index,
                            member_index,
                        ))
                    },
                    _ => None,
                }
            },
            VisibleRow::WorktreeGroupHeader {
                node_index,
                worktree_index,
                group_index,
            } => Some(ExpandKey::WorktreeGroup(
                node_index,
                worktree_index,
                group_index,
            )),
            VisibleRow::MemberVendored { .. }
            | VisibleRow::Vendored { .. }
            | VisibleRow::Submodule { .. }
            | VisibleRow::WorktreeMemberVendored { .. }
            | VisibleRow::WorktreeVendored { .. } => None,
        }
    }

    /// Call `ExpansionModel::press_row`, then `ProjectList::recompute_visibility` after a toggle.
    pub(in crate::tui) fn press_row(
        &mut self,
        row: VisibleRow,
        include_non_rust: NonRustInclusion,
    ) -> RowPressResult {
        let mut expanded = std::mem::take(&mut self.expanded);
        let result = expanded.press_row(self, &row);
        self.expanded = expanded;
        if matches!(result, RowPressResult::Toggled(_)) {
            self.recompute_visibility(bool::from(include_non_rust));
        }
        result
    }

    pub(in crate::tui) fn dismiss_target_for_row_inner(
        &self,
        row: VisibleRow,
    ) -> Option<DismissTarget> {
        let dismiss_path = match row {
            VisibleRow::Root { node_index } | VisibleRow::GroupHeader { node_index, .. } => {
                self.get(node_index).map(|item| item.path().as_path())
            },
            VisibleRow::Member { node_index, .. }
            | VisibleRow::MemberVendored { node_index, .. }
            | VisibleRow::Vendored { node_index, .. }
            | VisibleRow::Submodule { node_index, .. } => {
                self.get(node_index).map(|item| item.path().as_path())
            },
            VisibleRow::WorktreeEntry {
                node_index,
                worktree_index,
            }
            | VisibleRow::WorktreeGroupHeader {
                node_index,
                worktree_index,
                ..
            }
            | VisibleRow::WorktreeMember {
                node_index,
                worktree_index,
                ..
            }
            | VisibleRow::WorktreeMemberVendored {
                node_index,
                worktree_index,
                ..
            }
            | VisibleRow::WorktreeVendored {
                node_index,
                worktree_index,
                ..
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(group) => group
                    .entry(worktree_index)
                    .into_option()
                    .map(|p| p.path().as_path()),
                _ => None,
            },
        };

        let owner = dismiss_path?;
        if self.is_deleted(owner) {
            return Some(DismissTarget::DeletedProject(AbsolutePath::from(owner)));
        }
        let selected = self.path_for_row(row)?;
        (selected != owner && self.is_deleted(selected))
            .then(|| DismissTarget::DeletedProject(AbsolutePath::from(selected)))
    }

    pub(in crate::tui) fn worktree_parent_node_index(&self, path: &Path) -> Option<usize> {
        self.iter()
            .enumerate()
            .find_map(|(ni, item)| match &item.root_item {
                RootItem::Worktrees(group) => {
                    group.iter_entries().any(|p| p.path() == path).then_some(ni)
                },
                _ => None,
            })
    }

    fn row_matches_project_path(&self, row: VisibleRow, target_path: &Path) -> bool {
        self.path_for_row(row)
            .is_some_and(|path| path == target_path)
    }

    pub(in crate::tui) const fn last_selected_path(&self) -> Option<&AbsolutePath> {
        self.paths.last_selected.as_ref()
    }

    /// The checkout root that owns the branch, CI runs, and all/branch
    /// display mode for `path`. A workspace member or vendored crate
    /// resolves to its containing checkout root; a checkout root resolves
    /// to itself. The resolution recurses through worktree groups, so a
    /// path under a linked checkout resolves to that checkout (not the
    /// group primary). Falls back to `path` when it resolves to no known
    /// checkout.
    pub(in crate::tui) fn ci_branch_owner_path(&self, path: &Path) -> AbsolutePath {
        self.checkout_root_for(path)
            .unwrap_or_else(|| AbsolutePath::from(path))
    }

    pub(in crate::tui) fn current_branch_for(&self, path: &Path) -> Option<&str> {
        let owner = self.ci_branch_owner_path(path);
        match self.git_info_for(owner.as_path())?.head.branch_name() {
            HeadBranch::Named(branch) => Some(branch),
            HeadBranch::Detached | HeadBranch::Unborn | HeadBranch::Unreadable => None,
        }
    }

    /// Whether the all/branch CI filter applies at `path`. It applies
    /// only on a published branch — one with an upstream, or the repo's
    /// default — whose runs the parent repo can hold. An unpublished
    /// branch (no upstream, not the default) has no branch-scoped run
    /// set to filter to, so the pane shows all runs and offers no toggle.
    pub(in crate::tui) fn ci_toggle_available_for_inner(&self, path: &Path) -> bool {
        self.current_branch_for(path).is_some()
            && self.ci_applicability(path) == CiApplicability::Applies
    }

    pub(in crate::tui) fn owner_repo_for_path_inner(&self, path: &Path) -> Option<OwnerRepo> {
        let entry_path = self.entry_containing(path)?.root_item.path().clone();
        self.fetch_url_for(entry_path.as_path())
            .as_deref()
            .and_then(project::parse_owner_repo)
    }
}

impl ProjectList {
    /// Expand every node and named group, restoring selection after recompute.
    pub(in crate::tui) fn expand_all(&mut self, include_non_rust: bool) {
        let selected_path = self
            .paths
            .collapsed_selected
            .take()
            .or_else(|| self.selected_project_path().map(AbsolutePath::from));
        self.paths.collapsed_anchor = None;
        let mut expanded = std::mem::take(&mut self.expanded);
        expanded.expand_all(&WorktreeContainerExpansion(self));
        self.expanded = expanded;
        if let Some(path) = selected_path {
            self.select_project_in_tree(path.as_path(), include_non_rust);
        }
    }

    /// Clear all expansions, then recompute and restore selection.
    pub(in crate::tui) fn collapse_all(&mut self, include_non_rust: bool) {
        let selected_path = self.selected_project_path().map(AbsolutePath::from);
        let anchor = self.selected_row().map(VisibleRow::collapse_anchor);
        let mut expanded = std::mem::take(&mut self.expanded);
        expanded.collapse_all(self);
        self.expanded = expanded;
        self.recompute_visibility(include_non_rust);
        if let Some(anchor) = anchor
            && let Some(pos) = self.visible_rows().iter().position(|row| *row == anchor)
        {
            self.set_cursor(pos);
        }
        let anchor_path = self.selected_project_path().map(AbsolutePath::from);
        if selected_path == anchor_path {
            self.paths.collapsed_selected = None;
            self.paths.collapsed_anchor = None;
        } else {
            self.paths.collapsed_selected = selected_path;
            self.paths.collapsed_anchor = anchor_path;
        }
    }

    /// Mark all nodes containing `target_path` as expanded.
    fn expand_path_in_tree(&mut self, target_path: &Path) {
        let (roots, expanded) = self.iter_with_expanded_mut();
        for (ni, entry) in roots.enumerate() {
            match &entry.root_item {
                RootItem::Rust(RustProject::Workspace(ws)) => {
                    for (gi, group) in ws.groups().iter().enumerate() {
                        for (member_index, member) in group.members().iter().enumerate() {
                            if member.path() == target_path {
                                expanded.expand(ExpandKey::Node(ni), 0);
                                if group.is_named() {
                                    expanded.expand(ExpandKey::Group(ni, gi), 0);
                                }
                            }
                            if member
                                .vendored()
                                .iter()
                                .any(|vendored| vendored.path() == target_path)
                            {
                                expanded.expand(ExpandKey::Node(ni), 0);
                                expanded.expand(ExpandKey::Member(ni, gi, member_index), 0);
                                if group.is_named() {
                                    expanded.expand(ExpandKey::Group(ni, gi), 0);
                                }
                            }
                        }
                    }
                    for vendored in ws.vendored() {
                        if vendored.path() == target_path {
                            expanded.expand(ExpandKey::Node(ni), 0);
                        }
                    }
                },
                RootItem::Rust(RustProject::Package(pkg)) => {
                    for vendored in pkg.vendored() {
                        if vendored.path() == target_path {
                            expanded.expand(ExpandKey::Node(ni), 0);
                        }
                    }
                },
                RootItem::NonRust(_) => {},
                RootItem::Worktrees(group) => {
                    for (wi, entry) in group.iter_entries().enumerate() {
                        if entry.path() == target_path {
                            expanded.expand(ExpandKey::Node(ni), 0);
                        }
                        if let RustProject::Workspace(ws) = entry {
                            for (gi, g) in ws.groups().iter().enumerate() {
                                for (member_index, member) in g.members().iter().enumerate() {
                                    if member.path() == target_path {
                                        expanded.expand(ExpandKey::Node(ni), 0);
                                        expanded.expand(ExpandKey::Worktree(ni, wi), 0);
                                        if g.is_named() {
                                            expanded
                                                .expand(ExpandKey::WorktreeGroup(ni, wi, gi), 0);
                                        }
                                    }
                                    if member
                                        .vendored()
                                        .iter()
                                        .any(|vendored| vendored.path() == target_path)
                                    {
                                        expanded.expand(ExpandKey::Node(ni), 0);
                                        expanded.expand(ExpandKey::Worktree(ni, wi), 0);
                                        expanded.expand(
                                            ExpandKey::WorktreeMember(ni, wi, gi, member_index),
                                            0,
                                        );
                                        if g.is_named() {
                                            expanded
                                                .expand(ExpandKey::WorktreeGroup(ni, wi, gi), 0);
                                        }
                                    }
                                }
                            }
                        }
                        for vendored in entry.rust_info().vendored() {
                            if vendored.path() == target_path {
                                expanded.expand(ExpandKey::Node(ni), 0);
                                expanded.expand(ExpandKey::Worktree(ni, wi), 0);
                            }
                        }
                    }
                },
            }
        }
    }

    /// After expanding a path, find the visible row matching it and put
    /// the cursor on it (no-op if none match).
    fn select_matching_visible_row(&mut self, target_path: &Path, include_non_rust: bool) {
        self.recompute_visibility(include_non_rust);
        let selected_index = self
            .visible_rows()
            .iter()
            .position(|row| self.row_matches_project_path(*row, target_path));
        if let Some(selected_index) = selected_index {
            self.set_cursor(selected_index);
        }
    }

    /// Composes `expand_path_in_tree` + `select_matching_visible_row`.
    pub(in crate::tui) fn select_project_in_tree(
        &mut self,
        target_path: &Path,
        include_non_rust: bool,
    ) {
        self.expand_path_in_tree(target_path);
        self.select_matching_visible_row(target_path, include_non_rust);
    }

    /// Collapse the selected row through the shared tree model.
    pub(in crate::tui) fn collapse(&mut self, include_non_rust: bool) -> bool {
        let Some(row) = self.selected_row() else {
            return false;
        };
        let mut expanded = std::mem::take(&mut self.expanded);
        let result = expanded.collapse_row(self, row);
        self.expanded = expanded;
        self.recompute_visibility(include_non_rust);
        if let Some(pos) = self
            .visible_rows()
            .iter()
            .position(|row| *row == result.selected)
        {
            self.set_cursor(pos);
        }
        result.changed == ExpansionChange::Changed || result.selected != row
    }

    /// Whether the group at `(ni, gi)` is an inline (unnamed) group.
    fn is_inline_group(&self, ni: usize, gi: usize) -> bool {
        let Some(item) = self.get(ni) else {
            return true;
        };
        match &item.root_item {
            RootItem::Rust(RustProject::Workspace(ws)) => {
                ws.groups().get(gi).is_some_and(|g| !g.is_named())
            },
            _ => true,
        }
    }

    /// Whether the worktree group at `(ni, wi, gi)` is an inline (unnamed) group.
    fn is_worktree_inline_group(&self, ni: usize, wi: usize, gi: usize) -> bool {
        let Some(item) = self.get(ni) else {
            return true;
        };
        match &item.root_item {
            RootItem::Worktrees(group) => match group.entry(wi).into_option() {
                Some(RustProject::Workspace(ws)) => {
                    ws.groups().get(gi).is_some_and(|g| !g.is_named())
                },
                _ => true,
            },
            _ => true,
        }
    }

    /// Map the currently selected row to a [`CleanSelection`] when the
    /// Clean shortcut should be enabled on it.
    pub(in crate::tui) fn clean_selection(&self) -> Option<CleanSelection> {
        let row = self.selected_row()?;
        match row {
            VisibleRow::Root { node_index } => {
                let entry = self.get(node_index)?;
                match &entry.root_item {
                    RootItem::Rust(rust) => Some(CleanSelection::Project {
                        root: rust.path().clone(),
                    }),
                    RootItem::Worktrees(group) => Some(worktree_group_selection(group)),
                    RootItem::NonRust(_) => None,
                }
            },
            VisibleRow::WorktreeEntry {
                node_index,
                worktree_index,
            } => match &self.get(node_index)?.root_item {
                RootItem::Worktrees(worktree_group) => worktree_group
                    .worktree_path_ref(worktree_index)
                    .into_option()
                    .map(|path| CleanSelection::Project {
                        root: AbsolutePath::from(path),
                    }),
                _ => None,
            },
            _ => None,
        }
    }

    /// Move the cursor to the `Root` row for `node_index`, if visible.
    pub(in crate::tui) fn select_root_row(&mut self, node_index: usize) {
        if let Some(pos) = self
            .visible_rows()
            .iter()
            .position(|row| matches!(row, VisibleRow::Root { node_index: ni } if *ni == node_index))
        {
            self.set_cursor(pos);
        }
    }

    /// Project the live expansion set onto restart-stable [`ExpandTarget`]s for
    /// persistence. Only currently-expanded containers are emitted, so the
    /// saved set is exactly what the user has open.
    pub(in crate::tui) fn export_expanded(&self) -> Vec<ExpandTarget> {
        expand_state::collect_expandable_targets(self)
            .into_iter()
            .filter(|(key, _)| self.expanded.is_open(key, 0))
            .map(|(_, target)| target)
            .collect()
    }

    /// Re-open every container named by `targets` against the current tree.
    /// Targets whose path or group no longer exists are silently skipped, so a
    /// persisted set survives projects being added or removed.
    pub(in crate::tui) fn apply_expanded(&mut self, targets: &[ExpandTarget]) {
        if targets.is_empty() {
            return;
        }
        let wanted: HashSet<&ExpandTarget> = targets.iter().collect();
        let keys: Vec<ExpandKey> = expand_state::collect_expandable_targets(self)
            .into_iter()
            .filter(|(_, target)| wanted.contains(target))
            .map(|(key, _)| key)
            .collect();
        for key in keys {
            self.expanded.expand(key, 0);
        }
    }

    /// Snapshot expansion of every top-level node so a tree rebuild can
    /// re-apply the same logical expansions to a re-indexed layout.
    pub(in crate::tui) fn capture_legacy_root_expansions(&self) -> Vec<LegacyRootExpansion> {
        self.iter()
            .enumerate()
            .filter_map(|(ni, entry)| {
                if !self.expanded.is_open(&ExpandKey::Node(ni), 0) {
                    return None;
                }
                match &entry.root_item {
                    RootItem::Rust(RustProject::Workspace(ws)) => Some(LegacyRootExpansion {
                        root_path:      ws.path().clone(),
                        old_node_index: ni,
                        expansion_kind: LegacyRootExpansionKind::from(
                            ws.has_members() || !ws.vendored().is_empty(),
                        ),
                        named_groups:   ws
                            .groups()
                            .iter()
                            .enumerate()
                            .filter_map(|(gi, group)| {
                                group
                                    .is_named()
                                    .then(|| self.expanded.is_open(&ExpandKey::Group(ni, gi), 0))
                                    .filter(|expanded| *expanded)
                                    .map(|_| gi)
                            })
                            .collect(),
                    }),
                    RootItem::Rust(RustProject::Package(pkg)) => Some(LegacyRootExpansion {
                        root_path:      pkg.path().clone(),
                        old_node_index: ni,
                        expansion_kind: LegacyRootExpansionKind::from(!pkg.vendored().is_empty()),
                        named_groups:   Vec::new(),
                    }),
                    _ => None,
                }
            })
            .collect()
    }

    /// Re-apply expansions captured by `capture_legacy_root_expansions`,
    /// adapting old node indices to the post-rebuild layout.
    pub(in crate::tui) fn migrate_legacy_root_expansions(
        &mut self,
        legacy: &[LegacyRootExpansion],
    ) {
        if legacy.is_empty() {
            return;
        }
        let (roots, expanded) = self.iter_with_expanded_mut();
        let entries: Vec<(usize, &RootItem)> = roots
            .enumerate()
            .map(|(idx, entry)| (idx, &entry.root_item))
            .collect();
        for legacy_root in legacy {
            let Some((current_index, item)) = entries
                .iter()
                .find(|(_, item)| item.path() == legacy_root.root_path.as_path())
                .map(|(idx, item)| (*idx, *item))
            else {
                continue;
            };
            match item {
                RootItem::Worktrees(group) if group.renders_as_group() => {
                    expanded.expand(ExpandKey::Node(current_index), 0);
                    if legacy_root.expansion_kind.had_children() {
                        expanded.expand(ExpandKey::Worktree(current_index, 0), 0);
                    }
                    if let RustProject::Workspace(ws) = &group.primary {
                        for &group_index in &legacy_root.named_groups {
                            if ws.groups().get(group_index).is_some() {
                                expanded.expand(
                                    ExpandKey::WorktreeGroup(current_index, 0, group_index),
                                    0,
                                );
                            }
                            expanded.collapse(
                                ExpandKey::Group(legacy_root.old_node_index, group_index),
                                0,
                            );
                        }
                    }
                },
                _ => {},
            }
        }
    }

    /// Stamp each [`PackageRecord`]'s derived [`Cargo`] fields onto
    /// the matching package / workspace member / vendored package.
    pub(in crate::tui) fn apply_cargo_fields_from_workspace_metadata(
        &mut self,
        metadata: &WorkspaceMetadata,
    ) {
        for record in metadata.packages.values() {
            let Some(manifest_dir) = record.manifest_path.as_path().parent() else {
                continue;
            };
            let cargo = Cargo::from(record);
            if let Some(rust_info) = self.rust_info_at_path_mut(manifest_dir) {
                rust_info.cargo = cargo.clone();
            }
            if let Some(vendored) = self.vendored_at_path_mut(manifest_dir) {
                vendored.cargo = cargo;
            }
        }
    }

    /// Synchronize workspace member rows from fresh `cargo metadata`.
    pub(in crate::tui) fn sync_workspace_members_from_metadata(
        &mut self,
        metadata: &WorkspaceMetadata,
        inline_dirs: &[String],
    ) -> bool {
        let mut changed = false;
        for entry in self.roots.values_mut() {
            if sync_root_item_members_from_metadata(&mut entry.root_item, metadata, inline_dirs) {
                changed = true;
            }
        }
        if changed {
            self.rebuild_path_index();
        }
        changed
    }

    /// The most language table rows of any project that has stats.
    pub(in crate::tui) const fn most_language_rows(&self) -> usize { self.most_language_rows }

    /// Apply a batch of `LanguageStats` to matching projects.
    pub(in crate::tui) fn handle_language_stats_batch(
        &mut self,
        entries: Vec<(AbsolutePath, LanguageStats)>,
    ) {
        for (path, stats) in entries {
            let rows = stats.row_count();
            match self.at_path_mut(path.as_path()) {
                ProjectPathLookup::Found(project) => {
                    project.language_stats = ProjectLanguageScan::Collected(stats);
                    self.most_language_rows = self.most_language_rows.max(rows);
                },
                ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => {},
            }
        }
    }

    /// Apply a batch of `TestCounts` to matching projects.
    pub(in crate::tui) fn handle_test_counts_batch(
        &mut self,
        entries: Vec<(AbsolutePath, TestCounts)>,
    ) {
        for (path, counts) in entries {
            match self.at_path_mut(path.as_path()) {
                ProjectPathLookup::Found(project) => {
                    project.test_counts.store(counts);
                },
                ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => {},
            }
        }
    }

    /// Store a complete crates.io release on the matching project.
    pub(in crate::tui) fn handle_crates_io_version_msg(
        &mut self,
        path: &Path,
        release: CratesIoRelease,
    ) {
        if let Some(rust_info) = self.rust_info_at_path_mut(path) {
            rust_info.crates_io.accept(release);
        } else if let Some(vendored) = self.vendored_at_path_mut(path) {
            vendored.crates_io.accept(release);
        }
    }

    pub(in crate::tui) fn handle_repo_meta(
        &mut self,
        path: &Path,
        stars: u64,
        description: RepositoryDescription,
    ) {
        if let Some(repo) = self.ensure_git_repo_for(path) {
            let description = match description {
                RepositoryDescription::NotProvided => GitHubDescription::NotProvided,
                RepositoryDescription::Text(text) => GitHubDescription::Text(text),
            };
            repo.github_info.store(stars, description);
        }
    }

    /// Collect root project metadata for the lint runtime.
    pub(in crate::tui) fn lint_runtime_root_entries(&self) -> Vec<LintRuntimeRootEntry> {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for entry in self {
            let items: Vec<LintRuntimeRootEntry> = match &entry.root_item {
                RootItem::Worktrees(group) => group
                    .iter_entries()
                    .map(|project| LintRuntimeRootEntry {
                        path:                project.path().clone(),
                        linked_primary_root: project.linked_primary_root(),
                    })
                    .collect(),
                RootItem::Rust(project) => vec![LintRuntimeRootEntry {
                    path:                project.path().clone(),
                    linked_primary_root: project.linked_primary_root(),
                }],
                RootItem::NonRust(_) => Vec::new(),
            };
            for item in items {
                if seen.insert(item.path.clone()) {
                    entries.push(item);
                }
            }
        }
        entries
    }

    /// Whether any project in the current snapshot is non-Rust.
    pub(in crate::tui) fn has_cached_non_rust_projects(&self) -> bool {
        let mut found = false;
        self.for_each_leaf(|item| {
            if !item.is_rust() {
                found = true;
            }
        });
        found
    }

    /// Whether the currently-selected project's path has been dismissed.
    pub(in crate::tui) fn selected_project_is_deleted(&self) -> bool {
        self.selected_project_path()
            .is_some_and(|path| self.is_deleted(path))
    }

    /// Resolve the current selection to the absolute path of its
    /// containing root entry (Workspace, Package, or worktree primary).
    pub(in crate::tui) fn selected_ci_path(&self) -> Option<AbsolutePath> {
        let path = self.selected_project_path()?;
        let entry = self.entry_containing(path)?;
        Some(entry.root_item.path().clone())
    }

    /// CI runs at `path`, with display-mode resolved against `ci`.
    /// Consumed by the CI-runs detail pane.
    ///
    /// Branch filtering applies only when the all/branch toggle is
    /// available (see `ci_toggle_available_for_inner`). On an
    /// unpublished branch — or a row with no branch — every run is
    /// shown unfiltered, matching the `All` view.
    pub(in crate::tui) fn ci_runs_for_ci_pane(&self, path: &Path, ci: &Ci) -> Vec<CiRun> {
        match self.ci_applicability(path) {
            CiApplicability::UnreadableEvidence => return Vec::new(),
            CiApplicability::Applies | CiApplicability::Unpublished => {},
        }
        let ProjectCiInfoAccess::Loaded(info) = self.ci_info_for(path) else {
            return Vec::new();
        };
        if !self.ci_toggle_available_for_inner(path) {
            return info.runs.clone();
        }
        let Some(branch) = self.current_branch_for(path) else {
            return info.runs.clone();
        };
        if ci.display_mode_for(self.ci_branch_owner_path(path).as_path()) == CiRunDisplayMode::All {
            return info.runs.clone();
        }
        info.runs
            .iter()
            .filter(|run| run.branch == branch)
            .cloned()
            .collect()
    }
}

fn sync_root_item_members_from_metadata(
    item: &mut RootItem,
    metadata: &WorkspaceMetadata,
    inline_dirs: &[String],
) -> bool {
    match item {
        RootItem::Rust(RustProject::Workspace(ws)) => {
            sync_workspace_members_from_metadata(ws, metadata, inline_dirs)
        },
        RootItem::Worktrees(group) => {
            let mut changed = false;
            for ws in std::iter::once(&mut group.primary)
                .chain(group.linked.iter_mut())
                .filter_map(|entry| match entry {
                    RustProject::Workspace(ws) => Some(ws),
                    RustProject::Package(_) => None,
                })
            {
                if sync_workspace_members_from_metadata(ws, metadata, inline_dirs) {
                    changed = true;
                }
            }
            changed
        },
        RootItem::Rust(RustProject::Package(_)) | RootItem::NonRust(_) => false,
    }
}

fn sync_workspace_members_from_metadata(
    ws: &mut Workspace,
    metadata: &WorkspaceMetadata,
    inline_dirs: &[String],
) -> bool {
    if ws.path() != &metadata.declared_checkout_root {
        return false;
    }

    let current = workspace_member_signature(ws);
    let members = metadata_member_packages(ws, metadata);
    let incoming = package_signature(&members);
    grouping::replace_workspace_members(ws, members, inline_dirs);
    current != incoming
}

fn metadata_member_packages(ws: &mut Workspace, metadata: &WorkspaceMetadata) -> Vec<Package> {
    let mut existing = std::mem::take(ws.groups_mut())
        .into_iter()
        .flat_map(crate::project::MemberGroup::into_members)
        .map(|member| (member.path().clone(), member))
        .collect::<HashMap<_, _>>();

    let mut members = metadata
        .packages
        .values()
        .filter_map(|record| metadata_member_package(ws, record, &mut existing))
        .collect::<Vec<_>>();
    for mut member in existing.into_values() {
        if retain_package(&mut member) {
            members.push(member);
        }
    }
    members
}

fn metadata_member_package(
    ws: &Workspace,
    record: &PackageRecord,
    existing: &mut HashMap<AbsolutePath, Package>,
) -> Option<Package> {
    let manifest_dir = record.manifest_path.as_path().parent()?;
    if manifest_dir == ws.path().as_path() || !manifest_dir.starts_with(ws.path().as_path()) {
        return None;
    }

    let path = AbsolutePath::from(manifest_dir.to_path_buf());
    let mut member = existing.remove(&path).unwrap_or_else(|| Package {
        path: path.clone(),
        name: PackageDeclaredName::Named(record.name.clone()),
        ..Package::default()
    });
    member.name = PackageDeclaredName::Named(record.name.clone());
    member.rust.cargo = Cargo::from(record);
    Some(member)
}

fn workspace_member_signature(ws: &Workspace) -> Vec<(AbsolutePath, ProjectName<String>)> {
    package_signature(ws.groups().iter().flat_map(MemberGroup::members))
}

fn package_signature<'a>(
    members: impl IntoIterator<Item = &'a Package>,
) -> Vec<(AbsolutePath, ProjectName<String>)> {
    let mut signature = members
        .into_iter()
        .map(|member| {
            let name = match member.name() {
                ProjectName::Unnamed => ProjectName::Unnamed,
                ProjectName::Named(name) => ProjectName::Named(name.to_string()),
            };
            (member.path().clone(), name)
        })
        .collect::<Vec<_>>();
    signature.sort_by(|left, right| {
        left.0
            .as_path()
            .cmp(right.0.as_path())
            .then_with(|| left.1.cmp(&right.1))
    });
    signature
}

/// Classification of how a path resolves against `ProjectList.roots`, used
/// by `git_repo_for_mut` / `ensure_git_repo_for` to look up by key in a
/// second pass without holding a long-lived mutable borrow.
enum GitRepoLookup {
    /// `path` is the path of a top-level entry.
    Direct(AbsolutePath),
    /// `path` is a submodule (`submodule`) under entry `entry`.
    Submodule {
        entry:     AbsolutePath,
        submodule: usize,
    },
    /// `path` is inside some entry's hierarchy but isn't the entry root
    /// itself or any submodule (e.g. a worktree's checkout path).
    Containing(AbsolutePath),
}

impl GitRepoLookup {
    fn find(list: &ProjectList, path: &Path) -> Option<Self> {
        let location = match list.project_location(path) {
            ProjectPathLookup::Found(location) => location,
            ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => return None,
        };
        if list.roots.contains_key(path) {
            return Some(Self::Direct(AbsolutePath::from(path)));
        }
        let entry = list.get(location.root_index)?;
        match location.repository {
            RepositoryLocation::Submodule { root_index, index } => Some(Self::Submodule {
                entry:     list.get(root_index)?.path().clone(),
                submodule: index,
            }),
            RepositoryLocation::ContainingRoot => Some(Self::Containing(entry.path().clone())),
        }
    }
}

/// Build a `CleanSelection::WorktreeGroup` from a live `WorktreeGroup`.
fn worktree_group_selection(group: &WorktreeGroup) -> CleanSelection {
    CleanSelection::WorktreeGroup {
        primary: group.primary.path().clone(),
        linked:  group.linked.iter().map(|p| p.path().clone()).collect(),
    }
}

#[cfg(test)]
#[path = "path_index_tests.rs"]
mod path_index_tests;

fn checkout(root: &RootItem, place: CheckoutLocation) -> Option<&RustProject> {
    match (root, place) {
        (RootItem::Rust(project), CheckoutLocation::Root) => Some(project),
        (RootItem::Worktrees(group), CheckoutLocation::Primary) => Some(&group.primary),
        (RootItem::Worktrees(group), CheckoutLocation::Linked(index)) => group.linked.get(index),
        _ => None,
    }
}

fn checkout_mut(root: &mut RootItem, place: CheckoutLocation) -> Option<&mut RustProject> {
    match (root, place) {
        (RootItem::Rust(project), CheckoutLocation::Root) => Some(project),
        (RootItem::Worktrees(group), CheckoutLocation::Primary) => Some(&mut group.primary),
        (RootItem::Worktrees(group), CheckoutLocation::Linked(index)) => {
            group.linked.get_mut(index)
        },
        _ => None,
    }
}

enum RustProjectNode<'a> {
    Checkout(&'a RustProject),
    Member(&'a Package),
}

impl<'a> RustProjectNode<'a> {
    fn fields(self) -> &'a dyn ProjectFields {
        match self {
            Self::Checkout(project) => project,
            Self::Member(package) => package,
        }
    }

    const fn rust_info(self) -> &'a RustInfo {
        match self {
            Self::Checkout(project) => project.rust_info(),
            Self::Member(package) => &package.rust,
        }
    }
}

fn rust_node(project: &RustProject, place: RustOwnerLocation) -> Option<RustProjectNode<'_>> {
    match place {
        RustOwnerLocation::Checkout => Some(RustProjectNode::Checkout(project)),
        RustOwnerLocation::Member { group, member } => match project {
            RustProject::Workspace(workspace) => Some(RustProjectNode::Member(
                workspace.groups().get(group)?.members().get(member)?,
            )),
            RustProject::Package(_) => None,
        },
    }
}

fn rust_owner(project: &RustProject, place: RustOwnerLocation) -> Option<&RustInfo> {
    rust_node(project, place).map(RustProjectNode::rust_info)
}

fn rust_owner_mut(project: &mut RustProject, place: RustOwnerLocation) -> Option<&mut RustInfo> {
    match place {
        RustOwnerLocation::Checkout => Some(project.rust_info_mut()),
        RustOwnerLocation::Member { group, member } => match project {
            RustProject::Workspace(workspace) => Some(
                &mut workspace
                    .groups_mut()
                    .get_mut(group)?
                    .members_mut()
                    .get_mut(member)?
                    .rust,
            ),
            RustProject::Package(_) => None,
        },
    }
}

fn index_rust_project(
    project: &RustProject,
    checkout: CheckoutLocation,
    add: &mut impl FnMut(&AbsolutePath, CheckoutLocation, ProjectNodeLocation),
) {
    add(
        project.path(),
        checkout,
        ProjectNodeLocation::Rust(RustOwnerLocation::Checkout),
    );
    if let RustProject::Workspace(workspace) = project {
        for (group, members) in workspace.groups().iter().enumerate() {
            for (member, package) in members.members().iter().enumerate() {
                let owner = RustOwnerLocation::Member { group, member };
                add(package.path(), checkout, ProjectNodeLocation::Rust(owner));
                for (index, vendored) in package.vendored().iter().enumerate() {
                    add(
                        vendored.path(),
                        checkout,
                        ProjectNodeLocation::Vendored { owner, index },
                    );
                }
            }
        }
    }
    for (index, vendored) in project.rust_info().vendored().iter().enumerate() {
        add(
            vendored.path(),
            checkout,
            ProjectNodeLocation::Vendored {
                owner: RustOwnerLocation::Checkout,
                index,
            },
        );
    }
}
