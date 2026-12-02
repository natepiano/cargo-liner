//! Commit ownership inferred from recorded phase boundaries.

use std::cmp::Ordering;
use std::path::Path;

use super::phase_group::CheckpointScopeProof;
use super::phase_group::PhaseCheckpointRange;
use super::phase_group::PhaseGroup;
use crate::edge::JudgedTargetTip;
use crate::git;
use crate::git::LocalTargetUpstream;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalEvent;
use crate::ledger::ReservationScope;
use crate::ledger::ScopeKind;
use crate::reservation;
use crate::reservation::KeptWork;
use crate::reservation::KeptWorkRelease;
use crate::reservation::ReleaseDisposition;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedProtectedTip;
use crate::reservation::RetainedReservationSet;
use crate::scope::PathCase;
use crate::session;
use crate::session::ClaimHandoff;
use crate::worktree::WorktreeHead;
use crate::worktree::WorktreeLiveness;
use crate::worktree::WorktreeRegistry;

pub(crate) struct AmbiguousCheckpoint;

#[derive(Clone, Copy)]
enum CheckpointRange {
    First,
    Resnapshot,
}

/// Select the first checkpoint that excludes other live reservations' work.
pub(crate) fn first_checkpoint_tip(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    head: &GitObjectId,
    target: &GitObjectId,
    repository_trunk: &IntegrationTarget,
    coordination_events: &[JournalEvent],
) -> Result<GitObjectId, AmbiguousCheckpoint> {
    let group = PhaseGroup::from_claims(reservations, reservation, coordination_events);
    let history = CheckpointLandedHistory::read(repository, target, repository_trunk);
    let tip = same_checkout_checkpoint_tip(repository, reservations, head, &history, &group)?;
    let foreign = reservations.iter().filter(|other| {
        other.actor().worktree != reservation.actor().worktree
            && (!matches!(other.lifecycle(), ReservationLifecycle::Released { .. })
                || !matches!(PendingWork::from(*other), PendingWork::None))
    });
    if !checkout_ranges_are_disjoint(
        repository,
        reservation,
        foreign,
        observed_claim_head(reservation),
        &tip,
        &history,
        CheckpointRange::First,
    ) {
        return Err(AmbiguousCheckpoint);
    }
    Ok(tip)
}

/// Commits that the target, local trunk, or trunk upstream reach.
struct CheckpointLandedHistory<'target> {
    target:           &'target GitObjectId,
    repository_trunk: &'target IntegrationTarget,
    trunk:            Vec<GitObjectId>,
}

impl<'target> CheckpointLandedHistory<'target> {
    fn read(
        repository: &RepositorySnapshot,
        target: &'target GitObjectId,
        repository_trunk: &'target IntegrationTarget,
    ) -> Self {
        let objects = repository.object_reader();
        let mut trunk = Vec::new();
        if let Ok(local) = objects.commit(repository_trunk.reference().as_str())
            && local != *target
        {
            trunk.push(local);
        }
        if let Ok(LocalTargetUpstream::Available(upstream)) =
            repository_trunk.local_upstream(&objects)
            && upstream != *target
            && !trunk.contains(&upstream)
        {
            trunk.push(upstream);
        }
        Self {
            target,
            repository_trunk,
            trunk,
        }
    }

    fn tips(&self) -> Vec<&GitObjectId> {
        std::iter::once(self.target).chain(&self.trunk).collect()
    }
}

