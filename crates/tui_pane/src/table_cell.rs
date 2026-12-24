use std::borrow::Cow;

use ratatui::style::Style;
use ratatui::text::Span;

use crate::layout::Align;
use crate::text_alignment;
use crate::wrap;

/// Text that uses one style within a styled cell.
#[derive(Clone, PartialEq, Eq)]
pub struct StyledSegment {
    /// The text with a single style.
    pub text:  String,
    /// The style for the text.
    pub style: Style,
}

impl StyledSegment {
    /// Return styled segments from the byte offset in the combined text.
    /// Skip empty suffixes and segments where the offset splits a UTF-8 character.
    pub fn suffix_segments(segments: &[Self], offset: usize) -> impl Iterator<Item = Self> + '_ {
        let mut byte_offset = 0;
        segments.iter().filter_map(move |segment| {
            let start = offset.saturating_sub(byte_offset).min(segment.text.len());
            byte_offset += segment.text.len();
            segment
                .text
                .get(start..)
                .filter(|text| !text.is_empty())
                .map(|text| Self {
                    text:  text.to_string(),
                    style: segment.style,
                })
        })
    }

    /// Return one span per segment within the byte and display width limits.
    /// Include empty spans and preserve the style of each segment.
    ///
    /// # Panics
    ///
    /// Panics if the byte limit is inside a UTF-8 character.
    pub fn prefix_spans(
        segments: &[Self],
        byte_limit: usize,
        width: usize,
    ) -> impl Iterator<Item = Span<'static>> + '_ {
        let mut byte_offset = 0;
        let mut remaining_width = width;
        segments.iter().map(move |segment| {
            let end = byte_limit
                .saturating_sub(byte_offset)
                .min(segment.text.len());
            let text = &segment.text[..end];
            let text = if text_alignment::display_width(text) <= remaining_width {
                text
            } else {
                wrap::split_at_cells(text, remaining_width).0
            };
            remaining_width = remaining_width.saturating_sub(text_alignment::display_width(text));
            byte_offset += segment.text.len();
            Span::styled(text.to_string(), segment.style)
        })
    }

    /// Return the style at the byte offset in the combined text.
    /// Use the fallback style when the offset is outside the text.
    #[must_use]
    pub fn style_at(segments: &[Self], offset: usize, fallback: Style) -> Style {
        segments
            .iter()
            .scan(0, |end, segment| {
                *end += segment.text.len();
                Some((*end, segment.style))
            })
            .find_map(|(end, style)| (end > offset).then_some(style))
            .unwrap_or(fallback)
    }

    /// Return styled spans from the byte offset in the combined text.
    ///
    /// # Panics
    ///
    /// Panics if the offset is inside a UTF-8 character.
    pub fn spans_from(
        segments: &[Self],
        offset: usize,
    ) -> impl Iterator<Item = Span<'static>> + '_ {
        let mut byte_offset = 0;
        segments.iter().filter_map(move |segment| {
            let start = offset.saturating_sub(byte_offset).min(segment.text.len());
            byte_offset += segment.text.len();
            if start < segment.text.len() {
                Some(Span::styled(
                    segment.text[start..].to_string(),
                    segment.style,
                ))
            } else {
                None
            }
        })
    }
}

/// The text that a cell displays.
#[derive(PartialEq, Eq)]
pub enum CellText {
    /// Use the base style for all the text.
    Plain(String),
    /// Use the style of each segment.
    Styled(Vec<StyledSegment>),
}

impl CellText {
    /// Get the cell text without styles.
    #[must_use]
    pub fn as_text(&self) -> Cow<'_, str> {
        match self {
            Self::Plain(text) => Cow::Borrowed(text),
            Self::Styled(segments) => Cow::Owned(
                segments
                    .iter()
                    .map(|segment| segment.text.as_str())
                    .collect(),
            ),
        }
    }
}

impl Default for CellText {
    fn default() -> Self { Self::Plain(String::new()) }
}

/// The alignment of a cell within its column.
#[derive(Default, PartialEq, Eq)]
pub enum CellAlignment {
    /// Use the column alignment.
    #[default]
    ColumnDefault,
    /// Use a different alignment for this cell.
    Override(Align),
}

impl CellAlignment {
    /// Get the cell alignment for a column with the given default.
    #[must_use]
    pub const fn resolve(&self, default: Align) -> Align {
        match self {
            Self::ColumnDefault => default,
            Self::Override(align) => *align,
        }
    }
}

/// The text and style of a cell suffix.
#[derive(Default, PartialEq, Eq)]
pub enum CellSuffix {
    /// Show no suffix.
    #[default]
    Absent,
    /// Use the base style for the suffix.
    InheritStyle(String),
    /// Use a separate style for the suffix.
    Styled {
        /// The suffix text.
        text:  String,
        /// The style for the suffix.
        style: Style,
    },
}

impl CellSuffix {
    /// Get the suffix text and its resolved style when a suffix is present.
    #[must_use]
    pub const fn styled_text(&self, base: Style) -> Option<(&str, Style)> {
        match self {
            Self::Absent => None,
            Self::InheritStyle(text) => Some((text.as_str(), base)),
            Self::Styled { text, style } => Some((text.as_str(), *style)),
        }
    }
}

/// The text, style, alignment, and suffix of a table cell.
#[derive(Default, PartialEq, Eq)]
pub struct CellContent {
    /// The body text.
    pub text:      CellText,
    /// The base style.
    pub style:     Style,
    /// The alignment of this cell.
    pub alignment: CellAlignment,
    /// The suffix after the body text.
    pub suffix:    CellSuffix,
}

impl CellContent {
    /// Return separate spans for the right-aligned text and the styled suffix.
    #[must_use]
    pub fn spans_with_suffix(
        &self,
        width: usize,
        gap: usize,
        truncate: impl FnOnce(&str, usize) -> String,
    ) -> Option<(Span<'static>, Span<'static>)> {
        let (suffix, suffix_style) = self.suffix.styled_text(self.style)?;
        let text_width = width.saturating_sub(text_alignment::display_width(suffix));
        let text = truncate(&self.text.as_text(), text_width);
        let padded = text_alignment::pad_left(&text, text_width);
        let gap = " ".repeat(gap);
        Some((
            Span::styled(format!("{gap}{padded}"), self.style),
            Span::styled(suffix.to_string(), suffix_style),
        ))
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;
    use ratatui::style::Style;
    use ratatui::text::Span;

    use super::StyledSegment;

    #[test]
    fn suffix_skips_an_offset_inside_a_character_and_empty_segments() {
        let style = Style::new().fg(Color::Blue);
        let tail = StyledSegment {
            text: "tail".to_string(),
            style,
        };
        let segments = [
            StyledSegment {
                text:  "éx".to_string(),
                style: Style::new(),
            },
            StyledSegment {
                text:  String::new(),
                style: Style::new(),
            },
            tail.clone(),
        ];

        assert!(StyledSegment::suffix_segments(&segments, 1).eq([tail]));
    }

    #[test]
    fn prefix_preserves_graphemes_and_empty_spans() {
        let style = Style::new().fg(Color::Blue);
        let segments = [
            StyledSegment {
                text:  "e\u{301}x".to_string(),
                style: Style::new(),
            },
            StyledSegment {
                text: "tail".to_string(),
                style,
            },
        ];

        assert_eq!(
            StyledSegment::prefix_spans(&segments, 4, 1).collect::<Vec<_>>(),
            [Span::raw("e\u{301}"), Span::styled("", style)],
        );
    }
}
