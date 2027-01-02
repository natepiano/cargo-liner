//! Commit ownership inferred from recorded phase boundaries.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::Path;

use super::phase_group;
use super::phase_group::CheckpointScopeProof;
use super::phase_group::PhaseCheckpointRange;
use super::phase_group::PhaseGroup;
use super::phase_group::PhaseWork;
use super::unprotected_files::UnprotectedLaterFiles;
use crate::edge::JudgedTargetTip;
use crate::git;
use crate::git::BlockingCheckpointClaim;
use crate::git::CheckpointEvidenceStep;
use crate::git::CheckpointPathOwnership;
use crate::git::CheckpointRangeIntersection;
use crate::git::CheckpointRefusal;
use crate::git::CommitPaths;
use crate::git::ForeignCheckpointWork;
use crate::git::GitError;
use crate::git::HistoricalIntegrationCandidateDiscovery;
use crate::git::LocalTargetUpstream;
use crate::git::MergePurpose;
use crate::git::OpenCheckpointOwner;
use crate::git::PathDifferences;
use crate::git::PhaseStartTargetFirstParentHistories;
use crate::git::Reachability;
use crate::git::ReplayedChange;
use crate::git::RepositorySnapshot;
use crate::git::UnownedCheckpointPath;
use crate::git::UnprovedEndedWork;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::ProtectedPhaseStartHead;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::reservation;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::KeptWork;
use crate::reservation::KeptWorkRelease;
use crate::reservation::MergeExtentKey;
use crate::reservation::PriorIntegrationStatus;
use crate::reservation::ProtectedReservationTip;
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

#[derive(Clone, Copy)]
enum CheckpointRange<'events> {
    First(&'events [JournalEvent]),
    Resnapshot,
}

/// A checkpoint that the proof accepts.
pub(crate) struct ProvedCheckpoint {
    pub(crate) tip:              GitObjectId,
    /// The files of the commits that the reservation does not hold.
    pub(crate) unreserved_files: Vec<UnreservedCheckpointFile>,
    pub(super) path_case:        PathCase,
}

/// The commits that a second release examines.
#[derive(Clone, Copy)]
pub(crate) struct LaterCommits<'commit> {
    pub(crate) protected_tip: &'commit GitObjectId,
    pub(crate) head:          &'commit GitObjectId,
    pub(crate) target:        &'commit GitObjectId,
    pub(crate) tip_state:     ProtectedTipState,
}

/// Whether a second release can move the protected tip to later commits.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ProtectedTipState {
    /// The target does not have the work of the tip, or the tip protects no work.
    Movable,
    /// The target has the work of the tip, so the tip stays.
    Landed,
}

/// What a second release does with the commits after the protected checkpoint.
pub(crate) enum LaterCheckpoint {
    /// The new checkpoint protects these commits.
    Moves(ProvedCheckpoint),
    /// The tip is `ProtectedTipState::Landed`, another reservation can own one of these commits,
    /// or none of them changes a file.
    Stays {
        unprotected_files: UnprotectedLaterFiles,
    },
}

/// A file that a checkpoint accepts although the reservation does not hold it.
pub(crate) struct UnreservedCheckpointFile {
    pub(crate) path:    ReservationScopePath,
    /// The other open reservations that hold the file. They keep it.
    pub(crate) holders: Vec<UnreservedFileHolder>,
}

/// Another open reservation that holds an accepted file.
pub(crate) struct UnreservedFileHolder {
    pub(crate) reservation_id: ReservationId,
    pub(crate) worktree_root:  CanonicalWorktreeRoot,
}

/// The claims that protect one commit, because the commit changes a file of each of them.
struct CommitOwners(Vec<ReservationId>);

impl CommitOwners {
    fn include(&self, claim: ReservationId) -> bool { self.0.contains(&claim) }

    fn include_only_first(&self, first: ReservationId, second: ReservationId) -> bool {
        self.include(first) && !self.include(second)
    }
}

/// When a sibling with the same start was claimed, compared with `PhaseGroup::reservation`.
#[derive(Clone, Copy, Eq, PartialEq)]
enum SiblingClaimOrder {
    Earlier,
    Later,
}

/// Select the first checkpoint that excludes other live reservations' work.
pub(crate) fn first_checkpoint(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    head: &GitObjectId,
    target: &GitObjectId,
    repository_trunk: &IntegrationTarget,
    coordination_events: &[JournalEvent],
) -> Result<ProvedCheckpoint, CheckpointRefusal> {
    let path_case = read_checkpoint_path_case(repository)?;
    let group = PhaseGroup::from_claims(reservations, reservation, coordination_events);
    let history = CheckpointLandedHistory::read(repository, target, repository_trunk);
    let checkout_checkpoint_boundaries = checkout_checkpoint_boundaries(
        repository,
        reservations,
        head,
        &history,
        &group,
        path_case,
    )?;
    let (tip, unreserved_paths) = prove_checkpoint_tip(
        repository,
        reservations,
        head,
        &history,
        &group,
        &checkout_checkpoint_boundaries,
        coordination_events,
    )
    .map_err(|refusal| {
        checkout_checkpoint_boundaries
            .outside_claim_work
            .name_in(refusal, repository, target)
    })?;
    Ok(ProvedCheckpoint {
        tip,
        unreserved_files: with_other_holders(
            reservations,
            reservation,
            unreserved_paths,
            path_case,
        ),
        path_case,
    })
}

/// Name the other open reservations that hold each accepted path.
///
/// A holder is of another worktree, a member of the `PhaseGroup`, a sibling with the same start, or
/// a dormant reservation of this worktree.
fn with_other_holders(
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    paths: Vec<ReservationScopePath>,
    path_case: PathCase,
) -> Vec<UnreservedCheckpointFile> {
    let others: Vec<_> = reservations
        .iter()
        .filter(|other| {
            other.id() != reservation.id()
                && !matches!(other.lifecycle(), ReservationLifecycle::Released { .. })
        })
        .collect();
    paths
        .into_iter()
        .map(|path| {
            let scope = ReservationScope::file(path);
            let holders = others
                .iter()
                .filter(|other| overlaps_scope(other, &scope, path_case))
                .map(|other| UnreservedFileHolder {
                    reservation_id: other.id(),
                    worktree_root:  other.worktree_root().clone(),
                })
                .collect();
            UnreservedCheckpointFile {
                path: scope.path,
                holders,
            }
        })
        .collect()
}

impl Reservation {
    /// A kept claim in the same `PhaseGroup` does not enter the shared commit check.
    pub(crate) fn shares_checkpoint_group(
        &self,
        other: &Self,
        reservations: &RetainedReservationSet,
        events: &[JournalEvent],
    ) -> bool {
        PhaseGroup::from_claims(reservations, self, events).contains(other)
    }

    /// `checkpoint_start` uses the new anchor when the claim has one.
    pub(crate) fn checkpoint_start(&self) -> &GitObjectId {
        self.reanchored_claim_head()
            .unwrap_or_else(|| observed_claim_head(self))
    }

    /// A nonempty `PhaseGroup` must own each path after the protecting claim closes.
    pub(crate) fn permits_checkpoint_replay(
        &self,
        reservations: &RetainedReservationSet,
        events: &[JournalEvent],
        repository: &RepositorySnapshot,
        paths: &[Vec<u8>],
    ) -> bool {
        let group = PhaseGroup::from_claims(reservations, self, events);
        if group.is_empty() {
            return true;
        }
        let Ok(case) = read_checkpoint_path_case(repository) else {
            return false;
        };
        paths
            .iter()
            .all(|path| file_scope(path).is_ok_and(|scope| group.owns_scope(&scope, case)))
    }

    /// Return the first claim's paths only if `split_shared_start` can identify both owners.
    pub(crate) fn first_claim_paths(
        &self,
        other: &Self,
        reservations: &RetainedReservationSet,
        events: &[JournalEvent],
        repository: &RepositorySnapshot,
        paths: &[Vec<u8>],
    ) -> Vec<String> {
        if observed_claim_head(self) != observed_claim_head(other)
            || self.claimed_at() == other.claimed_at()
        {
            return Vec::new();
        }
        let group = PhaseGroup::from_claims(reservations, self, events);
        let Ok(case) = read_checkpoint_path_case(repository) else {
            return Vec::new();
        };
        let mut first = Vec::new();
        for path in paths {
            let Ok(scope) = file_scope(path) else {
                return Vec::new();
            };
            let ours = group.owns_scope(&scope, case);
            if ours == owns_scope(other, &scope, case) || scope.path.as_str().contains(['\n', '\r'])
            {
                return Vec::new();
            }
            if ours == (self.claimed_at() < other.claimed_at()) {
                first.push(scope.path.to_string());
            }
        }
        if first.len() == paths.len() {
            first.clear();
        }
        first
    }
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

/// A claim in `ReservationLifecycle::Released`, with its `disposition`.
pub(super) struct EndedClaim<'claim> {
    reservation:         &'claim Reservation,
    release_disposition: &'claim ReleaseDisposition<KeptWorkRelease>,
}

