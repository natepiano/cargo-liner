use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::List;
use ratatui::widgets::ListItem;
use ratatui::widgets::ListState;
use ratatui::widgets::Paragraph;
use tui_pane::FooterPlacement;
use tui_pane::PaneFrameChrome;
use tui_pane::PaneTitleCount;
use tui_pane::PaneTitleGroup;
use tui_pane::label_color;

use super::ProjectListPane;
use super::disk;
use crate::config;
use crate::project;
use crate::project::AbsolutePath;
use crate::scan;
use crate::scan::ProjectStorage;
use crate::scan::StorageHeadroom;
use crate::tui::columns;
use crate::tui::columns::ProjectListWidths;
use crate::tui::dismiss_target::DismissTarget;
use crate::tui::panes::constants::DISMISS_SUFFIX;
use crate::tui::panes::constants::PROJECT_LIST_RIGHT_PADDING;
use crate::tui::panes::constants::TITLE_ELLIPSIS;
use crate::tui::project_list::VisibleRow;
use crate::tui::project_list_state::ProjectList;
use crate::tui::render;
use crate::tui::render_context::PaneRenderCtx;
use crate::tui::theme_roles;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProjectTitleSelection {
    CountsOnly,
    SelectedRoot { node_index: usize },
}

pub(super) fn render_project_list_pane_body(
    frame: &mut Frame,
    area: Rect,
    pane: &mut ProjectListPane,
    ctx: &PaneRenderCtx<'_>,
) -> PaneFrameChrome {
    let mode = ctx.color_mode;
    let projects = ctx.project_list;
    let (mut items, header, summary_lines, row_width) = {
        let fitted = projects.cached_fit_widths.fitted(
            usize::from(area.width)
                .saturating_sub(PROJECT_LIST_RIGHT_PADDING + tui_pane::BLOCK_BORDER_WIDTH),
            // An isolated pane has no neighboring detail panes to reserve.
            if area.width == frame.area().width {
                u16::MAX
            } else {
                frame.area().width
            },
        );
        let widths = &fitted;
        let items: Vec<ListItem> = super::render_tree_items(ctx, pane, &pane.viewport, widths);
        let header = columns::header_line(widths, columns::PROJECTS_HEADER);
        let summaries = project_summary_lines(projects, widths);
        let row_width = u16::try_from(widths.total_width()).unwrap_or(u16::MAX);
        (items, header, summaries, row_width)
    };

    let total_project_rows = items.len();

    let title = project_panel_title_with_counts(pane, ctx, area.width.saturating_sub(2).into());
    let inner = tui_pane::frame_inner(area);
    let mut chrome = PaneFrameChrome {
        title,
        focused: pane.focus.is_focused(),
        ..PaneFrameChrome::default()
    };
    if inner.height == 0 {
        pane.viewport.clear_surface();
        pane.body_rect = Rect::ZERO;
        return chrome;
    }

    let header_area = Rect::new(inner.x, inner.y, inner.width, 1);
    frame.render_widget(
        Paragraph::new(header).style(Style::default().fg(theme_roles::column_header_color())),
        header_area,
    );

    let content_area = if inner.height > 1 {
        Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1)
    } else {
        Rect::new(inner.x, inner.y, inner.width, 0)
    };
    if content_area.height == 0 {
        pane.viewport.clear_surface();
        pane.body_rect = Rect::ZERO;
        return chrome;
    }

    let summary_height = u16::try_from(summary_lines.len()).unwrap_or(u16::MAX);
    let placement =
        tui_pane::footer_placement(total_project_rows, summary_lines.len(), content_area.height);

    if placement == FooterPlacement::Inline {
        items.extend(summary_lines.iter().cloned().map(ListItem::new));
    }

    let list_area = if placement == FooterPlacement::Pinned {
        Rect::new(
            content_area.x,
            content_area.y,
            content_area.width,
            content_area.height - summary_height,
        )
    } else {
        content_area
    };
    pane.viewport.set_len(total_project_rows);
    pane.viewport.set_content_area(list_area);
    pane.viewport
        .set_viewport_rows(usize::from(list_area.height));
    let selection = tui_pane::selection_state_for(
        &pane.viewport,
        projects.cursor(),
        projects.cursor(),
        pane.focus.pane_focus_state,
    );
    let project_list =
        List::new(items).highlight_style(theme_roles::selection_style(selection, mode));
    let selected = (projects.cursor() < total_project_rows).then_some(projects.cursor());
    let mut list_state = ListState::default().with_selected(selected);
    *list_state.offset_mut() = pane.viewport.scroll_offset();
    frame.render_stateful_widget(project_list, list_area, &mut list_state);
    pane.body_rect = list_area;
    pane.viewport.set_scroll_offset(list_state.offset());
    pane.viewport.set_pos(projects.cursor());
    // The pre-Phase-5 implementation also called
    // `ctx.project_list.set_cursor(list_state.selected().unwrap_or(0))`
    // here; that mutation was a no-op (the cursor we passed in via
    // `with_selected` is the same value `selected()` returns) and
    // it required `&mut ProjectList`, which the trait dispatch
    // path doesn't supply. Dropped.
    set_project_list_dismiss_actions(pane, ctx, list_area, row_width);

    if placement == FooterPlacement::Pinned {
        tui_pane::render_pinned_footer_lines(frame, content_area, &summary_lines);
    }

    chrome.labels.extend(tui_pane::overflow_affordance_label(
        area,
        pane.viewport.overflow(),
        Style::default().fg(label_color()),
    ));

    chrome
}

