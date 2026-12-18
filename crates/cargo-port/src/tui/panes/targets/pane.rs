use std::path::Path;

use ratatui::Frame;
use ratatui::layout::Alignment;
use ratatui::layout::Constraint;
use ratatui::layout::Position;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Cell;
use ratatui::widgets::Row;
use ratatui::widgets::Table;
use ratatui::widgets::TableState;
use tui_pane::ColorMode;
use tui_pane::Hittable;
use tui_pane::PaneFocusState;
use tui_pane::PaneFrameChrome;
use tui_pane::PaneTitleCount;
use tui_pane::PaneTitleGroup;
use tui_pane::Placed;
use tui_pane::Region;
use tui_pane::RenderFocus;
use tui_pane::Renderable;
use tui_pane::Size;
use tui_pane::Viewport;
use tui_pane::ViewportOverflow;
use tui_pane::label_color;

use super::constants::SOURCE_HEADER;
use super::constants::SOURCE_MIN_WIDTH;
use super::constants::TABLE_BOX;
use super::constants::TARGET_HEADER;
use super::constants::TARGET_LEADING_PAD;
use super::constants::TARGET_TABLE_COLUMN_SPACING;
use super::constants::TARGET_TABLE_GAP_COUNT;
use super::data;
use super::data::TargetEntry;
use super::data::TargetSourceKind;
use super::data::TargetsData;
use crate::project::Visibility;
use crate::tui::columns;
use crate::tui::hit_test::HoverTarget;
use crate::tui::panes;
use crate::tui::panes::PaneId;
use crate::tui::panes::ProjectPresentation;
use crate::tui::project_list;
use crate::tui::project_list::ProjectPathLookup;
use crate::tui::project_list_state::ProjectList;
use crate::tui::render;
use crate::tui::render_context::PaneRenderCtx;
use crate::tui::theme_roles;

/// A target can launch only while its owning package remains visible.
pub enum TargetAvailability {
    Available,
    HeldOwnerDeleted,
}

impl TargetAvailability {
    pub fn resolve(package_path: &Path, project_path: &Path, projects: &ProjectList) -> Self {
        let owner_is_live = matches!(
            projects.at_path(package_path),
            ProjectPathLookup::Found(owner) if owner.visibility == Visibility::Visible
        );
        let selection_is_live = matches!(
            projects.at_path(project_path),
            ProjectPathLookup::Found(project) if project.visibility == Visibility::Visible
        );
        if owner_is_live && selection_is_live {
            Self::Available
        } else {
            Self::HeldOwnerDeleted
        }
    }
}

/// Whether the Targets pane holds detail data. `Available` with no targets
/// differs from `Unavailable`.
pub enum TargetsContent<T> {
    Unavailable,
    Available(T),
}

// `TargetsPane` owns target content, viewport, focus and rendered-row hit-test geometry.
pub struct TargetsPane {
    pub viewport:  Viewport,
    pub focus:     RenderFocus,
    content:       TargetsContent<TargetsData>,
    /// Per-rendered-row hit-test geometry.
    row_rects:     Vec<(Rect, usize)>,
    drawn_targets: Vec<TargetEntry>,
}

impl TargetsPane {
    pub const fn new() -> Self {
        Self {
            viewport:      Viewport::new(),
            focus:         RenderFocus::inactive(),
            content:       TargetsContent::Unavailable,
            row_rects:     Vec::new(),
            drawn_targets: Vec::new(),
        }
    }

    pub(in crate::tui) fn preferred_width(&self) -> u16 {
        match &self.content {
            TargetsContent::Unavailable => super::minimum_width(),
            TargetsContent::Available(data) => preferred_width(data),
        }
    }

    pub const fn content(&self) -> TargetsContent<&TargetsData> {
        match &self.content {
            TargetsContent::Unavailable => TargetsContent::Unavailable,
            TargetsContent::Available(data) => TargetsContent::Available(data),
        }
    }

