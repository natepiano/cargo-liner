//! The files of a released checkpoint, compared between two commits, and the comparison of scopes
//! between two commits.

use std::path::Path;

use super::patch;
use super::patch::ProtectedChangeReplay;
use super::patch::ScopedPatchComparison;
use super::patch::ScopedReplayBase;
use super::patch::ScopedReplayConflicts;
use super::patch::ScopedReplayRenameDetection;
use super::paths;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;

/// The files whose released work a target does not have, or can lack.
#[derive(Debug)]
pub(crate) enum UnlandedAcceptedFiles {
    /// Git compared the files.
    Compared {
        /// The target still has the content from before the released commits.
        missing:  Vec<ReservationScopePath>,
        /// The target has different content.
        unproved: Vec<ReservationScopePath>,
    },
    /// Git could not compare the files of these scopes, so no list of files exists.
    NotCompared(Vec<ReservationScopePath>),
}

impl UnlandedAcceptedFiles {
    /// Compare each file of `scopes` at `protected_tip` with the same file at `target`.
    ///
    /// A file that the released commits did not change in the end has no work that can be lost, so
    /// it is not listed.
    pub(crate) fn read(
        repository_root: &Path,
        phase_start_head: &GitObjectId,
        protected_tip: &GitObjectId,
        target: &GitObjectId,
        scopes: &ReservationScopeSet,
    ) -> Self {
        let differing = |left, right| DifferingFiles::read(repository_root, left, right, scopes);
        let (Some(released), Some(unlanded), Some(changed)) = (
            differing(phase_start_head, protected_tip),
            differing(protected_tip, target),
            differing(phase_start_head, target),
        ) else {
            return Self::unread(scopes);
        };
        let mut missing = Vec::new();
        let mut unproved = Vec::new();
        for name in released.names().filter(|name| unlanded.has(name)) {
            let Some(file) = str::from_utf8(name).ok().and_then(|name| name.parse().ok()) else {
                return Self::unread(scopes);
            };
            if changed.has(name) {
                unproved.push(file);
            } else {
                missing.push(file);
            }
        }
        Self::Compared { missing, unproved }
    }

    /// No comparison is possible, so no file has a proof.
    pub(crate) fn unread(scopes: &ReservationScopeSet) -> Self {
        Self::NotCompared(
            scopes
                .as_slice()
                .iter()
                .map(|scope| scope.path.clone())
                .collect(),
        )
    }

    /// The files that the target does not have or can lack, or `None` if Git could not compare
    /// them.
    pub(crate) fn pending_paths(&self) -> Option<Vec<ReservationScopePath>> {
        match self {
            Self::Compared { missing, unproved } => {
                Some(missing.iter().chain(unproved).cloned().collect())
            },
            Self::NotCompared(_) => None,
        }
    }
}

/// Whether `new_tip` still has the change of each accepted file after a rewrite of the commits.
///
/// `ScopedPatchComparison::Equivalent` means one of these states for each file:
/// - The file at `new_tip` has the content of `protected_tip`, or it contains the change.
/// - The change conflicts with `new_tip`, `new_start` has other content than `phase_start_head`,
///   and `compare_changing_commits` gives `Equivalent`. Then the user probably resolved the
///   conflict in the rebase.
///
/// The second state is not a proof that the full change stays. `compare_changing_commits` counts
/// commits and does not read their content. It does not find a skipped commit when the user also
/// split another commit, or a resolution that keeps only a part of the change.
pub(crate) fn rewritten_accepted_files(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    protected_tip: &GitObjectId,
    new_start: &GitObjectId,
    new_tip: &GitObjectId,
    accepted_files: &ReservationScopeSet,
) -> ScopedPatchComparison {
    let differing =
        |left, right| DifferingFiles::read(repository_root, left, right, accepted_files);
    let (Some(replaced), Some(rebased)) = (
        differing(protected_tip, new_tip),
        differing(phase_start_head, new_start),
    ) else {
        return ScopedPatchComparison::Unavailable;
    };
    for file in accepted_files.as_slice() {
        if !replaced.contains(file) {
            continue;
        }
        match patch::replay_protected_change(
            repository_root,
            ScopedReplayBase::Commit(phase_start_head),
            protected_tip,
            new_tip,
            &ReservationScopeSet::from(file.clone()),
            ScopedReplayRenameDetection::DisabledWithoutProtectedRename,
            ScopedReplayConflicts::Reported,
        ) {
            Ok(ProtectedChangeReplay::Contained) => {},
            Ok(ProtectedChangeReplay::Conflict) if rebased.contains(file) => {
                match compare_changing_commits(
                    repository_root,
                    [phase_start_head, protected_tip],
                    [new_start, new_tip],
                    file,
                ) {
                    ScopedPatchComparison::Equivalent => {},
                    unproved => return unproved,
                }
            },
            Ok(ProtectedChangeReplay::Conflict | ProtectedChangeReplay::Missing) => {
                return ScopedPatchComparison::Different;
            },
            Ok(ProtectedChangeReplay::Unavailable) | Err(_) => {
                return ScopedPatchComparison::Unavailable;
            },
        }
    }
    ScopedPatchComparison::Equivalent
}

/// Whether a target lacks a part of a change.
pub(crate) enum ReplayedChange {
    /// The target has each part, or changed the same lines too.
    Contained,
    /// The target never had at least one part, gave back its first content, or removed or moved its
    /// file.
    Missing,
    /// Git could not replay the change.
    Unavailable,
}

