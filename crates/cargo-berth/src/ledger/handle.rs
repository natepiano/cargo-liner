//! The shared-ledger handle and the validation-controlled transactions it drives.

use std::cell::Cell;
use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::fs;
use std::fs::Metadata;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use super::checkout_names::LEDGER_DIRECTORY_NAME;
use super::compaction;
use super::constants;
use super::constants::CREATE_REPLACEMENT_JOURNAL;
use super::constants::EARLIER_ENDS_CHECK_FILE_NAME;
use super::constants::GATE_TARGETS_FILE_NAME;
use super::constants::GATE_TARGETS_TEMPORARY_FILE_NAME;
use super::constants::JOURNAL_COMPACTION_REFUSAL_FILE_NAME;
use super::constants::JOURNAL_COMPACTION_THRESHOLD_BYTES;
use super::constants::JOURNAL_FILE_NAME;
use super::constants::JOURNAL_REINITIALIZATION_TEMPORARY_FILE_NAME;
use super::constants::LOCK_FILE_NAME;
use super::constants::MAXIMUM_JOURNAL_RECORD_BYTES;
use super::constants::MUTATING_VERB_CONTENTION_TOLERANCE;
use super::constants::PROJECTION_FILE_NAME;
use super::constants::PROJECTION_READ_ATTEMPTS;
use super::constants::REPLACE_JOURNAL;
use super::constants::REPLACED_JOURNAL_READ_ATTEMPTS;
use super::constants::REPLAY_CHECKPOINT_FILE_NAME;
use super::constants::REPLAY_CHECKPOINT_STORE_FAILURE_FILE_NAME;
use super::constants::REPO_INSTANCE_ID_FILE_NAME;
use super::constants::SAVED_STATE_HOOK_WAIT;
use super::constants::SAVED_STATE_HOOK_WAIT_ENVIRONMENT;
use super::constants::SYNC_REPLACEMENT_JOURNAL;
use super::error::CorrectableTransactionInput;
use super::error::LedgerCommittedActionError;
use super::error::LedgerError;
use super::error::LedgerTransactionError;
use super::identity;
#[cfg(test)]
use super::journal;
use super::journal::AnswerSubject;
use super::journal::CheckpointOrderingRecord;
use super::journal::ClaimSource;
use super::journal::HistoryRequest;
use super::journal::Journal;
use super::journal::JournalActor;
use super::journal::JournalAppendError;
use super::journal::JournalEvent;
use super::journal::JournalOperation;
use super::journal::JournalReplay;
use super::journal::JournalReplaySource;
use super::journal::JournalReplaySourceStatus;
use super::journal::PreparedJournalAppend;
use super::journal::RecordCeiling;
use super::journal::ReplayHistory;
use super::journal::ReservationScopeSet;
use super::lock::MutationLock;
use super::ordering_repair;
use super::ordering_repair::OrderingCycleRepair;
use super::preparation;
use super::projection;
use super::projection::JournalPosition;
use super::projection::Projection;
use super::projection::ProjectionError;
use super::projection::ProjectionSynchronization;
use super::projection::ReplayPosition;
use super::replay_checkpoint;
use super::replay_checkpoint::CheckpointPolicy;
use super::replay_checkpoint::DeferredReplay;
use super::replay_checkpoint::PreparationWait;
use super::replay_checkpoint::ReplayCheckpoint;
use super::target::IntegrationTarget;
use super::worktree_context::WorktreeContext;
use crate::answer::ConflictAuthorization;
use crate::config::BerthConfig;
use crate::config::ConfigurationLookup;
use crate::config::Enrollment;
use crate::config::InitializationState;
use crate::edge::CycleFreeOrderingOperation;
use crate::edge::EdgeReplayError;
use crate::edge::OrderingDeclarationError;
use crate::edge::OrderingGraph;
use crate::edge::OrderingReplayRecord;
use crate::gate_timing::GateStep;
use crate::git;
use crate::git::AppendedRecords;
use crate::git::RetentionMaintenance;
use crate::ids::CoordinationRunId;
use crate::ids::JournalByteOffset;
use crate::ids::ProjectionGeneration;
use crate::ids::RepoInstanceId;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::output::EngineAnswerOccasion;
use crate::pass_times::PassReason;
use crate::record_times::RECORD_WORK;
use crate::reservation::LiveReservationFacts;
use crate::reservation::RecordedTarget;
use crate::reservation::Reservation;
use crate::reservation::ReservationFacts;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedReservationSet;
use crate::session;
use crate::session::CurrentSessionMappingRemoval;
use crate::session::PreparedCurrentSessionRemoval;
use crate::session::PreparedSessionMappingPublication;
use crate::session::PreparedSessionSelection;
use crate::session::SessionIdentityMappingPublication;
use crate::session::SessionMappingVersion;
use crate::slow_call;

/// Journal truth and file identity used for one preparation pass.
struct JournalPreparation {
    replay:           JournalReplay,
    source:           JournalReplaySource,
    repo_instance_id: RepoInstanceId,
}

/// The shared ledger for one git common directory.
pub(crate) struct Ledger {
    pub(super) paths:                      LedgerPaths,
    /// The superseded record bytes past which a transaction compacts the journal after it.
    pub(super) compaction_threshold_bytes: u64,
    automatic_compaction:                  AutomaticCompaction,
    first_load:                            FirstLoad,
    replay_retention:                      ReplayRetention,
}

struct DeferredPreparation {
    deferred:         DeferredReplay,
    source:           JournalReplaySource,
    repo_instance_id: RepoInstanceId,
}

impl DeferredPreparation {
    fn is_current(
        &self,
        paths: &LedgerPaths,
        repository: RepoInstanceId,
    ) -> Result<bool, LedgerError> {
        let end_offset = self.deferred.reservation_replay().core.end_offset;
        let metadata = fs::metadata(&paths.journal)
            .map_err(LedgerError::io_at("inspect the journal", &paths.journal))?;
        Ok(self.repo_instance_id == repository
            && metadata.len() == u64::from(end_offset)
            && self.source.status(&metadata, end_offset) == JournalReplaySourceStatus::Current)
    }
}

enum RetainedPreparation {
    Complete(JournalPreparation),
    Deferred(DeferredPreparation),
}

impl RetainedPreparation {
    fn reservation_state(
        &self,
    ) -> (
        Result<&ReservationFacts, &ReservationReplayError>,
        ReplayPosition,
    ) {
        match self {
            Self::Complete(prepared) => (
                prepared
                    .replay
                    .reservations
                    .as_ref()
                    .map(RetainedReservationSet::checkpoint),
                (&prepared.replay).into(),
            ),
            Self::Deferred(prepared) => {
                let replay = prepared.deferred.reservation_replay();
                (
                    replay
                        .reservations
                        .as_ref()
                        .map(LiveReservationFacts::edit_facts),
                    (&replay.core).into(),
                )
            },
        }
    }
}

enum ReplayRetention {
    PerRead,
    /// Keep one preparation. Each later read validates it and reads only the new journal tail.
    AcrossReads(Box<Mutex<Option<RetainedPreparation>>>),
}

enum AutomaticCompaction {
    AfterTransaction,
    Deferred,
}

impl From<EngineAnswerOccasion> for AutomaticCompaction {
    /// Many hooks run at the same time, so they leave compaction to an ordinary command.
    fn from(occasion: EngineAnswerOccasion) -> Self {
        match occasion {
            EngineAnswerOccasion::CompletedBashCall | EngineAnswerOccasion::OpeningSession => {
                Self::Deferred
            },
            EngineAnswerOccasion::DirectInvocation => Self::AfterTransaction,
        }
    }
}

/// The part of the saved state that a transaction loads before its validator runs.
enum FirstLoad {
    Complete,
    /// Omit the settled history of every other worktree. `Ledger::load_requested_history` loads
    /// what a validator then asks for.
    Drift(BTreeSet<WorktreeId>),
}

/// Validated journal truth read without holding the mutation lock.
pub(crate) struct ValidatedJournal {
    coordination_events: Vec<JournalEvent>,
    reservations:        Result<RetainedReservationSet, ReservationReplayError>,
}

impl ValidatedJournal {
    /// Take every record a coordination reader reads, in append order.
    ///
    /// See [`JournalOperation::is_coordination_record`].
    pub(crate) fn into_coordination_events(self) -> Vec<JournalEvent> { self.coordination_events }

    /// Take both parts of one read.
    pub(crate) fn into_parts(
        self,
    ) -> (
        Vec<JournalEvent>,
        Result<RetainedReservationSet, ReservationReplayError>,
    ) {
        (self.coordination_events, self.reservations)
    }

    /// Take the reservation set folded from every record, or the first record replay rejected.
    pub(crate) fn into_reservations(
        self,
    ) -> Result<RetainedReservationSet, ReservationReplayError> {
        self.reservations
    }
}

/// The initialized resources reported through the typed `init` result payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LedgerInitialization {
    /// Whether this call created the journal ledger or found it present.
    pub(crate) ledger:        InitializationState,
    /// Whether this call created the repository configuration or retained it.
    pub(crate) configuration: InitializationState,
}

/// The exact journal material discarded by confirmed reinitialization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LedgerReinitialization {
    /// The number of bytes removed from `journal.ndjson`.
    pub(crate) discarded_bytes:            u64,
    /// The number of newline-terminated records that were present, valid or corrupt.
    pub(crate) discarded_complete_records: u64,
}

/// The coordination records that one replay holds, or the fact that it did not load them all.
#[derive(Clone, Copy)]
pub(crate) enum CoordinationEvents<'replay> {
    /// Every coordination record of the journal, in append order.
    Loaded(&'replay [JournalEvent]),
    /// The journal can have records that this replay does not hold.
    NotLoaded,
}

/// The replayed journal facts visible to a transaction's validation step.
#[derive(Clone, Copy)]
pub(crate) struct ReplayedLedgerState<'replay> {
    coordination_events: &'replay [JournalEvent],
    ordering_graph:      &'replay OnceCell<Result<OrderingGraph, EdgeReplayError>>,
    reservations:        &'replay Result<RetainedReservationSet, ReservationReplayError>,
    history:             &'replay ReplayHistory,
    position:            ReplayPosition,
}

impl<'replay> ReplayedLedgerState<'replay> {
    fn new(
        replay: &'replay JournalReplay,
        ordering_graph: &'replay OnceCell<Result<OrderingGraph, EdgeReplayError>>,
    ) -> Self {
        Self {
            coordination_events: &replay.coordination_events,
            ordering_graph,
            reservations: &replay.reservations,
            history: &replay.history,
            position: replay.into(),
        }
    }

