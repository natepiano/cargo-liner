use std::collections::HashMap;
use std::path::Path;

use ratatui::style::Style;
use ratatui::widgets::ListItem;
use tui_pane::CellText;
use tui_pane::Viewport;

use super::ProjectListPane;
use super::disk;
use crate::project;
use crate::project::GitStatus;
use crate::project::LiveWorktreeSelection;
use crate::project::Package;
use crate::project::ProjectFields;
use crate::project::ProjectLanguageScan;
use crate::project::RootItem;
use crate::project::RustProject;
use crate::project::VendoredPackage;
#[cfg(test)]
use crate::project::WorktreeGroup;
use crate::project::WorktreeHealth;
use crate::project::WorktreeHealth::Normal;
use crate::tui::app;
use crate::tui::app::DiscoveryRowKind;
use crate::tui::app::ProjectMetadataState;
use crate::tui::columns;
use crate::tui::columns::LintCell;
use crate::tui::columns::ProjectDiskAnnotation;
use crate::tui::columns::ProjectListWidths;
use crate::tui::columns::ProjectRow;
use crate::tui::columns::RowCells;
use crate::tui::columns::RowLifecycle;
use crate::tui::columns::StyledSegment;
use crate::tui::panes::constants;
use crate::tui::panes::constants::DiskCell;
use crate::tui::panes::constants::PREFIX_ROOT_COLLAPSED;
use crate::tui::panes::constants::PREFIX_ROOT_EXPANDED;
use crate::tui::panes::constants::PREFIX_ROOT_LEAF;
use crate::tui::panes::constants::PROJECT_LIST_LEFT_PADDING;
use crate::tui::panes::constants::TREE_PREFIX_BLANK;
use crate::tui::panes::constants::TREE_PREFIX_CONTINUATION;
use crate::tui::panes::constants::TreeRowDepth;
use crate::tui::panes::constants::TreeRowExpansion;
use crate::tui::panes::support;
use crate::tui::panes::widths;
use crate::tui::project_list::ExpandKey;
use crate::tui::project_list::ProjectListRowDisplayPathResolution;
use crate::tui::project_list::ProjectPathLookup::Found;
use crate::tui::project_list::ProjectPathLookup::StaleRoute;
use crate::tui::project_list::ProjectPathLookup::UnknownPath;
use crate::tui::project_list::VisibleRow;
use crate::tui::project_list_state::ProjectList;
use crate::tui::render_context::PaneRenderCtx;
use crate::tui::state;
use crate::tui::state::Lint;
use crate::tui::theme_roles;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TreeSegment {
    Root(usize),
    Group(usize, usize),
    Member(usize, usize, usize),
    MemberVendored(usize, usize, usize, usize),
    Vendored(usize, usize),
    Worktree(usize, usize),
    WorktreeGroup(usize, usize, usize),
    WorktreeMember(usize, usize, usize, usize),
    WorktreeMemberVendored(usize, usize, usize, usize, usize),
    WorktreeVendored(usize, usize, usize),
    Submodule(usize, usize),
}

type TreeLineage = Vec<TreeSegment>;

fn tree_lineage(project_list: &ProjectList, row: VisibleRow) -> TreeLineage {
    match row {
        VisibleRow::Root { node_index } => root_lineage(node_index),
        VisibleRow::GroupHeader {
            node_index,
            group_index,
        } => group_lineage(node_index, group_index),
        VisibleRow::Member {
            node_index,
            group_index,
            member_index,
        } => member_lineage(project_list, node_index, group_index, member_index),
        VisibleRow::MemberVendored {
            node_index,
            group_index,
            member_index,
            vendored_index,
        } => member_vendored_lineage(
            project_list,
            MemberVendoredRow {
                node:     node_index,
                group:    group_index,
                member:   member_index,
                vendored: vendored_index,
            },
        ),
        VisibleRow::Vendored {
            node_index,
            vendored_index,
        } => vendored_lineage(node_index, vendored_index),
        VisibleRow::WorktreeEntry {
            node_index,
            worktree_index,
        } => worktree_lineage(node_index, worktree_index),
        VisibleRow::WorktreeGroupHeader {
            node_index,
            worktree_index,
            group_index,
        } => worktree_group_lineage(node_index, worktree_index, group_index),
        VisibleRow::WorktreeMember {
            node_index,
            worktree_index,
            group_index,
            member_index,
        } => worktree_member_lineage(
            project_list,
            node_index,
            worktree_index,
            group_index,
            member_index,
        ),
        VisibleRow::WorktreeMemberVendored {
            node_index,
            worktree_index,
            group_index,
            member_index,
            vendored_index,
        } => worktree_member_vendored_lineage(
            project_list,
            WorktreeMemberVendoredRow {
                node:     node_index,
                worktree: worktree_index,
                group:    group_index,
                member:   member_index,
                vendored: vendored_index,
            },
        ),
        VisibleRow::WorktreeVendored {
            node_index,
            worktree_index,
            vendored_index,
        } => worktree_vendored_lineage(node_index, worktree_index, vendored_index),
        VisibleRow::Submodule {
            node_index,
            submodule_index,
        } => submodule_lineage(node_index, submodule_index),
    }
}

fn root_lineage(node_index: usize) -> TreeLineage { vec![TreeSegment::Root(node_index)] }

fn group_lineage(node_index: usize, group_index: usize) -> TreeLineage {
    vec![
        TreeSegment::Root(node_index),
        TreeSegment::Group(node_index, group_index),
    ]
}

fn vendored_lineage(node_index: usize, vendored_index: usize) -> TreeLineage {
    vec![
        TreeSegment::Root(node_index),
        TreeSegment::Vendored(node_index, vendored_index),
    ]
}

fn worktree_lineage(node_index: usize, worktree_index: usize) -> TreeLineage {
    vec![
        TreeSegment::Root(node_index),
        TreeSegment::Worktree(node_index, worktree_index),
    ]
}

fn worktree_group_lineage(
    node_index: usize,
    worktree_index: usize,
    group_index: usize,
) -> TreeLineage {
    vec![
        TreeSegment::Root(node_index),
        TreeSegment::Worktree(node_index, worktree_index),
        TreeSegment::WorktreeGroup(node_index, worktree_index, group_index),
    ]
}

fn worktree_vendored_lineage(
    node_index: usize,
    worktree_index: usize,
    vendored_index: usize,
) -> TreeLineage {
    vec![
        TreeSegment::Root(node_index),
        TreeSegment::Worktree(node_index, worktree_index),
        TreeSegment::WorktreeVendored(node_index, worktree_index, vendored_index),
    ]
}

fn submodule_lineage(node_index: usize, submodule_index: usize) -> TreeLineage {
    vec![
        TreeSegment::Root(node_index),
        TreeSegment::Submodule(node_index, submodule_index),
    ]
}

