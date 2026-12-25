//! The answer to an edit or a claim when the reconciliation could not read a holder worktree.

use crate::alert::Alert;
use crate::constants::NAMED_UNREAD_HOLDER_FILES;
use crate::edge::JudgedTargetTip;
use crate::git::HolderFilesRead;
use crate::git::HolderFilesRequest;
use crate::git::RepositorySnapshot;
use crate::hook;
use crate::hook::UntoldDetail;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::IntegrationTarget;
use crate::ledger::ReservationScope;
use crate::reconcile::ReconciliationReport;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::scope::DeclaredReservationScopeSet;
use crate::scope::PathCase;
use crate::scope::ScopeContainmentIndex;

/// A change that stops because of a holder worktree.
pub(crate) struct UnreadHolderRefusal {
    /// The open reservations of that worktree.
    pub(crate) reservations: Vec<ReservationId>,
    pub(crate) message:      String,
}

/// The files of one request that an unread holder can have changed.
struct UnjudgedFiles<'report> {
    /// The open reservations of the holder.
    reservations: Vec<&'report Reservation>,
    scopes:       Vec<ReservationScope>,
    path_case:    PathCase,
}

impl UnjudgedFiles<'_> {
    fn is_declared_by(&self, reservation: &Reservation, requested: &ReservationScope) -> bool {
        reservation
            .scopes()
            .as_slice()
            .iter()
            .any(|scope| scope.overlaps(requested, self.path_case))
    }

    /// The scopes that a reservation of the holder declares.
    fn declared(&self) -> Vec<ReservationScope> {
        self.scopes
            .iter()
            .filter(|scope| {
                self.reservations
                    .iter()
                    .any(|reservation| self.is_declared_by(reservation, scope))
            })
            .cloned()
            .collect()
    }

    /// The claim branches that can have work in these files after the holder left them.
    fn claim_branches(&self) -> Vec<String> {
        self.reservations
            .iter()
            .filter(|reservation| {
                self.scopes
                    .iter()
                    .any(|scope| self.is_declared_by(reservation, scope))
            })
            .filter_map(|reservation| {
                let ClaimHeadSnapshot::Branch { full_ref, .. } = reservation.head_snapshot() else {
                    return None;
                };
                Some(full_ref.to_string())
            })
            .collect()
    }

    fn reservation_ids(&self) -> Vec<ReservationId> {
        self.reservations
            .iter()
            .map(|reservation| reservation.id())
            .collect()
    }

    fn refusal(&self, message: String) -> UnreadHolderRefusal {
        UnreadHolderRefusal {
            reservations: self.reservation_ids(),
            message,
        }
    }
}

/// Read each unread holder again, but only the files that this request changes.
///
/// The reconciliation keeps the last extent of a holder that it did not read, so new work of that
/// holder has no protection. This read is after the pass and holds no lock. It starts no Git
/// process, because the edit hook waits for it.
///
/// The result has only the alerts that this repository did not get in the last 24 hours.
pub(crate) fn judge(
    report: &ReconciliationReport,
    repository: &RepositorySnapshot,
    declared: DeclaredReservationScopeSet,
) -> Result<Vec<Alert>, UnreadHolderRefusal> {
    if report.unread_holders.is_empty() {
        return Ok(Vec::new());
    }
    // After a failed read of the `PathCase`, `Insensitive` is safe, because it finds more overlaps.
    let path_case = PathCase::read(repository.common_directory()).unwrap_or(PathCase::Insensitive);
    let requested = declared.into_minimal_antichain(path_case);
    let mut alerts = Vec::new();
    for (holder, failure) in &report.unread_holders {
        let files = unjudged_files(report, holder, requested.as_slice(), path_case);
        alerts.extend(judge_holder(report, repository, &files, failure)?);
    }
    let ledger_directory = repository.context().ledger_directory();
    alerts.retain(|alert| {
        matches!(
            hook::tell_repository_once(&ledger_directory, &alert.to_string()),
            UntoldDetail::Untold(_)
        )
    });
    Ok(alerts)
}

