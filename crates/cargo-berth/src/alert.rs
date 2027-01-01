//! Durable alerts derived from retained journal state and current git evidence.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::Path;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use crate::constants::NAMED_UNREAD_HOLDER_FILES;
use crate::edge::JudgedTargetTip;
use crate::edge::RepositoryReservationEvidence;
use crate::edge::TargetObservation;
use crate::git;
use crate::git::GitError;
use crate::git::OperationObjectReader;
use crate::git::Reachability;
use crate::git::ReferenceLookup;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::IntegrationTarget;
use crate::ledger::ReservationScope;
use crate::output::EngineAnswerOccasion;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::ReleaseRevalidationSubject;
use crate::reservation::Reservation;
use crate::reservation::ReservationEvidenceState;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationReplayError;
use crate::reservation::RewrittenIntegrationTrunkCommit;
use crate::scope::PathCase;
use crate::worktree::WorktreeLiveness;

/// The JSON gives the target and the reservations only.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum CoverCause {
    #[default]
    AbsentFromJson,
    NoCheckout,
    UnavailableCheckout(String),
    NewClaim,
    WrongTip {
        checkout: String,
        tip:      GitObjectId,
    },
    Claim {
        checkout: String,
        failure:  CoverFailure,
    },
    TrunkUnread(String),
    Comparison(String),
    TargetChanged,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CoverFailure {
    Identity(String),
    Parent(String),
    ParentCommit(String),
    PathCase(String),
    Claim(String),
    UnexpectedOperation,
    RunMarker(String),
    Observation(String),
}

impl Display for CoverFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identity(error) => {
                write!(formatter, "Cannot read the worktree identity. {error}")
            },
            Self::Parent(error) => write!(formatter, "Cannot select the parent branch. {error}"),
            Self::ParentCommit(error) => {
                write!(formatter, "Cannot read the parent commit. {error}")
            },
            Self::PathCase(error) => {
                write!(formatter, "Cannot read the letter case setting. {error}")
            },
            Self::Claim(error) => write!(formatter, "Cannot claim the cover. {error}"),
            Self::UnexpectedOperation => {
                formatter.write_str("The cover operation did not produce a claim.")
            },
            Self::RunMarker(error) => write!(formatter, "Cannot read the run marker. {error}"),
            Self::Observation(error) => write!(formatter, "Cannot confirm the cover. {error}"),
        }
    }
}

impl CoverCause {
    pub(crate) fn step(&self) -> String {
        match self {
            Self::AbsentFromJson => "The JSON does not give the cause.".to_owned(),
            Self::NoCheckout => {
                "The target has no checkout. The target owner must register a worktree.".to_owned()
            },
            Self::UnavailableCheckout(path) => format!(
                "The registration at {path} is prunable or its checkout is unavailable. The checkout owner must repair or prune the registration."
            ),
            Self::NewClaim => {
                "This pass claimed the cover. The next pass must confirm it.".to_owned()
            },
            Self::WrongTip { checkout, tip } => format!(
                "The commit of the checkout at {checkout} differs from the judged tip {tip}. The checkout owner must preserve local commits and publish or update the branch."
            ),
            Self::Claim { checkout, failure } => {
                let step = match failure {
                    CoverFailure::Parent(_) | CoverFailure::PathCase(_) => {
                        "The repository owner must correct the named file or setting."
                    },
                    CoverFailure::Observation(_) => {
                        "The checkout owner must check the reported cause."
                    },
                    _ => "The checkout owner must correct the reported error.",
                };
                format!("The checkout at {checkout} has no confirmed cover. {failure} {step}")
            },
            Self::TrunkUnread(trunk) => format!("Cannot read the trunk {trunk}"),
            Self::Comparison(error) => format!(
                "Cannot compare the target with the trunk. {error} The repository owner must correct the comparison error."
            ),
            Self::TargetChanged => {
                "The target changed after the cover check. The next pass must check the new tip."
                    .to_owned()
            },
        }
    }
}

/// The comparison of saved work with the trunk.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum UncoveredComparison {
    /// The target and the trunk differ in the requested files.
    Changed {
        /// The paths of the files that can conflict.
        files: Vec<ReservationScopePath>,
    },
    /// The comparison failed before it could identify the changed files.
    Failed {
        /// The holder scopes that overlap the request.
        scopes: Vec<ReservationScope>,
        /// The comparison error in one line.
        error:  String,
    },
}

/// A persistent coordination condition that remains until journal state resolves it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "alert")]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub(crate) enum Alert {
    /// A live reservation's recorded integration branch no longer exists.
    TargetMissing {
        /// The unreleased reservation still assigned to the missing target.
        reservation_id: ReservationId,
        /// The recorded integration branch that no longer resolves.
        target:         IntegrationTarget,
        /// The retarget command that restores a resolvable integration branch.
        commands:       Vec<String>,
    },
    /// A present integration branch has waiting reservations without a current cover.
    TargetUncovered {
        target:               IntegrationTarget,
        waiting_reservations: Vec<ReservationId>,
        #[serde(skip)]
        cause:                CoverCause,
    },
    /// An open reservation has no registered checkout.
    HolderWithoutCheckout {
        #[serde(skip)]
        caller:         bool,
        reservation_id: ReservationId,
        recovery:       String,
    },
    CheckoutRepairFailed {
        path:    String,
        failure: String,
    },
    /// A failed branch observation retains protection until the repository can answer again.
    MergeExtentUnavailable {
        /// The reservation whose last successful surface remains protected.
        #[schemars(with = "String")]
        reservation_id: ReservationId,
        /// The failed observation reported by Git or holder validation.
        failure:        String,
    },
    /// An edit or a claim passed although cargo-berth could not read a holder worktree.
    ///
    /// One repository gets this alert one time for each folder and error, and again after 24 hours.
    HolderUnread {
        /// The folder of the worktree that was not read.
        worktree:     CanonicalWorktreeRoot,
        /// The open reservations of that worktree.
        reservations: Vec<ReservationId>,
        /// The error of the read, in one line.
        failure:      String,
    },
    /// A permitted change can conflict with saved work on a target without a cover.
    UncoveredWork {
        /// The reservation that saved the work.
        reservation_id: ReservationId,
        /// The folder of the holder worktree.
        worktree:       CanonicalWorktreeRoot,
        /// The branch that received the work.
        target:         IntegrationTarget,
        /// The repository trunk.
        trunk:          IntegrationTarget,
        /// The result of comparing the target with the trunk.
        comparison:     UncoveredComparison,
    },
    /// A released reservation no longer has affirmative integration evidence.
    LostIntegrationEvidence(LostIntegrationEvidenceAlert),
    /// A protected reservation has no validated worktree holder.
    OrphanedOutstanding(OrphanedOutstandingAlert),
}

impl Alert {
    pub(crate) const FAILED_COMPARISON_SUMMARY: &str =
        "cargo-berth could not compare the target with the trunk.";

    pub(crate) fn file_key(
        acting: WorktreeId,
        id: ReservationId,
        target: &IntegrationTarget,
        file: &ReservationScopePath,
        case: PathCase,
    ) -> String {
        format!(
            "uncovered_work {acting} {id} {} file {:?}",
            target.reference(),
            file_identity(file, case)
        )
    }

    /// Each entry for `Alert::file_key` expires separately.
    /// The failure key cannot match a file named `failed`.
    pub(crate) fn retain_untold(
        &mut self,
        acting: WorktreeId,
        case: PathCase,
        known: &BTreeSet<String>,
        added: &mut BTreeSet<String>,
    ) -> bool {
        let Self::UncoveredWork {
            reservation_id,
            target,
            comparison,
            ..
        } = self
        else {
            let mut fresh = false;
            for line in self.to_string().split('\n').filter(|line| !line.is_empty()) {
                fresh |= !known.contains(line) && added.insert(line.to_owned());
            }
            return fresh;
        };
        let UncoveredComparison::Changed { files } = comparison else {
            let key = format!(
                "uncovered_work {acting} {reservation_id} {} failed",
                target.reference()
            );
            return !known.contains(&key) && added.insert(key);
        };
        let mut unnamed = HashSet::new();
        let mut named = 0;
        files.retain(|file| {
            let key = Self::file_key(acting, *reservation_id, target, file, case);
            if known.contains(&key) || added.contains(&key) {
                return false;
            }
            if named == NAMED_UNREAD_HOLDER_FILES {
                return unnamed.insert(key);
            }
            added.insert(key);
            named += 1;
            true
        });
        !files.is_empty()
    }

    /// Only the board reports failed checkout repairs.
    pub(crate) fn outside_board(mut alerts: Vec<Self>) -> Vec<Self> {
        alerts.retain(|alert| !matches!(alert, Self::CheckoutRepairFailed { .. }));
        alerts
    }

