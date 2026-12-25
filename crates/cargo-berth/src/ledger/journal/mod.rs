//! The journal, append-only between compactions, and its complete version-one operation union.

mod checkpoint_coordination;
mod parallel_replay;

use std::collections::BTreeSet;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::fs::File;
use std::fs::Metadata;
use std::fs::OpenOptions;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::num::TryFromIntError;
use std::os::unix::fs::MetadataExt;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

pub(super) use checkpoint_coordination::CheckpointCoordinationRecord;
pub(super) use checkpoint_coordination::CheckpointOrderingRecord;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use super::FileOperationError;
use super::compaction::SupersededExtents;
use super::constants::CLAUDE_CODE_SESSION_ENVIRONMENT;
use super::constants::COORDINATION_RUN_ENVIRONMENT;
use super::constants::CREATE_JOURNAL;
use super::constants::CURRENT_SCHEMA_VERSION;
use super::constants::DELETE_CONTROL_BYTE;
use super::constants::GIT_COMMON_DIRECTORY_ENVIRONMENT;
use super::constants::GIT_DIRECTORY_ENVIRONMENT;
use super::constants::HARNESS_SESSION_ENVIRONMENT;
use super::constants::INSPECT_JOURNAL;
use super::constants::JOURNAL_FILE_NAME;
use super::constants::MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES;
use super::constants::MAXIMUM_JOURNAL_RECORD_BYTES;
use super::constants::MAXIMUM_RECORDED_IDENTITY_INPUT_VALUE_BYTES;
use super::constants::OPEN_JOURNAL;
use super::constants::READ_JOURNAL;
use super::constants::SEEK_JOURNAL;
use super::constants::SYNC_JOURNAL;
use super::constants::TRUNCATE_JOURNAL;
use super::error::LedgerError;
#[cfg(test)]
use super::handle;
use super::history::FinishedHistory;
use super::replay_checkpoint::PreparationWait;
#[cfg(test)]
use super::replay_checkpoint::ReplayCheckpoint;
use super::target::ClaimTarget;
use super::target::IntegrationTarget;
use super::target::TargetSource;
use crate::answer::ConflictAuthorization;
use crate::config::InitializationState;
use crate::coordination_identity::CoordinationIdentityProvenance;
use crate::edge::CycleClosingEdge;
use crate::edge::OrderingReason;
use crate::gate_timing::GateStep;
use crate::ids::CoordinationRunId;
use crate::ids::EdgeId;
use crate::ids::EventId;
use crate::ids::ForcedIntegrationPermitId;
use crate::ids::GitObjectId;
use crate::ids::InvalidGitObjectId;
use crate::ids::InvalidUuidV7;
use crate::ids::JournalByteOffset;
use crate::ids::ProjectionGeneration;
use crate::ids::RecordedAt;
use crate::ids::RepoInstanceId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::SchemaVersion;
use crate::ids::WireOrderedReservationIds;
use crate::ids::WorkPlanPhase;
use crate::ids::WorktreeId;
use crate::reservation::EditBlockingStatus;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::IntegrationProofSubjectRevision;
use crate::reservation::IntegrationWitness;
use crate::reservation::KeptWork;
use crate::reservation::KeptWorkRelease;
use crate::reservation::LiveReservationFacts;
use crate::reservation::MergeExtent;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::ReleaseDisposition;
use crate::reservation::Reservation;
use crate::reservation::ReservationConflict;
use crate::reservation::ReservationReplayError;
use crate::reservation::ReservationRunStatus;
use crate::reservation::RetainedReservationSet;
use crate::reservation::ScopedPatchEquivalenceVerdict;
use crate::reservation::ScopedPatchEvaluatorVersion;
use crate::reservation::SuccessorScopedPatchEquivalenceVerdict;
use crate::reservation::WorktreeRecoveryReason;
use crate::session;
use crate::session::HarnessSessionId;
use crate::session::HarnessSessionIdentity;

/// The authority recorded for a worktree ownership change.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum WorktreeRecoveryAudit {
    /// The existing replacement-worktree recovery command supplied no explanation.
    #[default]
    ReplacementWorktree,
    /// The actor confirmed that the old holder disappeared from this path.
    RecreatedHolder {
        /// The actor's explanation for the holder replacement.
        why: WorktreeRecoveryReason,
    },
}

/// One append-only fact in the shared coordination journal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct JournalEvent {
    /// The schema version required to interpret this fact.
    pub(super) schema_version:        SchemaVersion,
    /// The non-recyclable identity of this append.
    pub(super) event_id:              EventId,
    /// The coordination actor that recorded this fact.
    pub(crate) actor:                 JournalActor,
    /// The process inputs available when this mutation actor was resolved. A derived observation
    /// has none ([`JournalOperation::is_derived_observation`]).
    #[serde(
        default,
        skip_serializing_if = "JournalMutationIdentityInputs::was_unrecorded"
    )]
    identity_inputs:                  JournalMutationIdentityInputs,
    /// The resolved session that authorized this command.
    #[serde(
        default,
        skip_serializing_if = "ResolvedSessionAtMutation::was_unrecorded"
    )]
    resolved_session:                 ResolvedSessionAtMutation,
    /// The time this fact was recorded.
    pub(super) at:                    RecordedAt,
    /// The cache generation this append publishes.
    pub(super) projection_generation: ProjectionGeneration,
    /// The state transition this fact records.
    #[serde(flatten)]
    pub(crate) operation:             JournalOperation,
}

/// The version field that determines whether this binary can decode a journal record.
#[derive(Deserialize)]
struct JournalSchemaHeader {
    schema_version: SchemaVersion,
}

impl JournalEvent {
    /// Build a new journal fact for one mutation transaction.
    pub(super) fn for_operation(
        actor: JournalActor,
        projection_generation: ProjectionGeneration,
        operation: JournalOperation,
    ) -> Self {
        Self {
            schema_version: SchemaVersion::from(CURRENT_SCHEMA_VERSION),
            event_id: EventId::new(),
            actor,
            identity_inputs: JournalMutationIdentityInputs::for_operation(&operation),
            resolved_session: ResolvedSessionAtMutation::record(),
            at: RecordedAt::now(),
            projection_generation,
            operation,
        }
    }

    /// Return the durable identity of this journal fact.
    pub(crate) const fn event_id(&self) -> EventId { self.event_id }

    /// Return the session recorded when this event was appended.
    pub(crate) const fn harness_session(&self) -> Option<&HarnessSessionId> {
        match &self.resolved_session {
            ResolvedSessionAtMutation::Available { session_id } => Some(session_id),
            ResolvedSessionAtMutation::Unrecorded | ResolvedSessionAtMutation::Unavailable => None,
        }
    }

    /// Return the Claude Code session whose command appended this event.
    ///
    /// It can differ from [`Self::harness_session`]: `HARNESS_SESSION_ENVIRONMENT` names the
    /// work of one phase, and one session can claim under several of these names.
    pub(crate) fn claude_code_session(&self) -> Option<HarnessSessionId> {
        match &self.identity_inputs {
            JournalMutationIdentityInputs::Recorded {
                claude_code_session_id:
                    ClaudeCodeSessionAtMutation::Recorded(EnvironmentValueAtMutation::Utf8 { value }),
                ..
            } => value.parse().ok(),
            _ => None,
        }
    }

    /// Return when this journal fact was recorded.
    pub(crate) const fn recorded_at(&self) -> &RecordedAt { &self.at }

    /// Return the projection generation published by this journal fact.
    pub(crate) const fn projection_generation(&self) -> ProjectionGeneration {
        self.projection_generation
    }
}

/// The session selected by the process boundary, including hook payloads.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ResolvedSessionAtMutation {
    /// Older records do not identify the resolved session.
    #[default]
    Unrecorded,
    /// This command has no usable session.
    Unavailable,
    /// This command resolved one session.
    Available { session_id: HarnessSessionId },
}

impl ResolvedSessionAtMutation {
    const fn was_unrecorded(&self) -> bool { matches!(self, Self::Unrecorded) }

    fn record() -> Self {
        match session::current_process_harness_session() {
            HarnessSessionIdentity::Available {
                harness_session_id, ..
            } => Self::Available {
                session_id: harness_session_id,
            },
            HarnessSessionIdentity::Unavailable => Self::Unavailable,
        }
    }
}

/// The durable identity of the actor that made a journal mutation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct JournalActor {
    /// The clone-wide opaque repository identity.
    pub(crate) repository: RepoInstanceId,
    /// The opaque identity of the worktree making the mutation.
    pub(crate) worktree:   WorktreeId,
    /// The active coordination run in that worktree.
    pub(crate) run:        CoordinationRunId,
}

impl JournalActor {
    /// Return whether this record names the same worktree coordination run.
    pub(crate) fn has_coordination_identity(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
    ) -> bool {
        self.worktree == worktree_id && self.run == coordination_run_id
    }
}

/// The process inputs that can explain one journal mutation actor resolution.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum JournalMutationIdentityInputs {
    /// The record has no process inputs: it is a derived observation, or an older program wrote it.
    #[default]
    Unrecorded,
    /// The mutation captured the invocation, session, run, and Git environment inputs.
    Recorded {
        /// The process working directory at append time.
        invocation_directory:   InvocationDirectoryAtMutation,
        /// The bounded `CARGO_BERTH_SESSION_ID` process environment record.
        cargo_berth_session_id: EnvironmentValueAtMutation,
        /// The bounded `CLAUDE_CODE_SESSION_ID` process environment record.
        #[serde(
            default,
            skip_serializing_if = "ClaudeCodeSessionAtMutation::was_unrecorded"
        )]
        claude_code_session_id: ClaudeCodeSessionAtMutation,
        /// The bounded `CARGO_BERTH_RUN` process environment record.
        cargo_berth_run:        EnvironmentValueAtMutation,
        /// The bounded `GIT_DIR` process environment record.
        git_dir:                EnvironmentValueAtMutation,
        /// The bounded `GIT_COMMON_DIR` process environment record.
        git_common_dir:         EnvironmentValueAtMutation,
    },
}

impl JournalMutationIdentityInputs {
    /// The process inputs that a new record of `operation` keeps.
    fn for_operation(operation: &JournalOperation) -> Self {
        if operation.is_derived_observation() {
            Self::Unrecorded
        } else {
            Self::record()
        }
    }

    fn record() -> Self {
        Self::Recorded {
            invocation_directory:   InvocationDirectoryAtMutation::record(),
            cargo_berth_session_id: EnvironmentValueAtMutation::record(HARNESS_SESSION_ENVIRONMENT),
            claude_code_session_id: ClaudeCodeSessionAtMutation::record(),
            cargo_berth_run:        EnvironmentValueAtMutation::record(
                COORDINATION_RUN_ENVIRONMENT,
            ),
            git_dir:                EnvironmentValueAtMutation::record(GIT_DIRECTORY_ENVIRONMENT),
            git_common_dir:         EnvironmentValueAtMutation::record(
                GIT_COMMON_DIRECTORY_ENVIRONMENT,
            ),
        }
    }

    const fn was_unrecorded(&self) -> bool { matches!(self, Self::Unrecorded) }
}

/// The process working directory available when a journal mutation was appended.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum InvocationDirectoryAtMutation {
    /// The working directory was valid UTF-8 and is recorded exactly.
    Utf8 { path: String },
    /// The working directory exceeded the bounded diagnostic value budget.
    TooLong { observed_bytes: usize },
    /// The working directory was available but could not be represented as UTF-8.
    NonUtf8,
    /// The process no longer had a readable working directory.
    Unavailable { diagnostic: String },
}

impl InvocationDirectoryAtMutation {
    fn record() -> Self {
        std::env::current_dir().map_or_else(
            |error| Self::Unavailable {
                diagnostic: error.to_string(),
            },
            |path| {
                path.into_os_string()
                    .into_string()
                    .map_or(Self::NonUtf8, Self::from)
            },
        )
    }
}

impl From<String> for InvocationDirectoryAtMutation {
    fn from(path: String) -> Self {
        let observed_bytes = path.len();
        if recorded_json_string_contents_bytes(&path) > MAXIMUM_RECORDED_IDENTITY_INPUT_VALUE_BYTES
        {
            Self::TooLong { observed_bytes }
        } else {
            Self::Utf8 { path }
        }
    }
}

/// One process environment value available when a journal mutation was appended.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum EnvironmentValueAtMutation {
    /// The variable was absent from the process environment.
    Unset,
    /// The variable contained valid UTF-8 and is recorded exactly.
    Utf8 { value: String },
    /// The variable exceeded the bounded diagnostic value budget.
    TooLong { observed_bytes: usize },
    /// The variable was present but could not be represented as UTF-8.
    NonUtf8,
}

impl EnvironmentValueAtMutation {
    fn record(name: &str) -> Self {
        std::env::var_os(name).map_or(Self::Unset, |value| {
            value.into_string().map_or(Self::NonUtf8, Self::from)
        })
    }
}

impl From<String> for EnvironmentValueAtMutation {
    fn from(value: String) -> Self {
        let observed_bytes = value.len();
        if recorded_json_string_contents_bytes(&value) > MAXIMUM_RECORDED_IDENTITY_INPUT_VALUE_BYTES
        {
            Self::TooLong { observed_bytes }
        } else {
            Self::Utf8 { value }
        }
    }
}

/// The `CLAUDE_CODE_SESSION_ID` input of a recorded identity, absent from sets recorded before it.
///
/// A present value decodes through `From` as its [`EnvironmentValueAtMutation`], so a malformed
/// one reports that type's error. `untagged` governs only encoding: a recorded value is written
/// as that same tagged object, and the field omits an unrecorded one.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(from = "EnvironmentValueAtMutation", untagged)]
enum ClaudeCodeSessionAtMutation {
    /// The identity inputs were recorded before this variable was captured.
    #[default]
    #[serde(skip_serializing)]
    Unrecorded,
    /// The variable's state when the journal mutation was appended.
    Recorded(EnvironmentValueAtMutation),
}

impl ClaudeCodeSessionAtMutation {
    fn record() -> Self {
        Self::Recorded(EnvironmentValueAtMutation::record(
            CLAUDE_CODE_SESSION_ENVIRONMENT,
        ))
    }

    const fn was_unrecorded(&self) -> bool { matches!(self, Self::Unrecorded) }
}

impl From<EnvironmentValueAtMutation> for ClaudeCodeSessionAtMutation {
    fn from(value: EnvironmentValueAtMutation) -> Self { Self::Recorded(value) }
}

fn recorded_json_string_contents_bytes(value: &str) -> usize {
    value.bytes().fold(0, |encoded_bytes, byte| {
        let byte_contribution = match byte {
            b'\"' | b'\\' | b'\x08' | b'\x09' | b'\x0a' | b'\x0c' | b'\x0d' => 2,
            0..=0x1f => 6,
            _ => 1,
        };
        encoded_bytes.saturating_add(byte_contribution)
    })
}

/// The opaque UUID-v7 identity of one incursion incident.
#[derive(Clone, Copy, Debug, Eq, Hash, JsonSchema, PartialEq)]
#[schemars(transparent)]
pub(crate) struct IncursionIncidentId(#[schemars(with = "String")] Uuid);

impl IncursionIncidentId {
    /// Create a new non-recyclable incident identity.
    pub(crate) fn new() -> Self { Self(Uuid::now_v7()) }
}

impl Display for IncursionIncidentId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { self.0.fmt(formatter) }
}

impl FromStr for IncursionIncidentId {
    type Err = InvalidUuidV7;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let identifier = value.parse::<Uuid>().map_err(InvalidUuidV7::InvalidUuid)?;
        if identifier.get_version_num() != 7 {
            return Err(InvalidUuidV7::WrongVersion(identifier));
        }
        if identifier.get_variant() != uuid::Variant::RFC4122 {
            return Err(InvalidUuidV7::WrongVariant(identifier));
        }
        Ok(Self(identifier))
    }
}

