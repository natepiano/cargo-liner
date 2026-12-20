//! Count Python line boundaries for the blob reader and the ledger extension.

use crate::unicode_tables::LINE_BOUNDARIES;

/// The line end that Python reads as one boundary, though both characters are boundaries.
const CARRIAGE_RETURN_LINE_FEED: [char; 2] = ['\r', '\n'];

fn boundary(character: char) -> bool {
    let code = u32::from(character);
    LINE_BOUNDARIES
        .iter()
        .any(|&(start, end)| (start..=end).contains(&code))
}

/// Python `len(text.replace("\r\n", "\n").replace("\r", "\n").splitlines())`.
pub(super) fn line_count(text: &[char]) -> usize {
    let boundaries = text
        .iter()
        .filter(|&&character| boundary(character))
        .count();
    let carriage_return_pairs = text
        .windows(CARRIAGE_RETURN_LINE_FEED.len())
        .filter(|pair| *pair == CARRIAGE_RETURN_LINE_FEED)
        .count();
    let unended_last_line = text.last().is_some_and(|&character| !boundary(character));
    boundaries - carriage_return_pairs + usize::from(unended_last_line)
}