fn same_checkout_checkpoint_tip(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    head: &GitObjectId,
    history: &CheckpointLandedHistory<'_>,
    group: &PhaseGroup<'_>,
) -> Result<GitObjectId, AmbiguousCheckpoint> {
    let reservation = group.reservation;
    let start = observed_claim_head(reservation);
    let mut earlier = Vec::new();
    let mut later = None;
    let mut shared_start = None;
    let mut recorded_work = Vec::new();
    for claim in
        other_checkout_claims(reservations, reservation).filter(|claim| !group.contains(claim))
    {
        let work =
            PendingWork::from(claim).at_target(repository, claim, history.repository_trunk)?;
        let landed_earlier = matches!(work, RecordedWorkAtTarget::LandedCheckpoint(_))
            && claim.claimed_at() <= reservation.claimed_at();
        recorded_work.push((claim, work));
        if landed_earlier {
            earlier.push(EarlierCheckoutWork::LandedCheckpoint);
        } else if matches!(claim.lifecycle(), ReservationLifecycle::Released { .. }) {
            if claim.claimed_at() <= reservation.claimed_at()
                && matches!(
                    claim.protected_checkpoint(),
                    RetainedProtectedTip::Retained(_)
                )
                && !matches!(PendingWork::from(claim), PendingWork::None)
            {
                earlier.push(EarlierCheckoutWork::UnsettledClaim(claim));
            }
        } else {
            let boundary = observed_claim_head(claim);
            if boundary == head
                || sibling_activity(repository, claim, reservation) == SiblingActivity::Dormant
            {
                continue;
            }
            // Use the scopes to split the range when both claims start at the same commit.
            if boundary == start {
                if shared_start.replace(claim).is_some() {
                    return Err(AmbiguousCheckpoint);
                }
            } else if claim.claimed_at() > reservation.claimed_at() {
                if later.replace(claim).is_some() {
                    return Err(AmbiguousCheckpoint);
                }
            } else {
                earlier.push(EarlierCheckoutWork::UnsettledClaim(claim));
            }
        }
    }
    let repository_root = repository.repository_root();
    let claim_start = reservation.reanchored_claim_head().unwrap_or(start);
    let path_case = || {
        PathCase::read(repository.context().common_git_directory()).map_err(|_| AmbiguousCheckpoint)
    };
    let (range_start, tip) = match shared_start {
        None => (
            claim_start.clone(),
            later.map_or(head, observed_claim_head).clone(),
        ),
        Some(_) if later.is_some() => return Err(AmbiguousCheckpoint),
        Some(shared) => split_shared_start(
            repository_root,
            group,
            shared,
            claim_start,
            head,
            history.target,
            path_case()?,
        )?,
    };
    let range = PhaseCheckpointRange {
        start: &range_start,
        tip:   &tip,
    };
    // The scope split already placed the shared-start claim's commits.
    for (claim, work) in recorded_work {
        if range.start != range.tip
            && shared_start.is_none_or(|shared| shared.id() != claim.id())
            && !work.excluded_from(repository_root, claim, range, history.target)
        {
            return Err(AmbiguousCheckpoint);
        }
    }
    if !group.is_empty() || !earlier.is_empty() || later.is_some() {
        prove_checkout_scopes(repository, head, history, group, &earlier, later, range)?;
    }
    Ok(tip)
}