fn member_vendored_lineage(project_list: &ProjectList, row: MemberVendoredRow) -> TreeLineage {
    let MemberVendoredRow {
        node,
        group,
        member,
        vendored,
    } = row;
    let mut lineage = member_lineage(project_list, node, group, member);
    lineage.push(TreeSegment::MemberVendored(node, group, member, vendored));
    lineage
}

fn worktree_member_vendored_lineage(
    project_list: &ProjectList,
    row: WorktreeMemberVendoredRow,
) -> TreeLineage {
    let WorktreeMemberVendoredRow {
        node,
        worktree,
        group,
        member,
        vendored,
    } = row;
    let mut lineage = worktree_member_lineage(project_list, node, worktree, group, member);
    lineage.push(TreeSegment::WorktreeMemberVendored(
        node, worktree, group, member, vendored,
    ));
    lineage
}

fn member_lineage(
    project_list: &ProjectList,
    node_index: usize,
    group_index: usize,
    member_index: usize,
) -> TreeLineage {
    let mut lineage = vec![TreeSegment::Root(node_index)];
    if !root_group_is_inline(project_list, node_index, group_index) {
        lineage.push(TreeSegment::Group(node_index, group_index));
    }
    lineage.push(TreeSegment::Member(node_index, group_index, member_index));
    lineage
}

fn worktree_member_lineage(
    project_list: &ProjectList,
    node_index: usize,
    worktree_index: usize,
    group_index: usize,
    member_index: usize,
) -> TreeLineage {
    let mut lineage = vec![
        TreeSegment::Root(node_index),
        TreeSegment::Worktree(node_index, worktree_index),
    ];
    if !worktree_group_is_inline(project_list, node_index, worktree_index, group_index) {
        lineage.push(TreeSegment::WorktreeGroup(
            node_index,
            worktree_index,
            group_index,
        ));
    }
    lineage.push(TreeSegment::WorktreeMember(
        node_index,
        worktree_index,
        group_index,
        member_index,
    ));
    lineage
}

fn root_group_is_inline(project_list: &ProjectList, node_index: usize, group_index: usize) -> bool {
    let Some(item) = project_list.get(node_index) else {
        return true;
    };
    match &item.root_item {
        RootItem::Rust(RustProject::Workspace(ws)) => ws
            .groups()
            .get(group_index)
            .is_none_or(|group| !group.is_named()),
        RootItem::Worktrees(worktree_group) if !worktree_group.renders_as_group() => {
            match worktree_group.live_selection() {
                LiveWorktreeSelection::Workspace(workspace) => workspace
                    .groups()
                    .get(group_index)
                    .is_none_or(|group| !group.is_named()),
                _ => true,
            }
        },
        _ => true,
    }
}

fn worktree_group_is_inline(
    project_list: &ProjectList,
    node_index: usize,
    worktree_index: usize,
    group_index: usize,
) -> bool {
    let Some(item) = project_list.get(node_index) else {
        return true;
    };
    match &item.root_item {
        RootItem::Worktrees(group) => match group.entry(worktree_index).into_option() {
            Some(RustProject::Workspace(ws)) => ws
                .groups()
                .get(group_index)
                .is_none_or(|group| !group.is_named()),
            _ => true,
        },
        _ => true,
    }
}

struct TreeRow {
    row:     VisibleRow,
    lineage: TreeLineage,
}

impl TreeRow {
    fn new(project_list: &ProjectList, row: VisibleRow) -> Self {
        Self {
            row,
            lineage: tree_lineage(project_list, row),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Counts the lineage reads that decide tree prefix continuations.
    static LINEAGE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The tree prefix of each row, in row order. One reverse pass records the
/// segments that later rows hold under each lineage prefix, so the work
/// grows with rows times depth.
fn tree_prefixes(project_list: &ProjectList, rows: &[TreeRow]) -> Vec<String> {
    let mut later_segments: HashMap<&[TreeSegment], LaterSegments> = HashMap::new();
    let mut prefixes = Vec::with_capacity(rows.len());
    for row in rows.iter().rev() {
        let lineage = row.lineage.as_slice();
        let later_siblings: Vec<bool> = (0..lineage.len())
            .map(|segment_index| {
                #[cfg(test)]
                LINEAGE_READS.with(|reads| reads.set(reads.get() + 1));
                later_segments
                    .get(&lineage[..segment_index])
                    .is_some_and(|later| later.holds_other_than(lineage[segment_index]))
            })
            .collect();
        prefixes.push(tree_prefix(project_list, row, &later_siblings));
        for (segment_index, segment) in lineage.iter().enumerate() {
            later_segments
                .entry(&lineage[..segment_index])
                .and_modify(|later| later.record(*segment))
                .or_insert(LaterSegments::One(*segment));
        }
    }
    prefixes.reverse();
    prefixes
}

/// The segments later rows hold at one lineage position. Two distinct
/// segments are enough to answer whether a later row differs from any one.
enum LaterSegments {
    One(TreeSegment),
    Several,
}

impl LaterSegments {
    fn record(&mut self, segment: TreeSegment) {
        if matches!(self, Self::One(seen) if *seen != segment) {
            *self = Self::Several;
        }
    }

    fn holds_other_than(&self, segment: TreeSegment) -> bool {
        match self {
            Self::One(seen) => *seen != segment,
            Self::Several => true,
        }
    }
}

/// `later_siblings[index]` tells whether a later row shares this row's
/// lineage before `index` and holds another segment at `index`.
fn tree_prefix(project_list: &ProjectList, tree_row: &TreeRow, later_siblings: &[bool]) -> String {
    let TreeRow { row, lineage } = tree_row;
    if lineage.len() <= 1 {
        return root_prefix(project_list, *row).to_string();
    }

    let mut prefix = String::new();
    let depth = TreeRowDepth::from_lineage_length(lineage.len());
    for segment_index in depth.ancestor_indices() {
        if later_siblings[segment_index] {
            prefix.push_str(TREE_PREFIX_CONTINUATION);
        } else {
            prefix.push_str(TREE_PREFIX_BLANK);
        }
    }

    let row_segment_index = lineage.len() - 1;
    let expansion = match project_list.expand_key_for_row(*row) {
        Some(key) if project_list.expanded.is_open(&key, 0) => TreeRowExpansion::Expanded,
        Some(_) => TreeRowExpansion::Collapsed,
        None => TreeRowExpansion::Leaf,
    };
    prefix.push_str(expansion.prefix(later_siblings[row_segment_index]));
    prefix
}

fn root_prefix(project_list: &ProjectList, row: VisibleRow) -> &'static str {
    let VisibleRow::Root { node_index } = row else {
        return "";
    };
    let Some(item) = project_list.get(node_index) else {
        return PREFIX_ROOT_LEAF;
    };
    if !item.has_children() {
        return PREFIX_ROOT_LEAF;
    }
    if project_list
        .expanded
        .is_open(&ExpandKey::Node(node_index), 0)
    {
        PREFIX_ROOT_EXPANDED
    } else {
        PREFIX_ROOT_COLLAPSED
    }
}

fn project_name_segments(
    ctx: &PaneRenderCtx<'_>,
    path: &Path,
    name: &str,
    git_status: Option<GitStatus>,
    row_kind: DiscoveryRowKind,
) -> Option<Vec<StyledSegment>> {
    let segments = app::discovery_name_segments_for_path_with_refs(
        ctx.scan,
        ctx.config,
        ctx.project_list,
        path,
        name,
        git_status,
        row_kind,
    );
    let state = row_metadata_state(ctx, path, row_kind);
    if state.name_marker().is_empty() {
        return segments;
    }
    let mut segments = segments.unwrap_or_else(|| {
        vec![StyledSegment {
            text:  name.to_string(),
            style: Style::default(),
        }]
    });
    for segment in &mut segments {
        segment.style = segment.style.fg(tui_pane::error_color());
    }
    segments.push(StyledSegment {
        text:  state.name_marker().to_string(),
        style: Style::default().fg(tui_pane::error_color()),
    });
    Some(segments)
}

fn row_metadata_state<'a>(
    ctx: &'a PaneRenderCtx<'_>,
    path: &Path,
    row_kind: DiscoveryRowKind,
) -> &'a ProjectMetadataState {
    // An expanded group also renders its primary checkout: mark it once.
    if row_kind == DiscoveryRowKind::Root
        && ctx.project_list.visible_rows().iter().any(|row| {
            matches!(row, VisibleRow::WorktreeEntry { .. })
                && ctx.project_list.abs_path_for_row(*row).as_deref() == Some(path)
        })
    {
        return &ProjectMetadataState::NotLoaded;
    }
    ctx.scan.manifest_metadata.for_project(path)
}

