use tui_pane::ExpansionModel;

use crate::project::AbsolutePath;
use crate::project::GitStatus;
use crate::project::LiveWorktreeSelection;
use crate::project::MemberGroup;
use crate::project::ProjectFields;
use crate::project::RootItem;
use crate::project::RustProject;
use crate::project::Submodule;
use crate::project::VendoredPackage;
use crate::project::Visibility;
use crate::project::WorktreeGroup;
use crate::tui::project_list_state::ProjectList;

// `ExpandKey`, `VisibleRow` and `compute_visible_rows` flatten nested `ProjectList::roots` into
// a `Vec<VisibleRow>` for rendering, entering or skipping containers according to the user
// expansion overrides in the shared model.

/// User-driven expansion state key. Identifies which of the
/// nested containers (root nodes, named groups, worktree
/// entries, worktree groups) the user has toggled open.
#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub(in crate::tui) enum ExpandKey {
    Node(usize),
    Group(usize, usize),
    Member(usize, usize, usize),
    Worktree(usize, usize),
    WorktreeGroup(usize, usize, usize),
    WorktreeMember(usize, usize, usize, usize),
}

impl ExpandKey {
    pub(super) const fn row(&self) -> VisibleRow {
        match *self {
            Self::Node(node_index) => VisibleRow::Root { node_index },
            Self::Group(node_index, group_index) => VisibleRow::GroupHeader {
                node_index,
                group_index,
            },
            Self::Member(node_index, group_index, member_index) => VisibleRow::Member {
                node_index,
                group_index,
                member_index,
            },
            Self::Worktree(node_index, worktree_index) => VisibleRow::WorktreeEntry {
                node_index,
                worktree_index,
            },
            Self::WorktreeGroup(node_index, worktree_index, group_index) => {
                VisibleRow::WorktreeGroupHeader {
                    node_index,
                    worktree_index,
                    group_index,
                }
            },
            Self::WorktreeMember(node_index, worktree_index, group_index, member_index) => {
                VisibleRow::WorktreeMember {
                    node_index,
                    worktree_index,
                    group_index,
                    member_index,
                }
            },
        }
    }
}

/// What a visible row represents.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::tui) enum VisibleRow {
    /// A top-level project/workspace root.
    Root { node_index: usize },
    /// A group header (e.g., "examples").
    GroupHeader {
        node_index:  usize,
        group_index: usize,
    },
    /// An actual project member.
    Member {
        node_index:   usize,
        group_index:  usize,
        member_index: usize,
    },
    /// A vendored crate nested under a workspace member.
    MemberVendored {
        node_index:     usize,
        group_index:    usize,
        member_index:   usize,
        vendored_index: usize,
    },
    /// A vendored crate nested directly under the root project.
    Vendored {
        node_index:     usize,
        vendored_index: usize,
    },
    /// A worktree entry shown directly under the parent node.
    WorktreeEntry {
        node_index:     usize,
        worktree_index: usize,
    },
    /// A group header inside an expanded worktree entry.
    WorktreeGroupHeader {
        node_index:     usize,
        worktree_index: usize,
        group_index:    usize,
    },
    /// A member inside an expanded worktree entry.
    WorktreeMember {
        node_index:     usize,
        worktree_index: usize,
        group_index:    usize,
        member_index:   usize,
    },
    /// A vendored crate nested under a member inside an expanded worktree entry.
    WorktreeMemberVendored {
        node_index:     usize,
        worktree_index: usize,
        group_index:    usize,
        member_index:   usize,
        vendored_index: usize,
    },
    /// A vendored crate nested under a worktree entry.
    WorktreeVendored {
        node_index:     usize,
        worktree_index: usize,
        vendored_index: usize,
    },
    /// A git submodule nested under the root project.
    Submodule {
        node_index:      usize,
        submodule_index: usize,
    },
}

