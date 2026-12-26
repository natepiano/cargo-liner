//! Choose recovery steps for a refused first checkpoint.

use std::fmt::Write as _;

use super::ReleaseRepositoryContext;
use super::older_claim::OlderClaimWork;
use crate::constants::KEEP_WORK_REASON;
use crate::coordination_identity;
use crate::git;
use crate::git::CheckpointRefusal;
use crate::git::CommitPathCheck;
use crate::git::ReservationCheckpointCommits;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::IntegrationTarget;
use crate::ledger::ReservationJudgingBranch;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;

#[derive(Debug)]
enum ReplayPlan {
    KeepOriginal(ReservationId),
    CherryPick,
    Split(Vec<String>),
}

#[derive(Debug)]
pub(super) struct SharedCommit {
    base: GitObjectId,
    tip:  GitObjectId,
    plan: ReplayPlan,
}

#[derive(Debug)]
pub(super) enum CheckpointRecovery {
    Standard,
    OpenOwner,
    Review,
    Replay(Box<SharedCommit>),
    OlderClaims(Box<OlderClaimWork>),
}

impl CheckpointRecovery {
    pub(super) fn instructions(&self, id: ReservationId, target: &IntegrationTarget) -> String {
        let branch = target.short_name();
        let shared = match self {
            Self::Standard | Self::OpenOwner | Self::OlderClaims(_) => return String::new(),
            Self::Review => {
                return format!(
                    " cargo-berth cannot isolate your work in this range.\n1. Compare the commits with `{branch}`.\n2. On a new branch, rebuild only your changes with the other owner.\n3. Check the claim boundaries before you retry `cargo-berth release {id}`."
                );
            },
            Self::Replay(shared) => shared,
        };
        let tip = &shared.tip;
        let base = &shared.base;
        let mut text = if matches!(shared.plan, ReplayPlan::Split(_)) {
            format!(" The target is `{branch}`. Separate the changes in {tip} in claim order.")
        } else {
            format!(
                " The target is `{branch}`. Confirm that all changes in {tip} belong in this checkpoint."
            )
        };
        text.push_str(" Run the commands in this worktree. It must have no uncommitted changes. Replace <new-branch> with an unused branch name. Stop if any command fails. Exit code 8 from the last command is the correct result: the checkpoint is saved, and the reservation stays open.");
        if matches!(shared.plan, ReplayPlan::Split(_)) {
            text.push_str(" Check for changes with `git status --short`. The `git restore` steps overwrite uncommitted changes, even in files that this commit does not change.");
        }
        let mut steps = Vec::new();
        if let ReplayPlan::KeepOriginal(owner) = shared.plan {
            let _ = write!(
                text,
                " Only the holder of reservation {owner} can approve and run step 1. Do not run it for another holder. Wait until step 1 succeeds before you start step 2."
            );
            steps.push(format!(
                "Only if the holder of {owner} agrees, that holder runs `cargo-berth release {owner} --keep-work --why {}`.",
                coordination_identity::shell_quote(KEEP_WORK_REASON)
            ));
        }
        steps.push(format!("`git switch -c <new-branch> {base}`"));
        if let ReplayPlan::Split(paths) = &shared.plan {
            let specs = paths
                .iter()
                .map(|path| coordination_identity::shell_quote(&format!(":(top,literal){path}")))
                .collect::<Vec<_>>()
                .join(" ");
            for selection in [specs.as_str(), ":/"] {
                steps.push(format!(
                    "`git restore --source={tip} --staged --worktree -- {selection}`"
                ));
                steps.push(format!("`git commit -C {tip}`"));
            }
        } else {
            steps.push(format!("`git cherry-pick -x {tip}`"));
        }
        steps.push(format!("`cargo-berth release {id}`"));
        for (index, command) in steps.iter().enumerate() {
            let _ = write!(text, "\n{}. {command}", index + 1);
        }
        text
    }
}

/// Prefer the steps for one shared commit. Without them, name the older claims that protect every
/// path.
pub(super) fn checkpoint_recovery(
    context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    commits: &ReservationCheckpointCommits,
    refusal: &CheckpointRefusal,
) -> CheckpointRecovery {
    let recovery = shared_commit_recovery(context, reservation, commits, refusal);
    if matches!(
        recovery,
        CheckpointRecovery::Standard | CheckpointRecovery::Review
    ) && let CheckpointRefusal::Ownership {
        unowned_paths,
        foreign_work,
        ..
    } = refusal
        && foreign_work.is_empty()
        && let Some(older) = OlderClaimWork::read(context, reservation, unowned_paths)
    {
        return CheckpointRecovery::OlderClaims(Box::new(older));
    }
    recovery
}

