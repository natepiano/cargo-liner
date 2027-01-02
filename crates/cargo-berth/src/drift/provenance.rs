//! The commits behind the paths a phase committed into a foreign holder's scope.
//!
//! Drift reads history before the ledger lock. The report uses it without another Git read.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::thread;
use std::thread::Scope;

use super::classification::PreLockForeignPathClassification;
use super::git_output;
use super::git_output::DriftFingerprintError;
use super::git_output::IncursionAttributionActivity;
use super::git_output::IncursionAttributionAnchorState;
use super::git_output::IncursionPathCommit;
use super::holder_authorship::CommitEntryRule;
use super::holder_authorship::HolderAuthorship;
use super::holder_authorship::PathReceipt;
use super::identity::DriftActingIdentity;
use super::observation::FullPhaseHistoryObservation;
use super::observation::FullPhaseStartChanges;
use super::observation::ObservedDriftChanges;
use super::observation::ReservationPhaseHistory;
use super::ordering;
use super::report::DriftEffect;
use super::report::DriftReport;
use super::report::IncursionCommit;
use super::report::IncursionCommitOrigin;
use super::report::ReservationDriftResult;
use super::writes;
use super::writes::HeadResolution;
use super::writes::PhaseCommitOrigin;
use crate::edge::JudgedTargetTip;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::FirstParentChain;
use crate::git::HeadArrival;
use crate::git::HolderTipPaths;
use crate::git::LocalTargetUpstream;
use crate::git::LogKind;
use crate::git::LogReason;
use crate::git::PathLogHistory;
use crate::git::PathLogRange;
use crate::git::PhaseStartTargetFirstParentHistories;
use crate::git::ScopedPatchTargetHistory;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::ClaimSource;
use crate::ledger::EnteringCommitSet;
use crate::ledger::IncursionPathSet;
use crate::ledger::IntegrationTarget;
use crate::reservation::ReservationConflict;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedProtectedTip;
use crate::reservation::RetainedReservationSet;
use crate::verb::claim;

/// Open holders whose claim branches contain the received HEAD on their first-parent lines.
pub(super) struct FastForwardHolders(HashSet<ReservationId>);

impl FastForwardHolders {
    pub(super) fn contains(&self, id: ReservationId) -> bool { self.0.contains(&id) }
}

/// Read the live claim branches. The first drift can precede the first extent record.
pub(super) fn holders_of_head(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    changes: &ObservedDriftChanges,
    candidates: HashSet<ReservationId>,
) -> FastForwardHolders {
    let mut proven = HashSet::new();
    let ObservedDriftChanges::Full(full) = changes else {
        return FastForwardHolders(proven);
    };
    let FullPhaseHistoryObservation::Anchored {
        target, ancestry, ..
    } = full.phase_history()
    else {
        return FastForwardHolders(proven);
    };
    let root = repository.repository_root();
    if candidates.is_empty() || matches!(HeadArrival::read(root, target), HeadArrival::Unproven) {
        return FastForwardHolders(proven);
    }
    let mut tips: HashMap<GitObjectId, Vec<ReservationId>> = HashMap::new();
    for id in candidates {
        let Ok(holder) = reservations.reservation(id) else {
            continue;
        };
        let ClaimHeadSnapshot::Branch { full_ref, .. } = holder.head_snapshot() else {
            continue;
        };
        if let Ok(Some(tip)) =
            claim::reference_tip_from_files(repository.common_directory(), full_ref.as_str())
        {
            tips.entry(tip).or_default().push(id);
        }
    }
    let intervals = tips.keys().map(|tip| (target, tip)).collect::<Vec<_>>();
    let chains = ancestry.holder_first_parent_chains(root, &intervals);
    for ((start, tip), chain) in intervals.into_iter().zip(chains) {
        if (start == tip || chain.contains(tip))
            && let Some(ids) = tips.get(tip)
        {
            proven.extend(ids);
        }
    }
    FastForwardHolders(proven)
}

#[derive(Clone)]
struct IncursionAttributionSubjectAnchor {
    object_id: GitObjectId,
    state:     IncursionAttributionAnchorState,
}

/// Drift uses `PathLogHistory::Simplified` for `ForeignPathCandidate::holders`.
/// It uses `PathLogHistory::AllParents` for `ForeignPathCandidate::newly_recorded_holders`.
/// The logs stay separate because a log with more paths can list more commits for one path.
#[derive(Default)]
pub(super) struct HolderLogs<T> {
    pub(super) known:          T,
    pub(super) newly_recorded: T,
}

impl<T> HolderLogs<T> {
    pub(super) const fn get(&self, path_log_history: PathLogHistory) -> &T {
        match path_log_history {
            PathLogHistory::Simplified => &self.known,
            PathLogHistory::AllParents => &self.newly_recorded,
        }
    }
}

#[derive(Default)]
struct HolderLogRequest {
    paths:    Vec<ReservationScopePath>,
    starts:   Vec<GitObjectId>,
    boundary: PathLogRange,
}

impl HolderLogRequest {
    fn add(&mut self, path: &ReservationScopePath, start: &GitObjectId) {
        self.paths.push(path.clone());
        if !self.starts.contains(start) {
            self.starts.push(start.clone());
        }
    }

    fn prepare(
        &mut self,
        ancestry: &PhaseStartTargetFirstParentHistories,
        anchors: &[IncursionAttributionSubjectAnchor],
    ) {
        if self.paths.is_empty() {
            return;
        }
        ordering::normalize_paths(&mut self.paths);
        let selected = anchors
            .iter()
            .filter(|anchor| self.starts.contains(&anchor.object_id))
            .cloned()
            .collect::<Vec<_>>();
        if !selected
            .iter()
            .any(|anchor| anchor.state == IncursionAttributionAnchorState::UsableAncestor)
        {
            self.paths.clear();
            return;
        }
        self.boundary = attribution_boundary(ancestry, &selected);
    }

    fn read(
        &self,
        root: &Path,
        target: &GitObjectId,
        path_log_history: PathLogHistory,
        reason: LogReason,
    ) -> Result<HolderPathLog, DriftFingerprintError> {
        if self.paths.is_empty() {
            return Ok(HolderPathLog::default());
        }
        let log = git_output::completed_git_output(git::incursion_path_log(
            root,
            target,
            &self.boundary,
            &self.paths,
            path_log_history,
            LogKind::HolderIncursions,
            reason,
        ))?;
        let commits = git_output::parse_incursion_path_log(&log.output.stdout)
            .map_err(|error| error.output_at(&log.source))?;
        Ok(HolderPathLog {
            commits,
            ..HolderPathLog::default()
        })
    }
}

struct IncursionAttributionSubjects {
    reason:  LogReason,
    target:  GitObjectId,
    anchors: Vec<IncursionAttributionSubjectAnchor>,
    logs:    HolderLogs<HolderLogRequest>,
    covers:  CoveredIntegrationAnchors,
}

#[derive(Default)]
pub(super) struct HolderPathLog {
    pub(super) commits: Vec<IncursionPathCommit>,
    unavailable_paths:  Vec<ReservationScopePath>,
}

impl HolderPathLog {
    fn for_path<'a>(
        &'a self,
        anchor: &IncursionAnchorAttribution,
        path: &ReservationScopePath,
    ) -> impl Iterator<Item = &'a IncursionPathCommit> {
        self.commits.iter().filter(move |commit| {
            anchor.range_commits.contains(&commit.commit) && commit.paths.contains(path)
        })
    }
}

pub(super) struct IncursionAnchorAttribution {
    pub(super) phase_chain:   FirstParentChain,
    state:                    IncursionAttributionAnchorState,
    range_commits:            HashSet<GitObjectId>,
    /// Range commits of a checkpointed reservation: a sibling in the subject's worktree, or
    /// another worktree whose complete work the merge at `HEAD` received.
    pub(super) finished_work: HashSet<GitObjectId>,
}

/// The commits behind every path a phase committed into a foreign holder's scope.
///
/// Drift reads `HolderLogs` before the ledger lock.
/// Classification and reporting share these logs, the anchor ranges and `origin_membership` for
/// each target.
pub(super) struct IncursionAttributionBatch {
    anchors:             HashMap<GitObjectId, IncursionAnchorAttribution>,
    pub(super) logs:     HolderLogs<HolderPathLog>,
    origin_targets:      HashMap<ReservationId, IntegrationTarget>,
    origin_membership:   BTreeMap<IntegrationTarget, IncursionCommitOriginMembership>,
    covered_integration: CoveredIntegrationHistory,
    authorship:          HolderAuthorship,
}

enum HolderPathHistory<'a> {
    Available {
        rule: CommitEntryRule,
        log:  &'a HolderPathLog,
    },
    Unavailable,
}