impl Serialize for IncursionIncidentId {
    fn serialize<SerializerType>(
        &self,
        serializer: SerializerType,
    ) -> Result<SerializerType::Ok, SerializerType::Error>
    where
        SerializerType: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for IncursionIncidentId {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

macro_rules! declare_journal_operations {
    (
        $(#[$enum_metadata:meta])*
        $visibility:vis enum $name:ident { $($variants:tt)* }
    ) => {
        $(#[$enum_metadata])*
        $visibility enum $name { $($variants)* }
    };
}

declare_journal_operations! {
/// Every operation a journal can contain.
///
/// New behavior must use one of these variants. An unknown operation makes the
/// journal unreadable rather than replaying an incomplete state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum JournalOperation {
    /// Select an existing reservation for a harness session.
    SelectSessionReservation {
        session_id: HarnessSessionId,
        reservation_id: ReservationId,
    },
    /// Clear a session's selection without transferring ownership.
    ClearSessionSelection { session_id: HarnessSessionId },
    /// Record that the director assigned its source acquisition to a phase.
    DelegatePhaseReservation { delegation: Box<session::PhaseDelegation> },
    /// Select a target reservation and record the durable move receipt.
    RebindSessionReservation { receipt: Box<session::RebindReceipt> },
    /// Acquire a new reservation and any conflict answer that authorized it.
    Claim {
        /// The newly issued reservation identity.
        reservation_id:                  ReservationId,
        /// The paths claimed atomically by this reservation.
        scopes:                          ReservationScopeSet,
        /// How the claimant described the work that needs these paths.
        source:                          ClaimSource,
        /// The claimant's non-empty explanation of the work being protected.
        purpose:                         ReservationPurpose,
        /// The reservation's target commit against which later movement is measured.
        trunk_at_claim:                  TrunkObservationAtClaim,
        /// The selected local integration branch; absent on journals written before targets.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target:                          Option<Box<ClaimTarget>>,
        /// The branch or detached head observed when the reservation was acquired.
        head_snapshot:                   ClaimHeadSnapshot,
        /// The phase-start commit protected for later drift comparison.
        phase_start_head:                ProtectedPhaseStartHead,
        /// The canonical root used to validate the worktree during reconciliation.
        worktree_root:                   CanonicalWorktreeRoot,
        /// The locator used to find the worktree's administrative directory again.
        worktree_administrative_locator: WorktreeAdministrativeLocator,
        /// The overlap result that authorized this acquisition.
        authorization:                   Box<ConflictAuthorization>,
        /// Whether a caller presented the coordination identity this claim was made under.
        coordination_identity_provenance: CoordinationIdentityProvenance,
    },
    /// Record one reservation's branch protection observed under the reconciliation lock.
    ///
    /// Journals written before [`Self::HolderMergeExtentObserved`] hold this form, one record
    /// per reservation of the observed holder. Replay still reads it; nothing writes it.
    MergeExtentObserved {
        /// The holder whose branch surface was observed.
        reservation_id: ReservationId,
        /// Successful emptiness, exact paths, or retained evidence explaining a failed read.
        extent: crate::reservation::MergeExtent,
        /// Checkpoint and release determine mapping retirement, never merge emptiness alone.
        #[serde(default)]
        run_status: crate::reservation::ReservationRunStatus,
    },
    /// Record one holder checkout's branch protection, observed under the reconciliation lock,
    /// for every reservation of that holder whose recorded extent it replaces.
    ///
    /// Replay applies `extent` to each listed reservation in list order, exactly as one
    /// [`Self::MergeExtentObserved`] per reservation would.
    HolderMergeExtentObserved {
        /// Successful emptiness, exact paths, or retained evidence explaining a failed read.
        extent:       crate::reservation::MergeExtent,
        /// The holder's reservations receiving `extent`, each with its run status.
        reservations: ObservedReservationSet,
    },
    /// Enlarge only the run's editing scope and the answer authorizing that acquisition.
    Widen {
        /// The reservation receiving additional scopes.
        reservation_id:       ReservationId,
        /// The non-empty complete scopes added by this mutation.
        added_scopes:         ReservationScopeAdditionSet,
        /// Why the footprint expanded.
        cause:                WidenCause,
        /// The overlap result that authorized this widening.
        authorization:        ConflictAuthorization,
        /// The edit decision resulting from the enlarged footprint.
        edit_blocking_status: EditBlockingStatus,
    },
    /// Remove files that a drift check added and that hold no work of the reservation.
    Narrow {
        /// The active reservation that no longer holds the files.
        reservation_id: ReservationId,
        /// Every file that one drift check removed.
        removed_scopes: ReservationScopeRemovalSet,
    },
    /// Record the phase result used to protect an outstanding reservation.
    Checkpoint {
        /// The reservation entering its outstanding state.
        reservation_id: ReservationId,
        /// The completed work's protected commit.
        protected_tip:  ProtectedReservationTip,
        /// The trunk commit observed at the checkpoint.
        trunk_snapshot: GitObjectId,
        /// The files of the released commits that the reservation did not hold. Each of them must
        /// be on the target before the reservation ends as integrated.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        accepted_files: Vec<ReservationScopePath>,
    },
    /// Replace the comparison points after a rebase or trunk rewrite.
    Resnapshot {
        /// The reservation whose comparison data changed.
        reservation_id: ReservationId,
        /// The replacement state-specific comparison points.
        snapshot:       ReservationSnapshot,
    },
    /// Replace a live reservation's integration branch and comparison commit.
    Retarget {
        reservation_id: ReservationId,
        target: IntegrationTarget,
        source: TargetSource,
        target_commit: GitObjectId,
    },
    /// Assign the repository trunk to claims written before target recording.
    UnrecordedTargetsPinned {
        target: IntegrationTarget,
    },
    /// Mark a still-live reservation as recently active.
    Renew {
        /// The reservation receiving this renewal.
        reservation_id: ReservationId,
    },
    /// Record a confirmed terminal disposition for a reservation.
    Release {
        /// The reservation receiving this disposition.
        reservation_id: ReservationId,
        #[serde(flatten)]
        release:        JournalRelease,
    },
    /// Release a reservation after verifying its work head on the trunk.
    IntegrateAbsentHolder {
        /// The active reservation that has no checkpoint.
        reservation_id: ReservationId,
        /// The verified work head, trunk witness, and audit reason.
        evidence: crate::reservation::HolderIntegration,
    },
    /// Replace a released reservation's disposition after its git evidence was invalidated.
    ///
    /// The replacement is a verified `RewrittenIntegration`, or a user-confirmed `RetiredOrphan`
    /// for work that landed where git cannot match it.
    ReplaceReleaseDisposition {
        /// The reservation receiving the corrected disposition.
        reservation_id: ReservationId,
        /// The disposition retained as immutable history before this correction.
        superseded:     ReleaseDisposition,
        /// The disposition used by current replay state.
        replacement:    ReleaseDisposition,
    },
    /// Materialize a git evidence result for mutation-free edit checks.
    EvidenceRevalidated {
        /// The reservation whose evidence was revalidated.
        reservation_id:       ReservationId,
        /// The point-in-time result produced by git.
        status:               IntegrationEvidenceStatus,
        /// The edit decision produced when this evidence was recorded.
        edit_blocking_status: EditBlockingStatus,
    },
    /// Record one definitive scoped content comparison for an immutable proof subject.
    ScopedPatchEquivalenceChecked {
        /// The reservation whose protected content was checked.
        reservation_id: ReservationId,
        /// The semantic revision of the checked baseline, content, and scopes.
        subject:        IntegrationProofSubjectRevision,
        /// The commit of the reservation's integration target checked by git, or trunk's
        /// when that target no longer resolves.
        target:         GitObjectId,
        /// The definitive content verdict produced by the check.
        verdict:        ScopedPatchEquivalenceVerdict,
        /// The integration commit, defaulting to the evaluated target for older records.
        #[serde(default)]
        witness:        IntegrationWitness,
        /// The proof rules; absent on legacy records and omitted when legacy.
        #[serde(default, skip_serializing_if = "ScopedPatchEvaluatorVersion::is_legacy")]
        evaluator_version: ScopedPatchEvaluatorVersion,
    },
    /// Record a scoped comparison that produced no durable cache verdict.
    ScopedPatchComparisonAttempted {
        /// The reservation whose protected content was compared.
        reservation_id: ReservationId,
        /// The semantic revision of the compared baseline, content, and scopes.
        subject:        IntegrationProofSubjectRevision,
        /// The commit of the reservation's integration target supplied to the comparison, or
        /// trunk's when that target no longer resolves.
        target:         GitObjectId,
    },
    /// Record one definitive scoped-content verdict for a successor head.
    SuccessorScopedPatchEquivalenceChecked {
        /// The predecessor reservation whose protected content was checked.
        predecessor_reservation_id: ReservationId,
        /// The semantic revision of the checked baseline, content, and scopes.
        subject:                    IntegrationProofSubjectRevision,
        /// The successor head checked by git.
        successor_head:             GitObjectId,
        /// The definitive successor-incorporation verdict produced by the check.
        verdict:                    SuccessorScopedPatchEquivalenceVerdict,
        /// The proof rules; absent on legacy records and omitted when legacy.
        #[serde(default, skip_serializing_if = "ScopedPatchEvaluatorVersion::is_legacy")]
        evaluator_version: ScopedPatchEvaluatorVersion,
    },
    /// Record a successor comparison that produced no durable cache verdict.
    SuccessorScopedPatchComparisonAttempted {
        /// The predecessor reservation whose protected content was compared.
        predecessor_reservation_id: ReservationId,
        /// The semantic revision of the compared baseline, content, and scopes.
        subject:                    IntegrationProofSubjectRevision,
        /// The successor head supplied to the comparison.
        successor_head:             GitObjectId,
    },
    /// Record overlap answers a claim gave without acquiring a reservation.
    ///
    /// A `--defer` claim records one `Defer` per holder this way, and the repository's
    /// `default_answer = "first_ready"` records one `Override` per holder. Either answer protects
    /// no path from any lane: it only authorizes the answering worktree's edits on the answered
    /// scopes.
    Answer {
        /// The reservation and any session selection that accompany this answer.
        #[serde(flatten)]
        subject: AnswerSubject,
        /// The paths the claim named.
        scopes:         ReservationScopeSet,
        /// One answer per holder, each bound to the overlap observed under the ledger lock.
        authorizations: Vec<ConflictAuthorization>,
    },
    /// Record a check or claim refused because foreign reservations hold overlapping paths.
    ///
    /// The record's `actor` and `identity_inputs` name the requester. Replay reads it and
    /// changes no reservation, edge, answer or incident.
    OverlapRefused {
        /// The command whose request was refused.
        verb: RefusedVerb,
        /// The requested paths the refusal reported.
        scopes: ReservationScopeSet,
        /// Each foreign holder with the scopes of its own that overlap the request.
        holders: RefusingHolderSet,
    },
    /// Convert a previously recorded defer answer into an ordering edge.
    ResolveDefer {
        /// The reservation that had deferred the overlap decision.
        deferred_reservation_id: ReservationId,
        /// The reservation it deferred against.
        blocker_reservation_id:  ReservationId,
        /// The durable edge created by resolving the deferral.
        edge_id:                 EdgeId,
        /// The ordering chosen for the two reservations.
        direction:               OrderingDirection,
        /// The reason for choosing this ordering now.
        reason:                  OrderingReason,
    },
    /// Order two live reservations that no pending deferral joins.
    Sequence {
        /// The reservation whose protected work must be incorporated first.
        predecessor: ReservationId,
        /// The reservation held until it incorporates `predecessor`.
        successor:   ReservationId,
        /// The durable edge this operation creates.
        edge_id:     EdgeId,
        /// The paths the edge covers: an override answer's shared scopes between the pair, or
        /// the predecessor's reserved scopes when no answer joins them.
        scopes:      ReservationScopeSet,
        /// The reason for choosing this ordering.
        reason:      OrderingReason,
    },
    /// Retire exactly one cycle-closing ordering edge after explicit journal review.
    RetireCyclicOrderingEdge {
        /// The edge, its endpoints and the original declaration remain auditable.
        edge: CycleClosingEdge,
    },
    /// Record a write that entered scopes reserved by another worktree.
    Incursion {
        /// The durable identity used to answer this incident.
        incident_id:    IncursionIncidentId,
        /// The reservation whose worktree made the write.
        reservation_id: ReservationId,
        /// The paths written without coverage, each with the holders blocking it.
        #[serde(flatten)]
        blocked_paths:  IncursionBlockedPaths,
    },
    /// Record the user disposition that answers one incursion incident.
    ResolveIncursion {
        /// The incident leaving outstanding state.
        incident_id: IncursionIncidentId,
    },
    /// Issue a one-use permit for a confirmed forced integration.
    ForcedIntegrationPermit {
        /// The opaque identity of the one-use permit.
        permit_id:      ForcedIntegrationPermitId,
        /// The reservation allowed to integrate past a hold.
        reservation_id: ReservationId,
        /// The reason the user accepted this exception.
        reason:         ForcedIntegrationReason,
        /// Every ordering or deferral hold this one update may skip.
        skipped_holds:  SkippedIntegrationHoldSet,
    },
    /// Consume a previously issued forced-integration permit.
    ConsumeForcedIntegrationPermit {
        /// The permit that cannot be used again.
        permit_id:      ForcedIntegrationPermitId,
        /// The reservation that consumed it.
        reservation_id: ReservationId,
    },
    /// Record an explicit escape-hatch bypass without changing edge state.
    Bypass {
        /// The action permitted outside normal ledger validation.
        action:          BypassedAction,
        /// The typed release valve that permitted the action.
        cause:           BypassCause,
        /// When the bypass occurred, kept distinct from a delayed marker import.
        #[serde(default)]
        occurrence_time: BypassOccurrenceTime,
        /// Whether this record was written directly or recovered from one marker.
        #[serde(default)]
        recording:       BypassRecording,
    },
    /// Move a reservation's ownership to a replacement worktree.
    RebindWorktree {
        /// The recovered reservation.
        reservation_id:                          ReservationId,
        /// The opaque worktree identity that no longer holds the work.
        previous_worktree_id:                    WorktreeId,
        /// The opaque worktree identity now holding the work.
        current_worktree_id:                     WorktreeId,
        /// The replacement worktree's canonical root.
        current_worktree_root:                   CanonicalWorktreeRoot,
        /// The replacement worktree's administrative locator.
        current_worktree_administrative_locator: WorktreeAdministrativeLocator,
        /// The explanation for an explicitly recovered holder, when supplied.
        #[serde(default)]
        recovery: WorktreeRecoveryAudit,
    },
    /// Update a moved worktree's root while preserving its opaque identity.
    RelocateWorktree {
        /// The reservation whose holder moved.
        reservation_id: ReservationId,
        /// The unchanged opaque worktree identity.
        worktree_id:    WorktreeId,
        /// The root recorded by the preceding claim, rebind, or relocation.
        previous_root:  CanonicalWorktreeRoot,
        /// The canonical root now linked from the same administrative directory.
        current_root:   CanonicalWorktreeRoot,
    },
}
}

/// The endpoint of an answer and any selection it makes durable.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "AnswerSubjectWire", into = "AnswerSubjectWire")]
pub(crate) enum AnswerSubject {
    /// An answer without an active reservation.
    Unbound,
    /// An answer attached to an active reservation.
    Bound {
        reservation_id:   ReservationId,
        selected_session: Option<HarnessSessionId>,
    },
}

#[derive(Deserialize, Serialize)]
struct AnswerSubjectWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reservation_id:   Option<ReservationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected_session: Option<HarnessSessionId>,
}

impl AnswerSubject {
    pub(crate) const fn reservation_id(&self) -> Option<ReservationId> {
        match self {
            Self::Unbound => None,
            Self::Bound { reservation_id, .. } => Some(*reservation_id),
        }
    }
}

impl From<Option<ReservationId>> for AnswerSubject {
    fn from(reservation_id: Option<ReservationId>) -> Self {
        reservation_id.map_or(Self::Unbound, |reservation_id| Self::Bound {
            reservation_id,
            selected_session: None,
        })
    }
}

impl TryFrom<AnswerSubjectWire> for AnswerSubject {
    type Error = &'static str;

    fn try_from(wire: AnswerSubjectWire) -> Result<Self, Self::Error> {
        match (wire.reservation_id, wire.selected_session) {
            (Some(reservation_id), selected_session) => Ok(Self::Bound {
                reservation_id,
                selected_session,
            }),
            (None, None) => Ok(Self::Unbound),
            (None, Some(_)) => Err("an unbound answer cannot select a session"),
        }
    }
}

impl From<AnswerSubject> for AnswerSubjectWire {
    fn from(subject: AnswerSubject) -> Self {
        match subject {
            AnswerSubject::Unbound => Self {
                reservation_id:   None,
                selected_session: None,
            },
            AnswerSubject::Bound {
                reservation_id,
                selected_session,
            } => Self {
                reservation_id: Some(reservation_id),
                selected_session,
            },
        }
    }
}

/// The complete journal prefix represented by a session index.
#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct SessionJournalPosition {
    #[serde(flatten)]
    file:       JournalFileIdentity,
    end:        u64,
    generation: ProjectionGeneration,
}

impl SessionJournalPosition {
    pub(crate) fn is_current(self, directory: &Path) -> bool {
        let Ok(mut journal) = File::open(directory.join(super::constants::JOURNAL_FILE_NAME))
        else {
            return false;
        };
        journal.metadata().is_ok_and(|metadata| {
            self.end == metadata.len() && self.matches_prefix(&mut journal, &metadata)
        })
    }

    /// The journal bytes between an earlier position and this one.
    pub(crate) const fn bytes_after(self, earlier: Self) -> u64 {
        self.end.saturating_sub(earlier.end)
    }

    fn matches_prefix(self, journal: &mut File, metadata: &Metadata) -> bool {
        if self.file != JournalFileIdentity::from(metadata) || self.end > metadata.len() {
            return false;
        }
        if self.end == 0 {
            return self.generation == ProjectionGeneration::from(0);
        }

        let mut bytes = Vec::new();
        let maximum = MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES as u64 + 1;
        let mut size = 4096_u64;
        // Find the record before the saved offset. Most records fit in the first read.
        loop {
            let start = self.end.saturating_sub(size);
            let Ok(length) = usize::try_from(self.end - start) else {
                return false;
            };
            bytes.resize(length, 0);
            if journal.seek(SeekFrom::Start(start)).is_err()
                || journal.read_exact(&mut bytes).is_err()
            {
                return false;
            }
            let Some(record_end) = bytes.strip_suffix(b"\n") else {
                return false;
            };
            let previous_end = record_end.iter().rposition(|byte| *byte == b'\n');
            if start == 0 || previous_end.is_some() {
                let record = &record_end[previous_end.map_or(0, |index| index + 1)..];
                return serde_json::from_slice::<JournalGenerationHeader>(record)
                    .is_ok_and(|header| header.projection_generation == self.generation);
            }
            if size == maximum {
                return false;
            }
            size = (size * 2).min(maximum);
        }
    }
}

#[derive(Deserialize)]
struct JournalGenerationHeader {
    projection_generation: ProjectionGeneration,
}

/// The positions on either side of one durable append.
pub(crate) enum SessionJournalAppend {
    Empty,
    Written(WrittenSessionJournalAppend),
}

/// A durable append and the byte offset where it began.
pub(crate) struct WrittenSessionJournalAppend {
    start: u64,
    end:   SessionJournalPosition,
}

impl WrittenSessionJournalAppend {
    pub(crate) fn continues(&self, position: SessionJournalPosition) -> bool {
        position.file == self.end.file && position.end == self.start
    }

    pub(crate) const fn position(&self) -> SessionJournalPosition { self.end }
}

/// Fold the records after a validated prefix, or fold the whole journal.
pub(crate) fn read_session_journal(
    directory: &Path,
    position: Option<SessionJournalPosition>,
    apply: impl FnMut(JournalEvent),
) -> Result<SessionJournalPosition, JournalError> {
    let path = &directory.join(super::constants::JOURNAL_FILE_NAME);
    let (mut journal, metadata) = open_session_journal(path)?;
    let position = position.filter(|position| position.matches_prefix(&mut journal, &metadata));
    read_session_records(path, &mut journal, &metadata, position, apply)
}

/// Read only the records after `position`.
///
/// Returns `None` without a record when `position` names no prefix of the journal.
pub(crate) fn read_session_journal_after(
    directory: &Path,
    position: SessionJournalPosition,
    apply: impl FnMut(JournalEvent),
) -> Result<Option<SessionJournalPosition>, JournalError> {
    let path = &directory.join(super::constants::JOURNAL_FILE_NAME);
    let (mut journal, metadata) = open_session_journal(path)?;
    if !position.matches_prefix(&mut journal, &metadata) {
        return Ok(None);
    }
    read_session_records(path, &mut journal, &metadata, Some(position), apply).map(Some)
}

/// How far one bounded read of the claim records came.
pub(crate) enum ClaimRecordsRead {
    /// More records can follow this position.
    To(SessionJournalPosition),
    /// The read reached the end of the journal.
    All,
}

/// Read the claim records after `position`, one record at a time.
///
/// The read ends after `maximum_bytes`, at the end of a record. A position that names no prefix of
/// the journal starts the read again at the first record. The text search finds the few claims
/// before a decode, and memory holds one record.
pub(crate) fn read_claim_records(
    directory: &Path,
    position: Option<SessionJournalPosition>,
    maximum_bytes: u64,
    mut apply: impl FnMut(&JournalEvent),
) -> Result<ClaimRecordsRead, JournalError> {
    const CLAIM_OPERATION: &str = r#""op":"claim""#;

    let path = &directory.join(JOURNAL_FILE_NAME);
    let (mut journal, metadata) = open_session_journal(path)?;
    let start = position
        .filter(|position| position.matches_prefix(&mut journal, &metadata))
        .map_or(0, |position| position.end);
    journal
        .seek(SeekFrom::Start(start))
        .map_err(FileOperationError::at(SEEK_JOURNAL, path))?;
    let mut journal = BufReader::new(journal);
    let mut record = Vec::new();
    let mut end = start;
    loop {
        record.clear();
        let bytes = journal
            .read_until(b'\n', &mut record)
            .map_err(FileOperationError::at(READ_JOURNAL, path))?;
        let Some(complete) = record.strip_suffix(b"\n") else {
            return Ok(ClaimRecordsRead::All);
        };
        end += u64::try_from(bytes).map_err(JournalError::too_large)?;
        // Only a complete ledger replay reports a damaged record. Its claim stays missing here.
        if std::str::from_utf8(complete).is_ok_and(|text| text.contains(CLAIM_OPERATION))
            && let Ok(event) = decode_record(complete, 1)
        {
            apply(&event);
        }
        if end - start >= maximum_bytes
            && let Ok(header) = serde_json::from_slice::<JournalGenerationHeader>(complete)
        {
            return Ok(ClaimRecordsRead::To(SessionJournalPosition {
                file: JournalFileIdentity::from(&metadata),
                end,
                generation: header.projection_generation,
            }));
        }
    }
}

fn open_session_journal(path: &Path) -> Result<(File, Metadata), JournalError> {
    let journal = File::open(path).map_err(FileOperationError::at(OPEN_JOURNAL, path))?;
    let metadata = journal
        .metadata()
        .map_err(FileOperationError::at(INSPECT_JOURNAL, path))?;
    Ok((journal, metadata))
}

fn read_session_records(
    path: &Path,
    journal: &mut File,
    metadata: &Metadata,
    position: Option<SessionJournalPosition>,
    mut apply: impl FnMut(JournalEvent),
) -> Result<SessionJournalPosition, JournalError> {
    let start = position.map_or(0, |position| position.end);
    let mut generation = position.map_or_else(
        || ProjectionGeneration::from(0),
        |position| position.generation,
    );
    journal
        .seek(SeekFrom::Start(start))
        .map_err(FileOperationError::at(SEEK_JOURNAL, path))?;
    let mut bytes = Vec::new();
    journal
        .read_to_end(&mut bytes)
        .map_err(FileOperationError::at(READ_JOURNAL, path))?;
    let complete = decode_complete_records(&bytes, 1, |event, _| {
        generation = event.projection_generation();
        apply(event);
    })
    .map_err(JournalError::at(path))?;
    let complete = u64::try_from(complete)
        .map_err(|error| JournalError::JournalTooLarge(path.to_owned(), error))?;
    Ok(SessionJournalPosition {
        file: JournalFileIdentity::from(metadata),
        end: start + complete,
        generation,
    })
}

/// Who chose a record's size, and therefore who can act on its being too large.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RecordCeiling {
    /// The caller supplied this content and can submit a smaller proposal.
    Declared,
    /// The engine derived this content from the repository; no caller can shorten it.
    Derived,
}

impl RecordCeiling {
    /// The limit this ceiling imposes.
    pub(super) const fn maximum_bytes(self) -> usize {
        match self {
            Self::Declared => MAXIMUM_JOURNAL_RECORD_BYTES,
            Self::Derived => MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES,
        }
    }
}

impl JournalOperation {
    /// The reservation a `Claim` or `Widen` acquired scopes for, with the `ConflictAuthorization`
    /// that authorized the acquisition; `None` for every other operation.
    pub(crate) fn acquisition_authorization(
        &self,
    ) -> Option<(ReservationId, &ConflictAuthorization)> {
        match self {
            Self::Claim {
                reservation_id,
                authorization,
                ..
            } => Some((*reservation_id, authorization)),
            Self::Widen {
                reservation_id,
                authorization,
                ..
            } => Some((*reservation_id, authorization)),
            _ => None,
        }
    }

    /// Whether a reader other than the reservation fold reads this record.
    ///
    /// The readers are [`crate::edge::OrderingGraph`] replay, the board's overlap answers and
    /// alerts, worktree enrollment's reservation history and overlaps, forced-integration permits,
    /// the gate decision, the bypass audit, and pending-bypass recovery. Together they read every
    /// claim and answer, a widen authorized by enrollment, sequence, defer or override, deferral
    /// resolutions, `sequence` edges, forced-integration permits and their consumption, and
    /// bypasses. Every other record is read only by [`RetainedReservationSet`] replay, which reads
    /// every record.
    ///
    /// The match has no wildcard arm, so a new operation must be placed on one side.
    pub(crate) const fn is_coordination_record(&self) -> bool {
        match self {
            Self::Claim { .. }
            | Self::Answer { .. }
            | Self::ResolveDefer { .. }
            | Self::Sequence { .. }
            | Self::RetireCyclicOrderingEdge { .. }
            | Self::ForcedIntegrationPermit { .. }
            | Self::ConsumeForcedIntegrationPermit { .. }
            | Self::SelectSessionReservation { .. }
            | Self::ClearSessionSelection { .. }
            | Self::RebindSessionReservation { .. }
            | Self::DelegatePhaseReservation { .. }
            | Self::Bypass { .. } => true,
            Self::Widen { authorization, .. } => match authorization {
                ConflictAuthorization::Enrollment { .. }
                | ConflictAuthorization::Sequence { .. }
                | ConflictAuthorization::SequencePerHolder { .. }
                | ConflictAuthorization::SequenceWithExistingEdges { .. }
                | ConflictAuthorization::Defer { .. }
                | ConflictAuthorization::Override { .. } => true,
                ConflictAuthorization::NoConflict
                | ConflictAuthorization::ExistingAnswersCoverEveryOverlap { .. } => false,
            },
            Self::OverlapRefused { .. }
            | Self::Narrow { .. }
            | Self::MergeExtentObserved { .. }
            | Self::HolderMergeExtentObserved { .. }
            | Self::Checkpoint { .. }
            | Self::Resnapshot { .. }
            | Self::Retarget { .. }
            | Self::UnrecordedTargetsPinned { .. }
            | Self::Renew { .. }
            | Self::Release { .. }
            | Self::IntegrateAbsentHolder { .. }
            | Self::ReplaceReleaseDisposition { .. }
            | Self::EvidenceRevalidated { .. }
            | Self::ScopedPatchEquivalenceChecked { .. }
            | Self::ScopedPatchComparisonAttempted { .. }
            | Self::SuccessorScopedPatchEquivalenceChecked { .. }
            | Self::SuccessorScopedPatchComparisonAttempted { .. }
            | Self::Incursion { .. }
            | Self::ResolveIncursion { .. }
            | Self::RebindWorktree { .. }
            | Self::RelocateWorktree { .. } => false,
        }
    }

    /// Whether this record holds only facts that the program read from Git and from the journal.
    ///
    /// Each command that reads the same state derives the same facts, so the record needs no
    /// process inputs of the command that wrote it. Every other record is an act of its caller.
    ///
    /// The match has no wildcard arm, so a new operation must be placed on one side.
    const fn is_derived_observation(&self) -> bool {
        match self {
            Self::MergeExtentObserved { .. }
            | Self::HolderMergeExtentObserved { .. }
            | Self::EvidenceRevalidated { .. }
            | Self::ScopedPatchEquivalenceChecked { .. }
            | Self::ScopedPatchComparisonAttempted { .. }
            | Self::SuccessorScopedPatchEquivalenceChecked { .. }
            | Self::SuccessorScopedPatchComparisonAttempted { .. } => true,
            Self::SelectSessionReservation { .. }
            | Self::ClearSessionSelection { .. }
            | Self::DelegatePhaseReservation { .. }
            | Self::RebindSessionReservation { .. }
            | Self::Claim { .. }
            | Self::Widen { .. }
            | Self::Narrow { .. }
            | Self::Checkpoint { .. }
            | Self::Resnapshot { .. }
            | Self::Retarget { .. }
            | Self::UnrecordedTargetsPinned { .. }
            | Self::Renew { .. }
            | Self::Release { .. }
            | Self::IntegrateAbsentHolder { .. }
            | Self::ReplaceReleaseDisposition { .. }
            | Self::Answer { .. }
            | Self::OverlapRefused { .. }
            | Self::ResolveDefer { .. }
            | Self::Sequence { .. }
            | Self::RetireCyclicOrderingEdge { .. }
            | Self::Incursion { .. }
            | Self::ResolveIncursion { .. }
            | Self::ForcedIntegrationPermit { .. }
            | Self::ConsumeForcedIntegrationPermit { .. }
            | Self::Bypass { .. }
            | Self::RebindWorktree { .. }
            | Self::RelocateWorktree { .. } => false,
        }
    }

    /// The merge extent this operation records for `reservation_id`, in either record form.
    pub(crate) fn observed_merge_extent(
        &self,
        reservation_id: ReservationId,
    ) -> Option<&MergeExtent> {
        match self {
            Self::MergeExtentObserved {
                reservation_id: observed,
                extent,
                ..
            } => (*observed == reservation_id).then_some(extent),
            Self::HolderMergeExtentObserved {
                extent,
                reservations,
            } => reservations
                .as_slice()
                .iter()
                .any(|observed| observed.reservation_id == reservation_id)
                .then_some(extent),
            _ => None,
        }
    }

    /// The distinct reservations whose recorded merge extent this operation replaces, in either
    /// record form, or `None` for an operation that records no merge extent.
    pub(super) fn merge_extent_reservations(&self) -> Option<BTreeSet<ReservationId>> {
        match self {
            Self::MergeExtentObserved { reservation_id, .. } => {
                Some(BTreeSet::from([*reservation_id]))
            },
            Self::HolderMergeExtentObserved { reservations, .. } => Some(
                reservations
                    .as_slice()
                    .iter()
                    .map(|observed| observed.reservation_id)
                    .collect(),
            ),
            _ => None,
        }
    }

    /// Whether this operation records a merge extent, in either record form.
    pub(super) const fn is_merge_extent_observation(&self) -> bool {
        matches!(
            self,
            Self::MergeExtentObserved { .. } | Self::HolderMergeExtentObserved { .. }
        )
    }
}

/// How a claim named the work it reserves.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ClaimSource {
    /// A reservation supplied by an external work-plan integration.
    WorkPlan {
        /// The plan's identifying path.
        #[schemars(with = "String", length(min = 1))]
        plan:  WorkPlanReference,
        /// The plan-local opaque phase label.
        #[schemars(with = "String", length(min = 1))]
        phase: WorkPlanPhase,
    },
    /// A reservation acquired atomically when an edit first touched its paths.
    FirstTouch,
    /// An exact plan path held while a completed phase's plan is updated.
    PlanShrink,
    /// A direct caller-specified reservation.
    Explicit,
    /// A reservation enrolled from a worktree's existing changes.
    Enrolled,
    /// A reservation for the complete work on an integration branch.
    Cover { covered_branch: IntegrationTarget },
}

