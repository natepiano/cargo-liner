//! Warn the acting worktree about saved work that has no cover.

use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::HashSet;

use crate::alert::Alert;
use crate::alert::UncoveredComparison;
use crate::edge::TargetObservation;
use crate::git;
use crate::git::CommitCandidateReachability;
use crate::git::CommitTargetReachability;
use crate::git::RepositorySnapshot;
use crate::hook;
use crate::ids::GitObjectId;
use crate::ledger::IntegrationTarget;
use crate::ledger::ReservationScope;
use crate::ledger::ScopeKind;
use crate::reconcile;
use crate::reconcile::CoverState;
use crate::reconcile::ReconciledPathCase;
use crate::reconcile::ReconciliationReport;
use crate::reservation::MergeExtent;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationProtection;
use crate::scope::PathCase;
use crate::unread_holder;

struct UncoveredWork<'a> {
    holder:   &'a Reservation,
    target:   &'a IntegrationTarget,
    commit:   &'a GitObjectId,
    overlaps: Vec<ReservationScope>,
}

/// Keep overlapping holder scopes for the warning if the comparison fails.
fn pending<'a, 'files>(
    report: &'a ReconciliationReport,
    case: PathCase,
    requested: impl Fn() -> &'files [ReservationScope],
) -> Vec<UncoveredWork<'a>> {
    let acting = report.invoking_worktree();
    let snapshot = &report.repository_snapshot;
    let mut work = Vec::new();
    for holder in report.journal_snapshot.reservations().iter() {
        let target = snapshot.recorded_target(holder.id());
        let commit = match holder.lifecycle() {
            ReservationLifecycle::Outstanding { protected_tip } => protected_tip.as_ref(),
            ReservationLifecycle::Active => {
                let MergeExtent::Empty { key } = holder.merge_extent() else {
                    continue;
                };
                if !reconcile::run_did_work(holder, key)
                    || !matches!(snapshot.targets().get(target),
                        Some(TargetObservation::Resolved(tip) | TargetObservation::ExtentOnly(tip)) if *tip == key.trunk)
                {
                    continue;
                }
                &key.head
            },
            ReservationLifecycle::Released { .. } => continue,
        };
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
        {
            continue;
        }
        work.push(UncoveredWork {
            holder,
            target,
            commit,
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

/// Keep both answers for a pair of commits. A failed read gives no proof of containment.
fn contained_commits(
    repository: &RepositorySnapshot,
    commits: HashSet<GitObjectId>,
) -> HashSet<GitObjectId> {
    let mut contained = HashSet::new();
    if commits.is_empty() {
        return contained;
    }
    let Ok(head) = repository.head_object_id() else {
        return contained;
    };
    let directory = repository.context().ledger_directory();
    let known = hook::repository_lines(&directory);
    let mut unknown = Vec::new();
    for commit in commits {
        if known.contains(&format!("contains {head} {commit}")) {
            contained.insert(commit);
        } else if !known.contains(&format!("lacks {head} {commit}")) {
            unknown.push(commit);
        }
    }
    if unknown.is_empty() {
        return contained;
    }
    let Ok(CommitTargetReachability::Resolved { target, candidates }) =
        git::head_commit_reachability(repository, &unknown).map(|read| read.reachability)
    else {
        return contained;
    };
    if &target != head {
        return contained;
    }
    let mut answers = Vec::new();
    for (commit, result) in unknown.into_iter().zip(candidates) {
        match result {
            CommitCandidateReachability::Ancestor => {
                answers.push(format!("contains {head} {commit}"));
                contained.insert(commit);
            },
            CommitCandidateReachability::NotAncestor => {
                answers.push(format!("lacks {head} {commit}"));
            },
            _ => {},
        }
    }
    if !answers.is_empty() {
        drop(hook::tell_repository_once(&directory, &answers.join("\n")));
    }
    contained
}

/// Compare each target once. Only matching files need the history of the acting worktree.
pub(crate) fn judge<'files>(
    report: &ReconciliationReport,
    repository: &RepositorySnapshot,
    requested: impl FnOnce() -> Cow<'files, [ReservationScope]>,
) -> Vec<Alert> {
    let snapshot = &report.repository_snapshot;
    let trunk = snapshot.repository_trunk_target();
    let case = path_case(report);
    let requested = LazyCell::new(requested);
    let work = pending(report, case, || requested.as_ref());
    if work.is_empty() {
        return Vec::new();
    }
    let Ok(mut uncovered_paths) = report.uncovered_paths.try_borrow_mut() else {
        return Vec::new();
    };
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
    let mut commits = HashSet::new();
    for UncoveredWork {
        holder,
        target,
        overlaps,
        commit,
    } in work
    {
        let result = tip(trunk).and_then(|base| {
            let tip = tip(target)?;
            uncovered_paths
                .compare(tip, || repository.uncovered_paths(base, tip))
                .map_err(ToString::to_string)
        });
        let comparison = match result {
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
                    .collect::<Vec<_>>();
                if files.is_empty() {
                    continue;
                }
                commits.insert(commit.clone());
                UncoveredComparison::Changed { files }
            },
            Err(error) => UncoveredComparison::Failed {
                scopes: overlaps,
                error:  unread_holder::one_line(&error),
            },
        };
        alerts.push((
            commit,
            Alert::UncoveredWork {
                reservation_id: holder.id(),
                worktree: holder.worktree_root().clone(),
                target: target.clone(),
                trunk: trunk.clone(),
                comparison,
            },
        ));
    }
    let contained = contained_commits(repository, commits);
    alerts
        .into_iter()
        .filter_map(|(commit, alert)| (!contained.contains(commit)).then_some(alert))
        .collect()
}