impl IncursionAttributionBatch {
    fn holder_path_history(
        &self,
        reservation_id: ReservationId,
        holder: ReservationId,
        path: &ReservationScopePath,
    ) -> HolderPathHistory<'_> {
        let rule = self.authorship.entry_rule(reservation_id, holder, path);
        let log = self.logs.get(rule.path_log_history());
        if log.unavailable_paths.contains(path) {
            HolderPathHistory::Unavailable
        } else {
            HolderPathHistory::Available { rule, log }
        }
    }

    fn path_commits_outside_target<'a>(
        &self,
        log: &'a HolderPathLog,
        anchor: &IncursionAnchorAttribution,
        reservation_id: ReservationId,
        path: &ReservationScopePath,
    ) -> Vec<&'a IncursionPathCommit> {
        log.for_path(anchor, path)
            .filter(|commit| {
                origin_for_commit(self, reservation_id, &commit.commit)
                    != IncursionCommitOrigin::AlreadyOnTrunk
            })
            .collect()
    }

    /// Except for `ClaimSource::Cover`, one tip must prove all commits and the file version for
    /// `PathReceipt`.
    fn record_new_holder_receipts(
        &mut self,
        root: &Path,
        head: &GitObjectId,
        reservations: &RetainedReservationSet,
        classification: &PreLockForeignPathClassification,
    ) {
        let mut paths_by_tip = HashMap::new();
        let mut pending = Vec::new();
        for candidate in classification.new_holder_candidates() {
            let subject = candidate.reservation_id;
            let Ok(reservation) = reservations.reservation(subject) else {
                continue;
            };
            let Some(anchor) = self.anchors.get(reservation.phase_start_head().as_ref()) else {
                continue;
            };
            let path = &candidate.path;
            let commits =
                self.path_commits_outside_target(&self.logs.newly_recorded, anchor, subject, path);
            let mut eligible = Vec::new();
            for &holder in &candidate.newly_recorded_holders {
                for (tip, chain) in self.authorship.current_tips(holder) {
                    if !commits.is_empty()
                        && commits.iter().all(|commit| {
                            self.authorship.received_from(
                                PathLogHistory::AllParents,
                                &anchor.phase_chain,
                                holder,
                                chain,
                                &commit.commit,
                                path,
                            )
                        })
                    {
                        paths_by_tip
                            .entry((holder, tip))
                            .or_insert_with(|| HolderTipPaths {
                                chain,
                                paths: HashSet::new(),
                            })
                            .paths
                            .insert(path);
                        eligible.push((holder, tip));
                    }
                }
            }
            pending.push((candidate, eligible));
        }
        let matching = git::matching_holder_paths(root, head, paths_by_tip);
        let mut receipts = HashMap::<_, HashMap<_, _>>::new();
        for (candidate, eligible) in pending {
            let received_from = eligible
                .into_iter()
                .filter_map(|(holder, tip)| {
                    matching
                        .contains(&(holder, tip, &candidate.path))
                        .then_some(holder)
                })
                .collect();
            receipts
                .entry(candidate.reservation_id)
                .or_default()
                .insert(
                    candidate.path.clone(),
                    PathReceipt {
                        first_holders: candidate.holders.clone(),
                        received_from,
                    },
                );
        }
        self.authorship.new_holder_receipts = receipts;
    }

    pub(super) fn needs_holder_reflog(
        &self,
        reservations: &RetainedReservationSet,
        classification: &PreLockForeignPathClassification,
        holder: ReservationId,
        chain: &FirstParentChain,
    ) -> bool {
        classification
            .committed_candidates()
            .filter(|candidate| candidate.holders.contains(&holder))
            .any(|candidate| {
                let subject = candidate.reservation_id;
                let path = &candidate.path;
                let Ok(reservation) = reservations.reservation(subject) else {
                    return false;
                };
                let Some(anchor) = self.anchors.get(reservation.phase_start_head().as_ref()) else {
                    return false;
                };
                self.logs.known.for_path(anchor, path).any(|commit| {
                    anchor.phase_chain.excludes(&commit.commit) && !chain.contains(&commit.commit)
                })
            })
    }

    fn select_phase_commits(
        &mut self,
        ancestry: &PhaseStartTargetFirstParentHistories,
        full_changes: &FullPhaseStartChanges,
    ) {
        for (phase_start, anchor) in &mut self.anchors {
            if let ScopedPatchTargetHistory::ProvenFirstParentInterval { commits } =
                ancestry.after_phase_start(phase_start)
            {
                anchor.phase_chain = FirstParentChain::Known(commits.iter().cloned().collect());
            }
            anchor.range_commits.retain(|commit| {
                match full_changes.commit_origin(phase_start, commit) {
                    PhaseCommitOrigin::UnitWritten | PhaseCommitOrigin::Unclassified => true,
                    PhaseCommitOrigin::ReceivedFromMergeBranch => false,
                }
            });
        }
    }

    fn prepare_logs<'a>(
        &mut self,
        repository: &git::RepositorySnapshot,
        ancestry: &'a PhaseStartTargetFirstParentHistories,
        subjects: &'a IncursionAttributionSubjects,
    ) -> HolderLogs<HeadResolution<'a>> {
        let anchors = &self.anchors;
        let prepare = |log: &mut HolderPathLog, request: &HolderLogRequest| {
            if request.paths.is_empty() || !log.unavailable_paths.is_empty() {
                return HeadResolution::NoMerge;
            }
            let in_range = |id: &GitObjectId| {
                request.starts.iter().any(|start| {
                    anchors
                        .get(start)
                        .is_some_and(|anchor| anchor.range_commits.contains(id))
                })
            };
            let mut resolution = if in_range(&subjects.target) {
                writes::include_head_resolution(
                    repository,
                    ancestry,
                    &subjects.target,
                    &request.paths,
                    &mut log.commits,
                )
            } else {
                HeadResolution::NoMerge
            };
            if let HeadResolution::DiffUnavailable { unnamed_paths, .. } = &mut resolution {
                log.unavailable_paths = std::mem::take(unnamed_paths);
            }
            for commit in &mut log.commits {
                if in_range(&commit.commit) {
                    commit.paths = writes::written_paths(repository, ancestry, commit);
                }
            }
            resolution
        };
        HolderLogs {
            known:          prepare(&mut self.logs.known, &subjects.logs.known),
            newly_recorded: prepare(&mut self.logs.newly_recorded, &subjects.logs.newly_recorded),
        }
    }

    /// Classify commit membership once per target when a phase has usable history.
    fn observe_origin_membership(
        &mut self,
        repository: &git::RepositorySnapshot,
        observed_tip: &GitObjectId,
        distinct_targets: BTreeMap<IntegrationTarget, JudgedTargetTip>,
    ) {
        if self
            .anchors
            .values()
            .any(|anchor| anchor.state == IncursionAttributionAnchorState::UsableAncestor)
        {
            self.origin_membership = distinct_targets
                .into_iter()
                .map(|(target, observation)| {
                    let membership = IncursionCommitOriginMembership::observe(
                        repository,
                        &observation,
                        observed_tip,
                        &target,
                        &self.anchors,
                    );
                    (target, membership)
                })
                .collect();
        }
    }
}

/// Record, on each anchor, the range commits that released siblings checkpointed.
///
/// Two reservations can claim at one head in one worktree. When one of them checkpoints
/// and releases, its commits stay inside the other's `phase_start..HEAD` range, but they
/// are the released reservation's work, not the other's. Each released reservation's
/// interval is its own `phase_start..protected_tip`, read only when that tip is inside a
/// subject's range. One history walk reads the intervals of all released reservations.
fn record_released_sibling_checkpoints(
    repository_root: &Path,
    reservations: &RetainedReservationSet,
    committed_foreign_paths: &[(ReservationId, ReservationScopePath)],
    anchors: &mut HashMap<GitObjectId, IncursionAnchorAttribution>,
) -> Result<(), DriftFingerprintError> {
    let subject_ids = committed_foreign_paths
        .iter()
        .map(|(reservation_id, _)| *reservation_id)
        .collect::<HashSet<_>>();
    let worktrees = subject_ids
        .iter()
        .filter_map(|reservation_id| reservations.reservation(*reservation_id).ok())
        .map(|subject| subject.actor().worktree)
        .collect::<HashSet<_>>();
    let mut intervals = Vec::new();
    for sibling in reservations.iter() {
        if subject_ids.contains(&sibling.id())
            || matches!(sibling.lifecycle(), ReservationLifecycle::Active)
            || !worktrees.contains(&sibling.actor().worktree)
        {
            continue;
        }
        let RetainedProtectedTip::Retained(tip) = sibling.protected_checkpoint() else {
            continue;
        };
        if anchors
            .values()
            .any(|anchor| anchor.range_commits.contains(tip.as_ref()))
        {
            intervals.push((sibling.phase_start_head().as_ref(), tip.as_ref()));
        }
    }
    let checkpointed = git::commits_in_intervals(repository_root, &intervals).map_err(
        DriftFingerprintError::query_at("read commit history", repository_root),
    )?;
    record_finished_work(&checkpointed, anchors);
    Ok(())
}