fn project_summary_lines(projects: &ProjectList, widths: &ProjectListWidths) -> Vec<Line<'static>> {
    let total_str = projects
        .visible_disk_total()
        .total()
        .map_or_else(|| "…".to_string(), |bytes| widths.format_disk_bytes(bytes));
    let mut summaries = vec![columns::row_to_line(
        &columns::build_summary_cells(widths, &total_str),
        widths,
    )];
    match projects.project_storage() {
        ProjectStorage::Unknown => {},
        ProjectStorage::Available(bytes) => {
            let available = widths.format_disk_bytes(bytes);
            let headroom_style = disk::headroom_style(StorageHeadroom::classify(
                bytes,
                &config::active_config().scan,
            ));
            summaries.push(columns::build_available_line(
                widths,
                &available,
                headroom_style,
            ));
        },
        ProjectStorage::MultipleVolumes => {
            let subtotal_style = Style::default().fg(theme_roles::language_subtotal_color());
            summaries.push(columns::build_available_line(
                widths,
                "mixed",
                subtotal_style,
            ));
        },
    }
    summaries
}

fn set_project_list_dismiss_actions(
    pane: &mut ProjectListPane,
    ctx: &PaneRenderCtx<'_>,
    list_area: Rect,
    row_width: u16,
) {
    let visible_height = usize::from(list_area.height);
    let visible_start = pane.viewport.scroll_offset();
    let visible_end = pane
        .viewport
        .len()
        .min(visible_start.saturating_add(visible_height));
    let suffix_width = u16::try_from(columns::display_width(DISMISS_SUFFIX)).unwrap_or(u16::MAX);

    let mut actions: Vec<(Rect, DismissTarget)> = Vec::new();
    for (screen_row, row_index) in (visible_start..visible_end).enumerate() {
        let dismiss_target = ctx
            .project_list
            .visible_rows()
            .get(row_index)
            .copied()
            .and_then(|row| ctx.project_list.dismiss_target_for_row_inner(row));
        let Some(target) = dismiss_target else {
            continue;
        };
        let y = list_area
            .y
            .saturating_add(u16::try_from(screen_row).unwrap_or(u16::MAX));
        let x = list_area
            .x
            .saturating_add(row_width.saturating_sub(suffix_width));
        actions.push((Rect::new(x, y, suffix_width, 1), target));
    }
    pane.set_dismiss_actions(actions);
}

