use ratatui::style::Style;

use crate::table_cell::StyledSegment;

/// The style to use for a group of characters.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShimmerInk {
    Base,
    Accent,
}

impl ShimmerInk {
    const fn style(self, base: Style, accent: Style) -> Style {
        match self {
            Self::Base => base,
            Self::Accent => accent,
        }
    }
}

/// Apply the accent style to a window that can wrap at the end of the text.
#[must_use]
pub fn build_shimmer_segments(
    text: &str,
    base_style: Style,
    accent_style: Style,
    head: usize,
    window_len: usize,
) -> Vec<StyledSegment> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() || window_len == 0 {
        return vec![StyledSegment {
            text:  text.to_string(),
            style: base_style,
        }];
    }
    let len = chars.len();
    let head = head % len;
    let window_len = window_len.min(len);
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut ink = ShimmerInk::Base;

    for (index, ch) in chars.iter().enumerate() {
        let next_ink = if (index + len - head) % len < window_len {
            ShimmerInk::Accent
        } else {
            ShimmerInk::Base
        };
        if current.is_empty() {
            ink = next_ink;
        } else if next_ink != ink {
            segments.push(StyledSegment {
                text:  std::mem::take(&mut current),
                style: ink.style(base_style, accent_style),
            });
            ink = next_ink;
        }
        current.push(*ch);
    }

    if !current.is_empty() {
        segments.push(StyledSegment {
            text:  current,
            style: ink.style(base_style, accent_style),
        });
    }

    segments
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;
    use ratatui::style::Style;

    use super::build_shimmer_segments;

    #[test]
    fn shimmer_ink_preserves_base_accent_and_empty_output() {
        let base = Style::default();
        let accent = Style::default().fg(Color::Cyan);
        for (name, window, expected_text, expected_style) in [
            ("abcd", 0, "abcd", base),
            ("abcd", 4, "abcd", accent),
            ("", 2, "", base),
        ] {
            let segments = build_shimmer_segments(name, base, accent, 0, window);
            assert_eq!(segments.len(), 1);
            assert_eq!(segments[0].text, expected_text);
            assert_eq!(segments[0].style, expected_style);
        }
    }

    #[test]
    fn build_shimmer_segments_wraps_around_name_end() {
        let segments = build_shimmer_segments(
            "abcd",
            Style::default(),
            Style::default().fg(Color::Cyan),
            3,
            2,
        );

        let actual: Vec<_> = segments
            .iter()
            .map(|segment| (segment.text.as_str(), segment.style.fg))
            .collect();
        assert_eq!(
            actual,
            vec![
                ("a", Some(Color::Cyan)),
                ("bc", None),
                ("d", Some(Color::Cyan)),
            ]
        );
    }
}