impl ProjectList {
    /// Flatten the nested project tree into the linear list of
    /// rows the renderer walks. Expansion state controls which
    /// nested containers are walked into; `include_non_rust`
    /// gates whether non-Rust roots are emitted; `Dismissed`
    /// roots are always filtered out.
    pub(in crate::tui) fn compute_visible_rows(
        &self,
        expanded: &ExpansionModel<ExpandKey>,
        include_non_rust: bool,
    ) -> Vec<VisibleRow> {
        let mut visible_rows = Vec::new();
        for (ni, project_entry) in self.iter().enumerate() {
            let item = &project_entry.root_item;
            if matches!(item.visibility(), Visibility::Dismissed) {
                continue;
            }
            if !include_non_rust && !item.is_rust() {
                continue;
            }
            visible_rows.push(VisibleRow::Root { node_index: ni });
            if !expanded.is_open(&ExpandKey::Node(ni), 0) {
                continue;
            }
            match item {
                RootItem::Rust(RustProject::Workspace(ws)) => {
                    emit_groups(&mut visible_rows, ni, ws.groups(), expanded);
                    emit_vendored_rows(&mut visible_rows, ni, ws.vendored());
                },
                RootItem::Rust(RustProject::Package(pkg)) => {
                    emit_vendored_rows(&mut visible_rows, ni, pkg.vendored());
                },
                RootItem::NonRust(_) => {},
                RootItem::Worktrees(worktree_group) => {
                    if worktree_group.renders_as_group() {
                        emit_worktree_group(&mut visible_rows, ni, worktree_group, expanded);
                    } else {
                        match worktree_group.live_selection() {
                            LiveWorktreeSelection::Workspace(workspace) => {
                                emit_groups(&mut visible_rows, ni, workspace.groups(), expanded);
                                emit_vendored_rows(&mut visible_rows, ni, workspace.vendored());
                            },
                            LiveWorktreeSelection::Package(package) => {
                                emit_vendored_rows(&mut visible_rows, ni, package.vendored());
                            },
                            LiveWorktreeSelection::NoneLive
                            | LiveWorktreeSelection::MultipleLive => {},
                        }
                    }
                },
            }
            emit_submodule_rows(&mut visible_rows, ni, item.submodules());
        }
        visible_rows
    }
}

// Preserve tree indices while excluding children that the user dismissed.
fn undismissed_children<T: ProjectFields>(children: &[T]) -> impl Iterator<Item = (usize, &T)> {
    children
        .iter()
        .enumerate()
        .filter(|(_, child)| child.visibility() != Visibility::Dismissed)
}

fn emit_groups(
    rows: &mut Vec<VisibleRow>,
    ni: usize,
    groups: &[MemberGroup],
    expanded: &ExpansionModel<ExpandKey>,
) {
    for (gi, group) in groups.iter().enumerate() {
        match group {
            MemberGroup::Inline { members } => {
                for (mi, member) in undismissed_children(members) {
                    rows.push(VisibleRow::Member {
                        node_index:   ni,
                        group_index:  gi,
                        member_index: mi,
                    });
                    if expanded.is_open(&ExpandKey::Member(ni, gi, mi), 0) {
                        emit_member_vendored_rows(rows, ni, gi, mi, member.vendored());
                    }
                }
            },
            MemberGroup::Named { members, .. } => {
                rows.push(VisibleRow::GroupHeader {
                    node_index:  ni,
                    group_index: gi,
                });
                if expanded.is_open(&ExpandKey::Group(ni, gi), 0) {
                    for (mi, member) in undismissed_children(members) {
                        rows.push(VisibleRow::Member {
                            node_index:   ni,
                            group_index:  gi,
                            member_index: mi,
                        });
                        if expanded.is_open(&ExpandKey::Member(ni, gi, mi), 0) {
                            emit_member_vendored_rows(rows, ni, gi, mi, member.vendored());
                        }
                    }
                }
            },
        }
    }
}

