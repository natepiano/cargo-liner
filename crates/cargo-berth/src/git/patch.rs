//! Patch equivalence between a protected phase and a target history.
//!
//! Comparison checks the whole phase first. A merge of target history can separate the phase
//! into parts that each have a proof. Anchoring locates the equivalent commits after a rebase.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Output;
use std::thread;
use std::thread::ScopedJoinHandle;
use std::time::Duration;
use std::time::Instant;

use ScopedRangeComparison::Compared;

use super::command;
use super::command::GitCommandOutputAvailability;
use super::command::GitReply;
use super::conflict;
use super::conflict::ScopedMergeConflictCoverage;
use super::constants::GIT_ANCESTOR_RANGE_INFIX;
use super::constants::GIT_CHERRY_MARK_ARG;
use super::constants::GIT_COUNT_ARG;
use super::constants::GIT_DIFF_COMMAND;
use super::constants::GIT_EQUIVALENT_COMMIT_MARK;
use super::constants::GIT_EXCLUDE_REVISION_PREFIX;
use super::constants::GIT_FIRST_PARENT_ANCESTOR_INFIX;
use super::constants::GIT_FIRST_PARENT_ARG;
use super::constants::GIT_FULL_HISTORY_ARG;
use super::constants::GIT_IGNORE_NO_SUBMODULES_ARG;
use super::constants::GIT_LEFT_COMMIT_MARK;
use super::constants::GIT_LEFT_RIGHT_ARG;
use super::constants::GIT_LITERAL_TOP_PATHSPEC_PREFIX;
use super::constants::GIT_LOG_COMMAND;
use super::constants::GIT_MARKED_COMMIT_PARENTS_FORMAT_ARG;
use super::constants::GIT_MAX_COUNT_ARG_PREFIX;
use super::constants::GIT_MERGE_BASE_ARG_PREFIX;
use super::constants::GIT_MERGE_BASE_COMMAND;
use super::constants::GIT_MERGE_DIFF_PER_PARENT_ARG;
use super::constants::GIT_MERGE_TREE_CLEAN_EXIT_CODE;
use super::constants::GIT_MERGE_TREE_COMMAND;
use super::constants::GIT_MERGE_TREE_CONFLICT_EXIT_CODE;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NAME_STATUS_ARG;
use super::constants::GIT_NO_COMMIT_HEADER_ARG;
use super::constants::GIT_NO_MERGE_BASE_EXIT_CODE;
use super::constants::GIT_NO_MERGES_ARG;
use super::constants::GIT_NO_RENAMES_ARG;
use super::constants::GIT_NO_SHOW_SIGNATURE_ARG;
use super::constants::GIT_NO_WALK_UNSORTED_ARG;
use super::constants::GIT_NUL_TERMINATED_ARG;
use super::constants::GIT_PATHSPEC_SEPARATOR;
use super::constants::GIT_REV_LIST_COMMAND;
use super::constants::GIT_RIGHT_COMMIT_MARK;
use super::constants::GIT_ROOT_ARG;
use super::constants::GIT_STDIN_ARG;
use super::constants::GIT_STRATEGY_OPTION_NO_RENAMES_ARG;
use super::constants::GIT_STRATEGY_OPTION_OURS_ARG;
use super::constants::GIT_SYMMETRIC_RANGE_INFIX;
use super::constants::GIT_WRITE_TREE_ARG;
use super::error::GitError;
use super::error::GitOutputSource;
use super::error::GitText;
use super::path_patches::PathPatch;
use super::path_patches::PathPatches;
use super::reachability;
use super::reachability::PhaseStartTargetFirstParentHistories;
use super::target_introductions;
use super::target_introductions::TargetIntroductions;
use super::timing;
use super::timing::MergePurpose;
use crate::ids::GitObjectId;
use crate::ledger::ReservationScopeSet;

/// The result of comparing a protected phase's aggregate scoped change with a target history.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScopedPatchComparison {
    /// The target proves the whole phase or each of its parts.
    Equivalent,
    /// The target lacks at least one change or cannot prove a contiguous integration.
    Different,
    /// Git could not compare the histories because a required object or result was unavailable.
    Unavailable,
}

/// A historical location nominated by patch matches, pending complete scoped replay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HistoricalIntegrationCandidateDiscovery {
    /// The earliest first-parent target commit containing every trunk-side patch match.
    Nominated(GitObjectId),
    /// No trunk-side commit has a patch equivalent to a protected phase commit.
    NoMatch,
    /// Git could not read the matches or their ancestry; discovery remains retryable.
    Unavailable,
}

/// Nominate a historical integration site without certifying the protected phase's content.
///
/// Matches compare patch identities limited to the reservation scopes: a push that amended the
/// phase commit with edits outside them changes its whole-commit patch identity but not the work
/// the reservation protects, and the scoped replay that follows certifies the nominee anyway.
pub(crate) fn discover_historical_integration_candidate(
    repository_root: &Path,
    phase_start: &GitObjectId,
    scopes: &ReservationScopeSet,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    phase_start_target_first_parent_histories: &PhaseStartTargetFirstParentHistories,
) -> HistoricalIntegrationCandidateDiscovery {
    let Ok(matches) = phase_equivalent_commits(
        repository_root,
        phase_start,
        protected_tip,
        target,
        PatchIdentityExtent::ReservationScopes(scopes),
    ) else {
        return HistoricalIntegrationCandidateDiscovery::Unavailable;
    };
    if matches.is_empty() {
        return HistoricalIntegrationCandidateDiscovery::NoMatch;
    }
    phase_start_target_first_parent_histories.earliest_containing_matches(
        repository_root,
        phase_start,
        target,
        &matches,
    )
}

/// The cause of an incomplete comparison. Only `ReleaseRepositoryContext` reports the command in
/// `ReplayFailed`.
pub(crate) enum ScopedPatchComparisonError {
    ReplayFailed(&'static str),
    Git(GitError),
    CoverageUnavailable,
}

impl From<GitError> for ScopedPatchComparisonError {
    fn from(error: GitError) -> Self { Self::Git(error) }
}

fn join_scoped_patch_worker<T>(
    root: &Path,
    worker: ScopedJoinHandle<'_, Result<T, ScopedPatchComparisonError>>,
    activity: &'static str,
) -> Result<T, ScopedPatchComparisonError> {
    worker.join().unwrap_or_else(|_| {
        Err(GitError::ScopedPatchWorkerPanicked {
            root: root.to_owned(),
            activity,
        }
        .into())
    })
}

fn concurrent_scoped_patch_reads<T, U, F, G>(
    root: &Path,
    first_read: F,
    first_activity: &'static str,
    second_read: G,
    second_activity: &'static str,
) -> (
    Result<T, ScopedPatchComparisonError>,
    Result<U, ScopedPatchComparisonError>,
)
where
    T: Send,
    U: Send,
    F: FnOnce() -> Result<T, ScopedPatchComparisonError> + Send,
    G: FnOnce() -> Result<U, ScopedPatchComparisonError> + Send,
{
    thread::scope(|scope| {
        let first_worker = scope.spawn(first_read);
        let second_worker = scope.spawn(second_read);
        (
            join_scoped_patch_worker(root, first_worker, first_activity),
            join_scoped_patch_worker(root, second_worker, second_activity),
        )
    })
}

enum HistoryRelationship {
    Shared,
    Unrelated,
    Unavailable,
}

/// Existing evidence about whether a scoped comparison's histories share ancestry.
#[derive(Clone, Copy)]
pub(crate) enum ScopedPatchTargetHistory<'history> {
    /// The admitted graph proved shared history and supplied the exact target interval.
    ProvenFirstParentInterval { commits: &'history [GitObjectId] },
    /// Git's rewrite map located these phase destinations; ancestry and replay still need proof.
    MappedDestinations { commits: &'history [GitObjectId] },
    /// Existing evidence did not prove shared history, so Git must read both facts.
    NeedsGitQueries,
}

enum ProtectedScopedChanges {
    NoChanges,
    Affected {
        paths:                          Vec<String>,
        scoped_replay_rename_detection: ScopedReplayRenameDetection,
    },
    Unreadable,
}

/// Whether a scoped replay must follow a rename inside the protected scope.
#[derive(Clone, Copy)]
pub(super) enum ScopedReplayRenameDetection {
    /// No protected-scope rename was detected, so rename following stays disabled.
    DisabledWithoutProtectedRename,
    /// A protected-scope rename was detected, so rename following is required.
    RequiredForProtectedRename,
}

enum ProtectedScopedReplayState {
    RequiredAfterRenameClassification,
    EvaluatedAssumingNoRename(Result<ScopedPatchComparison, ScopedPatchComparisonError>),
}

struct InitialScopedPatchEvidence {
    history_relationship:     Result<HistoryRelationship, ScopedPatchComparisonError>,
    protected_scoped_changes: Result<ProtectedScopedChanges, ScopedPatchComparisonError>,
    protected_scoped_replay:  ProtectedScopedReplayState,
}

/// Which part of each commit a patch identity covers when matching phase commits.
#[derive(Clone, Copy)]
enum PatchIdentityExtent<'scopes> {
    /// The whole commit, so a rebased branch's anchor sits under complete replays of the phase.
    WholeCommit,
    /// Only the reserved paths, so edits outside the reservation do not hide an equivalent.
    ReservationScopes(&'scopes ReservationScopeSet),
}

enum TargetScopedChangePosition {
    Absent,
    Contiguous,
    Separated,
    Unproven,
}

/// The search for target commits that match the complete protected change.
enum CompleteChangeSearch {
    Located(TargetScopedChangePosition),
    /// The target changed the protected paths, but no commits of it match the complete change.
    ///
    /// Each path can still match on its own. Keep the log for that comparison.
    Unresolved(Box<PathComparison>),
}

/// Reuse the target log and the same merge evidence for every path.
struct PathComparison {
    log:              GitReply,
    introductions:    TargetIntroductions,
    ignored:          HashSet<GitObjectId>,
    protected_merges: Vec<GitObjectId>,
}

enum TargetPhaseIntegrationCommits {
    Identified(Vec<GitObjectId>),
    Unresolved,
}

/// A commit and the paths that it changed.
struct LoggedCommit<'log> {
    id:      GitObjectId,
    parents: Vec<GitObjectId>,
    paths:   Vec<&'log [u8]>,
}

struct TargetFirstParentHistory {
    commits:        Vec<GitObjectId>,
    scoped_commits: Vec<GitObjectId>,
    /// Each merge that changed a protected file and its parents after the first parent.
    scoped_merges:  Vec<(GitObjectId, Vec<GitObjectId>)>,
}

impl TargetFirstParentHistory {
    /// Select the commits of `first_parent_commits` that changed one of `affected_paths`.
    fn of_paths(first_parent_commits: &[LoggedCommit<'_>], affected_paths: &[String]) -> Self {
        let mut history = Self {
            commits:        Vec::new(),
            scoped_commits: Vec::new(),
            scoped_merges:  Vec::new(),
        };
        for LoggedCommit { id, parents, paths } in first_parent_commits {
            history.commits.push(id.clone());
            let is_scoped = paths.iter().any(|path| {
                affected_paths
                    .iter()
                    .any(|affected_path| *path == affected_path.as_bytes())
            });
            if is_scoped {
                history.scoped_commits.push(id.clone());
                if parents.len() > 1 {
                    history
                        .scoped_merges
                        .push((id.clone(), parents[1..].to_vec()));
                }
            }
        }
        history
    }

    fn remove_scoped_commits(&mut self, ignored: &HashSet<GitObjectId>) {
        self.scoped_commits
            .retain(|commit| !ignored.contains(commit));
    }
}

/// Whether the protected tip carries a scoped commit with no equivalent on the target.
enum ProtectedUnmatchedCommit {
    Present,
    Absent,
}

/// The commits without an equivalent in the other history.
struct UnmatchedCommits {
    protected_unmatched_commit: ProtectedUnmatchedCommit,
    target_unmatched_commits:   HashSet<GitObjectId>,
}

impl UnmatchedCommits {
    /// Compare the patches of one path. `target_history` selects the commits that changed `path`.
    ///
    /// A target commit matches if it brought a protected patch.
    /// A protected commit matches if the target history brought its patch.
    fn of_path(
        path: &str,
        path_patches: &PathPatches,
        target_history: &TargetFirstParentHistory,
        introductions: &TargetIntroductions,
    ) -> Self {
        let protected_patches = path_patches
            .protected
            .iter()
            .filter(|commit_path_patch| commit_path_patch.changes(path))
            .map(|commit_path_patch| &commit_path_patch.patch)
            .collect::<Vec<_>>();
        let mut brought_patches = HashSet::new();
        let mut target_unmatched_commits = target_history
            .scoped_commits
            .iter()
            .filter(|commit| introductions.brought_by(commit).is_some())
            .cloned()
            .collect::<HashSet<_>>();
        for commit_path_patch in &path_patches.target {
            if commit_path_patch.changes(path)
                && let Some(commit) = introductions.brought_by(&commit_path_patch.commit)
                && target_history.scoped_commits.contains(commit)
                && let PathPatch::Identified(patch_id) = &commit_path_patch.patch
                && protected_patches.iter().any(|protected| {
                    matches!(protected, PathPatch::Identified(protected) if protected == patch_id)
                })
            {
                brought_patches.insert(patch_id);
                target_unmatched_commits.remove(commit);
            }
        }
        let every_protected_patch_is_brought = protected_patches.iter().all(|protected| {
            matches!(protected, PathPatch::Identified(patch_id) if brought_patches.contains(patch_id))
        });
        Self {
            protected_unmatched_commit: if every_protected_patch_is_brought {
                ProtectedUnmatchedCommit::Absent
            } else {
                ProtectedUnmatchedCommit::Present
            },
            target_unmatched_commits,
        }
    }
}

#[derive(Clone, Copy)]
enum ReplayCoverage {
    CanFilterSharedHistory,
    NeedsFullHistory,
}

struct ScopedSymmetricDifference {
    unmatched:          UnmatchedCommits,
    protected_merges:   Vec<GitObjectId>,
    /// Commits on either side whose scoped patch has an equivalent on the other.
    equivalent_commits: HashSet<GitObjectId>,
}

#[derive(Default)]
struct ScopedMergeRoles {
    omitted_without_copy: HashSet<GitObjectId>,
    phase_merges:         HashSet<GitObjectId>,
    /// This set holds commits only if `phase_merges` is not empty.
    phase_commits:        HashSet<GitObjectId>,
}

impl ScopedSymmetricDifference {
    fn introductions(
        &self,
        repository_root: &Path,
        phase_start_head: &GitObjectId,
        protected_tip: &GitObjectId,
        target: &GitObjectId,
        history: &TargetFirstParentHistory,
    ) -> Result<TargetIntroductions, GitError> {
        // A linear target lists each change as `>` or `=` unless the protected tip contains it.
        // Git can omit commits at merges. A single commit cannot separate two changes.
        if history.scoped_merges.is_empty() || history.scoped_commits.len() <= 1 {
            return Ok(TargetIntroductions::linear(
                history.scoped_commits.iter().filter(|commit| {
                    self.equivalent_commits.contains(*commit)
                        || self.unmatched.target_unmatched_commits.contains(*commit)
                }),
            ));
        }
        TargetIntroductions::read(
            repository_root,
            phase_start_head,
            protected_tip,
            target,
            &history.commits,
        )
    }

    /// A shared commit or a merge of shared work cannot separate two copies.
    /// Update `unmatched` and `protected_merges` for the comparison.
    /// Exclude shared commits only if every replay leaves all reserved files unchanged.
    fn ignored_target_commits(
        &mut self,
        history: &TargetFirstParentHistory,
        introductions: &TargetIntroductions,
        coverage: impl FnOnce() -> Result<ReplayCoverage, ScopedPatchComparisonError>,
    ) -> Result<HashSet<GitObjectId>, ScopedPatchComparisonError> {
        let mut ignored = history
            .scoped_commits
            .iter()
            .filter(|commit| introductions.brought_by(commit).is_none())
            .cloned()
            .collect::<HashSet<_>>();
        for (merge, parents) in &history.scoped_merges {
            if parents
                .iter()
                .all(|parent| introductions.brought_by(parent).is_none())
            {
                ignored.insert(merge.clone());
            }
        }
        // The shared history can contain the only copy of the work.
        let no_copy_to_find = self.equivalent_commits.is_empty()
            && matches!(
                self.unmatched.protected_unmatched_commit,
                ProtectedUnmatchedCommit::Absent
            );
        let would_filter = !ignored.is_empty() || !self.protected_merges.is_empty();
        if ignored.len() == history.scoped_commits.len()
            || no_copy_to_find
            || (would_filter && matches!(coverage()?, ReplayCoverage::NeedsFullHistory))
        {
            ignored.clear();
            if !self.protected_merges.is_empty() {
                self.unmatched.protected_unmatched_commit = ProtectedUnmatchedCommit::Present;
                self.protected_merges.clear();
            }
        }
        // `--cherry-mark` can omit merges whose scoped files match one parent.
        // It marks each merge it lists as unmatched, even if the merge brought a copy.
        for commit in &self.equivalent_commits {
            if let Some(merge) = introductions.brought_by(commit)
                && history.scoped_merges.iter().any(|(id, _)| id == merge)
            {
                self.unmatched.target_unmatched_commits.remove(merge);
            }
        }
        Ok(ignored)
    }

    fn position(
        &self,
        repository_root: &Path,
        history: &TargetFirstParentHistory,
    ) -> Result<TargetScopedChangePosition, ScopedPatchComparisonError> {
        match classify_target_phase_integration_commits(history, &self.unmatched) {
            TargetPhaseIntegrationCommits::Identified(commits) => {
                scoped_commits_position(repository_root, history, &commits)
            },
            TargetPhaseIntegrationCommits::Unresolved => Ok(TargetScopedChangePosition::Unproven),
        }
    }

    const fn needs_merge_roles(
        &self,
        position: &TargetScopedChangePosition,
        rename_detection: ScopedReplayRenameDetection,
    ) -> bool {
        // With unmatched protected work, counting a merge can make the last unmatched edit look
        // like a copy.
        matches!(
            self.unmatched.protected_unmatched_commit,
            ProtectedUnmatchedCommit::Absent
        ) && matches!(
            position,
            TargetScopedChangePosition::Separated | TargetScopedChangePosition::Unproven
        ) && matches!(
            rename_detection,
            ScopedReplayRenameDetection::DisabledWithoutProtectedRename
        )
    }

    fn scoped_merge_roles(
        &self,
        repository_root: &Path,
        phase_start_head: &GitObjectId,
        range: ScopedRange<'_>,
        history: &TargetFirstParentHistory,
        introductions: &TargetIntroductions,
        position: &TargetScopedChangePosition,
    ) -> Result<ScopedMergeRoles, GitError> {
        let mut roles = ScopedMergeRoles::default();
        let scoped_commits = history.scoped_commits.iter().collect::<HashSet<_>>();
        let merges = history
            .scoped_merges
            .iter()
            .filter(|(merge, _)| scoped_commits.contains(merge));
        if matches!(position, TargetScopedChangePosition::Separated) {
            let patch_copies = self
                .equivalent_commits
                .iter()
                .filter_map(|commit| introductions.brought_by(commit))
                .collect::<HashSet<_>>();
            roles.omitted_without_copy = merges
                .clone()
                .map(|(merge, _)| merge)
                .filter(|&merge| {
                    !patch_copies.contains(merge)
                        && introductions.brought_by(merge) == Some(merge)
                        && !self.unmatched.target_unmatched_commits.contains(merge)
                })
                .cloned()
                .collect();
            if roles.omitted_without_copy.is_empty() || !scoped_commits.is_disjoint(&patch_copies) {
                return Ok(roles);
            }
        }
        // The target reaches every merge parent and no commit in a phase part.
        let ScopedRange::Phase(protected_tip) = range else {
            return Ok(ScopedMergeRoles::default());
        };
        // A parent without an introduction can belong to the phase or precede it.
        let candidates = merges.filter(|(_, parents)| {
            parents
                .iter()
                .any(|parent| introductions.brought_by(parent).is_none())
        });
        // A sole omitted merge cannot both prove a copy and leave the history.
        if !candidates.clone().any(|(merge, _)| {
            roles.omitted_without_copy.len() != 1 || !roles.omitted_without_copy.contains(merge)
        }) {
            return Ok(ScopedMergeRoles::default());
        }
        let phase_commits = reachability::newly_reachable_commits(
            repository_root,
            phase_start_head,
            protected_tip,
        )?
        .into_iter()
        .collect::<HashSet<_>>();
        for (merge, parents) in candidates {
            if parents.iter().any(|parent| phase_commits.contains(parent)) {
                roles.omitted_without_copy.remove(merge);
                roles.phase_merges.insert(merge.clone());
            }
        }
        // An omitted merge could contain the only copy.
        if roles.phase_merges.is_empty() {
            roles.omitted_without_copy.clear();
        } else {
            roles.phase_commits = phase_commits;
        }
        Ok(roles)
    }