/// Unpadded row content shared by rendering and message change detection.
#[derive(PartialEq)]
pub(in crate::tui) struct ProjectRowPresentation {
    cells:           RowCells,
    name_decoration: NameDecoration,
    disk_size:       ProjectDiskSize,
}

/// Preserve status text when a row has no displayed storage measurement.
#[derive(PartialEq)]
enum ProjectDiskSize {
    Measured(u64),
    StatusText,
}

#[derive(PartialEq)]
enum NameDecoration {
    Plain,
    MetadataError,
}

/// Raw content read by width fitting, without styles or measured widths.
#[derive(PartialEq, Eq)]
pub(in crate::tui) struct ProjectRowWidthInput {
    prefix: String,
    cells:  Vec<String>,
}

impl ProjectRowWidthInput {
    pub(in crate::tui) fn name_width(&self) -> usize {
        let name = self
            .cells
            .get(columns::COL_NAME)
            .map_or(0, |text| columns::display_width(text));
        widths::name_width_with_gutter(columns::display_width(&self.prefix) + name)
    }
}

impl ProjectRowPresentation {
    const fn plain(cells: RowCells) -> Self {
        Self {
            cells,
            name_decoration: NameDecoration::Plain,
            disk_size: ProjectDiskSize::StatusText,
        }
    }

    fn with_disk_bytes(mut self, bytes: Option<u64>) -> Self {
        if self.cells.lifecycle == RowLifecycle::Present {
            self.disk_size = bytes.map_or(ProjectDiskSize::StatusText, ProjectDiskSize::Measured);
        }
        self
    }

    pub(in crate::tui) fn width_input(&self) -> ProjectRowWidthInput {
        let cells = self
            .cells
            .cells
            .iter()
            .map(|cell| {
                let mut text = cell.text.as_text().into_owned();
                if let Some((suffix, _)) = cell.suffix.styled_text(cell.style) {
                    text.push_str(suffix);
                }
                text
            })
            .collect();
        ProjectRowWidthInput {
            prefix: self.cells.prefix.clone(),
            cells,
        }
    }

    fn into_item(mut self, widths: &ProjectListWidths, selection: Style) -> ListItem<'static> {
        if let ProjectDiskSize::Measured(bytes) = self.disk_size {
            self.cells.cells[columns::COL_DISK].text =
                CellText::Plain(widths.format_disk_bytes(bytes));
        }
        let mut line = columns::row_to_line(&self.cells, widths);
        if self.name_decoration == NameDecoration::MetadataError {
            // Preserve deletion strike-through while keeping the error role
            // on the name and marker, including the name column's padding.
            let mut x = 0;
            for (index, span) in line.spans.iter_mut().enumerate() {
                if x >= widths.get(columns::COL_NAME) {
                    break;
                }
                if index > 0 {
                    span.style = span.style.fg(tui_pane::error_color());
                }
                x += columns::display_width(&span.content);
            }
        }
        for span in &mut line.spans {
            span.style = span.style.patch(selection);
        }
        ListItem::new(line).style(selection)
    }
}

fn project_row_item(
    ctx: &PaneRenderCtx<'_>,
    path: &Path,
    cells: RowCells,
    row_kind: DiscoveryRowKind,
) -> ProjectRowPresentation {
    let name_decoration = if row_metadata_state(ctx, path, row_kind)
        .name_marker()
        .is_empty()
    {
        NameDecoration::Plain
    } else {
        NameDecoration::MetadataError
    };
    ProjectRowPresentation {
        cells,
        name_decoration,
        disk_size: ProjectDiskSize::StatusText,
    }
}

fn render_root_item(
    ctx: &PaneRenderCtx<'_>,
    node_index: usize,
    prefix: &str,
    root_labels: &[String],
    sorted: &[u64],
) -> ProjectRowPresentation {
    let item = &ctx.project_list[node_index];
    let name = &root_labels[node_index];
    let disk = disk::formatted_disk_for_item(item);
    let disk_bytes = item.disk_usage_bytes();
    let ds = disk::disk_style(disk_bytes, sorted);
    let ci = ctx
        .project_list
        .ci_status_for_root_item_using_lookup(&item.root_item, ctx.ci_status_lookup);
    let lang = if item.is_rust() {
        item.lang_icon()
    } else {
        (match ctx.project_list.at_path(item.path()) {
            Found(p) => match &p.language_stats {
                ProjectLanguageScan::AwaitingResult => None,
                ProjectLanguageScan::Collected(stats) => Some(stats),
            },
            UnknownPath | StaleRoute => None,
        })
        .and_then(|ls| ls.entries.first())
        .map_or("  ", |e| support::language_icon(&e.language))
    };
    let lint_cell = state::lint_cell_for(
        &Lint::status_for_root(&item.root_item),
        ctx.config,
        ctx.animation_elapsed,
    );
    let origin_sync = ctx.project_list.git_sync(item.path());
    let main_sync = ctx.project_list.git_main(item.path());
    let git_status = ctx.project_list.git_status_for_item(item);
    let lifecycle = ctx.project_list.row_lifecycle(item.path());
    let worktree_health = item.worktree_health();
    let disk_cell = DiskCell::for_row(disk, lifecycle, worktree_health);
    let row = columns::build_row_cells(ProjectRow {
        prefix,
        name,
        name_presentation: project_name_segments(
            ctx,
            item.path(),
            name,
            git_status,
            DiscoveryRowKind::Root,
        )
        .into(),
        git_status: git_status.into(),
        lint: lint_cell,
        disk: disk_cell.text(),
        disk_style: ds,
        disk_annotation: ProjectDiskAnnotation::from_parts(
            disk_cell.suffix(),
            disk_cell.suffix_style(),
        ),
        lang_icon: lang,
        git_origin_sync: &origin_sync,
        git_main: &main_sync,
        ci: ci.into(),
        lifecycle,
        worktree_health,
    });
    project_row_item(ctx, item.path(), row, DiscoveryRowKind::Root).with_disk_bytes(disk_bytes)
}

