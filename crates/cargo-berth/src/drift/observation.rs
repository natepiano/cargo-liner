//! The git comparison that produces one working-tree observation.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::thread::ScopedJoinHandle;

use super::execution::BashReservations;
use super::fingerprint;
use super::fingerprint::StoredWorkingTreeFingerprint;
use super::fingerprint::WorkingTreeFingerprint;
use super::git_output;
use super::git_output::DriftFingerprintError;
use super::git_output::FullDriftObservationActivity;
use super::git_output::IncursionAttributionAnchorState;
use super::git_output::WorkingTreeChangePartition;
use super::ordering;
use super::report::DriftComparisonMode;
use super::selection::CommittedWriteSelection;
use super::selection::DriftComparisonChoice;
use super::writes;
use super::writes::PhaseCommitOrigin;
use crate::config::BerthConfig;
use crate::edge::JudgedTargetTip;
use crate::git;
use crate::git::CheckoutStatus;
use crate::git::CommitCandidateReachability;
use crate::git::CommitTargetReachability;
use crate::git::FailedGitRead;
use crate::git::FullCheck;
use crate::git::PhaseStartTargetFirstParentHistories;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::git::TrunkMergeIndex;
use crate::hook;
use crate::hook::BashWriteComparison;
use crate::hook::PriorBaseline;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ledger::ReservationScopeSet;
use crate::reservation::RetainedReservationSet;
use crate::verb::claim::PostWriteProtection;

macro_rules! changed_path_set {
    ($name:ident) => {
        struct $name(Vec<ReservationScopePath>);

        impl $name {
            fn as_slice(&self) -> &[ReservationScopePath] { &self.0 }
        }
    };
}

changed_path_set!(CheapTrackedChanges);
changed_path_set!(CheapUntrackedChanges);
changed_path_set!(StagedWorkingTreeChanges);
changed_path_set!(UnstagedWorkingTreeChanges);
changed_path_set!(UntrackedWorkingTreeChanges);

struct CommittedPhaseChanges(Vec<ReservationScopePath>);

impl CommittedPhaseChanges {
    fn as_slice(&self) -> &[ReservationScopePath] { &self.0 }
}

/// The paths `HEAD`'s own commit introduced.
///
/// A phase range answers "what changed since a reservation started", so it carries every
/// commit any run has made in the worktree since that point. This answers the narrower
/// question "what did the commit under observation write", which is the only committed set
/// an invocation can attribute to the run acting through it rather than to whoever committed
/// earlier inside the same range.
struct HeadCommitOwnChanges(Vec<ReservationScopePath>);

impl HeadCommitOwnChanges {
    fn as_slice(&self) -> &[ReservationScopePath] { &self.0 }
}

/// Whether one full observation read what `HEAD`'s own commit wrote.
enum HeadCommitOwnAttribution {
    /// No reservation supplied a phase start, so no committed history was read at all.
    CommittedHistoryNotRead,
    /// `HEAD`'s own commit introduced exactly these paths.
    Read(HeadCommitOwnChanges),
}

impl HeadCommitOwnAttribution {
    fn as_slice(&self) -> &[ReservationScopePath] {
        match self {
            Self::CommittedHistoryNotRead => &[],
            Self::Read(changes) => changes.as_slice(),
        }
    }
}

/// Everything one committed-history read establishes for a full observation.
struct ObservedPhaseHistory {
    history:             FullPhaseHistoryObservation,
    committed_by_anchor: HashMap<GitObjectId, Vec<ReservationScopePath>>,
    head_commit:         HeadCommitOwnAttribution,
}

enum FullReservationPhaseHistory {
    Compared(CommittedPhaseChanges),
    PhaseStartObjectUnknown(GitObjectId),
}

