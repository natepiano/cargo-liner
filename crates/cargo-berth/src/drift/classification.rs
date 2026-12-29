//! Classification of observed paths into widening, incursion, and collision effects.

use std::borrow::Borrow;
use std::borrow::Cow;
use std::collections::HashSet;

use serde::Deserialize;
use serde::Serialize;

use super::identity::DriftScopeAcquisition;
use super::identity::DriftWideningAuthorization;
use super::observation::FingerprintObservation;
use super::observation::HolderPaths;
use super::observation::ObservedDriftChanges;
use super::observation::ReservationPhaseHistory;
use super::ordering;
use super::provenance;
use super::provenance::CommittedForeignPathHistory;
use super::provenance::CoveredPathContribution;
use super::provenance::FastForwardHolders;
use super::provenance::PathCommitAuthorship;
use super::report::DriftEffect;
use super::report::DriftEffectSet;
use super::report::DriftPathAttributionOutcome;
use super::report::DriftReport;
use super::report::PostWriteFreePathProtection;
use super::report::ReservationDriftResult;
use super::report::UnattributedDriftPathSet;
use super::selection::DriftWideningSelection;
use super::selection::ResolvedDriftSubjects;
use super::widening::UnheldWideningPath;
use super::widening::WideningAdmission;
use super::widening::WideningPathAdmission;
use crate::board::HolderBranch;
use crate::board::holder_branch;
use crate::coordination_identity::IssuingWorktreeRun;
use crate::ids::RecordedAt;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WireOrderedReservationIds;
use crate::ids::WorktreeId;
use crate::ledger::BlockedIncursionPath;
use crate::ledger::BlockedIncursionPathSet;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ClaimSource;
use crate::ledger::CollisionPathSet;
use crate::ledger::ForeignReservationIdSet;
use crate::ledger::IncursionCoverageEvidence;
use crate::ledger::JournalOperation;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeAdditionSet;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ScopeKind;
use crate::ledger::WidenCause;
use crate::reservation::DriftBlockingCoverage;
use crate::reservation::DriftCoverageProbe;
use crate::reservation::EditBlockingStatus;
use crate::reservation::IncursionObservation;
use crate::reservation::MergeExtent;
use crate::reservation::Reservation;
use crate::reservation::ReservationFacts;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedReservationSet;
use crate::reservation::WidenScopeBinding;
use crate::scope::PathCase;
use crate::unread_holder::DriftFileJudgment;
use crate::verb::claim::FreePathDecision;

enum WideningAttempt {
    NotNeeded,
    Attributed,
}

enum HolderComparison {
    Path,
    PathAndHolder { foreign_worktrees: Vec<WorktreeId> },
}

/// One observed path that a holder of the first read, or its reconciled [`MergeExtent`], calls
/// foreign.
pub(super) struct ForeignPathCandidate {
    comparison:                        HolderComparison,
    pub(super) holders:                Vec<ReservationId>,
    /// Holders whose [`MergeExtent`] reconciliation changed after the first read. Drift reads
    /// their history, but `holder_standing` does not count them as
    /// `HolderStanding::PresentAtFirstRead`.
    pub(super) newly_recorded_holders: Vec<ReservationId>,
    pub(super) reservation_id:         ReservationId,
    pub(super) path:                   ReservationScopePath,
    write_origin:                      ForeignPathWriteOrigin,
}

/// Which observation components establish a foreign write.
enum ForeignPathWriteOrigin {
    WorkingTree,
    CommittedOnly,
    CommittedAndWorkingTree,
}