/// Record, on each anchor, the finished work of other worktrees that the merge at `HEAD` received.
///
/// A checkpoint fixes the work of its reservation, so the unit that merges that work did not write
/// it. `entering_reservations` of the trunk gate finds the protected tip in the merge, also after a
/// later tip replaced it. The gate still applies each order of that reservation whose predecessor
/// is not yet on the ordering target.
/// `PhaseStartTargetFirstParentHistories::finished_work_in_target_merge` gives the commits from
/// the parent graph that the observation already read.
fn record_received_finished_work(
    reservations: &RetainedReservationSet,
    ancestry: &PhaseStartTargetFirstParentHistories,
    anchors: &mut HashMap<GitObjectId, IncursionAnchorAttribution>,
) {
    for reservation in reservations.iter() {
        let ReservationLifecycle::Outstanding { protected_tip } = reservation.lifecycle() else {
            continue;
        };
        let finished = ancestry.finished_work_in_target_merge(
            reservation.phase_start_head().as_ref(),
            protected_tip.as_ref(),
        );
        record_finished_work(&finished, anchors);
    }
}

/// Add the `finished` commits in `range_commits` of each anchor to its `finished_work`.
fn record_finished_work(
    finished: &HashSet<GitObjectId>,
    anchors: &mut HashMap<GitObjectId, IncursionAnchorAttribution>,
) {
    for anchor in anchors.values_mut() {
        anchor
            .finished_work
            .extend(finished.intersection(&anchor.range_commits).cloned());
    }
}

/// Whether the pre-lock pass could read committed foreign-path history.
pub(super) enum CommittedForeignPathHistory {
    /// Classification has not yet requested history.
    NotRead,
    /// The observation contains no committed foreign paths to inspect.
    NoCommittedPaths,
    /// Required history could not be read.
    Unavailable,
    Read(Box<IncursionAttributionBatch>),
}

/// Authorship of one path inside the reservation's committed range.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) enum PathCommitAuthorship {
    NoEnteringCommits,
    Entering(EnteringCommitSet),
    HistoryUnavailable,
}

/// Whether committed work is affirmatively carried by this particular cover.
pub(super) enum CoveredPathContribution {
    CoveredIntegration,
    EnteringWork,
    EvidenceUnavailable,
}

/// Cover tips resolved through the operation's existing object reader.
#[derive(Default)]
struct CoveredIntegrationAnchors {
    holders: HashMap<ReservationId, CoveredBranchAnchor>,
}

enum CoveredBranchAnchor {
    Resolved(GitObjectId),
    Unavailable,
}

/// For covers targeting this checkout, commits the covered branch does not contain.
#[derive(Default)]
struct CoveredIntegrationHistory {
    holders: HashMap<ReservationId, CoveredBranchContribution>,
}

enum CoveredBranchContribution {
    Known {
        outside_branch: HashSet<GitObjectId>,
    },
    Unavailable,
}

impl CoveredIntegrationAnchors {
    fn observe(
        repository: &git::RepositorySnapshot,
        reservations: &RetainedReservationSet,
        snapshot: &RepositorySnapshot,
    ) -> Self {
        let Ok(worktree_registry) = crate::worktree::WorktreeRegistry::read(repository) else {
            return Self::default();
        };
        let mut tips = BTreeMap::new();
        let mut holders = HashMap::new();
        for holder in reservations.iter() {
            let ClaimSource::Cover { covered_branch } = holder.source() else {
                continue;
            };
            let target = snapshot.recorded_target(holder.id());
            if worktree_registry
                .context_for_branch(target.reference())
                .is_none_or(|context| context.repository_root() != repository.repository_root())
            {
                continue;
            }
            let tip = tips.entry(covered_branch).or_insert_with(|| {
                repository
                    .object_reader()
                    .commit(covered_branch.reference().as_str())
            });
            holders.insert(
                holder.id(),
                tip.as_ref()
                    .map_or(CoveredBranchAnchor::Unavailable, |tip| {
                        CoveredBranchAnchor::Resolved(tip.clone())
                    }),
            );
        }
        Self { holders }
    }
}

enum IncursionCommitOriginMembership {
    /// The checkout uses the recorded integration target.
    TargetCheckout,
    Classified(HashSet<GitObjectId>),
    CannotClassifyOrigin,
}

impl IncursionCommitOriginMembership {
    fn observe(
        repository: &git::RepositorySnapshot,
        origin_basis: &JudgedTargetTip,
        target: &GitObjectId,
        recorded_target: &IntegrationTarget,
        anchors: &HashMap<GitObjectId, IncursionAnchorAttribution>,
    ) -> Self {
        // `IncursionCommitOriginMembership::TargetCheckout` avoids comparing a target checkout
        // against its own new tip, which would call every write inherited. Its phase range is
        // entering work; only per-holder cover ancestry can exempt a covered contribution.
        let Ok(worktree_registry) = crate::worktree::WorktreeRegistry::read(repository) else {
            return Self::CannotClassifyOrigin;
        };
        if worktree_registry
            .context_for_branch(recorded_target.reference())
            .is_some_and(|context| context.repository_root() == repository.repository_root())
        {
            return Self::TargetCheckout;
        }
        let JudgedTargetTip::Resolved(origin_basis) = origin_basis else {
            return Self::CannotClassifyOrigin;
        };
        let Ok(local_target_upstream) = recorded_target.local_upstream(&repository.object_reader())
        else {
            return Self::CannotClassifyOrigin;
        };
        if matches!(local_target_upstream, LocalTargetUpstream::Unavailable)
            && let Some(anchor) = anchors.get(origin_basis)
            && anchor.state == IncursionAttributionAnchorState::UsableAncestor
        {
            // `anchor.range_commits` already excludes `origin_basis`. With
            // `LocalTargetUpstream::Unavailable`, origin classification asks exactly the same
            // membership question.
            return Self::Classified(anchor.range_commits.clone());
        }
        git::commits_outside_origin_basis(
            repository.repository_root(),
            origin_basis,
            target,
            &local_target_upstream,
        )
        .map_or(Self::CannotClassifyOrigin, Self::Classified)
    }
}

/// Judge a cover independently of every other holder on the path. Missing branch
/// evidence never proves integration, even when Git returned an empty missing range.
pub(super) fn covered_path_contribution(
    history: &CommittedForeignPathHistory,
    reservation_id: ReservationId,
    phase_start: &GitObjectId,
    path: &ReservationScopePath,
    holder: ReservationId,
) -> CoveredPathContribution {
    let CommittedForeignPathHistory::Read(batch) = history else {
        return CoveredPathContribution::EvidenceUnavailable;
    };
    let HolderPathHistory::Available { log, .. } =
        batch.holder_path_history(reservation_id, holder, path)
    else {
        return CoveredPathContribution::EvidenceUnavailable;
    };
    let Some(contribution) = batch.covered_integration.holders.get(&holder) else {
        return CoveredPathContribution::EnteringWork;
    };
    let CoveredBranchContribution::Known { outside_branch } = contribution else {
        return CoveredPathContribution::EvidenceUnavailable;
    };
    let Some(anchor) = batch.anchors.get(phase_start) else {
        return CoveredPathContribution::EvidenceUnavailable;
    };
    if anchor.state != IncursionAttributionAnchorState::UsableAncestor {
        return CoveredPathContribution::EvidenceUnavailable;
    }
    let mut commits = log.for_path(anchor, path).peekable();
    if commits.peek().is_none() {
        return CoveredPathContribution::EvidenceUnavailable;
    }
    if commits.all(|commit| !outside_branch.contains(&commit.commit)) {
        CoveredPathContribution::CoveredIntegration
    } else {
        CoveredPathContribution::EnteringWork
    }
}

/// A linear phase starting at its target has no merge or target work to exclude.
fn linear_phases_at_target(
    repository: &git::RepositorySnapshot,
    ancestry: &PhaseStartTargetFirstParentHistories,
    starts: &[GitObjectId],
    targets: &BTreeMap<IntegrationTarget, JudgedTargetTip>,
) -> bool {
    starts.iter().all(|start| {
        let ScopedPatchTargetHistory::ProvenFirstParentInterval { commits } =
            ancestry.after_phase_start(start)
        else {
            return false;
        };
        commits
            .iter()
            .all(|commit| ancestry.known_parents(commit).len() == 1)
    }) && targets.iter().all(|(target, tip)| {
        matches!(tip, JudgedTargetTip::Resolved(base) if starts.iter().all(|start| start == base))
            && matches!(
                target.local_upstream(&repository.object_reader()),
                Ok(LocalTargetUpstream::Unavailable)
            )
    })
}