    /// Borrow every replayed record a coordination reader reads, in append order.
    ///
    /// A drift replay requests the complete state, and the ledger then validates again.
    /// See [`JournalOperation::is_coordination_record`].
    pub(crate) fn coordination_events(&self) -> &'replay [JournalEvent] {
        if let Ok(reservations) = self.reservations {
            reservations.require_complete_history();
        }
        self.coordination_events
    }

    /// Borrow the records of [`Self::coordination_events`] only if this replay holds them all.
    pub(crate) const fn loaded_coordination_events(&self) -> CoordinationEvents<'replay> {
        match self.history {
            ReplayHistory::Complete => CoordinationEvents::Loaded(self.coordination_events),
            ReplayHistory::Drift(_) => CoordinationEvents::NotLoaded,
        }
    }

    /// Reuse the ordering graph for validation and admission against this exact replay.
    pub(crate) fn ordering_graph(&self) -> Result<&OrderingGraph, EdgeReplayError> {
        self.ordering_graph
            .get_or_init(|| {
                let reservations = self
                    .reservations()
                    .map_err(|error| EdgeReplayError::Reservation(Box::new(error)))?;
                let ReplayHistory::Drift(history) = self.history else {
                    return OrderingGraph::replay(
                        self.coordination_events,
                        reservations.checkpoint(),
                    );
                };
                let Some(checkpointed) =
                    CheckpointOrderingRecord::replay_records(&history.ordering, &history.claim_ids)
                else {
                    reservations.require_complete_history();
                    return OrderingGraph::replay(
                        self.coordination_events,
                        reservations.checkpoint(),
                    );
                };
                let graph = OrderingGraph::replay_records(
                    checkpointed.into_iter().chain(
                        self.coordination_events
                            .iter()
                            .map(OrderingReplayRecord::Event),
                    ),
                    reservations.checkpoint(),
                )?;
                graph.request_unloaded_predecessors(reservations);
                Ok(graph)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Borrow the reservation set folded from every replayed record.
    ///
    /// # Errors
    ///
    /// Returns a copy of the first record the fold could not apply.
    pub(crate) fn reservations(
        &self,
    ) -> Result<&'replay RetainedReservationSet, ReservationReplayError> {
        self.reservations.as_ref().map_err(Clone::clone)
    }

    /// Return the projection generation represented by the replay.
    pub(crate) const fn generation(&self) -> ProjectionGeneration { self.position.generation }

    /// Return the journal byte offset represented by the replay.
    pub(crate) const fn journal_end_offset(&self) -> JournalByteOffset { self.position.end_offset }

    /// Identify the exact journal bytes represented by this replay.
    pub(crate) const fn replay_position(&self) -> ReplayPosition { self.position }
}

/// A transaction either rejects its input or appends raw or already-admitted facts.
pub(crate) enum TransactionValidation<Rejection> {
    /// Append this operation and publish the resulting projection.
    Append(Box<JournalOperation>),
    /// Append the same operation admitted against this transaction's replay.
    AppendChecked(Box<CycleFreeOrderingOperation>),
    /// Return the semantic rejection without changing durable state.
    Reject(Rejection),
}

/// A prepared validation result carrying work permitted only after its append commits.
pub(crate) enum CommittedActionValidation<Rejection, CommittedAction> {
    /// Append this operation, then execute the action while retaining the mutation lock.
    Append {
        /// The journal operation that must commit first.
        operation: Box<JournalOperation>,
        /// The side effect authorized by the committed operation.
        action:    CommittedAction,
    },
    /// Publish an operation already admitted against this transaction's replay.
    AppendChecked {
        /// The checked operation, retained through append without a second admission.
        operation: Box<CycleFreeOrderingOperation>,
        /// Work authorized only after the checked operation commits.
        action:    CommittedAction,
    },
    /// Commit prerequisite evidence and its dependent operation under the same mutation lock.
    AppendWithPrerequisites {
        /// Evidence that must precede the dependent operation in replay order.
        prerequisites: Vec<JournalOperation>,
        /// The dependent operation whose append authorizes the action.
        operation:     Box<JournalOperation>,
        /// Work authorized only after all operations commit.
        action:        CommittedAction,
    },
    /// The requested state already holds; run the locked action without appending.
    AlreadySatisfied(CommittedAction),
    /// Select this reservation for the current session under the mutation lock.
    SelectSession {
        /// The reservation that passed validation.
        reservation_id: ReservationId,
        /// The action to run after the selection is resolved.
        action:         CommittedAction,
    },
    /// Return the semantic rejection without changing durable state.
    Reject(Rejection),
}

/// A prepared reconciliation decision that may append several replayable conclusions.
pub(crate) enum ReconciliationValidation<Rejection, CommittedAction> {
    /// Append each operation, then execute the repair action under the same lock.
    Apply {
        /// Journal operations whose failure invalidates the entire reconciliation.
        operations:             Vec<JournalOperation>,
        /// Worktree actors for cover claims within the operation batch.
        cover_actors:           HashMap<ReservationId, CoverClaimActor>,
        /// Marker imports whose failure is reported without rejecting other reconciliation work.
        recoverable_operations: Vec<JournalOperation>,
        /// Idempotent filesystem and git repairs authorized after the appends.
        action:                 CommittedAction,
    },
    /// Stop without changing journal or side-effect state.
    Reject(Rejection),
}

/// An append's session consequence, prepared against the enclosing mutation's session version.
struct PreparedOperationSessionChange {
    operation:   JournalOperation,
    publication: PreparedSessionMappingPublication,
}

impl PreparedOperationSessionChange {
    fn prepare(
        ledger_directory: &Path,
        run: CoordinationRunId,
        operations: Vec<JournalOperation>,
    ) -> Vec<Self> {
        let publications =
            PreparedSessionMappingPublication::prepare_sequence(ledger_directory, run, &operations);
        operations
            .into_iter()
            .zip(publications)
            .map(|(operation, publication)| Self {
                operation,
                publication,
            })
            .collect()
    }
}

/// An admitted operation and its session publication, bound to one preparation pass.
struct CycleFreeSessionOperation {
    operation:   CycleFreeOrderingOperation,
    publication: PreparedSessionMappingPublication,
}

impl CycleFreeSessionOperation {
    fn prepare(
        ledger_directory: &Path,
        run: CoordinationRunId,
        operation: CycleFreeOrderingOperation,
    ) -> Self {
        let publication = PreparedSessionMappingPublication::prepare_sequence(
            ledger_directory,
            run,
            std::slice::from_ref(operation.operation()),
        )
        .remove(0);
        Self {
            operation,
            publication,
        }
    }

    fn prepare_sequence(
        state: &ReplayedLedgerState<'_>,
        ledger_directory: &Path,
        run: CoordinationRunId,
        operations: Vec<JournalOperation>,
    ) -> Result<Vec<Self>, LedgerTransactionError> {
        let prepared = PreparedOperationSessionChange::prepare(ledger_directory, run, operations);
        let (operations, publications): (Vec<_>, Vec<_>) = prepared
            .into_iter()
            .map(|prepared| (prepared.operation, prepared.publication))
            .unzip();
        let admitted = CycleFreeOrderingOperation::check_sequence(state, operations)
            .map_err(|error| ordering_declaration_transaction_error(ledger_directory, error))?;
        Ok(admitted
            .into_iter()
            .zip(publications)
            .map(|(operation, publication)| Self {
                operation,
                publication,
            })
            .collect())
    }
}

enum PreparedTransactionValidation<Rejection> {
    Append(Result<Box<CycleFreeSessionOperation>, LedgerTransactionError>),
    Reject(Rejection),
}

enum PreparedCommittedActionValidation<Rejection, Action> {
    Append {
        operations: Result<Vec<CycleFreeSessionOperation>, LedgerTransactionError>,
        action:     Action,
    },
    AlreadySatisfied(Action),
    SelectSession {
        reservation_id: ReservationId,
        action:         Action,
    },
    Reject(Rejection),
}

enum SessionSelectionCommit {
    Current(SessionIdentityMappingPublication),
    Appended(SessionIdentityMappingPublication),
}

impl SessionSelectionCommit {
    fn into_outcome<Rejection, Output>(
        self,
        output: Output,
    ) -> LedgerCommittedActionOutcome<Rejection, Output> {
        match self {
            Self::Current(session_mapping_publication) => {
                LedgerCommittedActionOutcome::AlreadySatisfied {
                    output,
                    session_mapping_publication,
                }
            },
            Self::Appended(session_mapping_publication) => LedgerCommittedActionOutcome::Appended {
                output,
                session_mapping_publication,
            },
        }
    }
}

impl<Rejection, Action> PreparedCommittedActionValidation<Rejection, Action> {
    fn prepare(
        validation: CommittedActionValidation<Rejection, Action>,
        state: &ReplayedLedgerState<'_>,
        ledger_directory: &Path,
        run: CoordinationRunId,
    ) -> Self {
        match validation {
            CommittedActionValidation::AppendWithPrerequisites {
                mut prerequisites,
                operation,
                action,
            } => {
                prerequisites.push(*operation);
                Self::Append {
                    operations: CycleFreeSessionOperation::prepare_sequence(
                        state,
                        ledger_directory,
                        run,
                        prerequisites,
                    ),
                    action,
                }
            },
            CommittedActionValidation::Append { operation, action } => Self::Append {
                operations: CycleFreeSessionOperation::prepare_sequence(
                    state,
                    ledger_directory,
                    run,
                    vec![*operation],
                ),
                action,
            },
            CommittedActionValidation::AppendChecked { operation, action } => Self::Append {
                operations: Ok(vec![CycleFreeSessionOperation::prepare(
                    ledger_directory,
                    run,
                    *operation,
                )]),
                action,
            },
            CommittedActionValidation::AlreadySatisfied(action) => Self::AlreadySatisfied(action),
            CommittedActionValidation::SelectSession {
                reservation_id,
                action,
            } => Self::SelectSession {
                reservation_id,
                action,
            },
            CommittedActionValidation::Reject(rejection) => Self::Reject(rejection),
        }
    }
}

/// A reconciliation whose encoding and resulting replay precede lock acquisition.
enum PreparedReconciliationValidation<Rejection, Action> {
    Apply {
        batch:                  Result<Box<PreparedReconciliationAppend>, LedgerTransactionError>,
        recoverable_operations: Vec<PreparedOperationSessionChange>,
        action:                 Action,
    },
    Reject(Rejection),
}

impl<Rejection, Action> PreparedReconciliationValidation<Rejection, Action> {
    fn prepare(
        validation: ReconciliationValidation<Rejection, Action>,
        replay: &JournalReplay,
        actor: &JournalActor,
        ledger_directory: &Path,
    ) -> Self {
        match validation {
            ReconciliationValidation::Apply {
                operations,
                cover_actors,
                recoverable_operations,
                action,
            } => {
                // These operations are applied only under the lock, after the last chance to load.
                if !recoverable_operations.is_empty()
                    && let Ok(reservations) = &replay.reservations
                {
                    reservations.require_complete_history();
                }
                Self::Apply {
                    batch: PreparedReconciliationAppend::prepare(
                        replay,
                        actor,
                        operations,
                        &cover_actors,
                        ledger_directory,
                    )
                    .map(Box::new),
                    recoverable_operations: PreparedOperationSessionChange::prepare(
                        ledger_directory,
                        actor.run,
                        recoverable_operations,
                    ),
                    action,
                }
            },
            ReconciliationValidation::Reject(rejection) => Self::Reject(rejection),
        }
    }
}

/// Encoded reconciliation records and their replay bound to the source generation.
struct PreparedReconciliationAppend {
    // Only a failed replay needs the original events under the lock.
    unreplayed_events: Vec<JournalEvent>,
    records:           PreparedJournalAppend,
    session_mapping:   PreparedSessionMappingPublication,
    replay:            ReplayAfterAppend,
}

/// The journal replay that is current after a prepared append.
enum ReplayAfterAppend {
    /// The batch has no record, so the transaction keeps the replay that it holds.
    Unchanged,
    /// The replay includes each prepared record.
    Extended(Box<JournalReplay>),
}

impl PreparedReconciliationAppend {
    fn prepare(
        replay: &JournalReplay,
        actor: &JournalActor,
        operations: Vec<JournalOperation>,
        cover_actors: &HashMap<ReservationId, CoverClaimActor>,
        ledger_directory: &Path,
    ) -> Result<Self, LedgerTransactionError> {
        #[cfg(test)]
        let operations = tests::inject_replay_failure(operations);
        let mut generation = replay.generation;
        let mut events = Vec::with_capacity(operations.len());
        let ordering_graph = OnceCell::new();
        let state = ReplayedLedgerState::new(replay, &ordering_graph);
        let operations = CycleFreeOrderingOperation::check_sequence(&state, operations)
            .map_err(|error| ordering_declaration_transaction_error(ledger_directory, error))?;
        for checked in operations {
            let operation = checked.into_operation();
            generation = next_projection_generation(generation, ledger_directory)
                .map_err(LedgerTransactionError::LedgerUnreadable)?;
            let operation_actor = match &operation {
                JournalOperation::Claim {
                    reservation_id,
                    source: ClaimSource::Cover { .. },
                    ..
                } => cover_actors.get(reservation_id).map_or_else(
                    || actor.clone(),
                    |cover| JournalActor {
                        repository: actor.repository,
                        worktree:   cover.worktree,
                        run:        cover.run,
                    },
                ),
                _ => actor.clone(),
            };
            events.push(JournalEvent::for_operation(
                operation_actor,
                generation,
                operation,
            ));
        }
        let path = ledger_directory.join(JOURNAL_FILE_NAME);
        let records = PreparedJournalAppend::encode(&events, &path)
            .map_err(journal_append_transaction_error)?;
        let replay = if events.is_empty() {
            ReplayAfterAppend::Unchanged
        } else {
            let (extended, _) = replay
                .clone()
                .extended_over(records.records())
                .map_err(|error| error.proposed_for(&path))
                .map_err(LedgerTransactionError::LedgerUnreadable)?;
            ReplayAfterAppend::Extended(Box::new(extended))
        };
        let session_mapping =
            session::PreparedSessionMappingPublication::prepare(ledger_directory, &events);
        let unreplayed_events = match &replay {
            ReplayAfterAppend::Extended(extended) if extended.reservations.is_err() => events,
            ReplayAfterAppend::Extended(_) | ReplayAfterAppend::Unchanged => Vec::new(),
        };
        Ok(Self {
            unreplayed_events,
            records,
            session_mapping,
            replay,
        })
    }
}

/// The branch checkout and run that own one engine-created cover claim.
#[derive(Clone, Copy)]
pub(crate) struct CoverClaimActor {
    pub(crate) worktree: WorktreeId,
    pub(crate) run:      CoordinationRunId,
}

/// Marker imports that failed and recorded HEAD deletions that need a retry.
pub(crate) struct RecoverableReconciliationAppendFailures {
    pub(crate) head_maintenance: RetentionMaintenance,
    operations:                  Vec<JournalOperation>,
}

impl RecoverableReconciliationAppendFailures {
    /// Return whether this exact recoverable operation failed to append.
    pub(crate) fn contains(&self, operation: &JournalOperation) -> bool {
        self.operations.contains(operation)
    }
}

/// The durable result of a validation-controlled ledger transaction.
pub(crate) enum LedgerTransactionOutcome<Rejection, Event = Box<JournalEvent>> {
    /// Exactly one validated event was appended and published.
    Appended {
        /// The durable journal event or its committed result.
        event:                       Event,
        /// Whether the event's session identity consequence was published.
        session_mapping_publication: SessionIdentityMappingPublication,
    },
    /// Validation rejected the operation before any append.
    Rejected(Rejection),
}

/// Only a claim acquires a reservation and publishes its marker.
pub(crate) enum ClaimAppend {
    Claim {
        run:         CoordinationRunId,
        publication: Result<(), LedgerError>,
    },
    Answer {
        subject:        AnswerSubject,
        scopes:         ReservationScopeSet,
        authorizations: Vec<ConflictAuthorization>,
    },
}

/// The result of applying or rejecting locked reconciliation work.
pub(crate) enum LedgerReconciliationOutcome<Rejection, CommittedActionOutput> {
    /// Reconciliation committed and its repair action ran under the lock.
    Appended {
        /// The output produced by the repair action.
        output:                      CommittedActionOutput,
        /// Whether the journal's session identity consequences were published.
        session_mapping_publication: SessionIdentityMappingPublication,
    },
    /// Validation rejected reconciliation before any append or repair.
    Rejected(Rejection),
}

/// The result of a transaction whose appended record authorizes a locked side effect.
pub(crate) enum LedgerCommittedActionOutcome<Rejection, CommittedActionOutput> {
    /// The event committed, its action ran under the lock, and the projection published.
    Appended {
        /// The output produced by the committed action.
        output:                      CommittedActionOutput,
        /// Whether the event's session identity consequence was published.
        session_mapping_publication: SessionIdentityMappingPublication,
    },
    /// Validation found the requested state already durable; no event was appended.
    AlreadySatisfied {
        /// The output of the locked action.
        output:                      CommittedActionOutput,
        /// No new journal identity consequence was needed.
        session_mapping_publication: SessionIdentityMappingPublication,
    },
    /// Validation rejected the operation before any append or side effect.
    Rejected(Rejection),
}

impl Ledger {
    pub(crate) fn journal_path(&self) -> &Path { &self.paths.journal }

    /// Resolve the shared ledger and initialize its journal, projection, and repository policy.
    pub(crate) fn initialize(repository_root: &Path) -> Result<LedgerInitialization, LedgerError> {
        let worktree_context = WorktreeContext::discover(repository_root)?;
        let ledger = Self::locate(repository_root)?;
        fs::create_dir_all(&ledger.paths.directory).map_err(LedgerError::io_at(
            "create the ledger directory",
            &ledger.paths.directory,
        ))?;
        let configuration = BerthConfig::initialize(&worktree_context.configuration_lookup())?;
        let transaction = ledger.begin_initialization()?;
        transaction.publish(&ledger.paths)?;
        Ok(LedgerInitialization {
            ledger: transaction.journal_initialization,
            configuration,
        })
    }

    /// Attach to an initialized ledger after the caller has resolved repository enrollment.
    ///
    /// Production callers must match [`Enrollment`] from [`BerthConfig::read`] before opening the
    /// shared ledger.
    pub(crate) fn open(invocation_directory: &Path) -> Result<Self, LedgerError> {
        let snapshot = git::RepositorySnapshot::discover(invocation_directory)?;
        Self::open_from_discovered_worktree(snapshot.context())
    }

    /// Attach using a worktree context already discovered from `.git` filesystem metadata.
    pub(crate) fn open_from_discovered_worktree(
        worktree_context: &WorktreeContext,
    ) -> Result<Self, LedgerError> {
        let ledger = Self::at_common_git_directory(
            worktree_context.common_git_directory(),
            worktree_context.repository_root(),
        );
        ledger.require_existing()?;
        Ok(ledger)
    }

    /// Open the ledger for one drift call. All its transactions share one journal replay.
    ///
    /// Before each use, `refresh_preparation` compares the journal file with the replay source.
    /// It reads only the bytes after the replay. A replaced or shorter journal causes a complete
    /// read. The check under the mutation lock finds an append that comes later.
    ///
    /// A Bash hook loads the settled history of its own worktree only. Every other caller also
    /// maintains the released work of other worktrees, so it loads the complete state. A Bash hook
    /// opens the ledger a second time in this way when it checks the incursions of its drift call.
    ///
    /// The next ordinary command can compact the journal. A compaction here would make the next
    /// transaction of this call load the state again.
    pub(crate) fn open_for_drift(worktree_context: &WorktreeContext) -> Result<Self, LedgerError> {
        let mut ledger = Self::open_from_discovered_worktree(worktree_context)?;
        ledger.replay_retention = ReplayRetention::AcrossReads(Box::default());
        ledger.automatic_compaction = AutomaticCompaction::Deferred;
        if matches!(
            EngineAnswerOccasion::current(),
            EngineAnswerOccasion::CompletedBashCall
        ) && let Ok(worktree) = identity::read_worktree_identity(worktree_context)
        {
            ledger.first_load = FirstLoad::Drift(BTreeSet::from([worktree]));
        }
        Ok(ledger)
    }

    /// Start the time limit of an edit hook. It applies to each wait of this process while
    /// another process prepares the ledger or replays the journal from its start.
    pub(crate) fn limit_edit_hook_waits() {
        let limit = saved_state_hook_wait();
        PreparationWait::limit_hook(limit, limit);
    }

    /// Do not wait in a Bash hook before its first journal record. After that record, wait as an
    /// edit hook does, because the next call does not find each recorded fact again.
    pub(crate) fn limit_bash_hook_waits() {
        PreparationWait::limit_hook(Duration::ZERO, saved_state_hook_wait());
    }

    /// Do not wait in this process while another process prepares the ledger or replays the
    /// journal from its start.
    ///
    /// A bypassed edit then leaves a pending marker, as it does when the mutation lock is held.
    pub(crate) fn skip_hook_waits() { PreparationWait::limit_hook(Duration::ZERO, Duration::ZERO); }

    /// Whether this hook did not get a lock inside its time limit, so its answer is not complete.
    pub(crate) fn has_stopped_hook() -> bool { PreparationWait::has_stopped_hook() }

    /// Whether this hook appended a journal record.
    pub(crate) fn hook_has_recorded() -> bool { PreparationWait::hook_has_recorded() }

    /// Whether the last store of the replay checkpoint failed.
    pub(crate) fn checkpoint_store_failed(worktree_context: &WorktreeContext) -> bool {
        worktree_context
            .ledger_directory()
            .join(REPLAY_CHECKPOINT_STORE_FAILURE_FILE_NAME)
            .exists()
    }

    /// Make the saved state usable for a hook. The caller's own load reports every error.
    pub(super) fn prepare_saved_state_for_hook(worktree_context: &WorktreeContext) {
        if let Ok(ledger) = Self::open_from_discovered_worktree(worktree_context)
            && let Ok(repo_instance_id) = ledger.repository_identity()
        {
            let _ = ReplayCheckpoint::new(&ledger.paths.replay_checkpoint, repo_instance_id)
                .prepare_saved_state(&ledger.paths.journal, PreparationWait::for_this_process());
        }
    }

    /// Open the ledger for a hook or a drift call. The next ordinary mutation can compact the
    /// journal.
    pub(crate) fn open_without_compaction(
        worktree_context: &WorktreeContext,
    ) -> Result<Self, LedgerError> {
        let mut ledger = Self::open_from_discovered_worktree(worktree_context)?;
        ledger.automatic_compaction = AutomaticCompaction::Deferred;
        Ok(ledger)
    }

    /// Read the clone identity that owns this ledger.
    pub(crate) fn repository_identity(&self) -> Result<RepoInstanceId, LedgerError> {
        identity::read_repo_instance_id(&self.paths.repo_instance_id)
    }

    /// Journal removal of only the harness-session selection of this process.
    pub(crate) fn remove_current_session_mapping(
        &self,
    ) -> Result<CurrentSessionMappingRemoval, LedgerTransactionError> {
        let (transaction, removal) =
            self.prepare_mutation(MUTATING_VERB_CONTENTION_TOLERANCE, |_| {
                PreparedCurrentSessionRemoval::prepare(&self.paths.directory)
                    .map_err(LedgerError::SessionIdentityStore)
            })?;
        let (run, operation) = match removal? {
            PreparedCurrentSessionRemoval::UnavailableSession => {
                return Ok(CurrentSessionMappingRemoval::CurrentSessionUnavailable);
            },
            PreparedCurrentSessionRemoval::AlreadyAbsent(publication) => {
                transaction.journal.sync().map_err(LedgerError::from)?;
                transaction.publish_if_rebuild_required(&self.paths)?;
                require_session_publication(publication.publish(&self.paths.directory))?;
                return Ok(CurrentSessionMappingRemoval::AlreadyAbsent);
            },
            PreparedCurrentSessionRemoval::Removal {
                run,
                operation,
                publication,
            } => (
                run,
                transaction.admit(PreparedOperationSessionChange {
                    operation: *operation,
                    publication,
                })?,
            ),
        };
        let worktree_context = WorktreeContext::discover(&self.paths.repository_root)?;
        let worktree = identity::ensure_locked(&worktree_context)?;
        self.conclude(transaction, |transaction| {
            let appended = transaction.append(worktree, run, operation)?;
            transaction.publish(&self.paths)?;
            require_session_publication(appended.session_mapping_publication)?;
            Ok(CurrentSessionMappingRemoval::Removed)
        })
    }

    fn commit_session_selection(
        &self,
        transaction: &mut LedgerTransaction,
        worktree: WorktreeId,
        run: CoordinationRunId,
        reservation_id: ReservationId,
    ) -> Result<SessionSelectionCommit, LedgerTransactionError> {
        match PreparedSessionSelection::prepare(&self.paths.directory, run, reservation_id) {
            PreparedSessionSelection::Current(publication) => {
                transaction.publish_if_rebuild_required(&self.paths)?;
                Ok(SessionSelectionCommit::Current(
                    publication.publish(&self.paths.directory),
                ))
            },
            PreparedSessionSelection::Change {
                operation,
                publication,
            } => {
                let operation = transaction.admit(PreparedOperationSessionChange {
                    operation: *operation,
                    publication,
                })?;
                let appended = transaction.append(worktree, run, operation)?;
                transaction.publish(&self.paths)?;
                Ok(SessionSelectionCommit::Appended(
                    appended.session_mapping_publication,
                ))
            },
        }
    }

    /// Defer compaction until an ordinary command mutates the ledger.
    pub(crate) fn for_edit_check(worktree_context: &WorktreeContext) -> Self {
        let mut ledger = Self::for_command_check(worktree_context);
        ledger.automatic_compaction = AutomaticCompaction::Deferred;
        ledger
    }

    /// Keep one journal replay across the decisions and transactions of a check.
    pub(crate) fn for_command_check(worktree_context: &WorktreeContext) -> Self {
        let mut ledger = Self::at_common_git_directory(
            worktree_context.common_git_directory(),
            worktree_context.repository_root(),
        );
        ledger.replay_retention = ReplayRetention::AcrossReads(Box::default());
        ledger
    }

    /// Read reservation facts after validating the journal and projection.
    pub(crate) fn with_validated_reservation_facts<Output>(
        &self,
        observe: impl Fn(Result<&ReservationFacts, &ReservationReplayError>, ReplayPosition) -> Output,
    ) -> Result<Output, LedgerError> {
        self.require_existing()?;
        let repo_instance_id = self.repository_identity()?;
        retry_concurrent_projection_publication(|| {
            let preparation = self.prepare_reservation_read(repo_instance_id)?;
            let (reservations, position) = preparation.reservation_state();
            let result =
                projection::read_validated_at(&self.paths.projection, repo_instance_id, position)
                    .map(|_| observe(reservations, position));
            self.retain_preparation(preparation);
            result.map_err(LedgerError::from)
        })
    }

    /// Read reservations without loading the parts needed only by a transaction.
    pub(crate) fn read_validated_live_reservations(
        &self,
    ) -> Result<Result<Vec<Reservation>, ReservationReplayError>, LedgerError> {
        self.require_existing()?;
        let repo_instance_id = self.repository_identity()?;
        retry_concurrent_projection_publication(|| {
            let checkpoint = ReplayCheckpoint::new(&self.paths.replay_checkpoint, repo_instance_id);
            let replay_step = GateStep::JournalReplay.enter();
            let (replay, source) = checkpoint.replay_reservations(&self.paths.journal)?;
            drop(replay_step);
            let _validation = GateStep::Validation.enter();
            self.validate_replay_source(&source, replay.core.end_offset)?;
            identity::validate_repositories(
                &self.paths.journal,
                repo_instance_id,
                &replay.core.repositories,
            )?;
            projection::read_validated_at(
                &self.paths.projection,
                repo_instance_id,
                (&replay.core).into(),
            )?;
            Ok(replay.into_reservations())
        })
    }

    /// Read a movement stamp with one journal metadata lookup and one small projection read.
    ///
    /// Cost is independent of journal length: no records are read or replayed, no lock is
    /// acquired, and nothing is published. A concurrent append or projection publication can
    /// cause an extra refresh; the ensuing reconciliation validates the actual journal.
    /// An undecodable projection counts as movement so reconciliation can rebuild it.
    pub(crate) fn current_journal_position(&self) -> Result<JournalPosition, LedgerError> {
        let byte_offset = JournalByteOffset::from(
            fs::metadata(&self.paths.journal)
                .map_err(LedgerError::io_at(
                    "inspect the journal",
                    &self.paths.journal,
                ))?
                .len(),
        );
        projection::read_position(&self.paths.projection, byte_offset)
            .map_err(LedgerError::Projection)
    }

    /// Read the reservations of one drift call without the mutation lock. The next transaction of
    /// this ledger uses the same replay.
    pub(crate) fn read_drift_reservations<Output>(
        &self,
        observe: impl FnOnce(
            Result<&RetainedReservationSet, ReservationReplayError>,
            ReplayPosition,
        ) -> Output,
    ) -> Result<Output, LedgerError> {
        self.require_existing()?;
        let repo_instance_id = self.repository_identity()?;
        let policy = CheckpointPolicy::BestEffort;
        let preparation = retry_concurrent_projection_publication(|| {
            let mut preparation = self.take_or_prepare_journal(repo_instance_id, policy)?;
            self.refresh_preparation(repo_instance_id, &mut preparation, policy)?;
            self.load_requested_history(repo_instance_id, &mut preparation, policy)?;
            match projection::read_validated(
                &self.paths.projection,
                repo_instance_id,
                &preparation.replay,
            ) {
                Ok(_) => Ok(preparation),
                Err(error) => {
                    // The next read then loads only the records after this replay.
                    self.retain_preparation(RetainedPreparation::Complete(preparation));
                    Err(error.into())
                },
            }
        })?;
        let output = observe(
            preparation
                .replay
                .reservations
                .as_ref()
                .map_err(Clone::clone),
            (&preparation.replay).into(),
        );
        self.retain_preparation(RetainedPreparation::Complete(preparation));
        Ok(output)
    }

    /// Whether this worktree has a coordination-run marker, which can be malformed.
    pub(crate) fn has_coordination_run_marker(
        worktree_context: &WorktreeContext,
        worktree_id: WorktreeId,
    ) -> bool {
        // An unreadable path counts as a marker so the sweep runs.
        worktree_context
            .probe_marker(worktree_id, false, |path| fs::metadata(path).map(|_| true))
            .unwrap_or(true)
    }

    /// Run `action` under the mutation lock, when the lock is free within `tolerance`. The action
    /// appends no record.
    pub(crate) fn under_mutation_lock<Output>(
        &self,
        tolerance: Duration,
        action: impl FnOnce() -> Result<Output, LedgerError>,
    ) -> Result<Output, LedgerError> {
        let _lock = MutationLock::acquire(&self.paths.lock, tolerance)?;
        action()
    }

    /// Read validated journal truth without holding the mutation lock.
    pub(crate) fn read_validated_journal(&self) -> Result<ValidatedJournal, LedgerError> {
        self.require_existing()?;
        let repo_instance_id = self.repository_identity()?;
        retry_concurrent_projection_publication(|| {
            let prepared = self.prepare_journal(repo_instance_id, CheckpointPolicy::BestEffort)?;
            projection::read_validated(&self.paths.projection, repo_instance_id, &prepared.replay)?;
            Ok(ValidatedJournal {
                coordination_events: prepared.replay.coordination_events,
                reservations:        prepared.replay.reservations,
            })
        })
    }

    /// Make one read. The caller retries `LedgerError::JournalReplaced`.
    fn prepare_reservation_read(
        &self,
        repo_instance_id: RepoInstanceId,
    ) -> Result<RetainedPreparation, LedgerError> {
        let _step = GateStep::JournalReplay.enter();
        match self.take_retained_preparation() {
            Some(RetainedPreparation::Complete(mut prepared)) => {
                self.refresh_preparation(
                    repo_instance_id,
                    &mut prepared,
                    CheckpointPolicy::BestEffort,
                )?;
                Ok(RetainedPreparation::Complete(prepared))
            },
            Some(RetainedPreparation::Deferred(prepared)) => {
                if prepared.is_current(&self.paths, repo_instance_id)? {
                    Ok(RetainedPreparation::Deferred(prepared))
                } else {
                    let mut prepared = self.complete_deferred(repo_instance_id, prepared)?;
                    self.refresh_preparation(
                        repo_instance_id,
                        &mut prepared,
                        CheckpointPolicy::BestEffort,
                    )?;
                    Ok(RetainedPreparation::Complete(prepared))
                }
            },
            None => {
                let checkpoint =
                    ReplayCheckpoint::new(&self.paths.replay_checkpoint, repo_instance_id);
                if let Some((deferred, source)) =
                    checkpoint.deferred_edit_start(&self.paths.journal)?
                {
                    let core = &deferred.reservation_replay().core;
                    let metadata = fs::metadata(&self.paths.journal).map_err(
                        LedgerError::io_at("inspect the journal", &self.paths.journal),
                    )?;
                    if metadata.len() == u64::from(core.end_offset)
                        && source.status(&metadata, core.end_offset)
                            == JournalReplaySourceStatus::Current
                    {
                        identity::validate_repositories(
                            &self.paths.journal,
                            repo_instance_id,
                            &core.repositories,
                        )?;
                        return Ok(RetainedPreparation::Deferred(DeferredPreparation {
                            deferred,
                            source,
                            repo_instance_id,
                        }));
                    }
                }
                self.prepare_journal(repo_instance_id, CheckpointPolicy::BestEffort)
                    .map(RetainedPreparation::Complete)
            },
        }
    }

    fn complete_deferred(
        &self,
        repo_instance_id: RepoInstanceId,
        preparation: DeferredPreparation,
    ) -> Result<JournalPreparation, LedgerError> {
        let _step = GateStep::JournalReplay.enter();
        let DeferredPreparation {
            deferred,
            source,
            repo_instance_id: prepared_id,
        } = preparation;
        if prepared_id == repo_instance_id
            && source.status(
                &fs::metadata(&self.paths.journal).map_err(LedgerError::io_at(
                    "inspect the journal",
                    &self.paths.journal,
                ))?,
                deferred.reservation_replay().core.end_offset,
            ) == JournalReplaySourceStatus::Current
            && let Some(replay) = {
                let _load = RECORD_WORK.complete_load_us.start();
                deferred.complete()
            }
        {
            return Ok(JournalPreparation {
                replay,
                source,
                repo_instance_id,
            });
        }
        self.prepare_journal(repo_instance_id, CheckpointPolicy::BestEffort)
    }

    fn validate_replay_source(
        &self,
        source: &JournalReplaySource,
        end_offset: JournalByteOffset,
    ) -> Result<(), LedgerError> {
        #[cfg(test)]
        tests::replace_journal_in_counted_read(&self.paths.journal);
        if source.status(
            &fs::metadata(&self.paths.journal).map_err(LedgerError::io_at(
                "inspect the journal",
                &self.paths.journal,
            ))?,
            end_offset,
        ) == JournalReplaySourceStatus::Current
        {
            Ok(())
        } else {
            Err(LedgerError::JournalReplaced(self.paths.journal.clone()))
        }
    }

    /// Prepare against journal truth, then append only if its generation remains current.
    pub(crate) fn transact<Rejection>(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        validate: impl FnMut(ReplayedLedgerState<'_>) -> TransactionValidation<Rejection>,
    ) -> Result<LedgerTransactionOutcome<Rejection>, LedgerTransactionError> {
        self.transact_tolerating(
            MUTATING_VERB_CONTENTION_TOLERANCE,
            worktree_id,
            coordination_run_id,
            validate,
            |_| Ok(()),
            Box::new,
        )
    }

    /// Publish only a committed claim. A marker error leaves the claim in the journal.
    pub(crate) fn transact_claim<Rejection>(
        &self,
        context: &WorktreeContext,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        validate: impl FnMut(ReplayedLedgerState<'_>) -> TransactionValidation<Rejection>,
    ) -> Result<LedgerTransactionOutcome<Rejection, ClaimAppend>, LedgerTransactionError> {
        self.transact_tolerating(
            MUTATING_VERB_CONTENTION_TOLERANCE,
            worktree_id,
            coordination_run_id,
            validate,
            |operation| match operation {
                JournalOperation::Claim { .. } | JournalOperation::Answer { .. } => Ok(()),
                _ => Err(LedgerError::InvalidProposedRecord(
                    self.paths.journal.clone(),
                    1,
                    "A claim transaction requires a claim or an answer.".to_owned(),
                )),
            },
            |event| match event.operation {
                JournalOperation::Answer {
                    subject,
                    scopes,
                    authorizations,
                } => ClaimAppend::Answer {
                    subject,
                    scopes,
                    authorizations,
                },
                _ => ClaimAppend::Claim {
                    run:         event.actor.run,
                    publication: context
                        .publish_coordination_run_marker(event.actor.worktree, event.actor.run),
                },
            },
        )
    }

    /// Attempt one bypass-audit append without ever waiting behind a live lock holder.
    pub(crate) fn try_transact<Rejection>(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        validate: impl FnMut(ReplayedLedgerState<'_>) -> TransactionValidation<Rejection>,
    ) -> Result<LedgerTransactionOutcome<Rejection>, LedgerTransactionError> {
        self.transact_tolerating(
            Duration::ZERO,
            worktree_id,
            coordination_run_id,
            validate,
            |_| Ok(()),
            Box::new,
        )
    }

    /// Append one scoped first-touch claim from reservation facts and the ordering graph.
    ///
    /// Return no outcome if the complete transaction must handle the operation.
    pub(crate) fn try_append_scoped_claim<Action, Output>(
        &self,
        worktree: WorktreeId,
        run: CoordinationRunId,
        validate: impl FnOnce(
            &LiveReservationFacts,
            ReplayPosition,
        ) -> Option<(JournalOperation, Action)>,
        finish: impl FnOnce(Action, SessionIdentityMappingPublication) -> Output,
    ) -> Result<Option<Output>, LedgerTransactionError> {
        if !matches!(self.automatic_compaction, AutomaticCompaction::Deferred) {
            return Ok(None);
        }
        let repository = self
            .repository_identity()
            .map_err(LedgerTransactionError::from_ledger_error)?;
        let Some(preparation) = self.take_retained_preparation() else {
            return Ok(None);
        };
        let RetainedPreparation::Deferred(mut preparation) = preparation else {
            self.retain_preparation(preparation);
            return Ok(None);
        };
        let plan = self.prepare_scoped_claim(worktree, run, &mut preparation, validate);
        let Some(plan) = plan? else {
            self.retain_preparation(RetainedPreparation::Deferred(preparation));
            return Ok(None);
        };
        // Declare the timer first so early returns release the lock before the timer stops.
        let _conclusion;
        let lock = MutationLock::acquire(&self.paths.lock, MUTATING_VERB_CONTENTION_TOLERANCE)
            .map_err(LedgerError::from)?;
        _conclusion = RECORD_WORK.conclude_us.start();
        if !preparation.is_current(&self.paths, repository)?
            || plan.mappings != SessionMappingVersion::read(&self.paths.directory)?
        {
            drop(lock);
            self.retain_preparation(RetainedPreparation::Deferred(preparation));
            return Ok(None);
        }
        projection::read_validated_at(&self.paths.projection, repository, plan.position)
            .map_err(LedgerError::from)?;
        let Some(replay) = preparation
            .deferred
            .into_reservation_replay()
            .extended_over(plan.records.records())
            .map_err(|error| error.proposed_for(&self.paths.journal))?
        else {
            return Ok(None);
        };
        let reservations = replay.reservations.as_ref().map_err(|error| {
            LedgerError::ReservationReplay(self.paths.journal.clone(), error.clone())
        })?;
        git::protect_claim(&self.paths.repository_root, &plan.operation)?;
        let append = Journal::open_existing(&self.paths.journal)
            .map_err(LedgerError::from)?
            .append_prepared(&plan.records)
            .map_err(journal_append_transaction_error)?;
        let session_mapping_publication = plan
            .publication
            .publish_after_append(&self.paths.directory, append);
        plan.gate_policy.publish_projection(
            &self.paths,
            repository,
            (&replay.core).into(),
            Ok(reservations.edit_facts()),
        )?;
        let output = finish(plan.action, session_mapping_publication);
        drop(lock);
        Ok(Some(output))
    }

    fn prepare_scoped_claim<Action>(
        &self,
        worktree: WorktreeId,
        run: CoordinationRunId,
        preparation: &mut DeferredPreparation,
        validate: impl FnOnce(
            &LiveReservationFacts,
            ReplayPosition,
        ) -> Option<(JournalOperation, Action)>,
    ) -> Result<Option<ScopedClaimAppend<Action>>, LedgerTransactionError> {
        if !preparation.is_current(&self.paths, preparation.repo_instance_id)? {
            return Ok(None);
        }
        let replay = preparation.deferred.reservation_replay();
        let position = ReplayPosition::from(&replay.core);
        let mappings = SessionMappingVersion::read(&self.paths.directory)?;
        let Some((operation, action)) = replay.reservations.as_ref().ok().and_then(|facts| {
            let _validator = RECORD_WORK.validator_us.start();
            validate(facts, position)
        }) else {
            return Ok(None);
        };
        let JournalOperation::Claim {
            authorization,
            reservation_id,
            ..
        } = &operation
        else {
            return Ok(None);
        };
        if !matches!(authorization.as_ref(), ConflictAuthorization::NoConflict)
            || !matches!(preparation.deferred.read_ordering_graph(),
                Some(Ok(graph)) if !graph.has_claim(*reservation_id))
        {
            return Ok(None);
        }
        let publication = PreparedSessionMappingPublication::prepare_sequence(
            &self.paths.directory,
            run,
            std::slice::from_ref(&operation),
        )
        .remove(0);
        let event = JournalEvent::for_operation(
            JournalActor {
                repository: preparation.repo_instance_id,
                worktree,
                run,
            },
            next_projection_generation(position.generation, &self.paths.directory)?,
            operation,
        );
        let records =
            PreparedJournalAppend::encode(std::slice::from_ref(&event), &self.paths.journal)
                .map_err(journal_append_transaction_error)?;
        let gate_policy = GateTargetPolicy::read(&self.paths.repository_root)?;
        Ok(Some(ScopedClaimAppend {
            operation: event.operation,
            action,
            records,
            publication,
            gate_policy,
            mappings,
            position,
        }))
    }

    /// Append a validated operation before executing its authorized action under the same lock.
    pub(crate) fn transact_with_committed_action<
        Rejection,
        CommittedAction,
        CommittedActionOutput,
        CommittedActionError,
    >(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        validate: impl FnMut(
            ReplayedLedgerState<'_>,
        ) -> CommittedActionValidation<Rejection, CommittedAction>,
        commit_action: impl FnOnce(
            CommittedAction,
        ) -> Result<CommittedActionOutput, CommittedActionError>,
    ) -> Result<
        LedgerCommittedActionOutcome<Rejection, CommittedActionOutput>,
        LedgerCommittedActionError<CommittedActionError>,
    > {
        self.transact_with_committed_action_and_consume_locked_outcome(
            worktree_id,
            coordination_run_id,
            validate,
            commit_action,
            |outcome| outcome,
        )
    }

    /// Consume a committed-action outcome before its mutation lock is released.
    pub(crate) fn transact_with_committed_action_and_consume_locked_outcome<
        Rejection,
        CommittedAction,
        CommittedActionOutput,
        CommittedActionError,
        LockedOutcome,
    >(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        validate: impl FnMut(
            ReplayedLedgerState<'_>,
        ) -> CommittedActionValidation<Rejection, CommittedAction>,
        commit_action: impl FnOnce(
            CommittedAction,
        ) -> Result<CommittedActionOutput, CommittedActionError>,
        consume_locked_outcome: impl FnOnce(
            LedgerCommittedActionOutcome<Rejection, CommittedActionOutput>,
        ) -> LockedOutcome,
    ) -> Result<LockedOutcome, LedgerCommittedActionError<CommittedActionError>> {
        self.transact_with_rechecked_action(
            worktree_id,
            coordination_run_id,
            validate,
            || true,
            commit_action,
            consume_locked_outcome,
        )
    }

    /// Check the inputs outside the journal again under the lock before committing the action.
    pub(crate) fn transact_with_rechecked_action<
        Rejection,
        CommittedAction,
        CommittedActionOutput,
        CommittedActionError,
        LockedOutcome,
    >(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        mut validate: impl FnMut(
            ReplayedLedgerState<'_>,
        ) -> CommittedActionValidation<Rejection, CommittedAction>,
        decision_still_current: impl Fn() -> bool,
        commit_action: impl FnOnce(
            CommittedAction,
        ) -> Result<CommittedActionOutput, CommittedActionError>,
        consume_locked_outcome: impl FnOnce(
            LedgerCommittedActionOutcome<Rejection, CommittedActionOutput>,
        ) -> LockedOutcome,
    ) -> Result<LockedOutcome, LedgerCommittedActionError<CommittedActionError>> {
        let (transaction, validation) = self
            .prepare_mutation_with_recheck(
                MUTATING_VERB_CONTENTION_TOLERANCE,
                CheckpointPolicy::BestEffort,
                decision_still_current,
                |replay, _| {
                    let graph = OnceCell::new();
                    let state = ReplayedLedgerState::new(replay, &graph);
                    PreparedCommittedActionValidation::prepare(
                        validate(state),
                        &state,
                        &self.paths.directory,
                        coordination_run_id,
                    )
                },
            )
            .map_err(LedgerTransactionError::from)
            .map_err(LedgerCommittedActionError::Transaction)?;
        self.conclude(transaction, |transaction| {
            let mut session_mapping_publication = SessionIdentityMappingPublication::Published;
            let (operations, action) = match validation {
                PreparedCommittedActionValidation::Append { operations, action } => {
                    (operations, action)
                },
                PreparedCommittedActionValidation::AlreadySatisfied(action) => {
                    transaction
                        .publish_if_rebuild_required(&self.paths)
                        .map_err(LedgerTransactionError::LedgerUnreadable)
                        .map_err(LedgerCommittedActionError::Transaction)?;
                    let output =
                        commit_action(action).map_err(LedgerCommittedActionError::Action)?;
                    return Ok(consume_locked_outcome(
                        LedgerCommittedActionOutcome::AlreadySatisfied {
                            output,
                            session_mapping_publication:
                                SessionIdentityMappingPublication::LeftUnmapped,
                        },
                    ));
                },
                PreparedCommittedActionValidation::SelectSession {
                    reservation_id,
                    action,
                } => {
                    let selection = self
                        .commit_session_selection(
                            transaction,
                            worktree_id,
                            coordination_run_id,
                            reservation_id,
                        )
                        .map_err(LedgerCommittedActionError::Transaction)?;
                    let output =
                        commit_action(action).map_err(LedgerCommittedActionError::Action)?;
                    return Ok(consume_locked_outcome(selection.into_outcome(output)));
                },
                PreparedCommittedActionValidation::Reject(rejection) => {
                    transaction
                        .publish_if_rebuild_required(&self.paths)
                        .map_err(LedgerTransactionError::LedgerUnreadable)
                        .map_err(LedgerCommittedActionError::Transaction)?;
                    return Ok(consume_locked_outcome(
                        LedgerCommittedActionOutcome::Rejected(rejection),
                    ));
                },
            };
            for operation in operations.map_err(LedgerCommittedActionError::Transaction)? {
                let appended = transaction
                    .append(worktree_id, coordination_run_id, operation)
                    .map_err(LedgerCommittedActionError::Transaction)?;
                session_mapping_publication =
                    session_mapping_publication.merge(appended.session_mapping_publication);
            }
            let action_output = commit_action(action);
            transaction
                .publish(&self.paths)
                .map_err(LedgerTransactionError::LedgerUnreadable)
                .map_err(LedgerCommittedActionError::Transaction)?;
            let outcome = action_output.map_or_else(
                |error| Err(LedgerCommittedActionError::Action(error)),
                |output| {
                    Ok(LedgerCommittedActionOutcome::Appended {
                        output,
                        session_mapping_publication,
                    })
                },
            )?;
            Ok(consume_locked_outcome(outcome))
        })
    }

    /// Append reconciliation conclusions and run their repairs under one mutation lock.
    pub(crate) fn transact_reconciliation<
        Rejection,
        CommittedAction,
        CommittedActionOutput,
        CommittedActionError,
    >(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        validate: impl FnMut(
            ReplayedLedgerState<'_>,
        ) -> ReconciliationValidation<Rejection, CommittedAction>,
        commit_action: impl FnOnce(
            CommittedAction,
            &ReplayedLedgerState<'_>,
            &RecoverableReconciliationAppendFailures,
        ) -> Result<CommittedActionOutput, CommittedActionError>,
    ) -> Result<
        LedgerReconciliationOutcome<Rejection, CommittedActionOutput>,
        LedgerCommittedActionError<CommittedActionError>,
    > {
        self.transact_reconciliation_then(
            worktree_id,
            coordination_run_id,
            validate,
            commit_action,
            |output, _, _| Ok(output),
        )
    }

    /// Run ordered repairs under the lock and build the result after releasing it.
    pub(crate) fn transact_reconciliation_then<
        Rejection,
        CommittedAction,
        CommittedActionOutput,
        CommittedActionError,
        Output,
    >(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        validate: impl FnMut(
            ReplayedLedgerState<'_>,
        ) -> ReconciliationValidation<Rejection, CommittedAction>,
        commit_action: impl FnOnce(
            CommittedAction,
            &ReplayedLedgerState<'_>,
            &RecoverableReconciliationAppendFailures,
        ) -> Result<CommittedActionOutput, CommittedActionError>,
        finish: impl FnOnce(
            CommittedActionOutput,
            &ReplayedLedgerState<'_>,
            &RecoverableReconciliationAppendFailures,
        ) -> Result<Output, CommittedActionError>,
    ) -> Result<
        LedgerReconciliationOutcome<Rejection, Output>,
        LedgerCommittedActionError<CommittedActionError>,
    > {
        self.transact_with_rechecked_reconciliation(
            worktree_id,
            coordination_run_id,
            validate,
            || true,
            commit_action,
            finish,
        )
    }

    /// Check the inputs outside the journal again under the lock before applying repairs.
    pub(crate) fn transact_with_rechecked_reconciliation<
        Rejection,
        CommittedAction,
        CommittedActionOutput,
        CommittedActionError,
        Output,
    >(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        mut validate: impl FnMut(
            ReplayedLedgerState<'_>,
        ) -> ReconciliationValidation<Rejection, CommittedAction>,
        decision_still_current: impl Fn() -> bool,
        commit_action: impl FnOnce(
            CommittedAction,
            &ReplayedLedgerState<'_>,
            &RecoverableReconciliationAppendFailures,
        ) -> Result<CommittedActionOutput, CommittedActionError>,
        finish: impl FnOnce(
            CommittedActionOutput,
            &ReplayedLedgerState<'_>,
            &RecoverableReconciliationAppendFailures,
        ) -> Result<Output, CommittedActionError>,
    ) -> Result<
        LedgerReconciliationOutcome<Rejection, Output>,
        LedgerCommittedActionError<CommittedActionError>,
    > {
        let (transaction, validation) = self
            .prepare_mutation_with_recheck(
                MUTATING_VERB_CONTENTION_TOLERANCE,
                CheckpointPolicy::BestEffort,
                decision_still_current,
                |replay, repository| {
                    PreparedReconciliationValidation::prepare(
                        validate(ReplayedLedgerState::new(replay, &OnceCell::new())),
                        replay,
                        &JournalActor {
                            repository,
                            worktree: worktree_id,
                            run: coordination_run_id,
                        },
                        &self.paths.directory,
                    )
                },
            )
            .map_err(LedgerTransactionError::from)
            .map_err(LedgerCommittedActionError::Transaction)?;
        self.conclude_then(
            transaction,
            |transaction| match validation {
                PreparedReconciliationValidation::Apply {
                    batch,
                    recoverable_operations,
                    action,
                } => {
                    let (batch_publication, head_maintenance) = transaction
                        .append_prepared_reconciliation(
                            *batch.map_err(LedgerCommittedActionError::Transaction)?,
                        )
                        .map_err(LedgerCommittedActionError::Transaction)?;
                    let (recoverable_publication, mut recoverable_failures) = transaction
                        .append_recoverable_operations(
                            worktree_id,
                            coordination_run_id,
                            recoverable_operations,
                        )
                        .map_err(LedgerCommittedActionError::Transaction)?;
                    recoverable_failures.head_maintenance = head_maintenance;
                    let session_mapping_publication =
                        batch_publication.merge(recoverable_publication);
                    let ordering_graph = OnceCell::new();
                    let committed_state =
                        ReplayedLedgerState::new(&transaction.replay, &ordering_graph);
                    let action_output =
                        commit_action(action, &committed_state, &recoverable_failures);
                    transaction
                        .publish(&self.paths)
                        .map_err(LedgerTransactionError::LedgerUnreadable)
                        .map_err(LedgerCommittedActionError::Transaction)?;
                    action_output.map_or_else(
                        |error| Err(LedgerCommittedActionError::Action(error)),
                        |output| {
                            Ok(LedgerReconciliationOutcome::Appended {
                                output: (output, recoverable_failures),
                                session_mapping_publication,
                            })
                        },
                    )
                },
                PreparedReconciliationValidation::Reject(rejection) => {
                    transaction
                        .publish_if_rebuild_required(&self.paths)
                        .map_err(LedgerTransactionError::LedgerUnreadable)
                        .map_err(LedgerCommittedActionError::Transaction)?;
                    Ok(LedgerReconciliationOutcome::Rejected(rejection))
                },
            },
            |outcome, state| match outcome? {
                LedgerReconciliationOutcome::Appended {
                    output: (output, failures),
                    session_mapping_publication,
                } => {
                    let output = finish(output, &state, &failures)
                        .map_err(LedgerCommittedActionError::Action)?;
                    Ok(LedgerReconciliationOutcome::Appended {
                        output,
                        session_mapping_publication,
                    })
                },
                LedgerReconciliationOutcome::Rejected(rejection) => {
                    Ok(LedgerReconciliationOutcome::Rejected(rejection))
                },
            },
        )
    }
    /// Remove and rebuild only the disposable projection from journal truth.
    ///
    /// Also removes the replay checkpoint, so the journal replays from byte 0, and the journal
    /// compaction refusal, so the next transaction past the threshold compacts again.
    pub(crate) fn repair_projection(repository_root: &Path) -> Result<(), LedgerError> {
        let ledger = Self::locate(repository_root)?;
        ledger.require_existing()?;
        let repo_instance_id = ledger.repository_identity()?;
        let (lock, (), prepared) = preparation::prepare_with_lock(
            &ledger.paths.lock,
            MUTATING_VERB_CONTENTION_TOLERANCE,
            (),
            |()| {
                let (replay, source, length) =
                    Journal::replay_read_only_with_source(&ledger.paths.journal)?;
                identity::validate_journal_repository(
                    &ledger.paths.journal,
                    repo_instance_id,
                    &replay,
                )?;
                Ok::<_, LedgerError>((
                    JournalPreparation {
                        replay,
                        source,
                        repo_instance_id,
                    },
                    length,
                ))
            },
            |(), (prepared, length)| {
                let metadata = fs::metadata(&ledger.paths.journal).map_err(LedgerError::io_at(
                    "inspect the journal",
                    &ledger.paths.journal,
                ))?;
                Ok(prepared
                    .source
                    .status(&metadata, prepared.replay.end_offset)
                    == JournalReplaySourceStatus::Current
                    && metadata.len() == *length)
            },
        )?;
        let (prepared, _) = prepared;
        replay_checkpoint::remove(&ledger.paths.replay_checkpoint).map_err(LedgerError::io_at(
            "remove the replay checkpoint",
            &ledger.paths.replay_checkpoint,
        ))?;
        compaction::remove_refusal(&ledger.paths.compaction_refusal).map_err(
            LedgerError::io_at(
                "remove the compaction refusal marker",
                &ledger.paths.compaction_refusal,
            ),
        )?;
        let result = Projection::from_replay(repo_instance_id, &prepared.replay)
            .publish(&ledger.paths.directory, &ledger.paths.projection)
            .map_err(LedgerError::from);
        std::mem::drop(lock);
        result
    }

    /// Append the retirement of the first live cycle-closing edge, preserving all other facts.
    pub(crate) fn repair_ordering_cycle(
        repository_root: &Path,
    ) -> Result<OrderingCycleRepair, LedgerTransactionError> {
        let ledger = Self::locate(repository_root)?;
        ledger.require_existing()?;
        let context = WorktreeContext::discover(repository_root)?;
        let identity = identity::resolve_identity(&context)?;
        ordering_repair::repair(
            &ledger.paths,
            JournalActor {
                repository: ledger.repository_identity()?,
                worktree:   identity.worktree_id,
                run:        identity.coordination_run_id,
            },
        )
    }

    /// Discard journal truth only after the caller has confirmed pending orders were reviewed.
    pub(crate) fn reinitialize_after_review(
        repository_root: &Path,
    ) -> Result<LedgerReinitialization, LedgerError> {
        let ledger = Self::locate(repository_root)?;
        if !ledger.paths.directory.is_dir() || !ledger.paths.repo_instance_id.is_file() {
            return Err(LedgerError::NotInitialized(ledger.paths.directory));
        }
        let gate_policy = GateTargetPolicy::read(&ledger.paths.repository_root)?;
        let repo_instance_id = ledger.repository_identity()?;
        let (lock, (), (_, result)) = preparation::prepare_with_lock(
            &ledger.paths.lock,
            MUTATING_VERB_CONTENTION_TOLERANCE,
            (),
            |()| {
                let before = fs::metadata(&ledger.paths.journal).ok();
                let journal_bytes = match fs::read(&ledger.paths.journal) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
                    Err(error) => {
                        return Err(LedgerError::io(
                            "read the journal before reinitialization",
                            &ledger.paths.journal,
                            error,
                        ));
                    },
                };
                let discarded_bytes = u64::try_from(journal_bytes.len()).map_err(|_| {
                    LedgerError::JournalSizeUnrepresentable(ledger.paths.journal.clone())
                })?;
                let discarded_complete_records =
                    u64::try_from(journal_bytes.split(|byte| *byte == b'\n').count() - 1).map_err(
                        |_| LedgerError::JournalSizeUnrepresentable(ledger.paths.journal.clone()),
                    )?;
                Ok((
                    before,
                    LedgerReinitialization {
                        discarded_bytes,
                        discarded_complete_records,
                    },
                ))
            },
            |(), (before, _)| {
                let after = fs::metadata(&ledger.paths.journal).ok();
                let stamp = |metadata: &Metadata| {
                    (
                        metadata.dev(),
                        metadata.ino(),
                        metadata.len(),
                        metadata.mtime(),
                        metadata.mtime_nsec(),
                    )
                };
                Ok(before.as_ref().map(stamp) == after.as_ref().map(stamp))
            },
        )?;
        replay_checkpoint::remove(&ledger.paths.replay_checkpoint).map_err(LedgerError::io_at(
            "remove the replay checkpoint",
            &ledger.paths.replay_checkpoint,
        ))?;
        ledger.replace_with_empty_journal()?;
        let replay = JournalReplay::empty();
        gate_policy.publish_projection(
            &ledger.paths,
            repo_instance_id,
            (&replay).into(),
            replay
                .reservations
                .as_ref()
                .map(RetainedReservationSet::checkpoint),
        )?;
        fs::File::open(&ledger.paths.directory)
            .and_then(|directory| directory.sync_all())
            .map_err(LedgerError::io_at(
                "sync the ledger directory",
                &ledger.paths.directory,
            ))?;
        std::mem::drop(lock);
        Ok(result)
    }

    /// Replace the journal with an empty one and remove the counts of the discarded journal.
    fn replace_with_empty_journal(&self) -> Result<(), LedgerError> {
        let empty_path = self
            .paths
            .directory
            .join(JOURNAL_REINITIALIZATION_TEMPORARY_FILE_NAME);
        let empty = fs::File::create(&empty_path)
            .map_err(LedgerError::io_at(CREATE_REPLACEMENT_JOURNAL, &empty_path))?;
        empty
            .sync_all()
            .map_err(LedgerError::io_at(SYNC_REPLACEMENT_JOURNAL, &empty_path))?;
        // If only this lock call fails, the replacement continues without the lock. An old
        // compaction can then store its counts after `remove_operations`. The result is a wrong
        // diagnostic file that no command reads.
        let operations_lock = self.lock_operations();
        self.remove_operations();
        fs::rename(empty_path, &self.paths.journal)
            .map_err(LedgerError::io_at(REPLACE_JOURNAL, &self.paths.journal))?;
        std::mem::drop(operations_lock);
        Ok(())
    }

    fn locate(repository_root: &Path) -> Result<Self, LedgerError> {
        let snapshot = git::RepositorySnapshot::discover(repository_root)?;
        Ok(Self::at_common_git_directory(
            snapshot.common_directory(),
            snapshot.repository_root(),
        ))
    }

    fn at_common_git_directory(common_git_directory: &Path, repository_root: &Path) -> Self {
        let directory = common_git_directory.join(LEDGER_DIRECTORY_NAME);
        slow_call::remember_directory(&directory);
        let compaction_threshold_bytes = JOURNAL_COMPACTION_THRESHOLD_BYTES;
        #[cfg(test)]
        let compaction_threshold_bytes = TEST_COMPACTION_THRESHOLD_BYTES
            .get()
            .unwrap_or(compaction_threshold_bytes);
        Self {
            paths: LedgerPaths {
                compaction_refusal: directory.join(JOURNAL_COMPACTION_REFUSAL_FILE_NAME),
                journal: directory.join(JOURNAL_FILE_NAME),
                lock: directory.join(LOCK_FILE_NAME),
                projection: directory.join(PROJECTION_FILE_NAME),
                replay_checkpoint: directory.join(REPLAY_CHECKPOINT_FILE_NAME),
                repo_instance_id: directory.join(REPO_INSTANCE_ID_FILE_NAME),
                repository_root: repository_root.to_path_buf(),
                directory,
            },
            compaction_threshold_bytes,
            automatic_compaction: EngineAnswerOccasion::current().into(),
            first_load: FirstLoad::Complete,
            replay_retention: ReplayRetention::PerRead,
        }
    }

    pub(super) fn require_existing(&self) -> Result<(), LedgerError> {
        if !self.paths.directory.is_dir()
            || !self.paths.journal.is_file()
            || !self.paths.repo_instance_id.is_file()
        {
            return Err(LedgerError::NotInitialized(self.paths.directory.clone()));
        }
        Ok(())
    }

    /// [`Self::transact`], waiting at most `contention_tolerance` for the mutation lock.
    fn transact_tolerating<Rejection, Event>(
        &self,
        contention_tolerance: Duration,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        mut validate: impl FnMut(ReplayedLedgerState<'_>) -> TransactionValidation<Rejection>,
        check_operation: impl FnOnce(&JournalOperation) -> Result<(), LedgerError>,
        after_append: impl FnOnce(JournalEvent) -> Event,
    ) -> Result<LedgerTransactionOutcome<Rejection, Event>, LedgerTransactionError> {
        let (transaction, validation) = self
            .prepare_mutation(contention_tolerance, |state| match validate(state) {
                TransactionValidation::Append(operation) => PreparedTransactionValidation::Append(
                    CycleFreeSessionOperation::prepare_sequence(
                        &state,
                        &self.paths.directory,
                        coordination_run_id,
                        vec![*operation],
                    )
                    .map(|mut operations| Box::new(operations.remove(0))),
                ),
                TransactionValidation::AppendChecked(operation) => {
                    PreparedTransactionValidation::Append(Ok(Box::new(
                        CycleFreeSessionOperation::prepare(
                            &self.paths.directory,
                            coordination_run_id,
                            *operation,
                        ),
                    )))
                },
                TransactionValidation::Reject(rejection) => {
                    PreparedTransactionValidation::Reject(rejection)
                },
            })
            .map_err(LedgerTransactionError::from_ledger_error)?;
        self.conclude(transaction, |transaction| match validation {
            PreparedTransactionValidation::Append(operation) => {
                let prepared = *operation?;
                check_operation(prepared.operation.operation())?;
                let journal_append =
                    transaction.append(worktree_id, coordination_run_id, prepared)?;
                transaction
                    .publish(&self.paths)
                    .map_err(LedgerTransactionError::LedgerUnreadable)?;
                Ok(LedgerTransactionOutcome::Appended {
                    event:                       after_append(journal_append.event),
                    session_mapping_publication: journal_append.session_mapping_publication,
                })
            },
            PreparedTransactionValidation::Reject(rejection) => {
                transaction
                    .publish_if_rebuild_required(&self.paths)
                    .map_err(LedgerTransactionError::LedgerUnreadable)?;
                Ok(LedgerTransactionOutcome::Rejected(rejection))
            },
        })
    }

    /// Run `body` in `transaction`, release the mutation lock, and check for due compaction.
    fn conclude<Concluded>(
        &self,
        transaction: LedgerTransaction,
        body: impl FnOnce(&mut LedgerTransaction) -> Concluded,
    ) -> Concluded {
        self.conclude_then(transaction, body, |concluded, _| concluded)
    }

    fn conclude_then<Concluded, Output>(
        &self,
        mut transaction: LedgerTransaction,
        body: impl FnOnce(&mut LedgerTransaction) -> Concluded,
        finish: impl FnOnce(Concluded, ReplayedLedgerState<'_>) -> Output,
    ) -> Output {
        let _validation = GateStep::Validation.enter();
        let conclusion = RECORD_WORK.conclude_us.start();
        let concluded = body(&mut transaction);
        let LedgerTransaction {
            _lock: lock,
            replay,
            journal_source,
            repo_instance_id,
            retired_replays,
            ..
        } = transaction;
        std::mem::drop(lock);
        std::mem::drop(retired_replays);
        let output = finish(
            concluded,
            ReplayedLedgerState::new(&replay, &OnceCell::new()),
        );
        drop(conclusion);
        let compaction = RECORD_WORK.compaction_us.start();
        if matches!(
            self.automatic_compaction,
            AutomaticCompaction::AfterTransaction
        ) && let Some(due_compaction) = self.due_compaction(&replay)
        {
            // The compaction replays the journal, so do not keep a second replay in memory.
            std::mem::drop(replay);
            self.compact_due(due_compaction);
            return output;
        }
        drop(compaction);
        self.retain_preparation(RetainedPreparation::Complete(JournalPreparation {
            replay,
            source: journal_source,
            repo_instance_id,
        }));
        output
    }

    /// Prepare optimistically against journal truth, retaining new tails across retries.
    /// Sustained contention falls back to preparing while holding the mutation lock.
    /// Validators must not acquire the mutation lock themselves.
    fn prepare_mutation<Decision>(
        &self,
        contention_tolerance: Duration,
        mut validate: impl FnMut(ReplayedLedgerState<'_>) -> Decision,
    ) -> Result<(LedgerTransaction, Decision), LedgerError> {
        self.prepare_mutation_from_replay(
            contention_tolerance,
            CheckpointPolicy::BestEffort,
            |replay, _| validate(ReplayedLedgerState::new(replay, &OnceCell::new())),
        )
    }

    fn prepare_mutation_from_replay<Decision>(
        &self,
        contention_tolerance: Duration,
        policy: CheckpointPolicy,
        validate: impl FnMut(&JournalReplay, RepoInstanceId) -> Decision,
    ) -> Result<(LedgerTransaction, Decision), LedgerError> {
        self.prepare_mutation_with_recheck(contention_tolerance, policy, || true, validate)
    }

    fn prepare_mutation_with_recheck<Decision>(
        &self,
        contention_tolerance: Duration,
        policy: CheckpointPolicy,
        decision_still_current: impl Fn() -> bool,
        mut validate: impl FnMut(&JournalReplay, RepoInstanceId) -> Decision,
    ) -> Result<(LedgerTransaction, Decision), LedgerError> {
        self.require_existing()?;
        let repo_instance_id = self.repository_identity()?;
        let gate_policy = GateTargetPolicy::read(&self.paths.repository_root)?;
        let _validation = GateStep::Validation.enter();
        let journal_preparation = retry_concurrent_projection_publication(|| {
            self.take_or_prepare_journal(repo_instance_id, policy)
        })?;
        let journal = Journal::open_existing(&self.paths.journal)?;
        let reason = Cell::new(PassReason::current());
        let (lock, journal_preparation, (_, decision)) = preparation::prepare_with_lock(
            &self.paths.lock,
            contention_tolerance,
            journal_preparation,
            |preparation| {
                retry_concurrent_projection_publication(|| {
                    self.refresh_preparation(repo_instance_id, preparation, policy)
                })?;
                loop {
                    retry_concurrent_projection_publication(|| {
                        self.load_requested_history(repo_instance_id, preparation, policy)
                    })?;
                    let mappings = SessionMappingVersion::read(&self.paths.directory)?;
                    // `validate` can run Git, so a projection retry must not repeat it.
                    // Call `validate` again if `history_request()` requests missing history
                    // or if `decision_still_current` returns false.
                    let decision = {
                        let _reason = reason.get().enter();
                        let _validator = RECORD_WORK.validator_us.start();
                        validate(&preparation.replay, repo_instance_id)
                    };
                    if preparation.replay.history_request() == HistoryRequest::Satisfied {
                        return Ok::<_, LedgerError>((mappings, decision));
                    }
                    // MissingHistory wins because still_current runs only after
                    // HistoryRequest::Satisfied.
                    reason.set(PassReason::MissingHistory);
                }
            },
            |preparation, (mappings, _)| {
                let metadata = fs::metadata(&self.paths.journal).map_err(LedgerError::io_at(
                    "inspect the journal",
                    &self.paths.journal,
                ))?;
                if preparation
                    .source
                    .status(&metadata, preparation.replay.end_offset)
                    != JournalReplaySourceStatus::Current
                {
                    reason.set(PassReason::LostRace);
                    return Ok(false);
                }
                let generation = preparation.replay.generation;
                journal.advance_repairing_tail(&mut preparation.replay)?;
                if preparation.replay.generation != generation
                    || *mappings != SessionMappingVersion::read(&self.paths.directory)?
                {
                    reason.set(PassReason::LostRace);
                    return Ok(false);
                }
                let current = decision_still_current();
                if !current {
                    reason.set(PassReason::FileDecision);
                }
                Ok(current)
            },
        )?;
        let mut replay = journal_preparation.replay;
        // Locked preparation also repairs an incomplete tail before publication.
        journal.advance_repairing_tail(&mut replay)?;
        let projection_synchronization =
            projection::read_validated(&self.paths.projection, repo_instance_id, &replay)?;
        Ok((
            LedgerTransaction {
                _lock: lock,
                journal,
                journal_source: journal_preparation.source,
                journal_initialization: InitializationState::Existing,
                ledger_directory: self.paths.directory.clone(),
                repository_root: self.paths.repository_root.clone(),
                gate_policy,
                projection_synchronization,
                replay,
                repo_instance_id,
                retired_replays: Vec::new(),
            },
            decision,
        ))
    }

    /// Make one read, or take the replay that this handle keeps. The caller retries
    /// `LedgerError::JournalReplaced`.
    fn take_or_prepare_journal(
        &self,
        repo_instance_id: RepoInstanceId,
        policy: CheckpointPolicy,
    ) -> Result<JournalPreparation, LedgerError> {
        match self.take_retained_preparation() {
            Some(RetainedPreparation::Complete(preparation)) => Ok(preparation),
            Some(RetainedPreparation::Deferred(preparation)) => {
                self.complete_deferred(repo_instance_id, preparation)
            },
            None => self.prepare_first_journal(repo_instance_id, policy),
        }
    }

    /// Free the replay that this handle keeps for its next transaction.
    ///
    /// Call this before another handle loads the ledger, so that two copies are not in memory.
    pub(crate) fn discard_retained_replay(&self) { drop(self.take_retained_preparation()); }

    fn take_retained_preparation(&self) -> Option<RetainedPreparation> {
        match &self.replay_retention {
            ReplayRetention::PerRead => None,
            ReplayRetention::AcrossReads(retained) => retained
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        }
    }

    fn retain_preparation(&self, preparation: RetainedPreparation) {
        if let ReplayRetention::AcrossReads(retained) = &self.replay_retention {
            *retained.lock().unwrap_or_else(PoisonError::into_inner) = Some(preparation);
        }
    }

    /// Reuse the `JournalReplay` only if the journal still has the same prefix through
    /// `end_offset`.
    fn refresh_preparation(
        &self,
        repo_instance_id: RepoInstanceId,
        preparation: &mut JournalPreparation,
        policy: CheckpointPolicy,
    ) -> Result<(), LedgerError> {
        let _step = GateStep::JournalReplay.enter();
        if preparation.repo_instance_id == repo_instance_id
            && Journal::advance_read_only_tail(
                &self.paths.journal,
                &mut preparation.replay,
                &preparation.source,
            )? == JournalReplaySourceStatus::Current
            && preparation.source.status(
                &fs::metadata(&self.paths.journal).map_err(LedgerError::io_at(
                    "inspect the journal",
                    &self.paths.journal,
                ))?,
                preparation.replay.end_offset,
            ) == JournalReplaySourceStatus::Current
        {
            identity::validate_journal_repository(
                &self.paths.journal,
                repo_instance_id,
                &preparation.replay,
            )?;
        } else {
            *preparation = self.prepare_first_journal(repo_instance_id, policy)?;
        }
        Ok(())
    }

    /// Load each fact that a reader asked for and the replay does not hold.
    ///
    /// Each pass loads more history than the previous pass, or the complete state.
    fn load_requested_history(
        &self,
        repo_instance_id: RepoInstanceId,
        preparation: &mut JournalPreparation,
        policy: CheckpointPolicy,
    ) -> Result<(), LedgerError> {
        loop {
            *preparation = match preparation.replay.history_request() {
                HistoryRequest::Satisfied => return Ok(()),
                HistoryRequest::Worktrees(worktrees) => {
                    self.prepare_drift_journal(repo_instance_id, &worktrees, policy)?
                },
                HistoryRequest::Complete => self.prepare_journal(repo_instance_id, policy)?,
            };
        }
    }

    fn prepare_first_journal(
        &self,
        repo_instance_id: RepoInstanceId,
        policy: CheckpointPolicy,
    ) -> Result<JournalPreparation, LedgerError> {
        match &self.first_load {
            FirstLoad::Complete => self.prepare_journal(repo_instance_id, policy),
            FirstLoad::Drift(worktrees) => {
                self.prepare_drift_journal(repo_instance_id, worktrees, policy)
            },
        }
    }

    /// Read the live state and the settled history of `worktrees`. Without a usable checkpoint,
    /// read the complete state. This is one read. The caller retries
    /// `LedgerError::JournalReplaced`.
    fn prepare_drift_journal(
        &self,
        repo_instance_id: RepoInstanceId,
        worktrees: &BTreeSet<WorktreeId>,
        policy: CheckpointPolicy,
    ) -> Result<JournalPreparation, LedgerError> {
        let step = GateStep::JournalReplay.enter();
        let checkpoint = ReplayCheckpoint::new(&self.paths.replay_checkpoint, repo_instance_id);
        let Some((replay, source)) = checkpoint.replay_for_drift(&self.paths.journal, worktrees)?
        else {
            drop(step);
            return self.prepare_journal(repo_instance_id, policy);
        };
        self.validate_replay_source(&source, replay.end_offset)?;
        identity::validate_journal_repository(&self.paths.journal, repo_instance_id, &replay)?;
        Ok(JournalPreparation {
            replay,
            source,
            repo_instance_id,
        })
    }

    /// Store a checkpoint that this program can use, unless one is there already.
    ///
    /// A repository that never records its engine version calls this for each command and hook.
    pub(super) fn prepare_engine_checkpoint(&self) -> Result<(), LedgerError> {
        if !self.has_usable_checkpoint()? {
            let repo_instance_id = self.repository_identity()?;
            retry_concurrent_projection_publication(|| {
                self.prepare_journal(repo_instance_id, CheckpointPolicy::Required)
            })?;
        }
        Ok(())
    }

    /// Whether the checkpoint describes the journal for this program.
    pub(super) fn has_usable_checkpoint(&self) -> Result<bool, LedgerError> {
        let checkpoint =
            ReplayCheckpoint::new(&self.paths.replay_checkpoint, self.repository_identity()?);
        Ok(checkpoint.describes_journal(&self.paths.journal)?)
    }

    /// Make one read of the complete state. The caller retries `LedgerError::JournalReplaced`.
    fn prepare_journal(
        &self,
        repo_instance_id: RepoInstanceId,
        policy: CheckpointPolicy,
    ) -> Result<JournalPreparation, LedgerError> {
        let _step = GateStep::JournalReplay.enter();
        let checkpoint = ReplayCheckpoint::new(&self.paths.replay_checkpoint, repo_instance_id);
        let checkpoint = match self.automatic_compaction {
            AutomaticCompaction::AfterTransaction => checkpoint.for_ordinary_command(),
            AutomaticCompaction::Deferred => checkpoint,
        };
        let (replay, source) = checkpoint.replay_with_policy(&self.paths.journal, policy)?;
        self.validate_replay_source(&source, replay.end_offset)?;
        identity::validate_journal_repository(&self.paths.journal, repo_instance_id, &replay)?;
        Ok(JournalPreparation {
            replay,
            source,
            repo_instance_id,
        })
    }

    fn begin_initialization(&self) -> Result<LedgerTransaction, LedgerError> {
        let gate_policy = GateTargetPolicy::read(&self.paths.repository_root)?;
        let lock = MutationLock::acquire(&self.paths.lock, MUTATING_VERB_CONTENTION_TOLERANCE)?;
        let repo_instance_id =
            identity::read_or_create_repo_instance_id(&self.paths.repo_instance_id)?;
        let (journal, journal_initialization) = Journal::open_or_create(&self.paths.journal)?;
        if journal_initialization == InitializationState::Existing {
            std::mem::drop(lock);
            return self
                .prepare_mutation_from_replay(
                    MUTATING_VERB_CONTENTION_TOLERANCE,
                    CheckpointPolicy::Required,
                    |_, _| (),
                )
                .map(|(transaction, ())| transaction);
        }
        Ok(LedgerTransaction {
            _lock: lock,
            journal,
            journal_source: JournalReplaySource::open(&self.paths.journal)?,
            journal_initialization,
            ledger_directory: self.paths.directory.clone(),
            repository_root: self.paths.repository_root.clone(),
            gate_policy,
            projection_synchronization: ProjectionSynchronization::RebuildRequired,
            replay: JournalReplay::empty(),
            repo_instance_id,
            retired_replays: Vec::new(),
        })
    }
}

impl LedgerTransaction {
    fn replayed_state<'transaction>(
        &'transaction self,
        ordering_graph: &'transaction OnceCell<Result<OrderingGraph, EdgeReplayError>>,
    ) -> ReplayedLedgerState<'transaction> {
        ReplayedLedgerState::new(&self.replay, ordering_graph)
    }

    /// Repair the refs of earlier ends. An append comes before each deletion of a retention ref.
    fn keep_commits_of_earlier_ends(&self, appended: AppendedRecords) -> Result<(), LedgerError> {
        self.replay
            .reservations
            .as_ref()
            .map_or(Ok(()), |reservations| {
                git::keep_commits_of_earlier_ends(
                    &self.repository_root,
                    &self.ledger_directory.join(EARLIER_ENDS_CHECK_FILE_NAME),
                    reservations,
                    appended,
                )
            })
    }

    fn append_prepared_reconciliation(
        &mut self,
        batch: PreparedReconciliationAppend,
    ) -> Result<(SessionIdentityMappingPublication, RetentionMaintenance), LedgerTransactionError>
    {
        let (reservations_after, appended) = match &batch.replay {
            ReplayAfterAppend::Unchanged => (&self.replay.reservations, AppendedRecords::Absent),
            ReplayAfterAppend::Extended(extended) => {
                (&extended.reservations, AppendedRecords::Present)
            },
        };
        self.keep_commits_of_earlier_ends(appended)?;
        let retire = match (&self.replay.reservations, reservations_after) {
            (Ok(before), Ok(after)) => {
                git::RetireHeads::prepare(&self.repository_root, before, after)?
            },
            (Ok(_), Err(_)) => {
                git::protect_batch_heads(&self.repository_root, &batch.unreplayed_events)?;
                git::RetireHeads::default()
            },
            (Err(_), _) => git::RetireHeads::default(),
        };
        let append = self
            .journal
            .append_prepared(&batch.records)
            .map_err(journal_append_transaction_error)?;
        if let ReplayAfterAppend::Extended(extended) = batch.replay {
            self.retired_replays
                .push(std::mem::replace(&mut self.replay, *extended));
        }
        let publication = batch
            .session_mapping
            .publish_after_append(&self.ledger_directory, append);
        Ok((publication, retire.finish(&self.repository_root)))
    }

    fn admit(
        &self,
        prepared: PreparedOperationSessionChange,
    ) -> Result<CycleFreeSessionOperation, LedgerTransactionError> {
        let ordering_graph = OnceCell::new();
        let state = self.replayed_state(&ordering_graph);
        let operation =
            CycleFreeOrderingOperation::check(&state, prepared.operation).map_err(|error| {
                ordering_declaration_transaction_error(&self.ledger_directory, error)
            })?;
        Ok(CycleFreeSessionOperation {
            operation,
            publication: prepared.publication,
        })
    }

    fn append(
        &mut self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        prepared: CycleFreeSessionOperation,
    ) -> Result<JournalAppend, LedgerTransactionError> {
        let CycleFreeSessionOperation {
            operation,
            publication,
        } = prepared;
        let next_generation =
            next_projection_generation(self.replay.generation, &self.ledger_directory)
                .map_err(LedgerTransactionError::LedgerUnreadable)?;
        let event = JournalEvent::for_operation(
            JournalActor {
                repository: self.repo_instance_id,
                worktree:   worktree_id,
                run:        coordination_run_id,
            },
            next_generation,
            operation.into_operation(),
        );
        let records = PreparedJournalAppend::encode(
            std::slice::from_ref(&event),
            &self.ledger_directory.join(JOURNAL_FILE_NAME),
        )
        .map_err(journal_append_transaction_error)?;
        git::protect_claim(&self.repository_root, &event.operation)?;
        self.keep_commits_of_earlier_ends(AppendedRecords::Present)?;
        let retire = match &self.replay.reservations {
            Ok(reservations) => git::RetireHeads::prepare_operation(
                &self.repository_root,
                &event.operation,
                reservations,
            )?,
            Err(_) => git::RetireHeads::default(),
        };
        let kept_work = match &event.operation {
            JournalOperation::Release {
                reservation_id,
                release,
            } => release.known_kept_tip().map(|tip| (*reservation_id, tip)),
            _ => None,
        };
        if let Some((reservation_id, tip)) = kept_work {
            git::write_kept_work_ref(&self.repository_root, reservation_id, tip)
                .map_err(|error| {
                    LedgerError::reference(
                        "write the kept-work reference",
                        &self.repository_root,
                        git::kept_work_ref_name(reservation_id),
                        error,
                    )
                })
                .map_err(LedgerTransactionError::LedgerUnreadable)?;
        }
        let append = match self.journal.append_prepared(&records) {
            Ok(append) => append,
            Err(error) => {
                if let JournalAppendError::Open(append) = error {
                    if let Some((reservation_id, tip)) = kept_work
                        && let Err(source) =
                            git::delete_kept_work_ref(&self.repository_root, reservation_id, tip)
                    {
                        let cleanup = LedgerError::reference(
                            "remove the kept-work reference",
                            &self.repository_root,
                            git::kept_work_ref_name(reservation_id),
                            source,
                        );
                        return Err(LedgerTransactionError::LedgerUnreadable(
                            LedgerError::KeptWorkCleanup {
                                append:  Box::new(append),
                                cleanup: Box::new(cleanup),
                            },
                        ));
                    }
                    return Err(LedgerTransactionError::LedgerUnreadable(append));
                }
                return Err(journal_append_transaction_error(error));
            },
        };
        self.journal
            .advance_repairing_tail(&mut self.replay)
            .map_err(LedgerError::from)
            .map_err(LedgerTransactionError::LedgerUnreadable)?;
        let session_mapping_publication =
            publication.publish_after_append(&self.ledger_directory, append);
        retire.finish_operation(&self.repository_root);
        Ok(JournalAppend {
            event,
            session_mapping_publication,
        })
    }

    /// Append marker imports individually, retaining failures for reconciliation's report.
    fn append_recoverable_operations(
        &mut self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        operations: Vec<PreparedOperationSessionChange>,
    ) -> Result<
        (
            SessionIdentityMappingPublication,
            RecoverableReconciliationAppendFailures,
        ),
        LedgerTransactionError,
    > {
        let mut publication = SessionIdentityMappingPublication::Published;
        let mut failures = RecoverableReconciliationAppendFailures {
            head_maintenance: RetentionMaintenance::Completed,
            operations:       Vec::new(),
        };
        for operation in operations {
            let retained_operation = operation.operation.clone();
            if let Ok(journal_append) = self
                .admit(operation)
                .and_then(|checked| self.append(worktree_id, coordination_run_id, checked))
            {
                publication = publication.merge(journal_append.session_mapping_publication);
            } else {
                self.recover_after_recoverable_append_failure()?;
                failures.operations.push(retained_operation);
            }
        }
        Ok((publication, failures))
    }

    fn recover_after_recoverable_append_failure(&mut self) -> Result<(), LedgerTransactionError> {
        self.journal
            .advance_repairing_tail(&mut self.replay)
            .map_err(LedgerError::from)
            .map_err(LedgerTransactionError::LedgerUnreadable)?;
        identity::validate_journal_repository(
            self.journal.path(),
            self.repo_instance_id,
            &self.replay,
        )
        .map_err(LedgerTransactionError::LedgerUnreadable)
    }

    fn publish(&self, paths: &LedgerPaths) -> Result<(), LedgerError> {
        let _step = GateStep::ProjectionPublication.enter();
        self.gate_policy.publish_projection(
            paths,
            self.repo_instance_id,
            (&self.replay).into(),
            self.replay
                .reservations
                .as_ref()
                .map(RetainedReservationSet::checkpoint),
        )
    }
}

/// Keep a proposed cycle separate from a failure to replay the journal.
fn ordering_declaration_transaction_error(
    directory: &Path,
    error: OrderingDeclarationError,
) -> LedgerTransactionError {
    match error {
        OrderingDeclarationError::Cycle { before, after, .. } => {
            LedgerTransactionError::ProposedOrderingCycle(before, after)
        },
        OrderingDeclarationError::Replay(error) => LedgerTransactionError::LedgerUnreadable(
            LedgerError::OrderingReplay(directory.join(JOURNAL_FILE_NAME), error),
        ),
    }
}

/// Repository policy resolved before the mutation lock is acquired.
enum GateTargetPolicy {
    Unconfigured,
    Enrolled(IntegrationTarget),
}

impl GateTargetPolicy {
    fn read(repository_root: &Path) -> Result<Self, LedgerError> {
        let worktree_context = WorktreeContext::discover(repository_root)?;
        let main_repository_root = if worktree_context.common_git_directory().file_name()
            == Some(std::ffi::OsStr::new(".git"))
        {
            worktree_context
                .common_git_directory()
                .parent()
                .unwrap_or(repository_root)
        } else {
            repository_root
        };
        let configuration = BerthConfig::read(&ConfigurationLookup::Own {
            repository_root: main_repository_root,
        })?;
        let Enrollment::Enrolled(configuration) = configuration else {
            return Ok(Self::Unconfigured);
        };
        let Ok(trunk) = configuration.repository_trunk() else {
            return Ok(Self::Unconfigured);
        };
        Ok(Self::Enrolled(trunk))
    }

    fn publish_projection(
        &self,
        paths: &LedgerPaths,
        repository: RepoInstanceId,
        position: ReplayPosition,
        reservations: Result<&ReservationFacts, &ReservationReplayError>,
    ) -> Result<(), LedgerError> {
        Projection::from_position(repository, position)
            .publish(&paths.directory, &paths.projection)?;
        let (Self::Enrolled(trunk), Ok(reservations)) = (self, reservations) else {
            return Ok(());
        };
        let ledger_directory = &paths.directory;
        let targets = reservations
            .iter()
            .filter(|reservation| {
                !matches!(
                    reservation.lifecycle(),
                    ReservationLifecycle::Released { .. }
                )
            })
            .filter_map(|reservation| match reservation.target() {
                RecordedTarget::Recorded { target, .. } if target != trunk => {
                    Some(target.reference().as_str().to_owned())
                },
                RecordedTarget::Recorded { .. } | RecordedTarget::Unrecorded => None,
            })
            .collect::<BTreeSet<_>>();
        let contents = targets
            .into_iter()
            .fold(String::new(), |mut contents, target| {
                contents.push_str(&target);
                contents.push('\n');
                contents
            });
        let path = ledger_directory.join(GATE_TARGETS_FILE_NAME);
        match fs::read_to_string(&path) {
            Ok(existing) if existing == contents => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound && contents.is_empty() => {
                return Ok(());
            },
            Ok(_) | Err(_) => {},
        }
        let temporary_path = ledger_directory.join(GATE_TARGETS_TEMPORARY_FILE_NAME);
        let mut temporary_file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary_path)
            .map_err(LedgerError::io_at(
                "open the temporary gate targets file",
                &temporary_path,
            ))?;
        temporary_file
            .write_all(contents.as_bytes())
            .map_err(LedgerError::io_at(
                "write the temporary gate targets file",
                &temporary_path,
            ))?;
        temporary_file.sync_all().map_err(LedgerError::io_at(
            "sync the temporary gate targets file",
            &temporary_path,
        ))?;
        fs::rename(temporary_path, &path)
            .map_err(LedgerError::io_at("replace the gate targets file", &path))?;
        fs::File::open(ledger_directory)
            .and_then(|directory| directory.sync_all())
            .map_err(LedgerError::io_at(
                "sync the ledger directory",
                ledger_directory,
            ))?;
        Ok(())
    }
}

impl LedgerTransaction {
    fn publish_if_rebuild_required(&self, paths: &LedgerPaths) -> Result<(), LedgerError> {
        match self.projection_synchronization {
            ProjectionSynchronization::Current => Ok(()),
            ProjectionSynchronization::RebuildRequired => self.publish(paths),
        }
    }
}

fn require_session_publication(
    publication: SessionIdentityMappingPublication,
) -> Result<(), LedgerError> {
    match publication {
        SessionIdentityMappingPublication::Unavailable { diagnostic } => {
            Err(LedgerError::SessionPublication(diagnostic))
        },
        _ => Ok(()),
    }
}

pub(super) fn journal_append_transaction_error(
    error: JournalAppendError,
) -> LedgerTransactionError {
    match error {
        JournalAppendError::RecordTooLarge {
            path,
            bytes,
            ceiling: RecordCeiling::Declared,
        } => {
            LedgerTransactionError::CorrectableInput(CorrectableTransactionInput::RecordTooLarge {
                path,
                bytes,
                maximum_bytes: MAXIMUM_JOURNAL_RECORD_BYTES,
            })
        },
        JournalAppendError::RecordTooLarge {
            path,
            bytes,
            ceiling: ceiling @ RecordCeiling::Derived,
        } => LedgerTransactionError::DerivedRecordTooLarge {
            path,
            bytes,
            maximum_bytes: ceiling.maximum_bytes(),
        },
        JournalAppendError::Open(error) | JournalAppendError::AfterOpen(error) => {
            LedgerTransactionError::LedgerUnreadable(error)
        },
        JournalAppendError::Serialization(path, error) => {
            LedgerTransactionError::LedgerUnreadable(LedgerError::JournalEncoding(path, error))
        },
    }
}

struct ScopedClaimAppend<Action> {
    operation:   JournalOperation,
    action:      Action,
    records:     PreparedJournalAppend,
    publication: PreparedSessionMappingPublication,
    gate_policy: GateTargetPolicy,
    mappings:    SessionMappingVersion,
    position:    ReplayPosition,
}

struct LedgerTransaction {
    retired_replays:            Vec<JournalReplay>,
    _lock:                      MutationLock,
    journal:                    Journal,
    journal_source:             JournalReplaySource,
    journal_initialization:     InitializationState,
    ledger_directory:           PathBuf,
    repository_root:            PathBuf,
    gate_policy:                GateTargetPolicy,
    projection_synchronization: ProjectionSynchronization,
    replay:                     JournalReplay,
    repo_instance_id:           RepoInstanceId,
}

struct JournalAppend {
    event:                       JournalEvent,
    session_mapping_publication: SessionIdentityMappingPublication,
}

pub(super) struct LedgerPaths {
    pub(super) compaction_refusal: PathBuf,
    pub(super) directory:          PathBuf,
    pub(super) journal:            PathBuf,
    pub(super) projection:         PathBuf,
    pub(super) replay_checkpoint:  PathBuf,
    pub(super) lock:               PathBuf,
    pub(super) repo_instance_id:   PathBuf,
    pub(super) repository_root:    PathBuf,
}

/// How long after its start a hook can wait while another process prepares the ledger.
fn saved_state_hook_wait() -> Duration {
    constants::shortened_by_environment(SAVED_STATE_HOOK_WAIT_ENVIRONMENT, SAVED_STATE_HOOK_WAIT)
}

/// A projection published after a lock-free journal read requires a fresh pair of reads, and a
/// journal that a compaction replaced requires a new replay.
///
/// `PROJECTION_READ_ATTEMPTS` limits the reads for `ProjectionError::CacheAhead`, because a
/// projection that stays ahead is a fault of the cache. `REPLACED_JOURNAL_READ_ATTEMPTS` limits the
/// reads for `LedgerError::JournalReplaced`, which shows only that another command completed its
/// work.
///
/// Only the entry points of `Ledger` retry. The functions that they call make one read each, so the
/// limits do not multiply.
fn retry_concurrent_projection_publication<Read>(
    mut read: impl FnMut() -> Result<Read, LedgerError>,
) -> Result<Read, LedgerError> {
    let mut projection_retries = 1..PROJECTION_READ_ATTEMPTS;
    let mut replacement_retries = 1..REPLACED_JOURNAL_READ_ATTEMPTS;
    loop {
        let result = read();
        let retries = match result {
            Err(LedgerError::Projection(ProjectionError::CacheAhead(_))) => &mut projection_retries,
            Err(LedgerError::JournalReplaced(_)) => &mut replacement_retries,
            _ => return result,
        };
        if retries.next().is_none() {
            return result;
        }
    }
}

pub(super) fn next_projection_generation(
    current_generation: ProjectionGeneration,
    directory: &Path,
) -> Result<ProjectionGeneration, LedgerError> {
    let current_generation: u64 = current_generation.into();
    current_generation
        .checked_add(1)
        .map(ProjectionGeneration::from)
        .ok_or_else(|| {
            LedgerError::ProjectionGenerationExhausted(directory.join(PROJECTION_FILE_NAME))
        })
}

#[cfg(test)]
thread_local! {
    static TEST_COMPACTION_THRESHOLD_BYTES: std::cell::Cell<Option<u64>> = const {
        std::cell::Cell::new(None)
    };
}

#[cfg(test)]
impl Ledger {
    pub(crate) fn with_compaction_threshold_for_test<Output>(
        bytes: u64,
        action: impl FnOnce() -> Output,
    ) -> Output {
        let previous = TEST_COMPACTION_THRESHOLD_BYTES.replace(Some(bytes));
        let output = action();
        TEST_COMPACTION_THRESHOLD_BYTES.set(previous);
        output
    }

    pub(crate) fn journal_events_for_test(&self) -> Result<Vec<JournalEvent>, LedgerError> {
        let records = fs::read(&self.paths.journal)
            .map_err(LedgerError::io_at("read the journal", &self.paths.journal))?;
        Ok(journal::complete_record_events(&records)?)
    }

    pub(crate) fn write_replay_checkpoint_for_test(&self) -> Result<(), LedgerError> {
        let replay = Journal::replay_read_only(&self.paths.journal)?;
        let metadata = fs::metadata(&self.paths.journal).map_err(LedgerError::io_at(
            "inspect the journal",
            &self.paths.journal,
        ))?;
        let records = fs::read(&self.paths.journal)
            .map_err(LedgerError::io_at("read the journal", &self.paths.journal))?;
        ReplayCheckpoint::new(&self.paths.replay_checkpoint, self.repository_identity()?)
            .store_for_journal_file(&replay, &metadata, &records)
            .map_err(LedgerError::io_at(
                "store the replay checkpoint",
                &self.paths.replay_checkpoint,
            ))?;
        Ok(())
    }

    /// Append historical facts an older cargo-berth accepted, without current declaration checks.
    pub(crate) fn append_legacy_journal_operation(
        &self,
        actor: JournalActor,
        operation: JournalOperation,
    ) -> Result<(), LedgerTransactionError> {
        let lock = MutationLock::acquire(&self.paths.lock, MUTATING_VERB_CONTENTION_TOLERANCE)
            .map_err(LedgerError::from)?;
        let journal = Journal::open_existing(&self.paths.journal).map_err(LedgerError::from)?;
        let replay = Journal::replay_read_only(&self.paths.journal).map_err(LedgerError::from)?;
        identity::validate_journal_repository(&self.paths.journal, actor.repository, &replay)?;
        let event = JournalEvent::for_operation(
            actor,
            next_projection_generation(replay.generation, &self.paths.directory)?,
            operation,
        );
        journal
            .append(&event)
            .map_err(journal_append_transaction_error)?;
        replay_checkpoint::remove(&self.paths.replay_checkpoint).map_err(LedgerError::io_at(
            "remove the replay checkpoint",
            &self.paths.replay_checkpoint,
        ))?;
        std::mem::drop(lock);
        Ok(())
    }
}

#[cfg(test)]
pub(super) use tests::check_before_append;

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::fs::TryLockError;
    use std::path::Path;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::thread::JoinHandle;

    use serde_json::Error;
    use serde_json::Value;
    use tempfile::TempDir;

    use super::AutomaticCompaction;
    use super::CheckpointPolicy;
    use super::CommittedActionValidation;
    use super::CorrectableTransactionInput;
    use super::EARLIER_ENDS_CHECK_FILE_NAME;
    use super::EngineAnswerOccasion;
    use super::FirstLoad;
    use super::Journal;
    use super::JournalEvent;
    use super::JournalOperation;
    use super::Ledger;
    use super::LedgerCommittedActionOutcome;
    use super::LedgerError;
    use super::LedgerReconciliationOutcome;
    use super::LedgerTransactionError;
    use super::LedgerTransactionOutcome;
    use super::MAXIMUM_JOURNAL_RECORD_BYTES;
    use super::MUTATING_VERB_CONTENTION_TOLERANCE;
    use super::PROJECTION_READ_ATTEMPTS;
    use super::PassReason;
    use super::PreparedOperationSessionChange;
    use super::REPLACED_JOURNAL_READ_ATTEMPTS;
    use super::ReplayAfterAppend;
    use super::RetainedPreparation;
    use super::TransactionValidation;
    use crate::drift::WorkingTreeFingerprint;
    use crate::edge::EdgeReplayError;
    use crate::edge::OrderingDeclarationError;
    use crate::fixtures;
    use crate::fixtures::FixtureCommand;
    use crate::git;
    use crate::git::AppendedRecords;
    use crate::git::ChildDeadlineExt as _;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::ReferenceLookup;
    use crate::ids::CoordinationRunId;
    use crate::ids::GitObjectId;
    use crate::ids::RepoInstanceId;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;
    use crate::ids::WorktreeId;
    use crate::ledger::BypassedAction;
    use crate::ledger::ForcedIntegrationReason;
    use crate::ledger::JournalRelease;
    use crate::ledger::ObservedReservation;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationSnapshot;
    use crate::ledger::ScopeKind;
    use crate::ledger::constants::JOURNAL_OPERATIONS_FILE_NAME;
    use crate::ledger::constants::MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES;
    use crate::ledger::constants::REPLAY_CHECKPOINT_INTERVAL_RECORDS;
    use crate::ledger::constants::REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO;
    use crate::ledger::journal;
    use crate::ledger::journal::SkippedIntegrationHoldSet;
    use crate::ledger::projection::Projection;
    use crate::ledger::projection::ProjectionError;
    use crate::ledger::replay_checkpoint;
    use crate::ledger::test_support;
    use crate::ledger::worktree_context::WorktreeContext;
    use crate::output::CommandVerb;
    use crate::output::OutputEnvelope;
    use crate::pass_times::PassTimes;
    use crate::reconcile::ReconcileError;
    use crate::record_times::RECORD_WORK;
    use crate::reservation::HolderMergeExtentCoverage;
    use crate::reservation::KeptWork;
    use crate::reservation::KeptWorkRelease;
    use crate::reservation::MergeExtent;
    use crate::reservation::MergeExtentKey;
    use crate::reservation::ReleaseDisposition;
    use crate::reservation::ReservationLifecycle;
    use crate::reservation::ReservationRunStatus;
    use crate::session::PreparedSessionMappingPublication;
    use crate::verb::claim::FreePathDecision;
    use crate::verb::claim::PostWriteProtection;

    /// The journal replacements that one lock-free read meets before the journal stays in place.
    const SUCCESSIVE_JOURNAL_REPLACEMENTS: u32 = 5;

    thread_local! {
        static EXTRA_OPERATIONS: std::cell::RefCell<Vec<JournalOperation>> =
            const { std::cell::RefCell::new(Vec::new()) };
        static EXPECTED_HEADS: std::cell::RefCell<Vec<(String, GitObjectId)>> =
            const { std::cell::RefCell::new(Vec::new()) };
        static JOURNAL_REPLACEMENT: std::cell::Cell<JournalReplacement> =
            const { std::cell::Cell::new(JournalReplacement::Off) };
    }

    /// Whether each source check of this thread finds a replaced journal.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum JournalReplacement {
        Off,
        InEachRead { reads: u32 },
    }

    /// Replace the journal before its source check, as a compaction during each read does.
    pub(super) fn replace_journal_in_counted_read(journal: &Path) {
        if let JournalReplacement::InEachRead { reads } = JOURNAL_REPLACEMENT.get() {
            test_support::replace_journal(journal);
            JOURNAL_REPLACEMENT.set(JournalReplacement::InEachRead { reads: reads + 1 });
        }
    }

    pub(super) fn inject_replay_failure(
        mut operations: Vec<JournalOperation>,
    ) -> Vec<JournalOperation> {
        operations.extend(EXTRA_OPERATIONS.take());
        operations
    }

    pub(in crate::ledger) fn check_before_append(path: &Path) {
        let heads = EXPECTED_HEADS.take();
        if heads.is_empty() {
            return;
        }
        assert_eq!(
            fs::read(path).expect("read the journal before append"),
            [] as [u8; 0]
        );
        let root = path.ancestors().nth(3).expect("repository root");
        for (reference, tip) in heads {
            assert_eq!(
                git::reference_lookup(root, &reference).expect("read the recorded HEAD"),
                ReferenceLookup::Present(tip)
            );
        }
    }

    impl Ledger {
        /// Do the journal step of a reinitialization without its other steps.
        #[cfg(target_os = "linux")]
        pub(in crate::ledger) fn discard_journal(&self) -> Result<(), LedgerError> {
            self.replace_with_empty_journal()
        }

        // Add a bad operation after the caller accepts the initial replay.
        pub(crate) fn check_failed_batch_heads(
            run: impl FnOnce(&Path, &GitObjectId) -> Result<(), Box<dyn std::error::Error>>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            let repository = test_support::scratch_repository();
            let root = repository.path();
            let tip = test_support::claim_base(root);
            let rename = fixtures::fixture_git_command()
                .args(["branch", "-M", "main"])
                .current_dir(root)
                .bounded_output()?;
            assert!(rename.status.success(), "{rename:?}");
            Self::initialize(root)?;
            let ledger = Self::open(root)?;
            let claim = ReservationId::new();
            let first = ReservationId::new();
            let second = ReservationId::new();
            let observed = |reservation_id| ObservedReservation {
                reservation_id,
                run_status: ReservationRunStatus::Editing,
            };
            let mut reservations = crate::ledger::ObservedReservationSet::from(observed(first));
            reservations.push(observed(second));
            let operations = vec![
                JournalOperation::Renew {
                    reservation_id: ReservationId::new(),
                },
                ordering_claim(root, claim, TestClaimOrdering::Unordered),
                JournalOperation::HolderMergeExtentObserved {
                    extent: MergeExtent::derived(
                        MergeExtentKey {
                            head: tip.clone(),
                            ..empty_merge_extent_key()
                        },
                        Vec::new(),
                    ),
                    reservations,
                },
            ];
            let reference = |id| format!("refs/cargo-berth/heads/{id}/{tip}");
            let retained = reference(ReservationId::new());
            let old = fixtures::fixture_git_command()
                .args(["update-ref", &retained, &tip.to_string()])
                .current_dir(root)
                .bounded_output()?;
            assert!(old.status.success(), "{old:?}");
            let mut heads = vec![(retained.clone(), tip.clone())];
            for id in [claim, first, second] {
                assert_eq!(
                    git::reference_lookup(root, &reference(id))?,
                    ReferenceLookup::Missing
                );
                heads.push((reference(id), tip.clone()));
            }
            EXPECTED_HEADS.set(heads);
            EXTRA_OPERATIONS.set(operations);
            run(root, &tip)?;
            assert!(
                EXPECTED_HEADS.take().is_empty(),
                "the caller must reach the journal append"
            );
            assert!(ledger.journal_events_for_test()?.len() >= 3);
            assert!(
                Journal::replay_read_only(ledger.journal_path())?
                    .reservations
                    .is_err()
            );
            assert_eq!(
                git::reference_lookup(root, &retained)?,
                ReferenceLookup::Present(tip)
            );
            Ok(())
        }
    }

    #[test]
    fn session_publication_keeps_the_original_operation() -> Result<(), Box<dyn std::error::Error>>
    {
        let diagnostic =
            "Cannot decode the session identity mapping at /repo/session.json: invalid JSON";
        let error = super::require_session_publication(
            super::SessionIdentityMappingPublication::Unavailable {
                diagnostic: diagnostic.to_owned(),
            },
        )
        .err()
        .ok_or("expected publication failure")?;
        assert_eq!(error.to_string(), diagnostic);
        Ok(())
    }

    #[test]
    fn legacy_rebind_syncs_the_journal_before_it_publishes_the_index()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let worktree = WorktreeId::new();
        let run = CoordinationRunId::new();
        let original = ReservationId::new();
        let replacement = ReservationId::new();
        let operation_id = uuid::Uuid::now_v7();
        let operation = serde_json::from_value(serde_json::json!({
            "op": "rebind_session_reservation",
            "receipt": {
                "operation_id": operation_id, "caller": "director", "session_id": "director.phase-one",
                "phase_record": "/run/phases/one/delegated_phase_reservation_state.json",
                "source": original, "target": replacement, "run": run,
                "worktree_id": worktree, "checkout": repository.path().canonicalize()?,
                "baseline": "1111111111111111111111111111111111111111",
                "scopes": [{"path": "src", "kind": "tree"}]
            }
        }))?;
        let synced = Arc::new(AtomicBool::new(false));
        let observe_sync = Arc::clone(&synced);
        let index = ledger.paths.directory.join("session-identities.json");
        let prior_index = index.clone();
        let (mut transaction, ()) =
            ledger.prepare_mutation(super::MUTATING_VERB_CONTENTION_TOLERANCE, |_| ())?;
        transaction
            .journal
            .set_append_sync_for_test(move |journal| {
                assert!(!prior_index.exists());
                let result = journal.sync_all();
                observe_sync.store(result.is_ok(), Ordering::Relaxed);
                result
            });
        let operation = transaction.admit(super::PreparedOperationSessionChange {
            publication: PreparedSessionMappingPublication::prepare_sequence(
                &ledger.paths.directory,
                run,
                std::slice::from_ref(&operation),
            )
            .remove(0),
            operation,
        })?;
        transaction.append(worktree, run, operation)?;
        assert!(synced.load(Ordering::Relaxed));
        let published: Value = serde_json::from_slice(&fs::read(index)?)?;
        assert_eq!(
            published["identities"],
            serde_json::json!({
                "director.phase-one": {"coordination_run_id": run, "reservation_id": replacement}
            })
        );
        assert!(published.get("owned_reservations").is_none());
        let records = journal::complete_record_events(&fs::read(&ledger.paths.journal)?)?;
        assert_eq!(records.len(), 1);
        assert!(matches!(
            records[0].operation,
            JournalOperation::RebindSessionReservation { .. }
        ));
        Ok(())
    }

    #[test]
    fn refused_head_update_blocks_reconciliation_until_the_lock_clears()
    -> Result<(), Box<dyn std::error::Error>> {
        check_blocked_batch(Vec::new())
    }

    #[test]
    fn failed_reference_write_stops_a_batch_that_cannot_replay()
    -> Result<(), Box<dyn std::error::Error>> {
        check_blocked_batch(vec![JournalOperation::Renew {
            reservation_id: ReservationId::new(),
        }])
    }

    fn check_blocked_batch(extra: Vec<JournalOperation>) -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        let id = ReservationId::new();
        let claim = ordering_claim(root, id, TestClaimOrdering::Unordered);
        let tip = git::head_object_id(root)?;
        Ledger::initialize(root)?;
        let ledger = Ledger::open(root)?;
        let before = fs::read(&ledger.paths.journal)?;
        let reference = format!("refs/cargo-berth/heads/{id}/{tip}");
        let lock = root
            .canonicalize()?
            .join(".git")
            .join(format!("{reference}.lock"));
        fs::create_dir_all(lock.parent().ok_or("lock directory")?)?;
        fs::write(&lock, "busy")?;
        let reconcile = || {
            ledger.transact_reconciliation(
                WorktreeId::new(),
                CoordinationRunId::new(),
                |_| super::ReconciliationValidation::<(), ()>::Apply {
                    operations:             vec![claim.clone()],
                    cover_actors:           std::collections::HashMap::new(),
                    recoverable_operations: Vec::new(),
                    action:                 (),
                },
                |(), _, _| Ok::<_, std::io::Error>(()),
            )
        };
        // Only the first attempt includes the operation that breaks replay.
        EXTRA_OPERATIONS.set(extra);
        let Err(super::LedgerCommittedActionError::Transaction(
            LedgerTransactionError::LedgerUnreadable(error @ LedgerError::Reference(_)),
        )) = reconcile()
        else {
            return Err("expected the update to fail".into());
        };
        assert_eq!(EXTRA_OPERATIONS.take(), Vec::<JournalOperation>::new());
        let message = error.to_string();
        let written = crate::ids::RecordedAt::at(fs::metadata(&lock)?.modified()?);
        let (_, details) = message
            .split_once(&format!("(written: {written}; "))
            .ok_or("missing lock time")?;
        let holders = if details.starts_with("no process holds it)") {
            "no process holds it"
        } else {
            "process holders unavailable"
        };
        let advice = format!(
            "{holders}) exists. Make sure that no Git process runs in this repository. Then remove {} and run the command again.",
            lock.display()
        );
        assert_eq!(
            message,
            format!(
                "Cannot write the recorded HEAD reference {reference} at {}: Git refused the update because {} (written: {written}; {advice}",
                root.display(),
                lock.display()
            )
        );
        assert_eq!(fs::read(&ledger.paths.journal)?, before);
        assert_eq!(fs::read_to_string(&lock)?, "busy");
        assert_eq!(
            git::reference_lookup(root, &reference)?,
            ReferenceLookup::Missing
        );
        fs::remove_file(lock)?;
        reconcile()?;
        assert_eq!(
            git::reference_lookup(root, &reference)?,
            ReferenceLookup::Present(tip)
        );
        assert_eq!(
            ledger
                .read_validated_journal()?
                .into_coordination_events()
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn blocked_claim_names_the_recorded_head_reference() -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        let id = ReservationId::new();
        let claim = ordering_claim(root, id, TestClaimOrdering::Unordered);
        let tip = git::head_object_id(root)?;
        Ledger::initialize(root)?;
        let ledger = Ledger::open(root)?;
        let before = fs::read(&ledger.paths.journal)?;
        let parent = format!("refs/cargo-berth/heads/{id}");
        let blocker = fixtures::fixture_git_command()
            .args(["update-ref", &parent, "HEAD"])
            .current_dir(root)
            .bounded_output()?;
        assert!(blocker.status.success(), "{blocker:?}");
        let result = ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
            TransactionValidation::<()>::Append(Box::new(claim.clone()))
        });
        let Err(LedgerTransactionError::LedgerUnreadable(error @ LedgerError::Reference(_))) =
            result
        else {
            return Err("expected the claim ref write to fail".into());
        };
        let source = std::error::Error::source(&error).ok_or("missing Git error")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot write the recorded HEAD reference {parent}/{tip} at {}: {source}",
                root.display()
            )
        );
        assert_eq!(fs::read(&ledger.paths.journal)?, before);
        Ok(())
    }

    #[test]
    fn interrupted_claim_leaves_a_ref_until_replay_confirms_no_record()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        let id = ReservationId::new();
        let claim = ordering_claim(root, id, TestClaimOrdering::Unordered);
        let tip = git::head_object_id(root)?;
        let reference = format!("refs/cargo-berth/heads/{id}/{tip}");
        Ledger::initialize(root)?;
        let ledger = Ledger::open(root)?;
        let (mut transaction, ()) = ledger.prepare_mutation_from_replay(
            std::time::Duration::ZERO,
            CheckpointPolicy::BestEffort,
            |_, _| (),
        )?;
        let operation = transaction.admit(PreparedOperationSessionChange {
            operation:   claim,
            publication: PreparedSessionMappingPublication::Unchanged,
        })?;
        let original = ledger.paths.journal.with_extension("original");
        fs::rename(&ledger.paths.journal, &original)?;
        fs::create_dir(&ledger.paths.journal)?;
        assert!(
            transaction
                .append(WorktreeId::new(), CoordinationRunId::new(), operation)
                .is_err()
        );
        assert_eq!(
            git::reference_lookup(root, &reference)?,
            ReferenceLookup::Present(tip)
        );
        fs::remove_dir(&ledger.paths.journal)?;
        fs::rename(original, &ledger.paths.journal)?;
        let reservations = Journal::replay_read_only(&ledger.paths.journal)?.reservations?;
        assert!(reservations.reservation(id).is_err());
        git::RetireHeads::prepare(root, &reservations, &reservations)?.finish(root);
        assert_eq!(
            git::reference_lookup(root, &reference)?,
            ReferenceLookup::Missing
        );
        Ok(())
    }

    /// The recorded HEAD stays at the claim, so no ref below `heads/` ever had a checkpoint. The
    /// commits have no parent, so no later checkpoint keeps an earlier one.
    #[test]
    fn a_checkpoint_move_keeps_a_ref_to_the_replaced_commit()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        test_support::claim_base(root);
        let id = ReservationId::new();
        let commit = |message: &str| -> Result<GitObjectId, Box<dyn std::error::Error>> {
            let created = fixtures::fixture_git_command()
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit-tree",
                    "HEAD^{tree}",
                    "-m",
                    message,
                ])
                .current_dir(root)
                .bounded_output()?;
            assert!(created.status.success(), "{created:?}");
            Ok(std::str::from_utf8(&created.stdout)?.trim().parse()?)
        };
        let [first, second, third] = [commit("first")?, commit("second")?, commit("third")?];
        let move_to = |tip: &GitObjectId| JournalOperation::Resnapshot {
            reservation_id: id,
            snapshot:       ReservationSnapshot::Outstanding {
                protected_tip:    tip.clone().into(),
                trunk_oid:        first.clone(),
                phase_start_head: None,
                accepted_files:   Vec::new(),
            },
        };
        let lookup = |tip: &GitObjectId| {
            git::reference_lookup(root, &format!("refs/cargo-berth/heads/{id}/{tip}"))
        };
        Ledger::initialize(root)?;
        let ledger = Ledger::open(root)?;
        let append = |operation: JournalOperation| {
            ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                TransactionValidation::<()>::Append(Box::new(operation.clone()))
            })
        };
        append(ordering_claim(root, id, TestClaimOrdering::Unordered))?;
        append(JournalOperation::Checkpoint {
            reservation_id: id,
            protected_tip:  first.clone().into(),
            trunk_snapshot: first.clone(),
            accepted_files: Vec::new(),
        })?;

        append(move_to(&second))?;
        assert_eq!(lookup(&first)?, ReferenceLookup::Present(first.clone()));

        ledger.transact_reconciliation(
            WorktreeId::new(),
            CoordinationRunId::new(),
            |_| super::ReconciliationValidation::<(), ()>::Apply {
                operations:             vec![move_to(&third)],
                cover_actors:           std::collections::HashMap::new(),
                recoverable_operations: Vec::new(),
                action:                 (),
            },
            |(), _, _| Ok::<_, std::io::Error>(()),
        )?;
        assert_eq!(lookup(&first)?, ReferenceLookup::Present(first.clone()));
        assert_eq!(lookup(&second)?, ReferenceLookup::Present(second));
        Ok(())
    }

    #[test]
    fn failed_kept_release_append_removes_its_ref() -> Result<(), Box<dyn std::error::Error>> {
        assert_kept_release_ref_after_failure(KeptReleaseAppendFailure::Open)
    }

    #[test]
    fn failed_kept_release_sync_preserves_its_ref() -> Result<(), Box<dyn std::error::Error>> {
        assert_kept_release_ref_after_failure(KeptReleaseAppendFailure::Sync)
    }

    #[derive(Clone, Copy)]
    enum KeptReleaseAppendFailure {
        Open,
        Sync,
    }

    fn assert_kept_release_ref_after_failure(
        failure: KeptReleaseAppendFailure,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        let commit = fixtures::fixture_git_command()
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "kept work",
            ])
            .current_dir(root)
            .bounded_output()?;
        assert!(commit.status.success(), "{commit:?}");
        let head = fixtures::fixture_git_command()
            .args(["rev-parse", "HEAD"])
            .current_dir(root)
            .bounded_output()?;
        assert!(head.status.success(), "{head:?}");
        let tip = GitObjectId::from_str(std::str::from_utf8(&head.stdout)?.trim())?;
        Ledger::initialize(root)?;
        let ledger = Ledger::open(root)?;
        let worktree = WorktreeId::new();
        let run = CoordinationRunId::new();
        let reservation_id = ReservationId::new();
        ledger.transact(worktree, run, |_| {
            TransactionValidation::<()>::Append(Box::new(ordering_claim(
                root,
                reservation_id,
                TestClaimOrdering::Unordered,
            )))
        })?;
        let (mut transaction, ()) = ledger.prepare_mutation_from_replay(
            std::time::Duration::ZERO,
            CheckpointPolicy::BestEffort,
            |_, _| (),
        )?;
        let operation = transaction.admit(PreparedOperationSessionChange {
            operation:   JournalOperation::Release {
                reservation_id,
                release: JournalRelease::new(
                    ReleaseDisposition::KeptOnBranch(KeptWorkRelease {
                        reason: "keep this commit".parse()?,
                        work:   KeptWork::Known(tip.clone()),
                    }),
                    None,
                ),
            },
            publication: PreparedSessionMappingPublication::Unchanged,
        })?;

        match failure {
            KeptReleaseAppendFailure::Open => {
                // Replace the journal path after the transaction opens the original file.
                let original = ledger.paths.journal.with_extension("original");
                fs::rename(&ledger.paths.journal, &original)?;
                fs::create_dir(&ledger.paths.journal)?;
            },
            KeptReleaseAppendFailure::Sync => {
                transaction.journal.set_append_sync_for_test(|_| {
                    Err(std::io::Error::other("journal sync failed"))
                });
            },
        }
        let result = transaction.append(worktree, run, operation);
        assert!(matches!(
            result,
            Err(LedgerTransactionError::LedgerUnreadable(LedgerError::Io(_)))
        ));
        let reference = git::kept_work_ref_name(reservation_id);
        let expected = match failure {
            KeptReleaseAppendFailure::Open => ReferenceLookup::Missing,
            KeptReleaseAppendFailure::Sync => {
                let reservations = Journal::replay_read_only(&ledger.paths.journal)?.reservations?;
                assert!(matches!(
                    reservations.reservation(reservation_id)?.lifecycle(),
                    ReservationLifecycle::Released {
                        disposition: ReleaseDisposition::KeptOnBranch(KeptWorkRelease {
                            work: KeptWork::Known(replayed_tip),
                            ..
                        })
                    } if replayed_tip == &tip
                ));
                ReferenceLookup::Present(tip)
            },
        };
        assert_eq!(git::reference_lookup(root, &reference)?, expected);
        Ok(())
    }

    #[test]
    fn edit_checks_time_the_first_scoped_claim_and_count_both_tail_replays()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        let claim = ordering_claim(root, ReservationId::new(), TestClaimOrdering::Unordered);
        Ledger::initialize(root)?;
        let writer = Ledger::open(root)?;
        sibling_style_validator::append_bypass(&writer)?;
        writer.write_replay_checkpoint_for_test()?;
        let context = WorktreeContext::discover(root)?;
        let ledger = Ledger::for_edit_check(&context);
        ledger.with_validated_reservation_facts(|_, _| ())?;
        PassTimes::enable();
        let result = ledger.try_append_scoped_claim(
            WorktreeId::new(),
            CoordinationRunId::new(),
            |_, _| Some((claim, ())),
            |(), _| (),
        )?;
        assert_eq!(result, Some(()));
        assert_eq!(RECORD_WORK.validator_us.finished_intervals(), 1);
        assert_eq!(RECORD_WORK.conclude_us.finished_intervals(), 1);

        // The next edit check reads the claim as the only record after the checkpoint.
        let next = Ledger::for_edit_check(&context);
        next.with_validated_reservation_facts(|_, _| ())?;
        assert_eq!(serde_json::to_value(&RECORD_WORK.tail_records)?, 1);
        next.take_or_prepare_journal(next.repository_identity()?, CheckpointPolicy::BestEffort)?;
        assert_eq!(RECORD_WORK.complete_load_us.finished_intervals(), 1);
        assert_eq!(serde_json::to_value(&RECORD_WORK.tail_records)?, 2);
        Ok(())
    }

    #[test]
    fn retained_edit_replay_reloads_a_longer_compacted_replacement()
    -> Result<(), Box<dyn std::error::Error>> {
        const SUPERSEDED_OBSERVATION_INDEX: usize = 10;
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let context = WorktreeContext::discover(repository.path())?;
        let ledger = Ledger::for_edit_check(&context);
        let repo_instance_id = ledger.repository_identity()?;
        let (mut events, failing_record_index) = journal::round_trip_sequence_events()?;
        for event in &mut events {
            event.actor.repository = repo_instance_id;
        }
        let (before_observation, remaining) =
            events[..failing_record_index].split_at(SUPERSEDED_OBSERVATION_INDEX);
        let (observation, later_records) = remaining
            .split_first()
            .ok_or("missing superseded observation")?;
        let journal = Journal::open_existing(&ledger.paths.journal)?;
        journal.append_events(before_observation)?;
        journal.append(observation)?;
        let original = Journal::replay_read_only(&ledger.paths.journal)?;
        assert!(original.reservations.is_ok());
        Projection::from_replay(repo_instance_id, &original)
            .publish(&ledger.paths.directory, &ledger.paths.projection)?;
        ledger.write_replay_checkpoint_for_test()?;
        let retained = ledger
            .with_validated_reservation_facts(|facts, _| facts.cloned().map_err(Clone::clone))?;
        assert_eq!(
            retained,
            original
                .reservations
                .clone()
                .map(|set| set.into_live().edit_facts().clone())
        );
        let preparation = ledger
            .take_retained_preparation()
            .ok_or("the edit check did not retain the original replay")?;
        assert!(matches!(preparation, RetainedPreparation::Deferred(_)));
        ledger.retain_preparation(preparation);
        journal.append_events(later_records)?;

        let replacement_path = ledger.paths.directory.join("compacted.ndjson");
        let (replacement, _) = Journal::open_or_create(&replacement_path)?;
        replacement.append_events(before_observation)?;
        replacement.append_events(later_records)?;
        let expected = Journal::replay_read_only(&replacement_path)?;
        assert!(expected.reservations.is_ok());
        let replacement_bytes = fs::read(&replacement_path)?;
        let old_offset = usize::try_from(u64::from(original.end_offset))?;
        assert!(replacement_bytes.len() > old_offset);
        assert_ne!(replacement_bytes[old_offset - 1], b'\n');
        Projection::from_replay(repo_instance_id, &expected)
            .publish(&ledger.paths.directory, &ledger.paths.projection)?;
        fs::rename(&replacement_path, &ledger.paths.journal)?;

        assert_eq!(
            ledger.with_validated_reservation_facts(|facts, _| facts
                .cloned()
                .map_err(Clone::clone))?,
            expected
                .reservations
                .clone()
                .map(|set| set.checkpoint().clone()),
        );
        assert!(matches!(
            ledger.take_retained_preparation(),
            Some(RetainedPreparation::Complete(refreshed)) if refreshed.replay == expected
        ));
        Ok(())
    }

    #[test]
    fn mutation_preparation_proceeds_while_another_process_holds_the_lock()
    -> Result<(), Box<dyn std::error::Error>> {
        const CHILD_ROOT: &str = "CARGO_BERTH_TEST_PREPARATION_ROOT";
        const TEST: &str = "ledger::handle::tests::mutation_preparation_proceeds_while_another_process_holds_the_lock";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = std::path::Path::new(&root);
            let ledger = Ledger::open(root)?;
            ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                fs::write(root.join("prepared"), b"prepared")
                    .expect("preparation signal should write");
                TransactionValidation::<()>::Append(Box::new(renewal_operation()))
            })?;
            return Ok(());
        }
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let holder = fs::File::options()
            .read(true)
            .write(true)
            .open(&ledger.paths.lock)?;
        holder.lock()?;
        let ready = repository.path().join("acquiring");
        let child = FixtureCommand::new(std::env::current_exe()?)
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD_ROOT, repository.path())
            .env(
                super::super::constants::MUTATION_LOCK_READY_PATH_ENVIRONMENT,
                &ready,
            )
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let started = std::time::Instant::now();
        while !ready.exists() && started.elapsed() < std::time::Duration::from_millis(500) {
            thread::sleep(std::time::Duration::from_millis(1));
        }
        let prepared_while_locked = repository.path().join("prepared").is_file();
        holder.unlock()?;
        let output = child.bounded_wait_with_output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(ready.exists(), "child must reach the acquire signal");
        assert!(
            prepared_while_locked,
            "preparation must finish before waiting for the holder"
        );
        assert_eq!(
            journal::complete_record_events(&fs::read(&ledger.paths.journal)?)?.len(),
            1
        );
        Ok(())
    }

    #[test]
    fn session_retirements_prepare_the_index_before_waiting_for_the_mutation_lock()
    -> Result<(), Box<dyn std::error::Error>> {
        const CHILD_ROOT: &str = "CARGO_BERTH_TEST_SESSION_PREPARATION_ROOT";
        const CHILD_MODE: &str = "CARGO_BERTH_TEST_SESSION_PREPARATION_MODE";
        const RETIRED: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f";
        const TEST: &str = "ledger::handle::tests::session_retirements_prepare_the_index_before_waiting_for_the_mutation_lock";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let ledger = Ledger::open(std::path::Path::new(&root))?;
            if std::env::var(CHILD_MODE)? == "clear" {
                assert_eq!(
                    ledger.remove_current_session_mapping()?,
                    super::CurrentSessionMappingRemoval::Removed
                );
            } else {
                ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                    TransactionValidation::<()>::Append(Box::new(JournalOperation::Release {
                        reservation_id: RETIRED.parse().expect("retired identity"),
                        release:        JournalRelease::new(ReleaseDisposition::Integrated, None),
                    }))
                })?;
            }
            return Ok(());
        }
        for mode in ["release", "clear"] {
            let repository = test_support::scratch_repository();
            Ledger::initialize(repository.path())?;
            let ledger = Ledger::open(repository.path())?;
            let run = CoordinationRunId::new();
            let retained = ReservationId::new();
            let index = ledger.paths.directory.join("session-identities.json");
            fs::write(
                &index,
                serde_json::to_vec(&serde_json::json!({"identities": {
                    "retiring-session": {"coordination_run_id": run, "reservation_id": RETIRED},
                    "retained-session": {"coordination_run_id": run, "reservation_id": retained},
                }}))?,
            )?;
            let lock = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&ledger.paths.lock)?;
            lock.lock()?;
            let ready = repository.path().join("session-prepared");
            let mut child = FixtureCommand::new(std::env::current_exe()?)
                .args(["--exact", TEST, "--nocapture"])
                .env(CHILD_ROOT, repository.path())
                .env(CHILD_MODE, mode)
                .env("CARGO_BERTH_SESSION_ID", "retiring-session")
                .env(
                    super::super::constants::MUTATION_LOCK_READY_PATH_ENVIRONMENT,
                    &ready,
                )
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            while !ready.exists() {
                if child.try_wait()?.is_some() {
                    let output = child.bounded_wait_with_output()?;
                    panic!("{mode} exited before signaling preparation: {output:?}");
                }
                thread::sleep(std::time::Duration::from_millis(1));
            }
            // Corrupt this disposable index in place without replacing its publication inode.
            // Publishing the already prepared change must preserve the unrelated mapping.
            fs::write(&index, b"unreadable disposable index")?;
            lock.unlock()?;
            let output = child.bounded_wait_with_output()?;
            assert!(output.status.success(), "{mode}: {output:?}");
            let actual: Value = serde_json::from_slice(&fs::read(&index)?)?;
            assert_eq!(
                actual["identities"]
                    .as_object()
                    .ok_or("session index")?
                    .len(),
                1
            );
            assert_eq!(
                actual["identities"]["retained-session"]["reservation_id"],
                serde_json::json!(retained)
            );
        }
        Ok(())
    }

    #[test]
    fn prepared_reconciliation_bytes_remain_unpublished_until_the_locked_append()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let before = fs::read(&ledger.paths.journal)?;
        let retired = [ReservationId::new(), ReservationId::new()];
        let retained = ReservationId::new();
        let run = CoordinationRunId::new();
        let mapping_path = ledger.paths.directory.join("session-identities.json");
        let identity =
            |reservation| super::session::SessionReservationIdentity::new(run, reservation);
        let mappings = serde_json::json!({"identities": {
            "first": identity(retired[0]), "second": identity(retired[1]), "retained": identity(retained),
        }});
        fs::write(&mapping_path, serde_json::to_vec(&mappings)?)?;
        let mapping_before = fs::read(&mapping_path)?;
        let competing = fs::File::options()
            .read(true)
            .write(true)
            .open(&ledger.paths.lock)?;
        let (transaction, batch) = ledger.prepare_mutation_from_replay(
            std::time::Duration::ZERO,
            CheckpointPolicy::BestEffort,
            |replay, repository| {
                competing
                    .try_lock()
                    .expect("batch preparation must leave the lock available");
                let batch = super::PreparedReconciliationAppend::prepare(
                    replay,
                    &journal::JournalActor {
                        repository,
                        worktree: WorktreeId::new(),
                        run: CoordinationRunId::new(),
                    },
                    retired
                        .iter()
                        .map(|reservation_id| JournalOperation::Release {
                            reservation_id: *reservation_id,
                            release:        JournalRelease::new(
                                ReleaseDisposition::Integrated,
                                None,
                            ),
                        })
                        .collect(),
                    &std::collections::HashMap::new(),
                    &ledger.paths.directory,
                )
                .expect("batch should prepare while another descriptor holds the lock");
                assert_eq!(
                    fs::read(&ledger.paths.journal).expect("journal should read"),
                    before
                );
                assert_eq!(
                    fs::read(&mapping_path).expect("mapping should read"),
                    mapping_before,
                    "session retirements must stay unpublished during preparation"
                );
                competing
                    .unlock()
                    .expect("preparation holder should unlock");
                batch
            },
        )?;
        assert!(matches!(
            competing.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        let ReplayAfterAppend::Extended(expected) = &batch.replay else {
            panic!("a batch with records should extend the replay");
        };
        let expected = expected.as_ref().clone();
        ledger.conclude(transaction, |transaction| {
            transaction.append_prepared_reconciliation(batch)
        })?;
        let actual = journal::Journal::replay_read_only(&ledger.paths.journal)?;
        assert_eq!(actual, expected);
        assert_eq!(actual.record_count, 2);
        let mappings: Value = serde_json::from_slice(&fs::read(&mapping_path)?)?;
        assert_eq!(
            mappings["identities"],
            serde_json::json!({"retained": identity(retained)})
        );
        assert_eq!(
            mappings["journal_position"]["end"],
            u64::from(actual.end_offset)
        );
        Ok(())
    }

    /// A drift call with no new record must not copy the replay.
    #[test]
    fn a_batch_without_records_keeps_the_present_replay() -> Result<(), Box<dyn std::error::Error>>
    {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let replay = Journal::replay_read_only(&ledger.paths.journal)?;
        let batch = super::PreparedReconciliationAppend::prepare(
            &replay,
            &journal::JournalActor {
                repository: ledger.repository_identity()?,
                worktree:   WorktreeId::new(),
                run:        CoordinationRunId::new(),
            },
            Vec::new(),
            &std::collections::HashMap::new(),
            &ledger.paths.directory,
        )?;
        assert!(matches!(batch.replay, ReplayAfterAppend::Unchanged));
        Ok(())
    }

    #[test]
    fn a_changed_file_decision_repeats_preparation_under_the_ledger_protocol()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = TempDir::new()?;
        let root = repository.path();
        fs::create_dir_all(root.join(".git/objects"))?;
        fs::create_dir(root.join(".git/refs"))?;
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n")?;
        Ledger::initialize(root)?;
        let ledger = Ledger::open(root)?;
        let competing = fs::File::options()
            .read(true)
            .write(true)
            .open(&ledger.paths.lock)?;
        let file = root.join("short.tmp");
        let path = ReservationScopePath::from_str("short.tmp")?;
        let status = WorkingTreeFingerprint {
            tracked_paths:   Vec::new(),
            untracked_paths: vec![path.clone()],
        };
        fs::write(&file, "temporary")?;
        for expected in [FreePathDecision::Vanished, FreePathDecision::Protect] {
            let protection = PostWriteProtection::new(root, &status);
            let mut attempts = 0;
            let (transaction, decision) = ledger.prepare_mutation_with_recheck(
                MUTATING_VERB_CONTENTION_TOLERANCE,
                CheckpointPolicy::BestEffort,
                || {
                    assert!(matches!(
                        competing.try_lock(),
                        Err(TryLockError::WouldBlock)
                    ));
                    protection.decisions_still_current()
                },
                |_, _| {
                    attempts += 1;
                    if attempts > 1 {
                        assert_eq!(PassReason::current(), PassReason::FileDecision);
                    }
                    protection.begin_preparation();
                    let prepared = protection.decide(&path);
                    if attempts == 1 {
                        competing
                            .try_lock()
                            .expect("preparation must leave the lock free");
                        match expected {
                            FreePathDecision::Vanished => {
                                fs::remove_file(&file).expect("remove the file");
                            },
                            FreePathDecision::Protect => {
                                fs::write(&file, "again").expect("restore the file");
                            },
                        }
                        competing.unlock().expect("release the competing lock");
                    }
                    prepared
                },
            )?;
            drop(transaction);
            assert_eq!(attempts, 2);
            assert!(decision == expected);
        }
        Ok(())
    }

    #[test]
    fn an_intervening_event_reprepares_the_decision_instead_of_appending_stale_work()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let stale = renewal_operation();
        let fresh = renewal_operation();
        let mut attempts = 0;
        ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |state| {
            attempts += 1;
            if attempts == 1 {
                let competing = fs::File::options()
                    .read(true)
                    .write(true)
                    .open(&ledger.paths.lock)
                    .expect("competing descriptor should open");
                competing
                    .try_lock()
                    .expect("preparation must not hold the lock");
                competing
                    .unlock()
                    .expect("competing descriptor should unlock");
                ledger
                    .transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                        TransactionValidation::<()>::Append(Box::new(renewal_operation()))
                    })
                    .expect("intervening event should append");
                TransactionValidation::<()>::Append(Box::new(stale.clone()))
            } else {
                assert_eq!(PassReason::current(), PassReason::LostRace);
                assert_eq!(u64::from(state.generation()), 1);
                TransactionValidation::Append(Box::new(fresh.clone()))
            }
        })?;
        let events = journal::complete_record_events(&fs::read(&ledger.paths.journal)?)?;
        assert_eq!(attempts, 2);
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].operation, fresh);
        assert!(!events.iter().any(|event| event.operation == stale));
        Ok(())
    }

    #[test]
    fn each_hook_defers_automatic_compaction() {
        for occasion in [
            EngineAnswerOccasion::CompletedBashCall,
            EngineAnswerOccasion::OpeningSession,
        ] {
            assert!(matches!(
                AutomaticCompaction::from(occasion),
                AutomaticCompaction::Deferred
            ));
        }
        assert!(matches!(
            AutomaticCompaction::from(EngineAnswerOccasion::DirectInvocation),
            AutomaticCompaction::AfterTransaction
        ));
    }

    /// A ledger with two ended reservations. Its first load of the journal does not hold the
    /// returned one. The operation is an evidence revalidation of that reservation.
    fn ledger_with_unloaded_reservation()
    -> Result<(TempDir, Ledger, ReservationId, JournalOperation), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let mut ledger = Ledger::open(repository.path())?;
        let repo_instance_id = ledger.repository_identity()?;
        let mut events = journal::settled_history_events()?;
        for event in &mut events {
            event.actor.repository = repo_instance_id;
        }
        Journal::open_existing(&ledger.paths.journal)?.append_events(&events)?;
        let original = Journal::replay_read_only(&ledger.paths.journal)?;
        Projection::from_replay(repo_instance_id, &original)
            .publish(&ledger.paths.directory, &ledger.paths.projection)?;
        ledger.write_replay_checkpoint_for_test()?;
        let (own, foreign) = events.split_at(events.len() / 2);
        let (foreign_id, revalidation) = foreign
            .iter()
            .find_map(|event| match event.operation {
                JournalOperation::EvidenceRevalidated { reservation_id, .. } => {
                    Some((reservation_id, event.operation.clone()))
                },
                _ => None,
            })
            .ok_or("expected an evidence revalidation")?;
        ledger.first_load = FirstLoad::Drift(BTreeSet::from([own[0].actor.worktree]));
        Ok((repository, ledger, foreign_id, revalidation))
    }

    /// A partial set does not know how the reservation ended, so the pass gives its commit no ref
    /// and stays necessary. An append without a record writes the marker only after a new ref.
    #[test]
    fn a_partial_set_leaves_the_pass_over_earlier_ends_to_a_complete_one()
    -> Result<(), Box<dyn std::error::Error>> {
        let (repository, partial, id, _) = ledger_with_unloaded_reservation()?;
        let root = repository.path();
        let commit = test_support::claim_base(root);
        git::write_reservation_retention_ref(root, id, &commit)?;
        let marker = root.join(EARLIER_ENDS_CHECK_FILE_NAME);
        let pass =
            |ledger: &Ledger, appended| -> Result<(bool, bool), Box<dyn std::error::Error>> {
                ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |state| {
                    let reservations = state.reservations().expect("the records should fold");
                    git::keep_commits_of_earlier_ends(root, &marker, reservations, appended)
                        .expect("the pass should read and write its refs");
                    TransactionValidation::Reject(())
                })?;
                let has_ref = git::held_commits(root)?
                    .get(&id)
                    .is_some_and(|held| held.commits().any(|held| *held == commit));
                Ok((has_ref, marker.exists()))
            };

        assert_eq!(pass(&partial, AppendedRecords::Present)?, (false, false));
        let complete = Ledger::open(root)?;
        assert_eq!(pass(&complete, AppendedRecords::Absent)?, (true, true));
        fs::remove_file(&marker)?;
        assert_eq!(pass(&complete, AppendedRecords::Absent)?, (true, false));
        assert_eq!(pass(&complete, AppendedRecords::Present)?, (true, true));
        Ok(())
    }

    #[test]
    fn a_request_for_complete_history_repeats_the_decision()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_repository, ledger, _, _) = ledger_with_unloaded_reservation()?;
        let mut reasons = Vec::new();
        ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |state| {
            reasons.push(PassReason::current());
            let _ = state.coordination_events();
            TransactionValidation::Reject(())
        })?;
        assert_eq!(reasons, [PassReason::First, PassReason::MissingHistory]);
        Ok(())
    }

    #[test]
    fn an_intervening_event_on_unloaded_history_loads_it_for_the_next_attempt()
    -> Result<(), Box<dyn std::error::Error>> {
        let (repository, ledger, foreign_id, revalidation) = ledger_with_unloaded_reservation()?;
        let competing = Ledger::open(repository.path())?;

        let mut attempts = 0;
        ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |state| {
            attempts += 1;
            let reservations = state.reservations().expect("the records should fold");
            if attempts == 1 {
                assert!(reservations.is_unloaded_settled(foreign_id));
                competing
                    .transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                        TransactionValidation::<()>::Append(Box::new(revalidation.clone()))
                    })
                    .expect("intervening event should append");
            } else {
                assert!(reservations.reservation(foreign_id).is_ok());
            }
            TransactionValidation::Reject(())
        })?;
        assert_eq!(attempts, 2);
        Ok(())
    }

    #[test]
    fn a_drift_call_loads_one_time_after_an_ordinary_command_read_named_history()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let mut ledger = Ledger::open(repository.path())?;
        let repo_instance_id = ledger.repository_identity()?;
        let settled = journal::settled_history_events()?;
        let revalidation = test_support::first_evidence_revalidation(&settled);
        let fold_sequence = journal::fold_sequence_events()?;
        let audit = test_support::first_bypass(&fold_sequence);
        let append = |events: &[&JournalEvent]| -> Result<(), Box<dyn std::error::Error>> {
            let events = events
                .iter()
                .flat_map(|event| test_support::copies_with_new_event_ids(event, 1))
                .map(|mut copy| {
                    copy.actor.repository = repo_instance_id;
                    copy
                })
                .collect::<Vec<_>>();
            Journal::open_existing(&ledger.paths.journal)?.append_events(&events)?;
            Ok(())
        };
        let interval = usize::try_from(REPLAY_CHECKPOINT_INTERVAL_RECORDS)?;
        let ratio = usize::try_from(REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO)?;
        append(&settled.iter().collect::<Vec<_>>())?;
        // These records keep the checkpoint too large for the budget of the next interval.
        append(&vec![audit; interval * ratio])?;
        ledger.write_replay_checkpoint_for_test()?;
        append(&vec![audit; interval - 1])?;
        append(&[revalidation])?;

        let first_worktree = BTreeSet::from([WorktreeId::new()]);
        for (automatic_compaction, loads) in [
            (AutomaticCompaction::Deferred, 2),
            (AutomaticCompaction::AfterTransaction, 1),
        ] {
            ledger.automatic_compaction = automatic_compaction;
            ledger.prepare_journal(repo_instance_id, CheckpointPolicy::BestEffort)?;
            let (loaded, decodes) = replay_checkpoint::count_checkpoint_decodes(|| {
                let policy = CheckpointPolicy::BestEffort;
                let mut preparation =
                    ledger.prepare_drift_journal(repo_instance_id, &first_worktree, policy)?;
                ledger.load_requested_history(repo_instance_id, &mut preparation, policy)
            });
            loaded?;
            assert_eq!(decodes, loads);
        }
        Ok(())
    }

    #[test]
    fn session_selection_changes_without_an_event_reprepare_the_decision()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let run = CoordinationRunId::new();
        let stale = ReservationId::new();
        let fresh = ReservationId::new();
        let index = ledger.paths.directory.join("session-identities.json");
        let mapping = |reservation| {
            serde_json::to_vec(&serde_json::json!({
                "identities": {"selection-session": {
                    "coordination_run_id": run, "reservation_id": reservation
                }}
            }))
        };
        fs::write(&index, mapping(stale)?)?;
        let replacement = ledger.paths.directory.join("replacement-session-index");
        fs::write(&replacement, mapping(fresh)?)?;
        let mut attempts = 0;
        ledger.transact(WorktreeId::new(), run, |state| {
            attempts += 1;
            assert_eq!(u64::from(state.generation()), 0);
            let sessions = super::session::phase_reservation_sessions(&ledger.paths.directory, run)
                .expect("session selection should read");
            let selected = *sessions
                .keys()
                .next()
                .expect("session must select a reservation");
            if attempts == 1 {
                ledger
                    .transact_with_committed_action(
                        WorktreeId::new(),
                        run,
                        |_| CommittedActionValidation::<(), ()>::AlreadySatisfied(()),
                        |()| fs::rename(&replacement, &index),
                    )
                    .expect("the selection switch should publish without an append");
            }
            TransactionValidation::<()>::Append(Box::new(JournalOperation::Renew {
                reservation_id: selected,
            }))
        })?;
        let events = journal::complete_record_events(&fs::read(&ledger.paths.journal)?)?;
        assert_eq!(attempts, 2);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].operation,
            JournalOperation::Renew {
                reservation_id: fresh,
            }
        );
        Ok(())
    }

    #[test]
    fn repeated_invalidation_prepares_under_lock_and_appends_only_the_current_result()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let stale = renewal_operation();
        let current = renewal_operation();
        let competing = fs::File::options()
            .read(true)
            .write(true)
            .open(&ledger.paths.lock)?;
        let mut attempts = 0;
        ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
            attempts += 1;
            let operation = match competing.try_lock() {
                Ok(()) => {
                    competing.unlock().expect("release the preparation probe");
                    ledger
                        .transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                            TransactionValidation::<()>::Append(Box::new(renewal_operation()))
                        })
                        .expect("intervening event should append");
                    stale.clone()
                },
                Err(TryLockError::WouldBlock) => current.clone(),
                Err(TryLockError::Error(error)) => panic!("lock probe failed: {error}"),
            };
            TransactionValidation::<()>::Append(Box::new(operation))
        })?;
        assert_eq!(
            attempts,
            super::super::constants::MUTATION_PREPARATION_ATTEMPTS as usize + 1
        );
        let events = journal::complete_record_events(&fs::read(&ledger.paths.journal)?)?;
        assert_eq!(events.len(), attempts);
        assert!(!events.iter().any(|event| event.operation == stale));
        assert_eq!(
            events
                .iter()
                .filter(|event| event.operation == current)
                .count(),
            1
        );
        assert_eq!(
            events.last().expect("writer must append").operation,
            current
        );
        Ok(())
    }

    #[test]
    fn reconciliation_report_building_runs_after_the_committed_lock_is_released()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let competing = fs::File::options()
            .read(true)
            .write(true)
            .open(&ledger.paths.lock)?;
        ledger.transact_reconciliation_then(
            WorktreeId::new(),
            CoordinationRunId::new(),
            |_| super::ReconciliationValidation::<(), ()>::Apply {
                operations:             vec![renewal_operation()],
                cover_actors:           std::collections::HashMap::new(),
                recoverable_operations: Vec::new(),
                action:                 (),
            },
            |(), state, _| {
                assert_eq!(u64::from(state.generation()), 1);
                assert!(matches!(
                    competing.try_lock(),
                    Err(std::fs::TryLockError::WouldBlock)
                ));
                Ok::<(), std::io::Error>(())
            },
            |(), state, _| {
                competing
                    .try_lock()
                    .expect("report builder should not retain the mutation lock");
                assert_eq!(u64::from(state.generation()), 1);
                competing.unlock()
            },
        )?;
        Ok(())
    }

    #[test]
    fn journal_movement_reads_no_records_and_detects_unpublished_appends()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let initial = ledger.current_journal_position()?;
        let projection_before = fs::read(&ledger.paths.projection)?;
        // Movement detection does not decode even a complete malformed record.
        fs::write(&ledger.paths.journal, b"invalid journal record\n")?;
        let appended = ledger.current_journal_position()?;
        assert_ne!(appended, initial);
        assert_eq!(fs::read(&ledger.paths.projection)?, projection_before);
        assert!(ledger.read_validated_journal().is_err());
        fs::remove_file(&ledger.paths.projection)?;
        assert_ne!(ledger.current_journal_position()?, appended);
        assert!(!ledger.paths.projection.exists());
        Ok(())
    }

    #[test]
    fn rejected_reconciliation_does_not_append_or_run_its_committed_action() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");
        let before = fs::read(&ledger.paths.journal).expect("journal should read");
        let mut committed = false;
        let result = ledger
            .transact_reconciliation(
                WorktreeId::new(),
                CoordinationRunId::new(),
                |_| super::ReconciliationValidation::Reject("rewrite subject changed"),
                |(): (), _, _| {
                    committed = true;
                    Ok::<(), std::convert::Infallible>(())
                },
            )
            .expect("rejected validation should return without mutation");
        assert!(matches!(
            result,
            LedgerReconciliationOutcome::Rejected("rewrite subject changed")
        ));
        assert!(!committed);
        assert_eq!(
            fs::read(&ledger.paths.journal).expect("journal should read"),
            before
        );
    }

    #[test]
    fn lock_free_read_retries_a_projection_published_after_journal_replay() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");
        let repository_id = ledger.repository_identity().expect("identity should read");
        let operation = renewal_operation();
        let mut attempts = 0;
        let record_count = super::retry_concurrent_projection_publication(|| {
            attempts += 1;
            let replay = super::Journal::replay_read_only(&ledger.paths.journal)?;
            if attempts == 1 {
                ledger
                    .transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                        TransactionValidation::<()>::Append(Box::new(operation.clone()))
                    })
                    .expect("concurrent publication should append");
            }
            super::projection::read_validated(&ledger.paths.projection, repository_id, &replay)?;
            Ok(replay.record_count)
        })
        .expect("fresh journal and projection should agree");
        assert_eq!(attempts, 2);
        assert_eq!(record_count, 1);
        let events = journal::complete_record_events(
            &fs::read(&ledger.paths.journal).expect("journal should read"),
        )
        .expect("journal should decode");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].operation, operation);
    }

    #[test]
    fn a_read_continues_after_successive_replacements_of_the_journal() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");
        let journal = &ledger.paths.journal;
        let mut attempts = 0;
        super::retry_concurrent_projection_publication(|| {
            attempts += 1;
            let source = super::JournalReplaySource::open(journal)?;
            let replay = super::Journal::replay_read_only(journal)?;
            if attempts <= SUCCESSIVE_JOURNAL_REPLACEMENTS {
                test_support::replace_journal(journal);
            }
            ledger.validate_replay_source(&source, replay.end_offset)
        })
        .expect("the read after the last replacement should be valid");
        assert_eq!(attempts, SUCCESSIVE_JOURNAL_REPLACEMENTS + 1);
    }

    #[test]
    fn a_journal_that_is_replaced_in_each_read_is_an_error() {
        let mut attempts = 0;
        let result = super::retry_concurrent_projection_publication::<()>(|| {
            attempts += 1;
            Err(LedgerError::JournalReplaced("/journal".into()))
        });
        assert_eq!(attempts, REPLACED_JOURNAL_READ_ATTEMPTS);
        assert!(matches!(result, Err(LedgerError::JournalReplaced(_))));
    }

    #[test]
    fn each_entry_point_reads_a_replaced_journal_up_to_the_limit_once()
    -> Result<(), Box<dyn std::error::Error>> {
        type EntryPoint = fn(&Ledger) -> Result<(), LedgerError>;

        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let entry_points: [(&str, EntryPoint); 4] = [
            ("read_validated_journal", |ledger| {
                ledger.read_validated_journal().map(drop)
            }),
            ("with_validated_reservation_facts", |ledger| {
                ledger.with_validated_reservation_facts(|_, _| ())
            }),
            ("read_drift_reservations", |ledger| {
                ledger.read_drift_reservations(|_, _| ())
            }),
            ("prepare_mutation", |ledger| {
                ledger
                    .prepare_mutation(MUTATING_VERB_CONTENTION_TOLERANCE, |_| ())
                    .map(drop)
            }),
        ];
        for (name, read) in entry_points {
            assert_reads_up_to_the_limit_once(name, || read(&ledger));
        }
        Ok(())
    }

    /// The kept replay makes the first read of the mutation a refresh in `prepare_with_lock`.
    #[test]
    fn a_mutation_with_a_kept_replay_reads_a_replaced_journal_up_to_the_limit_once()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open_for_drift(&WorktreeContext::discover(repository.path())?)?;
        ledger.read_drift_reservations(|_, _| ())?;
        test_support::replace_journal(&ledger.paths.journal);
        let mut validations = 0;
        assert_reads_up_to_the_limit_once("prepare_mutation", || {
            ledger
                .prepare_mutation(MUTATING_VERB_CONTENTION_TOLERANCE, |_| validations += 1)
                .map(drop)
        });
        assert_eq!(validations, 0);
        Ok(())
    }

    fn assert_reads_up_to_the_limit_once(
        name: &str,
        read: impl FnOnce() -> Result<(), LedgerError>,
    ) {
        JOURNAL_REPLACEMENT.set(JournalReplacement::InEachRead { reads: 0 });
        let result = read();
        let replacement = JOURNAL_REPLACEMENT.replace(JournalReplacement::Off);
        assert!(
            matches!(result, Err(LedgerError::JournalReplaced(_))),
            "{name}"
        );
        assert_eq!(
            replacement,
            JournalReplacement::InEachRead {
                reads: REPLACED_JOURNAL_READ_ATTEMPTS,
            },
            "{name}"
        );
    }

    #[test]
    fn lock_free_read_bounds_cache_ahead_retries_and_preserves_other_failures() {
        let mut attempts = 0;
        let result = super::retry_concurrent_projection_publication::<()>(|| {
            attempts += 1;
            Err(LedgerError::Projection(ProjectionError::CacheAhead(
                "/projection".into(),
            )))
        });
        assert_eq!(attempts, PROJECTION_READ_ATTEMPTS);
        assert!(matches!(
            result,
            Err(LedgerError::Projection(ProjectionError::CacheAhead(_)))
        ));
        attempts = 0;
        let result = super::retry_concurrent_projection_publication::<()>(|| {
            attempts += 1;
            Err(LedgerError::Projection(
                ProjectionError::JournalFingerprintMismatch("/projection".into()),
            ))
        });
        assert_eq!(attempts, 1);
        assert!(matches!(
            result,
            Err(LedgerError::Projection(
                ProjectionError::JournalFingerprintMismatch(_)
            ))
        ));
    }

    #[test]
    fn concurrent_mutations_append_without_losing_either_record() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Arc::new(Ledger::open(repository.path()).expect("ledger should open"));
        let first_writer = append_renewal(Arc::clone(&ledger));
        let second_writer = append_renewal(Arc::clone(&ledger));

        assert!(first_writer.join().is_ok_and(|result| result.is_ok()));
        assert!(second_writer.join().is_ok_and(|result| result.is_ok()));
        let journal = fs::read_to_string(&ledger.paths.journal).expect("journal should read");
        assert_eq!(journal.lines().count(), 2);
        let ledger_repo_instance_id = fs::read_to_string(&ledger.paths.repo_instance_id)
            .expect("repository identity should read")
            .trim()
            .parse::<RepoInstanceId>()
            .expect("repository identity should parse");
        for journal_record in journal.lines() {
            let journal_event = serde_json::from_str::<JournalEvent>(journal_record)
                .expect("journal record should deserialize");
            assert_eq!(journal_event.actor.repository, ledger_repo_instance_id);
        }

        let projection_path = ledger.paths.projection.clone();
        let original_projection = fs::read(&projection_path).expect("projection should read");
        fs::remove_file(&projection_path).expect("projection should delete");
        Ledger::repair_projection(repository.path()).expect("projection should rebuild");
        assert_eq!(
            fs::read(projection_path).expect("rebuilt projection should read"),
            original_projection
        );
    }

    fn replayed_edge_count(ledger: &Ledger) -> Result<usize, Box<dyn std::error::Error>> {
        let journal = ledger.read_validated_journal()?;
        let graph = crate::edge::OrderingGraph::replay(
            &journal.coordination_events,
            journal.reservations?.checkpoint(),
        )?;
        Ok(graph.edge_count())
    }

    #[test]
    fn ordering_admission_reuses_the_transaction_graph_without_rechecking_at_append()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let holder = crate::ids::ReservationId::new();
        ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
            TransactionValidation::<()>::Append(Box::new(ordering_claim(
                repository.path(),
                holder,
                TestClaimOrdering::Unordered,
            )))
        })?;
        let requester = crate::ids::ReservationId::new();
        let operation = ordering_claim(
            repository.path(),
            requester,
            TestClaimOrdering::After(holder),
        );
        let before = crate::edge::ordering_work();
        let appended = ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |state| {
            state
                .ordering_graph()
                .expect("claim binding should read the graph");
            let checked = crate::edge::CycleFreeOrderingOperation::check(&state, operation.clone())
                .expect("ordered claim should be admitted");
            TransactionValidation::<()>::AppendChecked(Box::new(checked))
        })?;
        assert!(matches!(
            appended,
            LedgerTransactionOutcome::Appended { .. }
        ));
        let after = crate::edge::ordering_work();
        assert_eq!(after.graph_replays - before.graph_replays, 1);
        assert_eq!(after.cycle_checks - before.cycle_checks, 1);

        let successor = crate::ids::ReservationId::new();
        let operation = ordering_claim(
            repository.path(),
            successor,
            TestClaimOrdering::After(requester),
        );
        let before = crate::edge::ordering_work();
        let appended = ledger.transact_with_committed_action(
            WorktreeId::new(),
            CoordinationRunId::new(),
            |state| {
                state
                    .ordering_graph()
                    .expect("named claim binding should read the graph");
                let checked =
                    crate::edge::CycleFreeOrderingOperation::check(&state, operation.clone())
                        .expect("named ordering should be admitted");
                CommittedActionValidation::<(), ()>::AppendChecked {
                    operation: Box::new(checked),
                    action:    (),
                }
            },
            Ok::<_, std::io::Error>,
        )?;
        assert!(matches!(
            appended,
            LedgerCommittedActionOutcome::Appended { .. }
        ));
        let after = crate::edge::ordering_work();
        assert_eq!(after.graph_replays - before.graph_replays, 1);
        assert_eq!(after.cycle_checks - before.cycle_checks, 1);
        assert_eq!(replayed_edge_count(&ledger)?, 2);
        Ok(())
    }

    #[test]
    fn recorded_ordering_cycle_remains_a_replay_failure() -> Result<(), Error> {
        let error = super::ordering_declaration_transaction_error(
            Path::new("/ledger"),
            OrderingDeclarationError::Replay(EdgeReplayError::Cycle),
        );
        let output = OutputEnvelope::transaction_error(CommandVerb::Sequence, &error);
        let envelope = serde_json::to_value(output)?;
        assert_eq!(envelope["status"], "ledger_unreadable");
        assert_eq!(envelope["exit_code"], 4);
        assert_eq!(
            envelope["message"],
            format!(
                "cargo-berth sequence failed. ordering replay failed for /ledger/{}: replayed ordering edges contain a cycle. Review the cycle. Run `cargo-berth init --repair-ordering-cycle --json` to retire the edge that closes it.",
                super::JOURNAL_FILE_NAME
            )
        );
        Ok(())
    }

    fn assert_cycle_response(error: LedgerTransactionError, message: &str) -> Result<(), Error> {
        let output = ReconcileError::Transaction(error).into_output(CommandVerb::Sequence);
        let envelope = serde_json::to_value(output)?;
        assert_eq!(envelope["status"], "ordering_cycle");
        assert_eq!(envelope["exit_code"], 2);
        assert_eq!(
            envelope["message"],
            format!(
                "{message}. Run `cargo-berth board --json` to inspect the reservations and their order."
            )
        );
        Ok(())
    }

    #[test]
    fn ordering_batches_extend_one_graph_and_refuse_the_first_cycle()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let ids = [
            crate::ids::ReservationId::new(),
            crate::ids::ReservationId::new(),
            crate::ids::ReservationId::new(),
        ];
        for id in ids {
            ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                TransactionValidation::<()>::Append(Box::new(ordering_claim(
                    repository.path(),
                    id,
                    TestClaimOrdering::Unordered,
                )))
            })?;
        }
        let operations = ids
            .into_iter()
            .zip(ids.into_iter().cycle().skip(1))
            .map(|(predecessor, successor)| JournalOperation::Sequence {
                predecessor,
                successor,
                edge_id: crate::ids::EdgeId::new(),
                scopes: crate::ledger::ReservationScopeSet::try_from(vec![
                    crate::ledger::ReservationScope {
                        path: "shared.rs".parse().expect("scope path should parse"),
                        kind: crate::ledger::ScopeKind::File,
                    },
                ])
                .expect("shared scope should be nonempty"),
                reason: "order shared work".parse().expect("reason should parse"),
            })
            .collect::<Vec<_>>();
        let journal = fs::read(&ledger.paths.journal)?;
        let before = crate::edge::ordering_work();
        let result = ledger.transact_reconciliation(
            WorktreeId::new(),
            CoordinationRunId::new(),
            |_| super::ReconciliationValidation::<(), ()>::Apply {
                operations:             operations.clone(),
                cover_actors:           std::collections::HashMap::new(),
                recoverable_operations: vec![],
                action:                 (),
            },
            |(), _, _| Ok::<_, std::io::Error>(()),
        );
        let Err(super::LedgerCommittedActionError::Transaction(
            error @ LedgerTransactionError::ProposedOrderingCycle(..),
        )) = result
        else {
            panic!("expected a proposed ordering cycle")
        };
        let message = format!(
            "proposed ordering edge {} -> {} creates a cycle",
            ids[2], ids[0]
        );
        assert_eq!(error.to_string(), message);
        assert_cycle_response(error, &message)?;
        let after = crate::edge::ordering_work();
        assert_eq!(after.graph_replays - before.graph_replays, 1);
        assert_eq!(after.cycle_checks - before.cycle_checks, operations.len());
        assert_eq!(fs::read(&ledger.paths.journal)?, journal);
        ledger.transact_reconciliation(
            WorktreeId::new(),
            CoordinationRunId::new(),
            |_| super::ReconciliationValidation::<(), ()>::Apply {
                operations:             operations[..2].to_vec(),
                cover_actors:           std::collections::HashMap::new(),
                recoverable_operations: vec![],
                action:                 (),
            },
            |(), _, _| Ok::<_, std::io::Error>(()),
        )?;
        assert_eq!(replayed_edge_count(&ledger)?, 2);
        let JournalOperation::Sequence { edge_id, .. } = &operations[0] else {
            return Err("expected a sequence".into());
        };
        let repeated = ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
            TransactionValidation::<()>::Append(Box::new(operations[0].clone()))
        });
        let Err(LedgerTransactionError::LedgerUnreadable(error @ LedgerError::OrderingReplay(..))) =
            repeated
        else {
            return Err("expected duplicate edge rejection".into());
        };
        assert_eq!(
            error.to_string(),
            format!(
                "ordering replay failed for {}: ordering edge id {edge_id} appears more than once",
                ledger.journal_path().display()
            )
        );
        Ok(())
    }

    /// The relationship recorded by the cost-test claim fixture.
    #[derive(Clone, Copy)]
    enum TestClaimOrdering {
        Unordered,
        After(ReservationId),
    }

    fn ordering_claim(
        root: &Path,
        id: ReservationId,
        ordering: TestClaimOrdering,
    ) -> JournalOperation {
        let head = test_support::claim_base(root);
        let authorization = match ordering {
            TestClaimOrdering::Unordered => serde_json::json!({ "kind": "no_conflict" }),
            TestClaimOrdering::After(holder) => serde_json::json!({
                "kind": "sequence_per_holder", "reason": "order shared work", "replaced_orderings": [],
                "overlaps": [{ "reservation_id": holder, "scope_revision": [{ "path": "shared.rs", "kind": "file" }], "scopes": [{ "path": "shared.rs", "kind": "file" }] }],
                "holders": [{ "blocker": holder, "direction": "holder_before_requester", "edge_id": crate::ids::EdgeId::new() }],
            }),
        };
        serde_json::from_value(serde_json::json!({
            "op": "claim", "reservation_id": id, "scopes": [{ "path": "shared.rs", "kind": "file" }],
            "source": { "kind": "explicit" }, "purpose": { "kind": "not_provided_by_caller" },
            "trunk_at_claim": "1111111111111111111111111111111111111111",
            "head_snapshot": { "kind": "branch", "full_ref": "refs/heads/lane", "head": head },
            "phase_start_head": "1111111111111111111111111111111111111111",
            "worktree_root": root, "worktree_administrative_locator": "main",
            "authorization": authorization, "coordination_identity_provenance": "not_presented",
        })).expect("ordering claim fixture should decode")
    }

    #[test]
    fn validation_controls_whether_exactly_one_record_is_appended() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");
        let journal_before = fs::read(&ledger.paths.journal).expect("journal should read");
        let projection_before = fs::read(&ledger.paths.projection).expect("projection should read");

        let rejected = ledger
            .transact(WorktreeId::new(), CoordinationRunId::new(), |state| {
                assert_eq!(state.coordination_events(), []);
                assert_eq!(u64::from(state.generation()), 0);
                assert_eq!(u64::from(state.journal_end_offset()), 0);
                TransactionValidation::Reject("overlap")
            })
            .expect("semantic rejection should not be a ledger failure");

        assert!(matches!(
            rejected,
            LedgerTransactionOutcome::Rejected("overlap")
        ));
        assert_eq!(
            fs::read(&ledger.paths.journal).expect("journal should reread"),
            journal_before
        );
        assert_eq!(
            fs::read(&ledger.paths.projection).expect("projection should reread"),
            projection_before
        );

        let appended = ledger
            .transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                TransactionValidation::<()>::Append(Box::new(renewal_operation()))
            })
            .expect("approved transaction should append");

        assert!(matches!(
            &appended,
            LedgerTransactionOutcome::Appended { .. }
        ));
        let LedgerTransactionOutcome::Appended { event, .. } = appended else {
            return;
        };
        assert_eq!(u64::from(event.projection_generation), 1);
        assert_eq!(
            fs::read_to_string(&ledger.paths.journal)
                .expect("journal should read")
                .lines()
                .count(),
            1
        );
        let projection: Value = serde_json::from_slice(
            &fs::read(&ledger.paths.projection).expect("projection should read"),
        )
        .expect("projection should decode");
        assert_eq!(projection["generation"], 1);
    }

    #[test]
    fn already_satisfied_actions_keep_the_journal_unchanged_and_consume_under_lock()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let ledger = Ledger::open(repository.path())?;
        let before = fs::read(&ledger.paths.journal)?;
        let competing_lock = fs::File::options()
            .read(true)
            .write(true)
            .open(&ledger.paths.lock)?;
        let output = ledger.transact_with_committed_action_and_consume_locked_outcome(
            WorktreeId::new(),
            CoordinationRunId::new(),
            |_| CommittedActionValidation::<(), _>::AlreadySatisfied("selected reservation"),
            |selection| {
                assert!(matches!(
                    competing_lock.try_lock(),
                    Err(std::fs::TryLockError::WouldBlock)
                ));
                Ok::<_, std::io::Error>(selection)
            },
            |outcome| {
                assert!(matches!(
                    competing_lock.try_lock(),
                    Err(std::fs::TryLockError::WouldBlock)
                ));
                match outcome {
                    LedgerCommittedActionOutcome::AlreadySatisfied { output, .. } => Ok(output),
                    LedgerCommittedActionOutcome::Appended { .. }
                    | LedgerCommittedActionOutcome::Rejected(()) => {
                        Err("satisfied validation should not append or reject")
                    },
                }
            },
        )??;
        assert_eq!(output, "selected reservation");
        assert_eq!(fs::read(&ledger.paths.journal)?, before);
        Ok(())
    }

    #[test]
    fn committed_actions_run_after_append_while_the_mutation_lock_is_held() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");
        let competing_lock = fs::File::options()
            .read(true)
            .write(true)
            .open(&ledger.paths.lock)
            .expect("competing lock descriptor should open");

        let outcome = ledger
            .transact_with_committed_action(
                WorktreeId::new(),
                CoordinationRunId::new(),
                |_| CommittedActionValidation::<(), ()>::Append {
                    operation: Box::new(renewal_operation()),
                    action:    (),
                },
                |()| {
                    let contention = competing_lock.try_lock();
                    assert!(
                        matches!(contention, Err(std::fs::TryLockError::WouldBlock)),
                        "the committed action must retain the mutation lock"
                    );
                    Ok::<(), std::io::Error>(())
                },
            )
            .expect("committed action transaction should succeed");

        assert!(matches!(
            outcome,
            LedgerCommittedActionOutcome::Appended { output: (), .. }
        ));
        assert_eq!(
            fs::read_to_string(&ledger.paths.journal)
                .expect("journal should read")
                .lines()
                .count(),
            1
        );
    }

    #[test]
    fn crate_visible_transaction_types_support_a_validator() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");

        let outcome = sibling_style_validator::append_bypass(&ledger)
            .expect("crate-visible validator should append");

        assert!(matches!(
            outcome,
            LedgerTransactionOutcome::Appended { event, .. }
                if matches!(
                    event.operation,
                    JournalOperation::Bypass {
                        action: BypassedAction::Editing,
                        ..
                    }
                )
        ));
    }

    #[test]
    fn opening_requires_an_initialized_ledger_and_accepts_nested_callers() {
        let repository = test_support::scratch_repository();
        let ledger_directory = repository.path().join(".git").join("cargo-berth");

        let result = Ledger::open(repository.path());
        assert_eq!(
            result.as_ref().err().map(ToString::to_string),
            Some(format!(
                "The cargo-berth ledger at {} is not initialized. Run cargo-berth init and retry.",
                repository
                    .path()
                    .canonicalize()
                    .expect("repository path")
                    .join(".git/cargo-berth")
                    .display()
            ))
        );
        assert!(matches!(result, Err(LedgerError::NotInitialized(_))));
        assert!(!ledger_directory.exists());

        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let nested_directory = repository.path().join("crates").join("nested");
        fs::create_dir_all(&nested_directory).expect("nested directory should exist");
        assert!(Ledger::open(&nested_directory).is_ok());
    }

    #[test]
    fn oversized_records_are_correctable_input_not_unreadable_state() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");

        let result = ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
            TransactionValidation::<()>::Append(Box::new(
                JournalOperation::ForcedIntegrationPermit {
                    permit_id:      crate::ids::ForcedIntegrationPermitId::new(),
                    reservation_id: ReservationId::new(),
                    reason:         "x"
                        .repeat(MAXIMUM_JOURNAL_RECORD_BYTES)
                        .parse::<ForcedIntegrationReason>()
                        .expect("oversized reason should remain non-empty"),
                    skipped_holds:  SkippedIntegrationHoldSet::OrderingEdges {
                        edges: vec![super::super::journal::SkippedOrderingEdge {
                            edge_id:     crate::ids::EdgeId::new(),
                            predecessor: ReservationId::new(),
                        }],
                    },
                },
            ))
        });

        let Err(
            error @ LedgerTransactionError::CorrectableInput(
                CorrectableTransactionInput::RecordTooLarge {
                    bytes,
                    maximum_bytes,
                    ..
                },
            ),
        ) = &result
        else {
            panic!("expected an oversized journal record");
        };
        assert_eq!(
            error.to_string(),
            format!(
                "The proposed reservation record for {} has {bytes} bytes. The limit is {maximum_bytes} bytes. Reduce its scopes or shorten its provenance and purpose. Then retry.",
                ledger.journal_path().display()
            )
        );
        assert_eq!(
            fs::read_to_string(&ledger.paths.journal).expect("journal should read"),
            ""
        );
    }

    /// A key whose own path lists are empty, isolating the extent's scopes as what grows.
    fn empty_merge_extent_key() -> MergeExtentKey {
        MergeExtentKey {
            left_branch:       None,
            reservation_group: HolderMergeExtentCoverage::FullHolder,
            trunk:             GitObjectId::from_str(&"a".repeat(40))
                .expect("trunk oid should parse"),
            head:              GitObjectId::from_str(&"b".repeat(40))
                .expect("head oid should parse"),
            working_tree:      WorkingTreeFingerprint {
                tracked_paths:   Vec::new(),
                untracked_paths: Vec::new(),
            },
        }
    }

    /// Paths shaped like a real branch surface, which is what makes these records grow.
    fn oversized_observed_scopes(count: usize) -> Vec<ReservationScope> {
        (0..count)
            .map(|index| ReservationScope {
                path: ReservationScopePath::from_str(&format!(
                    "crates/cargo-berth/src/observed/module_{index}/source.rs"
                ))
                .expect("generated scope path should parse"),
                kind: ScopeKind::File,
            })
            .collect()
    }

    #[test]
    fn an_observed_branch_surface_records_past_the_caller_correctable_limit() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");

        // Wider than the reporting repository's 203-path extent, so the record this appends is
        // well past MAXIMUM_JOURNAL_RECORD_BYTES and would once have failed the whole transaction.
        let scopes = oversized_observed_scopes(400);
        let extent = MergeExtent::derived(empty_merge_extent_key(), scopes.clone());

        let result = ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
            TransactionValidation::<()>::Append(Box::new(
                JournalOperation::HolderMergeExtentObserved {
                    extent:       extent.clone(),
                    reservations: ObservedReservation {
                        reservation_id: ReservationId::new(),
                        run_status:     ReservationRunStatus::default(),
                    }
                    .into(),
                },
            ))
        });

        assert!(
            result.is_ok(),
            "a derived branch surface must record rather than stop the repository"
        );
        let journal = fs::read_to_string(&ledger.paths.journal).expect("journal should read");
        assert!(
            journal.len() > MAXIMUM_JOURNAL_RECORD_BYTES,
            "the appended record should exceed the caller-correctable limit"
        );
        // Every observed path is present: a surface recorded short would protect less than it
        // observed, which under-refuses and lets two worktrees write the same file.
        for scope in &scopes {
            assert!(
                journal.contains(&scope.path.to_string()),
                "the recorded extent dropped {scope:?}"
            );
        }
    }

    #[test]
    fn a_derived_record_past_its_own_ceiling_is_not_reported_as_caller_input() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");

        let component_bytes = 4 * MAXIMUM_JOURNAL_RECORD_BYTES;
        let long_component = "x".repeat(component_bytes);
        let scope_count = MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES / component_bytes + 1;
        let scopes = (0..scope_count)
            .map(|index| ReservationScope {
                path: ReservationScopePath::from_str(&format!("observed/{index}/{long_component}"))
                    .expect("long observed path should parse"),
                kind: ScopeKind::File,
            })
            .collect();
        let extent = MergeExtent::derived(empty_merge_extent_key(), scopes);

        let result = ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
            TransactionValidation::<()>::Append(Box::new(
                JournalOperation::HolderMergeExtentObserved {
                    extent:       extent.clone(),
                    reservations: ObservedReservation {
                        reservation_id: ReservationId::new(),
                        run_status:     ReservationRunStatus::default(),
                    }
                    .into(),
                },
            ))
        });

        // The ceiling still exists, so a runaway is caught -- but it is not the caller's to
        // correct, and reporting it as correctable input is what once told a session to
        // reduce scopes it had never declared.
        let Err(
            error @ LedgerTransactionError::DerivedRecordTooLarge {
                bytes,
                maximum_bytes,
                ..
            },
        ) = &result
        else {
            panic!("expected an oversized journal record");
        };
        assert_eq!(
            error.to_string(),
            format!(
                "The record for {} has {bytes} bytes. Repository evidence exceeds the {maximum_bytes}-byte limit. You cannot reduce this record by changing your claim. Report the oversized repository evidence.",
                ledger.journal_path().display()
            )
        );
    }

    #[test]
    fn rejected_transaction_rebuilds_a_stale_projection() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");
        let mut unpublished_transaction = ledger
            .prepare_mutation(super::MUTATING_VERB_CONTENTION_TOLERANCE, |_| ())
            .map(|(transaction, ())| transaction)
            .expect("unpublished transaction should begin");
        unpublished_transaction
            .append(
                WorktreeId::new(),
                CoordinationRunId::new(),
                unpublished_transaction
                    .admit(super::PreparedOperationSessionChange {
                        operation:   renewal_operation(),
                        publication: super::PreparedSessionMappingPublication::Unchanged,
                    })
                    .expect("legacy renewal should be admitted"),
            )
            .expect("record should append before publication");
        std::mem::drop(unpublished_transaction);

        let mut record_was_visible = false;
        let outcome = ledger
            .transact(WorktreeId::new(), CoordinationRunId::new(), |state| {
                record_was_visible = u64::from(state.journal_end_offset()) > 0;
                TransactionValidation::Reject(())
            })
            .expect("next reader should replay journal truth");

        assert!(record_was_visible);
        assert!(matches!(outcome, LedgerTransactionOutcome::Rejected(())));
        let journal = fs::read(&ledger.paths.journal).expect("journal should read");
        let projection: Value = serde_json::from_slice(
            &fs::read(&ledger.paths.projection).expect("projection should read"),
        )
        .expect("projection should decode");
        assert_eq!(projection["generation"], 1);
        assert_eq!(projection["journal_end_offset"], journal.len());
        assert!(projection.get("events").is_none());
        assert_eq!(
            projection
                .as_object()
                .expect("projection should be an object")
                .len(),
            5
        );
    }

    #[test]
    fn projection_reads_validate_both_generation_and_journal_byte_offset() {
        for field in ["generation", "journal_end_offset"] {
            let repository = test_support::scratch_repository();
            Ledger::initialize(repository.path()).expect("ledger should initialize");
            let ledger = Ledger::open(repository.path()).expect("ledger should open");
            let mut projection: Value = serde_json::from_slice(
                &fs::read(&ledger.paths.projection).expect("projection should read"),
            )
            .expect("projection should decode");
            projection[field] = serde_json::json!(1);
            fs::write(
                &ledger.paths.projection,
                serde_json::to_vec_pretty(&projection).expect("projection should encode"),
            )
            .expect("projection should write");

            assert!(matches!(
                ledger
                    .prepare_mutation(super::MUTATING_VERB_CONTENTION_TOLERANCE, |_| ())
                    .map(|(transaction, ())| transaction),
                Err(LedgerError::Projection(ProjectionError::CacheAhead(_)))
            ));
        }
    }

    #[test]
    fn projection_repair_and_reinitialization_remove_the_replay_checkpoint() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");

        Ledger::repair_projection(repository.path())
            .expect("repair should accept a ledger without a checkpoint");
        fs::write(&ledger.paths.replay_checkpoint, b"stale").expect("checkpoint should write");
        Ledger::repair_projection(repository.path()).expect("projection should rebuild");
        assert!(!ledger.paths.replay_checkpoint.exists());

        fs::write(&ledger.paths.replay_checkpoint, b"stale").expect("checkpoint should write");
        Ledger::reinitialize_after_review(repository.path()).expect("ledger should reinitialize");
        assert!(!ledger.paths.replay_checkpoint.exists());
    }

    #[test]
    fn reinitialization_removes_the_counts_of_the_discarded_journal() {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path()).expect("ledger should initialize");
        let ledger = Ledger::open(repository.path()).expect("ledger should open");
        ledger
            .compact_journal()
            .expect("an empty journal should compact");
        let operations = ledger.paths.directory.join(JOURNAL_OPERATIONS_FILE_NAME);
        assert!(operations.exists());

        Ledger::reinitialize_after_review(repository.path()).expect("ledger should reinitialize");
        assert!(!operations.exists());
    }

    fn append_renewal(ledger: Arc<Ledger>) -> JoinHandle<Result<(), LedgerTransactionError>> {
        thread::spawn(move || {
            ledger
                .transact(WorktreeId::new(), CoordinationRunId::new(), |_| {
                    TransactionValidation::<()>::Append(Box::new(renewal_operation()))
                })
                .map(|_| ())
        })
    }

    fn renewal_operation() -> JournalOperation {
        JournalOperation::Renew {
            reservation_id: ReservationId::new(),
        }
    }

    mod sibling_style_validator {
        use crate::ids::CoordinationRunId;
        use crate::ids::WorktreeId;
        use crate::ledger::BypassCause;
        use crate::ledger::BypassOccurrenceTime;
        use crate::ledger::BypassRecording;
        use crate::ledger::BypassedAction;
        use crate::ledger::JournalOperation;
        use crate::ledger::Ledger;
        use crate::ledger::LedgerTransactionError;
        use crate::ledger::LedgerTransactionOutcome;
        use crate::ledger::TransactionValidation;

        pub(super) fn append_bypass(
            ledger: &Ledger,
        ) -> Result<LedgerTransactionOutcome<()>, LedgerTransactionError> {
            ledger.transact(WorktreeId::new(), CoordinationRunId::new(), |state| {
                assert_eq!(state.coordination_events(), []);
                assert_eq!(u64::from(state.generation()), 0);
                assert_eq!(u64::from(state.journal_end_offset()), 0);
                TransactionValidation::Append(Box::new(JournalOperation::Bypass {
                    action:          BypassedAction::Editing,
                    cause:           BypassCause::EnvironmentOverride {
                        bypassed_merge: crate::ledger::BypassedMergeIdentity::from_hook_token(
                            "ledger-append-test",
                        )
                        .expect("test bypass identity should be non-empty"),
                    },
                    occurrence_time: BypassOccurrenceTime::EventRecordedAt,
                    recording:       BypassRecording::Direct,
                }))
            })
        }
    }
}
