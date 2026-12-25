//! The commits behind the paths a phase committed into a foreign holder's scope.
//!
//! Read once, before the ledger lock; classification asks the batch when each path was
//! committed, and the report is named from it after the lock without a further git read.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::thread;

use super::git_output;
use super::git_output::DriftFingerprintError;
use super::git_output::IncursionAttributionActivity;
use super::git_output::IncursionAttributionAnchorState;
use super::git_output::IncursionPathCommit;
use super::identity::DriftActingIdentity;
use super::observation::FullPhaseHistoryObservation;
use super::observation::ObservedDriftChanges;
use super::observation::ReservationPhaseHistory;
use super::ordering;
use super::report::DriftEffect;
use super::report::DriftReport;
use super::report::IncursionCommit;
use super::report::IncursionCommitOrigin;
use super::report::ReservationDriftResult;
use super::writes;
use super::writes::PhaseCommitOrigin;
use crate::edge::JudgedTargetTip;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::LocalTargetUpstream;
use crate::git::PhaseStartTargetFirstParentHistories;
use crate::ids::CommitterTime;
use crate::ids::GitObjectId;
use crate::ids::RecordedAt;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ledger::ClaimSource;
use crate::ledger::EnteringCommitSet;
use crate::ledger::IncursionPathSet;
use crate::ledger::IntegrationTarget;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedProtectedTip;
use crate::reservation::RetainedReservationSet;

struct IncursionAttributionSubjectAnchor {
    object_id: GitObjectId,
    state:     IncursionAttributionAnchorState,
}

struct IncursionAttributionSubjects {
    target:   GitObjectId,
    /// The commits that the path log leaves out.
    boundary: Vec<GitObjectId>,
    anchors:  Vec<IncursionAttributionSubjectAnchor>,
    paths:    Vec<ReservationScopePath>,
    covers:   CoveredIntegrationAnchors,
}

struct IncursionAnchorAttribution {
    state:         IncursionAttributionAnchorState,
    range_commits: HashSet<GitObjectId>,
    /// Range commits of a checkpointed reservation: a sibling in the subject's worktree, or
    /// another worktree whose complete work the merge at `HEAD` received.
    finished_work: HashSet<GitObjectId>,
}

/// The commits behind every path a phase committed into a foreign holder's scope.
///
/// Read once, before the ledger lock, over the paths the pre-lock pass found foreign holders
/// for. Classification asks it when each such path was last committed, and the report is
/// named from it afterwards. Path and range history are batched once per invocation;
/// origin membership is read once for each distinct recorded target.
pub(super) struct IncursionAttributionBatch {
    anchors:             HashMap<GitObjectId, IncursionAnchorAttribution>,
    commits:             Vec<IncursionPathCommit>,
    origin_targets:      HashMap<ReservationId, IntegrationTarget>,
    origin_membership:   BTreeMap<IntegrationTarget, IncursionCommitOriginMembership>,
    covered_integration: CoveredIntegrationHistory,
}