/// The phase-history state available while classifying one reservation.
pub(super) enum ReservationPhaseHistory<'history> {
    /// Cheap comparison did not inspect committed phase history.
    NotObserved,
    /// Git compared the phase start with the observation target.
    Compared(&'history [ReservationScopePath]),
    /// Git could not read the reservation's phase-start object.
    PhaseStartObjectUnknown(&'history GitObjectId),
}

pub(super) struct CheapDeltaChanges {
    tracked:   CheapTrackedChanges,
    untracked: CheapUntrackedChanges,
    /// All paths that the first status read lists as modified.
    /// The change lists can include restored paths and Bash rewrites.
    modified:  HashSet<ReservationScopePath>,
}

impl CheapDeltaChanges {
    fn remove_known_changes(&self, paths: &mut HashSet<ReservationScopePath>) {
        if !paths.is_empty() {
            for path in self.tracked.0.iter().chain(&self.untracked.0) {
                paths.remove(path);
            }
        }
    }

    fn add_bash_rewrites(
        &mut self,
        mut rewritten: HashSet<ReservationScopePath>,
        current: &WorkingTreeFingerprint,
        cache_path: &Path,
    ) {
        self.remove_known_changes(&mut rewritten);
        if rewritten.is_empty() {
            return;
        }
        // Remove these paths so the next cheap comparison includes them if the restore fails
        // and the hook discards the Bash baseline.
        fingerprint::remove_rewrites(cache_path, &rewritten);
        for (changes, paths) in [
            (&mut self.tracked.0, &current.tracked_paths),
            (&mut self.untracked.0, &current.untracked_paths),
        ] {
            changes.extend(
                paths
                    .iter()
                    .filter(|path| rewritten.contains(*path))
                    .cloned(),
            );
            ordering::normalize_paths(changes);
        }
    }
}

pub(super) struct FullPhaseStartChanges {
    pub(super) full_check: FullCheck,
    bash_writes:           HashSet<ReservationScopePath>,
    committed:             HashMap<ReservationId, FullReservationPhaseHistory>,
    authorship:            CommittedHistoryAuthorship,
    head_commit:           HeadCommitOwnAttribution,
    history:               FullPhaseHistoryObservation,
    staged:                StagedWorkingTreeChanges,
    unstaged:              UnstagedWorkingTreeChanges,
    untracked:             UntrackedWorkingTreeChanges,
}

/// Whether write selection established the unit line, or retained all contributions.
enum CommittedHistoryAuthorship {
    Unclassified,
    UnitFirstParent,
}

/// The shared target and phase-start states established by one full comparison.
pub(super) enum FullPhaseHistoryObservation {
    /// No reservation supplied a phase start, so no phase history was queried.
    NoReservationAnchor,
    /// Every requested phase start was classified against this target.
    Anchored {
        target:        GitObjectId,
        anchor_states: HashMap<GitObjectId, IncursionAttributionAnchorState>,
        ancestry:      Box<PhaseStartTargetFirstParentHistories>,
    },
}

impl FullPhaseStartChanges {
    pub(super) fn head_paths(&self) -> &[ReservationScopePath] { self.head_commit.as_slice() }

    pub(super) const fn phase_history(&self) -> &FullPhaseHistoryObservation { &self.history }

    pub(super) fn commit_origin(
        &self,
        phase_start: &GitObjectId,
        commit: &GitObjectId,
    ) -> PhaseCommitOrigin {
        match (&self.authorship, &self.history) {
            (
                CommittedHistoryAuthorship::UnitFirstParent,
                FullPhaseHistoryObservation::Anchored { ancestry, .. },
            ) => writes::phase_commit_origin(ancestry, phase_start, commit),
            (
                CommittedHistoryAuthorship::Unclassified,
                FullPhaseHistoryObservation::Anchored { .. },
            )
            | (
                CommittedHistoryAuthorship::Unclassified
                | CommittedHistoryAuthorship::UnitFirstParent,
                FullPhaseHistoryObservation::NoReservationAnchor,
            ) => PhaseCommitOrigin::Unclassified,
        }
    }
}

pub(super) enum ObservedDriftChanges {
    Cheap(CheapDeltaChanges),
    Full(FullPhaseStartChanges),
}

impl ObservedDriftChanges {
    /// Only a full comparison with a reporting reservation can include committed work.
    pub(super) fn compared_history(&self) -> ComparedHistory {
        match self {
            Self::Cheap(_) => ComparedHistory::NoReportingPhase,
            Self::Full(full) => ComparedHistory::for_reservation_count(full.committed.len()),
        }
    }

    /// Remove received commits before classification; dirty paths remain independent writes.
    pub(super) fn select_unit_writes(
        &mut self,
        repository: &RepositorySnapshot,
        snapshot: &crate::edge::RepositorySnapshot,
        reservations: &RetainedReservationSet,
    ) -> Result<(), DriftFingerprintError> {
        let Self::Full(changes) = self else {
            return Ok(());
        };
        let mut paths = changes.head_commit.as_slice().to_vec();
        for history in changes.committed.values() {
            if let FullReservationPhaseHistory::Compared(committed) = history {
                paths.extend(committed.as_slice().iter().cloned());
            }
        }
        ordering::normalize_paths(&mut paths);
        let CommittedWriteSelection::UnitWrites {
            by_phase_start,
            head_paths,
        } = super::selection::CommittedWriteSelection::observe(
            repository,
            snapshot,
            &changes.history,
            &paths,
            changes.full_check,
        )?
        else {
            return Ok(());
        };
        changes.authorship = CommittedHistoryAuthorship::UnitFirstParent;
        for (id, history) in &mut changes.committed {
            if let FullReservationPhaseHistory::Compared(committed) = history {
                let reservation = reservations.reservation(*id).map_err(|error| {
                    DriftFingerprintError::Reservation(format!(
                        "reservation replay failed for {}: {error}",
                        repository.context().journal_path().display()
                    ))
                })?;
                if let Some(selected) = by_phase_start.get(reservation.phase_start_head().as_ref())
                {
                    committed.0.retain(|path| selected.contains(path));
                }
            }
        }
        if let HeadCommitOwnAttribution::Read(head) = &mut changes.head_commit {
            head.0.retain(|path| head_paths.contains(path));
        }
        Ok(())
    }

    pub(super) fn has_changes_for(&self, reservation_ids: &[ReservationId]) -> bool {
        match self {
            Self::Cheap(changes) => {
                !changes.tracked.as_slice().is_empty() || !changes.untracked.as_slice().is_empty()
            },
            Self::Full(changes) => {
                reservation_ids.iter().any(|reservation_id| {
                    changes
                        .committed
                        .get(reservation_id)
                        .is_some_and(|history| match history {
                            FullReservationPhaseHistory::Compared(paths) => {
                                !paths.as_slice().is_empty()
                            },
                            FullReservationPhaseHistory::PhaseStartObjectUnknown(_) => true,
                        })
                }) || !changes.staged.as_slice().is_empty()
                    || !changes.unstaged.as_slice().is_empty()
                    || !changes.untracked.as_slice().is_empty()
            },
        }
    }

    fn observed_paths(&self) -> Vec<ReservationScopePath> {
        let mut paths = match self {
            Self::Cheap(changes) => changes
                .tracked
                .0
                .iter()
                .chain(&changes.untracked.0)
                .cloned()
                .collect::<Vec<_>>(),
            Self::Full(changes) => changes
                .staged
                .0
                .iter()
                .chain(&changes.unstaged.0)
                .chain(&changes.untracked.0)
                .cloned()
                .collect::<Vec<_>>(),
        };
        ordering::normalize_paths(&mut paths);
        paths
    }

    /// The observed paths this invocation can attribute to the run acting through it.
    ///
    /// A full observation's committed component is one reservation's `phase_start..HEAD`
    /// range. That range is a comparison, not an authorship record: once a second run commits
    /// onto the same branch in the same worktree, every path the incumbent committed earlier
    /// in the range sits inside it too, and nothing downstream separates the two. Attribution
    /// to the acting run therefore stops at `HEAD`'s own commit plus the working tree that
    /// commit left behind.
    ///
    /// A cheap comparison reads no committed history. It includes changes in path lists
    /// and any rewrites that the Bash baseline identifies outside local reservations.
    pub(super) fn acting_run_attributable_paths(&self) -> Vec<ReservationScopePath> {
        let mut paths = self.observed_paths();
        if let Self::Full(changes) = self {
            paths.extend(changes.head_commit.as_slice().iter().cloned());
            ordering::normalize_paths(&mut paths);
        }
        paths
    }

    /// Every path that this comparison gives for a reservation or for the acting run.
    pub(super) fn changed_paths(&self) -> Vec<ReservationScopePath> {
        let mut paths = self.acting_run_attributable_paths();
        if let Self::Full(changes) = self {
            for history in changes.committed.values() {
                if let FullReservationPhaseHistory::Compared(committed) = history {
                    paths.extend(committed.as_slice().iter().cloned());
                }
            }
            ordering::normalize_paths(&mut paths);
        }
        paths
    }

    /// Whether an observed path carries work the acting worktree could acquire.
    ///
    /// Widening is an acquisition, so it needs a path that carries work. Incursion and
    /// collision classification do not: there "what moved since the last observation" is
    /// the right question, and a path another worktree holds is worth reporting however
    /// it moved.
    ///
    /// Every component of a full comparison is a positive statement about the present —
    /// what this phase committed, what differs from `HEAD` now, what is untracked now.
    /// None of them is a symmetric difference, so none can name a restored path.
    pub(super) fn carries_work(&self, path: &ReservationScopePath) -> bool {
        match self {
            Self::Cheap(changes) => changes.modified.contains(path),
            Self::Full(_) => true,
        }
    }

    /// Whether `HEAD`'s own commit introduced this path.
    ///
    /// A path that reached the observation only through the phase range and not through
    /// `HEAD`'s own commit was committed by an earlier commit, whose own post-commit check
    /// already asked who it belonged to. Asking again at every later commit re-raises the
    /// same answer, or the same ambiguity, for a path nobody touched this time.
    pub(super) fn head_commit_introduced(&self, path: &ReservationScopePath) -> bool {
        match self {
            Self::Cheap(_) => false,
            Self::Full(changes) => changes.head_commit.as_slice().contains(path),
        }
    }

    /// Whether the full comparison ends at this already-protected checkpoint.
    pub(super) fn compares_to_checkpoint(&self, checkpoint: &GitObjectId) -> bool {
        matches!(self, Self::Full(changes) if matches!(
            &changes.history,
            FullPhaseHistoryObservation::Anchored { target, .. } if target == checkpoint
        ))
    }

    /// Whether a path reached this observation only through the reservation's phase range.
    ///
    /// A path still open in the working tree was written by the reader just now. A path
    /// that arrived only through a commit was written when that commit was made, which is
    /// when the question of who held it has to be asked.
    pub(super) fn committed_only(
        &self,
        reservation_id: ReservationId,
        path: &ReservationScopePath,
    ) -> bool {
        let Self::Full(changes) = self else {
            return false;
        };
        let Some(FullReservationPhaseHistory::Compared(committed)) =
            changes.committed.get(&reservation_id)
        else {
            return false;
        };
        committed.as_slice().contains(path)
            && !changes.staged.as_slice().contains(path)
            && !changes.unstaged.as_slice().contains(path)
            && !changes.untracked.as_slice().contains(path)
    }

    /// Return the committed-history state observed for one reservation.
    pub(super) fn reservation_phase_history(
        &self,
        reservation_id: ReservationId,
    ) -> ReservationPhaseHistory<'_> {
        match self {
            Self::Cheap(_) => ReservationPhaseHistory::NotObserved,
            Self::Full(changes) => match changes.committed.get(&reservation_id) {
                Some(FullReservationPhaseHistory::Compared(paths)) => {
                    ReservationPhaseHistory::Compared(paths.as_slice())
                },
                Some(FullReservationPhaseHistory::PhaseStartObjectUnknown(phase_start)) => {
                    ReservationPhaseHistory::PhaseStartObjectUnknown(phase_start)
                },
                None => ReservationPhaseHistory::NotObserved,
            },
        }
    }

    pub(super) fn visit_paths(
        &self,
        reservation_id: ReservationId,
        mut visit: impl FnMut(&ReservationScopePath),
    ) {
        match self {
            Self::Cheap(changes) => {
                for path in changes.tracked.as_slice() {
                    visit(path);
                }
                for path in changes.untracked.as_slice() {
                    visit(path);
                }
            },
            Self::Full(changes) => {
                if let Some(FullReservationPhaseHistory::Compared(committed)) =
                    changes.committed.get(&reservation_id)
                {
                    for path in committed.as_slice() {
                        visit(path);
                    }
                }
                for path in changes.staged.as_slice() {
                    visit(path);
                }
                for path in changes.unstaged.as_slice() {
                    visit(path);
                }
                for path in changes.untracked.as_slice() {
                    visit(path);
                }
            },
        }
    }
}