impl ForeignPathWriteOrigin {
    fn from_changes(
        changes: &ObservedDriftChanges,
        reservation_id: ReservationId,
        path: &ReservationScopePath,
    ) -> Self {
        if changes.committed_only(reservation_id, path) {
            Self::CommittedOnly
        } else if matches!(changes.reservation_phase_history(reservation_id),
            ReservationPhaseHistory::Compared(paths) if paths.contains(path))
        {
            Self::CommittedAndWorkingTree
        } else {
            Self::WorkingTree
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum ForeignFileCheck {
    #[default]
    Deferred,
    Checked(Vec<ReservationScopePath>),
}

impl ForeignFileCheck {
    const fn is_deferred(&self) -> bool { matches!(self, Self::Deferred) }
}

/// During a merge, drift defers the foreign file check. The hook can still report holders.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CheckedBashFiles {
    #[serde(default, skip_serializing_if = "ForeignFileCheck::is_deferred")]
    pub(super) foreign_held_files:   ForeignFileCheck,
    #[serde(default, skip_serializing_if = "HolderReport::is_unknown")]
    pub(super) changed_file_holders: HolderReport,
}

impl Default for CheckedBashFiles {
    fn default() -> Self {
        Self {
            foreign_held_files:   ForeignFileCheck::Checked(Vec::new()),
            changed_file_holders: HolderReport::Known(ChangedFileHolders::default()),
        }
    }
}

impl CheckedBashFiles {
    pub(crate) const fn can_reuse(&self) -> bool {
        matches!(self.foreign_held_files, ForeignFileCheck::Checked(_))
            && !self.changed_file_holders.is_unknown()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum HolderReport {
    Known(ChangedFileHolders),
    #[default]
    Unknown,
}

impl HolderReport {
    const fn is_unknown(&self) -> bool { matches!(self, Self::Unknown) }

    pub(super) fn collect(
        reservations: &RetainedReservationSet,
        worktree: WorktreeId,
        paths: &HolderPaths,
    ) -> Self {
        if !reservations.has_settled_history(worktree) {
            return Self::Unknown;
        }
        Self::Known(ChangedFileHolders::collect(
            reservations.checkpoint(),
            worktree,
            paths,
        ))
    }
}

enum LocalCoverage<'a> {
    None,
    Active,
    Ended(&'a RecordedAt),
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct ChangedFileHolders {
    files:         Vec<HeldFile>,
    holders:       Vec<FileHolder>,
    released_here: Vec<ReleasedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    from_target:   Vec<ReservationScopePath>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct HeldFile {
    path:            ReservationScopePath,
    reservation_ids: WireOrderedReservationIds,
    held_here:       bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct FileHolder {
    reservation_id: ReservationId,
    holder:         HolderLocation,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct HolderLocation {
    worktree_root: CanonicalWorktreeRoot,
    branch:        HolderBranch,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ReleasedFile {
    path:             ReservationScopePath,
    last_activity_at: RecordedAt,
}

impl ChangedFileHolders {
    /// Match literal Git paths even when HEAD contains the foreign work.
    /// Report target files separately so the script checks them after a local edit.
    fn collect(facts: &ReservationFacts, worktree: WorktreeId, paths: &HolderPaths) -> Self {
        let mut result = Self::default();
        let mut named = HashSet::new();
        for path in &paths.dirty {
            let imported = paths.from_target.contains(path);
            let bytes = path.as_str().as_bytes();
            let mut foreign = Vec::new();
            let mut local = LocalCoverage::None;
            for reservation in facts.iter() {
                if reservation.actor().worktree == worktree {
                    if reservation.scopes().covers_path(bytes) {
                        local = match (local, reservation.lifecycle()) {
                            (LocalCoverage::Active, _) | (_, ReservationLifecycle::Active) => {
                                LocalCoverage::Active
                            },
                            (LocalCoverage::Ended(latest), _) => {
                                LocalCoverage::Ended(latest.max(reservation.last_activity_at()))
                            },
                            (LocalCoverage::None, _) => {
                                LocalCoverage::Ended(reservation.last_activity_at())
                            },
                        };
                    }
                } else if reservation.protects_path_in_worktree(worktree, bytes) {
                    foreign.push(reservation.id());
                    if !imported && named.insert(reservation.id()) {
                        result.holders.push(FileHolder {
                            reservation_id: reservation.id(),
                            holder:         HolderLocation {
                                worktree_root: reservation.worktree_root().clone(),
                                branch:        holder_branch(reservation.head_snapshot()),
                            },
                        });
                    }
                }
            }
            if imported {
                if !foreign.is_empty() || matches!(local, LocalCoverage::Ended(_)) {
                    result.from_target.push(path.clone());
                }
                continue;
            }
            if !foreign.is_empty() {
                result.files.push(HeldFile {
                    path:            path.clone(),
                    reservation_ids: WireOrderedReservationIds::sorted(foreign),
                    held_here:       matches!(local, LocalCoverage::Active),
                });
            } else if let LocalCoverage::Ended(last_activity_at) = local {
                result.released_here.push(ReleasedFile {
                    path:             path.clone(),
                    last_activity_at: last_activity_at.clone(),
                });
            }
        }
        result
            .holders
            .sort_by_cached_key(|entry| entry.reservation_id.wire_ordering_key());
        result
    }
}

/// Check current protection without the commit time filter.
pub(super) fn foreign_held_files(
    probe: &DriftCoverageProbe<'_>,
    paths: &[ReservationScopePath],
) -> Vec<ReservationScopePath> {
    let mut held = paths
        .iter()
        .filter(|path| {
            matches!(
                blocking_coverage(probe, path),
                DriftBlockingCoverage::Foreign(_)
            )
        })
        .cloned()
        .collect();
    ordering::normalize_paths(&mut held);
    held
}

/// `WritesToJudge` separates files by the effect of a failed holder check.
#[derive(Default)]
pub(super) struct WritesToJudge {
    /// Working tree writes and committed files that the selected reservation can acquire.
    pub(super) current:   Vec<ReservationScopePath>,
    /// Committed files outside widening that no reservation put in `current`.
    pub(super) committed: Vec<ReservationScopePath>,
}

/// `writes_to_judge` collects files from all reporting reservations for `judge_writes`.
/// An unresolved file in `current` can cause `DriftFileJudgment::Withheld`.
/// An unresolved file in `committed` can cause `DriftFileJudgment::Recheck`.
pub(super) fn writes_to_judge(
    reservations: &RetainedReservationSet,
    subjects: &ResolvedDriftSubjects,
    changes: &ObservedDriftChanges,
    path_case: PathCase,
    fast_forward: &FastForwardHolders,
) -> WritesToJudge {
    let mut writes = WritesToJudge::default();
    for &id in subjects.reporting.as_slice() {
        let Ok(subject) = reservations.reservation(id) else {
            continue;
        };
        let admission = WideningAdmission::new(reservations, subject, changes, path_case);
        let probe = subject_coverage_probe(reservations, subject, path_case);
        changes.visit_paths(id, |path| {
            let committed = changes.committed_only(id, path);
            if reservation_covers_path(subject, path, path_case) {
                if changes.carries_work(path) && !committed {
                    writes.current.push(path.clone());
                }
                return;
            }
            // A working tree write needs a check even when another holder protects the file.
            let coverage = if committed {
                blocking_coverage(&probe, path)
            } else {
                DriftBlockingCoverage::Unclaimed
            };
            if matches!(&subjects.widening, DriftWideningSelection::Selected(selected) if *selected == id)
                && let WideningPathAdmission::Admitted(file) =
                    admission.admit(path, &coverage, fast_forward)
            {
                writes.current.push(file.into_path());
            } else if committed {
                writes.committed.push(path.clone());
            }
        });
    }
    // The selected reservation checks a file for widening even if a sibling only reports it.
    if !writes.current.is_empty() && !writes.committed.is_empty() {
        let current = writes.current.iter().collect::<HashSet<_>>();
        writes.committed.retain(|path| !current.contains(path));
    }
    writes
}

/// Only a committed path that could widen a subject needs proof of a fast-forward.
pub(super) fn widening_holders(
    reservations: &RetainedReservationSet,
    reporting: &[ReservationId],
    changes: &ObservedDriftChanges,
    path_case: PathCase,
) -> HashSet<ReservationId> {
    let mut holders = HashSet::new();
    let ObservedDriftChanges::Full(full) = changes else {
        return holders;
    };
    if full.head_paths().is_empty() {
        return holders;
    }
    for &id in reporting {
        let Ok(subject) = reservations.reservation(id) else {
            continue;
        };
        let probe = subject_coverage_probe(reservations, subject, path_case);
        let admission = WideningAdmission::new(reservations, subject, changes, path_case);
        for path in full.head_paths() {
            if !changes.committed_only(id, path)
                || reservation_covers_path(subject, path, path_case)
                || !admission.can_widen_at_head()
                || !matches!(
                    blocking_coverage(&probe, path),
                    DriftBlockingCoverage::Unclaimed
                )
            {
                continue;
            }
            holders.extend(admission.other_worktree_holders(path));
        }
    }
    holders
}

/// The first read identifies each foreign holder and supplies history for committed paths.
/// The locked read decides which holders still block the path.
pub(super) struct PreLockForeignPathClassification {
    candidates:        Vec<ForeignPathCandidate>,
    committed_history: CommittedForeignPathHistory,
}

impl PreLockForeignPathClassification {
    pub(super) fn build(
        reservations: &RetainedReservationSet,
        reconciled_reservations: &RetainedReservationSet,
        subject_ids: &[ReservationId],
        changes: &ObservedDriftChanges,
        path_case: PathCase,
    ) -> Result<Self, ReservationReplayError> {
        let mut candidates = Vec::new();
        for reservation_id in subject_ids {
            let reservation = reservations.reservation(*reservation_id)?;
            let drift_coverage_probe = subject_coverage_probe(reservations, reservation, path_case);
            let mut foreign_claims = Vec::new();
            let mut new_extents = Vec::new();
            if let ReservationPhaseHistory::Compared(paths) =
                changes.reservation_phase_history(*reservation_id)
                && !paths.is_empty()
            {
                for holder in reservations.iter() {
                    if holder.actor().worktree == reservation.actor().worktree
                        || holder.is_terminal()
                    {
                        continue;
                    }
                    if matches!(holder.lifecycle(), ReservationLifecycle::Active) {
                        foreign_claims.push(holder);
                    }
                    if let Ok(current) = reconciled_reservations.reservation(holder.id())
                        && current.edit_blocking_status() == EditBlockingStatus::Blocking
                        && let MergeExtent::Protected { scopes, .. } = current.merge_extent()
                        && current.merge_extent() != holder.merge_extent()
                    {
                        new_extents.push((current, scopes));
                    }
                }
            }
            changes.visit_paths(*reservation_id, |path| {
                if reservation_covers_path(reservation, path, path_case) {
                    return;
                }
                let mut holders = match blocking_coverage(&drift_coverage_probe, path) {
                    DriftBlockingCoverage::NoForeignStanding => return,
                    DriftBlockingCoverage::Unclaimed => Vec::new(),
                    DriftBlockingCoverage::Foreign(conflicts) => conflicts
                        .iter()
                        .map(|holder| holder.reservation_id)
                        .collect(),
                };
                // A claim can precede the first recorded extent of a committed file.
                let mut declared = foreign_claims
                    .iter()
                    .filter(|holder| reservation_covers_path(holder, path, path_case))
                    .peekable();
                let mut newly_recorded = new_extents
                    .iter()
                    .filter(|(_, scopes)| {
                        scopes.as_slice().iter().any(|scope| {
                            scope.contains_file_path(path.as_str().as_bytes(), path_case)
                        })
                    })
                    .map(|(holder, _)| holder.id())
                    .peekable();
                if holders.is_empty()
                    && declared.peek().is_none()
                    && newly_recorded.peek().is_none()
                {
                    return;
                }
                let write_origin =
                    ForeignPathWriteOrigin::from_changes(changes, *reservation_id, path);
                let committed = !matches!(write_origin, ForeignPathWriteOrigin::WorkingTree);
                if committed {
                    for holder in declared {
                        if !holders.contains(&holder.id()) {
                            holders.push(holder.id());
                        }
                    }
                }
                let comparison = match changes {
                    ObservedDriftChanges::Cheap(_) => HolderComparison::Path,
                    ObservedDriftChanges::Full(_) => HolderComparison::PathAndHolder {
                        foreign_worktrees: record_foreign_contributors(
                            reservations,
                            reservation.actor().worktree,
                            &mut holders,
                        ),
                    },
                };
                let newly_recorded_holders = if committed {
                    newly_recorded.filter(|id| !holders.contains(id)).collect()
                } else {
                    Vec::new()
                };
                if !holders.is_empty() || !newly_recorded_holders.is_empty() {
                    candidates.push(ForeignPathCandidate {
                        comparison,
                        holders,
                        newly_recorded_holders,
                        reservation_id: *reservation_id,
                        path: path.clone(),
                        write_origin,
                    });
                }
            });
        }
        Ok(Self {
            candidates,
            committed_history: CommittedForeignPathHistory::NotRead,
        })
    }

    pub(super) fn committed_candidates(&self) -> impl Iterator<Item = &ForeignPathCandidate> {
        self.candidates.iter().filter(|candidate| {
            !matches!(candidate.write_origin, ForeignPathWriteOrigin::WorkingTree)
        })
    }

    pub(super) fn requires_history(&self) -> bool {
        self.committed_candidates()
            .any(|candidate| !candidate.holders.is_empty())
    }

    pub(super) fn new_holder_candidates(&self) -> impl Iterator<Item = &ForeignPathCandidate> {
        self.committed_candidates()
            .filter(|candidate| !candidate.newly_recorded_holders.is_empty())
    }

    /// The paths a phase committed into a present foreign holder's scope, by subject.
    pub(super) fn committed_foreign_paths(&self) -> Vec<(ReservationId, ReservationScopePath)> {
        self.committed_candidates()
            .map(|candidate| (candidate.reservation_id, candidate.path.clone()))
            .collect()
    }

    pub(super) fn committed_holders(&self) -> impl Iterator<Item = ReservationId> + '_ {
        self.committed_candidates()
            .flat_map(|candidate| {
                candidate
                    .holders
                    .iter()
                    .chain(&candidate.newly_recorded_holders)
            })
            .copied()
    }

    fn committed_paths_for_holder(
        &self,
        holder: ReservationId,
    ) -> impl Iterator<Item = (ReservationId, &ReservationScopePath)> {
        self.committed_candidates()
            .filter(move |candidate| {
                candidate.holders.contains(&holder)
                    || candidate.newly_recorded_holders.contains(&holder)
            })
            .map(|candidate| (candidate.reservation_id, &candidate.path))
    }

    /// Attach the commits read for [`Self::committed_foreign_paths`].
    pub(super) fn with_committed_history(
        mut self,
        committed_history: CommittedForeignPathHistory,
    ) -> Self {
        self.committed_history = committed_history;
        self
    }

    pub(super) const fn committed_history(&self) -> &CommittedForeignPathHistory {
        &self.committed_history
    }

    /// Skip the second read when the history excludes entry for every reporting phase.
    pub(super) fn inherited_from(
        &self,
        reservations: &RetainedReservationSet,
        holder: ReservationId,
        path: &ReservationScopePath,
    ) -> bool {
        let mut candidates = self
            .committed_paths_for_holder(holder)
            .filter(|(_, candidate)| *candidate == path)
            .peekable();
        candidates.peek().is_some()
            && candidates.all(|(id, _)| {
                reservations.reservation(id).is_ok_and(|subject| {
                    matches!(
                        self.coverage_evidence(subject, path, reservations, holder),
                        ForeignPathAuthorship::Inherited
                            | ForeignPathAuthorship::CoveredIntegration
                    )
                })
            })
    }

    /// Check claim times only for `ForeignPathWriteOrigin::CommittedOnly` with known history.
    /// A working tree change has no commit time, so drift uses the current holders.
    /// Drift also uses the current holders when history is missing.
    fn blocking_coverage(
        &self,
        drift_coverage_probe: &DriftCoverageProbe<'_>,
        subject: &Reservation,
        path: &ReservationScopePath,
    ) -> DriftBlockingCoverage {
        let coverage = blocking_coverage(drift_coverage_probe, path);
        let DriftBlockingCoverage::Foreign(mut conflicts) = coverage else {
            return coverage;
        };
        if let CommittedForeignPathHistory::Read(batch) = &self.committed_history
            && self.candidates.iter().any(|candidate| {
                candidate.reservation_id == subject.id()
                    && candidate.path == *path
                    && !candidate.holders.is_empty()
                    && matches!(
                        candidate.write_origin,
                        ForeignPathWriteOrigin::CommittedOnly
                    )
            })
        {
            provenance::retain_claims_at_write(
                batch,
                subject.id(),
                subject.phase_start_head().as_ref(),
                path,
                &mut conflicts,
            );
        }
        if conflicts.is_empty() {
            DriftBlockingCoverage::NoForeignStanding
        } else {
            DriftBlockingCoverage::Foreign(conflicts)
        }
    }

    /// Evidence for this write, or target-only history that must raise no incident.
    fn coverage_evidence(
        &self,
        subject: &Reservation,
        path: &ReservationScopePath,
        reservations: &RetainedReservationSet,
        holder: ReservationId,
    ) -> ForeignPathAuthorship {
        let Some(candidate) = self
            .candidates
            .iter()
            .find(|candidate| candidate.reservation_id == subject.id() && candidate.path == *path)
        else {
            return ForeignPathAuthorship::Entered(IncursionCoverageEvidence::HistoryUnavailable);
        };
        if matches!(candidate.write_origin, ForeignPathWriteOrigin::WorkingTree) {
            return ForeignPathAuthorship::Entered(IncursionCoverageEvidence::WorkingTreeWrites);
        }
        if matches!(
            candidate.write_origin,
            ForeignPathWriteOrigin::CommittedOnly
        ) {
            match provenance::covered_path_contribution(
                &self.committed_history,
                subject.id(),
                subject.phase_start_head().as_ref(),
                path,
                holder,
            ) {
                CoveredPathContribution::CoveredIntegration => {
                    return ForeignPathAuthorship::CoveredIntegration;
                },
                CoveredPathContribution::EvidenceUnavailable => {
                    return ForeignPathAuthorship::Entered(
                        IncursionCoverageEvidence::HistoryUnavailable,
                    );
                },
                CoveredPathContribution::EnteringWork => {},
            }
        }
        match provenance::path_commit_authorship(
            &self.committed_history,
            subject.id(),
            subject.phase_start_head().as_ref(),
            path,
            reservations,
            holder,
        ) {
            PathCommitAuthorship::NoEnteringCommits
                if matches!(
                    candidate.write_origin,
                    ForeignPathWriteOrigin::CommittedOnly
                ) =>
            {
                ForeignPathAuthorship::Inherited
            },
            PathCommitAuthorship::NoEnteringCommits => {
                ForeignPathAuthorship::Entered(IncursionCoverageEvidence::WorkingTreeWrites)
            },
            PathCommitAuthorship::Entering(commits) => {
                ForeignPathAuthorship::Entered(IncursionCoverageEvidence::KnownEnteringCommits {
                    commits,
                })
            },
            PathCommitAuthorship::HistoryUnavailable => {
                ForeignPathAuthorship::Entered(IncursionCoverageEvidence::HistoryUnavailable)
            },
        }
    }

    /// The covered contribution of a refused run's committed path, using prepared history.
    /// A working-tree write or a missing reporting anchor cannot prove covered integration.
    fn refused_path_contribution(
        &self,
        reservations: &RetainedReservationSet,
        path: &ReservationScopePath,
        holder: ReservationId,
    ) -> CoveredPathContribution {
        let Some(candidate) = self.candidates.iter().find(|candidate| {
            candidate.path == *path
                && matches!(
                    candidate.write_origin,
                    ForeignPathWriteOrigin::CommittedOnly
                )
        }) else {
            return CoveredPathContribution::EvidenceUnavailable;
        };
        let Ok(subject) = reservations.reservation(candidate.reservation_id) else {
            return CoveredPathContribution::EvidenceUnavailable;
        };
        provenance::covered_path_contribution(
            &self.committed_history,
            subject.id(),
            subject.phase_start_head().as_ref(),
            path,
            holder,
        )
    }

    fn holder_standing(
        &self,
        subject: ReservationId,
        path: &ReservationScopePath,
        holder: ReservationId,
        reservations: &RetainedReservationSet,
    ) -> HolderStanding {
        if self.candidates.iter().any(|candidate| {
            candidate.reservation_id == subject
                && candidate.path == *path
                && match &candidate.comparison {
                    HolderComparison::Path => true,
                    HolderComparison::PathAndHolder { foreign_worktrees } => {
                        candidate.holders.contains(&holder)
                            || reservations.reservation(holder).is_ok_and(|current| {
                                foreign_worktrees.contains(&current.actor().worktree)
                            })
                    },
                }
        }) {
            HolderStanding::PresentAtFirstRead
        } else {
            HolderStanding::NewUnderLock
        }
    }
}

/// Containment can change which reservation represents a foreign worktree.
/// Keep the worktree for comparison and each contributor for the history read.
fn record_foreign_contributors(
    reservations: &RetainedReservationSet,
    acting: WorktreeId,
    holders: &mut Vec<ReservationId>,
) -> Vec<WorktreeId> {
    let mut worktrees = Vec::new();
    for &id in holders.iter() {
        if let Ok(holder) = reservations.reservation(id) {
            let worktree = holder.actor().worktree;
            if worktree != acting && !worktrees.contains(&worktree) {
                worktrees.push(worktree);
            }
        }
    }
    if worktrees.is_empty() {
        return worktrees;
    }
    for holder in reservations.iter() {
        if worktrees.contains(&holder.actor().worktree)
            && holder.edit_blocking_status() == EditBlockingStatus::Blocking
            && (holder.merge_extent().retains_protection() || holder.is_plan_shrink())
            && !holders.contains(&holder.id())
        {
            holders.push(holder.id());
        }
    }
    worktrees
}

enum HolderStanding {
    PresentAtFirstRead,
    NewUnderLock,
}

enum ForeignPathAuthorship {
    CoveredIntegration,
    Inherited,
    Entered(IncursionCoverageEvidence),
}

/// One foreign write with its present blockers and durable coverage evidence.
struct IncursionPathObservation {
    path:     ReservationScopePath,
    holders:  Vec<ReservationId>,
    coverage: IncursionCoverageEvidence,
}

#[derive(Default)]
struct DriftEffectBuilder {
    widened_paths:          Vec<UnheldWideningPath>,
    incursions:             Vec<IncursionPathObservation>,
    collision_paths:        Vec<ReservationScopePath>,
    collision_reservations: Vec<ReservationId>,
}

/// Pair every entered path with the holders that block it, in path order.
///
/// Incursion coverage is decided one path at a time, so an observation must carry the
/// holders that actually block each path. A path observed more than once keeps its
/// first holders; a path no holder blocks is not an incursion and is dropped.
fn pair_incursions_with_holders(
    incursions: Vec<IncursionPathObservation>,
) -> Vec<BlockedIncursionPath> {
    let mut blocked_paths: Vec<BlockedIncursionPath> = Vec::new();
    for IncursionPathObservation {
        path,
        holders,
        coverage,
    } in incursions
    {
        if blocked_paths.iter().any(|blocked| blocked.path == path) {
            continue;
        }
        let Ok(holders) = ForeignReservationIdSet::try_from(
            WireOrderedReservationIds::sorted_and_deduplicated(holders).into_vec(),
        ) else {
            continue;
        };
        blocked_paths.push(BlockedIncursionPath {
            path,
            holders,
            coverage,
        });
    }
    blocked_paths.sort_by_cached_key(|blocked| blocked.path.to_string());
    blocked_paths
}

/// Gather blocked paths into one observation per distinct set of blocking holders.
///
/// Each observation becomes its own incident, and an incident is answered as one, so
/// paths held by different reservations are kept apart: answering the overlap with one
/// holder must not silently answer an overlap with another. Groups keep the order their
/// first path arrived in, which is path order.
fn group_blocked_paths_by_holders(
    blocked_paths: Vec<BlockedIncursionPath>,
) -> Vec<BlockedIncursionPathSet> {
    let mut groups: Vec<Vec<BlockedIncursionPath>> = Vec::new();
    for blocked in blocked_paths {
        match groups.iter_mut().find(|group| {
            group
                .first()
                .is_some_and(|first| first.holders == blocked.holders)
        }) {
            Some(group) => group.push(blocked),
            None => groups.push(vec![blocked]),
        }
    }
    groups
        .into_iter()
        .filter_map(|group| BlockedIncursionPathSet::try_from(group).ok())
        .collect()
}

impl DriftEffectBuilder {
    fn add_widening(
        &mut self,
        candidate: Option<UnheldWideningPath>,
        observation: &FingerprintObservation,
    ) {
        if let Some(path) = candidate
            && observation.protection.decide(path.borrow()) == FreePathDecision::Protect
        {
            self.widened_paths.push(path);
        }
    }

    /// Record a new collision or the evidence for entering an existing holder's path.
    fn observe_foreign_path(
        &mut self,
        prior: &PreLockForeignPathClassification,
        reservation: &Reservation,
        path: &ReservationScopePath,
        reservations: &RetainedReservationSet,
        blockers: Vec<ReservationId>,
    ) {
        let mut entered_holders = Vec::new();
        let mut evidence = Vec::new();
        for holder in blockers {
            let ForeignPathAuthorship::Entered(coverage) =
                prior.coverage_evidence(reservation, path, reservations, holder)
            else {
                continue;
            };
            match prior.holder_standing(reservation.id(), path, holder, reservations) {
                HolderStanding::NewUnderLock => {
                    self.collision_paths.push(path.clone());
                    self.collision_reservations.push(holder);
                },
                HolderStanding::PresentAtFirstRead => {
                    entered_holders.push(holder);
                    evidence.push(coverage);
                },
            }
        }
        if let Some(coverage) = evidence.into_iter().reduce(combine_entering_evidence) {
            self.incursions.push(IncursionPathObservation {
                path: path.clone(),
                holders: entered_holders,
                coverage,
            });
        }
    }

    fn finish(
        mut self,
        reservations: &RetainedReservationSet,
        reservation: &Reservation,
        path_case: PathCase,
    ) -> (
        Vec<JournalOperation>,
        ReservationDriftResult,
        WideningAttempt,
    ) {
        let reservation_id = reservation.id();
        ordering::normalize_paths(&mut self.widened_paths);
        ordering::normalize_paths(&mut self.collision_paths);
        let mut operations = Vec::new();
        let mut effects = Vec::new();
        let widening_attempt = if self.widened_paths.is_empty() {
            WideningAttempt::NotNeeded
        } else {
            WideningAttempt::Attributed
        };
        if let Ok(added_scopes) = ReservationScopeAdditionSet::try_from(
            self.widened_paths
                .into_iter()
                .map(|path| ReservationScope {
                    path: path.into_path(),
                    kind: ScopeKind::File,
                })
                .collect::<Vec<_>>(),
        ) {
            match reservations.bind_widened_scopes(reservation, &added_scopes, path_case) {
                WidenScopeBinding::Authorized(authorization) => {
                    operations.push(JournalOperation::Widen {
                        reservation_id,
                        added_scopes: added_scopes.clone(),
                        cause: WidenCause::Drift,
                        authorization,
                        edit_blocking_status: reservation.edit_blocking_status(),
                    });
                    effects.push(DriftEffect::Widened { added_scopes });
                },
                WidenScopeBinding::Blocked(conflicts) => {
                    self.collision_paths.extend(
                        added_scopes
                            .as_slice()
                            .iter()
                            .map(|scope| scope.path.clone()),
                    );
                    self.collision_reservations
                        .extend(conflicts.iter().map(|conflict| conflict.reservation_id));
                    ordering::normalize_paths(&mut self.collision_paths);
                },
            }
        }
        for blocked_paths in
            group_blocked_paths_by_holders(pair_incursions_with_holders(self.incursions))
        {
            let reportable = match reservations.observe_incursion(reservation, &blocked_paths) {
                IncursionObservation::AlreadyAnswered => None,
                IncursionObservation::AlreadyOutstanding {
                    incident_id,
                    blocked_paths,
                } => Some((incident_id, blocked_paths)),
                IncursionObservation::NewlyObserved {
                    incident_id,
                    blocked_paths,
                } => {
                    operations.push(JournalOperation::Incursion {
                        incident_id,
                        reservation_id,
                        blocked_paths: blocked_paths.clone().into(),
                    });
                    Some((incident_id, blocked_paths))
                },
            };
            if let Some((incident_id, blocked_paths)) = reportable {
                effects.push(DriftEffect::Incursion {
                    incident_id,
                    foreign_reservation_ids: blocked_paths.holders(),
                    paths: blocked_paths.paths(),
                    commits: Vec::new(),
                });
            }
        }
        if let (Ok(foreign_reservation_ids), Ok(paths)) = (
            ForeignReservationIdSet::try_from(
                WireOrderedReservationIds::sorted_and_deduplicated(self.collision_reservations)
                    .into_vec(),
            ),
            CollisionPathSet::try_from(self.collision_paths),
        ) {
            effects.push(DriftEffect::Collision {
                foreign_reservation_ids,
                paths,
            });
        }
        let result = DriftEffectSet::try_from(effects).map_or(
            ReservationDriftResult::Unchanged { reservation_id },
            |effects| ReservationDriftResult::Changed {
                reservation_id,
                effects,
            },
        );
        (operations, result, widening_attempt)
    }
}

pub(super) struct DriftTransactionDecision {
    pub(super) operations: Vec<JournalOperation>,
    pub(super) report:     DriftReport,
}

/// Preserve [`IncursionCoverageEvidence::KnownEnteringCommits`] when the per-holder
/// loop in [`DriftEffectBuilder::observe_foreign_path`] regroups decisions for one path.
/// The regrouped incident must retain every entering commit its holders account for.
fn combine_entering_evidence(
    left: IncursionCoverageEvidence,
    right: IncursionCoverageEvidence,
) -> IncursionCoverageEvidence {
    if left == right {
        return left;
    }
    match (left, right) {
        (
            IncursionCoverageEvidence::KnownEnteringCommits { commits: left },
            IncursionCoverageEvidence::KnownEnteringCommits { commits: right },
        ) => IncursionCoverageEvidence::KnownEnteringCommits {
            commits: left.union(right),
        },
        _ => IncursionCoverageEvidence::HistoryUnavailable,
    }
}

pub(super) fn classify_locked(
    reservations: &RetainedReservationSet,
    subjects: &ResolvedDriftSubjects,
    observation: &FingerprintObservation,
    prior: &PreLockForeignPathClassification,
    path_case: PathCase,
    fast_forward_holders: &FastForwardHolders,
    widening_authorization: &DriftWideningAuthorization,
) -> Result<DriftTransactionDecision, ReservationReplayError> {
    let changes = &observation.changes;
    let mut operations = Vec::new();
    let mut results = Vec::new();
    let mut unheld_paths = UnheldPaths::default();
    let mut widening_attempt = WideningAttempt::NotNeeded;
    // `observed` retains pending incidents before they reach the ledger. An incident this pass
    // writes for an earlier reservation must cover later subjects, as a recorded one would:
    // its same-run, same-worktree siblings and another run's first-touch or cover reservation.
    // The ledger cannot hold it until this pass appends. Reporting runs in reservation ID
    // order, so the earliest claim carries the charge.
    let mut observed = Cow::Borrowed(reservations);
    for reservation_id in subjects.reporting.as_slice() {
        if let ReservationPhaseHistory::PhaseStartObjectUnknown(phase_start) =
            changes.reservation_phase_history(*reservation_id)
        {
            results.push(ReservationDriftResult::PhaseStartObjectUnknown {
                reservation_id: *reservation_id,
                phase_start:    phase_start.clone(),
            });
            continue;
        }
        let reservation = reservations.reservation(*reservation_id)?;
        let mut drift_effect_builder = DriftEffectBuilder::default();
        let drift_coverage_probe = subject_coverage_probe(reservations, reservation, path_case);
        let widening_admission =
            WideningAdmission::new(reservations, reservation, changes, path_case);
        changes.visit_paths(*reservation_id, |path| {
            if reservation_covers_path(reservation, path, path_case) {
                return;
            }
            let drift_blocking_coverage =
                prior.blocking_coverage(&drift_coverage_probe, reservation, path);
            match &drift_blocking_coverage {
                DriftBlockingCoverage::NoForeignStanding => {},
                DriftBlockingCoverage::Unclaimed => {
                    let widened_path = unheld_paths.record(
                        widening_admission.admit(
                            path,
                            &drift_blocking_coverage,
                            fast_forward_holders,
                        ),
                        path,
                        *reservation_id,
                        &subjects.widening,
                        widening_authorization,
                    );
                    drift_effect_builder.add_widening(widened_path, observation);
                },
                DriftBlockingCoverage::Foreign(conflicts) => {
                    let blockers = blocking_reservations(
                        conflicts.iter().map(|conflict| conflict.reservation_id),
                        &subjects.widening,
                        *reservation_id,
                    );
                    if blockers.is_empty()
                        || matches!(
                            reservation.source(),
                            ClaimSource::FirstTouch | ClaimSource::Cover { .. }
                        ) && another_run_stands_accused(
                            &observed,
                            subjects.reporting.as_slice(),
                            reservation,
                            path,
                            &blockers,
                        )
                    {
                        return;
                    }
                    drift_effect_builder.observe_foreign_path(
                        prior,
                        reservation,
                        path,
                        reservations,
                        blockers,
                    );
                },
            }
        });
        let (mut subject_operations, result, subject_widening_attempt) =
            drift_effect_builder.finish(&observed, reservation, path_case);
        observed = with_pending_incursions(observed, &subject_operations)?;
        if matches!(subject_widening_attempt, WideningAttempt::Attributed) {
            widening_attempt = WideningAttempt::Attributed;
        }
        operations.append(&mut subject_operations);
        results.push(result);
    }
    let UnheldPaths {
        unattributed,
        unreserved_files,
    } = unheld_paths.normalized();
    let path_attribution = attribute_paths(&subjects.widening, widening_attempt, unattributed);
    Ok(DriftTransactionDecision {
        operations,
        report: DriftReport {
            comparison: observation.comparison,
            path_attribution,
            results,
            scope_acquisition: DriftScopeAcquisition::Permitted,
            file_judgment: DriftFileJudgment::Clear,
            unreserved_files,
        },
    })
}

/// The unclaimed paths of all subjects that widen no reservation.
#[derive(Default)]
struct UnheldPaths {
    /// Paths that several reservations could take.
    unattributed:     Vec<ReservationScopePath>,
    /// Files that a commit before `HEAD` changed and no open reservation declares.
    unreserved_files: Vec<ReservationScopePath>,
}

impl UnheldPaths {
    /// Record one unclaimed path, or return it when it widens `subject`.
    fn record(
        &mut self,
        admission: WideningPathAdmission,
        path: &ReservationScopePath,
        subject: ReservationId,
        widening: &DriftWideningSelection,
        authorization: &DriftWideningAuthorization,
    ) -> Option<UnheldWideningPath> {
        let admitted_path = match admission {
            WideningPathAdmission::Admitted(admitted_path) => admitted_path,
            WideningPathAdmission::CommittedEarlier => {
                self.unreserved_files.push(path.clone());
                return None;
            },
            WideningPathAdmission::Excluded => return None,
        };
        if matches!(authorization, DriftWideningAuthorization::Withheld) {
            return None;
        }
        match widening {
            DriftWideningSelection::Selected(selected) if *selected == subject => {
                if let DriftWideningAuthorization::ExcludePendingRecheck(excluded) = authorization
                    && excluded.contains(path)
                {
                    return None;
                }
                Some(admitted_path)
            },
            DriftWideningSelection::Ambiguous(_) => {
                self.unattributed.push(path.clone());
                None
            },
            DriftWideningSelection::NotNeeded | DriftWideningSelection::Selected(_) => None,
        }
    }

    fn normalized(mut self) -> Self {
        ordering::normalize_paths(&mut self.unattributed);
        ordering::normalize_paths(&mut self.unreserved_files);
        self
    }
}

/// Add the new incidents of one subject. Without an incident, keep `observed` and copy nothing.
fn with_pending_incursions<'committed>(
    observed: Cow<'committed, RetainedReservationSet>,
    operations: &[JournalOperation],
) -> Result<Cow<'committed, RetainedReservationSet>, ReservationReplayError> {
    if operations
        .iter()
        .any(|operation| matches!(operation, JournalOperation::Incursion { .. }))
    {
        observed.with_pending_incursions(operations).map(Cow::Owned)
    } else {
        Ok(observed)
    }
}

/// Conflicting reservations that block `reservation_id`, excluding the acting widening
/// reservation unless it is the subject itself.
fn blocking_reservations(
    conflicting: impl Iterator<Item = ReservationId>,
    widening: &DriftWideningSelection,
    reservation_id: ReservationId,
) -> Vec<ReservationId> {
    conflicting
        .filter(|blocker| match widening {
            DriftWideningSelection::Selected(acting_reservation_id) => {
                *acting_reservation_id != *blocker || *acting_reservation_id == reservation_id
            },
            DriftWideningSelection::NotNeeded | DriftWideningSelection::Ambiguous(_) => true,
        })
        .collect()
}

/// What a refused second run's observed writes entered in the worktree it stands in.
pub(super) enum RefusedRunPathEntry {
    /// No holder protects any path this observation attributed to the refused run.
    NoHolderEntered,
    /// The refused run's observed writes entered paths these holders already protect.
    HoldersEntered(Box<DriftPathAttributionOutcome>),
}

/// Attribute a refused run's observed writes to every holder whose scopes they entered.
///
/// The refusal withholds acquisition, so this asks the acquisition question's *other* half
/// without taking anything: which holders would have blocked a first touch of these paths.
/// The predicate is [`crate::reservation::ReservationFacts::conflicts_for_first_touch`], the
/// same one [`crate::verb::claim::acquire_first_touch`] asks under its own lock, so the
/// reported shape matches an unrefused post-write detection exactly — minus the reservation,
/// which is what was refused.
///
/// The incumbent occupying this worktree is a holder like any other here. Subject
/// classification cannot report that entry: the incumbent is its own subject, and a
/// reservation never enters its own scopes.
///
/// Only paths this invocation can attribute to the refused run are asked about, which is what
/// [`ObservedDriftChanges::acting_run_attributable_paths`] names. A reporting subject's
/// committed range runs from that subject's own phase start, so the incumbent's earlier
/// commits sit inside it the moment the refused run commits onto the same branch: asking about
/// that range reported the incumbent's own writes back to the refused run as an incursion it
/// had committed, and stopped it on them.
pub(super) fn attribute_refused_run_entry(
    reservations: &RetainedReservationSet,
    changes: &ObservedDriftChanges,
    prior: &PreLockForeignPathClassification,
    refused: IssuingWorktreeRun,
    path_case: PathCase,
) -> RefusedRunPathEntry {
    let observed_paths = changes
        .acting_run_attributable_paths()
        .into_iter()
        .filter(|path| changes.carries_work(path))
        .collect::<Vec<_>>();
    let Ok(candidate) = ReservationScopeSet::try_from(
        observed_paths
            .iter()
            .map(|path| ReservationScope {
                path: path.clone(),
                kind: ScopeKind::File,
            })
            .collect::<Vec<_>>(),
    ) else {
        return RefusedRunPathEntry::NoHolderEntered;
    };
    let conflicts = reservations
        .conflicts_for_first_touch(
            &candidate,
            refused.coordination_run_id,
            refused.worktree_id,
            path_case,
        )
        .into_iter()
        .filter_map(|conflict| {
            let reservation_id = conflict.reservation_id;
            conflict.retain_overlap(|held| {
                observed_paths.iter().any(|path| {
                    let entered_scope = ReservationScope {
                        path: path.clone(),
                        kind: ScopeKind::File,
                    };
                    held.overlaps(&entered_scope, path_case)
                        && !matches!(
                            prior.refused_path_contribution(reservations, path, reservation_id),
                            CoveredPathContribution::CoveredIntegration
                        )
                })
            })
        })
        .collect::<Vec<_>>();
    let entered = observed_paths
        .into_iter()
        .filter(|path| {
            let entered_scope = ReservationScope {
                path: path.clone(),
                kind: ScopeKind::File,
            };
            conflicts.iter().any(|conflict| {
                !matches!(
                    prior.refused_path_contribution(reservations, path, conflict.reservation_id),
                    CoveredPathContribution::CoveredIntegration
                ) && conflict
                    .overlapping_scopes
                    .as_slice()
                    .iter()
                    .any(|held| held.overlaps(&entered_scope, path_case))
            })
        })
        .collect::<Vec<_>>();
    UnattributedDriftPathSet::try_from(entered).map_or(
        RefusedRunPathEntry::NoHolderEntered,
        |paths| {
            RefusedRunPathEntry::HoldersEntered(Box::new(
                DriftPathAttributionOutcome::IncursionDetected {
                    paths,
                    conflicts,
                    protection: PostWriteFreePathProtection::NotAcquired,
                },
            ))
        },
    )
}

/// Name who the widening belongs to, or why nobody could be named.
fn attribute_paths(
    widening: &DriftWideningSelection,
    attempt: WideningAttempt,
    unattributed_paths: Vec<ReservationScopePath>,
) -> DriftPathAttributionOutcome {
    match (widening, attempt) {
        (DriftWideningSelection::Selected(reservation_id), WideningAttempt::Attributed) => {
            DriftPathAttributionOutcome::Attributed {
                reservation_id: *reservation_id,
            }
        },
        (DriftWideningSelection::Ambiguous(candidates), _) => {
            UnattributedDriftPathSet::try_from(unattributed_paths).map_or(
                DriftPathAttributionOutcome::NotNeeded,
                |paths| DriftPathAttributionOutcome::Ambiguous {
                    candidates: candidates.clone(),
                    paths,
                },
            )
        },
        (DriftWideningSelection::NotNeeded, _)
        | (DriftWideningSelection::Selected(_), WideningAttempt::NotNeeded) => {
            DriftPathAttributionOutcome::NotNeeded
        },
    }
}

/// Whether another run's reservation reported in this pass already stands accused of
/// entering `path` against every one of `blockers`.
///
/// Post-commit drift reports every active reservation in the worktree, whatever its run.
/// A first touch by an unidentified editor claims under a run of its own, and a cover is
/// made by reconciliation rather than by an edit, so either can hold in its phase range a
/// path that another run's reservation in the same worktree already answers for. Charging
/// it again would open a second incident for the one entered path. Incidents of the
/// subject's own run and worktree are left to
/// [`RetainedReservationSet::observe_incursion`], which reports under them.
fn another_run_stands_accused(
    reservations: &RetainedReservationSet,
    reporting: &[ReservationId],
    subject: &Reservation,
    path: &ReservationScopePath,
    blockers: &[ReservationId],
) -> bool {
    let (worktree, run) = (subject.actor().worktree, subject.actor().run);
    reservations
        .outstanding_incursion_incidents()
        .any(|incident| {
            reporting.contains(&incident.reservation_id())
                && reservations
                    .reservation(incident.reservation_id())
                    .is_ok_and(|charged| !charged.actor().has_coordination_identity(worktree, run))
                && incident
                    .blocked_paths()
                    .holders_of(path)
                    .is_some_and(|recorded| {
                        blockers
                            .iter()
                            .all(|blocker| recorded.as_slice().contains(blocker))
                    })
        })
}

fn subject_coverage_probe<'reservations>(
    reservations: &'reservations RetainedReservationSet,
    subject: &Reservation,
    path_case: PathCase,
) -> DriftCoverageProbe<'reservations> {
    reservations.drift_coverage_probe(subject.actor().worktree, subject.actor().run, path_case)
}

pub(super) fn reservation_covers_path(
    reservation: &Reservation,
    path: &ReservationScopePath,
    path_case: PathCase,
) -> bool {
    let candidate = ReservationScope {
        path: path.clone(),
        kind: ScopeKind::File,
    };
    reservation
        .declared_race_scopes()
        .as_slice()
        .iter()
        .any(|scope| scope.contains(&candidate, path_case))
}

/// Ask the ledger which holders currently block this path.
fn blocking_coverage(
    drift_coverage_probe: &DriftCoverageProbe<'_>,
    path: &ReservationScopePath,
) -> DriftBlockingCoverage {
    let Ok(candidate) = ReservationScopeSet::try_from(vec![ReservationScope {
        path: path.clone(),
        kind: ScopeKind::File,
    }]) else {
        return DriftBlockingCoverage::Unclaimed;
    };
    drift_coverage_probe.coverage(&candidate)
}

#[cfg(test)]
mod tests {
    use super::IncursionPathObservation;
    use super::pair_incursions_with_holders;
    use crate::ids::ReservationId;
    use crate::ledger::IncursionCoverageEvidence;

    const FIRST_HOLDER: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a22";
    const SECOND_HOLDER: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a24";

    /// Every entered path keeps the holders that block it, and only those.
    ///
    /// Reporting paths under the union of their holders forced one incident to carry
    /// holders no single path exhibited, which stopped an answered path from matching
    /// its own answer as soon as an unrelated path added a holder.
    #[test]
    fn each_path_keeps_its_own_holders_in_path_order() -> Result<(), Box<dyn std::error::Error>> {
        let first = FIRST_HOLDER.parse::<ReservationId>()?;
        let second = SECOND_HOLDER.parse::<ReservationId>()?;
        let blocked = pair_incursions_with_holders(vec![
            IncursionPathObservation {
                path:     "src/other.rs".parse()?,
                holders:  vec![second, first, second],
                coverage: IncursionCoverageEvidence::HistoryUnavailable,
            },
            IncursionPathObservation {
                path:     "src/lib.rs".parse()?,
                holders:  vec![first],
                coverage: IncursionCoverageEvidence::WorkingTreeWrites,
            },
        ]);

        let reported = blocked
            .iter()
            .map(|blocked| {
                (
                    blocked.path.to_string(),
                    blocked
                        .holders
                        .as_slice()
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            reported,
            vec![
                ("src/lib.rs".to_owned(), vec![FIRST_HOLDER.to_owned()]),
                (
                    "src/other.rs".to_owned(),
                    vec![FIRST_HOLDER.to_owned(), SECOND_HOLDER.to_owned()]
                ),
            ],
            "paths are ordered regardless of entry order, and holders are ordered and distinct"
        );
        Ok(())
    }

    /// A path with no blocking holder is not an incursion, and a repeated path is one.
    #[test]
    fn unblocked_and_repeated_paths_collapse() -> Result<(), Box<dyn std::error::Error>> {
        let first = FIRST_HOLDER.parse::<ReservationId>()?;
        let second = SECOND_HOLDER.parse::<ReservationId>()?;
        let blocked = pair_incursions_with_holders(vec![
            IncursionPathObservation {
                path:     "src/lib.rs".parse()?,
                holders:  vec![first],
                coverage: IncursionCoverageEvidence::WorkingTreeWrites,
            },
            IncursionPathObservation {
                path:     "src/lib.rs".parse()?,
                holders:  vec![second],
                coverage: IncursionCoverageEvidence::HistoryUnavailable,
            },
            IncursionPathObservation {
                path:     "src/free.rs".parse()?,
                holders:  Vec::new(),
                coverage: IncursionCoverageEvidence::WorkingTreeWrites,
            },
        ]);

        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].path.to_string(), "src/lib.rs");
        assert_eq!(blocked[0].holders.as_slice(), [first]);
        assert_eq!(
            blocked[0].coverage,
            IncursionCoverageEvidence::WorkingTreeWrites,
            "a repeated path retains the original write evidence with its holders"
        );
        Ok(())
    }
}