    fn position_with_merge_roles(
        &mut self,
        repository_root: &Path,
        history: &mut TargetFirstParentHistory,
        mut position: TargetScopedChangePosition,
        roles: ScopedMergeRoles,
        mut coverage: impl FnMut(
            &TargetFirstParentHistory,
        ) -> Result<ReplayCoverage, ScopedPatchComparisonError>,
        restorations_contained: impl FnOnce(
            &HashSet<GitObjectId>,
        )
            -> Result<RestoredFiles, ScopedPatchComparisonError>,
    ) -> Result<TargetScopedChangePosition, ScopedPatchComparisonError> {
        if matches!(position, TargetScopedChangePosition::Separated)
            && !roles.omitted_without_copy.is_empty()
            && matches!(coverage(history)?, ReplayCoverage::CanFilterSharedHistory)
        {
            history.remove_scoped_commits(&roles.omitted_without_copy);
            position = self.position(repository_root, history)?;
        }
        // Removing `omitted_without_copy` can prove a fast-forward.
        // Count `phase_merges` only if the position is still `Unproven`.
        if matches!(position, TargetScopedChangePosition::Unproven)
            && !roles.phase_merges.is_empty()
            && matches!(coverage(history)?, ReplayCoverage::CanFilterSharedHistory)
        {
            for merge in roles.phase_merges {
                self.unmatched.target_unmatched_commits.remove(&merge);
            }
            if matches!(
                self.position(repository_root, history)?,
                TargetScopedChangePosition::Contiguous
            ) {
                // Return `Separated` after a lost restoration, so that `separate_paths_position`
                // does not run.
                return Ok(match restorations_contained(&roles.phase_commits)? {
                    RestoredFiles::Kept => TargetScopedChangePosition::Contiguous,
                    RestoredFiles::Lost => TargetScopedChangePosition::Separated,
                });
            }
        }
        Ok(position)
    }
}

/// Locate a rewritten branch's replayed phase commits and return the commit beneath them.
///
/// A rebase leaves `phase_start` describing a history the branch no longer has, so
/// `<phase_start>..HEAD` stops meaning "the commits this phase authored" and starts
/// including everything the new base brought in. The phase's own commits survive the
/// rewrite as patch-equivalents sitting at the tip, so the replacement anchor is the
/// commit directly beneath the last of them.
///
/// Counting the phase's commits is not enough, and neither is testing patch identity on
/// its own. A rebase drops a commit whose patch already reached the new base, and the
/// upstream commit carrying that same patch is itself an equivalent, so both a count and
/// a bare equivalence test read a dropped commit exactly like a replayed one. Position
/// separates them: only the replayed commits are contiguous at the tip.
///
/// A reset to a commit of the phase replays nothing. The proposed history still contains
/// `phase_start` and the kept commits above it, so the phase keeps its start.
pub(crate) fn rewritten_phase_anchor(
    repository_snapshot: &super::RepositorySnapshot,
    phase_start: &GitObjectId,
    previous_tip: &GitObjectId,
    proposed_tip: &GitObjectId,
) -> Result<GitObjectId, GitError> {
    let repository_root = repository_snapshot.repository_root();
    let phase_commit_count = commit_count(
        repository_root,
        &format!("{phase_start}{GIT_ANCESTOR_RANGE_INFIX}{previous_tip}"),
    )?;
    if phase_commit_count == 0 {
        return Ok(proposed_tip.clone());
    }
    // One commit more than the phase has, so that the list can reach `phase_start`.
    let own_line = first_parent_commits(repository_root, previous_tip, phase_commit_count + 1)?;
    let position = |tip: &GitObjectId| own_line.iter().position(|commit| commit == tip);
    if let (Some(kept), Some(start)) = (position(proposed_tip), position(phase_start))
        && kept < start
    {
        return Ok(phase_start.clone());
    }
    let equivalents = phase_equivalent_commits(
        repository_root,
        phase_start,
        previous_tip,
        proposed_tip,
        PatchIdentityExtent::WholeCommit,
    )?;
    let replayed = first_parent_commits(repository_root, proposed_tip, phase_commit_count)?
        .iter()
        .take_while(|commit| equivalents.contains(commit))
        .count();
    repository_snapshot.object_reader().commit(&format!(
        "{proposed_tip}{GIT_FIRST_PARENT_ANCESTOR_INFIX}{replayed}"
    ))
}

/// Count the commits selected by one revision range.
fn commit_count(repository_root: &Path, range: &str) -> Result<usize, GitError> {
    let arguments = vec![
        GIT_REV_LIST_COMMAND.to_owned(),
        GIT_COUNT_ARG.to_owned(),
        range.to_owned(),
    ];
    let GitText {
        source,
        text: output,
    } = rev_list(repository_root, &arguments)?;
    output
        .trim()
        .parse()
        .map_err(|_| GitError::UncountableCommitRange {
            source,
            range: range.to_owned(),
        })
}

/// Collect target-side commits that carry a phase commit's patch.
///
/// Excluding `phase_start` keeps the comparison to this phase's own commits, so an
/// earlier phase sharing the branch is never mistaken for part of this one.
fn phase_equivalent_commits(
    repository_root: &Path,
    phase_start: &GitObjectId,
    previous_tip: &GitObjectId,
    proposed_tip: &GitObjectId,
    patch_identity_extent: PatchIdentityExtent<'_>,
) -> Result<Vec<GitObjectId>, GitError> {
    let mut arguments = vec![
        GIT_REV_LIST_COMMAND.to_owned(),
        GIT_CHERRY_MARK_ARG.to_owned(),
        GIT_LEFT_RIGHT_ARG.to_owned(),
        "--right-only".to_owned(),
        GIT_NO_MERGES_ARG.to_owned(),
        format!("{previous_tip}{GIT_SYMMETRIC_RANGE_INFIX}{proposed_tip}"),
        format!("{GIT_EXCLUDE_REVISION_PREFIX}{phase_start}"),
    ];
    match patch_identity_extent {
        PatchIdentityExtent::WholeCommit => {},
        PatchIdentityExtent::ReservationScopes(scopes) => {
            arguments.push(GIT_PATHSPEC_SEPARATOR.to_owned());
            arguments.extend(scope_pathspecs(scopes));
        },
    }
    let GitText {
        source: description,
        text: output,
    } = rev_list(repository_root, &arguments)?;
    let source = GitOutputSource::Child(&description);
    output
        .lines()
        .filter_map(|line| line.strip_prefix(GIT_EQUIVALENT_COMMIT_MARK))
        .map(|commit| source.object_id(commit))
        .collect()
}

/// Walk one commit's own line of descent from the tip, taking at most `limit` commits.
fn first_parent_commits(
    repository_root: &Path,
    tip: &GitObjectId,
    limit: usize,
) -> Result<Vec<GitObjectId>, GitError> {
    let arguments = vec![
        GIT_REV_LIST_COMMAND.to_owned(),
        GIT_FIRST_PARENT_ARG.to_owned(),
        format!("{GIT_MAX_COUNT_ARG_PREFIX}{limit}"),
        tip.to_string(),
    ];
    let GitText {
        source: description,
        text: output,
    } = rev_list(repository_root, &arguments)?;
    let source = GitOutputSource::Child(&description);
    output
        .lines()
        .map(|commit| source.object_id(commit))
        .collect()
}

/// Run one `rev-list` invocation and return its standard output.
fn rev_list(repository_root: &Path, arguments: &[String]) -> Result<GitText, GitError> {
    let reply = command::query(repository_root, arguments)?.success()?;
    GitText::decode(reply.source, reply.output.stdout)
}

fn scoped_patch_command_output(
    git_command_output_availability: GitCommandOutputAvailability,
) -> Result<Output, ScopedPatchComparisonError> {
    match git_command_output_availability {
        GitCommandOutputAvailability::Available(output) => Ok(output),
        GitCommandOutputAvailability::Unavailable(error) => Err(GitError::Io(error).into()),
    }
}

/// Replay the phase from `phase_start_head` onto the target. No reserved file may change or
/// conflict. The copies must form one interval in the first-parent history of the affected files.
/// If this proof fails, try each part between merges of target history.
/// Ancestry proves shared commits. Each other part needs the same replay and position checks.
/// A merge that separates parts must match Git's merge in the reservation.
pub(crate) fn scoped_patch_equivalence(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    scopes: &ReservationScopeSet,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
) -> Result<ScopedPatchComparison, GitError> {
    scoped_patch_equivalence_with_target_history(
        repository_root,
        phase_start_head,
        scopes,
        protected_tip,
        target,
        ScopedPatchTargetHistory::NeedsGitQueries,
    )
}

/// Compare scoped changes while reusing an admitted phase-start ancestry result.
pub(crate) fn scoped_patch_equivalence_with_target_history(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    scopes: &ReservationScopeSet,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    target_history: ScopedPatchTargetHistory<'_>,
) -> Result<ScopedPatchComparison, GitError> {
    match compare_scoped_patch(
        repository_root,
        phase_start_head,
        scopes,
        protected_tip,
        target,
        target_history,
    ) {
        Ok(scoped_patch_comparison) => Ok(scoped_patch_comparison),
        Err(
            ScopedPatchComparisonError::Git(GitError::Io(_))
            | ScopedPatchComparisonError::ReplayFailed(_)
            | ScopedPatchComparisonError::CoverageUnavailable,
        ) => Ok(ScopedPatchComparison::Unavailable),
        Err(ScopedPatchComparisonError::Git(error)) => Err(error),
    }
}

/// Compare the scoped changes of the phase with `target`.
///
/// `ScopedPatchComparisonError::ReplayFailed` keeps the failed Git command for `release`.
pub(crate) fn compare_scoped_patch(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    scopes: &ReservationScopeSet,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    target_history: ScopedPatchTargetHistory<'_>,
) -> Result<ScopedPatchComparison, ScopedPatchComparisonError> {
    let comparison = compare_scoped_range(
        repository_root,
        phase_start_head,
        scopes,
        ScopedRange::Phase(protected_tip),
        target,
        target_history,
    )?;
    let result = match comparison {
        ScopedRangeComparison::Unrelated => return Ok(ScopedPatchComparison::Different),
        ScopedRangeComparison::NoChanges => {
            return scoped_content_comparison(repository_root, protected_tip, scopes, target);
        },
        ScopedRangeComparison::Compared(result) => result,
    };
    if result != ScopedPatchComparison::Different
        || matches!(
            target_history,
            ScopedPatchTargetHistory::MappedDestinations { .. }
        )
    {
        return Ok(result);
    }
    let proof = prove_phase_parts(
        repository_root,
        phase_start_head,
        scopes,
        protected_tip,
        target,
        PhaseChangeEvidence::Known,
    )?;
    Ok(match proof {
        PhasePartsProof::Proven => ScopedPatchComparison::Equivalent,
        PhasePartsProof::Unavailable => ScopedPatchComparison::Unavailable,
        PhasePartsProof::NoPartition | PhasePartsProof::Unproven(_) => {
            ScopedPatchComparison::Different
        },
    })
}

/// The first part without a proof, starting at the protected tip.
pub(crate) enum UnprovenPhasePart {
    /// The target lacks proof for this range.
    Commits {
        start: GitObjectId,
        last:  GitObjectId,
    },
    /// Git reports a conflict or produces a different result in the reserved files.
    Merge(GitObjectId),
}

/// Repeat the proof for a release notice. A failed read gives no notice.
pub(crate) fn first_unproven_part(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    scopes: &ReservationScopeSet,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
) -> Option<UnprovenPhasePart> {
    match prove_phase_parts(
        repository_root,
        phase_start_head,
        scopes,
        protected_tip,
        target,
        PhaseChangeEvidence::CheckForNotice,
    ) {
        Ok(PhasePartsProof::Unproven(part)) => Some(part),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum PhaseChangeEvidence {
    Known,
    CheckForNotice,
}

enum PhasePartsProof {
    NoPartition,
    Proven,
    Unproven(UnprovenPhasePart),
    Unavailable,
}

enum PhasePart<'a> {
    Commits {
        start: &'a GitObjectId,
        last:  &'a GitObjectId,
    },
    Cut {
        commit: &'a GitObjectId,
        first:  &'a GitObjectId,
        second: &'a GitObjectId,
    },
}

/// Walk from `tip` through the commits in `parents`, which neither `phase_start_head` nor the
/// target reaches.
///
/// A merge of two such branches stops the division, and the function returns no `PhasePart`. The
/// tree at a `PhasePart::Cut` can already contain the changes of the other branch. A replay from
/// that tree would miss those changes. A merge of such a branch with `phase_start_head` also
/// stops the division. The branch can start earlier, and its tree can hide a later reversal of a
/// change from `phase_start_head`. A merge of the target with `phase_start_head` is a
/// `PhasePart::Cut`, because no commit in `parents` is below it. Each remaining merge must have
/// two parents and becomes a `PhasePart::Cut`.
fn phase_parts<'a>(
    parents: &'a HashMap<GitObjectId, Vec<GitObjectId>>,
    tip: &'a GitObjectId,
    phase_start_head: &GitObjectId,
) -> Vec<PhasePart<'a>> {
    let mut parts = Vec::new();
    let mut last = tip;
    let mut current = tip;
    while let Some(predecessors) = parents.get(current) {
        let (first, second) = match predecessors.as_slice() {
            [parent] => {
                current = parent;
                continue;
            },
            [first, second] => (first, second),
            _ => return Vec::new(),
        };
        let next = match (parents.contains_key(first), parents.contains_key(second)) {
            (true, false) if second != phase_start_head => Some(first),
            (false, true) if first != phase_start_head => Some(second),
            (false, false) => None,
            _ => return Vec::new(),
        };
        if current != last {
            parts.push(PhasePart::Commits {
                start: current,
                last,
            });
        }
        parts.push(PhasePart::Cut {
            commit: current,
            first,
            second,
        });
        let Some(parent) = next else { return parts };
        last = parent;
        current = parent;
    }
    if !parts.is_empty() {
        parts.push(PhasePart::Commits {
            start: current,
            last,
        });
    }
    parts
}

fn prove_phase_parts(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    scopes: &ReservationScopeSet,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    evidence: PhaseChangeEvidence,
) -> Result<PhasePartsProof, ScopedPatchComparisonError> {
    let parents = target_introductions::parents_by_commit(
        repository_root,
        protected_tip,
        [phase_start_head, target],
    )?;
    let parts = phase_parts(&parents, protected_tip, phase_start_head);
    if parts.is_empty() {
        return Ok(PhasePartsProof::NoPartition);
    }
    if matches!(evidence, PhaseChangeEvidence::CheckForNotice) {
        match protected_scoped_changes(repository_root, phase_start_head, scopes, protected_tip)? {
            ProtectedScopedChanges::NoChanges => return Ok(PhasePartsProof::NoPartition),
            ProtectedScopedChanges::Unreadable => return Ok(PhasePartsProof::Unavailable),
            ProtectedScopedChanges::Affected { .. } => {},
        }
    }
    for part in parts {
        let unproven = match part {
            PhasePart::Commits { start, last } => match compare_scoped_range(
                repository_root,
                start,
                scopes,
                ScopedRange::Part(last),
                target,
                ScopedPatchTargetHistory::NeedsGitQueries,
            )? {
                ScopedRangeComparison::NoChanges
                | ScopedRangeComparison::Compared(ScopedPatchComparison::Equivalent) => continue,
                ScopedRangeComparison::Compared(ScopedPatchComparison::Unavailable) => {
                    return Ok(PhasePartsProof::Unavailable);
                },
                ScopedRangeComparison::Unrelated
                | ScopedRangeComparison::Compared(ScopedPatchComparison::Different) => {
                    UnprovenPhasePart::Commits {
                        start: start.clone(),
                        last:  last.clone(),
                    }
                },
            },
            PhasePart::Cut {
                commit,
                first,
                second,
            } => match compare_merged_tree(
                repository_root,
                ScopedReplayBase::RealMergeBase,
                (first, second),
                commit,
                scopes,
                ScopedReplayRenameDetection::RequiredForProtectedRename,
                ScopedReplayConflicts::Reported,
            )? {
                ProtectedChangeReplay::Contained => continue,
                ProtectedChangeReplay::Unavailable => return Ok(PhasePartsProof::Unavailable),
                ProtectedChangeReplay::Missing | ProtectedChangeReplay::Conflict => {
                    UnprovenPhasePart::Merge(commit.clone())
                },
            },
        };
        return Ok(PhasePartsProof::Unproven(unproven));
    }
    Ok(PhasePartsProof::Proven)
}

#[derive(Clone, Copy)]
enum ScopedRange<'a> {
    Phase(&'a GitObjectId),
    Part(&'a GitObjectId),
}

impl<'a> ScopedRange<'a> {
    const fn tip(self) -> &'a GitObjectId {
        match self {
            Self::Phase(tip) | Self::Part(tip) => tip,
        }
    }
}

enum ScopedRangeComparison {
    Unrelated,
    NoChanges,
    Compared(ScopedPatchComparison),
}

fn compare_scoped_range(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    scopes: &ReservationScopeSet,
    range: ScopedRange<'_>,
    target: &GitObjectId,
    target_history: ScopedPatchTargetHistory<'_>,
) -> Result<ScopedRangeComparison, ScopedPatchComparisonError> {
    let protected_tip = range.tip();
    let InitialScopedPatchEvidence {
        history_relationship,
        protected_scoped_changes,
        protected_scoped_replay,
    } = initial_scoped_patch_evidence(
        repository_root,
        phase_start_head,
        scopes,
        protected_tip,
        target,
        target_history,
    );
    match history_relationship? {
        HistoryRelationship::Shared => {},
        HistoryRelationship::Unrelated => return Ok(ScopedRangeComparison::Unrelated),
        HistoryRelationship::Unavailable => {
            return Ok(Compared(ScopedPatchComparison::Unavailable));
        },
    }

    let (affected_paths, scoped_replay_rename_detection) = match protected_scoped_changes? {
        ProtectedScopedChanges::NoChanges => {
            return Ok(ScopedRangeComparison::NoChanges);
        },
        ProtectedScopedChanges::Affected {
            paths,
            scoped_replay_rename_detection,
        } => (paths, scoped_replay_rename_detection),
        ProtectedScopedChanges::Unreadable => {
            return Ok(Compared(ScopedPatchComparison::Unavailable));
        },
    };

    let locate_target_scoped_commits = || {
        if let ScopedPatchTargetHistory::MappedDestinations { commits } = target_history {
            return Ok(CompleteChangeSearch::Located(if commits.is_empty() {
                TargetScopedChangePosition::Unproven
            } else {
                TargetScopedChangePosition::Contiguous
            }));
        }
        target_scoped_change_position(
            repository_root,
            phase_start_head,
            range,
            target,
            &affected_paths,
            scopes,
            scoped_replay_rename_detection,
        )
    };
    let (complete_change_search, protected_scoped_change) = match (
        scoped_replay_rename_detection,
        protected_scoped_replay,
    ) {
        (
            ScopedReplayRenameDetection::DisabledWithoutProtectedRename,
            ProtectedScopedReplayState::EvaluatedAssumingNoRename(protected_scoped_change),
        ) => (locate_target_scoped_commits(), protected_scoped_change),
        (
            scoped_replay_rename_detection
            @ ScopedReplayRenameDetection::RequiredForProtectedRename,
            ProtectedScopedReplayState::EvaluatedAssumingNoRename(_),
        )
        | (
            scoped_replay_rename_detection,
            ProtectedScopedReplayState::RequiredAfterRenameClassification,
        ) => concurrent_scoped_patch_reads(
            repository_root,
            locate_target_scoped_commits,
            "locate target scoped commits",
            || {
                target_contains_protected_scoped_change(
                    repository_root,
                    phase_start_head,
                    protected_tip,
                    target,
                    scopes,
                    scoped_replay_rename_detection,
                )
            },
            "replay the protected scoped change",
        ),
    };
    require_contiguous_position(complete_change_search?, protected_scoped_change, |paths| {
        separate_paths_position(
            repository_root,
            phase_start_head,
            protected_tip,
            target,
            &affected_paths,
            paths,
        )
    })
    .map(Compared)
}

/// Return an error in `protected_scoped_change` unchanged. An `Equivalent` result also needs
/// `TargetScopedChangePosition::Contiguous`.
///
/// `locate_separate_paths` starts Git, so it runs only when the target has the complete change.
fn require_contiguous_position(
    search: CompleteChangeSearch,
    protected_scoped_change: Result<ScopedPatchComparison, ScopedPatchComparisonError>,
    locate_separate_paths: impl FnOnce(
        &PathComparison,
    )
        -> Result<TargetScopedChangePosition, ScopedPatchComparisonError>,
) -> Result<ScopedPatchComparison, ScopedPatchComparisonError> {
    // A failed replay must not become `Different`, because `Different` starts `prove_phase_parts`.
    let replay = protected_scoped_change?;
    if replay != ScopedPatchComparison::Equivalent {
        return Ok(replay);
    }
    let position = match search {
        CompleteChangeSearch::Located(position) => position,
        CompleteChangeSearch::Unresolved(comparison) => locate_separate_paths(&comparison)?,
    };
    match position {
        TargetScopedChangePosition::Contiguous => Ok(replay),
        TargetScopedChangePosition::Absent
        | TargetScopedChangePosition::Separated
        | TargetScopedChangePosition::Unproven => Ok(ScopedPatchComparison::Different),
    }
}

fn initial_scoped_patch_evidence(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    scopes: &ReservationScopeSet,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    target_history: ScopedPatchTargetHistory<'_>,
) -> InitialScopedPatchEvidence {
    match target_history {
        ScopedPatchTargetHistory::ProvenFirstParentInterval { commits } => {
            debug_assert!(commits.iter().all(|commit| commit != phase_start_head));
            let (protected_scoped_changes, protected_scoped_replay) = concurrent_scoped_patch_reads(
                repository_root,
                || {
                    protected_scoped_changes(
                        repository_root,
                        phase_start_head,
                        scopes,
                        protected_tip,
                    )
                },
                "identify protected scoped paths",
                || {
                    target_contains_protected_scoped_change(
                        repository_root,
                        phase_start_head,
                        protected_tip,
                        target,
                        scopes,
                        ScopedReplayRenameDetection::DisabledWithoutProtectedRename,
                    )
                },
                "replay the protected scoped change without renames",
            );
            InitialScopedPatchEvidence {
                history_relationship: Ok(HistoryRelationship::Shared),
                protected_scoped_changes,
                protected_scoped_replay: ProtectedScopedReplayState::EvaluatedAssumingNoRename(
                    protected_scoped_replay,
                ),
            }
        },
        ScopedPatchTargetHistory::NeedsGitQueries
        | ScopedPatchTargetHistory::MappedDestinations { .. } => {
            let (history_relationship, protected_scoped_changes) = concurrent_scoped_patch_reads(
                repository_root,
                || history_relationship(repository_root, phase_start_head, target),
                "compare scoped history",
                || {
                    protected_scoped_changes(
                        repository_root,
                        phase_start_head,
                        scopes,
                        protected_tip,
                    )
                },
                "identify protected scoped paths",
            );
            InitialScopedPatchEvidence {
                history_relationship,
                protected_scoped_changes,
                protected_scoped_replay:
                    ProtectedScopedReplayState::RequiredAfterRenameClassification,
            }
        },
    }
}

fn history_relationship(
    repository_root: &Path,
    left: &GitObjectId,
    right: &GitObjectId,
) -> Result<HistoryRelationship, ScopedPatchComparisonError> {
    // `left == right` proves shared history because a commit is its own merge base.
    if left == right {
        return Ok(HistoryRelationship::Shared);
    }
    let left = left.to_string();
    let right = right.to_string();
    let output = scoped_patch_command_output(
        command::git_output(repository_root, [GIT_MERGE_BASE_COMMAND, &left, &right]).into(),
    )?;
    if output.status.success() {
        Ok(HistoryRelationship::Shared)
    } else if output.status.code() == Some(GIT_NO_MERGE_BASE_EXIT_CODE) {
        Ok(HistoryRelationship::Unrelated)
    } else {
        Ok(HistoryRelationship::Unavailable)
    }
}

/// The real merge base reveals lines that main removed and the holder restored.
/// Main can keep a copy even when it merges the holder's revert.
/// Replay from the original commit reveals the removal.
fn shared_history_coverage(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    target_history: &TargetFirstParentHistory,
    scopes: &ReservationScopeSet,
    rename_detection: ScopedReplayRenameDetection,
) -> Result<ReplayCoverage, ScopedPatchComparisonError> {
    if matches!(
        rename_detection,
        ScopedReplayRenameDetection::RequiredForProtectedRename
    ) {
        return Ok(ReplayCoverage::NeedsFullHistory);
    }
    let coverage = |base: ScopedReplayBase<'_>| {
        replay_protected_change(
            repository_root,
            base,
            protected_tip,
            target,
            scopes,
            rename_detection,
            ScopedReplayConflicts::Reported,
        )?
        .coverage_result(
            ReplayCoverage::CanFilterSharedHistory,
            ReplayCoverage::NeedsFullHistory,
        )
    };
    if matches!(
        coverage(ScopedReplayBase::RealMergeBase)?,
        ReplayCoverage::NeedsFullHistory
    ) {
        return Ok(ReplayCoverage::NeedsFullHistory);
    }
    let commits = scoped_commits_off_target_first_parent(
        repository_root,
        phase_start_head,
        protected_tip,
        target_history,
        scopes,
    )
    .map_err(|_| ScopedPatchComparisonError::CoverageUnavailable)?;
    for commit in &commits {
        if matches!(
            coverage(ScopedReplayBase::Commit(commit))?,
            ReplayCoverage::NeedsFullHistory
        ) {
            return Ok(ReplayCoverage::NeedsFullHistory);
        }
    }
    Ok(ReplayCoverage::CanFilterSharedHistory)
}

/// List scoped phase commits outside the target's first-parent line.
/// Keep commits from merged branches because main can retain a copy after a revert.
fn scoped_commits_off_target_first_parent(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    protected_tip: &GitObjectId,
    target_history: &TargetFirstParentHistory,
    scopes: &ReservationScopeSet,
) -> Result<Vec<GitObjectId>, GitError> {
    let mut arguments = vec![
        GIT_REV_LIST_COMMAND.to_owned(),
        GIT_FULL_HISTORY_ARG.to_owned(),
        protected_tip.to_string(),
        format!("{GIT_EXCLUDE_REVISION_PREFIX}{phase_start_head}"),
        GIT_PATHSPEC_SEPARATOR.to_owned(),
    ];
    arguments.extend(scope_pathspecs(scopes));
    let reply = command::query(repository_root, arguments)?.success()?;
    let mut commits = GitOutputSource::Child(&reply.source).commits(reply.output.stdout)?;
    let first_parent_commits = target_history.commits.iter().collect::<HashSet<_>>();
    commits.retain(|commit| !first_parent_commits.contains(commit));
    Ok(commits)
}

/// Read the paths of all phase commits outside the first-parent line in one process.
fn phase_path_log(
    repository_root: &Path,
    commits: &[&GitObjectId],
) -> Result<GitReply, ScopedPatchComparisonError> {
    let mut input = String::new();
    for commit in commits {
        let _ = writeln!(input, "{commit}");
    }
    let mut arguments = path_log_arguments();
    arguments.extend([
        GIT_STDIN_ARG.to_owned(),
        GIT_NO_WALK_UNSORTED_ARG.to_owned(),
        GIT_MERGE_DIFF_PER_PARENT_ARG.to_owned(),
        GIT_ROOT_ARG.to_owned(),
        GIT_IGNORE_NO_SUBMODULES_ARG.to_owned(),
    ]);
    Ok(command::query_with_input(repository_root, &arguments, input.as_bytes())?.success()?)
}

enum RestoredFiles {
    Kept,
    Lost,
}

#[derive(Clone, Copy)]
enum RestorationHistory<'commit> {
    FollowsLatestMain(&'commit GitObjectId),
    DifferentFirstParentBase,
}