    pub fn available_content(&self, projects: &ProjectList) -> TargetsContent<TargetsData> {
        let TargetsContent::Available(data) = self.content() else {
            return TargetsContent::Unavailable;
        };
        let available = |entries: &[TargetEntry]| {
            entries
                .iter()
                .filter_map(|entry| {
                    match TargetAvailability::resolve(
                        entry.package_path.as_path(),
                        entry.project_path.as_path(),
                        projects,
                    ) {
                        TargetAvailability::Available => Some(entry.clone()),
                        TargetAvailability::HeldOwnerDeleted => None,
                    }
                })
                .collect()
        };
        TargetsContent::Available(TargetsData {
            binaries: available(&data.binaries),
            examples: available(&data.examples),
            benches:  available(&data.benches),
        })
    }

    pub fn has_available_targets(&self, projects: &ProjectList) -> bool {
        let TargetsContent::Available(data) = self.content() else {
            return false;
        };
        data.binaries
            .iter()
            .chain(&data.examples)
            .chain(&data.benches)
            .any(|entry| {
                matches!(
                    TargetAvailability::resolve(
                        entry.package_path.as_path(),
                        entry.project_path.as_path(),
                        projects,
                    ),
                    TargetAvailability::Available
                )
            })
    }

    pub fn selected_available_target(&self, projects: &ProjectList) -> Option<TargetEntry> {
        let candidate = self.drawn_targets.get(self.viewport.pos())?;
        match TargetAvailability::resolve(
            candidate.package_path.as_path(),
            candidate.project_path.as_path(),
            projects,
        ) {
            TargetAvailability::Available => Some(candidate.clone()),
            TargetAvailability::HeldOwnerDeleted => None,
        }
    }

    pub fn set_content(&mut self, data: TargetsData) {
        self.content = TargetsContent::Available(data);
        self.drawn_targets.clear();
    }

    pub fn clear_content(&mut self) {
        self.content = TargetsContent::Unavailable;
        self.drawn_targets.clear();
        self.clear_row_rects();
    }

    pub fn set_row_rects(&mut self, rects: Vec<(Rect, usize)>) { self.row_rects = rects; }

    pub fn clear_row_rects(&mut self) { self.row_rects.clear(); }
}

impl Hittable<HoverTarget> for TargetsPane {
    fn hit_test_at(&self, pos: Position) -> Option<HoverTarget> {
        let (_rect, row) = self
            .row_rects
            .iter()
            .find(|(rect, _)| rect.contains(pos))
            .copied()?;
        Some(HoverTarget::PaneRow {
            pane: PaneId::Targets,
            row,
        })
    }
}

impl Renderable<PaneRenderCtx<'_>> for TargetsPane {
    fn render(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        ctx: &PaneRenderCtx<'_>,
    ) -> Option<PaneFrameChrome> {
        let data = match self.available_content(ctx.project_list) {
            TargetsContent::Available(data) => data,
            TargetsContent::Unavailable => TargetsData::default(),
        };
        self.drawn_targets = data::build_target_list_from_data(&data);
        let mut chrome = render_targets_pane_body(frame, area, self, &data, ctx.color_mode);
        if ctx.project_presentation() == ProjectPresentation::Deleted {
            chrome.title = " Targets — deleted ".to_string();
        }
        Some(chrome)
    }
}

fn render_targets_pane_body(
    frame: &mut Frame,
    area: Rect,
    pane: &mut TargetsPane,
    data: &TargetsData,
    mode: ColorMode,
) -> PaneFrameChrome {
    if data.has_targets() {
        render_targets_with_data(frame, area, pane, data, mode)
    } else {
        render_empty_targets(frame, area, pane)
    }
}

fn render_empty_targets(frame: &mut Frame, area: Rect, pane: &mut TargetsPane) -> PaneFrameChrome {
    let _ = (frame, area);
    pane.viewport.clear_surface();
    pane.clear_row_rects();
    PaneFrameChrome {
        title: " No Targets ".to_string(),
        focused: false,
        ..PaneFrameChrome::default()
    }
}