fn project_panel_title_with_counts(
    pane: &ProjectListPane,
    ctx: &PaneRenderCtx<'_>,
    max_width: usize,
) -> String {
    let focused = pane.focus.is_focused();
    let roots = scan::resolve_include_dirs(&ctx.config.current().tui.include_dirs);

    // No directories configured (first run): point the user at Settings,
    // which auto-opens to the Include dirs field at startup.
    if roots.is_empty() {
        return project_roots_title("Configure Include dirs in Settings", max_width);
    }

    let include_non_rust = bool::from(ctx.config.include_non_rust());
    let selected_root = if focused {
        selected_top_level_node_index(ctx.project_list)
    } else {
        ProjectTitleSelection::CountsOnly
    };
    let groups = project_title_groups(ctx.project_list, &roots, include_non_rust, selected_root);

    let body = PaneTitleCount::Grouped(groups).body();
    project_roots_title(&body, max_width)
}

fn selected_top_level_node_index(project_list: &ProjectList) -> ProjectTitleSelection {
    match project_list.visible_rows().get(project_list.cursor()) {
        Some(&row) => ProjectTitleSelection::SelectedRoot {
            node_index: top_level_node_index(row),
        },
        None => ProjectTitleSelection::CountsOnly,
    }
}

const fn top_level_node_index(row: VisibleRow) -> usize {
    match row {
        VisibleRow::Root { node_index }
        | VisibleRow::GroupHeader { node_index, .. }
        | VisibleRow::Member { node_index, .. }
        | VisibleRow::MemberVendored { node_index, .. }
        | VisibleRow::Vendored { node_index, .. }
        | VisibleRow::Submodule { node_index, .. }
        | VisibleRow::WorktreeEntry { node_index, .. }
        | VisibleRow::WorktreeGroupHeader { node_index, .. }
        | VisibleRow::WorktreeMember { node_index, .. }
        | VisibleRow::WorktreeMemberVendored { node_index, .. }
        | VisibleRow::WorktreeVendored { node_index, .. } => node_index,
    }
}

fn project_title_groups(
    project_list: &ProjectList,
    roots: &[AbsolutePath],
    include_non_rust: bool,
    selected_root: ProjectTitleSelection,
) -> Vec<PaneTitleGroup<'static>> {
    let mut groups = Vec::new();
    for root_path in roots {
        let name = project::home_relative_path(root_path.as_path());
        let mut count = 0;
        let mut cursor = None;

        for (node_index, item) in project_list.iter().enumerate() {
            if matches!(item.visibility(), project::Visibility::Dismissed) {
                continue;
            }
            if !include_non_rust && !item.is_rust() {
                continue;
            }
            if !item.path().starts_with(root_path.as_path()) {
                continue;
            }
            if selected_root == (ProjectTitleSelection::SelectedRoot { node_index }) {
                cursor = Some(count);
            }
            count += 1;
        }

        groups.push(PaneTitleGroup {
            label: name.into(),
            len: count,
            cursor,
        });
    }

    groups
}

/// Build the project-list pane title from `body` (the directory list with
/// counts, or the first-run placeholder), padded with one space each side
/// and truncated with an ellipsis when it overflows `max_width`. No label
/// prefix — the home-relative paths read as directories on their own.
pub(super) fn project_roots_title(body: &str, max_width: usize) -> String {
    let full = format!(" {body} ");
    if full.len() <= max_width + 2 {
        return full;
    }

    format!(
        " {} ",
        render::truncate_with_ellipsis(body, max_width.saturating_sub(2), TITLE_ELLIPSIS)
    )
}

#[cfg(test)]
mod tests {

    use tui_pane::PaneTitleCount;

    use super::ProjectTitleSelection;
    use super::project_roots_title;
    use super::project_title_groups;
    use super::selected_top_level_node_index;
    use crate::project::AbsolutePath;
    use crate::project::MemberGroup;
    use crate::project::NonRustProject;
    use crate::project::Package;
    use crate::project::ProjectName;
    use crate::project::RootItem;
    use crate::project::RustProject;
    use crate::project::Visibility;
    use crate::project::Workspace;
    use crate::project::WorktreeGroup;
    use crate::tui::project_list::ExpandKey;
    use crate::tui::project_list_state::ProjectList;