/// The claims of the worktree outside the group that can own a commit of the range.
enum OutsideClaimWork<'claim> {
    /// Only these claims, which ended after the claim of the reservation.
    Ended(Vec<EndedClaim<'claim>>),
    /// These open claims, so no read of the ended claims is necessary.
    Open(Vec<&'claim Reservation>),
}

impl<'claim> OutsideClaimWork<'claim> {
    fn add_ended(&mut self, ended_claim: EndedClaim<'claim>) {
        if let Self::Ended(claims) = self {
            claims.push(ended_claim);
        }
    }

    fn add_open(&mut self, claim: &'claim Reservation) {
        match self {
            Self::Open(claims) => claims.push(claim),
            Self::Ended(_) => *self = Self::Open(vec![claim]),
        }
    }

    /// Add the claims that prevent the acceptance of a path of `refusal`.
    fn name_in(
        &self,
        mut refusal: CheckpointRefusal,
        repository: &RepositorySnapshot,
        target: &GitObjectId,
    ) -> CheckpointRefusal {
        if let CheckpointRefusal::Ownership {
            unowned_paths,
            blocking_claims,
            ..
        } = &mut refusal
            && unowned_paths
                .iter()
                .any(|path| path.protecting_claim().is_none())
        {
            *blocking_claims = match self {
                Self::Open(claims) => claims
                    .iter()
                    .map(|claim| BlockingCheckpointClaim::Open(claim.id()))
                    .collect(),
                Self::Ended(claims) => claims
                    .iter()
                    .filter_map(|ended_claim| {
                        let unproved = prove_ended_work(repository, ended_claim, target).err()?;
                        Some(BlockingCheckpointClaim::Ended(
                            ended_claim.reservation.id(),
                            unproved,
                        ))
                    })
                    .collect(),
            };
        }
        refusal
    }
}

/// Prove that the work of `ended_claim` is on `target`, the target of another reservation.
///
/// The claim can have a different target, so its `release_disposition` alone does not prove this.
/// The commit that recorded the landing is the proof when there is one. If not, the saved commit of
/// the claim is the proof, and `prove_saved_work` accepts its squash or rebase. A claim without a
/// saved commit has no proof.
///
/// Each other commit that berth recorded for the claim must have no more work. These commits are
/// the protected checkpoint, the last HEAD and the tip of the left claim branch. The last HEAD can
/// also hold later commits of another unit. Thus only the files of the claim count, and
/// `Reservation::paths_after_saved_commit` accepts a squash or a rebase.
pub(super) fn prove_ended_work(
    repository: &RepositorySnapshot,
    ended_claim: &EndedClaim<'_>,
    target: &GitObjectId,
) -> Result<(), UnprovedEndedWork> {
    let reservation = ended_claim.reservation;
    let checkpoint = match reservation.protected_checkpoint() {
        RetainedProtectedTip::Retained(tip) => Some(tip.as_ref()),
        RetainedProtectedTip::NotCheckpointed => None,
    };
    let merge_extent_key = reservation.merge_extent().last_observed_key();
    let last_head = merge_extent_key.map(|key| &key.head);
    let left_tip = merge_extent_key
        .and_then(|key| key.left_branch.as_ref())
        .map(|left_branch| &left_branch.tip);
    let recorded = checkpoint.or(last_head);
    let (landing, saved) = match ended_claim.release_disposition {
        ReleaseDisposition::RewrittenIntegration(commit) => (Some(commit.as_ref()), recorded),
        ReleaseDisposition::UnchangedScopes(evidence) => (Some(evidence.target_commit()), recorded),
        ReleaseDisposition::KeptOnBranch(KeptWorkRelease {
            work: KeptWork::Known(tip),
            ..
        }) => (None, Some(tip)),
        ReleaseDisposition::Integrated
        | ReleaseDisposition::KeptOnBranch(_)
        | ReleaseDisposition::Abandoned(_)
        | ReleaseDisposition::RetiredOrphan(_) => (None, recorded),
    };
    match (landing, saved) {
        (Some(landing), _) => prove_landing(repository, landing, target)?,
        (None, Some(saved)) => prove_saved_work(
            repository,
            reservation.phase_start_head(),
            &reservation.landing_scopes(),
            saved,
            target,
        )?,
        (None, None) => return Err(UnprovedEndedWork::NoRecordedCommit),
    }
    let Some(saved) = saved else {
        return Ok(());
    };
    [
        (checkpoint, MergePurpose::KeptCommitProof),
        (last_head, MergePurpose::KeptCommitProof),
        (left_tip, MergePurpose::PreviousClaim),
    ]
    .into_iter()
    .filter_map(|(commit, purpose)| commit.map(|commit| (commit, purpose)))
    .filter(|(commit, _)| *commit != saved)
    .try_for_each(|(commit, purpose)| {
        match reservation.paths_after_saved_commit(repository, saved, target, commit, purpose) {
            Ok(paths) if paths.is_empty() => Ok(()),
            Ok(_) => Err(UnprovedEndedWork::NotOnTarget),
            Err(diagnostic) => Err(unread_ended_work(repository, &[commit, saved], diagnostic)),
        }
    })
}

/// Prove that `target` reaches `landing`, the commit that recorded the landing of a claim.
fn prove_landing(
    repository: &RepositorySnapshot,
    landing: &GitObjectId,
    target: &GitObjectId,
) -> Result<(), UnprovedEndedWork> {
    let diagnostic = match git::reachability(repository.repository_root(), landing, target) {
        Ok(Reachability::Ancestor) => return Ok(()),
        Ok(Reachability::NotAncestor) => return Err(UnprovedEndedWork::NotOnTarget),
        Ok(Reachability::ObjectUnknown) => no_comparison_result(landing, target),
        Err(error) => error.to_string(),
    };
    Err(unread_ended_work(repository, &[landing], diagnostic))
}

/// Prove that `target` has the work of `saved`, or had it in an earlier commit.
///
/// A later edit on the target can change the same lines, so the earlier commit is also a proof.
fn prove_saved_work(
    repository: &RepositorySnapshot,
    phase_start_head: &ProtectedPhaseStartHead,
    landing_scopes: &ReservationScopeSet,
    saved: &GitObjectId,
    target: &GitObjectId,
) -> Result<(), UnprovedEndedWork> {
    let repository_root = repository.repository_root();
    let protected_tip = ProtectedReservationTip::from(saved.clone());
    let prove_on = |trunk: &GitObjectId| {
        let diagnostic = match reservation::integration_status(
            repository_root,
            phase_start_head,
            landing_scopes,
            &protected_tip,
            trunk,
            PriorIntegrationStatus::Unproven,
        ) {
            Ok(IntegrationEvidenceStatus::Integrated { .. }) => return Ok(()),
            Ok(
                IntegrationEvidenceStatus::NotIntegrated
                | IntegrationEvidenceStatus::TrunkRewritten,
            ) => return Err(UnprovedEndedWork::NotOnTarget),
            Ok(IntegrationEvidenceStatus::ObjectUnknown) => no_comparison_result(saved, trunk),
            Err(error) => error.to_string(),
        };
        Err(unread_ended_work(
            repository,
            &[saved, phase_start_head.as_ref()],
            diagnostic,
        ))
    };
    let Err(unproved) = prove_on(target) else {
        return Ok(());
    };
    match git::discover_historical_integration_candidate(
        repository_root,
        phase_start_head.as_ref(),
        landing_scopes,
        saved,
        target,
        &PhaseStartTargetFirstParentHistories::default(),
    ) {
        HistoricalIntegrationCandidateDiscovery::Nominated(commit) => {
            prove_on(&commit).map_err(|earlier| unproved.or(earlier))
        },
        HistoricalIntegrationCandidateDiscovery::NoMatch => Err(unproved),
        HistoricalIntegrationCandidateDiscovery::Unavailable => {
            Err(unproved.or(UnprovedEndedWork::GitFailed(format!(
                "the search for {saved} in the earlier commits of {target} gave no result"
            ))))
        },
    }
}

fn no_comparison_result(commit: &GitObjectId, target: &GitObjectId) -> String {
    format!("the comparison of {commit} with {target} gave no result")
}

/// Why Git could not compare `commits` with a target: a missing one, or `diagnostic`.
fn unread_ended_work(
    repository: &RepositorySnapshot,
    commits: &[&GitObjectId],
    diagnostic: String,
) -> UnprovedEndedWork {
    repository
        .object_reader()
        .first_missing_commit(commits)
        .map_or_else(
            || UnprovedEndedWork::GitFailed(diagnostic),
            |commit| UnprovedEndedWork::MissingCommit(commit.clone()),
        )
}

struct CheckoutCheckpointBoundaries<'claim> {
    earlier:            Vec<EarlierCheckoutWork<'claim>>,
    later:              Vec<&'claim Reservation>,
    /// The open claims outside the group with the same start.
    shared_start:       Vec<&'claim Reservation>,
    recorded_work:      Vec<(&'claim Reservation, RecordedWorkAtTarget<'claim>)>,
    outside_claim_work: OutsideClaimWork<'claim>,
    path_case:          PathCase,
}