fn prove_checkout_scopes(
    repository: &RepositorySnapshot,
    head: &GitObjectId,
    history: &CheckpointLandedHistory<'_>,
    group: &PhaseGroup<'_>,
    earlier: &[EarlierCheckoutWork<'_>],
    later: Option<&Reservation>,
    range: PhaseCheckpointRange<'_>,
) -> Result<(), AmbiguousCheckpoint> {
    let repository_root = repository.repository_root();
    let path_case = PathCase::read(repository.context().common_git_directory())
        .map_err(|_| AmbiguousCheckpoint)?;
    let landed = history.tips();
    let require_owned_scope = !group.is_empty()
        || later.is_some()
        || earlier
            .iter()
            .any(|work| matches!(work, EarlierCheckoutWork::LandedCheckpoint));
    let proof = if require_owned_scope {
        CheckpointScopeProof::RequireOwnership { landed: &landed }
    } else {
        CheckpointScopeProof::ExcludeEarlierWork
    };
    group.prove_range(repository_root, range, proof, path_case, |scope| {
        excludes_earlier_work(group, scope, earlier, path_case)
    })?;
    if later.is_some_and(|next| {
        !proves_later_claim_suffix(repository_root, next, range.tip, head, |scope| {
            owns_scope(next, scope, path_case) && !group.overlaps_scope(scope, path_case)
        })
    }) {
        return Err(AmbiguousCheckpoint);
    }
    Ok(())
}

/// Whether an earlier active claim of this checkout can hold work after `reservation` was claimed.
#[derive(Clone, Copy, Eq, PartialEq)]
enum SiblingActivity {
    /// No claim, widen or renew since then, and its session moved to `reservation`.
    Dormant,
    /// The claim can hold later work.
    Live,
}

/// Read the activity of `claim` since `reservation` was claimed.
///
/// A dormant claim's session selects `reservation`, and no session selects the claim, so each
/// later edit is work of `reservation`.
fn sibling_activity(
    repository: &RepositorySnapshot,
    claim: &Reservation,
    reservation: &Reservation,
) -> SiblingActivity {
    let handoff = || {
        session::claim_handoff(
            &repository.context().ledger_directory(),
            claim.id(),
            reservation.id(),
        )
    };
    if matches!(claim.lifecycle(), ReservationLifecycle::Active)
        && claim.last_activity_at <= *reservation.claimed_at()
        && matches!(handoff(), Ok(ClaimHandoff::Proved))
    {
        SiblingActivity::Dormant
    } else {
        SiblingActivity::Live
    }
}

/// The claim that made one commit in the range of two claims with one start.
#[derive(Clone, Copy, Eq, PartialEq)]
enum SharedStartOwner {
    Reservation,
    Shared,
}

/// Split the range of two claims with one start by the scopes each commit touches.
///
/// Commits that the target reaches are not phase work. Each other commit must fit the scope of
/// exactly one claim, and the earlier claim's commits must all come first. The boundary is the
/// commit before the later claim's first commit. Return the start and the tip of the work of
/// `reservation`.
fn split_shared_start(
    repository_root: &Path,
    group: &PhaseGroup<'_>,
    shared: &Reservation,
    start: &GitObjectId,
    head: &GitObjectId,
    target: &GitObjectId,
    path_case: PathCase,
) -> Result<(GitObjectId, GitObjectId), AmbiguousCheckpoint> {
    let first = match group.reservation.claimed_at().cmp(shared.claimed_at()) {
        Ordering::Less => SharedStartOwner::Reservation,
        Ordering::Greater => SharedStartOwner::Shared,
        Ordering::Equal => return Err(AmbiguousCheckpoint),
    };
    let commits = git::first_parent_commit_paths(repository_root, start, head, target)
        .ok_or(AmbiguousCheckpoint)?;
    let owners = commits
        .iter()
        .map(|commit| commit_owner(group, shared, &commit.paths, path_case))
        .collect::<Result<Vec<_>, _>>()?;
    let split = owners.iter().take_while(|owner| **owner == first).count();
    if owners.iter().skip(split).any(|owner| *owner == first) {
        return Err(AmbiguousCheckpoint);
    }
    let boundary = commits
        .get(split)
        .map_or(head, |commit| &commit.first_parent)
        .clone();
    Ok(match first {
        SharedStartOwner::Reservation => (start.clone(), boundary),
        SharedStartOwner::Shared => (boundary, head.clone()),
    })
}

/// Name the only claim whose scope holds every path of one commit.
///
/// A commit that fits both scopes or neither has no owner.
fn commit_owner(
    group: &PhaseGroup<'_>,
    shared: &Reservation,
    paths: &[Vec<u8>],
    path_case: PathCase,
) -> Result<SharedStartOwner, AmbiguousCheckpoint> {
    if paths.is_empty() {
        return Err(AmbiguousCheckpoint);
    }
    let scopes = paths
        .iter()
        .map(|path| file_scope(path).ok_or(AmbiguousCheckpoint))
        .collect::<Result<Vec<_>, _>>()?;
    match (
        scopes
            .iter()
            .all(|scope| group.owns_scope(scope, path_case)),
        scopes
            .iter()
            .all(|scope| owns_scope(shared, scope, path_case)),
    ) {
        (true, false) => Ok(SharedStartOwner::Reservation),
        (false, true) => Ok(SharedStartOwner::Shared),
        _ => Err(AmbiguousCheckpoint),
    }
}

/// The work from an earlier claim that can affect the checkpoint proof.
enum EarlierCheckoutWork<'claim> {
    LandedCheckpoint,
    UnsettledClaim(&'claim Reservation),
}

fn excludes_earlier_work(
    group: &PhaseGroup<'_>,
    scope: &ReservationScope,
    earlier: &[EarlierCheckoutWork<'_>],
    path_case: PathCase,
) -> bool {
    let reanchored = group.reservation.reanchored_claim_head();
    earlier.iter().all(|work| match work {
        EarlierCheckoutWork::LandedCheckpoint => true,
        EarlierCheckoutWork::UnsettledClaim(claim) => match claim.lifecycle() {
            ReservationLifecycle::Active => !overlaps_scope(claim, scope, path_case),
            ReservationLifecycle::Outstanding { .. } => {
                !overlaps_scope(claim, scope, path_case)
                    || reanchored.is_some() && group.owns_scope(scope, path_case)
            },
            ReservationLifecycle::Released { .. } => true,
        },
    })
}

/// Prove that the next live phase owns all commits after the earlier checkpoint.
pub(crate) fn later_claim_owns_suffix(
    repository_root: &Path,
    reservation: &Reservation,
    next: &Reservation,
    checkpoint: &GitObjectId,
    head: &GitObjectId,
    path_case: PathCase,
) -> bool {
    proves_later_claim_suffix(repository_root, next, checkpoint, head, |scope| {
        owns_scope(next, scope, path_case) && !overlaps_scope(reservation, scope, path_case)
    })
}

fn proves_later_claim_suffix(
    repository_root: &Path,
    next: &Reservation,
    checkpoint: &GitObjectId,
    head: &GitObjectId,
    owns: impl Fn(&ReservationScope) -> bool,
) -> bool {
    observed_claim_head(next) == checkpoint
        && checkpoint != head
        && is_ancestor(repository_root, checkpoint, head)
        && is_ancestor(repository_root, head, claim_end(next, head))
        && range_touches_only(repository_root, checkpoint, head, owns)
}

/// Prove that a new checkpoint excludes pending commits from overlapping foreign phases.
pub(crate) fn foreign_ranges_are_disjoint(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    previous: &GitObjectId,
    candidate: &GitObjectId,
    target: &GitObjectId,
    repository_trunk: &IntegrationTarget,
) -> bool {
    let mut foreign = reservations
        .iter()
        .filter(|other| {
            other.actor().worktree != reservation.actor().worktree
                && !matches!(other.lifecycle(), ReservationLifecycle::Released { .. })
        })
        .peekable();
    if previous == candidate || foreign.peek().is_none() {
        return true;
    }
    let common_git_directory = repository.context().common_git_directory();
    let Ok(path_case) = PathCase::read(common_git_directory) else {
        return false;
    };
    let mut overlapping = foreign
        .filter(|other| {
            other
                .scopes()
                .as_slice()
                .iter()
                .any(|scope| overlaps_scope(reservation, scope, path_case))
        })
        .peekable();
    if overlapping.peek().is_none() {
        return true;
    }
    let history = CheckpointLandedHistory::read(repository, target, repository_trunk);
    checkout_ranges_are_disjoint(
        repository,
        reservation,
        overlapping,
        previous,
        candidate,
        &history,
        CheckpointRange::Resnapshot,
    )
}

fn checkout_ranges_are_disjoint<'claim>(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    claims: impl Iterator<Item = &'claim Reservation>,
    previous: &GitObjectId,
    candidate: &GitObjectId,
    history: &CheckpointLandedHistory<'_>,
    checkpoint_range: CheckpointRange,
) -> bool {
    let mut claims = claims.peekable();
    if previous == candidate || claims.peek().is_none() {
        return true;
    }
    let Ok(registry) = WorktreeRegistry::read(repository) else {
        return false;
    };
    let common_git_directory = repository.context().common_git_directory();
    let repository_root = repository.repository_root();
    let range = PhaseCheckpointRange {
        start: previous,
        tip:   candidate,
    };
    claims.all(|claim| {
        let Ok(work) =
            PendingWork::from(claim).at_target(repository, claim, history.repository_trunk)
        else {
            return false;
        };
        if !work.excluded_from(repository_root, claim, range, history.target) {
            return false;
        }
        if matches!(claim.lifecycle(), ReservationLifecycle::Released { .. }) {
            return match claim.protected_checkpoint() {
                RetainedProtectedTip::NotCheckpointed => true,
                RetainedProtectedTip::Retained(checkpoint) => {
                    matches!(work, RecordedWorkAtTarget::Kept(tip) if tip == checkpoint.as_ref())
                        || excludes_claim_work(
                            repository_root,
                            claim,
                            checkpoint.as_ref(),
                            range,
                            &[history.target],
                        )
                },
            };
        }
        let observed =
            registry.classify(reservation.actor().repository, common_git_directory, claim);
        let (tip, mut landed) = match (observed.liveness, &observed.head) {
            (
                WorktreeLiveness::Live | WorktreeLiveness::Unavailable,
                WorktreeHead::Resolved(tip),
            ) => (tip, history.tips()),
            (WorktreeLiveness::OrphanCandidate | WorktreeLiveness::Orphaned, _) => {
                (recorded_claim_tip(claim), vec![history.target])
            },
            (WorktreeLiveness::Unknown, _)
                if matches!(checkpoint_range, CheckpointRange::First)
                    && registry
                        .proves_holder_registration_replaced(common_git_directory, claim) =>
            {
                (recorded_claim_tip(claim), vec![history.target])
            },
            (WorktreeLiveness::Live | WorktreeLiveness::Unavailable, WorktreeHead::Unavailable)
            | (WorktreeLiveness::Unknown, _) => return false,
        };
        if let RecordedWorkAtTarget::LandedCheckpoint(checkpoint) = work {
            landed.push(checkpoint);
        }
        excludes_claim_work(repository_root, claim, tip, range, &landed)
            || matches!(checkpoint_range, CheckpointRange::First)
                && git::checkout_imported_linear_candidate(
                    repository_root,
                    previous,
                    candidate,
                    tip,
                    &landed,
                    &pending_range_boundaries(claim, previous, &landed),
                )
    })
}

fn excludes_claim_work(
    repository_root: &Path,
    claim: &Reservation,
    claim_tip: &GitObjectId,
    range: PhaseCheckpointRange<'_>,
    landed: &[&GitObjectId],
) -> bool {
    let claim_start = observed_claim_head(claim);
    claim_tip == claim_start
        || git::commit_ranges_are_disjoint(
            repository_root,
            range.tip,
            claim_tip,
            &pending_range_boundaries(claim, range.start, landed),
        )
}

fn pending_range_boundaries<'commit>(
    claim: &'commit Reservation,
    previous: &'commit GitObjectId,
    landed: &[&'commit GitObjectId],
) -> Vec<&'commit GitObjectId> {
    let mut excluded = vec![previous, observed_claim_head(claim)];
    excluded.extend_from_slice(landed);
    excluded
}