    /// Omit recovery when the answer gives a command for the same reservation.
    pub(crate) fn repeats_instruction(&self, message: &str) -> bool {
        let Self::HolderWithoutCheckout { reservation_id, .. } = self else {
            return false;
        };
        let id = reservation_id.to_string();
        message
            .split("`cargo-berth ")
            .skip(1)
            .filter_map(|part| part.split_once('`'))
            .any(|(command, _)| command.split_whitespace().any(|word| word == id))
    }

    /// These alerts address the caller that can change the files.
    pub(crate) const fn for_caller(&self) -> bool {
        matches!(
            self,
            Self::HolderUnread { .. }
                | Self::UncoveredWork { .. }
                | Self::HolderWithoutCheckout { caller: true, .. }
        )
    }

    /// A failed target read takes precedence over a failed holder read.
    pub(crate) const fn concerns_holder(&self, target: &TargetObservation) -> bool {
        match self {
            Self::OrphanedOutstanding(_)
            | Self::HolderWithoutCheckout { .. }
            | Self::HolderUnread { .. } => true,
            Self::MergeExtentUnavailable { .. } => matches!(target, TargetObservation::Resolved(_)),
            _ => false,
        }
    }

    pub(crate) fn retain_after_retarget(
        &mut self,
        id: ReservationId,
        previous: &IntegrationTarget,
        observation: &TargetObservation,
        current: &IntegrationTarget,
    ) -> bool {
        if matches!(self, Self::MergeExtentUnavailable { reservation_id, .. } if *reservation_id == id)
        {
            return previous == current || self.concerns_holder(observation);
        }
        self.retain_current_target(id, current)
    }

    /// Keep the alerts that still apply after a target change.
    fn retain_current_target(&mut self, id: ReservationId, current: &IntegrationTarget) -> bool {
        match self {
            Self::TargetMissing { reservation_id, .. } => *reservation_id != id,
            Self::TargetUncovered { target, .. } if target != current => {
                self.retain_reservations(|waiting| waiting != id)
            },
            _ => true,
        }
    }

    /// Keep a shared alert while at least one reservation still waits.
    pub(crate) fn retain_reservations(&mut self, keep: impl Fn(ReservationId) -> bool) -> bool {
        if let Self::TargetUncovered {
            waiting_reservations,
            ..
        }
        | Self::HolderUnread {
            reservations: waiting_reservations,
            ..
        } = self
        {
            waiting_reservations.retain(|id| keep(*id));
            !waiting_reservations.is_empty()
        } else {
            self.reservation_ids().iter().copied().all(keep)
        }
    }

    /// Return every reservation whose holder this alert concerns.
    ///
    /// An uncovered target concerns every reservation waiting on it, so each of their holders
    /// is one it is addressed to.
    const fn reservation_ids(&self) -> &[ReservationId] {
        match self {
            Self::CheckoutRepairFailed { .. } => &[],
            Self::TargetMissing { reservation_id, .. }
            | Self::UncoveredWork { reservation_id, .. }
            | Self::HolderWithoutCheckout { reservation_id, .. }
            | Self::MergeExtentUnavailable { reservation_id, .. } => {
                std::slice::from_ref(reservation_id)
            },
            Self::TargetUncovered {
                waiting_reservations,
                ..
            } => waiting_reservations.as_slice(),
            Self::HolderUnread { reservations, .. } => reservations.as_slice(),
            Self::LostIntegrationEvidence(lost_integration_evidence_alert) => {
                std::slice::from_ref(&lost_integration_evidence_alert.reservation_id)
            },
            Self::OrphanedOutstanding(orphaned_outstanding_alert) => {
                std::slice::from_ref(&orphaned_outstanding_alert.reservation_id)
            },
        }
    }

    /// Count the git queries that established this orphan recovery verdict.
    pub(crate) const fn recovery_evidence_query_count(&self) -> u64 {
        let Self::OrphanedOutstanding(orphan) = self else {
            return 0;
        };
        match orphan.branch_ref_status {
            BranchRefStatus::Present { .. } => 4,
            BranchRefStatus::Missing { .. } => 3,
            BranchRefStatus::Detached => 2,
        }
    }

    /// Name this alert in one line for a heading; the `Display` line carries its recovery.
    pub(crate) fn summary(&self) -> String {
        match self {
            Self::TargetMissing {
                reservation_id,
                target,
                ..
            } => format!(
                "cargo-berth found integration target {} missing for reservation {reservation_id}",
                target.short_name()
            ),
            Self::TargetUncovered {
                target,
                cause: CoverCause::NoCheckout,
                ..
            } => format!(
                "cargo-berth found no registered worktree cover for integration target {}",
                target.short_name()
            ),
            Self::TargetUncovered { target, .. } => format!(
                "Integration target {} lacks a current cover",
                target.short_name()
            ),
            Self::CheckoutRepairFailed { path, .. } => {
                format!("cargo-berth could not repair {path}.")
            },
            Self::HolderWithoutCheckout { reservation_id, .. } => {
                format!("The holder of reservation {reservation_id} has no checkout.")
            },
            Self::MergeExtentUnavailable { reservation_id, .. } => format!(
                "cargo-berth could not observe the merge extent of reservation {reservation_id}, which keeps its previous protection"
            ),
            Self::UncoveredWork {
                comparison: UncoveredComparison::Failed { .. },
                ..
            } => Self::FAILED_COMPARISON_SUMMARY.to_owned(),
            Self::UncoveredWork { target, .. } => format!(
                "Your change can conflict with work on {}.",
                target.short_name()
            ),
            Self::HolderUnread { worktree, .. } => {
                format!("cargo-berth could not read the work of the worktree {worktree}")
            },
            Self::LostIntegrationEvidence(lost_integration_evidence_alert) => format!(
                "cargo-berth lost the integration evidence of released reservation {}",
                lost_integration_evidence_alert.reservation_id
            ),
            Self::OrphanedOutstanding(orphaned_outstanding_alert) => format!(
                "cargo-berth found no validated worktree holder for protected reservation {}",
                orphaned_outstanding_alert.reservation_id
            ),
        }
    }
}

impl Display for Alert {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::TargetMissing {
                reservation_id,
                target,
                ..
            } => formatter.write_str(&target_missing_detail(*reservation_id, target)),
            Self::TargetUncovered {
                target,
                waiting_reservations,
                cause,
            } => formatter.write_str(&target_uncovered_detail(
                target,
                waiting_reservations,
                cause,
            )),
            Self::CheckoutRepairFailed { path, failure } => {
                write!(formatter, "cargo-berth could not repair {path}. {failure}")
            },
            Self::HolderWithoutCheckout { recovery, .. } => formatter.write_str(recovery),
            Self::MergeExtentUnavailable {
                reservation_id,
                failure,
            } => write!(
                formatter,
                "Reservation {reservation_id} retains its previous merge protection: {failure}."
            ),
            Self::UncoveredWork {
                reservation_id,
                worktree,
                target,
                trunk,
                comparison,
            } => {
                let target = target.short_name();
                let trunk = trunk.short_name();
                match comparison {
                    UncoveredComparison::Changed { files } => write!(
                        formatter,
                        "WARNING: {} also changed in reservation {reservation_id} of {worktree}. The files differ between {target} and {trunk}. cargo-berth could not confirm a cover for this work. Your change can conflict with it when {target} merges.",
                        named_files(files.iter())
                    ),
                    UncoveredComparison::Failed { scopes, error } => write!(
                        formatter,
                        "WARNING: Reservation {reservation_id} reserves {}. cargo-berth cannot compare {target} with {trunk}. The comparison failed. {error}. Your change can conflict with the reserved work.",
                        named_scopes(scopes).replace(['\r', '\n'], " ")
                    ),
                }
            },
            Self::HolderUnread {
                worktree, failure, ..
            } => write!(
                formatter,
                "cargo-berth cannot read the work of the worktree {worktree}: {failure}. The files that this worktree changed but did not reserve have no protection. Send this alert to your showrunner."
            ),
            Self::LostIntegrationEvidence(lost_integration_evidence_alert) => {
                match &lost_integration_evidence_alert.recovery {
                    LostEvidenceRecovery::VerifyResolvedTrunk { trunk_oid, .. } => write!(
                        formatter,
                        "INTEGRATION EVIDENCE LOST: released reservation {} remains non-blocking, and integration target commit {} carries protected tip {}. Run `cargo-berth resolve {} --integrated-as {}`. Inspect `cargo-berth board --reservation {} --json`.",
                        lost_integration_evidence_alert.reservation_id,
                        trunk_oid,
                        lost_integration_evidence_alert.protected_tip,
                        lost_integration_evidence_alert.reservation_id,
                        trunk_oid,
                        lost_integration_evidence_alert.reservation_id,
                    ),
                    LostEvidenceRecovery::NameCarryingTrunkCommit { trunk_oid, .. } => write!(
                        formatter,
                        "INTEGRATION EVIDENCE LOST: released reservation {} remains non-blocking, but its integration target at {} no longer proves protected tip {}. If an integration target commit carries the released work, run `cargo-berth resolve {} --integrated-as <TARGET_COMMIT>` naming that commit. If the work landed where git cannot match it, such as a reworked squash or a branch other than the integration target, run `cargo-berth resolve {} --retire-orphan --why <reason>`. Otherwise restore the work first. Inspect `cargo-berth board --reservation {} --json`.",
                        lost_integration_evidence_alert.reservation_id,
                        trunk_oid,
                        lost_integration_evidence_alert.protected_tip,
                        lost_integration_evidence_alert.reservation_id,
                        lost_integration_evidence_alert.reservation_id,
                        lost_integration_evidence_alert.reservation_id,
                    ),
                    LostEvidenceRecovery::ResolveTrunkFirst { .. } => write!(
                        formatter,
                        "INTEGRATION EVIDENCE LOST: released reservation {} remains non-blocking, and its integration target does not currently resolve to a known object, so protected tip {} cannot be proved either way. Resolve the integration target first, then rerun. Inspect `cargo-berth board --reservation {} --json`.",
                        lost_integration_evidence_alert.reservation_id,
                        lost_integration_evidence_alert.protected_tip,
                        lost_integration_evidence_alert.reservation_id,
                    ),
                }
            },
            Self::OrphanedOutstanding(orphaned_outstanding_alert) => write!(
                formatter,
                "Alert: orphaned outstanding reservation {} at protected tip {}; branch {}; object {}; retention {}; recovery {}.",
                orphaned_outstanding_alert.reservation_id,
                orphaned_outstanding_alert.protected_tip,
                orphaned_outstanding_alert.branch_ref_status,
                orphaned_outstanding_alert.object_availability,
                orphaned_outstanding_alert.retention_ref,
                orphaned_outstanding_alert.recoverability,
            ),
        }
    }
}