/// Per-row geometry derived from the entry list and content width.
/// Computed once per render and shared between the row builder and
/// the table-widths declaration. All fields are terminal display widths.
struct Layout {
    target:   usize,
    kind:     usize,
    source:   usize,
    name_max: usize,
}

/// The targets table fills the pane body.
fn targets_region(table_rows: usize) -> Region {
    Region::stack(vec![Region::rows(table_rows, Size::Fill).header()])
}

fn render_targets_with_data(
    frame: &mut Frame,
    area: Rect,
    pane: &mut TargetsPane,
    data: &TargetsData,
    mode: ColorMode,
) -> PaneFrameChrome {
    let pane_focus_state = pane.focus.pane_focus_state;
    let target_entries = panes::build_target_list_from_data(data);
    let table_len = target_entries.len();
    pane.viewport.set_len(table_len);
    let cursor = pane.viewport.pos();

    let mut targets_title = build_targets_title(pane_focus_state, cursor, data);
    if columns::display_width(&targets_title) > usize::from(area.width.saturating_sub(2)) {
        targets_title = format!(" Targets ({table_len}) ");
    }
    let mut pane_frame_chrome = PaneFrameChrome {
        title: targets_title,
        focused: matches!(pane_focus_state, PaneFocusState::Active),
        ..PaneFrameChrome::default()
    };
    let content_inner = tui_pane::frame_inner(area);

    let region = targets_region(table_len);
    let placed = region.place(content_inner, cursor, &[pane.viewport.scroll_offset()]);
    let table_box = placed[TABLE_BOX];
    pane.viewport.set_content_area(table_box.content);
    pane.viewport
        .set_viewport_rows(usize::from(table_box.content.height));

    let row_rects = render_targets_table(
        frame,
        pane,
        &target_entries,
        table_box,
        area,
        &mut pane_frame_chrome,
        mode,
    );
    for (rect, row) in &row_rects {
        theme_roles::paint_selection(
            frame,
            *rect,
            tui_pane::selection_state(&pane.viewport, *row, pane_focus_state),
            mode,
        );
    }
    pane.set_row_rects(row_rects);
    pane_frame_chrome
}

/// Render the targets table into its placed box: the ratatui `Table`
/// (header chrome row + data rows), the scroll-offset sync against the
/// pane's viewport, and the pager on the pane's bottom border.
/// Returns the visible data rows' hit-test rects.
fn render_targets_table(
    frame: &mut Frame,
    pane: &mut TargetsPane,
    target_entries: &[TargetEntry],
    table_box: Placed,
    pane_area: Rect,
    pane_frame_chrome: &mut PaneFrameChrome,
    mode: ColorMode,
) -> Vec<(Rect, usize)> {
    let pane_focus_state = pane.focus.pane_focus_state;
    let cursor = pane.viewport.pos();
    let table_len = target_entries.len();
    let table_area = table_box.chrome.union(table_box.content);

    let layout = compute_layout(target_entries, table_area.width);
    let rows = build_rows(target_entries, pane, pane_focus_state, &layout, mode);
    let widths = build_widths(&layout);
    let table = Table::new(rows, widths)
        .column_spacing(TARGET_TABLE_COLUMN_SPACING)
        .row_highlight_style(Style::default())
        .header(build_header_row(&layout));
    let mut table_state = TableState::default().with_selected(Some(cursor));
    *table_state.offset_mut() = pane.viewport.scroll_offset();
    frame.render_stateful_widget(table, table_area, &mut table_state);
    pane.viewport.set_scroll_offset(table_state.offset());

    let table_offset = table_state.offset();
    let table_visible = usize::from(table_box.content.height);
    let mut row_rects: Vec<(Rect, usize)> = Vec::new();
    let visible_count = table_visible.min(table_len.saturating_sub(table_offset));
    for slot in 0..visible_count {
        row_rects.push((
            Rect {
                x:      table_box.content.x,
                y:      table_box
                    .content
                    .y
                    .saturating_add(u16::try_from(slot).unwrap_or(u16::MAX)),
                width:  table_box.content.width,
                height: 1,
            },
            table_offset + slot,
        ));
    }

    let viewport_overflow = ViewportOverflow::new(table_len, table_offset, table_visible, cursor);
    pane_frame_chrome
        .labels
        .extend(tui_pane::overflow_affordance_label(
            pane_area,
            viewport_overflow,
            Style::default().fg(label_color()),
        ));
    row_rects
}