fn emit_member_vendored_rows(
    rows: &mut Vec<VisibleRow>,
    ni: usize,
    gi: usize,
    mi: usize,
    vendored: &[VendoredPackage],
) {
    for (vi, _) in undismissed_children(vendored) {
        rows.push(VisibleRow::MemberVendored {
            node_index:     ni,
            group_index:    gi,
            member_index:   mi,
            vendored_index: vi,
        });
    }
}

fn emit_vendored_rows(rows: &mut Vec<VisibleRow>, ni: usize, vendored: &[VendoredPackage]) {
    for (vi, _) in undismissed_children(vendored) {
        rows.push(VisibleRow::Vendored {
            node_index:     ni,
            vendored_index: vi,
        });
    }
}

fn emit_submodule_rows(rows: &mut Vec<VisibleRow>, ni: usize, submodules: &[Submodule]) {
    for (si, _) in undismissed_children(submodules) {
        rows.push(VisibleRow::Submodule {
            node_index:      ni,
            submodule_index: si,
        });
    }
}

fn emit_worktree_group(
    rows: &mut Vec<VisibleRow>,
    ni: usize,
    worktree_group: &WorktreeGroup,
    expanded: &ExpansionModel<ExpandKey>,
) {
    let mut entries: Vec<_> = worktree_group
        .iter_entries()
        .enumerate()
        .filter(|(_, rust_project)| !matches!(rust_project.visibility(), Visibility::Dismissed))
        .map(|(wi, rust_project)| {
            (
                rust_project.root_directory_name().into_string(),
                wi,
                rust_project,
            )
        })
        .collect();
    entries.sort_by(|(a_name, a_wi, _), (b_name, b_wi, _)| {
        a_name.cmp(b_name).then_with(|| a_wi.cmp(b_wi))
    });

    for (_, wi, rust_project) in entries {
        rows.push(VisibleRow::WorktreeEntry {
            node_index:     ni,
            worktree_index: wi,
        });
        match rust_project {
            RustProject::Workspace(ws)
                if (ws.has_members() || !ws.vendored().is_empty())
                    && expanded.is_open(&ExpandKey::Worktree(ni, wi), 0) =>
            {
                emit_worktree_children(rows, ni, wi, ws.groups(), ws.vendored(), expanded);
            },
            RustProject::Package(pkg)
                if !pkg.vendored().is_empty()
                    && expanded.is_open(&ExpandKey::Worktree(ni, wi), 0) =>
            {
                emit_worktree_children(rows, ni, wi, &[], pkg.vendored(), expanded);
            },
            RustProject::Workspace(_) | RustProject::Package(_) => {},
        }
    }
}

fn emit_worktree_children(
    rows: &mut Vec<VisibleRow>,
    ni: usize,
    wi: usize,
    groups: &[MemberGroup],
    vendored: &[VendoredPackage],
    expanded: &ExpansionModel<ExpandKey>,
) {
    for (gi, group) in groups.iter().enumerate() {
        match group {
            MemberGroup::Inline { members } => {
                for (mi, member) in undismissed_children(members) {
                    rows.push(VisibleRow::WorktreeMember {
                        node_index:     ni,
                        worktree_index: wi,
                        group_index:    gi,
                        member_index:   mi,
                    });
                    if expanded.is_open(&ExpandKey::WorktreeMember(ni, wi, gi, mi), 0) {
                        emit_worktree_member_vendored_rows(rows, ni, wi, gi, mi, member.vendored());
                    }
                }
            },
            MemberGroup::Named { members, .. } => {
                rows.push(VisibleRow::WorktreeGroupHeader {
                    node_index:     ni,
                    worktree_index: wi,
                    group_index:    gi,
                });
                if expanded.is_open(&ExpandKey::WorktreeGroup(ni, wi, gi), 0) {
                    for (mi, member) in undismissed_children(members) {
                        rows.push(VisibleRow::WorktreeMember {
                            node_index:     ni,
                            worktree_index: wi,
                            group_index:    gi,
                            member_index:   mi,
                        });
                        if expanded.is_open(&ExpandKey::WorktreeMember(ni, wi, gi, mi), 0) {
                            emit_worktree_member_vendored_rows(
                                rows,
                                ni,
                                wi,
                                gi,
                                mi,
                                member.vendored(),
                            );
                        }
                    }
                }
            },
        }
    }

    for (vi, _) in undismissed_children(vendored) {
        rows.push(VisibleRow::WorktreeVendored {
            node_index:     ni,
            worktree_index: wi,
            vendored_index: vi,
        });
    }
}