pub(super) struct FingerprintObservation {
    pub(super) protection:  Arc<PostWriteProtection>,
    pub(super) comparison:  DriftComparisonMode,
    pub(super) changes:     ObservedDriftChanges,
    pub(super) cache_value: WorkingTreeFingerprint,
}

impl FingerprintObservation {
    fn new(
        repository: &RepositorySnapshot,
        comparison: DriftComparisonMode,
        changes: ObservedDriftChanges,
        cache_value: WorkingTreeFingerprint,
    ) -> Self {
        let mut protection = PostWriteProtection::new(repository.repository_root(), &cache_value);
        let tracked = cache_value.tracked_paths.iter();
        match &changes {
            ObservedDriftChanges::Cheap(_) => {
                protection.exclude_git_work(repository.common_directory(), tracked);
            },
            ObservedDriftChanges::Full(full) => {
                let committed = full.committed.values().flat_map(|history| match history {
                    FullReservationPhaseHistory::Compared(paths) => paths.as_slice(),
                    FullReservationPhaseHistory::PhaseStartObjectUnknown(_) => &[],
                });
                protection
                    .exclude_git_work(repository.common_directory(), tracked.chain(committed));
            },
        }
        Self {
            protection: Arc::new(protection),
            comparison,
            changes,
            cache_value,
        }
    }