fn checkout_checkpoint_boundaries<'claim>(
    repository: &RepositorySnapshot,
    reservations: &'claim RetainedReservationSet,
    head: &GitObjectId,
    history: &CheckpointLandedHistory<'_>,
    group: &PhaseGroup<'claim>,
    path_case: PathCase,
) -> Result<CheckoutCheckpointBoundaries<'claim>, CheckpointRefusal> {
    let reservation = group.reservation;
    let start = observed_claim_head(reservation);
    let mut earlier = Vec::new();
    let mut later = Vec::new();
    let mut shared_start = Vec::new();
    let mut recorded_work = Vec::new();
    let mut outside_claim_work = OutsideClaimWork::Ended(Vec::new());
    for claim in
        other_checkout_claims(reservations, reservation).filter(|claim| !group.contains(claim))
    {
        let work = PendingWork::from(claim).at_target(repository, history.repository_trunk)?;
        let landed_earlier = matches!(work, RecordedWorkAtTarget::LandedCheckpoint(_))
            && claim.claimed_at() <= reservation.claimed_at();
        recorded_work.push((claim, work));
        if landed_earlier {
            outside_claim_work.add_open(claim);
            earlier.push(EarlierCheckoutWork::LandedCheckpoint);
        } else if let ReservationLifecycle::Released { disposition } = claim.lifecycle() {
            if claim.last_activity_at > *reservation.claimed_at() {
                outside_claim_work.add_ended(EndedClaim {
                    reservation:         claim,
                    release_disposition: disposition,
                });
            }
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
            if sibling_activity(repository, claim, reservation) == SiblingActivity::Dormant {
                continue;
            }
            // A claim at the head can hold work that its unit committed before the claim.
            outside_claim_work.add_open(claim);
            let boundary = observed_claim_head(claim);
            if boundary == head {
                continue;
            }
            // Use the scopes to split the range when claims start at the same commit.
            if boundary == start {
                shared_start.push(claim);
            } else if claim.claimed_at() > reservation.claimed_at() {
                later.push(claim);
            } else {
                earlier.push(EarlierCheckoutWork::UnsettledClaim(claim));
            }
        }
    }
    later.sort_unstable_by_key(|claim| claim.claimed_at());
    for pair in later.windows(2) {
        if pair[0].claimed_at() == pair[1].claimed_at() {
            return Err(CheckpointEvidenceStep::ClaimBoundary.refusal(
                head,
                format_args!(
                    "later reservations {} and {} have the same claim time",
                    pair[0].id(),
                    pair[1].id(),
                ),
            ));
        }
    }
    Ok(CheckoutCheckpointBoundaries {
        earlier,
        later,
        shared_start,
        recorded_work,
        outside_claim_work,
        path_case,
    })
}

fn prove_checkpoint_tip(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    head: &GitObjectId,
    history: &CheckpointLandedHistory<'_>,
    group: &PhaseGroup<'_>,
    checkout_checkpoint_boundaries: &CheckoutCheckpointBoundaries<'_>,
    coordination_events: &[JournalEvent],
) -> Result<(GitObjectId, Vec<ReservationScopePath>), CheckpointRefusal> {
    let CheckoutCheckpointBoundaries {
        earlier,
        later,
        shared_start,
        recorded_work,
        outside_claim_work,
        path_case,
    } = checkout_checkpoint_boundaries;
    let reservation = group.reservation;
    let checkpoint_range = CheckpointRange::First(coordination_events);
    let (range_start, tip) = select_checkout_range(
        repository,
        group,
        shared_start,
        later.first().copied(),
        head,
        history.target,
        *path_case,
    )?;
    let range = PhaseCheckpointRange {
        start: &range_start,
        tip: &tip,
        shared_start,
    };
    let range_is_bounded = !group.is_empty() || !earlier.is_empty() || !later.is_empty();
    let scope_proof = if range_is_bounded {
        prove_checkout_scopes(
            repository,
            head,
            history,
            group,
            CheckoutClaims {
                earlier,
                later,
                outside_claim_work,
            },
            range,
            *path_case,
        )
    } else {
        Ok(Vec::new())
    };
    let mut unreserved_paths = Vec::new();
    let (unowned_paths, mut shared_work, unavailable_evidence) = match scope_proof {
        Ok(paths) => {
            unreserved_paths = paths;
            (Vec::new(), Vec::new(), None)
        },
        Err(CheckpointRefusal::Ownership {
            unowned_paths,
            foreign_work,
            ..
        }) => (unowned_paths, foreign_work, None),
        Err(error @ CheckpointRefusal::UnavailableEvidence(_)) => {
            (Vec::new(), Vec::new(), Some(error))
        },
        Err(error) => return Err(error),
    };
    shared_work.extend(shared_recorded_work(
        repository.repository_root(),
        recorded_work,
        range,
        checkpoint_range,
        history.target,
    )?);
    let foreign = reservations.iter().filter(|other| {
        other.actor().worktree != reservation.actor().worktree && has_pending_work(other)
    });
    let other_checkouts = foreign_checkpoint_work(
        repository,
        reservation,
        foreign,
        observed_claim_head(reservation),
        &tip,
        history,
        checkpoint_range,
    );
    let pending_evidence = match other_checkouts {
        Ok(findings) => {
            shared_work.extend(findings);
            None
        },
        Err(error) => Some(error),
    };
    if !shared_work
        .iter()
        .any(|finding| finding.open_owner.is_some())
        && let Some(error) = unavailable_evidence.or(pending_evidence)
    {
        return Err(error);
    }
    CheckpointRefusal::check_ownership(unowned_paths, shared_work)?;
    // An unknown holder can own a path that no scope can hold, so its refusal comes first.
    if !range_is_bounded {
        unreserved_paths =
            group.unreserved_paths(repository, range, &history.tips(), *path_case)?;
    }
    Ok((tip, unreserved_paths))
}

/// Find the commits of `range` that the recorded work of another claim of this worktree contains.
fn shared_recorded_work(
    repository_root: &Path,
    recorded_work: &[(&Reservation, RecordedWorkAtTarget<'_>)],
    range: PhaseCheckpointRange<'_>,
    checkpoint_range: CheckpointRange<'_>,
    target: &GitObjectId,
) -> Result<Vec<ForeignCheckpointWork>, CheckpointRefusal> {
    let mut findings = Vec::new();
    if range.start == range.tip {
        return Ok(findings);
    }
    for (claim, work) in recorded_work {
        // The scope split already placed the commits of each claim with the same start.
        if range
            .shared_start
            .iter()
            .any(|shared| shared.id() == claim.id())
        {
            continue;
        }
        if let Some(shared) = work.shared_with(repository_root, claim, range, target)? {
            findings.push(shared.finding(claim, checkpoint_range));
        }
    }
    Ok(findings)
}

fn select_checkout_range(
    repository: &RepositorySnapshot,
    group: &PhaseGroup<'_>,
    shared_start: &[&Reservation],
    later: Option<&Reservation>,
    head: &GitObjectId,
    target: &GitObjectId,
    path_case: PathCase,
) -> Result<(GitObjectId, GitObjectId), CheckpointRefusal> {
    let start = observed_claim_head(group.reservation);
    let claim_start = group.reservation.reanchored_claim_head().unwrap_or(start);
    let Some(shared) = shared_start.first() else {
        return Ok((
            claim_start.clone(),
            later.map_or(head, observed_claim_head).clone(),
        ));
    };
    if let Some(next) = later {
        return Err(CheckpointEvidenceStep::ClaimBoundary.refusal(
            format_args!("{start} through {head}"),
            format_args!(
                "reservation {} shares the start and later reservation {} supplies another boundary",
                shared.id(),
                next.id(),
            ),
        ));
    }
    match split_shared_start(
        repository,
        group,
        shared_start,
        claim_start,
        head,
        target,
        path_case,
    )? {
        SharedStartSplit::PendingWork { start, tip } => Ok((start, tip)),
        SharedStartSplit::NoPendingWork { landed } => {
            let tip = last_landed_work(
                repository.repository_root(),
                group,
                claim_start,
                landed,
                path_case,
            )?;
            Ok((claim_start.clone(), tip))
        },
    }
}

/// Find the last commit of the group after `start` through `landed`, or return `start`.
///
/// The target reaches `landed`, so these commits need no proof of an owner. A path that no scope
/// can hold is not a file of the group.
fn last_landed_work(
    repository_root: &Path,
    group: &PhaseGroup<'_>,
    start: &GitObjectId,
    landed: GitObjectId,
    path_case: PathCase,
) -> Result<GitObjectId, CheckpointRefusal> {
    if landed == *start {
        return Ok(landed);
    }
    let commits = git::first_parent_commit_paths(repository_root, start, &landed, &[])?;
    Ok(commits
        .into_iter()
        .rfind(|commit| {
            commit
                .paths
                .iter()
                .any(|path| file_scope(path).is_ok_and(|scope| group.owns_scope(&scope, path_case)))
        })
        .map_or_else(|| start.clone(), |commit| commit.id))
}

/// The claims of the worktree outside the group that bound a checkpoint range.
#[derive(Clone, Copy)]
struct CheckoutClaims<'claims> {
    earlier:            &'claims [EarlierCheckoutWork<'claims>],
    later:              &'claims [&'claims Reservation],
    outside_claim_work: &'claims OutsideClaimWork<'claims>,
}

