use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::label_color;

/// Align the label on the left without a colon. Align the text on the right in `value_color`.
#[must_use]
pub fn value_line(
    label: &str,
    value_text: String,
    value_color: Color,
    width: u16,
) -> Line<'static> {
    value_span_line(
        label,
        Span::styled(value_text, Style::default().fg(value_color)),
        width,
    )
}

/// Align a label and a styled span at opposite ends of a line with one space on each side.
#[must_use]
pub fn value_span_line(label: &str, value: Span<'static>, width: u16) -> Line<'static> {
    let space_count = usize::from(width)
        .saturating_sub(label.len().saturating_add(value.width()).saturating_add(2));
    Line::from(vec![
        Span::raw(" "),
        Span::styled(label.to_string(), Style::default().fg(label_color())),
        Span::raw(" ".repeat(space_count)),
        value,
        Span::raw(" "),
    ])
}

/// Measure the width of text in terminal cells.
#[must_use]
pub fn display_width(text: &str) -> usize { UnicodeWidthStr::width(text) }

/// Add trailing spaces to reach the target display width.
#[must_use]
pub fn pad_right(text: &str, target: usize) -> String {
    let width = display_width(text);
    let pad = target.saturating_sub(width);
    format!("{text}{}", " ".repeat(pad))
}

/// Add leading spaces to reach the target display width.
#[must_use]
pub fn pad_left(text: &str, target: usize) -> String {
    let width = display_width(text);
    let pad = target.saturating_sub(width);
    format!("{}{text}", " ".repeat(pad))
}

/// Keep as much leading indentation as fits with the remaining text.
#[must_use]
pub fn fit_leading_indent(text: &str, width: usize) -> String {
    let content = text.trim_start();
    let content_width = display_width(content);
    let indent = display_width(text) - content_width;
    let kept_indent = indent.min(width.saturating_sub(content_width));
    format!("{}{content}", " ".repeat(kept_indent))
}

/// Add spaces on both sides to center the text.
#[must_use]
pub fn pad_center(text: &str, target: usize) -> String {
    let width = display_width(text);
    let total_pad = target.saturating_sub(width);
    let left = total_pad / 2;
    let right = total_pad - left;
    format!("{}{text}{}", " ".repeat(left), " ".repeat(right))
}

/// Apply the strike style outside exempt spans and surrounding whitespace.
#[must_use]
pub fn cross_out_text(
    spans: Vec<Span<'static>>,
    exempt_indices: &[usize],
    strike: Style,
) -> Vec<Span<'static>> {
    spans
        .into_iter()
        .enumerate()
        .flat_map(|(index, span)| {
            if exempt_indices.contains(&index) {
                return vec![span];
            }
            let text = span.content.as_ref();
            let content = text.trim();
            if content.is_empty() {
                return vec![span];
            }
            let start = text.len() - text.trim_start().len();
            let end = start + content.len();
            vec![
                Span::styled(text[..start].to_string(), span.style),
                Span::styled(content.to_string(), span.style.patch(strike)),
                Span::styled(text[end..].to_string(), span.style),
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::display_width;
    use super::pad_center;
    use super::pad_left;
    use super::pad_right;

    #[test]
    fn emoji_display_widths() {
        assert_eq!(display_width("🌲"), 2);
        assert_eq!(display_width("🦀"), 2);
        assert_eq!(display_width("bevy_brp"), 8);
        assert_eq!(display_width("bevy_brp 🌲:2"), 13);

        let padded = pad_right("bevy_brp 🌲:2", 27);
        assert_eq!(display_width(&padded), 27, "padded display width");

        let padded_ascii = pad_right("bevy_brp", 27);
        assert_eq!(
            display_width(&padded_ascii),
            27,
            "ascii padded display width"
        );
        assert_eq!(pad_left("🌲", 5), "   🌲");
        assert_eq!(pad_center("🌲", 5), " 🌲  ");
    }
}