/// Build a `ListItem` for a child project (workspace member, vendored crate,
/// or worktree).
fn render_child_item<P: project::ProjectFields>(
    ctx: &PaneRenderCtx<'_>,
    project: &P,
    name: &str,
    sorted: &[u64],
    prefix: &str,
    ancestor_lifecycle: RowLifecycle,
) -> ProjectRowPresentation {
    let path = project.path();
    let disk = disk::formatted_disk(ctx.project_list, path);
    let disk_bytes = project.disk_usage_bytes();
    let ds = disk::disk_style(disk_bytes, sorted);
    let lang = project::Package::lang_icon();
    let is_workspace_member = ctx.project_list.is_workspace_member_path(path);
    let is_vendored = ctx.project_list.is_vendored_path(path);
    let lint_cell = if ctx.project_list.is_rust_at_path(path) && !is_workspace_member {
        state::lint_cell_for(
            &Lint::status_for_path(ctx.project_list, path),
            ctx.config,
            ctx.animation_elapsed,
        )
    } else {
        LintCell::hidden()
    };
    let ci = if is_workspace_member || is_vendored {
        None
    } else {
        ctx.project_list
            .ci_status_using_lookup(path, ctx.ci_status_lookup)
    };
    // Members and vendored crates share their owning checkout's `.git`, so a
    // per-row probe of either resolves up to the worktree and reports the
    // worktree's own branch/main delta — not anything about the child. Blank
    // both git columns so that leaked delta never renders on a child row.
    let hide_git_status = is_workspace_member || is_vendored;
    let origin_sync = if hide_git_status
        || matches!(
            ctx.project_list.git_row_status_for(path),
            Some(GitStatus::Untracked | GitStatus::Ignored)
        ) {
        String::new()
    } else {
        ctx.project_list.git_sync(path)
    };
    let main_sync = if hide_git_status
        || matches!(
            ctx.project_list.git_row_status_for(path),
            Some(GitStatus::Untracked | GitStatus::Ignored)
        ) {
        String::new()
    } else {
        ctx.project_list.git_main(path)
    };
    let lifecycle = ctx
        .project_list
        .descendant_row_lifecycle(ancestor_lifecycle, project.path());
    let git_status = ctx.project_list.git_row_status_for(path);
    let disk_cell = DiskCell::for_row(disk, lifecycle, WorktreeHealth::Normal);
    let row = columns::build_row_cells(ProjectRow {
        prefix,
        name,
        name_presentation: project_name_segments(
            ctx,
            path,
            name,
            git_status,
            DiscoveryRowKind::PathOnly,
        )
        .into(),
        git_status: git_status.into(),
        lint: lint_cell,
        disk: disk_cell.text(),
        disk_style: ds,
        disk_annotation: ProjectDiskAnnotation::from_parts(
            disk_cell.suffix(),
            disk_cell.suffix_style(),
        ),
        lang_icon: lang,
        git_origin_sync: &origin_sync,
        git_main: &main_sync,
        ci: ci.into(),
        lifecycle,
        worktree_health: project.worktree_health(),
    });
    project_row_item(ctx, path, row, DiscoveryRowKind::PathOnly).with_disk_bytes(disk_bytes)
}

fn render_worktree_entry(
    ctx: &PaneRenderCtx<'_>,
    ni: usize,
    wi: usize,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let item = &ctx.project_list[ni];
    let display_path = ctx
        .project_list
        .display_path_for_row(VisibleRow::WorktreeEntry {
            node_index:     ni,
            worktree_index: wi,
        });
    let dp = match display_path {
        ProjectListRowDisplayPathResolution::Resolved(display_path) => display_path.to_string(),
        ProjectListRowDisplayPathResolution::Unavailable => String::new(),
    };
    let abs_path = ctx
        .project_list
        .abs_path_for_row(VisibleRow::WorktreeEntry {
            node_index:     ni,
            worktree_index: wi,
        });

    let worktree_name = match &item.root_item {
        RootItem::Worktrees(group) => widths::worktree_entry_label(
            group.entry(wi).into_option().unwrap_or(&group.primary),
            group.visible_entry_count(),
            wi == 0,
        ),
        _ => dp,
    };
    let worktree_path = abs_path.as_deref().unwrap_or_else(|| Path::new(""));
    let disk = disk::formatted_disk(ctx.project_list, worktree_path);
    let disk_bytes = worktree_entry_disk_bytes(item, wi);
    let ds = disk::disk_style(disk_bytes, sorted);
    let lang = item.lang_icon();
    let lint_cell = state::lint_cell_for(
        &Lint::status_for_worktree(&item.root_item, wi),
        ctx.config,
        ctx.animation_elapsed,
    );
    let ci = ctx
        .project_list
        .ci_status_using_lookup(worktree_path, ctx.ci_status_lookup);
    let origin_sync = ctx.project_list.git_sync(worktree_path);
    let main_sync = ctx.project_list.git_main(worktree_path);
    let lifecycle = ctx.project_list.row_lifecycle(worktree_path);
    let git_status = ctx.project_list.git_row_status_for(worktree_path);
    let worktree_health = worktree_health_for_entry(item, wi);
    let disk_cell = DiskCell::for_row(disk, lifecycle, worktree_health);
    let row = columns::build_row_cells(ProjectRow {
        prefix,
        name: &worktree_name,
        name_presentation: project_name_segments(
            ctx,
            worktree_path,
            &worktree_name,
            git_status,
            DiscoveryRowKind::WorktreeEntry,
        )
        .into(),
        git_status: git_status.into(),
        lint: lint_cell,
        disk: disk_cell.text(),
        disk_style: ds,
        disk_annotation: ProjectDiskAnnotation::from_parts(
            disk_cell.suffix(),
            disk_cell.suffix_style(),
        ),
        lang_icon: lang,
        git_origin_sync: &origin_sync,
        git_main: &main_sync,
        ci: ci.into(),
        lifecycle,
        worktree_health,
    });
    project_row_item(ctx, worktree_path, row, DiscoveryRowKind::WorktreeEntry)
        .with_disk_bytes(disk_bytes)
}

fn worktree_entry_disk_bytes(item: &RootItem, wi: usize) -> Option<u64> {
    let RootItem::Worktrees(group) = item else {
        return item.disk_usage_bytes();
    };
    group
        .entry(wi)
        .into_option()
        .and_then(ProjectFields::disk_usage_bytes)
}