/// Select the files that no other rule judges.
///
/// The caller already holds some files. The last extent of the holder protects some others, and
/// the normal overlap answer applies to them.
fn unjudged_files<'report>(
    report: &'report ReconciliationReport,
    (worktree, target): &(WorktreeId, IntegrationTarget),
    requested: &[ReservationScope],
    path_case: PathCase,
) -> UnjudgedFiles<'report> {
    let acting_worktree = report.invoking_worktree();
    let all = report.journal_snapshot.reservations();
    let reservations = all
        .iter()
        .filter(|reservation| {
            reservation.actor().worktree == *worktree
                && *worktree != acting_worktree
                && report.repository_snapshot.recorded_target(reservation.id()) == target
                && !matches!(
                    reservation.lifecycle(),
                    ReservationLifecycle::Released { .. }
                )
        })
        .collect::<Vec<_>>();
    let held = ScopeContainmentIndex::new(
        all.iter()
            .filter(|reservation| {
                reservation.actor().worktree == acting_worktree
                    && matches!(reservation.lifecycle(), ReservationLifecycle::Active)
            })
            .flat_map(|reservation| reservation.scopes().as_slice()),
    );
    let is_protected = |scope: &ReservationScope| {
        reservations
            .iter()
            .any(|reservation| reservation.merge_extent().protects_all(scope, path_case))
    };
    let scopes = requested
        .iter()
        .filter(|scope| !held.contains(scope) && !is_protected(scope))
        .cloned()
        .collect();
    UnjudgedFiles {
        reservations,
        scopes,
        path_case,
    }
}

/// Judge one holder. An alert is the answer when the edit passes and the holder stays unreadable.
fn judge_holder(
    report: &ReconciliationReport,
    repository: &RepositorySnapshot,
    files: &UnjudgedFiles<'_>,
    failure: &str,
) -> Result<Option<Alert>, UnreadHolderRefusal> {
    let Some(holder) = files.reservations.first() else {
        return Ok(None);
    };
    let JudgedTargetTip::Resolved(target) = report.repository_snapshot.target_for(holder.id())
    else {
        return Ok(None);
    };
    if files.scopes.is_empty() {
        return Ok(None);
    }
    let worktree = holder.worktree_root();
    let error = match repository.holder_files(&HolderFilesRequest {
        root: worktree.as_ref(),
        target,
        scopes: &files.scopes,
        claim_branches: &files.claim_branches(),
        path_case: files.path_case,
    }) {
        HolderFilesRead::Clean | HolderFilesRead::Absent => return Ok(None),
        HolderFilesRead::Changed => {
            return Err(files.refusal(format!(
                "The worktree {worktree} has work in {}. cargo-berth did not permit this change, because the complete read of that worktree failed: {failure}. Try again. If the error stays, repair that worktree.",
                named_files(&files.scopes)
            )));
        },
        HolderFilesRead::Moved => {
            return Err(files.refusal(format!(
                "The worktree {worktree} changed its HEAD while cargo-berth checked {}. cargo-berth did not permit this change. Try again.",
                named_files(&files.scopes)
            )));
        },
        HolderFilesRead::NotReadable(error) => one_line(&error),
    };
    let declared = files.declared();
    if declared.is_empty() {
        return Ok(Some(Alert::HolderUnread {
            worktree:     worktree.clone(),
            reservations: files.reservation_ids(),
            failure:      error,
        }));
    }
    Err(files.refusal(format!(
        "cargo-berth cannot read the worktree {worktree}, which reserved {}: {error}. cargo-berth did not permit this change. Try again. If the error stays, repair that worktree.",
        named_files(&declared)
    )))
}

/// Name some of the files, so that a large request gives a short text.
fn named_files(scopes: &[ReservationScope]) -> String {
    let names = scopes
        .iter()
        .take(NAMED_UNREAD_HOLDER_FILES)
        .map(|scope| scope.path.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    match scopes.len().saturating_sub(NAMED_UNREAD_HOLDER_FILES) {
        0 => names,
        others => format!("{names} and {others} more"),
    }
}

/// The told record compares complete lines, so an error must be one line.
fn one_line(error: &str) -> String { error.split_whitespace().collect::<Vec<_>>().join(" ") }
