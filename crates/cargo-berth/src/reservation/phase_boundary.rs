//! Commit ownership inferred from recorded phase boundaries.

use std::cmp::Ordering;
use std::path::Path;

use super::KeptWork;
use super::KeptWorkRelease;
use super::ReleaseDisposition;
use super::Reservation;
use super::ReservationLifecycle;
use super::RetainedProtectedTip;
use super::RetainedReservationSet;
use crate::git;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::ReservationScope;
use crate::ledger::ScopeKind;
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
) -> Result<GitObjectId, AmbiguousCheckpoint> {
    let tip = same_checkout_checkpoint_tip(repository, reservations, reservation, head, target)?;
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
        target,
        CheckpointRange::First,
    ) {
        return Err(AmbiguousCheckpoint);
    }
    Ok(tip)
}

fn same_checkout_checkpoint_tip(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    head: &GitObjectId,
    target: &GitObjectId,
) -> Result<GitObjectId, AmbiguousCheckpoint> {
    let start = observed_claim_head(reservation);
    let mut earlier = Vec::new();
    let mut later = None;
    let mut shared_start = None;
    for claim in other_checkout_claims(reservations, reservation) {
        if matches!(claim.lifecycle(), ReservationLifecycle::Released { .. }) {
            if claim.claimed_at() <= reservation.claimed_at()
                && matches!(
                    claim.protected_checkpoint(),
                    RetainedProtectedTip::Retained(_)
                )
                && !matches!(PendingWork::from(claim), PendingWork::None)
            {
                earlier.push(claim);
            }
            continue;
        }
        let boundary = observed_claim_head(claim);
        if boundary == head
            || sibling_activity(repository, claim, reservation) == SiblingActivity::Dormant
        {
            continue;
        }
        // A shared start gives no boundary commit, so the scopes of the commits split the range.
        if boundary == start {
            if shared_start.replace(claim).is_some() {
                return Err(AmbiguousCheckpoint);
            }
            continue;
        }
        if claim.claimed_at() > reservation.claimed_at() {
            if later.replace(claim).is_some() {
                return Err(AmbiguousCheckpoint);
            }
        } else {
            earlier.push(claim);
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
            reservation,
            shared,
            claim_start,
            head,
            target,
            path_case()?,
        )?,
    };
    for claim in other_checkout_claims(reservations, reservation) {
        // The scope split already placed the shared-start claim's commits.
        if shared_start.is_some_and(|shared| shared.id() == claim.id()) {
            continue;
        }
        let Some(pending_tip) = PendingWork::from(claim).resolved_tip(repository)? else {
            continue;
        };
        if range_start != tip
            && !excludes_claim_work(
                repository_root,
                claim,
                pending_tip,
                &range_start,
                &tip,
                target,
            )
        {
            return Err(AmbiguousCheckpoint);
        }
    }
    if earlier.is_empty() && later.is_none() {
        return Ok(tip);
    }
    let path_case = path_case()?;
    if !excludes_earlier_work(
        repository_root,
        reservation,
        &range_start,
        &earlier,
        later,
        &tip,
        path_case,
    ) {
        return Err(AmbiguousCheckpoint);
    }
    if later.is_some_and(|next| {
        !later_claim_owns_suffix(repository_root, reservation, next, &tip, head, path_case)
    }) {
        return Err(AmbiguousCheckpoint);
    }
    Ok(tip)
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
    reservation: &Reservation,
    shared: &Reservation,
    start: &GitObjectId,
    head: &GitObjectId,
    target: &GitObjectId,
    path_case: PathCase,
) -> Result<(GitObjectId, GitObjectId), AmbiguousCheckpoint> {
    let first = match reservation.claimed_at().cmp(shared.claimed_at()) {
        Ordering::Less => SharedStartOwner::Reservation,
        Ordering::Greater => SharedStartOwner::Shared,
        Ordering::Equal => return Err(AmbiguousCheckpoint),
    };
    let commits = git::first_parent_commit_paths(repository_root, start, head, target)
        .ok_or(AmbiguousCheckpoint)?;
    let owners = commits
        .iter()
        .map(|commit| commit_owner(reservation, shared, &commit.paths, path_case))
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
    reservation: &Reservation,
    shared: &Reservation,
    paths: &[Vec<u8>],
    path_case: PathCase,
) -> Result<SharedStartOwner, AmbiguousCheckpoint> {
    let holds_commit = |claim: &Reservation| {
        !paths.is_empty()
            && paths.iter().all(|path| {
                file_scope(path).is_some_and(|scope| owns_scope(claim, &scope, path_case))
            })
    };
    match (holds_commit(reservation), holds_commit(shared)) {
        (true, false) => Ok(SharedStartOwner::Reservation),
        (false, true) => Ok(SharedStartOwner::Shared),
        _ => Err(AmbiguousCheckpoint),
    }
}

