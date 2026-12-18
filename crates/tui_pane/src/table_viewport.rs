use ratatui::Frame;
use ratatui::layout::Constraint;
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

/// Cells of the fixed-width columns and of every gap between columns.
#[must_use]
pub fn fixed_columns_width(widths: &[Constraint], gap: u16) -> usize {
    widths
        .iter()
        .map(|constraint| match constraint {
            Constraint::Length(width) => usize::from(*width),
            _ => 0,
        })
        .sum::<usize>()
        + widths.len().saturating_sub(1) * usize::from(gap)
}

/// Count table rows with the header and footer. Limit the result to the terminal height range.
#[must_use]
pub fn table_height(rows: usize, header: u16, footer: u16) -> u16 {
    u16::try_from(rows)
        .unwrap_or(u16::MAX)
        .saturating_add(header)
        .saturating_add(footer)
}

/// Pair each visible data row with its rectangle after the table updates the scroll offset.
pub fn visible_table_rows(area: Rect, viewport: &Viewport) -> impl Iterator<Item = (usize, Rect)> {
    let offset = viewport.scroll_offset();
    (offset..viewport.len()).zip(area.rows())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_rows_exclude_the_inline_footer() {
        let mut viewport = Viewport::new();
        viewport.set_len(4);
        viewport.set_scroll_offset(2);
        assert_eq!(
            visible_table_rows(Rect::new(3, 5, 10, 3), &viewport).collect::<Vec<_>>(),
            [(2, Rect::new(3, 5, 10, 1)), (3, Rect::new(3, 6, 10, 1))]
        );
    }

    #[test]
    fn dimensions_include_gaps_and_saturate() {
        assert_eq!(table_height(usize::MAX, 1, 1), u16::MAX);
        assert_eq!(
            fixed_columns_width(&[Constraint::Length(3), Constraint::Min(1)], 2),
            5
        );
        assert_eq!(fixed_columns_width(&[], 2), 0);
    }
}
