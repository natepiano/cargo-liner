//! Rebind a phase selection using its recorded acquisition and a journal receipt.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use super::HarnessSessionId;
use super::HarnessSessionIdentity;
use super::SessionIdentityStore;
use super::SessionMappingChange;
use super::SessionReservationIdentity;
use super::current_process_harness_session;
use crate::ids::CoordinationRunId;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ClaimSource;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::Ledger;
use crate::ledger::LedgerError;
use crate::ledger::LedgerTransactionError;
use crate::ledger::ReplayedLedgerState;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ScopeKind;
use crate::ledger::WorktreeContext;
use crate::reservation::ReservationLifecycle;
use crate::scope::PathCase;
use crate::scope::PathCaseError;

const PHASE_BASELINE_FILE: &str = "phase_baseline";
const PHASE_RECORD_FILE: &str = "delegated_phase_reservation_state.json";
const PHASE_SCOPES_FILE: &str = "files";

/// The result committed under one operation ID.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct RebindReceipt {
    #[schemars(with = "String")]
    operation_id: Uuid,
    caller:       HarnessSessionId,
    session_id:   HarnessSessionId,
    phase_record: PathBuf,
    source:       ReservationId,
    target:       ReservationId,
    run:          CoordinationRunId,
    worktree_id:  WorktreeId,
    checkout:     CanonicalWorktreeRoot,
    baseline:     GitObjectId,
    scopes:       ReservationScopeSet,
}

impl RebindReceipt {
    pub(crate) const fn target(&self) -> ReservationId { self.target }

    pub(crate) const fn session(&self) -> &HarnessSessionId { &self.session_id }

    pub(crate) fn operation(&self) -> JournalOperation {
        JournalOperation::RebindSessionReservation {
            receipt: Box::new(self.clone()),
        }
    }

    pub(crate) const fn run(&self) -> CoordinationRunId { self.run }

    pub(crate) const fn worktree(&self) -> WorktreeId { self.worktree_id }
}

/// The facts recorded for this operation and the current status of the target.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum RebindStatus {
    Uncommitted,
    Committed { receipt: Box<RebindReceipt> },
    Superseded { receipt: Box<RebindReceipt> },
}

pub(crate) struct RebindRequest {
    pub(crate) operation_id: Uuid,
    pub(crate) source:       ReservationId,
    pub(crate) target:       ReservationId,
    pub(crate) phase_record: PathBuf,
}

/// A director assigned its source acquisition to one phase.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct PhaseDelegation {
    director:       HarnessSessionId,
    session_id:     HarnessSessionId,
    phase_record:   PathBuf,
    reservation_id: ReservationId,
}

pub(crate) enum DelegationDecision {
    Append {
        delegation: PhaseDelegation,
        worktree:   WorktreeId,
        run:        CoordinationRunId,
    },
    Existing(PhaseDelegation),
}

pub(crate) enum RebindDecision {
    Append(Box<RebindReceipt>),
    Report(RebindStatus),
}

#[derive(Debug)]
pub(crate) enum RebindError {
    MissingCaller,
    ChangedArguments,
    InvalidSource,
    SourceAuthority,
    SelectionChanged,
    InvalidTarget,
    SiblingReservation,
    UncoveredScopes,
    PathCase(PathCaseError),
    Read {
        path:  PathBuf,
        error: std::io::Error,
    },
    Decode {
        path:  PathBuf,
        error: serde_json::Error,
    },
    Transaction(LedgerTransactionError),
    Ledger(LedgerError),
}

impl Display for RebindError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCaller => formatter.write_str("rebind requires a harness session"),
            Self::ChangedArguments => {
                formatter.write_str("operation ID already has different arguments")
            },
            Self::InvalidSource => {
                formatter.write_str("the phase record does not prove the source reservation")
            },
            Self::SourceAuthority => {
                formatter.write_str("the source acquisition does not authorize this phase")
            },
            Self::SelectionChanged => {
                formatter.write_str("the session selects a different reservation")
            },
            Self::InvalidTarget => formatter
                .write_str("the target is not active in the requested checkout and source run"),
            Self::SiblingReservation => {
                formatter.write_str("a sibling phase holds the source or target reservation")
            },
            Self::UncoveredScopes => {
                formatter.write_str("the target does not cover every path in the phase files list")
            },
            Self::PathCase(error) => error.fmt(formatter),
            Self::Read { path, error } => {
                write!(formatter, "cannot read {}: {error}", path.display())
            },
            Self::Decode { path, error } => {
                write!(formatter, "cannot decode {}: {error}", path.display())
            },
            Self::Transaction(error) => error.fmt(formatter),
            Self::Ledger(error) => error.fmt(formatter),
        }
    }
}

