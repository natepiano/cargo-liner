use super::ColumnSpec;
use crate::text_alignment;

/// The rule for sizing a column.
#[derive(Clone, Copy)]
pub enum ColumnWidth {
    /// Use a fixed width in terminal cells.
    Fixed(usize),
    /// Fit the content and keep at least the minimum width.
    Fit {
        /// The minimum width in terminal cells.
        min: usize,
    },
}

/// The position of the text within a column.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Align {
    /// Pad the right side.
    Left,
    /// Pad the left side.
    Right,
    /// Pad both sides.
    Center,
}

impl Align {
    /// Pad text to the target display width.
    #[must_use]
    pub fn pad(self, text: &str, width: usize) -> String {
        match self {
            Self::Left => text_alignment::pad_right(text, width),
            Self::Right => text_alignment::pad_left(text, width),
            Self::Center => text_alignment::pad_center(text, width),
        }
    }
}

/// The visibility of the header.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HeaderMode {
    /// Show the header label.
    Standard,
    /// Leave the header empty.
    Hidden,
}

/// The width, alignment, spacing, and heading of a column.
#[derive(Clone, Copy)]
pub struct ColumnDef {
    /// List the header labels in ascending width order.
    pub header_levels: &'static [&'static str],
    /// The rule for sizing the column.
    pub width:         ColumnWidth,
    /// The default text alignment.
    pub align:         Align,
    /// The space before the column in terminal cells.
    pub gap:           usize,
    /// The visibility of the header.
    pub header_mode:   HeaderMode,
}

impl ColumnDef {
    /// Get the shortest header label.
    #[must_use]
    pub fn header_min(&self) -> &'static str { self.header_levels.first().copied().unwrap_or("") }

    /// Get the longest label that fits `width`.
    /// Use the shortest label if none fit.
    #[must_use]
    pub fn header_for_width(&self, width: usize) -> &'static str {
        self.header_levels
            .iter()
            .rev()
            .copied()
            .find(|label| text_alignment::display_width(label) <= width)
            .unwrap_or_else(|| self.header_min())
    }

    /// Get the initial column width, excluding the leading gap.
    #[must_use]
    pub fn seed_width(&self) -> usize {
        let base = match self.width {
            ColumnWidth::Fixed(width) | ColumnWidth::Fit { min: width } => width,
        };
        if matches!(self.width, ColumnWidth::Fit { .. }) && self.header_mode == HeaderMode::Standard
        {
            base.max(text_alignment::display_width(self.header_min()))
        } else {
            base
        }
    }

    /// Get the width with the leading gap. A hidden column uses no cells.
    #[must_use]
    pub const fn rendered_width(&self, width: usize) -> usize {
        if width == 0 {
            0
        } else {
            width.saturating_add(self.gap)
        }
    }

    /// Sum the rendered widths of the columns, including their leading gaps.
    #[must_use]
    pub fn total_rendered_width<const N: usize>(columns: &[Self; N], widths: &[usize; N]) -> usize {
        columns
            .iter()
            .zip(widths)
            .map(|(column, &width)| column.rendered_width(width))
            .sum()
    }

    /// Format a heading in its column, including its leading gap.
    #[must_use]
    pub fn header_text(&self, slot_width: usize) -> String {
        match self.header_mode {
            HeaderMode::Standard => {
                let gap = self.gap.min(slot_width);
                let content_width = slot_width.saturating_sub(gap);
                let header = self.header_for_width(content_width);
                let padded = self.align.pad(header, content_width);
                format!("{}{padded}", " ".repeat(gap))
            },
            HeaderMode::Hidden => " ".repeat(slot_width),
        }
    }
}

impl From<&ColumnDef> for ColumnSpec {
    fn from(definition: &ColumnDef) -> Self {
        let seed = u16::try_from(definition.seed_width()).unwrap_or(u16::MAX);
        match definition.width {
            ColumnWidth::Fixed(_) => Self::fixed(seed),
            ColumnWidth::Fit { .. } => Self::fit(seed),
        }
    }
}
