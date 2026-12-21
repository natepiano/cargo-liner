//! Search all requested names in each regular file. Read equal blobs once.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::rc::Rc;

use regex::bytes::RegexSet;

use super::FootprintError;
use crate::facts;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::SearchFiles;
use crate::finding_source::TreeBlobs;
use crate::finding_source::TreeFile;
use crate::request::NameWordClass;
use crate::tip_view;

enum BlobMatches {
    Found(Vec<usize>),
    Missing,
}

pub(crate) struct NameSearch {
    patterns: RegexSet,
    class:    NameWordClass,
    words:    Vec<(String, SearchFiles)>,
    blobs:    HashMap<String, BlobMatches>,
}

impl NameSearch {
    pub(crate) fn new(
        words: Vec<(String, SearchFiles)>,
        class: NameWordClass,
    ) -> Result<Self, FootprintError> {
        let patterns = RegexSet::new(words.iter().map(|(name, _)| {
            format!(
                r"(?-u:(?:^|[^a-zA-Z0-9_]){}(?:$|[^a-zA-Z0-9_]))",
                regex::escape(name)
            )
        }))
        .map_err(FootprintError::MatchModulePath)?;
        Ok(Self {
            patterns,
            class,
            words,
            blobs: HashMap::new(),
        })
    }

    pub(crate) fn scan(
        &mut self,
        source: &mut FindingSource<'_>,
        commit: &str,
        mut record: impl FnMut(usize, &str, &str, &str),
    ) -> Result<(), FootprintError> {
        let TreeBlobs::Listed(entries) = source.tree(commit)? else {
            return Err(FindingSourceFailure::UndecodableSyncedTree(commit.to_owned()).into());
        };
        let entries = Rc::clone(entries);
        let markdown = self
            .words
            .iter()
            .any(|(_, files)| *files == SearchFiles::RustAndMarkdown);
        let mut missing = Vec::new();
        let mut found = vec![false; self.words.len()];
        for (path, entry) in entries.iter() {
            let rust = tip_view::is_rust_path(path);
            if !entry.is_regular_file() || !(rust || markdown && tip_view::is_markdown_path(path)) {
                continue;
            }
            let hits = match self.blobs.entry(entry.object.clone()) {
                Entry::Occupied(slot) => slot.into_mut(),
                Entry::Vacant(slot) => {
                    let result = match source.raw_file(commit, path) {
                        Ok(TreeFile::Bytes(bytes)) => {
                            let indices = match self.class {
                                NameWordClass::Ascii => {
                                    self.patterns.matches(bytes).into_iter().collect()
                                },
                                NameWordClass::PosixAlnum => {
                                    let names = facts::names(&String::from_utf8_lossy(bytes));
                                    self.words
                                        .iter()
                                        .enumerate()
                                        .filter_map(|(i, (name, _))| {
                                            names.contains(name).then_some(i)
                                        })
                                        .collect()
                                },
                            };
                            BlobMatches::Found(indices)
                        },
                        Ok(_) | Err(FindingSourceFailure::MissingBlob(_)) => BlobMatches::Missing,
                        Err(error) => return Err(error.into()),
                    };
                    slot.insert(result)
                },
            };
            match hits {
                BlobMatches::Missing => missing.push((rust, &entry.object)),
                BlobMatches::Found(indices) => {
                    for &index in indices.iter() {
                        let (word, files) = &self.words[index];
                        if rust || *files == SearchFiles::RustAndMarkdown {
                            found[index] = true;
                            record(index, word, path, &entry.object);
                        }
                    }
                },
            }
        }
        let absent = self
            .words
            .iter()
            .zip(found)
            .filter_map(|((_, files), hit)| (!hit).then_some(*files))
            .collect::<Vec<_>>();
        if !absent.is_empty()
            && let Some(blob) = missing
                .into_iter()
                .filter_map(|(rust, blob)| {
                    (rust || absent.contains(&SearchFiles::RustAndMarkdown)).then_some(blob)
                })
                .min()
        {
            return Err(FindingSourceFailure::MissingBlob(blob.clone()).into());
        }
        Ok(())
    }
}