impl From<PathCaseError> for RebindError {
    fn from(error: PathCaseError) -> Self { Self::PathCase(error) }
}

impl From<LedgerTransactionError> for RebindError {
    fn from(error: LedgerTransactionError) -> Self { Self::Transaction(error) }
}

impl From<LedgerError> for RebindError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

pub(crate) fn execute(
    ledger: &Ledger,
    worktree: &WorktreeContext,
    request: &RebindRequest,
) -> Result<RebindStatus, RebindError> {
    let caller = current_caller()?;
    ledger.apply_session_rebind(|state| {
        let worktree = rediscover_worktree(worktree)?;
        let worktree_id = ledger::read_worktree_identity(worktree.administrative_directory())?;
        if let Some(receipt) = receipt_for(state.coordination_events(), request.operation_id) {
            if receipt.caller != caller
                || receipt.source != request.source
                || receipt.target != request.target
                || receipt.phase_record != request.phase_record
                || receipt.worktree_id != worktree_id
                || receipt.checkout.as_ref() != worktree.repository_root()
            {
                return Err(RebindError::ChangedArguments);
            }
            return Ok(RebindDecision::Report(status(
                state,
                receipt,
                &worktree.ledger_directory(),
            )?));
        }
        let path_case = PathCase::read(worktree.common_git_directory())?;
        let phase = PhaseAuthority::read(&request.phase_record, request.source, &caller)?;
        let store = SessionIdentityStore::read_for_update(
            &worktree.ledger_directory(),
            &worktree
                .ledger_directory()
                .join(SessionIdentityStore::FILE_NAME),
        )
        .map_err(LedgerError::SessionIdentityStore)?;
        phase
            .admit(Admission {
                state,
                store: &store,
                caller: &caller,
                worktree: &worktree,
                worktree_id,
                request,
                path_case,
            })
            .map(|receipt| RebindDecision::Append(Box::new(receipt)))
    })
}

/// Record the director's acceptance of a source claim for a phase.
pub(crate) fn delegate(
    ledger: &Ledger,
    worktree: &WorktreeContext,
    phase_record: &Path,
    source: ReservationId,
) -> Result<PhaseDelegation, RebindError> {
    let director = current_caller()?;
    ledger.record_phase_delegation(|state| {
        let worktree = rediscover_worktree(worktree)?;
        let phase = PhaseAuthority::read(phase_record, source, &director)?;
        phase.verify_delegation(state, &worktree, &director, phase_record)
    })
}

fn rediscover_worktree(original: &WorktreeContext) -> Result<WorktreeContext, RebindError> {
    let worktree = WorktreeContext::discover(original.repository_root())?;
    if worktree.common_git_directory() != original.common_git_directory() {
        return Err(RebindError::InvalidTarget);
    }
    Ok(worktree)
}

pub(crate) fn query(
    ledger: &Ledger,
    worktree: &WorktreeContext,
    operation_id: Uuid,
) -> Result<RebindStatus, RebindError> {
    let caller = current_caller()?;
    ledger.inspect_session_rebind(|state| {
        match receipt_for(state.coordination_events(), operation_id) {
            Some(receipt) if receipt.caller == caller => {
                status(state, receipt, &worktree.ledger_directory())
            },
            Some(_) => Err(RebindError::SourceAuthority),
            None => Ok(RebindStatus::Uncommitted),
        }
    })
}

fn current_caller() -> Result<HarnessSessionId, RebindError> {
    match current_process_harness_session() {
        HarnessSessionIdentity::Available {
            harness_session_id, ..
        } => Ok(harness_session_id),
        HarnessSessionIdentity::Unavailable => Err(RebindError::MissingCaller),
    }
}

fn receipt_for(events: &[JournalEvent], operation_id: Uuid) -> Option<&RebindReceipt> {
    events.iter().find_map(|event| match &event.operation {
        JournalOperation::RebindSessionReservation { receipt }
            if receipt.operation_id == operation_id =>
        {
            Some(receipt.as_ref())
        },
        _ => None,
    })
}