/// Prove the scopes of `range` and of each later claim.
///
/// Return the accepted paths that the reservation does not hold.
fn prove_checkout_scopes(
    repository: &RepositorySnapshot,
    head: &GitObjectId,
    history: &CheckpointLandedHistory<'_>,
    group: &PhaseGroup<'_>,
    claims: CheckoutClaims<'_>,
    range: PhaseCheckpointRange<'_>,
    path_case: PathCase,
) -> Result<Vec<ReservationScopePath>, CheckpointRefusal> {
    let CheckoutClaims {
        earlier,
        later,
        outside_claim_work,
    } = claims;
    let repository_root = repository.repository_root();
    let landed = history.tips();
    let require_owned_scope = !group.is_empty()
        || !later.is_empty()
        || earlier
            .iter()
            .any(|work| matches!(work, EarlierCheckoutWork::LandedCheckpoint));
    let proof = match (require_owned_scope, outside_claim_work) {
        (true, OutsideClaimWork::Ended(ended)) => CheckpointScopeProof::AcceptOwnLine {
            target: history.target,
            ended,
        },
        (true, OutsideClaimWork::Open(_)) => CheckpointScopeProof::RequireOwnership,
        (false, _) => CheckpointScopeProof::ExcludeEarlierWork,
    };
    let unreserved_paths =
        group.prove_range(repository, range, proof, &landed, path_case, |scope| {
            earlier_protecting_claim(group, scope, earlier, path_case)
        })?;
    // Each later claim must own its interval up to the next claim or HEAD.
    let mut start = range.tip;
    for (index, next) in later.iter().enumerate() {
        let end = later
            .get(index + 1)
            .map_or(head, |claim| observed_claim_head(claim));
        prove_later_claim_bounds_suffix(repository_root, next, start, end)?;
        git::unlanded_commit_paths_fit(repository_root, start, end, &landed, |_, path| {
            let scope = file_scope(path)?;
            Ok(
                if owns_scope(next, &scope, path_case)
                    && !group.overlaps_scope(&scope, path_case)
                    && !later.iter().any(|other| {
                        other.id() != next.id() && overlaps_scope(other, &scope, path_case)
                    })
                {
                    CheckpointPathOwnership::Owned
                } else {
                    CheckpointPathOwnership::OutsideLaterClaim(scope.path)
                },
            )
        })?;
        start = end;
    }
    Ok(unreserved_paths)
}