/// Whether `target` keeps each file that main changed and the phase restored.
/// `phase_commits` gives the shared commits in `first_parent_commits`.
fn restored_files_contained(
    repository_root: &Path,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    scopes: &ReservationScopeSet,
    affected_paths: &[String],
    first_parent_commits: &[LoggedCommit<'_>],
    phase_commits: &HashSet<GitObjectId>,
) -> Result<RestoredFiles, ScopedPatchComparisonError> {
    let shared = first_parent_commits
        .iter()
        .filter(|commit| phase_commits.contains(&commit.id));
    let Some(latest) = shared.clone().next() else {
        return Ok(RestoredFiles::Kept);
    };
    let candidates = |path: &&[u8]| {
        scopes.covers_path(path)
            && !affected_paths
                .iter()
                .any(|affected| affected.as_bytes() == *path)
    };
    let shared_paths = shared
        .clone()
        .flat_map(|commit| commit.paths.iter().copied())
        .filter(candidates)
        .collect::<HashSet<_>>();
    if shared_paths.is_empty() {
        return Ok(RestoredFiles::Kept);
    }
    let main_commits = first_parent_commits
        .iter()
        .map(|commit| &commit.id)
        .collect::<HashSet<_>>();
    let commits_off_main = phase_commits
        .iter()
        .filter(|commit| !main_commits.contains(*commit))
        .collect::<Vec<_>>();
    if commits_off_main.is_empty() {
        return Ok(RestoredFiles::Kept);
    }
    let log = phase_path_log(repository_root, &commits_off_main)
        .map_err(|_| ScopedPatchComparisonError::CoverageUnavailable)?;
    let mut changes = parse_logged_commits(GitOutputSource::Child(&log.source), &log.output.stdout)
        .map_err(|_| ScopedPatchComparisonError::CoverageUnavailable)?;
    // Git groups the records of a merge. If all parents match, Git gives one empty record.
    changes.dedup_by(|next, first| {
        if next.id != first.id {
            return false;
        }
        first.paths.append(&mut next.paths);
        true
    });
    // --no-walk=unsorted preserves the input order.
    if changes.iter().map(|change| &change.id).ne(commits_off_main) {
        return Err(ScopedPatchComparisonError::CoverageUnavailable);
    }
    let restored = changes
        .iter()
        .flat_map(|commit| commit.paths.iter().copied())
        .filter(|path| shared_paths.contains(path))
        .collect::<HashSet<_>>();
    if restored.is_empty() {
        return Ok(RestoredFiles::Kept);
    }
    let changes_restored_file =
        |commit: &LoggedCommit<'_>| commit.paths.iter().any(|path| restored.contains(path));
    let history = restorations_follow_main(&changes, &latest.id, changes_restored_file);
    for commit in shared.filter(|commit| changes_restored_file(commit)) {
        if matches!(
            restoration_contained(
                repository_root,
                &commit.id,
                history,
                protected_tip,
                target,
                scopes,
            )?,
            RestoredFiles::Lost
        ) {
            return Ok(RestoredFiles::Lost);
        }
    }
    Ok(RestoredFiles::Kept)
}

/// Whether each commit in `changes` that changed a restored file descends from `latest` through
/// first parents.
fn restorations_follow_main<'commit>(
    changes: &[LoggedCommit<'_>],
    latest: &'commit GitObjectId,
    changes_restored_file: impl Fn(&LoggedCommit<'_>) -> bool,
) -> RestorationHistory<'commit> {
    let by_id = changes
        .iter()
        .map(|change| (&change.id, change))
        .collect::<HashMap<_, _>>();
    let mut visited = HashSet::new();
    for change in changes
        .iter()
        .filter(|change| changes_restored_file(change))
    {
        let mut current = change;
        // Earlier walks already reached the latest shared main commit.
        while visited.insert(&current.id) {
            let Some(parent) = current.parents.first() else {
                return RestorationHistory::DifferentFirstParentBase;
            };
            if parent == latest {
                break;
            }
            let Some(previous) = by_id.get(parent) else {
                return RestorationHistory::DifferentFirstParentBase;
            };
            current = previous;
        }
    }
    RestorationHistory::FollowsLatestMain(latest)
}

fn restoration_contained(
    repository_root: &Path,
    base: &GitObjectId,
    history: RestorationHistory<'_>,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    scopes: &ReservationScopeSet,
) -> Result<RestoredFiles, ScopedPatchComparisonError> {
    let base_commit = ScopedReplayBase::Commit(base);
    let renames = ScopedReplayRenameDetection::DisabledWithoutProtectedRename;
    let conflicts = ScopedReplayConflicts::KeepTargetLines;
    let tree = match scoped_merge_tree(
        repository_root,
        base_commit,
        (target, protected_tip),
        scopes,
        renames,
        conflicts,
    )? {
        ScopedMergeTree::Merged(tree) => tree,
        ScopedMergeTree::Conflict => return Ok(RestoredFiles::Lost),
        ScopedMergeTree::Unavailable => {
            return Err(ScopedPatchComparisonError::CoverageUnavailable);
        },
    };
    let comparison = compare_scoped_trees(repository_root, &tree, target, scopes)?;
    // Main can undo an edit before the holder starts and repeat it later.
    // If replay of main alone gives the same tree, the holder adds no missing change.
    let comparison = match (comparison, history) {
        (ProtectedChangeReplay::Missing, RestorationHistory::FollowsLatestMain(latest))
            if base != latest =>
        {
            compare_merged_tree(
                repository_root,
                base_commit,
                (target, latest),
                &tree,
                scopes,
                renames,
                conflicts,
            )?
        },
        (result, _) => result,
    };
    comparison.coverage_result(RestoredFiles::Kept, RestoredFiles::Lost)
}

fn target_contains_protected_scoped_change(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    scopes: &ReservationScopeSet,
    scoped_replay_rename_detection: ScopedReplayRenameDetection,
) -> Result<ScopedPatchComparison, ScopedPatchComparisonError> {
    let replay = replay_protected_change(
        repository_root,
        ScopedReplayBase::Commit(phase_start_head),
        protected_tip,
        target,
        scopes,
        scoped_replay_rename_detection,
        ScopedReplayConflicts::Reported,
    )?;
    Ok(match replay {
        ProtectedChangeReplay::Contained => ScopedPatchComparison::Equivalent,
        ProtectedChangeReplay::Conflict | ProtectedChangeReplay::Missing => {
            ScopedPatchComparison::Different
        },
        ProtectedChangeReplay::Unavailable => ScopedPatchComparison::Unavailable,
    })
}

/// The result of a replay of the protected scoped change on a target.
pub(super) enum ProtectedChangeReplay {
    /// The replay changes no scoped file.
    Contained,
    /// The change conflicts with the target in a scoped file.
    Conflict,
    /// The change applies, and it changes a scoped file of the target.
    Missing,
    /// Git could not replay the change.
    Unavailable,
}

impl ProtectedChangeReplay {
    fn coverage_result<T>(self, contained: T, missing: T) -> Result<T, ScopedPatchComparisonError> {
        match self {
            Self::Contained => Ok(contained),
            Self::Conflict | Self::Missing => Ok(missing),
            Self::Unavailable => Err(ScopedPatchComparisonError::CoverageUnavailable),
        }
    }
}

/// What a replay does with lines that the protected change and the target both changed.
#[derive(Clone, Copy)]
pub(super) enum ScopedReplayConflicts {
    /// The replay gives `ProtectedChangeReplay::Conflict`.
    Reported,
    /// The replay keeps the lines of the target. A file that one side removed is still a conflict.
    KeepTargetLines,
}

/// The base that Git uses to compare the protected tip and the target.
#[derive(Clone, Copy)]
pub(super) enum ScopedReplayBase<'commit> {
    Commit(&'commit GitObjectId),
    RealMergeBase,
}

pub(super) fn replay_protected_change(
    repository_root: &Path,
    base: ScopedReplayBase<'_>,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    scopes: &ReservationScopeSet,
    scoped_replay_rename_detection: ScopedReplayRenameDetection,
    scoped_replay_conflicts: ScopedReplayConflicts,
) -> Result<ProtectedChangeReplay, ScopedPatchComparisonError> {
    compare_merged_tree(
        repository_root,
        base,
        (target, protected_tip),
        target,
        scopes,
        scoped_replay_rename_detection,
        scoped_replay_conflicts,
    )
}

enum ScopedMergeTree {
    Merged(GitObjectId),
    Conflict,
    Unavailable,
}

/// Compare Git's merge of the parents with the expected tree in the reservation.
fn compare_merged_tree(
    repository_root: &Path,
    base: ScopedReplayBase<'_>,
    (first, second): (&GitObjectId, &GitObjectId),
    expected: &GitObjectId,
    scopes: &ReservationScopeSet,
    scoped_replay_rename_detection: ScopedReplayRenameDetection,
    scoped_replay_conflicts: ScopedReplayConflicts,
) -> Result<ProtectedChangeReplay, ScopedPatchComparisonError> {
    match scoped_merge_tree(
        repository_root,
        base,
        (first, second),
        scopes,
        scoped_replay_rename_detection,
        scoped_replay_conflicts,
    )? {
        ScopedMergeTree::Merged(tree) => {
            compare_scoped_trees(repository_root, &tree, expected, scopes)
        },
        ScopedMergeTree::Conflict => Ok(ProtectedChangeReplay::Conflict),
        ScopedMergeTree::Unavailable => Ok(ProtectedChangeReplay::Unavailable),
    }
}

fn scoped_merge_tree(
    repository_root: &Path,
    base: ScopedReplayBase<'_>,
    (first, second): (&GitObjectId, &GitObjectId),
    scopes: &ReservationScopeSet,
    scoped_replay_rename_detection: ScopedReplayRenameDetection,
    scoped_replay_conflicts: ScopedReplayConflicts,
) -> Result<ScopedMergeTree, ScopedPatchComparisonError> {
    let mut replay_arguments = vec![
        GIT_MERGE_TREE_COMMAND.to_owned(),
        GIT_WRITE_TREE_ARG.to_owned(),
        GIT_NUL_TERMINATED_ARG.to_owned(),
    ];
    match scoped_replay_rename_detection {
        ScopedReplayRenameDetection::DisabledWithoutProtectedRename => {
            replay_arguments.push(GIT_STRATEGY_OPTION_NO_RENAMES_ARG.to_owned());
        },
        ScopedReplayRenameDetection::RequiredForProtectedRename => {},
    }
    match scoped_replay_conflicts {
        ScopedReplayConflicts::KeepTargetLines => {
            replay_arguments.push(GIT_STRATEGY_OPTION_OURS_ARG.to_owned());
        },
        ScopedReplayConflicts::Reported => {},
    }
    if let ScopedReplayBase::Commit(commit) = base {
        replay_arguments.push(format!("{GIT_MERGE_BASE_ARG_PREFIX}{commit}"));
    }
    replay_arguments.extend([first.to_string(), second.to_string()]);
    let started = Instant::now();
    let replay_output = scoped_patch_command_output(
        command::git_output_dynamic(repository_root, &replay_arguments).into(),
    )
    .map_err(|_| ScopedPatchComparisonError::ReplayFailed(GIT_MERGE_TREE_COMMAND))?;
    scoped_merge_reply(
        replay_output.status.code(),
        &replay_output.stdout,
        scopes,
        [first, second],
        started.elapsed(),
    )
}

fn scoped_merge_reply(
    status: Option<i32>,
    output: &[u8],
    scopes: &ReservationScopeSet,
    parents: [&GitObjectId; 2],
    elapsed: Duration,
) -> Result<ScopedMergeTree, ScopedPatchComparisonError> {
    match status {
        Some(GIT_MERGE_TREE_CLEAN_EXIT_CODE) => {},
        Some(GIT_MERGE_TREE_CONFLICT_EXIT_CODE) => {
            match conflict::scoped_merge_conflict_coverage(output, scopes, parents) {
                ScopedMergeConflictCoverage::OutsideReservationScopes => {},
                ScopedMergeConflictCoverage::CoveredByReservation
                | ScopedMergeConflictCoverage::DisplacedReservedFile => {
                    timing::record_merge(MergePurpose::ScopedPatch, elapsed);
                    return Ok(ScopedMergeTree::Conflict);
                },
                ScopedMergeConflictCoverage::Unreadable => {
                    return Ok(ScopedMergeTree::Unavailable);
                },
            }
        },
        _ => {
            return Err(ScopedPatchComparisonError::ReplayFailed(
                GIT_MERGE_TREE_COMMAND,
            ));
        },
    }
    let Some(replayed_tree) = output.split(|byte| *byte == b'\0').next() else {
        return Ok(ScopedMergeTree::Unavailable);
    };
    let Ok(replayed_tree) = str::from_utf8(replayed_tree) else {
        return Ok(ScopedMergeTree::Unavailable);
    };
    let Ok(replayed_tree) = replayed_tree.parse::<GitObjectId>() else {
        return Ok(ScopedMergeTree::Unavailable);
    };
    timing::record_merge(MergePurpose::ScopedPatch, elapsed);
    Ok(ScopedMergeTree::Merged(replayed_tree))
}

fn compare_scoped_trees(
    repository_root: &Path,
    replayed_tree: &GitObjectId,
    expected: &GitObjectId,
    scopes: &ReservationScopeSet,
) -> Result<ProtectedChangeReplay, ScopedPatchComparisonError> {
    let diff_output = scoped_name_diff(repository_root, replayed_tree, expected, scopes)
        .map_err(|_| ScopedPatchComparisonError::ReplayFailed(GIT_DIFF_COMMAND))?;
    if !diff_output.status.success() {
        return Err(ScopedPatchComparisonError::ReplayFailed(GIT_DIFF_COMMAND));
    }
    Ok(if diff_output.stdout.is_empty() {
        ProtectedChangeReplay::Contained
    } else {
        ProtectedChangeReplay::Missing
    })
}

/// List the paths of `scopes` that differ between two trees. A NUL ends each path.
pub(super) fn scoped_name_diff(
    repository_root: &Path,
    left: &GitObjectId,
    right: &GitObjectId,
    scopes: &ReservationScopeSet,
) -> Result<Output, ScopedPatchComparisonError> {
    let mut arguments = vec![
        GIT_DIFF_COMMAND.to_owned(),
        GIT_NAME_ONLY_ARG.to_owned(),
        GIT_NUL_TERMINATED_ARG.to_owned(),
        GIT_NO_RENAMES_ARG.to_owned(),
        GIT_IGNORE_NO_SUBMODULES_ARG.to_owned(),
        left.to_string(),
        right.to_string(),
        GIT_PATHSPEC_SEPARATOR.to_owned(),
    ];
    arguments.extend(scope_pathspecs(scopes));
    scoped_patch_command_output(command::git_output_dynamic(repository_root, &arguments).into())
}

fn read_target_history(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    affected_paths: &[String],
) -> (
    Result<GitReply, ScopedPatchComparisonError>,
    Result<ScopedSymmetricDifference, ScopedPatchComparisonError>,
) {
    concurrent_scoped_patch_reads(
        repository_root,
        || target_first_parent_log(repository_root, phase_start_head, target),
        "walk target first-parent history",
        || {
            scoped_symmetric_difference(
                repository_root,
                phase_start_head,
                protected_tip,
                target,
                affected_paths,
            )
        },
        "compare protected and target scoped commits",
    )
}

fn target_scoped_change_position(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    range: ScopedRange<'_>,
    target: &GitObjectId,
    affected_paths: &[String],
    scopes: &ReservationScopeSet,
    rename_detection: ScopedReplayRenameDetection,
) -> Result<CompleteChangeSearch, ScopedPatchComparisonError> {
    let protected_tip = range.tip();
    let (log, difference) = read_target_history(
        repository_root,
        phase_start_head,
        protected_tip,
        target,
        affected_paths,
    );
    let log = log?;
    let first_parent_commits =
        parse_logged_commits(GitOutputSource::Child(&log.source), &log.output.stdout)?;
    let mut target_history =
        TargetFirstParentHistory::of_paths(&first_parent_commits, affected_paths);
    let mut symmetric_difference = difference?;
    let introductions = symmetric_difference.introductions(
        repository_root,
        phase_start_head,
        protected_tip,
        target,
        &target_history,
    )?;
    let mut cached_coverage = None;
    let mut coverage =
        |history: &TargetFirstParentHistory| -> Result<_, ScopedPatchComparisonError> {
            if let Some(replay_coverage) = cached_coverage {
                return Ok(replay_coverage);
            }
            let replay_coverage = shared_history_coverage(
                repository_root,
                phase_start_head,
                protected_tip,
                target,
                history,
                scopes,
                rename_detection,
            )?;
            cached_coverage = Some(replay_coverage);
            Ok(replay_coverage)
        };
    let ignored =
        symmetric_difference.ignored_target_commits(&target_history, &introductions, || {
            coverage(&target_history)
        })?;
    target_history.remove_scoped_commits(&ignored);
    let mut position = symmetric_difference.position(repository_root, &target_history)?;
    if !target_history.scoped_merges.is_empty()
        && symmetric_difference.needs_merge_roles(&position, rename_detection)
    {
        let roles = symmetric_difference.scoped_merge_roles(
            repository_root,
            phase_start_head,
            range,
            &target_history,
            &introductions,
            &position,
        )?;
        position = symmetric_difference.position_with_merge_roles(
            repository_root,
            &mut target_history,
            position,
            roles,
            coverage,
            |phase_commits| {
                restored_files_contained(
                    repository_root,
                    protected_tip,
                    target,
                    scopes,
                    affected_paths,
                    &first_parent_commits,
                    phase_commits,
                )
            },
        )?;
    }
    Ok(match position {
        TargetScopedChangePosition::Unproven => {
            CompleteChangeSearch::Unresolved(Box::new(PathComparison {
                log,
                introductions,
                ignored,
                protected_merges: symmetric_difference.protected_merges,
            }))
        },
        _ => CompleteChangeSearch::Located(position),
    })
}

/// Find the position when different target commits brought the paths of one change. For example,
/// one protected commit changed two files, and each file landed in its own commit.
///
/// Call it only when the replay shows that the target has the complete change. A path with one
/// target commit then needs no comparison, because no other commit can have brought its change.
/// One Git process reads the patches of all other paths. Their commits must be consecutive.
fn separate_paths_position(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    affected_paths: &[String],
    comparison: &PathComparison,
) -> Result<TargetScopedChangePosition, ScopedPatchComparisonError> {
    if let [_] = affected_paths {
        return Ok(TargetScopedChangePosition::Unproven);
    }
    let PathComparison {
        log,
        introductions,
        ignored,
        protected_merges,
    } = comparison;
    let first_parent_commits =
        parse_logged_commits(GitOutputSource::Child(&log.source), &log.output.stdout)?;
    let mut identified_commits = HashSet::new();
    let mut repeated_paths = Vec::new();
    for path in affected_paths {
        let mut path_history =
            TargetFirstParentHistory::of_paths(&first_parent_commits, std::slice::from_ref(path));
        if path_history.scoped_commits.is_empty() {
            return Ok(TargetScopedChangePosition::Unproven);
        }
        path_history.remove_scoped_commits(ignored);
        match path_history.scoped_commits.as_slice() {
            [] => {},
            [commit] => {
                identified_commits.insert(commit.clone());
            },
            _ => repeated_paths.push((path.as_str(), path_history)),
        }
    }
    let mut target_history =
        TargetFirstParentHistory::of_paths(&first_parent_commits, affected_paths);
    target_history.remove_scoped_commits(ignored);
    if !repeated_paths.is_empty() {
        let paths = repeated_paths
            .iter()
            .map(|(path, _)| *path)
            .collect::<Vec<_>>();
        let mut path_patches = PathPatches::read(
            repository_root,
            phase_start_head,
            protected_tip,
            target,
            &paths,
        )?;
        path_patches
            .protected
            .retain(|patch| !protected_merges.contains(&patch.commit));
        for (path, path_history) in &repeated_paths {
            let unmatched =
                UnmatchedCommits::of_path(path, &path_patches, path_history, introductions);
            match classify_target_phase_integration_commits(path_history, &unmatched) {
                TargetPhaseIntegrationCommits::Identified(commits) => {
                    identified_commits.extend(commits);
                },
                TargetPhaseIntegrationCommits::Unresolved => {
                    return Ok(TargetScopedChangePosition::Unproven);
                },
            }
        }
    }
    let scoped_commits = target_history
        .scoped_commits
        .iter()
        .filter(|commit| identified_commits.contains(*commit))
        .cloned()
        .collect::<Vec<_>>();
    scoped_commits_position(repository_root, &target_history, &scoped_commits)
}

/// Return `Contiguous` when no other scoped commit of the target is between `scoped_commits`, and
/// `Absent` when `scoped_commits` is empty.
fn scoped_commits_position(
    repository_root: &Path,
    target_history: &TargetFirstParentHistory,
    scoped_commits: &[GitObjectId],
) -> Result<TargetScopedChangePosition, ScopedPatchComparisonError> {
    if scoped_commits.is_empty() {
        return Ok(TargetScopedChangePosition::Absent);
    }
    let positions = scoped_commits
        .iter()
        .map(|scoped_commit| {
            target_history
                .scoped_commits
                .iter()
                .position(|target_commit| target_commit == scoped_commit)
                .ok_or_else(|| GitError::ScopedCommitMissingFromTargetWalk {
                    root:   repository_root.to_owned(),
                    commit: scoped_commit.clone(),
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if positions.windows(2).all(|pair| pair[1] == pair[0] + 1) {
        Ok(TargetScopedChangePosition::Contiguous)
    } else {
        Ok(TargetScopedChangePosition::Separated)
    }
}

fn classify_target_phase_integration_commits(
    target_history: &TargetFirstParentHistory,
    unmatched: &UnmatchedCommits,
) -> TargetPhaseIntegrationCommits {
    if target_history.scoped_commits.is_empty() {
        return TargetPhaseIntegrationCommits::Identified(Vec::new());
    }

    let mut identified_target_commits = target_history
        .scoped_commits
        .iter()
        .filter(|target_commit| !unmatched.target_unmatched_commits.contains(target_commit))
        .cloned()
        .collect::<Vec<_>>();

    if matches!(
        unmatched.protected_unmatched_commit,
        ProtectedUnmatchedCommit::Absent
    ) && !identified_target_commits.is_empty()
    {
        return TargetPhaseIntegrationCommits::Identified(identified_target_commits);
    }

    let unmatched_target_commits = target_history
        .scoped_commits
        .iter()
        .filter(|target_commit| !identified_target_commits.contains(target_commit))
        .cloned()
        .collect::<Vec<_>>();
    let [unmatched_target_commit] = unmatched_target_commits.as_slice() else {
        return TargetPhaseIntegrationCommits::Unresolved;
    };
    identified_target_commits.push(unmatched_target_commit.clone());
    let identified_target_commits = target_history
        .commits
        .iter()
        .filter(|target_commit| identified_target_commits.contains(target_commit))
        .cloned()
        .collect();
    TargetPhaseIntegrationCommits::Identified(identified_target_commits)
}

fn scoped_symmetric_difference(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
    affected_paths: &[String],
) -> Result<ScopedSymmetricDifference, ScopedPatchComparisonError> {
    let mut arguments = vec![
        GIT_REV_LIST_COMMAND.to_owned(),
        GIT_CHERRY_MARK_ARG.to_owned(),
        GIT_LEFT_RIGHT_ARG.to_owned(),
        GIT_NO_COMMIT_HEADER_ARG.to_owned(),
        GIT_MARKED_COMMIT_PARENTS_FORMAT_ARG.to_owned(),
        GIT_NO_RENAMES_ARG.to_owned(),
        format!("{protected_tip}{GIT_SYMMETRIC_RANGE_INFIX}{target}"),
        format!("{GIT_EXCLUDE_REVISION_PREFIX}{phase_start_head}"),
        GIT_PATHSPEC_SEPARATOR.to_owned(),
    ];
    arguments.extend(
        affected_paths
            .iter()
            .map(|path| format!("{GIT_LITERAL_TOP_PATHSPEC_PREFIX}{path}")),
    );
    let GitText {
        source: description,
        text: output,
    } = rev_list(repository_root, &arguments)?;
    let source = GitOutputSource::Child(&description);
    let mut protected_unmatched_commit = ProtectedUnmatchedCommit::Absent;
    let mut target_unmatched_commits = HashSet::new();
    let mut equivalent_commits = HashSet::new();
    let mut protected_merges = Vec::new();
    for line in output.lines() {
        let mut characters = line.chars();
        let Some(commit_mark) = characters.next() else {
            continue;
        };
        let mut fields = characters.as_str().split_whitespace();
        let Some(id) = fields.next() else {
            return Err(source.invalid_record(line.to_owned()).into());
        };
        let commit = source.object_id(id)?;
        match commit_mark {
            GIT_LEFT_COMMIT_MARK => {
                if fields.nth(1).is_some() {
                    protected_merges.push(commit);
                } else {
                    protected_unmatched_commit = ProtectedUnmatchedCommit::Present;
                }
            },
            GIT_RIGHT_COMMIT_MARK => {
                target_unmatched_commits.insert(commit);
            },
            GIT_EQUIVALENT_COMMIT_MARK => {
                equivalent_commits.insert(commit);
            },
            _ => {
                return Err(source.invalid_record(line.to_owned()).into());
            },
        }
    }
    Ok(ScopedSymmetricDifference {
        protected_merges,
        unmatched: UnmatchedCommits {
            protected_unmatched_commit,
            target_unmatched_commits,
        },
        equivalent_commits,
    })
}

fn path_log_arguments() -> Vec<String> {
    vec![
        GIT_LOG_COMMAND.to_owned(),
        GIT_NUL_TERMINATED_ARG.to_owned(),
        GIT_NAME_ONLY_ARG.to_owned(),
        GIT_NO_RENAMES_ARG.to_owned(),
        GIT_NO_SHOW_SIGNATURE_ARG.to_owned(),
        format!("--format=%x00{TARGET_FIRST_PARENT_RECORD_MARKER}%x00%H %P"),
    ]
}

fn target_first_parent_log(
    repository_root: &Path,
    excluded_ancestor: &GitObjectId,
    tip: &GitObjectId,
) -> Result<GitReply, ScopedPatchComparisonError> {
    let mut arguments = path_log_arguments();
    arguments.extend([
        GIT_FIRST_PARENT_ARG.to_owned(),
        tip.to_string(),
        format!("{GIT_EXCLUDE_REVISION_PREFIX}{excluded_ancestor}"),
        GIT_PATHSPEC_SEPARATOR.to_owned(),
    ]);
    Ok(command::query(repository_root, arguments)?.success()?)
}

fn parse_logged_commits<'log>(
    source: GitOutputSource<'_>,
    output: &'log [u8],
) -> Result<Vec<LoggedCommit<'log>>, ScopedPatchComparisonError> {
    let fields = output.split(|byte| *byte == b'\0').collect::<Vec<_>>();
    let mut commits = Vec::new();
    let mut index = 0;
    while index < fields.len() {
        while fields.get(index).is_some_and(|field| field.is_empty()) {
            index += 1;
        }
        if index == fields.len() {
            break;
        }
        if fields[index] != TARGET_FIRST_PARENT_RECORD_MARKER.as_bytes() {
            return Err(source
                .invalid_record(String::from_utf8_lossy(fields[index]).into_owned())
                .into());
        }
        index += 1;
        let Some(commit_field) = fields.get(index) else {
            return Err(source
                .invalid_record("target history ended before its commit".to_owned())
                .into());
        };
        index += 1;
        let mut commit_and_parents = str::from_utf8(commit_field)
            .map_err(|_| source.invalid_record(String::from_utf8_lossy(commit_field).into_owned()))?
            .split_whitespace()
            .map(|id| source.object_id(id))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter();
        let Some(id) = commit_and_parents.next() else {
            return Err(source
                .invalid_record("target history record named no commit".to_owned())
                .into());
        };
        let mut paths = Vec::new();
        while index < fields.len() {
            if fields[index].is_empty() {
                index += 1;
                if fields
                    .get(index)
                    .is_none_or(|field| *field == TARGET_FIRST_PARENT_RECORD_MARKER.as_bytes())
                {
                    break;
                }
                continue;
            }
            paths.push(fields[index].strip_prefix(b"\n").unwrap_or(fields[index]));
            index += 1;
        }
        commits.push(LoggedCommit {
            id,
            parents: commit_and_parents.collect(),
            paths,
        });
    }
    Ok(commits)
}

const TARGET_FIRST_PARENT_RECORD_MARKER: &str = "cargo-berth-target-first-parent";

/// Answer a protected phase that changed nothing inside its own scopes.
///
/// There is no scoped patch for the target to replay, so the question reduces to content: the
/// target contains this phase's scoped work exactly when its scoped content already matches the
/// protected tip's. A phase claiming paths it only read reaches here -- first-touch claiming and
/// drift widening both produce such reservations -- and a trunk that merely rebased the tip still
/// holds every byte it protected.
fn scoped_content_comparison(
    repository_root: &Path,
    protected_tip: &GitObjectId,
    scopes: &ReservationScopeSet,
    target: &GitObjectId,
) -> Result<ScopedPatchComparison, ScopedPatchComparisonError> {
    Ok(
        match self::protected_scoped_changes(repository_root, protected_tip, scopes, target)? {
            ProtectedScopedChanges::NoChanges => ScopedPatchComparison::Equivalent,
            ProtectedScopedChanges::Affected { .. } => ScopedPatchComparison::Different,
            ProtectedScopedChanges::Unreadable => ScopedPatchComparison::Unavailable,
        },
    )
}

fn protected_scoped_changes(
    repository_root: &Path,
    phase_start_head: &GitObjectId,
    scopes: &ReservationScopeSet,
    protected_tip: &GitObjectId,
) -> Result<ProtectedScopedChanges, ScopedPatchComparisonError> {
    let mut arguments = vec![
        GIT_DIFF_COMMAND.to_owned(),
        GIT_NAME_STATUS_ARG.to_owned(),
        GIT_NUL_TERMINATED_ARG.to_owned(),
        GIT_IGNORE_NO_SUBMODULES_ARG.to_owned(),
        phase_start_head.to_string(),
        protected_tip.to_string(),
        GIT_PATHSPEC_SEPARATOR.to_owned(),
    ];
    arguments.extend(scope_pathspecs(scopes));
    let reply = command::query(repository_root, arguments)?.success()?;
    let output = reply.output;
    let output_text = GitOutputSource::Child(&reply.source).text(output.stdout)?;
    let mut fields = output_text.split('\0');
    let mut affected_paths = Vec::new();
    let mut scoped_replay_rename_detection =
        ScopedReplayRenameDetection::DisabledWithoutProtectedRename;
    loop {
        let Some(status) = fields.next() else {
            return Ok(ProtectedScopedChanges::Unreadable);
        };
        if status.is_empty() {
            if fields.next().is_some() {
                return Ok(ProtectedScopedChanges::Unreadable);
            }
            break;
        }
        let Some(first_path) = fields.next() else {
            return Ok(ProtectedScopedChanges::Unreadable);
        };
        if first_path.is_empty() {
            return Ok(ProtectedScopedChanges::Unreadable);
        }
        if status.starts_with('R') {
            let Some(second_path) = fields.next() else {
                return Ok(ProtectedScopedChanges::Unreadable);
            };
            if second_path.is_empty() {
                return Ok(ProtectedScopedChanges::Unreadable);
            }
            let source_is_covered = scopes.covers_path(first_path.as_bytes());
            let destination_is_covered = scopes.covers_path(second_path.as_bytes());
            if source_is_covered && destination_is_covered {
                scoped_replay_rename_detection =
                    ScopedReplayRenameDetection::RequiredForProtectedRename;
            }
            if source_is_covered {
                affected_paths.push(first_path.to_owned());
            }
            if destination_is_covered {
                affected_paths.push(second_path.to_owned());
            }
        } else if status.starts_with('C') {
            let Some(copied_path) = fields.next() else {
                return Ok(ProtectedScopedChanges::Unreadable);
            };
            if copied_path.is_empty() {
                return Ok(ProtectedScopedChanges::Unreadable);
            }
            if scopes.covers_path(copied_path.as_bytes()) {
                affected_paths.push(copied_path.to_owned());
            }
        } else if scopes.covers_path(first_path.as_bytes()) {
            affected_paths.push(first_path.to_owned());
        }
    }
    if affected_paths.is_empty() {
        Ok(ProtectedScopedChanges::NoChanges)
    } else {
        Ok(ProtectedScopedChanges::Affected {
            paths: affected_paths,
            scoped_replay_rename_detection,
        })
    }
}

/// Spell each reservation scope as a literal pathspec rooted at the repository top.
fn scope_pathspecs(scopes: &ReservationScopeSet) -> impl Iterator<Item = String> + '_ {
    scopes
        .as_slice()
        .iter()
        .map(|scope| format!("{GIT_LITERAL_TOP_PATHSPEC_PREFIX}{}", scope.path))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::env::current_exe;
    use std::env::var_os;
    use std::error::Error;
    use std::fs;
    use std::io;
    use std::io::Read as _;
    use std::io::Seek as _;
    use std::io::SeekFrom;
    use std::path::Path;
    use std::time::Duration;

    use PhaseHistory as Case;
    use serde_json::Value;
    use tempfile::tempdir;

    use super::CompleteChangeSearch;
    use super::GIT_DIFF_COMMAND;
    use super::GIT_LOG_COMMAND;
    use super::GIT_MERGE_BASE_COMMAND;
    use super::GIT_MERGE_TREE_COMMAND;
    use super::GIT_REV_LIST_COMMAND;
    use super::GitOutputSource;
    use super::HistoricalIntegrationCandidateDiscovery;
    use super::PathComparison;
    use super::ProtectedChangeReplay;
    use super::ProtectedUnmatchedCommit;
    use super::RestoredFiles;
    use super::ScopedMergeTree;
    use super::ScopedPatchComparison;
    use super::ScopedPatchComparisonError;
    use super::ScopedPatchTargetHistory;
    use super::ScopedRange;
    use super::ScopedRangeComparison;
    use super::ScopedReplayBase;
    use super::ScopedReplayConflicts;
    use super::ScopedReplayRenameDetection;
    use super::ScopedSymmetricDifference;
    use super::TARGET_FIRST_PARENT_RECORD_MARKER;
    use super::TargetFirstParentHistory;
    use super::TargetIntroductions;
    use super::TargetScopedChangePosition;
    use super::UnmatchedCommits;
    use super::UnprovenPhasePart;
    use super::compare_merged_tree;
    use super::compare_scoped_range;
    use super::concurrent_scoped_patch_reads;
    use super::discover_historical_integration_candidate;
    use super::first_unproven_part;
    use super::parse_logged_commits;
    use super::require_contiguous_position;
    use super::restored_files_contained;
    use super::scoped_patch_command_output;
    use super::scoped_patch_equivalence;
    use super::scoped_patch_equivalence_with_target_history;
    use super::target_contains_protected_scoped_change;
    use super::target_first_parent_log;
    use crate::fixtures::DirectorySnapshot;
    use crate::fixtures::FixtureCommand as Command;
    use crate::gate;
    use crate::gate::RewriteBase;
    use crate::gate::RewriteCreatedCommits;
    use crate::gate::rewrite_map::MappedPhaseInterval;
    use crate::gate::rewrite_map::PhaseRewriteMapping;
    use crate::gate::rewrite_map::RewriteMapPair;
    use crate::git;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::MergePurpose;
    use crate::git::RepositorySnapshot;
    use crate::git::command;
    use crate::git::command::GitCommandOutputAvailability;
    use crate::git::error::GitError;
    use crate::git::fixture;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PRIMARY_BACKUP_PATH;
    use crate::git::fixture::PRIMARY_PATH;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::SCRIPT_PATH;
    use crate::git::fixture::SECONDARY_PATH;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::git::object;
    use crate::git::reachability;
    use crate::git::refs;
    use crate::git::slow_log_fixture;
    use crate::git::timing::FinishedGit;
    use crate::ids::GitObjectId;
    use crate::ledger::ProtectedPhaseStartHead;
    use crate::ledger::ReservationScopeSet;
    use crate::reservation;
    use crate::reservation::IntegrationEvidenceStatus;
    use crate::reservation::IntegrationProof;
    use crate::reservation::IntegrationWitness;
    use crate::reservation::PriorIntegrationStatus;
    use crate::reservation::ProtectedReservationTip;

    const MERGE_COMPARISON: [&str; 7] = [
        GIT_DIFF_COMMAND,
        GIT_DIFF_COMMAND,
        GIT_LOG_COMMAND,
        GIT_MERGE_BASE_COMMAND,
        GIT_MERGE_TREE_COMMAND,
        GIT_REV_LIST_COMMAND,
        GIT_REV_LIST_COMMAND,
    ];
    const PHASE_MERGE: [&str; 6] = [
        GIT_REV_LIST_COMMAND,   // Find the phase parent.
        GIT_MERGE_TREE_COMMAND, // Replay from the real merge base.
        GIT_DIFF_COMMAND,
        GIT_REV_LIST_COMMAND,   // List the scoped phase commits.
        GIT_MERGE_TREE_COMMAND, // Replay from one scoped phase commit.
        GIT_DIFF_COMMAND,
    ];

    #[test]
    fn live_merges_count_their_purpose_once() -> FixtureResult {
        slow_log_fixture::with_slow_logs("live_merges_count_their_purpose_once", || {
            let checkout = tempdir()?;
            let root = checkout.path();
            let ids = fixture::import_commits(
                root,
                &[(&[], &[]), (&[1], &[("a", "one")]), (&[1], &[("b", "two")])],
            )?;
            fs::create_dir_all(root.join(".git/cargo-berth"))?;
            let repository = RepositorySnapshot::discover(root)?;
            repository.unmerged_branch_paths(root, &ids[1], &ids[2], MergePurpose::HolderFiles)?;
            drop(repository);
            let first = serde_json::to_value(FinishedGit::snapshot())?;
            assert_eq!(first["merge_tree_requests"], 1);
            assert_eq!(
                first["merge_tree_by_purpose"]["holder_files"]["merge_tree_requests"],
                1
            );
            assert!(matches!(
                super::replay_protected_change(
                    root,
                    ScopedReplayBase::RealMergeBase,
                    &ids[2],
                    &ids[1],
                    &fixture::file_scopes(&["b"])?,
                    ScopedReplayRenameDetection::RequiredForProtectedRename,
                    ScopedReplayConflicts::Reported,
                ),
                Ok(ProtectedChangeReplay::Missing)
            ));
            let live = serde_json::to_value(FinishedGit::snapshot())?;
            let purposes = live["merge_tree_by_purpose"]
                .as_object()
                .ok_or("purposes")?;
            assert_eq!(purposes.len(), 2);
            for purpose in ["holder_files", "scoped_patch"] {
                assert_eq!(purposes[purpose]["merge_tree_requests"], 1);
                assert!(purposes[purpose]["merge_tree_ms"].is_u64());
            }
            assert_eq!(live["merge_tree_requests"], 2);
            let next = RepositorySnapshot::discover(root)?;
            assert_eq!(
                next.unmerged_branch_paths(root, &ids[1], &ids[2], MergePurpose::HolderFiles)?
                    .1,
                0
            );
            let saved = serde_json::to_value(FinishedGit::snapshot())?;
            assert_eq!(
                saved["merge_tree_by_purpose"],
                live["merge_tree_by_purpose"]
            );
            assert_eq!(saved["merge_tree_requests"], live["merge_tree_requests"]);
            Ok(())
        })
    }

    #[test]
    fn only_valid_merge_replies_add_their_durations() -> FixtureResult {
        slow_log_fixture::with_slow_logs("only_valid_merge_replies_add_their_durations", || {
            let tree = UNAVAILABLE_OBJECT_ID.parse()?;
            let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
            let reply = |code, bytes: &[u8], ms| {
                super::scoped_merge_reply(
                    Some(code),
                    bytes,
                    &scopes,
                    [&tree, &tree],
                    Duration::from_millis(ms),
                )
            };
            let invalid = format!("{tree}\0bad conflict\0");
            assert!(matches!(
                reply(0, b"bad tree", 5),
                Ok(ScopedMergeTree::Unavailable)
            ));
            assert!(matches!(
                reply(1, invalid.as_bytes(), 7),
                Ok(ScopedMergeTree::Unavailable)
            ));
            let failed = serde_json::to_value(FinishedGit::snapshot())?;
            assert!(failed.get("merge_tree_requests").is_none());
            assert!(failed.get("merge_tree_ms").is_none());
            let clean = format!("{tree}\0");
            let conflict = format!("bad tree\x00100644 {tree} 1\t{PRIMARY_PATH}\0\0");
            assert!(matches!(
                reply(0, clean.as_bytes(), 11),
                Ok(ScopedMergeTree::Merged(_))
            ));
            assert!(matches!(
                reply(1, conflict.as_bytes(), 17),
                Ok(ScopedMergeTree::Conflict)
            ));
            let recorded = serde_json::to_value(FinishedGit::snapshot())?;
            assert_eq!(recorded["merge_tree_requests"], 2);
            assert_eq!(recorded["merge_tree_ms"], 28);
            Ok(())
        })
    }

    #[test]
    fn malformed_scoped_history_names_the_log_directory_and_record() -> FixtureResult {
        let directory = tempdir()?;
        let description = format!("git log at {}", directory.path().display());
        let source = GitOutputSource::Child(&description);
        let marker = TARGET_FIRST_PARENT_RECORD_MARKER;
        for (output, record) in [
            ("bad-record\0".to_owned(), "bad-record"),
            (marker.to_owned(), "target history ended before its commit"),
            (
                format!("{marker}\0 "),
                "target history record named no commit",
            ),
        ] {
            let Err(ScopedPatchComparisonError::Git(error)) =
                parse_logged_commits(source, output.as_bytes())
            else {
                return Err("expected an invalid scoped history record".into());
            };
            assert_eq!(
                error.to_string(),
                format!(
                    "git log at {}: invalid scoped-history record: {record:?}",
                    directory.path().display()
                )
            );
        }
        Ok(())
    }

    /// Exercise both the retained graph and the bounded fallback with the same repository.
    fn historical_candidate(
        fixture: &PatchEquivalenceFixture,
        scopes: &ReservationScopeSet,
        protected_tip: &GitObjectId,
        target: &GitObjectId,
    ) -> FixtureResult<HistoricalIntegrationCandidateDiscovery> {
        let historical_integration_candidate_discovery = discover_historical_integration_candidate(
            fixture.root(),
            &fixture.phase_start_head,
            scopes,
            protected_tip,
            target,
            &crate::git::PhaseStartTargetFirstParentHistories::default(),
        );
        let commit_target_reachability_observation =
            super::super::reachability::branch_commit_reachability(
                &crate::git::RepositorySnapshot::discover(fixture.root())?,
                "main",
                std::slice::from_ref(&fixture.phase_start_head),
            )?;
        assert_eq!(
            historical_integration_candidate_discovery,
            discover_historical_integration_candidate(
                fixture.root(),
                &fixture.phase_start_head,
                scopes,
                protected_tip,
                target,
                &commit_target_reachability_observation.target_histories,
            )
        );
        Ok(historical_integration_candidate_discovery)
    }

    /// Spaced edits let replay distinguish protected changes from resolution additions.
    const MAPPED_BASE: &str =
        "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\neleven\ntwelve\n";

    fn mapped_fixture() -> FixtureResult<PatchEquivalenceFixture> {
        let mut fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, MAPPED_BASE)?;
        fixture.phase_start_head = fixture.commit("spaced baseline")?;
        Ok(fixture)
    }

    fn mapped_equivalence(
        fixture: &PatchEquivalenceFixture,
        phase_start: &GitObjectId,
        protected_tip: &GitObjectId,
        target: &GitObjectId,
        destinations: &[GitObjectId],
    ) -> Result<ScopedPatchComparison, Box<dyn Error>> {
        Ok(scoped_patch_equivalence_with_target_history(
            fixture.root(),
            phase_start,
            &fixture::file_scopes(&[PRIMARY_PATH])?,
            protected_tip,
            target,
            ScopedPatchTargetHistory::MappedDestinations {
                commits: destinations,
            },
        )?)
    }

    #[test]
    fn mapped_destinations_do_not_certify_unrelated_history() -> FixtureResult {
        let fixture = mapped_fixture()?;
        fixture.write(PRIMARY_PATH, &MAPPED_BASE.replace("one\n", "protected\n"))?;
        let protected_tip = fixture.commit("protected edit")?;
        fixture.git(&["checkout", "--orphan", "unrelated"])?;
        let unrelated = fixture.commit("same contents without shared ancestry")?;
        assert_eq!(
            mapped_equivalence(
                &fixture,
                &fixture.phase_start_head,
                &protected_tip,
                &unrelated,
                std::slice::from_ref(&unrelated)
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn mapped_destinations_preserve_scoped_replay_conflict_refusal() -> FixtureResult {
        let fixture = mapped_fixture()?;
        fixture.write(
            PRIMARY_PATH,
            &MAPPED_BASE.replace("twelve\n", "protected\n"),
        )?;
        let protected_tip = fixture.commit("protected final hunk")?;
        fixture.reset_to_phase_start()?;
        fixture.write(
            PRIMARY_PATH,
            &MAPPED_BASE.replace("twelve\n", "protected\nadjacent resolution edit\n"),
        )?;
        let target = fixture.commit("overlapping resolution edit")?;
        // `mapped_equivalence` uses Git's explicit-base replay, which conflicts on overlapping
        // replacements even when the target retains the old line. A map supplies no
        // authority to ignore that.
        assert_eq!(
            mapped_equivalence(
                &fixture,
                &fixture.phase_start_head,
                &protected_tip,
                &target,
                std::slice::from_ref(&target)
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn mapped_acceptance_keeps_the_protected_hunk_after_a_conflict() -> FixtureResult {
        let fixture = mapped_fixture()?;
        let protected = MAPPED_BASE.replace("one\n", "protected\n");
        fixture.write(PRIMARY_PATH, &protected)?;
        let old_tip = fixture.commit("protected edit")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, &MAPPED_BASE.replace("one\n", "upstream\n"))?;
        fixture.commit("conflicting upstream edit")?;
        assert!(fixture.git(&["cherry-pick", &old_tip.to_string()]).is_err());
        fixture.write(
            PRIMARY_PATH,
            &protected.replace("twelve\n", "resolution addition\n"),
        )?;
        fixture.git(&["add", "--all"])?;
        fixture.git(&["cherry-pick", "--continue"])?;
        let target = refs::head_object_id(fixture.root())?;
        assert_eq!(
            mapped_equivalence(
                &fixture,
                &fixture.phase_start_head,
                &old_tip,
                &target,
                std::slice::from_ref(&target)
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    /// Capture the branch history beyond the base recorded by its rebase operation.
    fn capture_created_commits(
        repository_root: &Path,
        administrative_directory: &Path,
        proposed: &GitObjectId,
        previous: &GitObjectId,
        pairs: &[RewriteMapPair],
        onto: &GitObjectId,
    ) -> FixtureResult<RewriteCreatedCommits> {
        let commits = gate::capture_rewrite_created_commits(
            repository_root,
            administrative_directory,
            proposed,
            previous,
            pairs,
            &RewriteBase::RebaseOnto(onto.clone()),
        )?;
        Ok(gate::RewriteCreatedCommits::from_commits(commits))
    }

    #[test]
    fn rewrite_mapping_stops_at_onto_independently_of_other_refs() -> FixtureResult {
        let fixture = mapped_fixture()?;
        fixture.write(PRIMARY_PATH, &MAPPED_BASE.replace("one\n", "protected\n"))?;
        let old_tip = fixture.commit("old protected edit")?;
        fixture.reset_to_phase_start()?;
        fixture.write(SECONDARY_PATH, "other reservation's work\n")?;
        let other_base = fixture.commit("other reservation")?;
        fixture.write(PRIMARY_PATH, &MAPPED_BASE.replace("one\n", "protected\n"))?;
        let target = fixture.commit("rewritten protected edit")?;
        let baseline = DirectorySnapshot::capture(fixture.root());
        for reference_kind in ["branch", "tag", "remote", "detached_worktree", "no_ref"] {
            baseline.restore(fixture.root());
            match reference_kind {
                "branch" => fixture.git(&["branch", "other", &other_base.to_string()])?,
                "tag" => fixture.git(&[
                    "tag",
                    "-a",
                    "other",
                    "-m",
                    "other base",
                    &other_base.to_string(),
                ])?,
                "remote" => fixture.git(&[
                    "update-ref",
                    "refs/remotes/origin/other",
                    &other_base.to_string(),
                ])?,
                "detached_worktree" => fixture.git(&[
                    "worktree",
                    "add",
                    "--detach",
                    "other-checkout",
                    &other_base.to_string(),
                ])?,
                _ => {},
            }
            let pairs = [RewriteMapPair {
                old: old_tip.clone(),
                new: target.clone(),
            }];
            let history = gate::rewritten_first_parent_history(fixture.root(), &target)?;
            let created = capture_created_commits(
                fixture.root(),
                &fixture.root().join(".git"),
                &target,
                &old_tip,
                &pairs,
                &other_base,
            )?;
            assert_eq!(
                gate::map_phase_interval(
                    &pairs,
                    std::slice::from_ref(&old_tip),
                    &history,
                    &created
                ),
                PhaseRewriteMapping::Mapped(MappedPhaseInterval {
                    phase_start_head: other_base.clone(),
                    protected_tip:    target.clone(),
                    destinations:     vec![target.clone()],
                }),
                "onto must establish the phase base with {reference_kind}",
            );
        }
        Ok(())
    }

    #[test]
    fn split_capture_survives_retention_and_sibling_refs_at_the_new_tip() -> FixtureResult {
        for retention_updated_before_capture in [false, true] {
            let fixture = mapped_fixture()?;
            let first = MAPPED_BASE.replace("one\n", "first protected\n");
            let complete = first.replace("twelve\n", "second protected\n");
            fixture.write(PRIMARY_PATH, &complete)?;
            let old_tip = fixture.commit("combined protected edit")?;
            let retention_ref = "refs/cargo-berth/reservations/split";
            fixture.git(&["update-ref", retention_ref, &old_tip.to_string()])?;
            fixture.reset_to_phase_start()?;
            fixture.write(PRIMARY_PATH, &first)?;
            let split_first = fixture.commit("first split edit")?;
            fixture.write(PRIMARY_PATH, &complete)?;
            let target = fixture.commit("second split edit")?;
            fixture.git(&["branch", "sibling", &target.to_string()])?;
            if retention_updated_before_capture {
                fixture.git(&["update-ref", retention_ref, &target.to_string()])?;
            }
            let pairs = [RewriteMapPair {
                old: old_tip.clone(),
                new: target.clone(),
            }];
            let created = capture_created_commits(
                fixture.root(),
                &fixture.root().join(".git"),
                &target,
                &old_tip,
                &pairs,
                &fixture.phase_start_head,
            )?;
            // `fixture.git` moves the retention ref because another reservation may re-anchor
            // before this event's interval is consumed.
            fixture.git(&["update-ref", retention_ref, &target.to_string()])?;
            let history = gate::rewritten_first_parent_history(fixture.root(), &target)?;
            assert_eq!(
                gate::map_phase_interval(&pairs, &[old_tip], &history, &created),
                PhaseRewriteMapping::Mapped(MappedPhaseInterval {
                    phase_start_head: fixture.phase_start_head,
                    protected_tip:    target.clone(),
                    destinations:     vec![split_first, target],
                }),
                "retention updated before capture: {retention_updated_before_capture}",
            );
        }
        Ok(())
    }

    #[test]
    fn stored_rewrite_commits_survive_the_issuing_checkout_switching() -> FixtureResult {
        let fixture = mapped_fixture()?;
        let first = MAPPED_BASE.replace("one\n", "first protected\n");
        let complete = first.replace("twelve\n", "second protected\n");
        fixture.write(PRIMARY_PATH, &complete)?;
        let old_tip = fixture.commit("combined protected edit")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, &first)?;
        let split_first = fixture.commit("first split edit")?;
        fixture.write(PRIMARY_PATH, &complete)?;
        let target = fixture.commit("second split edit")?;
        let pairs = [RewriteMapPair {
            old: old_tip.clone(),
            new: target.clone(),
        }];
        let history = gate::rewritten_first_parent_history(fixture.root(), &target)?;
        let captured = gate::capture_rewrite_created_commits(
            fixture.root(),
            &fixture.root().join(".git"),
            &target,
            &old_tip,
            &pairs,
            &RewriteBase::RebaseOnto(fixture.phase_start_head.clone()),
        )?;
        let stored = serde_json::to_vec(&captured)?;
        fixture.git(&["switch", "--detach", &fixture.phase_start_head.to_string()])?;
        let restored = serde_json::from_slice::<Vec<GitObjectId>>(&stored)?;
        assert_eq!(restored, captured);
        let created = gate::RewriteCreatedCommits::from_commits(restored);
        assert_eq!(
            gate::map_phase_interval(&pairs, &[old_tip], &history, &created),
            PhaseRewriteMapping::Mapped(MappedPhaseInterval {
                phase_start_head: fixture.phase_start_head,
                protected_tip:    target.clone(),
                destinations:     vec![split_first, target],
            }),
        );
        Ok(())
    }

    #[test]
    fn linked_rewrite_uses_onto_with_a_detached_main_worktree() -> FixtureResult {
        let fixture = mapped_fixture()?;
        let first = MAPPED_BASE.replace("one\n", "first protected\n");
        let complete = first.replace("twelve\n", "second protected\n");
        fixture.write(PRIMARY_PATH, &complete)?;
        let old_tip = fixture.commit("combined protected edit")?;
        fixture.reset_to_phase_start()?;
        fixture.git(&["switch", "--detach"])?;
        fixture.write(SECONDARY_PATH, "other reservation's work\n")?;
        let other_base = fixture.commit("detached main base")?;
        fixture.git(&["worktree", "add", "-b", "topic", "issuing"])?;
        let issuing = fixture.root().join("issuing");
        fs::write(issuing.join(PRIMARY_PATH), first)?;
        fixture.git(&["-C", "issuing", "commit", "--quiet", "-am", "first split"])?;
        let split_first = refs::head_object_id(&issuing)?;
        fs::write(issuing.join(PRIMARY_PATH), complete)?;
        fixture.git(&["-C", "issuing", "commit", "--quiet", "-am", "second split"])?;
        let target = refs::head_object_id(&issuing)?;
        let pairs = [RewriteMapPair {
            old: old_tip.clone(),
            new: target.clone(),
        }];
        let history = gate::rewritten_first_parent_history(fixture.root(), &target)?;
        let created = capture_created_commits(
            fixture.root(),
            &fixture.root().join(".git/worktrees/issuing"),
            &target,
            &old_tip,
            &pairs,
            &other_base,
        )?;
        assert_eq!(
            gate::map_phase_interval(&pairs, &[old_tip], &history, &created),
            PhaseRewriteMapping::Mapped(MappedPhaseInterval {
                phase_start_head: other_base,
                protected_tip:    target.clone(),
                destinations:     vec![split_first, target],
            }),
        );
        Ok(())
    }

    #[test]
    fn rewrite_mapping_ignores_a_missing_old_exclusion() -> FixtureResult {
        let fixture = mapped_fixture()?;
        fixture.write(PRIMARY_PATH, &MAPPED_BASE.replace("one\n", "protected\n"))?;
        let target = fixture.commit("rewritten protected edit")?;
        let missing_old = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        let pairs = [RewriteMapPair {
            old: missing_old.clone(),
            new: target.clone(),
        }];
        let history = gate::rewritten_first_parent_history(fixture.root(), &target)?;
        let created = capture_created_commits(
            fixture.root(),
            &fixture.root().join(".git"),
            &target,
            &fixture.phase_start_head,
            &pairs,
            &fixture.phase_start_head,
        )?;
        assert_eq!(
            gate::map_phase_interval(&pairs, &[missing_old], &history, &created),
            PhaseRewriteMapping::Mapped(MappedPhaseInterval {
                phase_start_head: fixture.phase_start_head,
                protected_tip:    target.clone(),
                destinations:     vec![target],
            }),
        );
        Ok(())
    }

    #[test]
    fn mapped_acceptance_contains_a_split_phase() -> FixtureResult {
        let fixture = mapped_fixture()?;
        let first = MAPPED_BASE.replace("one\n", "first protected\n");
        let complete = first.replace("twelve\n", "second protected\n");
        fixture.write(PRIMARY_PATH, &complete)?;
        let old_tip = fixture.commit("combined protected edit")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, &first)?;
        let split_first = fixture.commit("first split edit")?;
        fixture.write(PRIMARY_PATH, &complete)?;
        let target = fixture.commit("second split edit")?;
        let pairs = [RewriteMapPair {
            old: old_tip.clone(),
            new: target.clone(),
        }];
        let history = gate::rewritten_first_parent_history(fixture.root(), &target)?;
        let created = capture_created_commits(
            fixture.root(),
            &fixture.root().join(".git"),
            &target,
            &old_tip,
            &pairs,
            &fixture.phase_start_head,
        )?;
        let mapped = MappedPhaseInterval {
            phase_start_head: fixture.phase_start_head.clone(),
            protected_tip:    target.clone(),
            destinations:     vec![split_first.clone(), target.clone()],
        };
        assert_eq!(
            gate::map_phase_interval(&pairs, std::slice::from_ref(&old_tip), &history, &created),
            PhaseRewriteMapping::Mapped(mapped.clone())
        );
        assert_eq!(
            mapped_equivalence(
                &fixture,
                &fixture.phase_start_head,
                &old_tip,
                &target,
                &mapped.destinations
            )?,
            ScopedPatchComparison::Equivalent
        );

        // `capture_created_commits` models a rebase onto `split_first`, which records that commit
        // as the phase base.
        let created = capture_created_commits(
            fixture.root(),
            &fixture.root().join(".git"),
            &target,
            &old_tip,
            &pairs,
            &split_first,
        )?;
        assert_eq!(
            gate::map_phase_interval(&pairs, std::slice::from_ref(&old_tip), &history, &created),
            PhaseRewriteMapping::Mapped(MappedPhaseInterval {
                phase_start_head: split_first,
                protected_tip:    target.clone(),
                destinations:     vec![target],
            })
        );

        // `mapped_equivalence` must still reject `dropped_first`, a later rewrite dropping the
        // first split, for the retained `mapped` interval.
        fixture.reset_to_phase_start()?;
        fixture.write(
            PRIMARY_PATH,
            &MAPPED_BASE.replace("twelve\n", "second protected\n"),
        )?;
        let dropped_first = fixture.commit("drop first split edit")?;
        assert_eq!(
            mapped_equivalence(
                &fixture,
                &mapped.phase_start_head,
                &mapped.protected_tip,
                &dropped_first,
                std::slice::from_ref(&dropped_first),
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn mapped_acceptance_preserves_two_checkpoints_with_resolution_edits() -> FixtureResult {
        for resolve_first in [false, true] {
            let fixture = mapped_fixture()?;
            let first = MAPPED_BASE.replace("one\n", "first protected\n");
            let second = first.replace("twelve\n", "second protected\n");
            fixture.write(PRIMARY_PATH, &first)?;
            let old_first = fixture.commit("first checkpoint")?;
            fixture.write(PRIMARY_PATH, &second)?;
            let old_second = fixture.commit("second checkpoint")?;
            fixture.reset_to_phase_start()?;
            fixture.write(PRIMARY_PATH, &MAPPED_BASE.replace("six\n", "upstream\n"))?;
            fixture.commit("upstream same-path change")?;
            let resolved_first = first.replace(
                "six\n",
                if resolve_first {
                    "first resolution\n"
                } else {
                    "upstream\n"
                },
            );
            fixture.write(PRIMARY_PATH, &resolved_first)?;
            let new_first = fixture.commit("rewritten first checkpoint")?;
            let resolved_second = resolved_first
                .replace("twelve\n", "second protected\n")
                .replace("nine\n", "second resolution\n");
            fixture.write(PRIMARY_PATH, &resolved_second)?;
            let new_second = fixture.commit("rewritten second checkpoint with resolution")?;
            assert_eq!(
                mapped_equivalence(
                    &fixture,
                    &fixture.phase_start_head,
                    &old_first,
                    &new_first,
                    std::slice::from_ref(&new_first)
                )?,
                ScopedPatchComparison::Equivalent
            );
            assert_eq!(
                mapped_equivalence(
                    &fixture,
                    &old_first,
                    &old_second,
                    &new_second,
                    std::slice::from_ref(&new_second)
                )?,
                ScopedPatchComparison::Equivalent
            );
        }
        Ok(())
    }

    #[test]
    fn mapped_acceptance_keeps_a_commit_skipped_into_the_base() -> FixtureResult {
        let fixture = mapped_fixture()?;
        let first = MAPPED_BASE.replace("one\n", "already upstream\n");
        let complete = first.replace("twelve\n", "remaining protected\n");
        fixture.write(PRIMARY_PATH, &first)?;
        fixture.commit("phase edit later skipped")?;
        fixture.write(PRIMARY_PATH, &complete)?;
        let old_tip = fixture.commit("remaining phase edit")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, &first)?;
        fixture.commit("base already carries first edit")?;
        fixture.write(PRIMARY_PATH, &complete)?;
        let target = fixture.commit("replayed remaining phase edit")?;
        assert_eq!(
            mapped_equivalence(
                &fixture,
                &fixture.phase_start_head,
                &old_tip,
                &target,
                std::slice::from_ref(&target)
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn mapped_acceptance_refuses_discarded_hunks_and_deliberate_drops() -> FixtureResult {
        for discard_hunk in [true, false] {
            let fixture = mapped_fixture()?;
            let first = MAPPED_BASE.replace("one\n", "first protected\n");
            fixture.write(PRIMARY_PATH, &first)?;
            fixture.commit("first protected edit")?;
            fixture.write(
                PRIMARY_PATH,
                &first.replace("twelve\n", "second protected\n"),
            )?;
            let old_tip = fixture.commit("second protected edit")?;
            fixture.reset_to_phase_start()?;
            let target_content = if discard_hunk {
                MAPPED_BASE
                    .replace("one\n", "resolution discards protected hunk\n")
                    .replace("twelve\n", "second protected\n")
            } else {
                first
            };
            fixture.write(PRIMARY_PATH, &target_content)?;
            let target = fixture.commit("incomplete rewrite")?;
            assert_eq!(
                mapped_equivalence(
                    &fixture,
                    &fixture.phase_start_head,
                    &old_tip,
                    &target,
                    std::slice::from_ref(&target)
                )?,
                ScopedPatchComparison::Different
            );
        }
        Ok(())
    }

    #[test]
    fn concurrent_scoped_patch_read_maps_a_worker_panic_to_git_error() {
        let repository_root = Path::new("/repo");
        let (panicked_read, completed_read) = concurrent_scoped_patch_reads(
            repository_root,
            || -> Result<(), ScopedPatchComparisonError> {
                std::panic::resume_unwind(Box::new("scoped patch worker fixture"))
            },
            "read panicking fixture",
            || Ok(()),
            "read completed fixture",
        );

        assert_eq!(
            panicked_read
                .as_ref()
                .err()
                .and_then(|error| match error {
                    ScopedPatchComparisonError::Git(error) => Some(error.to_string()),
                    ScopedPatchComparisonError::CoverageUnavailable
                    | ScopedPatchComparisonError::ReplayFailed(_) => None,
                })
                .as_deref(),
            Some(
                "scoped patch worker panicked while attempting to read panicking fixture at /repo"
            )
        );
        assert!(matches!(
            panicked_read,
            Err(ScopedPatchComparisonError::Git(
                GitError::ScopedPatchWorkerPanicked {
                    activity: "read panicking fixture",
                    ..
                }
            ))
        ));
        assert!(completed_read.is_ok());
    }

    #[test]
    fn proven_target_history_keeps_a_shared_scoped_commit() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "shared scoped change\n")?;
        let shared_scoped_commit = fixture.commit("shared scoped change")?;
        fixture.write(SECONDARY_PATH, "protected unscoped change\n")?;
        let protected_tip = fixture.commit("protected unscoped change")?;

        fixture.reset_to(&shared_scoped_commit)?;
        fixture.write(SCRIPT_PATH, "#!/bin/sh\necho target\n")?;
        let target = fixture.commit("target unscoped change")?;
        let target_history = [target.clone(), shared_scoped_commit];
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;

        let proven_comparison = scoped_patch_equivalence_with_target_history(
            fixture.root(),
            &fixture.phase_start_head,
            &scopes,
            &protected_tip,
            &target,
            ScopedPatchTargetHistory::ProvenFirstParentInterval {
                commits: &target_history,
            },
        )?;
        let queried_comparison = fixture.equivalence(&scopes, &protected_tip, &target)?;

        assert_eq!(proven_comparison, ScopedPatchComparison::Equivalent);
        assert_eq!(proven_comparison, queried_comparison);
        Ok(())
    }

    #[test]
    fn scoped_patch_command_spawn_failure_is_unavailable() -> Result<(), Box<dyn Error>> {
        let spawn_failure = Command::new("cargo-berth-missing-git")
            .bounded_output()
            .err()
            .ok_or_else(|| io::Error::other("the missing git fixture should fail to spawn"))?;
        let expected_kind = spawn_failure.kind();
        let expected_message = spawn_failure.to_string();
        let output_availability = GitCommandOutputAvailability::from(Err(spawn_failure));
        let comparison = scoped_patch_command_output(output_availability);

        assert!(matches!(
            &comparison,
            Err(ScopedPatchComparisonError::Git(GitError::Io(_)))
        ));
        assert!(matches!(
            comparison,
            Err(ScopedPatchComparisonError::Git(GitError::Io(error)))
                if error.kind() == expected_kind && error.to_string() == expected_message
        ));
        Ok(())
    }

    fn check_failed_replay(search: CompleteChangeSearch) {
        let result = require_contiguous_position(
            search,
            Err(ScopedPatchComparisonError::ReplayFailed(
                GIT_MERGE_TREE_COMMAND,
            )),
            |_| Err(ScopedPatchComparisonError::CoverageUnavailable),
        );
        assert!(matches!(
            result,
            Err(ScopedPatchComparisonError::ReplayFailed(
                GIT_MERGE_TREE_COMMAND
            ))
        ));
    }

    #[test]
    fn an_absent_position_preserves_the_replay_error() {
        check_failed_replay(CompleteChangeSearch::Located(
            TargetScopedChangePosition::Absent,
        ));
    }

    #[test]
    fn a_separated_position_preserves_the_replay_error() {
        check_failed_replay(CompleteChangeSearch::Located(
            TargetScopedChangePosition::Separated,
        ));
    }

    #[test]
    fn an_unproven_position_preserves_the_replay_error() -> FixtureResult {
        check_failed_replay(CompleteChangeSearch::Located(
            TargetScopedChangePosition::Unproven,
        ));
        check_failed_replay(CompleteChangeSearch::Unresolved(Box::new(PathComparison {
            log:              git::command_fixture(
                Path::new("/repo"),
                GIT_LOG_COMMAND,
                0,
                &[],
                &[],
            )?,
            introductions:    TargetIntroductions::linear([].iter()),
            ignored:          HashSet::new(),
            protected_merges: Vec::new(),
        })));
        Ok(())
    }

    #[test]
    fn a_contiguous_position_preserves_the_replay_error() {
        check_failed_replay(CompleteChangeSearch::Located(
            TargetScopedChangePosition::Contiguous,
        ));
    }

    #[derive(Clone, Copy)]
    enum ReplayTarget {
        WithoutPhaseWork,
        WithSeparateParts,
        DescendantOfTip,
    }

    fn phase_with_failed_replay(
        history: ReplayTarget,
    ) -> FixtureResult<(PatchEquivalenceFixture, GitObjectId, GitObjectId)> {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let base =
            object::object_id(fixture.root(), &format!("HEAD:{SECONDARY_PATH}"))?.to_string();
        fixture.first_phase_edit()?;
        fixture.commit_main_edit()?;
        fixture.git(&["merge", "--no-ff", "-m", "merge main", "main"])?;
        let tip = if matches!(history, ReplayTarget::WithSeparateParts) {
            fixture.second_phase_edit()?
        } else {
            refs::head_object_id(fixture.root())?
        };
        if !matches!(history, ReplayTarget::DescendantOfTip) {
            fixture.git(&["switch", "main"])?;
        }
        if matches!(history, ReplayTarget::WithSeparateParts) {
            fixture.first_phase_edit()?;
            fixture.direct_edit()?;
            fixture.second_phase_edit()?;
        }
        fixture.write(SECONDARY_PATH, "later edit\n")?;
        let target = fixture.commit("later edit")?;

        // Only replay from the phase start needs the old blob outside the reservation.
        let (directory, name) = base.split_at(2);
        fs::remove_file(
            fixture
                .root()
                .join(".git/objects")
                .join(directory)
                .join(name),
        )?;
        assert!(matches!(
            target_contains_protected_scoped_change(
                fixture.root(),
                &fixture.phase_start_head,
                &tip,
                &target,
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                ScopedReplayRenameDetection::DisabledWithoutProtectedRename,
            ),
            Err(ScopedPatchComparisonError::ReplayFailed(
                GIT_MERGE_TREE_COMMAND
            ))
        ));
        Ok((fixture, tip, target))
    }

    fn check_failed_replay_target(history: ReplayTarget) -> FixtureResult {
        let (fixture, tip, target) = phase_with_failed_replay(history)?;
        assert_eq!(
            fixture.compare_primary(&tip, &target)?,
            ScopedPatchComparison::Unavailable
        );
        Ok(())
    }

    #[test]
    fn a_failed_replay_stops_the_proof_by_parts() -> FixtureResult {
        check_failed_replay_target(ReplayTarget::WithSeparateParts)
    }

    #[test]
    fn a_failed_replay_gives_no_verdict_for_missing_work() -> FixtureResult {
        check_failed_replay_target(ReplayTarget::WithoutPhaseWork)
    }

    #[test]
    fn ancestry_proves_the_tip_even_when_replay_fails() -> FixtureResult {
        let (fixture, tip, target) = phase_with_failed_replay(ReplayTarget::DescendantOfTip)?;
        let status = reservation::integration_status(
            fixture.root(),
            &ProtectedPhaseStartHead::from(fixture.phase_start_head.clone()),
            &fixture::file_scopes(&[PRIMARY_PATH])?,
            &ProtectedReservationTip::from(tip),
            &target,
            PriorIntegrationStatus::Unproven,
        )?;
        assert_eq!(
            status,
            IntegrationEvidenceStatus::Integrated {
                trunk_oid: target,
                proof:     IntegrationProof::ProtectedTipAncestor,
                witness:   IntegrationWitness::EvaluatedTrunk,
            }
        );
        Ok(())
    }

    #[test]
    fn amended_commit_retains_scoped_patch_equivalence() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "amended reservation\n")?;
        let protected_tip = fixture.commit("protected identity")?;
        let target = fixture.amend("amended identity")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn amended_integration_records_scoped_patch_proof() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "amended reservation\n")?;
        let protected_tip = fixture.commit("protected identity")?;
        let target = fixture.amend("amended identity")?;
        let status = reservation::integration_status(
            fixture.root(),
            &ProtectedPhaseStartHead::from(fixture.phase_start_head.clone()),
            &fixture::file_scopes(&[PRIMARY_PATH])?,
            &ProtectedReservationTip::from(protected_tip),
            &target,
            PriorIntegrationStatus::Proven,
        )?;

        assert_eq!(
            status,
            IntegrationEvidenceStatus::Integrated {
                trunk_oid: target,
                proof:     IntegrationProof::ScopedPatchEquivalent,
                witness:   IntegrationWitness::EvaluatedTrunk,
            }
        );
        Ok(())
    }

    #[test]
    fn ancestor_integration_does_not_read_the_patch_baseline() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let unavailable_phase_start = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        let protected_tip = ProtectedReservationTip::from(fixture.phase_start_head.clone());
        let status = reservation::integration_status(
            fixture.root(),
            &ProtectedPhaseStartHead::from(unavailable_phase_start),
            &fixture::file_scopes(&[PRIMARY_PATH])?,
            &protected_tip,
            &fixture.phase_start_head,
            PriorIntegrationStatus::Unproven,
        )?;

        assert_eq!(
            status,
            IntegrationEvidenceStatus::Integrated {
                trunk_oid: fixture.phase_start_head,
                proof:     IntegrationProof::ProtectedTipAncestor,
                witness:   IntegrationWitness::EvaluatedTrunk,
            }
        );
        Ok(())
    }

    #[test]
    fn unavailable_phase_start_cannot_produce_a_scoped_patch_verdict() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "protected content\n")?;
        let protected_tip = fixture.commit("protected identity")?;
        let target = fixture.amend("amended identity")?;
        let unavailable_phase_start = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;

        assert_eq!(
            scoped_patch_equivalence(
                fixture.root(),
                &unavailable_phase_start,
                &scopes,
                &protected_tip,
                &target,
            )?,
            ScopedPatchComparison::Unavailable
        );
        assert_eq!(
            reservation::integration_status(
                fixture.root(),
                &ProtectedPhaseStartHead::from(unavailable_phase_start),
                &scopes,
                &ProtectedReservationTip::from(protected_tip),
                &target,
                PriorIntegrationStatus::Proven,
            )?,
            IntegrationEvidenceStatus::ObjectUnknown
        );
        Ok(())
    }

    #[test]
    fn rebased_commit_retains_scoped_patch_equivalence() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "rebased reservation\n")?;
        let protected_tip = fixture.commit("protected identity")?;
        fixture.reset_to_phase_start()?;
        fixture.write("docs/upstream.md", "upstream\n")?;
        fixture.commit("new base")?;
        fixture.git(&["cherry-pick", &protected_tip.to_string()])?;
        let target = refs::head_object_id(fixture.root())?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn branch_ahead_phase_start_can_match_replayed_target_history() -> FixtureResult {
        let mut fixture = PatchEquivalenceFixture::new()?;
        let shared_base = fixture.phase_start_head.clone();
        fixture.write(PRIMARY_PATH, "branch baseline\nsecond\nthird\n")?;
        fixture.phase_start_head = fixture.commit("branch-local baseline")?;
        fixture.write(PRIMARY_PATH, "branch baseline\nprotected\nthird\n")?;
        let protected_tip = fixture.commit("protected edit")?;

        fixture.reset_to(&shared_base)?;
        fixture.write("docs/upstream.md", "upstream\n")?;
        fixture.commit("target base")?;
        fixture.git(&[
            "cherry-pick",
            "--quiet",
            &fixture.phase_start_head.to_string(),
        ])?;
        fixture.git(&["cherry-pick", "--quiet", &protected_tip.to_string()])?;
        let target = refs::head_object_id(fixture.root())?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn no_ff_merge_retains_rebased_scoped_patch_equivalence() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "merged reservation\n")?;
        let protected_tip = fixture.commit("protected identity")?;
        fixture.reset_to_phase_start()?;
        fixture.write("docs/upstream.md", "upstream\n")?;
        fixture.commit("new base")?;
        fixture.git(&["checkout", "--quiet", "-b", "integrated-work"])?;
        fixture.git(&["cherry-pick", "--quiet", &protected_tip.to_string()])?;
        fixture.git(&["checkout", "--quiet", "main"])?;
        fixture.git(&[
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            "integrated-work",
        ])?;
        let target = refs::head_object_id(fixture.root())?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PhaseHistory {
        Complete,
        WithoutM3,
        TipOnly,
        WithoutTip,
        WithoutEarlierPart,
        RestoredLine10,
        RestoredLine20,
        ManualMergeEdit,
        CopiedEarlierPart,
        RestoredCopy,
        ChangedEarlierPart,
        NoCut,
        MainFirst,
        MainFirstWithoutEarlierPart,
        UnreservedPart,
        UnreservedMergeEdit,
    }

    impl PatchEquivalenceFixture {
        fn edit_primary_line(&self, line: usize, text: &str) -> FixtureResult {
            self.edit_line(PRIMARY_PATH, line, text)
        }

        fn edit_line(&self, path: &str, line: usize, text: &str) -> FixtureResult {
            let source = fs::read_to_string(self.root().join(path))?;
            let mut lines = source.lines().collect::<Vec<_>>();
            lines[line - 1] = text;
            self.write(path, &format!("{}\n", lines.join("\n")))?;
            Ok(())
        }

        fn restore_secondary_file(&self, source: &GitObjectId) -> FixtureResult {
            self.git(&[
                "restore",
                "--source",
                &source.to_string(),
                "--",
                SECONDARY_PATH,
            ])?;
            Ok(())
        }

        fn commit_main_edit(&self) -> FixtureResult<GitObjectId> {
            self.git(&["switch", "main"])?;
            self.write(SECONDARY_PATH, "main edit\n")?;
            let original = self.commit("X")?;
            self.git(&["switch", "phase"])?;
            Ok(original)
        }

        fn take_main_edit(&self) -> FixtureResult<GitObjectId> {
            let original = self.commit_main_edit()?;
            self.git(&["merge", "--ff-only", "main"])?;
            Ok(original)
        }

        fn merge_main_twice(&self, case: PhaseHistory) -> FixtureResult {
            self.git(&["switch", "main"])?;
            self.edit_primary_line(30, "M1")?;
            self.git(&["commit", "-am", "M1"])?;
            if case != Case::NoCut {
                self.git(&["switch", "phase"])?;
                self.git(&["merge", "--no-ff", "-m", "merge M1", "main"])?;
                if case == Case::UnreservedPart {
                    self.write(SECONDARY_PATH, "outside the reservation\n")?;
                    self.git(&["commit", "-am", "unreserved part"])?;
                }
                self.git(&["switch", "main"])?;
            }
            self.edit_primary_line(40, "M2")?;
            self.git(&["commit", "-am", "M2"])?;
            if matches!(case, Case::MainFirst | Case::MainFirstWithoutEarlierPart) {
                self.git(&["switch", "-c", "reverse"])?;
                self.git(&["merge", "--no-ff", "-m", "merge phase", "phase"])?;
                self.git(&["switch", "phase"])?;
                self.git(&["merge", "--ff-only", "reverse"])?;
                return Ok(());
            }
            self.git(&["switch", "phase"])?;
            if case == Case::NoCut {
                return Ok(());
            }
            self.git(&["merge", "--no-ff", "--no-commit", "main"])?;
            if case == Case::ManualMergeEdit {
                self.edit_primary_line(50, "manual merge edit")?;
            } else if case == Case::UnreservedMergeEdit {
                self.write(SECONDARY_PATH, "manual merge edit\n")?;
            }
            self.git(&["commit", "-am", "merge M2"])?;
            Ok(())
        }

        fn numbered_phase() -> FixtureResult<Self> { Self::numbered_files(&[PRIMARY_PATH]) }

        fn numbered_files(paths: &[&str]) -> FixtureResult<Self> {
            let mut fixture = Self::new()?;
            let numbered = (1..=60)
                .map(|line| format!("line {line}"))
                .collect::<Vec<_>>()
                .join("\n");
            for path in paths {
                fixture.write(path, &format!("{numbered}\n"))?;
            }
            fixture.phase_start_head = fixture.commit("phase start")?;
            fixture.git(&["switch", "-c", "phase"])?;
            Ok(fixture)
        }

        fn finish_phase_outside_reservation(&self) -> FixtureResult<GitObjectId> {
            self.finish_phase_in(SECONDARY_PATH)
        }

        fn finish_phase_in(&self, path: &str) -> FixtureResult<GitObjectId> {
            self.write(path, "outside the reservation\n")?;
            self.commit("E")
        }

        fn compare_primary(
            &self,
            protected_tip: &GitObjectId,
            target: &GitObjectId,
        ) -> FixtureResult<ScopedPatchComparison> {
            let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
            Ok(self.equivalence(&scopes, protected_tip, target)?)
        }

        fn first_phase_edit(&self) -> FixtureResult<GitObjectId> {
            self.edit_primary_line(20, "phase work")?;
            self.commit("w")
        }

        fn second_phase_edit(&self) -> FixtureResult<GitObjectId> {
            self.edit_primary_line(10, "second edit")?;
            self.commit("h2")
        }

        fn two_phase_edits(&self) -> FixtureResult<(GitObjectId, GitObjectId)> {
            Ok((self.first_phase_edit()?, self.second_phase_edit()?))
        }

        fn earlier_main_edit(&self) -> FixtureResult {
            self.git(&["switch", "main"])?;
            self.edit_primary_line(30, "earlier main change")?;
            self.commit("D0")?;
            Ok(())
        }

        fn merge_after_main_edit(&self, work: &GitObjectId) -> FixtureResult<GitObjectId> {
            self.earlier_main_edit()?;
            self.merge_phase_work(work)?;
            Ok(refs::head_object_id(self.root())?)
        }

        fn direct_edit(&self) -> FixtureResult<GitObjectId> {
            self.edit_primary_line(50, "direct change")?;
            self.commit("D")
        }

        fn add_missing_work(&self) -> FixtureResult {
            self.edit_primary_line(60, "missing work")?;
            self.commit("h")?;
            Ok(())
        }

        fn merge_phase_work(&self, work: &GitObjectId) -> FixtureResult {
            self.git(&["merge", "--no-ff", "-m", "K", &work.to_string()])?;
            Ok(())
        }

        fn compare_phase_with_two_main_merges(
            case: PhaseHistory,
        ) -> FixtureResult<ScopedPatchComparison> {
            let mut fixture = Self::numbered_phase()?;
            fixture.edit_primary_line(10, "earlier part")?;
            let earlier = fixture.commit("A")?;
            fixture.merge_main_twice(case)?;
            if case == Case::TipOnly {
                fixture.phase_start_head = refs::head_object_id(fixture.root())?;
            }
            fixture.edit_primary_line(20, "tip")?;
            let protected_tip = fixture.commit("B")?;

            fixture.git(&["switch", "main"])?;
            let copy = matches!(case, Case::CopiedEarlierPart | Case::RestoredCopy);
            if copy {
                fixture.git(&["cherry-pick", &earlier.to_string()])?;
            }
            if case != Case::WithoutM3 {
                fixture.edit_primary_line(30, "M3")?;
                fixture.git(&["commit", "-am", "M3"])?;
            }
            if !copy
                && !matches!(
                    case,
                    Case::WithoutEarlierPart | Case::MainFirstWithoutEarlierPart
                )
            {
                fixture.git(&["merge", "--no-ff", "-m", "merge A", &earlier.to_string()])?;
            }
            if case == Case::NoCut {
                fixture.edit_primary_line(10, "line 10")?;
                fixture.git(&["commit", "-am", "restore line 10"])?;
            }
            if case != Case::WithoutTip {
                fixture.git(&["cherry-pick", &protected_tip.to_string()])?;
            }
            match case {
                Case::RestoredLine10 | Case::RestoredCopy => {
                    fixture.edit_primary_line(10, "line 10")?;
                    fixture.git(&["commit", "-am", "restore line 10"])?;
                },
                Case::ChangedEarlierPart => {
                    fixture.edit_primary_line(10, "later main edit")?;
                    fixture.git(&["commit", "-am", "change line 10"])?;
                },
                Case::RestoredLine20 => {
                    fixture.edit_primary_line(20, "line 20")?;
                    fixture.git(&["commit", "-am", "restore line 20"])?;
                },
                _ => {},
            }
            let target = refs::head_object_id(fixture.root())?;
            let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
            Ok(fixture.equivalence(&scopes, &protected_tip, &target)?)
        }
    }

    #[derive(Clone, Copy)]
    enum SideMergeTip {
        Merge,
        LaterCopy,
    }

    fn compare_side_merge(tip: SideMergeTip) -> FixtureResult<ScopedPatchComparison> {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.git(&["switch", "-c", "side"])?;
        fixture.edit_primary_line(10, "side work")?;
        fixture.commit("C")?;

        fixture.git(&["switch", "main"])?;
        fixture.edit_primary_line(35, "main work")?;
        fixture.commit("M0")?;
        fixture.git(&["cherry-pick", "side"])?;

        fixture.git(&["switch", "phase"])?;
        fixture.edit_primary_line(20, "phase work")?;
        let earlier = fixture.commit("A")?;
        fixture.git(&["merge", "--no-ff", "-m", "M1", "main"])?;
        // M1 already contains the copy of C. The merge of side changes no line.
        fixture.git(&["merge", "--no-ff", "-m", "O", "side"])?;
        if matches!(tip, SideMergeTip::LaterCopy) {
            fixture.edit_primary_line(50, "later work")?;
            fixture.commit("B")?;
        }
        let protected_tip = refs::head_object_id(fixture.root())?;

        fixture.git(&["switch", "main"])?;
        fixture.git(&["cherry-pick", &earlier.to_string()])?;
        fixture.edit_primary_line(10, "line 10")?;
        fixture.commit("restore line 10")?;
        if matches!(tip, SideMergeTip::LaterCopy) {
            fixture.git(&["cherry-pick", "phase"])?;
        }
        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        Ok(fixture.equivalence(&scopes, &protected_tip, &target)?)
    }

    #[test]
    fn a_copy_at_the_cut_does_not_prove_the_side_branch() -> FixtureResult {
        assert_eq!(
            compare_side_merge(SideMergeTip::Merge)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn a_later_copy_does_not_prove_the_side_branch() -> FixtureResult {
        assert_eq!(
            compare_side_merge(SideMergeTip::LaterCopy)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn a_merge_onto_the_phase_start_does_not_separate_the_copies() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.git(&["switch", "-c", "side"])?;
        fixture.edit_primary_line(10, "earlier part")?;
        fixture.commit("A")?;
        fixture.git(&["switch", "phase"])?;
        fixture.git(&["merge", "--no-ff", "-m", "merge A", "side"])?;
        fixture.edit_primary_line(20, "tip")?;
        let protected_tip = fixture.commit("B")?;

        fixture.git(&["switch", "main"])?;
        fixture.git(&["cherry-pick", "-x", "side"])?;
        fixture.edit_primary_line(35, "intervening main change")?;
        fixture.commit("main work")?;
        fixture.git(&["cherry-pick", "phase"])?;
        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    // The first step of many phases is a merge of main into a branch that main does not have.
    #[test]
    fn a_merge_of_main_directly_after_the_phase_start_separates_the_tip() -> FixtureResult {
        let mut fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.edit_primary_line(5, "earlier phase")?;
        fixture.phase_start_head = fixture.commit("S")?;
        fixture.git(&["switch", "main"])?;
        fixture.edit_primary_line(30, "M1")?;
        fixture.commit("M1")?;
        fixture.git(&["switch", "phase"])?;
        fixture.git(&["merge", "--no-ff", "-m", "merge M1", "main"])?;
        fixture.edit_primary_line(20, "tip")?;
        let protected_tip = fixture.commit("B")?;

        fixture.git(&["switch", "main"])?;
        fixture.edit_primary_line(30, "M3")?;
        fixture.commit("M3")?;
        fixture.git(&["cherry-pick", "phase"])?;
        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn a_branch_from_before_the_phase_start_cannot_hide_a_reversal() -> FixtureResult {
        let mut fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.git(&["branch", "side"])?;
        fixture.git(&["switch", "main"])?;
        fixture.edit_primary_line(35, "main work")?;
        let shared = fixture.commit("X1")?;
        fixture.edit_primary_line(5, "start work")?;
        fixture.phase_start_head = fixture.commit("S")?;

        fixture.git(&["switch", "side"])?;
        fixture.edit_primary_line(10, "side work")?;
        let side_work = fixture.commit("K")?;
        fixture.git(&["merge", "--no-ff", "-m", "M1", &shared.to_string()])?;

        fixture.git(&["switch", "phase"])?;
        fixture.git(&["merge", "--ff-only", "main"])?;
        fixture.git(&["merge", "--no-ff", "-m", "O", "side"])?;
        // D restores the text from M1. A replay from M1 would miss this change.
        fixture.edit_primary_line(5, "line 5")?;
        let protected_tip = fixture.commit("D")?;

        fixture.git(&["switch", "main"])?;
        fixture.git(&["cherry-pick", &side_work.to_string()])?;
        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[derive(Clone, Copy)]
    enum TargetMerges {
        Copy,
        RevertedCopy,
        CopyAfterRevert,
        NestedCopy,
        Unrelated,
        SplitCopy,
    }

    fn merge_branches_around_direct_commit(
        fixture: &PatchEquivalenceFixture,
        changes: TargetMerges,
    ) -> FixtureResult<GitObjectId> {
        // Each merge has the same tree as its second parent. Git omits both from the path history.
        fixture.git(&["switch", "-c", "first", "main"])?;
        match changes {
            TargetMerges::Copy | TargetMerges::RevertedCopy | TargetMerges::CopyAfterRevert => {
                fixture.git(&["cherry-pick", "-x", "phase"])?;
            },
            TargetMerges::NestedCopy => {
                fixture.git(&["switch", "-c", "inner"])?;
                fixture.git(&["cherry-pick", "-x", "phase"])?;
                fixture.git(&["switch", "first"])?;
                fixture.git(&["merge", "--no-ff", "-m", "merge inner", "inner"])?;
            },
            TargetMerges::Unrelated => {
                fixture.edit_primary_line(10, "other work")?;
                fixture.commit("other work")?;
            },
            TargetMerges::SplitCopy => {
                fixture.edit_primary_line(20, "phase work")?;
                fixture.commit("first half")?;
            },
        }
        fixture.git(&["switch", "main"])?;
        fixture.git(&["merge", "--no-ff", "-m", "M1", "first"])?;
        let (line, text) = match changes {
            TargetMerges::RevertedCopy | TargetMerges::CopyAfterRevert => (20, "line 20"),
            TargetMerges::Unrelated => (50, "direct change"),
            TargetMerges::Copy | TargetMerges::NestedCopy | TargetMerges::SplitCopy => {
                (30, "direct change")
            },
        };
        fixture.edit_primary_line(line, text)?;
        fixture.commit("D")?;

        let second = match changes {
            TargetMerges::CopyAfterRevert => SecondChange::Copy,
            _ => SecondChange::Line(40),
        };
        merge_second_change(fixture, second)
    }

    #[derive(Clone, Copy)]
    enum SecondChange {
        Copy,
        RestorePhaseWork,
        Line(usize),
    }

    fn merge_second_change(
        fixture: &PatchEquivalenceFixture,
        change: SecondChange,
    ) -> FixtureResult<GitObjectId> {
        fixture.git(&["switch", "-c", "second"])?;
        match change {
            SecondChange::Copy => fixture.git(&["cherry-pick", "-x", "phase"])?,
            SecondChange::RestorePhaseWork => fixture.git(&["revert", "--no-edit", "HEAD"])?,
            SecondChange::Line(line) => {
                fixture.edit_primary_line(line, "second change")?;
                fixture.commit("second change")?;
            },
        }
        fixture.git(&["switch", "main"])?;
        fixture.git(&["merge", "--no-ff", "-m", "M2", "second"])?;
        Ok(refs::head_object_id(fixture.root())?)
    }

    fn compare_single_commit_with_target_merges(
        changes: TargetMerges,
    ) -> FixtureResult<ScopedPatchComparison> {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.edit_primary_line(20, "phase work")?;
        if matches!(changes, TargetMerges::SplitCopy) {
            fixture.edit_primary_line(40, "second change")?;
        }
        let protected_tip = fixture.commit("phase work")?;
        let target = merge_branches_around_direct_commit(&fixture, changes)?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        Ok(fixture.equivalence(&scopes, &protected_tip, &target)?)
    }

    #[derive(Clone, Copy)]
    enum RestoredEdit {
        Direct,
        CherryPick,
        DirectAfterNestedMerge,
        FastForwardBeforeNestedMerge,
    }

    fn compare_restored_edit(edit: RestoredEdit) -> FixtureResult<ScopedPatchComparison> {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.edit_primary_line(10, "bad")?;
        let original = fixture.commit("A")?;
        fixture.edit_primary_line(10, "line 10")?;
        fixture.edit_primary_line(20, "kept change")?;
        fixture.commit("R")?;

        fixture.git(&["switch", "main"])?;
        if matches!(edit, RestoredEdit::FastForwardBeforeNestedMerge) {
            fixture.git(&["merge", "--ff-only", &original.to_string()])?;
        }
        let branch = if matches!(
            edit,
            RestoredEdit::DirectAfterNestedMerge | RestoredEdit::FastForwardBeforeNestedMerge
        ) {
            fixture.git(&["switch", "-c", "Y"])?;
            fixture.git(&["merge", "--no-ff", "-m", "merge phase", "phase"])?;
            fixture.git(&["switch", "main"])?;
            "Y"
        } else {
            "phase"
        };
        fixture.git(&["merge", "--no-ff", "-m", "Ms", branch])?;
        fixture.git(&["switch", "phase"])?;
        fixture.edit_primary_line(30, "later change")?;
        let protected_tip = fixture.commit("B")?;

        fixture.git(&["switch", "main"])?;
        if matches!(edit, RestoredEdit::CherryPick) {
            fixture.git(&["cherry-pick", &original.to_string()])?;
        } else {
            fixture.edit_primary_line(10, "bad")?;
            fixture.commit("D")?;
        }
        fixture.git(&["cherry-pick", "phase"])?;
        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        Ok(fixture.equivalence(&scopes, &protected_tip, &target)?)
    }

    #[test]
    fn a_direct_edit_that_restores_a_reverted_change_blocks_proof() -> FixtureResult {
        assert_eq!(
            compare_restored_edit(RestoredEdit::Direct)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn a_cherry_pick_of_a_reverted_change_blocks_proof() -> FixtureResult {
        assert_eq!(
            compare_restored_edit(RestoredEdit::CherryPick)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn a_nested_merge_cannot_hide_a_restored_change() -> FixtureResult {
        assert_eq!(
            compare_restored_edit(RestoredEdit::DirectAfterNestedMerge)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn limit_main_can_restore_a_fast_forward_change_after_a_nested_revert() -> FixtureResult {
        // Known limit: the check accepts this state, although main restored a change that the
        // holder removed.
        assert_eq!(
            compare_restored_edit(RestoredEdit::FastForwardBeforeNestedMerge)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn a_revert_separates_two_merged_copies_of_the_same_commit() -> FixtureResult {
        assert_eq!(
            compare_single_commit_with_target_merges(TargetMerges::CopyAfterRevert)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn a_later_unrelated_merge_preserves_the_proof_of_a_nested_copy() -> FixtureResult {
        assert_eq!(
            compare_single_commit_with_target_merges(TargetMerges::NestedCopy)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn a_later_unrelated_merge_preserves_the_proof_of_a_merged_copy() -> FixtureResult {
        assert_eq!(
            compare_single_commit_with_target_merges(TargetMerges::Copy)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    fn trace_comparison(
        test: &str,
        run: impl FnOnce(&PatchEquivalenceFixture, &GitObjectId, &Path) -> FixtureResult,
    ) -> FixtureResult {
        const CHILD: &str = "CARGO_BERTH_TEST_TRACED_COMPARISON";
        const TRACE: &str = "GIT_TRACE2_EVENT";
        if var_os(CHILD).is_none() {
            let trace = tempdir()?;
            let output = Command::new(current_exe()?)
                .args(["--exact", test, "--nocapture"])
                .env(CHILD, "1")
                .env(TRACE, trace.path().join("git.json"))
                .bounded_output()?;
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{output:?}"
            );
            return Ok(());
        }

        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let protected_tip = fixture.first_phase_edit()?;
        let trace = var_os(TRACE).ok_or("trace path")?;
        run(&fixture, &protected_tip, Path::new(&trace))
    }

    fn check_comparison_processes(
        fixture: &PatchEquivalenceFixture,
        protected_tip: &GitObjectId,
        target: &GitObjectId,
        paths: &[&str],
        trace: &Path,
        expected: &[&str],
    ) -> FixtureResult {
        let mut file = fs::File::open(trace)?;
        file.seek(SeekFrom::End(0))?;
        assert_eq!(
            fixture.equivalence(&fixture::file_scopes(paths)?, protected_tip, target)?,
            ScopedPatchComparison::Equivalent
        );
        let mut events = String::new();
        file.read_to_string(&mut events)?;
        let mut starts = Vec::new();
        for line in events.lines() {
            let mut event: Value = serde_json::from_str(line)?;
            if event["event"] == "start" && !event["sid"].as_str().ok_or("Git sid")?.contains('/') {
                starts.push(event["argv"].take());
            }
        }
        // Git receives --no-optional-locks before the command.
        // Concurrent reads can start in any order.
        let mut commands = starts
            .iter()
            .map(|argv| argv[2].as_str().unwrap_or_default())
            .collect::<Vec<_>>();
        commands.sort_unstable();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(commands, expected, "{starts:?}");
        Ok(())
    }

    #[test]
    fn a_phase_merge_without_a_restored_file_starts_no_extra_replay() -> FixtureResult {
        const TEST: &str =
            "git::patch::tests::a_phase_merge_without_a_restored_file_starts_no_extra_replay";
        trace_comparison(TEST, |fixture, protected_tip, trace| {
            let target = fixture.merge_after_main_edit(protected_tip)?;
            let expected = [MERGE_COMPARISON.as_slice(), PHASE_MERGE.as_slice()].concat();
            check_comparison_processes(
                fixture,
                protected_tip,
                &target,
                &[PRIMARY_PATH],
                trace,
                &expected,
            )
        })
    }

    #[test]
    fn a_clean_merge_of_main_reads_the_phase_log_without_an_extra_replay() -> FixtureResult {
        const TEST: &str =
            "git::patch::tests::a_clean_merge_of_main_reads_the_phase_log_without_an_extra_replay";
        trace_comparison(TEST, |fixture, _, trace| {
            // Main alone changes and restores the secondary file before the holder merges main.
            fixture.git(&["switch", "main"])?;
            fixture.write(SECONDARY_PATH, "temporary change\n")?;
            fixture.commit("X")?;
            fixture.restore_secondary_file(&fixture.phase_start_head)?;
            fixture.write(SCRIPT_PATH, "main work\n")?;
            fixture.commit("Y")?;
            fixture.git(&["switch", "phase"])?;
            fixture.git(&["merge", "--no-ff", "-m", "merge main", "main"])?;
            let work = refs::head_object_id(fixture.root())?;
            let target = fixture.merge_after_main_edit(&work)?;
            let expected = [
                MERGE_COMPARISON.as_slice(),
                PHASE_MERGE.as_slice(),
                // The merge of main is one more scoped phase commit, so coverage replays from it
                // too.
                &[GIT_MERGE_TREE_COMMAND, GIT_DIFF_COMMAND],
                &[GIT_LOG_COMMAND],
            ]
            .concat();
            check_comparison_processes(
                fixture,
                &work,
                &target,
                &[PRIMARY_PATH, SECONDARY_PATH],
                trace,
                &expected,
            )
        })
    }

    #[test]
    fn a_proved_comparison_starts_no_process_for_an_omitted_merge() -> FixtureResult {
        const TEST: &str =
            "git::patch::tests::a_proved_comparison_starts_no_process_for_an_omitted_merge";
        trace_comparison(TEST, |fixture, protected_tip, trace| {
            fixture.git(&["switch", "-c", "first", "main"])?;
            fixture.git(&["cherry-pick", "-x", "phase"])?;
            let earlier = refs::head_object_id(fixture.root())?;
            check_comparison_processes(
                fixture,
                protected_tip,
                &earlier,
                &[PRIMARY_PATH],
                trace,
                &[
                    GIT_DIFF_COMMAND,
                    GIT_DIFF_COMMAND,
                    GIT_LOG_COMMAND,
                    GIT_MERGE_BASE_COMMAND,
                    GIT_MERGE_TREE_COMMAND,
                    GIT_REV_LIST_COMMAND,
                ],
            )?;

            fixture.git(&["switch", "main"])?;
            fixture.git(&["merge", "--no-ff", "-m", "M1", "first"])?;
            let target = merge_second_change(fixture, SecondChange::Line(40))?;
            check_comparison_processes(
                fixture,
                protected_tip,
                &target,
                &[PRIMARY_PATH],
                trace,
                &MERGE_COMPARISON,
            )?;
            check_part_starts_no_merge_lookup(fixture, protected_tip, earlier, target, trace)
        })
    }

    fn check_part_starts_no_merge_lookup(
        fixture: &PatchEquivalenceFixture,
        protected_tip: &GitObjectId,
        earlier: GitObjectId,
        target: GitObjectId,
        trace: &Path,
    ) -> FixtureResult {
        // Model an unmatched merge with a later parent at the start of the part.
        // The first position check in the comparisons above never needs this lookup.
        let history = TargetFirstParentHistory {
            commits:        vec![target.clone(), earlier.clone()],
            scoped_commits: vec![target.clone(), earlier.clone()],
            scoped_merges:  vec![(target.clone(), vec![fixture.phase_start_head.clone()])],
        };
        let introductions = TargetIntroductions::linear(history.scoped_commits.iter());
        let difference = ScopedSymmetricDifference {
            unmatched:          UnmatchedCommits {
                protected_unmatched_commit: ProtectedUnmatchedCommit::Absent,
                target_unmatched_commits:   HashSet::from([target, earlier]),
            },
            protected_merges:   Vec::new(),
            equivalent_commits: HashSet::new(),
        };
        let size = fs::metadata(trace)?.len();
        let roles = difference.scoped_merge_roles(
            fixture.root(),
            &fixture.phase_start_head,
            ScopedRange::Part(protected_tip),
            &history,
            &introductions,
            &TargetScopedChangePosition::Unproven,
        )?;
        assert!(roles.omitted_without_copy.is_empty());
        assert!(roles.phase_merges.is_empty());
        assert_eq!(fs::metadata(trace)?.len(), size);
        Ok(())
    }

    #[test]
    fn a_later_unrelated_merge_preserves_the_proof_after_the_phase_merges_main() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.edit_primary_line(10, "earlier part")?;
        fixture.commit("A")?;
        fixture.git(&["switch", "main"])?;
        fixture.git(&["cherry-pick", "-x", "phase"])?;
        fixture.edit_primary_line(50, "main work")?;
        fixture.commit("main work")?;
        fixture.git(&["switch", "phase"])?;
        fixture.git(&["merge", "--no-ff", "-m", "merge main", "main"])?;
        fixture.edit_primary_line(20, "phase work")?;
        let protected_tip = fixture.commit("B")?;

        let target = merge_branches_around_direct_commit(&fixture, TargetMerges::Copy)?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        let part = first_unproven_part(
            fixture.root(),
            &fixture.phase_start_head,
            &scopes,
            &protected_tip,
            &target,
        );
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        assert!(part.is_none());
        Ok(())
    }

    #[derive(Clone, Copy)]
    enum UnrelatedBranchStart {
        BeforeSecondParent,
        AfterFirstParentMerge,
    }

    fn check_merge_with_both_parents_on_target(
        case: PhaseHistory,
        branch_start: UnrelatedBranchStart,
        expected: ScopedPatchComparison,
    ) -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.first_phase_edit()?;
        fixture.merge_main_twice(case)?;
        let protected_tip = refs::head_object_id(fixture.root())?;

        let merge_outside_reservation = |branch: &str| -> FixtureResult {
            fixture.git(&["switch", "-c", branch])?;
            fixture.write(SECONDARY_PATH, branch)?;
            fixture.commit(branch)?;
            fixture.git(&["switch", "main"])?;
            fixture.git(&["merge", "--no-ff", "-m", branch, branch])?;
            Ok(())
        };
        // Main is the second parent. Its parent is the merge base of the two parents.
        fixture.git(&["switch", "main"])?;
        match branch_start {
            UnrelatedBranchStart::BeforeSecondParent => {
                fixture.git(&["switch", "-c", "earlier", "main^"])?;
                fixture.edit_primary_line(60, "unrelated change")?;
                fixture.commit("unrelated change")?;
                fixture.git(&["switch", "main"])?;
                fixture.git(&["merge", "--no-ff", "-m", "merge earlier", "earlier"])?;
            },
            UnrelatedBranchStart::AfterFirstParentMerge => merge_outside_reservation("before-one")?,
        }
        merge_outside_reservation("before-two")?;
        fixture.git(&["merge", "--no-ff", "-m", "merge first parent", "phase^1"])?;
        let target = match branch_start {
            UnrelatedBranchStart::BeforeSecondParent => {
                merge_outside_reservation("after")?;
                refs::head_object_id(fixture.root())?
            },
            UnrelatedBranchStart::AfterFirstParentMerge => {
                merge_second_change(&fixture, SecondChange::Line(60))?
            },
        };

        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        if matches!(branch_start, UnrelatedBranchStart::BeforeSecondParent) {
            // The two unmatched merges leave the whole phase without a proof.
            let whole = compare_scoped_range(
                fixture.root(),
                &fixture.phase_start_head,
                &scopes,
                ScopedRange::Phase(&protected_tip),
                &target,
                ScopedPatchTargetHistory::NeedsGitQueries,
            );
            assert!(matches!(
                whole,
                Ok(ScopedRangeComparison::Compared(
                    ScopedPatchComparison::Different
                ))
            ));
        }
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            expected
        );
        if case == Case::ManualMergeEdit {
            let part = first_unproven_part(
                fixture.root(),
                &fixture.phase_start_head,
                &scopes,
                &protected_tip,
                &target,
            );
            assert!(
                matches!(part, Some(UnprovenPhasePart::Merge(commit)) if commit == protected_tip)
            );
        }
        Ok(())
    }

    #[test]
    fn both_parents_on_the_target_prove_a_clean_merge_after_unrelated_merges() -> FixtureResult {
        check_merge_with_both_parents_on_target(
            Case::Complete,
            UnrelatedBranchStart::AfterFirstParentMerge,
            ScopedPatchComparison::Equivalent,
        )
    }

    #[test]
    fn both_parents_on_the_target_leave_a_manual_merge_edit_unproven() -> FixtureResult {
        check_merge_with_both_parents_on_target(
            Case::ManualMergeEdit,
            UnrelatedBranchStart::AfterFirstParentMerge,
            ScopedPatchComparison::Different,
        )
    }

    #[test]
    fn the_cut_proves_only_the_clean_merge_when_two_target_merges_are_unmatched() -> FixtureResult {
        for (case, expected) in [
            (Case::Complete, ScopedPatchComparison::Equivalent),
            (Case::ManualMergeEdit, ScopedPatchComparison::Different),
        ] {
            check_merge_with_both_parents_on_target(
                case,
                UnrelatedBranchStart::BeforeSecondParent,
                expected,
            )?;
        }
        Ok(())
    }

    #[test]
    fn a_later_unrelated_merge_cannot_prove_a_reverted_copy() -> FixtureResult {
        assert_eq!(
            compare_single_commit_with_target_merges(TargetMerges::RevertedCopy)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn two_unrelated_merges_cannot_prove_missing_phase_work() -> FixtureResult {
        assert_eq!(
            compare_single_commit_with_target_merges(TargetMerges::Unrelated)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn two_merges_with_a_direct_commit_between_them_prove_both_halves_of_one_commit()
    -> FixtureResult {
        assert_eq!(
            compare_single_commit_with_target_merges(TargetMerges::SplitCopy)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[derive(Clone, Copy)]
    enum MergedPhase {
        Kept,
        Reverted,
        RevertedWithMissingWork,
        Restored,
        FastForward,
    }

    fn check_missing_work(fixture: &PatchEquivalenceFixture, work: &GitObjectId) -> FixtureResult {
        fixture.add_missing_work()?;
        let protected_tip = fixture.finish_phase_outside_reservation()?;
        fixture.git(&["switch", "main"])?;
        fixture.merge_phase_work(work)?;
        let target = merge_branches_around_direct_commit(fixture, TargetMerges::Unrelated)?;
        assert_eq!(
            fixture.compare_primary(&protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    fn check_phase_around_later_merge(case: MergedPhase) -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let work = fixture.first_phase_edit()?;
        if matches!(case, MergedPhase::RevertedWithMissingWork) {
            fixture.add_missing_work()?;
        }
        let protected_tip = fixture.finish_phase_outside_reservation()?;
        fixture.git(&["switch", "main"])?;
        if matches!(case, MergedPhase::FastForward) {
            fixture.git(&["merge", "--ff-only", &work.to_string()])?;
        } else {
            fixture.merge_phase_work(&work)?;
        }
        let before = match case {
            MergedPhase::Kept | MergedPhase::FastForward => {
                fixture.edit_primary_line(30, "direct change")?;
                ScopedPatchComparison::Equivalent
            },
            MergedPhase::Reverted
            | MergedPhase::RevertedWithMissingWork
            | MergedPhase::Restored => {
                fixture.edit_primary_line(20, "line 20")?;
                ScopedPatchComparison::Different
            },
        };
        let direct = fixture.commit("D")?;
        assert_eq!(fixture.compare_primary(&protected_tip, &direct)?, before);
        let (change, after) = match case {
            MergedPhase::Restored => (
                SecondChange::RestorePhaseWork,
                ScopedPatchComparison::Equivalent,
            ),
            MergedPhase::FastForward => (SecondChange::Line(40), ScopedPatchComparison::Different),
            _ => (SecondChange::Line(40), before),
        };
        let target = merge_second_change(&fixture, change)?;
        assert_eq!(fixture.compare_primary(&protected_tip, &target)?, after);
        Ok(())
    }

    #[test]
    fn a_clean_phase_merge_counts_after_an_earlier_main_edit_to_the_same_file() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let work = fixture.first_phase_edit()?;
        let protected_tip = fixture.finish_phase_outside_reservation()?;
        fixture.merge_after_main_edit(&work)?;
        let target = merge_branches_around_direct_commit(&fixture, TargetMerges::Unrelated)?;
        assert_eq!(
            fixture.compare_primary(&protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn a_phase_merge_cannot_prove_a_missing_restoration_in_another_reserved_file() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.take_main_edit()?;
        check_missing_restoration(&fixture)
    }

    #[test]
    fn coverage_refuses_a_missing_restoration_without_a_shared_main_commit() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.write(SECONDARY_PATH, "holder edit\n")?;
        check_missing_restoration(&fixture)
    }

    fn check_missing_restoration(fixture: &PatchEquivalenceFixture) -> FixtureResult {
        let first = fixture.first_phase_edit()?;
        fixture.restore_secondary_file(&fixture.phase_start_head)?;
        let protected_tip = fixture.commit("h2")?;
        let target = fixture.merge_after_main_edit(&first)?;

        // Only the primary file has a net change. Replay from the first edit detects the missing
        // restoration.
        let scopes = fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn a_phase_merge_proves_the_whole_phase_with_two_merge_bases() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let work = fixture.first_phase_edit()?;
        fixture.git(&["switch", "main"])?;
        let outside = fixture.finish_phase_outside_reservation()?;
        fixture.git(&["switch", "phase"])?;
        // The holder merge matches its first parent in the only reserved file.
        fixture.git(&["merge", "--no-ff", "-m", "merge outside work", "main"])?;
        let protected_tip = refs::head_object_id(fixture.root())?;
        let target = fixture.merge_after_main_edit(&work)?;
        let bases = command::query(
            fixture.root(),
            [GIT_MERGE_BASE_COMMAND, "--all", "phase", "main"],
        )?
        .success()?;
        assert_eq!(
            GitOutputSource::Child(&bases.source)
                .commits(bases.output.stdout)?
                .into_iter()
                .collect::<HashSet<_>>(),
            HashSet::from([work, outside])
        );

        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        let whole = compare_scoped_range(
            fixture.root(),
            &fixture.phase_start_head,
            &scopes,
            ScopedRange::Phase(&protected_tip),
            &target,
            ScopedPatchTargetHistory::NeedsGitQueries,
        );
        assert!(matches!(
            whole,
            Ok(ScopedRangeComparison::Compared(
                ScopedPatchComparison::Equivalent
            ))
        ));
        Ok(())
    }

    #[derive(Clone, Copy)]
    enum Restoration {
        Kept,
        HolderMergeKept,
        HolderMergeUndone,
        HolderMergeDroppedWithoutMainEdit,
        ThirdText,
        DroppedInMerge,
        UndoneDirectly,
        UndoneByBranch,
        LostAfterRevert,
    }

    fn check_restoration(case: Restoration, expected: ScopedPatchComparison) -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let (original, work) = if matches!(
            case,
            Restoration::HolderMergeKept
                | Restoration::HolderMergeUndone
                | Restoration::HolderMergeDroppedWithoutMainEdit
        ) {
            let original = fixture.commit_main_edit()?;
            fixture.first_phase_edit()?;
            fixture.git(&["merge", "--no-ff", "--no-commit", "main"])?;
            fixture.restore_secondary_file(&fixture.phase_start_head)?;
            (
                original,
                fixture.commit("keep the original file in the merge")?,
            )
        } else {
            let original = fixture.take_main_edit()?;
            fixture.restore_secondary_file(&fixture.phase_start_head)?;
            (original, fixture.first_phase_edit()?)
        };
        let protected_tip = fixture.finish_phase_in(PRIMARY_BACKUP_PATH)?;
        if matches!(case, Restoration::HolderMergeDroppedWithoutMainEdit) {
            fixture.git(&["switch", "main"])?;
        } else {
            fixture.earlier_main_edit()?;
        }
        if matches!(
            case,
            Restoration::DroppedInMerge | Restoration::HolderMergeDroppedWithoutMainEdit
        ) {
            fixture.git(&["merge", "--no-ff", "--no-commit", &work.to_string()])?;
            fixture.restore_secondary_file(&original)?;
            fixture.commit("K")?;
        } else {
            fixture.merge_phase_work(&work)?;
        }
        match case {
            Restoration::Kept
            | Restoration::HolderMergeKept
            | Restoration::DroppedInMerge
            | Restoration::HolderMergeDroppedWithoutMainEdit => {},
            Restoration::ThirdText => {
                fixture.write(SECONDARY_PATH, "third text\n")?;
                fixture.commit("replace the restored line")?;
            },
            Restoration::UndoneDirectly | Restoration::HolderMergeUndone => {
                fixture.restore_secondary_file(&original)?;
                fixture.commit("repeat X")?;
            },
            Restoration::UndoneByBranch => {
                fixture.git(&[
                    "switch",
                    "-c",
                    "copy",
                    &fixture.phase_start_head.to_string(),
                ])?;
                fixture.git(&["cherry-pick", "-x", &original.to_string()])?;
                fixture.git(&["switch", "main"])?;
                fixture.git(&["merge", "--no-ff", "-m", "merge copy", "copy"])?;
            },
            Restoration::LostAfterRevert => {
                fixture.git(&["revert", "--no-edit", "-m", "1", "HEAD"])?;
                fixture.first_phase_edit()?;
            },
        }
        let target = refs::head_object_id(fixture.root())?;
        if matches!(case, Restoration::HolderMergeDroppedWithoutMainEdit) {
            let secondary = |commit: &GitObjectId| {
                object::object_id(fixture.root(), &format!("{commit}:{SECONDARY_PATH}"))
            };
            let start = secondary(&fixture.phase_start_head)?;
            let replacement = secondary(&original)?;
            assert_ne!(start, replacement);
            assert_eq!(secondary(&protected_tip)?, start);
            assert_eq!(secondary(&target)?, replacement);
        }
        let scopes = fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            expected
        );
        Ok(())
    }

    #[test]
    fn main_can_keep_a_restoration_from_a_holder_merge() -> FixtureResult {
        check_restoration(
            Restoration::HolderMergeKept,
            ScopedPatchComparison::Equivalent,
        )
    }

    #[test]
    fn main_cannot_undo_a_restoration_from_a_holder_merge() -> FixtureResult {
        check_restoration(
            Restoration::HolderMergeUndone,
            ScopedPatchComparison::Different,
        )
    }

    // Accepted limit. Without a separate main edit to the other file, Git can omit the merge.
    // The comparison then skips the restoration check and returns Equivalent.
    #[test]
    fn limit_main_can_drop_a_holder_merge_restoration_when_the_other_file_matches() -> FixtureResult
    {
        check_restoration(
            Restoration::HolderMergeDroppedWithoutMainEdit,
            ScopedPatchComparison::Equivalent,
        )
    }

    #[test]
    fn a_phase_merge_proves_a_restoration_that_main_keeps() -> FixtureResult {
        check_restoration(Restoration::Kept, ScopedPatchComparison::Equivalent)
    }

    #[test]
    fn a_later_main_merge_cannot_explain_an_earlier_holder_restoration() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let original = fixture.take_main_edit()?;
        fixture.write(SCRIPT_PATH, "outside the reservation\n")?;
        fixture.commit("h0")?;
        fixture.restore_secondary_file(&fixture.phase_start_head)?;
        let work = fixture.first_phase_edit()?;
        fixture.git(&["switch", "main"])?;
        fixture.restore_secondary_file(&fixture.phase_start_head)?;
        fixture.commit("Y")?;
        fixture.git(&["switch", "phase"])?;
        fixture.git(&["merge", "--no-ff", "-m", "merge Y", "main"])?;
        let protected_tip = fixture.finish_phase_in(PRIMARY_BACKUP_PATH)?;
        fixture.merge_after_main_edit(&work)?;
        fixture.restore_secondary_file(&original)?;
        let target = fixture.commit("repeat X")?;

        // The phase parts can accept the work by ancestry. Check the restoration directly.
        let start = &fixture.phase_start_head;
        let log = target_first_parent_log(fixture.root(), start, &target)
            .map_err(|_| "cannot read the first-parent log")?;
        let first_parent_commits =
            parse_logged_commits(GitOutputSource::Child(&log.source), &log.output.stdout)
                .map_err(|_| "cannot parse the first-parent log")?;
        let phase_commits =
            reachability::newly_reachable_commits(fixture.root(), start, &protected_tip)?
                .into_iter()
                .collect();
        let scopes = fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?;
        assert!(matches!(
            restored_files_contained(
                fixture.root(),
                &protected_tip,
                &target,
                &scopes,
                &[PRIMARY_PATH.to_owned()],
                &first_parent_commits,
                &phase_commits,
            ),
            Ok(RestoredFiles::Lost)
        ));
        Ok(())
    }

    #[test]
    fn separate_files_cannot_prove_a_phase_after_main_undoes_a_restoration() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_files(&[PRIMARY_PATH, SCRIPT_PATH])?;
        let original = fixture.take_main_edit()?;
        fixture.restore_secondary_file(&fixture.phase_start_head)?;
        fixture.edit_line(SCRIPT_PATH, 20, "shared edit")?;
        let work = fixture.first_phase_edit()?;
        let protected_tip = fixture.finish_phase_in(PRIMARY_BACKUP_PATH)?;

        fixture.git(&["switch", "main"])?;
        fixture.edit_line(SCRIPT_PATH, 20, "shared edit")?;
        fixture.edit_line(SCRIPT_PATH, 50, "line 50\nextra line")?;
        fixture.commit("D0")?;
        fixture.merge_phase_work(&work)?;
        fixture.restore_secondary_file(&original)?;
        let target = fixture.commit("repeat X")?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH, SCRIPT_PATH, SECONDARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[derive(Clone, Copy)]
    enum IndependentMainEdit {
        New,
        Repeated,
        RepeatedAfterUnrelatedMerge,
    }

    fn check_independent_main_edit(case: IndependentMainEdit) -> FixtureResult {
        let paths = [PRIMARY_PATH, SECONDARY_PATH];
        let fixture = PatchEquivalenceFixture::numbered_files(&paths)?;
        fixture.git(&["switch", "main"])?;
        fixture.edit_line(SECONDARY_PATH, 10, "main edit")?;
        fixture.edit_line(SECONDARY_PATH, 50, "temporary edit")?;
        fixture.commit("X")?;
        fixture.edit_line(SECONDARY_PATH, 50, "line 50")?;
        fixture.commit("Y")?;
        fixture.git(&["switch", "phase"])?;
        fixture.git(&["merge", "--ff-only", "main"])?;
        if matches!(case, IndependentMainEdit::RepeatedAfterUnrelatedMerge) {
            fixture.git(&[
                "switch",
                "-c",
                "outside",
                &fixture.phase_start_head.to_string(),
            ])?;
            fixture.write(SCRIPT_PATH, "unrelated work\n")?;
            fixture.commit("U")?;
            fixture.git(&["switch", "phase"])?;
            fixture.git(&["merge", "--no-ff", "-m", "merge U", "outside"])?;
        }
        fixture.restore_secondary_file(&fixture.phase_start_head)?;
        fixture.first_phase_edit()?;
        let protected_tip = fixture.finish_phase_in(PRIMARY_BACKUP_PATH)?;
        fixture.git(&["switch", "main"])?;
        let text = match case {
            IndependentMainEdit::New => "independent edit",
            IndependentMainEdit::Repeated | IndependentMainEdit::RepeatedAfterUnrelatedMerge => {
                "temporary edit"
            },
        };
        fixture.edit_line(SECONDARY_PATH, 50, text)?;
        fixture.edit_primary_line(30, "earlier main change")?;
        fixture.commit("D0")?;
        fixture.merge_phase_work(&protected_tip)?;
        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&paths)?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn a_conflict_on_an_independent_main_line_preserves_the_restoration_proof() -> FixtureResult {
        check_independent_main_edit(IndependentMainEdit::New)
    }

    #[test]
    fn repeating_an_independent_main_edit_preserves_the_restoration_proof() -> FixtureResult {
        check_independent_main_edit(IndependentMainEdit::Repeated)
    }

    #[test]
    fn an_unrelated_merge_preserves_proof_when_main_repeats_an_edit() -> FixtureResult {
        check_independent_main_edit(IndependentMainEdit::RepeatedAfterUnrelatedMerge)
    }

    #[test]
    fn limit_main_can_replace_a_restored_line_with_a_third_text() -> FixtureResult {
        check_restoration(Restoration::ThirdText, ScopedPatchComparison::Equivalent)
    }

    #[test]
    fn a_manual_phase_merge_cannot_discard_a_restored_file() -> FixtureResult {
        check_restoration(
            Restoration::DroppedInMerge,
            ScopedPatchComparison::Different,
        )
    }

    #[test]
    fn a_direct_edit_that_undoes_a_restored_file_blocks_proof() -> FixtureResult {
        check_restoration(
            Restoration::UndoneDirectly,
            ScopedPatchComparison::Different,
        )
    }

    #[test]
    fn a_branch_that_undoes_a_restored_file_blocks_proof() -> FixtureResult {
        check_restoration(
            Restoration::UndoneByBranch,
            ScopedPatchComparison::Different,
        )
    }

    #[test]
    fn repeating_only_the_net_edit_after_a_revert_cannot_prove_a_restoration() -> FixtureResult {
        check_restoration(
            Restoration::LostAfterRevert,
            ScopedPatchComparison::Different,
        )
    }

    #[test]
    fn a_direct_edit_after_a_phase_merge_preserves_the_proof() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let work = fixture.first_phase_edit()?;
        let protected_tip = fixture.finish_phase_outside_reservation()?;
        let merged = fixture.merge_after_main_edit(&work)?;
        let direct = fixture.direct_edit()?;
        for commit in [merged, direct] {
            assert_eq!(
                fixture.compare_primary(&protected_tip, &commit)?,
                ScopedPatchComparison::Equivalent
            );
        }
        Ok(())
    }

    #[test]
    fn an_unrelated_merge_preserves_proof_by_fast_forward_before_a_phase_merge() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let (first, second) = fixture.two_phase_edits()?;
        let protected_tip = fixture.finish_phase_outside_reservation()?;
        fixture.git(&["switch", "main"])?;
        fixture.git(&["merge", "--ff-only", &first.to_string()])?;
        fixture.direct_edit()?;
        fixture.git(&["merge", "--no-ff", "-m", "K", &second.to_string()])?;
        let merged = refs::head_object_id(fixture.root())?;
        let target = merge_second_change(&fixture, SecondChange::Line(40))?;
        for commit in [merged, target] {
            assert_eq!(
                fixture.compare_primary(&protected_tip, &commit)?,
                ScopedPatchComparison::Equivalent
            );
        }
        Ok(())
    }

    #[test]
    fn separate_files_prove_the_change_between_two_phase_merges() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.write(SCRIPT_PATH, "#!/bin/sh\necho phase\nexit 0\n")?;
        let first = fixture.commit("h1")?;
        fixture.write(PRIMARY_BACKUP_PATH, "phase backup\n")?;
        fixture.edit_primary_line(10, "shared edit")?;
        let second = fixture.commit("h2")?;
        let protected_tip = fixture.finish_phase_outside_reservation()?;

        fixture.git(&["switch", "main"])?;
        fixture.git(&["merge", "--no-ff", "--no-commit", &first.to_string()])?;
        fixture.write(SCRIPT_PATH, "#!/bin/sh\necho phase\nexit 0\n# main\n")?;
        fixture.commit("K1")?;
        fixture.edit_primary_line(10, "shared edit")?;
        fixture.edit_primary_line(50, "main only")?;
        fixture.commit("X")?;
        fixture.git(&["merge", "--no-ff", "-m", "K2", &second.to_string()])?;

        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[SCRIPT_PATH, PRIMARY_BACKUP_PATH, PRIMARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn limit_a_direct_edit_separates_two_unmatched_phase_merges() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let (first, second) = fixture.two_phase_edits()?;
        let protected_tip = fixture.finish_phase_outside_reservation()?;
        fixture.merge_after_main_edit(&first)?;
        fixture.direct_edit()?;
        fixture.git(&["merge", "--no-ff", "-m", "K2", &second.to_string()])?;
        let target = refs::head_object_id(fixture.root())?;
        assert_eq!(
            fixture.compare_primary(&protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn a_phase_merge_cannot_turn_an_unmatched_main_edit_into_a_copy() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let (first, protected_tip) = fixture.two_phase_edits()?;
        // The extra parent keeps K outside shared history. D0 has the text but a different patch.
        fixture.git(&["switch", "-c", "other", "main"])?;
        fixture.write(SECONDARY_PATH, "other work\n")?;
        fixture.commit("other")?;
        fixture.git(&["switch", "main"])?;
        fixture.edit_primary_line(10, "second edit")?;
        fixture.edit_primary_line(30, "main only")?;
        fixture.commit("D0")?;
        fixture.git(&["merge", "--no-ff", "-m", "K", &first.to_string(), "other"])?;
        let target = refs::head_object_id(fixture.root())?;
        assert_eq!(
            fixture.compare_primary(&protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[derive(Clone, Copy)]
    enum LostLine {
        NewText,
        RestoredInCleanMerge,
        RestoredInManualMerge,
    }

    fn check_lost_line(case: LostLine, expected: ScopedPatchComparison) -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        if !matches!(case, LostLine::RestoredInCleanMerge) {
            fixture.git(&["switch", "main"])?;
        }
        fixture.edit_primary_line(10, "bad")?;
        let earlier = fixture.commit("earlier edit")?;
        if !matches!(case, LostLine::RestoredInCleanMerge) {
            fixture.git(&["switch", "phase"])?;
            fixture.git(&["merge", "--ff-only", "main"])?;
        }
        let text = match case {
            LostLine::NewText => "new holder text",
            _ => "line 10",
        };
        fixture.edit_primary_line(10, text)?;
        fixture.edit_primary_line(20, "kept")?;
        let work = fixture.commit("holder edit")?;
        let protected_tip = fixture.finish_phase_outside_reservation()?;
        fixture.git(&["switch", "main"])?;
        match case {
            LostLine::RestoredInCleanMerge => {
                fixture.git(&["merge", "--ff-only", &earlier.to_string()])?;
                fixture.merge_phase_work(&work)?;
                fixture.edit_primary_line(10, "bad")?;
            },
            LostLine::NewText | LostLine::RestoredInManualMerge => {
                fixture.git(&["merge", "--no-ff", "--no-commit", &work.to_string()])?;
                fixture.edit_primary_line(10, "bad")?;
                fixture.commit("K")?;
                fixture.edit_primary_line(30, "direct change")?;
            },
        }
        let direct = fixture.commit("D")?;
        assert_eq!(fixture.compare_primary(&protected_tip, &direct)?, expected);
        let target = merge_second_change(&fixture, SecondChange::Line(40))?;
        assert_eq!(fixture.compare_primary(&protected_tip, &target)?, expected);
        Ok(())
    }

    #[test]
    fn a_manual_merge_after_a_main_edit_cannot_drop_new_holder_text() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.edit_primary_line(10, "new holder text")?;
        let work = fixture.first_phase_edit()?;
        let protected_tip = fixture.finish_phase_outside_reservation()?;
        fixture.earlier_main_edit()?;
        fixture.git(&["merge", "--no-ff", "--no-commit", &work.to_string()])?;
        fixture.edit_primary_line(10, "line 10")?;
        let target = fixture.commit("K")?;
        assert_eq!(
            fixture.compare_primary(&protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn a_manual_merge_cannot_drop_new_holder_text() -> FixtureResult {
        check_lost_line(LostLine::NewText, ScopedPatchComparison::Different)
    }

    #[test]
    fn limit_main_can_undo_a_restoration_after_a_clean_merge() -> FixtureResult {
        check_lost_line(
            LostLine::RestoredInCleanMerge,
            ScopedPatchComparison::Equivalent,
        )
    }

    #[test]
    fn limit_main_can_discard_a_restoration_in_a_manual_merge() -> FixtureResult {
        check_lost_line(
            LostLine::RestoredInManualMerge,
            ScopedPatchComparison::Equivalent,
        )
    }

    #[test]
    fn a_phase_merge_cannot_prove_a_missing_later_commit() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        let work = fixture.first_phase_edit()?;
        check_missing_work(&fixture, &work)
    }

    #[test]
    fn merging_another_units_commit_cannot_prove_missing_holder_work() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.git(&["switch", "-c", "other"])?;
        fixture.edit_primary_line(20, "other unit")?;
        let other = fixture.commit("X")?;
        fixture.git(&["switch", "phase"])?;
        fixture.git(&["merge", "--ff-only", "other"])?;
        check_missing_work(&fixture, &other)
    }

    #[test]
    fn a_later_merge_can_restore_reverted_work_that_main_reaches() -> FixtureResult {
        check_phase_around_later_merge(MergedPhase::Restored)
    }

    #[test]
    fn limit_an_unrelated_merge_can_block_proof_after_a_fast_forward() -> FixtureResult {
        check_phase_around_later_merge(MergedPhase::FastForward)
    }

    #[test]
    fn an_unrelated_merge_preserves_proof_by_ancestry() -> FixtureResult {
        check_phase_around_later_merge(MergedPhase::Kept)
    }

    #[test]
    fn a_revert_blocks_proof_by_ancestry_with_or_without_an_unrelated_merge() -> FixtureResult {
        check_phase_around_later_merge(MergedPhase::Reverted)
    }

    #[test]
    fn a_merge_of_an_earlier_commit_cannot_prove_reverted_and_missing_work() -> FixtureResult {
        check_phase_around_later_merge(MergedPhase::RevertedWithMissingWork)
    }

    #[test]
    fn an_octopus_merge_of_phase_work_does_not_separate_a_later_patch_copy() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.edit_primary_line(10, "first change")?;
        let work = fixture.commit("w")?;
        fixture.edit_primary_line(20, "second change")?;
        let later = fixture.commit("v")?;
        let protected_tip = fixture.finish_phase_outside_reservation()?;

        fixture.git(&["switch", "-c", "side", "main"])?;
        fixture.write(SCRIPT_PATH, "#!/bin/sh\necho side\n")?;
        fixture.commit("side work")?;
        fixture.git(&["switch", "main"])?;
        fixture.git(&["merge", "--no-ff", "-m", "O", &work.to_string(), "side"])?;
        fixture.edit_primary_line(30, "direct change")?;
        fixture.commit("D")?;
        fixture.git(&["cherry-pick", "-x", &later.to_string()])?;
        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn an_omitted_merge_without_a_copy_does_not_separate_two_direct_copies() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.edit_primary_line(10, "first change")?;
        let earlier = fixture.commit("A")?;
        fixture.edit_primary_line(20, "later change")?;
        let protected_tip = fixture.commit("B")?;

        fixture.git(&["switch", "main"])?;
        fixture.git(&["cherry-pick", "-x", &earlier.to_string()])?;
        merge_second_change(&fixture, SecondChange::Line(40))?;
        fixture.git(&["cherry-pick", "-x", "phase"])?;
        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn a_three_parent_merge_gives_no_notice_of_a_manual_edit() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.git(&["switch", "-c", "side"])?;
        fixture.write(SCRIPT_PATH, "#!/bin/sh\necho side\n")?;
        fixture.commit("side work")?;
        fixture.git(&["switch", "main"])?;
        fixture.write(SECONDARY_PATH, "main work\n")?;
        fixture.commit("main work")?;
        fixture.git(&["switch", "phase"])?;
        fixture.edit_primary_line(10, "phase work")?;
        fixture.commit("A")?;
        fixture.git(&[
            "merge",
            "--no-ff",
            "-m",
            "take both branches",
            "main",
            "side",
        ])?;
        let protected_tip = refs::head_object_id(fixture.root())?;
        fixture.git(&["switch", "main"])?;
        fixture.git(&["merge", "--no-ff", "-m", "take side", "side"])?;
        let target = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        let part = first_unproven_part(
            fixture.root(),
            &fixture.phase_start_head,
            &scopes,
            &protected_tip,
            &target,
        );
        assert!(part.is_none());
        Ok(())
    }

    #[test]
    fn a_rename_from_main_does_not_prove_the_edit_before_the_merge() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::numbered_phase()?;
        fixture.edit_primary_line(10, "phase work")?;
        let earlier = fixture.commit("A")?;
        fixture.git(&["switch", "main"])?;
        fixture.git(&["mv", PRIMARY_PATH, "src/renamed.rs"])?;
        let target = fixture.commit("rename on main")?;
        fixture.git(&["switch", "phase"])?;
        fixture.git(&["merge", "--no-ff", "-m", "take the rename", "main"])?;
        let protected_tip = refs::head_object_id(fixture.root())?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH, "src/renamed.rs"])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        let part = first_unproven_part(
            fixture.root(),
            &fixture.phase_start_head,
            &scopes,
            &protected_tip,
            &target,
        );
        assert!(matches!(
            part,
            Some(UnprovenPhasePart::Commits { start, last })
                if start == fixture.phase_start_head && last == earlier
        ));
        Ok(())
    }

    macro_rules! phase_histories {
        ($($test:ident: $case:ident => $expected:ident),+ $(,)?) => {
            $(
                #[test]
                fn $test() -> FixtureResult {
                    assert_eq!(
                        PatchEquivalenceFixture::compare_phase_with_two_main_merges(PhaseHistory::$case)?,
                        ScopedPatchComparison::$expected,
                        stringify!($case),
                    );
                    Ok(())
                }
            )+
        };
    }

    phase_histories! {
        a_target_that_edits_a_line_the_phase_took_from_main_keeps_the_phase: Complete => Equivalent,
        unchanged_main_lines_keep_the_phase: WithoutM3 => Equivalent,
        the_parent_of_the_copied_tip_starts_the_phase: TipOnly => Equivalent,
        the_target_lacks_the_tip: WithoutTip => Different,
        the_target_lacks_the_earlier_part: WithoutEarlierPart => Different,
        ancestry_proves_the_merged_part_after_main_restores_line_10: RestoredLine10 => Equivalent,
        restoring_line_20_removes_the_tip_change: RestoredLine20 => Different,
        a_manual_merge_edit_needs_proof: ManualMergeEdit => Different,
        main_copies_the_earlier_part_before_m3: CopiedEarlierPart => Equivalent,
        restoring_the_copied_earlier_part_fails_replay: RestoredCopy => Different,
        ancestry_proves_the_merged_part_after_main_changes_line_10: ChangedEarlierPart => Equivalent,
        without_a_cut_the_whole_phase_needs_proof: NoCut => Different,
        the_second_parent_can_end_the_earlier_part: MainFirst => Equivalent,
        the_second_parent_still_needs_proof: MainFirstWithoutEarlierPart => Different,
        an_unreserved_part_needs_no_proof: UnreservedPart => Equivalent,
        an_unreserved_merge_edit_needs_no_proof: UnreservedMergeEdit => Equivalent,
    }

    #[test]
    fn amended_same_file_addition_preserves_scoped_change() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "reservation\nsecond\nthird\n")?;
        let protected_tip = fixture.commit("protected edit")?;
        fixture.write(
            PRIMARY_PATH,
            "reservation\nsecond\nthird\nunrelated addition\n",
        )?;
        fixture.git(&["add", "--all"])?;
        let target = fixture.amend("amended edit with unrelated addition")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn insertion_above_protected_hunk_preserves_scoped_change() -> FixtureResult {
        let mut fixture = PatchEquivalenceFixture::new()?;
        fixture.write(
            PRIMARY_PATH,
            "top one\ntop two\ntop three\nfirst\nsecond\nthird\nbottom\n",
        )?;
        fixture.phase_start_head = fixture.commit("interior hunk baseline")?;
        fixture.write(
            PRIMARY_PATH,
            "top one\ntop two\ntop three\nfirst\nprotected\nthird\nbottom\n",
        )?;
        let protected_tip = fixture.commit("protected edit")?;
        fixture.write(
            PRIMARY_PATH,
            "top one\ntop two\ntop three\nabove one\nabove two\nabove three\nabove four\nabove five\nfirst\nprotected\nthird\nbottom\n",
        )?;
        fixture.git(&["add", "--all"])?;
        let target = fixture.amend("protected edit shifted by insertion")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn amended_same_file_replacement_does_not_preserve_scoped_change() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "reservation\nsecond\nthird\n")?;
        let protected_tip = fixture.commit("protected edit")?;
        fixture.write(
            PRIMARY_PATH,
            "replacement\nsecond\nthird\nunrelated addition\n",
        )?;
        fixture.git(&["add", "--all"])?;
        let target = fixture.amend("replaced edit with unrelated addition")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn renamed_path_is_compared_as_deletion_and_addition() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["mv", PRIMARY_PATH, "src/renamed.rs"])?;
        let protected_tip = fixture.commit("protected rename")?;
        let target = fixture.amend("amended rename")?;

        assert_eq!(
            fixture.equivalence(&fixture::tree_scopes(&["src"])?, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn integrated_rename_with_later_target_edit_preserves_proof() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["mv", PRIMARY_PATH, "src/renamed.rs"])?;
        let protected_tip = fixture.commit("protected rename")?;
        fixture.amend("amended rename")?;
        fixture.write(
            "src/renamed.rs",
            "first\nsecond\nthird\nlater target edit\n",
        )?;
        let target = fixture.commit("later edit after integrated rename")?;

        assert_eq!(
            fixture.equivalence(&fixture::tree_scopes(&["src"])?, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn target_side_rename_does_not_hide_missing_protected_modification() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "protected content\n")?;
        let protected_tip = fixture.commit("protected modification")?;
        fixture.reset_to_phase_start()?;
        fixture.git(&["mv", PRIMARY_PATH, "src/renamed.rs"])?;
        let target = fixture.commit("target rename")?;

        assert_eq!(
            fixture.equivalence(&fixture::tree_scopes(&["src"])?, &protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn target_side_rename_outside_scope_does_not_hide_missing_modification() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "protected content\n")?;
        let protected_tip = fixture.commit("protected modification")?;
        fixture.reset_to_phase_start()?;
        fs::create_dir_all(fixture.root().join("other"))?;
        fixture.git(&["mv", PRIMARY_PATH, "other/b.rs"])?;
        let target = fixture.commit("target rename outside scope")?;

        assert_eq!(
            fixture.equivalence(&fixture::tree_scopes(&["src"])?, &protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn reservation_authored_deletion_is_patch_equivalent() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.remove(PRIMARY_PATH)?;
        let protected_tip = fixture.commit("protected deletion")?;
        let target = fixture.amend("amended deletion")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn target_modification_does_not_certify_protected_deletion() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.remove(PRIMARY_PATH)?;
        let protected_tip = fixture.commit("protected deletion")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "target modification\n")?;
        let target = fixture.commit("target modification")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn conflict_outside_scopes_does_not_reject_integrated_scoped_content() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "integrated protected content\n")?;
        fixture.write(SECONDARY_PATH, "protected conflicting content\n")?;
        let protected_tip = fixture.commit("protected scoped and unscoped modifications")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "integrated protected content\n")?;
        fixture.write(SECONDARY_PATH, "target conflicting content\n")?;
        let target = fixture.commit("target scoped and unscoped modifications")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn file_scope_ignores_conflict_at_tracked_tilde_sibling() -> FixtureResult {
        let mut fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_BACKUP_PATH, "tracked sibling baseline\n")?;
        fixture.phase_start_head = fixture.commit("track tilde sibling")?;
        fixture.write(PRIMARY_PATH, "integrated protected content\n")?;
        fixture.write(PRIMARY_BACKUP_PATH, "protected sibling content\n")?;
        let protected_tip = fixture.commit("protected scoped and sibling modifications")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "integrated protected content\n")?;
        fixture.write(PRIMARY_BACKUP_PATH, "target sibling content\n")?;
        let target = fixture.commit("target scoped and sibling modifications")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn tree_scope_ignores_later_unrelated_descendant_commit() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "tree reservation\n")?;
        let protected_tip = fixture.commit("protected tree change")?;
        fixture.write("src/later.rs", "later descendant\n")?;
        fixture.git(&["add", "--all"])?;
        let target = fixture.amend("amended tree change with later descendant")?;

        assert_eq!(
            fixture.equivalence(&fixture::tree_scopes(&["src"])?, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn target_edits_inside_and_outside_tree_scope_preserve_protected_change() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "tree reservation\n")?;
        let protected_tip = fixture.commit("protected tree change")?;
        fixture.write("src/later.rs", "later descendant\n")?;
        fixture.write("docs/later.md", "later outside scope\n")?;
        fixture.git(&["add", "--all"])?;
        let target = fixture.amend("amended tree change with unrelated edits")?;

        assert_eq!(
            fixture.equivalence(&fixture::tree_scopes(&["src"])?, &protected_tip, &target)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn later_unrelated_edit_to_same_file_preserves_proof() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "reservation\nsecond\nthird\n")?;
        let protected_tip = fixture.commit("protected edit")?;
        fixture.amend("amended edit")?;
        fixture.write(PRIMARY_PATH, "reservation\nsecond\nlater edit\n")?;
        let target = fixture.commit("later same-file edit")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn intervening_unrelated_commit_does_not_separate_the_phase_integration() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "reservation\nsecond\nthird\n")?;
        let protected_tip = fixture.commit("protected edit")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "reservation\nsecond\nthird\n")?;
        fixture.commit("rewritten protected edit")?;
        fixture.write("docs/intervening.md", "intervening\n")?;
        fixture.commit("intervening unrelated edit")?;
        fixture.write(PRIMARY_PATH, "reservation\nsecond\nlater edit\n")?;
        let target = fixture.commit("later same-file edit")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn duplicate_context_does_not_relocate_the_protected_change() -> FixtureResult {
        let mut fixture = PatchEquivalenceFixture::new()?;
        fixture.write(
            PRIMARY_PATH,
            "prefix\nalpha one\nalpha two\nalpha three\ntarget\nomega one\nomega two\nomega three\nseparator\nalpha one\nalpha two\nalpha three\ntarget\nomega one\nomega two\nomega three\n",
        )?;
        fixture.phase_start_head = fixture.commit("duplicate blocks baseline")?;
        fixture.write(
            PRIMARY_PATH,
            "prefix\nalpha one\nalpha two\nalpha three\nchanged\nomega one\nomega two\nomega three\nseparator\nalpha one\nalpha two\nalpha three\ntarget\nomega one\nomega two\nomega three\n",
        )?;
        let protected_tip = fixture.commit("protected first block")?;
        fixture.reset_to_phase_start()?;
        fixture.write(
            PRIMARY_PATH,
            "prefix\nalpha one\nalpha two\nalpha three\ntarget\nomega one\nomega two\nomega three\nseparator\nalpha one\nalpha two\nalpha three\nchanged\nomega one\nomega two\nomega three\n",
        )?;
        let target = fixture.commit("changed second block")?;

        assert_eq!(
            historical_candidate(
                &fixture,
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            HistoricalIntegrationCandidateDiscovery::Nominated(target.clone()),
        );
        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn protected_postimage_elsewhere_does_not_certify_an_overwritten_site() -> FixtureResult {
        let mut fixture = PatchEquivalenceFixture::new()?;
        fixture.write(
            PRIMARY_PATH,
            "prefix\nalpha\ntarget\nomega\nseparator\nalpha\ntarget\nomega\n",
        )?;
        fixture.phase_start_head = fixture.commit("duplicate blocks baseline")?;
        fixture.write(
            PRIMARY_PATH,
            "prefix\nalpha\nprotected\nomega\nseparator\nalpha\ntarget\nomega\n",
        )?;
        let protected_tip = fixture.commit("protected first block")?;
        fixture.reset_to_phase_start()?;
        fixture.write(
            PRIMARY_PATH,
            "prefix\nalpha\noverwritten\nomega\nseparator\nalpha\nprotected\nomega\n",
        )?;
        let target = fixture.commit("overwrote first block and changed second block")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn unrelated_root_with_protected_content_is_not_equivalent() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "protected content\n")?;
        let protected_tip = fixture.commit("protected content")?;
        fixture.git(&["checkout", "--quiet", "--orphan", "unrelated-target"])?;
        let target = fixture.commit("unrelated root with protected content")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn mode_change_is_patch_equivalent() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.set_executable(SCRIPT_PATH)?;
        let protected_tip = fixture.commit("protected mode")?;
        let target = fixture.amend("amended mode")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[SCRIPT_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn same_path_with_different_content_is_not_equivalent() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "protected content\n")?;
        let protected_tip = fixture.commit("protected content")?;
        fixture.write(PRIMARY_PATH, "different content\n")?;
        fixture.git(&["add", "--all"])?;
        let target = fixture.amend("different target content")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn existing_path_without_protected_edit_is_not_equivalent() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "protected content\n")?;
        let protected_tip = fixture.commit("protected content")?;
        fixture.reset_to_phase_start()?;
        let target = refs::head_object_id(fixture.root())?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    /// The Git configuration hides the submodule change, and the target does not have it.
    #[test]
    fn a_hidden_submodule_change_is_not_equivalent() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let submodule = format!("160000,{},module", fixture.phase_start_head);
        fixture.git(&["update-index", "--add", "--cacheinfo", &submodule])?;
        fixture.git(&["commit", "--quiet", "-m", "submodule"])?;
        fixture.git(&["config", "diff.ignoreSubmodules", "all"])?;
        let protected_tip = refs::head_object_id(fixture.root())?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&["module"])?,
                &protected_tip,
                &fixture.phase_start_head
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn a_cut_detects_a_displaced_reserved_file_in_either_parent() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["switch", "-c", "phase"])?;
        fixture.write(PRIMARY_PATH, "phase edit\n")?;
        let phase = fixture.commit("edit the reserved file")?;
        fixture.git(&["switch", "main"])?;
        fixture.remove(PRIMARY_PATH)?;
        fixture.write(&format!("{PRIMARY_PATH}/child.rs"), "child\n")?;
        let main = fixture.commit("replace the file with a directory")?;

        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        for (first, second) in [(&phase, &main), (&main, &phase)] {
            // A holder that keeps only the directory gives the merge the tree of main.
            let replay = compare_merged_tree(
                fixture.root(),
                ScopedReplayBase::RealMergeBase,
                (first, second),
                &main,
                &scopes,
                ScopedReplayRenameDetection::RequiredForProtectedRename,
                ScopedReplayConflicts::Reported,
            );
            assert!(
                matches!(replay, Ok(ProtectedChangeReplay::Conflict)),
                "parents {first} and {second}"
            );
        }
        Ok(())
    }

    #[test]
    fn file_scope_does_not_cover_directory_replacing_the_file() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "protected content\n")?;
        let protected_tip = fixture.commit("protected file modification")?;
        fixture.reset_to_phase_start()?;
        fixture.remove(PRIMARY_PATH)?;
        fixture.write(
            &format!("{PRIMARY_PATH}/child.rs"),
            "target directory child\n",
        )?;
        let target = fixture.commit("target replaces file with directory")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn one_equivalent_commit_does_not_certify_partial_integration() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "integrated part\n")?;
        fixture.commit("first protected patch")?;
        fixture.write(SECONDARY_PATH, "missing part\n")?;
        let protected_tip = fixture.commit("second protected patch")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "integrated part\n")?;
        let target = fixture.commit("rewritten first patch only")?;

        assert_eq!(
            historical_candidate(
                &fixture,
                &fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?,
                &protected_tip,
                &target
            )?,
            HistoricalIntegrationCandidateDiscovery::Nominated(target.clone()),
        );
        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?,
                &protected_tip,
                &target,
            )?,
            ScopedPatchComparison::Different
        );
        fixture.reset_to_phase_start()?;
        fixture.write(SECONDARY_PATH, "missing part\n")?;
        let final_only = fixture.commit("rewritten final patch only")?;
        assert_eq!(
            historical_candidate(
                &fixture,
                &fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?,
                &protected_tip,
                &final_only
            )?,
            HistoricalIntegrationCandidateDiscovery::Nominated(final_only.clone()),
        );
        let scopes = fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?;
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &final_only)?,
            ScopedPatchComparison::Different
        );
        fixture.write(PRIMARY_PATH, "integrated part\n")?;
        let reordered = fixture.commit("replay first patch after final patch")?;
        assert_eq!(
            historical_candidate(&fixture, &scopes, &protected_tip, &reordered)?,
            HistoricalIntegrationCandidateDiscovery::Nominated(reordered.clone()),
        );
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &reordered)?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn historical_candidate_pins_complete_integration_before_later_hunk_rewrite() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "phase first patch\n")?;
        fixture.commit("phase prefix")?;
        fixture.write(SECONDARY_PATH, "phase second patch\n")?;
        let protected_tip = fixture.commit("phase complete")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "phase first patch\n")?;
        let sibling_prefix = fixture.commit("sibling carries only phase prefix")?;
        fixture.git(&["branch", "prefix-sibling"])?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?;
        assert_eq!(
            historical_candidate(&fixture, &scopes, &protected_tip, &sibling_prefix)?,
            HistoricalIntegrationCandidateDiscovery::Nominated(sibling_prefix.clone())
        );
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &sibling_prefix)?,
            ScopedPatchComparison::Different
        );
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "phase first patch\n")?;
        fixture.commit("trunk replays phase prefix")?;
        fixture.write(SECONDARY_PATH, "phase second patch\n")?;
        let candidate = fixture.commit("trunk completes phase")?;
        fixture.write(PRIMARY_PATH, "later trunk replacement\n")?;
        let target = fixture.commit("rewrite integrated hunk")?;
        assert_eq!(
            historical_candidate(&fixture, &scopes, &protected_tip, &target)?,
            HistoricalIntegrationCandidateDiscovery::Nominated(candidate.clone())
        );
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &candidate)?,
            ScopedPatchComparison::Equivalent
        );
        assert_eq!(
            fixture.equivalence(&scopes, &protected_tip, &target)?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    #[test]
    fn historical_candidate_distinguishes_no_match_from_unavailable_history() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "protected change\n")?;
        let protected_tip = fixture.commit("protected change")?;
        fixture.reset_to_phase_start()?;
        fixture.write(SECONDARY_PATH, "unrelated target change\n")?;
        let target = fixture.commit("unrelated target change")?;
        assert_eq!(
            historical_candidate(
                &fixture,
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &target
            )?,
            HistoricalIntegrationCandidateDiscovery::NoMatch
        );
        assert_eq!(
            discover_historical_integration_candidate(
                fixture.root(),
                &fixture.phase_start_head,
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &UNAVAILABLE_OBJECT_ID.parse()?,
                &crate::git::PhaseStartTargetFirstParentHistories::default(),
            ),
            HistoricalIntegrationCandidateDiscovery::Unavailable
        );
        Ok(())
    }

    #[test]
    fn separated_target_equivalents_do_not_prove_one_replayed_phase() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "first protected patch\n")?;
        fixture.commit("first protected patch")?;
        fixture.write(SECONDARY_PATH, "second protected patch\n")?;
        let protected_tip = fixture.commit("second protected patch")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "first protected patch\n")?;
        fixture.commit("rewritten first protected patch")?;
        fixture.write("docs/intervening.md", "intervening\n")?;
        fixture.commit("intervening target patch")?;
        fixture.write(SECONDARY_PATH, "second protected patch\n")?;
        let target = fixture.commit("rewritten second protected patch")?;

        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?,
                &protected_tip,
                &target,
            )?,
            ScopedPatchComparison::Equivalent
        );
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "first protected patch\n")?;
        fixture.commit("rewritten first patch with protected gap")?;
        fixture.write(
            PRIMARY_PATH,
            "first protected patch\nintervening scoped edit\n",
        )?;
        fixture.commit("intervening protected-path edit")?;
        fixture.write(SECONDARY_PATH, "second protected patch\n")?;
        let separated = fixture.commit("rewritten second patch after protected gap")?;
        assert_eq!(
            historical_candidate(
                &fixture,
                &fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?,
                &protected_tip,
                &separated
            )?,
            HistoricalIntegrationCandidateDiscovery::Nominated(separated.clone()),
        );
        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?,
                &protected_tip,
                &separated,
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }

    /// One protected commit changes two files. The target proves it only when it has the complete
    /// change of each file. An edit of a protected file between the two landings also stops the
    /// proof.
    #[test]
    fn each_file_of_one_commit_can_land_in_its_own_target_commit() -> FixtureResult {
        let primary_change = (PRIMARY_PATH, "protected\nsecond\nthird\n");
        let secondary_change = (SECONDARY_PATH, "protected secondary\n");
        let fixture = PatchEquivalenceFixture::new()?;
        for (path, contents) in [primary_change, secondary_change] {
            fixture.write(path, contents)?;
        }
        let protected_tip = fixture.commit("protected change of two files")?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?;
        for (landings, expected) in [
            (
                &[primary_change, secondary_change][..],
                ScopedPatchComparison::Equivalent,
            ),
            (&[primary_change], ScopedPatchComparison::Different),
            (
                &[primary_change, (SECONDARY_PATH, "a part of the change\n")],
                ScopedPatchComparison::Different,
            ),
            (
                &[
                    primary_change,
                    (PRIMARY_PATH, "protected\nsecond\nlater edit\n"),
                    secondary_change,
                ],
                ScopedPatchComparison::Different,
            ),
        ] {
            fixture.reset_to_phase_start()?;
            for (path, contents) in landings {
                fixture.write(path, contents)?;
                fixture.commit("target change of one file")?;
            }
            let target = refs::head_object_id(fixture.root())?;
            assert_eq!(
                fixture.equivalence(&scopes, &protected_tip, &target)?,
                expected,
                "{landings:?}"
            );
        }
        Ok(())
    }

    /// Several target commits change the primary file. Only the commit that brought the complete
    /// protected change of the file counts.
    #[test]
    fn a_file_with_several_target_commits_is_matched_by_its_change() -> FixtureResult {
        let fixture = mapped_fixture()?;
        let landed = MAPPED_BASE.replace("two\n", "two phase\nmore phase\n");
        let part = MAPPED_BASE.replace("two\n", "two phase\n");
        let edited = landed.replace("eleven\n", "eleven later\n");
        let secondary_change = (SECONDARY_PATH, "protected secondary\n");
        let primary_change = (PRIMARY_PATH, landed.as_str());
        let later_edit = (PRIMARY_PATH, edited.as_str());
        for (path, contents) in [primary_change, secondary_change] {
            fixture.write(path, contents)?;
        }
        let protected_tip = fixture.commit("protected change of two files")?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?;
        for (landings, expected) in [
            (
                [primary_change, secondary_change, later_edit],
                ScopedPatchComparison::Equivalent,
            ),
            (
                [primary_change, later_edit, secondary_change],
                ScopedPatchComparison::Different,
            ),
            (
                [
                    (PRIMARY_PATH, part.as_str()),
                    primary_change,
                    secondary_change,
                ],
                ScopedPatchComparison::Different,
            ),
        ] {
            fixture.reset_to_phase_start()?;
            for (path, contents) in landings {
                fixture.write(path, contents)?;
                fixture.commit("target change of one file")?;
            }
            let target = refs::head_object_id(fixture.root())?;
            assert_eq!(
                fixture.equivalence(&scopes, &protected_tip, &target)?,
                expected,
                "{landings:?}"
            );
        }
        Ok(())
    }

    /// The merge brought the protected change of the primary file, and a later commit edits it.
    #[test]
    fn a_file_that_a_merge_brought_is_matched_by_its_merged_commit() -> FixtureResult {
        let fixture = mapped_fixture()?;
        let landed = MAPPED_BASE.replace("two\n", "two phase\n");
        fixture.write(PRIMARY_PATH, &landed)?;
        fixture.write(SECONDARY_PATH, "protected secondary\n")?;
        let protected_tip = fixture.commit("protected change of two files")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, &landed)?;
        fixture.commit("landing of the primary file")?;
        fixture.git(&["branch", "primary-landing"])?;
        fixture.reset_to_phase_start()?;
        fixture.git(&[
            "merge",
            "--quiet",
            "--no-ff",
            "primary-landing",
            "-m",
            "merge the primary file",
        ])?;
        fixture.write(SECONDARY_PATH, "protected secondary\n")?;
        fixture.commit("landing of the secondary file")?;
        fixture.write(PRIMARY_PATH, &landed.replace("eleven\n", "eleven later\n"))?;
        let target = fixture.commit("later edit of the primary file")?;
        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?,
                &protected_tip,
                &target,
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    /// A trunk that holds the phase only through a merge's second parent.
    struct SecondParentIntegration {
        fixture:       PatchEquivalenceFixture,
        protected_tip: GitObjectId,
        merge:         GitObjectId,
        target:        GitObjectId,
    }

    /// The phase line, and the line a side branch edits before merging it.
    fn merged_source() -> String {
        MAPPED_BASE
            .replace("two\n", "two phase\n")
            .replace("ten\n", "ten side\n")
    }

    /// The phase reaches `main` amended with an edit outside the reservation. A branch forked at
    /// the phase start edits the reserved file, merges that `main`, commits `after_merge` and one
    /// more reserved edit, and becomes `main`, as a fast-forward onto a branch that merged trunk
    /// leaves it.
    fn second_parent_integration(after_merge: &str) -> FixtureResult<SecondParentIntegration> {
        let fixture = mapped_fixture()?;
        fixture.write(PRIMARY_PATH, &MAPPED_BASE.replace("two\n", "two phase\n"))?;
        let protected_tip = fixture.commit("protected phase")?;
        fixture.write("docs/amended.md", "outside the reservation\n")?;
        fixture.git(&["add", "--all"])?;
        fixture.amend("protected phase, amended outside its scope")?;
        fixture.git(&["branch", "amended-trunk"])?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, &MAPPED_BASE.replace("ten\n", "ten side\n"))?;
        fixture.commit("side edit before the merge")?;
        fixture.git(&[
            "merge",
            "--quiet",
            "--no-ff",
            "amended-trunk",
            "-m",
            "merge amended trunk",
        ])?;
        let merge = refs::head_object_id(fixture.root())?;
        fixture.write(PRIMARY_PATH, after_merge)?;
        fixture.commit("side edit after the merge")?;
        fixture.write(
            PRIMARY_PATH,
            &after_merge.replace("twelve\n", "twelve later\n"),
        )?;
        let target = fixture.commit("second side edit after the merge")?;
        Ok(SecondParentIntegration {
            fixture,
            protected_tip,
            merge,
            target,
        })
    }

    #[test]
    fn a_merge_carrying_the_phase_integrates_it_despite_later_scoped_edits() -> FixtureResult {
        let integration =
            second_parent_integration(&merged_source().replace("eleven\n", "eleven later\n"))?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        assert_eq!(
            integration.fixture.equivalence(
                &scopes,
                &integration.protected_tip,
                &integration.target
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn historical_candidate_matches_a_phase_amended_outside_its_scopes() -> FixtureResult {
        let integration =
            second_parent_integration(&merged_source().replace("two phase\n", "two bumped\n"))?;
        let scopes = fixture::file_scopes(&[PRIMARY_PATH])?;
        assert_eq!(
            historical_candidate(
                &integration.fixture,
                &scopes,
                &integration.protected_tip,
                &integration.target
            )?,
            HistoricalIntegrationCandidateDiscovery::Nominated(integration.merge.clone())
        );
        assert_eq!(
            integration.fixture.equivalence(
                &scopes,
                &integration.protected_tip,
                &integration.merge
            )?,
            ScopedPatchComparison::Equivalent
        );
        assert_eq!(
            integration.fixture.equivalence(
                &scopes,
                &integration.protected_tip,
                &integration.target
            )?,
            ScopedPatchComparison::Different
        );
        Ok(())
    }
}