fn worktree_health_for_entry(item: &RootItem, wi: usize) -> WorktreeHealth {
    let RootItem::Worktrees(group) = item else {
        return Normal;
    };
    group
        .entry(wi)
        .into_option()
        .map_or(Normal, ProjectFields::worktree_health)
}

fn render_wt_group_header(
    ctx: &PaneRenderCtx<'_>,
    ni: usize,
    wi: usize,
    gi: usize,
    prefix: &str,
) -> ProjectRowPresentation {
    let item = &ctx.project_list[ni];
    let (group_name, member_count) = match &item.root_item {
        RootItem::Worktrees(group) => match group.entry(wi).into_option().unwrap_or(&group.primary)
        {
            RustProject::Workspace(ws) => {
                let g = &ws.groups()[gi];
                (g.group_name().to_string(), g.members().len())
            },
            RustProject::Package(_) => (String::new(), 0),
        },
        _ => (String::new(), 0),
    };
    let label = format!("{group_name} ({member_count})");
    let row = columns::build_group_header_cells(prefix, &label);
    ProjectRowPresentation::plain(row)
}

fn render_wt_member(
    ctx: &PaneRenderCtx<'_>,
    row: WorktreeMemberRow,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let WorktreeMemberRow {
        node: ni,
        worktree: wi,
        group: gi,
        member: mi,
    } = row;
    let item = &ctx.project_list[ni];

    let (member, member_name, root_name, sibling_prefix) = match &item.root_item {
        RootItem::Worktrees(group) => match group.entry(wi).into_option().unwrap_or(&group.primary)
        {
            RustProject::Workspace(ws) => {
                let g = &ws.groups()[gi];
                let m = &g.members()[mi];
                (
                    Some(m),
                    m.package_label().into_string(),
                    ws.package_label().into_string(),
                    member_sibling_prefix(&m.package_label().into_string(), g.members()),
                )
            },
            RustProject::Package(_) => (None, String::new(), String::new(), 0),
        },
        _ => (None, String::new(), String::new(), 0),
    };
    member.map_or_else(
        || {
            let row = columns::build_group_header_cells(prefix, &member_name);
            ProjectRowPresentation::plain(row)
        },
        |m| {
            let ancestor_lifecycle = match &item.root_item {
                RootItem::Worktrees(group) => ctx.project_list.row_lifecycle(
                    group
                        .entry(wi)
                        .into_option()
                        .unwrap_or(&group.primary)
                        .path(),
                ),
                _ => RowLifecycle::Present,
            };
            with_shared_prefix(
                render_child_item(ctx, m, &member_name, sorted, prefix, ancestor_lifecycle),
                &member_name,
                &root_name,
                sibling_prefix,
            )
        },
    )
}

/// Find the longest sibling prefix at a word separator.
fn member_sibling_prefix(name: &str, siblings: &[Package]) -> usize {
    siblings
        .iter()
        .map(|sibling| sibling.package_label().into_string())
        .filter(|sibling| sibling != name)
        .map(|sibling| columns::shared_name_prefix(name, &sibling))
        .max()
        .unwrap_or(0)
}

/// Let a member name that does not fit drop the prefix it shares with its root.
fn with_shared_prefix(
    mut presentation: ProjectRowPresentation,
    member_name: &str,
    root_name: &str,
    sibling_prefix: usize,
) -> ProjectRowPresentation {
    presentation.cells.name_fit.shared_prefix = columns::shared_name_prefix(member_name, root_name);
    presentation.cells.name_fit.sibling_prefix = sibling_prefix;
    presentation
}

fn render_member_item(
    ctx: &PaneRenderCtx<'_>,
    node_index: usize,
    group_index: usize,
    member_index: usize,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let item = &ctx.project_list[node_index];
    let (member, member_name, root_name, sibling_prefix) = match &item.root_item {
        RootItem::Rust(RustProject::Workspace(ws)) => {
            let group = &ws.groups()[group_index];
            let m = &group.members()[member_index];
            (
                Some(m),
                m.package_label().into_string(),
                ws.package_label().into_string(),
                member_sibling_prefix(&m.package_label().into_string(), group.members()),
            )
        },
        RootItem::Worktrees(worktree_group) if !worktree_group.renders_as_group() => {
            let LiveWorktreeSelection::Workspace(ws) = worktree_group.live_selection() else {
                return ProjectRowPresentation::plain(columns::build_group_header_cells(
                    prefix, "",
                ));
            };
            let group = &ws.groups()[group_index];
            let m = &group.members()[member_index];
            (
                Some(m),
                m.package_label().into_string(),
                ws.package_label().into_string(),
                member_sibling_prefix(&m.package_label().into_string(), group.members()),
            )
        },
        _ => (None, String::new(), String::new(), 0),
    };
    member.map_or_else(
        || {
            let row = columns::build_group_header_cells(prefix, &member_name);
            ProjectRowPresentation::plain(row)
        },
        |m| {
            let ancestor_lifecycle = ctx.project_list.row_lifecycle(item.path());
            with_shared_prefix(
                render_child_item(ctx, m, &member_name, sorted, prefix, ancestor_lifecycle),
                &member_name,
                &root_name,
                sibling_prefix,
            )
        },
    )
}

fn render_member_vendored_item(
    ctx: &PaneRenderCtx<'_>,
    row: MemberVendoredRow,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let MemberVendoredRow {
        node: node_index,
        group: group_index,
        member: member_index,
        vendored: vendored_index,
    } = row;
    let item = &ctx.project_list[node_index];
    let vendored = match &item.root_item {
        RootItem::Rust(RustProject::Workspace(ws)) => {
            let group = &ws.groups()[group_index];
            let member = &group.members()[member_index];
            member.vendored().get(vendored_index)
        },
        RootItem::Worktrees(worktree_group) if !worktree_group.renders_as_group() => {
            let LiveWorktreeSelection::Workspace(ws) = worktree_group.live_selection() else {
                return render_missing_vendored(prefix);
            };
            let group = &ws.groups()[group_index];
            let member = &group.members()[member_index];
            member.vendored().get(vendored_index)
        },
        _ => None,
    };
    render_vendored_child(ctx, item.path(), vendored, prefix, sorted)
}

