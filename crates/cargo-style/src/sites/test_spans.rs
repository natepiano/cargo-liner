//! Find test code by file path or by closed bodies after test attributes.

use std::ops::RangeInclusive;

use super::constants::CFG_TEST;
use super::item_scan::BodyClose;
use super::item_scan::FollowingBody;
use super::item_scan::ItemScanner;
use super::item_scan::Position;
use crate::constants::CFG_TEST_WORDS;
use crate::tokenizer;
use crate::word_syntax;

pub(super) enum TestSpans {
    WholeFile,
    Inline(Vec<RangeInclusive<usize>>),
}

impl TestSpans {
    pub(super) fn inline(scanner: &ItemScanner, lines: &[&str]) -> Self {
        Self::Inline(
            lines
                .iter()
                .enumerate()
                .filter_map(|(line, text)| {
                    let column = text.find(CFG_TEST)? + CFG_TEST.len();
                    let start = Position { line, column };
                    let FollowingBody::Present(BodyClose::ClosedAt(close)) =
                        scanner.body_after(lines, start)
                    else {
                        return None;
                    };
                    Some(line + 1..=close.line + 1)
                })
                .collect(),
        )
    }

    pub(super) fn contains(&self, line: usize) -> bool {
        match self {
            Self::WholeFile => true,
            Self::Inline(spans) => spans.iter().any(|span| span.contains(&line)),
        }
    }
}

pub(super) fn is_test_file(path: &str) -> bool { !matches!(test_path(path), TestPath::Production) }

enum TestPath {
    TestFile,
    SuffixOnly,
    Production,
}

fn test_path(path: &str) -> TestPath {
    if path == "tests.rs"
        || path.ends_with("/tests.rs")
        || path.starts_with("tests/")
        || path.contains("/tests/")
    {
        TestPath::TestFile
    } else if path.ends_with("tests.rs") {
        TestPath::SuffixOnly
    } else {
        TestPath::Production
    }
}

pub(crate) fn unoccupied_test_region(
    path: &str,
    text: &str,
    line: usize,
    occupied: &[usize],
) -> bool {
    if line == 0 || occupied.contains(&0) {
        return false;
    }
    if matches!(test_path(path), TestPath::TestFile) {
        return occupied.is_empty();
    }
    let spans = test_item_lines(text);
    spans
        .iter()
        .any(|span| span.contains(&line) && !occupied.iter().any(|other| span.contains(other)))
}

fn test_item_lines(text: &str) -> Vec<RangeInclusive<usize>> {
    let tokens = tokenizer::read_with_comments(&text.chars().collect::<Vec<_>>()).tokens;
    let words = word_syntax::plain_words(&tokens);
    let ends = word_syntax::delimiter_ends(&words);
    let starts = word_syntax::code_item_starts(&words);
    let mut attributes = word_syntax::attribute_spans(&words)
        .into_iter()
        .filter(|&(start, _)| word_syntax::word(&words, start + 1) != "!")
        .peekable();
    let mut ranges = Vec::new();
    while let Some((start, mut cursor)) = attributes.next() {
        let mut cfg_test = words[start..cursor] == CFG_TEST_WORDS;
        while let Some(&(next, end)) = attributes.peek().filter(|&&(next, _)| next == cursor) {
            cfg_test |= words[next..end] == CFG_TEST_WORDS;
            cursor = end;
            let _ = attributes.next();
        }
        if !cfg_test || !starts.contains(&start) {
            continue;
        }
        let end = loop {
            match word_syntax::word(&words, cursor) {
                ";" => break Some(cursor),
                "{" => break ends.get(&cursor).copied(),
                "" | ")" | "]" | "}" => break None,
                "(" | "[" => cursor = ends.get(&cursor).map_or(words.len(), |end| end + 1),
                _ => cursor += 1,
            }
        };
        if let Some(end) = end {
            ranges.push(tokens[start].line..=tokens[end].line);
        }
    }
    ranges
}
