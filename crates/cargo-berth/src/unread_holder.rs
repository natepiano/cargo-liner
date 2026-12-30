//! The answer to an edit or a claim when the reconciliation could not read a holder worktree.

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::alert;
use crate::alert::Alert;
use crate::edge::TargetObservation;
use crate::exit::BerthExit;
use crate::git::FailedGitRead;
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
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UnreadHolderRefusal {
    /// The open reservations of that worktree.
    pub(crate) reservations: Vec<ReservationId>,
    pub(crate) message:      String,
    cause:                   RefusalCause,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum RefusalCause {
    ReadFailed(FailedGitRead),
    HeadMoved,
}

#[derive(Clone, Copy)]
enum FileSelection {
    New,
    IncludeHeld,
}

#[derive(Clone, Copy)]
enum ChangeStage {
    Requested,
    Written,
    CommittedOutsideWidening,
}

impl ChangeStage {
    const fn outcome(self) -> &'static str {
        match self {
            Self::Requested => "cargo-berth did not permit this change.",
            Self::Written => {
                "The write is complete. This call reserved no file. If you have a reservation, do not release it before the next check."
            },
            Self::CommittedOutsideWidening => {
                "The write is complete. This call did not reserve these files. The next check compares them again. Do not release a reservation before that check."
            },
        }
    }
}

impl UnreadHolderRefusal {
    pub(crate) fn caused_by(&self, failure: &FailedGitRead) -> bool {
        matches!(&self.cause, RefusalCause::ReadFailed(cause) if cause == failure)
    }
}

/// The result of checking the files of one drift call.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum DriftFileJudgment {
    /// The call has no notice, alert or refusal.
    #[default]
    Clear,
    /// The call has at least one alert and no shared file.
    Alerts(CallerAlerts),
    /// The call wrote a file that both units hold.
    SharedFiles {
        message: String,
        alerts:  CallerAlerts,
    },
    /// A committed file needs another comparison. Other files can still widen the reservation.
    Recheck {
        message: String,
        alerts:  CallerAlerts,
    },
    /// `RefusalCause::ReadFailed` or `RefusalCause::HeadMoved` blocks acquisition.
    Withheld(UnreadHolderRefusal),
}

impl DriftFileJudgment {
    pub(crate) const fn needs_recheck(&self) -> bool { matches!(self, Self::Recheck { .. }) }

    pub(crate) const fn withheld(&self) -> bool { matches!(self, Self::Withheld(_)) }

    pub(crate) fn notice(&self) -> Option<&str> {
        match self {
            Self::Withheld(refusal) => Some(&refusal.message),
            Self::SharedFiles { message, .. } | Self::Recheck { message, .. } => Some(message),
            Self::Clear | Self::Alerts(_) => None,
        }
    }
}

/// The alerts of one request, until the answer to that request is known.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CallerAlerts {
    pub(crate) alerts: Vec<Alert>,
    ledger_directory:  PathBuf,
    acting:            WorktreeId,
    path_case:         PathCase,
}

impl CallerAlerts {
    pub(crate) fn new(
        report: &ReconciliationReport,
        repository: &RepositorySnapshot,
        alerts: Vec<Alert>,
    ) -> Self {
        Self {
            alerts,
            ledger_directory: repository.context().ledger_directory(),
            acting: report.invoking_worktree(),
            path_case: report.warning_path_case(),
        }
    }

    /// Show the alerts on an answer that permits the change.
    ///
    /// Keep hidden alerts in the payload. Only a visible alert starts the 24-hour interval.
    pub(crate) fn show_on(mut self, answer: OutputEnvelope) -> OutputEnvelope {
        if answer.exit_code() != BerthExit::Clear {
            return answer;
        }
        let visible = |alert: &Alert| answer.shows_caller_alert(alert);
        if !self.alerts.iter().any(visible) {
            return answer.with_caller_alerts(self.alerts);
        }
        if let [alert @ Alert::HolderUnread { .. }] = self.alerts.as_slice() {
            if matches!(
                hook::tell_repository_once(&self.ledger_directory, &alert.to_string()),
                UntoldDetail::NothingNew
            ) {
                return answer;
            }
        } else {
            hook::retain_untold_files(&self.ledger_directory, |known, added| {
                self.alerts.retain_mut(|alert| {
                    !visible(alert)
                        || alert.retain_untold(self.acting, self.path_case, known, added)
                });
            });
        }
        answer.with_caller_alerts(self.alerts)
    }
}