fn build_targets_title(focus: PaneFocusState, cursor: usize, data: &TargetsData) -> String {
    let bin_count = data.binaries.len();
    let ex_count = data.examples.len();
    let bench_count = data.benches.len();

    let focused_cursor = matches!(focus, PaneFocusState::Active).then_some(cursor);
    let section_cursor = |section_start: usize, section_len: usize| {
        focused_cursor
            .filter(|cursor| *cursor >= section_start && *cursor < section_start + section_len)
            .map(|cursor| cursor - section_start)
    };
    let mut pane_title_groups = Vec::new();
    if bin_count > 0 {
        pane_title_groups.push(PaneTitleGroup {
            label:  "binary".into(),
            len:    bin_count,
            cursor: section_cursor(0, bin_count),
        });
    }
    if ex_count > 0 {
        pane_title_groups.push(PaneTitleGroup {
            label:  "examples".into(),
            len:    ex_count,
            cursor: section_cursor(bin_count, ex_count),
        });
    }
    if bench_count > 0 {
        pane_title_groups.push(PaneTitleGroup {
            label:  "benches".into(),
            len:    bench_count,
            cursor: section_cursor(bin_count + ex_count, bench_count),
        });
    }
    tui_pane::prefixed_pane_title("Targets", &PaneTitleCount::Grouped(pane_title_groups))
}

fn compute_layout(target_entries: &[TargetEntry], content_width: u16) -> Layout {
    let kind = if usize::from(content_width)
        < target_col_width_from(target_entries.iter())
            + source_col_width_from(target_entries.iter())
            + panes::RunTargetKind::padded_label_width()
            + 2
    {
        target_entries
            .iter()
            .map(|entry| entry.run_target_kind.label().len())
            .max()
            .unwrap_or(0)
            .max("Kind".len())
            + 1
    } else {
        panes::RunTargetKind::padded_label_width()
    };
    let source = source_col_width_from(target_entries.iter());
    let gaps = usize::from(TARGET_TABLE_COLUMN_SPACING) * TARGET_TABLE_GAP_COUNT;
    let text_budget = usize::from(content_width).saturating_sub(kind + gaps);
    let target_wanted = target_col_width_from(target_entries.iter());
    let source_min = columns::display_width(SOURCE_HEADER);
    let source = if text_budget >= target_wanted + source_min {
        source.min(text_budget - target_wanted)
    } else {
        0
    };
    let target = text_budget.saturating_sub(source)
        + usize::from(source == 0) * usize::from(TARGET_TABLE_COLUMN_SPACING);
    Layout {
        target,
        kind,
        source,
        name_max: target.saturating_sub(TARGET_LEADING_PAD),
    }
}

/// Name cell for a target row: ` <name>`, truncated.
fn name_cell(display_name: &str, name_max: usize) -> Cell<'static> {
    let display = render::truncate_with_ellipsis(display_name, name_max, "\u{2026}");
    Cell::from(format!(" {display}"))
}

/// Three-column target row: name cell + Source + Kind.
fn target_row(
    entry: &TargetEntry,
    name_cell: Cell<'static>,
    source_label: String,
    layout: &Layout,
) -> Row<'static> {
    let mut cells = vec![name_cell];
    if layout.source > 0 {
        cells.push(Cell::from(source_label).style(Style::default().fg(label_color())));
    }
    cells.push(
        Cell::from(
            Line::from(format!("{} ", entry.run_target_kind.label())).alignment(Alignment::Right),
        )
        .style(Style::default().fg(entry.run_target_kind.color())),
    );
    Row::new(cells)
}