/// Work that a candidate checkpoint must exclude.
enum PendingWork<'tip> {
    None,
    Checkpoint(&'tip GitObjectId),
    /// The kept tip, or the last recorded head of a kept release that recorded no tip.
    Kept(&'tip GitObjectId),
}

impl<'tip> PendingWork<'tip> {
    fn at_target(
        self,
        repository: &RepositorySnapshot,
        claim: &Reservation,
        repository_trunk: &IntegrationTarget,
    ) -> Result<RecordedWorkAtTarget<'tip>, AmbiguousCheckpoint> {
        match self {
            Self::None => Ok(RecordedWorkAtTarget::None),
            Self::Checkpoint(tip) => {
                let target = claim.target().or_trunk(repository_trunk);
                let Ok(target) =
                    reservation::current_trunk(&repository.object_reader(), target.short_name())
                else {
                    return Ok(RecordedWorkAtTarget::PendingCheckpoint {
                        tip,
                        target: JudgedTargetTip::ObjectUnknown,
                    });
                };
                let work = match git::reachability(repository.repository_root(), tip, &target) {
                    Ok(Reachability::Ancestor) => RecordedWorkAtTarget::LandedCheckpoint(tip),
                    Ok(Reachability::NotAncestor) => RecordedWorkAtTarget::PendingCheckpoint {
                        tip,
                        target: JudgedTargetTip::Resolved(target),
                    },
                    Ok(Reachability::ObjectUnknown) | Err(_) => {
                        RecordedWorkAtTarget::PendingCheckpoint {
                            tip,
                            target: JudgedTargetTip::ObjectUnknown,
                        }
                    },
                };
                Ok(work)
            },
            Self::Kept(tip) => repository
                .object_reader()
                .commit(&tip.to_string())
                .map(|_| RecordedWorkAtTarget::Kept(tip))
                .map_err(|_| AmbiguousCheckpoint),
        }
    }
}