/// What ended a reservation recorded by `JournalOperation::Release`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReleaseSource {
    /// A `release` or `resolve` command named the reservation.
    Command,
    /// Reconciliation ended it from git evidence, with no command naming it.
    Reconciliation,
}

/// A release and the provenance needed to replay legacy kept work.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(from = "JournalReleaseFields", into = "JournalReleaseFields")]
pub(crate) struct JournalRelease {
    disposition:               ReleaseDisposition<KeptWorkRelease>,
    source:                    Option<ReleaseSource>,
    legacy_without_kept_state: bool,
}

/// The journal format accepts releases written before they recorded kept work.
#[derive(Deserialize, Serialize)]
struct JournalReleaseFields {
    disposition:   ReleaseDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source:        Option<ReleaseSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kept_work:     Option<KeptWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kept_work_tip: Option<GitObjectId>,
}

impl JournalRelease {
    pub(crate) const fn new(
        disposition: ReleaseDisposition<KeptWorkRelease>,
        source: Option<ReleaseSource>,
    ) -> Self {
        Self {
            disposition,
            source,
            legacy_without_kept_state: false,
        }
    }

    pub(crate) fn reconciled(disposition: ReleaseDisposition) -> Self {
        Self::without_kept_tip(disposition, ReleaseSource::Reconciliation)
    }

    pub(crate) fn without_kept_tip(disposition: ReleaseDisposition, source: ReleaseSource) -> Self {
        Self::new(
            disposition.map_kept(|reason| KeptWorkRelease {
                reason,
                work: KeptWork::Unknown,
            }),
            Some(source),
        )
    }

    pub(crate) fn disposition(&self) -> ReleaseDisposition { self.disposition.presentation() }

    pub(crate) const fn source(&self) -> Option<ReleaseSource> { self.source }

    pub(crate) fn replay_disposition(
        &self,
        claim_source: &ClaimSource,
    ) -> ReleaseDisposition<KeptWorkRelease> {
        self.disposition.clone().map_kept(|mut kept| {
            if self.legacy_without_kept_state
                && *claim_source == ClaimSource::PlanShrink
                && self.source == Some(ReleaseSource::Reconciliation)
            {
                kept.work = KeptWork::HoldTransfer;
            }
            kept
        })
    }

    pub(crate) const fn known_kept_tip(&self) -> Option<&GitObjectId> {
        match &self.disposition {
            ReleaseDisposition::KeptOnBranch(KeptWorkRelease {
                work: KeptWork::Known(tip),
                ..
            }) => Some(tip),
            _ => None,
        }
    }
}

impl From<JournalReleaseFields> for JournalRelease {
    fn from(fields: JournalReleaseFields) -> Self {
        let legacy_without_kept_state =
            matches!(&fields.disposition, ReleaseDisposition::KeptOnBranch(_))
                && fields.kept_work.is_none()
                && fields.kept_work_tip.is_none();
        let disposition = fields.disposition.map_kept(|reason| KeptWorkRelease {
            reason,
            work: fields
                .kept_work
                .or_else(|| fields.kept_work_tip.map(KeptWork::Known))
                .unwrap_or(KeptWork::Unknown),
        });
        Self {
            disposition,
            source: fields.source,
            legacy_without_kept_state,
        }
    }
}

impl From<JournalRelease> for JournalReleaseFields {
    fn from(release: JournalRelease) -> Self {
        let kept_work = match &release.disposition {
            ReleaseDisposition::KeptOnBranch(kept) if !release.legacy_without_kept_state => {
                Some(kept.work.clone())
            },
            _ => None,
        };
        Self {
            disposition: release.disposition.presentation(),
            source: release.source,
            kept_work,
            kept_work_tip: None,
        }
    }
}

macro_rules! git_commit_role {
    ($name:ident, $documentation:literal) => {
        #[doc = $documentation]
        #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
        #[serde(transparent)]
        pub(crate) struct $name(GitObjectId);

        impl From<GitObjectId> for $name {
            fn from(object_id: GitObjectId) -> Self { Self(object_id) }
        }

        impl AsRef<GitObjectId> for $name {
            fn as_ref(&self) -> &GitObjectId { &self.0 }
        }

        impl FromStr for $name {
            type Err = crate::ids::InvalidGitObjectId;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                value.parse::<GitObjectId>().map(Self)
            }
        }
    };
}

git_commit_role!(
    ClaimHeadCommit,
    "The worktree HEAD commit observed when a reservation was acquired."
);
git_commit_role!(
    ProtectedPhaseStartHead,
    "The phase-start commit retained for active-work drift comparison."
);

macro_rules! declare_trunk_observation_at_claim {
    (
        $(#[$enum_metadata:meta])*
        $visibility:vis enum $name:ident { $($variants:tt)* }
        wire_names {
            $($pattern:pat => $wire_name:literal;)+
        }
    ) => {
        $(#[$enum_metadata])*
        $visibility enum $name { $($variants)* }

        #[cfg(test)]
        impl $name {
            pub(crate) const WIRE_ALTERNATIVES: &'static [&'static str] = &[
                $($wire_name,)+
            ];

            pub(crate) const fn wire_name(&self) -> &'static str {
                match self {
                    $($pattern => $wire_name,)+
                }
            }
        }
    };
}

declare_trunk_observation_at_claim! {
    /// What could be observed about the configured trunk when a reservation was acquired.
    #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
    #[serde(untagged)]
    pub(crate) enum TrunkObservationAtClaim {
        /// The configured trunk resolved to this commit.
        Resolved(GitObjectId),
        /// The configured trunk reference did not resolve to a commit.
        UnresolvedReference {
            /// The full reference that could not be resolved.
            reference: FullRefName,
        },
    }
    wire_names {
        Self::Resolved(_) => "resolved_object_id";
        Self::UnresolvedReference { .. } => "unresolved_reference";
    }
}

impl From<GitObjectId> for TrunkObservationAtClaim {
    fn from(object_id: GitObjectId) -> Self { Self::Resolved(object_id) }
}

impl From<FullRefName> for TrunkObservationAtClaim {
    fn from(reference: FullRefName) -> Self { Self::UnresolvedReference { reference } }
}

impl FromStr for TrunkObservationAtClaim {
    type Err = InvalidGitObjectId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse::<GitObjectId>().map(Self::Resolved)
    }
}

#[cfg(test)]
pub(crate) type TrunkCommitAtClaim = TrunkObservationAtClaim;

macro_rules! normalize_nonempty_claim_text {
    (trim, $value:ident) => {
        $value.trim()
    };
    (preserve, $value:ident) => {
        $value
    };
}

macro_rules! nonempty_claim_text {
    (
        $normalization:ident,
        $name:ident,
        $error:ident,
        $documentation:literal,
        $error_message:literal
    ) => {
        #[doc = $documentation]
        #[derive(Clone, Debug, Eq, JsonSchema, PartialEq)]
        #[schemars(transparent)]
        pub(crate) struct $name(#[schemars(length(min = 1))] String);

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = $error;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                let value = normalize_nonempty_claim_text!($normalization, value);
                if value.is_empty() {
                    Err($error)
                } else {
                    Ok(Self(value.to_owned()))
                }
            }
        }

        impl Serialize for $name {
            fn serialize<SerializerType>(
                &self,
                serializer: SerializerType,
            ) -> Result<SerializerType::Ok, SerializerType::Error>
            where
                SerializerType: serde::Serializer,
            {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<DeserializerType>(
                deserializer: DeserializerType,
            ) -> Result<Self, DeserializerType::Error>
            where
                DeserializerType: serde::Deserializer<'de>,
            {
                let value = String::deserialize(deserializer)?;
                value.parse().map_err(serde::de::Error::custom)
            }
        }

        #[doc = concat!("An error returned when constructing `", stringify!($name), "` from empty text.")]
        #[derive(Debug)]
        pub(crate) struct $error;

        impl fmt::Display for $error {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str($error_message)
            }
        }

        impl std::error::Error for $error {}
    };
}

nonempty_claim_text!(
    trim,
    NonEmptyReservationPurpose,
    EmptyNonEmptyReservationPurpose,
    "A non-empty explanation of the work protected by a reservation.",
    "a reservation purpose cannot be empty"
);
nonempty_claim_text!(
    trim,
    ForcedIntegrationReason,
    EmptyForcedIntegrationReason,
    "A non-empty explanation for one forced integration.",
    "a forced-integration reason cannot be empty"
);
nonempty_claim_text!(
    trim,
    ExplicitWidenReason,
    EmptyExplicitWidenReason,
    "A non-empty explanation for one explicit reservation widening.",
    "an explicit widen reason cannot be empty"
);
impl ExplicitWidenReason {
    /// The caller deliberately continued an explicitly selected claim.
    pub(crate) fn named_claim() -> Self { Self("claim --reservation".to_owned()) }

    /// The caller named the paths of a check.
    pub(crate) fn named_check() -> Self { Self("check --path".to_owned()) }
}

nonempty_claim_text!(
    preserve,
    WorkPlanReference,
    EmptyWorkPlanReference,
    "An opaque, non-empty reference to the work plan that originated a claim.",
    "a work-plan reference cannot be empty"
);

/// Whether the caller supplied an explanation for the protected work.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", content = "explanation", rename_all = "snake_case")]
pub(crate) enum ReservationPurpose {
    /// The caller supplied a non-empty explanation.
    Explained(#[schemars(with = "String", length(min = 1))] NonEmptyReservationPurpose),
    /// The caller omitted `--why`.
    NotProvidedByCaller,
}

/// The full branch reference and commit, or detached commit, observed at claim time.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ClaimHeadSnapshot {
    /// The worktree was attached to a branch.
    Branch {
        /// The full `refs/...` name, retained without short-name ambiguity.
        #[schemars(with = "String", length(min = 1))]
        full_ref: FullRefName,
        /// The commit to which the branch resolved.
        #[schemars(with = "String", length(min = 1))]
        head:     ClaimHeadCommit,
    },
    /// The worktree had a detached HEAD.
    Detached {
        /// The detached commit.
        #[schemars(with = "String", length(min = 1))]
        head: ClaimHeadCommit,
    },
}

/// A non-empty full git reference name.
#[derive(Clone, Debug, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd)]
#[schemars(transparent)]
pub(crate) struct FullRefName(#[schemars(length(min = 1))] String);

impl FullRefName {
    /// The validated complete ref spelling.
    pub(crate) fn as_str(&self) -> &str { &self.0 }
}

impl Display for FullRefName {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

impl FromStr for FullRefName {
    type Err = InvalidFullRefName;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let suffix = value.strip_prefix("refs/").unwrap_or_default();
        let has_disallowed_character = value.bytes().any(|byte| {
            byte <= b' '
                || byte == DELETE_CONTROL_BYTE
                || matches!(byte, b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
        });
        let has_invalid_component = suffix.split('/').any(|component| {
            let has_lock_extension = Path::new(component)
                .extension()
                .is_some_and(|extension| extension == "lock");
            component.is_empty() || component.starts_with('.') || has_lock_extension
        });
        if suffix.is_empty()
            || has_invalid_component
            || value.contains("..")
            || value.contains("@{")
            || value.ends_with('.')
            || has_disallowed_character
        {
            Err(InvalidFullRefName)
        } else {
            Ok(Self(value.to_owned()))
        }
    }
}

impl Serialize for FullRefName {
    fn serialize<SerializerType>(
        &self,
        serializer: SerializerType,
    ) -> Result<SerializerType::Ok, SerializerType::Error>
    where
        SerializerType: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for FullRefName {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

/// An error returned when a full git reference name is empty or not rooted at `refs/`.
#[derive(Debug)]
pub(crate) struct InvalidFullRefName;

impl Display for InvalidFullRefName {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "a full git reference name must begin with refs/ and satisfy git reference rules",
        )
    }
}

impl std::error::Error for InvalidFullRefName {}

/// The declared file-versus-tree meaning of one reserved repository path.
#[derive(
    Clone, Copy, Debug, Deserialize, Eq, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[schemars(inline)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScopeKind {
    /// Reserve exactly one path.
    File,
    /// Reserve a path and all component descendants.
    Tree,
}

/// One repository path paired with its declared reservation semantics.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(transform = crate::output::closed_value_serializes_as_object)]
pub(crate) struct ReservationScope {
    /// The normalized repository-relative path.
    #[schemars(with = "String", length(min = 1))]
    pub(crate) path: ReservationScopePath,
    /// Whether the path denotes one file or a whole tree.
    pub(crate) kind: ScopeKind,
}

impl ReservationScope {
    /// The scope of one file.
    pub(crate) const fn file(path: ReservationScopePath) -> Self {
        Self {
            path,
            kind: ScopeKind::File,
        }
    }

    /// Return whether this scope covers a case-sensitive raw repository path.
    pub(crate) fn covers_path(&self, repository_path: &[u8]) -> bool {
        self.covers_path_by(repository_path, |scope_component, repository_component| {
            scope_component == repository_component
        })
    }

    /// Return whether this scope covers a raw path under a component comparison policy.
    pub(crate) fn covers_path_by(
        &self,
        repository_path: &[u8],
        components_equal: impl Fn(&[u8], &[u8]) -> bool,
    ) -> bool {
        let mut scope_components = self.path.as_str().as_bytes().split(|byte| *byte == b'/');
        let mut repository_components = repository_path.split(|byte| *byte == b'/');
        for scope_component in &mut scope_components {
            let Some(repository_component) = repository_components.next() else {
                return false;
            };
            if !components_equal(scope_component, repository_component) {
                return false;
            }
        }
        self.kind == ScopeKind::Tree || repository_components.next().is_none()
    }
}

/// The non-empty atomic footprint protected by one reservation.
#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct ReservationScopeSet(#[schemars(length(min = 1))] Vec<ReservationScope>);

impl ReservationScopeSet {
    /// Borrow the scopes without weakening the non-empty construction boundary.
    pub(crate) fn as_slice(&self) -> &[ReservationScope] { &self.0 }

    /// Split the nonempty set into its first scope and the remaining scopes.
    pub(crate) fn first_and_rest(&self) -> (&ReservationScope, &[ReservationScope]) {
        (&self.0[0], &self.0[1..])
    }

    /// Add scopes to a nonempty footprint without weakening its construction guarantee.
    pub(crate) fn with_added(&self, added: &[ReservationScope]) -> Self {
        let mut scopes = self.0.clone();
        for scope in added {
            if !scopes.contains(scope) {
                scopes.push(scope.clone());
            }
        }
        Self(scopes)
    }

    /// Return whether any scope covers a case-sensitive raw repository path.
    pub(crate) fn covers_path(&self, repository_path: &[u8]) -> bool {
        self.0
            .iter()
            .any(|scope| scope.covers_path(repository_path))
    }
}

impl From<ReservationScope> for ReservationScopeSet {
    fn from(scope: ReservationScope) -> Self { Self(vec![scope]) }
}

impl TryFrom<Vec<ReservationScope>> for ReservationScopeSet {
    type Error = EmptyReservationScopeSet;

    fn try_from(scopes: Vec<ReservationScope>) -> Result<Self, Self::Error> {
        if scopes.is_empty() {
            Err(EmptyReservationScopeSet)
        } else {
            Ok(Self(scopes))
        }
    }
}

impl<'de> Deserialize<'de> for ReservationScopeSet {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let scopes = Vec::<ReservationScope>::deserialize(deserializer)?;
        Self::try_from(scopes).map_err(serde::de::Error::custom)
    }
}

/// An error returned when a reservation footprint contains no scopes.
#[derive(Debug)]
pub(crate) struct EmptyReservationScopeSet;

impl Display for EmptyReservationScopeSet {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a reservation scope set cannot be empty")
    }
}

impl std::error::Error for EmptyReservationScopeSet {}

macro_rules! nonempty_journal_set {
    ($name:ident, $item:ty, $error:ident, $documentation:literal, $error_message:literal) => {
        nonempty_journal_set!(@declare $name, $item, $error, $documentation, $error_message,
            [#[derive(JsonSchema)]], [#[schemars(length(min = 1))]],
            [impl $name {
                #[doc = concat!("Borrow the values in this `", stringify!($name), "`.")]
                pub(crate) fn as_slice(&self) -> &[$item] { &self.0 }
            }]);
    };
    (journal_only $name:ident, $item:ty, $error:ident, $documentation:literal, $error_message:literal) => {
        nonempty_journal_set!(@declare $name, $item, $error, $documentation, $error_message,
            [], [], []);
    };
    (@declare $name:ident, $item:ty, $error:ident, $documentation:literal, $error_message:literal,
        [$($schema:tt)*], [$($field_attributes:tt)*], [$($accessor:tt)*]) => {
        #[doc = $documentation]
        #[derive(Clone, Debug, Eq, PartialEq, Serialize)]
        $($schema)*
        #[serde(transparent)]
        pub(crate) struct $name($($field_attributes)* Vec<$item>);

        $($accessor)*

        impl TryFrom<Vec<$item>> for $name {
            type Error = $error;

            fn try_from(values: Vec<$item>) -> Result<Self, Self::Error> {
                if values.is_empty() {
                    Err($error)
                } else {
                    Ok(Self(values))
                }
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<DeserializerType>(
                deserializer: DeserializerType,
            ) -> Result<Self, DeserializerType::Error>
            where
                DeserializerType: serde::Deserializer<'de>,
            {
                let values = Vec::<$item>::deserialize(deserializer)?;
                Self::try_from(values).map_err(serde::de::Error::custom)
            }
        }

        #[doc = concat!("An error returned when constructing an empty `", stringify!($name), "`.")]
        #[derive(Debug)]
        pub(crate) struct $error;

        impl Display for $error {
            fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
                formatter.write_str($error_message)
            }
        }

        impl std::error::Error for $error {}
    };
}

nonempty_journal_set!(
    ReservationScopeAdditionSet,
    ReservationScope,
    EmptyReservationScopeAdditionSet,
    "A non-empty set of complete scopes added by one widening.",
    "a reservation scope addition set cannot be empty"
);
nonempty_journal_set!(
    ReservationScopeRemovalSet,
    ReservationScope,
    EmptyReservationScopeRemovalSet,
    "A non-empty set of files that one drift check removed from a reservation.",
    "a reservation scope removal set cannot be empty"
);
impl From<&ReservationScopeAdditionSet> for ReservationScopeSet {
    fn from(additions: &ReservationScopeAdditionSet) -> Self { Self(additions.0.clone()) }
}

nonempty_journal_set!(
    ForeignReservationIdSet,
    ReservationId,
    EmptyForeignReservationIdSet,
    "The non-empty foreign-holder set proven by one incursion.",
    "an incursion must name at least one foreign reservation"
);
/// The only commands that refuse an overlapping request before it writes work.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RefusedVerb {
    /// A pre-edit path check.
    Check,
    /// An explicit reservation claim.
    Claim,
}

/// One foreign holder paired with its own scopes that overlapped the refused request.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct RefusingHolder {
    /// The reservation that held these paths.
    reservation_id: ReservationId,
    /// This holder's scopes that overlapped the request.
    scopes:         ReservationScopeSet,
}

nonempty_journal_set!(
    journal_only RefusingHolderSet,
    RefusingHolder,
    EmptyRefusingHolderSet,
    "The non-empty ordered holders that refused one check or claim.",
    "an overlap refusal must name at least one foreign holder"
);

impl TryFrom<&[ReservationConflict]> for RefusingHolderSet {
    type Error = EmptyRefusingHolderSet;

    /// Retain conflict order and each holder's own overlapping scope declarations.
    fn try_from(conflicts: &[ReservationConflict]) -> Result<Self, Self::Error> {
        Self::try_from(
            conflicts
                .iter()
                .map(|conflict| RefusingHolder {
                    reservation_id: conflict.reservation_id,
                    scopes:         conflict.overlapping_scopes.clone(),
                })
                .collect::<Vec<_>>(),
        )
    }
}

/// One reservation a [`JournalOperation::HolderMergeExtentObserved`] record applies to.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct ObservedReservation {
    /// The reservation whose recorded merge extent the observation replaces.
    pub(crate) reservation_id: ReservationId,
    /// Checkpoint and release determine mapping retirement, never merge emptiness alone.
    pub(crate) run_status:     ReservationRunStatus,
}

nonempty_journal_set!(
    ObservedReservationSet,
    ObservedReservation,
    EmptyObservedReservationSet,
    "The non-empty ordered reservations one holder merge extent observation applies to.",
    "a holder merge extent observation must name at least one reservation"
);

impl ObservedReservationSet {
    /// Append the next reservation the same observation applies to.
    pub(crate) fn push(&mut self, observed: ObservedReservation) { self.0.push(observed); }
}

impl From<ObservedReservation> for ObservedReservationSet {
    fn from(observed: ObservedReservation) -> Self { Self(vec![observed]) }
}

nonempty_journal_set!(
    IncursionPathSet,
    ReservationScopePath,
    EmptyIncursionPathSet,
    "The non-empty repository path set entered by one incursion.",
    "an incursion must name at least one path"
);
nonempty_journal_set!(
    EnteringCommitSet,
    GitObjectId,
    EmptyEnteringCommitSet,
    "The non-empty commits that entered one foreign path.",
    "entering commit evidence must name at least one commit"
);

/// Whether entering history only records the initial write or includes later writes.
pub(crate) enum EnteringWriteProgress {
    InitialWriteCommitted,
    FurtherCommitsEntered,
}

impl EnteringCommitSet {
    /// Combine non-empty entering evidence in the journal's object-id wire order.
    pub(crate) fn union(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self.0.sort_by_cached_key(ToString::to_string);
        self.0.dedup();
        self
    }

    /// A working-tree answer also accounts for the commit recording that initial write.
    pub(crate) fn write_progress(&self) -> EnteringWriteProgress {
        let first = &self.0[0];
        if self.0.iter().all(|commit| commit == first) {
            EnteringWriteProgress::InitialWriteCommitted
        } else {
            EnteringWriteProgress::FurtherCommitsEntered
        }
    }
}

/// What an incident's answer covers when the path is observed again.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum IncursionCoverageEvidence {
    /// Older records covered only the recorded holders, irrespective of commits.
    #[default]
    LegacyHolderCoverage,
    /// These commits entered the path; later holder growth does not change that event.
    KnownEnteringCommits { commits: EnteringCommitSet },
    /// The path has working-tree writes and no entering commit yet; its first commit is covered.
    WorkingTreeWrites,
    /// Committed history could not establish which commits entered the path.
    HistoryUnavailable,
}

/// One entered path and the foreign reservations whose scopes cover it.
///
/// The relation an incursion records is per path: each entered path is blocked by the
/// holders that actually claim it. Carrying the path and its holders together makes a
/// union of several paths' holders unrepresentable rather than merely unwritten.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct BlockedIncursionPath {
    /// The repository path the write entered.
    pub(crate) path:     ReservationScopePath,
    /// The foreign reservations whose scopes cover that path.
    pub(crate) holders:  ForeignReservationIdSet,
    /// Evidence used to recognize an observation the incident already covers.
    #[serde(default)]
    pub(crate) coverage: IncursionCoverageEvidence,
}

nonempty_journal_set!(
    BlockedIncursionPathSet,
    BlockedIncursionPath,
    EmptyBlockedIncursionPathSet,
    "The non-empty set of entered paths, each with its blocking holders, proven by one incursion.",
    "an incursion must name at least one blocked path"
);

impl BlockedIncursionPathSet {
    /// Every entered path, in record order.
    pub(crate) fn paths(&self) -> IncursionPathSet {
        IncursionPathSet(self.0.iter().map(|blocked| blocked.path.clone()).collect())
    }

    /// Every holder blocking any entered path, ordered and deduplicated.
    pub(crate) fn holders(&self) -> ForeignReservationIdSet {
        ForeignReservationIdSet(
            WireOrderedReservationIds::sorted_and_deduplicated(
                self.0
                    .iter()
                    .flat_map(|blocked| blocked.holders.as_slice().iter().copied())
                    .collect(),
            )
            .into_vec(),
        )
    }