/// The files of one request that an unread holder can have changed.
struct UnjudgedFiles<'facts> {
    /// The open reservations of the holder.
    reservations: Vec<&'facts Reservation>,
    scopes:       Vec<ReservationScope>,
    shared:       Vec<ReservationScope>,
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

    fn refusal(&self, cause: RefusalCause, message: String) -> UnreadHolderRefusal {
        UnreadHolderRefusal {
            reservations: self.reservation_ids(),
            cause,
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
) -> Result<CallerAlerts, UnreadHolderRefusal> {
    let mut judged = CallerAlerts::new(report, repository, Vec::new());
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
            FileSelection::New,
        );
        judged.alerts.extend(judge_holder(
            report,
            repository,
            &files,
            failure,
            ChangeStage::Requested,
        )?);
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
    selection: FileSelection,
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
    let mut files = UnjudgedFiles {
        reservations,
        scopes: Vec::new(),
        shared: Vec::new(),
        path_case,
    };
    for scope in requested {
        if held.contains(scope) {
            if matches!(selection, FileSelection::IncludeHeld)
                && files
                    .reservations
                    .iter()
                    .any(|holder| files.is_declared_by(holder, scope))
            {
                files.shared.push(scope.clone());
            }
        } else if !protects_all(&protected, scope, path_case) {
            files.scopes.push(scope.clone());
        }
    }
    files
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
    failure: &FailedGitRead,
    stage: ChangeStage,
) -> Result<Option<Alert>, UnreadHolderRefusal> {
    let Some(holder) = files.reservations.first() else {
        return Ok(None);
    };
    if files.scopes.is_empty() {
        return Ok(None);
    }
    let worktree = holder.worktree_root();
    let outcome = stage.outcome();
    let snapshot = &report.repository_snapshot;
    let target_tip = snapshot.holder_extent_target(holder.id());
    let read = match target_tip {
        TargetObservation::Missing
        | TargetObservation::ObjectUnknown
        | TargetObservation::NotRead(_) => HolderFilesRead::NotReadable(failure.clone()),
        TargetObservation::Resolved(target) | TargetObservation::ExtentOnly(target) => repository
            .holder_files(&HolderFilesRequest {
                root: worktree.as_ref(),
                target,
                scopes: &files.scopes,
                claim_branches: &files.claim_branches(),
                path_case: files.path_case,
            }),
    };
    let error = match read {
        HolderFilesRead::Clean | HolderFilesRead::Absent => return Ok(None),
        HolderFilesRead::Changed => {
            let names = alert::named_scopes(&files.scopes);
            let affected = if files.scopes.len() == 1 {
                names
            } else {
                format!("at least one of these files: {names}")
            };
            let reason = match stage {
                ChangeStage::Requested => format!(
                    "cargo-berth did not permit this change, because the complete read of that worktree failed: {failure}."
                ),
                ChangeStage::Written | ChangeStage::CommittedOutsideWidening => {
                    format!("The complete read of that worktree failed: {failure}. {outcome}")
                },
            };
            return Err(files.refusal(RefusalCause::ReadFailed(failure.clone()), format!(
                "The worktree {worktree} has work in {affected}. {reason} Try again. If the error stays, repair that worktree."
            )));
        },
        HolderFilesRead::Moved => {
            let failed_read = match stage {
                ChangeStage::Requested => String::new(),
                ChangeStage::Written | ChangeStage::CommittedOutsideWidening => {
                    format!(" {failure}.")
                },
            };
            return Err(files.refusal(RefusalCause::HeadMoved, format!(
                "The worktree {worktree} changed its HEAD while cargo-berth checked {}.{failed_read} {outcome} Try again.",
                alert::named_scopes(&files.scopes)
            )));
        },
        HolderFilesRead::NotReadable(error) if &error == failure => one_line(&failure.to_string()),
        HolderFilesRead::NotReadable(error) => one_line(&format!("{failure}. {error}")),
    };
    let declared = files.declared();
    if declared.is_empty() {
        return Ok(Some(Alert::HolderUnread {
            worktree:     worktree.clone(),
            reservations: files.reservation_ids(),
            failure:      error,
        }));
    }
    let names = alert::named_scopes(&declared);
    let message = match target_tip {
        TargetObservation::Missing
        | TargetObservation::ObjectUnknown
        | TargetObservation::NotRead(_) => format!(
            "cargo-berth cannot read the target of the worktree {worktree}, which reserved {names}: {error}. {outcome} Try again. If the error stays, check the target branch and the branch configuration in Git."
        ),
        TargetObservation::Resolved(_) | TargetObservation::ExtentOnly(_) => format!(
            "cargo-berth cannot read the worktree {worktree}, which reserved {names}: {error}. {outcome} Try again. If the error stays, repair that worktree."
        ),
    };
    Err(files.refusal(RefusalCause::ReadFailed(failure.clone()), message))
}