fn render_vendored_item(
    ctx: &PaneRenderCtx<'_>,
    node_index: usize,
    vendored_index: usize,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let item = &ctx.project_list[node_index];
    let (vendored, vendored_display_name) = match &item.root_item {
        RootItem::Rust(RustProject::Workspace(ws)) => {
            let v = &ws.vendored()[vendored_index];
            (Some(v), v.package_label().into_string())
        },
        RootItem::Rust(RustProject::Package(pkg)) => {
            let v = &pkg.vendored()[vendored_index];
            (Some(v), v.package_label().into_string())
        },
        RootItem::Worktrees(worktree_group) if !worktree_group.renders_as_group() => {
            let vendored = match worktree_group.live_selection() {
                LiveWorktreeSelection::Workspace(workspace) => workspace.vendored(),
                LiveWorktreeSelection::Package(package) => package.vendored(),
                LiveWorktreeSelection::NoneLive | LiveWorktreeSelection::MultipleLive => {
                    worktree_group.primary.rust_info().vendored()
                },
            };
            let v = &vendored[vendored_index];
            (Some(v), v.package_label().into_string())
        },
        _ => (None, String::new()),
    };
    let name = constants::vendored_row_label(&vendored_display_name);
    vendored.map_or_else(
        || {
            let row = columns::build_group_header_cells(prefix, &name);
            ProjectRowPresentation::plain(row)
        },
        |v| {
            let ancestor_lifecycle = ctx.project_list.row_lifecycle(item.path());
            render_child_item(ctx, v, &name, sorted, prefix, ancestor_lifecycle)
        },
    )
}

fn render_missing_vendored(prefix: &str) -> ProjectRowPresentation {
    let row = columns::build_group_header_cells(prefix, "");
    ProjectRowPresentation::plain(row)
}

fn render_vendored_child(
    ctx: &PaneRenderCtx<'_>,
    ancestor_path: &Path,
    vendored: Option<&VendoredPackage>,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let Some(vendored) = vendored else {
        return render_missing_vendored(prefix);
    };
    let name = constants::vendored_row_label(vendored.package_label().as_str());
    let ancestor_lifecycle = ctx.project_list.row_lifecycle(ancestor_path);
    render_child_item(ctx, vendored, &name, sorted, prefix, ancestor_lifecycle)
}

fn render_submodule_item(
    ctx: &PaneRenderCtx<'_>,
    node_index: usize,
    submodule_index: usize,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let item = &ctx.project_list[node_index];
    let Some(submodule) = item.submodules().get(submodule_index) else {
        let row = columns::build_group_header_cells(prefix, "");
        return ProjectRowPresentation::plain(row);
    };
    let name = format!("{} (s)", submodule.name);
    render_path_only_entry(ctx, submodule, item.path(), prefix, &name, sorted)
}

fn render_path_only_entry(
    ctx: &PaneRenderCtx<'_>,
    entry: &impl crate::project::ProjectFields,
    ancestor_path: &Path,
    prefix: &str,
    name: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let path = entry.path().as_path();
    let disk = disk::formatted_disk(ctx.project_list, path);
    let ds = disk::disk_style(entry.info().disk.total(), sorted);
    let git_status = ctx.project_list.git_row_status_for(path);
    let lifecycle = ctx
        .project_list
        .descendant_row_lifecycle(ctx.project_list.row_lifecycle(ancestor_path), path);
    let disk_cell = DiskCell::for_row(disk, lifecycle, entry.info().worktree_health);
    let row = columns::build_row_cells(ProjectRow {
        prefix,
        name,
        name_presentation: project_name_segments(
            ctx,
            path,
            name,
            git_status,
            DiscoveryRowKind::PathOnly,
        )
        .into(),
        git_status: git_status.into(),
        lint: LintCell::hidden(),
        disk: disk_cell.text(),
        disk_style: ds,
        disk_annotation: ProjectDiskAnnotation::from_parts(
            disk_cell.suffix(),
            disk_cell.suffix_style(),
        ),
        lang_icon: "  ",
        git_origin_sync: "",
        git_main: "",
        ci: None.into(),
        lifecycle,
        worktree_health: entry.info().worktree_health,
    });
    project_row_item(ctx, path, row, DiscoveryRowKind::PathOnly)
        .with_disk_bytes(entry.info().disk.total())
}

fn render_wt_vendored_item(
    ctx: &PaneRenderCtx<'_>,
    node_index: usize,
    worktree_index: usize,
    vendored_index: usize,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let item = &ctx.project_list[node_index];
    let vendored_pkg = match &item.root_item {
        RootItem::Worktrees(group) => group
            .entry(worktree_index)
            .into_option()
            .unwrap_or(&group.primary)
            .rust_info()
            .vendored()
            .get(vendored_index),
        _ => None,
    };
    let vendored_display_name =
        vendored_pkg.map_or_else(String::new, |p| p.package_label().into_string());
    let name = constants::vendored_row_label(&vendored_display_name);
    vendored_pkg.map_or_else(
        || {
            let row = columns::build_group_header_cells(prefix, &name);
            ProjectRowPresentation::plain(row)
        },
        |v| {
            let ancestor_lifecycle = match &item.root_item {
                RootItem::Worktrees(group) => ctx.project_list.row_lifecycle(
                    group
                        .entry(worktree_index)
                        .into_option()
                        .unwrap_or(&group.primary)
                        .path(),
                ),
                _ => RowLifecycle::Present,
            };
            render_child_item(ctx, v, &name, sorted, prefix, ancestor_lifecycle)
        },
    )
}

fn render_wt_member_vendored_item(
    ctx: &PaneRenderCtx<'_>,
    row: WorktreeMemberVendoredRow,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    let WorktreeMemberVendoredRow {
        node,
        worktree,
        group: group_index,
        member: member_index,
        vendored,
    } = row;
    let item = &ctx.project_list[node];
    let (vendored, ancestor_path) = match &item.root_item {
        RootItem::Worktrees(worktree_group) => {
            let entry = worktree_group
                .entry(worktree)
                .into_option()
                .unwrap_or(&worktree_group.primary);
            let RustProject::Workspace(ws) = entry else {
                return render_missing_vendored(prefix);
            };
            let member_group = &ws.groups()[group_index];
            let member = &member_group.members()[member_index];
            (member.vendored().get(vendored), entry.path())
        },
        _ => (None, item.path()),
    };
    render_vendored_child(ctx, ancestor_path, vendored, prefix, sorted)
}

#[derive(Clone, Copy)]
struct MemberVendoredRow {
    node:     usize,
    group:    usize,
    member:   usize,
    vendored: usize,
}

#[derive(Clone, Copy)]
struct WorktreeMemberRow {
    node:     usize,
    worktree: usize,
    group:    usize,
    member:   usize,
}

#[derive(Clone, Copy)]
struct WorktreeMemberVendoredRow {
    node:     usize,
    worktree: usize,
    group:    usize,
    member:   usize,
    vendored: usize,
}

#[derive(Clone, Copy)]
enum ProjectTreeRow {
    Root {
        node_index: usize,
    },
    GroupHeader {
        node_index:  usize,
        group_index: usize,
    },
    Member {
        node_index:   usize,
        group_index:  usize,
        member_index: usize,
    },
    MemberVendored {
        node_index:     usize,
        group_index:    usize,
        member_index:   usize,
        vendored_index: usize,
    },
    Vendored {
        node_index:     usize,
        vendored_index: usize,
    },
    Submodule {
        node_index:      usize,
        submodule_index: usize,
    },
}

