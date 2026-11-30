//! The files of the ticket's base commit, as Python `RevisionTree` reads them.

use std::rc::Rc;

use super::PhaseDataFailure;
use crate::finding_source::EntryKind;
use crate::finding_source::FindingSource;
use crate::finding_source::TreeBlobs;
use crate::finding_source::TreeEntries;
use crate::tip_view::join_repo;

/// The tree of one commit.
pub(super) struct BaseTree<'a> {
    commit:  &'a str,
    entries: Rc<TreeEntries>,
}

impl<'a> BaseTree<'a> {
    pub(super) fn read(
        source: &mut FindingSource<'_>,
        commit: &'a str,
    ) -> Result<Self, PhaseDataFailure> {
        match source.tree(commit)? {
            TreeBlobs::Listed(entries) => Ok(Self {
                commit,
                entries: Rc::clone(entries),
            }),
            TreeBlobs::Undecodable(_) => Err(PhaseDataFailure::UndecodableTree(commit.to_owned())),
        }
    }

    /// Whether `git ls-tree -r` lists the path: a file or a submodule.
    pub(super) fn contains(&self, path: &str) -> bool {
        self.entries
            .get(path)
            .is_some_and(|entry| entry.kind != EntryKind::Directory)
    }

    /// Whether `git ls-tree` lists the path at its depth: a file, a submodule or a folder.
    pub(super) fn has_entry(&self, path: &str) -> bool { self.entries.contains_key(path) }

    /// Each path that `git ls-tree -r` lists.
    pub(super) fn paths(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.kind != EntryKind::Directory)
            .map(|(path, _)| path.as_str())
    }

    /// The nearest folder above the path that holds a `Cargo.toml`, or `.`.
    pub(super) fn crate_of<'path>(&self, path: &'path str) -> &'path str {
        let mut folder = path;
        while let Some((parent, _)) = folder.rsplit_once('/') {
            if self.contains(&join_repo(parent, "Cargo.toml")) {
                return parent;
            }
            folder = parent;
        }
        "."
    }

    /// The file text with universal newlines, as Python reads `git show` output.
    pub(super) fn text(
        &self,
        source: &mut FindingSource<'_>,
        path: &str,
    ) -> Result<String, PhaseDataFailure> {
        let entry = self
            .entries
            .get(path)
            .filter(|entry| entry.kind == EntryKind::Blob)
            .ok_or_else(|| PhaseDataFailure::MissingFile {
                commit: self.commit.to_owned(),
                path:   path.to_owned(),
            })?;
        Ok(source
            .text(&entry.object)?
            .replace("\r\n", "\n")
            .replace('\r', "\n"))
    }
}