/// `judge_writes` checks `requested` files for each unread holder, including shared declarations.
/// A refusal for a requested file returns `DriftFileJudgment::Withheld`.
/// For `committed` files outside widening, `inherited` identifies files that need no second read.
/// A refusal for those remaining files alone returns `DriftFileJudgment::Recheck`.
pub(crate) fn judge_writes(
    report: &ReconciliationReport,
    repository: &RepositorySnapshot,
    facts: &ReservationFacts,
    requested: &[ReservationScope],
    committed: &[ReservationScope],
    path_case: PathCase,
    inherited: impl Fn(ReservationId, &ReservationScope) -> bool,
) -> DriftFileJudgment {
    let mut alerts = Vec::new();
    let mut notices = Vec::new();
    let mut rechecks = Vec::new();
    for (holder, failure) in &report.unread_holders {
        let files = unjudged_files(
            report,
            facts,
            holder,
            requested,
            path_case,
            FileSelection::IncludeHeld,
        );
        if !files.shared.is_empty()
            && let Some(holder) = files.reservations.first()
        {
            notices.push(format!(
                "cargo-berth cannot verify the shared files {} in {}. {}.",
                alert::named_scopes(&files.shared),
                holder.worktree_root(),
                one_line(&failure.to_string())
            ));
        }
        if !committed.is_empty() {
            let mut earlier = unjudged_files(
                report,
                facts,
                holder,
                committed,
                path_case,
                FileSelection::New,
            );
            // A file received from one holder can still enter another holder's scope.
            let mut scopes = std::mem::take(&mut earlier.scopes);
            scopes.retain(|scope| {
                let mut declarations = earlier
                    .reservations
                    .iter()
                    .filter(|holder| earlier.is_declared_by(holder, scope))
                    .peekable();
                declarations.peek().is_none()
                    || declarations.any(|holder| !inherited(holder.id(), scope))
            });
            earlier.scopes = scopes;
            match judge_holder(
                report,
                repository,
                &earlier,
                failure,
                ChangeStage::CommittedOutsideWidening,
            ) {
                Ok(alert) => alerts.extend(alert),
                Err(refusal) => rechecks.push(refusal.message),
            }
        }
        match judge_holder(report, repository, &files, failure, ChangeStage::Written) {
            Ok(alert) => alerts.extend(alert),
            Err(mut refusal) => {
                notices.extend(rechecks);
                notices.push(refusal.message);
                refusal.message = notices.join("\n");
                return DriftFileJudgment::Withheld(refusal);
            },
        }
    }
    if notices.is_empty() && alerts.is_empty() && rechecks.is_empty() {
        return DriftFileJudgment::Clear;
    }
    let alerts = CallerAlerts::new(report, repository, alerts);
    if !rechecks.is_empty() {
        notices.extend(rechecks);
        DriftFileJudgment::Recheck {
            message: notices.join("\n"),
            alerts,
        }
    } else if notices.is_empty() {
        DriftFileJudgment::Alerts(alerts)
    } else {
        DriftFileJudgment::SharedFiles {
            message: notices.join("\n"),
            alerts,
        }
    }
}

/// The told record compares complete lines, so an error must be one line.
pub(crate) fn one_line(error: &str) -> String {
    error.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use serde_json::Error;
    use serde_json::json;

    use super::CallerAlerts;
    use super::protects_all;
    use crate::alert::Alert;
    use crate::drift::test_support;
    use crate::exit::BerthExit;
    use crate::hook;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger::ReservationScope;
    use crate::scope::PathCase;

    #[test]
    fn drift_keeps_a_hidden_alert_untold() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let alert = Alert::HolderUnread {
            worktree:     "/holder".parse()?,
            reservations: vec![ReservationId::new()],
            failure:      "unreadable index".to_owned(),
        };
        let alerts = CallerAlerts {
            alerts:           vec![alert.clone()],
            ledger_directory: directory.path().to_owned(),
            acting:           WorktreeId::new(),
            path_case:        PathCase::Sensitive,
        };
        let report = test_support::permitted_report(&json!({"status": "not_needed"}), &json!([]))?;
        let answer = alerts.show_on(test_support::drift_envelope(report));
        assert_eq!(answer.exit_code(), BerthExit::Clear);
        assert_eq!(answer.caller_alert_text(), None);
        assert!(!hook::repository_lines(directory.path()).contains(&alert.to_string()));
        Ok(())
    }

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