fn shared_commit_recovery(
    context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    commits: &ReservationCheckpointCommits,
    refusal: &CheckpointRefusal,
) -> CheckpointRecovery {
    let CheckpointRefusal::Ownership {
        unowned_paths,
        foreign_work,
        ..
    } = refusal
    else {
        return CheckpointRecovery::Standard;
    };
    if !foreign_work.is_empty() {
        if foreign_work.iter().any(|work| work.open_owner.is_some()) {
            return CheckpointRecovery::OpenOwner;
        }
        if !unowned_paths.is_empty()
            || foreign_work
                .iter()
                .any(|work| work.commit != commits.protected_tip)
        {
            return CheckpointRecovery::Review;
        }
        return replay(context, reservation, commits, &[]);
    }
    let mut owners: Vec<&Reservation> = Vec::new();
    for finding in unowned_paths {
        let Some(reservation_id) = finding.check().protecting_reservation() else {
            continue;
        };
        if owners.iter().any(|owner| owner.id() == reservation_id) {
            continue;
        }
        let Ok(owner) = context.reservations.reservation(reservation_id) else {
            return CheckpointRecovery::Review;
        };
        owners.push(owner);
    }
    let in_group = |owner: &Reservation| {
        reservation.shares_checkpoint_group(
            owner,
            context.reservations,
            context.coordination_events,
        )
    };
    match owners.as_slice() {
        [] => return CheckpointRecovery::Standard,
        [owner] if in_group(owner) => return CheckpointRecovery::Standard,
        _ => {},
    }
    if owners
        .iter()
        .any(|owner| in_group(owner) || !matches!(owner.lifecycle(), ReservationLifecycle::Active))
        || unowned_paths.iter().any(|path| {
            path.commit != commits.protected_tip || path.check().protecting_reservation().is_none()
        })
    {
        return CheckpointRecovery::Review;
    }
    replay(context, reservation, commits, &owners)
}

/// Give the steps that repeat one shared commit on a new branch.
///
/// `owners` are the claims that protect a path of the commit. It is empty when the refusal names
/// only a shared commit and no protected path. The steps then repeat the full commit with
/// `git cherry-pick`. One split separates the work of `reservation` from several owners only when
/// it is the same split for each of them.
fn replay(
    context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    commits: &ReservationCheckpointCommits,
    owners: &[&Reservation],
) -> CheckpointRecovery {
    // An `OrdinaryCommit` directly above `checkpoint_start` excludes merges and earlier phase
    // commits.
    let base = reservation.checkpoint_start();
    let tip = &commits.protected_tip;
    let Ok(range) = git::first_parent_commit_paths(
        context.repository.repository_root(),
        base,
        tip,
        &[&commits.trunk],
    ) else {
        return CheckpointRecovery::Review;
    };
    let [commit] = range.as_slice() else {
        return CheckpointRecovery::Review;
    };
    if commit.id != *tip
        || commit.first_parent() != Some(base)
        || commit.check() != CommitPathCheck::OrdinaryCommit
        || commit.paths.is_empty()
    {
        return CheckpointRecovery::Review;
    }
    let first_paths = |owner: &Reservation| {
        reservation.first_claim_paths(
            owner,
            context.reservations,
            context.coordination_events,
            context.repository,
            &commit.paths,
        )
    };
    let plan = if let [owner, others @ ..] = owners
        && let paths = first_paths(owner)
        && !paths.is_empty()
        && others.iter().all(|other| first_paths(other) == paths)
    {
        if matches!(
            context.judging_branch,
            ReservationJudgingBranch::MissingTargetFallback(_)
        ) && owners
            .iter()
            .any(|owner| reservation.claimed_at() < owner.claimed_at())
        {
            return CheckpointRecovery::Review;
        }
        ReplayPlan::Split(paths)
    } else if owners.len() <= 1
        && reservation.permits_checkpoint_replay(
            context.reservations,
            context.coordination_events,
            context.repository,
            &commit.paths,
        )
    {
        owners.first().map_or(ReplayPlan::CherryPick, |owner| {
            ReplayPlan::KeepOriginal(owner.id())
        })
    } else {
        return CheckpointRecovery::Review;
    };
    CheckpointRecovery::Replay(Box::new(SharedCommit {
        base: base.clone(),
        tip: tip.clone(),
        plan,
    }))
}