    /// The holders recorded against one entered path, when the set names it.
    pub(crate) fn holders_of(
        &self,
        path: &ReservationScopePath,
    ) -> Option<&ForeignReservationIdSet> {
        self.0
            .iter()
            .find(|blocked| blocked.path == *path)
            .map(|blocked| &blocked.holders)
    }
}

/// The blocked-path payload of one incursion record, in either layout the journal holds.
///
/// Records written before paths carried their own holders stored two independent arrays,
/// `foreign_reservation_ids` and `paths`. Reading one pairs every path with the whole
/// holder set, which is exactly the relation coverage assumed of it at the time, so the
/// coverage decisions replay unchanged. New records write only `blocked_paths`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(from = "IncursionBlockedPathsWire")]
pub(crate) struct IncursionBlockedPaths {
    blocked_paths: BlockedIncursionPathSet,
}

impl IncursionBlockedPaths {
    /// Borrow the entered paths with their holders.
    pub(crate) const fn blocked_paths(&self) -> &BlockedIncursionPathSet { &self.blocked_paths }
}

impl From<BlockedIncursionPathSet> for IncursionBlockedPaths {
    fn from(blocked_paths: BlockedIncursionPathSet) -> Self { Self { blocked_paths } }
}

/// The two record layouts an incursion's blocked paths arrive in.
#[derive(Deserialize)]
#[serde(untagged)]
enum IncursionBlockedPathsWire {
    /// Every path carries its own holders.
    Paired {
        blocked_paths: BlockedIncursionPathSet,
    },
    /// Paths and holders were stored as two independent arrays.
    Independent {
        foreign_reservation_ids: ForeignReservationIdSet,
        paths:                   IncursionPathSet,
    },
}

impl From<IncursionBlockedPathsWire> for IncursionBlockedPaths {
    fn from(wire: IncursionBlockedPathsWire) -> Self {
        match wire {
            IncursionBlockedPathsWire::Paired { blocked_paths } => Self { blocked_paths },
            IncursionBlockedPathsWire::Independent {
                foreign_reservation_ids,
                paths,
            } => Self {
                blocked_paths: BlockedIncursionPathSet(
                    paths
                        .as_slice()
                        .iter()
                        .map(|path| BlockedIncursionPath {
                            path:     path.clone(),
                            holders:  foreign_reservation_ids.clone(),
                            coverage: IncursionCoverageEvidence::LegacyHolderCoverage,
                        })
                        .collect(),
                ),
            },
        }
    }
}

nonempty_journal_set!(
    CollisionPathSet,
    ReservationScopePath,
    EmptyCollisionPathSet,
    "The non-empty repository path set refused by one drift collision.",
    "a collision must name at least one path"
);

/// A canonical, absolute, UTF-8 worktree root stored for identity validation.
#[derive(Clone, Debug, Eq, JsonSchema, PartialEq)]
#[schemars(rename = "canonical_worktree_root")]
#[schemars(transparent)]
pub(crate) struct CanonicalWorktreeRoot(#[schemars(with = "String")] String);

impl Display for CanonicalWorktreeRoot {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

impl AsRef<Path> for CanonicalWorktreeRoot {
    fn as_ref(&self) -> &Path { Path::new(&self.0) }
}

impl FromStr for CanonicalWorktreeRoot {
    type Err = InvalidCanonicalWorktreeRoot;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let path = Path::new(value);
        let normalized: PathBuf = path.components().collect();
        let has_only_absolute_components = path.components().all(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        });
        let has_normalized_spelling = normalized.to_str() == Some(value);
        if path.is_absolute() && has_normalized_spelling && has_only_absolute_components {
            Ok(Self(value.to_owned()))
        } else {
            Err(InvalidCanonicalWorktreeRoot)
        }
    }
}

impl Serialize for CanonicalWorktreeRoot {
    fn serialize<SerializerType>(
        &self,
        serializer: SerializerType,
    ) -> Result<SerializerType::Ok, SerializerType::Error>
    where
        SerializerType: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for CanonicalWorktreeRoot {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

/// An error returned when a worktree root is not a canonical absolute path.
#[derive(Debug)]
pub(crate) struct InvalidCanonicalWorktreeRoot;

impl Display for InvalidCanonicalWorktreeRoot {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a canonical worktree root must be an absolute normalized UTF-8 path")
    }
}

impl std::error::Error for InvalidCanonicalWorktreeRoot {}

/// The common-directory-relative locator of a worktree administrative directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorktreeAdministrativeLocator(String);

impl Display for WorktreeAdministrativeLocator {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

impl FromStr for WorktreeAdministrativeLocator {
    type Err = InvalidWorktreeAdministrativeLocator;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let is_common_directory = value == ".";
        let path = Path::new(value);
        let normalized: PathBuf = path.components().collect();
        let has_only_relative_components = path
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
        let has_path_text = !value.is_empty();
        let is_relative_path = path.is_relative();
        let has_normalized_spelling = normalized.to_str() == Some(value);
        let is_linked_worktree = has_path_text
            && is_relative_path
            && has_normalized_spelling
            && has_only_relative_components;
        if is_common_directory || is_linked_worktree {
            Ok(Self(value.to_owned()))
        } else {
            Err(InvalidWorktreeAdministrativeLocator)
        }
    }
}

impl Serialize for WorktreeAdministrativeLocator {
    fn serialize<SerializerType>(
        &self,
        serializer: SerializerType,
    ) -> Result<SerializerType::Ok, SerializerType::Error>
    where
        SerializerType: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for WorktreeAdministrativeLocator {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

/// An error returned when an administrative locator is not common-directory relative.
#[derive(Debug)]
pub(crate) struct InvalidWorktreeAdministrativeLocator;

impl Display for InvalidWorktreeAdministrativeLocator {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a worktree administrative locator must be normalized and relative")
    }
}

impl std::error::Error for InvalidWorktreeAdministrativeLocator {}

/// Why an existing reservation received more scopes.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum WidenCause {
    /// Reconciliation observed paths not covered by the claim.
    Drift,
    /// The caller deliberately expanded the reservation.
    Explicit {
        /// The caller's explanation.
        reason: ExplicitWidenReason,
    },
}

/// The ordering direction selected for two conflicting reservations.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OrderingDirection {
    /// The requesting reservation must integrate before the holder.
    RequesterBeforeHolder,
    /// The holder must integrate before the requesting reservation.
    HolderBeforeRequester,
}

/// The state-specific data replaced by a resnapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub(crate) enum ReservationSnapshot {
    /// Fresh active-work comparison data.
    Active {
        /// The new phase-start commit.
        claim_snapshot: GitObjectId,
    },
    /// Fresh outstanding-work integration evidence.
    Outstanding {
        /// The reservation's current protected commit.
        protected_tip:    ProtectedReservationTip,
        /// The current trunk comparison point.
        trunk_oid:        GitObjectId,
        /// A replacement phase baseline; legacy records preserve the existing baseline.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase_start_head: Option<ProtectedPhaseStartHead>,
        /// More files of the released commits that the reservation did not hold. They join the
        /// `accepted_files` of the checkpoint.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        accepted_files:   Vec<ReservationScopePath>,
    },
}

/// The operation a bypass deliberately allowed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BypassedAction {
    /// An integration was allowed despite ordinary gate state.
    Integration,
    /// An editing decision was allowed despite an unreadable ledger.
    Editing,
}

/// Why ordinary integration validation was deliberately bypassed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum BypassCause {
    /// `CARGO_BERTH_BYPASS=1` was present before the hook read any ledger state.
    EnvironmentOverride {
        /// The bypassed git integration whose reference transactions share one audit row.
        bypassed_merge: BypassedMergeIdentity,
    },
    /// A one-use forced-integration permit authorized exactly its recorded holds.
    ForcedIntegration {
        /// The permit consumed by the bypassed update.
        permit_id: ForcedIntegrationPermitId,
        /// The user's non-empty explanation retained with the permit.
        reason:    ForcedIntegrationReason,
    },
}

/// The write-time identity shared by every reference transaction from one bypassed merge.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct BypassedMergeIdentity(String);

impl BypassedMergeIdentity {
    /// Retain a hook-supplied merge token that needs no shell or JSON escaping.
    pub(crate) fn from_hook_token(token: &str) -> Result<Self, InvalidBypassedMergeIdentity> {
        let token = token.trim();
        if token.is_empty() {
            return Err(InvalidBypassedMergeIdentity::Empty);
        }
        if let Some(character) = token
            .chars()
            .find(|character| !bypassed_merge_identity_character_is_supported(*character))
        {
            return Err(InvalidBypassedMergeIdentity::UnsupportedCharacter(
                character,
            ));
        }
        Ok(Self(token.to_owned()))
    }
}

impl From<CoordinationRunId> for BypassedMergeIdentity {
    fn from(run_id: CoordinationRunId) -> Self {
        let token = format!("direct-{run_id}");
        debug_assert!(
            token
                .chars()
                .all(bypassed_merge_identity_character_is_supported),
            "coordination-run bypass identities must satisfy the hook token character set"
        );
        Self(token)
    }
}

impl<'de> Deserialize<'de> for BypassedMergeIdentity {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        let token = String::deserialize(deserializer)?;
        Self::from_hook_token(&token).map_err(serde::de::Error::custom)
    }
}

const fn bypassed_merge_identity_character_is_supported(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
}

/// Why a hook-supplied bypass merge identity was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InvalidBypassedMergeIdentity {
    /// The token contained no characters after trimming.
    Empty,
    /// The token contained a character outside ASCII alphanumeric, hyphen, and underscore.
    UnsupportedCharacter(char),
}

impl Display for InvalidBypassedMergeIdentity {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("a bypassed merge identity cannot be empty"),
            Self::UnsupportedCharacter(character) => write!(
                formatter,
                "a bypassed merge identity contains unsupported character {character:?}; use only ASCII letters, digits, hyphens, and underscores"
            ),
        }
    }
}

impl std::error::Error for InvalidBypassedMergeIdentity {}

/// The occurrence time retained for a directly written or recovered bypass.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum BypassOccurrenceTime {
    /// The journal event time is also the bypass occurrence time.
    #[default]
    EventRecordedAt,
    /// A pending marker retained the actual occurrence time.
    Known { at: RecordedAt },
    /// A fallback marker could not capture a parseable time.
    Unavailable,
}

/// The durable source identity used to deduplicate recovered marker imports.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum BypassRecording {
    /// The bypass reached the journal at the time it occurred.
    #[default]
    Direct,
    /// Reconciliation imported one common-directory marker.
    PendingMarker { marker_id: PendingBypassMarkerId },
}

/// A stable pending-bypass identity derived from its unique filename.
#[derive(Clone, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct PendingBypassMarkerId(#[schemars(length(min = 1))] String);

impl PendingBypassMarkerId {
    /// Retain a marker filename as its non-recycled import identity.
    pub(crate) const fn from_file_name(file_name: String) -> Self { Self(file_name) }

    /// Borrow the filename that serves as this marker's durable identity.
    pub(crate) fn file_name(&self) -> &str { &self.0 }
}

/// One ordering relationship deliberately skipped by a forced integration.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct SkippedOrderingEdge {
    /// The durable relationship that remained holding when the permit was issued.
    pub(crate) edge_id:     EdgeId,
    /// The predecessor whose ordered work had not yet been incorporated.
    pub(crate) predecessor: ReservationId,
}

/// One unresolved symmetric deferral deliberately skipped by a forced integration.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct SkippedDeferral {
    /// The claim event that first recorded the unresolved deferral.
    pub(crate) declaration_event_id: EventId,
    /// The reservation whose acquisition carried the defer answer.
    pub(crate) deferred:             ReservationId,
    /// The exact counterpart named by that answer.
    pub(crate) blocker:              ReservationId,
}

/// A non-empty set of integration holds authorized for one forced update.
#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SkippedIntegrationHoldSet {
    /// One or more ordering edges, with no unresolved deferral.
    OrderingEdges {
        /// The non-empty edge set.
        edges: Vec<SkippedOrderingEdge>,
    },
    /// One or more unresolved deferrals, with no ordering edge.
    Deferrals {
        /// The non-empty deferral set.
        deferrals: Vec<SkippedDeferral>,
    },
    /// Both kinds of hold were present.
    OrderingEdgesAndDeferrals {
        /// The non-empty edge set.
        edges:     Vec<SkippedOrderingEdge>,
        /// The non-empty deferral set.
        deferrals: Vec<SkippedDeferral>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SkippedIntegrationHoldRepresentation {
    OrderingEdges {
        edges: Vec<SkippedOrderingEdge>,
    },
    Deferrals {
        deferrals: Vec<SkippedDeferral>,
    },
    OrderingEdgesAndDeferrals {
        edges:     Vec<SkippedOrderingEdge>,
        deferrals: Vec<SkippedDeferral>,
    },
}

impl<'de> Deserialize<'de> for SkippedIntegrationHoldSet {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        match SkippedIntegrationHoldRepresentation::deserialize(deserializer)? {
            SkippedIntegrationHoldRepresentation::OrderingEdges { edges } => {
                Self::new(edges, Vec::new()).map_err(serde::de::Error::custom)
            },
            SkippedIntegrationHoldRepresentation::Deferrals { deferrals } => {
                Self::new(Vec::new(), deferrals).map_err(serde::de::Error::custom)
            },
            SkippedIntegrationHoldRepresentation::OrderingEdgesAndDeferrals {
                edges,
                deferrals,
            } if !edges.is_empty() && !deferrals.is_empty() => {
                Ok(Self::OrderingEdgesAndDeferrals { edges, deferrals })
            },
            SkippedIntegrationHoldRepresentation::OrderingEdgesAndDeferrals { .. } => {
                Err(serde::de::Error::custom(EmptySkippedIntegrationHoldSet))
            },
        }
    }
}

impl SkippedIntegrationHoldSet {
    /// Construct a non-empty typed set without representable empty or half-empty variants.
    pub(crate) fn new(
        edges: Vec<SkippedOrderingEdge>,
        deferrals: Vec<SkippedDeferral>,
    ) -> Result<Self, EmptySkippedIntegrationHoldSet> {
        match (edges.is_empty(), deferrals.is_empty()) {
            (false, true) => Ok(Self::OrderingEdges { edges }),
            (true, false) => Ok(Self::Deferrals { deferrals }),
            (false, false) => Ok(Self::OrderingEdgesAndDeferrals { edges, deferrals }),
            (true, true) => Err(EmptySkippedIntegrationHoldSet),
        }
    }

    /// Return whether this permit covers every supplied edge and deferral hold.
    pub(crate) fn covers(&self, edge_ids: &[EdgeId], deferral_event_ids: &[EventId]) -> bool {
        let (edges, deferrals): (&[SkippedOrderingEdge], &[SkippedDeferral]) = match self {
            Self::OrderingEdges { edges } => (edges, &[]),
            Self::Deferrals { deferrals } => (&[], deferrals),
            Self::OrderingEdgesAndDeferrals { edges, deferrals } => (edges, deferrals),
        };
        edge_ids.len() == edges.len()
            && edge_ids
                .iter()
                .all(|edge_id| edges.iter().any(|edge| edge.edge_id == *edge_id))
            && deferral_event_ids.len() == deferrals.len()
            && deferral_event_ids.iter().all(|event_id| {
                deferrals
                    .iter()
                    .any(|deferral| deferral.declaration_event_id == *event_id)
            })
    }
}

/// An attempted forced integration had no hold to bypass.
#[derive(Debug)]
pub(crate) struct EmptySkippedIntegrationHoldSet;

impl Display for EmptySkippedIntegrationHoldSet {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a forced-integration permit must skip at least one hold")
    }
}

impl std::error::Error for EmptySkippedIntegrationHoldSet {}

/// A replayed journal and the metadata needed to validate its cache.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct JournalReplay {
    /// The reservation set folded record by record, or the first record it could not apply.
    ///
    /// Folded with `RetainedReservationSet::apply` over every complete record: no record after
    /// the first failure is applied.
    pub(super) reservations:        Result<RetainedReservationSet, ReservationReplayError>,
    /// Every event whose operation [`JournalOperation::is_coordination_record`], in append order.
    pub(super) coordination_events: Vec<JournalEvent>,
    /// Every repository identity that wrote a complete record.
    pub(super) repositories:        BTreeSet<RepoInstanceId>,
    /// The number of complete records replayed.
    pub(super) record_count:        u64,
    /// The byte length of the repaired journal.
    pub(super) end_offset:          JournalByteOffset,
    /// A deterministic digest of the exact journal bytes.
    pub(super) fingerprint:         JournalFingerprint,
    /// The generation represented by the final event, or zero for an empty journal.
    pub(super) generation:          ProjectionGeneration,
    /// The merge extent observations that later observations supersede.
    pub(super) superseded:          SupersededExtents,
    /// Terminal-state entry times and record bytes of each reservation.
    pub(super) finished_history:    FinishedHistory,
    /// Never serialized: a checkpoint always describes a complete replay.
    #[serde(skip)]
    pub(super) history:             ReplayHistory,
}

/// What the last bytes of a journal are.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum JournalEnding {
    /// The journal is empty, or it ends with a complete record.
    CompleteRecord,
    /// Bytes follow the final newline. No replay includes them.
    IncompleteRecord,
}

/// Which checkpointed history a replay holds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum ReplayHistory {
    /// The replay holds every record that it describes.
    #[default]
    Complete,
    /// The replay omits the settled history of some worktrees. Its `coordination_events` start
    /// after the checkpoint, and its `superseded` and `finished_history` are not kept.
    Drift(Arc<DriftHistory>),
}

/// The checkpointed facts that a drift replay reads apart from its reservations.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct DriftHistory {
    /// The worktrees whose settled history the replay holds.
    pub(super) worktrees: BTreeSet<WorktreeId>,
    pub(super) claim_ids: Vec<ReservationId>,
    pub(super) ordering:  Vec<CheckpointOrderingRecord>,
}

/// What a replay must load before the answers read from it are correct.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum HistoryRequest {
    /// The replay held every fact that its readers asked for.
    Satisfied,
    /// Load the settled history of these worktrees, which include those already loaded.
    Worktrees(BTreeSet<WorktreeId>),
    /// Load the complete state.
    Complete,
}

/// The position and repository identities represented by a replay.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct ReplayCore {
    pub(super) repositories: BTreeSet<RepoInstanceId>,
    pub(super) record_count: u64,
    pub(super) end_offset:   JournalByteOffset,
    pub(super) fingerprint:  JournalFingerprint,
    pub(super) generation:   ProjectionGeneration,
}

impl From<&JournalReplay> for ReplayCore {
    fn from(replay: &JournalReplay) -> Self {
        Self {
            repositories: replay.repositories.clone(),
            record_count: replay.record_count,
            end_offset:   replay.end_offset,
            fingerprint:  replay.fingerprint,
            generation:   replay.generation,
        }
    }
}

/// The reservation fold and its position. Other checkpoint parts are separate.
#[derive(Clone)]
pub(super) struct ReservationReplay {
    pub(super) core:         ReplayCore,
    pub(super) reservations: Result<LiveReservationFacts, ReservationReplayError>,
}

impl ReservationReplay {
    pub(super) fn into_reservations(self) -> Result<Vec<Reservation>, ReservationReplayError> {
        self.reservations
            .map(LiveReservationFacts::into_reservations)
    }

    /// Fold the tail with the same reservation fold as `JournalReplay`.
    ///
    /// An incursion record needs the checkpointed incidents. Let the caller load those records.
    pub(super) fn extended_over(self, appended: &[u8]) -> Result<Option<Self>, JournalError> {
        self.extended_over_visiting(appended, |_| {})
    }

    pub(super) fn extended_over_visiting(
        mut self,
        appended: &[u8],
        mut visit: impl FnMut(&JournalEvent),
    ) -> Result<Option<Self>, JournalError> {
        let mut reservations = self.reservations.map(LiveReservationFacts::into_tail_fold);
        let replayed_lines =
            usize::try_from(self.core.record_count).map_err(JournalError::too_large)?;
        let mut needs_incidents = false;
        let complete_end = decode_complete_records(appended, replayed_lines + 1, |event, _| {
            visit(&event);
            needs_incidents |= matches!(
                event.operation,
                JournalOperation::Incursion { .. } | JournalOperation::ResolveIncursion { .. }
            );
            if !needs_incidents {
                if let Ok(fold) = &mut reservations {
                    fold.apply(&event);
                }
                self.core.repositories.insert(event.actor.repository);
                self.core.record_count += 1;
                self.core.generation = event.projection_generation;
            }
        })?;
        // A tail operation can refer to a settled reservation outside this fold.
        if needs_incidents {
            return Ok(None);
        }
        self.reservations = match reservations {
            Ok(fold) => {
                let Some(facts) = fold.finish() else {
                    return Ok(None);
                };
                Ok(facts)
            },
            Err(error) => Err(error),
        };
        let length = u64::try_from(complete_end).map_err(JournalError::too_large)?;
        self.core.end_offset = JournalByteOffset::from(u64::from(self.core.end_offset) + length);
        self.core.fingerprint = self.core.fingerprint.continued(&appended[..complete_end]);
        Ok(Some(self))
    }
}

impl From<JournalReplay> for ReservationReplay {
    fn from(replay: JournalReplay) -> Self {
        Self {
            core:         ReplayCore::from(&replay),
            reservations: replay.reservations.map(RetainedReservationSet::into_live),
        }
    }
}

/// A deterministic fingerprint over a journal's bytes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(super) struct JournalFingerprint(pub(super) u64);

/// The device and inode of an open journal file.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct JournalFileIdentity {
    device: u64,
    inode:  u64,
}

impl From<&Metadata> for JournalFileIdentity {
    fn from(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode:  metadata.ino(),
        }
    }
}

/// The open file whose prefix produced a prepared journal replay.
pub(super) struct JournalReplaySource {
    // Keep the inode allocated until no preparation can reuse its replay.
    _file:    File,
    identity: JournalFileIdentity,
}

impl JournalReplaySource {
    pub(super) fn open(path: &Path) -> Result<Self, JournalError> {
        let file = fs::File::open(path).map_err(FileOperationError::at(OPEN_JOURNAL, path))?;
        let identity = JournalFileIdentity::from(
            &file
                .metadata()
                .map_err(FileOperationError::at(INSPECT_JOURNAL, path))?,
        );
        Ok(Self::new(file, identity))
    }

    pub(super) const fn new(file: File, identity: JournalFileIdentity) -> Self {
        Self {
            _file: file,
            identity,
        }
    }

