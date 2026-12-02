//! Cache the nonblank body lines of each declaration for body comparisons.

use std::cell::OnceCell;

use super::DeclarationFile;
use super::NormalizedSlice;
use crate::declarations::DeclaredItem;
use crate::declarations::ItemBody;
use crate::name_sites::BodyTokenState;
use crate::name_sites::BodyTokens;
use crate::source_lines;
use crate::source_sites;

/// The body of a declaration, read once for each item of a file.
pub(crate) enum ReadableBody {
    Lines(BodyLines),
    Unreadable,
}

pub(crate) struct BodyLines {
    /// The nonblank lines joined with line feeds, by character.
    pub(crate) source: Vec<char>,
    /// The nonblank lines; none holds a line feed.
    pub(crate) lines:  Vec<String>,
}

impl BodyLines {
    pub(crate) const fn count(&self) -> usize { self.lines.len() }
}

static UNREADABLE: ReadableBody = ReadableBody::Unreadable;

impl DeclarationFile {
    /// The nonblank body lines of `item`. A search reads the same bodies for many findings.
    pub(crate) fn readable_body(&self, item: &DeclaredItem) -> &ReadableBody {
        let Some(index) = self.item_index(item) else {
            return &UNREADABLE;
        };
        let bodies = self
            .readable_bodies
            .get_or_init(|| self.items().iter().map(|_| OnceCell::new()).collect());
        bodies[index].get_or_init(|| self.read_body(item))
    }

    fn read_body(&self, item: &DeclaredItem) -> ReadableBody {
        let ItemBody::Braced(body) = self.body(item) else {
            return ReadableBody::Unreadable;
        };
        let facts = self.body_facts();
        let tokens = match &facts.tokens {
            BodyTokens::State(BodyTokenState::Unreadable) => return ReadableBody::Unreadable,
            BodyTokens::State(BodyTokenState::Original) => self.tokens(),
            BodyTokens::Tokens(tokens) => tokens,
        };
        let (Some(open), Some(close)) = (tokens.get(body.open), tokens.get(body.close)) else {
            return ReadableBody::Unreadable;
        };
        let start = open.start + open.value.chars().count();
        let NormalizedSlice::Text(body_text) = self.normalized_slice(start..close.start) else {
            return ReadableBody::Unreadable;
        };
        let lines: Vec<String> = source_lines::split_lines(body_text)
            .map(|line| line.strip_suffix('\n').unwrap_or(line))
            .filter(|line| !source_sites::trim(line).is_empty())
            .map(str::to_owned)
            .collect();
        ReadableBody::Lines(BodyLines {
            source: lines.join("\n").chars().collect(),
            lines,
        })
    }
}