pub(crate) fn file_identity(path: &ReservationScopePath, case: PathCase) -> Cow<'_, str> {
    match case {
        PathCase::Sensitive => Cow::Borrowed(path.as_str()),
        PathCase::Insensitive => Cow::Owned(
            ReservationScope::file(path.clone())
                .component_keys(case)
                .join("/"),
        ),
    }
}

pub(crate) fn named_scopes(scopes: &[ReservationScope]) -> String {
    named_files(scopes.iter().map(|scope| &scope.path))
}

/// Limit the number of file names in a warning.
fn named_files<'a>(paths: impl ExactSizeIterator<Item = &'a ReservationScopePath>) -> String {
    let others = paths.len().saturating_sub(NAMED_UNREAD_HOLDER_FILES);
    let names = paths
        .take(NAMED_UNREAD_HOLDER_FILES)
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    match others {
        0 => names,
        _ => format!("{names} and {others} more"),
    }
}

/// The worktree recorded as holding one reservation, and whether git validates it now.
#[derive(Clone, Copy)]
pub(crate) struct AlertHolder {
    /// The worktree whose journal actor holds the reservation.
    pub(crate) worktree: WorktreeId,
    /// Whether that worktree was validated by the reconciliation that derived the alerts.
    pub(crate) liveness: WorktreeLiveness,
}

impl AlertHolder {
    /// Whose work an alert about only this holder concerns.
    fn concern(self, invoking_worktree: WorktreeId) -> AlertConcern {
        if self.worktree == invoking_worktree {
            return AlertConcern::InvokingWorktree;
        }
        match self.liveness {
            WorktreeLiveness::Live => AlertConcern::LiveHolderElsewhere,
            WorktreeLiveness::Unavailable => AlertConcern::LockedHolder,
            WorktreeLiveness::OrphanCandidate
            | WorktreeLiveness::Orphaned
            | WorktreeLiveness::Unknown => AlertConcern::NoLiveHolder,
        }
    }
}

/// Whose work one alert concerns, measured from the worktree a response answers.
///
/// The variants are in priority order. An alert with more than one holder has the greatest
/// concern of its holders.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
enum AlertConcern {
    /// No worktree that git validates as [`WorktreeLiveness::Live`] and no locked worktree holds
    /// any reservation the alert names.
    #[default]
    NoLiveHolder,
    /// No worktree that git validates as [`WorktreeLiveness::Live`] holds any reservation the
    /// alert names, but git keeps the worktree of one of them locked.
    LockedHolder,
    /// Another worktree that git validates as [`WorktreeLiveness::Live`] holds the alert's
    /// reservations.
    LiveHolderElsewhere,
    /// The invoking worktree holds a reservation the alert names.
    InvokingWorktree,
}

/// How one response states an outstanding incursion to its reader.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IncursionStatement {
    /// The reader must resolve the incident before it changes more files.
    Stop,
    /// The straying reservation has the concern [`AlertConcern::LockedHolder`]. Any reader can
    /// answer the incident, but its own work continues.
    LockedOwnerNotice,
    /// The straying reservation has the concern [`AlertConcern::NoLiveHolder`]. Any reader can
    /// answer the incident, but its own work continues.
    OwnerlessNotice,
}

/// Whether one response states the work of some reservations, and how it states their incursions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AlertDelivery {
    /// The response states the alerts, and it states each incursion as this [`IncursionStatement`].
    Delivered(IncursionStatement),
    /// This response states nothing. A response to another worktree or on another
    /// [`EngineAnswerOccasion`] states the work.
    LeftToOtherResponse,
}

/// Which alerts one response delivers, decided by the [`EngineAnswerOccasion`] it answers on.
///
/// A verb run by hand answers for the whole repository, so it delivers every alert. A harness
/// hook answers one worktree's session, and an alert names work only the holder of its
/// reservation can resolve. After a Bash call the hook therefore delivers only the alerts the
/// invoking worktree holds. While a session opens it also delivers alerts no live worktree
/// holds, so an alert whose holder is gone still reaches a session that can act on it.
pub(crate) struct AlertRouting {
    occasion:          EngineAnswerOccasion,
    invoking_worktree: WorktreeId,
    holders:           HashMap<ReservationId, AlertHolder>,
}

impl AlertRouting {
    pub(crate) const fn new(
        occasion: EngineAnswerOccasion,
        invoking_worktree: WorktreeId,
        holders: HashMap<ReservationId, AlertHolder>,
    ) -> Self {
        Self {
            occasion,
            invoking_worktree,
            holders,
        }
    }

    /// Keep only the alerts this response's occasion delivers.
    pub(crate) fn route(&self, alerts: Vec<Alert>) -> Vec<Alert> {
        alerts
            .into_iter()
            .filter(|alert| alert.for_caller() || self.delivers(alert.reservation_ids()))
            .collect()
    }

    /// Whether an alert naming these reservations reaches this response's reader.
    pub(crate) fn delivers(&self, reservation_ids: &[ReservationId]) -> bool {
        matches!(self.delivery(reservation_ids), AlertDelivery::Delivered(_))
    }

    /// How this response states the alerts and the incursions of these reservations.
    pub(crate) fn delivery(&self, reservation_ids: &[ReservationId]) -> AlertDelivery {
        match (self.occasion, self.concern(reservation_ids)) {
            (EngineAnswerOccasion::DirectInvocation, _) | (_, AlertConcern::InvokingWorktree) => {
                AlertDelivery::Delivered(IncursionStatement::Stop)
            },
            (EngineAnswerOccasion::OpeningSession, AlertConcern::LockedHolder) => {
                AlertDelivery::Delivered(IncursionStatement::LockedOwnerNotice)
            },
            (EngineAnswerOccasion::OpeningSession, AlertConcern::NoLiveHolder) => {
                AlertDelivery::Delivered(IncursionStatement::OwnerlessNotice)
            },
            (
                EngineAnswerOccasion::CompletedBashCall,
                AlertConcern::LiveHolderElsewhere
                | AlertConcern::LockedHolder
                | AlertConcern::NoLiveHolder,
            )
            | (EngineAnswerOccasion::OpeningSession, AlertConcern::LiveHolderElsewhere) => {
                AlertDelivery::LeftToOtherResponse
            },
        }
    }

    /// Whether the invoking worktree holds any of these reservations.
    pub(crate) fn invoking_worktree_holds(&self, reservation_ids: &[ReservationId]) -> bool {
        self.concern(reservation_ids) == AlertConcern::InvokingWorktree
    }

    fn concern(&self, reservation_ids: &[ReservationId]) -> AlertConcern {
        reservation_ids
            .iter()
            .filter_map(|reservation_id| self.holders.get(reservation_id))
            .map(|holder| holder.concern(self.invoking_worktree))
            .max()
            .unwrap_or_default()
    }
}