fn read_checkpoint_path_case(
    repository: &RepositorySnapshot,
) -> Result<PathCase, CheckpointRefusal> {
    let common = repository.context().common_git_directory();
    PathCase::read(common).map_err(|error| CheckpointRefusal::path_case(&error))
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

/// The work of one claim in the range that it shares with claims of the same start.
enum SharedStartSplit {
    /// The range of the claim's commits that the target does not reach.
    PendingWork {
        start: GitObjectId,
        tip:   GitObjectId,
    },
    /// The target reaches each commit of the claim, or the claim has no commit.
    NoPendingWork {
        /// The last first-parent commit that the target reaches, or the start of the range.
        landed: GitObjectId,
    },
}

/// Split the range of claims with one start by the scopes each commit touches.
///
/// Commits that the target reaches are not phase work, and `CommitPaths::phase_work` leaves out
/// commits without a file and what a merge of the target brought. Each other commit must fit the
/// scope of one claim, and it is work of each claim that holds a file it changes. Between
/// `reservation` and each sibling, the commits of only the earlier claim must come before those of
/// only the later claim. The range of `reservation` ends at its last commit, before the next commit
/// of only a sibling. With an earlier sibling, the range starts before its first commit.
///
/// A second release starts at the protected tip, so it checks the order only for the commits after
/// that tip.
fn split_shared_start(
    repository: &RepositorySnapshot,
    group: &PhaseGroup<'_>,
    siblings: &[&Reservation],
    start: &GitObjectId,
    head: &GitObjectId,
    target: &GitObjectId,
    path_case: PathCase,
) -> Result<SharedStartSplit, CheckpointRefusal> {
    let reservation = group.reservation;
    let ordered_siblings = order_siblings(reservation, siblings, start)?;
    // No commit is before a root commit, so its boundary is `start`.
    let boundary = |commit: Option<&CommitPaths>| {
        commit
            .map_or(head, |commit| commit.first_parent().unwrap_or(start))
            .clone()
    };
    let pending =
        git::first_parent_commit_paths(repository.repository_root(), start, head, &[target])?;
    let landed = boundary(pending.first());
    let commits = pending
        .into_iter()
        .filter_map(|commit| commit.phase_work(repository, target).transpose())
        .collect::<Result<Vec<_>, _>>()?;
    let owners = read_commit_owners(group, siblings, &commits, path_case)?;
    for &(sibling, sibling_claim_order) in &ordered_siblings {
        let Some(blocking) = interleaved_commit(&owners, reservation, sibling, sibling_claim_order)
        else {
            continue;
        };
        let blocked = commits.get(blocking).ok_or_else(|| {
            CheckpointEvidenceStep::ClaimBoundary.refusal(
                format_args!("{start} through {head}"),
                format_args!("the commit list has no entry at index {blocking}"),
            )
        })?;
        CheckpointRefusal::check_ownership(
            Vec::new(),
            vec![ForeignCheckpointWork {
                reservation_id: sibling.id(),
                commit:         blocked.id.clone(),
                open_owner:     None,
            }],
        )?;
    }
    let protects = |commit_owners: &CommitOwners| commit_owners.include(reservation.id());
    let (Some(first_own), Some(last_own)) = (
        owners.iter().position(protects),
        owners.iter().rposition(protects),
    ) else {
        return Ok(SharedStartSplit::NoPendingWork { landed });
    };
    let has_earlier_sibling = ordered_siblings
        .iter()
        .any(|&(_, sibling_claim_order)| sibling_claim_order == SiblingClaimOrder::Earlier);
    let range_start = if has_earlier_sibling {
        boundary(commits.get(first_own))
    } else {
        start.clone()
    };
    Ok(SharedStartSplit::PendingWork {
        start: range_start,
        tip:   boundary(commits.get(last_own + 1)),
    })
}

/// Name the claims that protect each of `commits`.
///
/// The refusal has one finding for each sibling that holds a path of a commit without an owner.
fn read_commit_owners(
    group: &PhaseGroup<'_>,
    siblings: &[&Reservation],
    commits: &[CommitPaths],
    path_case: PathCase,
) -> Result<Vec<CommitOwners>, CheckpointRefusal> {
    let mut owners = Vec::with_capacity(commits.len());
    let mut unowned_paths = Vec::new();
    for commit in commits {
        // Only a merge with a commit that the target does not reach stays listed without a file.
        if commit.paths.is_empty() {
            return Err(CheckpointEvidenceStep::MergeWithoutFiles.refusal(
                &commit.id,
                "the merge changes no file, so its files do not show its owner",
            ));
        }
        let scopes = commit
            .paths
            .iter()
            .map(|path| file_scope(path))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(commit_owners) = commit_owners(group, siblings, &scopes, path_case) {
            owners.push(commit_owners);
            continue;
        }
        for scope in scopes {
            let mut findings = siblings
                .iter()
                .filter(|sibling| owns_scope(sibling, &scope, path_case))
                .map(|sibling| {
                    UnownedCheckpointPath::protected_by(
                        sibling.id(),
                        &commit.id,
                        scope.path.clone(),
                    )
                })
                .collect::<Vec<_>>();
            if findings.is_empty() && !group.owns_scope(&scope, path_case) {
                findings.push(commit.unheld_path(scope.path));
            }
            unowned_paths.extend(findings);
        }
    }
    CheckpointRefusal::check_ownership(unowned_paths, Vec::new())?;
    Ok(owners)
}

/// Give each sibling its `SiblingClaimOrder`.
///
/// Refuse a sibling with the claim time of `reservation`, because the times order the commits.
fn order_siblings<'claim>(
    reservation: &Reservation,
    siblings: &[&'claim Reservation],
    start: &GitObjectId,
) -> Result<Vec<(&'claim Reservation, SiblingClaimOrder)>, CheckpointRefusal> {
    siblings
        .iter()
        .map(
            |&sibling| match sibling.claimed_at().cmp(reservation.claimed_at()) {
                Ordering::Less => Ok((sibling, SiblingClaimOrder::Earlier)),
                Ordering::Greater => Ok((sibling, SiblingClaimOrder::Later)),
                Ordering::Equal => Err(CheckpointEvidenceStep::ClaimBoundary.refusal(
                    start,
                    format_args!("reservation {} has the same claim time", sibling.id()),
                )),
            },
        )
        .collect()
}

/// The index of the commit that prevents one range for `reservation` beside `sibling`.
///
/// That commit is of only `sibling`, and it breaks the order of the claim times, which
/// `sibling_claim_order` gives.
fn interleaved_commit(
    owners: &[CommitOwners],
    reservation: &Reservation,
    sibling: &Reservation,
    sibling_claim_order: SiblingClaimOrder,
) -> Option<usize> {
    let of_reservation = |commit_owners: &CommitOwners| {
        commit_owners.include_only_first(reservation.id(), sibling.id())
    };
    let of_sibling = |commit_owners: &CommitOwners| {
        commit_owners.include_only_first(sibling.id(), reservation.id())
    };
    match sibling_claim_order {
        SiblingClaimOrder::Later => {
            let first_of_sibling = owners.iter().position(of_sibling)?;
            owners
                .iter()
                .skip(first_of_sibling)
                .any(of_reservation)
                .then_some(first_of_sibling)
        },
        SiblingClaimOrder::Earlier => {
            let first_of_reservation = owners.iter().position(of_reservation)?;
            owners
                .iter()
                .skip(first_of_reservation)
                .position(of_sibling)
                .map(|offset| first_of_reservation + offset)
        },
    }
}

/// Name the claims that protect one commit.
///
/// One claim must hold every path of the commit. A commit that fits no claim has no owner.
fn commit_owners(
    group: &PhaseGroup<'_>,
    siblings: &[&Reservation],
    scopes: &[ReservationScope],
    path_case: PathCase,
) -> Option<CommitOwners> {
    let ours = |scope: &ReservationScope| group.owns_scope(scope, path_case);
    let fits_sibling = |sibling: &&Reservation| {
        scopes
            .iter()
            .all(|scope| owns_scope(sibling, scope, path_case))
    };
    if !(scopes.iter().all(ours) || siblings.iter().any(fits_sibling)) {
        return None;
    }
    let touches_sibling = |sibling: &&&Reservation| {
        scopes
            .iter()
            .any(|scope| owns_scope(sibling, scope, path_case))
    };
    let own = scopes.iter().any(ours).then(|| group.reservation.id());
    let of_siblings = siblings
        .iter()
        .filter(touches_sibling)
        .map(|sibling| sibling.id());
    Some(CommitOwners(own.into_iter().chain(of_siblings).collect()))
}

/// The work from an earlier claim that can affect the checkpoint proof.
enum EarlierCheckoutWork<'claim> {
    LandedCheckpoint,
    UnsettledClaim(&'claim Reservation),
}

fn earlier_protecting_claim(
    group: &PhaseGroup<'_>,
    scope: &ReservationScope,
    earlier: &[EarlierCheckoutWork<'_>],
    path_case: PathCase,
) -> Option<ReservationId> {
    let reanchored = group.reservation.reanchored_claim_head();
    earlier.iter().find_map(|work| {
        let EarlierCheckoutWork::UnsettledClaim(claim) = work else {
            return None;
        };
        let excludes = match claim.lifecycle() {
            ReservationLifecycle::Active => !overlaps_scope(claim, scope, path_case),
            ReservationLifecycle::Outstanding { .. } => {
                !overlaps_scope(claim, scope, path_case)
                    || reanchored.is_some() && group.owns_scope(scope, path_case)
            },
            ReservationLifecycle::Released { .. } => true,
        };
        (!excludes).then(|| claim.id())
    })
}

/// The target and the holder must contain the later claim's observed start.
/// A start at the checkpoint cannot distinguish an earlier pending edit.
pub(crate) fn later_claim_protects_paths(
    repository_root: &Path,
    owner: &Reservation,
    checkpoint: &GitObjectId,
    key: &MergeExtentKey,
    scopes: &ReservationScopeSet,
    path_case: PathCase,
) -> Result<bool, CheckpointRefusal> {
    let start = observed_claim_head(owner);
    Ok(start != checkpoint
        && start != &key.head
        && scopes
            .as_slice()
            .iter()
            .all(|scope| owns_scope(owner, scope, path_case))
        && git::checkpoint_ancestry(repository_root, checkpoint, start)?
        && git::checkpoint_ancestry(repository_root, start, &key.trunk)?
        && git::checkpoint_ancestry(repository_root, start, &key.head)?)
}

/// Prove that the next live phase owns all commits after the earlier checkpoint.
pub(crate) fn later_claim_owns_suffix(
    repository_root: &Path,
    reservation: &Reservation,
    next: &Reservation,
    checkpoint: &GitObjectId,
    head: &GitObjectId,
    path_case: PathCase,
) -> Result<bool, CheckpointRefusal> {
    if observed_claim_head(next) != checkpoint
        || checkpoint == head
        || !git::checkpoint_ancestry(repository_root, checkpoint, head)?
        || !git::checkpoint_ancestry(repository_root, head, claim_end(next, head))?
    {
        return Ok(false);
    }
    range_touches_only(repository_root, checkpoint, head, |scope| {
        owns_scope(next, scope, path_case) && !overlaps_scope(reservation, scope, path_case)
    })
}

pub(crate) fn prove_later_claim_bounds_suffix(
    repository_root: &Path,
    next: &Reservation,
    checkpoint: &GitObjectId,
    head: &GitObjectId,
) -> Result<(), CheckpointRefusal> {
    let step = CheckpointEvidenceStep::LaterClaimBoundary;
    let later_start = observed_claim_head(next);
    if later_start != checkpoint {
        return Err(step.refusal(
            checkpoint,
            format_args!("later reservation {} starts at {later_start}", next.id()),
        ));
    }
    if checkpoint == head {
        return Err(step.refusal(
            head,
            format_args!("later reservation {} starts at HEAD", next.id()),
        ));
    }
    git::require_checkpoint_ancestry(repository_root, checkpoint, head)?;
    git::require_checkpoint_ancestry(repository_root, head, claim_end(next, head))
}

/// Select the checkpoint of a second release, from `protected_tip` through `head`.
///
/// A tip in `ProtectedTipState::Landed` stays. A commit is work of `reservation` unless a boundary
/// shows that it can be work of another claim. A claim of another worktree that only holds a
/// changed file does not stop the move, because it did not make the commit. A file that
/// `reservation` does not hold is accepted only when no other claim of this worktree can own it, or
/// when a claim with the same start holds it.
pub(crate) fn later_checkpoint(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    later_commits: LaterCommits<'_>,
    repository_trunk: &IntegrationTarget,
) -> Result<LaterCheckpoint, CheckpointRefusal> {
    let LaterCommits {
        protected_tip,
        head,
        target,
        tip_state,
    } = later_commits;
    let history = CheckpointLandedHistory::read(repository, target, repository_trunk);
    let PhaseWork { off_line, files } =
        PhaseWork::read(repository, protected_tip, head, &history.tips())?;
    let path_case = read_checkpoint_path_case(repository)?;
    let siblings: Vec<_> = other_checkout_claims(reservations, reservation)
        .filter(|other| {
            (other.claimed_at() >= reservation.claimed_at()
                || !matches!(other.lifecycle(), ReservationLifecycle::Released { .. }))
                && sibling_activity(repository, other, reservation) == SiblingActivity::Live
        })
        .collect();
    let later_range = PhaseCheckpointRange {
        start:        protected_tip,
        tip:          head,
        shared_start: &[],
    };
    let stays = || LaterCheckpoint::Stays {
        unprotected_files: UnprotectedLaterFiles::read(
            repository.repository_root(),
            &siblings,
            reservations.iter().filter(|other| {
                other.actor().worktree != reservation.actor().worktree
                    && !matches!(other.lifecycle(), ReservationLifecycle::Released { .. })
            }),
            later_range,
            target,
            files.clone(),
            path_case,
        ),
    };
    if tip_state == ProtectedTipState::Landed || files.is_empty() || off_line.is_some() {
        return Ok(stays());
    }
    let Some(OwnLaterWork {
        tip,
        unreserved_paths,
    }) = own_later_work(
        repository,
        reservation,
        &siblings,
        later_range,
        &files,
        &history,
        path_case,
    )?
    else {
        return Ok(stays());
    };
    // An unreserved file has no scope that shows its owner, so each foreign claim counts.
    let foreign = reservations.iter().filter(|other| {
        let released = matches!(other.lifecycle(), ReservationLifecycle::Released { .. });
        other.actor().worktree != reservation.actor().worktree
            && if unreserved_paths.is_empty() {
                !released
                    && other
                        .scopes()
                        .as_slice()
                        .iter()
                        .any(|scope| overlaps_scope(reservation, scope, path_case))
            } else {
                has_pending_work(other)
            }
    });
    let foreign_work = foreign_checkpoint_work(
        repository,
        reservation,
        foreign,
        protected_tip,
        &tip,
        &history,
        CheckpointRange::Resnapshot,
    )?;
    if !foreign_work.is_empty() {
        return Ok(stays());
    }
    Ok(LaterCheckpoint::Moves(ProvedCheckpoint {
        tip,
        unreserved_files: with_other_holders(
            reservations,
            reservation,
            unreserved_paths,
            path_case,
        ),
        path_case,
    }))
}

/// The commits after a protected tip that are work of the reservation.
struct OwnLaterWork {
    tip:              GitObjectId,
    /// The changed files that the reservation does not hold.
    unreserved_paths: Vec<ReservationScopePath>,
}

/// Select the commits of `range` that the checkpoint of `reservation` can protect.
///
/// `files` are the changed files of `range`. When a claim with the same start holds one of them,
/// `split_shared_start` gives the last commit of `reservation`. Return `None` when `range` has no
/// such commit, or when another claim of `siblings` can own a commit.
fn own_later_work(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    siblings: &[&Reservation],
    range: PhaseCheckpointRange<'_>,
    files: &[ReservationScope],
    history: &CheckpointLandedHistory<'_>,
    path_case: PathCase,
) -> Result<Option<OwnLaterWork>, CheckpointRefusal> {
    let unreserved_paths = |files: &[ReservationScope]| {
        files
            .iter()
            .filter(|scope| !owns_scope(reservation, scope, path_case))
            .map(|scope| scope.path.clone())
            .collect::<Vec<_>>()
    };
    let holders: Vec<_> = siblings
        .iter()
        .copied()
        .filter(|sibling| {
            files
                .iter()
                .any(|scope| overlaps_scope(sibling, scope, path_case))
        })
        .collect();
    if holders.is_empty() {
        let unreserved_paths = unreserved_paths(files);
        return Ok(
            (unreserved_paths.is_empty() || siblings.is_empty()).then(|| OwnLaterWork {
                tip: range.tip.clone(),
                unreserved_paths,
            }),
        );
    }
    let claim_head = observed_claim_head(reservation);
    if holders.iter().any(|holder| {
        matches!(holder.lifecycle(), ReservationLifecycle::Released { .. })
            || observed_claim_head(holder) != claim_head
    }) {
        return Ok(None);
    }
    let (start, tip) = match split_shared_start(
        repository,
        &PhaseGroup::alone(reservation),
        &holders,
        range.start,
        range.tip,
        history.target,
        path_case,
    ) {
        Ok(SharedStartSplit::PendingWork { start, tip }) => (start, tip),
        Ok(SharedStartSplit::NoPendingWork { .. }) | Err(CheckpointRefusal::Ownership { .. }) => {
            return Ok(None);
        },
        Err(refusal) => return Err(refusal),
    };
    let own_work = PhaseWork::read(repository, &start, &tip, &history.tips())?;
    Ok(Some(OwnLaterWork {
        tip,
        unreserved_paths: unreserved_paths(&own_work.files),
    }))
}

/// Whether `head` has a commit that the target, the trunk and the upstream of the trunk do not
/// have.
///
/// When Git gives no answer, the function returns `false`.
pub(crate) fn has_unlanded_commits(
    repository: &RepositorySnapshot,
    head: &GitObjectId,
    target: &GitObjectId,
    repository_trunk: &IntegrationTarget,
) -> bool {
    CheckpointLandedHistory::read(repository, target, repository_trunk)
        .tips()
        .into_iter()
        .all(|tip| {
            matches!(
                git::reachability(repository.repository_root(), head, tip),
                Ok(Reachability::NotAncestor)
            )
        })
}

/// The start and the accepted files of a checkpoint that moves to rewritten commits.
pub(crate) struct RewrittenCheckpoint {
    /// The landing proof compares only the commits after this commit.
    pub(crate) phase_start_head: GitObjectId,
    pub(crate) accepted_files:   Vec<ReservationScopePath>,
}

/// The commits after a rewrite that replace a checkpoint.
pub(crate) struct RewrittenRange<'commit> {
    /// The parent of the first commit that replaces a released commit.
    pub(crate) start:         &'commit GitObjectId,
    pub(crate) tip:           &'commit GitObjectId,
    /// The later commits that a rebase put below `start`.
    pub(crate) lower_commits: Vec<GitObjectId>,
}

/// One rewritten commit and the files that it changed.
struct RewrittenCommitFiles {
    id:           GitObjectId,
    /// The parent of a commit below `RewrittenRange::start`. A commit of the range and a root
    /// commit have none here, because they do not move the start.
    lower_parent: Option<GitObjectId>,
    files:        Vec<ReservationScope>,
}

/// Select the checkpoint of `reservation` for the commits of `range`.
///
/// If a commit of `lower_commits` changed a file that `reservation` does not hold, the checkpoint
/// starts before that commit. A root commit has no parent, so the start does not move below it.
///
/// A commit that only sibling claims protect does not count (`sibling_commits`). Another claim can
/// still own an accepted file of a commit that counts. The list delays the end of `reservation`
/// until the target has the file. Until then, it can also block the other claim.
///
/// `protected_by` gives the commits of its list that have work which the claim protects.
pub(crate) fn rewritten_checkpoint(
    repository: &RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    range: &RewrittenRange<'_>,
    target: &GitObjectId,
    repository_trunk: &IntegrationTarget,
    protected_by: impl Fn(
        &Reservation,
        &[&GitObjectId],
    ) -> Result<HashSet<GitObjectId>, CheckpointRefusal>,
) -> Result<RewrittenCheckpoint, CheckpointRefusal> {
    let path_case = read_checkpoint_path_case(repository)?;
    let history = CheckpointLandedHistory::read(repository, target, repository_trunk);
    let commits = rewritten_commit_files(repository, reservation, range, &history.tips())?;
    let siblings = other_checkout_claims(reservations, reservation)
        .filter(|claim| !matches!(claim.lifecycle(), ReservationLifecycle::Released { .. }));
    let sibling_work = sibling_commits(reservation, siblings, &commits, path_case, protected_by)?;
    let mut checkpoint = RewrittenCheckpoint {
        phase_start_head: range.start.clone(),
        accepted_files:   Vec::new(),
    };
    for commit in commits.into_iter().rev() {
        if sibling_work.contains(&commit.id) {
            continue;
        }
        let files = phase_group::unheld_files(commit.files, reservation, path_case);
        if files.is_empty() {
            continue;
        }
        if let Some(lower_parent) = commit.lower_parent {
            checkpoint.phase_start_head = lower_parent;
        }
        for file in files {
            if !checkpoint.accepted_files.contains(&file) {
                checkpoint.accepted_files.push(file);
            }
        }
    }
    Ok(checkpoint)
}

/// Read the files of the commits of `range` and of its `lower_commits`, oldest first.
fn rewritten_commit_files(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    range: &RewrittenRange<'_>,
    landed: &[&GitObjectId],
) -> Result<Vec<RewrittenCommitFiles>, CheckpointRefusal> {
    let start = if range.lower_commits.is_empty() {
        range.start
    } else {
        reservation.phase_start_head().as_ref()
    };
    let commits =
        git::first_parent_commit_paths(repository.repository_root(), start, range.tip, landed)?;
    let lower_count = commits
        .iter()
        .position(|commit| commit.id == *range.start)
        .map_or(0, |start_index| start_index + 1);
    commits
        .into_iter()
        .enumerate()
        .filter(|(index, commit)| *index >= lower_count || range.lower_commits.contains(&commit.id))
        .map(|(index, commit)| {
            Ok(RewrittenCommitFiles {
                id:           commit.id.clone(),
                lower_parent: commit
                    .first_parent()
                    .filter(|_| index < lower_count)
                    .cloned(),
                files:        phase_group::changed_files(repository, [commit], landed)?,
            })
        })
        .collect()
}

/// List each of `commits` that only `siblings` of `reservation` protect.
///
/// For each file of such a commit, a sibling holds the file and protects the commit. A commit that
/// also changed a file of `reservation`, or a file without such a sibling, is not in the list.
fn sibling_commits<'claim>(
    reservation: &Reservation,
    siblings: impl Iterator<Item = &'claim Reservation>,
    commits: &[RewrittenCommitFiles],
    path_case: PathCase,
    protected_by: impl Fn(
        &Reservation,
        &[&GitObjectId],
    ) -> Result<HashSet<GitObjectId>, CheckpointRefusal>,
) -> Result<HashSet<GitObjectId>, CheckpointRefusal> {
    let holds_a_file = |commit: &&RewrittenCommitFiles| {
        commit
            .files
            .iter()
            .any(|file| owns_scope(reservation, file, path_case))
    };
    let foreign = commits
        .iter()
        .filter(|commit| !commit.files.is_empty() && !holds_a_file(commit))
        .collect::<Vec<_>>();
    let mut unprotected = foreign
        .iter()
        .copied()
        .flat_map(|commit| commit.files.iter().map(move |file| (&commit.id, file)))
        .collect::<Vec<_>>();
    for sibling in siblings {
        let held = unprotected
            .iter()
            .filter(|(_, file)| owns_scope(sibling, file, path_case))
            .map(|(commit, _)| *commit)
            .collect::<Vec<_>>();
        if held.is_empty() {
            continue;
        }
        let protected = protected_by(sibling, &held)?;
        unprotected.retain(|(commit, file)| {
            !protected.contains(*commit) || !owns_scope(sibling, file, path_case)
        });
    }
    Ok(foreign
        .into_iter()
        .map(|commit| &commit.id)
        .filter(|id| unprotected.iter().all(|(commit, _)| commit != id))
        .cloned()
        .collect())
}

