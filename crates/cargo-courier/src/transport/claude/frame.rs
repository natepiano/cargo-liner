//! The one request that a Claude session accepts, and the check of its text.

use std::collections::HashMap;
use std::fmt::Debug;
use std::fmt::Formatter;
use std::fmt::Result as FmtResult;
use std::str::Utf8Error;
use std::sync::LazyLock;

use serde::Deserialize;
use serde::Deserializer;
use serde::de::IgnoredAny;

use super::constants::ATTRIBUTES;
use super::constants::CLOSERS;
use super::constants::ENVELOPE_CLOSE;
use super::constants::ENVELOPE_OPEN;
use super::constants::FOLDS;
use super::constants::GAPS;
use super::constants::MAX_FRAME_BYTES;
use super::constants::OPENERS;
use super::constants::TAG_NAMES;

static LETTERS: LazyLock<HashMap<char, &'static str>> = LazyLock::new(|| {
    FOLDS
        .iter()
        .flat_map(|(letters, characters)| characters.chars().map(move |c| (c, *letters)))
        .collect()
});

/// One checked request with the exact bytes that go to the session.
pub(super) struct Frame {
    bytes: Vec<u8>,
    /// The encoded text between the tags of the envelope.
    body:  String,
}

impl Frame {
    /// Accepts one optional `auth` row and then exactly one `user` row.
    pub(super) fn parse(bytes: &[u8], cap: usize) -> Result<Self, FrameError> {
        if bytes.len() > cap.min(MAX_FRAME_BYTES) {
            return Err(FrameError::TooLarge);
        }
        let text = str::from_utf8(bytes)?;
        let mut rows = text.strip_suffix('\n').unwrap_or(text).split('\n');
        let request = match (rows.next(), rows.next(), rows.next()) {
            (Some(request), None, None) => request,
            (Some(auth), Some(request), None) => {
                match row(auth)? {
                    Row::Auth { token } if !token.is_empty() => {},
                    Row::Auth { .. } | Row::User { .. } => return Err(FrameError::Rows),
                }
                request
            },
            _ => return Err(FrameError::Rows),
        };
        let Row::User {
            priority: Priority::Next,
            file_attachments: Attachments::Absent,
            message:
                UserMessage {
                    role: Role::User,
                    content,
                },
        } = row(request)?
        else {
            return Err(FrameError::Rows);
        };
        let body = envelope_body(&content).ok_or(FrameError::Envelope)?;
        Ok(Self {
            bytes: bytes.to_vec(),
            body:  body.to_owned(),
        })
    }

    /// Proves that the request holds this text and no other text.
    pub(super) fn carries(&self, text: &str) -> Result<(), FrameError> {
        if self.body == encode_body(text) {
            Ok(())
        } else {
            Err(FrameError::OtherText)
        }
    }

    pub(super) fn bytes(&self) -> &[u8] { &self.bytes }
}

/// Shows no content, because `bytes` can hold the token of the `auth` row.
impl Debug for Frame {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        write!(formatter, "Frame({} bytes)", self.bytes.len())
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum FrameError {
    #[error("the request is too large")]
    TooLarge,
    #[error("the request is not UTF-8")]
    Encoding(#[from] Utf8Error),
    /// The error of `serde_json` is not kept, because its text can show a part of the `auth` row.
    #[error("a row of the request is not in the known form")]
    Row,
    #[error("the request is not one user row with an optional auth row")]
    Rows,
    #[error("the text of the request has no valid envelope")]
    Envelope,
    #[error("the request holds different text")]
    OtherText,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Row {
    Auth {
        token: String,
    },
    User {
        priority:         Priority,
        #[serde(default)]
        file_attachments: Attachments,
        message:          UserMessage,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Priority {
    Next,
}

#[derive(Deserialize)]
struct UserMessage {
    role:    Role,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    User,
}

/// Whether the row names the field. The value has no effect, so `null` is also `Present`.
#[derive(Default)]
enum Attachments {
    #[default]
    Absent,
    Present,
}

impl<'de> Deserialize<'de> for Attachments {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        IgnoredAny::deserialize(deserializer).map(|_| Self::Present)
    }
}

fn row(text: &str) -> Result<Row, FrameError> {
    serde_json::from_str(text).map_err(|_| FrameError::Row)
}

fn envelope_body(content: &str) -> Option<&str> {
    let mut rest = content.strip_prefix(ENVELOPE_OPEN)?;
    for attribute in ATTRIBUTES {
        let value = rest
            .strip_prefix(' ')
            .and_then(|rest| rest.strip_prefix(attribute))
            .and_then(|rest| rest.strip_prefix("=\""));
        if let Some(value) = value {
            let (value, after) = value.split_once('"')?;
            if value.is_empty() || value.contains(['<', '>', '\r', '\n']) {
                return None;
            }
            rest = after;
        }
    }
    rest.strip_prefix(">\n")?.strip_suffix(ENVELOPE_CLOSE)
}

/// Escapes each bracket that Claude reads as the start of a message tag.
///
/// Claude has a second pass for the closing tag of the envelope. This pass finds each of
/// those tags also, so the second pass has no work.
pub(super) fn encode_body(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, opener) in text.match_indices(|c| OPENERS.contains(c)) {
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
    text.chars().flat_map(|c| {
        let letters = LETTERS.get(&c).copied();
        letters
            .unwrap_or_default()
            .chars()
            .map(Symbol::LookAlike)
            .chain(letters.is_none().then_some(Symbol::Plain(c)))
    })
}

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
            Self::Plain(c) => c.eq_ignore_ascii_case(&letter) || (letter == '-' && c == '_'),
            Self::LookAlike(c) => c == letter,
        }
    }

    fn is_gap(self) -> bool {
        matches!(self, Self::Plain(c) if GAPS.iter().any(|gap| gap.contains(&c)))
    }

    const fn continues_name(self) -> bool {
        matches!(
            self,
            Self::Plain('A'..='Z' | 'a'..='z' | '0'..='9' | '_' | '-')
        )
    }

    fn ends_search(self) -> bool {
        self.continues_name()
            || matches!(self, Self::Plain(c) if OPENERS.contains(c) || CLOSERS.contains(c))
    }
}
