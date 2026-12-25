//! The accepted files of a released checkpoint, compared between two commits, and the comparison of
//! scopes between two commits.

use std::path::Path;

use super::patch;
use super::patch::ProtectedChangeReplay;
use super::patch::ScopedPatchComparison;
use super::patch::ScopedReplayRenameDetection;
use super::paths;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;

/// The accepted files whose released work a target does not have, or can lack.
#[derive(Debug, Default)]
pub(crate) struct UnlandedAcceptedFiles {
    /// The target still has the content from before the released commits.
    pub(crate) missing:  Vec<ReservationScopePath>,
    /// The target has different content, or Git could not compare the file.
    pub(crate) unproved: Vec<ReservationScopePath>,
}

impl UnlandedAcceptedFiles {
    /// Compare each file at `protected_tip` with the same file at `target`.
    ///
    /// A file that the released commits did not change in the end has no work that can be lost, so
    /// it is not listed.
    pub(crate) fn read(
        repository_root: &Path,
        phase_start_head: &GitObjectId,
        protected_tip: &GitObjectId,
        target: &GitObjectId,
        accepted_files: &ReservationScopeSet,
    ) -> Self {
        let differing =
            |left, right| DifferingFiles::read(repository_root, left, right, accepted_files);
        let (Some(released), Some(unlanded), Some(changed)) = (
            differing(phase_start_head, protected_tip),
            differing(protected_tip, target),
            differing(phase_start_head, target),
        ) else {
            return Self::unread(accepted_files);
        };
        let mut files = Self::default();
        for file in accepted_files.as_slice() {
            if !released.contains(file) || !unlanded.contains(file) {
                continue;
            }
            if changed.contains(file) {
                files.unproved.push(file.path.clone());
            } else {
                files.missing.push(file.path.clone());
            }
        }
        files
    }

    /// No comparison is possible, so no file has a proof.
    pub(crate) fn unread(accepted_files: &ReservationScopeSet) -> Self {
        Self {
            missing:  Vec::new(),
            unproved: accepted_files
                .as_slice()
                .iter()
                .map(|file| file.path.clone())
                .collect(),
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
            phase_start_head,
            protected_tip,
            new_tip,
            &ReservationScopeSet::from(file.clone()),
            ScopedReplayRenameDetection::DisabledWithoutProtectedRename,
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

    fn contains(&self, file: &ReservationScope) -> bool {
        self.0
            .split(|byte| *byte == b'\0')
            .any(|name| name == file.path.as_str().as_bytes())
    }
}