fn build_rows(
    target_entries: &[TargetEntry],
    pane: &TargetsPane,
    focus: PaneFocusState,
    layout: &Layout,
    mode: ColorMode,
) -> Vec<Row<'static>> {
    let mut worktree_sources: Vec<String> = target_entries
        .iter()
        .filter_map(|entry| match entry.source.kind {
            TargetSourceKind::Worktree => Some(entry.source.label().to_string()),
            TargetSourceKind::WorkspaceRoot | TargetSourceKind::Member => None,
        })
        .collect();
    worktree_sources.sort();
    worktree_sources.dedup();
    let labels = project_list::differing_path_labels(&worktree_sources);
    let fitted = project_list::fit_distinct_path_labels(&labels, layout.source);
    let mut package_sources: Vec<String> = target_entries
        .iter()
        .filter(|entry| !matches!(entry.source.kind, TargetSourceKind::Worktree))
        .map(|entry| entry.source.label().to_string())
        .collect();
    package_sources.sort();
    package_sources.dedup();
    let package_labels = project_list::fit_distinct_path_labels(&package_sources, layout.source);
    target_entries
        .iter()
        .enumerate()
        .map(|(row_index, entry)| {
            let pane_selection_state = tui_pane::selection_state(&pane.viewport, row_index, focus);
            target_row(
                entry,
                name_cell(&entry.display_name, layout.name_max),
                match entry.source.kind {
                    TargetSourceKind::Worktree => worktree_sources
                        .binary_search_by(|source| source.as_str().cmp(entry.source.label()))
                        .map_or_default(|index| fitted[index].clone()),
                    TargetSourceKind::WorkspaceRoot | TargetSourceKind::Member => package_sources
                        .binary_search_by(|source| source.as_str().cmp(entry.source.label()))
                        .map_or_default(|index| package_labels[index].clone()),
                },
                layout,
            )
            .style(pane_selection_state.overlay_style(mode))
        })
        .collect()
}

fn build_widths(layout: &Layout) -> Vec<Constraint> {
    let mut widths = vec![Constraint::Length(
        u16::try_from(layout.target).unwrap_or(u16::MAX),
    )];
    if layout.source > 0 {
        widths.push(Constraint::Length(
            u16::try_from(layout.source).unwrap_or(u16::MAX),
        ));
    }
    widths.push(Constraint::Length(
        u16::try_from(layout.kind).unwrap_or(u16::MAX),
    ));
    widths
}

fn build_header_row(layout: &Layout) -> Row<'static> {
    let header_style = Style::default().fg(theme_roles::column_header_color());
    let mut cells = vec![Cell::from(Span::styled(
        format!(" {TARGET_HEADER}"),
        header_style,
    ))];
    if layout.source > 0 {
        cells.push(Cell::from(Span::styled(SOURCE_HEADER, header_style)));
    }
    cells.push(Cell::from(
        Line::from(Span::styled("Kind ", header_style)).alignment(Alignment::Right),
    ));
    Row::new(cells).height(1)
}

pub(in crate::tui::panes) fn minimum_width() -> u16 {
    u16::try_from(
        columns::display_width(TARGET_HEADER)
            + TARGET_LEADING_PAD
            + panes::RunTargetKind::padded_label_width()
            + SOURCE_MIN_WIDTH
            + usize::from(TARGET_TABLE_COLUMN_SPACING) * TARGET_TABLE_GAP_COUNT
            + tui_pane::BLOCK_BORDER_WIDTH,
    )
    .unwrap_or(u16::MAX)
}

/// Pane width for whole target names, whole Source labels and the Kind header.
pub(super) fn preferred_width(data: &TargetsData) -> u16 {
    if data.binaries.is_empty() && data.examples.is_empty() && data.benches.is_empty() {
        return minimum_width();
    }
    let entries = data
        .binaries
        .iter()
        .chain(&data.examples)
        .chain(&data.benches);
    u16::try_from(
        target_col_width_from(entries.clone())
            + source_col_width_from(entries)
            + panes::RunTargetKind::padded_label_width()
            + usize::from(TARGET_TABLE_COLUMN_SPACING) * TARGET_TABLE_GAP_COUNT
            + tui_pane::BLOCK_BORDER_WIDTH,
    )
    .unwrap_or(u16::MAX)
}