/// Replay the change from `start` to `tip` in `files` on `target`.
///
/// Where both sides changed the same lines, the lines of the target stay. Then only a part that the
/// target does not have changes a file. `Contained` does not prove that the target ever had the
/// change.
pub(crate) fn replayed_change(
    repository_root: &Path,
    start: &GitObjectId,
    tip: &GitObjectId,
    target: &GitObjectId,
    files: &ReservationScopeSet,
) -> ReplayedChange {
    match patch::replay_protected_change(
        repository_root,
        ScopedReplayBase::Commit(start),
        tip,
        target,
        files,
        ScopedReplayRenameDetection::DisabledWithoutProtectedRename,
        ScopedReplayConflicts::KeepTargetLines,
    ) {
        Ok(ProtectedChangeReplay::Contained) => ReplayedChange::Contained,
        Ok(ProtectedChangeReplay::Conflict | ProtectedChangeReplay::Missing) => {
            ReplayedChange::Missing
        },
        Ok(ProtectedChangeReplay::Unavailable) | Err(_) => ReplayedChange::Unavailable,
    }
}

/// Compare the number of commits that change `file` in two ranges. Each range is a start and a tip.
///
/// `Equivalent` means that the `rewritten` range changes the file, in no fewer commits than the
/// `original` range. A skipped commit makes the number smaller. Two commits that the user joined
/// also do, and then the old tip stays. `Unavailable` means that Git could not read a range.
fn compare_changing_commits(
    repository_root: &Path,
    original: [&GitObjectId; 2],
    rewritten: [&GitObjectId; 2],
    file: &ReservationScope,
) -> ScopedPatchComparison {
    let changing_commits = |[start, tip]: [&GitObjectId; 2]| {
        paths::first_parent_commit_paths(repository_root, start, tip, &[]).map(|commits| {
            commits
                .iter()
                .filter(|commit| {
                    commit
                        .paths
                        .iter()
                        .any(|path| path == file.path.as_str().as_bytes())
                })
                .count()
        })
    };
    let [new_start, new_tip] = rewritten;
    let Some(changed) = DifferingFiles::read(
        repository_root,
        new_start,
        new_tip,
        &ReservationScopeSet::from(file.clone()),
    ) else {
        return ScopedPatchComparison::Unavailable;
    };
    if !changed.contains(file) {
        return ScopedPatchComparison::Different;
    }
    let (Ok(kept), Ok(released)) = (changing_commits(rewritten), changing_commits(original)) else {
        return ScopedPatchComparison::Unavailable;
    };
    if kept >= released {
        ScopedPatchComparison::Equivalent
    } else {
        ScopedPatchComparison::Different
    }
}

/// Whether `left` and `right` have the same content in `scopes`. A failed comparison is not a
/// proof, so the answer is then `false`.
pub(crate) fn has_same_content(
    repository_root: &Path,
    left: &GitObjectId,
    right: &GitObjectId,
    scopes: &ReservationScopeSet,
) -> bool {
    DifferingFiles::read(repository_root, left, right, scopes)
        .is_some_and(|names| names.0.is_empty())
}

/// How the files of a list differ between two commits.
pub(crate) enum PathDifferences {
    /// Each file differs.
    Complete,
    /// At least one file has the same content in both commits.
    Partial,
    /// Git could not compare the commits.
    Unavailable,
}

/// Compare each of `files` between `left` and `right`.
pub(crate) fn path_differences(
    repository_root: &Path,
    left: &GitObjectId,
    right: &GitObjectId,
    files: &ReservationScopeSet,
) -> PathDifferences {
    match DifferingFiles::read(repository_root, left, right, files) {
        Some(names) if files.as_slice().iter().all(|file| names.contains(file)) => {
            PathDifferences::Complete
        },
        Some(_) => PathDifferences::Partial,
        None => PathDifferences::Unavailable,
    }
}

/// The `files` that differ between `left` and `right`. If Git cannot compare the commits, each file
/// counts as different.
pub(crate) fn differing_files(
    repository_root: &Path,
    left: &GitObjectId,
    right: &GitObjectId,
    files: Vec<ReservationScope>,
) -> Vec<ReservationScope> {
    let Ok(scopes) = ReservationScopeSet::try_from(files) else {
        // An empty list has no `ReservationScopeSet`.
        return Vec::new();
    };
    let differing = DifferingFiles::read(repository_root, left, right, &scopes);
    scopes
        .as_slice()
        .iter()
        .filter(|file| differing.as_ref().is_none_or(|names| names.contains(file)))
        .cloned()
        .collect()
}

/// The names of the files that differ between two commits, each with a NUL at its end.
struct DifferingFiles(Vec<u8>);

impl DifferingFiles {
    fn read(
        repository_root: &Path,
        left: &GitObjectId,
        right: &GitObjectId,
        files: &ReservationScopeSet,
    ) -> Option<Self> {
        patch::scoped_name_diff(repository_root, left, right, files)
            .ok()
            .filter(|output| output.status.success())
            .map(|output| Self(output.stdout))
    }

    fn names(&self) -> impl Iterator<Item = &[u8]> {
        self.0
            .split(|byte| *byte == b'\0')
            .filter(|name| !name.is_empty())
    }

    fn has(&self, name: &[u8]) -> bool { self.names().any(|differing| differing == name) }

    fn contains(&self, file: &ReservationScope) -> bool { self.has(file.path.as_str().as_bytes()) }
}
