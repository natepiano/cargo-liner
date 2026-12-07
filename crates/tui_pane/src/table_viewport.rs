use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::Table;
use ratatui::widgets::TableState;

use crate::Viewport;

/// Render a table with the selection and scroll offset from `viewport`.
pub fn render_viewport_table(
    frame: &mut Frame<'_>,
    table: Table<'_>,
    area: Rect,
    viewport: &mut Viewport,
) {
    let mut state = TableState::default().with_selected(Some(viewport.pos()));
    *state.offset_mut() = viewport.scroll_offset();
    frame.render_stateful_widget(table, area, &mut state);
    viewport.set_scroll_offset(state.offset());
}