/// The transaction can find a new branch or tip. Keep separate failures of the stale comparison.
pub(crate) fn record_missing_cover(
    alerts: &mut Vec<Alert>,
    target: &IntegrationTarget,
    id: ReservationId,
    cause: CoverCause,
) {
    alerts.retain_mut(|alert| {
        if !alert.retain_current_target(id, target) {
            return false;
        }
        if let Alert::TargetUncovered {
            target: branch,
            cause: old,
            ..
        } = alert
            && branch == target
            && !matches!(old, CoverCause::TrunkUnread(_) | CoverCause::Comparison(_))
            && *old != cause
        {
            // The latest cover decision applies to the whole branch.
            old.clone_from(&cause);
        }
        true
    });
    let has_comparison = alerts.iter().any(|alert| {
        matches!(alert, Alert::TargetUncovered {
            target: branch,
            cause: CoverCause::TrunkUnread(_) | CoverCause::Comparison(_),
            waiting_reservations,
        } if branch == target && waiting_reservations.contains(&id))
    });
    if !has_comparison {
        add_uncovered(alerts, target, id, cause);
    }
}

pub(crate) fn add_uncovered(
    alerts: &mut Vec<Alert>,
    target: &IntegrationTarget,
    id: ReservationId,
    cause: CoverCause,
) {
    for alert in alerts.iter_mut() {
        if let Alert::TargetUncovered {
            target: branch,
            waiting_reservations,
            cause: reason,
        } = alert
            && branch == target
            && *reason == cause
        {
            if !waiting_reservations.contains(&id) {
                waiting_reservations.push(id);
            }
            return;
        }
    }
    alerts.push(Alert::TargetUncovered {
        target: target.clone(),
        waiting_reservations: vec![id],
        cause,
    });
}

pub(crate) fn remove_reservation_from_alerts(
    alerts: &mut Vec<Alert>,
    id: ReservationId,
    obsolete: impl Fn(&Alert) -> bool,
) {
    alerts
        .retain_mut(|alert| !obsolete(alert) || alert.retain_reservations(|waiting| waiting != id));
}

/// Render the shared human guidance for a missing recorded integration branch.
pub(crate) fn target_missing_detail(
    reservation_id: ReservationId,
    target: &IntegrationTarget,
) -> String {
    format!(
        "TARGET MISSING: reservation {reservation_id} targets {}, which no longer resolves. Run `cargo-berth retarget {reservation_id} --target <branch>`.",
        target.short_name()
    )
}

/// Give the next command for an integration branch without a current cover.
pub(crate) fn target_uncovered_detail(
    target: &IntegrationTarget,
    waiting_reservations: &[ReservationId],
    cause: &CoverCause,
) -> String {
    let ids = waiting_reservations
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Target {} has no current cover. Reservations {ids} remain open. {} Run `cargo-berth board` again. For your outstanding reservation, {}",
        target.short_name(),
        cause.step(),
        waiting_proof_step("<id>")
    )
}

/// Name the command that ends `reservation` after its proof, or tells why it stays open.
///
/// The text completes a sentence that starts with the condition for the command.
pub(crate) fn waiting_proof_step(reservation: &str) -> String {
    format!(
        "run `cargo-berth release {reservation}`. That command ends the reservation, or it tells why the reservation stays open."
    )
}

/// Lost affirmative Git evidence for a terminal reservation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "lost_integration_evidence_alert")]
pub(crate) struct LostIntegrationEvidenceAlert {
    /// The released reservation whose evidence no longer proves integration.
    #[schemars(with = "String")]
    reservation_id:  ReservationId,
    /// The fixed checkpoint commit whose released work needs confirmation.
    protected_tip:   ProtectedReservationTip,
    /// What the current repository observation proves about the released evidence.
    evidence_status: LostIntegrationEvidenceStatus,
    /// The recovery path selected by whether the reservation's integration target resolved.
    recovery:        LostEvidenceRecovery,
}

impl LostIntegrationEvidenceAlert {
    /// Return the released reservation whose integration evidence was lost.
    pub(crate) const fn reservation_id(&self) -> ReservationId { self.reservation_id }

    /// Borrow the released reservation's fixed checkpoint commit.
    pub(crate) const fn protected_tip(&self) -> &ProtectedReservationTip { &self.protected_tip }

    /// Borrow the current non-affirmative evidence status.
    pub(crate) const fn evidence_status(&self) -> &LostIntegrationEvidenceStatus {
        &self.evidence_status
    }

    /// Borrow the recovery path supported by the current integration-target observation.
    pub(crate) const fn recovery(&self) -> &LostEvidenceRecovery { &self.recovery }
}

declare_wire_enum! {
    /// A non-affirmative integration status eligible for a lost-evidence alert.
    ///
    /// A target branch that no longer resolves is judged by trunk instead, and `trunk` in these
    /// wire names means whichever branch judged the reservation.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[schemars(rename = "lost_integration_evidence_status")]
    #[serde(tag = "status", rename_all = "snake_case")]
    pub(crate) enum LostIntegrationEvidenceStatus {
        /// The protected work is not reachable from the reservation's integration target.
        NotIntegrated => "not_integrated";
        /// The integration target no longer contains evidence that was verified earlier.
        TrunkRewritten => "trunk_rewritten";
        /// Git could not resolve an object required by the evidence query.
        ObjectUnknown => "object_unknown";
    }
}

/// Recovery instructions distinguished by whether the reservation's integration target resolved.
///
/// A target branch that no longer resolves is judged by trunk instead, and `trunk` in these wire
/// names means whichever branch judged the reservation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "lost_evidence_recovery")]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum LostEvidenceRecovery {
    /// An integration-target commit already proves the protected work; the operator can name it.
    VerifyResolvedTrunk {
        /// The integration-target commit that carries the protected work.
        #[schemars(with = "String")]
        #[schemars(length(min = 1))]
        trunk_oid: GitObjectId,
        /// The typed resolution available after the operator verifies the work.
        action:    LostEvidenceRecoveryCommand,
    },
    /// The integration target resolved without the protected work, so no commit of it can be named.
    NameCarryingTrunkCommit {
        /// The integration target's current commit, which does not contain the protected work.
        #[schemars(with = "String")]
        #[schemars(length(min = 1))]
        trunk_oid:  GitObjectId,
        /// The typed resolution available once an integration-target commit carries the work.
        action:     LostEvidenceRecoveryCommand,
        /// The typed retirement available when the work landed where git cannot match it.
        retirement: LostEvidenceRetirementCommand,
    },
    /// No integration-target object resolved, so no repair is available until the target resolves.
    ResolveTrunkFirst {
        /// The typed resolution that becomes available after the integration target resolves.
        action: LostEvidenceRecoveryCommand,
    },
}

/// The reservation recovery command represented without a stringly typed flag.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "lost_evidence_recovery_action")]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum LostEvidenceRecoveryCommand {
    /// Replace lost Git-backed evidence with an operator-verified integration-target commit.
    ResolveIntegratedAs {
        #[schemars(with = "String")]
        reservation_id: ReservationId,
    },
}

/// The orphan retirement represented without a stringly typed flag.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "lost_evidence_retirement_action")]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum LostEvidenceRetirementCommand {
    /// Retire the reservation with a stated reason instead of naming a carrying commit.
    ResolveRetireOrphan {
        #[schemars(with = "String")]
        reservation_id: ReservationId,
    },
}

/// Whether the reconciliation pass that found an orphan proved its protected work in the
/// reservation's integration target.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", content = "commit", rename_all = "snake_case")]
pub(crate) enum OrphanIntegrationEvidence {
    /// This integration-target commit carries the protected work.
    Proven(#[schemars(with = "String")] RewrittenIntegrationTrunkCommit),
    /// No integration-target commit was shown to carry the protected work.
    Unproven,
}

impl From<&RepositoryReservationEvidence> for OrphanIntegrationEvidence {
    fn from(evidence: &RepositoryReservationEvidence) -> Self {
        match evidence {
            RepositoryReservationEvidence::Outstanding {
                integration_status:
                    IntegrationEvidenceStatus::Integrated {
                        trunk_oid, witness, ..
                    },
                ..
            } => Self::Proven(witness.resolve(trunk_oid)),
            RepositoryReservationEvidence::Active
            | RepositoryReservationEvidence::Outstanding { .. }
            | RepositoryReservationEvidence::Released { .. }
            | RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint { .. }
            | RepositoryReservationEvidence::ReleasedWithoutCheckpoint { .. } => Self::Unproven,
        }
    }
}

/// The disposition choices supported by an orphan's retained work and observed integration target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum OrphanResolutionAction {
    /// Recover retained work, or confirm its integration against the observed integration target.
    Recover(LostEvidenceRecovery),
    /// The unavailable commit requires explicit retirement or abandonment.
    RetireOrAbandon,
}