    pub(super) fn status(
        &self,
        metadata: &Metadata,
        end_offset: JournalByteOffset,
    ) -> JournalReplaySourceStatus {
        if JournalFileIdentity::from(metadata) == self.identity
            && metadata.len() >= u64::from(end_offset)
        {
            JournalReplaySourceStatus::Current
        } else {
            JournalReplaySourceStatus::ReplacedOrShortened
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum JournalReplaySourceStatus {
    Current,
    ReplacedOrShortened,
}

#[cfg(test)]
type AppendSync = Box<dyn Fn(&File) -> std::io::Result<()> + Send + Sync>;

/// The journal file opened at its fixed ledger path.
pub(super) struct Journal {
    path:        PathBuf,
    #[cfg(test)]
    append_sync: AppendSync,
}

/// Validated newline-terminated journal records, encoded before acquisition.
pub(super) struct PreparedJournalAppend(EncodedJournalAppend);

enum EncodedJournalAppend {
    Empty,
    Records {
        bytes:      Vec<u8>,
        generation: ProjectionGeneration,
    },
}

impl PreparedJournalAppend {
    pub(super) fn encode(events: &[JournalEvent], path: &Path) -> Result<Self, JournalAppendError> {
        let Some(last) = events.last() else {
            return Ok(Self(EncodedJournalAppend::Empty));
        };
        let mut records = Vec::new();
        for event in events {
            super::record_size::CallerJournalInput::from(&event.operation).validate(path)?;
            let record = super::record_size::DerivedJournalRecord::encode(event, path)?;
            records.extend(record.into_bytes());
        }
        Ok(Self(EncodedJournalAppend::Records {
            bytes:      records,
            generation: last.projection_generation(),
        }))
    }

    pub(super) fn records(&self) -> &[u8] {
        match &self.0 {
            EncodedJournalAppend::Empty => &[],
            EncodedJournalAppend::Records { bytes, .. } => bytes,
        }
    }
}

impl Journal {
    pub(super) fn path(&self) -> &Path { &self.path }
    /// Open the append-only journal, creating its empty file when initialization needs it.
    pub(super) fn open_or_create(path: &Path) -> Result<(Self, InitializationState), JournalError> {
        let initialization_state = if path.exists() {
            InitializationState::Existing
        } else {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(path)
                .map_err(FileOperationError::at(CREATE_JOURNAL, path))?;
            file.sync_all()
                .map_err(FileOperationError::at(SYNC_JOURNAL, path))?;
            InitializationState::Created
        };
        Ok((
            Self {
                path:                     path.to_owned(),
                #[cfg(test)]
                append_sync:              Box::new(File::sync_all),
            },
            initialization_state,
        ))
    }

    /// Open an initialized journal without creating any missing ledger state.
    pub(super) fn open_existing(path: &Path) -> Result<Self, JournalError> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(FileOperationError::at(OPEN_JOURNAL, path))?;
        Ok(Self {
            path:                     path.to_owned(),
            #[cfg(test)]
            append_sync:              Box::new(File::sync_all),
        })
    }

    #[cfg(test)]
    pub(super) fn set_append_sync_for_test(
        &mut self,
        sync: impl Fn(&File) -> std::io::Result<()> + Send + Sync + 'static,
    ) {
        self.append_sync = Box::new(sync);
    }

    /// Replay every complete record and repair one incomplete final record.
    pub(super) fn replay_repairing_tail(&self) -> Result<JournalReplay, JournalError> {
        let bytes =
            fs::read(&self.path).map_err(FileOperationError::at(READ_JOURNAL, &self.path))?;
        let (replay, complete_end) =
            replay_complete_records(&bytes).map_err(JournalError::at(&self.path))?;

        if complete_end != bytes.len() {
            self.truncate_to(replay.end_offset)?;
        }
        Ok(replay)
    }

    /// Advance `replay` over the records appended after its end offset and repair one incomplete
    /// final record.
    ///
    /// Reads only the bytes after [`JournalReplay::end_offset`], and leaves `replay` equal to
    /// [`Self::replay_repairing_tail`]. A journal shorter than that offset no longer holds the
    /// replayed bytes, so it is replayed whole.
    pub(super) fn advance_repairing_tail(
        &self,
        replay: &mut JournalReplay,
    ) -> Result<(), JournalError> {
        let _step = GateStep::JournalReplay.enter();
        let mut journal_file =
            fs::File::open(&self.path).map_err(FileOperationError::at(OPEN_JOURNAL, &self.path))?;
        let replayed_length = u64::from(replay.end_offset);
        if journal_file
            .metadata()
            .map_err(FileOperationError::at(INSPECT_JOURNAL, &self.path))?
            .len()
            < replayed_length
        {
            *replay = self.replay_repairing_tail()?;
            return Ok(());
        }
        journal_file
            .seek(SeekFrom::Start(replayed_length))
            .map_err(FileOperationError::at(SEEK_JOURNAL, &self.path))?;
        let mut appended = Vec::new();
        journal_file
            .read_to_end(&mut appended)
            .map_err(FileOperationError::at(READ_JOURNAL, &self.path))?;

        let complete_end = replay
            .advance_over(&appended)
            .map_err(JournalError::at(&self.path))?;
        if complete_end != appended.len() {
            self.truncate_to(replay.end_offset)?;
        }
        Ok(())
    }

    /// Advance an unlocked preparation over complete appended records. An unfinished write
    /// belongs to its writer and must remain available for a later read, never be truncated.
    /// Report a changed source so the caller can reload its checkpoint. Check the opened file
    /// because its identity can differ from an earlier lookup of the path.
    pub(super) fn advance_read_only_tail(
        path: &Path,
        replay: &mut JournalReplay,
        expected_source: &JournalReplaySource,
    ) -> Result<JournalReplaySourceStatus, JournalError> {
        let mut journal_file =
            fs::File::open(path).map_err(FileOperationError::at(OPEN_JOURNAL, path))?;
        let metadata = journal_file
            .metadata()
            .map_err(FileOperationError::at(INSPECT_JOURNAL, path))?;
        let replayed_length = u64::from(replay.end_offset);
        if expected_source.status(&metadata, replay.end_offset)
            == JournalReplaySourceStatus::ReplacedOrShortened
        {
            return Ok(JournalReplaySourceStatus::ReplacedOrShortened);
        }
        journal_file
            .seek(SeekFrom::Start(replayed_length))
            .map_err(FileOperationError::at(SEEK_JOURNAL, path))?;
        let mut appended = Vec::new();
        journal_file
            .read_to_end(&mut appended)
            .map_err(FileOperationError::at(READ_JOURNAL, path))?;
        replay
            .advance_over(&appended)
            .map_err(JournalError::at(path))?;
        Ok(JournalReplaySourceStatus::Current)
    }

    /// Cut the journal to `length` bytes, discarding an incomplete final record.
    fn truncate_to(&self, length: JournalByteOffset) -> Result<(), JournalError> {
        let journal_file = OpenOptions::new()
            .write(true)
            .open(&self.path)
            .map_err(FileOperationError::at(OPEN_JOURNAL, &self.path))?;
        journal_file
            .set_len(u64::from(length))
            .map_err(FileOperationError::at(TRUNCATE_JOURNAL, &self.path))?;
        journal_file
            .sync_all()
            .map_err(FileOperationError::at(SYNC_JOURNAL, &self.path))?;
        Ok(())
    }

    /// Replay complete records without opening the journal for mutation.
    pub(super) fn replay_read_only(path: &Path) -> Result<JournalReplay, JournalError> {
        let journal = File::open(path).map_err(FileOperationError::at(READ_JOURNAL, path))?;
        JournalReplay::empty()
            .extended_over_reader(&mut BufReader::new(journal), path, |_, _| {})
            .map_err(JournalError::at(path))
            .map(|(replay, _)| replay)
    }

    /// Replay complete records and keep their source file open.
    pub(super) fn replay_read_only_with_source(
        path: &Path,
    ) -> Result<(JournalReplay, JournalReplaySource, u64), JournalError> {
        let mut file = fs::File::open(path).map_err(FileOperationError::at(OPEN_JOURNAL, path))?;
        let metadata = file
            .metadata()
            .map_err(FileOperationError::at(INSPECT_JOURNAL, path))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(FileOperationError::at(READ_JOURNAL, path))?;
        let (replay, _) = replay_complete_records(&bytes).map_err(JournalError::at(path))?;
        let source = JournalReplaySource::new(file, JournalFileIdentity::from(&metadata));
        Ok((replay, source, metadata.len()))
    }

    #[cfg(test)]
    pub(super) fn replay_read_only_from_checkpoint(
        path: &Path,
        checkpoint: &ReplayCheckpoint<'_>,
    ) -> Result<JournalReplay, JournalError> {
        checkpoint.replay_journal(path).map(|(replay, _)| replay)
    }

    /// Append exactly one complete JSON record and sync it before cache publication.
    pub(super) fn append(&self, event: &JournalEvent) -> Result<(), JournalAppendError> {
        self.append_events(std::slice::from_ref(event))
    }

    /// Append one validated reconciliation set with one durable write barrier.
    pub(super) fn append_events(&self, events: &[JournalEvent]) -> Result<(), JournalAppendError> {
        self.append_prepared(&PreparedJournalAppend::encode(events, &self.path)?)
            .map(drop)
    }

    /// Confirm durability after an interrupted append left a complete record.
    pub(super) fn sync(&self) -> Result<(), JournalError> {
        let file = File::options()
            .write(true)
            .open(&self.path)
            .map_err(FileOperationError::at(OPEN_JOURNAL, &self.path))?;
        file.sync_all()
            .map_err(FileOperationError::at(SYNC_JOURNAL, &self.path))?;
        Ok(())
    }

    /// Persist exactly the validated records prepared before acquisition.
    pub(super) fn append_prepared(
        &self,
        prepared: &PreparedJournalAppend,
    ) -> Result<SessionJournalAppend, JournalAppendError> {
        #[cfg(test)]
        handle::check_before_append(&self.path);
        let EncodedJournalAppend::Records { bytes, generation } = &prepared.0 else {
            return Ok(SessionJournalAppend::Empty);
        };

        let _step = GateStep::JournalWrite.enter();
        let mut journal_file =
            OpenOptions::new()
                .append(true)
                .open(&self.path)
                .map_err(|error| {
                    JournalAppendError::Open(LedgerError::io(
                        "open the journal for append",
                        &self.path,
                        error,
                    ))
                })?;
        let metadata = journal_file.metadata().map_err(|error| {
            JournalAppendError::Open(LedgerError::io(
                "inspect the journal before append",
                &self.path,
                error,
            ))
        })?;
        journal_file.write_all(bytes).map_err(|error| {
            JournalAppendError::AfterOpen(LedgerError::io(
                "append records to the journal",
                &self.path,
                error,
            ))
        })?;
        PreparationWait::note_record();
        let end = journal_file.stream_position().map_err(|error| {
            JournalAppendError::AfterOpen(LedgerError::io(
                "read the journal position after append",
                &self.path,
                error,
            ))
        })?;
        #[cfg(test)]
        let sync = &self.append_sync;
        #[cfg(not(test))]
        let sync = File::sync_all;
        sync(&journal_file).map_err(|error| {
            JournalAppendError::AfterOpen(LedgerError::io(
                "sync the journal after append",
                &self.path,
                error,
            ))
        })?;
        Ok(SessionJournalAppend::Written(WrittenSessionJournalAppend {
            start: metadata.len(),
            end:   SessionJournalPosition {
                file: JournalFileIdentity::from(&metadata),
                end,
                generation: *generation,
            },
        }))
    }
}

impl JournalReplay {
    /// The replay of a journal with no records.
    pub(super) fn empty() -> Self {
        Self {
            reservations:        Ok(RetainedReservationSet::default()),
            coordination_events: Vec::new(),
            repositories:        BTreeSet::new(),
            record_count:        0,
            end_offset:          JournalByteOffset::from(0),
            fingerprint:         JournalFingerprint::EMPTY,
            generation:          ProjectionGeneration::from(0),
            superseded:          SupersededExtents::default(),
            finished_history:    FinishedHistory::default(),
            history:             ReplayHistory::Complete,
        }
    }

    /// Report the history that the readers of this replay asked for and did not find.
    pub(super) fn history_request(&self) -> HistoryRequest {
        let ReplayHistory::Drift(history) = &self.history else {
            return HistoryRequest::Satisfied;
        };
        let Ok(reservations) = &self.reservations else {
            return HistoryRequest::Complete;
        };
        if reservations.needs_complete_history() {
            return HistoryRequest::Complete;
        }
        let mut worktrees = reservations.requested_worktrees();
        if worktrees.is_empty() {
            return HistoryRequest::Satisfied;
        }
        worktrees.extend(&history.worktrees);
        HistoryRequest::Worktrees(worktrees)
    }

    /// Fold one decoded record, `record_bytes` long, the next after every record already replayed.
    ///
    /// Updates every field except the byte range, which [`Self::cover`] extends.
    fn apply_record(&mut self, event: JournalEvent, record_bytes: u64) {
        fold_reservations(
            &mut self.reservations,
            &event,
            |reservations, event| match reservations.apply(event) {
                // The ledger discards this fold and loads the history that it asked for.
                Err(_) if reservations.has_history_request() => Ok(()),
                applied => applied,
            },
        );
        if matches!(self.history, ReplayHistory::Complete) {
            self.observe_compaction(&event, record_bytes);
        }
        self.repositories.insert(event.actor.repository);
        self.record_count += 1;
        self.generation = event.projection_generation;
        if event.operation.is_coordination_record() {
            self.coordination_events.push(event);
        }
    }

    /// Record what compaction can remove once `event`, the next record, has folded.
    fn observe_compaction(&mut self, event: &JournalEvent, record_bytes: u64) {
        let history_changes = match &self.reservations {
            Ok(reservations) => self
                .finished_history
                .observe(event, record_bytes, reservations),
            Err(_) => Vec::new(),
        };
        self.superseded
            .observe(self.record_count, record_bytes, &event.operation);
        self.superseded.observe_history(
            history_changes,
            self.record_count,
            event.operation.is_merge_extent_observation(),
        );
    }

    /// Extend the replayed byte range over `complete_records`, the bytes that follow it.
    fn cover(&mut self, complete_records: &[u8]) -> Result<(), JournalError> {
        self.cover_with_fingerprint(
            complete_records.len(),
            self.fingerprint.continued(complete_records),
        )
    }

    fn cover_with_fingerprint(
        &mut self,
        length: usize,
        fingerprint: JournalFingerprint,
    ) -> Result<(), JournalError> {
        let length = u64::try_from(length).map_err(JournalError::too_large)?;
        self.end_offset = JournalByteOffset::from(u64::from(self.end_offset) + length);
        self.fingerprint = fingerprint;
        Ok(())
    }

    /// Fold the complete records at the start of `appended`, the journal bytes after
    /// [`Self::end_offset`].
    ///
    /// Returns the byte length of those complete records. A record that fails to decode leaves
    /// the replay unchanged, and its line number counts every record already replayed.
    fn advance_over(&mut self, appended: &[u8]) -> Result<usize, JournalError> {
        let replayed_lines = usize::try_from(self.record_count).map_err(JournalError::too_large)?;
        let mut records = Vec::new();
        let complete_end =
            decode_complete_records(appended, replayed_lines + 1, |event, bytes| {
                records.push((event, bytes));
            })?;
        self.cover(&appended[..complete_end])?;
        for (event, bytes) in records {
            self.apply_record(event, bytes);
        }
        Ok(complete_end)
    }

    /// This replay extended over the complete records at the start of `appended`, the journal
    /// bytes after [`Self::end_offset`], and the byte length of those records.
    ///
    /// Folds each record as it decodes, without holding the decoded records, so a record that
    /// fails to decode consumes the replay where [`Self::advance_over`] leaves it unchanged.
    pub(super) fn extended_over(mut self, appended: &[u8]) -> Result<(Self, usize), JournalError> {
        let replayed_lines = usize::try_from(self.record_count).map_err(JournalError::too_large)?;
        let complete_end =
            decode_complete_records(appended, replayed_lines + 1, |event, bytes| {
                self.apply_record(event, bytes);
            })?;
        self.cover(&appended[..complete_end])?;
        Ok((self, complete_end))
    }

    /// This replay extended over the complete records that `journal` reads from
    /// [`Self::end_offset`] to its end. `path` names the journal in a read error.
    ///
    /// Holds one record in memory at a time. Each event and its record's byte length, newline
    /// included, go to `visit` in append order, before the record folds.
    pub(super) fn extended_over_reader(
        mut self,
        journal: &mut impl BufRead,
        path: &Path,
        mut visit: impl FnMut(&JournalEvent, u64),
    ) -> Result<(Self, JournalEnding), JournalError> {
        let mut record = Vec::new();
        loop {
            record.clear();
            journal
                .read_until(b'\n', &mut record)
                .map_err(FileOperationError::at(READ_JOURNAL, path))?;
            let content = match record.split_last() {
                None => return Ok((self, JournalEnding::CompleteRecord)),
                Some((b'\n', content)) => content,
                Some(_) => return Ok((self, JournalEnding::IncompleteRecord)),
            };
            let replayed_lines =
                usize::try_from(self.record_count).map_err(JournalError::too_large)?;
            let event = decode_record(content, replayed_lines + 1)?;
            let record_bytes = u64::try_from(record.len()).map_err(JournalError::too_large)?;
            visit(&event, record_bytes);
            self.apply_record(event, record_bytes);
            self.cover(&record)?;
        }
    }
}

fn replay_complete_records(bytes: &[u8]) -> Result<(JournalReplay, usize), JournalError> {
    JournalReplay::empty().extended_over(bytes)
}

/// Decode every newline-terminated record in append order, passing each event and its record's
/// byte length, newline included, to `visit`.
///
/// Returns the byte length of the complete records; bytes after the last newline are ignored.
/// Corrupt records are numbered from `first_line`, the one-based journal line of the first
/// record in `bytes`.
fn decode_complete_records(
    bytes: &[u8],
    first_line: usize,
    mut visit: impl FnMut(JournalEvent, u64),
) -> Result<usize, JournalError> {
    let complete_records = complete_prefix(bytes);
    let Some((_, records)) = complete_records.split_last() else {
        return Ok(0);
    };
    for (line_index, record) in records.split(|byte| *byte == b'\n').enumerate() {
        let event = decode_record(record, first_line + line_index)?;
        let record_bytes = u64::try_from(record.len() + 1).map_err(JournalError::too_large)?;
        visit(event, record_bytes);
    }
    Ok(complete_records.len())
}

fn complete_prefix(bytes: &[u8]) -> &[u8] {
    bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(&[], |index| &bytes[..=index])
}

/// Decode every complete record, including the records no production reader retains.
#[cfg(test)]
pub(super) fn complete_record_events(bytes: &[u8]) -> Result<Vec<JournalEvent>, JournalError> {
    let mut events = Vec::new();
    decode_complete_records(bytes, 1, |event, _| events.push(event))?;
    Ok(events)
}

/// Apply one event to a reservation fold that has not yet failed.
///
/// The first failure replaces the set and no later event is applied, so
/// the fold stops at its first error.
fn fold_reservations<Set>(
    reservations: &mut Result<Set, ReservationReplayError>,
    event: &JournalEvent,
    apply: impl FnOnce(&mut Set, &JournalEvent) -> Result<(), ReservationReplayError>,
) {
    if let Ok(retained) = reservations
        && let Err(error) = apply(retained, event)
    {
        *reservations = Err(error);
    }
}

/// Decode one complete record, without its newline, with a single `JournalEvent` parse. `line` is
/// the record's one-based journal line.
///
/// `JournalSchemaHeader` is parsed only after that parse fails, to report a record from another
/// schema as `UnsupportedSchemaVersion` rather than `CorruptInteriorRecord`. The errors match
/// those of parsing the header first and the event second.
fn decode_record(record: &[u8], line: usize) -> Result<JournalEvent, JournalError> {
    if record.is_empty() {
        return Err(JournalError::CorruptInteriorRecord {
            path: JOURNAL_FILE_NAME.into(),
            line,
            error: "blank journal record".to_owned(),
        });
    }
    let record =
        std::str::from_utf8(record).map_err(|error| JournalError::CorruptInteriorRecord {
            path: JOURNAL_FILE_NAME.into(),
            line,
            error: error.to_string(),
        })?;
    let current_schema_version = SchemaVersion::from(CURRENT_SCHEMA_VERSION);
    match serde_json::from_str::<JournalEvent>(record) {
        Ok(event) if event.schema_version == current_schema_version => Ok(event),
        Ok(event) => Err(JournalError::UnsupportedSchemaVersion(
            JOURNAL_FILE_NAME.into(),
            event.schema_version,
        )),
        Err(event_error) => {
            let schema_header =
                serde_json::from_str::<JournalSchemaHeader>(record).map_err(|header_error| {
                    JournalError::CorruptInteriorRecord {
                        path: JOURNAL_FILE_NAME.into(),
                        line,
                        error: header_error.to_string(),
                    }
                })?;
            if schema_header.schema_version == current_schema_version {
                Err(JournalError::CorruptInteriorRecord {
                    path: JOURNAL_FILE_NAME.into(),
                    line,
                    error: event_error.to_string(),
                })
            } else {
                Err(JournalError::UnsupportedSchemaVersion(
                    JOURNAL_FILE_NAME.into(),
                    schema_header.schema_version,
                ))
            }
        },
    }
}

impl JournalFingerprint {
    /// The fingerprint of an empty journal: the FNV-1a offset basis.
    pub(super) const EMPTY: Self = Self(14_695_981_039_346_656_037);
    const FNV_PRIME: u64 = 1_099_511_628_211;

    /// The fingerprint of the bytes this one covers followed by `bytes`.
    ///
    /// FNV-1a's whole state is its running value, so continuing a prefix's fingerprint over the
    /// bytes that follow equals fingerprinting the joined bytes from [`Self::EMPTY`].
    pub(super) fn continued(self, bytes: &[u8]) -> Self {
        Self(bytes.iter().fold(self.0, |fingerprint, byte| {
            (fingerprint ^ u64::from(*byte)).wrapping_mul(Self::FNV_PRIME)
        }))
    }
}

/// A journal failure that prevents a reliable replay.
#[derive(Debug)]
pub(crate) enum JournalError {
    /// Filesystem access failed.
    Io(FileOperationError),
    /// A complete interior record could not be decoded.
    CorruptInteriorRecord {
        path:  PathBuf,
        /// The one-based record number that is invalid.
        line:  usize,
        /// The decoding failure.
        error: String,
    },
    /// A record names a schema this binary cannot safely interpret.
    UnsupportedSchemaVersion(PathBuf, SchemaVersion),
    /// The journal length cannot fit in the stored offset type.
    JournalTooLarge(PathBuf, TryFromIntError),
}

impl JournalError {
    pub(super) fn too_large(error: TryFromIntError) -> Self {
        Self::JournalTooLarge(JOURNAL_FILE_NAME.into(), error)
    }

    pub(super) fn proposed_for(self, path: &Path) -> LedgerError {
        match self {
            Self::CorruptInteriorRecord { line, error, .. } => {
                LedgerError::InvalidProposedRecord(path.to_owned(), line, error)
            },
            other => LedgerError::Journal(Self::at(path)(other)),
        }
    }

    // In-memory replay knows the file name. File readers also know its directory.
    pub(super) fn at(path: &Path) -> impl FnOnce(Self) -> Self + '_ {
        move |mut error| {
            match &mut error {
                Self::Io(_) => {},
                Self::CorruptInteriorRecord { path: source, .. }
                | Self::UnsupportedSchemaVersion(source, _)
                | Self::JournalTooLarge(source, _) => path.clone_into(source),
            }
            error
        }
    }
}

impl Display for JournalError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::CorruptInteriorRecord { path, line, error } => {
                write!(
                    formatter,
                    "journal record {line} is corrupt at {}: {error}",
                    path.display()
                )
            },
            Self::UnsupportedSchemaVersion(path, version) => {
                write!(
                    formatter,
                    "journal schema version {version} is unsupported at {}",
                    path.display()
                )
            },
            Self::JournalTooLarge(path, error) => write!(
                formatter,
                "journal at {} is too large: {error}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for JournalError {}

impl From<FileOperationError> for JournalError {
    fn from(error: FileOperationError) -> Self { Self::Io(error) }
}

/// A failure while encoding or appending one proposed journal fact.
#[derive(Debug)]
pub(super) enum JournalAppendError {
    /// Opening the journal failed before the append could write.
    Open(LedgerError),
    /// An operation failed after the journal opened. It can contain some or all of the record.
    AfterOpen(LedgerError),
    /// The proposed fact could not be encoded.
    Serialization(PathBuf, serde_json::Error),
    /// The proposed fact exceeds the bounded record format.
    RecordTooLarge {
        path:    PathBuf,
        /// The serialized record length, including its newline.
        bytes:   usize,
        /// Which limit was exceeded, and so whether any caller can correct it.
        ceiling: RecordCeiling,
    },
}

impl Display for JournalAppendError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(error) | Self::AfterOpen(error) => error.fmt(formatter),
            Self::Serialization(path, error) => {
                write!(
                    formatter,
                    "could not serialize journal record for {}: {error}",
                    path.display()
                )
            },
            Self::RecordTooLarge {
                path,
                bytes,
                ceiling,
            } => {
                write!(
                    formatter,
                    "proposed journal record for {} is too large: {bytes} bytes, above the {}-byte limit",
                    path.display(),
                    ceiling.maximum_bytes()
                )
            },
        }
    }
}

impl std::error::Error for JournalAppendError {}