fn status(
    state: ReplayedLedgerState<'_>,
    receipt: &RebindReceipt,
    ledger_directory: &Path,
) -> Result<RebindStatus, RebindError> {
    let reservations = state
        .reservations()
        .map_err(LedgerError::ReservationReplay)?;
    let active = reservations
        .reservation(receipt.target)
        .is_ok_and(|target| {
            matches!(target.lifecycle(), ReservationLifecycle::Active)
                && target.actor().worktree == receipt.worktree_id
                && target.worktree_root() == &receipt.checkout
        });
    let current = active && receipt_is_current(receipt, ledger_directory)?;
    let receipt = Box::new(receipt.clone());
    Ok(if current {
        RebindStatus::Committed { receipt }
    } else {
        RebindStatus::Superseded { receipt }
    })
}

fn receipt_is_current(
    receipt: &RebindReceipt,
    ledger_directory: &Path,
) -> Result<bool, LedgerError> {
    let mut latest = None;
    let mut selected = None;
    ledger::read_session_journal(ledger_directory, None, |event| {
        if let JournalOperation::RebindSessionReservation { receipt: moved } = &event.operation
            && moved.session_id == receipt.session_id
        {
            latest = Some(moved.operation_id);
        }
        match SessionMappingChange::for_event(&event) {
            SessionMappingChange::Select {
                session, identity, ..
            } if session == receipt.session_id => selected = Some(identity),
            SessionMappingChange::Clear(session) if session == receipt.session_id => {
                selected = None;
            },
            SessionMappingChange::Retire(retired)
                if selected
                    .is_some_and(|identity| retired.contains(&identity.reservation_id())) =>
            {
                selected = None;
            },
            _ => {},
        }
    })?;
    Ok(latest == Some(receipt.operation_id)
        && selected == Some(SessionReservationIdentity::new(receipt.run, receipt.target)))
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PhaseRecord {
    Active {
        active_phase_reservation: RecordedAcquisition,
    },
    #[serde(rename = "checkpoint_committed_awaiting_release_confirmation")]
    PendingCheckpointRelease {
        checkpoint_release_confirmation_pending: RecordedAcquisition,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct RecordedAcquisition {
    phase:               String,
    reservation_id:      ReservationId,
    coordination_run_id: CoordinationRunId,
    phase_start_head:    GitObjectId,
}

struct PhaseAuthority {
    session_id:  HarnessSessionId,
    acquisition: RecordedAcquisition,
    baseline:    GitObjectId,
    scopes:      ReservationScopeSet,
    directory:   PathBuf,
}

#[derive(Clone, Copy)]
struct Admission<'a> {
    state:       ReplayedLedgerState<'a>,
    store:       &'a SessionIdentityStore,
    caller:      &'a HarnessSessionId,
    worktree:    &'a WorktreeContext,
    worktree_id: WorktreeId,
    request:     &'a RebindRequest,
    path_case:   PathCase,
}

impl PhaseAuthority {
    fn read(
        path: &Path,
        source: ReservationId,
        caller: &HarnessSessionId,
    ) -> Result<Self, RebindError> {
        if !path.is_absolute() || path.file_name() != Some(PHASE_RECORD_FILE.as_ref()) {
            return Err(RebindError::InvalidSource);
        }
        let directory = path.parent().ok_or(RebindError::InvalidSource)?;
        let PhaseRecord::Active {
            active_phase_reservation: acquisition,
        } = read_phase_record(path)?
        else {
            return Err(RebindError::InvalidSource);
        };
        if directory.file_name() != Some(acquisition.phase.as_ref())
            || acquisition.reservation_id != source
        {
            return Err(RebindError::InvalidSource);
        }
        let session_id = phase_session(caller, &acquisition.phase)?;
        let baseline = read_text(&directory.join(PHASE_BASELINE_FILE))?
            .trim()
            .parse()
            .map_err(|_| RebindError::InvalidSource)?;
        let scopes = read_phase_scopes(&directory.join(PHASE_SCOPES_FILE))?;
        Ok(Self {
            session_id,
            acquisition,
            baseline,
            scopes,
            directory: directory.to_path_buf(),
        })
    }

    fn admit(self, admission: Admission<'_>) -> Result<RebindReceipt, RebindError> {
        let Admission {
            state,
            store,
            caller,
            worktree,
            worktree_id,
            request,
            path_case,
        } = admission;
        if self.sibling_holds(request.source, request.target, caller, store)? {
            return Err(RebindError::SiblingReservation);
        }
        if state.coordination_events().iter().any(|event| {
            matches!(&event.operation, JournalOperation::DelegatePhaseReservation { delegation }
                if delegation.director == *caller && delegation.session_id != self.session_id
                    && [request.source, request.target].contains(&delegation.reservation_id))
        }) {
            return Err(RebindError::SiblingReservation);
        }
        if !self.proves_source(caller, &request.phase_record, state.coordination_events()) {
            return Err(RebindError::SourceAuthority);
        }
        let run = self.acquisition.coordination_run_id;
        if store
            .identities
            .get(&self.session_id)
            .is_some_and(|identity| {
                identity.reservation_id() != request.source || identity.coordination_run_id() != run
            })
        {
            return Err(RebindError::SelectionChanged);
        }
        let reservations = state
            .reservations()
            .map_err(LedgerError::ReservationReplay)?;
        let target = reservations
            .reservation(request.target)
            .map_err(|_| RebindError::InvalidTarget)?;
        if request.source == request.target
            || target.actor().run != run
            || target.actor().worktree != worktree_id
            || target.worktree_root().as_ref() != worktree.repository_root()
            || !matches!(target.lifecycle(), ReservationLifecycle::Active)
            || target.is_plan_shrink()
        {
            return Err(RebindError::InvalidTarget);
        }
        if !self.scopes.as_slice().iter().all(|required| {
            target
                .scopes()
                .as_slice()
                .iter()
                .any(|held| held.contains(required, path_case))
        }) {
            return Err(RebindError::UncoveredScopes);
        }
        Ok(RebindReceipt {
            operation_id: request.operation_id,
            caller: caller.clone(),
            session_id: self.session_id,
            phase_record: request.phase_record.clone(),
            source: request.source,
            target: request.target,
            run,
            worktree_id,
            checkout: target.worktree_root().clone(),
            baseline: self.baseline,
            scopes: self.scopes,
        })
    }

    fn proves_source(
        &self,
        caller: &HarnessSessionId,
        phase_record: &Path,
        events: &[JournalEvent],
    ) -> bool {
        events.iter().any(|event| {
            if event.actor.run != self.acquisition.coordination_run_id {
                return false;
            }
            match &event.operation {
                JournalOperation::Claim { .. } => self.claimed_by(event, &self.session_id),
                JournalOperation::DelegatePhaseReservation { delegation } => {
                    delegation.reservation_id == self.acquisition.reservation_id
                        && delegation.director == *caller
                        && delegation.session_id == self.session_id
                        && delegation.phase_record == phase_record
                },
                JournalOperation::RebindSessionReservation { receipt } => {
                    receipt.target == self.acquisition.reservation_id
                        && &receipt.caller == caller
                        && receipt.session_id == self.session_id
                        && receipt.phase_record == phase_record
                },
                _ => false,
            }
        })
    }

    fn claimed_by(&self, event: &JournalEvent, owner: &HarnessSessionId) -> bool {
        matches!(&event.operation, JournalOperation::Claim {
            reservation_id, phase_start_head, source, ..
        } if *reservation_id == self.acquisition.reservation_id
            && phase_start_head.as_ref() == &self.acquisition.phase_start_head
            && !matches!(source, ClaimSource::Enrolled | ClaimSource::Cover { .. } | ClaimSource::PlanShrink)
            && event.actor.run == self.acquisition.coordination_run_id
            && event.harness_session() == Some(owner))
    }

    fn verify_delegation(
        &self,
        state: ReplayedLedgerState<'_>,
        worktree: &WorktreeContext,
        director: &HarnessSessionId,
        phase_record: &Path,
    ) -> Result<DelegationDecision, RebindError> {
        let run = self.acquisition.coordination_run_id;
        let source = self.acquisition.reservation_id;
        let worktree_id = ledger::read_worktree_identity(worktree.administrative_directory())?;
        let delegation = PhaseDelegation {
            director:       director.clone(),
            session_id:     self.session_id.clone(),
            phase_record:   phase_record.to_path_buf(),
            reservation_id: source,
        };
        let events = state.coordination_events();
        if let Some(prior) = events.iter().find_map(|event| match &event.operation {
            JournalOperation::DelegatePhaseReservation { delegation }
                if delegation.reservation_id == source =>
            {
                Some(delegation.as_ref())
            },
            _ => None,
        }) {
            return if *prior == delegation {
                Ok(DelegationDecision::Existing(delegation))
            } else {
                Err(RebindError::SiblingReservation)
            };
        }
        let directory = worktree.ledger_directory();
        let store = SessionIdentityStore::read_for_update(
            &directory,
            &directory.join(SessionIdentityStore::FILE_NAME),
        )
        .map_err(LedgerError::SessionIdentityStore)?;
        if store.identities.get(director) != Some(&SessionReservationIdentity::new(run, source))
            || !events.iter().any(|event| self.claimed_by(event, director))
        {
            return Err(RebindError::SourceAuthority);
        }
        if self.sibling_holds(source, source, director, &store)? {
            return Err(RebindError::SiblingReservation);
        }
        let reservations = state
            .reservations()
            .map_err(LedgerError::ReservationReplay)?;
        let reservation = reservations
            .reservation(source)
            .map_err(|_| RebindError::InvalidSource)?;
        if !matches!(reservation.lifecycle(), ReservationLifecycle::Active)
            || reservation.actor().worktree != worktree_id
            || reservation.worktree_root().as_ref() != worktree.repository_root()
        {
            return Err(RebindError::InvalidSource);
        }
        Ok(DelegationDecision::Append {
            delegation,
            worktree: worktree_id,
            run,
        })
    }

    fn sibling_holds(
        &self,
        source: ReservationId,
        target: ReservationId,
        caller: &HarnessSessionId,
        store: &SessionIdentityStore,
    ) -> Result<bool, RebindError> {
        let parent = self.directory.parent().ok_or(RebindError::InvalidSource)?;
        let prefix = format!("{}.phase-", caller.as_str());
        if store.identities.iter().any(|(session, identity)| {
            session != &self.session_id
                && session.as_str().starts_with(&prefix)
                && [source, target].contains(&identity.reservation_id())
        }) || store.owned_reservations.iter().any(|(session, owned)| {
            session != &self.session_id
                && session.as_str().starts_with(&prefix)
                && [source, target].iter().any(|id| owned.contains_key(id))
        }) {
            return Ok(true);
        }
        let list = fs::read_dir(parent).map_err(|error| RebindError::Read {
            path: parent.to_path_buf(),
            error,
        })?;
        for entry in list {
            let entry = entry.map_err(|error| RebindError::Read {
                path: parent.to_path_buf(),
                error,
            })?;
            if entry.path() == self.directory {
                continue;
            }
            let path = entry.path().join(PHASE_RECORD_FILE);
            let record = match read_phase_record(&path) {
                Err(RebindError::Read { error, .. })
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                },
                result => result?,
            };
            match record {
                PhaseRecord::Active {
                    active_phase_reservation: held,
                }
                | PhaseRecord::PendingCheckpointRelease {
                    checkpoint_release_confirmation_pending: held,
                } if [source, target].contains(&held.reservation_id) => return Ok(true),
                _ => {},
            }
        }
        Ok(false)
    }
}

fn read_phase_scopes(path: &Path) -> Result<ReservationScopeSet, RebindError> {
    let entries = read_text(path)?;
    let scopes = entries
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|entry| {
            let entry = entry.strip_prefix("./").unwrap_or(entry);
            let (path, kind) = entry
                .strip_suffix('/')
                .map_or((entry, ScopeKind::File), |directory| {
                    (directory, ScopeKind::Tree)
                });
            let path = path.parse().map_err(|_| RebindError::UncoveredScopes)?;
            Ok(ReservationScope { path, kind })
        })
        .collect::<Result<Vec<_>, RebindError>>()?;
    ReservationScopeSet::try_from(scopes).map_err(|_| RebindError::UncoveredScopes)
}

fn phase_session(caller: &HarnessSessionId, phase: &str) -> Result<HarnessSessionId, RebindError> {
    format!("{}.phase-{phase}", caller.as_str())
        .parse()
        .map_err(|_| RebindError::InvalidSource)
}

fn read_phase_record(path: &Path) -> Result<PhaseRecord, RebindError> {
    serde_json::from_str(&read_text(path)?).map_err(|error| RebindError::Decode {
        path: path.to_path_buf(),
        error,
    })
}

fn read_text(path: &Path) -> Result<String, RebindError> {
    fs::read_to_string(path).map_err(|error| RebindError::Read {
        path: path.to_path_buf(),
        error,
    })
}