/// Width of the Target column: the longest visible target label plus the
/// leading pad, or the header if it is wider.
fn target_col_width_from<'a>(target_entries: impl Iterator<Item = &'a TargetEntry>) -> usize {
    let max_entry_width = target_entries
        .map(|entry| columns::display_width(&entry.display_name))
        .max()
        .unwrap_or(0);
    TARGET_LEADING_PAD + max_entry_width.max(columns::display_width(TARGET_HEADER))
}

/// Width of the Source column: the longest label among the entries, or
/// the header text if it is wider.
fn source_col_width_from<'a>(target_entries: impl Iterator<Item = &'a TargetEntry>) -> usize {
    let max_entry_width = target_entries
        .map(|entry| columns::display_width(entry.source.label()))
        .max()
        .unwrap_or(0);
    max_entry_width.max(columns::display_width(SOURCE_HEADER))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use anyhow::Context;
    use ratatui::layout::Position;
    use ratatui::layout::Rect;

    use super::TABLE_BOX;
    use super::TARGET_LEADING_PAD;
    use super::TARGET_TABLE_COLUMN_SPACING;
    use super::TARGET_TABLE_GAP_COUNT;
    use super::compute_layout;
    use super::source_col_width_from;
    use super::target_col_width_from;
    use super::targets_region;
    use crate::project::AbsolutePath;
    use crate::scan::BackgroundMsg;
    use crate::tui::app::App;
    use crate::tui::dismiss_target::DismissTarget;
    use crate::tui::interaction;
    use crate::tui::interaction::ClickMode;
    use crate::tui::keymap::TargetsAction;
    use crate::tui::panes;
    use crate::tui::panes::PaneId;
    use crate::tui::panes::RunTargetKind;
    use crate::tui::panes::TargetEntry;
    use crate::tui::panes::TargetSource;
    use crate::tui::panes::targets::availability_tests;
    use crate::tui::panes::targets::availability_tests::FixtureBinaries;
    use crate::tui::panes::targets::availability_tests::TargetFixture;
    use crate::tui::test_support;

    fn entry(display_name: &str, source_label: &str) -> TargetEntry {
        TargetEntry {
            name:              display_name.to_string(),
            display_name:      display_name.to_string(),
            run_target_kind:   RunTargetKind::Example,
            source:            TargetSource::worktree(source_label.to_string()),
            project_path:      AbsolutePath::from("/tmp/demo"),
            package_path:      AbsolutePath::from("/tmp/demo"),
            package_name:      "demo".to_string(),
            src_path:          AbsolutePath::from(format!("/tmp/demo/examples/{display_name}.rs")),
            required_features: Vec::new(),
        }
    }

    /// Chrome rows the table box reserves: the ratatui `Table` header row.
    const TABLE_CHROME: u16 = 1;

    #[test]
    fn table_fills_pane_body() {
        let region = targets_region(5);
        assert_eq!(region.total_selectable(), 5);
        let area = Rect {
            x:      0,
            y:      0,
            width:  60,
            height: 20,
        };
        let placed = region.place(area, 0, &[0]);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[TABLE_BOX].chrome.height, TABLE_CHROME);
        assert_eq!(placed[TABLE_BOX].content.height, 20 - TABLE_CHROME);
        assert_eq!(placed[TABLE_BOX].footer.height, 0);
    }

    #[test]
    fn target_table_anchors_source_and_kind_to_right_edge_when_roomy() {
        let target_entries = vec![
            entry("cascade", "bevy_hana/fake_widgets"),
            entry("two_window_panels", "bevy_hana/bevy_lagrange"),
        ];
        let content_width = 80;
        let kind = RunTargetKind::padded_label_width();
        let gaps = usize::from(TARGET_TABLE_COLUMN_SPACING) * TARGET_TABLE_GAP_COUNT;
        let source = source_col_width_from(target_entries.iter());

        let layout = compute_layout(&target_entries, content_width);

        assert!(layout.target > target_col_width_from(target_entries.iter()));
        assert_eq!(layout.source, source);
        assert_eq!(
            layout.target + layout.source + layout.kind + gaps,
            usize::from(content_width)
        );
        assert_eq!(layout.kind, kind);
        assert_eq!(
            layout.name_max,
            layout.target.saturating_sub(TARGET_LEADING_PAD)
        );
    }

    #[test]
    fn target_table_keeps_target_before_source_when_narrow() {
        let target_entries = vec![
            entry(
                "long_target_name_that_will_not_fit",
                "bevy_hana/fake_widgets",
            ),
            entry("short", "bevy_hana/bevy_lagrange"),
        ];
        let kind = RunTargetKind::padded_label_width();
        let gaps = usize::from(TARGET_TABLE_COLUMN_SPACING) * TARGET_TABLE_GAP_COUNT;
        let source = source_col_width_from(target_entries.iter());
        let target_budget = target_col_width_from(target_entries.iter()).saturating_sub(6);
        let content_width = u16::try_from(kind + gaps + source + target_budget).unwrap_or(u16::MAX);

        let layout = compute_layout(&target_entries, content_width);

        let target = target_col_width_from(target_entries.iter());
        assert_eq!(layout.target, target);
        assert_eq!(layout.source, source + target_budget - target);
        assert_eq!(layout.name_max, target.saturating_sub(TARGET_LEADING_PAD));
    }

    fn run_hint(app: &mut App) -> anyhow::Result<String> {
        let buffer = test_support::draw_ui(app, 160)?;
        Ok(test_support::rows(&buffer)
            .last()
            .context("status row")?
            .clone())
    }

    #[test]
    fn workspace_root_draws_every_members_binaries() -> anyhow::Result<()> {
        let mut fixture =
            TargetFixture::with_binaries(true, FixtureBinaries::Named(&["serve", "migrate"]))?;
        fixture.app.set_focus_to_pane(PaneId::Targets);
        let text = availability_tests::target_text(&mut fixture.app)?;
        assert!(!text.contains("No Targets"), "{text}");
        for owner in ["alpha", "zeta"] {
            assert_eq!(
                text.lines()
                    .filter(|line| line.contains(owner)
                        && (line.contains("migrate") || line.contains("serve")))
                    .count(),
                2,
                "{owner} lists both binaries:\n{text}"
            );
        }
        Ok(())
    }

    #[test]
    fn target_rows_and_runs_follow_owner_deletion_and_recreation() -> anyhow::Result<()> {
        let mut fixture = TargetFixture::new(false)?;
        fixture.app.set_focus_to_pane(PaneId::Targets);
        assert!(run_hint(&mut fixture.app)?.contains("release"));
        let buffer = test_support::draw_ui(&mut fixture.app, 160)?;
        let area = fixture.app.panes.tiled_layout.area(PaneId::Targets);
        let (x, y) = test_support::find_text_cell(&buffer, area, "demo").context("drawn target")?;
        fixture.delete(0)?;
        availability_tests::enter(&mut fixture.app);
        assert!(fixture.app.inflight.take_pending_example_run().is_none());
        assert!(!availability_tests::target_text(&mut fixture.app)?.contains("demo"));
        assert!(!fixture.app.is_pane_tabbable(PaneId::Targets));
        assert!(!run_hint(&mut fixture.app)?.contains("release"));
        interaction::handle_click(&mut fixture.app, Position::new(x, y), ClickMode::Dispatch);
        panes::dispatch_targets_action(TargetsAction::ReleaseBuild, &mut fixture.app);
        assert!(fixture.app.inflight.take_pending_example_run().is_none());
        availability_tests::package_record(&fixture.owners[0], "demo")?;
        fixture.disk_reply(0, 64)?;
        fixture.app.ensure_detail_cached();
        fixture.app.set_focus_to_pane(PaneId::Targets);
        assert!(run_hint(&mut fixture.app)?.contains("release"));
        assert!(availability_tests::target_text(&mut fixture.app)?.contains("demo"));
        availability_tests::enter(&mut fixture.app);
        let queued = fixture
            .app
            .inflight
            .take_pending_example_run()
            .context("restored target run")?;
        assert_eq!(queued.target_name, "demo");
        assert_eq!(
            queued.abs_path,
            fixture.scratch.path().join("project").display().to_string()
        );
        Ok(())
    }

    #[test]
    fn workspace_targets_keep_live_owners_and_clamp_the_drawn_cursor() -> anyhow::Result<()> {
        let mut fixture = TargetFixture::new(true)?;
        fixture.app.set_focus_to_pane(PaneId::Targets);
        let text = availability_tests::target_text(&mut fixture.app)?;
        assert!(text.contains("alpha") && text.contains("zeta"));
        fixture.app.panes.targets.viewport.set_pos(1);
        fixture.delete(1)?;
        panes::dispatch_targets_action(TargetsAction::ReleaseBuild, &mut fixture.app);
        assert!(fixture.app.inflight.take_pending_example_run().is_none());
        let text = availability_tests::target_text(&mut fixture.app)?;
        assert!(text.contains("alpha"));
        assert!(!text.contains("zeta"));
        assert_eq!(fixture.app.panes.targets.viewport.pos(), 0);
        assert!(run_hint(&mut fixture.app)?.contains("release"));
        availability_tests::enter(&mut fixture.app);
        let queued = fixture
            .app
            .inflight
            .take_pending_example_run()
            .context("live owner run")?;
        assert_eq!(queued.target_name, "alpha");
        assert_eq!(queued.abs_path, fixture.root.display().to_string());
        Ok(())
    }

    #[test]
    fn dismissed_and_rescanned_owners_leave_no_target_row_or_run() -> anyhow::Result<()> {
        let mut fixture = TargetFixture::new(false)?;
        assert!(availability_tests::target_text(&mut fixture.app)?.contains("demo"));
        fixture.delete(0)?;
        fixture
            .app
            .dismiss(DismissTarget::DeletedProject(AbsolutePath::from(
                fixture.root.as_path(),
            )));
        fixture.app.ensure_detail_cached();
        assert!(!availability_tests::target_text(&mut fixture.app)?.contains("demo"));
        panes::dispatch_targets_action(TargetsAction::ReleaseBuild, &mut fixture.app);
        assert!(fixture.app.inflight.take_pending_example_run().is_none());
        fixture.app.rescan();
        availability_tests::send(
            &mut fixture.app,
            BackgroundMsg::ScanResult {
                projects:     Vec::new(),
                disk_entries: Vec::new(),
            },
        )?;
        fixture.app.ensure_detail_cached();
        assert!(!availability_tests::target_text(&mut fixture.app)?.contains("demo"));
        assert!(!run_hint(&mut fixture.app)?.contains("release"));
        panes::dispatch_targets_action(TargetsAction::ReleaseBuild, &mut fixture.app);
        assert!(fixture.app.inflight.take_pending_example_run().is_none());
        Ok(())
    }

    #[test]
    fn deleted_workspace_holds_every_cached_member_target() -> anyhow::Result<()> {
        let mut fixture = TargetFixture::new(true)?;
        fixture.app.set_focus_to_pane(PaneId::Targets);
        assert!(availability_tests::target_text(&mut fixture.app)?.contains("alpha"));
        fs::remove_dir_all(&fixture.root)?;
        availability_tests::send(
            &mut fixture.app,
            BackgroundMsg::DiskUsage {
                path:  AbsolutePath::from(fixture.root.as_path()),
                bytes: 0,
            },
        )?;
        availability_tests::enter(&mut fixture.app);
        assert!(fixture.app.inflight.take_pending_example_run().is_none());
        let text = availability_tests::target_text(&mut fixture.app)?;
        assert!(!text.contains("alpha"));
        assert!(!text.contains("zeta"));
        assert!(!run_hint(&mut fixture.app)?.contains("release"));
        assert!(!fixture.app.is_pane_tabbable(PaneId::Targets));
        Ok(())
    }
}