/// Read the commits behind the paths a phase committed into a foreign holder's scope.
///
/// [`PreLockForeignPathClassification::committed_foreign_paths`] pairs each path with the
/// reservation whose phase includes the commit. An empty list needs no history read.
/// Only a full comparison with an anchored target reads committed history.
pub(super) fn read_committed_foreign_paths(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    changes: &ObservedDriftChanges,
    acting_identity: DriftActingIdentity,
    repository_snapshot: &RepositorySnapshot,
    classification: &PreLockForeignPathClassification,
) -> Result<CommittedForeignPathHistory, DriftFingerprintError> {
    let repository_root = repository.repository_root();
    let mut anchors = Vec::new();
    let mut logs = HolderLogs::<HolderLogRequest>::default();
    let mut origin_targets = HashMap::new();
    let mut distinct_targets = BTreeMap::new();
    let committed_foreign_paths = classification.committed_foreign_paths();
    for candidate in classification.committed_candidates() {
        let reservation_id = &candidate.reservation_id;
        let Ok(reservation) = reservations.reservation(*reservation_id) else {
            continue;
        };
        let phase_start = reservation.phase_start_head().as_ref();
        if !anchors.contains(phase_start) {
            anchors.push(phase_start.clone());
        }
        if !candidate.holders.is_empty() {
            logs.known.add(&candidate.path, phase_start);
        }
        if !candidate.newly_recorded_holders.is_empty() {
            logs.newly_recorded.add(&candidate.path, phase_start);
        }
        let origin_reservation = origin_reservation_for_path(acting_identity, *reservation_id);
        let target = repository_snapshot
            .recorded_target(origin_reservation)
            .clone();
        distinct_targets
            .entry(target.clone())
            .or_insert_with(|| local_authorship_basis(repository, &target, repository_snapshot));
        origin_targets.insert(*reservation_id, target);
    }
    if anchors.is_empty() {
        return Ok(CommittedForeignPathHistory::NoCommittedPaths);
    }
    let ObservedDriftChanges::Full(full_changes) = changes else {
        return Ok(CommittedForeignPathHistory::Unavailable);
    };
    let FullPhaseHistoryObservation::Anchored {
        target: observed_tip,
        anchor_states,
        ancestry,
    } = full_changes.phase_history()
    else {
        return Ok(CommittedForeignPathHistory::Unavailable);
    };
    let covers = CoveredIntegrationAnchors::observe(repository, reservations, repository_snapshot);
    // A linear phase cannot prove receipt. Keep the read for covers and target evidence.
    if !classification.requires_history()
        && covers.holders.is_empty()
        && linear_phases_at_target(repository, ancestry, &anchors, &distinct_targets)
    {
        return Ok(CommittedForeignPathHistory::Unavailable);
    }
    let anchors = anchors
        .into_iter()
        .map(|object_id| IncursionAttributionSubjectAnchor {
            state: anchor_states
                .get(&object_id)
                .copied()
                .unwrap_or(IncursionAttributionAnchorState::ObjectUnknown),
            object_id,
        })
        .collect::<Vec<_>>();
    logs.known.prepare(ancestry, &anchors);
    logs.newly_recorded.prepare(ancestry, &anchors);
    let subjects = IncursionAttributionSubjects {
        reason: full_changes.reason,
        target: observed_tip.clone(),
        anchors,
        logs,
        covers,
    };
    let mut batch = attribution_batch(repository_root, &subjects)?;
    batch.select_phase_commits(ancestry, full_changes);
    let resolution = batch.prepare_logs(repository, ancestry, &subjects);
    batch.observe_origin_membership(repository, observed_tip, distinct_targets);
    record_released_sibling_checkpoints(
        repository_root,
        reservations,
        &committed_foreign_paths,
        &mut batch.anchors,
    )?;
    record_received_finished_work(reservations, ancestry, &mut batch.anchors);
    batch.authorship = HolderAuthorship::observe(
        repository_root,
        reservations,
        repository_snapshot,
        classification,
        ancestry,
        &batch,
        &resolution,
    );
    batch.origin_targets = origin_targets;
    batch.record_new_holder_receipts(repository_root, observed_tip, reservations, classification);
    Ok(CommittedForeignPathHistory::Read(Box::new(batch)))
}

/// Authorship excludes commits received from the local target as well as its upstream;
/// integration proof alone excludes only the pushed target history.
fn local_authorship_basis(
    repository: &git::RepositorySnapshot,
    target: &IntegrationTarget,
    snapshot: &RepositorySnapshot,
) -> JudgedTargetTip {
    target
        .judging_branch(
            repository.repository_root(),
            snapshot.repository_trunk_target(),
        )
        .and_then(|branch| {
            git::branch_object_id(&repository.object_reader(), branch.target().short_name())
        })
        .map_or(JudgedTargetTip::ObjectUnknown, JudgedTargetTip::Resolved)
}

const fn origin_reservation_for_path(
    acting_identity: DriftActingIdentity,
    reporting_reservation: ReservationId,
) -> ReservationId {
    match acting_identity {
        DriftActingIdentity::Session { reservation, .. } => reservation,
        DriftActingIdentity::Run { .. } | DriftActingIdentity::Unidentified { .. } => {
            reporting_reservation
        },
    }
}

/// Exclude target-reachable commits before deciding whether the path entered a holder.
pub(super) fn path_commit_authorship(
    history: &CommittedForeignPathHistory,
    reservation_id: ReservationId,
    phase_start: &GitObjectId,
    path: &ReservationScopePath,
    reservations: &RetainedReservationSet,
    holder: ReservationId,
) -> PathCommitAuthorship {
    let batch = match history {
        CommittedForeignPathHistory::NoCommittedPaths => {
            return PathCommitAuthorship::NoEnteringCommits;
        },
        CommittedForeignPathHistory::NotRead | CommittedForeignPathHistory::Unavailable => {
            return PathCommitAuthorship::HistoryUnavailable;
        },
        CommittedForeignPathHistory::Read(batch) => batch,
    };
    let HolderPathHistory::Available { rule, log } =
        batch.holder_path_history(reservation_id, holder, path)
    else {
        return PathCommitAuthorship::HistoryUnavailable;
    };
    let Some(anchor) = batch.anchors.get(phase_start) else {
        return PathCommitAuthorship::HistoryUnavailable;
    };
    if anchor.state != IncursionAttributionAnchorState::UsableAncestor {
        return PathCommitAuthorship::HistoryUnavailable;
    }
    let mut commits = log.for_path(anchor, path).collect::<Vec<_>>();
    if commits.is_empty() {
        return PathCommitAuthorship::HistoryUnavailable;
    }
    commits.retain(|commit| {
        origin_for_commit(batch, reservation_id, &commit.commit)
            != IncursionCommitOrigin::AlreadyOnTrunk
    });
    let entering = commits
        .iter()
        .filter(|commit| {
            batch
                .authorship
                .enters(reservations, anchor, holder, commit, path, rule)
        })
        .map(|commit| commit.commit.clone())
        .collect::<Vec<_>>();
    EnteringCommitSet::try_from(entering).map_or(
        PathCommitAuthorship::NoEnteringCommits,
        PathCommitAuthorship::Entering,
    )
}

fn origin_membership_for_reservation(
    batch: &IncursionAttributionBatch,
    reservation_id: ReservationId,
) -> Option<&IncursionCommitOriginMembership> {
    batch
        .origin_targets
        .get(&reservation_id)
        .and_then(|target| batch.origin_membership.get(target))
}

fn origin_for_commit(
    batch: &IncursionAttributionBatch,
    reservation_id: ReservationId,
    commit: &GitObjectId,
) -> IncursionCommitOrigin {
    origin_membership_for_reservation(batch, reservation_id)
        .map_or(IncursionCommitOrigin::Unknown, |membership| {
            commit_origin(membership, commit)
        })
}

