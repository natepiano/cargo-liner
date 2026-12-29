//! Warn the acting worktree about saved work that has no cover.

use std::borrow::Cow;
use std::cell::LazyCell;

use crate::alert::Alert;
use crate::edge::TargetObservation;
use crate::git;
use crate::git::CommitCandidateReachability;
use crate::git::CommitTargetReachability;
use crate::git::EnrollmentMerges;
use crate::git::RepositorySnapshot;
use crate::hook;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger::IntegrationTarget;
use crate::ledger::ReservationScope;
use crate::ledger::ScopeKind;
use crate::reconcile::CoverState;
use crate::reconcile::ReconciledPathCase;
use crate::reconcile::ReconciliationReport;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationProtection;
use crate::scope::PathCase;
use crate::unread_holder;

pub(crate) fn key(acting: WorktreeId, id: ReservationId, target: &IntegrationTarget) -> String {
    format!("uncovered_work {acting} {id} {}", target.reference())
}

struct SavedWork<'a> {
    holder:   &'a Reservation,
    target:   &'a IntegrationTarget,
    commit:   &'a GitObjectId,
    overlaps: Vec<ReservationScope>,
}

/// Keep overlapping holder scopes for the warning if the comparison fails.
fn pending<'a, 'files>(
    report: &'a ReconciliationReport,
    repository: &RepositorySnapshot,
    case: PathCase,
    requested: impl Fn() -> &'files [ReservationScope],
) -> Vec<SavedWork<'a>> {
    let acting = report.invoking_worktree();
    let snapshot = &report.repository_snapshot;
    let told = LazyCell::new(|| hook::repository_lines(&repository.context().ledger_directory()));
    let mut work = Vec::new();
    for holder in report.journal_snapshot.reservations().iter() {
        let ReservationLifecycle::Outstanding { protected_tip } = holder.lifecycle() else {
            continue;
        };
        let target = snapshot.recorded_target(holder.id());
        if holder.actor().worktree == acting || target == snapshot.repository_trunk_target() {
            continue;
        }
        let overlaps = holder
            .landing_scopes()
            .as_slice()
            .iter()
            .filter(|held| {
                requested().iter().any(|asked| {
                    if !held.overlaps(asked, case) {
                        return false;
                    }
                    // A folder can contain both protected and unprotected files.
                    let narrower = if held.kind == ScopeKind::File {
                        *held
                    } else {
                        asked
                    };
                    narrower.kind == ScopeKind::Tree
                        || !holder.protects_path_in_worktree(
                            acting,
                            narrower.path.as_str().as_bytes(),
                            case,
                        )
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        if overlaps.is_empty()
            || matches!(
                snapshot.targets().get(target),
                Some(TargetObservation::Missing)
            )
            || matches!(report.covers.decision(target), CoverState::Confirmed(_))
            || told.contains(&key(acting, holder.id(), target))
        {
            continue;
        }
        work.push(SavedWork {
            holder,
            target,
            commit: protected_tip.as_ref(),
            overlaps,
        });
    }
    work
}

/// Use the open merge extents even when the Bash fingerprint shows no change.
pub(crate) fn judge_drift(
    report: &ReconciliationReport,
    repository: &RepositorySnapshot,
) -> Vec<Alert> {
    judge(report, repository, || {
        let acting = report.invoking_worktree();
        let reservations = report.journal_snapshot.reservations();
        let mut files = Vec::new();
        for local in reservations
            .iter()
            .filter(|item| item.is_unreleased() && item.actor().worktree == acting)
        {
            if let ReservationProtection::Protected(scopes) = local.merge_extent().protection() {
                files.extend_from_slice(scopes.as_slice());
            }
        }
        Cow::Owned(files)
    })
}

const fn path_case(report: &ReconciliationReport) -> PathCase {
    match report.path_case {
        ReconciledPathCase::Known(case) => case,
        ReconciledPathCase::Unavailable => PathCase::Insensitive,
    }
}

/// Check all saved commits in one history read. A failed read gives no proof of containment.
pub(crate) fn judge<'files>(
    report: &ReconciliationReport,
    repository: &RepositorySnapshot,
    requested: impl FnOnce() -> Cow<'files, [ReservationScope]>,
) -> Vec<Alert> {
    let snapshot = &report.repository_snapshot;
    let trunk = snapshot.repository_trunk_target();
    let case = path_case(report);
    let requested = LazyCell::new(requested);
    let work = pending(report, repository, case, || requested.as_ref());
    if work.is_empty() {
        return Vec::new();
    }
    let commits = work
        .iter()
        .map(|saved| saved.commit.clone())
        .collect::<Vec<_>>();
    let ancestry =
        match git::head_commit_reachability(repository, &commits).map(|read| read.reachability) {
            Ok(CommitTargetReachability::Resolved { candidates, .. }) => candidates,
            _ => Vec::new(),
        };
    let mut merges = EnrollmentMerges::new(repository.repository_root());
    let mut comparisons = report.uncovered.borrow_mut();
    let tip = |branch: &IntegrationTarget| match snapshot.targets().get(branch) {
        Some(TargetObservation::Resolved(id)) => Ok(id),
        Some(TargetObservation::ExtentOnly(id)) if branch != trunk => Ok(id),
        Some(TargetObservation::ExtentOnly(_)) => Err(format!(
            "the upstream of {} is missing",
            branch.short_name()
        )),
        Some(TargetObservation::NotRead(error)) => Err(error.to_string()),
        Some(TargetObservation::Missing) => {
            Err(format!("branch {} is missing", branch.short_name()))
        },
        Some(TargetObservation::ObjectUnknown) | None => {
            Err(format!("the tip of {} is unknown", branch.short_name()))
        },
    };
    let mut alerts = Vec::new();
    for (index, saved) in work.into_iter().enumerate() {
        if matches!(
            ancestry.get(index),
            Some(CommitCandidateReachability::Ancestor)
        ) {
            continue;
        }
        let SavedWork {
            holder,
            target,
            overlaps,
            ..
        } = saved;
        let result = tip(trunk).and_then(|base| {
            comparisons
                .compare(&mut merges, base, tip(target)?)
                .map_err(ToString::to_string)
        });
        let (files, failure) = match result {
            Ok(paths) => {
                let files = paths
                    .iter()
                    .filter(|path| {
                        let bytes = path.as_str().as_bytes();
                        overlaps
                            .iter()
                            .any(|scope| scope.contains_file_path(bytes, case))
                            && requested
                                .iter()
                                .any(|scope| scope.contains_file_path(bytes, case))
                            && !holder.protects_path_in_worktree(
                                report.invoking_worktree(),
                                bytes,
                                case,
                            )
                    })
                    .cloned()
                    .map(ReservationScope::file)
                    .collect::<Vec<_>>();
                if files.is_empty() {
                    continue;
                }
                (files, None)
            },
            Err(error) => (overlaps, Some(unread_holder::one_line(&error))),
        };
        alerts.push(Alert::UncoveredWork {
            reservation_id: holder.id(),
            worktree: holder.worktree_root().clone(),
            target: target.clone(),
            trunk: trunk.clone(),
            files,
            failure,
        });
    }
    alerts
}