fn excludes_earlier_work(
    repository_root: &Path,
    reservation: &Reservation,
    range_start: &GitObjectId,
    earlier: &[&Reservation],
    later: Option<&Reservation>,
    tip: &GitObjectId,
    path_case: PathCase,
) -> bool {
    let reanchored = reservation.reanchored_claim_head();
    range_start == tip
        || is_ancestor(repository_root, range_start, tip)
            && range_touches_only(repository_root, range_start, tip, |scope| {
                (later.is_none() || owns_scope(reservation, scope, path_case))
                    && earlier.iter().all(|claim| match claim.lifecycle() {
                        ReservationLifecycle::Active => !overlaps_scope(claim, scope, path_case),
                        ReservationLifecycle::Outstanding { .. } => {
                            !overlaps_scope(claim, scope, path_case)
                                || reanchored.is_some() && owns_scope(reservation, scope, path_case)
                        },
                        ReservationLifecycle::Released { .. } => true,
                    })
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
    observed_claim_head(next) == checkpoint
        && checkpoint != head
        && is_ancestor(repository_root, checkpoint, head)
        && is_ancestor(repository_root, head, claim_end(next, head))
        && range_touches_only(repository_root, checkpoint, head, |scope| {
            owns_scope(next, scope, path_case) && !overlaps_scope(reservation, scope, path_case)
        })
}

/// Prove that a new checkpoint excludes pending commits from overlapping foreign phases.
pub(crate) fn foreign_ranges_are_disjoint(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    previous: &GitObjectId,
    candidate: &GitObjectId,
    target: &GitObjectId,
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
    checkout_ranges_are_disjoint(
        repository,
        reservation,
        overlapping,
        previous,
        candidate,
        target,
        CheckpointRange::Resnapshot,
    )
}

fn checkout_ranges_are_disjoint<'claim>(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    claims: impl Iterator<Item = &'claim Reservation>,
    previous: &GitObjectId,
    candidate: &GitObjectId,
    target: &GitObjectId,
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
    claims.all(|claim| {
        let excludes_work =
            |tip| excludes_claim_work(repository_root, claim, tip, previous, candidate, target);
        let Ok(pending_tip) = PendingWork::from(claim).resolved_tip(repository) else {
            return false;
        };
        if pending_tip.is_some_and(|tip| !excludes_work(tip)) {
            return false;
        }
        if matches!(claim.lifecycle(), ReservationLifecycle::Released { .. }) {
            return match claim.protected_checkpoint() {
                RetainedProtectedTip::NotCheckpointed => true,
                RetainedProtectedTip::Retained(checkpoint) => {
                    pending_tip == Some(checkpoint.as_ref()) || excludes_work(checkpoint.as_ref())
                },
            };
        }
        let observed =
            registry.classify(reservation.actor().repository, common_git_directory, claim);
        let tip = match (observed.liveness, &observed.head) {
            (
                WorktreeLiveness::Live | WorktreeLiveness::Unavailable,
                WorktreeHead::Resolved(tip),
            ) => tip,
            (WorktreeLiveness::OrphanCandidate | WorktreeLiveness::Orphaned, _) => {
                recorded_claim_tip(claim)
            },
            (WorktreeLiveness::Live | WorktreeLiveness::Unavailable, WorktreeHead::Unavailable)
            | (WorktreeLiveness::Unknown, _) => return false,
        };
        excludes_work(tip)
            || matches!(checkpoint_range, CheckpointRange::First)
                && git::checkout_imported_linear_candidate(
                    repository_root,
                    previous,
                    candidate,
                    tip,
                    target,
                    &[previous, target, observed_claim_head(claim)],
                )
    })
}

fn excludes_claim_work(
    repository_root: &Path,
    claim: &Reservation,
    claim_tip: &GitObjectId,
    previous: &GitObjectId,
    candidate: &GitObjectId,
    target: &GitObjectId,
) -> bool {
    let claim_start = observed_claim_head(claim);
    claim_tip == claim_start
        || git::commit_ranges_are_disjoint(
            repository_root,
            candidate,
            claim_tip,
            &[previous, target, claim_start],
        )
}

/// Work that a candidate checkpoint must exclude.
enum PendingWork<'tip> {
    None,
    Checkpoint(&'tip GitObjectId),
    /// The kept tip, or the last recorded head of a kept release that recorded no tip.
    Kept(&'tip GitObjectId),
}

impl<'tip> PendingWork<'tip> {
    fn resolved_tip(
        self,
        repository: &RepositorySnapshot,
    ) -> Result<Option<&'tip GitObjectId>, AmbiguousCheckpoint> {
        match self {
            Self::None => Ok(None),
            Self::Checkpoint(tip) => Ok(Some(tip)),
            Self::Kept(tip) => repository
                .object_reader()
                .commit(&tip.to_string())
                .map(|_| Some(tip))
                .map_err(|_| AmbiguousCheckpoint),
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

fn other_checkout_claims<'reservations>(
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

fn is_ancestor(repository_root: &Path, ancestor: &GitObjectId, tip: &GitObjectId) -> bool {
    matches!(
        git::reachability(repository_root, ancestor, tip),
        Ok(Reachability::Ancestor)
    )
}

fn owns_scope(reservation: &Reservation, scope: &ReservationScope, path_case: PathCase) -> bool {
    reservation
        .scopes()
        .as_slice()
        .iter()
        .any(|declared| declared.contains(scope, path_case))
}

fn overlaps_scope(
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

fn range_touches_only(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    owns: impl Fn(&ReservationScope) -> bool,
) -> bool {
    git::commit_range_touches_only(repository_root, start, end, |path| {
        file_scope(path).is_some_and(|scope| owns(&scope))
    })
}

fn file_scope(path: &[u8]) -> Option<ReservationScope> {
    let path = std::str::from_utf8(path).ok()?.parse().ok()?;
    Some(ReservationScope {
        path,
        kind: ScopeKind::File,
    })
}