    /// Return the `files` that have no change in the folder and, in a full comparison, no
    /// committed change since the start of the reservation.
    ///
    /// A cheap comparison answers only for a file that changed since the last comparison. The
    /// filters of `changes` can leave out a file that is still changed, so the complete list of
    /// changed files answers for the folder and the index.
    pub(super) fn files_without_work<'files>(
        &self,
        reservation_id: ReservationId,
        files: impl Iterator<Item = &'files ReservationScopePath>,
    ) -> Vec<ReservationScopePath> {
        let mut unchanged = files
            .filter(|file| match &self.changes {
                ObservedDriftChanges::Cheap(changes) => {
                    changes.tracked.as_slice().contains(file)
                        || changes.untracked.as_slice().contains(file)
                },
                ObservedDriftChanges::Full(changes) => matches!(
                    changes.committed.get(&reservation_id),
                    Some(FullReservationPhaseHistory::Compared(committed))
                        if !committed.as_slice().contains(file)
                ),
            })
            .cloned()
            .collect::<Vec<_>>();
        if !unchanged.is_empty() {
            let modified = self.cache_value.modified_paths();
            unchanged.retain(|file| !modified.contains(file));
        }
        unchanged
    }

    /// Include Bash rewrites outside local reservations and exclude earlier writes.
    /// Remove clean paths from `cache_value` and the saved Bash baseline.
    pub(super) fn filter_bash_writes(
        &mut self,
        repository: &RepositorySnapshot,
        cache_path: &Path,
        reservations: &BashReservations<'_>,
        prior_baseline: &mut PriorBaseline,
    ) -> Result<(), DriftFingerprintError> {
        let current = &self.cache_value;
        let Some(BashWriteComparison {
            mut excluded,
            mut rewritten,
            mut newly_dirty,
        }) = hook::compare_bash_writes(repository, current, prior_baseline, |path, run| {
            reservations.checked_and_held(path, run)
        })
        else {
            return Ok(());
        };
        match &mut self.changes {
            ObservedDriftChanges::Cheap(delta) => {
                // Only a stale fingerprint can hide a new write. Ordinary new files need no extra
                // status read.
                delta.remove_known_changes(&mut newly_dirty);
                rewritten.extend(newly_dirty);
            },
            ObservedDriftChanges::Full(full) => {
                // A local reservation does not change the evidence of authorship.
                full.bash_writes = newly_dirty;
                full.bash_writes.extend(rewritten.iter().cloned());
            },
        }
        rewritten.retain(|path| !reservations.worktree_holds(path));
        // Keep restored held files in the changes so drift can remove them from the claim.
        let paths_to_check = if reservations.first_touch() {
            let paths = current.modified_paths();
            if paths.len() > excluded.len() {
                paths
            } else {
                HashSet::new()
            }
        } else {
            current
                .uncommitted_paths()
                .filter(|path| rewritten.contains(*path))
                .collect()
        };
        if let ObservedDriftChanges::Cheap(delta) = &mut self.changes {
            delta.add_bash_rewrites(rewritten, current, cache_path);
        }
        if !paths_to_check.is_empty() {
            // A checkout can finish while we read the files. Exclude files that became clean.
            // Keep vanished files for the overlap check and the next Bash baseline.
            let fresh = RepositorySnapshot::new(repository.context().clone());
            let status = observe_working_tree_status(&fresh)?;
            let mut dirty = status.tracked();
            dirty.extend(status.untracked);
            let dirty: HashSet<_> = dirty.into_iter().collect();
            let mut clean = paths_to_check
                .into_iter()
                .filter(|path| {
                    !dirty.contains(*path) && !self.protection.vanished_after_status(path)
                })
                .peekable();
            if clean.peek().is_some() {
                // An old path in `cache_value` or old contents in `Observation::files` can hide an
                // identical edit.
                let clean = clean.cloned().collect::<HashSet<_>>();
                self.cache_value.remove_paths(&clean);
                hook::remove_baseline_paths(repository, |path| clean.contains(path));
                excluded.extend(clean);
            }
        }
        let keep = |path: &ReservationScopePath| !excluded.contains(path);
        match &mut self.changes {
            ObservedDriftChanges::Cheap(delta) => {
                delta.tracked.0.retain(keep);
                delta.untracked.0.retain(keep);
            },
            ObservedDriftChanges::Full(full) => {
                full.staged.0.retain(keep);
                full.unstaged.0.retain(keep);
                full.untracked.0.retain(keep);
            },
        }
        Ok(())
    }

    /// The observed paths a post-write first-touch claim may acquire.
    ///
    /// A cheap comparison can include restored paths. The current fingerprint
    /// limits the claim to paths that still carry work.
    pub(super) fn post_write_claim_subject(&self) -> PostWriteClaimSubject {
        let modified = self.cache_value.modified_paths();
        PostWriteClaimSubject::from_modified(
            self.changes
                .observed_paths()
                .into_iter()
                .filter(|path| modified.contains(path))
                .collect(),
        )
    }

    /// [`DriftComparisonMode::CheapDelta`] and the post-commit
    /// [`DriftComparisonMode::FullPhaseStart`] identify this call as the writer of all changes.
    /// [`DriftComparisonMode::FullPhaseStartFallback`] can also include earlier writes and commits.
    pub(super) const fn attributes_all_changes(&self) -> bool {
        !matches!(self.comparison, DriftComparisonMode::FullPhaseStartFallback)
    }

    /// Select the conflicting working tree files that this call wrote.
    /// On fallback, only a saved Bash baseline can prove a new write or a rewrite.
    /// The claim already protects free files regardless of this evidence.
    pub(super) fn post_write_authorship(&self, scopes: ReservationScopeSet) -> PostWriteAuthorship {
        if self.attributes_all_changes() {
            return PostWriteAuthorship::ThisCall(scopes);
        }
        let ObservedDriftChanges::Full(full) = &self.changes else {
            return PostWriteAuthorship::Indeterminate;
        };
        let proved = scopes
            .as_slice()
            .iter()
            .filter(|scope| full.bash_writes.contains(&scope.path))
            .cloned()
            .collect::<Vec<_>>();
        ReservationScopeSet::try_from(proved).map_or(
            PostWriteAuthorship::Indeterminate,
            PostWriteAuthorship::ThisCall,
        )
    }
}