/// Whether `claim` is open, or ended with work that is not on its target.
fn has_pending_work(claim: &Reservation) -> bool {
    !matches!(claim.lifecycle(), ReservationLifecycle::Released { .. })
        || !matches!(PendingWork::from(claim), PendingWork::None)
}

fn foreign_checkpoint_work<'claim>(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    claims: impl Iterator<Item = &'claim Reservation>,
    previous: &GitObjectId,
    candidate: &GitObjectId,
    history: &CheckpointLandedHistory<'_>,
    checkpoint_range: CheckpointRange<'_>,
) -> Result<Vec<ForeignCheckpointWork>, CheckpointRefusal> {
    let mut claims = claims.peekable();
    if previous == candidate || claims.peek().is_none() {
        return Ok(Vec::new());
    }
    let registry = WorktreeRegistry::read(repository).map_err(|error| {
        CheckpointEvidenceStep::WorktreeRegistry
            .refusal(repository.repository_root().display(), error)
    })?;
    let comparison = ForeignCheckpointComparison {
        repository,
        registry: &registry,
        reservation,
        range: PhaseCheckpointRange {
            start:        previous,
            tip:          candidate,
            shared_start: &[],
        },
        history,
        checkpoint_range,
    };
    let mut conflicts = Vec::new();
    for claim in claims {
        if let Some(shared) = comparison.intersection(claim)? {
            conflicts.push(shared.finding(claim, checkpoint_range));
            if matches!(checkpoint_range, CheckpointRange::Resnapshot) {
                break;
            }
        }
    }
    Ok(conflicts)
}

/// The evidence used to compare a checkpoint range with each other checkout.
struct ForeignCheckpointComparison<'review> {
    repository:       &'review RepositorySnapshot,
    registry:         &'review WorktreeRegistry,
    reservation:      &'review Reservation,
    range:            PhaseCheckpointRange<'review>,
    history:          &'review CheckpointLandedHistory<'review>,
    checkpoint_range: CheckpointRange<'review>,
}