#[derive(Clone, Copy)]
enum WorktreeTreeRow {
    Entry {
        node_index:     usize,
        worktree_index: usize,
    },
    GroupHeader {
        node_index:     usize,
        worktree_index: usize,
        group_index:    usize,
    },
    Member {
        node_index:     usize,
        worktree_index: usize,
        group_index:    usize,
        member_index:   usize,
    },
    MemberVendored {
        node_index:     usize,
        worktree_index: usize,
        group_index:    usize,
        member_index:   usize,
        vendored_index: usize,
    },
    Vendored {
        node_index:     usize,
        worktree_index: usize,
        vendored_index: usize,
    },
}

#[derive(Clone, Copy)]
enum TreeRenderRow {
    Project(ProjectTreeRow),
    Worktree(WorktreeTreeRow),
}

impl From<VisibleRow> for TreeRenderRow {
    fn from(row: VisibleRow) -> Self {
        match row {
            VisibleRow::Root { node_index } => Self::Project(ProjectTreeRow::Root { node_index }),
            VisibleRow::GroupHeader {
                node_index,
                group_index,
            } => Self::Project(ProjectTreeRow::GroupHeader {
                node_index,
                group_index,
            }),
            VisibleRow::Member {
                node_index,
                group_index,
                member_index,
            } => Self::Project(ProjectTreeRow::Member {
                node_index,
                group_index,
                member_index,
            }),
            VisibleRow::MemberVendored {
                node_index,
                group_index,
                member_index,
                vendored_index,
            } => Self::Project(ProjectTreeRow::MemberVendored {
                node_index,
                group_index,
                member_index,
                vendored_index,
            }),
            VisibleRow::Vendored {
                node_index,
                vendored_index,
            } => Self::Project(ProjectTreeRow::Vendored {
                node_index,
                vendored_index,
            }),
            VisibleRow::Submodule {
                node_index,
                submodule_index,
            } => Self::Project(ProjectTreeRow::Submodule {
                node_index,
                submodule_index,
            }),
            VisibleRow::WorktreeEntry {
                node_index,
                worktree_index,
            } => Self::Worktree(WorktreeTreeRow::Entry {
                node_index,
                worktree_index,
            }),
            VisibleRow::WorktreeGroupHeader {
                node_index,
                worktree_index,
                group_index,
            } => Self::Worktree(WorktreeTreeRow::GroupHeader {
                node_index,
                worktree_index,
                group_index,
            }),
            VisibleRow::WorktreeMember {
                node_index,
                worktree_index,
                group_index,
                member_index,
            } => Self::Worktree(WorktreeTreeRow::Member {
                node_index,
                worktree_index,
                group_index,
                member_index,
            }),
            VisibleRow::WorktreeMemberVendored {
                node_index,
                worktree_index,
                group_index,
                member_index,
                vendored_index,
            } => Self::Worktree(WorktreeTreeRow::MemberVendored {
                node_index,
                worktree_index,
                group_index,
                member_index,
                vendored_index,
            }),
            VisibleRow::WorktreeVendored {
                node_index,
                worktree_index,
                vendored_index,
            } => Self::Worktree(WorktreeTreeRow::Vendored {
                node_index,
                worktree_index,
                vendored_index,
            }),
        }
    }
}

pub(super) fn render_tree_items(
    ctx: &PaneRenderCtx<'_>,
    pane: &ProjectListPane,
    viewport: &Viewport,
    widths: &ProjectListWidths,
) -> Vec<ListItem<'static>> {
    let mode = ctx.color_mode;
    let cursor = ctx.project_list.cursor();
    project_row_presentations(ctx)
        .into_iter()
        .enumerate()
        .map(|(row_index, row)| {
            let selection = theme_roles::selection_style(
                tui_pane::selection_state_for(
                    viewport,
                    cursor,
                    row_index,
                    pane.focus.pane_focus_state,
                ),
                mode,
            );
            row.into_item(widths, selection)
        })
        .collect()
}

fn project_row_presentations(ctx: &PaneRenderCtx<'_>) -> Vec<ProjectRowPresentation> {
    project_row_presentations_for(ctx, ctx.project_list.visible_rows())
}

pub(in crate::tui) fn project_width_presentations(
    ctx: &PaneRenderCtx<'_>,
    width_input_rows: &[VisibleRow],
) -> Vec<ProjectRowPresentation> {
    project_row_presentations_for(ctx, width_input_rows)
}

fn project_row_presentations_for(
    ctx: &PaneRenderCtx<'_>,
    visible_rows: &[VisibleRow],
) -> Vec<ProjectRowPresentation> {
    #[cfg(test)]
    crate::tui::app::ROW_PRESENTATION_BUILDS.with(|builds| builds.set(builds.get() + 1));
    let sorted = &ctx.project_list.cached_root_sorted;
    let root_labels = ctx
        .project_list
        .resolved_root_labels(bool::from(ctx.config.include_non_rust()));
    let rows: Vec<_> = visible_rows
        .iter()
        .copied()
        .map(|row| TreeRow::new(ctx.project_list, row))
        .collect();
    rows.iter()
        .zip(tree_prefixes(ctx.project_list, &rows))
        .map(|(row, tree_prefix)| {
            let prefix = format!(
                "{:padding$}{tree_prefix}",
                "",
                padding = PROJECT_LIST_LEFT_PADDING,
            );
            render_tree_item(ctx, row.row, &prefix, &root_labels, sorted)
        })
        .collect()
}

fn render_tree_item(
    ctx: &PaneRenderCtx<'_>,
    row: VisibleRow,
    prefix: &str,
    root_labels: &[String],
    sorted: &[u64],
) -> ProjectRowPresentation {
    match TreeRenderRow::from(row) {
        TreeRenderRow::Project(row) => {
            render_project_tree_item(ctx, row, prefix, root_labels, sorted)
        },
        TreeRenderRow::Worktree(row) => render_worktree_tree_item(ctx, row, prefix, sorted),
    }
}

fn render_project_tree_item(
    ctx: &PaneRenderCtx<'_>,
    row: ProjectTreeRow,
    prefix: &str,
    root_labels: &[String],
    sorted: &[u64],
) -> ProjectRowPresentation {
    match row {
        ProjectTreeRow::Root { node_index } => {
            render_root_item(ctx, node_index, prefix, root_labels, sorted)
        },
        ProjectTreeRow::GroupHeader {
            node_index,
            group_index,
        } => render_group_header(ctx, node_index, group_index, prefix),
        ProjectTreeRow::Member {
            node_index,
            group_index,
            member_index,
        } => render_member_item(ctx, node_index, group_index, member_index, prefix, sorted),
        ProjectTreeRow::MemberVendored {
            node_index,
            group_index,
            member_index,
            vendored_index,
        } => render_member_vendored_item(
            ctx,
            MemberVendoredRow {
                node:     node_index,
                group:    group_index,
                member:   member_index,
                vendored: vendored_index,
            },
            prefix,
            sorted,
        ),
        ProjectTreeRow::Vendored {
            node_index,
            vendored_index,
        } => render_vendored_item(ctx, node_index, vendored_index, prefix, sorted),
        ProjectTreeRow::Submodule {
            node_index,
            submodule_index,
        } => render_submodule_item(ctx, node_index, submodule_index, prefix, sorted),
    }
}