/// Which conflicting files the report can attribute to this call.
pub(super) enum PostWriteAuthorship {
    /// The comparison proves a write to each of these files.
    ThisCall(ReservationScopeSet),
    /// The comparison proves no write to a conflicting file.
    Indeterminate,
}

/// Which observed paths a post-write first-touch claim may acquire.
pub(super) enum PostWriteClaimSubject {
    /// Every observed path is back to its committed content, so none carries work.
    NoModifiedPath,
    /// These observed paths are still modified in the working tree.
    ModifiedPaths(Vec<ReservationScopePath>),
}

impl PostWriteClaimSubject {
    fn from_modified(paths: Vec<ReservationScopePath>) -> Self {
        if paths.is_empty() {
            Self::NoModifiedPath
        } else {
            Self::ModifiedPaths(paths)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ComparedHistory {
    ReportingPhase,
    NoReportingPhase,
}

impl ComparedHistory {
    const fn for_reservation_count(count: usize) -> Self {
        match count {
            0 => Self::NoReportingPhase,
            _ => Self::ReportingPhase,
        }
    }
}

/// A failed comparison can hide a committed write only when it read a reservation's phase.
#[derive(Debug)]
pub(super) struct FailedComparison {
    pub(super) error:            DriftFingerprintError,
    pub(super) compared_history: ComparedHistory,
}

pub(super) fn observe(
    choice: DriftComparisonChoice,
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation_ids: &[ReservationId],
    cache_path: &Path,
) -> Result<FingerprintObservation, FailedComparison> {
    let (comparison, full_check) = match choice {
        DriftComparisonChoice::CheapDelta => {
            match (fingerprint::read_fingerprint(cache_path), reservation_ids) {
                (StoredWorkingTreeFingerprint::Available(previous), _)
                | (StoredWorkingTreeFingerprint::HistoryUnchecked(previous), []) => {
                    return observe_cheap(repository, &previous).map_err(|error| {
                        FailedComparison {
                            error,
                            compared_history: ComparedHistory::NoReportingPhase,
                        }
                    });
                },
                (StoredWorkingTreeFingerprint::HistoryUnchecked(_), _) => (
                    DriftComparisonMode::FullPhaseStartFallback,
                    FullCheck::HistoryUnchecked,
                ),
                (StoredWorkingTreeFingerprint::Unavailable, _) => (
                    DriftComparisonMode::FullPhaseStartFallback,
                    FullCheck::StateUnavailable,
                ),
            }
        },
        DriftComparisonChoice::FullPhaseStart => {
            (DriftComparisonMode::FullPhaseStart, FullCheck::Requested)
        },
    };
    observe_full(
        repository,
        reservations,
        reservation_ids,
        comparison,
        full_check,
    )
    .map_err(|error| FailedComparison {
        error,
        compared_history: ComparedHistory::for_reservation_count(reservation_ids.len()),
    })
}

fn observe_cheap(
    repository: &RepositorySnapshot,
    previous: &WorkingTreeFingerprint,
) -> Result<FingerprintObservation, DriftFingerprintError> {
    let working_tree_status = observe_working_tree_status(repository)?;
    let current = WorkingTreeFingerprint {
        tracked_paths:   working_tree_status.tracked(),
        untracked_paths: working_tree_status.untracked,
    }
    .normalized();
    let changes = CheapDeltaChanges {
        tracked:   CheapTrackedChanges(symmetric_difference(
            &previous.tracked_paths,
            &current.tracked_paths,
        )),
        untracked: CheapUntrackedChanges(symmetric_difference(
            &previous.untracked_paths,
            &current.untracked_paths,
        )),
        modified:  current.modified_paths().into_iter().cloned().collect(),
    };
    Ok(FingerprintObservation::new(
        repository,
        DriftComparisonMode::CheapDelta,
        ObservedDriftChanges::Cheap(changes),
        current,
    ))
}

fn observe_full(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation_ids: &[ReservationId],
    comparison: DriftComparisonMode,
    full_check: FullCheck,
) -> Result<FingerprintObservation, DriftFingerprintError> {
    let mut reservation_anchors = HashMap::new();
    let mut anchors = Vec::new();
    for reservation_id in reservation_ids {
        let reservation = reservations.reservation(*reservation_id).map_err(|error| {
            DriftFingerprintError::Reservation(format!(
                "reservation replay failed for {}: {error}",
                repository.context().journal_path().display()
            ))
        })?;
        let phase_start = reservation.phase_start_head().as_ref().clone();
        if !anchors.contains(&phase_start) {
            anchors.push(phase_start.clone());
        }
        reservation_anchors.insert(*reservation_id, phase_start);
    }
    let (phase_history, working_tree_status) = thread::scope(|scope| {
        let phase_history_worker = scope.spawn(|| observe_phase_history(repository, &anchors));
        let working_tree_status_worker = scope.spawn(|| observe_working_tree_status(repository));
        (
            join_full_observation_worker(
                repository.repository_root(),
                phase_history_worker,
                FullDriftObservationActivity::PhaseHistory,
            ),
            join_full_observation_worker(
                repository.repository_root(),
                working_tree_status_worker,
                FullDriftObservationActivity::WorkingTreeStatus,
            ),
        )
    });
    let ObservedPhaseHistory {
        history,
        committed_by_anchor,
        head_commit,
    } = phase_history?;
    let working_tree_status = working_tree_status?;
    let anchor_states = match &history {
        FullPhaseHistoryObservation::NoReservationAnchor => HashMap::new(),
        FullPhaseHistoryObservation::Anchored { anchor_states, .. } => anchor_states.clone(),
    };
    let committed = reservation_anchors
        .into_iter()
        .map(
            |(reservation_id, anchor)| -> Result<_, DriftFingerprintError> {
                let phase_history = match anchor_states.get(&anchor) {
                    Some(IncursionAttributionAnchorState::ObjectUnknown) => {
                        FullReservationPhaseHistory::PhaseStartObjectUnknown(anchor)
                    },
                    Some(
                        IncursionAttributionAnchorState::UsableAncestor
                        | IncursionAttributionAnchorState::NotAncestorOfHead,
                    ) => FullReservationPhaseHistory::Compared(CommittedPhaseChanges(
                        committed_by_anchor.get(&anchor).cloned().ok_or_else(|| {
                            DriftFingerprintError::History(
                                repository.repository_root().to_owned(),
                                format!("phase comparison omitted requested anchor {anchor}"),
                            )
                        })?,
                    )),
                    None => {
                        return Err(DriftFingerprintError::History(
                            repository.repository_root().to_owned(),
                            format!("phase reachability omitted requested anchor {anchor}"),
                        ));
                    },
                };
                Ok((reservation_id, phase_history))
            },
        )
        .collect::<Result<HashMap<_, _>, _>>()?;
    let cache_value = WorkingTreeFingerprint {
        tracked_paths:   working_tree_status.tracked(),
        untracked_paths: working_tree_status.untracked.clone(),
    }
    .normalized();
    Ok(FingerprintObservation::new(
        repository,
        comparison,
        ObservedDriftChanges::Full(FullPhaseStartChanges {
            full_check,
            bash_writes: HashSet::new(),
            committed,
            authorship: CommittedHistoryAuthorship::Unclassified,
            head_commit,
            history,
            staged: StagedWorkingTreeChanges(working_tree_status.staged),
            unstaged: UnstagedWorkingTreeChanges(working_tree_status.unstaged),
            untracked: UntrackedWorkingTreeChanges(working_tree_status.untracked),
        }),
        cache_value,
    ))
}

/// Reuse the same staged, unstaged, and untracked status partition for branch protection.
///
/// An uncommitted change to the berth configuration at `BerthConfig::relative_path` is
/// repository setup, not lane work, whether the file is untracked or tracked and modified, so
/// every partition drops it. A committed change to that file still counts through
/// `git::unmerged_branch_paths`.
/// If the target contains the merge parent, `TrunkMergeIndex` excludes staged files that match that
/// parent. If Git confirms that the target lacks the parent, it excludes staged files that match
/// the current target. Conflicts stay in `status.staged`. Manual edits stay in `status.unstaged`.
pub(crate) fn observe_merge_working_tree(
    repository: &RepositorySnapshot,
    repository_root: &Path,
    trunk: &GitObjectId,
) -> Result<WorkingTreeFingerprint, FailedGitRead> {
    let output = repository
        .working_tree_status_at(repository_root)
        .map_err(|error| FailedGitRead::from(&error))?;
    merge_fingerprint(&output, repository_root, trunk)
}

/// Read only `files` of a holder checkout, with the rules of [`observe_merge_working_tree`].
pub(crate) fn observe_merge_files(
    repository_root: &Path,
    trunk: &GitObjectId,
    files: &[ReservationScopePath],
) -> Result<WorkingTreeFingerprint, FailedGitRead> {
    let output = RepositorySnapshot::file_status_at(repository_root, files)
        .map_err(|error| FailedGitRead::from(&error))?;
    merge_fingerprint(&output, repository_root, trunk)
}

fn merge_fingerprint(
    output: &CheckoutStatus,
    repository_root: &Path,
    trunk: &GitObjectId,
) -> Result<WorkingTreeFingerprint, FailedGitRead> {
    let mut status = git_output::parse_working_tree_status(&output.porcelain)
        .map_err(|error| FailedGitRead::Diagnostic(error.output_at(&output.source).to_string()))?;
    let index = TrunkMergeIndex::observe(repository_root, trunk, &status.staged)
        .map_err(|error| FailedGitRead::from(&error))?;
    status.staged.retain(|path| !index.imports(path));
    let configuration_path = BerthConfig::relative_path();
    for paths in [
        &mut status.staged,
        &mut status.unstaged,
        &mut status.untracked,
    ] {
        paths.retain(|path| Path::new(&path.to_string()) != configuration_path);
    }
    Ok(WorkingTreeFingerprint {
        tracked_paths:   status.tracked(),
        untracked_paths: status.untracked,
    }
    .normalized())
}

/// Keep one path classification for each replay of the holder report.
pub(crate) struct HolderPaths {
    pub(super) dirty:       Vec<ReservationScopePath>,
    pub(super) from_target: HashSet<ReservationScopePath>,
}

impl From<Vec<ReservationScopePath>> for HolderPaths {
    fn from(mut dirty: Vec<ReservationScopePath>) -> Self {
        ordering::normalize_paths(&mut dirty);
        Self {
            dirty,
            from_target: HashSet::new(),
        }
    }
}

impl HolderPaths {
    pub(super) fn during_merge(
        repository: &RepositorySnapshot,
        trunk: &JudgedTargetTip,
    ) -> Result<Self, DriftFingerprintError> {
        let status = observe_working_tree_status(repository)?;
        let index = match trunk {
            JudgedTargetTip::Resolved(commit) => {
                TrunkMergeIndex::observe(repository.repository_root(), commit, &status.staged)
                    .unwrap_or(TrunkMergeIndex::Absent)
            },
            JudgedTargetTip::ObjectUnknown => TrunkMergeIndex::Absent,
        };
        let mut from_target = status
            .staged
            .iter()
            .filter(|path| index.imports(path))
            .cloned()
            .collect::<HashSet<_>>();
        let mut dirty = status.staged;
        for path in status.unstaged.into_iter().chain(status.untracked) {
            from_target.remove(&path);
            dirty.push(path);
        }
        ordering::normalize_paths(&mut dirty);
        Ok(Self { dirty, from_target })
    }
}

fn observe_working_tree_status(
    repository: &RepositorySnapshot,
) -> Result<WorkingTreeChangePartition, DriftFingerprintError> {
    let status = repository
        .working_tree_status()
        .map_err(DriftFingerprintError::query_at(
            "read worktree changes",
            repository.repository_root(),
        ))?;
    git_output::parse_working_tree_status(&status.porcelain)
        .map_err(|error| error.output_at(&status.source))
}

fn join_full_observation_worker<T>(
    root: &Path,
    worker: ScopedJoinHandle<'_, Result<T, DriftFingerprintError>>,
    activity: FullDriftObservationActivity,
) -> Result<T, DriftFingerprintError> {
    worker
        .join()
        .map_err(|_| DriftFingerprintError::WorkerPanicked {
            activity,
            root: root.to_owned(),
        })?
}

fn observe_phase_history(
    repository: &RepositorySnapshot,
    anchors: &[GitObjectId],
) -> Result<ObservedPhaseHistory, DriftFingerprintError> {
    if anchors.is_empty() {
        return Ok(ObservedPhaseHistory {
            history:             FullPhaseHistoryObservation::NoReservationAnchor,
            committed_by_anchor: HashMap::new(),
            head_commit:         HeadCommitOwnAttribution::CommittedHistoryNotRead,
        });
    }
    let observation = git::head_commit_reachability(repository, anchors).map_err(
        DriftFingerprintError::query_at("read commit history", repository.repository_root()),
    )?;
    let (target, reachability) = match observation.reachability {
        CommitTargetReachability::Resolved { target, candidates } => (target, candidates),
        CommitTargetReachability::Missing => {
            return Err(DriftFingerprintError::History(
                repository.repository_root().to_owned(),
                "HEAD did not resolve to an object".to_owned(),
            ));
        },
        CommitTargetReachability::Ambiguous => {
            return Err(DriftFingerprintError::History(
                repository.repository_root().to_owned(),
                "HEAD resolved ambiguously".to_owned(),
            ));
        },
        CommitTargetReachability::WrongType { object_type } => {
            return Err(DriftFingerprintError::History(
                repository.repository_root().to_owned(),
                format!("HEAD resolved to {object_type}, not a commit"),
            ));
        },
    };
    let anchor_states = anchors
        .iter()
        .cloned()
        .zip(reachability)
        .map(|(anchor, reachability)| {
            let reachability = match reachability {
                CommitCandidateReachability::Ancestor => Reachability::Ancestor,
                CommitCandidateReachability::NotAncestor => Reachability::NotAncestor,
                CommitCandidateReachability::Missing
                | CommitCandidateReachability::Ambiguous
                | CommitCandidateReachability::WrongType { .. } => Reachability::ObjectUnknown,
            };
            (anchor, reachability.into())
        })
        .collect::<HashMap<_, _>>();
    let mut requested_anchors = anchors
        .iter()
        .filter(|anchor| {
            anchor_states.get(*anchor) != Some(&IncursionAttributionAnchorState::ObjectUnknown)
        })
        .cloned()
        .collect::<Vec<_>>();
    if !requested_anchors.contains(&target) {
        requested_anchors.push(target.clone());
    }
    let execution =
        git::phase_committed_path_diffs(repository.repository_root(), &requested_anchors, &target);
    let output = git_output::completed_git_output(execution)?;
    let mut committed_by_anchor =
        git_output::parse_phase_committed_paths(&output.output.stdout, &requested_anchors)
            .map_err(|error| error.output_at(&output.source))?;
    // The record keyed by the target answers what `HEAD` introduced on its own, not what any
    // range carries. A phase start already standing at the target has an empty range by
    // construction, so swapping that empty range in leaves both answers correct whether or not
    // a reservation anchors there.
    let head_commit = HeadCommitOwnAttribution::Read(HeadCommitOwnChanges(
        committed_by_anchor
            .insert(target.clone(), Vec::new())
            .unwrap_or_default(),
    ));
    Ok(ObservedPhaseHistory {
        history: FullPhaseHistoryObservation::Anchored {
            target,
            anchor_states,
            ancestry: Box::new(observation.target_histories),
        },
        committed_by_anchor,
        head_commit,
    })
}

fn symmetric_difference(
    previous: &[ReservationScopePath],
    current: &[ReservationScopePath],
) -> Vec<ReservationScopePath> {
    let previous_names = previous
        .iter()
        .map(ToString::to_string)
        .collect::<HashSet<_>>();
    let current_names = current
        .iter()
        .map(ToString::to_string)
        .collect::<HashSet<_>>();
    let mut paths = previous
        .iter()
        .filter(|path| !current_names.contains(&path.to_string()))
        .chain(
            current
                .iter()
                .filter(|path| !previous_names.contains(&path.to_string())),
        )
        .cloned()
        .collect::<Vec<_>>();
    ordering::normalize_paths(&mut paths);
    paths
}

/// All dirty paths, including configuration, for a scope-emptiness proof.
pub(crate) fn working_tree_changed_paths(
    checkout: &CheckoutStatus,
) -> Result<Vec<ReservationScopePath>, String> {
    let status = git_output::parse_working_tree_status(&checkout.porcelain)
        .map_err(|error| error.output_at(&checkout.source).to_string())?;
    let mut paths = status.tracked();
    paths.extend(status.untracked);
    Ok(paths)
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use std::os::unix::ffi::OsStrExt as _;

    use super::CommittedHistoryAuthorship;
    use super::CommittedPhaseChanges;
    use super::DriftComparisonMode;
    use super::FullPhaseHistoryObservation;
    use super::FullPhaseStartChanges;
    use super::FullReservationPhaseHistory;
    use super::HashMap;
    use super::HashSet;
    use super::HeadCommitOwnAttribution;
    use super::HeadCommitOwnChanges;
    use super::ObservedDriftChanges;
    use super::RepositorySnapshot;
    use super::ReservationId;
    use super::ReservationScopePath;
    use super::RetainedReservationSet;
    use super::StagedWorkingTreeChanges;
    use super::UnstagedWorkingTreeChanges;
    use super::UntrackedWorkingTreeChanges;
    use crate::git;
    use crate::git::FullCheck;
    use crate::verb::claim::FreePathDecision;

    #[test]
    fn drift_names_the_journal_and_unborn_head() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        git::query(&root, ["init", "--quiet"])?.success()?;
        let repository = RepositorySnapshot::discover(&root)?;
        let id = ReservationId::new();
        let reservations = RetainedReservationSet::replay(&[])?;
        let error = super::observe_full(
            &repository,
            &reservations,
            &[id],
            DriftComparisonMode::FullPhaseStart,
            FullCheck::Requested,
        )
        .err()
        .ok_or("expected unknown reservation")?;
        assert_eq!(
            error.to_string(),
            format!(
                "reservation replay failed for {}: journal operation names unknown reservation {id}",
                repository.context().journal_path().display()
            )
        );
        let anchor = "1111111111111111111111111111111111111111".parse()?;
        let error = super::observe_phase_history(&repository, &[anchor])
            .err()
            .ok_or("expected unborn HEAD")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot compare phase history at {}: HEAD did not resolve to an object",
                root.display()
            )
        );
        Ok(())
    }