impl ForeignCheckpointComparison<'_> {
    fn intersection(
        &self,
        claim: &Reservation,
    ) -> Result<Option<SharedCheckpointWork>, CheckpointRefusal> {
        let root = self.repository.repository_root();
        let work =
            PendingWork::from(claim).at_target(self.repository, self.history.repository_trunk)?;
        let recorded = work.shared_with(root, claim, self.range, self.history.target)?;
        if recorded.is_some() {
            return Ok(recorded);
        }
        if matches!(claim.lifecycle(), ReservationLifecycle::Released { .. }) {
            return match claim.protected_checkpoint() {
                RetainedProtectedTip::Retained(checkpoint) if !matches!(work, RecordedWorkAtTarget::Kept(tip) if tip == checkpoint.as_ref()) => {
                    claim_work_intersection(
                        root,
                        claim,
                        checkpoint.as_ref(),
                        self.range,
                        &[self.history.target],
                    )
                },
                _ => Ok(None),
            };
        }
        let common = self.repository.context().common_git_directory();
        let observed = self
            .registry
            .classify(self.reservation.actor().repository, common, claim);
        let (tip, mut landed) = match (observed.liveness, &observed.head) {
            (
                WorktreeLiveness::Live | WorktreeLiveness::Unavailable,
                WorktreeHead::Resolved(tip),
            ) => (tip, self.history.tips()),
            (WorktreeLiveness::OrphanCandidate | WorktreeLiveness::Orphaned, _) => {
                (recorded_claim_tip(claim), vec![self.history.target])
            },
            (WorktreeLiveness::Unknown, _)
                if matches!(self.checkpoint_range, CheckpointRange::First(_))
                    && self
                        .registry
                        .replacement_at_holder_path(common, claim)
                        .is_some_and(|(_, context)| {
                            context.administrative_locator() == claim.worktree_locator()
                        }) =>
            {
                (recorded_claim_tip(claim), vec![self.history.target])
            },
            (WorktreeLiveness::Live | WorktreeLiveness::Unavailable, WorktreeHead::Unavailable)
            | (WorktreeLiveness::Unknown, _) => {
                let subject = format!(
                    "{} (holder of reservation {})",
                    claim.worktree_root(),
                    claim.id()
                );
                let cause = match (observed.liveness, self.checkpoint_range) {
                    (WorktreeLiveness::Live, CheckpointRange::First(_)) => UNRESOLVED_HEAD,
                    (WorktreeLiveness::Unknown, CheckpointRange::First(_)) => UNKNOWN_IDENTITY,
                    (WorktreeLiveness::Unknown, CheckpointRange::Resnapshot) => {
                        return Err(
                            CheckpointEvidenceStep::HolderHead.refusal(subject, UNKNOWN_IDENTITY)
                        );
                    },
                    _ => return Err(CheckpointRefusal::unresolved_holder_head(&subject)),
                };
                return self
                    .prove_no_reserved_path_changed(claim)
                    .map(|()| None)
                    .map_err(|reason| {
                        CheckpointEvidenceStep::UnknownHolderPaths
                            .refusal(subject, unknown_holder_diagnostic(cause, &reason))
                    });
            },
        };
        if let RecordedWorkAtTarget::LandedCheckpoint(outstanding_claim) = work {
            landed.push(outstanding_claim.protected_tip);
        }
        let intersection = claim_work_intersection(root, claim, tip, self.range, &landed)?;
        if intersection.is_some()
            && matches!(self.checkpoint_range, CheckpointRange::First(_))
            && git::checkout_imported_linear_candidate(
                root,
                self.range.start,
                self.range.tip,
                tip,
                &landed,
                &pending_range_boundaries(claim, self.range.start, &landed),
            )?
        {
            return Ok(None);
        }
        Ok(intersection)
    }

    /// Check each unlanded commit, including changes that a later commit restores.
    /// Exclude commits that `self.history.tips()` can reach.
    /// Keep the cause for the holder HEAD refusal.
    fn prove_no_reserved_path_changed(&self, claim: &Reservation) -> Result<(), CheckpointRefusal> {
        let path_case = read_checkpoint_path_case(self.repository)?;
        git::unlanded_commit_paths_fit(
            self.repository.repository_root(),
            self.range.start,
            self.range.tip,
            &self.history.tips(),
            |_, path| {
                let scope = file_scope(path)?;
                Ok(if overlaps_scope(claim, &scope, path_case) {
                    CheckpointPathOwnership::ProtectedByOtherWork {
                        path:           scope.path,
                        reservation_id: claim.id(),
                    }
                } else {
                    CheckpointPathOwnership::Owned
                })
            },
        )?;
        Ok(())
    }
}

impl CheckpointRefusal {
    pub(crate) fn unresolved_holder_head(subject: &str) -> Self {
        CheckpointEvidenceStep::HolderHead.refusal(subject, UNRESOLVED_HEAD)
    }
}

const UNRESOLVED_HEAD: &str = "the worktree registry has no resolved HEAD";
const UNKNOWN_IDENTITY: &str = "cannot verify the worktree identity";

fn unknown_holder_diagnostic(cause: &str, reason: &CheckpointRefusal) -> String {
    let detail = match reason {
        CheckpointRefusal::Ownership { unowned_paths, .. } => {
            let Some(first) = unowned_paths.first() else {
                return cause.to_owned();
            };
            format!(
                "Commit {} changes {:?}. The holder's reservation protects this path. Restore cargo-berth access to the holder's worktree. Or, with the holder's agreement, remove changes to this path from each unlanded commit. A later commit cannot erase an earlier change",
                first.commit,
                first.path.as_str()
            )
        },
        CheckpointRefusal::UnavailableEvidence(evidence) => {
            format!("{evidence}. Correct the path or read error before you retry")
        },
        CheckpointRefusal::UnsupportedGit { version } => {
            format!("Git {version} cannot replay merges. Install Git with merge replay support")
        },
    };
    format!("{cause}. {detail}")
}

struct SharedCheckpointWork {
    commit: GitObjectId,
    tip:    GitObjectId,
}

impl SharedCheckpointWork {
    fn finding(self, claim: &Reservation, range: CheckpointRange<'_>) -> ForeignCheckpointWork {
        let open_owner = match range {
            CheckpointRange::First(events)
                if !matches!(claim.lifecycle(), ReservationLifecycle::Released { .. }) =>
            {
                let unit = events
                    .iter()
                    .rev()
                    .find_map(|event| match &event.operation {
                        JournalOperation::Claim { reservation_id, .. }
                            if *reservation_id == claim.id() =>
                        {
                            event.harness_session()
                        },
                        _ => None,
                    })
                    .map(|session| session::unit_part(session.as_str()).to_owned());
                Some(OpenCheckpointOwner {
                    unit,
                    tip: self.tip,
                })
            },
            _ => None,
        };
        ForeignCheckpointWork {
            reservation_id: claim.id(),
            commit: self.commit,
            open_owner,
        }
    }
}

fn claim_work_intersection(
    repository_root: &Path,
    claim: &Reservation,
    claim_tip: &GitObjectId,
    range: PhaseCheckpointRange<'_>,
    landed: &[&GitObjectId],
) -> Result<Option<SharedCheckpointWork>, CheckpointRefusal> {
    if claim_tip == observed_claim_head(claim) {
        return Ok(None);
    }
    let intersection = git::checkpoint_range_intersection(
        repository_root,
        range.tip,
        claim_tip,
        claim.id(),
        &pending_range_boundaries(claim, range.start, landed),
    )?;
    Ok(match intersection {
        CheckpointRangeIntersection::Disjoint => None,
        CheckpointRangeIntersection::SharedUnlandedCommit(commit) => Some(SharedCheckpointWork {
            commit,
            tip: claim_tip.clone(),
        }),
    })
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

/// A claim in `ReservationLifecycle::Outstanding`, with its `protected_tip`.
#[derive(Clone, Copy)]
struct OutstandingClaim<'claim> {
    reservation:   &'claim Reservation,
    protected_tip: &'claim GitObjectId,
}