fn emit_worktree_member_vendored_rows(
    rows: &mut Vec<VisibleRow>,
    ni: usize,
    wi: usize,
    gi: usize,
    mi: usize,
    vendored: &[VendoredPackage],
) {
    for (vi, _) in undismissed_children(vendored) {
        rows.push(VisibleRow::WorktreeMemberVendored {
            node_index:     ni,
            worktree_index: wi,
            group_index:    gi,
            member_index:   mi,
            vendored_index: vi,
        });
    }
}

/// Return the most severe git path state from an iterator.
/// Severity: `Modified` > `Untracked` > `Clean` > `Ignored`.
pub(super) fn worst_git_status(
    states: impl Iterator<Item = Option<GitStatus>>,
) -> Option<GitStatus> {
    const fn severity(state: GitStatus) -> u8 {
        match state {
            GitStatus::Unreadable => 5,
            GitStatus::Modified => 4,
            GitStatus::Untracked => 3,
            GitStatus::Clean => 2,
            GitStatus::Ignored => 1,
        }
    }
    states
        .flatten()
        .max_by_key(|git_status| severity(*git_status))
}

/// Snapshot of a top-level expansion captured before a tree rebuild
/// reorders node indices. Used to re-apply the same logical expansions
/// to the new layout.
#[derive(Clone)]
pub(in crate::tui) enum LegacyRootExpansionKind {
    HadChildren,
    Leaf,
}

impl LegacyRootExpansionKind {
    pub(super) const fn had_children(&self) -> bool { matches!(self, Self::HadChildren) }
}

impl From<bool> for LegacyRootExpansionKind {
    fn from(had_children: bool) -> Self {
        if had_children {
            Self::HadChildren
        } else {
            Self::Leaf
        }
    }
}

#[derive(Clone)]
pub(in crate::tui) struct LegacyRootExpansion {
    pub(super) root_path:      AbsolutePath,
    pub(super) old_node_index: usize,
    pub(super) expansion_kind: LegacyRootExpansionKind,
    pub(super) named_groups:   Vec<usize>,
}

impl VisibleRow {
    /// Anchor row to fall back to when collapsing this row — the parent
    /// row that should receive the cursor after the collapse.
    pub(super) const fn collapse_anchor(self) -> Self {
        match self {
            Self::GroupHeader { node_index, .. }
            | Self::Member { node_index, .. }
            | Self::Vendored { node_index, .. }
            | Self::Submodule { node_index, .. } => Self::Root { node_index },
            Self::MemberVendored {
                node_index,
                group_index,
                member_index,
                ..
            } => Self::Member {
                node_index,
                group_index,
                member_index,
            },
            Self::Root { .. } | Self::WorktreeEntry { .. } => self,
            Self::WorktreeGroupHeader {
                node_index,
                worktree_index,
                ..
            }
            | Self::WorktreeMember {
                node_index,
                worktree_index,
                ..
            }
            | Self::WorktreeVendored {
                node_index,
                worktree_index,
                ..
            } => Self::WorktreeEntry {
                node_index,
                worktree_index,
            },
            Self::WorktreeMemberVendored {
                node_index,
                worktree_index,
                group_index,
                member_index,
                ..
            } => Self::WorktreeMember {
                node_index,
                worktree_index,
                group_index,
                member_index,
            },
        }
    }
}
