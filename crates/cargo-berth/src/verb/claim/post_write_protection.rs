//! Protection for free paths after a write.

use std::collections::HashMap;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;

use crate::drift::WorkingTreeFingerprint;
use crate::ids::ReservationScopePath;
use crate::ledger::ReservationScope;
use crate::scope::PathCase;

/// The protection decision for a free path after a write.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum FreePathDecision {
    Protect,
    Vanished,
}

/// Decides whether a free path needs protection after a write.
/// Only a path that Git listed solely as untracked needs a disk check.
pub(crate) struct PostWriteProtection {
    root:      PathBuf,
    untracked: HashSet<ReservationScopePath>,
    /// A full comparison can visit a path more than once.
    /// `decisions` keeps one answer for each path during preparation.
    decisions: Mutex<HashMap<ReservationScopePath, FreePathDecision>>,
}

impl PostWriteProtection {
    pub(crate) fn new(root: &Path, status: &WorkingTreeFingerprint) -> Self {
        let untracked = status.untracked_paths.iter().cloned().collect();
        Self {
            root: root.to_owned(),
            untracked,
            decisions: Mutex::default(),
        }
    }

    /// A tracked change or a phase commit still needs protection after the file disappears.
    pub(crate) fn exclude_git_work<'a>(
        &mut self,
        common_directory: &Path,
        paths: impl Iterator<Item = &'a ReservationScopePath>,
    ) {
        let mut paths = paths.peekable();
        if self.untracked.is_empty() || paths.peek().is_none() {
            return;
        }
        if matches!(PathCase::read(common_directory), Ok(PathCase::Sensitive)) {
            for path in paths {
                self.untracked.remove(path);
            }
            return;
        }
        // Keep possible aliases if the case policy is unreadable.
        let key = |path: &ReservationScopePath| {
            ReservationScope::file(path.clone()).component_keys(PathCase::Insensitive)
        };
        let held = paths.map(key).collect::<HashSet<_>>();
        self.untracked.retain(|path| !held.contains(&key(path)));
    }

    fn decisions(&self) -> MutexGuard<'_, HashMap<ReservationScopePath, FreePathDecision>> {
        self.decisions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A retry can change both the holders and the files that need protection.
    pub(crate) fn begin_preparation(&self) { self.decisions().clear(); }

    /// The second status can omit a vanished file or a file that became clean.
    /// Leave the final decision to the transaction after it checks for overlap.
    pub(crate) fn vanished_after_status(&self, path: &ReservationScopePath) -> bool {
        self.untracked.contains(path) && self.read_decision(path) == FreePathDecision::Vanished
    }

    pub(crate) fn decide(&self, path: &ReservationScopePath) -> FreePathDecision {
        if !self.untracked.contains(path) {
            return FreePathDecision::Protect;
        }
        *self
            .decisions()
            .entry(path.clone())
            .or_insert_with(|| self.read_decision(path))
    }

    fn read_decision(&self, path: &ReservationScopePath) -> FreePathDecision {
        match self.root.join(path.as_str()).symlink_metadata() {
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                FreePathDecision::Vanished
            },
            _ => FreePathDecision::Protect,
        }
    }

    /// The ledger holds the mutation lock. A changed answer invalidates the whole preparation.
    pub(crate) fn decisions_still_current(&self) -> bool {
        self.decisions()
            .iter()
            .all(|(path, decision)| self.read_decision(path) == *decision)
    }

    pub(crate) fn has_vanished_files(&self) -> bool {
        self.decisions()
            .values()
            .any(|decision| *decision == FreePathDecision::Vanished)
    }

    pub(crate) fn vanished(&self, path: &ReservationScopePath) -> bool {
        self.decisions().get(path) == Some(&FreePathDecision::Vanished)
    }
}