/// Work that a candidate checkpoint must exclude.
enum PendingWork<'claim> {
    None,
    Checkpoint(OutstandingClaim<'claim>),
    /// The kept tip, or the last recorded head of a kept release that recorded no tip.
    Kept(&'claim GitObjectId),
}

impl<'claim> PendingWork<'claim> {
    fn at_target(
        self,
        repository: &RepositorySnapshot,
        repository_trunk: &IntegrationTarget,
    ) -> Result<RecordedWorkAtTarget<'claim>, CheckpointRefusal> {
        match self {
            Self::None => Ok(RecordedWorkAtTarget::None),
            Self::Checkpoint(outstanding_claim) => {
                let tip = outstanding_claim.protected_tip;
                let target = outstanding_claim
                    .reservation
                    .target()
                    .or_trunk(repository_trunk);
                let Ok(target) =
                    reservation::current_trunk(&repository.object_reader(), target.short_name())
                else {
                    return Ok(RecordedWorkAtTarget::PendingCheckpoint {
                        tip,
                        target: JudgedTargetTip::ObjectUnknown,
                    });
                };
                let work = match git::reachability(repository.repository_root(), tip, &target) {
                    Ok(Reachability::Ancestor) => {
                        RecordedWorkAtTarget::LandedCheckpoint(outstanding_claim)
                    },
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
                .map_err(|error| CheckpointEvidenceStep::KeptCommit.refusal(tip, error)),
        }
    }
}

/// The landing proof for recorded work in a checkpoint comparison.
enum RecordedWorkAtTarget<'claim> {
    None,
    LandedCheckpoint(OutstandingClaim<'claim>),
    PendingCheckpoint {
        tip:    &'claim GitObjectId,
        target: JudgedTargetTip,
    },
    Kept(&'claim GitObjectId),
}

impl RecordedWorkAtTarget<'_> {
    /// Find a commit of `range` that this work of `claim` contains and `candidate_target` does not
    /// reach.
    ///
    /// For a `PendingCheckpoint` with a resolved target, that target also does not reach the
    /// commit. A commit that `candidate_target` reaches is not work of the checkpoint. `claim`
    /// still protects that commit until its own target reaches it.
    fn shared_with(
        &self,
        repository_root: &Path,
        claim: &Reservation,
        range: PhaseCheckpointRange<'_>,
        candidate_target: &GitObjectId,
    ) -> Result<Option<SharedCheckpointWork>, CheckpointRefusal> {
        match self {
            Self::None | Self::LandedCheckpoint(_) => Ok(None),
            Self::PendingCheckpoint {
                tip,
                target: JudgedTargetTip::Resolved(claim_target),
            } => claim_work_intersection(
                repository_root,
                claim,
                tip,
                range,
                &[claim_target, candidate_target],
            ),
            Self::PendingCheckpoint {
                tip,
                target: JudgedTargetTip::ObjectUnknown,
            }
            | Self::Kept(tip) => {
                claim_work_intersection(repository_root, claim, tip, range, &[candidate_target])
            },
        }
    }
}

impl<'reservation> From<&'reservation Reservation> for PendingWork<'reservation> {
    fn from(reservation: &'reservation Reservation) -> Self {
        match reservation.lifecycle() {
            ReservationLifecycle::Outstanding { protected_tip } => {
                Self::Checkpoint(OutstandingClaim {
                    reservation,
                    protected_tip: protected_tip.as_ref(),
                })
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
pub(crate) fn recorded_claim_tip(reservation: &Reservation) -> &GitObjectId {
    reservation
        .merge_extent()
        .work_tip()
        .unwrap_or_else(|| observed_claim_head(reservation))
}

/// Whether `target` has the released work of `protected_tip` in all `landing_scopes`, or had it in
/// an earlier commit.
///
/// The same content is a proof, also when several commits of the target brought the work. When the
/// content is different, only the target history can prove the work. A checkpoint that has the
/// content of the phase start has no released work, and no target commit can prove it.
pub(crate) fn target_has_released_work(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
    protected_tip: &GitObjectId,
    target: &GitObjectId,
) -> bool {
    let repository_root = repository.repository_root();
    let phase_start_head = reservation.phase_start_head();
    let landing_scopes = reservation.landing_scopes();
    [target, phase_start_head.as_ref()]
        .into_iter()
        .any(|commit| {
            git::has_same_content(repository_root, protected_tip, commit, &landing_scopes)
        })
        || prove_saved_work(
            repository,
            phase_start_head,
            &landing_scopes,
            protected_tip,
            target,
        )
        .is_ok()
}

/// What Git says about one commit and a target.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum CommitProof {
    Proved,
    /// The target does not have the work, or Git does not have the commit.
    Unproved,
    /// The commit, or an earlier one that the target does not have, changed a file with this quoted
    /// name. No reservation can hold the name, so the proof cannot compare the file.
    UnholdableFile(String),
    /// Git could not read the evidence.
    Unavailable,
}

impl From<UnprovedEndedWork> for CommitProof {
    /// Only a Git failure starts a new attempt for the same commit and target. A missing commit
    /// waits for a new target.
    fn from(unproved: UnprovedEndedWork) -> Self {
        match unproved {
            UnprovedEndedWork::GitFailed(_) => Self::Unavailable,
            UnprovedEndedWork::NotOnTarget
            | UnprovedEndedWork::NoRecordedCommit
            | UnprovedEndedWork::MissingCommit(_) => Self::Unproved,
        }
    }
}

/// Judge the net change of `commit` against `target`.
///
/// The proof compares the content of `commit`, so it does not find a part that a later commit
/// undid. Each commit of `target..commit` thus needs its own proof before a ref to `commit` can go.
///
/// Each file that one of these commits changed needs a proof. A file that a later commit removed or
/// gave back its first content has none, because `commit` has no net change there. The other files
/// are proved when a merge of `commit` changes nothing on `target`, even after a move.
/// A path outside the change usually means that the merge followed a move. The move can hide a
/// missing part, so that path prevents proof. `git::replayed_change` checks every original path.
/// `prove_saved_work` needs only the files that the merge names.
/// When the target changed the same files after the landing, its history gives the proof,
/// but only if the target did not undo a part of the change.
///
/// A merge can take each file from one of its parents. Git then lists no changed file, so only the
/// merge into `target` shows a choice that the target does not have.
pub(crate) fn commit_proof_on(
    repository: &RepositorySnapshot,
    holder: ReservationId,
    commit: &GitObjectId,
    target: &GitObjectId,
) -> CommitProof {
    let repository_root = repository.repository_root();
    let unmerged_files = || {
        repository
            .unmerged_branch_paths(
                repository_root,
                target,
                commit,
                MergePurpose::KeptCommitProof,
            )
            .map(|(files, _)| file_scopes(files))
    };
    let changed = match git::files_changed_since(repository_root, target, commit) {
        Ok(changed) => changed,
        Err(error) => return unread_files_proof(repository, commit, &error),
    };
    let Some(changed) = file_scopes(changed) else {
        return match unmerged_files() {
            Ok(None) => CommitProof::Proved,
            Ok(Some(_)) => CommitProof::Unproved,
            Err(_) => CommitProof::Unavailable,
        };
    };
    let Ok(bases) = git::merge_bases(
        repository_root,
        &target.to_string(),
        &commit.to_string(),
        holder,
    ) else {
        return CommitProof::Unavailable;
    };
    let mut bases = bases.lines().map(str::parse::<GitObjectId>);
    // Unrelated commits have no common start. With several, no single start shows each change.
    let (Some(Ok(base)), None) = (bases.next(), bases.next()) else {
        return CommitProof::Unproved;
    };
    match git::path_differences(repository_root, &base, commit, &changed) {
        PathDifferences::Complete => {},
        PathDifferences::Partial => return CommitProof::Unproved,
        PathDifferences::Unavailable => return CommitProof::Unavailable,
    }
    let unmerged = match unmerged_files() {
        Ok(Some(unmerged)) => unmerged,
        Ok(None) => return CommitProof::Proved,
        Err(_) => return CommitProof::Unavailable,
    };
    if unmerged
        .as_slice()
        .iter()
        .any(|file| !changed.as_slice().contains(file))
    {
        return CommitProof::Unproved;
    }
    let start = ProtectedPhaseStartHead::from(base);
    // The target can have the change now or in its history. Both need a target that lacks no part,
    // so a missing part starts no search of the history.
    match git::replayed_change(repository_root, start.as_ref(), commit, target, &changed) {
        ReplayedChange::Contained => {},
        ReplayedChange::Missing => return CommitProof::Unproved,
        ReplayedChange::Unavailable => return CommitProof::Unavailable,
    }
    match prove_saved_work(repository, &start, &unmerged, commit, target) {
        Ok(()) => CommitProof::Proved,
        Err(unproved) => unproved.into(),
    }
}

/// Judge a `commit` whose files gave `error`.
fn unread_files_proof(
    repository: &RepositorySnapshot,
    commit: &GitObjectId,
    error: &GitError,
) -> CommitProof {
    if let Some(file) = error.unholdable_file() {
        return CommitProof::UnholdableFile(file);
    }
    // Each attempt fails while the commit is missing, so the next one waits for a new target.
    match repository.object_reader().commit_is_available(commit) {
        Ok(false) => CommitProof::Unproved,
        Ok(true) | Err(_) => CommitProof::Unavailable,
    }
}

/// The scopes of `files`, or `None` when there is no file that needs a proof.
fn file_scopes(files: Vec<ReservationScopePath>) -> Option<ReservationScopeSet> {
    files
        .into_iter()
        .map(ReservationScope::file)
        .collect::<Vec<_>>()
        .try_into()
        .ok()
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
) -> Result<bool, CheckpointRefusal> {
    git::commit_range_touches_only(repository_root, start, end, |path| {
        Ok(owns(&file_scope(path)?))
    })
}

/// Read one Git path as a file scope.
///
/// A name that is not UTF-8 gives `PathEncoding`. A name that `ReservationScopePath` refuses gives
/// `PathScope`. Each needs its own correction.
pub(super) fn file_scope(path: &[u8]) -> Result<ReservationScope, CheckpointRefusal> {
    let path = std::str::from_utf8(path).map_err(|error| {
        CheckpointEvidenceStep::PathEncoding
            .refusal(format_args!("\"{}\"", path.escape_ascii()), error)
    })?;
    let path = path.parse().map_err(|error| {
        CheckpointEvidenceStep::PathScope.refusal(format_args!("{path:?}"), error)
    })?;
    Ok(ReservationScope::file(path))
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::CommitProof;
    use crate::git::UnprovedEndedWork;
    use crate::ids::GitObjectId;

    /// A new attempt starts at once only after `Unavailable`. Each other cause stays until the
    /// target or the recorded HEAD moves.
    #[test]
    fn only_a_git_failure_leaves_the_proof_of_a_commit_open() -> Result<(), Box<dyn Error>> {
        let missing = "1111111111111111111111111111111111111111".parse::<GitObjectId>()?;
        let git_failed = || UnprovedEndedWork::GitFailed("bad object".to_owned());
        for (unproved, expected) in [
            (git_failed(), CommitProof::Unavailable),
            (
                UnprovedEndedWork::NotOnTarget.or(git_failed()),
                CommitProof::Unavailable,
            ),
            (UnprovedEndedWork::NotOnTarget, CommitProof::Unproved),
            (UnprovedEndedWork::NoRecordedCommit, CommitProof::Unproved),
            (
                UnprovedEndedWork::MissingCommit(missing),
                CommitProof::Unproved,
            ),
        ] {
            assert_eq!(CommitProof::from(unproved), expected);
        }
        Ok(())
    }
}