/// The landing proof for recorded work in a checkpoint comparison.
enum RecordedWorkAtTarget<'tip> {
    None,
    LandedCheckpoint(&'tip GitObjectId),
    PendingCheckpoint {
        tip:    &'tip GitObjectId,
        target: JudgedTargetTip,
    },
    Kept(&'tip GitObjectId),
}

impl RecordedWorkAtTarget<'_> {
    fn excluded_from(
        &self,
        repository_root: &Path,
        claim: &Reservation,
        range: PhaseCheckpointRange<'_>,
        candidate_target: &GitObjectId,
    ) -> bool {
        match self {
            Self::None | Self::LandedCheckpoint(_) => true,
            Self::PendingCheckpoint { tip, target } => match target {
                JudgedTargetTip::Resolved(target) => {
                    excludes_claim_work(repository_root, claim, tip, range, &[target])
                },
                JudgedTargetTip::ObjectUnknown => {
                    excludes_claim_work(repository_root, claim, tip, range, &[])
                },
            },
            Self::Kept(tip) => {
                excludes_claim_work(repository_root, claim, tip, range, &[candidate_target])
            },
        }
    }
}

impl<'reservation> From<&'reservation Reservation> for PendingWork<'reservation> {
    fn from(reservation: &'reservation Reservation) -> Self {
        match reservation.lifecycle() {
            ReservationLifecycle::Outstanding { protected_tip } => {
                Self::Checkpoint(protected_tip.as_ref())
            },
            ReservationLifecycle::Released {
                disposition: ReleaseDisposition::KeptOnBranch(KeptWorkRelease { work, .. }),
            } => match work {
                KeptWork::Known(tip) => Self::Kept(tip),
                KeptWork::HoldTransfer => Self::None,
                KeptWork::Unknown => Self::Kept(recorded_claim_tip(reservation)),
            },
            ReservationLifecycle::Active | ReservationLifecycle::Released { .. } => Self::None,
        }
    }
}

