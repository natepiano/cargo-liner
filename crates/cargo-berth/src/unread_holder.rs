//! The answer to an edit or a claim when the reconciliation could not read a holder worktree.

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::alert::Alert;
use crate::constants::NAMED_UNREAD_HOLDER_FILES;
use crate::edge::JudgedTargetTip;
use crate::exit::BerthExit;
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
use crate::ledger::ReservationScopeSet;
use crate::output::OutputEnvelope;
use crate::reconcile::ReconciliationReport;
use crate::reservation::Reservation;
use crate::reservation::ReservationFacts;
use crate::reservation::ReservationLifecycle;
use crate::scope::PathCase;
use crate::scope::ScopeContainmentIndex;

/// A change that stops because of a holder worktree.
#[derive(Debug)]
pub(crate) struct UnreadHolderRefusal {
    /// The open reservations of that worktree.
    pub(crate) reservations: Vec<ReservationId>,
    pub(crate) message:      String,
}

/// The alerts of one request, until the answer to that request is known.
#[derive(Debug)]
pub(crate) struct UnreadHolderAlerts {
    pub(crate) alerts: Vec<Alert>,
    ledger_directory:  PathBuf,
}

impl UnreadHolderAlerts {
    /// Show the alerts on an answer that permits the change.
    ///
    /// The repository gets each alert one time in 24 hours. A change that fails after the judgment
    /// records nothing, so the next try shows the alert.
    pub(crate) fn show_on(mut self, answer: OutputEnvelope) -> OutputEnvelope {
        if answer.exit_code() != BerthExit::Clear {
            return answer;
        }
        self.alerts.retain(|alert| {
            matches!(
                hook::tell_repository_once(&self.ledger_directory, &alert.to_string()),
                UntoldDetail::Untold(_)
            )
        });
        answer.with_unread_holders(self.alerts)
    }
}

/// The files of one request that an unread holder can have changed.
struct UnjudgedFiles<'facts> {
    /// The open reservations of the holder.
    reservations: Vec<&'facts Reservation>,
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
            .collect::<BTreeSet<_>>()
            .into_iter()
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
/// `reservations` must have the `ActingHeadContainment` that the overlap check of the caller uses.
/// This function skips a file only when `ReservationFacts::scopes_protected_from` names it.
pub(crate) fn judge(
    report: &ReconciliationReport,
    repository: &RepositorySnapshot,
    reservations: &ReservationFacts,
    requested: &ReservationScopeSet,
) -> Result<UnreadHolderAlerts, UnreadHolderRefusal> {
    let mut judged = UnreadHolderAlerts {
        alerts:           Vec::new(),
        ledger_directory: repository.context().ledger_directory(),
    };
    if report.unread_holders.is_empty() {
        return Ok(judged);
    }
    // After a failed read of the `PathCase`, `Insensitive` is safe, because it finds more overlaps.
    let path_case = PathCase::read(repository.common_directory()).unwrap_or(PathCase::Insensitive);
    for (holder, failure) in &report.unread_holders {
        let files = unjudged_files(
            report,
            reservations,
            holder,
            requested.as_slice(),
            path_case,
        );
        judged
            .alerts
            .extend(judge_holder(report, repository, &files, failure)?);
    }
    Ok(judged)
}

/// Select the files that no other rule judges.
///
/// The caller already holds some files. `ReservationFacts::scopes_protected_from` names others, and
/// the overlap answer applies to them. It does not name earlier work of the holder that the acting
/// HEAD contains, so this function keeps those files.
fn unjudged_files<'facts>(
    report: &ReconciliationReport,
    facts: &'facts ReservationFacts,
    (worktree, target): &(WorktreeId, IntegrationTarget),
    requested: &[ReservationScope],
    path_case: PathCase,
) -> UnjudgedFiles<'facts> {
    let acting_worktree = report.invoking_worktree();
    let reservations = facts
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
        facts
            .iter()
            .filter(|reservation| {
                reservation.actor().worktree == acting_worktree
                    && matches!(reservation.lifecycle(), ReservationLifecycle::Active)
            })
            .flat_map(|reservation| reservation.scopes().as_slice()),
    );
    // The overlap rule joins the protection of all the reservations of one checkout, so each of
    // them gives the same scopes here.
    let protected = reservations.first().map_or_else(Vec::new, |holder| {
        facts.scopes_protected_from(holder, acting_worktree, path_case)
    });
    let scopes = requested
        .iter()
        .filter(|scope| !held.contains(scope) && !protects_all(&protected, scope, path_case))
        .cloned()
        .collect();
    UnjudgedFiles {
        reservations,
        scopes,
        path_case,
    }
}

/// Whether these scopes protect each path of `requested`.
fn protects_all(
    protected: &[ReservationScope],
    requested: &ReservationScope,
    path_case: PathCase,
) -> bool {
    protected
        .iter()
        .any(|scope| scope.contains(requested, path_case))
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

#[cfg(test)]
mod tests {
    use serde_json::Error;
    use serde_json::json;

    use super::protects_all;
    use crate::ledger::ReservationScope;
    use crate::scope::PathCase;

    #[test]
    fn a_protected_file_does_not_protect_its_complete_folder() -> Result<(), Error> {
        let scope = |kind: &str, path: &str| {
            serde_json::from_value::<ReservationScope>(json!({"kind": kind, "path": path}))
        };
        let protected = [scope("file", "src/lib.rs")?];
        assert!(protects_all(
            &protected,
            &scope("file", "src/lib.rs")?,
            PathCase::Sensitive
        ));
        assert!(!protects_all(
            &protected,
            &scope("tree", "src")?,
            PathCase::Sensitive
        ));
        Ok(())
    }
}