    #[test]
    fn project_roots_title_adds_ellipsis_when_roots_overflow() {
        let title = project_roots_title("~/rust (12)  ~/work (7)", 20);

        assert_eq!(title, " ~/rust (12)  ~/wo… ");
    }

    #[test]
    fn project_roots_title_keeps_full_body_when_roots_fit() {
        let title = project_roots_title("~/rust (12)", 24);

        assert_eq!(title, " ~/rust (12) ");
    }

    #[test]
    fn project_roots_title_shows_configure_hint_when_no_roots() {
        let title = project_roots_title("Configure Include dirs in Settings", 50);

        assert_eq!(title, " Configure Include dirs in Settings ");
    }

    #[test]
    fn project_title_cursor_tracks_parent_root_for_expanded_child_rows() {
        let rust_root = path("/workspace/rust");
        let mut list = ProjectList::new(vec![
            package("/workspace/rust/alpha"),
            workspace_worktree_group("/workspace/rust/bravo", "/workspace/rust/bravo_feature"),
            package("/workspace/rust/charlie"),
        ]);
        list.expanded = tui_pane::ExpansionModel::from_open_keys([
            ExpandKey::Node(1),
            ExpandKey::Worktree(1, 0),
        ]);
        list.recompute_visibility(true);
        list.set_cursor(3);

        assert_eq!(
            PaneTitleCount::Grouped(project_title_groups(
                &list,
                &[rust_root],
                true,
                selected_top_level_node_index(&list),
            ))
            .body(),
            "/workspace/rust (2 of 3)"
        );
    }

    #[test]
    fn project_title_counts_rendered_top_level_roots() {
        let rust_root = path("/workspace/rust");
        let mut hidden = Package {
            path: self::path("/workspace/rust/hidden"),
            ..Package::default()
        };
        hidden.rust.project_info.visibility = Visibility::Dismissed;
        let hidden = RootItem::Rust(RustProject::Package(hidden));

        let list = ProjectList::new(vec![
            package("/workspace/rust/alpha"),
            workspace_worktree_group("/workspace/rust/bravo", "/workspace/rust/bravo_feature"),
            non_rust("/workspace/rust/docs"),
            hidden,
        ]);

        assert_eq!(
            PaneTitleCount::Grouped(project_title_groups(
                &list,
                std::slice::from_ref(&rust_root),
                true,
                ProjectTitleSelection::CountsOnly,
            ))
            .body(),
            "/workspace/rust (3)"
        );
        assert_eq!(
            PaneTitleCount::Grouped(project_title_groups(
                &list,
                &[rust_root],
                false,
                ProjectTitleSelection::CountsOnly
            ))
            .body(),
            "/workspace/rust (2)"
        );
    }

    fn package(path: &str) -> RootItem {
        RootItem::Rust(RustProject::Package(Package {
            path: self::path(path),
            ..Package::default()
        }))
    }

    fn non_rust(path: &str) -> RootItem {
        RootItem::NonRust(NonRustProject::new(self::path(path), ProjectName::Unnamed))
    }

    fn workspace_worktree_group(primary: &str, linked: &str) -> RootItem {
        RootItem::Worktrees(WorktreeGroup::new(
            RustProject::Workspace(Workspace {
                path: self::path(primary),
                groups: vec![MemberGroup::Inline {
                    members: vec![Package {
                        path: self::path(&format!("{primary}/member")),
                        ..Package::default()
                    }],
                }],
                ..Workspace::default()
            }),
            vec![RustProject::Workspace(Workspace {
                path: self::path(linked),
                ..Workspace::default()
            })],
        ))
    }

    fn path(path: &str) -> AbsolutePath { AbsolutePath::from(path) }
}
