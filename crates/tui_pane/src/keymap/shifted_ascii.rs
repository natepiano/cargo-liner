use crossterm::event::KeyCode;
use crossterm::event::KeyModifiers;

/// Convert Shift-modified ASCII punctuation to its resulting character.
/// Remove Shift from the returned punctuation event.
///
/// CSI-u can report the base character with Shift or the resulting character with Shift.
/// Keep Shift on Space so keymaps can distinguish Shift+Space from Space.
#[must_use]
pub fn canonical_shifted_ascii(code: KeyCode, mods: KeyModifiers) -> (KeyCode, KeyModifiers) {
    if !mods.contains(KeyModifiers::SHIFT) {
        return (code, mods);
    }
    let KeyCode::Char(character) = code else {
        return (code, mods);
    };
    let shifted = match character {
        '`' | '~' => '~',
        '1' | '!' => '!',
        '2' | '@' => '@',
        '3' | '#' => '#',
        '4' | '$' => '$',
        '5' | '%' => '%',
        '6' | '^' => '^',
        '7' | '&' => '&',
        '8' | '*' => '*',
        '9' | '(' => '(',
        '0' | ')' => ')',
        '-' | '_' => '_',
        '=' | '+' => '+',
        '[' | '{' => '{',
        ']' | '}' => '}',
        '\\' | '|' => '|',
        ';' | ':' => ':',
        '\'' | '"' => '"',
        ',' | '<' => '<',
        '.' | '>' => '>',
        '/' | '?' => '?',
        _ => return (code, mods),
    };
    (KeyCode::Char(shifted), mods - KeyModifiers::SHIFT)
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;
    use crossterm::event::KeyModifiers;

    use super::canonical_shifted_ascii;

    #[test]
    fn shifted_question_mark_matches_the_text_binding() {
        for character in ['/', '?'] {
            assert_eq!(
                canonical_shifted_ascii(KeyCode::Char(character), KeyModifiers::SHIFT),
                (KeyCode::Char('?'), KeyModifiers::NONE)
            );
        }
    }

    #[test]
    fn shifted_space_keeps_its_modifier() {
        assert_eq!(
            canonical_shifted_ascii(KeyCode::Char(' '), KeyModifiers::SHIFT),
            (KeyCode::Char(' '), KeyModifiers::SHIFT)
        );
    }
}
