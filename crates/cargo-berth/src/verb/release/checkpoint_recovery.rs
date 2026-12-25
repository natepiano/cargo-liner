//! Choose recovery steps for a refused first checkpoint.

use std::fmt;
use std::fmt::Formatter;
use std::fmt::Write as _;

use super::ReleaseRepositoryContext;
use crate::coordination_identity;
use crate::git;
use crate::git::CheckpointOwnershipCheck;
use crate::git::CheckpointRefusal;
use crate::git::ReservationCheckpointCommits;
use crate::git::UnownedCheckpointPath;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WorkPlanPhase;
use crate::ledger::ClaimSource;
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

/// Unlanded work on paths that only older open claims of this checkout protect.
///
/// The checkpoint passes when the target contains the commits.
#[derive(Debug)]
pub(super) struct OlderClaimWork {
    claims:  Vec<OlderClaim>,
    commits: Vec<GitObjectId>,
}

#[derive(Debug)]
struct OlderClaim {
    id:    ReservationId,
    phase: Option<WorkPlanPhase>,
    paths: Vec<ReservationScopePath>,
}

impl OlderClaimWork {
    /// Return `None` if a path has no older claim, or if its claim is in the phase group.
    fn read(
        context: &ReleaseRepositoryContext<'_>,
        reservation: &Reservation,
        unowned_paths: &[UnownedCheckpointPath],
    ) -> Option<Self> {
        let mut work = Self {
            claims:  Vec::new(),
            commits: Vec::new(),
        };
        for finding in unowned_paths {
            let id = finding.protecting_claim?;
            let index = if let Some(index) = work.claims.iter().position(|claim| claim.id == id) {
                index
            } else {
                let claim = context.reservations.reservation(id).ok()?;
                if claim.claimed_at() >= reservation.claimed_at()
                    || reservation.shares_checkpoint_group(
                        claim,
                        context.reservations,
                        context.coordination_events,
                    )
                {
                    return None;
                }
                work.claims.push(OlderClaim {
                    id,
                    phase: match claim.source() {
                        ClaimSource::WorkPlan { phase, .. } => Some(phase.clone()),
                        _ => None,
                    },
                    paths: Vec::new(),
                });
                work.claims.len() - 1
            };
            let paths = &mut work.claims[index].paths;
            if !paths.contains(&finding.path) {
                paths.push(finding.path.clone());
            }
            if !work.commits.contains(&finding.commit) {
                work.commits.push(finding.commit.clone());
            }
        }
        (!work.claims.is_empty()).then_some(work)
    }

    /// Name each claim, path and commit one time, then the step that completes the release.
    pub(super) fn fmt_refusal(
        &self,
        formatter: &mut Formatter<'_>,
        id: ReservationId,
        target: &IntegrationTarget,
    ) -> fmt::Result {
        for claim in &self.claims {
            write!(formatter, " Older claim {}", claim.id)?;
            if let Some(phase) = &claim.phase {
                write!(formatter, " (phase {phase})")?;
            }
            for (index, path) in claim.paths.iter().enumerate() {
                let separator = if index == 0 { " protects" } else { "," };
                write!(formatter, "{separator} {:?}", path.as_str())?;
            }
            formatter.write_char('.')?;
        }
        let one_path = matches!(self.claims.as_slice(), [claim] if claim.paths.len() == 1);
        let changed = if one_path { "it" } else { "them" };
        let (noun, when) = if self.commits.len() == 1 {
            (" Commit", "this commit is")
        } else {
            (" Commits", "these commits are")
        };
        for (index, commit) in self.commits.iter().enumerate() {
            let separator = if index == 0 { noun } else { "," };
            write!(formatter, "{separator} {commit}")?;
        }
        write!(
            formatter,
            " changed {changed}. When {when} on `{}`, run `cargo-berth release {id}`.",
            target.short_name()
        )
    }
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
                "Only if the holder of {owner} agrees, that holder runs `cargo-berth release {owner} --keep-work --why 'Keep the original commit'`."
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
    let plan = if foreign_work.is_empty() {
        let mut owners = unowned_paths.iter().filter_map(|path| match path.check {
            CheckpointOwnershipCheck::ProtectedByOtherWork { reservation_id } => {
                Some(reservation_id)
            },
            _ => None,
        });
        let Some(id) = owners.next() else {
            return CheckpointRecovery::Standard;
        };
        if owners.any(|other| other != id) {
            return CheckpointRecovery::Review;
        }
        let Ok(claim) = context.reservations.reservation(id) else {
            return CheckpointRecovery::Review;
        };
        if reservation.shares_checkpoint_group(
            claim,
            context.reservations,
            context.coordination_events,
        ) {
            return CheckpointRecovery::Standard;
        }
        if !matches!(claim.lifecycle(), ReservationLifecycle::Active)
            || unowned_paths.iter().any(|path| {
                path.commit != commits.protected_tip
                    || !matches!(
                        path.check,
                        CheckpointOwnershipCheck::ProtectedByOtherWork { .. }
                    )
            })
        {
            return CheckpointRecovery::Review;
        }
        ReplayPlan::KeepOriginal(id)
    } else {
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
        ReplayPlan::CherryPick
    };
    replay(context, reservation, commits, plan)
}

fn replay(
    context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    commits: &ReservationCheckpointCommits,
    plan: ReplayPlan,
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
        || commit.first_parent.as_ref() != Some(base)
        || commit.check != CheckpointOwnershipCheck::OrdinaryCommit
        || commit.paths.is_empty()
    {
        return CheckpointRecovery::Review;
    }
    let plan = if let ReplayPlan::KeepOriginal(id) = plan
        && let Ok(other) = context.reservations.reservation(id)
        && let paths = reservation.first_claim_paths(
            other,
            context.reservations,
            context.coordination_events,
            context.repository,
            &commit.paths,
        )
        && !paths.is_empty()
    {
        if reservation.claimed_at() < other.claimed_at()
            && matches!(
                context.judging_branch,
                ReservationJudgingBranch::MissingTargetFallback(_)
            )
        {
            return CheckpointRecovery::Review;
        }
        ReplayPlan::Split(paths)
    } else if reservation.permits_checkpoint_replay(
        context.reservations,
        context.coordination_events,
        context.repository,
        &commit.paths,
    ) {
        plan
    } else {
        return CheckpointRecovery::Review;
    };
    CheckpointRecovery::Replay(Box::new(SharedCommit {
        base: base.clone(),
        tip: tip.clone(),
        plan,
    }))
}