impl OrphanResolutionAction {
    /// Select recovery guidance without making another repository observation.
    pub(crate) fn new(
        orphan: &OrphanedOutstandingAlert,
        judged_target_tip: &JudgedTargetTip,
    ) -> Self {
        match orphan.recoverability() {
            RecoverabilityVerdict::CommitUnavailable => Self::RetireOrAbandon,
            RecoverabilityVerdict::RecoverableFromBranch
            | RecoverabilityVerdict::RecoverableFromProtectedTip => {
                let action = LostEvidenceRecoveryCommand::ResolveIntegratedAs {
                    reservation_id: orphan.reservation_id(),
                };
                Self::Recover(match (orphan.integration_evidence(), judged_target_tip) {
                    (OrphanIntegrationEvidence::Proven(carrying_commit), _) => {
                        LostEvidenceRecovery::VerifyResolvedTrunk {
                            trunk_oid: carrying_commit.as_ref().clone(),
                            action,
                        }
                    },
                    (OrphanIntegrationEvidence::Unproven, JudgedTargetTip::Resolved(trunk_oid)) => {
                        LostEvidenceRecovery::NameCarryingTrunkCommit {
                            trunk_oid: trunk_oid.clone(),
                            action,
                            retirement: LostEvidenceRetirementCommand::ResolveRetireOrphan {
                                reservation_id: orphan.reservation_id(),
                            },
                        }
                    },
                    (OrphanIntegrationEvidence::Unproven, JudgedTargetTip::ObjectUnknown) => {
                        LostEvidenceRecovery::ResolveTrunkFirst { action }
                    },
                })
            },
        }
    }

    /// Name the available commands, retaining both dispositions when work is unavailable.
    pub(crate) fn commands(&self, reservation_id: ReservationId) -> Vec<String> {
        match self {
            Self::Recover(LostEvidenceRecovery::VerifyResolvedTrunk { trunk_oid, .. }) => vec![
                format!("resolve {reservation_id} --recovered"),
                format!("resolve {reservation_id} --integrated-as {trunk_oid}"),
            ],
            Self::Recover(LostEvidenceRecovery::NameCarryingTrunkCommit { .. }) => {
                std::iter::once(format!("resolve {reservation_id} --recovered"))
                    .chain(
                        Self::retirement_flags()
                            .iter()
                            .map(|flag| format!("resolve {reservation_id} {flag}")),
                    )
                    .collect()
            },
            Self::Recover(LostEvidenceRecovery::ResolveTrunkFirst { .. }) => {
                vec![format!("resolve {reservation_id} --recovered")]
            },
            Self::RetireOrAbandon => Self::retirement_flags()
                .iter()
                .map(|flag| format!("resolve {reservation_id} {flag}"))
                .collect(),
        }
    }

    /// The paired explicit dispositions offered when the protected commit is unavailable.
    pub(crate) const fn retirement_flags() -> [&'static str; 2] {
        ["--retire-orphan --why <reason>", "--abandon --why <reason>"]
    }

    /// Explain when an integration disposition is appropriate or requires target repair.
    pub(crate) fn integration_guidance(&self, protected_tip: &ProtectedReservationTip) -> String {
        match self {
            Self::Recover(LostEvidenceRecovery::VerifyResolvedTrunk { trunk_oid, .. }) => format!(
                "Use --recovered after restoring the worktree; for a merged branch, use --integrated-as, since integration target commit {trunk_oid} carries the work."
            ),
            Self::Recover(LostEvidenceRecovery::NameCarryingTrunkCommit { trunk_oid, .. }) => format!(
                "The reservation's integration target at {trunk_oid} does not contain protected tip {protected_tip}; --integrated-as needs an integration target commit that carries this work. Use --recovered after restoring the worktree, or --retire-orphan when the work landed where git cannot match it, such as a reworked squash or a branch other than the integration target."
            ),
            Self::Recover(LostEvidenceRecovery::ResolveTrunkFirst { .. }) => {
                "For a merged branch, resolve the integration target first, then rerun to name the integration commit."
                    .to_owned()
            },
            Self::RetireOrAbandon => String::new(),
        }
    }
}

/// Recovery evidence for an outstanding reservation whose worktree was pruned.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct OrphanedOutstandingAlert {
    /// The reservation that still retains scopes and ordering edges.
    reservation_id:       ReservationId,
    /// The fixed checkpoint commit whose availability was tested.
    protected_tip:        ProtectedReservationTip,
    /// Whether the acquisition-time branch reference survives.
    branch_ref_status:    BranchRefStatus,
    /// Whether git can still read the protected commit object.
    object_availability:  ObjectAvailability,
    /// Whether the private retention ref still protects the expected commit.
    retention_ref:        RetentionRefStatus,
    /// The strongest recovery route established by current evidence.
    recoverability:       RecoverabilityVerdict,
    /// Whether the same reconciliation pass proved the protected work in the integration target.
    integration_evidence: OrphanIntegrationEvidence,
}

impl OrphanedOutstandingAlert {
    /// Return the outstanding reservation that requires a disposition.
    pub(crate) const fn reservation_id(&self) -> ReservationId { self.reservation_id }

    /// Borrow the fixed checkpoint commit protected by this alert.
    pub(crate) const fn protected_tip(&self) -> &ProtectedReservationTip { &self.protected_tip }

    /// Borrow the acquisition-time branch observation.
    pub(crate) const fn branch_ref_status(&self) -> &BranchRefStatus { &self.branch_ref_status }

    /// Return whether git can read the protected commit.
    pub(crate) const fn object_availability(&self) -> ObjectAvailability {
        self.object_availability
    }

    /// Borrow the retention reference evidence relevant to recoverability.
    pub(crate) const fn retention_ref_status(&self) -> &RetentionRefStatus { &self.retention_ref }

    /// Return the recovery conclusion already established by reconciliation.
    pub(crate) const fn recoverability(&self) -> RecoverabilityVerdict { self.recoverability }

    /// Borrow the integration-target evidence observed alongside the orphan.
    const fn integration_evidence(&self) -> &OrphanIntegrationEvidence {
        &self.integration_evidence
    }
}

/// Current status of the branch reference recorded at claim time.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum BranchRefStatus {
    /// The full branch reference still resolves.
    Present {
        /// The full reference name.
        reference: String,
        /// The commit currently named by the branch.
        tip:       GitObjectId,
    },
    /// The recorded full branch reference no longer resolves.
    Missing { reference: String },
    /// The reservation was acquired from a detached worktree.
    Detached,
}

impl Display for BranchRefStatus {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Present { reference, tip } => write!(formatter, "{reference} present at {tip}"),
            Self::Missing { reference } => write!(formatter, "{reference} missing"),
            Self::Detached => formatter.write_str("detached at claim"),
        }
    }
}

/// Whether git can read the protected checkpoint commit.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ObjectAvailability {
    /// Git can read the commit.
    Available,
    /// Git cannot read the commit.
    Unavailable,
}

impl Display for ObjectAvailability {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Available => formatter.write_str("available"),
            Self::Unavailable => formatter.write_str("unavailable"),
        }
    }
}

/// Current status of the reservation's private retention reference.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum RetentionRefStatus {
    /// The retention ref points to the protected tip.
    Present { reference: String },
    /// No retention ref resolves for this reservation.
    Missing { reference: String },
    /// The retention ref resolves to a different object.
    Mismatched {
        /// The private reference name.
        reference: String,
        /// The unexpected object currently named by the reference.
        actual:    GitObjectId,
    },
}

impl Display for RetentionRefStatus {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Present { reference } => write!(formatter, "{reference} present"),
            Self::Missing { reference } => write!(formatter, "{reference} missing"),
            Self::Mismatched { reference, actual } => {
                write!(formatter, "{reference} mismatched at {actual}")
            },
        }
    }
}

/// The recovery conclusion current git evidence supports.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RecoverabilityVerdict {
    /// The acquisition-time branch remains available.
    RecoverableFromBranch,
    /// The branch does not retain the tip, but the private retention ref does.
    RecoverableFromProtectedTip,
    /// Neither the branch nor retained protected commit is available.
    CommitUnavailable,
}

/// Whether the acquisition-time branch still contains the protected checkpoint.
enum BranchProtectedTipStatus {
    /// The branch ref retains the protected tip in its ancestry.
    Reachable,
    /// The branch is absent or no longer retains the protected tip.
    Unreachable,
}

