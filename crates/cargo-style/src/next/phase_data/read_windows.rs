//! Balance a read ticket's line ranges, as Python `read_windows` does.

use serde::Serialize;

use super::constants::READ_WINDOW_LINES;
use crate::constants::CFG_TEST_WORDS;
use crate::source_lines;
use crate::tokenizer;
use crate::tokenizer::TokenKind;
use crate::word_syntax;

/// One range of lines that a reader reads at once, from 1 and inclusive.
#[derive(Serialize)]
pub(super) struct ReadWindow {
    start: usize,
    end:   usize,
}

/// The windows of a file. The first top-level `#[cfg(test)] mod` splits the file once, and each
/// part splits into windows of at most `READ_WINDOW_LINES` lines; the first windows take one extra
/// line.
pub(super) fn read_windows(text: &str) -> Vec<ReadWindow> {
    let characters: Vec<char> = text.chars().collect();
    let lines = source_lines::split_lines(text).count();
    let mut cuts = vec![0, lines];
    if let Some(cut) = test_module_line(&characters) {
        cuts.insert(1, cut);
    }
    let mut windows = Vec::new();
    for part in cuts.windows(2) {
        let mut start = part[0];
        let length = part[1] - start;
        let count = length.div_ceil(READ_WINDOW_LINES);
        if count == 0 {
            continue;
        }
        let (size, extra) = (length / count, length % count);
        for index in 0..count {
            let finish = start + size + usize::from(index < extra);
            windows.push(ReadWindow {
                start: start + 1,
                end:   finish,
            });
            start = finish;
        }
    }
    windows
}

/// The newline count before the first top-level `#[cfg(test)]` that a `mod` follows, when it is
/// not zero.
fn test_module_line(characters: &[char]) -> Option<usize> {
    let mut resume = 0;
    for line_start in line_starts(characters) {
        if line_start < resume {
            continue;
        }
        let Some(end) = cfg_test_attribute(characters, line_start) else {
            continue;
        };
        resume = end;
        let prefix = tokenizer::read_with_comments(&characters[..line_start]).tokens;
        let opened = prefix
            .iter()
            .filter(|token| matches!(token.value.as_str(), "{" | "(" | "["))
            .count();
        let closed = prefix
            .iter()
            .filter(|token| matches!(token.value.as_str(), "}" | ")" | "]"))
            .count();
        if opened != closed || prefix.iter().any(|token| token.kind == TokenKind::Unknown) {
            continue;
        }
        let following: Vec<String> = tokenizer::read_with_comments(&characters[end..])
            .tokens
            .into_iter()
            .map(|token| token.value)
            .collect();
        if word_syntax::word(&following, item_keyword(&following)) != "mod" {
            continue;
        }
        let cut = characters[..line_start]
            .iter()
            .filter(|&&character| character == '\n')
            .count();
        return (cut > 0).then_some(cut);
    }
    None
}

/// The start of each line: the text start and each position after a newline.
fn line_starts(characters: &[char]) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0).chain(
        characters
            .iter()
            .enumerate()
            .filter(|&(_, &character)| character == '\n')
            .map(|(index, _)| index + 1),
    )
}

/// The end of a `#[cfg(test)]` attribute that starts the line, with Python `\s` spaces inside it.
fn cfg_test_attribute(characters: &[char], line_start: usize) -> Option<usize> {
    let mut cursor = line_start;
    while matches!(characters.get(cursor), Some(' ' | '\t')) {
        cursor += 1;
    }
    for (index, part) in CFG_TEST_WORDS.iter().enumerate() {
        if index > 0 {
            while characters
                .get(cursor)
                .is_some_and(|&character| tokenizer::python_space(character))
            {
                cursor += 1;
            }
        }
        for expected in part.chars() {
            if characters.get(cursor) != Some(&expected) {
                return None;
            }
            cursor += 1;
        }
    }
    Some(cursor)
}

/// The word after the item's attributes and its `pub(...)` visibility.
fn item_keyword(words: &[String]) -> usize {
    let mut cursor = 0;
    while word_syntax::word(words, cursor) == "#" && word_syntax::word(words, cursor + 1) == "[" {
        cursor = after_group(words, cursor + 2, "[", "]");
    }
    if word_syntax::word(words, cursor) == "pub" {
        cursor += 1;
        if word_syntax::word(words, cursor) == "(" {
            cursor = after_group(words, cursor + 1, "(", ")");
        }
    }
    cursor
}

/// The word after the closer of a group whose opener ends just before cursor.
fn after_group(words: &[String], mut cursor: usize, opener: &str, closer: &str) -> usize {
    let mut depth = 1_usize;
    while cursor < words.len() && depth > 0 {
        if words[cursor] == opener {
            depth += 1;
        } else if words[cursor] == closer {
            depth -= 1;
        }
        cursor += 1;
    }
    cursor
}