/// Drop a holder only when `claimed_at` follows every possible write to its scope.
/// A commit cannot enter a claim that did not exist at the time of the commit.
/// A commit that the phase received from one holder can still enter another holder's scope.
/// If the holder added the path later, `claimed_at` predates that addition.
/// Drift keeps and reports the holder for writes between those times.
pub(super) fn retain_claims_at_write(
    batch: &IncursionAttributionBatch,
    reservation_id: ReservationId,
    phase_start: &GitObjectId,
    path: &ReservationScopePath,
    conflicts: &mut Vec<ReservationConflict>,
) {
    let Some(anchor) = batch.anchors.get(phase_start) else {
        return;
    };
    if anchor.state != IncursionAttributionAnchorState::UsableAncestor {
        return;
    }
    let writes = HolderLogs {
        known:          batch.path_commits_outside_target(
            &batch.logs.known,
            anchor,
            reservation_id,
            path,
        ),
        newly_recorded: batch.path_commits_outside_target(
            &batch.logs.newly_recorded,
            anchor,
            reservation_id,
            path,
        ),
    };
    conflicts.retain(|conflict| {
        let HolderPathHistory::Available { rule, .. } =
            batch.holder_path_history(reservation_id, conflict.reservation_id, path)
        else {
            return true;
        };
        let latest = writes
            .get(rule.path_log_history())
            .iter()
            .filter(|commit| !anchor.finished_work.contains(&commit.commit))
            .filter(|commit| {
                !batch.authorship.receipt_excludes_commit(
                    &anchor.phase_chain,
                    conflict.reservation_id,
                    &commit.commit,
                    path,
                    rule,
                )
            })
            .map(|commit| commit.committed_at)
            .max();
        latest.is_none_or(|time| !conflict.claimed_at().follows(time))
    });
}

/// Name the commits behind every entered path an incursion took from the phase range.
///
/// Target-reachable commits have already been excluded from classification and are also
/// omitted here. Paths in both the committed and working-tree components retain their
/// entering commits; a working-tree-only incursion has none.
///
/// Nothing is read here. `batch` is what [`read_committed_foreign_paths`] took before the
/// lock, and the commits it yields are cut to those made while a named holder stood.
pub(super) fn name_incursion_commits(
    reservations: &RetainedReservationSet,
    changes: &ObservedDriftChanges,
    history: &CommittedForeignPathHistory,
    report: &mut DriftReport,
) {
    let CommittedForeignPathHistory::Read(batch) = history else {
        return;
    };
    for result in &mut report.results {
        let ReservationDriftResult::Changed {
            reservation_id,
            effects,
        } = result
        else {
            continue;
        };
        let Ok(reservation) = reservations.reservation(*reservation_id) else {
            continue;
        };
        let phase_start = reservation.phase_start_head().as_ref();
        let ReservationPhaseHistory::Compared(committed) =
            changes.reservation_phase_history(*reservation_id)
        else {
            continue;
        };
        for effect in effects.as_mut_slice() {
            let DriftEffect::Incursion {
                paths,
                commits,
                foreign_reservation_ids,
                ..
            } = effect
            else {
                continue;
            };
            let selected_paths = committed_incursion_paths(committed, paths);
            *commits = commits_for_paths(
                batch,
                *reservation_id,
                phase_start,
                &selected_paths,
                reservations,
                foreign_reservation_ids.as_slice(),
            );
        }
    }
}

fn committed_incursion_paths(
    committed: &[ReservationScopePath],
    entered: &IncursionPathSet,
) -> Vec<ReservationScopePath> {
    entered
        .as_slice()
        .iter()
        .filter(|path| committed.contains(path))
        .cloned()
        .collect()
}

fn attribution_anchor_ids(subjects: &IncursionAttributionSubjects) -> Vec<GitObjectId> {
    let mut subject_anchor_ids = subjects
        .anchors
        .iter()
        .map(|anchor| anchor.object_id.clone())
        .collect::<Vec<_>>();
    for anchor in subjects.covers.holders.values() {
        if let CoveredBranchAnchor::Resolved(tip) = anchor
            && !subject_anchor_ids.contains(tip)
        {
            subject_anchor_ids.push(tip.clone());
        }
    }
    subject_anchor_ids
}

/// Limit the path log to the commits after a usable anchor. A result reads no other commit.
fn attribution_boundary(
    ancestry: &PhaseStartTargetFirstParentHistories,
    anchors: &[IncursionAttributionSubjectAnchor],
) -> PathLogRange {
    let starts = anchors
        .iter()
        .filter(|anchor| anchor.state == IncursionAttributionAnchorState::UsableAncestor)
        .map(|anchor| anchor.object_id.clone())
        .collect::<Vec<_>>();
    ancestry.path_log_range(&starts)
}

fn initial_anchor_attributions(
    subjects: &IncursionAttributionSubjects,
) -> HashMap<GitObjectId, IncursionAnchorAttribution> {
    subjects
        .anchors
        .iter()
        .map(|anchor| {
            (
                anchor.object_id.clone(),
                IncursionAnchorAttribution {
                    phase_chain:   FirstParentChain::Unavailable,
                    state:         anchor.state,
                    range_commits: HashSet::new(),
                    finished_work: HashSet::new(),
                },
            )
        })
        .collect()
}

fn read_holder_logs<'scope>(
    scope: &'scope Scope<'scope, '_>,
    repository_root: &'scope Path,
    subjects: &'scope IncursionAttributionSubjects,
) -> Result<HolderLogs<HolderPathLog>, DriftFingerprintError> {
    let requests = &subjects.logs;
    let read = move |mode| {
        requests
            .get(mode)
            .read(repository_root, &subjects.target, mode, subjects.reason)
    };
    let known = scope.spawn(move || read(PathLogHistory::Simplified));
    let newly_recorded = scope.spawn(move || read(PathLogHistory::AllParents));
    let log_error = |_| DriftFingerprintError::IncursionAttributionWorkerPanicked {
        root:     repository_root.to_owned(),
        activity: IncursionAttributionActivity::PathLog,
    };
    let known = known.join().map_err(log_error);
    let newly_recorded = newly_recorded
        .join()
        .map_err(log_error)
        .and_then(|result| result);
    Ok(HolderLogs {
        known:          known??,
        newly_recorded: match newly_recorded {
            Ok(log) => log,
            Err(error) if requests.known.starts.is_empty() => return Err(error),
            Err(_) => HolderPathLog {
                unavailable_paths: requests.newly_recorded.paths.clone(),
                ..HolderPathLog::default()
            },
        },
    })
}

fn attribution_batch(
    repository_root: &Path,
    subjects: &IncursionAttributionSubjects,
) -> Result<IncursionAttributionBatch, DriftFingerprintError> {
    let mut anchors = initial_anchor_attributions(subjects);
    let has_usable_anchor = subjects
        .anchors
        .iter()
        .any(|anchor| anchor.state == IncursionAttributionAnchorState::UsableAncestor);
    if !has_usable_anchor {
        return Ok(IncursionAttributionBatch {
            anchors,
            logs: HolderLogs::default(),
            origin_targets: HashMap::new(),
            origin_membership: BTreeMap::new(),
            covered_integration: CoveredIntegrationHistory::default(),
            authorship: HolderAuthorship::default(),
        });
    }
    let subject_anchor_ids = attribution_anchor_ids(subjects);
    let (logs, range_commits_by_anchor) = thread::scope(|scope| {
        let commit_graph_worker = scope.spawn(|| {
            git::incursion_range_commits(repository_root, &subject_anchor_ids, &subjects.target)
                .map_err(DriftFingerprintError::query_at(
                    "read commit history",
                    repository_root,
                ))
        });
        let logs = read_holder_logs(scope, repository_root, subjects)?;
        let range_commits_by_anchor = commit_graph_worker.join().map_err(|_| {
            DriftFingerprintError::IncursionAttributionWorkerPanicked {
                root:     repository_root.to_owned(),
                activity: IncursionAttributionActivity::CommitGraph,
            }
        })??;
        Ok::<_, DriftFingerprintError>((logs, range_commits_by_anchor))
    })?;
    let ranges = subject_anchor_ids
        .into_iter()
        .zip(range_commits_by_anchor)
        .collect::<HashMap<_, _>>();
    let covered_integration = CoveredIntegrationHistory {
        holders: subjects
            .covers
            .holders
            .iter()
            .map(|(holder, anchor)| {
                let contribution = match anchor {
                    CoveredBranchAnchor::Resolved(tip) => ranges.get(tip).map_or(
                        CoveredBranchContribution::Unavailable,
                        |outside_branch| CoveredBranchContribution::Known {
                            outside_branch: outside_branch.clone(),
                        },
                    ),
                    CoveredBranchAnchor::Unavailable => CoveredBranchContribution::Unavailable,
                };
                (*holder, contribution)
            })
            .collect(),
    };
    for (anchor, range_commits) in ranges {
        if let Some(attribution) = anchors.get_mut(&anchor) {
            attribution.range_commits = range_commits;
        }
    }
    Ok(IncursionAttributionBatch {
        anchors,
        logs,
        origin_targets: HashMap::new(),
        origin_membership: BTreeMap::new(),
        covered_integration,
        authorship: HolderAuthorship::default(),
    })
}