fn render_worktree_tree_item(
    ctx: &PaneRenderCtx<'_>,
    row: WorktreeTreeRow,
    prefix: &str,
    sorted: &[u64],
) -> ProjectRowPresentation {
    match row {
        WorktreeTreeRow::Entry {
            node_index,
            worktree_index,
        } => render_worktree_entry(ctx, node_index, worktree_index, prefix, sorted),
        WorktreeTreeRow::GroupHeader {
            node_index,
            worktree_index,
            group_index,
        } => render_wt_group_header(ctx, node_index, worktree_index, group_index, prefix),
        WorktreeTreeRow::Member {
            node_index,
            worktree_index,
            group_index,
            member_index,
        } => render_wt_member(
            ctx,
            WorktreeMemberRow {
                node:     node_index,
                worktree: worktree_index,
                group:    group_index,
                member:   member_index,
            },
            prefix,
            sorted,
        ),
        WorktreeTreeRow::MemberVendored {
            node_index,
            worktree_index,
            group_index,
            member_index,
            vendored_index,
        } => render_wt_member_vendored_item(
            ctx,
            WorktreeMemberVendoredRow {
                node:     node_index,
                worktree: worktree_index,
                group:    group_index,
                member:   member_index,
                vendored: vendored_index,
            },
            prefix,
            sorted,
        ),
        WorktreeTreeRow::Vendored {
            node_index,
            worktree_index,
            vendored_index,
        } => render_wt_vendored_item(
            ctx,
            node_index,
            worktree_index,
            vendored_index,
            prefix,
            sorted,
        ),
    }
}

fn render_group_header(
    ctx: &PaneRenderCtx<'_>,
    node_index: usize,
    group_index: usize,
    prefix: &str,
) -> ProjectRowPresentation {
    let item = &ctx.project_list[node_index];
    let (group_name, member_count) = match &item.root_item {
        RootItem::Rust(RustProject::Workspace(ws)) => {
            let group = &ws.groups()[group_index];
            (group.group_name().to_string(), group.members().len())
        },
        RootItem::Worktrees(worktree_group) if !worktree_group.renders_as_group() => {
            let LiveWorktreeSelection::Workspace(ws) = worktree_group.live_selection() else {
                return ProjectRowPresentation::plain(columns::build_group_header_cells(
                    prefix, "",
                ));
            };
            let group = &ws.groups()[group_index];
            (group.group_name().to_string(), group.members().len())
        },
        _ => (String::new(), 0),
    };
    let label = format!("{group_name} ({member_count})");
    let row = columns::build_group_header_cells(prefix, &label);
    ProjectRowPresentation::plain(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::AbsolutePath;
    use crate::project::DiskMeasurement;
    use crate::project::Package;
    use crate::project::ProjectInfo;
    use crate::project::RustInfo;
    use crate::project::WorktreeStatus;
    use crate::tui::project_list::ExpandKey;
    use crate::tui::project_list_state::ProjectList;

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    fn package(path: &str, bytes: u64, worktree_status: WorktreeStatus) -> Package {
        Package {
            path: AbsolutePath::from(path.to_string()),
            worktree_status,
            rust: RustInfo {
                project_info: ProjectInfo {
                    disk: DiskMeasurement::TotalOnly(bytes),
                    ..ProjectInfo::default()
                },
                ..RustInfo::default()
            },
            ..Package::default()
        }
    }

    #[test]
    fn tree_prefixes_read_each_row_lineage_a_few_times() {
        let groups = (0..100)
            .map(|index| {
                let primary_path = AbsolutePath::from(format!("/repo_{index}"));
                RootItem::Worktrees(WorktreeGroup::new(
                    RustProject::Package(package(
                        &format!("/repo_{index}"),
                        MIB,
                        WorktreeStatus::Primary {
                            root: primary_path.clone(),
                        },
                    )),
                    vec![RustProject::Package(package(
                        &format!("/repo_{index}_linked"),
                        MIB,
                        WorktreeStatus::Linked {
                            primary: primary_path,
                        },
                    ))],
                ))
            })
            .collect();
        let mut list = ProjectList::new(groups);
        for node_index in 0..100 {
            list.expanded.expand(ExpandKey::Node(node_index), 0);
        }
        list.recompute_visibility(true);
        let rows: Vec<_> = list
            .visible_rows()
            .iter()
            .map(|row| TreeRow::new(&list, *row))
            .collect();
        assert_eq!(
            rows.len(),
            300,
            "each group shows its root and two checkouts"
        );
        LINEAGE_READS.with(|reads| reads.set(0));

        let prefixes = tree_prefixes(&list, &rows);

        let reads = LINEAGE_READS.with(std::cell::Cell::get);
        assert!(
            reads <= 8 * rows.len(),
            "{reads} lineage reads for {} rows",
            rows.len()
        );
        for group in prefixes.chunks(3) {
            assert_ne!(group[1], group[2], "only the last checkout ends its branch");
        }
    }

    #[test]
    fn disk_cache_tracks_expanded_worktree_rows() {
        let linked_bytes = 470 * MIB;
        let peer_bytes = 500 * MIB;
        let primary_bytes = 80 * GIB;
        let primary_path = AbsolutePath::from("/repo".to_string());
        let peer = RootItem::Rust(RustProject::Package(package(
            "/peer",
            peer_bytes,
            WorktreeStatus::NotGit,
        )));
        let group = RootItem::Worktrees(WorktreeGroup::new(
            RustProject::Package(package(
                "/repo",
                primary_bytes,
                WorktreeStatus::Primary {
                    root: primary_path.clone(),
                },
            )),
            vec![RustProject::Package(package(
                "/repo_linked",
                linked_bytes,
                WorktreeStatus::Linked {
                    primary: primary_path,
                },
            ))],
        ));
        let mut list = ProjectList::new(vec![peer, group.clone()]);
        list.recompute_visibility(true);
        let collapsed = disk::compute_disk_cache(&list.disk_cache_key());

        assert_eq!(
            collapsed,
            vec![peer_bytes, primary_bytes + linked_bytes],
            "collapsed worktrees contribute only their rendered group total"
        );
        assert_eq!(worktree_entry_disk_bytes(&group, 1), Some(linked_bytes));
        assert_eq!(group.disk_usage_bytes(), Some(primary_bytes + linked_bytes));

        list.expanded.expand(ExpandKey::Node(1), 0);
        list.recompute_visibility(true);
        let expanded = disk::compute_disk_cache(&list.disk_cache_key());

        assert!(
            expanded.contains(&linked_bytes),
            "the linked checkout joins the disk scale when its row is visible"
        );
        assert!(
            !collapsed.contains(&linked_bytes),
            "collapsed child rows cannot claim a top-three highlight"
        );
    }
}
