//! Warn the acting worktree about saved work that has no cover.

use std::borrow::Cow;
use std::cell::LazyCell;
use std::collections::HashSet;

use crate::alert;
use crate::alert::Alert;
use crate::alert::UncoveredComparison;
use crate::edge::TargetObservation;
use crate::git::RepositorySnapshot;
use crate::git::WarningHistory;
use crate::hook;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::IntegrationTarget;
use crate::ledger::ReservationScope;
use crate::ledger::ScopeKind;
use crate::reconcile::CoverState;
use crate::reconcile::ReconciliationReport;
use crate::reconcile::UncoveredPaths;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationProtection;
use crate::scope::PathCase;
use crate::unread_holder;

struct UncoveredWork<'a> {
    holder:   &'a Reservation,
    target:   &'a IntegrationTarget,
    overlaps: Vec<ReservationScope>,
}

/// Select overlapping scopes of other unreleased holders without a confirmed cover.
/// Skip protected files and files that the caller already knows. Keep folders for the file check.
/// If the target comparison fails, warn about the selected scopes.
fn pending<'a, 'files>(
    report: &'a ReconciliationReport,
    case: PathCase,
    told: impl Fn(&Reservation, &IntegrationTarget, &ReservationScopePath) -> bool,
    requested: impl Fn() -> &'files [ReservationScope],
) -> Vec<UncoveredWork<'a>> {
    let acting = report.invoking_worktree();
    let snapshot = &report.repository_snapshot;
    let mut work = Vec::new();
    for holder in report.journal_snapshot.reservations().iter() {
        let target = snapshot.recorded_target(holder.id());
        if holder.actor().worktree == acting
            || target == snapshot.repository_trunk_target()
            || !holder.is_unreleased()
            || matches!(
                snapshot.targets().get(target),
                Some(TargetObservation::Missing)
            )
            || matches!(report.covers.decision(target), CoverState::Confirmed(_))
        {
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
                        ) && !told(holder, target, &narrower.path)
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        if !overlaps.is_empty() {
            work.push(UncoveredWork {
                holder,
                target,
                overlaps,
            });
        }
    }
    work
}

/// Use the open merge extents even when the Bash fingerprint shows no change.
pub(crate) fn judge_drift(
    report: &mut ReconciliationReport,
    repository: &RepositorySnapshot,
) -> Vec<Alert> {
    judge(report, repository, |report| {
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

/// Only files that the target would change on the trunk need a comparison with HEAD.
pub(crate) fn judge<'files>(
    report: &mut ReconciliationReport,
    repository: &RepositorySnapshot,
    requested: impl FnOnce(&ReconciliationReport) -> Cow<'files, [ReservationScope]>,
) -> Vec<Alert> {
    let mut uncovered_paths = std::mem::take(&mut report.uncovered_paths);
    let alerts = compare_pending(report, repository, &mut uncovered_paths, || {
        requested(report)
    });
    report.uncovered_paths = uncovered_paths;
    alerts
}

fn tip<'a>(
    report: &'a ReconciliationReport,
    branch: &IntegrationTarget,
) -> Result<&'a GitObjectId, String> {
    let snapshot = &report.repository_snapshot;
    match snapshot.targets().get(branch) {
        Some(TargetObservation::Resolved(id)) => Ok(id),
        Some(TargetObservation::ExtentOnly(id)) if branch != snapshot.repository_trunk_target() => {
            Ok(id)
        },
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
    }
}

/// Check the phase start before comparing the remaining files with HEAD.
fn compare_pending<'files>(
    report: &ReconciliationReport,
    repository: &RepositorySnapshot,
    uncovered_paths: &mut UncoveredPaths,
    requested: impl FnOnce() -> Cow<'files, [ReservationScope]>,
) -> Vec<Alert> {
    let snapshot = &report.repository_snapshot;
    let trunk = snapshot.repository_trunk_target();
    let case = report.warning_path_case();
    let requested = LazyCell::new(requested);
    let known = LazyCell::new(|| hook::repository_lines(&repository.context().ledger_directory()));
    let acting = report.invoking_worktree();
    let told = |holder: &Reservation, target: &IntegrationTarget, path: &ReservationScopePath| {
        known.contains(&Alert::file_key(acting, holder.id(), target, path, case))
    };
    let work = pending(report, case, told, || requested.as_ref());
    let mut alerts = Vec::new();
    let history = WarningHistory::new(repository.repository_root());
    let mut head_paths = UncoveredPaths::default();
    for UncoveredWork {
        holder,
        target,
        overlaps,
    } in work
    {
        let result = tip(report, trunk).and_then(|base| {
            let branch = tip(report, target)?;
            uncovered_paths
                .compare(branch, || {
                    repository.uncovered_paths(base, branch, || false)
                })
                .map(|paths| (base, branch, paths))
                .map_err(str::to_owned)
        });
        let comparison = match result {
            Ok((base, branch, paths)) => {
                let mut files = paths
                    .iter()
                    .filter(|path| {
                        let bytes = path.as_str().as_bytes();
                        overlaps
                            .iter()
                            .any(|scope| scope.contains_file_path(bytes, case))
                            && requested
                                .iter()
                                .any(|scope| scope.contains_file_path(bytes, case))
                            && !holder.protects_path_in_worktree(acting, bytes, case)
                            && !told(holder, target, path)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                if matches!(holder.lifecycle(), ReservationLifecycle::Active) {
                    history.retain_changes_since_start(
                        holder.phase_start_head().as_ref(),
                        branch,
                        &mut files,
                    );
                }
                // A failed read cannot prove that the agent already has a file.
                if !files.is_empty()
                    && let Ok(head) = repository.head_object_id()
                    && head != base
                    && let Ok(changes) = head_paths.compare(branch, || {
                        repository.uncovered_paths(head, branch, || history.contains(head, branch))
                    })
                {
                    retain_changes(&mut files, changes, case);
                }
                if files.is_empty() {
                    continue;
                }
                UncoveredComparison::Changed { files }
            },
            Err(error) => UncoveredComparison::Failed {
                scopes: overlaps,
                error:  unread_holder::one_line(&error),
            },
        };
        alerts.push(Alert::UncoveredWork {
            reservation_id: holder.id(),
            worktree: holder.worktree_root().clone(),
            target: target.clone(),
            trunk: trunk.clone(),
            comparison,
        });
    }
    alerts
}

fn retain_changes(
    files: &mut Vec<ReservationScopePath>,
    changes: &[ReservationScopePath],
    case: PathCase,
) {
    if case == PathCase::Sensitive {
        // Git returns sorted paths, including conflicts.
        files.retain(|file| {
            changes
                .binary_search_by(|path| path.as_str().cmp(file.as_str()))
                .is_ok()
        });
    } else {
        let keys = changes
            .iter()
            .map(|path| alert::file_identity(path, case))
            .collect::<HashSet<_>>();
        files.retain(|file| keys.contains(alert::file_identity(file, case).as_ref()));
    }
}