/// [`HolderAuthorship::enters`] checks the claim time and excludes work from the holder.
/// Keep the commit if it entered at least one named holder's scope.
fn commits_for_paths(
    batch: &IncursionAttributionBatch,
    reservation_id: ReservationId,
    phase_start: &GitObjectId,
    selected_paths: &[ReservationScopePath],
    reservations: &RetainedReservationSet,
    holders: &[ReservationId],
) -> Vec<IncursionCommit> {
    let Some(anchor) = batch.anchors.get(phase_start) else {
        return Vec::new();
    };
    if anchor.state != IncursionAttributionAnchorState::UsableAncestor {
        return Vec::new();
    }
    let mut report: Vec<IncursionCommit> = Vec::new();
    let mut positions = HashMap::<GitObjectId, usize>::new();
    for path_log_history in [PathLogHistory::Simplified, PathLogHistory::AllParents] {
        let log = batch.logs.get(path_log_history);
        for commit in log
            .commits
            .iter()
            .filter(|commit| anchor.range_commits.contains(&commit.commit))
            .filter(|commit| {
                origin_for_commit(batch, reservation_id, &commit.commit)
                    != IncursionCommitOrigin::AlreadyOnTrunk
            })
        {
            let mut paths = commit
                .paths
                .iter()
                .filter(|path| selected_paths.contains(path))
                .filter(|path| {
                    holders.iter().any(|&holder| {
                        let rule = batch.authorship.entry_rule(reservation_id, holder, path);
                        rule.path_log_history() == path_log_history
                            && batch.authorship.enters(
                                reservations,
                                anchor,
                                holder,
                                commit,
                                path,
                                rule,
                            )
                    })
                })
                .cloned()
                .collect::<Vec<_>>();
            if paths.is_empty() {
                continue;
            }
            if let Some(&index) = positions.get(&commit.commit) {
                let existing = &mut report[index].paths;
                existing.extend(paths);
                ordering::normalize_paths(existing);
                continue;
            }
            positions.insert(commit.commit.clone(), report.len());
            ordering::normalize_paths(&mut paths);
            let mut origin = origin_for_commit(batch, reservation_id, &commit.commit);
            let target_checkout = matches!(
                origin_membership_for_reservation(batch, reservation_id),
                Some(IncursionCommitOriginMembership::TargetCheckout)
            );
            if (origin == IncursionCommitOrigin::NotOnTarget || target_checkout)
                && anchor.phase_chain.contains(&commit.commit)
                && holders
                    .iter()
                    .all(|&holder_id| batch.authorship.excludes(holder_id, &commit.commit))
            {
                origin = IncursionCommitOrigin::PhaseAuthored;
            }
            report.push(IncursionCommit {
                origin,
                commit: commit.commit.clone(),
                subject: commit.subject.clone(),
                paths,
            });
        }
    }
    report
}

