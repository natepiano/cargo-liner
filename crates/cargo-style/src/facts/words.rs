//! Read ASCII words from Git blobs.

use std::collections::BTreeSet;

/// ASCII words remain readable when other bytes are not UTF-8.
pub(crate) fn ascii_words(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
        .filter(|word| !word.is_empty())
}

pub(crate) fn ascii_names(data: &[u8]) -> BTreeSet<String> {
    ascii_words(data)
        .map(|word| String::from_utf8_lossy(word).into_owned())
        .collect()
}
