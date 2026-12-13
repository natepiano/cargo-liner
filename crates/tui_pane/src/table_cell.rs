use std::borrow::Cow;

use ratatui::style::Style;
use ratatui::text::Span;

use crate::layout::Align;

/// Text that uses one style within a styled cell.
#[derive(Clone, PartialEq, Eq)]
pub struct StyledSegment {
    /// The text with a single style.
    pub text:  String,
    /// The style for the text.
    pub style: Style,
}

impl StyledSegment {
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