/// Derive an alert when a released Git-backed disposition has no affirmative proof.
pub(crate) fn for_lost_integration_evidence(
    reservation: &Reservation,
    judged_target_tip: &JudgedTargetTip,
) -> Result<Vec<Alert>, ReservationReplayError> {
    let ReservationEvidenceState::Released {
        protected_tip,
        disposition,
        integration_status,
        ..
    } = reservation.evidence_state()?
    else {
        return Ok(Vec::new());
    };
    if matches!(
        disposition.revalidation_subject(),
        ReleaseRevalidationSubject::None
    ) {
        return Ok(Vec::new());
    }
    let evidence_status = match integration_status {
        IntegrationEvidenceStatus::NotIntegrated => LostIntegrationEvidenceStatus::NotIntegrated,
        IntegrationEvidenceStatus::TrunkRewritten => LostIntegrationEvidenceStatus::TrunkRewritten,
        IntegrationEvidenceStatus::ObjectUnknown => LostIntegrationEvidenceStatus::ObjectUnknown,
        IntegrationEvidenceStatus::Integrated { .. } => return Ok(Vec::new()),
    };

    let action = LostEvidenceRecoveryCommand::ResolveIntegratedAs {
        reservation_id: reservation.id(),
    };
    // `for_lost_integration_evidence` emits an alert only when `repository_trunk` does not prove
    // the work, so its resolved tip is never offered as the `--integrated-as` argument.
    let recovery = match judged_target_tip {
        JudgedTargetTip::Resolved(trunk_oid) => LostEvidenceRecovery::NameCarryingTrunkCommit {
            trunk_oid: trunk_oid.clone(),
            action,
            retirement: LostEvidenceRetirementCommand::ResolveRetireOrphan {
                reservation_id: reservation.id(),
            },
        },
        JudgedTargetTip::ObjectUnknown => LostEvidenceRecovery::ResolveTrunkFirst { action },
    };
    Ok(vec![Alert::LostIntegrationEvidence(
        LostIntegrationEvidenceAlert {
            reservation_id: reservation.id(),
            protected_tip,
            evidence_status,
            recovery,
        },
    )])
}

impl Display for RecoverabilityVerdict {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecoverableFromBranch => formatter.write_str("recoverable from branch"),
            Self::RecoverableFromProtectedTip => {
                formatter.write_str("recoverable from protected tip")
            },
            Self::CommitUnavailable => formatter.write_str("commit unavailable"),
        }
    }
}

/// Derive an alert only for an outstanding reservation proven orphaned.
pub(crate) fn for_orphaned_outstanding(
    repository_root: &Path,
    operation_object_reader: &OperationObjectReader,
    reservation: &Reservation,
    worktree_liveness: WorktreeLiveness,
    integration_evidence: OrphanIntegrationEvidence,
) -> Result<Vec<Alert>, GitError> {
    let ReservationLifecycle::Outstanding { protected_tip } = reservation.lifecycle() else {
        return Ok(Vec::new());
    };
    if worktree_liveness != WorktreeLiveness::Orphaned {
        return Ok(Vec::new());
    }

    let branch_ref_status = branch_status(repository_root, reservation)?;
    let object_availability =
        if operation_object_reader.commit_is_available(protected_tip.as_ref())? {
            ObjectAvailability::Available
        } else {
            ObjectAvailability::Unavailable
        };
    let retention_ref = retention_status(repository_root, reservation.id(), protected_tip)?;
    let branch_protected_tip_status =
        branch_protected_tip_status(repository_root, &branch_ref_status, protected_tip)?;
    let recoverability = match (
        branch_protected_tip_status,
        object_availability,
        &retention_ref,
    ) {
        (BranchProtectedTipStatus::Reachable, _, _) => RecoverabilityVerdict::RecoverableFromBranch,
        (
            BranchProtectedTipStatus::Unreachable,
            ObjectAvailability::Available,
            RetentionRefStatus::Present { .. },
        ) => RecoverabilityVerdict::RecoverableFromProtectedTip,
        _ => RecoverabilityVerdict::CommitUnavailable,
    };
    Ok(vec![Alert::OrphanedOutstanding(OrphanedOutstandingAlert {
        reservation_id: reservation.id(),
        protected_tip: protected_tip.clone(),
        branch_ref_status,
        object_availability,
        retention_ref,
        recoverability,
        integration_evidence,
    })])
}

fn branch_protected_tip_status(
    repository_root: &Path,
    branch_ref_status: &BranchRefStatus,
    protected_tip: &ProtectedReservationTip,
) -> Result<BranchProtectedTipStatus, GitError> {
    let BranchRefStatus::Present { tip, .. } = branch_ref_status else {
        return Ok(BranchProtectedTipStatus::Unreachable);
    };
    match git::reachability(repository_root, protected_tip.as_ref(), tip)? {
        Reachability::Ancestor => Ok(BranchProtectedTipStatus::Reachable),
        Reachability::NotAncestor | Reachability::ObjectUnknown => {
            Ok(BranchProtectedTipStatus::Unreachable)
        },
    }
}

fn branch_status(
    repository_root: &Path,
    reservation: &Reservation,
) -> Result<BranchRefStatus, GitError> {
    match reservation.head_snapshot() {
        ClaimHeadSnapshot::Branch { full_ref, .. } => {
            let reference = full_ref.to_string();
            match git::reference_lookup(repository_root, &reference)? {
                ReferenceLookup::Present(tip) => Ok(BranchRefStatus::Present { reference, tip }),
                ReferenceLookup::Missing => Ok(BranchRefStatus::Missing { reference }),
            }
        },
        ClaimHeadSnapshot::Detached { .. } => Ok(BranchRefStatus::Detached),
    }
}