impl IncursionAttributionBatch {
    /// Drop, from each commit in a phase range, the paths that Git merged by itself.
    fn keep_written_paths(
        &mut self,
        repository: &git::RepositorySnapshot,
        ancestry: &PhaseStartTargetFirstParentHistories,
    ) {
        for commit in &mut self.commits {
            if self
                .anchors
                .values()
                .any(|anchor| anchor.range_commits.contains(&commit.commit))
            {
                commit.paths = writes::written_paths(repository, ancestry, commit);
            }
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
    Read(IncursionAttributionBatch),
}

/// Authorship of one path inside the reservation's committed range.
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
    /// The comparison range was written directly on the recorded integration target.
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
    phase_start: &GitObjectId,
    path: &ReservationScopePath,
    holder: ReservationId,
) -> CoveredPathContribution {
    let CommittedForeignPathHistory::Read(batch) = history else {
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
    let mut commits = batch
        .commits
        .iter()
        .filter(|commit| {
            anchor.range_commits.contains(&commit.commit) && commit.paths.contains(path)
        })
        .peekable();
    if commits.peek().is_none() {
        return CoveredPathContribution::EvidenceUnavailable;
    }
    if commits.all(|commit| !outside_branch.contains(&commit.commit)) {
        CoveredPathContribution::CoveredIntegration
    } else {
        CoveredPathContribution::EnteringWork
    }
}

/// Read the commits behind the paths a phase committed into a foreign holder's scope.
///
/// `committed_foreign_paths` names each such path with the reservation whose phase range
/// carried it. Nothing is read when there are none, or when the observation is not a full
/// comparison with an anchored target — a cheap comparison reads no committed history.
pub(super) fn read_committed_foreign_paths(
    repository: &git::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    changes: &ObservedDriftChanges,
    acting_identity: DriftActingIdentity,
    repository_snapshot: &RepositorySnapshot,
    committed_foreign_paths: &[(ReservationId, ReservationScopePath)],
) -> Result<CommittedForeignPathHistory, DriftFingerprintError> {
    let repository_root = repository.repository_root();
    let mut anchors = Vec::new();
    let mut paths = Vec::new();
    let mut origin_targets = HashMap::new();
    let mut distinct_targets = BTreeMap::new();
    for (reservation_id, path) in committed_foreign_paths {
        let Ok(reservation) = reservations.reservation(*reservation_id) else {
            continue;
        };
        let phase_start = reservation.phase_start_head().as_ref();
        if !anchors.contains(phase_start) {
            anchors.push(phase_start.clone());
        }
        paths.push(path.clone());
        let origin_reservation = origin_reservation_for_path(acting_identity, *reservation_id);
        let target = repository_snapshot
            .recorded_target(origin_reservation)
            .clone();
        distinct_targets
            .entry(target.clone())
            .or_insert_with(|| local_authorship_basis(repository, &target, repository_snapshot));
        origin_targets.insert(*reservation_id, target);
    }
    ordering::normalize_paths(&mut paths);
    if paths.is_empty() {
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
    let mut batch = attribution_batch(
        repository_root,
        &IncursionAttributionSubjects {
            target: observed_tip.clone(),
            boundary: attribution_boundary(ancestry, &anchors),
            anchors,
            paths,
            covers: CoveredIntegrationAnchors::observe(
                repository,
                reservations,
                repository_snapshot,
            ),
        },
    )?;
    for (phase_start, anchor) in &mut batch.anchors {
        anchor.range_commits.retain(|commit| {
            match full_changes.commit_origin(phase_start, commit) {
                PhaseCommitOrigin::UnitWritten | PhaseCommitOrigin::Unclassified => true,
                PhaseCommitOrigin::ReceivedFromMergeBranch => false,
            }
        });
    }
    batch.keep_written_paths(repository, ancestry);
    if batch
        .anchors
        .values()
        .any(|anchor| anchor.state == IncursionAttributionAnchorState::UsableAncestor)
    {
        batch.origin_membership = distinct_targets
            .into_iter()
            .map(|(target, observation)| {
                let membership = IncursionCommitOriginMembership::observe(
                    repository,
                    &observation,
                    observed_tip,
                    &target,
                    &batch.anchors,
                );
                (target, membership)
            })
            .collect();
    }
    record_released_sibling_checkpoints(
        repository_root,
        reservations,
        committed_foreign_paths,
        &mut batch.anchors,
    )?;
    record_received_finished_work(reservations, ancestry, &mut batch.anchors);
    batch.origin_targets = origin_targets;
    Ok(CommittedForeignPathHistory::Read(batch))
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
    holders: &[ReservationId],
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
    let Some(anchor) = batch.anchors.get(phase_start) else {
        return PathCommitAuthorship::HistoryUnavailable;
    };
    if anchor.state != IncursionAttributionAnchorState::UsableAncestor {
        return PathCommitAuthorship::HistoryUnavailable;
    }
    let commits = batch
        .commits
        .iter()
        .filter(|commit| anchor.range_commits.contains(&commit.commit))
        .filter(|commit| commit.paths.contains(path))
        .collect::<Vec<_>>();
    if commits.is_empty() {
        return PathCommitAuthorship::HistoryUnavailable;
    }
    let entering = commits
        .iter()
        .filter(|commit| !anchor.finished_work.contains(&commit.commit))
        .filter(|commit| {
            origin_for_commit(batch, reservation_id, &commit.commit)
                != IncursionCommitOrigin::AlreadyOnTrunk
        })
        .filter(|commit| {
            holders.iter().any(|holder| {
                reservations
                    .reservation(*holder)
                    .is_ok_and(|holder| !holder.claimed_at().follows(commit.committed_at))
            })
        })
        .map(|commit| commit.commit.clone())
        .collect::<Vec<_>>();
    EnteringCommitSet::try_from(entering).map_or(
        PathCommitAuthorship::NoEnteringCommits,
        PathCommitAuthorship::Entering,
    )
}

fn origin_for_commit(
    batch: &IncursionAttributionBatch,
    reservation_id: ReservationId,
    commit: &GitObjectId,
) -> IncursionCommitOrigin {
    batch
        .origin_targets
        .get(&reservation_id)
        .and_then(|target| batch.origin_membership.get(target))
        .map_or(IncursionCommitOrigin::Unknown, |membership| {
            commit_origin(membership, commit)
        })
}

/// When one path was last committed to inside the phase range starting at `phase_start`.
///
/// `None` when the batch did not read that range — its phase start is unknown to git or is
/// not an ancestor of the target — or when no commit in it touched the path.
pub(super) fn latest_commit(
    batch: &IncursionAttributionBatch,
    reservation_id: ReservationId,
    phase_start: &GitObjectId,
    path: &ReservationScopePath,
) -> Option<CommitterTime> {
    let anchor = batch.anchors.get(phase_start)?;
    if anchor.state != IncursionAttributionAnchorState::UsableAncestor {
        return None;
    }
    batch
        .commits
        .iter()
        .filter(|commit| anchor.range_commits.contains(&commit.commit))
        .filter(|commit| commit.paths.contains(path))
        .filter(|commit| !anchor.finished_work.contains(&commit.commit))
        .filter(|commit| {
            origin_for_commit(batch, reservation_id, &commit.commit)
                != IncursionCommitOrigin::AlreadyOnTrunk
        })
        .map(|commit| commit.committed_at)
        .max()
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
            let earliest_claim = foreign_reservation_ids
                .as_slice()
                .iter()
                .filter_map(|holder_id| reservations.reservation(*holder_id).ok())
                .map(|holder| holder.claimed_at().clone())
                .min();
            *commits = commits_for_paths(
                batch,
                *reservation_id,
                phase_start,
                &selected_paths,
                earliest_claim.as_ref(),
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
) -> Vec<GitObjectId> {
    let starts = anchors
        .iter()
        .filter(|anchor| anchor.state == IncursionAttributionAnchorState::UsableAncestor)
        .map(|anchor| anchor.object_id.clone())
        .collect::<Vec<_>>();
    ancestry.path_log_boundary(&starts)
}

fn attribution_batch(
    repository_root: &Path,
    subjects: &IncursionAttributionSubjects,
) -> Result<IncursionAttributionBatch, DriftFingerprintError> {
    let mut anchors = subjects
        .anchors
        .iter()
        .map(|anchor| {
            (
                anchor.object_id.clone(),
                IncursionAnchorAttribution {
                    state:         anchor.state,
                    range_commits: HashSet::new(),
                    finished_work: HashSet::new(),
                },
            )
        })
        .collect::<HashMap<_, _>>();
    let has_usable_anchor = subjects
        .anchors
        .iter()
        .any(|anchor| anchor.state == IncursionAttributionAnchorState::UsableAncestor);
    if !has_usable_anchor {
        return Ok(IncursionAttributionBatch {
            anchors,
            commits: Vec::new(),
            origin_targets: HashMap::new(),
            origin_membership: BTreeMap::new(),
            covered_integration: CoveredIntegrationHistory::default(),
        });
    }
    let subject_anchor_ids = attribution_anchor_ids(subjects);
    let (commits, range_commits_by_anchor) = thread::scope(|scope| {
        let path_log_worker = scope.spawn(|| {
            let path_log = git_output::completed_git_output(git::incursion_path_log(
                repository_root,
                &subjects.target,
                &subjects.boundary,
                &subjects.paths,
            ))?;
            git_output::parse_incursion_path_log(&path_log.output.stdout)
                .map_err(|error| error.output_at(&path_log.source))
        });
        let commit_graph_worker = scope.spawn(|| {
            git::incursion_range_commits(repository_root, &subject_anchor_ids, &subjects.target)
                .map_err(DriftFingerprintError::query_at(
                    "read commit history",
                    repository_root,
                ))
        });
        let commits = path_log_worker.join().map_err(|_| {
            DriftFingerprintError::IncursionAttributionWorkerPanicked {
                root:     repository_root.to_owned(),
                activity: IncursionAttributionActivity::PathLog,
            }
        })??;
        let range_commits_by_anchor = commit_graph_worker.join().map_err(|_| {
            DriftFingerprintError::IncursionAttributionWorkerPanicked {
                root:     repository_root.to_owned(),
                activity: IncursionAttributionActivity::CommitGraph,
            }
        })??;
        Ok::<_, DriftFingerprintError>((commits, range_commits_by_anchor))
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
        commits,
        origin_targets: HashMap::new(),
        origin_membership: BTreeMap::new(),
        covered_integration,
    })
}

/// The commits behind the selected paths that were made while a named holder stood.
///
/// `earliest_claim` is the oldest claim among the incursion's holders. A commit older than
/// it entered nobody the incident names — that holder is kept for a later commit on the
/// same path — so the message does not accuse it.
fn commits_for_paths(
    batch: &IncursionAttributionBatch,
    reservation_id: ReservationId,
    phase_start: &GitObjectId,
    selected_paths: &[ReservationScopePath],
    earliest_claim: Option<&RecordedAt>,
) -> Vec<IncursionCommit> {
    let Some(anchor) = batch.anchors.get(phase_start) else {
        return Vec::new();
    };
    if anchor.state != IncursionAttributionAnchorState::UsableAncestor {
        return Vec::new();
    }
    batch
        .commits
        .iter()
        .filter(|commit| anchor.range_commits.contains(&commit.commit))
        .filter(|commit| !anchor.finished_work.contains(&commit.commit))
        .filter(|commit| {
            origin_for_commit(batch, reservation_id, &commit.commit)
                != IncursionCommitOrigin::AlreadyOnTrunk
        })
        .filter(|commit| !earliest_claim.is_some_and(|claim| claim.follows(commit.committed_at)))
        .filter_map(|commit| {
            let mut paths = commit
                .paths
                .iter()
                .filter(|path| selected_paths.contains(path))
                .cloned()
                .collect::<Vec<_>>();
            if paths.is_empty() {
                return None;
            }
            ordering::normalize_paths(&mut paths);
            Some(IncursionCommit {
                origin: batch
                    .origin_targets
                    .get(&reservation_id)
                    .and_then(|target| batch.origin_membership.get(target))
                    .map_or(IncursionCommitOrigin::Unknown, |membership| {
                        commit_origin(membership, &commit.commit)
                    }),
                commit: commit.commit.clone(),
                subject: commit.subject.clone(),
                paths,
            })
        })
        .collect()
}

/// Whether the reservation's target already carried a commit before this phase received it.
fn commit_origin(
    origin_membership: &IncursionCommitOriginMembership,
    commit: &GitObjectId,
) -> IncursionCommitOrigin {
    match origin_membership {
        IncursionCommitOriginMembership::TargetCheckout => IncursionCommitOrigin::PhaseAuthored,
        IncursionCommitOriginMembership::Classified(commits_outside_origin_basis)
            if commits_outside_origin_basis.contains(commit) =>
        {
            IncursionCommitOrigin::PhaseAuthored
        },
        IncursionCommitOriginMembership::Classified(_) => IncursionCommitOrigin::AlreadyOnTrunk,
        IncursionCommitOriginMembership::CannotClassifyOrigin => IncursionCommitOrigin::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::collections::BTreeSet;
    use std::collections::HashMap;
    use std::collections::HashSet;
    use std::error::Error;
    use std::fmt::Write as _;
    use std::fs;
    use std::iter;
    use std::path::Path;
    use std::process::Stdio;

    use cargo_berth_test_support::CommandDeadlineExt as _;
    use cargo_berth_test_support::TestProcessGroup;
    use cargo_berth_test_support::assert_success;
    use cargo_berth_test_support::fixture_git_command;
    use serde_json::Value;
    use serde_json::json;

    use super::IncursionAnchorAttribution;
    use super::IncursionAttributionAnchorState;
    use super::IncursionAttributionSubjectAnchor;
    use super::origin_reservation_for_path;
    use crate::drift::git_output;
    use crate::drift::identity::DriftActingIdentity;
    use crate::edge::RepositorySnapshot;
    use crate::edge::TargetObservation;
    use crate::git;
    use crate::ids::CoordinationRunId;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;
    use crate::ids::WorktreeId;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::JournalEvent;
    use crate::reservation::RetainedReservationSet;
    use crate::test_work::WorkCounter;

    /// Import one line of `count` commits. The first commit is the oldest.
    fn import_line(checkout: &Path, count: usize) -> Result<Vec<GitObjectId>, Box<dyn Error>> {
        let mut history = String::new();
        for mark in 1..=count {
            writeln!(
                history,
                "commit refs/heads/main\nmark :{mark}\n\
                 committer Test <test@example.com> {} +0000\ndata 4\nWork",
                1_700_000_000 + mark
            )?;
        }
        import(checkout, &history)
    }

    /// Import a `git fast-import` stream that marks its commits from 1. The oldest commit is first.
    fn import(checkout: &Path, history: &str) -> Result<Vec<GitObjectId>, Box<dyn Error>> {
        assert_success(
            &fixture_git_command()
                .args(["init", "--quiet", "--initial-branch", "main"])
                .current_dir(checkout)
                .bounded_output()?,
        );
        let import = TestProcessGroup::spawn(
            fixture_git_command()
                .args([
                    "fast-import",
                    "--quiet",
                    "--export-marks=.git/fixture-marks",
                ])
                .current_dir(checkout)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )?;
        assert_success(&import.output_with_input(history.as_bytes())?);
        fs::read_to_string(checkout.join(".git/fixture-marks"))?
            .lines()
            .map(|line| {
                let (_, commit) = line.split_once(' ').ok_or("invalid fixture mark")?;
                Ok(commit.parse()?)
            })
            .collect()
    }

    /// The journal of one worktree.
    struct WorktreeJournal {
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
            fields["at"] = json!("2026-12-14T12:13:08.000Z");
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
        let commits = import_line(checkout.path(), 9)?;
        let mut journal = WorktreeJournal {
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
        let commits = import_commits(checkout.path(), &history)?;
        let ancestry = git::head_commit_reachability(
            &git::RepositorySnapshot::discover(checkout.path())?,
            &commits[..1],
        )?
        .target_histories;
        let mut journal = WorktreeJournal {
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

    /// The marks of the parents of one commit and the text of each file that it writes.
    type HistoryCommit<'a> = (&'a [usize], &'a [(&'a str, &'a str)]);

    /// One commit of a path log and its paths.
    type LoggedCommit = (GitObjectId, Vec<ReservationScopePath>);

    /// Import each commit with its marked parents. A commit without parents is a root.
    fn import_commits(
        checkout: &Path,
        commits: &[HistoryCommit<'_>],
    ) -> Result<Vec<GitObjectId>, Box<dyn Error>> {
        let mut stream = String::new();
        for (index, (parents, files)) in commits.iter().enumerate() {
            let mark = index + 1;
            if parents.is_empty() {
                // Without a reset, the commit gets the last commit of the branch as its parent.
                writeln!(stream, "reset refs/heads/main")?;
            }
            writeln!(
                stream,
                "commit refs/heads/main\nmark :{mark}\n\
                 committer Test <test@example.com> {} +0000\ndata 4\nWork",
                1_700_000_000 + mark
            )?;
            for (parent, word) in parents
                .iter()
                .zip(iter::once("from").chain(iter::repeat("merge")))
            {
                writeln!(stream, "{word} :{parent}")?;
            }
            for (path, text) in *files {
                writeln!(
                    stream,
                    "M 100644 inline {path}\ndata {}\n{text}",
                    text.len()
                )?;
            }
        }
        import(checkout, &stream)
    }

    /// The commits of one path log and the paths of each commit.
    fn path_log(
        checkout: &Path,
        target: &GitObjectId,
        boundary: &[GitObjectId],
        paths: &[&str],
    ) -> Result<Vec<LoggedCommit>, Box<dyn Error>> {
        let paths = paths
            .iter()
            .map(|path| path.parse())
            .collect::<Result<Vec<ReservationScopePath>, _>>()?;
        let log = git::incursion_path_log(checkout, target, boundary, &paths)?.success()?;
        Ok(git_output::parse_incursion_path_log(&log.output.stdout)?
            .into_iter()
            .map(|commit| (commit.commit, commit.paths))
            .collect())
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
        let commits = import_commits(root, &history)?;
        let (target, first_parent) = (&commits[11], &commits[10]);
        let starts = [commits[4].clone(), commits[5].clone()];
        let ancestry =
            git::head_commit_reachability(&git::RepositorySnapshot::discover(root)?, &starts)?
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
        let boundary = super::attribution_boundary(&ancestry, &anchors);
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
            let mut expected = path_log(root, target, &[], paths)?;
            let complete = expected.len();
            expected.retain(|(commit, _)| ranges.iter().any(|range| range.contains(commit)));
            assert!(expected.len() < complete, "{paths:?}");
            assert_eq!(
                path_log(root, target, &boundary, paths)?,
                expected,
                "{paths:?}"
            );
        }
        let of_g = path_log(root, target, &boundary, &["g"])?;
        assert!(of_g.iter().any(|(commit, _)| *commit == commits[9]));
        Ok(())
    }

    /// Commit 4 is a merge below the limits, and commit 9 starts a branch at an old commit. The
    /// merge 8 keeps its own text of `f`, and the merge 11 takes back the `f` of the old commit 5.
    #[test]
    fn a_limited_path_log_selects_the_commits_of_the_complete_walk() -> Result<(), Box<dyn Error>> {
        let commits: [HistoryCommit<'_>; 14] = [
            (&[], &[("f", "0"), ("g", "0"), ("h", "0")]),
            (&[1], &[("f", "1")]),
            (&[1], &[("g", "1")]),
            (&[2, 3], &[("g", "1")]),
            (&[4], &[("h", "1")]),
            (&[5], &[("f", "2")]),
            (&[5], &[("g", "2")]),
            (&[7, 6], &[]),
            (&[3], &[("f", "9")]),
            (&[8, 9], &[("f", "1 and 9")]),
            (&[10, 5], &[("f", "1")]),
            (&[11], &[("h", "2")]),
            (&[11], &[("g", "3")]),
            (&[12, 13], &[("g", "3")]),
        ];
        let checkout = tempfile::tempdir()?;
        let commits = import_commits(checkout.path(), &commits)?;
        let root = checkout.path();
        let (target, first_parent) = (&commits[13], &commits[11]);
        let ancestry = git::head_commit_reachability(
            &git::RepositorySnapshot::discover(root)?,
            &commits[..13],
        )?
        .target_histories;
        for paths in [&["f"][..], &["g"], &["h"], &["f", "g"]] {
            let complete = path_log(root, target, &[], paths)?;
            for start in [2, 5, 7, 8, 10, 11, 12, 14].map(|mark| &commits[mark - 1]) {
                let ranges = git::incursion_range_commits(
                    root,
                    &[start.clone(), first_parent.clone()],
                    target,
                )?;
                let expected = complete
                    .iter()
                    .filter(|(commit, _)| ranges.iter().any(|range| range.contains(commit)))
                    .cloned()
                    .collect::<Vec<_>>();
                let boundary = ancestry.path_log_boundary(std::slice::from_ref(start));
                let limited = path_log(root, target, &boundary, paths)?;
                assert_eq!(limited, expected, "{paths:?} after {start}");
            }
        }
        // The merge 11 has the old parent 5. Without its name in the limit, Git ignores it.
        let starts = &commits[5..7];
        assert_ne!(
            path_log(root, target, starts, &["f"])?,
            path_log(root, target, &ancestry.path_log_boundary(starts), &["f"])?
        );
        // An unknown start gives no limit.
        let unknown = "1111111111111111111111111111111111111111".parse()?;
        assert_eq!(ancestry.path_log_boundary(&[unknown]), Vec::new());
        Ok(())
    }

    #[test]
    fn absent_committed_paths_are_not_reported_as_unavailable_history()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservations = crate::reservation::RetainedReservationSet::replay(&[])?;
        let reservation = ReservationId::new();
        let phase_start = "1111111111111111111111111111111111111111".parse()?;
        let path = "src/lib.rs".parse()?;
        let authorship = super::path_commit_authorship(
            &super::CommittedForeignPathHistory::NoCommittedPaths,
            reservation,
            &phase_start,
            &path,
            &reservations,
            &[],
        );
        assert!(matches!(
            authorship,
            super::PathCommitAuthorship::NoEnteringCommits
        ));
        for history in [
            super::CommittedForeignPathHistory::NotRead,
            super::CommittedForeignPathHistory::Unavailable,
        ] {
            assert!(matches!(
                super::path_commit_authorship(
                    &history,
                    reservation,
                    &phase_start,
                    &path,
                    &reservations,
                    &[]
                ),
                super::PathCommitAuthorship::HistoryUnavailable
            ));
        }
        Ok(())
    }

    #[test]
    fn origin_targets_batch_by_session_or_reporting_reservations()
    -> Result<(), Box<dyn std::error::Error>> {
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
            crate::edge::CrossTargetPredecessorEvidence::default(),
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