    #[test]
    fn full_drift_keeps_phase_commits_and_respects_the_repository_case_policy()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        git::query(&root, ["init", "--quiet"])?.success()?;
        let committed: ReservationScopePath = "removed.rs".parse()?;
        let alias: ReservationScopePath = "DIR/edit.rs".parse()?;
        for (policy, expected) in [
            ("false", FreePathDecision::Vanished),
            ("true", FreePathDecision::Protect),
        ] {
            git::query(&root, ["config", "core.ignoreCase", policy])?.success()?;
            let repository = RepositorySnapshot::discover(&root)?;
            let status = super::WorkingTreeFingerprint {
                tracked_paths:   vec!["dir/edit.rs".parse()?],
                untracked_paths: vec![alias.clone(), committed.clone()],
            };
            let changes = ObservedDriftChanges::Full(FullPhaseStartChanges {
                full_check:  FullCheck::Requested,
                bash_writes: HashSet::new(),
                committed:   HashMap::from([(
                    ReservationId::new(),
                    FullReservationPhaseHistory::Compared(CommittedPhaseChanges(vec![
                        committed.clone(),
                    ])),
                )]),
                authorship:  CommittedHistoryAuthorship::Unclassified,
                head_commit: HeadCommitOwnAttribution::Read(HeadCommitOwnChanges(vec![
                    committed.clone(),
                ])),
                history:     FullPhaseHistoryObservation::NoReservationAnchor,
                staged:      StagedWorkingTreeChanges(status.tracked_paths.clone()),
                unstaged:    UnstagedWorkingTreeChanges(Vec::new()),
                untracked:   UntrackedWorkingTreeChanges(status.untracked_paths.clone()),
            });
            let observation = super::FingerprintObservation::new(
                &repository,
                DriftComparisonMode::FullPhaseStart,
                changes,
                status,
            );
            assert!(observation.protection.decide(&committed) == FreePathDecision::Protect);
            assert!(observation.protection.decide(&alias) == expected);
        }
        Ok(())
    }

    /// Drift reads only the holders of these files, so a missing file could hide an incursion.
    #[test]
    fn changed_paths_hold_the_committed_files_of_each_phase()
    -> Result<(), Box<dyn std::error::Error>> {
        let paths = |names: &[&str]| -> Result<Vec<ReservationScopePath>, _> {
            names.iter().map(|name| name.parse()).collect()
        };
        let missing = "1111111111111111111111111111111111111111".parse()?;
        let changes = ObservedDriftChanges::Full(FullPhaseStartChanges {
            full_check:  FullCheck::Requested,
            bash_writes: HashSet::new(),
            committed:   HashMap::from([
                (
                    ReservationId::new(),
                    FullReservationPhaseHistory::Compared(CommittedPhaseChanges(paths(&[
                        "first.rs", "head.rs",
                    ])?)),
                ),
                (
                    ReservationId::new(),
                    FullReservationPhaseHistory::Compared(CommittedPhaseChanges(paths(&[
                        "second.rs",
                    ])?)),
                ),
                (
                    ReservationId::new(),
                    FullReservationPhaseHistory::PhaseStartObjectUnknown(missing),
                ),
            ]),
            authorship:  CommittedHistoryAuthorship::Unclassified,
            head_commit: HeadCommitOwnAttribution::Read(HeadCommitOwnChanges(paths(&["head.rs"])?)),
            history:     FullPhaseHistoryObservation::NoReservationAnchor,
            staged:      StagedWorkingTreeChanges(paths(&["staged.rs"])?),
            unstaged:    UnstagedWorkingTreeChanges(paths(&["unstaged.rs"])?),
            untracked:   UntrackedWorkingTreeChanges(paths(&["untracked.rs"])?),
        });

        assert_eq!(
            changes.acting_run_attributable_paths(),
            paths(&["head.rs", "staged.rs", "unstaged.rs", "untracked.rs"])?
        );
        assert_eq!(
            changes.changed_paths(),
            paths(&[
                "first.rs",
                "head.rs",
                "second.rs",
                "staged.rs",
                "unstaged.rs",
                "untracked.rs",
            ])?
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unsupported_name_identifies_the_status_reader() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        git::query(&root, ["init", "--quiet"])?.success()?;
        let name = std::ffi::OsStr::from_bytes(b"bad\xff.rs");
        std::fs::write(root.join(name), "")?;
        let cause = std::str::from_utf8(name.as_bytes())
            .err()
            .ok_or("expected invalid path")?;
        let repository = RepositorySnapshot::discover(&root)?;
        let error = super::observe_working_tree_status(&repository)
            .err()
            .ok_or("expected unsupported path")?;
        assert_eq!(
            error.to_string(),
            format!(
                r"Cannot parse drift paths from git status at {} (in-process): unsupported non-UTF-8 path bad\xff.rs: {cause}",
                root.display()
            )
        );
        Ok(())
    }
}
