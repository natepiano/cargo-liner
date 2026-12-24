//! The text of a message in the form that Claude writes between the tags of an envelope.

use std::collections::HashMap;
use std::sync::LazyLock;

use super::constants::CLOSERS;
use super::constants::FOLDS;
use super::constants::GAPS;
use super::constants::OPENERS;
use super::constants::TAG_NAMES;

static LETTERS: LazyLock<HashMap<char, &'static str>> = LazyLock::new(|| {
    FOLDS
        .iter()
        .flat_map(|(letters, characters)| {
            characters
                .chars()
                .map(move |character| (character, *letters))
        })
        .collect()
});

/// One character in the text that Claude reads to find a tag.
#[derive(Clone, Copy)]
enum Symbol {
    /// The character of the message.
    Plain(char),
    /// A letter of `FOLDS` in the place of a different character.
    LookAlike(char),
}

impl Symbol {
    const fn reads_as(self, letter: char) -> bool {
        match self {
            Self::Plain(plain) => {
                plain.eq_ignore_ascii_case(&letter) || (letter == '-' && plain == '_')
            },
            Self::LookAlike(look_alike) => look_alike == letter,
        }
    }

    fn is_gap(self) -> bool {
        matches!(self, Self::Plain(plain) if GAPS.iter().any(|gap| gap.contains(&plain)))
    }

    const fn continues_name(self) -> bool {
        matches!(
            self,
            Self::Plain('A'..='Z' | 'a'..='z' | '0'..='9' | '_' | '-')
        )
    }

    fn ends_search(self) -> bool {
        self.continues_name()
            || matches!(self, Self::Plain(plain) if OPENERS.contains(plain) || CLOSERS.contains(plain))
    }
}

/// Escapes each bracket that Claude reads as the start of a message tag.
///
/// Claude has a second pass for the closing tag of the envelope. This pass finds each of
/// those tags also, so the second pass has no work.
pub(super) fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, opener) in text.match_indices(|character| OPENERS.contains(character)) {
        let after = at + opener.len();
        if opens_tag(&text[after..]) {
            encoded.push_str(&text[copied..at]);
            encoded.push_str("<\\");
            copied = after;
        }
    }
    encoded.push_str(&text[copied..]);
    encoded
}

/// `rest` is the text after a bracket. Characters that are not part of a name can be
/// between the bracket and the tag name.
fn opens_tag(rest: &str) -> bool {
    if rest.starts_with('\\') {
        return false;
    }
    let mut symbols = symbols(rest);
    loop {
        if TAG_NAMES
            .iter()
            .any(|name| starts_with_name(symbols.clone(), name))
        {
            return true;
        }
        if symbols.next().is_none_or(Symbol::ends_search) {
            return false;
        }
    }
}

fn starts_with_name(mut symbols: impl Iterator<Item = Symbol>, name: &str) -> bool {
    let mut letters = name.chars();
    let first = symbols.next();
    letters
        .next()
        .is_some_and(|letter| first.is_some_and(|symbol| symbol.reads_as(letter)))
        && letters.all(|letter| {
            symbols
                .find(|symbol| !symbol.is_gap())
                .is_some_and(|symbol| symbol.reads_as(letter))
        })
        && !symbols.next().is_some_and(Symbol::continues_name)
}

fn symbols(text: &str) -> impl Iterator<Item = Symbol> + Clone {
    text.chars().flat_map(|character| {
        let letters = LETTERS.get(&character).copied();
        letters
            .unwrap_or_default()
            .chars()
            .map(Symbol::LookAlike)
            .chain(letters.is_none().then_some(Symbol::Plain(character)))
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use serde::Deserialize;

    use super::encode;
    use crate::transport::claude::fixture;

    /// Texts that the encoder of Claude escaped.
    const CASES: &str = include_str!("../../../tests/fixtures/claude_frame/cases.json");

    #[derive(Deserialize)]
    struct Recording {
        cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    struct Case {
        name:    String,
        text:    String,
        encoded: String,
    }

    #[test]
    fn each_recorded_text_has_the_encoding_of_claude() {
        let recording: Recording = serde_json::from_str(CASES).unwrap();
        assert!(!recording.cases.is_empty());
        for case in recording.cases {
            assert_eq!(encode(&case.text), case.encoded, "{}", case.name);
            let frame = fixture::frame(&case.encoded);
            assert!(frame.carries(&case.text).is_ok(), "{}", case.name);
        }
    }
}