#[cfg(test)]
pub(super) use tests::fold_sequence_events;
#[cfg(test)]
pub(super) use tests::round_trip_sequence_events;
#[cfg(test)]
pub(super) use tests::settled_history_events;

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::io::BufReader;
    use std::io::Write;
    use std::path::Path;

    use serde_json::Value;
    use tempfile::tempdir;

    use super::BlockedIncursionPath;
    use super::BlockedIncursionPathSet;
    use super::BypassedMergeIdentity;
    use super::CURRENT_SCHEMA_VERSION;
    use super::CanonicalWorktreeRoot;
    use super::ClaimHeadCommit;
    use super::ClaimHeadSnapshot;
    use super::ClaimSource;
    use super::ClaudeCodeSessionAtMutation;
    use super::CollisionPathSet;
    use super::CoordinationIdentityProvenance;
    use super::EnvironmentValueAtMutation;
    use super::ExplicitWidenReason;
    use super::ForeignReservationIdSet;
    use super::FullRefName;
    use super::IncursionPathSet;
    use super::InvalidBypassedMergeIdentity;
    use super::InvocationDirectoryAtMutation;
    use super::JOURNAL_FILE_NAME;
    use super::Journal;
    use super::JournalActor;
    use super::JournalAppendError;
    use super::JournalEnding;
    use super::JournalError;
    use super::JournalEvent;
    use super::JournalMutationIdentityInputs;
    use super::JournalOperation;
    use super::JournalReplay;
    use super::JournalReplaySource;
    use super::JournalReplaySourceStatus;
    use super::JournalSchemaHeader;
    use super::MAXIMUM_JOURNAL_RECORD_BYTES;
    use super::MAXIMUM_RECORDED_IDENTITY_INPUT_VALUE_BYTES;
    use super::NonEmptyReservationPurpose;
    use super::OrderingDirection;
    use super::ProjectionGeneration;
    use super::ProtectedPhaseStartHead;
    use super::RecordCeiling;
    use super::ReleaseSource;
    use super::ReservationPurpose;
    use super::ReservationReplayError;
    use super::ReservationScope;
    use super::ReservationScopeAdditionSet;
    use super::ReservationScopeSet;
    use super::RetainedReservationSet;
    use super::ScopeKind;
    use super::TrunkCommitAtClaim;
    use super::WidenCause;
    use super::WorkPlanReference;
    use super::WorktreeAdministrativeLocator;
    use super::complete_record_events;
    use super::replay_complete_records;
    use crate::answer::AuthorizedOverlap;
    use crate::answer::AuthorizedOverlapScopeSet;
    use crate::answer::AuthorizedOverlapSet;
    use crate::answer::ConflictAuthorization;
    use crate::answer::OverlapAuthorizationReason;
    use crate::answer::OverlapScopeRevision;
    use crate::ids::CoordinationRunId;
    use crate::ids::EdgeId;
    use crate::ids::EventId;
    use crate::ids::GitObjectId;
    use crate::ids::RecordedAt;
    use crate::ids::RepoInstanceId;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;
    use crate::ids::SchemaVersion;
    use crate::ids::WorkPlanPhase;
    use crate::ids::WorktreeId;
    use crate::reservation::IntegrationEvidenceStatus;
    use crate::reservation::IntegrationProof;
    use crate::reservation::IntegrationWitness;
    use crate::reservation::ReleaseDisposition;

    const HOLDER_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a20";

    #[test]
    fn journal_diagnostics_name_the_source() {
        let path = || std::path::PathBuf::from("/ledger/journal.ndjson");
        let size = u8::try_from(256).expect_err("256 exceeds a byte");
        let proposed = JournalError::CorruptInteriorRecord {
            path:  path(),
            line:  2,
            error: "blank journal record".into(),
        };
        assert_eq!(
            proposed.proposed_for(&path()).to_string(),
            "proposed record 2 for /ledger/journal.ndjson is corrupt: blank journal record"
        );
        let too_large = format!("journal at /ledger/journal.ndjson is too large: {size}");
        for (error, expected) in [
            (
                JournalError::CorruptInteriorRecord {
                    path:  path(),
                    line:  2,
                    error: "blank journal record".into(),
                },
                "journal record 2 is corrupt at /ledger/journal.ndjson: blank journal record",
            ),
            (
                JournalError::UnsupportedSchemaVersion(path(), SchemaVersion::from(3)),
                "journal schema version 3 is unsupported at /ledger/journal.ndjson",
            ),
            (
                JournalError::JournalTooLarge(path(), size),
                too_large.as_str(),
            ),
        ] {
            assert_eq!(error.to_string(), expected);
            assert_eq!(
                super::LedgerError::Journal(error).to_string(),
                format!("journal replay failed: {expected}")
            );
        }
        let error = JournalAppendError::RecordTooLarge {
            path:    path(),
            bytes:   20000,
            ceiling: RecordCeiling::Declared,
        };
        assert_eq!(
            error.to_string(),
            format!(
                "proposed journal record for /ledger/journal.ndjson is too large: 20000 bytes, above the {MAXIMUM_JOURNAL_RECORD_BYTES}-byte limit"
            )
        );
        let error = JournalAppendError::Serialization(
            path(),
            serde_json::Error::io(std::io::Error::other("denied")),
        );
        assert_eq!(
            error.to_string(),
            "could not serialize journal record for /ledger/journal.ndjson: denied"
        );
    }

    #[test]
    fn journal_read_error_names_the_path() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("missing");
        let cause = std::fs::read(&path)
            .err()
            .ok_or("expected missing journal")?;
        let error = super::Journal::replay_read_only(&path)
            .err()
            .ok_or("expected read failure")?;
        assert_eq!(
            error.to_string(),
            format!("Cannot read the journal at {}: {cause}", path.display())
        );
        Ok(())
    }

    fn write_claim_journal(
        directory: &Path,
        claims: usize,
    ) -> Result<Vec<ReservationId>, Box<dyn std::error::Error>> {
        let ids = (0..claims)
            .map(|_| ReservationId::new())
            .collect::<Vec<_>>();
        let mut journal = fs::File::create(directory.join(JOURNAL_FILE_NAME))?;
        for id in &ids {
            let mut event = serde_json::to_value(fully_populated_claim_event())?;
            event["reservation_id"] = serde_json::to_value(id)?;
            // The journal keeps the field order of `JournalEvent`.
            let event: JournalEvent = serde_json::from_value(event)?;
            writeln!(journal, "{}", serde_json::to_string(&event)?)?;
        }
        Ok(ids)
    }

    /// Read parts of one record each, and return the claims and the number of parts.
    fn read_claims_in_parts(
        directory: &Path,
        mut position: Option<super::SessionJournalPosition>,
    ) -> Result<(Vec<ReservationId>, usize), JournalError> {
        let mut claims = Vec::new();
        for parts in 1.. {
            let read = super::read_claim_records(directory, position, 1, |event| {
                if let JournalOperation::Claim { reservation_id, .. } = &event.operation {
                    claims.push(*reservation_id);
                }
            })?;
            match read {
                super::ClaimRecordsRead::To(end) => position = Some(end),
                super::ClaimRecordsRead::All => return Ok((claims, parts)),
            }
        }
        Ok((claims, 0))
    }

    /// The last part finds only a record that another process still writes.
    #[test]
    fn claim_record_parts_continue_where_the_last_part_ended()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let ids = write_claim_journal(directory.path(), 3)?;
        let mut journal = fs::File::options()
            .append(true)
            .open(directory.path().join(JOURNAL_FILE_NAME))?;
        journal.write_all(br#"{"op":"claim""#)?;

        assert_eq!(read_claims_in_parts(directory.path(), None)?, (ids, 4));
        Ok(())
    }

    #[test]
    fn a_replaced_journal_gives_its_claim_records_from_the_start()
    -> Result<(), Box<dyn std::error::Error>> {
        let (old, new) = (tempdir()?, tempdir()?);
        write_claim_journal(old.path(), 1)?;
        let super::ClaimRecordsRead::To(position) =
            super::read_claim_records(old.path(), None, 1, |_| {})?
        else {
            return Err("the part should end at the first record".into());
        };
        let ids = write_claim_journal(new.path(), 2)?;

        assert_eq!(read_claims_in_parts(new.path(), Some(position))?, (ids, 3));
        Ok(())
    }

    #[test]
    fn entering_commit_union_preserves_all_evidence_in_unique_wire_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let earlier: GitObjectId = "1111111111111111111111111111111111111111".parse()?;
        let shared: GitObjectId = "2222222222222222222222222222222222222222".parse()?;
        let later: GitObjectId = "3333333333333333333333333333333333333333".parse()?;
        let left = super::EnteringCommitSet::try_from(vec![later.clone(), shared.clone()])?;
        let right = super::EnteringCommitSet::try_from(vec![shared.clone(), earlier.clone()])?;
        let combined = left.union(right);
        assert_eq!(combined.as_slice(), &[earlier, shared, later]);
        let serialized = serde_json::to_string(&combined)?;
        let replayed: super::EnteringCommitSet = serde_json::from_str(&serialized)?;
        assert_eq!(replayed, combined);
        Ok(())
    }

    /// A refusal naming an existing holder without acquiring any reservation of its own.
    fn overlap_refused_event(
        verb: super::RefusedVerb,
    ) -> Result<JournalEvent, Box<dyn std::error::Error>> {
        let scopes = ReservationScopeSet::try_from(vec![ReservationScope {
            path: "shared.rs".parse()?,
            kind: ScopeKind::File,
        }])?;
        Ok(JournalEvent::for_operation(
            test_actor(),
            ProjectionGeneration::from(1),
            JournalOperation::OverlapRefused {
                verb,
                scopes: scopes.clone(),
                holders: super::RefusingHolderSet::try_from(vec![super::RefusingHolder {
                    reservation_id: HOLDER_RESERVATION_ID.parse()?,
                    scopes,
                }])?,
            },
        ))
    }

    #[test]
    fn a_tree_declaration_does_not_charge_observed_holder_bindings_to_the_caller()
    -> Result<(), Box<dyn std::error::Error>> {
        let scope = serde_json::json!([{"kind":"tree", "path":"crates/hana/tests"}]);
        let authorizations = (0..124).map(|index| {
            let id = ReservationId::new();
            serde_json::json!({
                "kind": "override", "blocker": id, "reason": "allow parallel work",
                "overlaps": [{
                    "reservation_id": id, "scope_revision": "a".repeat(64),
                    "scopes": [{"kind":"file", "path":format!("crates/hana/tests/holder_{index}.rs")}],
                }],
            })
        }).collect::<Vec<_>>();
        let operation: JournalOperation = serde_json::from_value(serde_json::json!({
            "op": "answer", "scopes": scope, "authorizations": authorizations,
        }))?;
        let event =
            JournalEvent::for_operation(test_actor(), ProjectionGeneration::from(1), operation);
        let encoded = super::PreparedJournalAppend::encode(
            std::slice::from_ref(&event),
            super::Path::new("/ledger/journal.ndjson"),
        )?;
        assert!(encoded.records().len() > MAXIMUM_JOURNAL_RECORD_BYTES);
        assert_eq!(
            super::complete_record_events(encoded.records())?,
            vec![event]
        );
        Ok(())
    }

    #[test]
    fn repository_evidence_does_not_consume_the_callers_record_budget()
    -> Result<(), Box<dyn std::error::Error>> {
        let scopes = (0..128)
            .map(|index| {
                serde_json::json!({
                    "kind": "file", "path": format!("src/{index}/{}.rs", "long_path".repeat(24)),
                })
            })
            .collect::<Vec<_>>();
        let holder = ReservationId::new();
        let mut operations = vec![
            serde_json::json!({
                "op": "overlap_refused", "verb": "claim",
                "scopes": [{"kind": "tree", "path": "src"}],
                "holders": [{"reservation_id": holder, "scopes": scopes}],
            }),
            serde_json::json!({
                "op": "sequence", "predecessor": holder,
                "successor": ReservationId::new(), "edge_id": crate::ids::EdgeId::new(),
                "scopes": scopes, "reason": "incorporate predecessor first",
            }),
            serde_json::json!({
                "op": "forced_integration_permit",
                "permit_id": crate::ids::ForcedIntegrationPermitId::new(),
                "reservation_id": holder, "reason": "accept outstanding holds",
                "skipped_holds": {"kind": "ordering_edges", "edges": (0..256).map(|_| {
                    serde_json::json!({"edge_id": crate::ids::EdgeId::new(), "predecessor": ReservationId::new()})
                }).collect::<Vec<_>>()},
            }),
        ];
        for source in [
            serde_json::json!({"kind": "enrolled"}),
            serde_json::json!({"kind": "cover", "covered_branch": "refs/heads/integration"}),
        ] {
            let mut claim = serde_json::to_value(fold_claim(HOLDER_RESERVATION_ID, "src")?)?;
            claim["source"] = source;
            claim["scopes"] = serde_json::json!(scopes);
            operations.push(claim);
        }
        for operation in operations {
            let operation: JournalOperation = serde_json::from_value(operation)?;
            let event =
                JournalEvent::for_operation(test_actor(), ProjectionGeneration::from(1), operation);
            let encoded = super::PreparedJournalAppend::encode(
                std::slice::from_ref(&event),
                super::Path::new("/ledger/journal.ndjson"),
            )?;
            assert!(encoded.records().len() > MAXIMUM_JOURNAL_RECORD_BYTES);
            assert_eq!(
                super::complete_record_events(encoded.records())?,
                vec![event]
            );
        }
        Ok(())
    }

    #[test]
    fn overlap_refused_round_trips_in_the_current_schema() -> Result<(), Box<dyn std::error::Error>>
    {
        for (verb, wire_verb) in [
            (super::RefusedVerb::Check, "check"),
            (super::RefusedVerb::Claim, "claim"),
        ] {
            let event = overlap_refused_event(verb)?;
            let value = serde_json::to_value(&event)?;
            assert_eq!(value["schema_version"], CURRENT_SCHEMA_VERSION);
            assert_eq!(value["op"], "overlap_refused");
            assert_eq!(value["verb"], wire_verb);
            assert_eq!(serde_json::from_value::<JournalEvent>(value)?, event);
        }
        Ok(())
    }

    #[test]
    fn overlap_refused_stays_out_of_coordination_readers() -> Result<(), Box<dyn std::error::Error>>
    {
        let event = overlap_refused_event(super::RefusedVerb::Check)?;
        assert!(!event.operation.is_coordination_record());
        Ok(())
    }

    #[test]
    fn overlap_refused_leaves_retained_reservations_unchanged()
    -> Result<(), Box<dyn std::error::Error>> {
        let claim = JournalEvent::for_operation(
            test_actor(),
            ProjectionGeneration::from(1),
            fold_claim(HOLDER_RESERVATION_ID, "shared.rs")?,
        );
        let expected = RetainedReservationSet::replay(std::slice::from_ref(&claim))?;
        let events = [claim, overlap_refused_event(super::RefusedVerb::Claim)?];
        assert_eq!(RetainedReservationSet::replay(&events)?, expected);
        Ok(())
    }

    #[test]
    fn overlap_refused_requires_at_least_one_conflicting_holder() {
        assert!(super::RefusingHolderSet::try_from([].as_slice()).is_err());
    }

    #[test]
    fn legacy_evidence_revalidated_defaults_to_evaluated_trunk_witness()
    -> Result<(), Box<dyn std::error::Error>> {
        let trunk = "1111111111111111111111111111111111111111";
        for proof in [
            None,
            Some("protected_tip_ancestor"),
            Some("scoped_patch_equivalent"),
        ] {
            let mut status = serde_json::json!({"status": "integrated", "trunk_oid": trunk});
            if let Some(proof) = proof {
                status["proof"] = serde_json::json!(proof);
            }
            let operation: JournalOperation = serde_json::from_value(serde_json::json!({
                "op": "evidence_revalidated",
                "reservation_id": HOLDER_RESERVATION_ID,
                "status": status,
                "edit_blocking_status": "clear",
            }))?;
            let JournalOperation::EvidenceRevalidated {
                status:
                    IntegrationEvidenceStatus::Integrated {
                        trunk_oid,
                        proof: actual_proof,
                        witness,
                    },
                ..
            } = operation
            else {
                return Err("legacy record must decode as integrated evidence".into());
            };
            assert_eq!(trunk_oid, trunk.parse::<GitObjectId>()?);
            assert_eq!(witness, IntegrationWitness::EvaluatedTrunk);
            assert_eq!(witness.resolve(&trunk_oid).as_ref(), &trunk_oid);
            assert_eq!(
                actual_proof,
                match proof {
                    Some("scoped_patch_equivalent") => IntegrationProof::ScopedPatchEquivalent,
                    _ => IntegrationProof::ProtectedTipAncestor,
                }
            );
        }
        Ok(())
    }

    #[test]
    fn release_without_a_source_loads_and_writes_back_unchanged()
    -> Result<(), Box<dyn std::error::Error>> {
        let legacy = serde_json::json!({
            "op": "release",
            "reservation_id": HOLDER_RESERVATION_ID,
            "disposition": {"kind": "integrated"},
        });
        let operation: JournalOperation = serde_json::from_value(legacy.clone())?;
        assert!(matches!(
            &operation,
            JournalOperation::Release {
                release, ..
            } if release.disposition() == ReleaseDisposition::Integrated && release.source().is_none()
        ));
        assert_eq!(serde_json::to_value(&operation)?, legacy);

        let mut recorded = legacy;
        recorded["source"] = serde_json::json!("reconciliation");
        let operation: JournalOperation = serde_json::from_value(recorded.clone())?;
        assert!(matches!(
            &operation,
            JournalOperation::Release {
                release, ..
            } if release.source() == Some(ReleaseSource::Reconciliation)
        ));
        assert_eq!(serde_json::to_value(&operation)?, recorded);
        Ok(())
    }

    #[test]
    fn trunk_observation_inventory_uses_the_exhaustive_wire_match() {
        let resolved = "1111111111111111111111111111111111111111"
            .parse::<TrunkCommitAtClaim>()
            .expect("fixture object id should parse");
        let unresolved = TrunkCommitAtClaim::from(
            "refs/heads/main"
                .parse::<FullRefName>()
                .expect("fixture reference should parse"),
        );
        assert_eq!(resolved.wire_name(), "resolved_object_id");
        assert_eq!(unresolved.wire_name(), "unresolved_reference");
        assert_eq!(
            TrunkCommitAtClaim::WIRE_ALTERNATIVES,
            ["resolved_object_id", "unresolved_reference"]
        );
    }

    #[test]
    fn tree_scope_covers_its_path_and_component_descendants() {
        let scope = reservation_scope("src", ScopeKind::Tree);
        let scopes = ReservationScopeSet::try_from(vec![scope.clone()])
            .expect("tree scope set should be non-empty");

        assert!(scope.covers_path(b"src"));
        assert!(scope.covers_path(b"src/a.rs"));
        assert!(!scope.covers_path(b"srcfoo/a.rs"));
        assert!(scopes.covers_path(b"src/a.rs"));
    }

    #[test]
    fn file_scope_covers_only_its_path() {
        let scope = reservation_scope("src/a.rs", ScopeKind::File);
        let scopes = ReservationScopeSet::try_from(vec![scope.clone()])
            .expect("file scope set should be non-empty");

        assert!(scope.covers_path(b"src/a.rs"));
        assert!(!scope.covers_path(b"src/a.rs/child"));
        assert!(!scope.covers_path(b"src/b.rs"));
        assert!(!scope.covers_path(b"src/a.rs.bak"));
        assert!(scopes.covers_path(b"src/a.rs"));
    }

    #[test]
    fn bypassed_merge_identity_rejects_shell_and_json_metacharacters() {
        assert!(matches!(
            BypassedMergeIdentity::from_hook_token("merge-\"quoted"),
            Err(InvalidBypassedMergeIdentity::UnsupportedCharacter('"'))
        ));
        assert!(matches!(
            BypassedMergeIdentity::from_hook_token("merge-\\escaped"),
            Err(InvalidBypassedMergeIdentity::UnsupportedCharacter('\\'))
        ));

        let generated = BypassedMergeIdentity::from(CoordinationRunId::new());
        assert!(BypassedMergeIdentity::from_hook_token(&generated.0).is_ok());
    }

    #[test]
    fn reservation_purpose_rejects_whitespace_and_stores_trimmed_text() {
        assert!(" \t\n".parse::<NonEmptyReservationPurpose>().is_err());
        let reservation_purpose = "  protected work  "
            .parse::<NonEmptyReservationPurpose>()
            .expect("non-whitespace purpose should parse");

        assert_eq!(reservation_purpose.to_string(), "protected work");
    }

    #[test]
    fn a_truncated_final_record_is_removed_before_replay() {
        let temporary_directory = tempdir().expect("temporary directory should exist");
        let journal_path = temporary_directory.path().join("journal.ndjson");
        let (journal, _) = Journal::open_or_create(&journal_path).expect("journal should open");
        let actor = test_actor();
        journal
            .append(&super::JournalEvent::for_operation(
                actor,
                ProjectionGeneration::from(1),
                JournalOperation::Renew {
                    reservation_id: ReservationId::new(),
                },
            ))
            .expect("record should append");
        fs::OpenOptions::new()
            .append(true)
            .open(&journal_path)
            .expect("journal should open for test tail")
            .write_all(b"{\"op\":")
            .expect("test tail should write");

        let replay = journal.replay_repairing_tail().expect("tail should repair");

        assert_eq!(replay.record_count, 1);
        assert!(
            fs::read(&journal_path)
                .expect("journal should read")
                .ends_with(b"\n")
        );
    }

    #[test]
    fn a_corrupt_complete_record_is_not_repaired_away() -> Result<(), &'static str> {
        let temporary_directory = tempdir().expect("temporary directory should exist");
        let journal_path = temporary_directory.path().join("journal.ndjson");
        fs::write(&journal_path, b"not-json\n{}\n").expect("test journal should write");
        let (journal, _) = Journal::open_or_create(&journal_path).expect("journal should open");

        let failure = journal.replay_repairing_tail();
        assert!(failure.is_err());
        let Err(cause) = serde_json::from_str::<JournalSchemaHeader>("not-json") else {
            return Err("the invalid journal header decoded");
        };
        assert_eq!(
            failure.err().map(|error| error.to_string()),
            Some(format!(
                "journal record 1 is corrupt at {}: {cause}",
                journal_path.display()
            ))
        );
        Ok(())
    }

    #[test]
    fn an_unsupported_schema_precedes_version_specific_operation_decoding() {
        let future_record = b"{\"schema_version\":3,\"op\":\"future_operation\"}\n";

        assert!(matches!(
            replay_complete_records(future_record),
            Err(JournalError::UnsupportedSchemaVersion(_,version))
                if version == SchemaVersion::from(3)
        ));
    }

    #[test]
    fn a_decodable_record_from_another_schema_is_unsupported() {
        let mut record = serde_json::to_value(super::JournalEvent::for_operation(
            test_actor(),
            ProjectionGeneration::from(1),
            JournalOperation::Renew {
                reservation_id: ReservationId::new(),
            },
        ))
        .expect("record should encode");
        let other_schema_version = CURRENT_SCHEMA_VERSION + 1;
        record["schema_version"] = serde_json::json!(other_schema_version);
        let record = format!("{record}\n");

        assert!(matches!(
            replay_complete_records(record.as_bytes()),
            Err(JournalError::UnsupportedSchemaVersion(_,version))
                if version == SchemaVersion::from(other_schema_version)
        ));
    }

    #[test]
    fn a_record_without_a_schema_version_reports_the_header_error() {
        let record = b"{\"op\":\"renew\"}\n";

        assert!(matches!(
            replay_complete_records(record),
            Err(JournalError::CorruptInteriorRecord { line: 1, error,.. })
                if error.contains("schema_version")
        ));
    }

    #[test]
    fn first_touch_source_round_trips_in_the_current_schema() {
        let encoded = serde_json::to_string(&ClaimSource::FirstTouch)
            .expect("first-touch source should encode");
        let decoded = serde_json::from_str::<ClaimSource>(&encoded)
            .expect("first-touch source should decode");

        assert_eq!(decoded, ClaimSource::FirstTouch);
    }

    #[test]
    fn enrolled_source_round_trips_in_the_current_schema() {
        let encoded =
            serde_json::to_string(&ClaimSource::Enrolled).expect("enrolled source should encode");
        let decoded =
            serde_json::from_str::<ClaimSource>(&encoded).expect("enrolled source should decode");

        assert_eq!(encoded, r#"{"kind":"enrolled"}"#);
        assert_eq!(decoded, ClaimSource::Enrolled);
    }

    #[test]
    fn a_malformed_current_schema_record_remains_corrupt() {
        let malformed_record = format!(
            "{{\"schema_version\":{CURRENT_SCHEMA_VERSION},\"op\":\"future_operation\"}}\n"
        );

        assert!(matches!(
            replay_complete_records(malformed_record.as_bytes()),
            Err(JournalError::CorruptInteriorRecord { line: 1, .. })
        ));
    }

    #[test]
    fn fully_populated_claim_fits_the_journal_record_limit() {
        let temporary_directory = tempdir().expect("temporary directory should exist");
        let journal_path = temporary_directory.path().join("journal.ndjson");
        let (journal, _) = Journal::open_or_create(&journal_path).expect("journal should open");
        let journal_event = JournalEvent {
            identity_inputs: largest_recorded_identity_inputs(),
            ..fully_populated_claim_event()
        };
        assert!(matches!(
            &journal_event.operation,
            JournalOperation::Claim { .. }
        ));
        let JournalOperation::Claim { scopes, .. } = &journal_event.operation else {
            return;
        };
        assert_eq!(scopes.as_slice().len(), 3);

        journal
            .append(&journal_event)
            .expect("fully populated claim should append");

        let record_bytes = fs::read(&journal_path)
            .expect("appended journal should read")
            .len();
        assert!(
            record_bytes <= MAXIMUM_JOURNAL_RECORD_BYTES,
            "{record_bytes} record bytes exceed {MAXIMUM_JOURNAL_RECORD_BYTES}"
        );
        assert_eq!(
            journal
                .replay_repairing_tail()
                .expect("appended claim should replay")
                .coordination_events,
            vec![journal_event]
        );
    }

    #[test]
    fn fully_populated_claim_preserves_the_v1_json_scalars() {
        let serialized = serde_json::to_value(fully_populated_claim_event())
            .expect("journal event should serialize");

        assert_eq!(
            serialized,
            serde_json::json!({
                "schema_version": CURRENT_SCHEMA_VERSION,
                "event_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b",
                "actor": {
                    "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c",
                    "worktree": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d",
                    "run": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e",
                },
                "at": "2026-08-23T17:34:54.123Z",
                "projection_generation": 9,
                "op": "claim",
                "reservation_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f",
                "scopes": [
                    {"path": "crates/cargo-berth/src", "kind": "tree"},
                    {"path": "crates/cargo-berth/tests", "kind": "tree"},
                    {"path": "docs/berth-plan.md", "kind": "file"},
                ],
                "source": {
                    "kind": "work_plan",
                    "plan": "docs/berth-plan.md",
                    "phase": "3b",
                },
                "purpose": {
                    "kind": "explained",
                    "explanation": "The ledger records durable coordination facts before a worktree claims paths.",
                },
                "trunk_at_claim": "1111111111111111111111111111111111111111",
                "head_snapshot": {
                    "kind": "branch",
                    "full_ref": "refs/heads/feature/ledger-transactions",
                    "head": "2222222222222222222222222222222222222222",
                },
                "phase_start_head": "3333333333333333333333333333333333333333",
                "worktree_root": "/Users/example/rust/cargo-berth-init",
                "worktree_administrative_locator": "worktrees/cargo-berth-init",
                "authorization": {
                    "kind": "sequence",
                    "overlaps": [{
                        "reservation_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a20",
                        "scope_revision": "df873a5bad02eda3220df7b570e5ee5fb0952a9126edd8510298a36a39899861",
                        "scopes": [
                            {"path": "crates/cargo-berth/src", "kind": "tree"},
                            {"path": "docs/berth-plan.md", "kind": "file"},
                        ],
                    }],
                    "blocker": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a20",
                    "direction": "requester_before_holder",
                    "edge_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a21",
                    "reason": "The implementation must precede the dependent documentation update.",
                },
                "coordination_identity_provenance": "presented",
            })
        );
    }

    #[test]
    fn only_a_derived_observation_is_written_without_process_inputs()
    -> Result<(), Box<dyn std::error::Error>> {
        let (events, _) = round_trip_sequence_events()?;
        let mut without_inputs = BTreeSet::new();
        let mut with_inputs = BTreeSet::new();
        for event in events {
            let written = serde_json::to_value(JournalEvent::for_operation(
                event.actor,
                event.projection_generation,
                event.operation,
            ))?;
            let operation = written["op"]
                .as_str()
                .ok_or("a record names its operation")?;
            if written.get("identity_inputs").is_none() {
                without_inputs.insert(operation.to_owned());
            } else {
                assert_eq!(written["identity_inputs"]["status"], "recorded");
                with_inputs.insert(operation.to_owned());
            }
        }
        assert_eq!(
            without_inputs,
            BTreeSet::from(
                [
                    "merge_extent_observed",
                    "holder_merge_extent_observed",
                    "evidence_revalidated",
                    "scoped_patch_equivalence_checked",
                    "scoped_patch_comparison_attempted",
                    "successor_scoped_patch_equivalence_checked",
                    "successor_scoped_patch_comparison_attempted",
                ]
                .map(str::to_owned)
            )
        );
        assert!(with_inputs.contains("claim"), "{with_inputs:?}");
        assert!(with_inputs.is_disjoint(&without_inputs));
        Ok(())
    }

    #[test]
    fn identity_inputs_recorded_before_the_claude_code_session_decode_as_unrecorded()
    -> Result<(), serde_json::Error> {
        let recorded_before_capture = serde_json::json!({
            "status": "recorded",
            "invocation_directory": {
                "status": "utf8",
                "path": "/Users/example/rust/cargo-berth-init",
            },
            "cargo_berth_session_id": {"status": "utf8", "value": "session-4134"},
            "cargo_berth_run": {"status": "unset"},
            "git_dir": {"status": "unset"},
            "git_common_dir": {"status": "unset"},
        });

        let decoded = serde_json::from_value::<JournalMutationIdentityInputs>(
            recorded_before_capture.clone(),
        )?;

        assert!(matches!(
            decoded,
            JournalMutationIdentityInputs::Recorded {
                claude_code_session_id: ClaudeCodeSessionAtMutation::Unrecorded,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(&decoded)?, recorded_before_capture);
        Ok(())
    }

    #[test]
    fn a_recorded_claude_code_session_is_written_as_its_environment_state()
    -> Result<(), serde_json::Error> {
        for state in [
            EnvironmentValueAtMutation::Unset,
            EnvironmentValueAtMutation::Utf8 {
                value: "claude-code-session".to_owned(),
            },
            EnvironmentValueAtMutation::TooLong {
                observed_bytes: 32 * 1_024,
            },
            EnvironmentValueAtMutation::NonUtf8,
        ] {
            let inputs = JournalMutationIdentityInputs::Recorded {
                invocation_directory:   InvocationDirectoryAtMutation::Utf8 {
                    path: "/Users/example/rust/cargo-berth-init".to_owned(),
                },
                cargo_berth_session_id: EnvironmentValueAtMutation::Unset,
                claude_code_session_id: ClaudeCodeSessionAtMutation::Recorded(state.clone()),
                cargo_berth_run:        EnvironmentValueAtMutation::Unset,
                git_dir:                EnvironmentValueAtMutation::Unset,
                git_common_dir:         EnvironmentValueAtMutation::Unset,
            };

            let encoded = serde_json::to_value(&inputs)?;

            assert_eq!(
                encoded["claude_code_session_id"],
                serde_json::to_value(&state)?
            );
            assert_eq!(
                serde_json::from_value::<JournalMutationIdentityInputs>(encoded)?,
                inputs
            );
        }
        Ok(())
    }

    #[test]
    fn a_malformed_claude_code_session_reports_the_environment_state_error() {
        let state = serde_json::json!({"status": "future_state"});
        let cause = serde_json::from_value::<EnvironmentValueAtMutation>(state.clone())
            .expect_err("the environment state is unknown");
        let error = serde_json::from_value::<ClaudeCodeSessionAtMutation>(state)
            .expect_err("an unknown environment state should not decode");

        assert_eq!(error.to_string(), cause.to_string());
        // Serde controls the wording, but the error must still name the rejected value.
        assert!(error.to_string().contains("future_state"), "{error}");
    }

    #[test]
    fn reservation_scope_sets_cannot_be_empty() {
        assert!(ReservationScopeSet::try_from(Vec::new()).is_err());
        assert!(serde_json::from_str::<ReservationScopeSet>("[]").is_err());
    }

    /// An incursion record writes paired blocked paths and reads either layout.
    #[test]
    fn incursion_records_write_paired_paths_and_read_independent_arrays()
    -> Result<(), Box<dyn std::error::Error>> {
        let holder = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a22".parse::<ReservationId>()?;
        let paired = JournalOperation::Incursion {
            incident_id:    "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a23".parse()?,
            reservation_id: "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f".parse()?,
            blocked_paths:  BlockedIncursionPathSet::try_from(vec![BlockedIncursionPath {
                path:     "src/lib.rs".parse()?,
                holders:  ForeignReservationIdSet::try_from(vec![holder])?,
                coverage: super::IncursionCoverageEvidence::LegacyHolderCoverage,
            }])?
            .into(),
        };
        let written = serde_json::to_value(&paired)?;
        assert_eq!(
            written,
            serde_json::json!({
                "op": "incursion",
                "incident_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a23",
                "reservation_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f",
                "blocked_paths": [{"path": "src/lib.rs", "holders": [holder.to_string()],
                    "coverage": {"kind": "legacy_holder_coverage"}}],
            })
        );
        assert_eq!(
            serde_json::from_value::<JournalOperation>(written.clone())?,
            paired
        );
        let mut earlier_paired = written;
        earlier_paired["blocked_paths"][0]
            .as_object_mut()
            .ok_or("blocked path should be an object")?
            .remove("coverage");
        assert_eq!(
            serde_json::from_value::<JournalOperation>(earlier_paired)?,
            paired,
            "paired records before coverage evidence retain legacy holder coverage"
        );

        let independent = serde_json::json!({
            "op": "incursion",
            "incident_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a23",
            "reservation_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f",
            "foreign_reservation_ids": [holder.to_string()],
            "paths": ["src/lib.rs"],
        });
        assert_eq!(
            serde_json::from_value::<JournalOperation>(independent)?,
            paired,
            "independent arrays pair every path with the whole holder set"
        );
        Ok(())
    }

    #[test]
    fn drift_journal_inputs_reject_empty_domain_values() {
        assert!(" \t\n".parse::<ExplicitWidenReason>().is_err());
        assert!(serde_json::from_str::<ExplicitWidenReason>("\"\"").is_err());
        assert!(ReservationScopeAdditionSet::try_from(Vec::new()).is_err());
        assert!(ForeignReservationIdSet::try_from(Vec::new()).is_err());
        assert!(IncursionPathSet::try_from(Vec::new()).is_err());
        assert!(BlockedIncursionPathSet::try_from(Vec::new()).is_err());
        assert!(CollisionPathSet::try_from(Vec::new()).is_err());
        assert!(serde_json::from_str::<ReservationScopeAdditionSet>("[]").is_err());
        assert!(serde_json::from_str::<ForeignReservationIdSet>("[]").is_err());
        assert!(serde_json::from_str::<IncursionPathSet>("[]").is_err());
        assert!(serde_json::from_str::<BlockedIncursionPathSet>("[]").is_err());
        assert!(
            serde_json::from_str::<super::IncursionCoverageEvidence>(
                r#"{"kind":"known_entering_commits","commits":[]}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<super::IncursionCoverageEvidence>(
                r#"{"kind":"known_entering_commits"}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<CollisionPathSet>("[]").is_err());

        let reason = "  reviewed expansion  "
            .parse::<ExplicitWidenReason>()
            .expect("non-empty widen reason should parse");
        let cause = WidenCause::Explicit { reason };
        assert_eq!(
            serde_json::to_value(cause).expect("widen cause should serialize"),
            serde_json::json!({"kind": "explicit", "reason": "reviewed expansion"})
        );
    }

    #[test]
    fn full_ref_names_enforce_git_reference_rules() {
        for invalid_ref in [
            "heads/main",
            "refs/",
            "refs//heads/main",
            "refs/heads/.hidden",
            "refs/heads/bad.lock",
            "refs/heads/bad..name",
            "refs/heads/bad name",
            "refs/heads/bad\u{0001}name",
            "refs/heads/bad\u{007f}name",
            "refs/heads/bad~name",
            "refs/heads/bad^name",
            "refs/heads/bad:name",
            "refs/heads/bad?name",
            "refs/heads/bad*name",
            "refs/heads/bad[name",
            "refs/heads/bad@{name",
            "refs/heads/bad\\name",
            "refs/heads/bad.",
        ] {
            assert!(invalid_ref.parse::<FullRefName>().is_err(), "{invalid_ref}");
        }

        for valid_ref in ["refs/heads/main", "refs/tags/v1.0.0"] {
            assert!(valid_ref.parse::<FullRefName>().is_ok(), "{valid_ref}");
        }
    }

    #[test]
    fn canonical_worktree_roots_require_normalized_absolute_spelling() {
        for invalid_root in [
            "/repo//tree",
            "/repo/tree/",
            "/repo/./tree",
            "/repo/../tree",
            "repo/tree",
        ] {
            assert!(
                invalid_root.parse::<CanonicalWorktreeRoot>().is_err(),
                "{invalid_root}"
            );
        }

        for valid_root in ["/", "/repo/tree"] {
            assert!(
                valid_root.parse::<CanonicalWorktreeRoot>().is_ok(),
                "{valid_root}"
            );
        }
    }

    #[test]
    fn worktree_administrative_locators_require_normalized_relative_spelling() {
        for invalid_locator in [
            "",
            "worktrees//tree",
            "worktrees/tree/",
            "worktrees/./tree",
            "worktrees/../tree",
            "/repo/tree",
        ] {
            assert!(
                invalid_locator
                    .parse::<WorktreeAdministrativeLocator>()
                    .is_err(),
                "{invalid_locator}"
            );
        }

        for valid_locator in [".", "worktrees/tree"] {
            assert!(
                valid_locator
                    .parse::<WorktreeAdministrativeLocator>()
                    .is_ok(),
                "{valid_locator}"
            );
        }
    }

    #[test]
    fn replay_folds_equal_whole_journal_replays_at_every_record()
    -> Result<(), Box<dyn std::error::Error>> {
        let events = fold_sequence_events()?;
        let mut journal = Vec::new();
        for prefix_length in 0..=events.len() {
            if let Some(event) = prefix_length
                .checked_sub(1)
                .and_then(|index| events.get(index))
            {
                journal.extend(serde_json::to_vec(event)?);
                journal.push(b'\n');
            }
            let prefix = &events[..prefix_length];
            let (replay, _) = replay_complete_records(&journal)?;

            assert_eq!(complete_record_events(&journal)?, prefix);
            assert_eq!(replay.reservations, RetainedReservationSet::replay(prefix));
            assert_eq!(
                replay.reservations.is_ok(),
                prefix_length <= FOLD_FAILING_RECORD_INDEX,
                "the fold fails from the rejected record onward"
            );
            assert_eq!(
                replay.coordination_events,
                prefix
                    .iter()
                    .filter(|event| event.operation.is_coordination_record())
                    .cloned()
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                replay.repositories,
                prefix
                    .iter()
                    .map(|event| event.actor.repository)
                    .collect::<BTreeSet<_>>()
            );
            assert_eq!(replay.record_count, u64::try_from(prefix_length)?);
            assert_eq!(
                replay.generation,
                prefix.last().map_or_else(
                    || ProjectionGeneration::from(0),
                    |event| event.projection_generation
                )
            );
        }

        let (replay, _) = replay_complete_records(&journal)?;
        assert!(matches!(
            replay.reservations,
            Err(ReservationReplayError::WidenRequiresUnreleased(reservation_id))
                if reservation_id == parse_reservation_id(FOLD_RESERVATION_ID)
        ));
        assert_eq!(
            events
                .iter()
                .map(|event| event.operation.is_coordination_record())
                .collect::<Vec<_>>(),
            [
                true, true, false, true, false, true, false, false, false, false, false, true,
                true,
            ]
        );
        assert_eq!(replay.coordination_events.len(), 6);
        assert_eq!(replay.repositories.len(), 3);
        Ok(())
    }

    #[test]
    fn advancing_over_appends_equals_a_whole_journal_replay()
    -> Result<(), Box<dyn std::error::Error>> {
        let events = fold_sequence_events()?;
        let (one_at_a_time, batch) = events.split_at(FOLD_FAILING_RECORD_INDEX);
        let temporary_directory = tempdir()?;
        let (journal, _) =
            Journal::open_or_create(&temporary_directory.path().join("journal.ndjson"))?;
        let mut replay = journal.replay_repairing_tail()?;

        for event in one_at_a_time {
            journal.append(event)?;
            advance_and_compare_with_whole_replay(&journal, &mut replay)?;
            assert!(replay.reservations.is_ok());
        }
        journal.append_events(batch)?;
        advance_and_compare_with_whole_replay(&journal, &mut replay)?;

        assert!(
            replay.reservations.is_err(),
            "the batch holds the rejected record"
        );
        assert_eq!(replay.record_count, u64::try_from(events.len())?);
        Ok(())
    }

    #[test]
    fn advancing_after_the_reservation_fold_fails_equals_a_whole_journal_replay()
    -> Result<(), Box<dyn std::error::Error>> {
        let events = fold_sequence_events()?;
        let (through_failure, after_failure) = events.split_at(FOLD_FAILING_RECORD_INDEX + 1);
        let temporary_directory = tempdir()?;
        let (journal, _) =
            Journal::open_or_create(&temporary_directory.path().join("journal.ndjson"))?;
        journal.append_events(through_failure)?;
        let mut replay = journal.replay_repairing_tail()?;
        let failed_reservations = replay.reservations.clone();
        assert!(failed_reservations.is_err());

        for event in after_failure {
            journal.append(event)?;
            advance_and_compare_with_whole_replay(&journal, &mut replay)?;
            assert_eq!(
                replay.reservations, failed_reservations,
                "no record after the first failure is applied"
            );
        }
        Ok(())
    }

    #[test]
    fn unlocked_tail_advancement_preserves_and_later_finishes_an_in_progress_append()
    -> Result<(), Box<dyn std::error::Error>> {
        let events = fold_sequence_events()?;
        let temporary_directory = tempdir()?;
        let journal_path = temporary_directory.path().join("journal.ndjson");
        let (journal, _) = Journal::open_or_create(&journal_path)?;
        journal.append(&events[0])?;
        let mut replay = Journal::replay_read_only(&journal_path)?;
        let source = JournalReplaySource::open(&journal_path)?;
        journal.append(&events[1])?;
        let mut record = serde_json::to_vec(&events[2])?;
        record.push(b'\n');
        let split = record.len() / 2;
        let mut writer = fs::OpenOptions::new().append(true).open(&journal_path)?;
        writer.write_all(&record[..split])?;
        let in_progress_length = fs::metadata(&journal_path)?.len();

        assert_eq!(
            Journal::advance_read_only_tail(&journal_path, &mut replay, &source)?,
            JournalReplaySourceStatus::Current,
        );
        assert_eq!(replay.record_count, 2);
        assert_eq!(fs::metadata(&journal_path)?.len(), in_progress_length);

        writer.write_all(&record[split..])?;
        assert_eq!(
            Journal::advance_read_only_tail(&journal_path, &mut replay, &source)?,
            JournalReplaySourceStatus::Current,
        );
        assert_eq!(replay.record_count, 3);
        assert_eq!(replay, Journal::replay_read_only(&journal_path)?);
        Ok(())
    }

    #[test]
    fn unlocked_tail_advancement_detects_a_longer_compacted_replacement()
    -> Result<(), Box<dyn std::error::Error>> {
        let (events, failing_record_index) = round_trip_sequence_events()?;
        let temporary_directory = tempdir()?;
        let journal_path = temporary_directory.path().join("journal.ndjson");
        let (journal, _) = Journal::open_or_create(&journal_path)?;
        // The first observation of the second reservation is superseded by the later
        // holder observation. A preparation has read through that first observation.
        journal.append_events(&events[..11])?;
        let mut replay = Journal::replay_read_only(&journal_path)?;
        let original_file = JournalReplaySource::open(&journal_path)?;
        journal.append_events(&events[11..failing_record_index])?;

        let replacement_path = temporary_directory.path().join("compacted.ndjson");
        let (replacement, _) = Journal::open_or_create(&replacement_path)?;
        replacement.append_events(&events[..10])?;
        replacement.append_events(&events[11..failing_record_index])?;
        let expected = Journal::replay_read_only(&replacement_path)?;
        assert!(expected.reservations.is_ok());
        let replacement_bytes = fs::read(&replacement_path)?;
        let old_offset = usize::try_from(u64::from(replay.end_offset))?;
        assert!(replacement_bytes.len() > old_offset);
        assert_ne!(
            replacement_bytes[old_offset - 1],
            b'\n',
            "the old replay offset must land inside a replacement record"
        );
        assert_eq!(
            original_file.status(&fs::metadata(&journal_path)?, replay.end_offset),
            JournalReplaySourceStatus::Current,
        );
        fs::rename(&replacement_path, &journal_path)?;

        let original_replay = replay.clone();
        let source_status =
            Journal::advance_read_only_tail(&journal_path, &mut replay, &original_file)?;
        assert_eq!(
            source_status,
            JournalReplaySourceStatus::ReplacedOrShortened
        );
        assert_eq!(replay, original_replay);
        assert_eq!(fs::read(&journal_path)?, replacement_bytes);
        Ok(())
    }

    #[test]
    fn advancing_over_an_incomplete_final_record_repairs_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let events = fold_sequence_events()?;
        let temporary_directory = tempdir()?;
        let journal_path = temporary_directory.path().join("journal.ndjson");
        let (journal, _) = Journal::open_or_create(&journal_path)?;
        journal.append_events(&events[..2])?;
        let mut replay = journal.replay_repairing_tail()?;

        journal.append(&events[2])?;
        fs::OpenOptions::new()
            .append(true)
            .open(&journal_path)?
            .write_all(b"{\"op\":")?;
        advance_and_compare_with_whole_replay(&journal, &mut replay)?;
        assert_eq!(replay.record_count, 3);
        assert_eq!(
            fs::metadata(&journal_path)?.len(),
            u64::from(replay.end_offset)
        );

        fs::OpenOptions::new()
            .append(true)
            .open(&journal_path)?
            .write_all(b"{\"op\":")?;
        advance_and_compare_with_whole_replay(&journal, &mut replay)?;
        assert_eq!(replay.record_count, 3);
        assert!(fs::read(&journal_path)?.ends_with(b"\n"));
        assert_eq!(
            fs::metadata(&journal_path)?.len(),
            u64::from(replay.end_offset)
        );
        Ok(())
    }

    #[test]
    fn advancing_over_a_corrupt_record_reports_its_journal_line()
    -> Result<(), Box<dyn std::error::Error>> {
        let events = fold_sequence_events()?;
        let temporary_directory = tempdir()?;
        let journal_path = temporary_directory.path().join("journal.ndjson");
        let (journal, _) = Journal::open_or_create(&journal_path)?;
        journal.append_events(&events[..3])?;
        let mut replay = journal.replay_repairing_tail()?;
        let replay_before_corruption = replay.clone();

        journal.append(&events[3])?;
        fs::OpenOptions::new()
            .append(true)
            .open(&journal_path)?
            .write_all(b"not-json\n")?;
        journal.append(&events[4])?;

        let advance_error = journal.advance_repairing_tail(&mut replay);
        let replay_error = journal.replay_repairing_tail();

        assert!(matches!(
            advance_error,
            Err(JournalError::CorruptInteriorRecord { line: 5, .. })
        ));
        assert!(matches!(
            replay_error,
            Err(JournalError::CorruptInteriorRecord { line: 5, .. })
        ));
        assert_eq!(
            replay, replay_before_corruption,
            "a failed advance changes nothing"
        );
        Ok(())
    }

    #[test]
    fn advancing_past_the_end_of_a_shortened_journal_replays_it_whole()
    -> Result<(), Box<dyn std::error::Error>> {
        let events = fold_sequence_events()?;
        let temporary_directory = tempdir()?;
        let (journal, _) =
            Journal::open_or_create(&temporary_directory.path().join("journal.ndjson"))?;
        journal.append_events(&events[..3])?;
        let mut replay = journal.replay_repairing_tail()?;

        fs::write(&journal.path, [])?;
        journal.append(&events[0])?;
        advance_and_compare_with_whole_replay(&journal, &mut replay)?;

        assert_eq!(replay.record_count, 1);
        Ok(())
    }

    #[test]
    fn replays_round_trip_through_serde_and_advance_like_the_original()
    -> Result<(), Box<dyn std::error::Error>> {
        let (events, failing_record_index) = round_trip_sequence_events()?;
        let mut journal = Vec::new();
        let mut record_ends = vec![0];
        for event in &events {
            journal.extend(serde_json::to_vec(event)?);
            journal.push(b'\n');
            record_ends.push(journal.len());
        }

        for (prefix_length, record_end) in record_ends.into_iter().enumerate() {
            let (prefix, appended) = journal.split_at(record_end);
            let (mut original, _) = replay_complete_records(prefix)?;
            assert_eq!(
                original.reservations.is_ok(),
                prefix_length <= failing_record_index,
                "every record before the rejected widen applies"
            );
            let mut decoded =
                serde_json::from_slice::<JournalReplay>(&serde_json::to_vec(&original)?)?;
            assert_eq!(decoded, original);

            original.advance_over(appended)?;
            decoded.advance_over(appended)?;
            assert_eq!(decoded, original);
        }
        Ok(())
    }

    #[test]
    fn a_streamed_replay_equals_a_slice_replay() -> Result<(), Box<dyn std::error::Error>> {
        let (events, _) = round_trip_sequence_events()?;
        let mut records = Vec::new();
        for event in &events {
            let mut record = serde_json::to_vec(event)?;
            record.push(b'\n');
            records.push(record);
        }
        let with_damaged_record = |damaged: &[u8]| {
            let mut records = records.clone();
            records.insert(records.len() / 2, damaged.to_vec());
            records.concat()
        };
        let mut without_last_newline = records.concat();
        without_last_newline.pop();
        let readable = [
            Vec::new(),
            records.concat(),
            [records.concat(), b"{".to_vec()].concat(),
            without_last_newline,
        ];
        let future_record = format!(
            "{{\"schema_version\":{},\"op\":\"future_operation\"}}\n",
            CURRENT_SCHEMA_VERSION + 1
        );
        let damaged = [
            with_damaged_record(b"\n"),
            with_damaged_record(b"{}\n"),
            with_damaged_record(b"\xff\n"),
            with_damaged_record(future_record.as_bytes()),
        ];
        let path = Path::new(JOURNAL_FILE_NAME);

        for (journal, is_damaged) in readable
            .iter()
            .map(|journal| (journal, false))
            .chain(damaged.iter().map(|journal| (journal, true)))
        {
            for replayed_end in [0, records[0].len().min(journal.len())] {
                let (replayed, appended) = journal.split_at(replayed_end);
                let (replay, _) = replay_complete_records(replayed)?;
                let mut visited_bytes = 0;
                // A one-byte buffer splits each record across reads.
                let streamed = replay.clone().extended_over_reader(
                    &mut BufReader::with_capacity(1, appended),
                    path,
                    |_, record_bytes| visited_bytes += record_bytes,
                );
                let sliced = replay.extended_over(appended);
                assert_eq!(sliced.is_err(), is_damaged);
                match (streamed, sliced) {
                    (Ok((streamed, ending)), Ok((sliced, complete_end))) => {
                        assert_eq!(streamed, sliced);
                        assert_eq!(visited_bytes, u64::try_from(complete_end)?);
                        let expected_ending = if complete_end == appended.len() {
                            JournalEnding::CompleteRecord
                        } else {
                            JournalEnding::IncompleteRecord
                        };
                        assert_eq!(ending, expected_ending);
                    },
                    (Err(streamed), Err(sliced)) => {
                        assert_eq!(streamed.to_string(), sliced.to_string());
                    },
                    (streamed, sliced) => {
                        return Err(format!("{streamed:?} differs from {sliced:?}").into());
                    },
                }
            }
        }
        Ok(())
    }

    /// Advance `replay` over the journal's appended records and require that it equals a replay of
    /// the whole journal.
    fn advance_and_compare_with_whole_replay(
        journal: &Journal,
        replay: &mut JournalReplay,
    ) -> Result<(), JournalError> {
        journal.advance_repairing_tail(replay)?;
        assert_eq!(*replay, journal.replay_repairing_tail()?);
        Ok(())
    }

    const FOLD_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a30";
    const FOLD_SECOND_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a31";
    const FOLD_THIRD_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a32";
    const FOLD_TRUNK: &str = "1111111111111111111111111111111111111111";
    const FOLD_TIP: &str = "2222222222222222222222222222222222222222";
    /// The index in [`fold_sequence_events`] of the widen that reservation replay rejects.
    const FOLD_FAILING_RECORD_INDEX: usize = 9;
    const ROUND_TRIP_CLAIM_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a34";
    const ROUND_TRIP_RESOLVED_INCIDENT_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a35";
    const ROUND_TRIP_OUTSTANDING_INCIDENT_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a36";

    /// A journal from three repositories covering claims, widens under two authorizations, a
    /// holder merge extent, a bypass, and a full lifecycle, followed by a widen of the released
    /// reservation that reservation replay rejects and records after it.
    pub(in crate::ledger) fn fold_sequence_events()
    -> Result<Vec<JournalEvent>, Box<dyn std::error::Error>> {
        let first = test_actor();
        let second = test_actor();
        let third = test_actor();
        let populated_claim = fully_populated_claim_event().operation;
        let JournalOperation::Claim {
            authorization: sequence_authorization,
            ..
        } = populated_claim.clone()
        else {
            return Err("the populated claim should carry a sequence authorization".into());
        };
        let mut sequenced_widen = fold_widen(FOLD_SECOND_RESERVATION_ID)?;
        if let JournalOperation::Widen { authorization, .. } = &mut sequenced_widen {
            *authorization = *sequence_authorization;
        }
        let key = serde_json::json!({
            "trunk": FOLD_TRUNK,
            "head": FOLD_TIP,
            "working_tree": {"tracked_paths": [], "untracked_paths": []},
        });
        let operations = [
            (&first, fold_claim(FOLD_RESERVATION_ID, "src")?),
            (&second, fold_claim(FOLD_SECOND_RESERVATION_ID, "docs")?),
            (&first, fold_widen(FOLD_RESERVATION_ID)?),
            (&second, sequenced_widen),
            (
                &first,
                fold_operation(&serde_json::json!({
                    "op": "holder_merge_extent_observed",
                    "extent": {"status": "empty", "key": key},
                    "reservations": [{"reservation_id": FOLD_RESERVATION_ID, "run_status": "editing"}],
                }))?,
            ),
            (
                &second,
                fold_operation(&serde_json::json!({
                    "op": "bypass",
                    "action": "integration",
                    "cause": {
                        "kind": "environment_override",
                        "bypassed_merge": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a33",
                    },
                }))?,
            ),
            (
                &first,
                fold_operation(&serde_json::json!({
                    "op": "checkpoint",
                    "reservation_id": FOLD_RESERVATION_ID,
                    "protected_tip": FOLD_TIP,
                    "trunk_snapshot": FOLD_TRUNK,
                }))?,
            ),
            (
                &first,
                fold_operation(&serde_json::json!({
                    "op": "evidence_revalidated",
                    "reservation_id": FOLD_RESERVATION_ID,
                    "status": {"status": "integrated", "trunk_oid": FOLD_TRUNK},
                    "edit_blocking_status": "clear",
                }))?,
            ),
            (
                &first,
                fold_operation(&serde_json::json!({
                    "op": "release",
                    "reservation_id": FOLD_RESERVATION_ID,
                    "disposition": {"kind": "integrated"},
                }))?,
            ),
            (&first, fold_widen(FOLD_RESERVATION_ID)?),
            (
                &second,
                fold_operation(&serde_json::json!({
                    "op": "renew",
                    "reservation_id": FOLD_SECOND_RESERVATION_ID,
                }))?,
            ),
            (&third, fold_claim(FOLD_THIRD_RESERVATION_ID, "tests")?),
            (&third, populated_claim),
        ];
        let at = "2026-08-23T17:34:54.123Z"
            .parse::<RecordedAt>()
            .expect("recorded timestamp should parse");
        let mut events = Vec::new();
        for (generation, (actor, operation)) in (1_u64..).zip(operations) {
            events.push(JournalEvent {
                schema_version: SchemaVersion::from(CURRENT_SCHEMA_VERSION),
                event_id: EventId::new(),
                actor: actor.clone(),
                identity_inputs: JournalMutationIdentityInputs::Unrecorded,
                resolved_session: super::ResolvedSessionAtMutation::Unrecorded,
                at: at.clone(),
                projection_generation: ProjectionGeneration::from(generation),
                operation,
            });
        }
        Ok(events)
    }

    /// One settled reservation in each of two worktrees of one repository. Each half holds the
    /// claim, the checkpoint, the evidence revalidation, and the release of one reservation.
    pub(in crate::ledger) fn settled_history_events()
    -> Result<Vec<JournalEvent>, Box<dyn std::error::Error>> {
        let template = fold_sequence_events()?;
        let repository = RepoInstanceId::new();
        let mut events = Vec::new();
        for _ in 0..2 {
            let actor = JournalActor {
                repository,
                ..test_actor()
            };
            let reservation_id = serde_json::to_value(ReservationId::new())?;
            for event in &template[..FOLD_FAILING_RECORD_INDEX] {
                let mut operation = serde_json::to_value(&event.operation)?;
                if operation["reservation_id"] != FOLD_RESERVATION_ID
                    || matches!(event.operation, JournalOperation::Widen { .. })
                {
                    continue;
                }
                operation["reservation_id"] = reservation_id.clone();
                let generation = u64::try_from(events.len())? + 1;
                events.push(JournalEvent {
                    event_id: EventId::new(),
                    actor: actor.clone(),
                    projection_generation: ProjectionGeneration::from(generation),
                    operation: fold_operation(&operation)?,
                    ..event.clone()
                });
            }
        }
        Ok(events)
    }

    /// [`fold_sequence_events`] with records inserted between the release and the rejected widen
    /// that populate what the fold sequence leaves empty: a claim with a fallback target,
    /// protected merge extents in both forms, each superseding an earlier observation wholly or in
    /// part, a resolved and an outstanding incursion, and scoped patch verdicts and attempts for
    /// the released reservation. Also returns the rejected widen's index.
    pub(in crate::ledger) fn round_trip_sequence_events()
    -> Result<(Vec<JournalEvent>, usize), Box<dyn std::error::Error>> {
        let mut events = fold_sequence_events()?;
        let released = RetainedReservationSet::replay(&events[..FOLD_FAILING_RECORD_INDEX])?;
        let subject = serde_json::to_value(
            released
                .reservation(parse_reservation_id(FOLD_RESERVATION_ID))?
                .integration_proof_subject_revision(),
        )?;
        let mut targeted_claim = serde_json::to_value(fold_claim(ROUND_TRIP_CLAIM_ID, "bench")?)?;
        targeted_claim["target"] = serde_json::json!({
            "target": "refs/heads/main",
            "source": "repository_trunk",
            "fallback": {"requested": "refs/heads/phase", "reason": "own_branch"},
        });
        let blocked_paths = serde_json::json!([
            {"path": "src/lib.rs", "holders": [FOLD_RESERVATION_ID]},
        ]);
        let operations = std::iter::once(targeted_claim)
            .chain(superseding_merge_extents())
            .chain([
                serde_json::json!({
                    "op": "incursion",
                    "incident_id": ROUND_TRIP_RESOLVED_INCIDENT_ID,
                    "reservation_id": FOLD_SECOND_RESERVATION_ID,
                    "blocked_paths": blocked_paths,
                }),
                serde_json::json!({
                    "op": "resolve_incursion",
                    "incident_id": ROUND_TRIP_RESOLVED_INCIDENT_ID,
                }),
                serde_json::json!({
                    "op": "incursion",
                    "incident_id": ROUND_TRIP_OUTSTANDING_INCIDENT_ID,
                    "reservation_id": ROUND_TRIP_CLAIM_ID,
                    "blocked_paths": blocked_paths,
                }),
                serde_json::json!({
                    "op": "scoped_patch_equivalence_checked",
                    "reservation_id": FOLD_RESERVATION_ID,
                    "subject": subject,
                    "target": FOLD_TRUNK,
                    "verdict": "integrated",
                }),
                serde_json::json!({
                    "op": "scoped_patch_comparison_attempted",
                    "reservation_id": FOLD_RESERVATION_ID,
                    "subject": subject,
                    "target": FOLD_TIP,
                }),
                serde_json::json!({
                    "op": "successor_scoped_patch_equivalence_checked",
                    "predecessor_reservation_id": FOLD_RESERVATION_ID,
                    "subject": subject,
                    "successor_head": FOLD_TIP,
                    "verdict": "different",
                }),
                serde_json::json!({
                    "op": "successor_scoped_patch_comparison_attempted",
                    "predecessor_reservation_id": FOLD_RESERVATION_ID,
                    "subject": subject,
                    "successor_head": FOLD_TRUNK,
                }),
            ])
            .collect::<Vec<_>>();
        let actor = test_actor();
        let mut inserted = Vec::new();
        for operation in &operations {
            inserted.push(JournalEvent {
                schema_version:        SchemaVersion::from(CURRENT_SCHEMA_VERSION),
                event_id:              EventId::new(),
                actor:                 actor.clone(),
                identity_inputs:       JournalMutationIdentityInputs::Unrecorded,
                resolved_session:      super::ResolvedSessionAtMutation::Unrecorded,
                at:                    "2026-08-23T17:35:12.456Z".parse::<RecordedAt>()?,
                projection_generation: ProjectionGeneration::from(0),
                operation:             fold_operation(operation)?,
            });
        }
        events.splice(
            FOLD_FAILING_RECORD_INDEX..FOLD_FAILING_RECORD_INDEX,
            inserted,
        );
        for (generation, event) in (1_u64..).zip(&mut events) {
            event.projection_generation = ProjectionGeneration::from(generation);
        }
        Ok((events, FOLD_FAILING_RECORD_INDEX + operations.len()))
    }

    /// Protected merge extents in both record forms: an observation of the second fold
    /// reservation, a holder observation of it and the round-trip claim, an observation of the
    /// claim that supersedes the holder observation in part, and a holder observation of the
    /// second fold reservation that supersedes it wholly.
    fn superseding_merge_extents() -> [Value; 4] {
        let extent = serde_json::json!({
            "status": "protected",
            "key": {
                "trunk": FOLD_TRUNK,
                "head": FOLD_TIP,
                "working_tree": {"tracked_paths": ["docs/guide.md"], "untracked_paths": []},
            },
            "scopes": [{"path": "docs", "kind": "tree"}],
        });
        let holder_observation = |reservation_ids: &[&str]| {
            let reservations = reservation_ids
                .iter()
                .map(|reservation_id| {
                    serde_json::json!({"reservation_id": reservation_id, "run_status": "editing"})
                })
                .collect::<Vec<_>>();
            serde_json::json!({
                "op": "holder_merge_extent_observed",
                "extent": extent,
                "reservations": reservations,
            })
        };
        let observation = |reservation_id: &str| {
            serde_json::json!({
                "op": "merge_extent_observed",
                "reservation_id": reservation_id,
                "extent": extent,
                "run_status": "editing",
            })
        };
        [
            observation(FOLD_SECOND_RESERVATION_ID),
            holder_observation(&[FOLD_SECOND_RESERVATION_ID, ROUND_TRIP_CLAIM_ID]),
            observation(ROUND_TRIP_CLAIM_ID),
            holder_observation(&[FOLD_SECOND_RESERVATION_ID]),
        ]
    }

    fn fold_claim(reservation_id: &str, tree: &str) -> Result<JournalOperation, serde_json::Error> {
        fold_operation(&serde_json::json!({
            "op": "claim",
            "reservation_id": reservation_id,
            "scopes": [{"path": tree, "kind": "tree"}],
            "source": {"kind": "explicit"},
            "purpose": {"kind": "not_provided_by_caller"},
            "trunk_at_claim": FOLD_TRUNK,
            "head_snapshot": {"kind": "branch", "full_ref": "refs/heads/phase", "head": FOLD_TIP},
            "phase_start_head": FOLD_TRUNK,
            "worktree_root": "/repo",
            "worktree_administrative_locator": ".",
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": "presented",
        }))
    }

    fn fold_widen(reservation_id: &str) -> Result<JournalOperation, serde_json::Error> {
        fold_operation(&serde_json::json!({
            "op": "widen",
            "reservation_id": reservation_id,
            "added_scopes": [{"path": "added.rs", "kind": "file"}],
            "cause": {"kind": "explicit", "reason": "cover the added file"},
            "authorization": {"kind": "no_conflict"},
            "edit_blocking_status": "blocking",
        }))
    }

    fn fold_operation(operation: &Value) -> Result<JournalOperation, serde_json::Error> {
        serde_json::from_value(operation.clone())
    }

    fn test_actor() -> JournalActor {
        JournalActor {
            repository: RepoInstanceId::new(),
            worktree:   WorktreeId::new(),
            run:        CoordinationRunId::new(),
        }
    }

    /// Every identity input retained as `utf8` at the recorded-value bound.
    ///
    /// No `too_long` or `non_utf8` form encodes larger, and escaping cannot enlarge a retained
    /// value past the bound, which counts JSON-encoded bytes.
    fn largest_recorded_identity_inputs() -> JournalMutationIdentityInputs {
        let largest_environment_value = || {
            let value = EnvironmentValueAtMutation::from(
                "v".repeat(MAXIMUM_RECORDED_IDENTITY_INPUT_VALUE_BYTES),
            );
            assert!(matches!(value, EnvironmentValueAtMutation::Utf8 { .. }));
            value
        };
        let invocation_directory = InvocationDirectoryAtMutation::from(format!(
            "/{}",
            "d".repeat(MAXIMUM_RECORDED_IDENTITY_INPUT_VALUE_BYTES - 1)
        ));
        assert!(matches!(
            invocation_directory,
            InvocationDirectoryAtMutation::Utf8 { .. }
        ));
        JournalMutationIdentityInputs::Recorded {
            invocation_directory,
            cargo_berth_session_id: largest_environment_value(),
            claude_code_session_id: ClaudeCodeSessionAtMutation::Recorded(
                largest_environment_value(),
            ),
            cargo_berth_run: largest_environment_value(),
            git_dir: largest_environment_value(),
            git_common_dir: largest_environment_value(),
        }
    }

    fn fully_populated_claim_event() -> JournalEvent {
        JournalEvent {
            schema_version:        SchemaVersion::from(CURRENT_SCHEMA_VERSION),
            event_id:              "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b"
                .parse::<EventId>()
                .expect("event identifier should parse"),
            actor:                 JournalActor {
                repository: "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c"
                    .parse::<RepoInstanceId>()
                    .expect("repository identifier should parse"),
                worktree:   "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d"
                    .parse::<WorktreeId>()
                    .expect("worktree identifier should parse"),
                run:        "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e"
                    .parse::<CoordinationRunId>()
                    .expect("coordination run identifier should parse"),
            },
            identity_inputs:       JournalMutationIdentityInputs::Unrecorded,
            resolved_session:      super::ResolvedSessionAtMutation::Unrecorded,
            at:                    "2026-08-23T17:34:54.123Z"
                .parse::<RecordedAt>()
                .expect("recorded timestamp should parse"),
            projection_generation: ProjectionGeneration::from(9),
            operation:             JournalOperation::Claim {
                reservation_id:                   "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f"
                    .parse::<ReservationId>()
                    .expect("reservation identifier should parse"),
                scopes:                           ReservationScopeSet::try_from(vec![
                    reservation_scope("crates/cargo-berth/src", ScopeKind::Tree),
                    reservation_scope("crates/cargo-berth/tests", ScopeKind::Tree),
                    reservation_scope("docs/berth-plan.md", ScopeKind::File),
                ])
                .expect("claim footprint should be non-empty"),
                source:                           ClaimSource::WorkPlan {
                    plan:  "docs/berth-plan.md"
                        .parse::<WorkPlanReference>()
                        .expect("work-plan reference should parse"),
                    phase: "3b"
                        .parse::<WorkPlanPhase>()
                        .expect("opaque work-plan phase should parse"),
                },
                target:                           None,
                purpose:
                    "The ledger records durable coordination facts before a worktree claims paths."
                        .parse::<NonEmptyReservationPurpose>()
                        .map(ReservationPurpose::Explained)
                        .expect("reservation purpose should parse"),
                trunk_at_claim:                   "1111111111111111111111111111111111111111"
                    .parse::<GitObjectId>()
                    .map(TrunkCommitAtClaim::from)
                    .expect("trunk commit should parse"),
                head_snapshot:                    ClaimHeadSnapshot::Branch {
                    full_ref: "refs/heads/feature/ledger-transactions"
                        .parse::<FullRefName>()
                        .expect("full branch reference should parse"),
                    head:     "2222222222222222222222222222222222222222"
                        .parse::<GitObjectId>()
                        .map(ClaimHeadCommit::from)
                        .expect("claim head should parse"),
                },
                phase_start_head:                 "3333333333333333333333333333333333333333"
                    .parse::<GitObjectId>()
                    .map(ProtectedPhaseStartHead::from)
                    .expect("phase-start head should parse"),
                worktree_root:                    "/Users/example/rust/cargo-berth-init"
                    .parse::<CanonicalWorktreeRoot>()
                    .expect("canonical worktree root should parse"),
                worktree_administrative_locator:  "worktrees/cargo-berth-init"
                    .parse::<WorktreeAdministrativeLocator>()
                    .expect("worktree administrative locator should parse"),
                authorization:                    Box::new(fully_populated_sequence_authorization()),
                coordination_identity_provenance: CoordinationIdentityProvenance::Presented,
            },
        }
    }

    fn fully_populated_sequence_authorization() -> ConflictAuthorization {
        ConflictAuthorization::Sequence {
            overlaps:  AuthorizedOverlapSet::try_from(vec![AuthorizedOverlap {
                reservation_id: parse_reservation_id(HOLDER_RESERVATION_ID),
                scope_revision: OverlapScopeRevision::from(
                    &ReservationScopeSet::try_from(vec![reservation_scope(
                        "crates/cargo-berth",
                        ScopeKind::Tree,
                    )])
                    .expect("holder scopes should be non-empty"),
                ),
                scopes:         AuthorizedOverlapScopeSet::from(
                    ReservationScopeSet::try_from(vec![
                        reservation_scope("crates/cargo-berth/src", ScopeKind::Tree),
                        reservation_scope("docs/berth-plan.md", ScopeKind::File),
                    ])
                    .expect("authorized scopes should be non-empty"),
                ),
            }])
            .expect("authorized holders should be non-empty"),
            blocker:   parse_reservation_id(HOLDER_RESERVATION_ID),
            direction: OrderingDirection::RequesterBeforeHolder,
            edge_id:   "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a21"
                .parse::<EdgeId>()
                .expect("edge identifier should parse"),
            reason:    "The implementation must precede the dependent documentation update."
                .parse::<OverlapAuthorizationReason>()
                .expect("overlap authorization reason should parse"),
            replaced:  Vec::new(),
        }
    }

    fn parse_scope_path(path: &str) -> ReservationScopePath {
        path.parse()
            .expect("repository-relative reservation scope path should parse")
    }

    fn parse_reservation_id(value: &str) -> ReservationId {
        value
            .parse()
            .expect("holder reservation identifier should parse")
    }

    fn reservation_scope(path: &str, kind: ScopeKind) -> ReservationScope {
        ReservationScope {
            path: parse_scope_path(path),
            kind,
        }
    }
}