/// Find later live reservations that used the same checkout.
pub(crate) fn later_holder_claims<'reservations>(
    reservations: &'reservations RetainedReservationSet,
    reservation: &Reservation,
) -> impl Iterator<Item = &'reservations Reservation> {
    let claimed_at = reservation.claimed_at().clone();
    other_checkout_claims(reservations, reservation).filter(move |other| {
        other.claimed_at() > &claimed_at
            && !matches!(other.lifecycle(), ReservationLifecycle::Released { .. })
    })
}

pub(super) fn other_checkout_claims<'reservations>(
    reservations: &'reservations RetainedReservationSet,
    reservation: &Reservation,
) -> impl Iterator<Item = &'reservations Reservation> {
    let worktree = reservation.actor().worktree;
    let id = reservation.id();
    reservations
        .iter()
        .filter(move |other| other.actor().worktree == worktree && other.id() != id)
}

/// The last branch tip that a claim's merge extent observed, or its start when none succeeded.
/// A claim without a checkout can add no work after this tip.
fn recorded_claim_tip(reservation: &Reservation) -> &GitObjectId {
    reservation
        .merge_extent()
        .last_observed_key()
        .map_or_else(|| observed_claim_head(reservation), |key| &key.head)
}

/// Return the commit the checkout had when the claim was recorded.
fn observed_claim_head(reservation: &Reservation) -> &GitObjectId {
    match reservation.head_snapshot() {
        ClaimHeadSnapshot::Branch { head, .. } | ClaimHeadSnapshot::Detached { head } => {
            head.as_ref()
        },
    }
}

fn claim_end<'head>(
    reservation: &'head Reservation,
    head: &'head GitObjectId,
) -> &'head GitObjectId {
    match reservation.lifecycle() {
        ReservationLifecycle::Outstanding { protected_tip } => protected_tip.as_ref(),
        ReservationLifecycle::Active | ReservationLifecycle::Released { .. } => head,
    }
}

pub(super) fn is_ancestor(
    repository_root: &Path,
    ancestor: &GitObjectId,
    tip: &GitObjectId,
) -> bool {
    matches!(
        git::reachability(repository_root, ancestor, tip),
        Ok(Reachability::Ancestor)
    )
}

pub(super) fn owns_scope(
    reservation: &Reservation,
    scope: &ReservationScope,
    path_case: PathCase,
) -> bool {
    reservation
        .scopes()
        .as_slice()
        .iter()
        .any(|declared| declared.contains(scope, path_case))
}

pub(super) fn overlaps_scope(
    reservation: &Reservation,
    scope: &ReservationScope,
    path_case: PathCase,
) -> bool {
    reservation
        .scopes()
        .as_slice()
        .iter()
        .any(|declared| declared.overlaps(scope, path_case))
}

pub(super) fn range_touches_only(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    owns: impl Fn(&ReservationScope) -> bool,
) -> bool {
    git::commit_range_touches_only(repository_root, start, end, |path| {
        file_scope(path).is_some_and(|scope| owns(&scope))
    })
}

pub(super) fn file_scope(path: &[u8]) -> Option<ReservationScope> {
    let path = std::str::from_utf8(path).ok()?.parse().ok()?;
    Some(ReservationScope {
        path,
        kind: ScopeKind::File,
    })
}