fn retention_status(
    repository_root: &Path,
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
) -> Result<RetentionRefStatus, GitError> {
    let reference = git::reservation_retention_ref_name(reservation_id);
    match git::reference_lookup(repository_root, &reference)? {
        ReferenceLookup::Present(actual) if actual == *protected_tip.as_ref() => {
            Ok(RetentionRefStatus::Present { reference })
        },
        ReferenceLookup::Present(actual) => {
            Ok(RetentionRefStatus::Mismatched { reference, actual })
        },
        ReferenceLookup::Missing => Ok(RetentionRefStatus::Missing { reference }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::error::Error;

    use super::Alert;
    use super::AlertConcern;
    use super::AlertDelivery;
    use super::AlertHolder;
    use super::AlertRouting;
    use super::BranchRefStatus;
    use super::CoverCause;
    use super::IncursionStatement;
    use super::LostEvidenceRecovery;
    use super::LostEvidenceRecoveryCommand;
    use super::LostEvidenceRetirementCommand;
    use super::ObjectAvailability;
    use super::OrphanIntegrationEvidence;
    use super::OrphanResolutionAction;
    use super::OrphanedOutstandingAlert;
    use super::RecoverabilityVerdict;
    use super::RetentionRefStatus;
    use super::UncoveredComparison;
    use super::remove_reservation_from_alerts;
    use crate::constants::NAMED_UNREAD_HOLDER_FILES;
    use crate::edge::JudgedTargetTip;
    use crate::edge::RepositoryReservationEvidence;
    use crate::edge::TargetObservation;
    use crate::hook;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger::IntegrationTarget;
    use crate::output::EngineAnswerOccasion;
    use crate::reservation::IntegrationEvidenceStatus;
    use crate::reservation::IntegrationProof;
    use crate::reservation::IntegrationWitness;
    use crate::reservation::OrphanRetirementReason;
    use crate::reservation::ProtectedReservationTip;
    use crate::reservation::ReleaseDisposition;
    use crate::reservation::RewrittenIntegrationTrunkCommit;
    use crate::scope::PathCase;
    use crate::worktree::WorktreeLiveness;

    const CARRYING_COMMIT: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const PROTECTED_TIP: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const TRUNK_TIP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn a_saved_work_warning_records_only_the_files_it_names() -> Result<(), Box<dyn Error>> {
        let names = (0..=NAMED_UNREAD_HOLDER_FILES)
            .map(|index| format!("file-{index}.rs"))
            .collect::<Vec<_>>();
        assert_saved_warnings(&names, &names, PathCase::Sensitive)
    }

    #[test]
    fn a_saved_work_warning_keeps_the_first_spelling_of_each_file() -> Result<(), Box<dyn Error>> {
        let names = (0..=NAMED_UNREAD_HOLDER_FILES)
            .map(|index| format!("File-{index}.rs"))
            .collect::<Vec<_>>();
        let mut paths = names.clone();
        paths.insert(1, names[0].to_lowercase());
        paths.extend(names.iter().map(|name| name.to_lowercase()));
        assert_saved_warnings(&paths, &names, PathCase::Insensitive)
    }

    fn assert_saved_warnings(
        paths: &[String],
        names: &[String],
        case: PathCase,
    ) -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let acting = WorktreeId::new();
        let alert = Alert::UncoveredWork {
            reservation_id: ReservationId::new(),
            worktree:       "/holder".parse()?,
            target:         IntegrationTarget::from_branch_argument("integration")?,
            trunk:          IntegrationTarget::from_branch_argument("main")?,
            comparison:     UncoveredComparison::Changed {
                files: paths
                    .iter()
                    .map(|name| name.parse())
                    .collect::<Result<_, _>>()?,
            },
        };
        let warning = || {
            let mut next = alert.clone();
            hook::retain_untold_files(directory.path(), |known, added| {
                next.retain_untold(acting, case, known, added)
                    .then(|| next.to_string())
            })
        };
        let (first, rest) = names.split_at(NAMED_UNREAD_HOLDER_FILES);
        for expected in [format!("{} and 1 more", first.join(", ")), rest.join(", ")] {
            let text = warning().ok_or("missing saved work warning")?;
            assert!(
                text.starts_with(&format!("WARNING: {expected} also changed")),
                "{text}"
            );
        }
        assert_eq!(warning(), None);
        Ok(())
    }

    #[test]
    fn orphan_resolution_action() -> Result<(), Box<dyn Error>> {
        let reservation_id = ReservationId::new();
        let trunk_oid: GitObjectId = TRUNK_TIP.parse()?;
        let protected_tip = ProtectedReservationTip::from(PROTECTED_TIP.parse::<GitObjectId>()?);
        let carrying_commit =
            RewrittenIntegrationTrunkCommit::from(CARRYING_COMMIT.parse::<GitObjectId>()?);
        for recoverability in [
            RecoverabilityVerdict::RecoverableFromBranch,
            RecoverabilityVerdict::RecoverableFromProtectedTip,
            RecoverabilityVerdict::CommitUnavailable,
        ] {
            for integration_evidence in [
                OrphanIntegrationEvidence::Proven(carrying_commit.clone()),
                OrphanIntegrationEvidence::Unproven,
            ] {
                for trunk in [
                    JudgedTargetTip::Resolved(trunk_oid.clone()),
                    JudgedTargetTip::ObjectUnknown,
                ] {
                    let orphan = OrphanedOutstandingAlert {
                        reservation_id,
                        protected_tip: protected_tip.clone(),
                        branch_ref_status: BranchRefStatus::Detached,
                        object_availability: if recoverability
                            == RecoverabilityVerdict::CommitUnavailable
                        {
                            ObjectAvailability::Unavailable
                        } else {
                            ObjectAvailability::Available
                        },
                        retention_ref: RetentionRefStatus::Missing {
                            reference: "refs/retained".to_owned(),
                        },
                        recoverability,
                        integration_evidence: integration_evidence.clone(),
                    };
                    let action = OrphanResolutionAction::new(&orphan, &trunk);
                    let command =
                        LostEvidenceRecoveryCommand::ResolveIntegratedAs { reservation_id };
                    let expected = match (recoverability, &integration_evidence, &trunk) {
                        (RecoverabilityVerdict::CommitUnavailable, _, _) => {
                            OrphanResolutionAction::RetireOrAbandon
                        },
                        (_, OrphanIntegrationEvidence::Proven(commit), _) => {
                            OrphanResolutionAction::Recover(
                                LostEvidenceRecovery::VerifyResolvedTrunk {
                                    trunk_oid: commit.as_ref().clone(),
                                    action:    command,
                                },
                            )
                        },
                        (
                            _,
                            OrphanIntegrationEvidence::Unproven,
                            JudgedTargetTip::Resolved(trunk_oid),
                        ) => OrphanResolutionAction::Recover(
                            LostEvidenceRecovery::NameCarryingTrunkCommit {
                                trunk_oid:  trunk_oid.clone(),
                                action:     command,
                                retirement: LostEvidenceRetirementCommand::ResolveRetireOrphan {
                                    reservation_id,
                                },
                            },
                        ),
                        (
                            _,
                            OrphanIntegrationEvidence::Unproven,
                            JudgedTargetTip::ObjectUnknown,
                        ) => OrphanResolutionAction::Recover(
                            LostEvidenceRecovery::ResolveTrunkFirst { action: command },
                        ),
                    };
                    assert_eq!(action, expected);
                    assert_commands_and_guidance(&action, reservation_id, &protected_tip);
                }
            }
        }
        Ok(())
    }

    /// Assert the commands and guidance each action offers for one orphan.
    fn assert_commands_and_guidance(
        action: &OrphanResolutionAction,
        reservation_id: ReservationId,
        protected_tip: &ProtectedReservationTip,
    ) {
        let commands = action.commands(reservation_id);
        let guidance = action.integration_guidance(protected_tip);
        match *action {
            OrphanResolutionAction::RetireOrAbandon => {
                assert_eq!(
                    commands,
                    [
                        format!("resolve {reservation_id} --retire-orphan --why <reason>"),
                        format!("resolve {reservation_id} --abandon --why <reason>"),
                    ]
                );
                assert_eq!(guidance, "");
            },
            OrphanResolutionAction::Recover(LostEvidenceRecovery::VerifyResolvedTrunk {
                ..
            }) => {
                assert_eq!(
                    commands,
                    [
                        format!("resolve {reservation_id} --recovered"),
                        format!("resolve {reservation_id} --integrated-as {CARRYING_COMMIT}"),
                    ]
                );
                assert_eq!(
                    guidance,
                    format!(
                        "Use --recovered after restoring the worktree; for a merged branch, use --integrated-as, since integration target commit {CARRYING_COMMIT} carries the work."
                    )
                );
            },
            OrphanResolutionAction::Recover(LostEvidenceRecovery::NameCarryingTrunkCommit {
                ..
            }) => {
                assert_eq!(
                    commands,
                    [
                        format!("resolve {reservation_id} --recovered"),
                        format!("resolve {reservation_id} --retire-orphan --why <reason>"),
                        format!("resolve {reservation_id} --abandon --why <reason>"),
                    ]
                );
                assert_eq!(
                    guidance,
                    format!(
                        "The reservation's integration target at {TRUNK_TIP} does not contain protected tip {PROTECTED_TIP}; --integrated-as needs an integration target commit that carries this work. Use --recovered after restoring the worktree, or --retire-orphan when the work landed where git cannot match it, such as a reworked squash or a branch other than the integration target."
                    )
                );
            },
            OrphanResolutionAction::Recover(LostEvidenceRecovery::ResolveTrunkFirst { .. }) => {
                assert_eq!(commands, [format!("resolve {reservation_id} --recovered")]);
                assert_eq!(
                    guidance,
                    "For a merged branch, resolve the integration target first, then rerun to name the integration commit."
                );
            },
        }
    }

    #[test]
    fn orphan_integration_evidence_names_the_proving_trunk_commit() -> Result<(), Box<dyn Error>> {
        let trunk_oid: GitObjectId = TRUNK_TIP.parse()?;
        let protected_tip = ProtectedReservationTip::from(PROTECTED_TIP.parse::<GitObjectId>()?);
        let carrying_commit =
            RewrittenIntegrationTrunkCommit::from(CARRYING_COMMIT.parse::<GitObjectId>()?);
        let integrated = |witness: IntegrationWitness| IntegrationEvidenceStatus::Integrated {
            trunk_oid: trunk_oid.clone(),
            proof: IntegrationProof::ScopedPatchEquivalent,
            witness,
        };
        let outstanding = |integration_status: IntegrationEvidenceStatus| {
            RepositoryReservationEvidence::Outstanding {
                protected_tip: protected_tip.clone(),
                integration_status,
            }
        };
        let cases = [
            (
                outstanding(integrated(IntegrationWitness::Historical(
                    carrying_commit.clone(),
                ))),
                OrphanIntegrationEvidence::Proven(carrying_commit),
            ),
            (
                outstanding(integrated(IntegrationWitness::EvaluatedTrunk)),
                OrphanIntegrationEvidence::Proven(RewrittenIntegrationTrunkCommit::from(
                    trunk_oid.clone(),
                )),
            ),
            (
                outstanding(IntegrationEvidenceStatus::NotIntegrated),
                OrphanIntegrationEvidence::Unproven,
            ),
            (
                outstanding(IntegrationEvidenceStatus::TrunkRewritten),
                OrphanIntegrationEvidence::Unproven,
            ),
            (
                outstanding(IntegrationEvidenceStatus::ObjectUnknown),
                OrphanIntegrationEvidence::Unproven,
            ),
            (
                RepositoryReservationEvidence::Released {
                    protected_tip:      protected_tip.clone(),
                    disposition:        ReleaseDisposition::Integrated,
                    integration_status: integrated(IntegrationWitness::EvaluatedTrunk),
                },
                OrphanIntegrationEvidence::Unproven,
            ),
            (
                RepositoryReservationEvidence::ReleasedWithoutCheckpoint {
                    disposition: ReleaseDisposition::RetiredOrphan(
                        "the work landed on another branch".parse::<OrphanRetirementReason>()?,
                    ),
                },
                OrphanIntegrationEvidence::Unproven,
            ),
            (
                RepositoryReservationEvidence::Active,
                OrphanIntegrationEvidence::Unproven,
            ),
        ];
        for (evidence, expected) in cases {
            assert_eq!(OrphanIntegrationEvidence::from(&evidence), expected);
        }
        Ok(())
    }

    /// Reservations held by the invoking worktree, by a live worktree elsewhere, and by one
    /// worktree in each liveness state that git cannot validate.
    struct RoutedReservations {
        invoking_worktree: WorktreeId,
        held_here:         ReservationId,
        held_elsewhere:    ReservationId,
        held_by_locked:    ReservationId,
        held_by_absent:    Vec<ReservationId>,
        holders:           HashMap<ReservationId, AlertHolder>,
    }

    impl RoutedReservations {
        fn new() -> Self {
            let invoking_worktree = WorktreeId::new();
            let held_here = ReservationId::new();
            let held_elsewhere = ReservationId::new();
            let held_by_locked = ReservationId::new();
            let mut holders = HashMap::from([
                (
                    held_here,
                    AlertHolder {
                        worktree: invoking_worktree,
                        liveness: WorktreeLiveness::Live,
                    },
                ),
                (
                    held_elsewhere,
                    AlertHolder {
                        worktree: WorktreeId::new(),
                        liveness: WorktreeLiveness::Live,
                    },
                ),
                (
                    held_by_locked,
                    AlertHolder {
                        worktree: WorktreeId::new(),
                        liveness: WorktreeLiveness::Unavailable,
                    },
                ),
            ]);
            let mut held_by_absent = Vec::new();
            for liveness in [
                WorktreeLiveness::OrphanCandidate,
                WorktreeLiveness::Orphaned,
                WorktreeLiveness::Unknown,
            ] {
                let reservation_id = ReservationId::new();
                holders.insert(
                    reservation_id,
                    AlertHolder {
                        worktree: WorktreeId::new(),
                        liveness,
                    },
                );
                held_by_absent.push(reservation_id);
            }
            Self {
                invoking_worktree,
                held_here,
                held_elsewhere,
                held_by_locked,
                held_by_absent,
                holders,
            }
        }

        fn routing(&self, engine_answer_occasion: EngineAnswerOccasion) -> AlertRouting {
            AlertRouting::new(
                engine_answer_occasion,
                self.invoking_worktree,
                self.holders.clone(),
            )
        }
    }

    #[test]
    fn alert_concern_names_the_invoking_worktree_before_any_other_holder() {
        let routed_reservations = RoutedReservations::new();
        let alert_routing = routed_reservations.routing(EngineAnswerOccasion::DirectInvocation);
        let mut cases = vec![
            (
                vec![routed_reservations.held_here],
                AlertConcern::InvokingWorktree,
            ),
            (
                vec![
                    routed_reservations.held_elsewhere,
                    routed_reservations.held_here,
                ],
                AlertConcern::InvokingWorktree,
            ),
            (
                vec![routed_reservations.held_elsewhere],
                AlertConcern::LiveHolderElsewhere,
            ),
            (
                [
                    routed_reservations.held_by_absent.clone(),
                    vec![routed_reservations.held_elsewhere],
                ]
                .concat(),
                AlertConcern::LiveHolderElsewhere,
            ),
            (
                [
                    routed_reservations.held_by_absent.clone(),
                    vec![routed_reservations.held_by_locked],
                ]
                .concat(),
                AlertConcern::LockedHolder,
            ),
            (
                routed_reservations.held_by_absent.clone(),
                AlertConcern::NoLiveHolder,
            ),
            (vec![ReservationId::new()], AlertConcern::NoLiveHolder),
            (Vec::new(), AlertConcern::NoLiveHolder),
        ];
        cases.extend(
            routed_reservations
                .held_by_absent
                .iter()
                .map(|reservation_id| (vec![*reservation_id], AlertConcern::NoLiveHolder)),
        );
        for (reservation_ids, expected) in cases {
            assert_eq!(alert_routing.concern(&reservation_ids), expected);
        }
    }

    #[test]
    fn alert_routing_delivers_each_concern_by_occasion() {
        let routed_reservations = RoutedReservations::new();
        let concerns = [
            (
                routed_reservations.held_here,
                AlertConcern::InvokingWorktree,
            ),
            (
                routed_reservations.held_elsewhere,
                AlertConcern::LiveHolderElsewhere,
            ),
            (
                routed_reservations.held_by_locked,
                AlertConcern::LockedHolder,
            ),
            (
                routed_reservations.held_by_absent[0],
                AlertConcern::NoLiveHolder,
            ),
        ];
        for (occasion, occasion_name) in [
            (EngineAnswerOccasion::DirectInvocation, "direct invocation"),
            (
                EngineAnswerOccasion::CompletedBashCall,
                "completed Bash call",
            ),
            (EngineAnswerOccasion::OpeningSession, "opening session"),
        ] {
            let alert_routing = routed_reservations.routing(occasion);
            for (reservation_id, concern) in concerns {
                let expected = match (occasion, concern) {
                    (EngineAnswerOccasion::DirectInvocation, _)
                    | (_, AlertConcern::InvokingWorktree)
                    | (
                        EngineAnswerOccasion::OpeningSession,
                        AlertConcern::LockedHolder | AlertConcern::NoLiveHolder,
                    ) => true,
                    (
                        EngineAnswerOccasion::CompletedBashCall,
                        AlertConcern::LiveHolderElsewhere
                        | AlertConcern::LockedHolder
                        | AlertConcern::NoLiveHolder,
                    )
                    | (EngineAnswerOccasion::OpeningSession, AlertConcern::LiveHolderElsewhere) => {
                        false
                    },
                };
                assert_eq!(
                    alert_routing.delivers(&[reservation_id]),
                    expected,
                    "{occasion_name} delivering {concern:?}"
                );
            }
        }
    }

    #[test]
    fn an_opening_session_states_each_incursion_by_its_owner() {
        let routed_reservations = RoutedReservations::new();
        let alert_routing = routed_reservations.routing(EngineAnswerOccasion::OpeningSession);
        assert_eq!(
            alert_routing.delivery(&[routed_reservations.held_here]),
            AlertDelivery::Delivered(IncursionStatement::Stop)
        );
        assert_eq!(
            alert_routing.delivery(&[routed_reservations.held_elsewhere]),
            AlertDelivery::LeftToOtherResponse
        );
        assert_eq!(
            alert_routing.delivery(&[routed_reservations.held_by_locked]),
            AlertDelivery::Delivered(IncursionStatement::LockedOwnerNotice)
        );
        for ownerless in routed_reservations
            .held_by_absent
            .iter()
            .copied()
            .chain([ReservationId::new()])
        {
            assert_eq!(
                alert_routing.delivery(&[ownerless]),
                AlertDelivery::Delivered(IncursionStatement::OwnerlessNotice)
            );
        }
        let by_hand = routed_reservations.routing(EngineAnswerOccasion::DirectInvocation);
        assert_eq!(
            by_hand.delivery(&[routed_reservations.held_elsewhere]),
            AlertDelivery::Delivered(IncursionStatement::Stop)
        );
    }

    #[test]
    fn alert_routing_routes_an_uncovered_target_to_every_waiting_holder()
    -> Result<(), Box<dyn Error>> {
        let routed_reservations = RoutedReservations::new();
        let uncovered = Alert::TargetUncovered {
            cause:                CoverCause::NoCheckout,
            target:               IntegrationTarget::from_branch_argument("integration")?,
            waiting_reservations: vec![
                routed_reservations.held_elsewhere,
                routed_reservations.held_here,
            ],
        };
        let elsewhere = Alert::MergeExtentUnavailable {
            reservation_id: routed_reservations.held_elsewhere,
            failure:        "status failed".to_owned(),
        };
        let main = IntegrationTarget::from_branch_argument("main")?;
        let previous = IntegrationTarget::from_branch_argument("integration")?;
        let id = routed_reservations.held_elsewhere;
        for (observation, after_recovery, after_retarget) in [
            (
                TargetObservation::Resolved(TRUNK_TIP.parse()?),
                vec![],
                vec![elsewhere.clone()],
            ),
            (
                TargetObservation::ExtentOnly(TRUNK_TIP.parse()?),
                vec![elsewhere.clone()],
                vec![],
            ),
        ] {
            let mut recovered = vec![elsewhere.clone()];
            remove_reservation_from_alerts(&mut recovered, id, |alert| {
                alert.concerns_holder(&observation)
            });
            assert_eq!(recovered, after_recovery);
            let mut retargeted = vec![elsewhere.clone()];
            retargeted.retain_mut(|alert| {
                alert.retain_after_retarget(id, &previous, &observation, &main)
            });
            assert_eq!(retargeted, after_retarget);
        }
        let alerts = vec![uncovered.clone(), elsewhere.clone()];
        assert_eq!(
            routed_reservations
                .routing(EngineAnswerOccasion::CompletedBashCall)
                .route(alerts.clone()),
            vec![uncovered]
        );
        assert_eq!(
            routed_reservations
                .routing(EngineAnswerOccasion::DirectInvocation)
                .route(alerts.clone()),
            alerts
        );
        assert_eq!(
            routed_reservations
                .routing(EngineAnswerOccasion::OpeningSession)
                .route(vec![elsewhere]),
            Vec::new()
        );
        Ok(())
    }
}