/// Whether the reservation's target already carried a commit before this phase received it.
fn commit_origin(
    origin_membership: &IncursionCommitOriginMembership,
    commit: &GitObjectId,
) -> IncursionCommitOrigin {
    match origin_membership {
        IncursionCommitOriginMembership::Classified(commits_outside_origin_basis)
            if commits_outside_origin_basis.contains(commit) =>
        {
            IncursionCommitOrigin::NotOnTarget
        },
        IncursionCommitOriginMembership::Classified(_) => IncursionCommitOrigin::AlreadyOnTrunk,
        IncursionCommitOriginMembership::TargetCheckout
        | IncursionCommitOriginMembership::CannotClassifyOrigin => IncursionCommitOrigin::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::collections::BTreeSet;
    use std::collections::HashMap;
    use std::collections::HashSet;
    use std::error::Error;
    use std::fs;
    use std::io::Write as _;
    use std::path::Path;

    use serde_json::Value;
    use serde_json::json;

    use super::CommittedForeignPathHistory;
    use super::CoveredIntegrationAnchors;
    use super::FirstParentChain;
    use super::FullPhaseHistoryObservation;
    use super::HolderAuthorship;
    use super::HolderLogs;
    use super::IncursionAnchorAttribution;
    use super::IncursionAttributionAnchorState;
    use super::IncursionAttributionSubjectAnchor;
    use super::IncursionAttributionSubjects;
    use super::ObservedDriftChanges;
    use super::PathCommitAuthorship;
    use super::PreLockForeignPathClassification;
    use super::origin_reservation_for_path;
    use crate::drift::identity::DriftActingIdentity;
    use crate::drift::observation;
    use crate::drift::selection::DriftComparisonChoice;
    use crate::drift::test_support;
    use crate::drift::writes;
    use crate::edge::CrossTargetPredecessorEvidence;
    use crate::edge::RepositoryReservationEvidence;
    use crate::edge::RepositoryReservationSnapshot;
    use crate::edge::RepositorySnapshot;
    use crate::edge::TargetObservation;
    use crate::git;
    #[cfg(debug_assertions)]
    use crate::git::FinishedGit;
    use crate::git::HistoryCommit;
    use crate::git::LogReason;
    use crate::git::PathLogHistory;
    use crate::git::PathLogRange;
    use crate::git::RepositorySnapshot as GitRepositorySnapshot;
    use crate::git::slow_log_fixture;
    use crate::ids::CoordinationRunId;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;
    use crate::ids::WorktreeId;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::JournalEvent;
    use crate::reservation::RetainedReservationSet;
    use crate::scope::PathCase;
    use crate::test_work::WorkCounter;
    use crate::worktree::WorktreeHead;
    use crate::worktree::WorktreeLiveness;

    /// A journal with one current actor.
    struct WorktreeJournal {
        at:       &'static str,
        worktree: WorktreeId,
        events:   Vec<JournalEvent>,
    }

    impl WorktreeJournal {
        fn append(&mut self, mut fields: Value) -> Result<(), serde_json::Error> {
            fields["schema_version"] = json!(2);
            fields["event_id"] = json!(ReservationId::new());
            fields["actor"] = json!({
                "repository": WorktreeId::new(),
                "worktree": self.worktree,
                "run": CoordinationRunId::new(),
            });
            fields["at"] = json!(self.at);
            fields["projection_generation"] = json!(self.events.len() + 1);
            self.events.push(serde_json::from_value(fields)?);
            Ok(())
        }

        fn claim(
            &mut self,
            path: &str,
            start: &GitObjectId,
        ) -> Result<ReservationId, serde_json::Error> {
            let id = ReservationId::new();
            self.append(json!({
                "op": "claim",
                "reservation_id": id,
                "scopes": [{"kind": "file", "path": path}],
                "source": {"kind": "explicit"},
                "purpose": {"kind": "not_provided_by_caller"},
                "trunk_at_claim": start,
                "head_snapshot": {"kind": "branch", "full_ref": "refs/heads/main", "head": start},
                "phase_start_head": start,
                "worktree_root": "/repo",
                "worktree_administrative_locator": ".",
                "authorization": {"kind": "no_conflict"},
                "coordination_identity_provenance": "presented",
            }))?;
            Ok(id)
        }

        fn checkpoint(
            &mut self,
            id: ReservationId,
            tip: &GitObjectId,
        ) -> Result<(), serde_json::Error> {
            self.append(json!({
                "op": "checkpoint",
                "reservation_id": id,
                "protected_tip": tip,
                "trunk_snapshot": tip,
            }))
        }
    }

    /// One usable anchor without finished work.
    fn usable_anchor(
        anchor: &GitObjectId,
        range_commits: &[GitObjectId],
    ) -> HashMap<GitObjectId, IncursionAnchorAttribution> {
        HashMap::from([(
            anchor.clone(),
            IncursionAnchorAttribution {
                phase_chain:   FirstParentChain::Unavailable,
                state:         IncursionAttributionAnchorState::UsableAncestor,
                range_commits: range_commits.iter().cloned().collect(),
                finished_work: HashSet::new(),
            },
        )])
    }

    /// Each of four released phases has one commit. An unowned commit is before each of them.
    /// The range of the subject starts after the first phase. The start commit of one more released
    /// phase is missing, so that phase gives no commit.
    #[test]
    fn one_history_walk_reads_the_checkpoints_of_all_released_siblings()
    -> Result<(), Box<dyn Error>> {
        let checkout = tempfile::tempdir()?;
        let commits = git::import_line(checkout.path(), 9)?;
        let mut journal = WorktreeJournal {
            at:       "2026-12-14T12:13:08.000Z",
            worktree: WorktreeId::new(),
            events:   Vec::new(),
        };
        for phase in commits[..8].chunks(2) {
            let released = journal.claim(&format!("{}.rs", phase[1]), &phase[0])?;
            journal.checkpoint(released, &phase[1])?;
        }
        let missing_start = "1111111111111111111111111111111111111111".parse()?;
        let without_start = journal.claim("missing.rs", &missing_start)?;
        journal.checkpoint(without_start, &commits[8])?;
        let subject = journal.claim("subject.rs", &commits[1])?;
        let reservations = RetainedReservationSet::replay(&journal.events)?;
        let mut anchors = usable_anchor(&commits[1], &commits[2..]);

        let work = WorkCounter::start();
        super::record_released_sibling_checkpoints(
            checkout.path(),
            &reservations,
            &[(subject, "foreign.rs".parse()?)],
            &mut anchors,
        )?;

        assert_eq!(work.finish().history_reads, 1);
        assert_eq!(
            anchors[&commits[1]].finished_work,
            [3, 5, 7].map(|index| commits[index].clone()).into()
        );
        Ok(())
    }

    /// The peer starts at commit 1 and contains commit 2, which the unit wrote. The merge 7
    /// receives the finished commit 4, a later commit 5 and the unit's own line.
    #[test]
    fn a_merge_receives_the_finished_work_of_an_outstanding_reservation()
    -> Result<(), Box<dyn Error>> {
        let history: [HistoryCommit<'_>; 7] = [
            (&[], &[("f", "0")]),
            (&[1], &[("f", "1")]),
            (&[2], &[("f", "2")]),
            (&[3], &[("f", "3")]),
            (&[4], &[("f", "4")]),
            (&[2], &[("g", "1")]),
            (&[6, 5], &[("f", "4"), ("g", "1")]),
        ];
        let checkout = tempfile::tempdir()?;
        let commits = git::import_commits(checkout.path(), &history)?;
        let ancestry = git::head_commit_reachability(
            &GitRepositorySnapshot::discover(checkout.path())?,
            &commits[..1],
        )?
        .target_histories;
        let mut journal = WorktreeJournal {
            at:       "2026-12-14T12:13:08.000Z",
            worktree: WorktreeId::new(),
            events:   Vec::new(),
        };
        let peer = journal.claim("f", &commits[0])?;
        let received = |events: &[JournalEvent]| -> Result<_, Box<dyn Error>> {
            let mut anchors = usable_anchor(&commits[0], &commits[1..]);
            let work = WorkCounter::start();
            super::record_received_finished_work(
                &RetainedReservationSet::replay(events)?,
                &ancestry,
                &mut anchors,
            );
            assert_eq!(work.finish().history_reads, 0);
            Ok(anchors
                .remove(&commits[0])
                .map(|anchor| anchor.finished_work))
        };

        assert_eq!(received(&journal.events)?, Some(HashSet::new()));
        journal.checkpoint(peer, &commits[3])?;
        assert_eq!(
            received(&journal.events)?,
            Some([2, 3].map(|index| commits[index].clone()).into())
        );
        Ok(())
    }

    fn holder_claims(
        at: &'static str,
        first: &GitObjectId,
        base: &GitObjectId,
    ) -> Result<(WorktreeJournal, ReservationId, ReservationId), serde_json::Error> {
        let mut journal = WorktreeJournal {
            at,
            worktree: WorktreeId::new(),
            events: Vec::new(),
        };
        let holder = journal.claim("x", first)?;
        journal.worktree = WorktreeId::new();
        let subject = journal.claim("y", base)?;
        Ok((journal, holder, subject))
    }

    fn holder_subjects(
        base: &GitObjectId,
        head: &GitObjectId,
        path: &ReservationScopePath,
    ) -> IncursionAttributionSubjects {
        let mut subjects = IncursionAttributionSubjects {
            reason:  LogReason::Requested,
            target:  head.clone(),
            anchors: vec![IncursionAttributionSubjectAnchor {
                object_id: base.clone(),
                state:     IncursionAttributionAnchorState::UsableAncestor,
            }],
            logs:    HolderLogs::default(),
            covers:  CoveredIntegrationAnchors::default(),
        };
        subjects.logs.known.add(path, base);
        subjects
    }

    #[test]
    fn git_config_parameters_keep_log_limits() -> Result<(), Box<dyn Error>> {
        slow_log_fixture::with_config_parameters("git_config_parameters_keep_log_limits", || {
            let checkout = tempfile::tempdir()?;
            let root = checkout.path();
            let ids =
                git::import_commits(root, &[(&[], &[("x", "base")]), (&[1], &[("x", "unit")])])?;
            let starts = &ids[..1];
            let (base, head) = (&ids[0], &ids[1]);
            let repository = GitRepositorySnapshot::discover(root)?;
            let ancestry = git::head_commit_reachability(&repository, starts)?.target_histories;
            let history = git::unit_write_history(root, head, starts, starts)?;
            let unit = test_support::read_log(&repository, head, &history.boundary)?;
            let complete = test_support::read_log(&repository, head, &PathLogRange::default())?;
            assert_eq!(complete.len(), 2);
            assert_eq!(&complete[0].commit, head);
            assert_eq!(unit.len(), 1);
            assert_eq!(unit[0].commit, complete[0].commit);
            assert_eq!(unit[0].paths, complete[0].paths);
            let select = |commits: &[_]| {
                writes::selected_writes(
                    &repository,
                    &ancestry,
                    starts,
                    &history.ranges,
                    commits,
                    head,
                )
            };
            let selected = select(&unit)?;
            assert_eq!(selected, select(&complete)?);
            let path: ReservationScopePath = "x".parse()?;
            assert_eq!(selected.0[base], std::slice::from_ref(&path));
            assert_eq!(selected.1, std::slice::from_ref(&path));

            let (journal, holder, subject) = holder_claims("2023-11-14T22:13:21.000Z", base, base)?;
            let reservations = RetainedReservationSet::replay(&journal.events)?;
            let mut subjects = holder_subjects(base, head, &path);
            subjects.logs.known.add(&"y".parse()?, base);
            subjects.logs.known.prepare(&ancestry, &subjects.anchors);
            for count in [1, 2] {
                let batch = super::attribution_batch(root, &subjects)?;
                let log = &batch.logs.known.commits;
                assert_eq!(log.len(), count);
                assert_eq!(log[0].commit, complete[0].commit);
                assert_eq!(log[0].paths, complete[0].paths);
                let history = CommittedForeignPathHistory::Read(Box::new(batch));
                let decision = super::path_commit_authorship(
                    &history,
                    subject,
                    base,
                    &path,
                    &reservations,
                    holder,
                );
                assert!(matches!(decision, PathCommitAuthorship::Entering(commits)
                    if commits.as_slice() == std::slice::from_ref(head)));
                subjects.logs.known.boundary = PathLogRange::default();
            }
            Ok(())
        })
    }

    #[test]
    fn limited_log_keeps_the_rejected_holder_change() -> Result<(), Box<dyn Error>> {
        slow_log_fixture::with_slow_logs("limited_log_keeps_the_rejected_holder_change", || {
            check_holder_merge(&[])?;
            check_holder_merge(&[("x", "holder")])
        })
    }

    #[cfg(debug_assertions)]
    fn assert_holder_logs(fixtures: usize) -> Result<(), Box<dyn Error>> {
        let record = serde_json::to_value(FinishedGit::snapshot())?;
        let logs = record["git_logs"]
            .as_array()
            .ok_or("missing logs")?
            .iter()
            .filter(|log| log["kind"] == "HolderIncursions");
        assert_eq!(
            logs.filter(|log| log["commits"].is_number() && log.get("complete_reason").is_none())
                .count(),
            2 * fixtures
        );
        Ok(())
    }

    fn import_holder_merge(
        root: &Path,
        merge: &[(&str, &str)],
    ) -> Result<Vec<GitObjectId>, Box<dyn Error>> {
        let ids = git::import_commits(
            root,
            &[
                (&[], &[("x", "base"), ("y", "base")]),
                (&[1], &[("x", "unit")]),
                (&[1], &[("y", "side")]),
                (&[2, 3], &[("y", "side")]),
                (&[4], &[("x", "holder")]),
                (&[4, 5], merge),
            ],
        )?;
        fs::write(root.join(".git/HEAD"), format!("{}\n", ids[5]))?;
        fs::write(root.join(".git/refs/heads/main"), format!("{}\n", ids[4]))?;
        git::run_git(root, &["restore", "--staged", "--worktree", "--", "."])?;
        Ok(ids)
    }

    fn check_holder_merge(merge: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
        let checkout = tempfile::tempdir()?;
        let root = checkout.path();
        let ids = import_holder_merge(root, merge)?;
        let (base, first, tip, head) = (&ids[0], &ids[3], &ids[4], &ids[5]);
        // Commit 4 precedes the holder change.
        let (journal, holder, subject) = holder_claims("2023-11-14T22:13:24.000Z", first, base)?;
        let reservations = RetainedReservationSet::replay(&journal.events)?;
        let snapshot = test_support::integration_snapshot(
            root,
            first,
            vec![RepositoryReservationSnapshot {
                reservation_id:    holder,
                worktree_liveness: WorktreeLiveness::Live,
                worktree_head:     WorktreeHead::Resolved(tip.clone()),
                evidence:          RepositoryReservationEvidence::Active,
            }],
        )?;
        let repository = GitRepositorySnapshot::discover(root)?;
        let changes = observation::observe(
            DriftComparisonChoice::FullPhaseStart,
            &repository,
            &reservations,
            &[subject, holder],
            &root.join(".git/test-fingerprint"),
        )
        .map_err(|failure| failure.error)?
        .changes;
        let ObservedDriftChanges::Full(full) = &changes else {
            return Err("expected full observation".into());
        };
        let FullPhaseHistoryObservation::Anchored { ancestry, .. } = full.phase_history() else {
            return Err("expected phase starts".into());
        };
        let classification = PreLockForeignPathClassification::build(
            &reservations,
            &reservations,
            &[subject],
            &changes,
            PathCase::Sensitive,
        )?;
        let identity = DriftActingIdentity::Unidentified {
            worktree: journal.worktree,
        };
        let path = "x".parse()?;
        let read = || {
            super::read_committed_foreign_paths(
                &repository,
                &reservations,
                &changes,
                identity,
                &snapshot,
                &classification,
            )
        };
        let decision = |history: &CommittedForeignPathHistory| {
            super::path_commit_authorship(history, subject, base, &path, &reservations, holder)
        };
        let limited = decision(&read()?);
        assert!(matches!(
            (merge.is_empty(), &limited),
            (true, PathCommitAuthorship::Entering(_))
                | (false, PathCommitAuthorship::NoEnteringCommits)
        ));
        fs::write(root.join(".git/order"), "")?;
        fs::OpenOptions::new()
            .append(true)
            .open(root.join(".git/config"))?
            .write_all(b"\n[diff]\n orderFile = .git/order\n")?;
        let mut history = read()?;
        assert_eq!(decision(&history), limited);
        // Check before the extra reads can displace a holder log from the eight longest.
        #[cfg(debug_assertions)]
        assert_holder_logs(if merge.is_empty() { 1 } else { 2 })?;
        test_support::compare_merge_writes(&repository, ancestry, base, base, &ids[2], head)?;

        let CommittedForeignPathHistory::Read(batch) = &mut history else {
            return Err("expected holder history".into());
        };
        let mut subjects = holder_subjects(base, head, &path);
        let request = &mut subjects.logs.known;
        request.boundary = PathLogRange::default();
        batch.logs.known = request.read(root, head, PathLogHistory::Simplified, subjects.reason)?;
        let resolution = batch.prepare_logs(&repository, ancestry, &subjects);
        batch.authorship = HolderAuthorship::observe(
            root,
            &reservations,
            &snapshot,
            &classification,
            ancestry,
            batch,
            &resolution,
        );
        assert_eq!(decision(&history), limited);
        Ok(())
    }

    /// Two phases start on the two sides of a merge. The octopus merge 11 joins an old branch and
    /// a second root to the line of the phases.
    #[test]
    fn a_path_log_of_two_starts_reads_an_octopus_merge_and_a_root() -> Result<(), Box<dyn Error>> {
        let history: [HistoryCommit<'_>; 12] = [
            (&[], &[("f", "0"), ("g", "0")]),
            (&[1], &[("f", "1")]),
            (&[1], &[("g", "1")]),
            (&[2, 3], &[("g", "1")]),
            (&[4], &[("f", "2")]),
            (&[4], &[("g", "2")]),
            (&[5, 6], &[("g", "2")]),
            (&[7], &[("f", "3")]),
            (&[3], &[("f", "9")]),
            (&[], &[("g", "root")]),
            (&[8, 9, 10], &[("f", "3 and 9"), ("g", "2 and root")]),
            (&[11], &[("g", "3")]),
        ];
        let checkout = tempfile::tempdir()?;
        let root = checkout.path();
        let commits = git::import_commits(root, &history)?;
        let (target, first_parent) = (&commits[11], &commits[10]);
        let starts = [commits[4].clone(), commits[5].clone()];
        let ancestry =
            git::head_commit_reachability(&GitRepositorySnapshot::discover(root)?, &starts)?
                .target_histories;
        let mut anchors = starts
            .each_ref()
            .map(|start| IncursionAttributionSubjectAnchor {
                object_id: start.clone(),
                state:     IncursionAttributionAnchorState::UsableAncestor,
            })
            .into_iter()
            .collect::<Vec<_>>();
        // The log has no result for a start that HEAD does not contain, so it keeps its limit.
        anchors.push(IncursionAttributionSubjectAnchor {
            object_id: "1111111111111111111111111111111111111111".parse()?,
            state:     IncursionAttributionAnchorState::NotAncestorOfHead,
        });
        let range = super::attribution_boundary(&ancestry, &anchors);
        let boundary = range.excluded();
        assert_eq!(
            boundary.iter().collect::<HashSet<_>>(),
            HashSet::from([&commits[2], &commits[3]])
        );
        let ranges = git::incursion_range_commits(
            root,
            &[starts[0].clone(), starts[1].clone(), first_parent.clone()],
            target,
        )?;
        for paths in [&["f"][..], &["g"], &["f", "g"]] {
            let mut expected = git::path_log(root, target, &[], paths)?;
            let complete = expected.len();
            expected.retain(|(commit, _)| ranges.iter().any(|range| range.contains(commit)));
            assert!(expected.len() < complete, "{paths:?}");
            assert_eq!(
                git::path_log(root, target, boundary, paths)?,
                expected,
                "{paths:?}"
            );
        }
        let of_g = git::path_log(root, target, boundary, &["g"])?;
        assert!(of_g.iter().any(|(commit, _)| *commit == commits[9]));
        Ok(())
    }

    #[test]
    fn absent_committed_paths_are_not_reported_as_unavailable_history() -> Result<(), Box<dyn Error>>
    {
        let reservations = RetainedReservationSet::replay(&[])?;
        let reservation = ReservationId::new();
        let phase_start = "1111111111111111111111111111111111111111".parse()?;
        let path = "src/lib.rs".parse()?;
        let authorship = super::path_commit_authorship(
            &CommittedForeignPathHistory::NoCommittedPaths,
            reservation,
            &phase_start,
            &path,
            &reservations,
            reservation,
        );
        assert!(matches!(
            authorship,
            PathCommitAuthorship::NoEnteringCommits
        ));
        for history in [
            CommittedForeignPathHistory::NotRead,
            CommittedForeignPathHistory::Unavailable,
        ] {
            assert!(matches!(
                super::path_commit_authorship(
                    &history,
                    reservation,
                    &phase_start,
                    &path,
                    &reservations,
                    reservation,
                ),
                PathCommitAuthorship::HistoryUnavailable
            ));
        }
        Ok(())
    }

    #[test]
    fn origin_targets_batch_by_session_or_reporting_reservations() -> Result<(), Box<dyn Error>> {
        let trunk = IntegrationTarget::from_branch_argument("main")?;
        let integration = IntegrationTarget::from_branch_argument("integration")?;
        let session = ReservationId::new();
        let reporting = ReservationId::new();
        let other = ReservationId::new();
        let snapshot = RepositorySnapshot::new(
            trunk.clone(),
            BTreeMap::from([
                (trunk.clone(), TargetObservation::ObjectUnknown),
                (integration.clone(), TargetObservation::ObjectUnknown),
            ]),
            HashMap::from([
                (session, integration.clone()),
                (reporting, trunk.clone()),
                (other, integration.clone()),
            ]),
            Vec::new(),
            Vec::new(),
            CrossTargetPredecessorEvidence::default(),
        );
        let session_identity = DriftActingIdentity::Session {
            run:         CoordinationRunId::new(),
            reservation: session,
            worktree:    WorktreeId::new(),
        };
        let run_identity = DriftActingIdentity::Run {
            run:      CoordinationRunId::new(),
            worktree: WorktreeId::new(),
        };
        let session_origins = [reporting, other]
            .into_iter()
            .map(|id| {
                snapshot
                    .recorded_target(origin_reservation_for_path(session_identity, id))
                    .clone()
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(
            session_origins,
            std::collections::BTreeSet::from([integration.clone()])
        );
        let run_origins = [reporting, other]
            .into_iter()
            .map(|id| {
                snapshot
                    .recorded_target(origin_reservation_for_path(run_identity, id))
                    .clone()
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(
            run_origins,
            std::collections::BTreeSet::from([trunk, integration])
        );
        Ok(())
    }
}
