use unicode_width::UnicodeWidthStr;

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

/// Add spaces on both sides to center the text.
#[must_use]
pub fn pad_center(text: &str, target: usize) -> String {
    let width = display_width(text);
    let total_pad = target.saturating_sub(width);
    let left = total_pad / 2;
    let right = total_pad - left;
    format!("{}{text}{}", " ".repeat(left), " ".repeat(right))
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
