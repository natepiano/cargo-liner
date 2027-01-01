use ratatui::Frame;
use ratatui::layout::Constraint;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::Paragraph;
use ratatui::widgets::Row;
use ratatui::widgets::Table;
use tui_pane::ColorMode;
use tui_pane::PaneFocusState;
use tui_pane::PaneFrameChrome;
use tui_pane::PaneTitleCount;
use tui_pane::TableFooterLayout;
use tui_pane::TableFooterPlacement;
use tui_pane::label_color;
use tui_pane::render_viewport_table;

use super::constants::LANG_COLUMN_GAP;
use super::constants::LANG_RIGHT_MARGIN;
use super::language_table;
use super::pane::LangPane;
use crate::project::LanguageStats;
use crate::tui::panes::ProjectPresentation;
use crate::tui::project_list_state::ProjectList;
use crate::tui::render_context;
use crate::tui::render_context::PaneRenderCtx;
use crate::tui::render_context::RenderProjectSelection;
use crate::tui::theme_roles;

/// Keep the Languages entry point for pane layout and rendering.
pub(in crate::tui) fn selected_language_stats<'a>(
    projects: &'a ProjectList,
    selected: RenderProjectSelection<'_>,
) -> Option<&'a LanguageStats> {
    render_context::selected_language_stats(projects, selected)
}

fn render_lang_table(
    frame: &mut Frame,
    pane: &mut LangPane,
    rows: Vec<Row<'static>>,
    widths: [Constraint; 7],
    body_area: Rect,
    mode: ColorMode,
) {
    let table = Table::new(rows, widths)
        .column_spacing(LANG_COLUMN_GAP)
        .row_highlight_style(Style::default());
    render_viewport_table(frame, table, body_area, &mut pane.viewport);
    for (row, area) in tui_pane::visible_table_rows(body_area, &pane.viewport) {
        theme_roles::paint_selection(
            frame,
            area,
            tui_pane::selection_state(&pane.viewport, row, pane.focus.pane_focus_state),
            mode,
        );
    }
}

fn lang_pane_title(stats: Option<&LanguageStats>, pane: &LangPane) -> String {
    let len = stats.map_or(0, |stats| stats.entries.len());
    let cursor = matches!(pane.focus.pane_focus_state, PaneFocusState::Active)
        .then(|| {
            stats.and_then(|stats| language_table::parent_position(stats, pane.viewport.pos()))
        })
        .flatten();
    tui_pane::pane_title("Languages", &PaneTitleCount::Single { len, cursor })
}

/// Draw the Languages pane from its data and presentation state.
pub(in crate::tui::panes) fn render_lang_pane_body(
    frame: &mut Frame,
    area: Rect,
    pane: &mut LangPane,
    pane_render_ctx: &PaneRenderCtx<'_>,
) -> PaneFrameChrome {
    let mode = pane_render_ctx.color_mode;
    let pane_focus_state = pane.focus.pane_focus_state;
    let is_focused = pane.focus.is_focused();
    let PaneRenderCtx {
        project_list: projects,
        selected_project_path,
        ..
    } = pane_render_ctx;

    if pane_render_ctx.project_presentation() == ProjectPresentation::Deleted {
        pane.viewport.clear_surface();
        return PaneFrameChrome {
            title: " Languages — deleted ".into(),
            focused: is_focused,
            ..PaneFrameChrome::default()
        };
    }
    let lang_stats = selected_language_stats(projects, *selected_project_path);

    let title = lang_pane_title(lang_stats, pane);
    let mut inner = tui_pane::frame_inner(area);
    inner.width = inner.width.saturating_sub(LANG_RIGHT_MARGIN);
    let mut pane_frame_chrome = PaneFrameChrome {
        title,
        focused: is_focused,
        ..PaneFrameChrome::default()
    };

    let Some(stats) = lang_stats else {
        pane.viewport.clear_surface();
        frame.render_widget(Paragraph::new("  Scanning..."), inner);
        return pane_frame_chrome;
    };

    if stats.entries.is_empty() {
        pane.viewport.clear_surface();
        frame.render_widget(Paragraph::new("  No source files detected"), inner);
        return pane_frame_chrome;
    }

    if inner.height < 2 {
        pane.viewport.clear_surface();
        return pane_frame_chrome;
    }

    let widths = language_table::lang_table_widths(stats);
    let entries = language_table::flatten_lang_entries(stats);
    let entry_count = entries.len();

    let name_width = usize::from(inner.width)
        .saturating_sub(tui_pane::fixed_columns_width(&widths, LANG_COLUMN_GAP));

    let layout = TableFooterLayout::new(inner, entry_count);
    frame.render_widget(
        Table::new([language_table::lang_header_row()], widths).column_spacing(LANG_COLUMN_GAP),
        layout.header,
    );

    let mut rows = language_table::build_lang_rows(
        &pane.viewport,
        &entries,
        name_width,
        pane_focus_state,
        mode,
    );
    match layout.footer {
        TableFooterPlacement::Inline => rows.push(language_table::lang_footer_row(stats)),
        TableFooterPlacement::Pinned(area) => frame.render_widget(
            Table::new([language_table::lang_footer_row(stats)], widths)
                .column_spacing(LANG_COLUMN_GAP),
            area,
        ),
    }

    pane.viewport.set_len(entry_count);
    pane.viewport.set_content_area(layout.body);
    pane.viewport
        .set_viewport_rows(usize::from(layout.body.height));
    render_lang_table(frame, pane, rows, widths, layout.body, mode);

    pane_frame_chrome
        .labels
        .extend(tui_pane::overflow_affordance_label(
            area,
            pane.viewport.overflow(),
            Style::default().fg(label_color()),
        ));

    pane_frame_chrome
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::project::LanguageStats;
    use crate::project::ProjectLanguageScan;
    use crate::tui::panes::PaneId;
    use crate::tui::test_support;

    #[test]
    fn empty_scan_clears_old_rows() -> anyhow::Result<()> {
        let mut app = test_support::project_app();
        app.panes.lang.viewport.set_len(3);
        app.project_list
            .at_path_mut(Path::new(test_support::PROJECT_PATH))
            .expect_found("the fixture project")
            .language_stats = ProjectLanguageScan::Collected(LanguageStats {
            entries: Vec::new(),
        });
        let buffer = test_support::draw_pane(&mut app, PaneId::Lang, 50)?;
        test_support::position(&buffer, "No source files detected")?;
        assert_eq!(app.panes.lang.viewport.len(), 0);
        Ok(())
    }
}
