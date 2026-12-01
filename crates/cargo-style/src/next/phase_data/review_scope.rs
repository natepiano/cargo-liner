//! Decide whether a proposal ticket's review may skip production code, as Python
//! `ticket_review_scope` does.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use serde::Serialize;

use super::PhaseDataFailure;
use super::base_tree::BaseTree;
use super::test_file;
use crate::finding_source::FindingSource;
use crate::ledger_read::held::HeldRow;
use crate::ledger_read::tickets::WidenedPath;
use crate::source_lines;
use crate::tip_view;
use crate::tokenizer;
use crate::tokenizer::TokenKind;
use crate::word_syntax;

/// The code that the ticket's review reads.
#[derive(Clone, Copy, Serialize)]
pub(super) enum ReviewScope {
    /// The review reads production code.
    #[serde(rename = "production")]
    Production,
    /// Every approved replacement leaves production text unchanged.
    #[serde(rename = "test-only")]
    TestOnly,
}

/// Test-only when each approved replacement is proved to leave the production text of its file
/// unchanged. A widened ticket, an unknown site and an unreadable file need a production review.
pub(super) fn review_scope(
    source: &mut FindingSource<'_>,
    tree: &BaseTree<'_>,
    findings: &[&HeldRow],
    widened: &[WidenedPath],
) -> Result<ReviewScope, PhaseDataFailure> {
    if findings.is_empty() || !widened.is_empty() {
        return Ok(ReviewScope::Production);
    }
    let paths: BTreeSet<&str> = findings
        .iter()
        .map(|finding| finding.path.as_str())
        .collect();
    for path in paths {
        if !tree.contains(path) || !tip_view::is_rust_path(path) {
            return Ok(ReviewScope::Production);
        }
        if test_file::test_file(source, tree, path)? {
            continue;
        }
        let original = tree.text(source, path)?;
        let mut edits: Vec<&HeldRow> = findings
            .iter()
            .copied()
            .filter(|finding| finding.path == path)
            .collect();
        edits.sort_by_key(|finding| Reverse(finding.line));
        let Some(changed) = apply(&original, &edits) else {
            return Ok(ReviewScope::Production);
        };
        match (production_text(&original), production_text(&changed)) {
            (Some(before), Some(after)) if before == after => {},
            _ => return Ok(ReviewScope::Production),
        }
    }
    Ok(ReviewScope::TestOnly)
}

/// The text after each replacement, from the last line up; none when a replacement does not
/// start on its line.
fn apply(original: &str, edits: &[&HeldRow]) -> Option<String> {
    let mut text = original.to_owned();
    for edit in edits {
        let lines: Vec<&str> = source_lines::split_lines(&text).collect();
        let line = edit
            .line
            .checked_sub(1)
            .and_then(|index| lines.get(index))?;
        if edit.before.is_empty() {
            return None;
        }
        let start: usize = lines[..edit.line - 1].iter().map(|line| line.len()).sum();
        let offset = start + text[start..].find(&edit.before)?;
        if offset >= start + line.len() {
            return None;
        }
        text.replace_range(offset..offset + edit.before.len(), &edit.after);
    }
    Some(text)
}

/// The text outside each `#[cfg(test)]` item, comments kept; none when a token is unknown.
fn production_text(text: &str) -> Option<String> {
    let characters: Vec<char> = text.chars().collect();
    let tokens = tokenizer::read_with_comments(&characters).tokens;
    if tokens.iter().any(|token| token.kind == TokenKind::Unknown) {
        return None;
    }
    let words: Vec<String> = tokens.iter().map(|token| token.value.clone()).collect();
    let mut kept = String::new();
    let mut cursor = 0;
    for (start, end) in word_syntax::cfg_test_items(&words) {
        if tokens[start].start >= cursor {
            kept.extend(&characters[cursor..tokens[start].start]);
            let last = &tokens[end - 1];
            cursor = last.start + last.value.chars().count();
        }
    }
    kept.extend(&characters[cursor..]);
    Some(kept)
}
