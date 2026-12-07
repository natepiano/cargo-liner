use ratatui::layout::Rect;

/// Place the footer after the table rows or pin it below the table.
pub enum TableFooterPlacement {
    /// Place the footer after the last selectable row.
    Inline,
    /// Pin the footer to a rectangle below the table body.
    Pinned(Rect),
}

/// Divide a table area into its header, body, and footer.
pub struct TableFooterLayout {
    /// The first row of the table.
    pub header: Rect,
    /// The area for the table rows and any inline footer.
    pub body:   Rect,
    /// The placement of the footer.
    pub footer: TableFooterPlacement,
}

impl TableFooterLayout {
    /// Calculate the layout for an inner area with space for at least two rows.
    #[must_use]
    pub fn new(inner: Rect, selectable_rows: usize) -> Self {
        let header = Rect::new(inner.x, inner.y, inner.width, 1);
        let available_rows = inner.height.saturating_sub(1);
        let rows_needed = u16::try_from(selectable_rows + 1).unwrap_or(u16::MAX);
        let (body_height, footer) = if rows_needed > available_rows {
            let footer = Rect::new(inner.x, inner.y + available_rows, inner.width, 1);
            (
                inner.height.saturating_sub(2),
                TableFooterPlacement::Pinned(footer),
            )
        } else {
            (available_rows, TableFooterPlacement::Inline)
        };
        let body = Rect::new(inner.x, inner.y + 1, inner.width, body_height);
        Self {
            header,
            body,
            footer,
        }
    }
}
